# Candidate freeze — Rust Worker on Cloudflare

**Branch:** `work/migration-rust-cloudflare`
**Frozen revision:** `bf68c3984b49fbfd1b6514dcdfeee2b0d504d906` — *Repair the migration tool and align account proofs*, 2026-11-25 02:57:22 UTC
**Frozen at:** 2026-11-25 02:57 UTC
**Reference:** Appwrite `f5ceb0b92ad128b13f81110b85f63d044d426654`
**Bundle:** `build/index_bg.wasm` — 30,288,526 bytes, SHA-256 `316822148ced4b7e03b1aedea04f78b0fcad0bd236b9bfaf822f6bc74dd596cd`
**Migrations:** 131 files, `0001_platform.sql` … `0200_jobs_events.sql`
**Verification:** `verify-candidate` exits `0` against the frozen manifest

This document records one freeze of the candidate release artifacts and the check that the
frozen manifest still matches them. It is candidate-side evidence only: nothing here claims
Appwrite A/B parity, a Cloudflare deployment or a Console build. Those require resources that
are absent from this machine (see [External blockers](#7-external-blockers)).

## 1. What was frozen

The candidate directory is `/tmp/opencode/candidate`, outside the repository. It contains the
release bundle plus the files a deployment reads around it:

| Input | Source in the repository |
|---|---|
| `build/` (9 files) | `crates/fullboard/worker/build/`, minus `build/.tmp` |
| `migrations/` (131 files) | `crates/fullboard/worker/migrations/*.sql` |
| `wrangler.toml` | `crates/fullboard/worker/wrangler.toml` |
| `entry.mjs` | `crates/fullboard/worker/entry.mjs` |
| `Cargo.lock` | repository root |
| `runtime_catalog.jsonl` | `crates/fullboard/runtime_catalog.jsonl` |

`build/.tmp` is `worker-build` scratch output and is excluded by the freeze tool whenever a
path component ends in `.tmp`; no such file existed at freeze time. The candidate contains no
`target/`, `node_modules/`, `.wrangler/` or `.git/` path.

**Inventory:** 144 artifacts, 30,874,509 bytes total — 131 migrations, 9 bundle/build files and
4 root files. The full inventory with per-file sizes and SHA-256 digests is in
[Appendix A](#appendix-a--artifact-inventory).

## 2. Bundle freshness

`build/index_bg.wasm` was written at 2026-11-25 02:44:49 UTC, after the last Worker source
change. Immediately before the freeze, both checks printed nothing:

```sh
find crates/fullboard/worker/src -name '*.rs' -newer crates/fullboard/worker/build/index_bg.wasm -print
find crates/fullboard/worker/migrations -name '*.sql' -newer crates/fullboard/worker/build/index_bg.wasm -print
```

Commits after the bundle build (`cee5030017`, `f480557755`, `dacb206085`, `abeec9a63e`,
`bf68c3984b`) touch documentation, proofs and migration-tool sources only; they do not touch
`crates/fullboard/worker/src` or `crates/fullboard/worker/migrations`. The bundle therefore
matches the frozen revision.

## 3. Tool provenance

The freeze and verify steps use the repository's `fullboard-migration` host binary, built from
the frozen revision with the pinned toolchain:

```sh
CARGO_TARGET_DIR=/tmp/opencode/freeze-target \
  cargo +1.99.1 build --locked --offline -p fullboard-migration
```

| Field | Value |
|---|---|
| Toolchain | `1.99.1` (`wasm32-unknown-unknown` not needed for the host tool) |
| Built from | `bf68c3984b49fbfd1b6514dcdfeee2b0d504d906` |
| Binary | `/tmp/opencode/freeze-target/debug/fullboard-migration` |
| Size | 122,088,672 bytes (debug build) |
| SHA-256 | `91e3a4dba607897a9e6d3c33fde68544157bf7bb853dd9c8dd004e882e3aa27c` |

Build note: the same command fails at `abeec9a63e` because that tree references two scenario
manifests (`scenarios/realtime-parity.json`, `scenarios/realtime-mqtt-parity.json`) that were
never committed, and because parts of the migration crate do not compile at that merge.
`bf68c3984b` repairs the tool; the build above succeeds at the frozen revision.

## 4. Working tree at freeze

`git status --porcelain` was empty and `HEAD` was unchanged before and after the freeze
(`bf68c3984b` → `bf68c3984b`). The freeze used `--allow-dirty`, so the manifest still records
the working-tree provenance:

| Manifest field | Value | Meaning |
|---|---|---|
| `working_tree.status_sha256` | `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855` | SHA-256 of an empty status list |
| `working_tree.diff_sha256` | `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855` | SHA-256 of an empty `git diff --binary HEAD` |
| `working_tree.untracked` | `[]` | No untracked paths at freeze time |

`e3b0c442…` is the SHA-256 of the empty byte string. The `--allow-dirty` mode is what writes
the `working_tree` block; its presence labels the manifest "dirty" in `check-candidate` output
even though the tree was clean.

The working copy is shared with other agents. A migration fixture was modified during the first
verification attempt and then committed as `d4ff50379d` (*Accept both compute-runtime bundle
layouts*), which changes only
`crates/fullboard/migration/fixtures/compute-runtime-proof.mjs`. It does not touch Worker
sources or migrations, so the frozen candidate is unaffected. Verification was therefore run
from a pristine detached worktree of the frozen revision rather than from the moving copy.

## 5. Verification result

```sh
git worktree add --detach /tmp/opencode/freeze-verify bf68c3984b49fbfd1b6514dcdfeee2b0d504d906
cd /tmp/opencode/freeze-verify
/tmp/opencode/freeze-target/debug/fullboard-migration \
  verify-candidate /tmp/opencode/candidate /tmp/opencode/candidate-manifest.json
```

| Check | Command | Result |
|---|---|---|
| Frozen artifacts | `verify-candidate /tmp/opencode/candidate <manifest>` | exit `0`, no output |
| Manifest audit | `check-candidate <manifest>` | exit `0`: `candidate manifest: 144 artifacts, 30874509 bytes, revision bf68c3984b…` |
| Independent re-hash | repository's prebuilt `target/debug/fullboard-migration` | exit `0` |

The manifest is `/tmp/opencode/candidate-manifest.json`:

| Field | Value |
|---|---|
| Manifest version | `1` |
| Reference | `f5ceb0b92ad128b13f81110b85f63d044d426654` |
| Candidate | `bf68c3984b49fbfd1b6514dcdfeee2b0d504d906` |
| Artifacts | 144, 30,874,509 bytes |
| Manifest size | 18,953 bytes |
| Manifest SHA-256 | `3d327d82499cd083100982792a9c041b05da1d3852cd9434c92a52c6dab9c681` |

`verify-candidate` compares the frozen revision, the recorded working-tree digests and every
artifact digest. A missing, changed or extra artifact fails the check; so does a checkout at a
different revision. Re-running it later requires a clean checkout of `bf68c3984b`, because the
shared working copy has since moved to `d4ff50379d` and any untracked path changes the
working-tree record.

## 6. Migrations

| Field | Value |
|---|---|
| Count | 131 |
| First | `0001_platform.sql` |
| Last | `0200_jobs_events.sql` |
| Duplicate numbers | none (131 files, 131 distinct numbers) |
| Numbering gaps | `0102`, `0115`–`0117`, `0120`–`0129`, `0141`, `0146`–`0199` |

The gaps are historical renumberings and reserved ranges, not missing artifacts of this freeze;
the frozen inventory is exactly the 131 files present in `crates/fullboard/worker/migrations`.
`0200_jobs_events.sql` is the highest-numbered migration and belongs to the D1 event/job
scheduling schema added for the Worker.

## 7. External blockers

These are outside the candidate artifacts and were not attempted here.

| Blocker | State |
|---|---|
| A/B parity vs the PHP reference | Not run. `php`, `composer` and `docker` are all absent (`command -v` returns nothing), so `run-ab-parity.sh --check` cannot pass and no reference endpoint exists. See [`ab-parity.md`](ab-parity.md). |
| Cloudflare deployment | Not attempted. No account credentials, D1 database, R2 buckets, Queues, Durable Objects or ingress exist on this machine; `provision-cloudflare.sh` has not been applied. See [`deployment.md`](deployment.md). |
| Bun Console build | Not run. `bun` is absent, so `apps/console` is neither built nor tested. A wired Console route is not API parity. |

Candidate-only proofs exercise the Worker in Miniflare against local D1/R2 state. They are
evidence about the candidate bundle, not a comparison with the reference and not a deployment.

## Appendix A — artifact inventory

Every file in `/tmp/opencode/candidate`, sorted by path. Sizes are bytes; digests are SHA-256
of the exact frozen bytes.

| Artifact | Bytes | SHA-256 |
|---|---:|---|
| `Cargo.lock` | 104938 | `709a9ea03fae1ddf904fce699b9c43b992c49abd247cbcd4ac6fa791478bfe38` |
| `build/.gitignore` | 1 | `684888c0ebb17f374298b65ee2807526c066094c701bcc7ebbe1c1095f494fc1` |
| `build/compute.rs` | 7395 | `7e532aeef1d37e53b945a8db2f2f6948d497713a0de2112829ea0ee650b14a55` |
| `build/console.rs` | 6200 | `b8d7e2dd0741a3cbc42bae6d2325c19bde24550df3111e74141fc4fa5a616303` |
| `build/console/oauth.rs` | 10047 | `9cec4f907976356450721ad880363951bf1af99567b5fd2f9dd93edf03621d82` |
| `build/graphql.rs` | 48178 | `ae18c6113f3526daff6056bc731cd3b9afdae201f584fd18fc0015eabc71f024` |
| `build/index.js` | 44439 | `b94f4ba0342566cfa66ca6e82ca614ee551735e21acf7578c71e8947afafd08a` |
| `build/index_bg.wasm` | 30288526 | `316822148ced4b7e03b1aedea04f78b0fcad0bd236b9bfaf822f6bc74dd596cd` |
| `build/package.json` | 209 | `c09f5f1d3b9b460dad4dcf7a39d83b11a4ee6f4f13c6efdb6b14b10aa400f031` |
| `build/worker/shim.mjs` | 164 | `ac99177861405a6046923cbacabbd6adfa1853a56d0c679b9f5e09097c2f4728` |
| `entry.mjs` | 859 | `4ee819043af6670157435f64114a6faaaa9d3cea95e68409e60f82a087081325` |
| `migrations/0001_platform.sql` | 642 | `f78188c920e7d01309ad7fcd647210f91343b66fa7c6bea9c913cf4238ca5e98` |
| `migrations/0002_sessions.sql` | 1178 | `a9bb76c963a560a746e0c8bacdf24487160ada894f19a2bcb8894de26b9f2bcd` |
| `migrations/0003_account_profile.sql` | 164 | `adfc732af17532f6d656a82e54b2aa2647ddd3aea297e0e20285d23e4a641e0b` |
| `migrations/0004_account_preferences.sql` | 1033 | `615de5ca659da73559a9d61b0f52f485169efbd894bfb2937ae8d535a7c18517` |
| `migrations/0005_event_delivery.sql` | 141 | `7cf4b889604763e27f54a0d2cb3a77a283b957bd774dcc1fb92b195f2c7023b4` |
| `migrations/0006_database_catalog.sql` | 371 | `36f4d0126cdcbe8563bd4ef415fefe6a95a4c135d82b2a3d4f841a06c51b5322` |
| `migrations/0007_catalog_order.sql` | 184 | `04a549519906d4ab9704978aef4c08ca9befc9e306e93b95e3f8e109894e650c` |
| `migrations/0008_collection_catalog.sql` | 1378 | `8c8b71eb189e06edd8af90ea707cfe85f88b073f8af781cd0a33c0b2fec5f585` |
| `migrations/0009_data_records.sql` | 1577 | `ea0ef3905a9b9235cfad6a9c221a4348d5672722b5aa36e0f8adb33933504bc1` |
| `migrations/0010_record_writes.sql` | 1618 | `6d5ae26e375fb59017a23dc1bbdc2cb845b903c0eb27105c574ac63885df4388` |
| `migrations/0011_catalog_writes.sql` | 2650 | `5d562783260cfdae45efe91be9e0f58b61f79963eba0799bf9640cbf96d48925` |
| `migrations/0012_schema_jobs.sql` | 1658 | `b103b162ae8c0eff0c1658a0a71c205d33a8f87f6db8970d00842d4b60eab2b8` |
| `migrations/0013_storage.sql` | 4422 | `9ea63828ca6b60dc75e7b4d0e51321b49d66a29326225ef7bda4b4859c2e650b` |
| `migrations/0014_storage_multipart.sql` | 1298 | `56f58fdb96d6272f1545721e20861f1f2d7d8b80d77b6fcd07ffee99b2804bb0` |
| `migrations/0015_file_tokens.sql` | 2302 | `05cd08174a5ca54007f442ac7fd00886817ae930c600dc4764d64eddf3599dec` |
| `migrations/0016_storage_previews.sql` | 65 | `0331331e043f0b2aa037d049492ecc7d3c6931308ae04ed5ff24a1d108a4d7ad` |
| `migrations/0017_identity.sql` | 3859 | `eaf72856a5675e3425cebff72b5cb99b8d54fab25b65a7687df16c230f29a5ec` |
| `migrations/0018_mfa.sql` | 2210 | `a56514f3c2c3c018eaafd120ceb03aa2f1386663fbaf0592571a0dd9770eed63` |
| `migrations/0019_session_jwt_ownership.sql` | 785 | `49bfae626cabe0eb51f963c5d827f645f2ae9d8132bbdb1d02d09882dbcd6767` |
| `migrations/0020_users_catalog.sql` | 3166 | `aebee0deb41a6388a2a2cb7523eebc3ab5d0bd3068c3e87c3b39bdc4d9201f40` |
| `migrations/0021_teams.sql` | 6200 | `0c09622bf42cdd8007bfe5649812f1323776b466a16f694decfc2e55e4be8f1f` |
| `migrations/0022_realtime.sql` | 3088 | `9239262fb081614b0a7f8a89dc2cd09f419892030b97289427925fdfe7380b84` |
| `migrations/0023_presences.sql` | 2751 | `e4ff02959e71677a4fe27780aa3a83bfbadceb96525337fd944528f9cde1d01c` |
| `migrations/0024_graphql.sql` | 119 | `2721a96efee4c86c76a02edb1df6dd40c4740274e8beac42d62232cbdbf16c13` |
| `migrations/0025_email_tokens.sql` | 1723 | `7c56eda158f087f7cb8dc0ae2841f7a30aed51331bd16d4264cd4d591c7ea802` |
| `migrations/0026_email_login_tokens.sql` | 2415 | `159529cf80ab0de2d6be685cc40f21b0b4816a67b9d4e4df531137054d4cb593` |
| `migrations/0027_account_tokens.sql` | 2600 | `855289291f8d9beed42fea017ac7493559e9abde07c4f1cdb3fb3c28a1584797` |
| `migrations/0028_blocked_account_tokens.sql` | 315 | `6d77def7896eb3b03fbbe8ccc98980aa1bb8a6f83160fefb0f1731ef2943e7f2` |
| `migrations/0029_external_identities.sql` | 1462 | `5cd32cca2b3898c12c4801ad968f4e6ec92e80d83b9854c556295b98a7f69527` |
| `migrations/0030_auth_devices.sql` | 3417 | `39570f7bdec720b2413352a5f1e616a310c9769775f46ced665c1eec52acef36` |
| `migrations/0031_project_settings.sql` | 888 | `f2eda12b3c392b31031d95352a9f88e2cfc14ebccb1b01f3379b411f6fd65946` |
| `migrations/0032_passkey_ceremonies.sql` | 3274 | `375960d73931be77f4fa779a6130bd6ad7c5f6508452ffaf5eee1c34f9e39789` |
| `migrations/0033_project_keys.sql` | 587 | `0bc3f59a355201307085e530261df87dbad8a43c535f223d97e17cf67710847c` |
| `migrations/0034_project_platforms.sql` | 3494 | `dcd8842f1961c39fe7747185bf6b85cec932b77ca058cbc99b6b82fc1b1cabcf` |
| `migrations/0035_proxy_rules.sql` | 2199 | `f6660c7221bb4ad46a2e03f20bb3105f5090819333a2cd5bfdeb46b9541736c0` |
| `migrations/0036_proxy_hostnames.sql` | 2361 | `a1f09731a43618b6d31bd4a5c876b2f0cd141c89a43af45f3e812635402829d0` |
| `migrations/0037_proxy_hostname_ownership.sql` | 4332 | `a823c036313188d7dcd81ce0b4325ba523888e1955ff59a4a5212eabbfd0ac06` |
| `migrations/0038_compute_deployment_catalog.sql` | 2498 | `e28ad260ba17b0384f04e60b36d9ea3d1ba05209800eeee2e3efe36d3adee644` |
| `migrations/0039_static_site_assets.sql` | 2607 | `a3d3e785340c6a3e5ec2d7ad27fcfcc3e4e0c31d08fdccaae184321e95501544` |
| `migrations/0040_site_request_logs.sql` | 990 | `a5c4a26380ad951b1990b1680b0e69206e825582f4e2adc225649887c882b5d8` |
| `migrations/0041_compute_worker_bundles.sql` | 2074 | `fd9f8f4c400bd4b4b9fc80eb718ed576f8045d782cc582a08b1b04fb05f60201` |
| `migrations/0042_function_executions.sql` | 940 | `2b79ebf755755d190566c38a2f22bfa1bfe6d5d98da56df3d4c1cb184ba67d3f` |
| `migrations/0043_function_jobs.sql` | 1700 | `e403b77202e3549bed9e61404f8c49fb9522aafd26b1fac28866b6908eb523c2` |
| `migrations/0044_compute_catalog_models.sql` | 1637 | `86109b037b3d63ca30d94504838c464076f8418af0fc00e69426c284281e7d25` |
| `migrations/0045_compute_resource_mutations.sql` | 1191 | `cf0aa2d9886f32a07fc8d346a8fd08328de3197c03e70cce010289927026bb19` |
| `migrations/0046_recurring_function_schedules.sql` | 4688 | `936e9c28988099ba8db790671bfcec8770e35b91bb11143c8f27c71ffd3119cf` |
| `migrations/0047_deployment_mutations.sql` | 2671 | `9206611da3d5011884643c47bf7e64c9b3a45e52869b44f91f3d4af21feb58e5` |
| `migrations/0048_compute_variables.sql` | 2493 | `1d7f06b7a791bf0d35ab3b26d5126027228c3025e6c4803e52be5a10c81aadad` |
| `migrations/0049_project_variables.sql` | 2565 | `93242a0f839b29cea3c3b2b8ba3e337bdfd1856a854f66d75491c634835ae465` |
| `migrations/0050_compute_runtime_metadata.sql` | 179 | `da291fed93f1cd0a0c3504bc5a0e11cc442deb6a72a153737755bf2b8fa9b6eb` |
| `migrations/0051_function_event_dispatch.sql` | 2643 | `dc341bbfdd17b26e1df4fe0f28ca6ad555fb7c98cddca4506ce12f5458d0e01d` |
| `migrations/0052_compute_source_uploads.sql` | 1949 | `15060eaa913fe736f765d45a43ef867a05efdbe7820cca3c38852ef260d9506d` |
| `migrations/0053_compute_native_builds.sql` | 691 | `be0986e3f0889a6069d8360ebd0ffc6d36a9a2b6e0437e96c59b4162ce59de98` |
| `migrations/0054_compute_build_objects.sql` | 859 | `2cd38620c748052fe6b415008dfc22157e8a5583c46cbd8a083423316ec328ed` |
| `migrations/0055_compute_archive_import.sql` | 1502 | `898ddee87b12d78dd6e493b302cc6b0c6f994cb63aabf7ed6f5cb07f68139034` |
| `migrations/0056_compute_deployment_sequences.sql` | 925 | `72f4483ea91f59adb2933875f95a6d876b888d0f00b47820671f1b14e1414b89` |
| `migrations/0057_console_project_catalog.sql` | 2051 | `8775f30b97a2d774eaedc2516d33f38e0463dd1a4874253e0e9bae5d7354b694` |
| `migrations/0058_project_oauth2.sql` | 239 | `8fad76a9e97e0df3fcf1990094873c3a88efacf572f3dea2abc70f8bde86a1d9` |
| `migrations/0059_session_provider_credentials.sql` | 153 | `2ef9013b786f3dfba1a81457c5e8d38210776f1b41b677005a8c34d1cb081e62` |
| `migrations/0060_oidc_native.sql` | 433 | `54f02a2f7d3c832ed848c728b05a113f485eec546d6c9900a62d33242ae9c4f8` |
| `migrations/0061_oauth2_session_refresh.sql` | 363 | `9e381b4a38ae924e8076b2b0731551ba4918c1d51b588878567f04575d6c21b9` |
| `migrations/0062_oauth2_browser_flows.sql` | 523 | `31ad2a404e51bf6f7e86139ce523f878f9b536319a16c8d09aefb5ccd7f517d6` |
| `migrations/0063_oauth2_login_proofs.sql` | 1094 | `81e7269a22edbb80d81f719702b4b265f67eba4e1c7a4691b5d234f022df12c5` |
| `migrations/0064_oauth2_pkce.sql` | 138 | `cd6ea6cc18ecbc946af5f5c063d58e4566a91166cf5e08f6dfa753ebc60f1ca3` |
| `migrations/0065_oauth2_oidc_endpoints.sql` | 156 | `e4b96c218d348a35439e03918d906d23c9dc546433c3b218f7b21c20b5d160b0` |
| `migrations/0066_messaging_topics.sql` | 9090 | `954a1be981a5b0d202a7ed85bdc97a49b1e5f42f1734c9c33d20bc768fddf5ae` |
| `migrations/0067_messaging_target_sessions.sql` | 4417 | `6be9f76f250b415bce2b23c61f644fa1f54dde11d564fecdbd0b960798f8335c` |
| `migrations/0068_messaging_providers.sql` | 1844 | `220462b0c895ede3f34c5f9d7d4066cdbe2af6c66a942089d1457fef737ee99b` |
| `migrations/0069_messaging_messages.sql` | 3544 | `e174274f2e0941db1c7555e42865a6ab7f6192db735320583cb23ac712c92735` |
| `migrations/0070_messaging_message_dispatch.sql` | 343 | `4de77c06ded1991470b84d794951784743039909891e044317fa03c7c3480908` |
| `migrations/0071_messaging_delivery_plans.sql` | 2880 | `2683d8ab546dad8c6230b069a8096dc7f3262f086e56afb626851b37fcc3eb22` |
| `migrations/0072_messaging_push_ledger.sql` | 3226 | `319c4f8a20d4527aa472be54c8bed162f4c0cf57d08bc5c5bc61ff6884cc2f60` |
| `migrations/0073_mqtt_sessions.sql` | 1452 | `e3509ed7b3c6103e92444e7c2a8aa738496a65b58cd1572b8c0d78cc8f1124d4` |
| `migrations/0074_typed_record_realtime.sql` | 1750 | `4016b1a698972e4dca57349437a0f3d268e455d7dcc013c2bc9b45f8e2efd31b` |
| `migrations/0075_record_create_batches.sql` | 406 | `67c16f344710e15fbd9a50d2d14762a87c6e5ed1b406585f71ab27c521012627` |
| `migrations/0076_realtime_upserts.sql` | 1781 | `2aa1848787ad91704556e66bb5c9d4448fa9ce3a85a4b699f3d31b389e84af7d` |
| `migrations/0077_record_mutation_batches.sql` | 152 | `741dbbd90926b10d93e904121367f12172b8aefde5c9b09f2293141ff668b015` |
| `migrations/0078_record_batch_snapshots.sql` | 232 | `8f9de8154880efb365b3f0860ef0ba9c11c60246802e9724acad3e3636be86ee` |
| `migrations/0079_transactions.sql` | 1494 | `e4f0e005e5ac1c40fc92a8f00c3183e0c5605eaa4c86c455f2294a57dabc194d` |
| `migrations/0080_transaction_validation.sql` | 78 | `be2f67312c884a814c50361f56e60f2d699003eeaae400ca6ed6dc05307ee8cd` |
| `migrations/0081_transaction_mutations.sql` | 837 | `54d2ab3f97ef316228053d839d798a64d0f5e24da35103083c6ba8df0fc87acc` |
| `migrations/0082_transaction_numeric_changes.sql` | 435 | `1e0f28ad3c4ab8a38ae8dc834b3d0a1ce1bcd7caa388f8528670ece16b9dba70` |
| `migrations/0083_transaction_upserts.sql` | 549 | `3e5ee78e0af7aa0db7827c24d00851adcfbf531d0f9aac3487ef445dbaf0e75a` |
| `migrations/0084_transaction_bulk_creates.sql` | 533 | `2fac44dcd8a9ef28b6b247125729b311c671dc8db910abc39dcc0b47392a755e` |
| `migrations/0085_transaction_query_mutations.sql` | 1170 | `af307f15f0f568d99cc59fd5f2aa2e4462b9ed2b5e00c8825feeeed6eff6b444` |
| `migrations/0086_transaction_bulk_upserts.sql` | 720 | `327627443eaa771a8aab139eeb6e0769be0e86b963256cbd589b145a8cc9672d` |
| `migrations/0087_transaction_operation_batches.sql` | 354 | `61a6a1e906d1ab80e5376f63332286209a60094289337adb3e573860a420917c` |
| `migrations/0088_transaction_unit_upserts.sql` | 484 | `a46b46ed1a07661402beeca2bbdd63ba54f3d48d991ca102b722ad49d35422fb` |
| `migrations/0089_transaction_numeric_specs.sql` | 458 | `71ed784f678484c8ac7399f20b39b92fd468dc1d1f44269e7fce991b652f4890` |
| `migrations/0090_filtered_record_operators.sql` | 790 | `7441113d9c739273e42270304fdf5e55bdce6bc6846706acbd4d92c0eb1c488d` |
| `migrations/0091_transaction_operator_patches.sql` | 3596 | `aaec59fee879233eb7a327a771ae39e068be294f32f0f33320cc544e3970b267` |
| `migrations/0092_transaction_operator_upserts.sql` | 779 | `27f9f8e83dc8edf5a99133c49f0c1fe3de36ed9878c9eabbe601758376eeb965` |
| `migrations/0093_record_relations.sql` | 652 | `4f4569e09de4693c4f94257250abf87443c6333a9e63e153bc3dc0c2b117c709` |
| `migrations/0094_transaction_relations.sql` | 704 | `90329b9b083557c7f3b5ed3cd1d5e8d723fbeedea3ef85dec7788e03a50b81a3` |
| `migrations/0095_transaction_nested_documents.sql` | 836 | `6bd7c0199072024de3febc763c739489c1ea9f13cf7ca36c0bfc1f6d14bb9d6e` |
| `migrations/0096_transaction_nested_updates.sql` | 134 | `a1a33d3fa7b1cb676d5a7f62fe25b465265791806b23fac37a82474a12107980` |
| `migrations/0097_realtime_peer_updates.sql` | 2940 | `0613b3b3e910a2aa49062cb45a146e3a11110e66c7fc179f9fb50681a3b436fd` |
| `migrations/0098_record_delete_plan.sql` | 751 | `5492b9462e15f20fb4130f9df91a3d6221cd82881f473a4233385c182f0986db` |
| `migrations/0099_list_cache.sql` | 1523 | `cea2214573309597b430c7908e43b2c82827fd877d562a9151c3fac3352e758f` |
| `migrations/0100_messaging_delivery_metrics.sql` | 1552 | `40d1660aff8398a8b996a9a4b467d4ed39723584dcf54e690288f29710727247` |
| `migrations/0101_target_sequences.sql` | 7954 | `15882693d8eb4ad6835650b25a9c05d52a772e77c61d4415ec59355746bbf277` |
| `migrations/0103_record_query_operators.sql` | 8578 | `55eba91a3837181266ba91e7d5c263d6bb94b3a0e534c63299822e4f80288095` |
| `migrations/0104_identity_email_ownership.sql` | 9116 | `38b3f36e3da8c3c5751a6c46c9edf72ce53f2a6d00a8ac072f0ed3e1059fcab2` |
| `migrations/0105_avatar_photos.sql` | 1276 | `767b152750e13c752dd9ec7a8a9f596e60b56337b761e6898c62039b9aa72e88` |
| `migrations/0106_webhooks.sql` | 4794 | `aa78bc508f8a053f74bfd918ac9a50f2375ee09f3f5c4e24b3fc3e93c074ee85` |
| `migrations/0107_videos.sql` | 11350 | `81e6b68d5d1bf2504a405019763da40adb7a6393f783ba78b4b300f23d72d4ae` |
| `migrations/0108_migrations.sql` | 2222 | `3ff628df06459424739eea0d23f184f80ab8ae535b8d55eaa16244ae11dca4f7` |
| `migrations/0109_reviews.sql` | 24004 | `55470995d5a7f8b686b7717afcbebfd614f4e7a3c5ad7694428a3b7b4f2b08b1` |
| `migrations/0110_notifications_usage.sql` | 11667 | `b60017c8f838acadaace0604f8062aede336714d79d5827ba92086edc01eb698` |
| `migrations/0111_project_platform.sql` | 3492 | `687db2bb6dd5162a0c4bc9b7705b7e3810961b7f3c281218273c978310af46d7` |
| `migrations/0112_vcs.sql` | 6803 | `8afe7fd59819bf932aa7ee50289f337a121aa4b300d73cefed049e458ee9d110` |
| `migrations/0113_s3.sql` | 1490 | `d07c8fd614f22286d313a12cdaec94ea2ae770a5b911657d41decd8e1a71cf05` |
| `migrations/0114_console_admin.sql` | 658 | `dadbd05d6e16af4d2ec65ca0e3c25184a15320a323aa7aebe596199151402783` |
| `migrations/0118_alerts.sql` | 10686 | `b9baf214d6dcd9176d194b7b1cc068c7724d5cf5d66fff8071599a70b71cfb03` |
| `migrations/0119_worker_jobs.sql` | 985 | `831417efb4eb2ead562105b62d33145472d166991d7491f90c9800b255daaf80` |
| `migrations/0130_outbox_autoincrement.sql` | 23431 | `c3c8131b335e8e51df50bc8563cadb8bc641cd9b1d684d5e97bdc77426127606` |
| `migrations/0131_relation_integrity.sql` | 5059 | `e69ce3635ec20bef4e9b7ecd3a291edcf5d574368819e73769d13b271e6c124b` |
| `migrations/0132_record_search_index.sql` | 8410 | `cca1d3047733b153e1cfbeec0a07c150556138b83a20ed3fa68d51e2e77f2e78` |
| `migrations/0133_record_batch_previous.sql` | 501 | `b534ea94fe831dd0c85ba08e480a620805319ce5e8fc058839ec1f040d8a0ec6` |
| `migrations/0134_relation_validation.sql` | 1280 | `946882ebfbeaf3ecff0892771f9222844cf9687c3d52cd9c935d8863b7889119` |
| `migrations/0135_cleanup_indexes.sql` | 2998 | `159b3e4117553a6406e9eca9a02fa74f6408276b9d0c35a882fc22a4aec38175` |
| `migrations/0136_storage_upload_envelope.sql` | 278 | `0f0a0face07746dab2a7e28bf8acfa7002c0e5fcf754a7a726010fa42ee09aec` |
| `migrations/0137_worker_cron.sql` | 1181 | `136b56baa4769b68c1f1ca64105cf42272b811be4f2ac0eedcff966194f87239` |
| `migrations/0138_worker_schedules.sql` | 1599 | `07d39ec0edfcc158db3c265d9d791d0cf696d966507df6a75e1ee66301b51496` |
| `migrations/0139_project_scoped_ids.sql` | 4080 | `22dcd9719d27cb98064e4072411aca236fc759cbd705f8003d8a4d35ad934565` |
| `migrations/0140_compute_deployment_lookup.sql` | 564 | `62a576530ce7da3e8a72489e07d2629593205937daccb90988a93113360c2898` |
| `migrations/0142_sql_hot_path_indexes.sql` | 6263 | `2cdae4c904590974cc8e484c403d76756a5cb097914459eec8d557d3f4aa7129` |
| `migrations/0143_account_keys.sql` | 1701 | `53f40d6f6363809def4d266734fe927ae2cdc39c71e5e2d5f987d5620303ff69` |
| `migrations/0144_project_metadata_secrets.sql` | 9682 | `f15bbd491285445ccb8f51ccf08f9431503c5fe86159cee106a81a0e3b0459bc` |
| `migrations/0145_retention.sql` | 3483 | `2f06f7ea16dad75e176953036642c4475b76d75a51e168289a8248a79a7a53b1` |
| `migrations/0200_jobs_events.sql` | 2106 | `1b2e8e62cf2ecb1f0c317744f21e55705fc4cbb2a209c79a486a724a5eb19498` |
| `runtime_catalog.jsonl` | 19331 | `b774c83aa1f42221e2739a03b7a5971dd45d99ce1c9df507db8cdffcbb2a360b` |
| `wrangler.toml` | 2167 | `49c0c542e0b8bb510c2941b5b53af4f08abf1961e77eb9dc1c711d13d7d1891b` |
