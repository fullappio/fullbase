# Text embeddings

`POST /v1/embeddings/text` proves the Worker's embeddings route added in
`crates/fullboard/worker/src/embeddings.rs`. It runs the Worker over a local D1
state and answers the provider itself through Miniflare's `outboundService`, so
no `appwrite-embedding` container, network or credential is needed.

## Reference behaviour

| Request | Model | Dimension | Provider call |
|---|---|---|---|
| `{"texts": ["a", "b"]}` | `nomic-embed-text` (default) | 768 | `{"model":"nomic-embed-text","texts":["a","b"]}` |
| `{"model": "nomic-embed-text", "texts": ["a"]}` | `nomic-embed-text` | 768 | same |
| `{"model": "all-minilm", "texts": ["a"]}` | `all-minilm` | 384 | same |
| `{"model": "embedding-gemma", "texts": ["a"]}` | — | — | none, `400` |
| `{"model": "bge-small", "texts": ["a"]}` | — | — | none, `400` |
| `{"texts": []}` | — | — | none, `200` `{total:0,embeddings:[]}` |

`texts` is a required array of at most `_APP_LIMIT_DATABASE_BATCH` (default
100) non-blank strings. Blank means only Unicode separators, format characters
or whitespace (`preg_match('/[^\p{Z}\p{Cf}\s]/u')`). The provider is called in
chunks of the reference's `APP_EMBEDDING_BATCH_LIMIT` (100), independent of the
request limit. A successful entry is
`{"model", "dimension", "embedding", "error": ""}`; a failed chunk contributes
one entry per text with `embedding: []` and
`error: "Error while generating embedding"`. If every text fails the route
answers `503 general_embedding_unavailable`; a provider `text_too_long` answer
answers `400 general_embedding_text_too_long` with the text's index in the
whole request.

Authorisation is the reference's `embeddings.write` scope: console admin mode
with a project membership, a standard project key holding the scope, or a
signed-in project user (the `users` role holds it). Guests, keys without the
scope and keys from another project are refused with the reference
`401 general_unauthorized_scope` / `401 user_unauthorized` shapes; an unsupported
credential is `501 user_auth_method_unsupported`.

## Configuration

| Variable | Default | Meaning |
|---|---|---|
| `_APP_EMBEDDING` | `enabled` | Any other value answers `403 general_service_disabled` before the provider is called |
| `_APP_EMBEDDING_ENDPOINT` | `http://appwrite-embedding:3000/embed` | Provider URL |
| `_APP_EMBEDDING_TIMEOUT` | `30000` | Per-attempt timeout in milliseconds |
| `_APP_EMBEDDING_API_KEY` | unset | Optional `Authorization: Bearer …` header; never logged or returned |
| `_APP_LIMIT_DATABASE_BATCH` | `100` | Maximum `texts` items per request |

The provider is retried twice (the adapter's default) on transport failures and
on `408`, `409`, `429` and `5xx`, with 500 ms then 1000 ms backoff. Input texts,
the provider error body and the optional API key never appear in a response or
a log line.

## Execution

Build the Worker and apply the migrations in a fresh local state:

```sh
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked

rm -rf /tmp/fullboard-embeddings-state
CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to /tmp/fullboard-embeddings-state

cd ../../..
node crates/fullboard/migration/fixtures/embeddings-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-embeddings-state/v3
```

The proof seeds two projects, each with its own key:

| Project | Key | Scopes |
|---|---|---|
| `embeddings-proof` | `standard_synthetic_embeddings_proof` | `embeddings.write` |
| `embeddings-proof` | `standard_synthetic_embeddings_proof_read` | `databases.read` |
| `embeddings-proof-other` | `standard_synthetic_embeddings_proof_other` | `embeddings.write` |

| Scenario | Expected |
|---|---|
| `valid_batch_nomic` | 200, two 768-dimensional vectors, exact provider payload, credential and texts absent from the response |
| `default_model_is_nomic` | omitted `model` uses `nomic-embed-text` |
| `all_minilm_dimension` | 384-dimensional vectors |
| `empty_texts_no_provider_call` | `{total:0,embeddings:[]}` and no provider request |
| `missing_texts` | 400 `Param "texts" is not optional.` |
| `invalid_texts` | 400 list/string validator description, no provider request |
| `blank_texts` | 400 for space, controls, NBSP, zero-width space and ideographic space |
| `unknown_model` | 400 whitelist description for unknown, `embedding-gemma` and `bge-small` |
| `oversized_batch` | 400 over 105 items |
| `text_too_long_index` | 400 `general_embedding_text_too_long`, index in the request, no retry |
| `partial_batch_failure` | 200, first 100 succeed, the failed five carry error entries |
| `all_texts_fail_503` | 503 `general_embedding_unavailable`, provider body not echoed |
| `provider_unreachable_503` | 503 when the transport fails |
| `guest_unauthorized` | 401 `User (role: guests) missing scopes (["embeddings.write"])` |
| `key_without_scope` | 401 `User (role: applications) …` |
| `project_isolation` | a key of another project is 401 in both directions |
| `other_project_key` | the other project's own key succeeds |
| `unsupported_credentials_501` | `Authorization` header is 501 `user_auth_method_unsupported` |
| `admin_mode_without_session` | 401 `user_unauthorized` |
| `wrong_method_404` | `GET` is `404 general_route_not_found` |
| `provider_disabled_403` | 403 `general_service_disabled` and no provider request |
| `missing_endpoint_503` | default container address attempted, 503 instead of fabricated vectors |