use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, Read},
};

use sha2::{Digest, Sha256};

use crate::site_paths;

pub(super) const MAX_SOURCE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_EXPANDED_BYTES: u64 = 40 * 1024 * 1024;
const MAX_FILES: usize = 512;

pub(super) struct File {
    pub bytes: Vec<u8>,
    pub modified_at: u64,
    pub digest: String,
}

pub(super) struct Source {
    files: BTreeMap<String, File>,
    directories: BTreeSet<String>,
}

impl Source {
    pub fn decode(source: &[u8]) -> Result<Self, String> {
        if source.len() as u64 > MAX_SOURCE_BYTES {
            return Err("Deployment source exceeds the native build size limit.".into());
        }
        let decoder = flate2::read::MultiGzDecoder::new(Cursor::new(source));
        let mut archive = tar::Archive::new(decoder.take(MAX_EXPANDED_BYTES + 1));
        let mut result = Self { files: BTreeMap::new(), directories: BTreeSet::new() };
        let mut total = 0;
        let mut count = 0;
        for entry in archive.entries().map_err(invalid)? {
            let mut entry = entry.map_err(invalid)?;
            count += 1;
            if count > MAX_FILES {
                return Err("Deployment archive contains too many entries for a native build.".into());
            }
            let path = entry.path_bytes();
            let path = std::str::from_utf8(&path).map_err(invalid)?;
            if matches!(path, "." | "./") && entry.header().entry_type().is_dir() {
                continue;
            }
            let path = normalize(path)?;
            let entry_type = entry.header().entry_type();
            if entry_type.is_dir() {
                result.add_directory(&path)?;
                continue;
            }
            if !entry_type.is_file() {
                return Err("Deployment archive contains a file type unsupported by native builds.".into());
            }
            let allowed = MAX_EXPANDED_BYTES - total;
            if entry.size() > allowed {
                return Err("Expanded deployment archive exceeds the native build size limit.".into());
            }
            let mut bytes = Vec::new();
            (&mut entry).take(allowed + 1).read_to_end(&mut bytes).map_err(invalid)?;
            if bytes.len() as u64 != entry.size() {
                return Err("Deployment archive does not contain the announced file size.".into());
            }
            total += bytes.len() as u64;
            let modified_at = entry.header().mtime().map_err(invalid)?.min(253_402_300_799);
            let digest = format!("{:x}", Sha256::digest(&bytes));
            result.add_file(path, File { bytes, modified_at, digest })?;
        }
        // Consume the remaining gzip data, including its checksum. The input
        // contains only one bounded tar archive from the upload.
        let mut tail = archive.into_inner();
        std::io::copy(&mut tail, &mut std::io::sink()).map_err(invalid)?;
        if tail.limit() == 0 {
            return Err("Expanded deployment archive exceeds the native build size limit.".into());
        }
        if result.files.is_empty() {
            return Err("Deployment archive contains no files.".into());
        }
        Ok(result)
    }

    pub fn into_output(self, directory: &str) -> Result<(BTreeMap<String, File>, BTreeSet<String>), String> {
        let directory = if matches!(directory, "" | "." | "./") { String::new() } else { normalize(directory)? };
        let prefix = if directory.is_empty() { String::new() } else { format!("{directory}/") };
        let files = self
            .files
            .into_iter()
            .filter_map(|(path, file)| select(&path, &prefix).map(|path| (path, file)))
            .collect::<BTreeMap<_, _>>();
        let directories = self.directories.into_iter().filter_map(|path| select(&path, &prefix)).collect();
        if files.is_empty() {
            return Err("Deployment output directory contains no publishable files.".into());
        }
        Ok((files, directories))
    }

    fn add_directory(&mut self, path: &str) -> Result<(), String> {
        if self.files.contains_key(path) {
            return Err("Deployment archive contains conflicting file and directory paths.".into());
        }
        for (offset, _) in path.match_indices('/') {
            if self.files.contains_key(&path[..offset]) {
                return Err("Deployment archive contains conflicting file and directory paths.".into());
            }
            self.directories.insert(path[..offset].to_owned());
        }
        self.directories.insert(path.to_owned());
        if self.directories.len() + self.files.len() > MAX_FILES {
            return Err("Deployment archive contains too many paths for a native build.".into());
        }
        Ok(())
    }

    fn add_file(&mut self, path: String, file: File) -> Result<(), String> {
        if self.files.contains_key(&path) || self.directories.contains(&path) {
            return Err("Deployment archive contains duplicate or conflicting paths.".into());
        }
        if let Some((parent, _)) = path.rsplit_once('/') {
            self.add_directory(parent)?;
        }
        self.files.insert(path, file);
        if self.directories.len() + self.files.len() > MAX_FILES {
            return Err("Deployment archive contains too many paths for a native build.".into());
        }
        Ok(())
    }
}

pub(super) fn normalize(path: &str) -> Result<String, String> {
    let path = path.trim_start_matches("./").trim_end_matches('/');
    if path.len() > 768 || !path.split('/').all(site_paths::valid_component) {
        return Err("Deployment archive contains an invalid path.".into());
    }
    Ok(path.to_owned())
}

fn select(path: &str, prefix: &str) -> Option<String> {
    let path = path.strip_prefix(prefix)?;
    (!path.is_empty() && !site_paths::withheld(path)).then(|| path.to_owned())
}

fn invalid(error: impl std::fmt::Display) -> String {
    format!("Invalid tar.gz deployment archive: {error}")
}
