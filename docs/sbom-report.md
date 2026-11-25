# SBOM and license report — fullboard Worker and migration tool

- **Generated:** 2026-11-25T00:35Z (snapshot; the working tree was moving)
- **Repository:** `fullboard` (Appwrite monorepo), branch `work/migration-rust-cloudflare`
- **Scope:** Rust workspace resolved by `Cargo.lock` (436 packages) and the
  Worker build tooling in `crates/fullboard/worker/package-lock.json`
  (133 packages). The deployed Worker is `fullboard-worker`; the CLI is
  `fullboard-migration`.
- **Generator:** [`crates/fullboard/migration/sbom.sh`](../crates/fullboard/migration/sbom.sh)
  in `--deterministic` mode (`cargo metadata --locked --offline`, no network).
- **Artifact:** [`crates/fullboard/migration/fullboard-sbom.json`](../crates/fullboard/migration/fullboard-sbom.json)
- **Artifact SHA-256:** `d599f2f182d9af94d0776b541b335c7a3b3c9b4012de0ff327b1e7438bab20c2`
- **Artifact size:** 321,437 bytes

The artifact is a dependency-only document: it omits git state, mtimes,
artifact hashes and detected tool versions, so two runs on the same lockfiles
and migration set produce byte-identical output. It is a generated working-tree
file; this task did not run `git commit`.

## Result

| Check | Result |
|---|---|
| Forbidden licenses (GPL/AGPL/SSPL) | **0 crates / 0 packages** |
| Unknown SPDX identifiers | **0** |
| Crates with no license field | **2** (both first-party path crates, metadata gap) |
| Licenses outside the allow-list | **35** (all permissive or weak copyleft; 8 are in the wasm module, none copyleft) |
| Duplicate crate versions | **31 names** (all Cargo; npm has none) |
| Deterministic output | **Pass** (two runs byte-identical) |
| `bash -n` / ShellCheck | **Pass** (exit 0) |
| CVE/OSV scan | **Not performed** — no scanner installed (see [Limits](#limits)) |

No GPL, AGPL or SSPL dependency was found in either lockfile. The two
first-party crates without a license field are a manifest metadata gap, not a
statement that the code is unlicensed: the workspace declares
`license = "BSD-3-Clause"`, but `fullboard-worker` and `fullboard-migration`
do not inherit it with `license.workspace = true`.

## Commands

Run from the repository root:

```sh
bash -n crates/fullboard/migration/sbom.sh
shellcheck crates/fullboard/migration/sbom.sh
bash crates/fullboard/migration/sbom.sh --deterministic \
  --output crates/fullboard/migration/fullboard-sbom.json
jq empty crates/fullboard/migration/fullboard-sbom.json
sha256sum crates/fullboard/migration/fullboard-sbom.json
```

Reproduction check (must print nothing and exit 0):

```sh
bash crates/fullboard/migration/sbom.sh --deterministic \
  --output /tmp/opencode/fullboard-sbom-check.json
cmp crates/fullboard/migration/fullboard-sbom.json \
  /tmp/opencode/fullboard-sbom-check.json
```

The non-deterministic mode is unchanged and still adds git state, build-input
mtimes, bundle artifact hashes and detected tool versions:

```sh
bash crates/fullboard/migration/sbom.sh \
  --output /tmp/opencode/fullboard-worker-sbom.json
```

## SBOM schema

Top-level keys: `bomFormat`, `specVersion` (`1.1`), `metadata`, `worker`,
`migration`, `vendoredAssets`, `lockfiles`, `migrations`, `toolchain`,
`licensePolicy`, `summary`, `components`.

Every entry in `components` carries:

- `name`, `version`, `ecosystem` (`cargo` / `npm`), `id`;
- `source` (`registry`, `git`, `path`), `checksum` (Cargo lock checksum or npm
  `integrity`), `license`, `licenseStatus` (`declared` / `file` / `missing`);
- `relationship` relative to the Worker (`root`, `direct`, `transitive`,
  `workspace`), `direct`, `class` (`wasm` / `host` / `unknown`), `native`,
  `links`, `products`;
- `products` lists the roots that reach the component:
  `["worker"]`, `["migration"]`, both, or `[]` for workspace-only crates.
- Path crates also carry `manifestPath`.

`licensePolicy` holds the machine-checked allow-list, the full flagged list and
the duplicate-version list, so the report can be regenerated without
re-classifying by hand.

## Inventory totals

| Ecosystem | Total | Root | Direct | Transitive | Workspace-only | wasm | host | native / `links` | License gaps |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Cargo | 436 | 1 | 32 | 300 | 103 | 211 | 225 | 8 | 2 |
| npm | 133 | — | 1 | 132 | — | 0 | 133 | 59 | 0 |
| **Total** | **569** | **1** | **33** | **432** | **103** | **211** | **358** | **67** | **2** |

- Cargo covers every package in `Cargo.lock`, including all workspace members,
  not only the Worker.
- `wasm` means `cargo tree -p fullboard-worker --target wasm32-unknown-unknown
  --edges normal` reaches the package, excluding proc-macro subtrees.
- npm packages are Wrangler build tooling and are never linked into the wasm
  bundle, so all 133 are `host`.
- 8 Cargo crates and 59 npm packages declare native/`links` metadata or an
  install script.

### Per product

| Product | Crate | Version | Cargo components | npm components | Total |
|---|---|---|---:|---:|---:|
| Worker (deployed wasm) | `fullboard-worker` | 0.1.0 | 333 | 133 | 466 |
| Migration CLI | `fullboard-migration` | 0.1.0 | 218 | 0 | 218 |

Cargo product overlap: 166 crates are reachable from both roots, 167 from the
Worker only, 52 from the migration tool only, and 51 from neither (extension
and other workspace-only crates). These counts are sets, so the two product
totals overlap and must not be added.

Lockfile identities used for this snapshot:

| Lockfile | Packages | Size | SHA-256 |
|---|---:|---:|---|
| `Cargo.lock` | 436 | 104,938 B | `709a9ea03fae1ddf904fce699b9c43b992c49abd247cbcd4ac6fa791478bfe38` |
| `crates/fullboard/worker/package-lock.json` | 133 | 69,014 B | `facc720bc4c3abb02d7166c7c690f989a189784fe5b81fb6bd671a82e6fd98db` |

## License policy

Allow-list used for the pass/fail decision:

`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `BSD-4-Clause`, `ISC`,
`Unicode-3.0`, `Zlib`, `MPL-2.0`.

Classification is per SPDX expression, using the identifiers after expanding
`AND`, `OR`, parentheses and the deprecated slash form (`MIT/Apache-2.0` is
treated as a disjunction). The exception operand of `WITH` is not a license
and is ignored.

| Category | Meaning | Cargo | npm | Total |
|---|---|---:|---:|---:|
| allowed | every identifier is in the allow-list | 415 | 117 | 532 |
| review | permissive or weak copyleft outside the allow-list | 19 | 16 | 35 |
| forbidden | GPL, AGPL or SSPL identifier present | 0 | 0 | 0 |
| unknown | unrecognised identifier or no license expression | 0 | 0 | 0 |
| missing | manifest/lock entry has no license field | 2 | 0 | 2 |
| **Total** | | **436** | **133** | **569** |

There is no `licenseStatus: "file"` component in this snapshot: no package
declares only a license file without an SPDX expression.

## License histogram

### Cargo — all 436 crates

35 distinct SPDX expressions; 434 crates declare one, 2 do not.

| Expression | Crates |
|---|---:|
| `MIT OR Apache-2.0` | 215 |
| `MIT` | 63 |
| `Apache-2.0 OR MIT` | 47 |
| `Unicode-3.0` | 18 |
| `BSD-3-Clause` | 17 |
| `MIT/Apache-2.0` | 16 |
| `Apache-2.0` | 7 |
| `BSD-2-Clause` | 6 |
| `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | 5 |
| `Unlicense OR MIT` | 5 |
| `Apache-2.0 WITH LLVM-exception` | 2 |
| `Apache-2.0/MIT` | 2 |
| `BSD-2-Clause OR Apache-2.0 OR MIT` | 2 |
| `BSD-3-Clause OR Apache-2.0` | 2 |
| `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | 2 |
| `MIT OR Apache-2.0 OR Zlib` | 2 |
| `MIT OR Zlib OR Apache-2.0` | 2 |
| `Unlicense/MIT` | 2 |
| `Zlib` | 2 |
| `Zlib OR Apache-2.0 OR MIT` | 2 |
| `(Apache-2.0 OR MIT) AND BSD-3-Clause` | 1 |
| `(MIT OR Apache-2.0) AND IJG` | 1 |
| `(MIT OR Apache-2.0) AND NCSA` | 1 |
| `(MIT OR Apache-2.0) AND Unicode-3.0` | 1 |
| `0BSD OR MIT OR Apache-2.0` | 1 |
| `Apache-2.0 / MIT` | 1 |
| `Apache-2.0 OR BSL-1.0` | 1 |
| `BSL-1.0` | 1 |
| `CC0-1.0 OR Apache-2.0` | 1 |
| `CC0-1.0 OR MIT-0` | 1 |
| `CC0-1.0 OR MIT-0 OR Apache-2.0` | 1 |
| `CDLA-Permissive-2.0` | 1 |
| `ISC` | 1 |
| `MIT AND BSD-3-Clause` | 1 |
| `bzip2-1.0.6` | 1 |
| *(no license field)* | 2 |

### npm — all 133 packages

11 distinct expressions; every entry declares one.

| Expression | Packages |
|---|---:|
| `MIT` | 88 |
| `Apache-2.0` | 21 |
| `LGPL-3.0-or-later` | 10 |
| `MIT OR Apache-2.0` | 4 |
| `Apache-2.0 AND LGPL-3.0-or-later` | 3 |
| `BSD-2-Clause` | 2 |
| `0BSD` | 1 |
| `Apache-2.0 AND LGPL-3.0-or-later AND MIT` | 1 |
| `BSD-3-Clause` | 1 |
| `CC0-1.0` | 1 |
| `ISC` | 1 |

### Identifier occurrences (overlapping)

Dual-licensed components appear once per identifier, so these totals exceed the
component counts and are not a legal conclusion.

| Cargo identifier | Crates | npm identifier | Packages |
|---|---:|---|---:|
| MIT | 372 | MIT | 93 |
| Apache-2.0 | 315 | Apache-2.0 | 29 |
| BSD-3-Clause | 21 | LGPL-3.0-or-later | 14 |
| Unicode-3.0 | 19 | BSD-2-Clause | 2 |
| BSD-2-Clause | 8 | 0BSD | 1 |
| Zlib | 8 | BSD-3-Clause | 1 |
| Unlicense | 7 | CC0-1.0 | 1 |
| CC0-1.0 | 3 | ISC | 1 |
| BSL-1.0 | 2 | | |
| LGPL-2.1-or-later | 2 | | |
| MIT-0 | 2 | | |
| 0BSD | 1 | | |
| CDLA-Permissive-2.0 | 1 | | |
| IJG | 1 | | |
| ISC | 1 | | |
| NCSA | 1 | | |
| bzip2-1.0.6 | 1 | | |

## Flagged crates

### Missing license field — 2

| Component | Version | Manifest | Gap |
|---|---|---|---|
| `fullboard-worker` | 0.1.0 | `crates/fullboard/worker/Cargo.toml` | no `license` / `license_file`; does not inherit `workspace.package.license` |
| `fullboard-migration` | 0.1.0 | `crates/fullboard/migration/Cargo.toml` | no `license` / `license_file`; does not inherit `workspace.package.license` |

Both are first-party, `publish = false` path crates. The root workspace sets
`license = "BSD-3-Clause"`. The fix is to add `license.workspace = true` to the
two member manifests; this report does not change Cargo files.

### Forbidden (GPL/AGPL/SSPL) — 0

No identifier beginning with `GPL-`, `AGPL-` or `SSPL-` occurs in any Cargo or
npm expression. `LGPL-*` is not GPL and is classified as `review`, below.

### Unknown — 0

Every identifier in every expression maps to the allow-list or the review list.
No entry was skipped or guessed.

### Review — 35

These are permissive or weak-copyleft licenses outside the strict allow-list.
They are recorded for an explicit human decision, not treated as failures.

#### Cargo — 19 crates

| Crate | Version | License | Class | Products |
|---|---|---|---|---|
| `adler2` | 2.0.1 | `0BSD OR MIT OR Apache-2.0` | wasm | migration, worker |
| `aho-corasick` | 1.1.5 | `Unlicense OR MIT` | wasm | migration, worker |
| `byteorder` | 1.5.0 | `Unlicense OR MIT` | wasm | migration, worker |
| `byteorder-lite` | 0.1.0 | `Unlicense OR MIT` | wasm | worker |
| `constant_time_eq` | 0.6.1 | `CC0-1.0 OR MIT-0 OR Apache-2.0` | host | — |
| `imgref` | 1.12.3 | `CC0-1.0 OR Apache-2.0` | wasm | worker |
| `jpeg-encoder` | 0.7.1 | `(MIT OR Apache-2.0) AND IJG` | wasm | worker |
| `libbz2-rs-sys` | 0.2.6 | `bzip2-1.0.6` | host | — |
| `libfuzzer-sys` | 0.4.13 | `(MIT OR Apache-2.0) AND NCSA` | host | worker |
| `memchr` | 2.8.3 | `Unlicense OR MIT` | wasm | migration, worker |
| `ppmd-rust` | 1.5.2 | `CC0-1.0 OR MIT-0` | host | — |
| `r-efi` | 5.3.0 | `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | host | migration, worker |
| `r-efi` | 6.0.0 | `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | host | migration, worker |
| `ryu` | 1.0.23 | `Apache-2.0 OR BSL-1.0` | wasm | migration, worker |
| `same-file` | 1.0.6 | `Unlicense/MIT` | host | worker |
| `walkdir` | 2.5.0 | `Unlicense/MIT` | host | worker |
| `webpki-root-certs` | 1.0.12 | `CDLA-Permissive-2.0` | host | migration |
| `winapi-util` | 0.1.11 | `Unlicense OR MIT` | host | worker |
| `xxhash-rust` | 0.8.19 | `BSL-1.0` | host | migration, worker |

Eight review crates are in the wasm module: `adler2`, `aho-corasick`,
`byteorder`, `byteorder-lite`, `imgref`, `jpeg-encoder`, `memchr`, `ryu`.
All eight are permissive (0BSD/Unlicense/MIT/Apache-2.0/CC0/IJG). No LGPL or
GPL-option crate is in the wasm class: `r-efi` (the only LGPL option in Cargo)
is host-only and offers MIT/Apache-2.0 alternatives.

#### npm — 16 packages

| Package | Version | License | Class |
|---|---|---|---|
| `@img/sharp-libvips-darwin-arm64` | 1.3.4 | `LGPL-3.0-or-later` | host |
| `@img/sharp-libvips-darwin-x64` | 1.3.4 | `LGPL-3.0-or-later` | host |
| `@img/sharp-libvips-linux-arm` | 1.3.4 | `LGPL-3.0-or-later` | host |
| `@img/sharp-libvips-linux-arm64` | 1.3.4 | `LGPL-3.0-or-later` | host |
| `@img/sharp-libvips-linux-ppc64` | 1.3.4 | `LGPL-3.0-or-later` | host |
| `@img/sharp-libvips-linux-riscv64` | 1.3.4 | `LGPL-3.0-or-later` | host |
| `@img/sharp-libvips-linux-s390x` | 1.3.4 | `LGPL-3.0-or-later` | host |
| `@img/sharp-libvips-linux-x64` | 1.3.4 | `LGPL-3.0-or-later` | host |
| `@img/sharp-libvips-linuxmusl-arm64` | 1.3.4 | `LGPL-3.0-or-later` | host |
| `@img/sharp-libvips-linuxmusl-x64` | 1.3.4 | `LGPL-3.0-or-later` | host |
| `@img/sharp-wasm32` | 0.35.5 | `Apache-2.0 AND LGPL-3.0-or-later AND MIT` | host |
| `@img/sharp-win32-arm64` | 0.35.5 | `Apache-2.0 AND LGPL-3.0-or-later` | host |
| `@img/sharp-win32-ia32` | 0.35.5 | `Apache-2.0 AND LGPL-3.0-or-later` | host |
| `@img/sharp-win32-x64` | 0.35.5 | `Apache-2.0 AND LGPL-3.0-or-later` | host |
| `@speed-highlight/core` | 1.2.24 | `CC0-1.0` | host |
| `tslib` | 2.9.1 | `0BSD` | host |

The fourteen LGPL entries are all transitive Wrangler image-processing
dependencies (`sharp`/`libvips`), present in the lockfile as every OS/CPU
variant. They are build-time tooling for Wrangler and are not part of the
deployed Worker bundle. The direct `wrangler@4.166.0` is `MIT OR Apache-2.0`.
If distributing the npm toolchain itself, the LGPL obligations for those
binaries apply.

## Duplicate crate versions

31 Cargo package names resolve to more than one version. npm has no duplicated
package name with different versions. Versions are shown in the SBOM's
lexicographic order.

| Crate | Versions | Count |
|---|---|---:|
| `aes` | 0.8.4, 0.9.4 | 2 |
| `base64` | 0.22.1, 0.23.1 | 2 |
| `block-buffer` | 0.10.4, 0.12.1 | 2 |
| `cipher` | 0.4.4, 0.5.2 | 2 |
| `const-oid` | 0.10.3, 0.9.6 | 2 |
| `cpufeatures` | 0.2.17, 0.3.1 | 2 |
| `crypto-common` | 0.1.7, 0.2.2 | 2 |
| `darling` | 0.23.0, 0.24.1 | 2 |
| `darling_core` | 0.23.0, 0.24.1 | 2 |
| `darling_macro` | 0.23.0, 0.24.1 | 2 |
| `der` | 0.7.10, 0.8.3 | 2 |
| `digest` | 0.10.7, 0.11.3 | 2 |
| `getrandom` | 0.2.17, 0.3.4, 0.4.3 | 3 |
| `hmac` | 0.12.1, 0.13.0 | 2 |
| `inout` | 0.1.4, 0.2.6 | 2 |
| `itertools` | 0.14.0, 0.15.0 | 2 |
| `miniz_oxide` | 0.8.9, 0.9.1 | 2 |
| `nom` | 7.1.3, 8.0.0 | 2 |
| `pem-rfc7468` | 0.7.0, 1.0.0 | 2 |
| `r-efi` | 5.3.0, 6.0.0 | 2 |
| `rand` | 0.10.4, 0.8.8, 0.9.5 | 3 |
| `rand_chacha` | 0.3.1, 0.9.0 | 2 |
| `rand_core` | 0.10.1, 0.6.4, 0.9.5 | 3 |
| `sha1` | 0.10.7, 0.11.0 | 2 |
| `sha2` | 0.10.9, 0.11.1 | 2 |
| `strum` | 0.27.2, 0.28.0 | 2 |
| `strum_macros` | 0.27.2, 0.28.0 | 2 |
| `syn` | 2.0.119, 3.0.10 | 2 |
| `thiserror` | 1.0.69, 2.0.21 | 2 |
| `thiserror-impl` | 1.0.69, 2.0.21 | 2 |
| `tungstenite` | 0.24.0, 0.30.0 | 2 |

These duplicates come from the workspace mixing dependency generations (for
example the Worker's `sha2` 0.10 and `sha2_11` 0.11, and the migration tool's
`tungstenite` 0.24 versus the Worker's 0.30). They increase build time and
surface area; they are recorded here, not resolved by this task.

## Vendored and pinned assets

| Asset | Kind | Declared pin | Locked / observed | Source | Checksum |
|---|---|---|---|---|---|
| `wasm-bindgen` | Cargo crate linked into the wasm module | none independently; follows the `worker` crate graph | 0.2.130 | registry | `a0181c14ddd6c7b8b0b0132a5f1ea2f32be0d893cd3ea97b6e3b28886b8a3d1c` |
| `worker-build` | build tool invoked by Wrangler | **not pinned in-tree** | 0.8.7 observed locally; `worker` crate pinned `=0.8.7` | `cargo install` | — |
| `wrangler` | npm build tool | `4.166.0` in `package.json` | 4.166.0 | registry | `sha512-qMz0sHGXqEC0Va8T6dAaG0ggp9tCcuHHYMUQzRKbtZg6+MPAPb6oBu1757IaeugNJHPAz+twHiA+zDyXWQLsLw==` |

Toolchain pins from the tree:

| Pin | Value | Source |
|---|---|---|
| Rustup toolchain | `1.99.1` | `crates/fullboard/worker/wrangler.toml` build command |
| Cargo `rust-version` | `1.97` | workspace `Cargo.toml` |
| `worker` crate | `=0.8.7` | `crates/fullboard/worker/Cargo.toml` |
| Wrangler | `4.166.0` | `crates/fullboard/worker/package.json` |
| Compatibility date | `2026-11-19` | `wrangler.toml` |
| Compatibility flags | `enable_ctx_exports` | `wrangler.toml` |
| Workspace license | `BSD-3-Clause` | root `Cargo.toml` |

The Wrangler build command recorded verbatim:

```text
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true worker-build --profile worker --out-dir build -- --locked
```

`worker-build` is the one build asset with no in-tree version pin. The build
command constrains the Rust toolchain (`RUSTUP_TOOLCHAIN=1.99.1`) but not the
tool itself; reproducibility relies on the installed `worker-build` version
matching the pinned `worker` crate (0.8.7 in this environment).

## Determinism and validation performed

| Check | Evidence |
|---|---|
| Shell syntax | `bash -n crates/fullboard/migration/sbom.sh` — exit 0 |
| Static analysis | `shellcheck crates/fullboard/migration/sbom.sh` (0.9.0) — exit 0, no findings |
| JSON validity | `jq empty crates/fullboard/migration/fullboard-sbom.json` — exit 0 |
| Idempotence | Two consecutive `--deterministic` runs produced byte-identical files; `cmp` exit 0 |
| Mtime independence | Touching `crates/fullboard/worker/src/lib.rs` between runs did not change the output hash |
| Stable ordering | Components sorted by ecosystem, lower-cased name, version, id and source; all maps serialized with `sort_keys=True` |
| No network | `cargo metadata` and `cargo tree` are run with `--locked --offline` |
| Degraded mode | With `cargo` absent from `PATH`, normal mode exits 0 with `mode=cargo-lock-fallback`, `degraded=true` |
| Deterministic guard | With `cargo` absent, `--deterministic` exits 1 with a clear error instead of writing an unlicensed/unknown SBOM |
| Whitespace | `git diff --check -- crates/fullboard/migration/sbom.sh` — exit 0 |

The artifact hash changed between early and final runs because the migration set
and `Cargo.lock` changed while other work continued; with the lockfiles and
migration set fixed, the output is stable. The snapshot records
**129** migration files (`0001`–`0142`, 14 gaps) with set digest
`0ff4d2abb6326fe178d6be32f5b5744c1c04dabeca2b053ef767501e3b19616d`.
The migration count is input data, not dependency data; regenerate after any
migration change.

## Relationship to `docs/sbom.md`

[`docs/sbom.md`](sbom.md) is an earlier narrative snapshot of the Worker
inventory (2026-11-24, 569 components, 123 migrations). This report is the
dependency and license verification for the current generation. The lockfile
inventory still totals 569 components; the migration count has moved on and
the machine-readable `licensePolicy`, per-product membership, duplicate list
and vendored pins are new here. `docs/sbom.md` was left untouched by this task.

## Limits

- **No vulnerability scan.** `osv-scanner`, `cargo-audit`, `cargo-deny`,
  `trivy`, `grype` and `syft` are all absent from this environment; none was
  run. This report makes no CVE, advisory or exploitability claim. The
  repository has an `osv-scanner.toml`, but the binary is not installed.
- **License metadata only.** Licenses are the SPDX expressions declared in
  `cargo metadata` and `package-lock.json`. License texts are not copied or
  compared, and this is not a legal review.
- **Scope.** Only the Rust workspace and the Worker npm lockfile. PHP
  dependencies (`composer.lock`), the Console app, Docker base images and OS
  packages are out of scope.
- **npm is build tooling.** The 133 npm packages run Wrangler and are not in
  the deployed wasm bundle. Their licenses still matter if the toolchain is
  redistributed.
- **First-party gap.** The two `missing` entries are metadata gaps in
  first-party manifests, not third-party unlicensed code.
- **Snapshot.** The working tree was moving during generation (other work
  added migrations). Re-run the two commands above for a snapshot tied to a
  different commit or migration set; the recorded hash covers only the file as
  generated here.