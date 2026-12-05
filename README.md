# Baraza Protocol — Soroban Smart Contracts

Open-source Stellar/Soroban smart contracts for **Baraza Protocol** ([https://barazaprotocol.com](https://barazaprotocol.com)) — non-custodial group treasury, democratic 1-member-1-vote governance, and payment attestation infrastructure for African Chamas, SACCOs, Stokvels, and savings groups.

## Deployed Soroban Contracts (Stellar Mainnet)

Deployed `2026-11-08T21:31:27Z` (see [`contracts/stellar/addresses/mainnet.json`](contracts/stellar/addresses/mainnet.json)):

| Contract | Mainnet Contract ID | Role |
|---|---|---|
| `community_registry` | `CBLUCYLTCBZT4LLCTKNW6EDWVPVT6CGL32TEP735CPJZM33WPY67JIYZ` | Canonical group registry, type, and governance rules |
| `membership` | `CCSAYUOSJ5DK6WUHDD473SFV3EJ2EWMER62JEAIHZQU2ACMC7L3EUNYP` | Non-transferable group membership & standing |
| `governance` | `CAD5Q25GHFHUCB4P3AFTAD7ZGBM4QQZJTPHZSNBMXG2LCWYXBU7LOW6X` | 1-member-1-vote proposals, quorum, and threshold checks |
| `treasury_vault` | `CA3H342NLQ2LHAN2MDRS6JS7C5MYK3GM7S4T3RMRMZLCGCSDLRVI6BZA` | Non-custodial vault & multi-officer payout release |
| `payment_attestation` | `CAFSEBPPXZWIAUGCKWFBCNTZKRD44C5SEPTCTAQRLDFPRY444WX5E4OL` | On-chain cryptographic receipts for off-chain mobile-money dues |

Testnet addresses are tracked in [`contracts/stellar/addresses/testnet.json`](contracts/stellar/addresses/testnet.json).

## Architecture & Specifications

- **Interface Specification:** [`interface/SPEC.md`](interface/SPEC.md)
- **Multichain Ownership ADR:** [`docs/adr/ADR-010-multichain-functional-ownership.md`](docs/adr/ADR-010-multichain-functional-ownership.md)

## Build & Test

```bash
cd contracts/stellar
cargo test --workspace
```

## License

Apache-2.0 — see [`LICENSE`](LICENSE).
