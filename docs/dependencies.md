# Rust dependency audit — workspace, Worker and PHP extension

Read-only audit of the Rust dependency graph of this workspace: what each crate
compiles for, what enters the Cloudflare Worker bundle, what cannot run on
`wasm32-unknown-unknown`, duplicates, licences, pins and unused dependencies.
The only file this audit adds is this document; no Cargo file, source, config,
RFC or existing doc was changed, and no build was run.

| | |
|---|---|
| Audited on | 2026-11-24, 22:18 UTC |
| Branch / commit | `work/migration-rust-cloudflare`, `c37f2c28b5` (working tree under active edit) |
| Method | Read `Cargo.toml` of all 12 workspace members and `Cargo.lock` (436 entries); `cargo +1.99.1 tree --locked --offline` for package counts, reverse dependencies and duplicate versions (resolution only, nothing compiled); registry `Cargo.toml`/source for features, targets and licences; measured the existing `crates/fullboard/worker/build/index_bg.wasm` from the last build |
| Not done | No `cargo build`/`check`/`clippy`/`test`, no `wrangler`, no network, no file modification |
| Toolchains present | default 1.95.0, plus `1.99.1`; `wasm32-unknown-unknown` installed; `worker-build` 0.8.7 and Wrangler 4.166.0 on this machine |

Numbers below are a snapshot; `cargo tree` re-run after any manifest edit will
move them. Citations are repository-root-relative.

---

## 1. Inventory

### 1.1 Workspace members

`Cargo.toml:13-18` globs `crates/utopia/*` and `crates/support/*`, plus
`crates/extension` and `crates/fullboard/*`: 12 packages, all `publish = false`
(`Cargo.toml:26`).

| Crate | Path | Artifact | Target | Role |
|---|---|---|---|---|
| `fullboard-worker` | `crates/fullboard/worker` | `cdylib` | **`wasm32-unknown-unknown`** (deployed) | The deployed Worker (`wrangler.toml:1-4`) |
| `fullboard-migration` | `crates/fullboard/migration` | `bin` | **host only** (Linux/macOS) | Local migration/parity CLI; shells out to `git` |
| `utopia-extension` | `crates/extension` | `cdylib` `libutopia.so` | **native, PHP-only** | `utopia` PHP extension, built against PHP headers + libclang |
| `utopia-auth` | `crates/utopia/auth` | `lib` | native **and** wasm-capable | Password hashes |
| `utopia-domains` | `crates/utopia/domains` | `lib` | native + wasm (gated php-std) | Public Suffix List |
| `utopia-dsn` | `crates/utopia/dsn` | `lib` | **native only in practice** (php-std unconditional) | Connection strings |
| `utopia-emails` | `crates/utopia/emails` | `lib` | native + wasm (gated php-std) | Address parsing |
| `utopia-image` | `crates/utopia/image` | `lib` | native + wasm (gated php-std) | Avatars, previews, codecs |
| `utopia-locale` | `crates/utopia/locale` | `lib` | **native only** (php-std unconditional) | Translations |
| `utopia-user-agent` | `crates/utopia/user-agent` | `lib` | **native only** (php-std unconditional) | UA parsing |
| `utopia-validators` | `crates/utopia/validators` | `lib` | **native only** (php-std unconditional) | Request validators |
| `php-std` | `crates/support/php-std` | `lib` + `cc` build | **native only** | PHP engine semantics (PCRE2, hashes, mbstring) |

### 1.2 Counts

| Graph | Packages | Distinct names | Duplicated names |
|---|---|---|---|
| `Cargo.lock` | 436 (424 registry + 12 path) | 402 | 31 |
| Worker, `wasm32-unknown-unknown` (`-e normal,build`) | 272 (259 normal + 13 build-only) | 257 | 15 |
| Migration, host | 137 | — | 12 |
| Extension, host | 210 | — | 13 |
| Union of the three build trees | 374 | — | — |
| Lock entries no build compiles | 62 | — | — |

Direct dependency declarations: 127 across the 12 crates — worker 29 (+1
wasm-only) and 4 build-deps, migration 19, extension 10, the rest in the Utopia
crates and `php-std` (`crates/*/*/Cargo.toml`).

The worker graph is the one that matters: it is the only artifact that is
deployed. The 272 count includes build scripts and proc-macros, which run on the
host; 259 packages are on normal edges, and proc-macro crates among them
(`syn`, `quote`, `strum`) still add nothing to the module.

### 1.3 Lockfile shape

- `version = 4`, `resolver = "3"` (`Cargo.toml:12`), edition 2024, MSRV
  `1.97` (`Cargo.toml:23`). `Cargo.lock` is committed.
- **No git dependencies, no `[patch]`, no alternate registry, no vendoring.**
  Every third-party package is `registry+https://github.com/rust-lang/crates.io-index`;
  the only non-registry sources are the 12 path members.
- 62 registry packages in the lock are compiled by none of the three build
  trees: OpenSSL/native-tls/schannel/security-framework (Windows-only build deps
  of `ext-php-rs`), `zip`/`bzip2`/`lzma-rust2`/`deflate64`/`zopfli` (same
  Windows path), WASI/Redox/Windows shims, and fuzz/dev packages. They are
  resolved because Cargo resolves optional and platform-gated dependencies into
  the lock; they are not built. They still appear to vulnerability and licence
  scanners.

---

## 2. What compiles where

### 2.1 The `php-std` gate is what makes a crate wasm-capable

`php-std` is native by construction: `rustix` (`crates/support/php-std/Cargo.toml:27`)
for `uname`, and a `cc` build that compiles **PCRE2 10.44 with JIT** from the
vendored `crates/support/php-std/pcre2/` tree (`Cargo.toml:46-50`, `build.rs`).
It cannot be in the Worker.

Three Utopia crates exclude it per target and re-implement the affected paths:

| Crate | Dependency gate | Fallback code |
|---|---|---|
| `utopia-domains` | `crates/utopia/domains/Cargo.toml:14-15` | `src/domain.rs:9-10,257-260` (`to_lowercase()` instead of `mb_strtolower`) |
| `utopia-emails` | `crates/utopia/emails/Cargo.toml:15-19` (adds `email_address 0.2` on wasm) | `src/email.rs:6-7,36-40` (`email_address` instead of PHP `filter_var`) |
| `utopia-image` | `crates/utopia/image/Cargo.toml:36-37` | `src/image.rs:3,416-421`, `src/encode.rs:3,16,346` |

Four others hard-depend on `php-std` and therefore **cannot compile for
`wasm32-unknown-unknown`**: `utopia-dsn` (`crates/utopia/dsn/Cargo.toml:12`), `utopia-locale`
(`crates/utopia/locale/Cargo.toml:15`), `utopia-user-agent`
(`crates/utopia/user-agent/Cargo.toml:14`), `utopia-validators`
(`crates/utopia/validators/Cargo.toml:12`). They are
extension-only today; nothing in the build enforces that. Adding one of them to
the worker fails to build — PCRE2's `cc` step and `rustix` have no
`wasm32-unknown-unknown` support — rather than failing at review time.

The three gated crates also carry two implementations of the same rule
(mbstring vs UTF-8 fallback), so worker behaviour and PHP-extension behaviour can
diverge on non-UTF-8 input without any test noticing: the parity corpus runs the
extension, the worker tests run the fallback.

### 2.2 Native code that is correctly outside the Worker

Verified absent from the worker's wasm graph (`cargo tree --target wasm32`,
reverse-checked per crate):

| Native-only thing | Reached through | Present in |
|---|---|---|
| `php-std` → `rustix`, `cc`/PCRE2, `unsafe-libyaml` | `utopia-dsn`, `utopia-locale`, `utopia-user-agent`, `utopia-validators`; direct extension dependency | extension |
| `libheif-sys 5.3.1+1.23.1` (system libheif ≥ 1.17, `pkg-config`) | `utopia-image` feature `libheif` | extension (`crates/extension/Cargo.toml:24`) |
| `libwebp-sys 0.9.6` (vendored C, built by `cc`) | `utopia-image` feature `libwebp` | extension |
| `ext-php-rs 0.16.5` → `bindgen`, `clang-sys`, `skeptic`, `cargo_metadata` | extension | extension |
| `zstd-sys 2.1.2` (bundled C zstd 1.5.7) | `fullboard-migration` | migration |
| `openssl`/`native-tls`/`schannel`/`security-framework` | Windows build deps of `ext-php-rs` | lock only |

The extension is therefore **native/PHP-only** (needs `php-config`, libclang,
libheif headers, a C toolchain: `Dockerfile:57-67`, `crates/extension/README.md`),
and the migration CLI is **host-only** (it also shells out to `git` at
`crates/fullboard/migration/src/main.rs:981,997` and writes files with
`tempfile`).

### 2.3 Wasm-hostile crates that *are* in the worker graph

| Crate | Why it is there | Consequence |
|---|---|---|
| `rayon 1.12.0`, `rayon-core 1.13.0`, `maybe-rayon 0.1.1` | `utopia-image` feature `ravif` → `image/avif` → `ravif 0.13` → `rav1e 0.8.1` → `av-scenechange 0.14.1`, which has an **unconditional** `rayon` dependency (its `Cargo.toml:119-120`) | Compiles for wasm, but `std::thread::spawn` is unsupported on `wasm32-unknown-unknown`; any code path that reaches rayon panics. Today none does: `ravif` disables scene detection (`ravif/src/av1encoder.rs:600`) and cfg-disables its own `rayon::join` on wasm without atomics (`:438-441`), and `ravif`'s `threading` feature is off (`image` depends on it with `default-features = false`). Cost is compile-time and possibly bytes, not correctness. |
| `filetime 0.2.30` | `tar 0.4.46` (non-optional dependency) | `tar::Archive::unpack` would try to set file times; the worker only iterates `archive.entries()` in memory (`src/compute_builds/archive.rs:31-38`), so the path is dead. |
| `libc 0.2.191` | `rav1e` | Compiles on wasm (stub target); no syscall is reached. |
| `no_std_io2 0.9.4`, `bitstream-io`, `av1-grain`, `v_frame`, `y4m` | `rav1e` | Pure Rust; size only. |

Checked and clean in `crates/fullboard/worker/src`: no `std::thread`, no
`std::fs`, no `std::process`, no `SystemTime::now`/`Instant::now`; time comes
from `worker::Date::now()` (e.g. `src/access.rs:482`, `src/account.rs:313`).
The code documents the constraint itself at `src/observability.rs:94-98`
(`Instant` is unavailable in the Workers runtime; the `Timer` takes epoch
milliseconds instead). `std::net` appears only as `IpAddr`/`Ipv4Addr` parsing,
which is pure. `std::env` is not used; configuration comes from `worker::Env`.

### 2.4 Randomness on wasm

Three `getrandom` majors are resolved; two reach the worker:

- **0.3.4** — used directly by the worker (`src/health.rs:130`,
  `src/account/password.rs:89`, …), by `bcrypt 0.17` and by `utopia-auth`.
  The `wasm_js` backend is selected by the worker's own dependency edge
  (`crates/fullboard/worker/Cargo.toml:20`) plus `web-sys` features
  `Crypto`/`CryptoKey`/`SubtleCrypto` (`crates/fullboard/worker/Cargo.toml:39`). `utopia-auth` itself declares
  `getrandom.workspace = true` with no wasm feature, so
  `cargo build -p utopia-auth --target wasm32-unknown-unknown` fails with
  getrandom's "wasm32-unknown-unknown targets are not supported by default"
  `compile_error!` (`getrandom-0.3.4/src/backends.rs:190-201`). Only the
  worker's feature unification makes it work.
- **0.4.3** — pulled by `rand 0.10.4` → `tungstenite 0.30`; the worker forces
  its backend with an otherwise unused target-only dependency
  `getrandom_04` (`crates/fullboard/worker/Cargo.toml:43-44`). Nothing in `src/`
  references `getrandom_04`; it exists only for feature unification.

`getrandom 0.2.17` is in the lock (`rand 0.8` → `rsa`/`tungstenite 0.24`) but
not in the worker graph.

### 2.5 Default features that pull native or heavy code

| Dependency | Default/feature | Effect |
|---|---|---|
| `utopia-image` | `default = ["ravif"]` (`crates/utopia/image/Cargo.toml:12-14`) | Any consumer that forgets `default-features = false` gets the AVIF encoder, `rav1e`, `rayon`, `av-scenechange` and several MB of code. The workspace declaration disables it (`Cargo.toml:34`); the worker re-enables it deliberately (`crates/fullboard/worker/Cargo.toml:38`); the extension replaces it with `libwebp`/`libheif` (`crates/extension/Cargo.toml:24`). |
| `php-std` | `cc` build-dependency | Compiles PCRE2 + JIT; native only. Runs for the extension, never for the worker. |
| `flate2` | default `rust_backend` | Pure Rust `miniz_oxide`; no `libz-sys` in any tree (verified). Good. |
| `chrono` | `default-features = false, std` | Deliberately **without** `clock`, which is what keeps `SystemTime::now`/`iana-time-zone` out of wasm. Adding `clock` would bring a wasm-unsafe or heavy path. |
| `async-graphql` | `default-features = false, dynamic-schema` | No `graphiql`/`playground`/`tokio`, but `dynamic-schema` keeps the **runtime** GraphQL parser in the bundle: `async-graphql-parser` → `pest` + `regex`. |
| `image` | `default-features = false` + 4 codecs | `image`'s own optional `rayon` feature stays off; rayon still enters through `ravif` (see 2.3). |
| `worker` | `features = ["d1", "queue"]` | Bindings only, no native code. |

### 2.6 Verdict for the Worker

No crate in the worker graph needs a native syscall, OpenSSL, a C compiler or a
thread at run time. The Worker target is compatible today; the constraints are
**size** (§6) and the absence of any automated wasm build (§7).

---

## 3. Duplicate versions

### 3.1 Worker graph — 15 duplicated names

`R` = both versions are linked into the module; `H` = proc-macro/host only.

| Crate | Versions | Kind | Pulled by | Fix |
|---|---|---|---|---|
| `aes` | 0.8.4 / 0.9.4 | R | `utopia-auth`: `aes 0.8` for CTR (`crates/utopia/auth/Cargo.toml`) and `aes-gcm 0.11` → `aes 0.9` | Move the CTR path to `aes 0.9`/`cipher 0.5`; one AES stack |
| `base64` | 0.22.1 / 0.23.1 | R | 0.22 forced by `async-graphql 7.2.1` and `bcrypt 0.17.1`; 0.23 used by worker, `utopia-auth`, `ureq` | Not local: wait for async-graphql/bcrypt; the `=7.2.1` pin blocks a patch bump |
| `block-buffer` | 0.10.4 / 0.12.1 | R | RustCrypto 0.10 vs 0.11 generation | Follows `digest` |
| `cipher` | 0.4.4 / 0.5.2 | R | `aes 0.8` vs `aes-gcm 0.11` | Follows `aes` |
| `crypto-common` | 0.1.7 / 0.2.2 | R | same split | Follows `digest` |
| `digest` | 0.10.7 / 0.11.3 | R | `md-5`/`sha1 0.10`/`sha2 0.10`/`sha3`/`blake2` vs `hmac 0.13`/`sha1 0.11`/`sha2 0.11` | Align the worker and `utopia-auth` on the 0.11 generation where a 0.11 release exists |
| `getrandom` | 0.3.4 / 0.4.3 | R | `bcrypt`/`utopia-auth`/worker vs `rand 0.10` | Follows `rand`; both need `wasm_js` |
| `inout` | 0.1.4 / 0.2.6 | R | `cipher` split | Follows `cipher` |
| `miniz_oxide` | 0.8.9 / 0.9.1 | R | `png 0.18` vs `flate2 1.1.11` | Upstream only |
| `rand_core` | 0.6.4 / 0.10.1 | R | `password-hash 0.5` (argon2) vs `rand 0.10` | Upstream only |
| `sha1` | 0.10.7 / 0.11.0 | R | worker's own `sha1 = "0.10"` vs `utopia-auth` and `tungstenite 0.30` | Bump the worker and workspace to 0.11 (code change) |
| `sha2` | 0.10.9 / 0.11.1 | R | worker uses **both** (`sha2` + `sha2_11`, `crates/fullboard/worker/Cargo.toml:30`) | The duplicate is deliberate; converge on 0.11 |
| `strum` | 0.27.2 / 0.28.0 | H | `async-graphql-derive` vs `worker-macros` | Ignore |
| `strum_macros` | 0.27.2 / 0.28.0 | H | as above | Ignore |
| `syn` | 2.0.119 / 3.0.10 | H | derive macros | Ignore |

12 of the 15 are runtime duplicates, most of them the RustCrypto
0.10/0.11 generation split. The `sha2_11` rename alias in the worker is the
clearest cost: two SHA-256 implementations compiled into the same module because
`hmac 0.13` needs `digest 0.11` while the rest of the crate still uses 0.10.

### 3.2 Other graphs and the lock

- Lock-wide: **31 duplicated names** — the 15 above plus `const-oid` 0.9/0.10,
  `cpufeatures` 0.2/0.3, `darling`/`darling_core`/`darling_macro` 0.23/0.24,
  `der` 0.7/0.8, `hmac` 0.12/0.13, `itertools` 0.14/0.15, `nom` 7/8,
  `pem-rfc7468` 0.7/1.0, `r-efi` 5/6, `rand` 0.8/0.9/0.10,
  `rand_chacha` 0.3/0.9, `thiserror` 1/2, `tungstenite` 0.24/0.30.
- Migration (12) and extension (13) repeat the RustCrypto split; the extension
  also has `thiserror` 1/2 (the 1.x through `ext-php-rs`'s `skeptic` build
  dependency) and two `miniz_oxide`.
- `tungstenite` 0.24 (migration, `=0.24.0`) vs `0.30` (worker,
  `tokio-tungstenite =0.30.0`) mean two WebSocket stacks, two `sha1`
  generations and two `rand` generations in the workspace. They are separate
  executables, so the cost is build time and audit surface, not bundle size.

---

## 4. Licences

### 4.1 What ships

| Graph | Packages | Licence families (count) |
|---|---|---|
| Worker (wasm) | 272 | MIT OR Apache-2.0 145, MIT 42, Apache-2.0 OR MIT 22, Unicode-3.0 18, BSD-2-Clause 6, MIT/Apache-2.0 6, rest dual/triple permissive |
| Migration | 137 | MIT OR Apache-2.0 81, Apache-2.0 OR MIT 27, MIT 8, BSD-3-Clause 4, rest permissive |
| Extension | 210 | MIT OR Apache-2.0 109, MIT 21, Unicode-3.0 18, rest permissive |

Every third-party package declares a licence (no `NONE`). **No GPL, AGPL, SSPL
or other copyleft-only licence is in any graph.** The only LGPL mention is
`r-efi` (`MIT OR Apache-2.0 OR LGPL-2.1-or-later`), a UEFI-only package that no
target builds — MIT/Apache can be chosen. Workspace metadata is BSD-3-Clause
(`Cargo.toml:24`), matching Appwrite.

### 4.2 Findings

| Finding | Evidence | Impact | Fix |
|---|---|---|---|
| The Worker and the migration CLI declare **no licence at all** | `fullboard-worker` and `fullboard-migration` have no `license`/`repository`/`description`; `cargo metadata` reports `license=None`, while all ten library crates inherit BSD-3-Clause | An SBOM or a downstream redistribution of the Worker reports `NOASSERTION`; inconsistent with the workspace | Add `license.workspace = true` (and `repository`) to both manifests |
| The repository has **no root `LICENSE`** | `README.md:306` links `./LICENSE`; `git ls-files` has none, while `Cargo.toml:24` declares BSD-3-Clause and every Utopia crate carries its own `LICENSE` | Broken licence link and an untraceable top-level grant for the Rust tree | Restore the root licence file |
| No third-party notice for the deployed bundle | No `NOTICE`, `THIRD_PARTY` or attribution file; no `cargo-deny`/`cargo-about`/`cargo-license` in the repo or CI | Apache-2.0 §4(d), the IJG notice in `jpeg-encoder 0.7.1` (`(MIT OR Apache-2.0) AND IJG`), Unicode-3.0 (18 Unicode-3.0 packages, ICU4X data) and MIT/BSD attribution are not aggregated anywhere for the wasm artifact | Generate a notice file from `Cargo.lock` and ship it with releases |
| Vendored PCRE2 has no standalone licence file | `crates/support/php-std/pcre2/` (3.9 MB, 33 `.c` files); 70 files still carry the full BSD notice in their header | Low: the notice is preserved in source; the directory is outside Cargo licence metadata and scanners | Add `pcre2/LICENCE` (upstream text) and mention it in `php-std/LICENSE` |
| Two RUSTSEC advisories are ignored, with rationale written only for the extension | `osv-scanner.toml:1-3` (`paste`, via `rav1e`) and `:5-7` (`unsafe-libyaml`, via `php-std`) | `paste` is build-time only but the **worker** builds `rav1e` too, so the stated reason ("which the PHP extension does not build") is incomplete; `unsafe-libyaml` is runtime code linked into the extension | Reword both reasons to name the worker/extension split |
| `bzip2-1.0.6`, `CDLA-Permissive-2.0`, `NCSA`, `Zlib`, `BSL-1.0` appear in scans | `libbz2-rs-sys`, `webpki-root-certs`, `libfuzzer-sys`, `foldhash`/`zlib-rs`, `xxhash-rust` | All permissive; several are lock-only (never built) | No action; note in the notice file only when actually built |

---

## 5. Pins, path dependencies and build-time coupling

### 5.1 Pins

- No git dependencies and no `[patch]`; the lockfile is the only resolution
  control, and it is committed.
- **16 exact (`=`) pins**, split across two manifests with two duplicates:

| Crate | Pin | Where |
|---|---|---|
| `async-graphql` | `=7.2.1` | worker |
| `flate2` | `=1.1.11` | worker **and** migration |
| `tar` | `=0.4.46` | worker **and** migration |
| `tokio-tungstenite` | `=0.30.0` | worker |
| `worker` | `=0.8.7` | worker |
| `tree-sitter` / `tree-sitter-php` | `=0.25.10` / `=0.25.2` | worker (build) |
| `mime_guess` | `=2.0.5` | migration (worker uses `2`) |
| `p256` / `rsa` | `=0.13.2` / `=0.9.10` | migration |
| `tempfile` | `=3.27.0` | migration |
| `tungstenite` | `=0.24.0` | migration |
| `ureq` | `=3.5.2` | migration |
| `zstd` | `=0.14.3` | migration |

Exact pins make the resolution reproducible, but they also block patch-level
security releases until Renovate opens a PR, and `flate2`/`tar` must be bumped in
two files together. `worker = "=0.8.7"` must stay in lockstep with the
`worker-build` binary (`docs/deployment.md:125`): the CLI generates the
`build/worker/shim.mjs` the pinned `worker` crate expects. The `wasm-bindgen`
CLI, by contrast, is not a manual pin — `worker-build` reads the version from
cargo metadata and downloads that exact CLI (0.2.130 in
`~/.cache/worker-build/`, matching `Cargo.lock`).

### 5.2 Build-time coupling (path and tool dependencies)

- Worker `build.rs` reads the **PHP tree** with tree-sitter and writes generated
  Rust/JSON into `OUT_DIR` (`crates/fullboard/worker/build.rs`,
  `docs/architecture.md:666-675`). A wasm build therefore needs the whole
  repository, plus a C compiler for `tree-sitter`/`tree-sitter-php` — build
  dependencies that run on the host (13 packages, §1.2).
- The worker build command is
  `RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true worker-build … --locked`
  (`crates/fullboard/worker/wrangler.toml:9`): it requires a **pre-populated
  cargo cache** and the exact toolchain installed, and it silently uses a
  different rustc from CI (`docs/deployment.md:123`).
- `fullboard-migration` runs the external `git` binary against a hard-coded
  reference commit (`crates/fullboard/migration/src/main.rs:46,981,997`) and
  writes through `tempfile`; it is a host tool by construction.
- `ureq` in the migration CLI has `default-features = false`, i.e. **no TLS**;
  it is only used against loopback `http://` URLs
  (`src/parity_http.rs:339,504`). Pointing the CLI at an `https://` server fails
  at runtime rather than at build time.

---

## 6. Build profile, artifact and toolchain

### 6.1 Profiles

```toml
# Cargo.toml:97-100
[profile.release]
lto = "fat"
codegen-units = 1
strip = "symbols"

# Cargo.toml:108-110
[profile.worker]
inherits = "release"
strip = "none"
```

- `[profile.worker]` correctly inherits fat LTO and one codegen unit. These are
  the right settings for a size-constrained wasm artifact.
- `strip = "none"` is deliberate and commented: `wasm-bindgen` needs the
  `target_features` custom section that a symbol strip would remove. **Verified
  present** in the artifact; but the same setting also keeps the `name` custom
  section, which is **1.02 MB** of the 17.68 MB module (§6.2).
- `panic` is **not set**. The target's panic strategy is `abort`
  (`rustc --print cfg --target wasm32-unknown-unknown` → `panic="abort"`), so
  today it is a no-op; stating `panic = "abort"` would document the intent and
  protect the build if the target ever gains unwinding. The workspace comment
  explains why the **native release** profile cannot abort (ext-php-rs catches
  panics), so a worker-only `panic = "abort"` is the safe place for it.
- No `opt-level` override: the worker compiles at release `3`, not `"s"`.
- **`wasm-opt` runs with `-O`, the conservative level.** `worker-build 0.8.7`
  enables `wasm-opt` for the custom/release profiles by default
  (`worker-build` source: `src/build/manifest.rs:181-195,299-305` → `["-O"]`,
  binaryen 132 per `src/versions.rs:11`) and caches it in
  `~/.cache/worker-build/wasm-opt-x86_64-linux-132`; the worker manifest has no
  `[package.metadata.wasm-pack]` block to change the arguments. The final module
  is therefore optimised, but at `-O` (not `-O3`/`--converge`), and the `name`
  section survives because only `--strip` removes it.

### 6.2 Measured artifact

`crates/fullboard/worker/build/index_bg.wasm`, last built 2026-11-24 20:49
(compared with `docs/deployment.md:129`):

| Section | Size |
|---|---|
| **Final module, after `wasm-bindgen` + `wasm-opt -O`** | **17,677,085 B** |
| `code` | 10.03 MB |
| `data` | 6.60 MB |
| `name` (custom) | 1.02 MB |
| `target_features` (custom) | present, tiny |
| gzip -9 of the final module | 5,737,840 B (5.73 MB) |

A newer module in `target/wasm32-unknown-unknown/worker/` (22:00) is
21,016,204 B before the final optimization stage, so the 5.73 MB figure is the
last *complete* measurement; re-measure after the next build.

Over the Workers **Free** 3 MiB limit, under the **Paid** 10 MiB limit, so
Workers Paid is mandatory (already recorded in `docs/deployment.md:129` and
`docs/operations.md:1397-1398`). `docs/deployment.md:129` records
5,734,840 B for the same file; the measurement here is 5,737,840 B — a 3 KB
difference, likely a transcription slip in that table; the file itself is
authoritative. Two dependency-driven contributors are worth
naming: the AVIF encoder chain (`ravif`/`rav1e`/`av-scenechange`, selected by
`crates/fullboard/worker/Cargo.toml:38`) and the runtime GraphQL parser kept by
`dynamic-schema` (`pest` + `regex`, `crates/fullboard/worker/Cargo.toml:13`).
The 6.6 MB data section is dominated by embedded assets: `src/avatars/assets.rs`
alone references 224 PNGs from `app/config/avatars` (≈7 MB of source files,
duplicates merged by the compiler), plus the font, translated strings, the
10k-password list and the template catalog. Very little of it is crate code.

### 6.3 Toolchain pins

| Tool | Pinned where | Value | Mismatch |
|---|---|---|---|
| `rustc` (deploy) | `crates/fullboard/worker/wrangler.toml:9` | **1.99.1** | — |
| `rustc` (CI + Docker extension) | `.github/workflows/ci.yml:458,461`, `Dockerfile:58` | **1.97.1** | Different minor from the deployed build |
| Workspace MSRV | `Cargo.toml:23` | **1.97** | Lower than both |
| Default toolchain on this machine | `rustup` | **1.95.0** | Below MSRV: bare `cargo build` refuses |
| `rust-toolchain.toml` | — | **absent** | No single source of truth; already noted in `docs/deployment.md:123` |
| `worker-build` | `docs/deployment.md:125`, `worker = "=0.8.7"` | **0.8.7** | Installed on `PATH`, not version-checked by the build |
| Wrangler | `crates/fullboard/worker/package.json:5`, lock | **4.166.0** | npm pinned; no `engines`/`.nvmrc` for Node |
| Node | `.github/workflows/ci.yml:161,228` | **24** | Not pinned for the Worker package |
| Compatibility date | `crates/fullboard/worker/wrangler.toml:3-4` | `2026-11-19`, `enable_ctx_exports` | Five days old; a recent date is itself a behaviour pin |

### 6.4 CI coverage

The Rust CI job builds and tests the **host** side only:
`cargo clippy --workspace --all-targets --all-features` and
`cargo test --workspace --exclude utopia-extension --all-features`, plus
`cargo +1.97.1 build -p utopia-extension`
(`.github/workflows/ci.yml:572-574,461`). **No workflow mentions
`fullboard-worker`, `worker-build`, `wrangler` or `wasm32`.** The only artifact
that is actually deployed is therefore never compiled in CI: a native-only crate,
a wasm-hostile default feature or a `getrandom` backend regression is discovered
at deploy time.

---

## 7. Unused and redundant dependencies

| Dependency | Where | Finding | Fix |
|---|---|---|---|
| `icu_normalizer` | workspace (`Cargo.toml:55`) and `php-std` (`crates/support/php-std/Cargo.toml:24`) | **Zero references** in any `.rs` file; it still compiles `icu_normalizer` + `icu_normalizer_data` into the extension | Remove from both manifests |
| `icu_properties` | `php-std` (`Cargo.toml:25`) | Unused in `php-std`; the worker declares its own copy and does use it (`crates/fullboard/worker/src/project/platforms.rs:3`) | Remove from `php-std` |
| `getrandom_04` | `crates/fullboard/worker/Cargo.toml:43-44` | Unused in code; exists to unify the wasm backend of `rand 0.10`'s `getrandom 0.4`. The comment at `:43` already says so | Keep; do not let `cargo-udeps`/`cargo-machete` "fix" it by removal |
| `sha2_11` | `crates/fullboard/worker/Cargo.toml:30` | Deliberate second SHA-2 major; used in 5 modules | Keep until the 0.11 migration (§3.1) |
| `utopia-image` default `ravif` | `crates/utopia/image/Cargo.toml:12` | The workspace disables defaults and the worker re-adds `ravif`; a future consumer that writes `utopia-image = { path = … }` silently opts into `rav1e`+`rayon` | Make `ravif` non-default, or document the rule in the crate doc |
| Duplicated exact pins | §5.1 | `flate2`/`tar` pinned twice; `mime_guess` pinned exactly in one crate and loosely in the other | Move shared pins to `[workspace.dependencies]` |

No unused **build** dependency was found: `serde`, `serde_json`, `tree-sitter`
and `tree-sitter-php` are all used by the worker `build.rs`; `cc` is used by
`php-std/build.rs`.

---

## 8. Per-crate notes

- **`fullboard-worker`** — the deployed Wasm. 29 (+1 wasm-only) direct
  dependencies, 4 build dependencies, no dev-dependencies; 33 `#[test]`
  functions in 10 modules, so unit tests rely only on production dependencies.
  Its dependency choices that matter: `ravif` (size), `dynamic-schema` (size),
  `tar`/`flate2` (archive handling, both with `default-features = false`),
  `tokio` with only `io-util` (no runtime, no `net`), `chrono` without `clock`,
  `worker` pinned to the `worker-build` version.
- **`fullboard-migration`** — host-only CLI: 19 dependencies including
  `p256`/`rsa` (JWT fixtures), `regex`, `zstd` (bundled C), `tempfile`, `ureq`
  without TLS, `tungstenite 0.24` (a second WebSocket stack), and the external
  `git` binary. 137 packages; nothing here is deployed.
- **`utopia-extension`** — native/PHP-only: `ext-php-rs 0.16.5`
  (`bindgen`/`clang-sys`, needs libclang and `php-config`), `libheif-sys`
  (system libheif ≥ 1.17 via `pkg-config`), `libwebp-sys` (vendored C compiled by
  `cc`), and `php-std` (PCRE2 + `rustix`). 10 direct dependencies, 210 packages.
  It deliberately excludes `ravif` (`crates/extension/Cargo.toml:24`), which is
  what keeps `rayon` out of the PHP process — the reason stated at
  `Cargo.toml:78-81`.
- **`php-std`** — native only; the most native-dense crate (PCRE2 C build,
  `rustix`, `unsafe-libyaml`), with two unused ICU declarations. It is correctly
  kept out of the worker by the three `cfg` gates.
- **`utopia-auth`** — wasm-capable only because its consumer enables
  `getrandom/wasm_js`; it also carries two AES generations (§3.1) and
  `sha1 0.11` against the workspace's `0.10`.
- **`utopia-domains` / `utopia-emails` / `utopia-image`** — dual-target with
  hand-written fallbacks; the divergence risk in §2.1 is the price of the
  `php-std` gate.
- **`utopia-dsn` / `utopia-locale` / `utopia-user-agent` / `utopia-validators`**
  — native only; do not add to the worker without first adding the same
  `cfg(not(all(target_family = "wasm", target_os = "unknown")))` gate.

---

## 9. Fix plan (ordered, none applied)

1. **Add a wasm CI job**: `RUSTUP_TOOLCHAIN=1.99.1 worker-build --profile worker
   --out-dir build -- --locked`, then assert the gzip size stays under a budget.
   This is the only check that covers the deployed artifact (the `worker-build`
   step also runs `wasm-bindgen` and `wasm-opt`, which a plain `cargo build`
   does not).
2. **Pin one toolchain** in `rust-toolchain.toml` (1.99.1) and use it for CI,
   Docker and `wrangler.toml`, or raise the MSRV and pin CI to 1.99.1. Keep the
   lockstep with `worker-build 0.8.7`.
3. **Tune the bundle**: pass explicit `wasm-opt` arguments through
   `[package.metadata.wasm-pack.profile.custom] wasm-opt = ["-O3", "--strip"]`
   (the default is `-O` and keeps the 1 MB `name` section), set
   `panic = "abort"` on `[profile.worker]`, and audit the 6.6 MB data section
   (avatar PNGs, font, translations) before it grows further.
4. **Document and guard the wasm boundary**: a comment in each native-only
   Utopia crate, plus a CI check that `php-std` never appears in the worker's
   `cargo tree --target wasm32`.
5. **Move `getrandom`'s wasm backend into the libraries** (a `wasm` feature on
   `utopia-auth`) instead of relying on the worker's feature unification; keep
   the existing `getrandom_04` comment.
6. **Fix licence metadata**: root `LICENSE`, `license.workspace = true` on
   `fullboard-worker` and `fullboard-migration`, a generated third-party notice,
   and a `cargo-deny` licence/advisory gate in CI (OSV covers advisories only).
7. **Reduce duplicates**: one AES generation in `utopia-auth`, `sha1`/`sha2`
   0.11 in the worker, `icu_normalizer`/`icu_properties` removal, shared pins in
   `[workspace.dependencies]`.
8. **Decide on `ravif` in the Worker**: it is one of the largest code
   contributors (with `async-graphql`). If AVIF output is required, keep it and
   budget for it; if it can be delegated (e.g. encode AVIF elsewhere), removing
   it removes `rav1e`, `av-scenechange` and `rayon` from the wasm graph at once.
9. **Keep the lock hygiene**: the 62 unbuilt entries (OpenSSL etc.) are
   inevitable with the current `ext-php-rs` Windows build deps, but the
   scanner ignore list should say so.

---

## 10. Top 15 risks

| # | Risk | Evidence | Impact | Fix |
|---|---|---|---|---|
| 1 | The deployed wasm target is never built in CI | No workflow mentions `wasm32`, `worker-build`, `wrangler` or `fullboard-worker`; CI is host-only (`ci.yml:572-574`) | A native-only crate, a wasm-hostile feature or a `getrandom` backend regression reaches deploy before anyone sees it | Wasm build + size-budget job |
| 2 | Bundle is 5.73 MB gzip / 17.68 MB after `wasm-opt -O` | `build/index_bg.wasm`; the newer intermediate module is 21.0 MB; `docs/deployment.md:129` | Workers Paid is mandatory; little headroom under 10 MiB; `-O` is the conservative level and 1.02 MB is a `name` section that `--strip` would remove | Tune `wasm-opt` args; audit data assets |
| 3 | `rayon`/`rayon-core` are compiled into the wasm graph | `utopia-image` `ravif` → `rav1e` → `av-scenechange` (unconditional rayon) | Any future call into rayon panics (no threads on wasm); contradicts the "No `rayon`" comment at `Cargo.toml:78` | Assert the path stays disabled, or drop `ravif` (§9.8) |
| 4 | Three Rust versions in play, no `rust-toolchain.toml` | 1.99.1 deploy (`wrangler.toml:9`), 1.97.1 CI/Docker (`ci.yml:458`, `Dockerfile:58`), MSRV 1.97 (`Cargo.toml:23`), local 1.95.0 | What CI checks is not what deploys; code size and lints can differ | One pinned toolchain file |
| 5 | `getrandom` wasm backend lives in the consumer, not the library | `utopia-auth` has `getrandom.workspace` without `wasm_js`; only the worker's edge enables it (`worker/Cargo.toml:20`) | `cargo build -p utopia-auth --target wasm32` fails; the 0.4 backend depends on an unused `getrandom_04` shim | Add a `wasm` feature to `utopia-auth`; keep the shim's comment |
| 6 | Four Utopia crates cannot compile for wasm but are not marked | `utopia-locale`, `utopia-validators`, `utopia-dsn`, `utopia-user-agent` depend on `php-std` unconditionally | A plausible reuse ("locale in the worker") fails to build on PCRE2/rustix rather than at review time | Document + CI guard |
| 7 | `fullboard-worker` and `fullboard-migration` declare no licence | `cargo metadata` → `license=None` for both | SBOM/redistribution reports `NOASSERTION` | `license.workspace = true` |
| 8 | No root `LICENSE` although `README.md:306` links it and `Cargo.toml:24` declares BSD-3-Clause | `git ls-files` has no root licence | Broken legal entry point for the whole Rust tree | Restore the file |
| 9 | No third-party attribution for the deployed module | No NOTICE/THIRD_PARTY; `jpeg-encoder` is `(MIT OR Apache-2.0) AND IJG`, 18 Unicode-3.0 packages carry ICU4X data, 3 are Apache-2.0-only | Apache-2.0 §4(d), IJG and Unicode notice obligations are unmet for the bundle | Generate a notice from `Cargo.lock` |
| 10 | 12 runtime duplicate crates in the Worker, mostly two RustCrypto generations | §3.1 (`digest` 0.10/0.11, `aes` 0.8/0.9, `sha1`, `sha2`, `base64`, `getrandom`, `miniz_oxide`, `rand_core`) | Bundle size, two implementations of the same primitive, doubled advisory surface | Converge on the 0.11 generation where possible |
| 11 | `sha2` is compiled twice on purpose | `crates/fullboard/worker/Cargo.toml:30` (`sha2` 0.10 + `sha2_11` 0.11) | Two SHA-256 implementations in one module; easy to import the wrong one | Move the whole crate to 0.11 + `hmac 0.13` |
| 12 | 16 exact pins, two of them duplicated across manifests | §5.1 (`flate2`, `tar`, `async-graphql`, `worker`, …) | Security patch releases are blocked until a manual/Renovate bump; `flate2`/`tar` must move twice; `async-graphql 7.2.1` and `bcrypt 0.17.1` force `base64` 0.22 | Shared pins in `[workspace.dependencies]`; loosen pins where possible |
| 13 | `utopia-image`'s default feature pulls the AVIF encoder | `crates/utopia/image/Cargo.toml:12`, workspace `default-features = false` (`Cargo.toml:34`) | One forgotten `default-features = false` puts `rav1e`+`rayon` into a native consumer (the Swoole fork hazard the comment warns about) | Make `ravif` opt-in |
| 14 | Native build surface of the extension is large and untracked | PCRE2 3.9 MB built by `cc` with JIT, libwebp built from source, system libheif ≥ 1.17, libclang + `php-config`, `unsafe-libyaml` | Reproducibility depends on `appwrite/base:2.4.2` and host packages; no SBOM of the linked C libraries | Record the native prerequisites per crate; generate an SBOM |
| 15 | Lockfile carries 62 packages no build compiles, with two stale-looking RUSTSEC ignores | OpenSSL/native-tls/schannel/security-framework (Windows build deps), `zip`/`bzip2`, WASI/Redox shims; `osv-scanner.toml:1-3,5-7` | Vulnerability/licence scanners flag packages that never ship, and the `paste` ignore reason only mentions the extension while the worker builds `rav1e` too | Reword the ignore reasons; annotate the lock-only set |

---

### Related documents

- [`docs/deployment.md`](deployment.md) — Cloudflare configuration, measured
  bundle size (§3), tool pins (§14).
- [`docs/architecture.md`](architecture.md) — workspace layout and build-time
  generation (§7).
- [`docs/unit-test-coverage.md`](unit-test-coverage.md) — what the Rust tests
  cover per crate.
- [`osv-scanner.toml`](../osv-scanner.toml) — the two accepted advisories.