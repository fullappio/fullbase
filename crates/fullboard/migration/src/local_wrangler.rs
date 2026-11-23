use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use crate::Result;

pub struct LocalWrangler {
    binary: PathBuf,
    config: PathBuf,
    state: PathBuf,
}

impl LocalWrangler {
    pub fn new(binary: &str, config: &str, state: &str) -> Result<Self> {
        fs::create_dir_all(state)?;
        Ok(Self {
            binary: fs::canonicalize(binary)?,
            config: fs::canonicalize(config)?,
            state: fs::canonicalize(state)?,
        })
    }

    pub fn run(&self, operation: &[&str]) -> Result<()> {
        let status = Command::new(&self.binary)
            .args(operation)
            .arg("--config")
            .arg(&self.config)
            .arg("--local")
            .arg("--persist-to")
            .arg(&self.state)
            .status()?;
        if !status.success() {
            return Err(format!("local Wrangler command failed with {status}").into());
        }
        Ok(())
    }
}

pub fn utf8_path(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| "Wrangler requires a UTF-8 file path".into())
}
