use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    Result, compute,
    databases::Sequence,
    local_wrangler::{LocalWrangler, utf8_path},
    projects::literal,
};

const PART_SIZE: u64 = 5 * 1024 * 1024;
const MAX_PARTS: usize = 10_000;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    project: String,
    resource_kind: String,
    resource: String,
    resource_sequence: String,
    deployment: String,
    deployment_sequence: String,
    kind: String,
    filename: String,
    size: u64,
    digest: String,
    parts: Vec<Part>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Part {
    size: u64,
    digest: String,
}

impl Manifest {
    fn validate(&self) -> Result<()> {
        validate_owner(
            &self.project,
            &self.resource_kind,
            &self.resource,
            &self.resource_sequence,
            &self.deployment,
            &self.deployment_sequence,
            &self.kind,
        )?;
        if self.filename.is_empty()
            || self.filename.len() > 255
            || !self.filename.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
            || matches!(self.filename.as_str(), "." | "..")
        {
            return Err("Archive filename is incompatible with deployment downloads.".into());
        }
        let Some((last, other)) = self.parts.split_last() else {
            return Err("Deployment archive is empty.".into());
        };
        if self.parts.len() > MAX_PARTS
            || last.size == 0
            || last.size > PART_SIZE
            || other.iter().any(|part| part.size != PART_SIZE)
            || self.size != (other.len() as u64) * PART_SIZE + last.size
            || !is_digest(&self.digest)
            || self.parts.iter().any(|part| !is_digest(&part.digest))
        {
            return Err("Deployment archive manifest has inconsistent sizes or digests.".into());
        }
        Ok(())
    }

    fn object_key(&self, number: usize) -> String {
        let owner = [
            &self.project,
            &self.resource_kind,
            &self.resource,
            &self.resource_sequence,
            &self.deployment,
            &self.deployment_sequence,
            &self.kind,
            &self.digest,
        ];
        let scope = format!("{:x}", Sha256::digest(owner.map(String::as_str).join("\0").as_bytes()));
        format!("compute-archive/{scope}/{number}")
    }

    fn sql(&self) -> String {
        let [project, resource_kind, resource, resource_sequence, deployment, generation, kind, filename, digest] = [
            &self.project,
            &self.resource_kind,
            &self.resource,
            &self.resource_sequence,
            &self.deployment,
            &self.deployment_sequence,
            &self.kind,
            &self.filename,
            &self.digest,
        ]
        .map(|value| literal(value));
        let size = self.size;
        let count = self.parts.len();
        let mut sql = format!(
            "INSERT INTO platform_compute_archives(project_id,deployment_id,deployment_sequence,kind,filename,size,part_count,sha256)
             VALUES ({project},(SELECT id FROM platform_compute_deployments
                 WHERE (project_id,id,resource_kind,resource_id,resource_sequence,source_sequence)=
                       ({project},{deployment},{resource_kind},{resource},{resource_sequence},{generation})),
                 {generation},{kind},{filename},{size},{count},{digest})
             ON CONFLICT(project_id,deployment_id,kind) DO UPDATE SET
               sha256=CASE WHEN (deployment_sequence,filename,size,part_count,sha256)=
                    (excluded.deployment_sequence,excluded.filename,excluded.size,excluded.part_count,excluded.sha256)
                       THEN sha256 ELSE NULL END;\n"
        );
        for (index, part) in self.parts.iter().enumerate() {
            let number = index + 1;
            let key = literal(&self.object_key(number));
            let part_digest = literal(&part.digest);
            let size = part.size;
            sql.push_str(&format!(
                "INSERT INTO platform_compute_archive_parts(project_id,deployment_id,kind,number,object_key,sha256,size)
                 VALUES ({project},{deployment},{kind},{number},{key},{part_digest},{size})
                 ON CONFLICT(project_id,deployment_id,kind,number) DO UPDATE SET
                    sha256=CASE WHEN (object_key,sha256,size)=(excluded.object_key,excluded.sha256,excluded.size)
                                THEN sha256 ELSE NULL END;\n"
            ));
        }
        sql
    }
}

pub fn prepare(args: &[String]) -> Result<()> {
    let [project, resource_kind, resource, resource_sequence, deployment, deployment_sequence, kind, input, output] =
        args
    else {
        return Err("usage: fullboard-migration compute-archive PROJECT RESOURCE-KIND RESOURCE RESOURCE-SEQUENCE DEPLOYMENT DEPLOYMENT-SEQUENCE SOURCE-OR-OUTPUT INPUT OUTPUT-DIR".into());
    };
    validate_owner(project, resource_kind, resource, resource_sequence, deployment, deployment_sequence, kind)?;
    let input = Path::new(input);
    let filename = input.file_name().and_then(|name| name.to_str()).ok_or("Archive filename is not UTF-8.")?;
    let metadata = fs::metadata(input)?;
    if !metadata.is_file() {
        return Err("Deployment archive is not a supported file.".into());
    }
    if metadata.len() == 0 {
        return Err("Deployment archive is empty.".into());
    }
    if metadata.len() > MAX_PARTS as u64 * PART_SIZE {
        return Err("Deployment archive is not a supported file.".into());
    }
    let mut source = File::open(input)?;
    let output = Path::new(output);
    if output.try_exists()? {
        return Err("Deployment archive output directory already exists.".into());
    }
    let parent = output.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let staging = tempfile::tempdir_in(parent)?;
    let mut parts = Vec::new();
    let mut bytes = Vec::new();
    let mut archive_digest = Sha256::new();
    let mut size = 0;
    loop {
        bytes.clear();
        (&mut source).take(PART_SIZE).read_to_end(&mut bytes)?;
        if bytes.is_empty() {
            break;
        }
        if parts.len() == MAX_PARTS {
            return Err("Deployment archive exceeds the part count limit.".into());
        }
        let number = parts.len() + 1;
        archive_digest.update(&bytes);
        size += bytes.len() as u64;
        parts.push(Part { size: bytes.len() as u64, digest: format!("{:x}", Sha256::digest(&bytes)) });
        File::create(staging.path().join(format!("{number}.part")))?.write_all(&bytes)?;
    }
    let manifest = Manifest {
        project: project.clone(),
        resource_kind: resource_kind.clone(),
        resource: resource.clone(),
        resource_sequence: resource_sequence.clone(),
        deployment: deployment.clone(),
        deployment_sequence: deployment_sequence.clone(),
        kind: kind.clone(),
        filename: filename.to_owned(),
        size,
        digest: format!("{:x}", archive_digest.finalize()),
        parts,
    };
    manifest.validate()?;
    fs::write(staging.path().join("archive.json"), serde_json::to_vec_pretty(&manifest)?)?;
    fs::write(staging.path().join("publish.sql"), manifest.sql())?;
    fs::rename(staging.path(), output)?;
    Ok(())
}

pub fn load_local(args: &[String]) -> Result<()> {
    let [bundle, wrangler, config, state] = args else {
        return Err("usage: fullboard-migration compute-archive-local BUNDLE WRANGLER CONFIG LOCAL-STATE".into());
    };
    let dir = fs::canonicalize(bundle)?;
    let manifest: Manifest = serde_json::from_reader(bundle_file(&dir, "archive.json")?)?;
    manifest.validate()?;
    check_bundle_entries(&dir, manifest.parts.len())?;
    if io::read_to_string(bundle_file(&dir, "publish.sql")?)? != manifest.sql() {
        return Err("Deployment archive SQL does not match its manifest.".into());
    }
    let mut archive_digest = Sha256::new();
    for (index, part) in manifest.parts.iter().enumerate() {
        archive_digest.update(read_part(&dir.join(format!("{}.part", index + 1)), part)?);
    }
    if format!("{:x}", archive_digest.finalize()) != manifest.digest {
        return Err("Deployment archive digest differs from the manifest.".into());
    }
    let wrangler = LocalWrangler::new(wrangler, config, state)?;
    let staging = tempfile::tempdir()?;
    let downloaded = staging.path().join("r2.part");
    let upload = staging.path().join("upload.part");
    for (index, part) in manifest.parts.iter().enumerate() {
        let number = index + 1;
        let key = format!("fullboard-files-local/{}", manifest.object_key(number));
        fs::write(&upload, read_part(&dir.join(format!("{number}.part")), part)?)?;
        wrangler.run(&[
            "r2",
            "object",
            "put",
            &key,
            "--file",
            utf8_path(&upload)?,
            "--content-type",
            "application/octet-stream",
        ])?;
        wrangler.run(&["r2", "object", "get", &key, "--file", utf8_path(&downloaded)?])?;
        read_part(&downloaded, part)?;
        fs::remove_file(&downloaded)?;
    }
    let checked = staging.path().join("publish.sql");
    fs::write(&checked, manifest.sql())?;
    wrangler.run(&["d1", "execute", "fullboard-platform-local", "--file", utf8_path(&checked)?])?;
    Ok(())
}

fn read_part(path: &Path, expected: &Part) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(expected.size as usize);
    File::open(path)?.take(expected.size + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != expected.size || format!("{:x}", Sha256::digest(&bytes)) != expected.digest {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Deployment archive part differs from its digest or size.",
        )
        .into());
    }
    Ok(bytes)
}

fn bundle_file(dir: &Path, name: &str) -> Result<File> {
    File::open(dir.join(name))
        .map_err(|error| format!("Deployment archive bundle is missing {name}: {error}").into())
}

fn check_bundle_entries(dir: &Path, parts: usize) -> Result<()> {
    let mut found = BTreeSet::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().ok_or("Deployment archive bundle entry name is not UTF-8.")?;
        if matches!(name, "archive.json" | "publish.sql") {
            if !entry.file_type()?.is_file() {
                return Err(format!("Deployment archive bundle entry {name} is not a regular file.").into());
            }
            continue;
        }
        let number = name.strip_suffix(".part").and_then(|value| value.parse::<usize>().ok());
        let Some(number) = number.filter(|number| (1..=parts).contains(number)) else {
            return Err(format!("Deployment archive bundle contains an unsupported entry: {name}").into());
        };
        if !entry.file_type()?.is_file() || !found.insert(number) {
            return Err(format!("Deployment archive bundle contains an unsupported part: {name}").into());
        }
    }
    if found.len() != parts {
        return Err("Deployment archive bundle is missing a part file.".into());
    }
    Ok(())
}

fn validate_owner(
    project: &str,
    resource_kind: &str,
    resource: &str,
    resource_sequence: &str,
    deployment: &str,
    deployment_sequence: &str,
    kind: &str,
) -> Result<()> {
    let sequence = |value: &str| compute::sequence(&Sequence::Text(value.to_owned())).as_deref() == Some(value);
    if ![project, resource, deployment].into_iter().all(compute::id)
        || !sequence(resource_sequence)
        || !sequence(deployment_sequence)
        || !matches!(resource_kind, "function" | "site")
        || !matches!(kind, "source" | "output")
    {
        return Err("Invalid archive owner, resource kind or archive type.".into());
    }
    Ok(())
}

fn is_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}
