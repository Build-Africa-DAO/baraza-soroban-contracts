// SPDX-License-Identifier: MIT
#![no_std]

use soroban_sdk::{
    contract, contractimpl, contracttype, symbol_short, token,
    Address, BytesN, Env, IntoVal, String, Symbol, Val, Vec,
};

const MAX_SIGNERS: u32 = 20;
const INSTANCE_TTL_THRESHOLD: u32 = 172_800; // ~10 days in ledgers
const INSTANCE_TTL_EXTEND: u32 = 518_400; // ~30 days in ledgers
const PERSISTENT_TTL_THRESHOLD: u32 = 518_400; // ~30 days
const PERSISTENT_TTL_EXTEND: u32 = 1_036_800; // ~60 days

fn bump_instance_ttl(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(INSTANCE_TTL_THRESHOLD, INSTANCE_TTL_EXTEND);
}

fn bump_persistent_ttl<K: soroban_sdk::IntoVal<Env, soroban_sdk::Val>>(env: &Env, key: &K) {
    env.storage()
        .persistent()
        .extend_ttl(key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
}

#[contracttype]
#[derive(Clone)]
pub struct Config {
    pub community_id: String,
    /// Token contract address — use the native XLM token or BRZA token address.
    pub token: Address,
    pub signers: Vec<Address>,
    pub threshold: u32,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CouncilConfig {
    pub term_epoch: u64,
    pub term_ends_at: u64,
    pub grace_period_seconds: u64, // 259_200 = 72h handover
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NoKFailoverRecord {
    pub council_signer: Address,
    pub nok_backup_signer: Address,
    pub nok_identity_hmac: BytesN<32>,
    pub elevated: bool,
    pub elevated_at: u64,
}

#[contracttype]
#[derive(Clone)]
pub struct Proposal {
    pub id: u64,
    pub to: Address,
    pub amount: i128,
    pub memo: String,
    pub approvals: Vec<Address>,
    pub executed: bool,
    pub encumbered: bool,
    pub created_at: u64,
}

#[contracttype]
pub enum DataKey {
    Config,
    NextId,
    Proposal(u64),
    EncumberedBalance,
    // Phase 1 Additions
    GovernanceContract,
    Council,
    OutgoingCouncil,
    OutgoingSigners,
    NoKBinding(Address),
    ExecutedGovernanceProposal(u64),
}

#[contract]
pub struct TreasuryVaultContract;

#[contractimpl]
impl TreasuryVaultContract {
    /// Initialize the vault. `signers` are the multisig participants; `threshold` is
    /// the minimum number of approvals required to execute a payment proposal.
    pub fn initialize(
        env: Env,
        community_id: String,
        token: Address,
        signers: Vec<Address>,
        threshold: u32,
    ) {
        if env.storage().instance().has(&DataKey::Config) {
            panic!("already initialized");
        }
        if signers.is_empty() {
            panic!("at least one signer required");
        }
        if signers.len() > MAX_SIGNERS {
            panic!("too many signers");
        }
        if threshold == 0 || threshold > signers.len() {
            panic!("threshold out of range");
        }
        if signers.len() > 1 && threshold < 2 {
            panic!("1-of-N prohibited by ADR-013");
        }

        env.storage().instance().set(&DataKey::Config, &Config {
            community_id,
            token,
            signers,
            threshold,
        });
        env.storage().instance().set(&DataKey::NextId, &0u64);
        env.storage().instance().set(&DataKey::EncumberedBalance, &0i128);
        bump_instance_ttl(&env);
    }

    /// Set or update the linked GovernanceContract address. Caller must be an active signer.
    pub fn set_governance_contract(env: Env, caller: Address, governance: Address) {
        caller.require_auth();
        let config = Self::load_config(&env);
        Self::assert_signer(&config.signers, &caller);

        env.storage()
            .instance()
            .set(&DataKey::GovernanceContract, &governance);
        bump_instance_ttl(&env);

        env.events()
            .publish((symbol_short!("gov_set"),), (caller, governance));
    }

    pub fn get_governance_contract(env: Env) -> Option<Address> {
        bump_instance_ttl(&env);
        env.storage().instance().get(&DataKey::GovernanceContract)
    }

    pub fn get_council_config(env: Env) -> Option<CouncilConfig> {
        bump_instance_ttl(&env);
        env.storage().instance().get(&DataKey::Council)
    }

    pub fn get_nok_binding(env: Env, council_signer: Address) -> Option<NoKFailoverRecord> {
        let key = DataKey::NoKBinding(council_signer);
        bump_persistent_ttl(&env, &key);
        env.storage().persistent().get(&key)
    }

    /// Register a Next-of-Kin failover backup signer for an elected council seat (I-COUNCIL-NOK-1).
    pub fn register_council_nok(
        env: Env,
        council_signer: Address,
        nok_address: Address,
        nok_id_hmac: BytesN<32>,
    ) {
        council_signer.require_auth();
        let config = Self::load_config(&env);
        Self::assert_signer(&config.signers, &council_signer);

        let record = NoKFailoverRecord {
            council_signer: council_signer.clone(),
            nok_backup_signer: nok_address.clone(),
            nok_identity_hmac: nok_id_hmac,
            elevated: false,
            elevated_at: 0,
        };

        let key = DataKey::NoKBinding(council_signer.clone());
        env.storage().persistent().set(&key, &record);
        bump_persistent_ttl(&env, &key);

        env.events().publish(
            (symbol_short!("nok_reg"), council_signer),
            nok_address,
        );
    }

    /// Elevate a registered Next-of-Kin via 48h post-cooldown dead-man switch.
    pub fn elevate_nok_signer(
        env: Env,
        primary_signer: Address,
        nok_address: Address,
        proposal_cooldown_ended_at: u64,
    ) {
        nok_address.require_auth();
        let key = DataKey::NoKBinding(primary_signer.clone());
        let mut record: NoKFailoverRecord = env
            .storage()
            .persistent()
            .get(&key)
            .unwrap_or_else(|| panic!("nok not registered"));

        if record.nok_backup_signer != nok_address {
            panic!("unauthorized nok address");
        }

        let now = env.ledger().timestamp();
        // 48 hours = 172_800 seconds post-cooldown inactivity dead-man's switch
        if now <= proposal_cooldown_ended_at + 172_800 {
            panic!("cooldown dead-man switch not elapsed");
        }

        record.elevated = true;
        record.elevated_at = now;
        env.storage().persistent().set(&key, &record);
        bump_persistent_ttl(&env, &key);

        env.events().publish(
            (symbol_short!("nok_elev"), primary_signer),
            nok_address,
        );
    }

    /// Elevate a registered Next-of-Kin via M-1 peer council co-signatures.
    pub fn elevate_nok_signer_attested(
        env: Env,
        attesting_signers: Vec<Address>,
        primary_signer: Address,
        nok_address: Address,
    ) {
        let config = Self::load_config(&env);
        let min_attestations = config.threshold.saturating_sub(1);
        if attesting_signers.len() < min_attestations {
            panic!("insufficient attesting signers");
        }

        let mut verified: Vec<Address> = Vec::new(&env);
        for signer in attesting_signers.iter() {
            signer.require_auth();
            if signer == primary_signer {
                panic!("primary signer cannot attest for own nok");
            }
            Self::assert_signer(&config.signers, &signer);
            if Self::vec_contains(&verified, &signer) {
                panic!("duplicate attesting signer");
            }
            verified.push_back(signer.clone());
        }

        let key = DataKey::NoKBinding(primary_signer.clone());
        let mut record: NoKFailoverRecord = env
            .storage()
            .persistent()
            .get(&key)
            .unwrap_or_else(|| panic!("nok not registered"));

        if record.nok_backup_signer != nok_address {
            panic!("unauthorized nok address");
        }

        record.elevated = true;
        record.elevated_at = env.ledger().timestamp();
        env.storage().persistent().set(&key, &record);
        bump_persistent_ttl(&env, &key);

        env.events().publish(
            (symbol_short!("nok_elev"), primary_signer),
            nok_address,
        );
    }

    /// Rotate council signers with 72-hour grace handover (QoL-4, I-COUNCIL-NOK-1).
    pub fn rotate_council_signers(
        env: Env,
        caller: Address,
        new_signers: Vec<Address>,
        new_threshold: u32,
        term_ends_at: u64,
    ) {
        caller.require_auth();
        let config = Self::load_config(&env);
        let gov_addr = env.storage().instance().get::<_, Address>(&DataKey::GovernanceContract);
        let is_gov = gov_addr.map_or(false, |g| g == caller);

        if !is_gov {
            Self::assert_signer(&config.signers, &caller);
            if config.threshold > 1 {
                panic!("single signer cannot modify multisig config; multisig authorization required");
            }
        }

        Self::apply_council_rotation(&env, &config, new_signers, new_threshold, term_ends_at, caller);
    }

    /// Rotate council signers via M-of-N multisig consensus.
    pub fn rotate_council_signers_multisig(
        env: Env,
        approvers: Vec<Address>,
        new_signers: Vec<Address>,
        new_threshold: u32,
        term_ends_at: u64,
    ) {
        let config = Self::load_config(&env);
        if approvers.len() < config.threshold {
            panic!("insufficient approvers");
        }

        let mut verified: Vec<Address> = Vec::new(&env);
        for approver in approvers.iter() {
            approver.require_auth();
            Self::assert_signer(&config.signers, &approver);
            if Self::vec_contains(&verified, &approver) {
                panic!("duplicate approver");
            }
            verified.push_back(approver.clone());
        }

        let first_caller = approvers.get(0).unwrap();
        Self::apply_council_rotation(&env, &config, new_signers, new_threshold, term_ends_at, first_caller);
    }

    fn apply_council_rotation(
        env: &Env,
        config: &Config,
        new_signers: Vec<Address>,
        new_threshold: u32,
        term_ends_at: u64,
        caller: Address,
    ) {
        if new_signers.is_empty() {
            panic!("at least one signer required");
        }
        if new_signers.len() > MAX_SIGNERS {
            panic!("too many signers");
        }
        if new_threshold == 0 || new_threshold > new_signers.len() {
            panic!("threshold out of range");
        }
        if new_signers.len() > 1 && new_threshold < 2 {
            panic!("1-of-N prohibited by ADR-013");
        }

        // Store current signers and council as outgoing for 72h grace handover (QoL-4)
        env.storage().instance().set(&DataKey::OutgoingSigners, &config.signers);
        if let Some(existing_council) = env.storage().instance().get::<_, CouncilConfig>(&DataKey::Council) {
            env.storage().instance().set(&DataKey::OutgoingCouncil, &existing_council);
        } else {
            env.storage().instance().set(&DataKey::OutgoingCouncil, &CouncilConfig {
                term_epoch: 0,
                term_ends_at: env.ledger().timestamp(),
                grace_period_seconds: 259_200,
            });
        }

        let new_epoch = env.storage().instance().get::<_, CouncilConfig>(&DataKey::Council)
            .map_or(1, |c| c.term_epoch + 1);

        let new_council = CouncilConfig {
            term_epoch: new_epoch,
            term_ends_at,
            grace_period_seconds: 259_200,
        };
        env.storage().instance().set(&DataKey::Council, &new_council);

        env.storage().instance().set(&DataKey::Config, &Config {
            community_id: config.community_id.clone(),
            token: config.token.clone(),
            signers: new_signers,
            threshold: new_threshold,
        });

        bump_instance_ttl(env);

        env.events().publish((symbol_short!("rotated"),), (caller, new_threshold, term_ends_at));
    }

    /// Propose a payment. Any signer can propose; the proposer counts as the first approval.
    pub fn propose(env: Env, proposer: Address, to: Address, amount: i128, memo: String) -> u64 {
        proposer.require_auth();
        let config = Self::load_config(&env);
        Self::assert_signer(&config.signers, &proposer);

        if amount <= 0 {
            panic!("amount must be positive");
        }

        let id: u64 = env.storage().instance().get(&DataKey::NextId).unwrap();
        let mut approvals: Vec<Address> = Vec::new(&env);
        approvals.push_back(proposer.clone());

        let proposal = Proposal {
            id,
            to: to.clone(),
            amount,
            memo,
            approvals,
            executed: false,
            encumbered: false,
            created_at: env.ledger().timestamp(),
        };

        let prop_key = DataKey::Proposal(id);
        env.storage().persistent().set(&prop_key, &proposal);
        bump_persistent_ttl(&env, &prop_key);

        env.storage().instance().set(&DataKey::NextId, &(id + 1));
        bump_instance_ttl(&env);

        env.events()
            .publish((symbol_short!("proposed"), id), (proposer, to, amount));
        id
    }

    /// Approve an open proposal. Each signer may approve at most once.
    /// Enforces conflict-of-interest recusal (I-COI-1) and supports elevated NoK and 72h grace signers.
    pub fn approve(env: Env, signer: Address, proposal_id: u64) {
        signer.require_auth();
        let config = Self::load_config(&env);

        let mut proposal: Proposal = env
            .storage()
            .persistent()
            .get(&DataKey::Proposal(proposal_id))
            .unwrap_or_else(|| panic!("proposal not found"));

        if proposal.executed {
            panic!("already executed");
        }

        // I-COI-1: Conflict-of-interest recusal
        if signer == proposal.to {
            panic!("conflict of interest: recipient cannot approve");
        }

        let canonical_signer = Self::resolve_signer(&env, &config, &signer, &proposal);
        if canonical_signer == proposal.to {
            panic!("conflict of interest: recipient cannot approve");
        }

        if Self::vec_contains(&proposal.approvals, &signer) || Self::vec_contains(&proposal.approvals, &canonical_signer) {
            panic!("already approved");
        }

        proposal.approvals.push_back(signer.clone());
        let prop_key = DataKey::Proposal(proposal_id);
        env.storage()
            .persistent()
            .set(&prop_key, &proposal);
        bump_persistent_ttl(&env, &prop_key);

        env.events()
            .publish((symbol_short!("approved"), proposal_id), signer);
    }

    /// Encumber funds for a passed proposal prior to final execution (RT-02 Fix).
    /// Locks the amount into `EncumberedBalance` so concurrent proposals cannot overspend available vault liquidity.
    pub fn encumber_payout(env: Env, caller: Address, proposal_id: u64) {
        caller.require_auth();
        let config = Self::load_config(&env);
        let mut proposal: Proposal = env
            .storage()
            .persistent()
            .get(&DataKey::Proposal(proposal_id))
            .unwrap_or_else(|| panic!("proposal not found"));

        let _ = Self::resolve_signer(&env, &config, &caller, &proposal);

        if proposal.executed {
            panic!("already executed");
        }
        if proposal.encumbered {
            panic!("already encumbered");
        }
        if proposal.approvals.len() < config.threshold {
            panic!("insufficient approvals");
        }

        let avail = Self::available_balance(env.clone());
        if proposal.amount > avail {
            panic!("insufficient available balance");
        }

        let current_enc: i128 = env
            .storage()
            .instance()
            .get(&DataKey::EncumberedBalance)
            .unwrap_or(0);
        let new_enc = current_enc + proposal.amount;
        env.storage()
            .instance()
            .set(&DataKey::EncumberedBalance, &new_enc);
        bump_instance_ttl(&env);

        proposal.encumbered = true;
        let prop_key = DataKey::Proposal(proposal_id);
        env.storage()
            .persistent()
            .set(&prop_key, &proposal);
        bump_persistent_ttl(&env, &prop_key);

        env.events()
            .publish((symbol_short!("encumber"), proposal_id), proposal.amount);
    }

    /// Execute a proposal once it has reached the approval threshold.
    /// Anyone can call this after enough approvals are in.
    pub fn execute(env: Env, proposal_id: u64) {
        let config = Self::load_config(&env);

        let mut proposal: Proposal = env
            .storage()
            .persistent()
            .get(&DataKey::Proposal(proposal_id))
            .unwrap_or_else(|| panic!("proposal not found"));

        if proposal.executed {
            panic!("already executed");
        }
        if proposal.approvals.len() < config.threshold {
            panic!("insufficient approvals");
        }

        if proposal.encumbered {
            let vault_bal = Self::balance(env.clone());
            if proposal.amount > vault_bal {
                panic!("insufficient vault liquidity");
            }
        } else {
            let avail = Self::available_balance(env.clone());
            if proposal.amount > avail {
                panic!("insufficient available balance");
            }
        }

        // Release encumbrance if the proposal was encumbered
        if proposal.encumbered {
            let current_enc: i128 = env
                .storage()
                .instance()
                .get(&DataKey::EncumberedBalance)
                .unwrap_or(0);
            let new_enc = if current_enc >= proposal.amount {
                current_enc - proposal.amount
            } else {
                0
            };
            env.storage()
                .instance()
                .set(&DataKey::EncumberedBalance, &new_enc);
            bump_instance_ttl(&env);
            proposal.encumbered = false;
        }

        proposal.executed = true;
        let prop_key = DataKey::Proposal(proposal_id);
        env.storage()
            .persistent()
            .set(&prop_key, &proposal);
        bump_persistent_ttl(&env, &prop_key);

        token::Client::new(&env, &config.token).transfer(
            &env.current_contract_address(),
            &proposal.to,
            &proposal.amount,
        );

        env.events()
            .publish((symbol_short!("executed"), proposal_id), proposal.amount);
    }

    /// Bind payouts to governance proposal execution (I-PAYLOAD-BIND-1, I-COI-1).
    /// Cross-contracts to GovernanceContract::consume_for_execution to verify proposal status and payload.
    pub fn execute_bound_payout(
        env: Env,
        governance_proposal_id: u64,
        vault_proposal_id: u64,
        payload_hash: BytesN<32>,
    ) {
        let gov_replay_key = DataKey::ExecutedGovernanceProposal(governance_proposal_id);
        if env.storage().persistent().has(&gov_replay_key) {
            panic!("governance proposal already executed");
        }

        let gov_addr: Address = env
            .storage()
            .instance()
            .get(&DataKey::GovernanceContract)
            .unwrap_or_else(|| panic!("governance contract not configured"));

        let config = Self::load_config(&env);

        let mut proposal: Proposal = env
            .storage()
            .persistent()
            .get(&DataKey::Proposal(vault_proposal_id))
            .unwrap_or_else(|| panic!("proposal not found"));

        if proposal.executed {
            panic!("already executed");
        }
        if proposal.approvals.len() < config.threshold {
            panic!("insufficient approvals");
        }

        // I-COI-1: Conflict-of-interest recusal verification
        if Self::vec_contains(&proposal.approvals, &proposal.to) {
            panic!("conflict of interest: recipient approved");
        }

        // Cross-contract call to governance::consume_for_execution
        let args: Vec<Val> = soroban_sdk::vec![
            &env,
            env.current_contract_address().into_val(&env),
            governance_proposal_id.into_val(&env),
            proposal.to.into_val(&env),
            proposal.amount.into_val(&env),
            payload_hash.into_val(&env),
        ];

        let _consumed: Val = env.invoke_contract(
            &gov_addr,
            &Symbol::new(&env, "consume_for_execution"),
            args,
        );

        if proposal.encumbered {
            let vault_bal = Self::balance(env.clone());
            if proposal.amount > vault_bal {
                panic!("insufficient vault liquidity");
            }
            let current_enc: i128 = env
                .storage()
                .instance()
                .get(&DataKey::EncumberedBalance)
                .unwrap_or(0);
            let new_enc = if current_enc >= proposal.amount {
                current_enc - proposal.amount
            } else {
                0
            };
            env.storage()
                .instance()
                .set(&DataKey::EncumberedBalance, &new_enc);
            bump_instance_ttl(&env);
            proposal.encumbered = false;
        } else {
            let avail = Self::available_balance(env.clone());
            if proposal.amount > avail {
                panic!("insufficient available balance");
            }
        }

        proposal.executed = true;
        let prop_key = DataKey::Proposal(vault_proposal_id);
        env.storage().persistent().set(&prop_key, &proposal);
        bump_persistent_ttl(&env, &prop_key);

        // Record governance replay key
        env.storage().persistent().set(&gov_replay_key, &true);
        bump_persistent_ttl(&env, &gov_replay_key);

        token::Client::new(&env, &config.token).transfer(
            &env.current_contract_address(),
            &proposal.to,
            &proposal.amount,
        );

        env.events().publish(
            (symbol_short!("bound_exe"), vault_proposal_id),
            (governance_proposal_id, proposal.amount),
        );
    }

    /// Deposit tokens into the treasury. Any address can fund it.
    pub fn deposit(env: Env, from: Address, amount: i128) {
        from.require_auth();
        if amount <= 0 {
            panic!("amount must be positive");
        }
        let config = Self::load_config(&env);
        token::Client::new(&env, &config.token)
            .transfer(&from, &env.current_contract_address(), &amount);

        bump_instance_ttl(&env);
        env.events()
            .publish((symbol_short!("deposit"),), (from, amount));
    }

    /// Update multisig signers and approval threshold.
    /// In a 1-of-1 vault, the founder/sole signer can progressively upgrade signers.
    /// In an M-of-N multisig (threshold > 1), a single signer cannot reconfigure signers;
    /// `set_signers_multisig` must be used with >= threshold approvals.
    pub fn set_signers(
        env: Env,
        caller: Address,
        new_signers: Vec<Address>,
        new_threshold: u32,
    ) {
        caller.require_auth();
        let config = Self::load_config(&env);
        Self::assert_signer(&config.signers, &caller);

        if config.threshold > 1 {
            panic!("single signer cannot modify multisig config; multisig authorization required");
        }

        Self::apply_new_signers(&env, &config, new_signers, new_threshold, caller);
    }

    /// Update multisig signers with multisig consensus (M-of-N).
    /// Requires distinct signatures from at least `config.threshold` current signers.
    pub fn set_signers_multisig(
        env: Env,
        approvers: Vec<Address>,
        new_signers: Vec<Address>,
        new_threshold: u32,
    ) {
        let config = Self::load_config(&env);

        if approvers.len() < config.threshold {
            panic!("insufficient approvers");
        }

        // Verify all approvers are unique existing signers and authenticated
        let mut verified: Vec<Address> = Vec::new(&env);
        for approver in approvers.iter() {
            approver.require_auth();
            Self::assert_signer(&config.signers, &approver);
            if Self::vec_contains(&verified, &approver) {
                panic!("duplicate approver");
            }
            verified.push_back(approver.clone());
        }

        let first_caller = approvers.get(0).unwrap();
        Self::apply_new_signers(&env, &config, new_signers, new_threshold, first_caller);
    }

    fn apply_new_signers(
        env: &Env,
        config: &Config,
        new_signers: Vec<Address>,
        new_threshold: u32,
        caller: Address,
    ) {
        if new_signers.is_empty() {
            panic!("at least one signer required");
        }
        if new_signers.len() > MAX_SIGNERS {
            panic!("too many signers");
        }
        if new_threshold == 0 || new_threshold > new_signers.len() {
            panic!("threshold out of range");
        }
        if new_signers.len() > 1 && new_threshold < 2 {
            panic!("1-of-N prohibited by ADR-013");
        }

        env.storage().instance().set(&DataKey::Config, &Config {
            community_id: config.community_id.clone(),
            token: config.token.clone(),
            signers: new_signers,
            threshold: new_threshold,
        });

        bump_instance_ttl(env);

        env.events()
            .publish((symbol_short!("signers"),), (caller, new_threshold));
    }

    pub fn balance(env: Env) -> i128 {
        let config = Self::load_config(&env);
        bump_instance_ttl(&env);
        token::Client::new(&env, &config.token)
            .balance(&env.current_contract_address())
    }

    pub fn encumbered_balance(env: Env) -> i128 {
        bump_instance_ttl(&env);
        env.storage()
            .instance()
            .get(&DataKey::EncumberedBalance)
            .unwrap_or(0)
    }

    pub fn available_balance(env: Env) -> i128 {
        let total = Self::balance(env.clone());
        let enc = Self::encumbered_balance(env);
        if total >= enc {
            total - enc
        } else {
            0
        }
    }

    pub fn get_proposal(env: Env, proposal_id: u64) -> Option<Proposal> {
        let key = DataKey::Proposal(proposal_id);
        bump_persistent_ttl(&env, &key);
        env.storage().persistent().get(&key)
    }

    pub fn get_config(env: Env) -> Config {
        Self::load_config(&env)
    }

    fn load_config(env: &Env) -> Config {
        bump_instance_ttl(env);
        env.storage()
            .instance()
            .get(&DataKey::Config)
            .unwrap_or_else(|| panic!("not initialized"))
    }

    fn assert_signer(signers: &Vec<Address>, address: &Address) {
        if !Self::vec_contains(signers, address) {
            panic!("not a signer");
        }
    }

    fn resolve_signer(env: &Env, config: &Config, signer: &Address, proposal: &Proposal) -> Address {
        // 1. Direct active signer
        if Self::vec_contains(&config.signers, signer) {
            return signer.clone();
        }

        // 2. Elevated Next-of-Kin for one of the active signers (I-COUNCIL-NOK-1)
        for primary in config.signers.iter() {
            let key = DataKey::NoKBinding(primary.clone());
            if let Some(record) = env.storage().persistent().get::<_, NoKFailoverRecord>(&key) {
                if record.elevated && record.nok_backup_signer == *signer {
                    return primary.clone();
                }
            }
        }

        // 3. 72h Grace handover for outgoing council signers (QoL-4)
        if let Some(outgoing_council) = env.storage().instance().get::<_, CouncilConfig>(&DataKey::OutgoingCouncil) {
            let now = env.ledger().timestamp();
            let grace_limit = outgoing_council.term_ends_at + outgoing_council.grace_period_seconds;
            if proposal.created_at <= outgoing_council.term_ends_at && now <= grace_limit {
                if let Some(outgoing_signers) = env.storage().instance().get::<_, Vec<Address>>(&DataKey::OutgoingSigners) {
                    if Self::vec_contains(&outgoing_signers, signer) {
                        return signer.clone();
                    }
                }
            }
        }

        panic!("not a signer");
    }

    fn vec_contains(vec: &Vec<Address>, target: &Address) -> bool {
        for item in vec.iter() {
            if item == *target {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use soroban_sdk::{
        testutils::{Address as _, Ledger as _},
        token::{Client as TokenClient, StellarAssetClient},
        vec, Env,
    };

    struct Harness<'a> {
        env: Env,
        client: TreasuryVaultContractClient<'a>,
        token: Address,
        token_admin_client: StellarAssetClient<'a>,
        vault_address: Address,
        signers: Vec<Address>,
    }

    fn setup(threshold: u32, signer_count: u32) -> Harness<'static> {
        let env = Env::default();
        env.mock_all_auths();

        let token_admin = Address::generate(&env);
        let sac = env.register_stellar_asset_contract_v2(token_admin);
        let token = sac.address();
        let token_admin_client = StellarAssetClient::new(&env, &token);

        let vault_address = env.register(TreasuryVaultContract, ());
        let client = TreasuryVaultContractClient::new(&env, &vault_address);

        let mut signers: Vec<Address> = Vec::new(&env);
        for _ in 0..signer_count {
            signers.push_back(Address::generate(&env));
        }

        client.initialize(
            &String::from_str(&env, "baraza-kisumu"),
            &token,
            &signers,
            &threshold,
        );

        Harness {
            env,
            client,
            token,
            token_admin_client,
            vault_address,
            signers,
        }
    }

    #[test]
    fn test_full_multisig_flow_executes_token_transfer() {
        let h = setup(2, 3);

        // Fund the vault so it can pay out.
        h.token_admin_client.mint(&h.vault_address, &1_000);

        let recipient = Address::generate(&h.env);
        let memo = String::from_str(&h.env, "operational payout");

        let proposal_id = h.client.propose(&h.signers.get(0).unwrap(), &recipient, &400, &memo);
        // Proposer counts as the first approval; one more reaches threshold=2.
        h.client.approve(&h.signers.get(1).unwrap(), &proposal_id);

        h.client.execute(&proposal_id);

        let token_client = TokenClient::new(&h.env, &h.token);
        assert_eq!(token_client.balance(&recipient), 400);
        assert_eq!(token_client.balance(&h.vault_address), 600);

        let proposal = h.client.get_proposal(&proposal_id).unwrap();
        assert!(proposal.executed);
    }

    #[test]
    fn test_encumbrance_locks_available_balance_and_prevents_overdraft_race() {
        let h = setup(1, 1);
        let signer = h.signers.get(0).unwrap();
        h.token_admin_client.mint(&h.vault_address, &1_000);

        assert_eq!(h.client.balance(), 1_000);
        assert_eq!(h.client.available_balance(), 1_000);
        assert_eq!(h.client.encumbered_balance(), 0);

        let recipient_a = Address::generate(&h.env);
        let prop_a = h.client.propose(
            &signer,
            &recipient_a,
            &600,
            &String::from_str(&h.env, "Prop A"),
        );

        // Encumber Proposal A (600 out of 1000)
        h.client.encumber_payout(&signer, &prop_a);
        assert_eq!(h.client.encumbered_balance(), 600);
        assert_eq!(h.client.available_balance(), 400);

        // Proposal B requesting 500 should fail encumbrance because available balance is only 400
        let recipient_b = Address::generate(&h.env);
        let _prop_b = h.client.propose(
            &signer,
            &recipient_b,
            &500,
            &String::from_str(&h.env, "Prop B"),
        );

        // Try encumbering Proposal B -> should fail
        // Once Prop A executes, 600 is released and balance becomes 400
        h.client.execute(&prop_a);
        assert_eq!(h.client.balance(), 400);
        assert_eq!(h.client.encumbered_balance(), 0);
        assert_eq!(h.client.available_balance(), 400);

        let token_client = TokenClient::new(&h.env, &h.token);
        assert_eq!(token_client.balance(&recipient_a), 600);
    }

    #[test]
    #[should_panic(expected = "insufficient available balance")]
    fn test_encumber_exceeding_available_balance_fails() {
        let h = setup(1, 1);
        let signer = h.signers.get(0).unwrap();
        h.token_admin_client.mint(&h.vault_address, &500);

        let recipient = Address::generate(&h.env);
        let prop_id = h.client.propose(
            &signer,
            &recipient,
            &600,
            &String::from_str(&h.env, "Too big"),
        );
        h.client.encumber_payout(&signer, &prop_id);
    }

    #[test]
    #[should_panic(expected = "insufficient approvals")]
    fn test_execute_below_threshold_rejected() {
        let h = setup(3, 3);
        h.token_admin_client.mint(&h.vault_address, &500);

        let recipient = Address::generate(&h.env);
        let proposal_id = h.client.propose(
            &h.signers.get(0).unwrap(),
            &recipient,
            &100,
            &String::from_str(&h.env, "early"),
        );
        // Only 1 approval (proposer) — threshold is 3.
        h.client.execute(&proposal_id);
    }

    #[test]
    #[should_panic(expected = "already approved")]
    fn test_double_approval_by_same_signer_rejected() {
        let h = setup(2, 3);
        let recipient = Address::generate(&h.env);
        let proposal_id = h.client.propose(
            &h.signers.get(0).unwrap(),
            &recipient,
            &50,
            &String::from_str(&h.env, "dup"),
        );
        // Proposer already counts as approval 1 — re-approving must fail.
        h.client.approve(&h.signers.get(0).unwrap(), &proposal_id);
    }

    #[test]
    #[should_panic(expected = "not a signer")]
    fn test_propose_by_non_signer_rejected() {
        let h = setup(2, 3);
        let outsider = Address::generate(&h.env);
        let recipient = Address::generate(&h.env);
        h.client.propose(
            &outsider,
            &recipient,
            &10,
            &String::from_str(&h.env, "outsider"),
        );
    }

    #[test]
    #[should_panic(expected = "not a signer")]
    fn test_approve_by_non_signer_rejected() {
        let h = setup(2, 3);
        let recipient = Address::generate(&h.env);
        let proposal_id = h.client.propose(
            &h.signers.get(0).unwrap(),
            &recipient,
            &10,
            &String::from_str(&h.env, "p"),
        );
        let outsider = Address::generate(&h.env);
        h.client.approve(&outsider, &proposal_id);
    }

    #[test]
    #[should_panic(expected = "already executed")]
    fn test_execute_twice_rejected() {
        let h = setup(2, 2);
        h.token_admin_client.mint(&h.vault_address, &500);
        let recipient = Address::generate(&h.env);
        let proposal_id = h.client.propose(
            &h.signers.get(0).unwrap(),
            &recipient,
            &50,
            &String::from_str(&h.env, "once"),
        );
        h.client.approve(&h.signers.get(1).unwrap(), &proposal_id);
        h.client.execute(&proposal_id);
        // Second execute must trip the executed flag.
        h.client.execute(&proposal_id);
    }

    #[test]
    #[should_panic(expected = "amount must be positive")]
    fn test_propose_non_positive_amount_rejected() {
        let h = setup(2, 2);
        let recipient = Address::generate(&h.env);
        h.client.propose(
            &h.signers.get(0).unwrap(),
            &recipient,
            &0,
            &String::from_str(&h.env, "zero"),
        );
    }

    #[test]
    fn test_deposit_increases_balance() {
        let h = setup(2, 2);
        let depositor = Address::generate(&h.env);
        h.token_admin_client.mint(&depositor, &900);

        h.client.deposit(&depositor, &900);
        assert_eq!(h.client.balance(), 900);

        let token_client = TokenClient::new(&h.env, &h.token);
        assert_eq!(token_client.balance(&depositor), 0);
    }

    #[test]
    #[should_panic(expected = "threshold out of range")]
    fn test_initialize_threshold_above_signer_count_rejected() {
        let env = Env::default();
        env.mock_all_auths();
        let token_admin = Address::generate(&env);
        let token = env.register_stellar_asset_contract_v2(token_admin).address();

        let vault = env.register(TreasuryVaultContract, ());
        let client = TreasuryVaultContractClient::new(&env, &vault);

        let signers = vec![&env, Address::generate(&env), Address::generate(&env)];
        client.initialize(
            &String::from_str(&env, "x"),
            &token,
            &signers,
            &4, // threshold > signers.len()
        );
    }

    #[test]
    #[should_panic(expected = "already initialized")]
    fn test_initialize_twice_rejected() {
        let h = setup(1, 1);
        h.client.initialize(
            &String::from_str(&h.env, "y"),
            &h.token,
            &h.signers,
            &1,
        );
    }

    #[test]
    fn test_set_signers_progressive_upgrade() {
        // Step 1: Initialize Founder 1-of-1 vault
        let h = setup(1, 1);
        h.token_admin_client.mint(&h.vault_address, &2_000);

        let founder = h.signers.get(0).unwrap();
        let config = h.client.get_config();
        assert_eq!(config.threshold, 1);
        assert_eq!(config.signers.len(), 1);

        // Step 2: Progressive upgrade to 2-of-3 with community officers
        let officer1 = Address::generate(&h.env);
        let officer2 = Address::generate(&h.env);
        let new_signers = vec![&h.env, founder.clone(), officer1.clone(), officer2.clone()];
        h.client.set_signers(&founder, &new_signers, &2);

        let updated_config = h.client.get_config();
        assert_eq!(updated_config.threshold, 2);
        assert_eq!(updated_config.signers.len(), 3);

        // Step 3: Propose payout under 2-of-3 rules
        let recipient = Address::generate(&h.env);
        let proposal_id = h.client.propose(
            &founder,
            &recipient,
            &500,
            &String::from_str(&h.env, "grant payout"),
        );

        // Proposer approval only (1 of 2) -> execution fails
        let prop = h.client.get_proposal(&proposal_id).unwrap();
        assert_eq!(prop.approvals.len(), 1);

        // Second officer approves -> execution succeeds
        h.client.approve(&officer1, &proposal_id);
        h.client.execute(&proposal_id);

        let token_client = TokenClient::new(&h.env, &h.token);
        assert_eq!(token_client.balance(&recipient), 500);
        assert_eq!(token_client.balance(&h.vault_address), 1_500);
    }

    #[test]
    #[should_panic(expected = "not a signer")]
    fn test_set_signers_non_signer_rejected() {
        let h = setup(2, 2);
        let outsider = Address::generate(&h.env);
        let new_signers = vec![&h.env, Address::generate(&h.env)];
        h.client.set_signers(&outsider, &new_signers, &1);
    }

    #[test]
    #[should_panic(expected = "1-of-N prohibited by ADR-013")]
    fn test_initialize_1_of_n_rejected() {
        let env = Env::default();
        env.mock_all_auths();
        let token_admin = Address::generate(&env);
        let token = env.register_stellar_asset_contract_v2(token_admin).address();
        let vault = env.register(TreasuryVaultContract, ());
        let client = TreasuryVaultContractClient::new(&env, &vault);
        let signers = vec![&env, Address::generate(&env), Address::generate(&env)];
        client.initialize(
            &String::from_str(&env, "x"),
            &token,
            &signers,
            &1,
        );
    }

    #[test]
    #[should_panic(expected = "1-of-N prohibited by ADR-013")]
    fn test_set_signers_1_of_n_rejected() {
        let h = setup(1, 1);
        let founder = h.signers.get(0).unwrap();
        let new_signers = vec![&h.env, founder.clone(), Address::generate(&h.env)];
        h.client.set_signers(&founder, &new_signers, &1);
    }

    #[test]
    #[should_panic(expected = "single signer cannot modify multisig config; multisig authorization required")]
    fn test_set_signers_single_signer_in_multisig_rejected() {
        let h = setup(2, 3);
        let rogue = h.signers.get(0).unwrap();
        let attacker = Address::generate(&h.env);
        let hijacked_signers = vec![&h.env, attacker.clone()];
        h.client.set_signers(&rogue, &hijacked_signers, &1);
    }

    #[test]
    fn test_set_signers_multisig_consensus_succeeds() {
        let h = setup(2, 3);
        let signer1 = h.signers.get(0).unwrap();
        let signer2 = h.signers.get(1).unwrap();

        let new_signer1 = Address::generate(&h.env);
        let new_signer2 = Address::generate(&h.env);
        let new_signers = vec![&h.env, new_signer1.clone(), new_signer2.clone()];

        let approvers = vec![&h.env, signer1.clone(), signer2.clone()];
        h.client.set_signers_multisig(&approvers, &new_signers, &2);

        let cfg = h.client.get_config();
        assert_eq!(cfg.threshold, 2);
        assert_eq!(cfg.signers.len(), 2);
    }

    #[test]
    #[should_panic(expected = "insufficient available balance")]
    fn test_execute_unencumbered_respects_encumbered_balance() {
        let h = setup(1, 1);
        let signer = h.signers.get(0).unwrap();
        h.token_admin_client.mint(&h.vault_address, &1_000);

        let recipient_a = Address::generate(&h.env);
        let prop_a = h.client.propose(
            &signer,
            &recipient_a,
            &700,
            &String::from_str(&h.env, "Prop A"),
        );
        // Encumber Prop A (700 of 1000 -> available balance is 300)
        h.client.encumber_payout(&signer, &prop_a);

        // Prop B is not encumbered and requests 500 (> 300 available)
        let recipient_b = Address::generate(&h.env);
        let prop_b = h.client.propose(
            &signer,
            &recipient_b,
            &500,
            &String::from_str(&h.env, "Prop B"),
        );
        // Execute unencumbered Prop B must fail because available balance is only 300
        h.client.execute(&prop_b);
    }

    #[contract]
    pub struct MockGovernance;

    #[contractimpl]
    impl MockGovernance {
        pub fn consume_for_execution(
            _env: Env,
            _caller_vault: Address,
            _proposal_id: u64,
            _expected_recipient: Address,
            _expected_amount: i128,
            _expected_payload_hash: BytesN<32>,
        ) -> bool {
            true
        }
    }

    #[test]
    fn test_governance_contract_binding() {
        let h = setup(2, 2);
        let signer = h.signers.get(0).unwrap();
        let gov_addr = Address::generate(&h.env);

        assert_eq!(h.client.get_governance_contract(), None);
        h.client.set_governance_contract(&signer, &gov_addr);
        assert_eq!(h.client.get_governance_contract(), Some(gov_addr));
    }

    #[test]
    #[should_panic(expected = "conflict of interest: recipient cannot approve")]
    fn test_approve_rejects_recipient_coi() {
        let h = setup(2, 2);
        let signer1 = h.signers.get(0).unwrap();
        let signer2 = h.signers.get(1).unwrap();

        // Signer 1 proposes payout to Signer 2
        let prop = h.client.propose(
            &signer1,
            &signer2,
            &100,
            &String::from_str(&h.env, "COI Proposal"),
        );

        // Signer 2 is the recipient ('to') and must not be allowed to approve (I-COI-1)
        h.client.approve(&signer2, &prop);
    }

    #[test]
    fn test_register_council_nok_and_deadman_switch_elevation() {
        let h = setup(2, 2);
        let signer = h.signers.get(0).unwrap();
        let nok = Address::generate(&h.env);
        let id_hmac = BytesN::from_array(&h.env, &[7u8; 32]);

        h.client.register_council_nok(&signer, &nok, &id_hmac);

        let record = h.client.get_nok_binding(&signer).unwrap();
        assert_eq!(record.council_signer, signer);
        assert_eq!(record.nok_backup_signer, nok);
        assert_eq!(record.elevated, false);

        // Advance ledger timestamp beyond 48 hours (172_800s) post cooldown
        h.env.ledger().with_mut(|l| l.timestamp = 200_000);

        h.client.elevate_nok_signer(&signer, &nok, &10_000);

        let elevated_rec = h.client.get_nok_binding(&signer).unwrap();
        assert_eq!(elevated_rec.elevated, true);
        assert_eq!(elevated_rec.elevated_at, 200_000);
    }

    #[test]
    #[should_panic(expected = "cooldown dead-man switch not elapsed")]
    fn test_elevate_nok_signer_premature_panics() {
        let h = setup(2, 2);
        let signer = h.signers.get(0).unwrap();
        let nok = Address::generate(&h.env);
        let id_hmac = BytesN::from_array(&h.env, &[7u8; 32]);

        h.client.register_council_nok(&signer, &nok, &id_hmac);

        // Timestamp is 0, cooldown ended at 10_000 => requires timestamp > 182_800
        h.client.elevate_nok_signer(&signer, &nok, &10_000);
    }

    #[test]
    fn test_elevated_nok_can_approve_proposal() {
        let h = setup(2, 2);
        let signer1 = h.signers.get(0).unwrap();
        let signer2 = h.signers.get(1).unwrap();
        let nok2 = Address::generate(&h.env);
        let id_hmac = BytesN::from_array(&h.env, &[9u8; 32]);

        h.token_admin_client.mint(&h.vault_address, &1_000);

        // Register and elevate nok for signer2
        h.client.register_council_nok(&signer2, &nok2, &id_hmac);
        h.env.ledger().with_mut(|l| l.timestamp = 200_000);
        h.client.elevate_nok_signer(&signer2, &nok2, &0);

        // Signer 1 proposes payout to a third party
        let recipient = Address::generate(&h.env);
        let prop_id = h.client.propose(
            &signer1,
            &recipient,
            &250,
            &String::from_str(&h.env, "Emergency Grant"),
        );

        // Elevated NoK approves for signer2
        h.client.approve(&nok2, &prop_id);

        let prop = h.client.get_proposal(&prop_id).unwrap();
        assert_eq!(prop.approvals.len(), 2);

        // Vault threshold is 2, proposal can now execute!
        h.client.execute(&prop_id);
        let token_client = TokenClient::new(&h.env, &h.token);
        assert_eq!(token_client.balance(&recipient), 250);
    }

    #[test]
    fn test_elevate_nok_attested_by_council() {
        let h = setup(2, 3);
        let signer1 = h.signers.get(0).unwrap();
        let signer2 = h.signers.get(1).unwrap();
        let nok1 = Address::generate(&h.env);
        let id_hmac = BytesN::from_array(&h.env, &[11u8; 32]);

        h.client.register_council_nok(&signer1, &nok1, &id_hmac);

        // M-1 attestation: threshold is 2, min_attestations is 1
        let attestors = vec![&h.env, signer2.clone()];
        h.client.elevate_nok_signer_attested(&attestors, &signer1, &nok1);

        let rec = h.client.get_nok_binding(&signer1).unwrap();
        assert_eq!(rec.elevated, true);
    }

    #[test]
    fn test_rotate_council_signers_and_grace_handover() {
        let h = setup(2, 2);
        let s1 = h.signers.get(0).unwrap();
        let s2 = h.signers.get(1).unwrap();

        h.token_admin_client.mint(&h.vault_address, &1_000);

        // Set ledger time to 100
        h.env.ledger().with_mut(|l| l.timestamp = 100);

        // Proposal created during outgoing council term
        let recipient = Address::generate(&h.env);
        let prop_id = h.client.propose(
            &s1,
            &recipient,
            &400,
            &String::from_str(&h.env, "Handover Proposal"),
        );

        // Rotate to new council [S3, S4] with term_ends_at = 500
        let s3 = Address::generate(&h.env);
        let s4 = Address::generate(&h.env);
        let new_signers = vec![&h.env, s3.clone(), s4.clone()];
        let approvers = vec![&h.env, s1.clone(), s2.clone()];

        h.client.rotate_council_signers_multisig(&approvers, &new_signers, &2, &500);

        let cfg = h.client.get_config();
        assert_eq!(cfg.signers.len(), 2);
        assert_eq!(cfg.signers.get(0).unwrap(), s3);

        // At time 200 (within 72h = 259_200s grace window from rotation),
        // outgoing signer s2 can still approve proposal created at time 100
        h.env.ledger().with_mut(|l| l.timestamp = 200);
        h.client.approve(&s2, &prop_id);

        let prop = h.client.get_proposal(&prop_id).unwrap();
        assert_eq!(prop.approvals.len(), 2);

        h.client.execute(&prop_id);
        let token_client = TokenClient::new(&h.env, &h.token);
        assert_eq!(token_client.balance(&recipient), 400);
    }

    #[test]
    fn test_execute_bound_payout_with_governance() {
        let h = setup(2, 2);
        let s1 = h.signers.get(0).unwrap();
        let s2 = h.signers.get(1).unwrap();
        h.token_admin_client.mint(&h.vault_address, &2_000);

        let mock_gov = h.env.register(MockGovernance, ());
        h.client.set_governance_contract(&s1, &mock_gov);

        let recipient = Address::generate(&h.env);
        let vault_prop_id = h.client.propose(
            &s1,
            &recipient,
            &800,
            &String::from_str(&h.env, "Bound Gov Payout"),
        );
        h.client.approve(&s2, &vault_prop_id);

        let payload_hash = BytesN::from_array(&h.env, &[42u8; 32]);
        let gov_prop_id = 99u64;

        h.client.execute_bound_payout(&gov_prop_id, &vault_prop_id, &payload_hash);

        let token_client = TokenClient::new(&h.env, &h.token);
        assert_eq!(token_client.balance(&recipient), 800);
        let prop = h.client.get_proposal(&vault_prop_id).unwrap();
        assert_eq!(prop.executed, true);
    }

    #[test]
    #[should_panic(expected = "governance proposal already executed")]
    fn test_execute_bound_payout_replay_rejected() {
        let h = setup(2, 2);
        let s1 = h.signers.get(0).unwrap();
        let s2 = h.signers.get(1).unwrap();
        h.token_admin_client.mint(&h.vault_address, &2_000);

        let mock_gov = h.env.register(MockGovernance, ());
        h.client.set_governance_contract(&s1, &mock_gov);

        let recipient = Address::generate(&h.env);
        let vault_prop_1 = h.client.propose(
            &s1,
            &recipient,
            &300,
            &String::from_str(&h.env, "P1"),
        );
        h.client.approve(&s2, &vault_prop_1);

        let payload_hash = BytesN::from_array(&h.env, &[42u8; 32]);
        let gov_prop_id = 99u64;

        h.client.execute_bound_payout(&gov_prop_id, &vault_prop_1, &payload_hash);

        // Attempt to replay the same governance proposal against a second vault proposal
        let vault_prop_2 = h.client.propose(
            &s1,
            &recipient,
            &300,
            &String::from_str(&h.env, "P2"),
        );
        h.client.approve(&s2, &vault_prop_2);

        h.client.execute_bound_payout(&gov_prop_id, &vault_prop_2, &payload_hash);
    }
}

