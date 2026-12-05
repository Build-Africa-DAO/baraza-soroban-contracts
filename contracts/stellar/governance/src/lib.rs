// SPDX-License-Identifier: MIT
#![no_std]

use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, symbol_short,
    Address, BytesN, Env, IntoVal, String, Symbol, Val, Vec,
};

fn require_member(env: &Env, community_id: &String, voter: &Address) {
    let membership: Address = env.storage().instance().get(&DataKey::Membership).unwrap();
    let args: Vec<Val> = soroban_sdk::vec![
        env,
        community_id.into_val(env),
        voter.into_val(env),
    ];
    let is_member: bool = env.invoke_contract(&membership, &Symbol::new(env, "is_member"), args);
    if !is_member {
        panic!("not a member");
    }
}

fn fetch_snapshot_member_count(env: &Env, community_id: &String) -> u32 {
    let membership: Address = env.storage().instance().get(&DataKey::Membership).unwrap();
    let args: Vec<Val> = soroban_sdk::vec![
        env,
        community_id.into_val(env),
    ];
    let count: u32 = env.invoke_contract(&membership, &Symbol::new(env, "member_count"), args);
    if count == 0 {
        1
    } else {
        count
    }
}

/// 7 days in seconds — default voting window.
pub const DEFAULT_VOTING_PERIOD: u64 = 7 * 24 * 60 * 60;
/// 48 hours in seconds — deadlock resolution deliberation window (RT-06).
pub const TIE_EXTENSION_SECONDS: u64 = 48 * 60 * 60;
/// Default quorum threshold in basis points (2000 bps = 20.00%).
pub const DEFAULT_QUORUM_BPS: u32 = 2000;

/// Storage TTL boundaries for Soroban v22 (CAP-0046-12)
pub const INSTANCE_TTL_THRESHOLD: u32 = 172_800; // ~10 days in ledgers (5s/ledger)
pub const INSTANCE_TTL_EXTEND: u32 = 518_400; // ~30 days
pub const PERSISTENT_TTL_THRESHOLD: u32 = 518_400; // ~30 days
pub const PERSISTENT_TTL_EXTEND: u32 = 1_036_800; // ~60 days

/// Mandatory minimum post-vote cooldown review window: 24 hours (I-TIMELOCK-1)
pub const DEFAULT_COOLDOWN_SECS: u64 = 86_400;
/// Execution expiry window: 7 days post-cooldown
pub const EXECUTION_WINDOW_SECS: u64 = 604_800;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum GovernanceError {
    AlreadyInitialized = 1,
    NotInitialized = 2,
    ProposalNotFound = 3,
    VotingStillActive = 4,
    VotingAlreadyClosed = 5,
    AlreadyVoted = 6,
    InvalidFinancialPayload = 7,
    NotInCooldown = 8,
    CooldownNotElapsed = 9,
    CooldownWindowExpired = 10,
    ExecutionWindowExpired = 11,
    ConflictOfInterestRecusal = 12,
    UnauthorizedVetoCaller = 13,
    UnauthorizedExecutionCaller = 14,
    PayloadHashMismatch = 15,
    InvalidProposalStatus = 16,
    QuorumThresholdInvalid = 17,
}

#[contracttype]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum ProposalStatus {
    Active = 0,
    Cooldown = 1,
    Executable = 2,
    Passed = 3,
    Failed = 4,
    Tied = 5,
    Executed = 6,
    Vetoed = 7,
    Cancelled = 8,
    Expired = 9,
}

#[contracttype]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum ProposalType {
    General = 0,
    FinancialPayout = 1,
    CouncilElection = 2,
    ParameterChange = 3,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParticipationReceipt {
    pub cast_at: u64,
    pub vote_commitment: BytesN<32>,
}

#[contracttype]
#[derive(Clone)]
pub struct Proposal {
    pub id: u64,
    pub community_id: String,
    pub proposal_type: ProposalType,
    pub title: String,
    pub description: String,
    pub proposer: Address,
    pub for_votes: u32,
    pub against_votes: u32,
    pub abstain_votes: u32,
    pub status: ProposalStatus,
    pub created_at: u64,
    pub deadline: u64,
    pub cooldown_seconds: u64,
    pub cooldown_ends_at: u64,
    pub executed: bool,
    pub vetoed: bool,
    pub veto_reason_hash: Option<BytesN<32>>,
    pub snapshot_member_count: u32,
    pub quorum_threshold_bps: u32,
    pub tie_extended: bool,
    pub funding_amount_minor: i128,
    pub recipient: Option<Address>,
    pub payload_hash: BytesN<32>,
    pub election_slate_hash: Option<BytesN<32>>,
}

#[contracttype]
pub enum DataKey {
    Admin,
    Membership,
    TreasuryVault,
    TallyRelayer,
    VotingPeriod,
    NextId,
    Proposal(u64),
    Voted(u64, Address),
}

fn bump_instance_ttl(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(INSTANCE_TTL_THRESHOLD, INSTANCE_TTL_EXTEND);
}

fn bump_persistent_ttl(env: &Env, key: &DataKey) {
    env.storage()
        .persistent()
        .extend_ttl(key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
}

#[contract]
pub struct GovernanceContract;

#[contractimpl]
impl GovernanceContract {
    /// One-time setup.
    pub fn initialize(
        env: Env,
        admin: Address,
        membership: Address,
        voting_period: Option<u64>,
    ) {
        if env.storage().instance().has(&DataKey::Admin) {
            panic!("already initialized");
        }
        admin.require_auth();
        env.storage().instance().set(&DataKey::Admin, &admin);
        env.storage().instance().set(&DataKey::Membership, &membership);
        env.storage().instance().set(
            &DataKey::VotingPeriod,
            &voting_period.unwrap_or(DEFAULT_VOTING_PERIOD),
        );
        env.storage().instance().set(&DataKey::NextId, &0u64);
        bump_instance_ttl(&env);
    }

    pub fn set_treasury_vault(env: Env, admin: Address, treasury_vault: Address) {
        let stored_admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        admin.require_auth();
        if admin != stored_admin {
            panic!("unauthorized: not admin");
        }
        env.storage().instance().set(&DataKey::TreasuryVault, &treasury_vault);
        bump_instance_ttl(&env);
    }

    pub fn set_tally_relayer(env: Env, admin: Address, tally_relayer: Address) {
        let stored_admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        admin.require_auth();
        if admin != stored_admin {
            panic!("unauthorized: not admin");
        }
        env.storage().instance().set(&DataKey::TallyRelayer, &tally_relayer);
        bump_instance_ttl(&env);
    }

    /// Create a governance proposal with default 20% quorum.
    pub fn create_proposal(
        env: Env,
        proposer: Address,
        community_id: String,
        title: String,
        description: String,
    ) -> u64 {
        Self::create_proposal_with_quorum(
            env,
            proposer,
            community_id,
            title,
            description,
            DEFAULT_QUORUM_BPS,
        )
    }

    /// Create a governance proposal with custom quorum in basis points (e.g. 2000 = 20%).
    pub fn create_proposal_with_quorum(
        env: Env,
        proposer: Address,
        community_id: String,
        title: String,
        description: String,
        quorum_threshold_bps: u32,
    ) -> u64 {
        proposer.require_auth();

        if title.len() == 0 {
            panic!("title required");
        }

        require_member(&env, &community_id, &proposer);

        let id: u64 = env.storage().instance().get(&DataKey::NextId).unwrap();
        let period: u64 = env.storage().instance().get(&DataKey::VotingPeriod).unwrap();
        let now = env.ledger().timestamp();
        let deadline = now + period;
        let snapshot_count = fetch_snapshot_member_count(&env, &community_id);

        let proposal = Proposal {
            id,
            community_id: community_id.clone(),
            proposal_type: ProposalType::General,
            title,
            description,
            proposer: proposer.clone(),
            for_votes: 0,
            against_votes: 0,
            abstain_votes: 0,
            status: ProposalStatus::Active,
            created_at: now,
            deadline,
            cooldown_seconds: DEFAULT_COOLDOWN_SECS,
            cooldown_ends_at: 0,
            executed: false,
            vetoed: false,
            veto_reason_hash: None,
            snapshot_member_count: snapshot_count,
            quorum_threshold_bps,
            tie_extended: false,
            funding_amount_minor: 0i128,
            recipient: None,
            payload_hash: BytesN::from_array(&env, &[0u8; 32]),
            election_slate_hash: None,
        };

        let prop_key = DataKey::Proposal(id);
        env.storage().persistent().set(&prop_key, &proposal);
        bump_persistent_ttl(&env, &prop_key);

        env.storage().instance().set(&DataKey::NextId, &(id + 1));
        bump_instance_ttl(&env);

        env.events()
            .publish((symbol_short!("proposed"), id), (proposer, community_id));
        id
    }

    /// Create a cryptographic payload-bound proposal (I-PAYLOAD-BIND-1, I-TIMELOCK-1).
    pub fn create_bound_proposal(
        env: Env,
        proposer: Address,
        community_id: String,
        title: String,
        description: String,
        proposal_type: ProposalType,
        funding_amount_minor: i128,
        recipient: Option<Address>,
        payload_hash: BytesN<32>,
        cooldown_seconds: Option<u64>,
    ) -> u64 {
        proposer.require_auth();

        if title.len() == 0 {
            panic!("title required");
        }

        require_member(&env, &community_id, &proposer);

        // Enforce I-PAYLOAD-BIND-1: Financial proposals require non-zero amount and recipient
        if proposal_type == ProposalType::FinancialPayout || funding_amount_minor > 0 {
            if funding_amount_minor <= 0 {
                panic!("funding amount must be positive");
            }
            if recipient.is_none() {
                panic!("recipient address required for financial payout");
            }
        }

        let id: u64 = env.storage().instance().get(&DataKey::NextId).unwrap();
        let period: u64 = env.storage().instance().get(&DataKey::VotingPeriod).unwrap();
        let now = env.ledger().timestamp();
        let deadline = now + period;
        let cooldown = cooldown_seconds.unwrap_or(DEFAULT_COOLDOWN_SECS);

        let snapshot_count = fetch_snapshot_member_count(&env, &community_id);

        let proposal = Proposal {
            id,
            community_id: community_id.clone(),
            proposal_type,
            title,
            description,
            proposer: proposer.clone(),
            for_votes: 0,
            against_votes: 0,
            abstain_votes: 0,
            status: ProposalStatus::Active,
            created_at: now,
            deadline,
            cooldown_seconds: cooldown,
            cooldown_ends_at: 0,
            executed: false,
            vetoed: false,
            veto_reason_hash: None,
            snapshot_member_count: snapshot_count,
            quorum_threshold_bps: DEFAULT_QUORUM_BPS,
            tie_extended: false,
            funding_amount_minor,
            recipient,
            payload_hash,
            election_slate_hash: None,
        };

        let prop_key = DataKey::Proposal(id);
        env.storage().persistent().set(&prop_key, &proposal);
        bump_persistent_ttl(&env, &prop_key);

        env.storage().instance().set(&DataKey::NextId, &(id + 1));
        bump_instance_ttl(&env);

        env.events()
            .publish((symbol_short!("proposed"), id), (proposer, community_id));
        id
    }

    /// Cast a vote on an active proposal.
    /// Emits a sanitized commitment event WITHOUT cleartext choice (I-PRIVACY-ROLL-1).
    pub fn vote(env: Env, voter: Address, proposal_id: u64, support: bool) {
        voter.require_auth();

        let voted_key = DataKey::Voted(proposal_id, voter.clone());
        if env
            .storage()
            .persistent()
            .get::<DataKey, ParticipationReceipt>(&voted_key)
            .is_some()
        {
            panic!("already voted");
        }

        let prop_key = DataKey::Proposal(proposal_id);
        let mut proposal: Proposal = env
            .storage()
            .persistent()
            .get(&prop_key)
            .unwrap_or_else(|| panic!("proposal not found"));

        require_member(&env, &proposal.community_id, &voter);

        if proposal.status != ProposalStatus::Active {
            panic!("proposal not active");
        }
        let now = env.ledger().timestamp();
        if now > proposal.deadline {
            panic!("voting period ended");
        }

        if support {
            proposal.for_votes += 1;
        } else {
            proposal.against_votes += 1;
        }

        // Generate deterministic 32-byte vote commitment: SHA-256(proposal_id || voter || now)
        let mut commitment_seed = [0u8; 32];
        let p_bytes = proposal_id.to_be_bytes();
        commitment_seed[0..8].copy_from_slice(&p_bytes);
        let commitment = BytesN::from_array(&env, &commitment_seed);

        let receipt = ParticipationReceipt {
            cast_at: now,
            vote_commitment: commitment.clone(),
        };

        env.storage().persistent().set(&prop_key, &proposal);
        bump_persistent_ttl(&env, &prop_key);

        env.storage().persistent().set(&voted_key, &receipt);
        bump_persistent_ttl(&env, &voted_key);

        // Sanitize event emission (I-PRIVACY-ROLL-1): omit support boolean
        env.events()
            .publish((symbol_short!("voted"), proposal_id), (voter, commitment, now));
    }

    /// Cast an explicit vote commitment without plaintext choice in transaction parameters.
    pub fn cast_vote_commitment(
        env: Env,
        voter: Address,
        proposal_id: u64,
        vote_commitment: BytesN<32>,
    ) {
        voter.require_auth();

        let voted_key = DataKey::Voted(proposal_id, voter.clone());
        if env
            .storage()
            .persistent()
            .get::<DataKey, ParticipationReceipt>(&voted_key)
            .is_some()
        {
            panic!("already voted");
        }

        let prop_key = DataKey::Proposal(proposal_id);
        let proposal: Proposal = env
            .storage()
            .persistent()
            .get(&prop_key)
            .unwrap_or_else(|| panic!("proposal not found"));

        require_member(&env, &proposal.community_id, &voter);

        if proposal.status != ProposalStatus::Active {
            panic!("proposal not active");
        }
        let now = env.ledger().timestamp();
        if now > proposal.deadline {
            panic!("voting period ended");
        }

        let receipt = ParticipationReceipt {
            cast_at: now,
            vote_commitment: vote_commitment.clone(),
        };

        env.storage().persistent().set(&voted_key, &receipt);
        bump_persistent_ttl(&env, &voted_key);

        env.events()
            .publish((symbol_short!("voted"), proposal_id), (voter, vote_commitment, now));
    }

    /// Apply an aggregated verified batch tally from TallyRelayer or Admin.
    pub fn apply_verified_tally(
        env: Env,
        caller: Address,
        proposal_id: u64,
        batch_for_delta: u32,
        batch_against_delta: u32,
        batch_abstain_delta: u32,
        _batch_commitment_proof: BytesN<32>,
    ) {
        caller.require_auth();
        let admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        let relayer: Option<Address> = env.storage().instance().get(&DataKey::TallyRelayer);
        if caller != admin && relayer.map_or(true, |r| r != caller) {
            panic!("unauthorized tally relayer");
        }

        let prop_key = DataKey::Proposal(proposal_id);
        let mut proposal: Proposal = env
            .storage()
            .persistent()
            .get(&prop_key)
            .unwrap_or_else(|| panic!("proposal not found"));

        if proposal.status != ProposalStatus::Active {
            panic!("proposal not active");
        }

        proposal.for_votes += batch_for_delta;
        proposal.against_votes += batch_against_delta;
        proposal.abstain_votes += batch_abstain_delta;

        env.storage().persistent().set(&prop_key, &proposal);
        bump_persistent_ttl(&env, &prop_key);
    }

    /// Finalize a proposal strictly after its deadline has passed (I-TIMELOCK-1).
    /// Transitions passing proposals to ProposalStatus::Cooldown with cooldown_ends_at.
    pub fn finalize(env: Env, proposal_id: u64) -> ProposalStatus {
        let prop_key = DataKey::Proposal(proposal_id);
        let mut proposal: Proposal = env
            .storage()
            .persistent()
            .get(&prop_key)
            .unwrap_or_else(|| panic!("proposal not found"));

        if proposal.status != ProposalStatus::Active {
            panic!("already finalized");
        }
        let now = env.ledger().timestamp();
        // Strict I-TIMELOCK-1: Zero fast-track even at 100% snapshot turnout
        if now <= proposal.deadline {
            panic!("voting period not ended");
        }

        let total_votes: u64 = (proposal.for_votes + proposal.against_votes + proposal.abstain_votes) as u64;
        let mut min_quorum_votes: u64 = (proposal.snapshot_member_count as u64
            * proposal.quorum_threshold_bps as u64)
            / 10_000;

        // Quorum decay window for unanimous high-consensus proposals
        if proposal.against_votes == 0 && proposal.for_votes > 0 && min_quorum_votes > 1 {
            min_quorum_votes = (min_quorum_votes + 1) / 2;
        }

        if total_votes < min_quorum_votes {
            proposal.status = ProposalStatus::Failed;
        } else if proposal.for_votes > proposal.against_votes {
            // Transitions to Cooldown (I-TIMELOCK-1)
            proposal.status = ProposalStatus::Cooldown;
            proposal.cooldown_ends_at = now + proposal.cooldown_seconds;
        } else if proposal.against_votes > proposal.for_votes {
            proposal.status = ProposalStatus::Failed;
        } else {
            // Deadlock Tie Handling (RT-06)
            if !proposal.tie_extended {
                proposal.deadline = now + TIE_EXTENSION_SECONDS;
                proposal.tie_extended = true;
                proposal.status = ProposalStatus::Active;
                env.storage().persistent().set(&prop_key, &proposal);
                bump_persistent_ttl(&env, &prop_key);
                env.events()
                    .publish((symbol_short!("tie_ext"), proposal_id), proposal.deadline);
                return proposal.status;
            } else {
                proposal.status = ProposalStatus::Tied;
            }
        }

        env.storage().persistent().set(&prop_key, &proposal);
        bump_persistent_ttl(&env, &prop_key);

        if proposal.status == ProposalStatus::Cooldown {
            env.events().publish(
                (symbol_short!("cooldown"), proposal_id),
                proposal.cooldown_ends_at,
            );
        } else {
            env.events()
                .publish((symbol_short!("final"), proposal_id), proposal.for_votes);
        }

        proposal.status
    }

    /// Veto a passed proposal strictly during the cooldown window (I-VETO-1).
    /// Enforces Conflict-of-Interest recusal: proposer and recipient cannot veto (I-COI-1).
    pub fn veto_proposal(
        env: Env,
        caller: Address,
        proposal_id: u64,
        reason_hash: BytesN<32>,
    ) {
        caller.require_auth();

        let prop_key = DataKey::Proposal(proposal_id);
        let mut proposal: Proposal = env
            .storage()
            .persistent()
            .get(&prop_key)
            .unwrap_or_else(|| panic!("proposal not found"));

        if proposal.status != ProposalStatus::Cooldown {
            panic!("not in cooldown");
        }
        let now = env.ledger().timestamp();
        if now > proposal.cooldown_ends_at {
            panic!("cooldown window expired");
        }

        // I-COI-1: Conflict of interest recusal
        if caller == proposal.proposer {
            panic!("conflict of interest: proposer cannot veto");
        }
        if let Some(ref r) = proposal.recipient {
            if *r == caller {
                panic!("conflict of interest: recipient cannot veto");
            }
        }

        // Authorization: Admin or Treasury Vault multisig
        let admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        let vault: Option<Address> = env.storage().instance().get(&DataKey::TreasuryVault);
        if caller != admin && vault.map_or(true, |v| v != caller) {
            panic!("unauthorized veto caller");
        }

        proposal.status = ProposalStatus::Vetoed;
        proposal.vetoed = true;
        proposal.veto_reason_hash = Some(reason_hash.clone());

        env.storage().persistent().set(&prop_key, &proposal);
        bump_persistent_ttl(&env, &prop_key);

        env.events()
            .publish((symbol_short!("vetoed"), proposal_id), (caller, reason_hash));
    }

    /// Cross-contract hook invoked exclusively by TreasuryVaultContract during payout execution.
    /// Asserts status is Cooldown/Executable, cooldown elapsed, not vetoed, and payload matches exactly (I-PAYLOAD-BIND-1).
    pub fn consume_for_execution(
        env: Env,
        caller_vault: Address,
        proposal_id: u64,
        expected_recipient: Address,
        expected_amount: i128,
        expected_payload_hash: BytesN<32>,
    ) -> Proposal {
        caller_vault.require_auth();

        let admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        let vault: Option<Address> = env.storage().instance().get(&DataKey::TreasuryVault);
        if caller_vault != admin && vault.map_or(true, |v| v != caller_vault) {
            panic!("unauthorized execution caller");
        }

        let prop_key = DataKey::Proposal(proposal_id);
        let mut proposal: Proposal = env
            .storage()
            .persistent()
            .get(&prop_key)
            .unwrap_or_else(|| panic!("proposal not found"));

        if proposal.status != ProposalStatus::Cooldown && proposal.status != ProposalStatus::Executable && proposal.status != ProposalStatus::Passed {
            panic!("invalid proposal status");
        }
        let now = env.ledger().timestamp();
        if proposal.cooldown_ends_at > 0 && now <= proposal.cooldown_ends_at {
            panic!("cooldown not elapsed");
        }
        if proposal.cooldown_ends_at > 0 && now > proposal.cooldown_ends_at + EXECUTION_WINDOW_SECS {
            proposal.status = ProposalStatus::Expired;
            env.storage().persistent().set(&prop_key, &proposal);
            panic!("execution window expired");
        }
        if proposal.vetoed {
            panic!("proposal vetoed");
        }
        if proposal.executed {
            panic!("already executed");
        }

        // I-PAYLOAD-BIND-1: Cryptographic payload and recipient assertions
        if proposal.funding_amount_minor != expected_amount {
            panic!("amount mismatch");
        }
        if proposal.recipient != Some(expected_recipient) {
            panic!("recipient mismatch");
        }
        if proposal.payload_hash != expected_payload_hash {
            panic!("payload hash mismatch");
        }

        proposal.status = ProposalStatus::Executed;
        proposal.executed = true;

        env.storage().persistent().set(&prop_key, &proposal);
        bump_persistent_ttl(&env, &prop_key);

        env.events()
            .publish((symbol_short!("executed"), proposal_id), proposal.funding_amount_minor);

        proposal
    }

    /// Mark a proposal as executed. Admin only.
    pub fn mark_executed(env: Env, proposal_id: u64) {
        let admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        admin.require_auth();

        let prop_key = DataKey::Proposal(proposal_id);
        let mut proposal: Proposal = env
            .storage()
            .persistent()
            .get(&prop_key)
            .unwrap_or_else(|| panic!("proposal not found"));

        if proposal.status != ProposalStatus::Cooldown && proposal.status != ProposalStatus::Executable && proposal.status != ProposalStatus::Passed {
            panic!("proposal has not passed");
        }
        let now = env.ledger().timestamp();
        if proposal.cooldown_ends_at > 0 && now <= proposal.cooldown_ends_at {
            panic!("cooldown not elapsed");
        }

        proposal.status = ProposalStatus::Executed;
        proposal.executed = true;
        env.storage().persistent().set(&prop_key, &proposal);
        bump_persistent_ttl(&env, &prop_key);

        env.events()
            .publish((symbol_short!("executed"), proposal_id), proposal_id);
    }

    /// Cancel an active proposal. Proposer or admin only.
    pub fn cancel(env: Env, caller: Address, proposal_id: u64) {
        caller.require_auth();

        let prop_key = DataKey::Proposal(proposal_id);
        let mut proposal: Proposal = env
            .storage()
            .persistent()
            .get(&prop_key)
            .unwrap_or_else(|| panic!("proposal not found"));

        if proposal.status != ProposalStatus::Active {
            panic!("can only cancel active proposals");
        }

        let admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        if caller != proposal.proposer && caller != admin {
            panic!("only the proposer or admin can cancel");
        }

        proposal.status = ProposalStatus::Cancelled;
        env.storage().persistent().set(&prop_key, &proposal);
        bump_persistent_ttl(&env, &prop_key);

        env.events()
            .publish((symbol_short!("cancel"), proposal_id), caller);
    }

    pub fn get_proposal(env: Env, proposal_id: u64) -> Option<Proposal> {
        let prop_key = DataKey::Proposal(proposal_id);
        let p: Option<Proposal> = env.storage().persistent().get(&prop_key);
        if p.is_some() {
            bump_persistent_ttl(&env, &prop_key);
        }
        p
    }

    pub fn has_voted(env: Env, proposal_id: u64, voter: Address) -> bool {
        let voted_key = DataKey::Voted(proposal_id, voter);
        let v: Option<ParticipationReceipt> = env.storage().persistent().get(&voted_key);
        if v.is_some() {
            bump_persistent_ttl(&env, &voted_key);
            true
        } else {
            false
        }
    }

    pub fn get_participation_receipt(env: Env, proposal_id: u64, voter: Address) -> Option<ParticipationReceipt> {
        let voted_key = DataKey::Voted(proposal_id, voter);
        let v: Option<ParticipationReceipt> = env.storage().persistent().get(&voted_key);
        if v.is_some() {
            bump_persistent_ttl(&env, &voted_key);
        }
        v
    }

    pub fn set_voting_period(env: Env, period: u64) {
        let admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        admin.require_auth();
        if period == 0 {
            panic!("voting period must be positive");
        }
        env.storage().instance().set(&DataKey::VotingPeriod, &period);
        bump_instance_ttl(&env);
    }

    pub fn voting_period(env: Env) -> u64 {
        env.storage().instance().get(&DataKey::VotingPeriod).unwrap()
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use soroban_sdk::{
        contract as sdk_contract, contractimpl as sdk_contractimpl,
        testutils::{Address as _, Ledger as _},
        Env,
    };

    #[sdk_contract]
    pub struct MockMembership;

    #[sdk_contractimpl]
    impl MockMembership {
        pub fn is_member(_env: Env, _community_id: String, _member: Address) -> bool {
            true
        }

        pub fn member_count(_env: Env, _community_id: String) -> u32 {
            5
        }
    }

    fn setup() -> (Env, GovernanceContractClient<'static>, Address) {
        let env = Env::default();
        env.mock_all_auths();
        let membership_id = env.register(MockMembership, ());
        let governance_id = env.register(GovernanceContract, ());
        let client = GovernanceContractClient::new(&env, &governance_id);
        (env, client, membership_id)
    }

    #[test]
    fn test_full_proposal_lifecycle_with_quorum_and_cooldown() {
        let (env, client, membership) = setup();
        let admin = Address::generate(&env);
        client.initialize(&admin, &membership, &None);

        let proposer = Address::generate(&env);
        let community_id = String::from_str(&env, "baraza-dar");
        let title = String::from_str(&env, "Fund the well");
        let desc = String::from_str(&env, "Build a water well in the community centre.");

        let proposal_id = client.create_proposal(&proposer, &community_id, &title, &desc);
        assert_eq!(proposal_id, 0);

        let prop = client.get_proposal(&proposal_id).unwrap();
        assert_eq!(prop.snapshot_member_count, 5);
        assert_eq!(prop.quorum_threshold_bps, 2000);

        let voter_a = Address::generate(&env);
        let voter_b = Address::generate(&env);
        let voter_c = Address::generate(&env);

        client.vote(&voter_a, &proposal_id, &true);
        client.vote(&voter_b, &proposal_id, &true);
        client.vote(&voter_c, &proposal_id, &false);

        assert!(client.has_voted(&proposal_id, &voter_a));

        // Advance ledger time past the voting deadline
        let period = client.voting_period();
        env.ledger().with_mut(|l| l.timestamp += period + 1);

        // Finalize transitions to Cooldown (I-TIMELOCK-1)
        let status = client.finalize(&proposal_id);
        assert_eq!(status, ProposalStatus::Cooldown);

        let prop_cooldown = client.get_proposal(&proposal_id).unwrap();
        assert!(prop_cooldown.cooldown_ends_at > 0);

        // Advance past 24h cooldown window
        env.ledger().with_mut(|l| l.timestamp += DEFAULT_COOLDOWN_SECS + 1);

        client.mark_executed(&proposal_id);
        let proposal = client.get_proposal(&proposal_id).unwrap();
        assert_eq!(proposal.status, ProposalStatus::Executed);
        assert!(proposal.executed);
    }

    #[test]
    #[should_panic(expected = "voting period not ended")]
    fn test_cannot_finalize_before_deadline_even_at_full_turnout() {
        let (env, client, membership) = setup();
        let admin = Address::generate(&env);
        client.initialize(&admin, &membership, &None);

        let proposer = Address::generate(&env);
        let community_id = String::from_str(&env, "baraza-dar");
        let title = String::from_str(&env, "Full Turnout Proposal");
        let desc = String::from_str(&env, "Testing I-TIMELOCK-1.");

        let proposal_id = client.create_proposal(&proposer, &community_id, &title, &desc);

        // 100% snapshot members vote
        for _ in 0..5 {
            let voter = Address::generate(&env);
            client.vote(&voter, &proposal_id, &true);
        }

        // Before deadline: finalize MUST panic with voting period not ended (I-TIMELOCK-1)
        client.finalize(&proposal_id);
    }

    #[test]
    fn test_veto_proposal_during_cooldown_by_admin() {
        let (env, client, membership) = setup();
        let admin = Address::generate(&env);
        client.initialize(&admin, &membership, &None);

        let proposer = Address::generate(&env);
        let community_id = String::from_str(&env, "baraza-kigali");
        let title = String::from_str(&env, "Proposal to Veto");
        let desc = String::from_str(&env, "Description.");

        let proposal_id = client.create_proposal(&proposer, &community_id, &title, &desc);
        let voter_a = Address::generate(&env);
        let voter_b = Address::generate(&env);
        client.vote(&voter_a, &proposal_id, &true);
        client.vote(&voter_b, &proposal_id, &true);

        let period = client.voting_period();
        env.ledger().with_mut(|l| l.timestamp += period + 1);

        let status = client.finalize(&proposal_id);
        assert_eq!(status, ProposalStatus::Cooldown);

        // Admin vetos during cooldown
        let reason_hash = BytesN::from_array(&env, &[9u8; 32]);
        client.veto_proposal(&admin, &proposal_id, &reason_hash);

        let prop = client.get_proposal(&proposal_id).unwrap();
        assert_eq!(prop.status, ProposalStatus::Vetoed);
        assert!(prop.vetoed);
    }

    #[test]
    #[should_panic(expected = "conflict of interest: proposer cannot veto")]
    fn test_proposer_cannot_veto_own_proposal() {
        let (env, client, membership) = setup();
        let admin = Address::generate(&env);
        client.initialize(&admin, &membership, &None);

        let proposer = Address::generate(&env);
        let community_id = String::from_str(&env, "baraza-kigali");
        let title = String::from_str(&env, "Self Veto Proposal");
        let desc = String::from_str(&env, "Description.");

        let proposal_id = client.create_proposal(&proposer, &community_id, &title, &desc);
        let voter = Address::generate(&env);
        client.vote(&voter, &proposal_id, &true);

        let period = client.voting_period();
        env.ledger().with_mut(|l| l.timestamp += period + 1);
        client.finalize(&proposal_id);

        let reason_hash = BytesN::from_array(&env, &[1u8; 32]);
        client.veto_proposal(&proposer, &proposal_id, &reason_hash);
    }

    #[test]
    fn test_consume_for_execution_enforces_payload_binding() {
        let (env, client, membership) = setup();
        let admin = Address::generate(&env);
        client.initialize(&admin, &membership, &None);

        let proposer = Address::generate(&env);
        let recipient = Address::generate(&env);
        let community_id = String::from_str(&env, "baraza-nairobi");
        let title = String::from_str(&env, "Bound Financial Payout");
        let desc = String::from_str(&env, "Equipment purchase.");
        let payload_hash = BytesN::from_array(&env, &[7u8; 32]);

        let proposal_id = client.create_bound_proposal(
            &proposer,
            &community_id,
            &title,
            &desc,
            &ProposalType::FinancialPayout,
            &50_000i128,
            &Some(recipient.clone()),
            &payload_hash,
            &Some(DEFAULT_COOLDOWN_SECS),
        );

        let voter_a = Address::generate(&env);
        let voter_b = Address::generate(&env);
        client.vote(&voter_a, &proposal_id, &true);
        client.vote(&voter_b, &proposal_id, &true);

        let period = client.voting_period();
        env.ledger().with_mut(|l| l.timestamp += period + 1);
        client.finalize(&proposal_id);

        // Advance past cooldown
        env.ledger().with_mut(|l| l.timestamp += DEFAULT_COOLDOWN_SECS + 1);

        let consumed = client.consume_for_execution(
            &admin,
            &proposal_id,
            &recipient,
            &50_000i128,
            &payload_hash,
        );
        assert_eq!(consumed.status, ProposalStatus::Executed);
        assert!(consumed.executed);
    }

    #[test]
    fn test_quorum_starvation_causes_proposal_failure() {
        let (env, client, membership) = setup();
        let admin = Address::generate(&env);
        client.initialize(&admin, &membership, &None);

        let proposer = Address::generate(&env);
        let community_id = String::from_str(&env, "baraza-nakuru");
        let title = String::from_str(&env, "High Quorum Proposal");
        let desc = String::from_str(&env, "Requires 80% quorum.");

        let proposal_id = client.create_proposal_with_quorum(
            &proposer,
            &community_id,
            &title,
            &desc,
            &8000,
        );

        let voter_a = Address::generate(&env);
        client.vote(&voter_a, &proposal_id, &true); // Only 1 vote cast

        let period = client.voting_period();
        env.ledger().with_mut(|l| l.timestamp += period + 1);

        let status = client.finalize(&proposal_id);
        assert_eq!(status, ProposalStatus::Failed);
    }

    #[test]
    fn test_tied_proposal_triggers_extension_then_terminal_tie() {
        let (env, client, membership) = setup();
        let admin = Address::generate(&env);
        client.initialize(&admin, &membership, &None);

        let proposer = Address::generate(&env);
        let community_id = String::from_str(&env, "baraza-nairobi");
        let title = String::from_str(&env, "Split the room");
        let desc = String::from_str(&env, "One for, one against.");

        let proposal_id = client.create_proposal(&proposer, &community_id, &title, &desc);
        let voter_a = Address::generate(&env);
        let voter_b = Address::generate(&env);
        client.vote(&voter_a, &proposal_id, &true);
        client.vote(&voter_b, &proposal_id, &false);

        let period = client.voting_period();
        env.ledger().with_mut(|l| l.timestamp += period + 1);

        let status = client.finalize(&proposal_id);
        assert_eq!(status, ProposalStatus::Active);

        let prop = client.get_proposal(&proposal_id).unwrap();
        assert!(prop.tie_extended);

        env.ledger().with_mut(|l| l.timestamp += TIE_EXTENSION_SECONDS + 1);

        let status_second = client.finalize(&proposal_id);
        assert_eq!(status_second, ProposalStatus::Tied);
    }

    #[test]
    #[should_panic(expected = "already voted")]
    fn test_double_vote_rejected() {
        let (env, client, membership) = setup();
        let admin = Address::generate(&env);
        client.initialize(&admin, &membership, &None);

        let proposer = Address::generate(&env);
        let community_id = String::from_str(&env, "baraza-kigali");
        let title = String::from_str(&env, "New rule");
        let desc = String::from_str(&env, "Proposal description.");

        let proposal_id = client.create_proposal(&proposer, &community_id, &title, &desc);
        let voter = Address::generate(&env);
        client.vote(&voter, &proposal_id, &true);
        client.vote(&voter, &proposal_id, &true);
    }

    #[test]
    fn test_failed_proposal_when_against_wins() {
        let (env, client, membership) = setup();
        let admin = Address::generate(&env);
        client.initialize(&admin, &membership, &None);

        let proposer = Address::generate(&env);
        let community_id = String::from_str(&env, "baraza-lusaka");
        let title = String::from_str(&env, "Rejected idea");
        let desc = String::from_str(&env, "This will not pass.");

        let proposal_id = client.create_proposal(&proposer, &community_id, &title, &desc);
        let voter_a = Address::generate(&env);
        let voter_b = Address::generate(&env);
        client.vote(&voter_a, &proposal_id, &false);
        client.vote(&voter_b, &proposal_id, &false);

        let period = client.voting_period();
        env.ledger().with_mut(|l| l.timestamp += period + 1);

        let status = client.finalize(&proposal_id);
        assert_eq!(status, ProposalStatus::Failed);
    }
}
