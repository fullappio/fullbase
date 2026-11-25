# Foundation test run: Utopia crates and `fullboard-migration`

**Status: executed, 2026-11-24 22:10–22:32 UTC.** This report records a real run of the
foundation crates: exact commands, exit codes, test counts and first failures. No Rust
source, test, fixture or configuration was modified; this document is the only file added
by the run.

`cargo` and `rustc` were both 1.99.1. Every command used `--offline`.

## Isolation

All runs used one dedicated target directory:

```
/tmp/opencode/fb-foundation-target
```

It is outside the repository, so none of these commands took the shared `target/` lock used
by the Worker `wasm32-unknown-unknown` builds and by the other concurrent `cargo test`
processes. The crates were run sequentially in that directory so dependency artifacts were
compiled once and reused; each invocation still set `CARGO_TARGET_DIR` explicitly. The
repository `target/` directory was not read or written by these commands.

`CARGO_BUILD_JOBS=6` was set to keep memory use below the machine's free memory while other
agents were compiling.

## Worktree churn and two passes

The working tree was under active edit during the run (266 changed or untracked paths at the
start). Four crates changed on disk between their first compile and the end of the session,
so they were re-run once. Results below are the **final** pass; the first pass is kept only
as history.

| Crate | First pass | Final pass |
|---|---|---|
| `utopia-validators` | 32 passed, 6 failed (22:10 UTC) | 37 passed, 1 failed (22:27 UTC) |
| `utopia-image` | blocked, `E0618` compile error (22:12 UTC) | 33 passed, 3 failed (22:29 UTC) |
| `utopia-emails` | 13 passed, 1 failed (22:19 UTC) | 17 passed, 0 failed (22:26 UTC) |
| `fullboard-migration` | blocked, 5 compile errors (22:24 UTC) | compiles, 0 tests (22:30 UTC) |
| other six crates | unchanged | same result |

The fixes were made by concurrent work, not by this verification. Because the tree kept
moving (`src/services.rs` and `src/conformance.rs` were written again at 22:30 and 22:27),
treat this as a snapshot around **22:32 UTC**, not as a baseline for a fixed commit.

## Summary (final pass)

`Target dir` is `/tmp/opencode/fb-foundation-target` for every row.

| Crate | Target dir | Exit | Passed | Failed | Ignored | Result |
|---|---|---:|---:|---:|---:|---|
| `utopia-auth` | `…/fb-foundation-target` | 0 | 59 | 0 | 0 | **PASS** |
| `utopia-validators` | `…/fb-foundation-target` | 101 | 37 | 1 | 0 | **FAIL** |
| `utopia-image` | `…/fb-foundation-target` | 101 | 33 | 3 | 0 | **FAIL** |
| `utopia-locale` | `…/fb-foundation-target` | 0 | 21 | 0 | 0 | **PASS** |
| `utopia-emails` | `…/fb-foundation-target` | 0 | 17 | 0 | 0 | **PASS** |
| `utopia-domains` | `…/fb-foundation-target` | 0 | 18 | 0 | 0 | **PASS** |
| `utopia-dsn` | `…/fb-foundation-target` | 0 | 36 | 0 | 0 | **PASS** |
| `utopia-user-agent` | `…/fb-foundation-target` | 0 | 30 | 0 | 0 | **PASS** |
| `php-std` | `…/fb-foundation-target` | 0 | 148 | 0 | 0 | **PASS** |
| `fullboard-migration` | `…/fb-foundation-target` | 0 | 0 | 0 | 0 | **PASS (compiles, no tests)** |

Executed totals for the final pass: **399 passed, 4 failed, 0 ignored**. That is 403 test
cases across nine crates plus a compile-only result for `fullboard-migration`, which has no
`#[test]` functions.

Counts for passing crates include doctests. For `utopia-validators` and `utopia-image`,
cargo stops at the failing library target, so their doctests did not run; the counts above
are what actually executed.

## Exact commands

Run from `/home/mabza/.t3/projects/fullboard`:

```sh
CARGO_TARGET_DIR=/tmp/opencode/fb-foundation-target CARGO_BUILD_JOBS=6 \
  cargo +1.99.1 test -p utopia-auth --offline

CARGO_TARGET_DIR=/tmp/opencode/fb-foundation-target CARGO_BUILD_JOBS=6 \
  cargo +1.99.1 test -p utopia-validators --offline

CARGO_TARGET_DIR=/tmp/opencode/fb-foundation-target CARGO_BUILD_JOBS=6 \
  cargo +1.99.1 test -p utopia-image --offline

CARGO_TARGET_DIR=/tmp/opencode/fb-foundation-target CARGO_BUILD_JOBS=6 \
  cargo +1.99.1 test -p utopia-locale --offline

CARGO_TARGET_DIR=/tmp/opencode/fb-foundation-target CARGO_BUILD_JOBS=6 \
  cargo +1.99.1 test -p utopia-emails --offline

CARGO_TARGET_DIR=/tmp/opencode/fb-foundation-target CARGO_BUILD_JOBS=6 \
  cargo +1.99.1 test -p utopia-domains --offline

CARGO_TARGET_DIR=/tmp/opencode/fb-foundation-target CARGO_BUILD_JOBS=6 \
  cargo +1.99.1 test -p utopia-dsn --offline

CARGO_TARGET_DIR=/tmp/opencode/fb-foundation-target CARGO_BUILD_JOBS=6 \
  cargo +1.99.1 test -p utopia-user-agent --offline

CARGO_TARGET_DIR=/tmp/opencode/fb-foundation-target CARGO_BUILD_JOBS=6 \
  cargo +1.99.1 test -p php-std --offline

CARGO_TARGET_DIR=/tmp/opencode/fb-foundation-target CARGO_BUILD_JOBS=6 \
  cargo +1.99.1 test -p fullboard-migration --offline
```

`--all-targets` was not needed: the default `cargo test` run covered library unit tests,
integration tests under `tests/`, and doctests for every crate that compiled.

## Per-crate results (final pass)

### `utopia-auth` — PASS

- Targets: `src/lib.rs` unit tests (59), doctests (0).
- `test result: ok. 59 passed; 0 failed; 0 ignored`.
- Exit 0.

### `utopia-validators` — FAIL

- Targets: `src/lib.rs` unit tests (38). Doctests did not run.
- `test result: FAILED. 37 passed; 1 failed; 0 ignored`.
- Exit 101.

First and only failure:

```
---- roles::tests::role_rules stdout ----

thread 'roles::tests::role_rules' (1054385) panicked at crates/utopia/validators/src/roles.rs:473:34:
called `Result::unwrap_err()` on an `Ok` value: ()
```

Line 473 is the test helper `message(result)`, which calls `result.unwrap_err()`. At least
one `role_rules` case now succeeds where the test expects an error. The test name is the
only one in the final failure list.

For the record, the first pass (on older on-disk code) failed six tests:
`key::tests::custom_and_keyword_ids`, `query::tests::enforces_array_rules`,
`query::tests::orders_and_selects`, `query::tests::vectors_and_spatial_values`,
`roles::tests::permission_rules` and `roles::tests::role_rules`. Only `role_rules` remains.

### `utopia-image` — FAIL

- Targets: `src/lib.rs` unit tests (36). Doctests did not run.
- `test result: FAILED. 33 passed; 3 failed; 0 ignored`.
- Exit 101. The first pass did not compile at all; the shadowed `pixels` binding in
  `src/conformance.rs` was fixed by concurrent work between passes.

First failure in log output:

```
---- conformance::exif_orientation_is_applied_once_and_never_written_back stdout ----

thread 'conformance::exif_orientation_is_applied_once_and_never_written_back' (1080537) panicked at crates/utopia/image/src/conformance.rs:346:9:
assertion `left == right` failed: orientation 1: [0, 0, 254, 255]
  left: 'b'
 right: 'r'
```

All three final failures:

| Test | Location | Observed |
|---|---|---|
| `conformance::exif_orientation_is_applied_once_and_never_written_back` | `src/conformance.rs:346` | top/bottom dominant colour is `'b'` where `'r'` is expected for orientation 1 |
| `conformance::quarter_turns_map_pixels_exactly` | `src/conformance.rs:295` | rotation 270 at pixel (1,0): got `[255,0,255,255]`, expected `[0,255,0,255]` |
| `conformance::corrupt_headers_and_pixel_data_are_typed` | `src/conformance.rs:468` | `canvas.encode(OutputFormat::Png, None)` does not return `Err(Error::Corrupt(_))` |

These are genuine assertion failures in the current conformance suite, not a build problem.

### `utopia-locale` — PASS

- Targets: `src/lib.rs` unit tests (13), `tests/app_catalogs.rs` (1), doctests (7).
- `test result: ok` on all three; 21 passed, 0 failed, 0 ignored.
- Exit 0.

### `utopia-emails` — PASS

- Targets: `src/lib.rs` unit tests (9), `tests/reference.rs` (5), doctests (3).
- `test result: ok` on all three; 17 passed, 0 failed, 0 ignored.
- Exit 0. The first pass failed `canonical_support_and_domains` on `user@example.com`;
  `tests/reference.rs` was edited concurrently at 22:24 UTC and the final pass passes.

### `utopia-domains` — PASS

- Targets: `src/lib.rs` unit tests (4), `tests/reference.rs` (9), doctests (5).
- `test result: ok` on all three; 18 passed, 0 failed, 0 ignored.
- Exit 0.

### `utopia-dsn` — PASS

- Targets: `src/lib.rs` unit tests (3), `tests/reference.rs` (11), doctests (22).
- `test result: ok` on all three; 36 passed, 0 failed, 0 ignored.
- Exit 0.

### `utopia-user-agent` — PASS

- Targets: `src/lib.rs` unit tests (8), `tests/reference.rs` (6), `tests/user_agent.rs` (8),
  doctests (8).
- `test result: ok` on all four; 30 passed, 0 failed, 0 ignored.
- Exit 0.

### `php-std` — PASS

- Targets: `src/lib.rs` unit tests (96), `tests/codecs.rs` (18), `tests/juggling.rs` (14),
  doctests (20).
- `test result: ok` on all four; 148 passed, 0 failed, 0 ignored.
- Exit 0. `src/json.rs`, `src/sort.rs` and `src/string.rs` were modified in the working
  tree, but these suites still pass.

### `fullboard-migration` — PASS (compiles; zero tests)

- Target: the `fullboard-migration` binary test.
- It now compiles. Cargo ran **0 tests**:
  `test result: ok. 0 passed; 0 failed; 0 ignored`.
- Exit 0, with one warning: `function valid_path is never used` at
  `crates/fullboard/migration/src/../../site_paths.rs:11:8` (the shared
  `crates/fullboard/site_paths.rs`).
- This proves compilation only. The migration behaviour is exercised by the proof fixtures
  and local campaign, which were not run (see below).

## Shell syntax check

`crates/fullboard/migration/run-local-campaign.sh` is present and passes the syntax check:

```sh
bash -n crates/fullboard/migration/run-local-campaign.sh
# exit 0, no output
```

This checks syntax only. The campaign itself was **not** run.

## Blockers

1. **`utopia-image`: three conformance failures** — EXIF orientation colours, 270° rotation
   pixel mapping, and corrupt-PNG error typing (`src/conformance.rs:346`, `:295`, `:468`).
   The crate now builds and 33 of 36 tests pass.
2. **`utopia-validators`: one `roles` failure** — `role_rules` expects an error that is now
   accepted (`src/roles.rs:473`, through the `message()` helper).
3. **`fullboard-migration` has no Rust tests** — it compiles and exits 0, but 0 tests ran.
   Its real verification is the fixture/campaign suite, which remains unexecuted here.
4. **Verification stability** — the worktree changed under the run; four crates had to be
   re-run and `src/services.rs` was written again after the migration test finished. Re-run
   on a frozen tree before using these counts as a release gate.

## Pending proofs (not run)

The following were **not** executed in this run and must not be reported as passing:

- Worker bundle build (`cargo build --lib --profile worker --target wasm32-unknown-unknown`
  and the esbuild/Wrangler bundling that consumes it).
- Miniflare / local campaign proofs driven by `crates/fullboard/migration/run-local-campaign.sh`
  (only its `bash -n` syntax was checked).
- Any D1/R2, HTTP parity, realtime parity, storage, compute or other end-to-end proof
  fixtures under `crates/fullboard/migration/fixtures/`.
- The PHP extension test runner (`crates/extension/tests/run.sh`).

## Artifacts

- Logs: `/tmp/opencode/fb-test-logs/` — `<crate>.log` for the first pass and
  `<crate>-rerun.log` for the four re-runs.
- Isolated build artifacts were written to `/tmp/opencode/fb-foundation-target/` (about
  3.2 GB) and removed after the run; re-running any command above recreates them.
- Repository `target/` was not used by any command in this report.
## Re-run 2026-11-25 — all nine crates pass

Command (CI's offline slice):

```sh
cargo +1.99.1 test --locked --offline -p utopia-auth -p utopia-validators \
  -p utopia-image -p utopia-locale -p utopia-emails -p utopia-domains \
  -p utopia-dsn -p utopia-user-agent -p php-std
```

Exit 0. **30 test targets: 465 passed, 0 failed, 0 ignored** (counts include doctests;
`fullboard-migration` is compile-only).

The four failures in the 24 November pass are gone: `utopia-validators` passes 46/46 and
`utopia-image` passes its unit tests and doctests.

The re-run also exposed two deterministic failures in `utopia-auth` that the 24 November
list did not contain (the tests were added afterwards). Both were **test** errors, not
implementation errors:

| Test | Assertion | Reference |
|---|---|---|
| `generated_passwords_use_the_reference_charset_and_length` | expected `GENERATED_CHARSET.len() == 87` | `packages/auth/src/Proofs/Password.php:38` is the same string, 88 bytes; the test now asserts 88 |
| `symbols_use_pcre_letter_categories` | asserted ASCII whitespace is a symbol | `src/Appwrite/Auth/Validator/PasswordStrength.php:83` matches `/[^\p{L}\p{N}\s]/u`, so space, tab and vertical tab are **not** symbols; the assertions are inverted and the comment is corrected |

Both fixes cite the reference in the test body.
