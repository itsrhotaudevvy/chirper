# Task `olm`: our own Olm and Megolm in `crates/chirper-olm`

**Owned:** `crates/chirper-olm/**` (new crate; the lead has added it to the workspace).
Used by `chirper-net-matrix` for end-to-end encryption. Pure, synchronous, storage-agnostic,
`#![forbid(unsafe_code)]`, no client or crypto library beyond the vetted primitives of
`docs/specs/README.md` rule 3 (`x25519-dalek`, `ed25519-dalek` (check the lockfile; add the
lockfile's version if present, else the latest 2.x, and report it), `aes`, `cbc`, `hmac`, `sha2`,
`hkdf`, `zeroize`, `rand`, `base64`, `serde`).

**References (read-only):** the pure-Go implementation in
`/Volumes/SSD/Code/Chirper/third_party/mautrix-go/crypto/goolm/` (account, ratchet, session,
megolm, message, pk, the SAS code if present) and its `*_test.go` files (port the vectors), plus the
mautrix-go olm/megolm usage in `third_party/mautrix-go/crypto/*.go` for how a client drives them.
Behaviour must match the Matrix specification for `m.olm.v1.curve25519-aes-sha2` and
`m.megolm.v1.aes-sha2`, so we interoperate with Element and every other client.

## Modules

| module | contents |
| --- | --- |
| `account` | Ed25519 signing key + Curve25519 identity key; one-time keys (generate N, mark published, remove on use, cap 100 unpublished), fallback key (current + previous); signing JSON per the Matrix canonical-JSON rules (`canonical_json` helper); identity keys and signed one-time keys as the JSON the `/keys/upload` endpoint takes. |
| `olm` | Sessions: outbound from (their identity key, their one-time/fallback key) with triple DH; inbound from a pre-key message (removes the used one-time key); Double Ratchet with the Olm KDF info strings ("OLM_ROOT", "OLM_RATCHET", "OLM_KEYS"), AES-256-CBC + HMAC-SHA256 (8-byte truncated MAC), message types 0 (pre-key) and 1 (normal), the protobuf-like Olm wire encoding (port it exactly), skipped message keys (cap 40 per chain, as libolm), `matches_inbound` for routing a pre-key message to an existing session. |
| `megolm` | Ratchet R0..R3 (4 × 32 bytes, advance by i), outbound group session (session id = its Ed25519 public key, message index, `session_key` export with signature), inbound group session from a session key or an exported key (`export_at(index)`, `import`), decrypt with replay detection hooks (return index), message format with Ed25519 signature check. |
| `sas` | SAS verification (`m.sas.v1`): X25519 exchange, HKDF info strings per the spec, emoji (the 64-entry table, copied from the spec with attribution) and decimal output, MAC calculation (`hkdf-hmac-sha256.v2`). |
| `pk` | `m.megolm_backup.v1.curve25519-aes-sha2` encryption and decryption (key backup), the recovery-key encoding (base58 with the 0x8B 0x01 prefix and parity byte). |
| `pickle` | Serialize every stateful object (account, olm session, outbound and inbound group sessions) to bytes and back, versioned, for the driver to seal in the secrets store. Format is ours (not libolm's pickle); include a version byte. |

All secret material in `Zeroizing`/`ZeroizeOnDrop`; `Debug` prints `[redacted]`.

## Tests

Port goolm's tests and vectors (account signing, olm session round trips, megolm encrypt/decrypt,
export/import at index, pk). Two in-memory accounts exchange 100 messages both ways across ratchet
turns, out of order, with a dropped message. Every parser rejects every truncation and single-bit
flip without panicking. Canonical JSON matches the spec's examples. The SAS emoji/decimal of a fixed
shared secret match a vector you derive from goolm (or the spec's test values if present).

Gates: `cargo test -p chirper-olm`, `cargo clippy -p chirper-olm --all-targets -- -D warnings`,
`cargo fmt -p chirper-olm --check`.
