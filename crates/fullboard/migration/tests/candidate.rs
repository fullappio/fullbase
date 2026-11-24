//! Proof for the dirty candidate freeze: `freeze-candidate --allow-dirty` and
//! `verify-candidate`.
//!
//! `dirty_freeze_records_status_and_detects_tampering` builds a throwaway Git
//! repository with one modified tracked file, one untracked file and the
//! prepared candidate directory inside the repository. It proves that the
//! default freeze still refuses an uncommitted tree, that `--allow-dirty`
//! records the status digest and the untracked paths, that the round trip
//! verifies (including a re-freeze over its own manifest), and that tampering
//! with an artifact, an untracked path or a tracked status fails.
//!
//! `clean_freeze_keeps_the_committed_gate` freezes a candidate outside the
//! repository and proves the committed gate is unchanged: the clean manifest
//! verifies on a clean tree and is rejected as soon as the tree is dirty.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

const BINARY: &str = env!("CARGO_BIN_EXE_fullboard-migration");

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

    fn freeze(&self, directory: &Path, args: &[&str]) -> Output {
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

#[test]
fn dirty_freeze_records_status_and_detects_tampering() {
    let scratch = Scratch::new("dirty");
    let repo = scratch.repo();
    committed(&scratch, &repo);
    scratch.file("repo/legacy.txt", "base\n");
    let added = scratch.git(&repo, &["add", "legacy.txt"]);
    assert!(added.status.success(), "git add: {}", stderr(&added));
    let commit = scratch.git(&repo, &["commit", "--quiet", "-m", "legacy"]);
    assert!(commit.status.success(), "git commit: {}", stderr(&commit));
    // A staged rename exercises the second NUL-separated token of `-z` status.
    let renamed = scratch.git(&repo, &["mv", "legacy.txt", "renamed.txt"]);
    assert!(renamed.status.success(), "git mv: {}", stderr(&renamed));
    scratch.file("repo/tracked.txt", "modified\n");
    scratch.file("repo/untracked.txt", "agent output\n");
    scratch.file("repo/candidate/release.bundle", "bundle v1\n");
    scratch.file("repo/candidate/nested/contract.json", "{\"ok\":true}\n");

    let refused = scratch.freeze(&repo, &["freeze-candidate", "candidate"]);
    assert!(!refused.status.success(), "the default freeze must refuse a dirty tree");
    assert!(stderr(&refused).contains("must be committed"), "{}", stderr(&refused));

    let frozen = scratch.freeze(&repo, &["freeze-candidate", "--allow-dirty", "candidate"]);
    assert!(frozen.status.success(), "{}", stderr(&frozen));
    let manifest = stdout(&frozen);
    assert!(manifest.contains("\"working_tree\""));
    assert!(manifest.contains("\"status_sha256\":\""));
    assert!(
        manifest.contains("\"untracked\":[\"untracked.txt\"]"),
        "the untracked paths are recorded without the candidate artifacts: {manifest}"
    );
    assert!(!manifest.contains("candidate/"), "the candidate tree is not part of the status record: {manifest}");
    scratch.file("repo/frozen.json", &manifest);

    let verified = scratch.freeze(&repo, &["verify-candidate", "candidate", "frozen.json"]);
    assert!(verified.status.success(), "{}", stderr(&verified));
    assert!(stdout(&verified).is_empty());

    // The manifest lives inside the dirty repository, so a second freeze sees
    // it as an untracked path. Verification must ignore its own manifest.
    let refrozen = scratch.freeze(&repo, &["freeze-candidate", "--allow-dirty", "candidate"]);
    assert!(refrozen.status.success(), "{}", stderr(&refrozen));
    let manifest = stdout(&refrozen);
    assert!(manifest.contains("\"frozen.json\""), "the existing manifest is part of the dirty tree: {manifest}");
    scratch.file("repo/frozen.json", &manifest);
    let verified = scratch.freeze(&repo, &["verify-candidate", "candidate", "frozen.json"]);
    assert!(verified.status.success(), "{}", stderr(&verified));

    scratch.file("repo/candidate/release.bundle", "bundle v2\n");
    let tampered = scratch.freeze(&repo, &["verify-candidate", "candidate", "frozen.json"]);
    assert!(!tampered.status.success(), "a changed artifact must fail verification");
    assert!(
        stderr(&tampered).contains("frozen artifact is missing or changed: release.bundle"),
        "{}",
        stderr(&tampered)
    );
    scratch.file("repo/candidate/release.bundle", "bundle v1\n");

    scratch.file("repo/new-agent-file.txt", "x\n");
    let borrowed = scratch.freeze(&repo, &["verify-candidate", "candidate", "frozen.json"]);
    assert!(!borrowed.status.success(), "a new untracked path must fail verification");
    assert!(
        stderr(&borrowed).contains("untracked path is absent from the frozen manifest: new-agent-file.txt"),
        "{}",
        stderr(&borrowed)
    );
    fs::remove_file(scratch.path().join("repo/new-agent-file.txt")).unwrap();

    let staged = scratch.git(&repo, &["add", "tracked.txt"]);
    assert!(staged.status.success(), "git add: {}", stderr(&staged));
    let moved = scratch.freeze(&repo, &["verify-candidate", "candidate", "frozen.json"]);
    assert!(!moved.status.success(), "a changed tracked status must fail verification");
    assert!(stderr(&moved).contains("working tree status differs from the frozen candidate"), "{}", stderr(&moved));
    let reset = scratch.git(&repo, &["reset", "--quiet", "tracked.txt"]);
    assert!(reset.status.success(), "git reset: {}", stderr(&reset));
    let restored = scratch.freeze(&repo, &["verify-candidate", "candidate", "frozen.json"]);
    assert!(restored.status.success(), "restoring the status restores verification: {}", stderr(&restored));
}

#[test]
fn clean_freeze_keeps_the_committed_gate() {
    let scratch = Scratch::new("clean");
    let repo = scratch.repo();
    committed(&scratch, &repo);
    let artifacts = scratch.path().join("artifacts");
    scratch.file("artifacts/release.bundle", "bundle v1\n");
    let artifacts = artifacts.to_str().unwrap();
    let manifest = scratch.path().join("frozen.json");

    let frozen = scratch.freeze(&repo, &["freeze-candidate", artifacts]);
    assert!(frozen.status.success(), "{}", stderr(&frozen));
    let text = stdout(&frozen);
    assert!(!text.contains("working_tree"), "a clean freeze carries no working-tree record: {text}");
    fs::write(&manifest, &text).unwrap();

    let verified = scratch.freeze(&repo, &["verify-candidate", artifacts, manifest.to_str().unwrap()]);
    assert!(verified.status.success(), "{}", stderr(&verified));

    scratch.file("repo/tracked.txt", "modified\n");
    let dirty = scratch.freeze(&repo, &["verify-candidate", artifacts, manifest.to_str().unwrap()]);
    assert!(!dirty.status.success(), "a clean manifest must reject a dirty tree");
    assert!(stderr(&dirty).contains("must be committed"), "{}", stderr(&dirty));
}
