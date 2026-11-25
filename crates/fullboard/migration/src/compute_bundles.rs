use std::{
    fs::{self, File},
    io::Read,
    path::Path,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    Result, compute,
    databases::Sequence,
    local_wrangler::{LocalWrangler, utf8_path},
    projects::literal,
    worker_bundle::{self, Bundle, MAX_BUNDLE_SIZE},
};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Publication {
    project: String,
    kind: String,
    resource: String,
    resource_sequence: String,
    deployment: String,
    deployment_sequence: String,
    digest: String,
    byte_length: usize,
    object_key: String,
}

impl Publication {
    fn validate(&self, bytes: &[u8]) -> Result<()> {
        if ![&self.project, &self.resource, &self.deployment].into_iter().all(|id| compute::id(id))
            || !matches!(self.kind.as_str(), "function" | "site")
            || ![&self.resource_sequence, &self.deployment_sequence]
                .into_iter()
                .all(|sequence| compute::sequence(&Sequence::Text(sequence.clone())).as_ref() == Some(sequence))
        {
            return Err("invalid compute deployment owner or sequence".into());
        }
        if bytes.len() != self.byte_length
            || format!("{:x}", Sha256::digest(bytes)) != self.digest
            || self.object_key
                != worker_bundle::object_key(&self.project, &self.kind, &self.resource, &self.deployment, &self.digest)
        {
            return Err("compute bundle length, digest or object key does not match its manifest".into());
        }
        Bundle::parse(bytes)?;
        Ok(())
    }

    fn sql(&self) -> String {
        let project = literal(&self.project);
        let deployment = literal(&self.deployment);
        let deployment_sequence = literal(&self.deployment_sequence);
        let kind = literal(&self.kind);
        let resource = literal(&self.resource);
        let resource_sequence = literal(&self.resource_sequence);
        let digest = literal(&self.digest);
        let size = self.byte_length;
        format!(
            "INSERT INTO platform_compute_worker_bundles(project_id,deployment_id,deployment_sequence,
                 resource_kind,resource_id,resource_sequence,digest,byte_length)
             VALUES ({project},{deployment},{deployment_sequence},{kind},{resource},{resource_sequence},{digest},{size})
             ON CONFLICT(project_id,deployment_id) DO UPDATE SET deployment_sequence=excluded.deployment_sequence,
                 resource_kind=excluded.resource_kind,resource_id=excluded.resource_id,resource_sequence=excluded.resource_sequence,
                 digest=excluded.digest,byte_length=excluded.byte_length;\n"
        )
    }
}

pub fn prepare(args: &[String]) -> Result<()> {
    let [project, kind, resource, resource_sequence, deployment, deployment_sequence, source, output] = args else {
        return Err("usage: fullboard-migration worker-bundle PROJECT KIND RESOURCE RESOURCE-SEQUENCE DEPLOYMENT DEPLOYMENT-SEQUENCE WORKER-JSON OUTPUT".into());
    };
    let bytes = bundle_bytes(Path::new(source))?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let object_key = worker_bundle::object_key(project, kind, resource, deployment, &digest);
    let manifest = Publication {
        project: project.clone(),
        kind: kind.clone(),
        resource: resource.clone(),
        resource_sequence: resource_sequence.clone(),
        deployment: deployment.clone(),
        deployment_sequence: deployment_sequence.clone(),
        digest,
        byte_length: bytes.len(),
        object_key,
    };
    manifest.validate(&bytes)?;
    let output = Path::new(output);
    if output.exists() {
        return Err("compute bundle output already exists".into());
    }
    let parent = output.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let scratch = tempfile::tempdir_in(parent)?;
    fs::write(scratch.path().join("worker.json"), bytes)?;
    fs::write(scratch.path().join("bundle.json"), serde_json::to_vec_pretty(&manifest)?)?;
    fs::write(scratch.path().join("publish.sql"), manifest.sql())?;
    fs::rename(scratch.path(), output)?;
    Ok(())
}

pub fn load_local(args: &[String]) -> Result<()> {
    let [bundle, wrangler, config, state] = args else {
        return Err("usage: fullboard-migration worker-bundle-local BUNDLE WRANGLER CONFIG LOCAL-STATE".into());
    };
    let bundle = fs::canonicalize(bundle)?;
    check_bundle_entries(&bundle)?;
    let object = bundle.join("worker.json");
    let manifest: Publication = serde_json::from_reader(bundle_file(&bundle, "bundle.json")?)?;
    manifest.validate(&bundle_bytes(&object)?)?;
    let sql = manifest.sql();
    if std::io::read_to_string(bundle_file(&bundle, "publish.sql")?)? != sql {
        return Err("compute publication SQL is inconsistent with its manifest".into());
    }
    let wrangler = LocalWrangler::new(wrangler, config, state)?;
    let scratch = tempfile::tempdir()?;
    let fetched = scratch.path().join("worker.json");
    let key = format!("fullboard-builds-local/{}", manifest.object_key);
    wrangler.run(&[
        "r2",
        "object",
        "put",
        &key,
        "--file",
        utf8_path(&object)?,
        "--content-type",
        "application/json",
    ])?;
    wrangler.run(&["r2", "object", "get", &key, "--file", utf8_path(&fetched)?])?;
    manifest.validate(&bundle_bytes(&fetched)?)?;
    let statement = scratch.path().join("publish.sql");
    fs::write(&statement, sql)?;
    wrangler.run(&["d1", "execute", "fullboard-platform-local", "--file", utf8_path(&statement)?])?;
    Ok(())
}

fn bundle_bytes(path: &Path) -> Result<Vec<u8>> {
    if !fs::metadata(path)?.is_file() {
        return Err("compute bundle source is not a file".into());
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(MAX_BUNDLE_SIZE as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BUNDLE_SIZE {
        return Err("compute bundle exceeds the artifact size limit".into());
    }
    Ok(bytes)
}

fn bundle_file(dir: &Path, name: &str) -> Result<File> {
    File::open(dir.join(name)).map_err(|error| format!("compute bundle is missing {name}: {error}").into())
}

fn check_bundle_entries(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().ok_or("compute bundle entry name is not UTF-8")?;
        if !matches!(name, "worker.json" | "bundle.json" | "publish.sql") || !entry.file_type()?.is_file() {
            return Err(format!("compute bundle contains an unsupported entry: {name}").into());
        }
    }
    Ok(())
}
