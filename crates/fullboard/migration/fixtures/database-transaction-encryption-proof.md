# Database transaction encryption proof

This proof covers the 1.8-era database `encrypt` filter on the deferred (transaction) and bulk
record paths, on top of the immediate path covered by `database-encryption-proof.md`.

## What is exercised

- Deferred single create through `POST /v1/databases/{db}/collections/{coll}/documents` with a
  `transactionId`, and through `POST /v1/databases/transactions/{id}/operations`.
- Deferred single update and upsert (`PATCH` and `PUT` with a `transactionId`), plus deferred bulk
  create and bulk upsert with a `transactionId`.
- Each staged write validates the plaintext, then stores the envelope in the transaction journal,
  the pending view, the upsert input and the commit patch. The HTTP response of the staging call
  and the transaction read keep the caller's plaintext; a read outside the transaction does not
  see the pending row.
- Commit writes the staged envelope to `platform_data_records`. Neither the row nor the journal
  tables hold the submitted plaintext (the proof scans `platform_transaction_operations`, `views`,
  `patches` and `baselines`).
- Events keep the caller's plaintext. A deferred write stages only the envelope, so the committed
  outbox payload is revealed just after the commit batch; the proof asserts no event carries
  `aes-128-gcm`.
- Rollback (`PATCH {rollback:true}`) marks the transaction `failed`, deletes its journal and writes
  no record; the seeded document keeps the value committed by the earlier transaction.
- Commit failure (a valid encrypted create staged beside an invalid attribute) fails the whole
  transaction before replay: neither the valid nor the invalid row exists and no event is
  published.
- Immediate bulk create (`POST .../documents` with `documents`) and immediate bulk upsert
  (`PUT .../documents` with `documents`) seal each row, decrypt the response and bind a per-row
  plaintext overlay into the event, so a batch never swaps a row for its neighbour's payload.
- Deferred bulk create and deferred bulk upsert stage the envelope in each row payload, pending
  view, upsert input and upsert defaults; the commit replay writes the envelope and the committed
  events are revealed with the other deferred events.

## Deliberate limits

- Nested relationship writes of an encrypted value still answer `501`, including through an
  immediate parent write; the child schema is validated by the historical refusal path.
- A deferred update or upsert that mixes an operator with a supplied encrypted value answers `501`.
  Operators are evaluated at commit against the stored envelope and cannot seal a supplied
  plaintext. Operators on other attributes of an encrypted collection keep working (the retained
  envelope is untouched).
- Bulk update and query mutations of a collection with an encrypted attribute keep the historical
  refusal; bulk create and bulk upsert are covered on both the immediate and deferred paths.
- Event plaintext is applied by a second D1 batch right after the commit batch. If that batch fails
  the rows stay committed and the events keep the envelope (ciphertext) rather than leaking a
  partial plaintext. The outbox is never written with cleartext before the record row exists.
- Envelope format is unchanged from the immediate proof: `{"data":<base64 ciphertext>,
  "method":"aes-128-gcm","iv":<hex 12 bytes>,"tag":<hex 16 bytes>,"version":"<n>"}`, emitted by
  `src/Appwrite/Migration/Version/V15.php:encryptFilter` and opened by
  `crates/utopia/auth/src/secrets.rs::Legacy::open`.

## Running the proof

```sh
cd crates/fullboard/migration
cargo run -p fullboard-migration -- projects-sql < fixtures/database-transaction-encryption-projects.jsonl
cargo run -p fullboard-migration -- databases-sql < fixtures/database-transaction-encryption-databases.jsonl
cargo run -p fullboard-migration -- collections-sql < fixtures/database-transaction-encryption-collections.jsonl
```

Load the three SQL streams into the local `PLATFORM` D1 database, copy
`fixtures/database-transaction-encryption.dev.vars` to `crates/fullboard/worker/.dev.vars`, start
Wrangler, then run the manifest against the reference and candidate endpoints:

```sh
cargo run -p fullboard-migration -- parity-http <reference> <candidate> \
  crates/fullboard/migration/scenarios/database-transaction-encryption.json
```

Finally run `fixtures/database-transaction-encryption-proof.sql` on the candidate D1 state. The
expected values are listed in its comments.

## Covered by

- `crates/fullboard/worker/src/records/schema.rs` — plaintext validation and the seal/reveal
  helpers shared by every write path.
- `crates/fullboard/worker/src/records/writes.rs` — immediate create, deferred create.
- `crates/fullboard/worker/src/records/writes/staged.rs` — deferred update and pending view.
- `crates/fullboard/worker/src/records/writes/upsert.rs` — deferred and immediate upsert.
- `crates/fullboard/worker/src/records/writes/bulk.rs` — immediate and deferred bulk create/upsert.
- `crates/fullboard/worker/src/records/writes/operations.rs` — transaction operations create.
- `crates/fullboard/worker/src/transactions/effects.rs` — commit/rollback event reveal.
- `crates/fullboard/worker/src/transactions.rs` — passes the Worker environment to the commit so the
  outbox payload can be revealed.