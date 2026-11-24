# Database encryption proof

This proof covers the 1.8-era database `encrypt` filter on the immediate record path.

## What is exercised

- `encrypt=true` and `filters:["encrypt"]` on `string`, `varchar`, `text`, `mediumtext` and
  `longtext` attributes, including the reference minimum size of 150 characters. Other types and
  string formats keep rejecting encryption.
- Single immediate create and update seal the plaintext with the configured
  `_APP_OPENSSL_KEY_V{current}` key. The row stores the AES-128-GCM envelope; the HTTP response and
  the event payload keep the caller's plaintext.
- Single GET, LIST, relation expansion and transaction views decrypt the envelope. An invalid or
  missing envelope becomes `null`; a missing key fails the request with 500 instead of returning
  ciphertext.
- An encrypted collection bypasses `platform_list_cache`, so neither plaintext nor envelopes are
  written there.
- Envelope format: `{"data":<base64 ciphertext>,"method":"aes-128-gcm","iv":<hex 12 bytes>,
  "tag":<hex 16 bytes>,"version":"<n>"}`. It is the exact format emitted by
  `src/Appwrite/Migration/Version/V15.php:encryptFilter` and opened by
  `crates/utopia/auth/src/secrets.rs::Legacy::open`.

## Deliberate limits

- Deferred/transaction writes, bulk writes and nested relationship writes of an encrypted value
  still answer `501`. No plaintext reaches storage on those paths.
- A unit upsert that supplies an encrypted value also answers `501`; an upsert that omits the
  attribute keeps its existing envelope.
- Encryption keys are read with the envelope's own version, so rotated keys remain readable while
  new writes use `_APP_OPENSSL_KEY_CURRENT`. Rotating `_APP_OPENSSL_KEY_CURRENT` to a version
  without a configured `_APP_OPENSSL_KEY_V{n}` fails new encrypted writes before any row is
  written.

## Running the proof

```sh
cd crates/fullboard/migration
cargo run -p fullboard-migration -- projects-sql < fixtures/database-encryption-projects.jsonl
cargo run -p fullboard-migration -- databases-sql < fixtures/database-encryption-databases.jsonl
cargo run -p fullboard-migration -- collections-sql < fixtures/database-encryption-collections.jsonl
```

Load the three SQL streams into the local `PLATFORM` D1 database, copy
`fixtures/database-encryption.dev.vars` to `crates/fullboard/worker/.dev.vars`, start Wrangler, then
run the manifest against the reference and candidate endpoints:

```sh
cargo run -p fullboard-migration -- parity-http <reference> <candidate> \
  crates/fullboard/migration/scenarios/database-encryption.json
```

Finally run `fixtures/database-encryption-proof.sql` on the candidate D1 state. The expected values
are listed in its comments.