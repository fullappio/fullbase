# Collection delete proof

This proof covers deleting a TablesDB table that still has relationship columns,
rows and `manyToMany` junction rows.

## What is exercised

- `DELETE /v1/tablesdb/:databaseId/tables/:tableId` answers `204` for a table
  with a `oneToMany` two-way relationship, a `manyToMany` two-way relationship
  and an incoming one-way relationship, even while rows and junctions exist.
- The table row, its rows (`platform_data_records`), its attribute and index rows
  (`platform_collection_schema`) and its `manyToMany` junctions
  (`platform_record_relations`, parent or child side) are deleted in the same D1
  batch as the `table.delete` event.
- Inverse attributes declared on other tables (`parent`, `parents`) and one-way
  relationships declared on a peer table (`owner`) that point at the deleted
  table are removed with the keys they stored on those peer rows.
- Surviving tables and rows keep their unrelated relationship values. Repeating
  the delete answers `404 table_not_found`; the first delete never half-applies
  because the catalog row, schema, data and event share one batch.

## Running the proof

Import the dedicated profile into a fresh reference and candidate state:

```sh
cd crates/fullboard/migration
cargo run -p fullboard-migration -- projects-sql < fixtures/collection-deletes-projects.jsonl
cargo run -p fullboard-migration -- databases-sql < fixtures/collection-deletes-databases.jsonl
cargo run -p fullboard-migration -- collections-sql < fixtures/collection-deletes-collections.jsonl
cargo run -p fullboard-migration -- records-sql < fixtures/collection-deletes-records.jsonl
```

Load the four SQL streams into the local `PLATFORM` D1 database, start Wrangler,
then run the manifest against the reference and candidate endpoints:

```sh
cargo run -p fullboard-migration -- parity-http <reference> <candidate> \
  crates/fullboard/migration/scenarios/database-collection-deletes.json
```

Finally run `fixtures/collection-deletes-proof.sql` on the candidate D1 state.
The expected values are listed in its comments.