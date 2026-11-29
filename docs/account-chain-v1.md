# Account chain v1

The wire format is deterministic CBOR. A record is an array of three byte strings containing the encoded body, author signature and possession signature. An envelope may occupy at most 8192 bytes. Definite lengths, shortest encodings and exact field types are required. Trailing bytes invalidate the record.

The body is an eight-element array in this order.

| Field | Encoding |
| --- | --- |
| Operation | Text: `conversations.chain.v1/genesis`, `conversations.chain.v1/add` or `conversations.chain.v1/revoke` |
| Service | Nonempty text identifying the service namespace |
| Account | Nonempty stable account identifier, compared exactly |
| Chain nonce | Lowercase hex of 32 random bytes generated at genesis and repeated on each record |
| Sequence | Unsigned 32-bit integer, starting at zero and increasing by one |
| Parent | Lowercase hex SHA-256 of the previous encoded body, or empty text at genesis |
| Signer and target (two fields) | Each is lowercase hex of a 65-byte uncompressed SEC1 P-256 public key |

The genesis head identifies the chain. Each parent digest commits to the preceding history. Hashing the body allows equivalent ECDSA signatures on the same statement to identify the same head. The author signs the exact encoded body with ECDSA P-256 and SHA-256, using a 64-byte, big-endian r || s signature. At genesis the signer equals the target. Every later signer must be active immediately before the transition. An add requires a previously unused target and its signature over the CBOR array [`conversations.chain.v1/possession`, encoded body as a byte string]. Genesis and revoke carry an empty possession field. An add permanently records its signer as parent. A current member may revoke itself or an active descendant. Revocation permanently removes the entire target subtree. Revoking the founder empties the chain. Replacing a device that added others therefore also costs those descendants their membership if the old device is revoked. The operation field reserves room for a future retirement type. Verifiers reject every unknown type, including retirement, until its semantics are agreed.

Both verifiers take the expected service and account, the independently verified key and **the exact head it endorsed**, an optional previously accepted sequence and digest, the proposed complete history, and a candidate key. The caller must authenticate and retain the anchor endorsement outside this verifier. A known key appearing in a directory-supplied chain cannot establish a pin. Successful verification returns the tip digest and whether the candidate is active. A shorter history or a conflicting digest at a pinned sequence is rejected. Callers must serialize durable head updates, retain fork evidence and apply their own grant scopes when admission is implemented.

The shared vectors in `frontend/src/lib/fixtures/account-chain-v1.json` encode complete signed records in hex and give the expected result for each ordered history.
