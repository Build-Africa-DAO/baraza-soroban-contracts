# Baraza Module Interface (chain-agnostic)

Every chain adapter implements these operations with identical observable
behavior. The community experience is the same on every chain; only the
implementation differs. The Stellar reference in `contracts/stellar` is canonical
where any ambiguity exists.

## Modules

Standard core (every community): Community Registry, Membership, Governance and
Proposals, Voting, Treasury (multisig), Contribution Tracking, basic reporting.
Type-unlocked or opt-in: Reputation, Token, Season Artifact, Asset Ownership,
Credit Flow (license-gated).

## Canonical Data Types & Enums (Phase 1)

### `ProposalStatus`
- `Active`: Voting is open until `deadline`.
- `Cooldown`: Voting closed; quorum and majority approval met. Mandatory post-vote review window active (minimum 24 hours).
- `Executable`: Cooldown elapsed without veto; ready for M-of-N council payout authorization.
- `Executed`: Payout or council rotation confirmed settled on-chain.
- `Rejected`: Quorum unmet or Against >= For upon deadline expiry (or deadlock after 48h tie extension).
- `Vetoed`: Veto submitted by Admin or Council multisig during cooldown. Encumbrance released.
- `Cancelled`: Proposal withdrawn by proposer or admin before voting deadline.
- `Expired`: Executable proposal not disbursed within 7-day post-cooldown execution window.

### Structs
- `BoundRecipient`: `(recipient_address: Option<Address>, recipient_phone_hash: BytesN<32>, bank_recipient_code: String, amount_minor: i64)`
- `FinancialPayload`: `(total_amount_minor: i64, primary_recipient: BoundRecipient, recipients_merkle_root: BytesN<32>, payload_hash: BytesN<32>)`
- `ParticipationReceipt`: `(cast_at: u64, vote_commitment: BytesN<32>)`
- `CouncilConfig`: `(community_id: BytesN<32>, term_number: u32, signers: Vec<Address>, threshold_small_minor: i64, min_signers_large: u32, term_starts_at: u64, term_ends_at: u64, grace_period_secs: u64)`

## Operations

`createCommunity(config) -> communityId`
  Registers a community with its governance and treasury configuration.
  Effect: a new community exists with the caller as initial admin.
  Emits: `CommunityCreated`.

`addMember(communityId, account, role)`
  Pre: caller authorized per community config.
  Effect: account is a member with the given role. `isMember` becomes true.
  Emits: `MemberAdded`.

`removeMember(communityId, account)`
  Pre: caller authorized.
  Effect: account is no longer a member.
  Emits: `MemberRemoved`.

`createProposal(communityId, proposal) -> proposalId`
  Pre: caller is a member. If financial payout, `financialPayload` is mandatory with `amount_minor > 0` and valid payload hash (I-PAYLOAD-BIND-1).
  Effect: a proposal opens for voting per config.
  Emits: `ProposalCreated`.

`vote(communityId, proposalId, choice)` (or `castVoteCommitment`)
  Pre: caller is a member, proposal in `Active` status, `now <= deadline`, caller has not already voted.
  Effect: stores `ParticipationReceipt`; emits participation receipt without publishing choice (I-PRIVACY-ROLL-1).
  Emits: `VoteParticipationRecorded(voter, voteCommitment, timestamp)`.

`finalizeProposal(communityId, proposalId)`
  Pre: `now > deadline` strictly enforced (I-TIMELOCK-1: no early fast-track).
  Effect: if quorum and approval met, transitions to `Cooldown` with `cooldownEndsAt = max(now, deadline) + cooldown_seconds`; if tied on first deadline, grants single 48h tie extension.
  Emits: `ProposalFinalized(status, cooldownEndsAt)`.

`vetoProposal(communityId, proposalId, reasonHash)`
  Pre: proposal in `Cooldown` status, `now <= cooldownEndsAt`. Caller is Admin or Council multisig; caller cannot be proposer or bound recipient (I-VETO-1, I-COI-1).
  Effect: transitions proposal to `Vetoed`; atomically releases encumbrance.
  Emits: `ProposalVetoed(proposalId, reasonHash)`.

`consumeForExecution(communityId, proposalId, expectedPayloadHash)`
  Pre: caller is authorized Treasury Vault; proposal is `Executable` (`now > cooldownEndsAt`), not vetoed, not executed, payload hash matches.
  Effect: transitions proposal to `Executed`.
  Emits: `ProposalExecuted(proposalId)`.

`transferTreasury(communityId, to, amount)` / `executeBoundPayout(...)`
  Pre: an executed proposal authorizes the transfer; payload matches bound recipient and amount exactly (I-PAYLOAD-BIND-1); council threshold met; neither proposer nor recipient in approving signers (I-COI-1).
  Effect: treasury transfer executes per the community council multisig.
  Emits: `TreasuryTransferred`.

`rotateCouncilSigners(communityId, electionProposalId, newSigners, minSigners, termStartsAt, termEndsAt)`
  Pre: election proposal passed and completed cooldown (I-COUNCIL-NOK-1).
  Effect: updates active council signers; outgoing council transitions to 72h grace handover (QoL-4).
  Emits: `CouncilRotated`.

`registerCouncilNoK(communityId, councilSigner, nokBackupSigner, nokIdentityHmac)`
  Pre: caller is authorized council signer.
  Effect: registers Next-of-Kin failover backup signer and identity hash.
  Emits: `CouncilNoKRegistered`.

`elevateNoKSigner(communityId, proposalId, inactiveSigner, attestingSigners)`
  Pre: proposal in `Executable` status; primary signer inactive $>48$ hours post-cooldown (dead-man switch) OR $M-1$ council peer attestation.
  Effect: grants proposal-scoped signing authority to registered Next-of-Kin backup.
  Emits: `NoKElevated`.

`setMemberNoKCommitment(communityId, member, nokBeneficiaryHmac, updatedAt)`
  Pre: caller is member.
  Effect: stores encrypted Next-of-Kin commitment hash for succession (Kenya DPA 2019).
  Emits: `MemberNoKUpdated`.

`recordMemberActivityHeartbeat(communityId, member, timestamp)`
  Pre: caller authorized or member action (vote, payment).
  Effect: updates UFAA 36-month dormancy tracking timestamp.

`recordContribution(communityId, account, amount, ref)`
  Records a member contribution. Non-custodial: this records the contribution,
  it does not move money.
  Emits: `ContributionRecorded`.

`mintSeasonArtifact(communityId, account, season)`
  Opt-in (fundraising). Records a voluntary season buy-in.
  Emits: `SeasonArtifactMinted`.

`resolveAssetOwnership(communityId, season)`
  Opt-in. When the treasury goal threshold for a season is met, ownership of the
  season's shared assets resolves to that season's beneficiaries.
  Emits: `AssetOwnershipResolved`.

## Reads

- `isMember(communityId, account) -> bool`
- `getProposal(communityId, proposalId) -> proposal`
- `getTreasury(communityId) -> balance/config`
- `getCouncil(communityId) -> CouncilConfig`
- `getContribution(communityId, account) -> history`

## Behavior tests an adapter must pass

- **I-TIMELOCK-1:** Finalization before `deadline` strictly fails even if 100% of snapshot members have voted.
- **I-TIMELOCK-1:** A passed proposal must wait in `Cooldown` for at least `cooldown_seconds` (default 24h) before execution.
- **I-PAYLOAD-BIND-1:** A treasury disbursement fails unless `proposal_id`, `recipient`, `amount_minor`, and `payload_hash` match the bound proposal payload exactly.
- **I-VETO-1:** Veto succeeds only during active `Cooldown`; rejected before voting closes or after cooldown elapses.
- **I-COI-1:** A proposal creator or bound recipient cannot veto or co-sign the execution of their own proposal.
- **I-PRIVACY-ROLL-1:** Voting events emit `(voter, vote_commitment, timestamp)` without exposing whether the vote was For or Against.
- **I-COUNCIL-NOK-1:** Payout execution requires active council member signatures; inactive signers $>48$h post-cooldown can be replaced by registered Next-of-Kin.
- A non-member cannot create a proposal or vote.
- A member cannot vote twice on one proposal.
- Every state-changing operation emits its event.
- All invariants hold identically to the Stellar reference.
