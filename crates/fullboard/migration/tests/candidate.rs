//! Proof for the candidate freeze: `freeze-candidate <directory>` (committed
//! gate), `freeze-candidate --allow-dirty` and `verify-candidate`.
//!
//! Each test builds a throwaway repository and candidate directory in a temp
//! root. The suite proves that a candidate must carry the deploy inputs
//! (`Cargo.lock`, `entry.mjs`, `runtime_catalog.jsonl`, `wrangler.toml`,
//! `migrations/`, `build/graphql.rs`, `build/index.js`, `build/index_bg.wasm`,
//! `build/package.json`, `build/worker/shim.mjs`), that `build/.tmp` scratch is
//! excluded, and that a frozen manifest rejects a tampered, missing or extra
//! artifact, an unknown manifest version, an artifact path escaping the
//! candidate directory, a changed commit, a changed tracked status, a changed
//! tracked diff, and an added or removed untracked path.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

const BINARY: &str = env!("CARGO_BIN_EXE_fullboard-migration");

/// Every file a freeze must find, in the layout `wrangler deploy` reads: the
/// Worker inputs around `build/`, next to the root lock file and the runtime
/// catalog the Worker embeds.
const ARTIFACTS: &[&str] = &[
    "Cargo.lock",
    "entry.mjs",
    "project_store.mjs",
    "runtime_catalog.jsonl",
    "store_migrations.mjs",
    "wrangler.toml",
    "migrations/0001_platform.sql",
    "migrations/0002_sessions.sql",
    "build/graphql.rs",
    "build/index.js",
    "build/index_bg.wasm",
    "build/package.json",
    "build/worker/shim.mjs",
];

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "fullboard-candidate-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self { root: fs::canonicalize(root).unwrap() }
    }

    fn path(&self) -> &Path {
        &self.root
    }

    fn repo(&self) -> PathBuf {
        let repo = self.root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let output = self.git(&repo, &["init", "--quiet"]);
        assert!(output.status.success(), "git init: {}", stderr(&output));
        repo
    }

    fn file(&self, relative: &str, contents: &str) -> PathBuf {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    fn git(&self, directory: &Path, args: &[&str]) -> Output {
        isolated("git", directory).args(args).output().unwrap()
    }

    fn run(&self, directory: &Path, args: &[&str]) -> Output {
        isolated(BINARY, directory).args(args).output().unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn isolated(program: &str, directory: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(directory)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Candidate Proof")
        .env("GIT_AUTHOR_EMAIL", "candidate@example.invalid")
        .env("GIT_COMMITTER_NAME", "Candidate Proof")
        .env("GIT_COMMITTER_EMAIL", "candidate@example.invalid")
        .env("GIT_AUTHOR_DATE", "2001-02-03T04:05:06+00:00")
        .env("GIT_COMMITTER_DATE", "2001-02-03T04:05:06+00:00");
    command
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

/// A repository with exactly one committed file, `tracked.txt`.
fn committed(scratch: &Scratch, repo: &Path) {
    scratch.file("repo/tracked.txt", "base\n");
    let added = scratch.git(repo, &["add", "tracked.txt"]);
    assert!(added.status.success(), "git add: {}", stderr(&added));
    let commit = scratch.git(repo, &["commit", "--quiet", "-m", "base"]);
    assert!(commit.status.success(), "git commit: {}", stderr(&commit));
}

/// Writes the complete candidate tree under `directory` (relative to the
/// scratch root), including `build/.tmp` scratch that a freeze must ignore.
fn candidate(scratch: &Scratch, directory: &str) -> PathBuf {
    for artifact in ARTIFACTS {
        scratch.file(&format!("{directory}/{artifact}"), &format!("{artifact} v1\n"));
    }
    scratch.file(&format!("{directory}/build/.tmp/junk.tmp"), "build scratch\n");
    scratch.file(&format!("{directory}/build/partial.tmp"), "in-flight bundle\n");
    scratch.path().join(directory)
}

/// A repository with one modified tracked file, one untracked file, its
/// candidate directory and a written `frozen.json` manifest.
fn dirty_fixture(name: &str) -> (Scratch, PathBuf, String) {
    let scratch = Scratch::new(name);
    let repo = scratch.repo();
    committed(&scratch, &repo);
    candidate(&scratch, "repo/candidate");
    scratch.file("repo/tracked.txt", "modified\n");
    scratch.file("repo/untracked.txt", "agent output\n");
    let frozen = scratch.run(&repo, &["freeze-candidate", "--allow-dirty", "candidate"]);
    assert!(frozen.status.success(), "{}", stderr(&frozen));
    let manifest = stdout(&frozen);
    scratch.file("repo/frozen.json", &manifest);
    (scratch, repo, manifest)
}

fn verify(scratch: &Scratch, repo: &Path) -> Output {
    scratch.run(repo, &["verify-candidate", "candidate", "frozen.json"])
}

fn assert_verified(scratch: &Scratch, repo: &Path) {
    let output = verify(scratch, repo);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).is_empty());
}

fn assert_rejected(scratch: &Scratch, repo: &Path, expected: &str) {
    let output = verify(scratch, repo);
    assert!(!output.status.success(), "verification must fail with: {expected}");
    assert!(stderr(&output).contains(expected), "expected {expected:?} in: {}", stderr(&output));
}

fn write_manifest(repo: &Path, value: &serde_json::Value) {
    fs::write(repo.join("frozen.json"), serde_json::to_string(value).unwrap()).unwrap();
}

#[test]
fn candidate_dirty_freeze_records_the_working_tree() {
    let (scratch, repo, manifest) = dirty_fixture("record");
    assert!(manifest.contains("\"version\":1"), "{manifest}");
    assert!(manifest.contains("\"working_tree\""), "{manifest}");
    assert!(manifest.contains("\"status_sha256\":\""), "{manifest}");
    assert!(manifest.contains("\"diff_sha256\":\""), "{manifest}");
    assert!(
        manifest.contains("\"untracked\":[\"untracked.txt\"]"),
        "the untracked paths are recorded without the candidate artifacts: {manifest}"
    );
    assert!(!manifest.contains("candidate/"), "the candidate tree is not part of the status record: {manifest}");
    assert!(!manifest.contains(".tmp"), "build scratch is not a release artifact: {manifest}");
    for artifact in ARTIFACTS {
        assert!(manifest.contains(&format!("\"{artifact}\"")), "{artifact} is inventoried: {manifest}");
    }

    assert_verified(&scratch, &repo);

    // The manifest lives inside the dirty repository, so a second freeze sees
    // it as an untracked path. Verification must ignore its own manifest.
    let refrozen = scratch.run(&repo, &["freeze-candidate", "--allow-dirty", "candidate"]);
    assert!(refrozen.status.success(), "{}", stderr(&refrozen));
    let refrozen = stdout(&refrozen);
    assert!(refrozen.contains("\"frozen.json\""), "the existing manifest is part of the dirty tree: {refrozen}");
    scratch.file("repo/frozen.json", &refrozen);
    assert_verified(&scratch, &repo);

    let refused = scratch.run(&repo, &["freeze-candidate", "candidate"]);
    assert!(!refused.status.success(), "the default freeze must refuse a dirty tree");
    assert!(stderr(&refused).contains("must be committed"), "{}", stderr(&refused));
}

#[test]
fn candidate_dirty_verify_rejects_artifact_drift() {
    let (scratch, repo, _) = dirty_fixture("artifact");

    scratch.file("repo/candidate/build/index.js", "tampered\n");
    assert_rejected(&scratch, &repo, "frozen artifact is missing or changed: build/index.js");

    scratch.file("repo/candidate/build/index.js", "");
    assert_rejected(&scratch, &repo, "frozen artifact is missing or changed: build/index.js");

    candidate(&scratch, "repo/candidate");
    fs::remove_file(scratch.path().join("repo/candidate/build/worker/shim.mjs")).unwrap();
    assert_rejected(&scratch, &repo, "the candidate is missing required release artifacts: build/worker/shim.mjs");

    candidate(&scratch, "repo/candidate");
    fs::remove_file(scratch.path().join("repo/candidate/migrations/0002_sessions.sql")).unwrap();
    assert_rejected(&scratch, &repo, "frozen artifact is missing or changed: migrations/0002_sessions.sql");

    candidate(&scratch, "repo/candidate");
    scratch.file("repo/candidate/build/late.js", "late\n");
    assert_rejected(&scratch, &repo, "artifact is absent from the frozen manifest: build/late.js");
    fs::remove_file(scratch.path().join("repo/candidate/build/late.js")).unwrap();
    assert_verified(&scratch, &repo);

    // `worker-build` leaves this directory behind on every build; it is not
    // part of the release inventory.
    scratch.file("repo/candidate/build/.tmp/later.tmp", "later\n");
    assert_verified(&scratch, &repo);
}

#[test]
fn candidate_dirty_verify_rejects_working_tree_drift() {
    let (scratch, repo, _) = dirty_fixture("tree");

    // Content drift with an unchanged status code: `git status` still reports
    // ` M tracked.txt`, only the tracked diff changes.
    scratch.file("repo/tracked.txt", "modified again\n");
    assert_rejected(&scratch, &repo, "tracked changes differ from the frozen candidate");
    scratch.file("repo/tracked.txt", "modified\n");
    assert_verified(&scratch, &repo);

    scratch.file("repo/new-agent-file.txt", "x\n");
    assert_rejected(&scratch, &repo, "untracked path is absent from the frozen manifest: new-agent-file.txt");
    fs::remove_file(scratch.path().join("repo/new-agent-file.txt")).unwrap();
    assert_verified(&scratch, &repo);

    fs::remove_file(scratch.path().join("repo/untracked.txt")).unwrap();
    assert_rejected(&scratch, &repo, "frozen untracked path is missing from the working tree: untracked.txt");
    scratch.file("repo/untracked.txt", "agent output\n");
    assert_verified(&scratch, &repo);

    let staged = scratch.git(&repo, &["add", "tracked.txt"]);
    assert!(staged.status.success(), "git add: {}", stderr(&staged));
    assert_rejected(&scratch, &repo, "the working tree status differs from the frozen candidate");
    let reset = scratch.git(&repo, &["reset", "--quiet", "tracked.txt"]);
    assert!(reset.status.success(), "git reset: {}", stderr(&reset));
    assert_verified(&scratch, &repo);
}

#[test]
fn candidate_dirty_verify_rejects_commit_drift() {
    let (scratch, repo, _) = dirty_fixture("commit");
    assert_verified(&scratch, &repo);

    let commit = scratch.git(&repo, &["commit", "--allow-empty", "--quiet", "-m", "drift"]);
    assert!(commit.status.success(), "git commit: {}", stderr(&commit));
    assert_rejected(&scratch, &repo, "the checked-out revision differs from the frozen candidate");
}

#[test]
fn candidate_verify_rejects_an_unknown_manifest_version() {
    let (scratch, repo, manifest) = dirty_fixture("version");
    let original: serde_json::Value = serde_json::from_str(&manifest).unwrap();

    let mut changed = original.clone();
    changed["version"] = 2.into();
    write_manifest(&repo, &changed);
    assert_rejected(&scratch, &repo, "unsupported frozen manifest version: 2");

    let mut missing = original;
    missing.as_object_mut().unwrap().remove("version");
    write_manifest(&repo, &missing);
    let output = verify(&scratch, &repo);
    assert!(!output.status.success(), "a manifest without a version must fail");
    assert!(stderr(&output).contains("version"), "{}", stderr(&output));
}

#[test]
fn candidate_verify_rejects_an_incomplete_manifest() {
    let (scratch, repo, manifest) = dirty_fixture("coverage");
    let original: serde_json::Value = serde_json::from_str(&manifest).unwrap();

    let mut changed = original.clone();
    changed["artifacts"].as_object_mut().unwrap().remove("runtime_catalog.jsonl");
    write_manifest(&repo, &changed);
    assert_rejected(&scratch, &repo, "the candidate is missing required release artifacts: runtime_catalog.jsonl");

    let mut changed = original;
    changed["artifacts"].as_object_mut().unwrap().retain(|name, _| !name.starts_with("migrations/"));
    write_manifest(&repo, &changed);
    assert_rejected(&scratch, &repo, "the candidate is missing the D1 migrations");
}

#[test]
fn candidate_verify_rejects_artifact_path_traversal() {
    let (scratch, repo, manifest) = dirty_fixture("traversal");
    let original: serde_json::Value = serde_json::from_str(&manifest).unwrap();

    for name in ["../escape.js", "/etc/passwd", "build/../../escape.js", "build\\..\\escape.js", "."] {
        let mut changed = original.clone();
        let artifacts = changed["artifacts"].as_object_mut().unwrap();
        let digest = artifacts.remove("build/index.js").unwrap();
        artifacts.insert(name.to_owned(), digest);
        write_manifest(&repo, &changed);
        let output = verify(&scratch, &repo);
        assert!(!output.status.success(), "{name:?} must be rejected");
        assert!(
            stderr(&output).contains("invalid artifact path in the frozen manifest"),
            "{name:?}: {}",
            stderr(&output)
        );
    }
}

#[test]
fn candidate_freeze_requires_the_release_artifacts() {
    let scratch = Scratch::new("required");
    let repo = scratch.repo();
    committed(&scratch, &repo);
    candidate(&scratch, "repo/candidate");
    scratch.file("repo/tracked.txt", "modified\n");

    fs::remove_file(scratch.path().join("repo/candidate/entry.mjs")).unwrap();
    let refused = scratch.run(&repo, &["freeze-candidate", "--allow-dirty", "candidate"]);
    assert!(!refused.status.success(), "a candidate without the Worker entry must be refused");
    assert!(
        stderr(&refused).contains("the candidate is missing required release artifacts: entry.mjs"),
        "{}",
        stderr(&refused)
    );

    candidate(&scratch, "repo/candidate");
    fs::remove_dir_all(scratch.path().join("repo/candidate/migrations")).unwrap();
    let refused = scratch.run(&repo, &["freeze-candidate", "--allow-dirty", "candidate"]);
    assert!(!refused.status.success(), "a candidate without the D1 migrations must be refused");
    assert!(stderr(&refused).contains("the candidate is missing the D1 migrations"), "{}", stderr(&refused));
}

#[test]
fn candidate_clean_freeze_round_trip() {
    let scratch = Scratch::new("clean");
    let repo = scratch.repo();
    committed(&scratch, &repo);
    let artifacts = candidate(&scratch, "artifacts");
    let artifacts = artifacts.to_str().unwrap().to_owned();
    let manifest = scratch.path().join("frozen.json");

    let frozen = scratch.run(&repo, &["freeze-candidate", &artifacts]);
    assert!(frozen.status.success(), "{}", stderr(&frozen));
    let text = stdout(&frozen);
    assert!(text.contains("\"version\":1"), "{text}");
    assert!(!text.contains("working_tree"), "a clean freeze carries no working-tree record: {text}");
    assert!(!text.contains(".tmp"), "build scratch is not a release artifact: {text}");
    fs::write(&manifest, &text).unwrap();
    let manifest = manifest.to_str().unwrap().to_owned();

    let verified = scratch.run(&repo, &["verify-candidate", &artifacts, &manifest]);
    assert!(verified.status.success(), "{}", stderr(&verified));

    scratch.file("artifacts/build/late.js", "late\n");
    let output = scratch.run(&repo, &["verify-candidate", &artifacts, &manifest]);
    assert!(!output.status.success(), "a new release input must fail verification");
    assert!(
        stderr(&output).contains("artifact is absent from the frozen manifest: build/late.js"),
        "{}",
        stderr(&output)
    );
    fs::remove_file(scratch.path().join("artifacts/build/late.js")).unwrap();

    scratch.file("artifacts/build/.tmp/later.tmp", "later\n");
    let verified = scratch.run(&repo, &["verify-candidate", &artifacts, &manifest]);
    assert!(verified.status.success(), "build scratch stays excluded: {}", stderr(&verified));

    let commit = scratch.git(&repo, &["commit", "--allow-empty", "--quiet", "-m", "drift"]);
    assert!(commit.status.success(), "git commit: {}", stderr(&commit));
    let output = scratch.run(&repo, &["verify-candidate", &artifacts, &manifest]);
    assert!(!output.status.success(), "a new commit must fail verification");
    assert!(
        stderr(&output).contains("the checked-out revision differs from the frozen candidate"),
        "{}",
        stderr(&output)
    );

    scratch.file("repo/tracked.txt", "modified\n");
    let output = scratch.run(&repo, &["verify-candidate", &artifacts, &manifest]);
    assert!(!output.status.success(), "a clean manifest must reject a dirty tree");
    assert!(stderr(&output).contains("must be committed"), "{}", stderr(&output));
}
