use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{BufReader, Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{REFERENCE, Result, write_record};

/// Manifest shape. A verifier refuses any other version instead of guessing
/// which fields it can ignore.
const VERSION: u32 = 1;

/// Release artifacts every candidate must carry. The bundle outputs are what a
/// deployment uploads, `entry.mjs`, `wrangler.toml` and the migrations are what
/// `wrangler deploy` reads around them, and the remaining build inputs plus the
/// lock file pin how the bundle was produced.
const REQUIRED: &[&str] = &[
    "Cargo.lock",
    "entry.mjs",
    "project_store.mjs",
    "runtime_catalog.jsonl",
    "store_migrations.mjs",
    "wrangler.toml",
    "build/graphql.rs",
    "build/index.js",
    "build/index_bg.wasm",
    "build/package.json",
    "build/worker/shim.mjs",
];

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    reference: String,
    candidate: String,
    /// Present only for a candidate frozen with `--allow-dirty`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    working_tree: Option<WorkingTree>,
    artifacts: BTreeMap<String, Artifact>,
}

/// Provenance of an uncommitted working tree, so that a dirty freeze still
/// identifies the exact tracked changes and untracked paths it was taken from.
#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct WorkingTree {
    /// SHA-256 of the tracked entries of `git status --porcelain=v1 -z`
    /// (`XY<space>path` per entry, sorted by path). Untracked paths are compared
    /// as a list, so a manifest written inside the repository does not
    /// invalidate itself.
    status_sha256: String,
    /// SHA-256 of `git diff --binary HEAD`, so that editing an already modified
    /// tracked file fails verification even though its status code is unchanged.
    diff_sha256: String,
    /// Sorted untracked paths (`??`), minus the candidate directory and, when
    /// verifying, the manifest itself (wherever it is written, it cannot be
    /// part of the tree it describes).
    untracked: Vec<String>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Artifact {
    sha256: String,
    bytes: u64,
}

#[derive(Clone, Copy)]
enum Mode {
    Clean,
    Dirty,
}

pub fn freeze(args: &[String], mut output: impl Write) -> Result<()> {
    let (mode, root) = match args {
        [root] => (Mode::Clean, root),
        [flag, root] if flag == "--allow-dirty" => (Mode::Dirty, root),
        _ => {
            return Err("usage: fullboard-migration freeze-candidate [--allow-dirty] <candidate-directory>".into());
        }
    };
    let (manifest, _) = snapshot(Path::new(root), mode, None)?;
    write_record(&mut output, &manifest)?;
    output.flush()?;
    Ok(())
}

pub fn verify(args: &[String]) -> Result<()> {
    let [root, manifest] = args else {
        return Err("usage: fullboard-migration verify-candidate <candidate-directory> <frozen-manifest>".into());
    };
    let expected: Manifest = serde_json::from_reader(BufReader::new(File::open(manifest)?))?;
    if expected.version != VERSION {
        return Err(format!("unsupported frozen manifest version: {}", expected.version).into());
    }
    validate(&expected)?;
    let mode = if expected.working_tree.is_some() { Mode::Dirty } else { Mode::Clean };
    let (current, scope) = snapshot(Path::new(root), mode, Some(Path::new(manifest)))?;
    if current.reference != expected.reference || current.candidate != expected.candidate {
        return Err("the checked-out revision differs from the frozen candidate".into());
    }
    match (expected.working_tree.as_ref(), current.working_tree.as_ref()) {
        (None, None) => {}
        (Some(frozen), Some(actual)) => compare_working_tree(frozen, actual, scope.manifest.as_deref())?,
        _ => return Err("the frozen manifest does not describe this working tree mode".into()),
    }
    for (name, digest) in &expected.artifacts {
        if current.artifacts.get(name) != Some(digest) {
            return Err(format!("frozen artifact is missing or changed: {name}").into());
        }
    }
    if let Some(extra) = current.artifacts.keys().find(|name| !expected.artifacts.contains_key(*name)) {
        return Err(format!("artifact is absent from the frozen manifest: {extra}").into());
    }
    Ok(())
}

/// Audits a frozen manifest on its own, without the candidate directory.
///
/// `verify-candidate` needs the built artifacts to re-hash them; this check
/// reads only the manifest and answers the questions a release reviewer can ask
/// before the bundle is on disk: is it a manifest this tool could have written,
/// is the inventory complete, is every digest well formed, do the migration
/// artifacts keep their numbering, and does the dirty-tree provenance describe a
/// consistent tree? It is what makes a frozen manifest reviewable as a file.
pub fn check(args: &[String], mut output: impl Write) -> Result<()> {
    let [manifest] = args else {
        return Err("usage: fullboard-migration check-candidate <frozen-manifest>".into());
    };
    let expected: Manifest = serde_json::from_reader(BufReader::new(File::open(manifest)?))?;
    if expected.version != VERSION {
        return Err(format!("unsupported frozen manifest version: {}", expected.version).into());
    }
    if expected.reference != REFERENCE {
        return Err(format!(
            "the frozen manifest records reference {}, but this tool verifies {REFERENCE}",
            expected.reference
        )
        .into());
    }
    if !revision(&expected.candidate) {
        return Err(format!("the frozen manifest records an invalid revision: {}", expected.candidate).into());
    }
    validate(&expected)?;
    check_working_tree(expected.working_tree.as_ref())?;
    check_artifacts(&expected.artifacts)?;
    let bytes: u64 = expected.artifacts.values().map(|artifact| artifact.bytes).sum();
    writeln!(
        output,
        "candidate manifest: {} artifacts, {bytes} bytes, revision {}",
        expected.artifacts.len(),
        expected.candidate
    )?;
    writeln!(
        output,
        "working tree: {}",
        if expected.working_tree.is_some() { "dirty, tracked with status and diff digests" } else { "clean" }
    )?;
    output.flush()?;
    Ok(())
}

fn revision(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn check_working_tree(tree: Option<&WorkingTree>) -> Result<()> {
    let Some(tree) = tree else {
        return Ok(());
    };
    for (name, value) in [("status_sha256", &tree.status_sha256), ("diff_sha256", &tree.diff_sha256)] {
        if !digest(value) {
            return Err(format!("the frozen working tree records an invalid {name}").into());
        }
    }
    let mut sorted = tree.untracked.clone();
    sorted.sort();
    if sorted != tree.untracked {
        return Err("the frozen untracked paths are not sorted".into());
    }
    if tree.untracked.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err("the frozen untracked paths contain a duplicate".into());
    }
    for path in &tree.untracked {
        relative_path(path)?;
    }
    Ok(())
}

fn check_artifacts(artifacts: &BTreeMap<String, Artifact>) -> Result<()> {
    for (name, artifact) in artifacts {
        if !digest(&artifact.sha256) {
            return Err(format!("artifact {name} records an invalid sha256").into());
        }
    }
    coverage(artifacts)?;
    for name in artifacts.keys() {
        if ["target/", "node_modules/", ".wrangler/", ".git/", "src/"].iter().any(|prefix| name.starts_with(prefix)) {
            return Err(format!("artifact {name} is not part of the release inventory").into());
        }
    }
    let mut numbers = BTreeMap::new();
    for name in artifacts.keys().filter(|name| name.starts_with("migrations/")) {
        let file = name.strip_prefix("migrations/").unwrap_or(name);
        let Some(number) = crate::rules::migration_number(file) else {
            return Err(format!("invalid migration artifact name: {name}").into());
        };
        if let Some(first) = numbers.insert(number, name) {
            return Err(format!("migration artifacts {first} and {name} share number {number:04}").into());
        }
    }
    Ok(())
}

fn relative_path(name: &str) -> Result<()> {
    if name.is_empty() || name.starts_with('/') || name.contains('\\') || name.contains('\0') || name.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return Err(format!("invalid relative path in the frozen manifest: {name}").into());
    }
    Ok(())
}

/// Rejects a manifest that a freeze could not have produced, before any of it
/// is trusted: artifact names must stay inside the candidate directory and the
/// inventory must still cover the release artifacts.
fn validate(manifest: &Manifest) -> Result<()> {
    for name in manifest.artifacts.keys() {
        validate_name(name)?;
    }
    coverage(&manifest.artifacts)
}

fn validate_name(name: &str) -> Result<()> {
    let invalid = name.is_empty()
        || name.starts_with('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.split('/').any(|part| matches!(part, "" | "." | ".."))
        || is_temporary(name);
    if invalid {
        return Err(format!("invalid artifact path in the frozen manifest: {name}").into());
    }
    Ok(())
}

fn coverage(artifacts: &BTreeMap<String, Artifact>) -> Result<()> {
    let missing: Vec<&str> = REQUIRED.iter().copied().filter(|name| !artifacts.contains_key(*name)).collect();
    if !missing.is_empty() {
        return Err(format!("the candidate is missing required release artifacts: {}", missing.join(", ")).into());
    }
    if !artifacts.keys().any(|name| name.strip_prefix("migrations/").is_some_and(|name| name.ends_with(".sql"))) {
        return Err("the candidate is missing the D1 migrations".into());
    }
    Ok(())
}

fn snapshot(path: &Path, mode: Mode, manifest: Option<&Path>) -> Result<(Manifest, Scope)> {
    let root = fs::canonicalize(path)?;
    let git_root = repo_root()?;
    if root == git_root || git_root.starts_with(&root) || root.starts_with(git_root.join(".git")) {
        return Err("provide a directory containing only the prepared release artifacts".into());
    }
    let scope = Scope::new(&git_root, &root, manifest);
    let candidate = match mode {
        Mode::Clean => clean_revision()?,
        Mode::Dirty => head()?,
    };
    let working_tree = match mode {
        Mode::Clean => None,
        Mode::Dirty => Some(status_snapshot(&git_root, &scope)?),
    };
    let mut artifacts = BTreeMap::new();
    visit(&root, &root, &mut artifacts)?;
    if artifacts.is_empty() {
        return Err("the candidate contains no release artifacts".into());
    }
    coverage(&artifacts)?;
    let unchanged = match mode {
        Mode::Clean => clean_revision()? == candidate,
        Mode::Dirty => head()? == candidate && Some(status_snapshot(&git_root, &scope)?) == working_tree,
    };
    if !unchanged {
        return Err(match mode {
            Mode::Clean => "the source revision changed during the read".into(),
            Mode::Dirty => "the working tree changed during the read".into(),
        });
    }
    Ok((Manifest { version: VERSION, reference: REFERENCE.to_string(), candidate, working_tree, artifacts }, scope))
}

fn compare_working_tree(frozen: &WorkingTree, actual: &WorkingTree, manifest: Option<&str>) -> Result<()> {
    let expected: Vec<&str> =
        frozen.untracked.iter().map(String::as_str).filter(|path| Some(*path) != manifest).collect();
    let current: Vec<&str> = actual.untracked.iter().map(String::as_str).collect();
    if let Some(path) = expected.iter().find(|path| !current.contains(path)) {
        return Err(format!("frozen untracked path is missing from the working tree: {path}").into());
    }
    if let Some(path) = current.iter().find(|path| !expected.contains(path)) {
        return Err(format!("untracked path is absent from the frozen manifest: {path}").into());
    }
    if frozen.status_sha256 != actual.status_sha256 {
        return Err("the working tree status differs from the frozen candidate".into());
    }
    if frozen.diff_sha256 != actual.diff_sha256 {
        return Err("tracked changes differ from the frozen candidate".into());
    }
    Ok(())
}

fn visit(root: &Path, directory: &Path, artifacts: &mut BTreeMap<String, Artifact>) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let relative = path.strip_prefix(root)?.to_str().ok_or("artifact paths must be UTF-8")?;
        // `worker-build` leaves a `build/.tmp` scratch directory behind; it is
        // not a release artifact and its contents change on every build.
        if is_temporary(relative) {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            visit(root, &path, artifacts)?;
            continue;
        }
        if !kind.is_file() {
            return Err(format!("artifact is not a regular file: {relative}").into());
        }
        validate_name(relative)?;
        artifacts.insert(relative.to_owned(), hash_file(&path, relative)?);
    }
    Ok(())
}

fn is_temporary(name: &str) -> bool {
    name.split('/').any(|part| part.ends_with(".tmp"))
}

fn hash_file(path: &Path, relative: &str) -> Result<Artifact> {
    let mut reader = BufReader::new(File::open(path)?);
    let before = reader.get_ref().metadata()?;
    let mut bytes = 0u64;
    let mut hasher = Sha256::new();
    let mut buffer = [0; 32_768];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
        bytes += count as u64;
    }
    let after = reader.get_ref().metadata()?;
    if bytes != before.len() || before.len() != after.len() || before.modified()? != after.modified()? {
        return Err(format!("artifact changed during the read: {relative}").into());
    }
    Ok(Artifact { sha256: format!("{:x}", hasher.finalize()), bytes })
}

fn clean_revision() -> Result<String> {
    if !git(&["status", "--porcelain=v1", "--untracked-files=normal"])?.is_empty() {
        return Err("the source tree must be committed before freezing a release candidate".into());
    }
    head()
}

fn head() -> Result<String> {
    Ok(git(&["rev-parse", "--verify", "HEAD"])?.trim().to_owned())
}

fn repo_root() -> Result<PathBuf> {
    let root = PathBuf::from(git(&["rev-parse", "--show-toplevel"])?.trim());
    Ok(fs::canonicalize(root)?)
}

/// Repository-relative paths that must not be part of the working-tree record:
/// the candidate directory (its artifacts are hashed instead) and the manifest
/// itself, which is written after the freeze and therefore cannot be in it.
struct Scope {
    directory: Option<String>,
    manifest: Option<String>,
}

impl Scope {
    fn new(git_root: &Path, root: &Path, manifest: Option<&Path>) -> Self {
        Self {
            directory: relative(git_root, root),
            manifest: manifest.and_then(|path| fs::canonicalize(path).ok()).and_then(|path| relative(git_root, &path)),
        }
    }

    fn excludes(&self, path: &str) -> bool {
        if let Some(directory) = &self.directory
            && (path == directory || path.strip_prefix(directory).is_some_and(|rest| rest.starts_with('/')))
        {
            return true;
        }
        self.manifest.as_deref() == Some(path)
    }
}

fn relative(git_root: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(git_root).ok().and_then(Path::to_str).map(str::to_owned)
}

fn status_snapshot(git_root: &Path, scope: &Scope) -> Result<WorkingTree> {
    let root = git_root.to_str().ok_or("the repository path must be UTF-8")?;
    let raw = git(&["-C", root, "status", "--porcelain=v1", "-z", "--untracked-files=all"])?;
    let mut status = Vec::new();
    let mut untracked = Vec::new();
    let mut entries = raw.split('\0');
    while let Some(entry) = entries.next() {
        if entry.is_empty() {
            continue;
        }
        let code = entry.get(..2).ok_or("Git status output could not be parsed")?;
        let path = entry.get(3..).ok_or("Git status output could not be parsed")?;
        if entry.as_bytes().get(2) != Some(&b' ') || !code.is_ascii() || path.is_empty() {
            return Err("Git status output could not be parsed".into());
        }
        let renamed = matches!(code.as_bytes()[0], b'R' | b'C') || matches!(code.as_bytes()[1], b'R' | b'C');
        if renamed && entries.next().is_none() {
            return Err("Git status output could not be parsed".into());
        }
        if scope.excludes(path) {
            continue;
        }
        if code == "??" {
            untracked.push(path.to_owned());
        } else {
            status.push((code.to_owned(), path.to_owned()));
        }
    }
    status.sort_by(|left, right| left.1.cmp(&right.1));
    untracked.sort();
    untracked.dedup();
    let mut hasher = Sha256::new();
    for (code, path) in &status {
        hasher.update(code.as_bytes());
        hasher.update(b" ");
        hasher.update(path.as_bytes());
        hasher.update(b"\n");
    }
    Ok(WorkingTree { status_sha256: format!("{:x}", hasher.finalize()), diff_sha256: tracked_diff(root)?, untracked })
}

/// Hashes every tracked change relative to HEAD, including its content. The
/// status digest only carries paths and codes, so this is what notices an edit
/// to an already modified file. Rename detection and the diff algorithm are
/// pinned so a different local configuration cannot change the hash.
fn tracked_diff(root: &str) -> Result<String> {
    let diff = git(&[
        "-C",
        root,
        "-c",
        "diff.algorithm=myers",
        "-c",
        "diff.renames=false",
        "diff",
        "--binary",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "HEAD",
        "--",
    ])?;
    Ok(format!("{:x}", Sha256::digest(diff.as_bytes())))
}

fn git(args: &[&str]) -> Result<String> {
    let result = Command::new("git").args(args).output()?;
    if !result.status.success() {
        return Err(format!("Git metadata could not be read: {}", String::from_utf8_lossy(&result.stderr)).into());
    }
    Ok(String::from_utf8(result.stdout)?)
}
