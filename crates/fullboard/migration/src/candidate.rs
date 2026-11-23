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

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    reference: String,
    candidate: String,
    artifacts: BTreeMap<String, Artifact>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Artifact {
    sha256: String,
    bytes: u64,
}

pub fn freeze(args: &[String], mut output: impl Write) -> Result<()> {
    let [root] = args else {
        return Err("usage: fullboard-migration freeze-candidate <candidate-directory>".into());
    };
    let manifest = current(Path::new(root))?;
    write_record(&mut output, &manifest)?;
    output.flush()?;
    Ok(())
}

pub fn verify(args: &[String]) -> Result<()> {
    let [root, manifest] = args else {
        return Err("usage: fullboard-migration verify-candidate <candidate-directory> <frozen-manifest>".into());
    };
    let expected: Manifest = serde_json::from_reader(BufReader::new(File::open(manifest)?))?;
    let current = current(Path::new(root))?;
    if current.reference != expected.reference || current.candidate != expected.candidate {
        return Err("the checked-out revision differs from the frozen candidate".into());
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

fn current(path: &Path) -> Result<Manifest> {
    let candidate = clean_revision()?;
    let root = fs::canonicalize(path)?;
    let git_root = PathBuf::from(git(&["rev-parse", "--show-toplevel"])?.trim());
    if root == git_root || git_root.starts_with(&root) || root.starts_with(git_root.join(".git")) {
        return Err("provide a directory containing only the prepared release artifacts".into());
    }
    let mut artifacts = BTreeMap::new();
    visit(&root, &root, &mut artifacts)?;
    if artifacts.is_empty() {
        return Err("the candidate contains no release artifacts".into());
    }
    if clean_revision()? != candidate {
        return Err("the source revision changed during the read".into());
    }
    Ok(Manifest { reference: REFERENCE.to_string(), candidate, artifacts })
}

fn visit(root: &Path, directory: &Path, artifacts: &mut BTreeMap<String, Artifact>) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            visit(root, &path, artifacts)?;
            continue;
        }
        let relative = path.strip_prefix(root)?.to_str().ok_or("artifact paths must be UTF-8")?;
        if !kind.is_file() {
            return Err(format!("artifact is not a regular file: {relative}").into());
        }
        let mut reader = BufReader::new(File::open(&path)?);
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
        artifacts.insert(relative.to_owned(), Artifact { sha256: format!("{:x}", hasher.finalize()), bytes });
    }
    Ok(())
}

fn clean_revision() -> Result<String> {
    if !git(&["status", "--porcelain=v1", "--untracked-files=normal"])?.is_empty() {
        return Err("the source tree must be committed before freezing a release candidate".into());
    }
    Ok(git(&["rev-parse", "--verify", "HEAD"])?.trim().to_owned())
}

fn git(args: &[&str]) -> Result<String> {
    let result = Command::new("git").args(args).output()?;
    if !result.status.success() {
        return Err(format!("Git metadata could not be read: {}", String::from_utf8_lossy(&result.stderr)).into());
    }
    Ok(String::from_utf8(result.stdout)?)
}
