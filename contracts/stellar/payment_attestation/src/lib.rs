#![no_std]
use soroban_sdk::{
    contract, contractimpl, contracttype, symbol_short, Address, BytesN, Env, String, Vec,
};

/// 72-hour timelock (seconds) before a founder key-loss replacement can take effect.
const FOUNDER_RECOVERY_TIMELOCK_SECS: u64 = 259_200;
const MINIMUM_QUORUM_THRESHOLD: u32 = 2;

const PERSISTENT_TTL_THRESHOLD: u32 = 518_400;
const PERSISTENT_TTL_EXTEND_TO: u32 = 6_307_200;

fn bump_persistent_ttl(env: &Env, key: &DataKey) {
    if env.storage().persistent().has(key) {
        env.storage()
            .persistent()
            .extend_ttl(key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND_TO);
    }
}

#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FounderMultisigConfig {
    pub threshold: u32,
    pub founders: Vec<Address>,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignerSetConfig {
    pub epoch: u64,
    pub threshold: u32,
    pub signers: Vec<Address>,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingFounderRecovery {
    pub lost_founder: Address,
    pub replacement_founder: Address,
    pub execute_after: u64,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaymentRecord {
    pub tx_hash: String,
    pub community_id: String,
    pub amount: i128,
    pub currency: String,
    pub payer: Address,
    pub epoch: u64,
    pub sequence: u64,
    pub attested_at: u64,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataKey {
    FounderMultisig,
    ActiveEpoch,
    SignerSet(u64),
    PendingFounderRecovery,
    AttestationSequence,
    PaymentHash(String),
    Payment(BytesN<32>),
}

fn assert_distinct_addresses(list: &Vec<Address>, label: &str) {
    let len = list.len();
    for i in 0..len {
        let a = list.get(i).unwrap();
        for j in (i + 1)..len {
            if a == list.get(j).unwrap() {
                panic!("duplicate address in {}", label);
            }
        }
    }
}

fn assert_disjoint(a: &Vec<Address>, b: &Vec<Address>) {
    for addr in a.iter() {
        if b.contains(&addr) {
            panic!("founder address cannot also be an operational attestation signer");
        }
    }
}

fn verify_operational_quorum(env: &Env, signers: &Vec<Address>) -> u64 {
    let active_epoch: u64 = env
        .storage()
        .instance()
        .get(&DataKey::ActiveEpoch)
        .expect("contract not initialized");
    let config: SignerSetConfig = env
        .storage()
        .persistent()
        .get(&DataKey::SignerSet(active_epoch))
        .expect("active signer set missing");
    bump_persistent_ttl(env, &DataKey::SignerSet(active_epoch));

    if config.threshold < MINIMUM_QUORUM_THRESHOLD {
        panic!("operational threshold must be >= 2");
    }
    if signers.len() < config.threshold {
        panic!("insufficient operational attestation signers");
    }
    assert_distinct_addresses(signers, "attestation signers");

    for signer in signers.iter() {
        if !config.signers.contains(&signer) {
            panic!("unauthorized operational signer");
        }
        signer.require_auth();
    }

    active_epoch
}

fn verify_founder_quorum(env: &Env, founder_signers: &Vec<Address>) -> FounderMultisigConfig {
    let config: FounderMultisigConfig = env
        .storage()
        .instance()
        .get(&DataKey::FounderMultisig)
        .expect("founder multisig not initialized");

    if config.threshold < MINIMUM_QUORUM_THRESHOLD {
        panic!("founder threshold must be >= 2");
    }
    if founder_signers.len() < config.threshold {
        panic!("insufficient founder multisig signatures");
    }
    assert_distinct_addresses(founder_signers, "founder signers");

    for founder in founder_signers.iter() {
        if !config.founders.contains(&founder) {
            panic!("unauthorized founder signer");
        }
        founder.require_auth();
    }

    config
}

#[contract]
pub struct PaymentAttestationContract;

#[contractimpl]
impl PaymentAttestationContract {
    /// Genesis setup establishing the 2-of-3 Founder Multisig and initial 2-of-N SignerSet (Epoch 1).
    /// Founders and operational attestation signers must be strictly disjoint (C8).
    pub fn initialize_with_quorum(
        env: Env,
        founders: Vec<Address>,
        founder_threshold: u32,
        initial_signers: Vec<Address>,
        attestation_threshold: u32,
    ) {
        if env.storage().instance().has(&DataKey::FounderMultisig) {
            panic!("already initialized");
        }
        if founder_threshold < MINIMUM_QUORUM_THRESHOLD || founders.len() < founder_threshold {
            panic!("invalid founder multisig threshold");
        }
        if attestation_threshold < MINIMUM_QUORUM_THRESHOLD
            || initial_signers.len() < attestation_threshold
        {
            panic!("invalid attestation quorum threshold");
        }

        assert_distinct_addresses(&founders, "founders");
        assert_distinct_addresses(&initial_signers, "initial_signers");
        assert_disjoint(&founders, &initial_signers);

        for founder in founders.iter() {
            founder.require_auth();
        }

        let founder_cfg = FounderMultisigConfig {
            threshold: founder_threshold,
            founders,
        };
        let signer_cfg = SignerSetConfig {
            epoch: 1,
            threshold: attestation_threshold,
            signers: initial_signers,
        };

        env.storage()
            .instance()
            .set(&DataKey::FounderMultisig, &founder_cfg);
        env.storage().instance().set(&DataKey::ActiveEpoch, &1u64);
        env.storage()
            .instance()
            .set(&DataKey::AttestationSequence, &0u64);

        let signer_key = DataKey::SignerSet(1);
        env.storage().persistent().set(&signer_key, &signer_cfg);
        bump_persistent_ttl(&env, &signer_key);
    }

    /// Record a verified off-chain payment attestation under active 2-of-N operational quorum (CODE-08, C8).
    /// Rejects duplicate `tx_hash` so callers must inspect `has_payment_by_hash` before retrying.
    pub fn attest_with_quorum(
        env: Env,
        signers: Vec<Address>,
        tx_hash: String,
        amount: i128,
        currency: String,
        community_id: String,
        member: Address,
    ) -> u64 {
        if amount <= 0 {
            panic!("amount must be positive");
        }
        if tx_hash.is_empty() || community_id.is_empty() || currency.is_empty() {
            panic!("tx_hash, community_id, and currency are required");
        }

        let epoch = verify_operational_quorum(&env, &signers);

        let key = DataKey::PaymentHash(tx_hash.clone());
        if env.storage().persistent().has(&key) {
            panic!("payment already attested");
        }

        let prev_seq: u64 = env
            .storage()
            .instance()
            .get(&DataKey::AttestationSequence)
            .unwrap_or(0);
        let next_seq = prev_seq + 1;

        let record = PaymentRecord {
            tx_hash: tx_hash.clone(),
            community_id: community_id.clone(),
            amount,
            currency: currency.clone(),
            payer: member.clone(),
            epoch,
            sequence: next_seq,
            attested_at: env.ledger().timestamp(),
        };

        env.storage().instance().set(&DataKey::AttestationSequence, &next_seq);
        env.storage().persistent().set(&key, &record);
        bump_persistent_ttl(&env, &key);

        env.events().publish(
            (symbol_short!("attest"), community_id),
            (member, tx_hash, amount, currency, epoch, next_seq),
        );

        next_seq
    }

    /// Rotate operational attestation SignerSet under 2-of-3 Founder Multisig authority (C8, CODE-04).
    pub fn rotate_signer_set(
        env: Env,
        founder_signers: Vec<Address>,
        new_epoch: u64,
        signers: Vec<Address>,
        threshold: u32,
    ) {
        let founder_cfg = verify_founder_quorum(&env, &founder_signers);

        let current_epoch: u64 = env
            .storage()
            .instance()
            .get(&DataKey::ActiveEpoch)
            .expect("active epoch missing");
        if new_epoch != current_epoch + 1 {
            panic!("new_epoch must increment active epoch sequentially");
        }
        if threshold < MINIMUM_QUORUM_THRESHOLD || signers.len() < threshold {
            panic!("invalid signer threshold for rotated epoch");
        }

        assert_distinct_addresses(&signers, "rotated signers");
        assert_disjoint(&founder_cfg.founders, &signers);

        let next_cfg = SignerSetConfig {
            epoch: new_epoch,
            threshold,
            signers,
        };

        let key = DataKey::SignerSet(new_epoch);
        env.storage().persistent().set(&key, &next_cfg);
        bump_persistent_ttl(&env, &key);
        env.storage()
            .instance()
            .set(&DataKey::ActiveEpoch, &new_epoch);

        env.events()
            .publish((symbol_short!("epoch_rot"),), new_epoch);
    }

    /// Propose replacing a lost/compromised founder key after a mandatory 72-hour timelock.
    pub fn propose_founder_recovery(
        env: Env,
        approving_founders: Vec<Address>,
        lost_founder: Address,
        replacement_founder: Address,
    ) {
        let founder_cfg = verify_founder_quorum(&env, &approving_founders);
        if approving_founders.contains(&lost_founder) {
            panic!("lost founder cannot approve own recovery");
        }
        if !founder_cfg.founders.contains(&lost_founder) {
            panic!("lost_founder is not an active founder");
        }
        if founder_cfg.founders.contains(&replacement_founder) {
            panic!("replacement_founder is already in founder multisig");
        }

        let active_epoch: u64 = env
            .storage()
            .instance()
            .get(&DataKey::ActiveEpoch)
            .expect("active epoch missing");
        let active_set: SignerSetConfig = env
            .storage()
            .persistent()
            .get(&DataKey::SignerSet(active_epoch))
            .expect("active signer set missing");
        if active_set.signers.contains(&replacement_founder) {
            panic!("replacement founder cannot be an operational signer");
        }

        let recovery = PendingFounderRecovery {
            lost_founder,
            replacement_founder,
            execute_after: env.ledger().timestamp() + FOUNDER_RECOVERY_TIMELOCK_SECS,
        };
        env.storage()
            .instance()
            .set(&DataKey::PendingFounderRecovery, &recovery);
    }

    /// Execute founder replacement once the 72-hour timelock elapses.
    pub fn execute_founder_recovery(env: Env, approving_founders: Vec<Address>) {
        let pending: PendingFounderRecovery = env
            .storage()
            .instance()
            .get(&DataKey::PendingFounderRecovery)
            .expect("no pending founder recovery");

        if env.ledger().timestamp() < pending.execute_after {
            panic!("founder recovery timelock still active");
        }

        let founder_cfg = verify_founder_quorum(&env, &approving_founders);
        if approving_founders.contains(&pending.lost_founder) {
            panic!("lost founder cannot execute own replacement");
        }
        let active_epoch: u64 = env
            .storage()
            .instance()
            .get(&DataKey::ActiveEpoch)
            .expect("active epoch missing");
        let active_set: SignerSetConfig = env
            .storage()
            .persistent()
            .get(&DataKey::SignerSet(active_epoch))
            .expect("active signer set missing");
        if active_set.signers.contains(&pending.replacement_founder) {
            panic!("replacement founder cannot be an operational signer");
        }

        let mut updated_founders = Vec::new(&env);
        for f in founder_cfg.founders.iter() {
            if f == pending.lost_founder {
                updated_founders.push_back(pending.replacement_founder.clone());
            } else {
                updated_founders.push_back(f);
            }
        }

        let next_cfg = FounderMultisigConfig {
            threshold: founder_cfg.threshold,
            founders: updated_founders,
        };
        env.storage()
            .instance()
            .set(&DataKey::FounderMultisig, &next_cfg);
        env.storage()
            .instance()
            .remove(&DataKey::PendingFounderRecovery);
    }

    /// Cancel a pending founder recovery under valid founder multisig approval.
    pub fn cancel_founder_recovery(env: Env, approving_founders: Vec<Address>) {
        verify_founder_quorum(&env, &approving_founders);
        env.storage()
            .instance()
            .remove(&DataKey::PendingFounderRecovery);
    }

    pub fn has_payment_by_hash(env: Env, tx_hash: String) -> bool {
        let key = DataKey::PaymentHash(tx_hash);
        bump_persistent_ttl(&env, &key);
        env.storage().persistent().has(&key)
    }

    pub fn get_payment_by_hash(env: Env, tx_hash: String) -> Option<PaymentRecord> {
        let key = DataKey::PaymentHash(tx_hash);
        bump_persistent_ttl(&env, &key);
        env.storage().persistent().get(&key)
    }

    pub fn get_payment(env: Env, tx_hash: BytesN<32>) -> Option<PaymentRecord> {
        let key = DataKey::Payment(tx_hash);
        bump_persistent_ttl(&env, &key);
        env.storage().persistent().get(&key)
    }

    pub fn has_payment(env: Env, tx_hash: BytesN<32>) -> bool {
        let key = DataKey::Payment(tx_hash);
        bump_persistent_ttl(&env, &key);
        env.storage().persistent().has(&key)
    }

    pub fn get_active_epoch(env: Env) -> u64 {
        env.storage()
            .instance()
            .get(&DataKey::ActiveEpoch)
            .unwrap_or(0)
    }

    pub fn get_signer_set(env: Env, epoch: u64) -> Option<SignerSetConfig> {
        let key = DataKey::SignerSet(epoch);
        bump_persistent_ttl(&env, &key);
        env.storage().persistent().get(&key)
    }

    pub fn get_founder_multisig(env: Env) -> Option<FounderMultisigConfig> {
        env.storage().instance().get(&DataKey::FounderMultisig)
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use soroban_sdk::{
        testutils::{Address as _, Ledger},
        vec, Env,
    };

    struct TestHarness<'a> {
        env: Env,
        client: PaymentAttestationContractClient<'a>,
        founders: Vec<Address>,
        signers: Vec<Address>,
    }

    fn setup<'a>() -> TestHarness<'a> {
        let env = Env::default();
        env.mock_all_auths();
        let id = env.register(PaymentAttestationContract, ());
        let client = PaymentAttestationContractClient::new(&env, &id);

        let f1 = Address::generate(&env);
        let f2 = Address::generate(&env);
        let f3 = Address::generate(&env);
        let s1 = Address::generate(&env);
        let s2 = Address::generate(&env);
        let s3 = Address::generate(&env);

        let founders = vec![&env, f1.clone(), f2.clone(), f3.clone()];
        let signers = vec![&env, s1.clone(), s2.clone(), s3.clone()];

        client.initialize_with_quorum(&founders, &2, &signers, &2);

        TestHarness {
            env,
            client,
            founders,
            signers,
        }
    }

    #[test]
    fn test_attest_with_2_of_3_quorum_and_lookup() {
        let h = setup();
        let member = Address::generate(&h.env);
        let quorum = vec![&h.env, h.signers.get(0).unwrap(), h.signers.get(1).unwrap()];
        let tx_hash = String::from_str(&h.env, "paystack:ref_001");
        let currency = String::from_str(&h.env, "KES");
        let community_id = String::from_str(&h.env, "chama-01");

        let seq = h.client.attest_with_quorum(
            &quorum,
            &tx_hash,
            &50_000,
            &currency,
            &community_id,
            &member,
        );
        assert_eq!(seq, 1);
        assert!(h.client.has_payment_by_hash(&tx_hash));

        let rec = h.client.get_payment_by_hash(&tx_hash).unwrap();
        assert_eq!(rec.amount, 50_000);
        assert_eq!(rec.epoch, 1);
        assert_eq!(rec.sequence, 1);
        assert_eq!(rec.payer, member);
    }

    #[test]
    #[should_panic(expected = "insufficient operational attestation signers")]
    fn test_single_signer_cannot_attest() {
        let h = setup();
        let member = Address::generate(&h.env);
        let single = vec![&h.env, h.signers.get(0).unwrap()];

        h.client.attest_with_quorum(
            &single,
            &String::from_str(&h.env, "paystack:single"),
            &10_000,
            &String::from_str(&h.env, "KES"),
            &String::from_str(&h.env, "chama-01"),
            &member,
        );
    }

    #[test]
    #[should_panic(expected = "payment already attested")]
    fn test_duplicate_tx_hash_panics() {
        let h = setup();
        let member = Address::generate(&h.env);
        let quorum = vec![&h.env, h.signers.get(0).unwrap(), h.signers.get(1).unwrap()];
        let tx_hash = String::from_str(&h.env, "kotani:dup_001");

        h.client.attest_with_quorum(
            &quorum,
            &tx_hash,
            &10_000,
            &String::from_str(&h.env, "KES"),
            &String::from_str(&h.env, "chama-01"),
            &member,
        );
        h.client.attest_with_quorum(
            &quorum,
            &tx_hash,
            &10_000,
            &String::from_str(&h.env, "KES"),
            &String::from_str(&h.env, "chama-01"),
            &member,
        );
    }

    #[test]
    #[should_panic(expected = "founder address cannot also be an operational attestation signer")]
    fn test_founder_cannot_be_operational_signer() {
        let env = Env::default();
        env.mock_all_auths();
        let id = env.register(PaymentAttestationContract, ());
        let client = PaymentAttestationContractClient::new(&env, &id);

        let f1 = Address::generate(&env);
        let f2 = Address::generate(&env);
        let f3 = Address::generate(&env);
        let s2 = Address::generate(&env);

        let founders = vec![&env, f1.clone(), f2, f3];
        let signers = vec![&env, f1, s2];
        client.initialize_with_quorum(&founders, &2, &signers, &2);
    }

    #[test]
    fn test_founder_multisig_rotates_signer_epoch() {
        let h = setup();
        let s4 = Address::generate(&h.env);
        let s5 = Address::generate(&h.env);
        let new_signers = vec![&h.env, s4.clone(), s5.clone()];
        let approving_founders = vec![&h.env, h.founders.get(0).unwrap(), h.founders.get(2).unwrap()];

        h.client
            .rotate_signer_set(&approving_founders, &2, &new_signers, &2);
        assert_eq!(h.client.get_active_epoch(), 2);

        let member = Address::generate(&h.env);
        let rotated_quorum = vec![&h.env, s4, s5];
        let seq = h.client.attest_with_quorum(
            &rotated_quorum,
            &String::from_str(&h.env, "paystack:epoch2"),
            &25_000,
            &String::from_str(&h.env, "KES"),
            &String::from_str(&h.env, "chama-01"),
            &member,
        );
        assert_eq!(seq, 1);
        assert_eq!(
            h.client
                .get_payment_by_hash(&String::from_str(&h.env, "paystack:epoch2"))
                .unwrap()
                .epoch,
            2
        );
    }

    #[test]
    #[should_panic(expected = "founder recovery timelock still active")]
    fn test_founder_recovery_blocked_before_72h() {
        let h = setup();
        let lost = h.founders.get(0).unwrap();
        let remaining = vec![&h.env, h.founders.get(1).unwrap(), h.founders.get(2).unwrap()];
        let replacement = Address::generate(&h.env);

        h.env.ledger().with_mut(|li| {
            li.timestamp = 1_000_000;
        });
        h.client
            .propose_founder_recovery(&remaining, &lost, &replacement);

        h.env.ledger().with_mut(|li| {
            li.timestamp = 1_000_000 + FOUNDER_RECOVERY_TIMELOCK_SECS - 1;
        });
        h.client.execute_founder_recovery(&remaining);
    }

    #[test]
    #[should_panic(expected = "unauthorized operational signer")]
    fn test_rotated_epoch_revokes_old_signers() {
        let h = setup();
        let s4 = Address::generate(&h.env);
        let s5 = Address::generate(&h.env);
        let approving_founders = vec![&h.env, h.founders.get(0).unwrap(), h.founders.get(1).unwrap()];
        h.client
            .rotate_signer_set(&approving_founders, &2, &vec![&h.env, s4, s5], &2);

        let old_quorum = vec![&h.env, h.signers.get(0).unwrap(), h.signers.get(1).unwrap()];
        h.client.attest_with_quorum(
            &old_quorum,
            &String::from_str(&h.env, "paystack:stale_epoch"),
            &10_000,
            &String::from_str(&h.env, "KES"),
            &String::from_str(&h.env, "chama-01"),
            &Address::generate(&h.env),
        );
    }

    #[test]
    fn test_founder_recovery_enforces_72h_timelock() {
        let h = setup();
        let lost = h.founders.get(0).unwrap();
        let remaining = vec![&h.env, h.founders.get(1).unwrap(), h.founders.get(2).unwrap()];
        let replacement = Address::generate(&h.env);

        h.env.ledger().with_mut(|li| {
            li.timestamp = 1_000_000;
        });

        h.client
            .propose_founder_recovery(&remaining, &lost, &replacement);

        h.env.ledger().with_mut(|li| {
            li.timestamp = 1_000_000 + FOUNDER_RECOVERY_TIMELOCK_SECS;
        });

        h.client.execute_founder_recovery(&remaining);
        let cfg = h.client.get_founder_multisig().unwrap();
        assert!(cfg.founders.contains(&replacement));
        assert!(!cfg.founders.contains(&lost));
    }

    #[test]
    #[should_panic(expected = "replacement founder cannot be an operational signer")]
    fn test_founder_recovery_blocked_if_replacement_becomes_operational_signer_before_execute() {
        let h = setup();
        let lost = h.founders.get(0).unwrap();
        let remaining = vec![&h.env, h.founders.get(1).unwrap(), h.founders.get(2).unwrap()];
        let candidate = Address::generate(&h.env);
        let other_op = Address::generate(&h.env);

        h.env.ledger().with_mut(|li| {
            li.timestamp = 1_000_000;
        });
        h.client
            .propose_founder_recovery(&remaining, &lost, &candidate);

        // Rotate operational signer set during timelock to include `candidate`
        h.client
            .rotate_signer_set(&remaining, &2, &vec![&h.env, candidate, other_op], &2);

        h.env.ledger().with_mut(|li| {
            li.timestamp = 1_000_000 + FOUNDER_RECOVERY_TIMELOCK_SECS;
        });
        h.client.execute_founder_recovery(&remaining);
    }
}
