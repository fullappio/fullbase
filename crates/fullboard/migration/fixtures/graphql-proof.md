# GraphQL adapter proof

Local evidence for the GraphQL adapter fixes. The suite uses two fresh isolated
D1 states seeded from the fixtures in this directory, then runs the frozen
manifest `scenarios/graphql.json` on both origins.

## Fixtures

| File | Contents |
| --- | --- |
| `graphql-projects.jsonl` | `parity-graph-a`, `parity-graph-b`, `parity-graph-disabled`, each with the key and service flags the manifest uses |
| `graphql-databases.jsonl` | TablesDB `parity-graph-db` in both tenants |
| `graphql-collections.jsonl` | Empty table `graph-items` with the text column `tag` |
| `graphql-users.jsonl` | `parity-graph-user` with the manifest credentials |
| `graphql-storage.jsonl` | Bucket `parity-graph-files` |

```sh
for f in projects databases collections users storage; do
  target/debug/fullboard-migration "$f-sql" < "crates/fullboard/migration/fixtures/graphql-$f.jsonl"
done
target/debug/fullboard-migration parity-http http://127.0.0.1:8080 http://127.0.0.1:8787 \
  crates/fullboard/migration/scenarios/graphql.json
```

## Observed divergences and the scenarios that pin them

1. **Errors on nullable fields discarded the partial data graph.** The adapter
   returned `{"data": null, "errors": [...]}` and no `path`. The reference
   (webonyx/graphql-php) keeps the successful fields, nulls the failed one and
   reports its path, as `tests/e2e/Services/GraphQL/AccountTest.php`
   (`data.accountUpdateName === null`, `errors[0].path === ["accountUpdateName"]`)
   and `TablesDB/AuthTest.php` require.
   Pinned by `graphql_partial_data_error_path` and `graphql_isolated_tenant`.

2. **The `data` key survived when execution produced no data.** graphql-php
   omits the key entirely (`ExecutionResult::toArray` only adds it when
   `data !== null`). Validation and syntax errors now serialize without it.
   Covered by the existing `graphql_no_query`, `graphql_limit_list_cost` and
   syntax-error paths; the manifest cannot express key absence, so the shape is
   asserted through `graphql_isolated_tenant` + `graphql_partial_data_error_path`
   and the no-`data` error responses in the local runs.

3. **Handler-written responses were replaced by a JSON envelope.** The reference
   marks the GraphQL response sent when a resolver's REST response is already
   sent, so a delete returns `204` with an empty body and a download returns the
   raw file bytes (`tests/e2e/Services/GraphQL/StorageServerTest.php`,
   `TablesDB/AuthTest.php`, `DatabaseServerTest.php`). The adapter returned
   `200 {"data": {"tablesDBDeleteRow": {"status": "OK"}}}` and a JSON object for
   downloads. The download path was observed fixed locally; the 204 path needs
   the final bundle build after the empty-body fix.
   Pinned by `graphql_delete_row_no_content` (204 + empty body SHA-256) and
   `graphql_file_download_streams_body` (file body SHA-256 + content type).

4. **Dynamic provider parameters were typed as strings.** `serviceAccountJSON`
   is declared with `Utopia\Validator\JSON\FCM`, mapped to the `Json` scalar by
   the reference (`GraphQL/Types/Mapper.php`) and passed as an object by
   `MessagingTest`. The generated metadata recorded `String`, so FCM provider
   creation failed GraphQL validation. The adapter now exposes it as `Json`;
   this was not re-run against the built worker because the final bundle build
   is deferred to the parent.

## Limits

- The FCM provider mutation is not part of the frozen manifest yet; the fixture
  key has no `providers.write` scope, and the provider catalogue scenarios cover
  it over REST. The type override is verified locally by introspection.
- A batch containing several handler-written responses keeps the first one. The
  reference is order-dependent there too because every resolver writes to the
  same Swoole response; this is not asserted.
- Debug extensions (`debugMessage`, `trace`) are not emitted; the reference
  only emits them outside production mode.
## Executable-schema audit proof

`graphql-proof.mjs` boots the built Worker on a fresh D1/R2 state and proves
the adapter end to end:

- introspection: scalar kinds, inherited model fields (`AttributeString`,
  `Row`), the `Policies` union, argument aliases (`projectGetOAuth2Provider`),
  `InputFile!`, `Json`, `Assoc`;
- variables, named fragments, aliases, `@skip`/`@include`, GET transport and
  the GET-mutation 405;
- a resolver error that keeps a successful sibling and reports `path`;
- a delete returning `204` with an empty body and a download returning the
  stored bytes and headers;
- batch shape (one item is an object, many are an array), the batch limit and
  the empty-query error;
- an unauthorized field and cross-project isolation;
- every advertised query and mutation field, called with generated arguments,
  must never surface the router's `general_route_not_found` detail. A field
  whose REST route is absent must answer the reference
  `general_feature_unsupported` message and no payload, and the sweep only
  accepts that for the audited fields in `docs/console-api-coverage.md`.
  Landing handlers do not fail the proof; a new missing handler does.

Run it with the same migration command as the manifest proof:

```sh
rm -rf /tmp/fullboard-graphql-state
(cd crates/fullboard/worker && CI=1 ./node_modules/.bin/wrangler d1 migrations apply \
  fullboard-platform-local --local --persist-to /tmp/fullboard-graphql-state)
node crates/fullboard/migration/fixtures/graphql-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-graphql-state/v3
```
