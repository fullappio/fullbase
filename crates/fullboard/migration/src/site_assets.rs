use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::Path,
    time::UNIX_EPOCH,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    Result,
    local_wrangler::{LocalWrangler, utf8_path},
    projects::literal,
    site_paths, write_record,
};

const MAX_R2_KEY_BYTES: usize = 1024;
const MAX_HTTP_TIME: u64 = 253_402_300_799;
const MAX_ASSET_SIZE: u64 = 9_007_199_254_740_991;
const BUNDLE_FILES: &[&str] = &["objects.jsonl", "stage.sql", "publish.sql"];

#[derive(Serialize)]
struct Asset {
    directory: bool,
    sha256: String,
    size: u64,
    modified_at: u64,
    content_type: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Object {
    object_key: String,
    sha256: String,
    size: u64,
    mime_type: String,
}

impl Asset {
    fn directory() -> Self {
        Self { directory: true, sha256: String::new(), size: 0, modified_at: 0, content_type: String::new() }
    }
}

pub fn prepare(args: &[String]) -> Result<()> {
    let [project, site, deployment, input, output] = args else {
        return Err("usage: fullboard-migration site-assets <project-id> <site-id> <deployment-id> <build-archive-or-dir> <output-dir>".into());
    };
    if ![project, site, deployment].iter().all(|id| identifier(id)) {
        return Err("invalid site asset project, site or deployment ID".into());
    }
    let input = Path::new(input);
    let output = Path::new(output);
    if output.try_exists()? {
        return Err("site asset output directory already exists".into());
    }
    let parent = output.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    if input.is_dir() && fs::canonicalize(parent)?.starts_with(fs::canonicalize(input)?) {
        return Err("site asset output must be outside the input directory".into());
    }
    let staged = tempfile::Builder::new().prefix(".fullboard-site-").tempdir_in(parent)?;
    let objects = staged.path().join("objects");
    fs::create_dir(&objects)?;
    let mut assets = BTreeMap::new();
    if input.is_dir() {
        scan_directory(input, input, &objects, &mut assets)?;
    } else {
        scan_archive(input, &objects, &mut assets)?;
    }

    let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&assets)?));
    let mut manifest = BufWriter::new(File::create(staged.path().join("objects.jsonl"))?);
    let mut rows = BufWriter::new(File::create(staged.path().join("stage.sql"))?);
    let (project_id, site_id, deployment_id, set) =
        (literal(project), literal(site), literal(deployment), literal(&digest));
    writeln!(
        rows,
        "INSERT INTO platform_site_asset_sets(project_id,deployment_id,site_id,digest,entries) VALUES ({project_id},{deployment_id},{site_id},{set},{}) ON CONFLICT(project_id,deployment_id,digest) DO UPDATE SET entries=CASE WHEN site_id=excluded.site_id AND entries=excluded.entries THEN entries ELSE NULL END;",
        assets.len()
    )?;
    for (path, asset) in assets {
        if !asset.directory {
            let key = site_paths::object_key(project, site, deployment, &digest, &path);
            if key.len() > MAX_R2_KEY_BYTES {
                return Err(format!("asset path is too long for R2: {path}").into());
            }
            write_record(
                &mut manifest,
                &Object {
                    object_key: key,
                    sha256: asset.sha256.clone(),
                    size: asset.size,
                    mime_type: asset.content_type.clone(),
                },
            )?;
        }
        writeln!(
            rows,
            "INSERT INTO platform_site_assets(project_id,deployment_id,asset_set,path,directory,sha256,size,modified_at,content_type) VALUES ({project_id},{deployment_id},{set},{},{},{},{},{},{}) ON CONFLICT(project_id,deployment_id,asset_set,path) DO UPDATE SET sha256=CASE WHEN (directory,sha256,size,modified_at,content_type)=(excluded.directory,excluded.sha256,excluded.size,excluded.modified_at,excluded.content_type) THEN sha256 ELSE NULL END;",
            literal(&path),
            u8::from(asset.directory),
            literal(&asset.sha256),
            asset.size,
            asset.modified_at,
            literal(&asset.content_type)
        )?;
    }
    rows.flush()?;
    manifest.flush()?;
    fs::write(
        staged.path().join("publish.sql"),
        format!(
            "INSERT INTO platform_site_publications(project_id,deployment_id,asset_set) VALUES ({project_id},{deployment_id},{set}) ON CONFLICT(project_id,deployment_id) DO UPDATE SET asset_set=excluded.asset_set;\n"
        ),
    )?;
    let hashes = bundle_hashes(staged.path())?;
    fs::write(staged.path().join("bundle.json"), serde_json::to_vec_pretty(&hashes)?)?;
    fs::rename(staged.path(), output)?;
    Ok(())
}

fn scan_archive(input: &Path, objects: &Path, assets: &mut BTreeMap<String, Asset>) -> Result<()> {
    let mut file = BufReader::new(File::open(input)?);
    let header = file.fill_buf()?;
    let reader: Box<dyn Read> = if header.starts_with(&[0x1f, 0x8b]) {
        Box::new(flate2::read::MultiGzDecoder::new(file))
    } else if header.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        Box::new(zstd::stream::read::Decoder::new(file)?)
    } else if header.starts_with(b"hsqs") || header.starts_with(b"sqsh") {
        return Err("export this SquashFS build as a directory before preparing its site assets".into());
    } else if header.starts_with(b"PK\x03\x04") || header.starts_with(b"PK\x05\x06") {
        return Err("export this ZIP build as a directory before preparing its site assets".into());
    } else {
        Box::new(file)
    };
    let mut archive = tar::Archive::new(reader);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let raw = entry.path_bytes();
        let name = normalize(std::str::from_utf8(&raw)?)?;
        if name.is_empty() || site_paths::withheld(&name) {
            continue;
        }
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            add_directory(assets, &name)?;
        } else if kind.is_file() {
            let modified = entry.header().mtime()?;
            save_file(assets, objects, &name, modified, &mut entry)?;
        } else if !kind.is_symlink() && !kind.is_hard_link() {
            return Err(format!("unsupported static build entry type at {name}").into());
        }
    }
    // Consume the compression footer and report stream integrity failures.
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
    Ok(())
}

fn scan_directory(root: &Path, dir: &Path, objects: &Path, assets: &mut BTreeMap<String, Asset>) -> Result<()> {
    for entry in dir.read_dir()? {
        let entry = entry?;
        let path = entry.path();
        let relative = path.strip_prefix(root)?.to_str().ok_or("static site path is not UTF-8")?;
        let name = normalize(relative)?;
        if site_paths::withheld(&name) {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            add_directory(assets, &name)?;
            scan_directory(root, &path, objects, assets)?;
        } else if kind.is_file() {
            let file = File::open(&path)?;
            let modified = file.metadata()?.modified()?.duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs());
            save_file(assets, objects, &name, modified, &mut BufReader::new(file))?;
        } else if !kind.is_symlink() {
            return Err(format!("unsupported static build entry type at {name}").into());
        }
    }
    Ok(())
}

fn save_file(
    assets: &mut BTreeMap<String, Asset>,
    objects: &Path,
    path: &str,
    modified: u64,
    input: &mut impl Read,
) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(objects)?;
    let (digest, size) = copy_digest(input, &mut temp)?;
    let target = objects.join(&digest);
    if !target.try_exists()? {
        temp.persist_noclobber(&target)?;
    }
    add_parents(assets, path)?;
    let content_type = site_mime(path);
    let entry =
        Asset { directory: false, sha256: digest, size, modified_at: modified.min(MAX_HTTP_TIME), content_type };
    if assets.insert(path.to_owned(), entry).is_some() {
        return Err(format!("repeated entry in static site: {path}").into());
    }
    Ok(())
}

fn add_directory(assets: &mut BTreeMap<String, Asset>, path: &str) -> Result<()> {
    add_parents(assets, path)?;
    insert_dir(assets, path)
}

fn add_parents(assets: &mut BTreeMap<String, Asset>, mut path: &str) -> Result<()> {
    while let Some((parent, _)) = path.rsplit_once('/') {
        insert_dir(assets, parent)?;
        path = parent;
    }
    Ok(())
}

fn insert_dir(assets: &mut BTreeMap<String, Asset>, path: &str) -> Result<()> {
    if !assets.entry(path.to_owned()).or_insert_with(Asset::directory).directory {
        return Err(format!("static site file also appears as a directory: {path}").into());
    }
    Ok(())
}

fn normalize(path: &str) -> Result<String> {
    if path.starts_with('/') {
        return Err("static site archive path must be relative".into());
    }
    let mut parts = Vec::new();
    for part in path.split('/').filter(|part| !matches!(*part, "" | ".")) {
        if !site_paths::valid_component(part) {
            return Err(format!("invalid path in static site: {path}").into());
        }
        parts.push(part);
    }
    Ok(parts.join("/"))
}

fn site_mime(path: &str) -> String {
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    if mime.essence_str() == "text/html" || mime.essence_str() == "text/plain" {
        format!("{mime}; charset=utf-8")
    } else {
        mime.to_string()
    }
}

fn copy_digest(input: &mut impl Read, output: &mut impl Write) -> Result<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buffer = [0u8; 65536];
    loop {
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        output.write_all(&buffer[..read])?;
        size += read as u64;
    }
    Ok((format!("{:x}", hasher.finalize()), size))
}

pub fn load_local(args: &[String]) -> Result<()> {
    let [bundle, wrangler, config, state] = args else {
        return Err("usage: fullboard-migration site-assets-local <bundle-dir> <wrangler-binary> <wrangler-config> <local-state-dir>".into());
    };
    let bundle = fs::canonicalize(bundle)?;
    check_bundle_entries(&bundle)?;
    let hashes: BTreeMap<String, String> = serde_json::from_reader(bundle_file(&bundle, "bundle.json")?)?;
    if !hashes.values().all(|digest| is_sha256(digest)) || hashes != bundle_hashes(&bundle)? {
        return Err("static site bundle index or SQL digest mismatch".into());
    }
    let objects = bundle.join("objects");
    if !objects.is_dir() {
        return Err("static site bundle is missing its objects directory".into());
    }
    let mut keys = BTreeSet::new();
    let mut entries = Vec::new();
    for line in BufReader::new(bundle_file(&bundle, "objects.jsonl")?).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let object: Object = serde_json::from_str(&line)
            .map_err(|error| format!("invalid static site asset manifest entry: {error}"))?;
        let parts = object.object_key.split('/').collect::<Vec<_>>();
        if parts.len() < 6
            || parts[0] != "site-deployments"
            || !parts.iter().all(|part| site_paths::valid_component(part))
            || !is_sha256(parts[4])
            || object.object_key.len() > MAX_R2_KEY_BYTES
            || !keys.insert(object.object_key.clone())
            || !is_sha256(&object.sha256)
            || object.size > MAX_ASSET_SIZE
            || !valid_mime(&object.mime_type)
        {
            return Err(format!("invalid static site asset manifest entry: {}", object.object_key).into());
        }
        let path = objects.join(&object.sha256);
        verify_file(&path, &object)?;
        entries.push((object, path));
    }
    for entry in fs::read_dir(&objects)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().ok_or("static site bundle object name is not UTF-8")?;
        if !entry.file_type()?.is_file() || !is_sha256(name) {
            return Err(format!("static site bundle contains an unsupported object: {name}").into());
        }
    }
    let wrangler = LocalWrangler::new(wrangler, config, state)?;
    let fetched = tempfile::tempdir()?;
    let check = fetched.path().join("object");
    for (object, path) in &entries {
        let key = format!("fullboard-sites-local/{}", object.object_key);
        wrangler.run(&[
            "r2",
            "object",
            "put",
            &key,
            "--file",
            utf8_path(path)?,
            "--content-type",
            &object.mime_type,
        ])?;
        wrangler.run(&["r2", "object", "get", &key, "--file", utf8_path(&check)?])?;
        verify_file(&check, object)?;
        fs::remove_file(&check)?;
    }
    for file in ["stage.sql", "publish.sql"] {
        wrangler.run(&["d1", "execute", "fullboard-platform-local", "--file", utf8_path(&bundle.join(file))?])?;
    }
    Ok(())
}

fn verify_file(path: &Path, expected: &Object) -> Result<()> {
    let (digest, size) = copy_digest(&mut BufReader::new(File::open(path)?), &mut io::sink())?;
    if size != expected.size || digest != expected.sha256 {
        return Err(format!("static site asset digest mismatch: {}", expected.object_key).into());
    }
    Ok(())
}

fn bundle_file(dir: &Path, name: &str) -> Result<File> {
    File::open(dir.join(name)).map_err(|error| format!("static site bundle is missing {name}: {error}").into())
}

fn check_bundle_entries(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().ok_or("static site bundle entry name is not UTF-8")?;
        let file = entry.file_type()?;
        let expected = match name {
            "bundle.json" | "objects.jsonl" | "stage.sql" | "publish.sql" => file.is_file(),
            "objects" => file.is_dir(),
            _ => false,
        };
        if !expected {
            return Err(format!("static site bundle contains an unsupported entry: {name}").into());
        }
    }
    Ok(())
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn valid_mime(value: &str) -> bool {
    value.len() <= 255
        && !value.chars().any(char::is_control)
        && value.split_once('/').is_some_and(|(kind, subtype)| !kind.is_empty() && !subtype.is_empty())
}

fn bundle_hashes(dir: &Path) -> Result<BTreeMap<String, String>> {
    BUNDLE_FILES
        .iter()
        .map(|name| {
            let file = bundle_file(dir, name)?;
            let (digest, _) = copy_digest(&mut BufReader::new(file), &mut io::sink())?;
            Ok(((*name).to_owned(), digest))
        })
        .collect()
}

fn identifier(value: &str) -> bool {
    value.len() <= 36
        && value.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}
