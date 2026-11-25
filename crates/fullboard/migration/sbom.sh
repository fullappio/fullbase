#!/usr/bin/env bash
#
# Generate a deterministic software bill of materials for the deployed
# fullboard Worker (Cargo.lock + crates/fullboard/worker/package-lock.json).
#
# The script only reads local files. Cargo is invoked with --locked --offline,
# so no registry or network access happens.
#
#   bash crates/fullboard/migration/sbom.sh --output /tmp/opencode/fullboard-worker-sbom.json
#   bash crates/fullboard/migration/sbom.sh --deterministic --output crates/fullboard/migration/fullboard-sbom.json
#
# Without --output the JSON is written to stdout.

set -euo pipefail

SCRIPT_DIR=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(CDPATH='' cd -- "$SCRIPT_DIR/../../.." && pwd)
WORKER_DIR="$REPO_ROOT/crates/fullboard/worker"
OUTPUT=""
DETERMINISTIC=0

usage() {
    cat <<'EOF'
Usage: sbom.sh [--deterministic] [--output PATH]

Emit a deterministic JSON SBOM for the fullboard Worker and the
fullboard-migration tool.

Options:
  -o, --output PATH    Write the JSON to PATH instead of stdout.
      --deterministic  Dependency-only document: no git state, mtimes,
                       artifact hashes or detected tool versions. Two runs
                       on the same lockfiles produce byte-identical output.
                       Requires cargo metadata (--locked --offline).
  -h, --help           Show this help.

Reads Cargo.lock and crates/fullboard/worker/package-lock.json. Uses
cargo metadata/tree with --locked --offline when cargo is available.
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        -o|--output)
            if [ "$#" -lt 2 ]; then
                echo "sbom: --output requires a path" >&2
                exit 2
            fi
            OUTPUT=$2
            shift 2
            ;;
        --deterministic)
            DETERMINISTIC=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "sbom: unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

for tool in python3 git; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "sbom: required tool not found: $tool" >&2
        exit 1
    fi
done

if ! python3 -c 'import tomllib' >/dev/null 2>&1; then
    echo "sbom: Python 3.11 or newer is required (tomllib)" >&2
    exit 1
fi

if [ ! -f "$REPO_ROOT/Cargo.lock" ]; then
    echo "sbom: missing $REPO_ROOT/Cargo.lock" >&2
    exit 1
fi

if [ ! -f "$WORKER_DIR/package-lock.json" ]; then
    echo "sbom: missing $WORKER_DIR/package-lock.json" >&2
    exit 1
fi

WORK_DIR=$(mktemp -d "${TMPDIR:-/tmp}/fullboard-sbom.XXXXXX")
trap 'rm -rf "$WORK_DIR"' EXIT

MODE="cargo-metadata"
METADATA_PATH=""
TREE_PATH=""

if command -v cargo >/dev/null 2>&1; then
    if (cd "$REPO_ROOT" && cargo metadata --locked --offline --format-version 1 >"$WORK_DIR/metadata.json" 2>"$WORK_DIR/metadata.err"); then
        METADATA_PATH="$WORK_DIR/metadata.json"
    else
        MODE="cargo-lock-fallback"
        echo "sbom: cargo metadata failed; falling back to Cargo.lock (licenses and wasm/host classes will be unknown)" >&2
        sed -n '1,3p' "$WORK_DIR/metadata.err" >&2 || true
    fi
else
    MODE="cargo-lock-fallback"
    echo "sbom: cargo not found; falling back to Cargo.lock (licenses and wasm/host classes will be unknown)" >&2
fi

if [ "$MODE" = "cargo-metadata" ]; then
    if (cd "$REPO_ROOT" && cargo tree -p fullboard-worker --target wasm32-unknown-unknown \
        --edges normal --locked --offline --no-dedupe --prefix depth --format '{p}' \
        >"$WORK_DIR/tree.txt" 2>"$WORK_DIR/tree.err"); then
        TREE_PATH="$WORK_DIR/tree.txt"
    else
        echo "sbom: cargo tree failed; wasm classification falls back to the metadata graph" >&2
        sed -n '1,3p' "$WORK_DIR/tree.err" >&2 || true
    fi
fi

if [ "$DETERMINISTIC" = "1" ] && [ "$MODE" != "cargo-metadata" ]; then
    echo "sbom: --deterministic requires cargo metadata (--locked --offline)" >&2
    exit 1
fi

python3 - "$REPO_ROOT" "$WORKER_DIR" "$MODE" "$METADATA_PATH" "$TREE_PATH" "$OUTPUT" "$DETERMINISTIC" <<'PY'
import hashlib
import json
import os
import platform
import subprocess
import sys
import tomllib
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(sys.argv[1]).resolve()
WORKER = Path(sys.argv[2]).resolve()
MODE = sys.argv[3]
METADATA_PATH = Path(sys.argv[4]) if sys.argv[4] else None
TREE_PATH = Path(sys.argv[5]) if sys.argv[5] else None
OUTPUT = sys.argv[6]
DETERMINISTIC = sys.argv[7] == "1"


def die(message):
    sys.stderr.write("sbom: " + message + "\n")
    raise SystemExit(1)


def iso_time(epoch):
    return datetime.fromtimestamp(epoch, tz=timezone.utc).isoformat().replace("+00:00", "Z")


def sha256_file(path):
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run(command, cwd=None, timeout=20, extra_env=None):
    env = os.environ.copy()
    env.update({
        "CI": "1",
        "NO_UPDATE_NOTIFIER": "1",
        "DO_NOT_TRACK": "1",
        "WRANGLER_SEND_METRICS": "false",
    })
    if extra_env:
        env.update(extra_env)
    try:
        result = subprocess.run(
            command,
            cwd=str(cwd) if cwd else None,
            env=env,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if result.returncode != 0:
        return None
    value = result.stdout.strip()
    return value or None


def read_json(path):
    with path.open("r", encoding="utf-8") as handle:
        return json.load(handle)


def read_toml(path):
    with path.open("rb") as handle:
        return tomllib.load(handle)


def source_kind(source):
    if not source:
        return "path"
    if source.startswith("registry+"):
        return "registry"
    if source.startswith("git+"):
        return "git"
    return "unknown"


def license_families(expression):
    if not expression:
        return ["Unknown"]
    families = []
    checks = [
        ("MIT-0", "MIT-0"),
        ("MIT", "MIT"),
        ("Apache-2.0", "Apache-2.0"),
        ("BSD-3-Clause", "BSD-3-Clause"),
        ("BSD-2-Clause", "BSD-2-Clause"),
        ("LGPL-3.0", "LGPL-3.0"),
        ("LGPL-2.1", "LGPL-2.1"),
        ("Unicode-3.0", "Unicode-3.0"),
        ("Unlicense", "Unlicense"),
        ("CC0-1.0", "CC0-1.0"),
        ("Zlib", "Zlib"),
        ("ISC", "ISC"),
        ("BSL-1.0", "BSL-1.0"),
        ("IJG", "IJG"),
        ("NCSA", "NCSA"),
        ("bzip2-1.0.6", "bzip2-1.0.6"),
        ("CDLA-Permissive-2.0", "CDLA-Permissive-2.0"),
        ("MPL-2.0", "MPL-2.0"),
        ("0BSD", "0BSD"),
    ]
    for token, label in checks:
        if label == "MIT" and "MIT-0" in expression:
            continue
        if token in expression and label not in families:
            families.append(label)
    return families or ["Other"]


# Policy: what the deployment accepts without review. Keep this list in sync
# with docs/sbom-report.md; it is the machine-checked allow-list.
ALLOWED_LICENSES = [
    "MIT",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSD-4-Clause",
    "ISC",
    "Unicode-3.0",
    "Zlib",
    "MPL-2.0",
]
# Permissive or weak-copyleft identifiers outside the allow-list. They are not
# forbidden, but each one is listed for a human decision.
REVIEW_LICENSES = [
    "0BSD",
    "MIT-0",
    "Unlicense",
    "CC0-1.0",
    "BSL-1.0",
    "IJG",
    "NCSA",
    "CDLA-Permissive-2.0",
    "bzip2-1.0.6",
    "LGPL-2.1-only",
    "LGPL-2.1-or-later",
    "LGPL-3.0-only",
    "LGPL-3.0-or-later",
]
FORBIDDEN_PREFIXES = ("GPL-", "AGPL-", "SSPL-")
FORBIDDEN_EXACT = {"GPL", "AGPL", "SSPL"}
ALLOWED_SET = set(ALLOWED_LICENSES)
REVIEW_SET = set(REVIEW_LICENSES)


def license_identifiers(expression):
    """Split an SPDX expression into license identifiers.

    Accepts the deprecated slash form ("MIT/Apache-2.0") as a disjunction and
    drops the exception operand of `WITH`, which is not a license.
    """
    if not expression:
        return []
    text = expression.replace("(", " ").replace(")", " ").replace("/", " OR ")
    identifiers = []
    consume_exception = False
    for token in text.split():
        marker = token.upper()
        if marker == "WITH":
            consume_exception = True
            continue
        if marker in ("AND", "OR"):
            continue
        if consume_exception:
            consume_exception = False
            continue
        identifiers.append(token)
    return identifiers


def license_category(expression):
    """Return (category, identifiers) for one SPDX expression."""
    if not expression:
        return "missing", []
    identifiers = license_identifiers(expression)
    if not identifiers:
        return "unknown", []
    if any(
        identifier in FORBIDDEN_EXACT or identifier.startswith(FORBIDDEN_PREFIXES)
        for identifier in identifiers
    ):
        return "forbidden", identifiers
    if any(
        identifier not in ALLOWED_SET and identifier not in REVIEW_SET
        for identifier in identifiers
    ):
        return "unknown", identifiers
    if any(identifier in REVIEW_SET for identifier in identifiers):
        return "review", identifiers
    return "allowed", identifiers


def sorted_counts(counter):
    return dict(sorted(counter.items(), key=lambda item: (-item[1], item[0])))


def parse_cargo_tree(text):
    """Return (wasm_keys, all_keys), excluding proc-macro subtrees.

    A proc-macro and everything below it runs on the host while compiling;
    none of it is linked into the wasm module.
    """
    stack = []
    wasm = set()
    every = set()
    for raw in text.splitlines():
        line = raw.rstrip()
        if not line or not line[0].isdigit():
            continue
        index = 0
        while index < len(line) and line[index].isdigit():
            index += 1
        depth = int(line[:index])
        body = line[index:].strip()
        while stack and stack[-1][0] >= depth:
            stack.pop()
        parent_host = stack[-1][1] if stack else False
        is_proc_macro = "(proc-macro)" in body
        under_proc_macro = parent_host or is_proc_macro
        name, separator, rest = body.partition(" v")
        if separator:
            version = rest.split()[0]
            key = (name.replace("_", "-"), version)
            every.add(key)
            if not under_proc_macro:
                wasm.add(key)
        stack.append((depth, under_proc_macro))
    return wasm, every


def metadata_wasm_keys(metadata, worker_id):
    """Fallback classification: normal edges applicable to wasm32."""
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}

    def wasm_target(target):
        if not target:
            return True
        compact = target.replace(" ", "")
        if 'not(target_arch="wasm32")' in compact:
            return False
        return "wasm32" in target

    seen = set()
    pending = [worker_id]
    while pending:
        package_id = pending.pop()
        if package_id in seen:
            continue
        seen.add(package_id)
        for dependency in nodes.get(package_id, {}).get("deps", []):
            if any(
                kind["kind"] in (None, "normal") and wasm_target(kind["target"])
                for kind in dependency["dep_kinds"]
            ):
                pending.append(dependency["pkg"])
    return seen


def newest_inputs():
    files = [
        REPO / "Cargo.toml",
        REPO / "Cargo.lock",
        REPO / ".cargo/config.toml",
        REPO / "crates/fullboard/runtime_catalog.jsonl",
        REPO / "packages/auth/src/Proofs/Phrase.php",
        WORKER / "Cargo.toml",
        WORKER / "build.rs",
        WORKER / "entry.mjs",
        WORKER / "wrangler.toml",
        WORKER / "package.json",
        WORKER / "package-lock.json",
    ]
    directories = [
        WORKER / "src",
        WORKER / "migrations",
        WORKER / "build",
        REPO / "crates/utopia",
        REPO / "crates/support",
        REPO / "src/Appwrite",
        REPO / "app/config",
        REPO / "app/init",
        REPO / "app/controllers",
    ]
    entries = []
    for path in files:
        if path.is_file():
            entries.append((path.stat().st_mtime, path))
    for directory in directories:
        if not directory.is_dir():
            continue
        for dirpath, dirnames, filenames in os.walk(directory):
            dirnames[:] = sorted(name for name in dirnames if name not in {".git", "target", "node_modules"})
            for name in sorted(filenames):
                path = Path(dirpath) / name
                if directory == WORKER / "build" and path.suffix != ".rs":
                    continue
                if not path.is_file():
                    continue
                entries.append((path.stat().st_mtime, path))
    entries.sort(key=lambda entry: (entry[0], str(entry[1])), reverse=True)
    unique = []
    seen = set()
    for epoch, path in entries:
        if path in seen:
            continue
        seen.add(path)
        unique.append({
            "path": relative(path),
            "mtime": iso_time(epoch),
            "epoch": int(epoch),
        })
    return unique


def relative(path):
    try:
        return str(path.relative_to(REPO))
    except ValueError:
        return path.name


def git_value(arguments):
    value = run(["git", "-C", str(REPO)] + arguments, timeout=10)
    return value if value is not None else ""


# --- Inputs ---------------------------------------------------------------

lock = read_toml(REPO / "Cargo.lock")
lock_packages = lock.get("package", [])
if not lock_packages:
    die("Cargo.lock contains no packages")

lock_checksums = {}
for package in lock_packages:
    key = (package["name"], package["version"])
    lock_checksums[key] = package.get("checksum")

root_manifest = read_toml(REPO / "Cargo.toml")
worker_manifest = read_toml(WORKER / "Cargo.toml")
wrangler_manifest = read_toml(WORKER / "wrangler.toml")
package_manifest = read_json(WORKER / "package.json")
npm_lock = read_json(WORKER / "package-lock.json")
if not npm_lock.get("packages"):
    die("package-lock.json contains no packages")

workspace = root_manifest.get("workspace", {}).get("package", {})
worker_dependencies = worker_manifest.get("dependencies", {})
worker_crate = worker_dependencies.get("worker", {})
if isinstance(worker_crate, dict):
    worker_crate_pin = worker_crate.get("version")
else:
    worker_crate_pin = None

build_command = wrangler_manifest.get("build", {}).get("command")
rustup_pin = None
if build_command:
    for token in build_command.split():
        if token.startswith("RUSTUP_TOOLCHAIN="):
            rustup_pin = token.split("=", 1)[1]

wrangler_pin = package_manifest.get("devDependencies", {}).get("wrangler")

# --- Cargo components -----------------------------------------------------

metadata = None
worker_id = None
nodes = {}
metadata_packages = []
direct_ids = set()
reachable_ids = set()
wasm_keys = set()
classification = "cargo-tree-normal-without-proc-macro"
worker_version = None
migration_version = None
product_ids = {}
product_versions = {}


def reachable_from(start):
    seen = set()
    pending = [start]
    while pending:
        package_id = pending.pop()
        if package_id in seen:
            continue
        seen.add(package_id)
        for dependency in nodes.get(package_id, {}).get("deps", []):
            pending.append(dependency["pkg"])
    return seen


if MODE == "cargo-metadata":
    if METADATA_PATH is None or not METADATA_PATH.is_file():
        die("cargo metadata output is missing")
    metadata = read_json(METADATA_PATH)
    metadata_packages = metadata.get("packages", [])
    worker_package = next((pkg for pkg in metadata_packages if pkg["name"] == "fullboard-worker"), None)
    if worker_package is None:
        die("fullboard-worker is missing from cargo metadata")
    worker_version = worker_package["version"]
    worker_id = worker_package["id"]
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    worker_node = nodes[worker_id]
    direct_ids = {dependency["pkg"] for dependency in worker_node.get("deps", [])}
    reachable_ids = reachable_from(worker_id)
    for product, crate in (("worker", "fullboard-worker"), ("migration", "fullboard-migration")):
        package = next((pkg for pkg in metadata_packages if pkg["name"] == crate), None)
        if package is None:
            continue
        product_ids[product] = reachable_from(package["id"])
        product_versions[product] = package["version"]
    migration_version = product_versions.get("migration")
    if TREE_PATH is not None and TREE_PATH.is_file():
        wasm_keys, _ = parse_cargo_tree(TREE_PATH.read_text(encoding="utf-8"))
        if not wasm_keys:
            wasm_keys = set()
            classification = "metadata-normal-wasm32"
    if not wasm_keys:
        wasm_keys = metadata_wasm_keys(metadata, worker_id)
        classification = "metadata-normal-wasm32"

cargo_components = []
if metadata is not None:
    by_id = {pkg["id"]: pkg for pkg in metadata_packages}
    wasm_ids = set()
    if classification == "metadata-normal-wasm32":
        wasm_ids = set(wasm_keys)
    else:
        for package in metadata_packages:
            key = (package["name"].replace("_", "-"), package["version"])
            if key in wasm_keys:
                wasm_ids.add(package["id"])
    for package in metadata_packages:
        package_id = package["id"]
        key = (package["name"], package["version"])
        if package_id == worker_id:
            relationship = "root"
        elif package_id in direct_ids:
            relationship = "direct"
        elif package_id in reachable_ids:
            relationship = "transitive"
        else:
            relationship = "workspace"
        license_value = package.get("license") or None
        license_file = package.get("license_file")
        license_file_name = Path(license_file).name if license_file else None
        if license_value:
            license_status = "declared"
        elif license_file_name:
            license_status = "file"
        else:
            license_status = "missing"
        component_source = source_kind(package.get("source"))
        component = {
            "id": "cargo:" + package["name"] + "@" + package["version"],
            "ecosystem": "cargo",
            "name": package["name"],
            "version": package["version"],
            "license": license_value,
            "licenseStatus": license_status,
            "relationship": relationship,
            "direct": relationship == "direct",
            "products": sorted(
                product for product, ids in product_ids.items() if package_id in ids
            ),
            "class": "wasm" if package_id in wasm_ids else "host",
            "native": bool(package.get("links")),
            "links": package.get("links") or None,
            "source": component_source,
            "checksum": lock_checksums.get(key),
        }
        if license_file_name:
            component["licenseFile"] = license_file_name
        if component_source == "path":
            component["manifestPath"] = relative(Path(package["manifest_path"]))
        cargo_components.append(component)
else:
    # Degraded mode: Cargo.lock has no dependency edges or license metadata.
    direct_names = set()

    def collect_dependencies(table, accumulator):
        for name, spec in table.items():
            if isinstance(spec, dict):
                accumulator.add((spec.get("package") or name).replace("_", "-"))
            else:
                accumulator.add(name.replace("_", "-"))

    for section in ("dependencies", "build-dependencies", "dev-dependencies"):
        collect_dependencies(worker_manifest.get(section, {}), direct_names)
    for target in worker_manifest.get("target", {}).values():
        for section in ("dependencies", "build-dependencies", "dev-dependencies"):
            collect_dependencies(target.get(section, {}), direct_names)
    for package in lock_packages:
        normalized = package["name"].replace("_", "-")
        if package["name"] == "fullboard-worker":
            relationship = "root"
            worker_version = package["version"]
        elif normalized in direct_names:
            relationship = "direct"
        else:
            relationship = "unknown"
        cargo_components.append({
            "id": "cargo:" + package["name"] + "@" + package["version"],
            "ecosystem": "cargo",
            "name": package["name"],
            "version": package["version"],
            "license": None,
            "licenseStatus": "unknown",
            "relationship": relationship,
            "direct": relationship == "direct",
            "products": [],
            "class": "unknown",
            "native": None,
            "links": None,
            "source": source_kind(package.get("source")),
            "checksum": package.get("checksum"),
        })

# --- npm components -------------------------------------------------------

npm_root = npm_lock["packages"].get("", {})
npm_direct_names = set()
for section in ("dependencies", "devDependencies", "optionalDependencies"):
    npm_direct_names.update(npm_root.get(section, {}))

npm_components = []
for key, package in npm_lock["packages"].items():
    if not key or package.get("link"):
        continue
    name = key.rsplit("node_modules/", 1)[-1]
    version = package.get("version")
    if not version:
        continue
    platform_fields = {}
    for field in ("os", "cpu", "libc"):
        if package.get(field):
            platform_fields[field] = package[field]
    native = bool(platform_fields) or bool(package.get("hasInstallScript"))
    direct = key == "node_modules/" + name and name in npm_direct_names
    component = {
        "id": "npm:" + name + "@" + version,
        "ecosystem": "npm",
        "name": name,
        "version": version,
        "license": package.get("license") or None,
        "licenseStatus": "declared" if package.get("license") else "missing",
        "relationship": "direct" if direct else "transitive",
        "direct": direct,
        "products": ["worker"],
        "class": "host",
        "native": native,
        "source": "registry",
        "checksum": package.get("integrity"),
    }
    if platform_fields:
        component["platform"] = platform_fields
    npm_components.append(component)

components = sorted(
    cargo_components + npm_components,
    key=lambda component: (
        component["ecosystem"],
        component["name"].lower(),
        component["version"],
        component["id"],
        component["source"],
    ),
)

# --- Artifacts and staleness ---------------------------------------------

artifact_paths = [
    WORKER / "build/index.js",
    WORKER / "build/index_bg.wasm",
]
artifacts = []
build_times = []
for path in artifact_paths:
    entry = {"path": relative(path)}
    if path.is_file():
        stat = path.stat()
        build_times.append(stat.st_mtime)
        entry.update({
            "sha256": sha256_file(path),
            "size": stat.st_size,
            "mtime": iso_time(stat.st_mtime),
            "missing": False,
        })
    else:
        entry.update({
            "sha256": None,
            "size": None,
            "mtime": None,
            "missing": True,
        })
    artifacts.append(entry)

inputs = newest_inputs()
head_epoch = None
head_iso = None
head_epoch_raw = git_value(["log", "-1", "--format=%ct"])
if head_epoch_raw:
    head_epoch = int(head_epoch_raw)
head_iso_raw = git_value(["log", "-1", "--format=%cI"])
if head_iso_raw:
    head_iso = head_iso_raw
commit = git_value(["rev-parse", "HEAD"]) or None
short_commit = git_value(["rev-parse", "--short", "HEAD"]) or None
branch = git_value(["branch", "--show-current"]) or None
status_lines = git_value(["status", "--porcelain"])
dirty_entries = len(status_lines.splitlines()) if status_lines else 0

bundle_epoch = int(max(build_times)) if build_times else None
reasons = []
missing_artifacts = [artifact["path"] for artifact in artifacts if artifact["missing"]]
if bundle_epoch is None:
    reasons.append("bundle artifacts are missing")
else:
    if missing_artifacts:
        reasons.append("bundle artifact missing: " + ", ".join(missing_artifacts))
    if head_epoch is not None and bundle_epoch < head_epoch:
        reasons.append(
            "bundle predates HEAD commit " + (short_commit or "?") + " (" + (head_iso or "?") + ")"
        )
    if inputs and bundle_epoch < inputs[0]["epoch"]:
        reasons.append(
            "bundle predates build input " + inputs[0]["path"] + " (" + inputs[0]["mtime"] + ")"
        )

bundle = {
    "builtAt": iso_time(bundle_epoch) if bundle_epoch is not None else None,
    "builtAtEpoch": bundle_epoch,
    "headCommitTime": head_iso,
    "stale": bool(reasons),
    "reasons": reasons,
    "newestInputs": inputs[:5],
}

# --- Migrations -----------------------------------------------------------

migration_dir = WORKER / "migrations"
migration_files = []
if migration_dir.is_dir():
    for path in sorted(migration_dir.iterdir()):
        if not path.is_file() or path.suffix != ".sql":
            continue
        prefix = path.name.split("_", 1)[0]
        if len(prefix) == 4 and prefix.isdigit():
            migration_files.append((int(prefix), path))
migration_files.sort()
migration_numbers = [number for number, _ in migration_files]
migration_gaps = []
if migration_numbers:
    present = set(migration_numbers)
    migration_gaps = [number for number in range(1, max(migration_numbers) + 1) if number not in present]
migration_digest = hashlib.sha256()
for _, path in migration_files:
    migration_digest.update(path.name.encode("utf-8"))
    migration_digest.update(b"\t")
    migration_digest.update(sha256_file(path).encode("ascii"))
    migration_digest.update(b"\n")

migrations = {
    "path": relative(migration_dir),
    "count": len(migration_files),
    "first": ("%04d" % migration_numbers[0]) if migration_numbers else None,
    "latest": ("%04d" % migration_numbers[-1]) if migration_numbers else None,
    "numericMax": max(migration_numbers) if migration_numbers else None,
    "gaps": ["%04d" % number for number in migration_gaps],
    "digest": migration_digest.hexdigest() if migration_files else None,
}

# --- Summary --------------------------------------------------------------

cargo_total = len(cargo_components)
cargo_relations = Counter(component["relationship"] for component in cargo_components)
cargo_classes = Counter(component["class"] for component in cargo_components)
cargo_licenses = Counter(
    component["license"] for component in cargo_components if component["license"]
)
cargo_wasm_licenses = Counter(
    component["license"]
    for component in cargo_components
    if component["license"] and component["class"] == "wasm"
)
cargo_families = Counter()
for component in cargo_components:
    if component["license"]:
        for family in license_families(component["license"]):
            cargo_families[family] += 1
cargo_gaps = [
    {
        "ecosystem": "cargo",
        "name": component["name"],
        "version": component["version"],
        "reason": "manifest declares neither license nor license_file",
    }
    for component in cargo_components
    if component["licenseStatus"] == "missing"
]

npm_total = len(npm_components)
npm_relations = Counter(component["relationship"] for component in npm_components)
npm_classes = Counter(component["class"] for component in npm_components)
npm_licenses = Counter(
    component["license"] for component in npm_components if component["license"]
)
npm_families = Counter()
for component in npm_components:
    if component["license"]:
        for family in license_families(component["license"]):
            npm_families[family] += 1
npm_gaps = [
    {
        "ecosystem": "npm",
        "name": component["name"],
        "version": component["version"],
        "reason": "package-lock entry has no license",
    }
    for component in npm_components
    if component["licenseStatus"] == "missing"
]

# --- License policy and duplicate versions --------------------------------

policy_categories = Counter()
policy_flagged = []
versions_by_name = {}
for component in components:
    category, identifiers = license_category(component["license"])
    policy_categories[category] += 1
    versions_by_name.setdefault(
        (component["ecosystem"], component["name"]), set()
    ).add(component["version"])
    if category == "allowed":
        continue
    policy_flagged.append({
        "id": component["id"],
        "ecosystem": component["ecosystem"],
        "name": component["name"],
        "version": component["version"],
        "license": component["license"],
        "licenseStatus": component["licenseStatus"],
        "category": category,
        "identifiers": identifiers,
        "products": component["products"],
        "class": component["class"],
        "source": component["source"],
    })

duplicate_versions = [
    {
        "ecosystem": ecosystem,
        "name": name,
        "versions": sorted(versions),
        "count": len(versions),
    }
    for (ecosystem, name), versions in versions_by_name.items()
    if len(versions) > 1
]
duplicate_versions.sort(key=lambda entry: (entry["ecosystem"], entry["name"].lower()))

license_policy = {
    "allowList": ALLOWED_LICENSES,
    "reviewList": REVIEW_LICENSES,
    "forbiddenPrefixes": list(FORBIDDEN_PREFIXES),
    "categories": sorted_counts(policy_categories),
    "flagged": policy_flagged,
    "duplicateVersions": duplicate_versions,
}

product_summary = {}
for product in ("worker", "migration"):
    cargo_count = len(product_ids.get(product, []))
    npm_count = npm_total if product == "worker" else 0
    product_summary[product] = {
        "crate": "fullboard-" + product,
        "version": product_versions.get(product),
        "cargoComponents": cargo_count,
        "npmComponents": npm_count,
        "components": cargo_count + npm_count,
    }

summary = {
    "components": cargo_total + npm_total,
    "products": product_summary,
    "cargo": {
        "total": cargo_total,
        "root": cargo_relations.get("root", 0),
        "direct": cargo_relations.get("direct", 0),
        "transitive": cargo_relations.get("transitive", 0),
        "workspace": cargo_relations.get("workspace", 0),
        "unknownRelationship": cargo_relations.get("unknown", 0),
        "wasm": cargo_classes.get("wasm", 0),
        "host": cargo_classes.get("host", 0),
        "unknownClass": cargo_classes.get("unknown", 0),
        "native": sum(1 for component in cargo_components if component["native"] is True),
        "licenseGaps": len(cargo_gaps),
        "licenses": sorted_counts(cargo_licenses),
        "wasmLicenses": sorted_counts(cargo_wasm_licenses),
        "licenseFamilies": sorted_counts(cargo_families),
    },
    "npm": {
        "total": npm_total,
        "direct": npm_relations.get("direct", 0),
        "transitive": npm_relations.get("transitive", 0),
        "host": npm_classes.get("host", 0),
        "wasm": npm_classes.get("wasm", 0),
        "native": sum(1 for component in npm_components if component["native"] is True),
        "licenseGaps": len(npm_gaps),
        "licenses": sorted_counts(npm_licenses),
        "licenseFamilies": sorted_counts(npm_families),
    },
    "licenseGaps": cargo_gaps + npm_gaps,
    "licensePolicy": {
        category: policy_categories.get(category, 0)
        for category in ("allowed", "review", "forbidden", "unknown", "missing")
    },
    "duplicateVersions": len(duplicate_versions),
}

# --- Toolchain ------------------------------------------------------------

wrangler_binary = WORKER / "node_modules/.bin/wrangler"
detected = {
    "rustc": run(["rustc", "--version"]),
    "cargo": run(["cargo", "--version"]),
    "rustupActive": run(["rustup", "show", "active-toolchain"]),
    "workerBuild": run(["worker-build", "--version"]),
    "wasmBindgen": run(["wasm-bindgen", "--version"]),
    "wrangler": run([str(wrangler_binary), "--version"]) if wrangler_binary.is_file() else None,
    "node": run(["node", "--version"]),
    "npm": run(["npm", "--version"]),
    "python": platform.python_version(),
}

toolchain = {
    "pins": {
        "rustupToolchain": rustup_pin,
        "rustVersion": workspace.get("rust-version"),
        "workerCrate": worker_crate_pin,
        "wrangler": wrangler_pin,
        "compatibilityDate": wrangler_manifest.get("compatibility_date"),
        "compatibilityFlags": wrangler_manifest.get("compatibility_flags", []),
        "workspaceLicense": workspace.get("license"),
    },
    "detected": detected,
    "buildCommand": build_command,
    "profile": "worker",
    "target": "wasm32-unknown-unknown",
}

# --- Vendored and pinned build assets -------------------------------------

wasm_bindgen_package = next(
    (package for package in metadata_packages if package["name"] == "wasm-bindgen"), None
)
wasm_bindgen_version = wasm_bindgen_package["version"] if wasm_bindgen_package else None
wrangler_package = npm_lock["packages"].get("node_modules/wrangler", {})

vendored_assets = [
    {
        "name": "wasm-bindgen",
        "kind": "cargo-crate",
        "declared": None,
        "locked": wasm_bindgen_version,
        "source": source_kind(wasm_bindgen_package.get("source")) if wasm_bindgen_package else None,
        "checksum": lock_checksums.get(("wasm-bindgen", wasm_bindgen_version)),
        "note": "JS/wasm glue crate linked into the wasm module; version follows the worker dependency graph. No independent pin.",
    },
    {
        "name": "worker-build",
        "kind": "build-tool",
        "declared": None,
        "locked": None,
        "source": "cargo-install",
        "checksum": None,
        "note": "Invoked by the Wrangler build command and not pinned in-tree; the `worker` crate is pinned to " + str(worker_crate_pin) + ".",
    },
    {
        "name": "wrangler",
        "kind": "npm-package",
        "declared": wrangler_pin,
        "locked": wrangler_package.get("version"),
        "source": "registry",
        "checksum": wrangler_package.get("integrity"),
        "resolved": wrangler_package.get("resolved"),
        "note": "Declared in crates/fullboard/worker/package.json devDependencies and locked in package-lock.json.",
    },
]

metadata_notes = [
    "Components cover Cargo.lock (all workspace members) and the Worker npm lockfile.",
    "The `products` field on each component lists the roots that reach it: fullboard-worker (deployed wasm) and fullboard-migration (CLI tool).",
    "npm packages are build tooling and are never shipped in the wasm bundle.",
    "A cargo package is wasm when cargo tree reaches it from fullboard-worker through normal edges for wasm32, excluding proc-macro subtrees.",
    "Licenses are the SPDX expressions declared in cargo metadata or package-lock.json; license files are not copied.",
    "License policy categories are computed from the SPDX identifiers: allowed (allow-list), review (permissive or weak copyleft outside the allow-list), forbidden (GPL/AGPL/SSPL), unknown, missing.",
]
if not DETERMINISTIC:
    metadata_notes.append(
        "Staleness compares artifact mtime with HEAD commit time and the newest build input mtime."
    )
else:
    metadata_notes.append(
        "Deterministic document: git state, mtimes, artifact hashes and detected tool versions are omitted."
    )

# --- Document -------------------------------------------------------------

bom = {
    "bomFormat": "Fullboard-Worker-SBOM",
    "specVersion": "1.1",
    "metadata": {
        "generator": {
            "name": "crates/fullboard/migration/sbom.sh",
            "version": "2",
        },
        "commit": commit,
        "shortCommit": short_commit,
        "commitTime": head_iso,
        "branch": branch,
        "dirty": dirty_entries > 0,
        "dirtyEntries": dirty_entries,
        "mode": MODE,
        "degraded": MODE != "cargo-metadata",
        "wasmClassification": classification,
        "network": "disabled (cargo --locked --offline)",
        "notes": metadata_notes,
    },
    "worker": {
        "crate": {
            "name": "fullboard-worker",
            "version": worker_version,
            "manifest": "crates/fullboard/worker/Cargo.toml",
        },
        "cloudflare": {
            "name": wrangler_manifest.get("name"),
            "entry": wrangler_manifest.get("main"),
            "compatibilityDate": wrangler_manifest.get("compatibility_date"),
            "compatibilityFlags": wrangler_manifest.get("compatibility_flags", []),
        },
        "package": {
            "name": package_manifest.get("name"),
            "private": package_manifest.get("private", False),
            "devDependencies": package_manifest.get("devDependencies", {}),
        },
    },
    "migration": {
        "crate": {
            "name": "fullboard-migration",
            "version": migration_version,
            "manifest": "crates/fullboard/migration/Cargo.toml",
        },
    },
    "vendoredAssets": vendored_assets,
    "lockfiles": [
        {
            "path": "Cargo.lock",
            "sha256": sha256_file(REPO / "Cargo.lock"),
            "size": (REPO / "Cargo.lock").stat().st_size,
            "packages": len(lock_packages),
        },
        {
            "path": "crates/fullboard/worker/package-lock.json",
            "sha256": sha256_file(WORKER / "package-lock.json"),
            "size": (WORKER / "package-lock.json").stat().st_size,
            "packages": npm_total,
        },
    ],
    "artifacts": artifacts,
    "bundle": bundle,
    "migrations": migrations,
    "toolchain": toolchain,
    "licensePolicy": license_policy,
    "summary": summary,
    "components": components,
}

if DETERMINISTIC:
    bom["metadata"]["deterministic"] = True
    for key in ("commit", "shortCommit", "commitTime", "branch", "dirty", "dirtyEntries"):
        bom["metadata"].pop(key, None)
    bom.pop("artifacts", None)
    bom.pop("bundle", None)
    toolchain.pop("detected", None)
else:
    for asset in vendored_assets:
        if asset["name"] == "worker-build":
            asset["detected"] = detected["workerBuild"]

rendered = json.dumps(bom, indent=2, sort_keys=True, ensure_ascii=False) + "\n"
if OUTPUT:
    output_path = Path(OUTPUT)
    try:
        output_path.write_text(rendered, encoding="utf-8")
    except OSError as error:
        die("cannot write " + str(output_path) + ": " + str(error))
else:
    sys.stdout.write(rendered)
PY