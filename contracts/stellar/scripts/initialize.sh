#!/usr/bin/env bash
# Call quorum-hardened initialization on each deployed Soroban contract.
# Must be run after deploy.sh — reads addresses from addresses/<network>.json.
#
# Usage:
#   ADMIN_ADDRESS=G... \
#   FOUNDER_ADDRESSES_JSON='["G...","G...","G..."]' \
#   INITIAL_SIGNERS_JSON='["G...","G..."]' \
#     ./initialize.sh
#
# Optional env vars:
#   STELLAR_NETWORK=testnet|mainnet   (default: testnet)
#   SOURCE_ACCOUNT=my-account         (default: default)
#   FOUNDER_THRESHOLD=2               (default: 2; minimum: 2)
#   ATTESTATION_THRESHOLD=2           (default: 2; minimum: 2)

set -euo pipefail

NETWORK="${STELLAR_NETWORK:-testnet}"
SOURCE="${SOURCE_ACCOUNT:-default}"
WORKSPACE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ADDRESSES_FILE="${WORKSPACE_DIR}/addresses/${NETWORK}.json"

FOUNDER_THRESHOLD="${FOUNDER_THRESHOLD:-2}"
ATTESTATION_THRESHOLD="${ATTESTATION_THRESHOLD:-2}"

# ── Fail-closed quorum validation (ECP-2026-003 Rev A C8) ────────────────────
if [[ -z "${FOUNDER_ADDRESSES_JSON:-}" ]]; then
  echo "ERROR: FOUNDER_ADDRESSES_JSON must be set as a JSON array of at least 3 distinct founder addresses." >&2
  exit 1
fi

if [[ -z "${INITIAL_SIGNERS_JSON:-}" ]]; then
  echo "ERROR: INITIAL_SIGNERS_JSON must be set as a JSON array of at least 2 distinct attestation signer addresses." >&2
  exit 1
fi

node -e '
const foundersRaw = process.env.FOUNDER_ADDRESSES_JSON || "";
const signersRaw = process.env.INITIAL_SIGNERS_JSON || "";
const founderThreshold = Number(process.env.FOUNDER_THRESHOLD || "2");
const attestationThreshold = Number(process.env.ATTESTATION_THRESHOLD || "2");

let founders, signers;
try {
  founders = JSON.parse(foundersRaw);
} catch {
  console.error("ERROR: FOUNDER_ADDRESSES_JSON is not valid JSON.");
  process.exit(1);
}
try {
  signers = JSON.parse(signersRaw);
} catch {
  console.error("ERROR: INITIAL_SIGNERS_JSON is not valid JSON.");
  process.exit(1);
}

if (!Array.isArray(founders) || founders.some((a) => typeof a !== "string" || a.trim().length === 0)) {
  console.error("ERROR: FOUNDER_ADDRESSES_JSON must be a JSON array of non-empty Stellar addresses.");
  process.exit(1);
}
if (!Array.isArray(signers) || signers.some((a) => typeof a !== "string" || a.trim().length === 0)) {
  console.error("ERROR: INITIAL_SIGNERS_JSON must be a JSON array of non-empty Stellar addresses.");
  process.exit(1);
}

const cleanFounders = founders.map((a) => a.trim());
const cleanSigners = signers.map((a) => a.trim());
const uniqueFounders = new Set(cleanFounders);
const uniqueSigners = new Set(cleanSigners);

if (uniqueFounders.size < 3 || uniqueFounders.size !== cleanFounders.length) {
  console.error(`ERROR: Quorum guard rejected FOUNDER_ADDRESSES_JSON: require >= 3 distinct founder addresses (got ${uniqueFounders.size} unique of ${cleanFounders.length}).`);
  process.exit(1);
}
if (uniqueSigners.size < 2 || uniqueSigners.size !== cleanSigners.length) {
  console.error(`ERROR: Quorum guard rejected INITIAL_SIGNERS_JSON: require >= 2 distinct attestation signer addresses (got ${uniqueSigners.size} unique of ${cleanSigners.length}).`);
  process.exit(1);
}

for (const s of uniqueSigners) {
  if (uniqueFounders.has(s)) {
    console.error(`ERROR: Founders and operational attestation signers must be strictly disjoint (overlap detected: ${s}).`);
    process.exit(1);
  }
}

if (!Number.isInteger(founderThreshold) || founderThreshold < 2 || founderThreshold > uniqueFounders.size) {
  console.error(`ERROR: Invalid FOUNDER_THRESHOLD=${founderThreshold} (must be integer between 2 and ${uniqueFounders.size}).`);
  process.exit(1);
}
if (!Number.isInteger(attestationThreshold) || attestationThreshold < 2 || attestationThreshold > uniqueSigners.size) {
  console.error(`ERROR: Invalid ATTESTATION_THRESHOLD=${attestationThreshold} (must be integer between 2 and ${uniqueSigners.size}).`);
  process.exit(1);
}
'

if [[ ! -f "${ADDRESSES_FILE}" ]]; then
  echo "ERROR: ${ADDRESSES_FILE} not found — run deploy.sh first." >&2
  exit 1
fi

if [[ -z "${ADMIN_ADDRESS:-}" ]]; then
  echo "ERROR: ADMIN_ADDRESS must be set to a Stellar G-account (for community_registry & governance)." >&2
  exit 1
fi

# ── Read contract IDs ─────────────────────────────────────────────────────────
read_id() {
  grep "\"$1\"" "${ADDRESSES_FILE}" | sed 's/.*: "\(.*\)".*/\1/'
}

PAYMENT_ATTESTATION_ID=$(read_id "payment_attestation")
TREASURY_VAULT_ID=$(read_id "treasury_vault")
COMMUNITY_REGISTRY_ID=$(read_id "community_registry")
MEMBERSHIP_ID=$(read_id "membership")
GOVERNANCE_ID=$(read_id "governance")

invoke() {
  local contract="$1"; shift
  stellar contract invoke \
    --id "${contract}" \
    --source "${SOURCE}" \
    --network "${NETWORK}" \
    -- "$@"
}

echo "==> Initializing contracts on ${NETWORK}..."

echo "  payment_attestation (initialize_with_quorum)..."
invoke "${PAYMENT_ATTESTATION_ID}" initialize_with_quorum \
  --founders "${FOUNDER_ADDRESSES_JSON}" \
  --founder_threshold "${FOUNDER_THRESHOLD}" \
  --initial_signers "${INITIAL_SIGNERS_JSON}" \
  --attestation_threshold "${ATTESTATION_THRESHOLD}"

echo "  community_registry..."
invoke "${COMMUNITY_REGISTRY_ID}" initialize --owner "${ADMIN_ADDRESS}"

echo "  membership (initialize_with_quorum)..."
invoke "${MEMBERSHIP_ID}" initialize_with_quorum \
  --registry "${COMMUNITY_REGISTRY_ID}" \
  --founders "${FOUNDER_ADDRESSES_JSON}" \
  --founder_threshold "${FOUNDER_THRESHOLD}" \
  --initial_signers "${INITIAL_SIGNERS_JSON}" \
  --attestation_threshold "${ATTESTATION_THRESHOLD}"

echo "  governance..."
invoke "${GOVERNANCE_ID}" initialize \
  --admin "${ADMIN_ADDRESS}" \
  --membership "${MEMBERSHIP_ID}" \
  --voting_period null

echo ""
echo "==> All contracts initialized."
echo ""
echo "Note: treasury_vault requires per-community initialization."
echo "Call: stellar contract invoke --id ${TREASURY_VAULT_ID} -- initialize"
echo "  --community_id <id> --token <token_address>"
echo "  --signers '[\"G...\",\"G...\"]' --threshold <n>"
