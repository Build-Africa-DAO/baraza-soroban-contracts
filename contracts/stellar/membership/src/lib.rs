#![no_std]
use soroban_sdk::{
    contract, contractimpl, contracttype, symbol_short, Address, BytesN, Env, String, Vec,
};

const FOUNDER_RECOVERY_TIMELOCK_SECS: u64 = 259_200; // 72 hours
const RECOVERY_PAYOUT_COOLDOWN_SECS: u64 = 259_200; // 72 hours
const MINIMUM_QUORUM_THRESHOLD: u32 = 2;

const PERSISTENT_TTL_THRESHOLD: u32 = 518_400; // ~30 days
const PERSISTENT_TTL_EXTEND_TO: u32 = 6_307_200; // ~1 year

fn bump_persistent_ttl(env: &Env, key: &DataKey) {
    if env.storage().persistent().has(key) {
        env.storage()
            .persistent()
            .extend_ttl(key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND_TO);
    }
}

#[contracttype]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum MemberStandingStatus {
    Pending = 0,
    Active = 1,
    Suspended = 2,
    Expired = 3,
    Recovered = 4,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberStandingRecord {
    pub status: MemberStandingStatus,
    pub sequence: u64,
    pub updated_at: u64,
    pub tx_hash: String,
    pub wallet_address: Address,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalletlessStandingRecord {
    pub member_id: String,
    pub status: MemberStandingStatus,
    pub sequence: u64,
    pub updated_at: u64,
    pub tx_hash: String,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberNoKRecord {
    pub nok_beneficiary_hmac: BytesN<32>,
    pub updated_at: u64,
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
pub enum DataKey {
    FounderMultisig,
    ActiveEpoch,
    SignerSet(u64),
    PendingFounderRecovery,
    Registry,
    Standing(String, Address),
    WalletlessStanding(String, String),
    Count(String),
    PaymentRequired(String),
    PaymentAttestation(String, Address),
    RecoveryCooldownUntil(String, Address),
    MemberNoKCommitment(String, Address),
    MemberHeartbeat(String, Address),
}

fn is_active_status(status: MemberStandingStatus) -> bool {
    matches!(
        status,
        MemberStandingStatus::Active | MemberStandingStatus::Recovered
    )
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
            panic!("founder address cannot also be an operational signer");
        }
    }
}

fn verify_operational_quorum(env: &Env, signers: &Vec<Address>) -> u64 {
    let active_epoch: u64 = env
        .storage()
        .instance()
        .get(&DataKey::ActiveEpoch)
        .expect("membership contract not initialized");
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
        panic!("insufficient operational signers");
    }
    assert_distinct_addresses(signers, "operational signers");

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

fn update_count_delta(env: &Env, community_id: &String, was_active: bool, will_be_active: bool) {
    let count_key = DataKey::Count(community_id.clone());
    let cur: u32 = env.storage().persistent().get(&count_key).unwrap_or(0);
    let next = match (was_active, will_be_active) {
        (false, true) => cur + 1,
        (true, false) => cur.saturating_sub(1),
        _ => cur,
    };
    env.storage().persistent().set(&count_key, &next);
    bump_persistent_ttl(env, &count_key);
}

#[contract]
pub struct MembershipContract;

#[contractimpl]
impl MembershipContract {
    /// Genesis setup establishing community registry reference, 2-of-3 Founder Multisig,
    /// and initial 2-of-N operational SignerSet (Epoch 1).
    pub fn initialize_with_quorum(
        env: Env,
        registry: Address,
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
            panic!("invalid operational quorum threshold");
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

        env.storage().instance().set(&DataKey::Registry, &registry);
        env.storage()
            .instance()
            .set(&DataKey::FounderMultisig, &founder_cfg);
        env.storage().instance().set(&DataKey::ActiveEpoch, &1u64);

        let signer_key = DataKey::SignerSet(1);
        env.storage().persistent().set(&signer_key, &signer_cfg);
        bump_persistent_ttl(&env, &signer_key);
    }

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
            panic!("invalid signer threshold");
        }
        assert_distinct_addresses(&signers, "rotated signers");
        assert_disjoint(&founder_cfg.founders, &signers);

        let cfg = SignerSetConfig {
            epoch: new_epoch,
            threshold,
            signers,
        };
        let key = DataKey::SignerSet(new_epoch);
        env.storage().persistent().set(&key, &cfg);
        bump_persistent_ttl(&env, &key);
        env.storage()
            .instance()
            .set(&DataKey::ActiveEpoch, &new_epoch);
        env.events()
            .publish((symbol_short!("epoch_rot"),), new_epoch);
    }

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
            panic!("replacement_founder is already a founder");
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
            panic!("lost founder cannot execute own recovery");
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

        let mut updated = Vec::new(&env);
        for f in founder_cfg.founders.iter() {
            if f == pending.lost_founder {
                updated.push_back(pending.replacement_founder.clone());
            } else {
                updated.push_back(f);
            }
        }
        env.storage().instance().set(
            &DataKey::FounderMultisig,
            &FounderMultisigConfig {
                threshold: founder_cfg.threshold,
                founders: updated,
            },
        );
        env.storage()
            .instance()
            .remove(&DataKey::PendingFounderRecovery);
    }

    /// Configure whether a community requires on-chain payment attestation (2-of-N quorum, C8).
    pub fn set_payment_required(
        env: Env,
        signers: Vec<Address>,
        community_id: String,
        required: bool,
    ) {
        verify_operational_quorum(&env, &signers);
        let key = DataKey::PaymentRequired(community_id);
        env.storage().persistent().set(&key, &required);
        bump_persistent_ttl(&env, &key);
    }

    /// Attest verified off-chain dues settlement for a member (2-of-N quorum, C8).
    pub fn attest_payment(
        env: Env,
        signers: Vec<Address>,
        community_id: String,
        member: Address,
    ) {
        verify_operational_quorum(&env, &signers);
        let key = DataKey::PaymentAttestation(community_id.clone(), member.clone());
        env.storage().persistent().set(&key, &true);
        bump_persistent_ttl(&env, &key);

        env.events()
            .publish((symbol_short!("pay_att"), community_id), member);
    }

    pub fn is_payment_required(env: Env, community_id: String) -> bool {
        let key = DataKey::PaymentRequired(community_id);
        bump_persistent_ttl(&env, &key);
        env.storage().persistent().get(&key).unwrap_or(false)
    }

    pub fn has_payment_attestation(env: Env, community_id: String, member: Address) -> bool {
        let key = DataKey::PaymentAttestation(community_id, member);
        bump_persistent_ttl(&env, &key);
        env.storage().persistent().get(&key).unwrap_or(false)
    }

    /// Self-service member join for self-custodied Soroban wallets.
    pub fn join(env: Env, community_id: String, member: Address) -> u64 {
        member.require_auth();

        let key = DataKey::Standing(community_id.clone(), member.clone());
        let existing: Option<MemberStandingRecord> = env.storage().persistent().get(&key);
        if let Some(ref rec) = existing {
            if is_active_status(rec.status) {
                panic!("already a member");
            }
            if matches!(
                rec.status,
                MemberStandingStatus::Suspended | MemberStandingStatus::Expired
            ) {
                panic!("reinstatement requires quorum approval");
            }
        }

        if Self::is_payment_required(env.clone(), community_id.clone())
            && !Self::has_payment_attestation(env.clone(), community_id.clone(), member.clone())
        {
            panic!("paid tier requires payment attestation before joining");
        }

        let prev_seq = existing.as_ref().map(|r| r.sequence).unwrap_or(0);
        let was_active = existing
            .as_ref()
            .map(|r| is_active_status(r.status))
            .unwrap_or(false);
        let next_seq = prev_seq + 1;
        let now = env.ledger().timestamp();

        let rec = MemberStandingRecord {
            status: MemberStandingStatus::Active,
            sequence: next_seq,
            updated_at: now,
            tx_hash: String::from_str(&env, "self_join"),
            wallet_address: member.clone(),
        };

        env.storage().persistent().set(&key, &rec);
        bump_persistent_ttl(&env, &key);
        update_count_delta(&env, &community_id, was_active, true);

        env.events().publish(
            (symbol_short!("standing"), community_id),
            (member, MemberStandingStatus::Active, next_seq, now),
        );

        next_seq
    }

    /// 2-of-N quorum-gated member admission and monotonic standing advancement (CODE-09, C7, C8).
    /// Supports both walletless M-Pesa/USSD custody proxies and verified paid joins.
    pub fn join_with_quorum(
        env: Env,
        signers: Vec<Address>,
        community_id: String,
        member: Address,
        tx_hash: String,
    ) -> u64 {
        if community_id.is_empty() || tx_hash.is_empty() {
            panic!("community_id and tx_hash are required");
        }
        verify_operational_quorum(&env, &signers);

        let key = DataKey::Standing(community_id.clone(), member.clone());
        let existing: Option<MemberStandingRecord> = env.storage().persistent().get(&key);
        let prev_seq = existing.as_ref().map(|r| r.sequence).unwrap_or(0);
        let was_active = existing
            .as_ref()
            .map(|r| is_active_status(r.status))
            .unwrap_or(false);

        let next_seq = prev_seq + 1;
        let now = env.ledger().timestamp();

        let att_key = DataKey::PaymentAttestation(community_id.clone(), member.clone());
        env.storage().persistent().set(&att_key, &true);
        bump_persistent_ttl(&env, &att_key);

        let rec = MemberStandingRecord {
            status: MemberStandingStatus::Active,
            sequence: next_seq,
            updated_at: now,
            tx_hash: tx_hash.clone(),
            wallet_address: member.clone(),
        };

        env.storage().persistent().set(&key, &rec);
        bump_persistent_ttl(&env, &key);
        update_count_delta(&env, &community_id, was_active, true);

        let hb_key = DataKey::MemberHeartbeat(community_id.clone(), member.clone());
        env.storage().persistent().set(&hb_key, &now);
        bump_persistent_ttl(&env, &hb_key);

        env.events().publish(
            (symbol_short!("standing"), community_id),
            (member, MemberStandingStatus::Active, next_seq, now, tx_hash),
        );

        next_seq
    }

    /// Quorum-gated walletless/relayed admission alias (C7).
    pub fn admin_join(
        env: Env,
        signers: Vec<Address>,
        community_id: String,
        member: Address,
        tx_hash: String,
    ) -> u64 {
        Self::join_with_quorum(env, signers, community_id, member, tx_hash)
    }

    /// Walletless M-Pesa / USSD standing projection keyed by canonical Baraza member_id (C7).
    pub fn join_walletless_with_quorum(
        env: Env,
        signers: Vec<Address>,
        community_id: String,
        member_id: String,
        tx_hash: String,
    ) -> u64 {
        if community_id.is_empty() || member_id.is_empty() || tx_hash.is_empty() {
            panic!("community_id, member_id, and tx_hash are required");
        }
        verify_operational_quorum(&env, &signers);

        let key = DataKey::WalletlessStanding(community_id.clone(), member_id.clone());
        let existing: Option<WalletlessStandingRecord> = env.storage().persistent().get(&key);
        let prev_seq = existing.as_ref().map(|r| r.sequence).unwrap_or(0);
        let was_active = existing
            .as_ref()
            .map(|r| is_active_status(r.status))
            .unwrap_or(false);
        let next_seq = prev_seq + 1;
        let now = env.ledger().timestamp();

        let rec = WalletlessStandingRecord {
            member_id: member_id.clone(),
            status: MemberStandingStatus::Active,
            sequence: next_seq,
            updated_at: now,
            tx_hash: tx_hash.clone(),
        };
        env.storage().persistent().set(&key, &rec);
        bump_persistent_ttl(&env, &key);
        update_count_delta(&env, &community_id, was_active, true);

        env.events().publish(
            (symbol_short!("stand_wl"), community_id),
            (member_id, MemberStandingStatus::Active, next_seq, now, tx_hash),
        );

        next_seq
    }

    /// Quorum-gated standing suspension (increments monotonic standing sequence).
    pub fn suspend_member(
        env: Env,
        signers: Vec<Address>,
        community_id: String,
        member: Address,
        tx_hash: String,
    ) -> u64 {
        verify_operational_quorum(&env, &signers);
        let key = DataKey::Standing(community_id.clone(), member.clone());
        let existing: MemberStandingRecord = env
            .storage()
            .persistent()
            .get(&key)
            .expect("member record not found");
        let was_active = is_active_status(existing.status);
        let next_seq = existing.sequence + 1;
        let now = env.ledger().timestamp();

        let rec = MemberStandingRecord {
            status: MemberStandingStatus::Suspended,
            sequence: next_seq,
            updated_at: now,
            tx_hash,
            wallet_address: member.clone(),
        };
        env.storage().persistent().set(&key, &rec);
        bump_persistent_ttl(&env, &key);
        env.storage()
            .persistent()
            .remove(&DataKey::PaymentAttestation(community_id.clone(), member.clone()));
        update_count_delta(&env, &community_id, was_active, false);

        env.events().publish(
            (symbol_short!("standing"), community_id),
            (member, MemberStandingStatus::Suspended, next_seq, now),
        );

        next_seq
    }

    /// Quorum-gated standing expiration (increments monotonic standing sequence).
    pub fn expire_member(
        env: Env,
        signers: Vec<Address>,
        community_id: String,
        member: Address,
        tx_hash: String,
    ) -> u64 {
        verify_operational_quorum(&env, &signers);
        let key = DataKey::Standing(community_id.clone(), member.clone());
        let existing: MemberStandingRecord = env
            .storage()
            .persistent()
            .get(&key)
            .expect("member record not found");
        let was_active = is_active_status(existing.status);
        let next_seq = existing.sequence + 1;
        let now = env.ledger().timestamp();

        let rec = MemberStandingRecord {
            status: MemberStandingStatus::Expired,
            sequence: next_seq,
            updated_at: now,
            tx_hash,
            wallet_address: member.clone(),
        };
        env.storage().persistent().set(&key, &rec);
        bump_persistent_ttl(&env, &key);
        env.storage()
            .persistent()
            .remove(&DataKey::PaymentAttestation(community_id.clone(), member.clone()));
        update_count_delta(&env, &community_id, was_active, false);

        env.events().publish(
            (symbol_short!("standing"), community_id),
            (member, MemberStandingStatus::Expired, next_seq, now),
        );

        next_seq
    }

    /// Quorum-gated removal alias (marks member Expired via monotonic standing update).
    pub fn kick(
        env: Env,
        signers: Vec<Address>,
        community_id: String,
        member: Address,
    ) -> u64 {
        Self::expire_member(
            env.clone(),
            signers,
            community_id,
            member,
            String::from_str(&env, "kick"),
        )
    }

    /// Self-service voluntary departure (marks standing Suspended, preserves sequence monotonicity).
    pub fn leave(env: Env, community_id: String, member: Address) -> u64 {
        member.require_auth();
        let key = DataKey::Standing(community_id.clone(), member.clone());
        let existing: MemberStandingRecord = env
            .storage()
            .persistent()
            .get(&key)
            .expect("not a member");
        if !is_active_status(existing.status) {
            panic!("member is not currently active");
        }

        let next_seq = existing.sequence + 1;
        let now = env.ledger().timestamp();
        let rec = MemberStandingRecord {
            status: MemberStandingStatus::Suspended,
            sequence: next_seq,
            updated_at: now,
            tx_hash: String::from_str(&env, "self_leave"),
            wallet_address: member.clone(),
        };
        env.storage().persistent().set(&key, &rec);
        bump_persistent_ttl(&env, &key);
        env.storage()
            .persistent()
            .remove(&DataKey::PaymentAttestation(community_id.clone(), member.clone()));
        update_count_delta(&env, &community_id, true, false);

        env.events().publish(
            (symbol_short!("standing"), community_id),
            (member, MemberStandingStatus::Suspended, next_seq, now),
        );

        next_seq
    }

    /// Recover lost/compromised member wallet onto a new wallet with 72h outbound payout cooldown (C7).
    pub fn recover_member_wallet(
        env: Env,
        signers: Vec<Address>,
        community_id: String,
        old_member: Address,
        new_member: Address,
        tx_hash: String,
    ) -> u64 {
        if old_member == new_member {
            panic!("new_member must differ from old_member");
        }
        verify_operational_quorum(&env, &signers);

        let old_key = DataKey::Standing(community_id.clone(), old_member.clone());
        let old_rec: MemberStandingRecord = env
            .storage()
            .persistent()
            .get(&old_key)
            .expect("old member record not found");
        let old_was_active = is_active_status(old_rec.status);

        let new_key = DataKey::Standing(community_id.clone(), new_member.clone());
        let new_existing: Option<MemberStandingRecord> = env.storage().persistent().get(&new_key);
        let new_was_active = new_existing
            .as_ref()
            .map(|r| is_active_status(r.status))
            .unwrap_or(false);
        let new_prev_seq = new_existing.as_ref().map(|r| r.sequence).unwrap_or(0);

        let now = env.ledger().timestamp();
        let old_next_seq = old_rec.sequence + 1;
        let recovered_seq = if old_next_seq > new_prev_seq {
            old_next_seq + 1
        } else {
            new_prev_seq + 1
        };

        // Mark old wallet Expired
        let expired_old = MemberStandingRecord {
            status: MemberStandingStatus::Expired,
            sequence: old_next_seq,
            updated_at: now,
            tx_hash: tx_hash.clone(),
            wallet_address: old_member.clone(),
        };
        env.storage().persistent().set(&old_key, &expired_old);
        bump_persistent_ttl(&env, &old_key);

        // Activate recovered wallet with Recovered standing & 72h payout cooldown
        let recovered_new = MemberStandingRecord {
            status: MemberStandingStatus::Recovered,
            sequence: recovered_seq,
            updated_at: now,
            tx_hash: tx_hash.clone(),
            wallet_address: new_member.clone(),
        };
        env.storage().persistent().set(&new_key, &recovered_new);
        bump_persistent_ttl(&env, &new_key);

        let cooldown_key = DataKey::RecoveryCooldownUntil(community_id.clone(), new_member.clone());
        env.storage()
            .persistent()
            .set(&cooldown_key, &(now + RECOVERY_PAYOUT_COOLDOWN_SECS));
        bump_persistent_ttl(&env, &cooldown_key);

        if old_was_active && !new_was_active {
            // 1 replaced by 1 => net count unchanged
        } else if !old_was_active && !new_was_active {
            update_count_delta(&env, &community_id, false, true);
        } else if old_was_active && new_was_active {
            update_count_delta(&env, &community_id, true, false);
        }

        env.events().publish(
            (symbol_short!("standing"), community_id),
            (
                new_member,
                MemberStandingStatus::Recovered,
                recovered_seq,
                now,
                tx_hash,
            ),
        );

        recovered_seq
    }

    pub fn is_member(env: Env, community_id: String, member: Address) -> bool {
        let key = DataKey::Standing(community_id, member);
        bump_persistent_ttl(&env, &key);
        match env.storage().persistent().get::<DataKey, MemberStandingRecord>(&key) {
            Some(rec) => is_active_status(rec.status),
            None => false,
        }
    }

    pub fn get_standing(
        env: Env,
        community_id: String,
        member: Address,
    ) -> Option<MemberStandingRecord> {
        let key = DataKey::Standing(community_id, member);
        bump_persistent_ttl(&env, &key);
        env.storage().persistent().get(&key)
    }

    pub fn get_standing_sequence(env: Env, community_id: String, member: Address) -> u64 {
        let key = DataKey::Standing(community_id, member);
        bump_persistent_ttl(&env, &key);
        env.storage()
            .persistent()
            .get::<DataKey, MemberStandingRecord>(&key)
            .map(|r| r.sequence)
            .unwrap_or(0)
    }

    pub fn get_walletless_standing(
        env: Env,
        community_id: String,
        member_id: String,
    ) -> Option<WalletlessStandingRecord> {
        let key = DataKey::WalletlessStanding(community_id, member_id);
        bump_persistent_ttl(&env, &key);
        env.storage().persistent().get(&key)
    }

    pub fn is_in_recovery_cooldown(env: Env, community_id: String, member: Address) -> bool {
        let key = DataKey::RecoveryCooldownUntil(community_id, member);
        bump_persistent_ttl(&env, &key);
        match env.storage().persistent().get::<DataKey, u64>(&key) {
            Some(until) => env.ledger().timestamp() < until,
            None => false,
        }
    }

    pub fn member_count(env: Env, community_id: String) -> u32 {
        let key = DataKey::Count(community_id);
        bump_persistent_ttl(&env, &key);
        env.storage().persistent().get(&key).unwrap_or(0)
    }

    pub fn active_count(env: Env, community_id: String) -> u32 {
        Self::member_count(env, community_id)
    }

    pub fn get_active_epoch(env: Env) -> u64 {
        env.storage()
            .instance()
            .get(&DataKey::ActiveEpoch)
            .unwrap_or(0)
    }

    /// Record or update a member's Next-of-Kin commitment hash (Kenya DPA 2019 HMAC-SHA256).
    pub fn set_member_nok_commitment(
        env: Env,
        community_id: String,
        member: Address,
        nok_beneficiary_hmac: BytesN<32>,
        updated_at: u64,
    ) {
        member.require_auth();
        if !Self::is_member(env.clone(), community_id.clone(), member.clone()) {
            panic!("not a member");
        }

        let record = MemberNoKRecord {
            nok_beneficiary_hmac,
            updated_at,
        };

        let key = DataKey::MemberNoKCommitment(community_id.clone(), member.clone());
        env.storage().persistent().set(&key, &record);
        bump_persistent_ttl(&env, &key);

        let hb_key = DataKey::MemberHeartbeat(community_id.clone(), member.clone());
        env.storage().persistent().set(&hb_key, &updated_at);
        bump_persistent_ttl(&env, &hb_key);

        env.events()
            .publish((symbol_short!("nok_set"), community_id), member);
    }

    pub fn get_member_nok_commitment(
        env: Env,
        community_id: String,
        member: Address,
    ) -> Option<MemberNoKRecord> {
        let key = DataKey::MemberNoKCommitment(community_id, member);
        bump_persistent_ttl(&env, &key);
        env.storage().persistent().get(&key)
    }

    /// Record member activity heartbeat for UFAA dormancy tracking.
    pub fn record_member_activity_heartbeat(
        env: Env,
        community_id: String,
        member: Address,
        timestamp: u64,
    ) {
        member.require_auth();
        if !Self::is_member(env.clone(), community_id.clone(), member.clone()) {
            panic!("not a member");
        }

        let key = DataKey::MemberHeartbeat(community_id.clone(), member.clone());
        env.storage().persistent().set(&key, &timestamp);
        bump_persistent_ttl(&env, &key);

        env.events()
            .publish((symbol_short!("heartbeat"), community_id), (member, timestamp));
    }

    /// Quorum-gated relay activity heartbeat (replaces legacy single-admin heartbeat, C8).
    pub fn admin_record_member_heartbeat(
        env: Env,
        signers: Vec<Address>,
        community_id: String,
        member: Address,
        timestamp: u64,
    ) {
        verify_operational_quorum(&env, &signers);
        if !Self::is_member(env.clone(), community_id.clone(), member.clone()) {
            panic!("not a member");
        }

        let key = DataKey::MemberHeartbeat(community_id.clone(), member.clone());
        env.storage().persistent().set(&key, &timestamp);
        bump_persistent_ttl(&env, &key);

        env.events()
            .publish((symbol_short!("heartbeat"), community_id), (member, timestamp));
    }

    pub fn get_member_heartbeat(env: Env, community_id: String, member: Address) -> u64 {
        let key = DataKey::MemberHeartbeat(community_id, member);
        bump_persistent_ttl(&env, &key);
        env.storage()
            .persistent()
            .get::<DataKey, u64>(&key)
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use soroban_sdk::{
        testutils::{Address as _, Ledger},
        vec, Env,
    };

    struct MembershipHarness<'a> {
        env: Env,
        client: MembershipContractClient<'a>,
        founders: Vec<Address>,
        signers: Vec<Address>,
        community_id: String,
    }

    fn setup<'a>() -> MembershipHarness<'a> {
        let env = Env::default();
        env.mock_all_auths();
        let id = env.register(MembershipContract, ());
        let client = MembershipContractClient::new(&env, &id);
        let registry = Address::generate(&env);

        let f1 = Address::generate(&env);
        let f2 = Address::generate(&env);
        let f3 = Address::generate(&env);
        let s1 = Address::generate(&env);
        let s2 = Address::generate(&env);
        let s3 = Address::generate(&env);

        let founders = vec![&env, f1, f2, f3];
        let signers = vec![&env, s1, s2, s3];

        client.initialize_with_quorum(&registry, &founders, &2, &signers, &2);

        let community_id = String::from_str(&env, "chama-01");

        MembershipHarness {
            env,
            client,
            founders,
            signers,
            community_id,
        }
    }

    #[test]
    fn test_join_leave_count_and_monotonic_sequence() {
        let h = setup();
        let alice = Address::generate(&h.env);
        let seq1 = h.client.join(&h.community_id, &alice);
        assert_eq!(seq1, 1);
        assert!(h.client.is_member(&h.community_id, &alice));
        assert_eq!(h.client.member_count(&h.community_id), 1);

        let seq2 = h.client.leave(&h.community_id, &alice);
        assert_eq!(seq2, 2);
        assert!(!h.client.is_member(&h.community_id, &alice));
        assert_eq!(h.client.member_count(&h.community_id), 0);

        let quorum = vec![&h.env, h.signers.get(0).unwrap(), h.signers.get(1).unwrap()];
        let seq3 = h.client.join_with_quorum(
            &quorum,
            &h.community_id,
            &alice,
            &String::from_str(&h.env, "tx_rejoin"),
        );
        assert_eq!(seq3, 3);
        assert!(h.client.is_member(&h.community_id, &alice));
        assert_eq!(h.client.member_count(&h.community_id), 1);
    }

    #[test]
    #[should_panic(expected = "paid tier requires payment attestation before joining")]
    fn test_paid_tier_requires_payment_attestation() {
        let h = setup();
        let alice = Address::generate(&h.env);
        let quorum = vec![&h.env, h.signers.get(0).unwrap(), h.signers.get(1).unwrap()];

        h.client
            .set_payment_required(&quorum, &h.community_id, &true);
        h.client.join(&h.community_id, &alice);
    }

    #[test]
    fn test_paid_tier_with_quorum_attestation_and_kick() {
        let h = setup();
        let alice = Address::generate(&h.env);
        let quorum = vec![&h.env, h.signers.get(0).unwrap(), h.signers.get(2).unwrap()];

        h.client
            .set_payment_required(&quorum, &h.community_id, &true);
        h.client.attest_payment(&quorum, &h.community_id, &alice);
        assert!(h.client.has_payment_attestation(&h.community_id, &alice));

        let seq1 = h.client.join(&h.community_id, &alice);
        assert_eq!(seq1, 1);
        assert!(h.client.is_member(&h.community_id, &alice));

        let seq2 = h.client.kick(&quorum, &h.community_id, &alice);
        assert_eq!(seq2, 2);
        assert!(!h.client.is_member(&h.community_id, &alice));
        assert_eq!(h.client.member_count(&h.community_id), 0);
        assert_eq!(
            h.client.get_standing(&h.community_id, &alice).unwrap().status,
            MemberStandingStatus::Expired
        );
    }

    #[test]
    #[should_panic(expected = "insufficient operational signers")]
    fn test_single_signer_cannot_admin_join_or_attest() {
        let h = setup();
        let alice = Address::generate(&h.env);
        let single = vec![&h.env, h.signers.get(0).unwrap()];
        h.client.admin_join(
            &single,
            &h.community_id,
            &alice,
            &String::from_str(&h.env, "mpesa:single"),
        );
    }

    #[test]
    fn test_walletless_standing_and_suspend_recover_cooldown() {
        let h = setup();
        let quorum = vec![&h.env, h.signers.get(0).unwrap(), h.signers.get(1).unwrap()];
        let wl_id = String::from_str(&h.env, "mem_ussd_001");

        let wl_seq = h.client.join_walletless_with_quorum(
            &quorum,
            &h.community_id,
            &wl_id,
            &String::from_str(&h.env, "mpesa:ussd_01"),
        );
        assert_eq!(wl_seq, 1);
        assert_eq!(h.client.member_count(&h.community_id), 1);

        let old_wallet = Address::generate(&h.env);
        let new_wallet = Address::generate(&h.env);
        h.env.ledger().with_mut(|li| {
            li.timestamp = 500_000;
        });

        let join_seq = h.client.admin_join(
            &quorum,
            &h.community_id,
            &old_wallet,
            &String::from_str(&h.env, "kotani:w1"),
        );
        assert_eq!(join_seq, 1);
        assert_eq!(h.client.member_count(&h.community_id), 2);

        let susp_seq = h.client.suspend_member(
            &quorum,
            &h.community_id,
            &old_wallet,
            &String::from_str(&h.env, "arrears_30d"),
        );
        assert_eq!(susp_seq, 2);
        assert!(!h.client.is_member(&h.community_id, &old_wallet));
        assert_eq!(h.client.member_count(&h.community_id), 1);

        let rec_seq = h.client.recover_member_wallet(
            &quorum,
            &h.community_id,
            &old_wallet,
            &new_wallet,
            &String::from_str(&h.env, "recovery:001"),
        );
        assert!(rec_seq >= 4);
        assert!(!h.client.is_member(&h.community_id, &old_wallet));
        assert!(h.client.is_member(&h.community_id, &new_wallet));
        assert_eq!(h.client.member_count(&h.community_id), 2);
        assert!(h.client.is_in_recovery_cooldown(&h.community_id, &new_wallet));

        h.env.ledger().with_mut(|li| {
            li.timestamp = 500_000 + RECOVERY_PAYOUT_COOLDOWN_SECS;
        });
        assert!(!h.client.is_in_recovery_cooldown(&h.community_id, &new_wallet));
    }

    #[test]
    fn test_member_nok_commitment_and_quorum_heartbeat() {
        let h = setup();
        let alice = Address::generate(&h.env);
        let quorum = vec![&h.env, h.signers.get(0).unwrap(), h.signers.get(1).unwrap()];
        h.client.admin_join(
            &quorum,
            &h.community_id,
            &alice,
            &String::from_str(&h.env, "paystack:nok_01"),
        );

        let hmac_bytes = BytesN::from_array(&h.env, &[0xAB; 32]);
        h.client
            .set_member_nok_commitment(&h.community_id, &alice, &hmac_bytes, &1_700_000_000);
        let nok = h
            .client
            .get_member_nok_commitment(&h.community_id, &alice)
            .unwrap();
        assert_eq!(nok.nok_beneficiary_hmac, hmac_bytes);

        h.client
            .admin_record_member_heartbeat(&quorum, &h.community_id, &alice, &1_700_500_000);
        assert_eq!(
            h.client.get_member_heartbeat(&h.community_id, &alice),
            1_700_500_000
        );
    }

    #[test]
    fn test_founder_rotate_signer_set_and_new_quorum() {
        let h = setup();
        let founder_quorum = vec![&h.env, h.founders.get(0).unwrap(), h.founders.get(1).unwrap()];
        let s4 = Address::generate(&h.env);
        let s5 = Address::generate(&h.env);
        let new_signers = vec![&h.env, s4.clone(), s5.clone()];

        h.client
            .rotate_signer_set(&founder_quorum, &2, &new_signers, &2);
        assert_eq!(h.client.get_active_epoch(), 2);

        let bob = Address::generate(&h.env);
        let seq = h.client.join_with_quorum(
            &vec![&h.env, s4, s5],
            &h.community_id,
            &bob,
            &String::from_str(&h.env, "paystack:epoch2"),
        );
        assert_eq!(seq, 1);
        assert!(h.client.is_member(&h.community_id, &bob));
    }

    #[test]
    #[should_panic(expected = "reinstatement requires quorum approval")]
    fn test_kicked_or_suspended_member_cannot_self_reinstate_via_join() {
        let h = setup();
        let alice = Address::generate(&h.env);
        let quorum = vec![&h.env, h.signers.get(0).unwrap(), h.signers.get(1).unwrap()];

        h.client
            .set_payment_required(&quorum, &h.community_id, &true);
        h.client.attest_payment(&quorum, &h.community_id, &alice);
        let seq1 = h.client.join(&h.community_id, &alice);
        assert_eq!(seq1, 1);

        let seq2 = h.client.kick(&quorum, &h.community_id, &alice);
        assert_eq!(seq2, 2);
        assert!(!h.client.has_payment_attestation(&h.community_id, &alice));

        // Even after a subsequent payment attestation, kicked/suspended members cannot bypass quorum via join()
        h.client.attest_payment(&quorum, &h.community_id, &alice);
        h.client.join(&h.community_id, &alice);
    }

    #[test]
    #[should_panic(expected = "reinstatement requires quorum approval")]
    fn test_left_member_cannot_self_reinstate_via_join() {
        let h = setup();
        let alice = Address::generate(&h.env);
        h.client.join(&h.community_id, &alice);
        h.client.leave(&h.community_id, &alice);
        h.client.join(&h.community_id, &alice);
    }

    #[test]
    #[should_panic(expected = "replacement founder cannot be an operational signer")]
    fn test_founder_recovery_rejects_operational_signer_in_membership() {
        let h = setup();
        let lost = h.founders.get(0).unwrap();
        let remaining = vec![&h.env, h.founders.get(1).unwrap(), h.founders.get(2).unwrap()];
        let active_op_signer = h.signers.get(0).unwrap();
        h.client
            .propose_founder_recovery(&remaining, &lost, &active_op_signer);
    }
}
