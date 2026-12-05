# ADR-010: Multichain Functional Ownership & Single-Owner Domain Isolation

* **ADR ID:** `ADR-010`
* **Status:** `RATIFIED WITH REV A MODIFICATIONS (Supersedes ADR-001, ADR-002, and ADR-003)`
* **Date:** November 8, 2026 (Rev A applied November 9, 2026)
* **Author:** Simon Wandera — Principal Systems Architect & Lead Backend Engineer (`simonbwire95@gmail.com` / `bwires947@gmail.com`)
* **Supersedes:** [`ADR-001`](./ADR-001-single-chain-per-community.md), [`ADR-002`](./ADR-002-stellar-only-launch-scope.md), [`ADR-003`](./ADR-003-postgres-cache-chain-canonical.md)
* **Governing SAD:** [`SAD-BARAZA-MULTICHAIN-v3.0`](../sad/SAD-BARAZA-MULTICHAIN-v3.0.md) (`BP-SPEC-UPGRADE-V3` / `ECP-2026-003 Rev A`)
* **Baseline Commit:** `d32ef3a20513fc0f7ef78056fc6082a4fbe48dcd` (`dev` branch)

---

## 1. Context & Problem Statement

Earlier iterations of the Baraza Protocol repository ([`ADR-001`](./ADR-001-single-chain-per-community.md), [`ADR-002`](./ADR-002-stellar-only-launch-scope.md), [`ADR-003`](./ADR-003-postgres-cache-chain-canonical.md)) replicated identical smart contracts (`treasury_vault`, `governance`, `membership`, `payment_attestation`) across Stellar Soroban, Solana, and EVM. That replication created ambiguity around which blockchain was authoritative for community funds, member standing, and governance execution.

At the same time, our launch mandate requires **Stellar Soroban** to serve as the complete, standalone core for community money, member standing, and M-Pesa/bank settlement, while allowing communities or institutional partners to optionally attach specialized capabilities on Solana (SPL Token-2022 non-transferable credentials), EVM on an allow-listed set of chains (Base, Ethereum, Polygon, etc. for Nouns Builder v2 / BuilderOSS patronage auctions and token-weighted governance), and Avalanche L1 (permissioned institutional audit records).

---

## 2. Decision (Principles 6–9 & Core Invariants)

`ADR-010` formally supersedes [`ADR-001`](./ADR-001-single-chain-per-community.md), [`ADR-002`](./ADR-002-stellar-only-launch-scope.md), and [`ADR-003`](./ADR-003-postgres-cache-chain-canonical.md). Rather than replicating identical smart contracts across chains, Baraza Protocol assigns **strictly one chain per functional domain**:

1. **`[HOLY]` `I-DOMAIN-OWNER-1` (One Owner Per Function — Principle 6):** Every protocol capability is authoritative on exactly one blockchain, while other chains and PostgreSQL only read or project that state.
2. **`[HOLY]` `I-NO-BRIDGE-1` (Zero Cross-Chain Value Bridges — Principle 7):** Financial value never crosses chains via synthetic wrappers or bridges; value moves strictly on the chain that owns that asset class.
3. **`[HOLY]` `I-CORE-COMPLETE-1` (Additive Chain Modules — Principle 8):** Every community operates completely on Stellar Soroban alone; Solana, allow-listed EVM chains, and Avalanche attach strictly as optional, single-purpose modules.
4. **`[HOLY]` `I-INDEX-NON-AUTH-1` (Rebuildable Postgres Index — Principle 9):** PostgreSQL is partitioned into a rebuildable chain projection index (Partition A) and an evidence-backed fiat accounting journal (Partition B), and database rows alone never authorize a treasury payout.
5. **`[HOLY]` `I-VERIFY-UNCONDITIONAL-1` (Mandatory Upstream Verification):** Carrier and payment aggregator webhooks are untrusted hints that cannot advance order or ledger state without an unconditional upstream provider status query and 2-of-N attestation.
6. **`[HOLY]` `I-ATOMIC-INGRESS-1` (Single-Transaction Activation):** Order confirmation, double-entry journal posting (via canonical `apply_dues_ingress`), and membership activation execute inside one atomic PostgreSQL stored procedure (`public.process_verified_ingress_and_activate`) with row-level locking (`FOR UPDATE`).

---

## 3. Multichain Functional Ownership Matrix (`C8`, `C10`)

| Functional Domain | Authoritative Owner | Secondary Chain Role | Canonical Contracts | State Authority |
| --- | --- | --- | --- | --- |
| **Community Treasury & Fiat Rails** | **Stellar Soroban** | Read-only index | `treasury_vault`, `payment_attestation` | On-chain vault + 2-of-N attestation (Founder Multisig controls SignerSet & epoch; Community Council controls vault release) |
| **Community Standing & Lifecycle** | **Stellar Soroban** | Projected to Solana | `community_registry`, `membership` | On-chain standing sequence (`join_with_quorum` / `admin_join` behind 2-of-N) |
| **Non-Transferable Credentials** | **Solana** | Derived projection | `baraza_credentials` (Token-2022) | 2-of-N signed Stellar attestation |
| **NFT Auctions & Token Governance** | **EVM, on an allow-listed set of chains** (Base, Ethereum, Polygon, etc.) | Isolated module | `Manager.sol`, `Auction.sol`, `Governor.sol` | EVM `Treasury.sol` (EVM assets on that chain only; per-chain config entry) |
| **Institutional Audit Records** | **Avalanche L1** | Permissioned ledger | `InstitutionRecordRegistry.sol` | Stellar tx hash reference (hash-only, zero PII) |

---

## 4. Consequences

* **Stellar Soroban Core (`contracts/stellar`):** Owns all community treasuries, 2-of-N M-Pesa/Kotani/Minisend/Paystack attestations, rotating council multisig releases, Next-of-Kin failover, and member standing (`Pending`, `Active`, `Suspended`, `Expired`, `Recovered`). Platform-level `SignerSet` and epoch rotation are governed by a **2-of-3 Founder Multisig** (`C8`), strictly separated from operational attestation signers and community councils.
* **Solana Legacy Program Fencing (`programs/`):** Legacy `treasury_vault`, `payment_attestation`, and `governance` Anchor programs are fenced from deployment so Solana never holds or moves community funds. Only `baraza_credentials` (Token-2022 `NonTransferable` + `PermanentDelegate`) is deployed for optional credential projection.
* **Chain-Agnostic EVM Module (`C10`):** `EvmAuctionAdapter` is chain-agnostic: chain ID, contract addresses, and allowed assets come strictly from a per-chain config entry (`Base`, `Ethereum`, `Polygon`, etc.), never hardcoded in adapter logic. Adding a chain is a config entry plus that chain's security and legal clearance. EVM governance votes can only move assets held inside `Treasury.sol` on that specific EVM chain and can never authorize a Stellar vault release or fiat payout.
