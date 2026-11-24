# Software bill of materials — fullboard Worker

Snapshot of the deployed Worker dependencies, generated from the working tree on
2026-11-24 by [`crates/fullboard/migration/sbom.sh`](../crates/fullboard/migration/sbom.sh).

| Field | Value |
|---|---|
| Commit | `a53272a8f390c1f1da8e917d181deaea511c3e8a` (`a53272a8f3`) |
| Commit time | 2026-11-24T23:10:45Z |
| Working tree | dirty (uncommitted changes present; the generated JSON records the count at run time) |
| Generation mode | `cargo-metadata` (`--locked --offline`) plus `cargo tree` for wasm classification |
| Components | 569 (436 Cargo crates + 133 npm packages) |
| Migrations | 123 SQL files, `0001`–`0138` |
| Bundle build time | 2026-11-24T20:49:21Z |
| Bundle status | **STALE — predates the current tree** |
| Generated JSON | `/tmp/opencode/fullboard-worker-sbom.json` (not committed, about 270 KB at generation) |

The JSON is a simple, deterministic schema (not CycloneDX): `metadata`, `worker`,
`lockfiles`, `artifacts`, `bundle`, `migrations`, `toolchain`, `summary`, and a
sorted `components` array. Every Cargo and npm component carries `name`, `version`,
`license`, `relationship` (`root` / `direct` / `transitive` / `workspace`),
`direct`, `class` (`wasm` / `host`), source, checksum where the lockfile has one,
and `native`/`links` for packages that bind native code.

## Bundle artifacts — stale

| Artifact | Size | SHA-256 | mtime (UTC) |
|---|---:|---|---|
| `crates/fullboard/worker/build/index.js` | 42,566 B | `ee71e631d64ebe62946064e0ae1ccbf74e4e41f768c4858c84e75fd5da068496` | 2026-11-24T20:49:21.531Z |
| `crates/fullboard/worker/build/index_bg.wasm` | 17,677,085 B (16.9 MiB) | `a2037bcb0f2862f7be3ffde553fb3ec516be8cdd4ffbff45b1c97edcd08f375a` | 2026-11-24T20:49:21.510Z |

**The hashes identify the files currently on disk, not the current source tree.**
The bundle was built at 20:49:21Z, before the snapshot commit at 23:10:45Z and
before Worker source files written during generation (the tree was still being
edited). `bundle.stale` is therefore `true`; both the HEAD timestamp and the
newest build input are recorded in the JSON. Staleness is a conservative mtime
comparison (artifact vs. HEAD commit time and newest build input), not a content
diff. Rebuild the Worker
before treating these digests as the digest of this tree:

```sh
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked
```

Then rerun the SBOM script and replace this table. Until then, this document is a
dependency inventory of the tree, and the bundle section is historical.

## Counts

| Ecosystem | Total | Root | Direct | Transitive | Workspace-only | wasm | host | native/`links` | License gaps |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Cargo | 436 | 1 | 32 | 300 | 103 | 211 | 225 | 8 | 2 |
| npm | 133 | — | 1 | 132 | — | 0 | 133 | 59 | 0 |
| **Total** | **569** | **1** | **33** | **432** | **103** | **211** | **358** | **67** | **2** |

How the columns are derived:

- **Cargo inventory** is every package in `Cargo.lock` (436), including all
  workspace members, not only the Worker.
- **wasm** means `cargo tree -p fullboard-worker --target wasm32-unknown-unknown
  --edges normal` reaches the package, excluding proc-macro subtrees (they execute
  on the host during compilation and are not linked into the module). Build
  dependencies are host. This yields 211: the root, 30 direct crates and 180
  transitive crates.
- **host** is everything else: 2 direct build-only crates (`tree-sitter`,
  `tree-sitter-php`), 120 transitive crates not present in the Worker's wasm graph
  (build-only, proc-macro, host-target, or disabled optional features), and 103
  crates reachable only from other workspace members such as `fullboard-migration`
  and `utopia-extension`.
- **workspace-only** crates are not reachable from `fullboard-worker` at all.
- **native/`links`** is Cargo's `links` metadata for crates that declare a native
  library link, plus npm entries with `os`/`cpu`/`libc` or an install script.
- **npm** is every non-root entry in `crates/fullboard/worker/package-lock.json`;
  it is Wrangler build tooling. No npm package is bundled into the Worker, so all
  133 are `host`.

## License distribution

### Cargo — all 436 crates

35 distinct SPDX expressions; 434 crates declare one, 2 have no license field.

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
| Remaining 25 expressions | 35 |

Dual-licensed crates are counted once per expression; the list is not a legal
conclusion. Counting family occurrences instead (overlapping), MIT appears in 372
crates and Apache-2.0 in 315.

### Cargo — the 211 wasm crates

22 expressions; 210 of 211 wasm crates declare a license.

| Expression | Crates |
|---|---:|
| `MIT OR Apache-2.0` | 114 |
| `MIT` | 25 |
| `Apache-2.0 OR MIT` | 18 |
| `Unicode-3.0` | 15 |
| `BSD-3-Clause` | 7 |
| `BSD-2-Clause` | 5 |
| `MIT/Apache-2.0` | 4 |
| `Unlicense OR MIT` | 4 |
| Other 14 expressions | 18 |

No LGPL, GPL or AGPL expression appears among the wasm crates. The only
LGPL-2.1 text in the Cargo inventory is the disjunction
`MIT OR Apache-2.0 OR LGPL-2.1-or-later` on the two host-only `r-efi` versions
5.3.0 and 6.0.0.

### npm — 133 host packages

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

Fourteen packages carry LGPL-3.0 terms, all transitive Wrangler dependencies:
the ten `@img/sharp-libvips-*` binaries and four `@img/sharp-*` wrappers. They
are local image-processing tooling for Wrangler, not part of the deployed
Worker. The direct `wrangler@4.166.0` is `MIT OR Apache-2.0`.

### License gaps

| Ecosystem | Component | Version | Gap |
|---|---|---|---|
| Cargo | `fullboard-worker` | 0.1.0 | `Cargo.toml` declares neither `license` nor `license_file` |
| Cargo | `fullboard-migration` | 0.1.0 | `Cargo.toml` declares neither `license` nor `license_file` |

The root `Cargo.toml` sets `workspace.package.license = "BSD-3-Clause"`, but
these two member manifests do not inherit it with `license.workspace = true`, so
`cargo metadata` reports `license: null`. npm has no gaps. This is a metadata gap,
not a determination that the code is unlicensed; it should still be fixed in the
manifests before redistributing those crates.

## Notable native and host-only entries

Cargo crates that declare a native `links` key:

| Crate | Version | `links` | Relationship | Class | Why it is present |
|---|---|---|---|---|---|
| `clang-sys` | 1.9.1 | `clang` | workspace | host | bindgen/libclang for workspace tooling |
| `libheif-sys` | 5.3.1+1.23.1 | `heif` | transitive | host | `utopia-image` libheif feature; not enabled in the Worker |
| `openssl-sys` | 0.9.118 | `openssl` | workspace | host | extension/migration tooling |
| `tree-sitter` | 0.25.10 | `tree-sitter` | direct | host | Worker `build.rs` PHP parser |
| `tree-sitter-language` | 0.1.9 | `tree-sitter-language` | transitive | host | tree-sitter support |
| `zstd-sys` | 2.1.2+zstd.1.5.7 | `zstd` | workspace | host | `fullboard-migration` compression |
| `rayon-core` | 1.13.0 | `rayon-core` | transitive | **wasm** | image/ravif parallel pixel work; compiles for wasm32 |
| `wasm-bindgen-shared` | 0.2.130 | `wasm_bindgen` | transitive | **wasm** | wasm-bindgen support crate |

Adjacent host-only crates without a `links` key:

- `tree-sitter-php` 0.25.2 — direct build dependency of `build.rs`.
- `libheif-rs` 3.0.0, `libwebp-sys` 0.9.6 and `webp` 0.3.1 — host-only image
  codecs; the Worker's wasm image path uses the pure-Rust `image-webp` 0.2.4
  (class `wasm`), not these.
- Workspace-only: `fullboard-migration`, `utopia-extension`, `utopia-dsn`,
  `utopia-locale`, `utopia-user-agent`, `utopia-validators`. `php-std` is
  transitive but host-only.
- The four path crates actually linked into the Worker are `utopia-auth`,
  `utopia-domains`, `utopia-emails` and `utopia-image`; all are `wasm`.

npm tooling is anchored by `wrangler@4.166.0` (the single direct package). Of the
133 packages, 59 are platform-specific or have install scripts: `workerd@1.20261119.1`
plus its platform packages, `esbuild@0.28.2` plus its platform packages,
`sharp@0.35.5` plus `@img/sharp-libvips-*`, and the Darwin-only `fsevents@2.3.3`.
The lockfile includes every OS/CPU variant; only the Linux x64 ones (including
musl variants) are relevant to this host. All are host tooling.

## Migrations

| Field | Value |
|---|---|
| Directory | `crates/fullboard/worker/migrations` |
| Count | 123 SQL files |
| Range | `0001`–`0138` |
| Missing numbers | `0102`, `0113`, `0115`–`0117`, `0120`–`0129` (15 gaps) |
| Set digest | `01d158923e1e667b3ef8c1d0eb9117d1c3e795480fd73e00f6815e780354fc22` |

The digest is SHA-256 over the sorted lines `<filename>\t<sha256(file)>`, so it
changes if a migration is added, removed or edited. The gaps are numbers absent
from the directory; Wrangler applies the files that are present
(`migrations_dir = "migrations"` in `wrangler.toml`). Other documents cite their
own migration snapshots; this count comes from the directory.

## Toolchain

Pinned in the tree:

| Pin | Value | Source |
|---|---|---|
| Rustup toolchain | `1.99.1` | Wrangler build command |
| Cargo `rust-version` | `1.97` | workspace `Cargo.toml` |
| `worker` crate | `=0.8.7` | `crates/fullboard/worker/Cargo.toml` |
| Wrangler | `4.166.0` | `crates/fullboard/worker/package.json` |
| Compatibility date | `2026-11-19` | `wrangler.toml` (`enable_ctx_exports`) |
| Build profile / target | `worker` / `wasm32-unknown-unknown` | `wrangler.toml` / worker build |

Detected in the generation environment (not proven build provenance):

| Tool | Version |
|---|---|
| `rustc` / `cargo` | 1.95.0 (active default toolchain, **not** the pinned 1.99.1) |
| `worker-build` | 0.8.7 |
| `wasm-bindgen` | 0.2.130 |
| `wrangler` (local `node_modules`) | 4.166.0 |
| Node / npm | 24.22.2 / 11.19.1 |
| Python | 3.12.3 |

The Wrangler build command is recorded verbatim in
`toolchain.buildCommand`:

```text
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true worker-build --profile worker --out-dir build -- --locked
```

Because the bundle is stale, the detected 1.95.0 toolchain says nothing about the
toolchain that produced the current `.wasm`; rebuild before claiming provenance.

## Regeneration

Run from the repository root:

```sh
mkdir -p /tmp/opencode
bash crates/fullboard/migration/sbom.sh \
  --output /tmp/opencode/fullboard-worker-sbom.json
```

Without `--output`, the JSON goes to stdout. The script:

- reads `Cargo.lock` and `crates/fullboard/worker/package-lock.json`;
- runs `cargo metadata --locked --offline` and, for classification,
  `cargo tree -p fullboard-worker --target wasm32-unknown-unknown --edges normal
  --locked --offline --no-dedupe`;
- computes artifact hashes, migration count/digest, commit and staleness from local
  files and git;
- never reads `.env`, `.dev.vars` or registry credentials, and includes no tokens;
- exits 0 in normal mode. If cargo is unavailable or metadata fails, it emits a
  `cargo-lock-fallback` JSON with `degraded: true`; licenses and wasm/host classes
  are then `unknown` because `Cargo.lock` has no edges or license metadata, and
  direct dependencies are matched by name rather than resolved version.

Quick check:

```sh
jq '.summary, .migrations, .bundle' /tmp/opencode/fullboard-worker-sbom.json
jq empty /tmp/opencode/fullboard-worker-sbom.json
```

## Verification performed

- `bash -n crates/fullboard/migration/sbom.sh` — exit 0.
- `shellcheck crates/fullboard/migration/sbom.sh` (ShellCheck 0.9.0) — exit 0,
  no findings.
- Normal run with `--output` — exit 0, mode `cargo-metadata`, 569 components.
- `jq empty` on the output — exit 0.
- Degraded run with `PATH=/usr/bin:/bin` (no cargo) — exit 0, mode
  `cargo-lock-fallback`, warning on stderr.
- Two back-to-back runs on the actively edited tree differed only in file mtimes
  and the dirty-entry count, which are input data. For a fixed tree the ordering
  and serialization are deterministic.

## Scope and limits

- This is an inventory of the Rust lockfile and the Worker npm lockfile. It does
  not cover PHP, the console app, Docker base images, or OS packages.
- It is not a vulnerability report; no CVE/OSV scan is included.
- Cargo checksums come from `Cargo.lock`; npm checksums are the `integrity` values
  from `package-lock.json`. The script does not re-download or re-verify files.
- License fields are SPDX expressions from metadata, not a legal review. License
  texts are not copied into the JSON or this document.
- The bundle digest is stale; see the bundle section above before using it as
  release evidence.