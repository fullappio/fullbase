use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{BufRead, Read, Write},
    path::{Path, PathBuf},
};

use md5::Md5;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    Result,
    projects::{literal, timestamp},
    write_record,
};

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Resource {
    Bucket {
        #[serde(rename = "projectId")]
        project: String,
        bucket: Map<String, Value>,
    },
    File {
        #[serde(rename = "projectId")]
        project: String,
        file: Map<String, Value>,
        blob: PathBuf,
    },
    FileToken {
        #[serde(rename = "projectId")]
        project: String,
        token: Map<String, Value>,
        #[serde(default)]
        orphaned: bool,
    },
}

#[derive(Serialize)]
struct Object<'a> {
    object_key: String,
    path: &'a Path,
    sha256: String,
    size: u64,
    mime_type: &'a str,
}

struct BlobDigests {
    sha256: String,
    md5: String,
    multipart_md5: String,
}

const CHUNK_SIZE: usize = 5 * 1024 * 1024;

const BUCKET_FIELDS: &[&str] = &[
    "$id",
    "$createdAt",
    "$updatedAt",
    "$permissions",
    "name",
    "description",
    "enabled",
    "fileSecurity",
    "maximumFileSize",
    "allowedFileExtensions",
    "compression",
    "encryption",
    "antivirus",
    "transformations",
    "stripMetadata",
    "totalSize",
];
const FILE_FIELDS: &[&str] = &[
    "$id",
    "$createdAt",
    "$updatedAt",
    "$permissions",
    "bucketId",
    "name",
    "folder",
    "key",
    "signature",
    "mimeType",
    "sizeOriginal",
    "sizeActual",
    "chunksTotal",
    "chunksUploaded",
    "encryption",
    "compression",
];

pub fn write_sql(input: impl BufRead, output: impl Write) -> Result<()> {
    write(input, output, true)
}

pub fn write_objects(input: impl BufRead, output: impl Write) -> Result<()> {
    write(input, output, false)
}

fn write(input: impl BufRead, mut output: impl Write, sql: bool) -> Result<()> {
    let mut resources = BTreeSet::new();
    let mut tokens = BTreeSet::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let number = index + 1;
        let record: Resource = serde_json::from_str(&line)
            .map_err(|error| format!("storage record {number}: invalid JSON at column {}", error.column()))?;
        let invalid = |reason| format!("storage record {number}: {reason}");
        match record {
            Resource::Bucket { project, mut bucket } => {
                let sequence = source_sequence(&bucket).map_err(invalid)?;
                bucket.retain(|key, _| BUCKET_FIELDS.contains(&key.as_str()));
                let id = identifier(&bucket, "$id").ok_or_else(|| invalid("invalid bucket ID"))?;
                if !valid_id(&project) || !resources.insert((project.clone(), id.to_owned(), String::new())) {
                    return Err(invalid("invalid project or duplicate bucket").into());
                }
                validate_metadata(&bucket).map_err(invalid)?;
                if !bucket.get("maximumFileSize").is_some_and(Value::is_u64)
                    || !bucket.get("enabled").is_some_and(Value::is_boolean)
                    || !bucket.get("fileSecurity").is_some_and(Value::is_boolean)
                    || !bucket.get("totalSize").is_some_and(Value::is_u64)
                {
                    return Err(invalid("incomplete bucket policy or size").into());
                }
                if sql {
                    let generation = format!("imported-{:x}", Sha256::digest(serde_json::to_vec(&(&project, id))?));
                    writeln!(
                        output,
                        "INSERT INTO platform_storage_buckets (project_id, id, generation, source_sequence, response)
                         VALUES ({}, {}, {}, {}, {}) ON CONFLICT(project_id, id) DO UPDATE SET
                             source_sequence = excluded.source_sequence, response = excluded.response;",
                        literal(&project),
                        literal(id),
                        literal(&generation),
                        nullable_text(sequence.as_deref()),
                        literal(&serde_json::to_string(&bucket)?),
                    )?;
                }
            }
            Resource::File { project, mut file, blob } => {
                let sequence = source_sequence(&file).map_err(invalid)?;
                let preview_name = file
                    .get("path")
                    .and_then(Value::as_str)
                    .and_then(|path| path.rsplit('/').next())
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned);
                file.retain(|key, _| FILE_FIELDS.contains(&key.as_str()));
                let file_id = identifier(&file, "$id").ok_or_else(|| invalid("invalid file ID"))?;
                let bucket = identifier(&file, "bucketId").ok_or_else(|| invalid("invalid bucket ID"))?;
                if !valid_id(&project) || !resources.insert((project.clone(), bucket.to_owned(), file_id.to_owned())) {
                    return Err(invalid("invalid project or duplicate file").into());
                }
                validate_metadata(&file).map_err(invalid)?;
                let size = file["sizeOriginal"].as_u64().ok_or_else(|| invalid("missing original size"))?;
                if !file["sizeActual"].is_u64()
                    || !file["chunksTotal"].is_u64()
                    || file["chunksTotal"] != file["chunksUploaded"]
                {
                    return Err(invalid("incomplete upload or missing storage measurements").into());
                }
                let mime_type = file["mimeType"]
                    .as_str()
                    .filter(|value| {
                        value.split_once('/').is_some_and(|(family, kind)| !family.is_empty() && !kind.is_empty())
                            && !value.bytes().any(|byte| byte < 32 || byte == 127)
                    })
                    .ok_or_else(|| invalid("invalid MIME type"))?;
                let digests = verify_blob(&blob, size)
                    .map_err(|error| format!("storage record {number}: failed to verify the local blob: {error}"))?;
                let signature = file["signature"]
                    .as_str()
                    .filter(|signature| !signature.is_empty())
                    .ok_or_else(|| invalid("missing historical signature"))?;
                let expected = if is_md5(signature) {
                    Some(digests.md5.as_str())
                } else if signature
                    .split_once('-')
                    .is_some_and(|(hash, count)| is_md5(hash) && count.parse::<u64>().is_ok_and(|count| count > 0))
                {
                    Some(digests.multipart_md5.as_str())
                } else {
                    None
                };
                if expected.is_some_and(|expected| !signature.eq_ignore_ascii_case(expected)) {
                    return Err(invalid("historical signature does not match the plaintext blob").into());
                }
                let sha256 = digests.sha256;
                let key = Sha256::digest(serde_json::to_vec(&(&project, bucket, file_id, &sha256))?);
                let object_key = format!("fullboard/imports/{key:x}");
                if sql {
                    let project = literal(&project);
                    let bucket = literal(bucket);
                    let file_id = literal(file_id);
                    let key = literal(&object_key);
                    let sequence = nullable_text(sequence.as_deref());
                    let preview_name = nullable_text(preview_name.as_deref());
                    let response = literal(&serde_json::to_string(&file)?);
                    writeln!(output,
                        "INSERT INTO platform_storage_files (project_id, bucket_id, bucket_generation, id, object_key, state,
                                                             reserved_until_ms, source_sequence, preview_name, response)
                         VALUES ({project}, {bucket}, (SELECT generation FROM platform_storage_buckets WHERE project_id = {project} AND id = {bucket}),
                                 {file_id}, {key}, 'ready', 0, {sequence}, {preview_name}, {response})
                         ON CONFLICT(project_id, bucket_id, id) DO UPDATE SET
                             object_key = excluded.object_key, source_sequence = excluded.source_sequence, preview_name = excluded.preview_name,
                             state = excluded.state, response = excluded.response;"
                    )?;
                } else {
                    write_record(&mut output, &Object { object_key, path: &blob, sha256, size, mime_type })?;
                }
            }
            Resource::FileToken { project, token, orphaned } => {
                let id = identifier(&token, "$id").ok_or_else(|| invalid("invalid token ID"))?;
                if !valid_id(&project) || !tokens.insert(id.to_owned()) {
                    return Err(invalid("invalid project or ambiguous historical token ID").into());
                }
                let statement = token_sql(&project, id, &token, orphaned)
                    .map_err(|error| format!("storage record {number}: {error}"))?;
                if sql {
                    writeln!(output, "{statement}")?;
                }
            }
        }
    }
    output.flush()?;
    Ok(())
}

fn token_sql(project: &str, id: &str, token: &Map<String, Value>, orphaned: bool) -> Result<String> {
    if token.get("resourceType").and_then(Value::as_str) != Some("files") {
        return Err("invalid resource token type".into());
    }
    let (bucket, file) = token
        .get("resourceId")
        .and_then(Value::as_str)
        .and_then(|id| id.split_once(':'))
        .filter(|(bucket, file)| valid_id(bucket) && valid_id(file))
        .ok_or("invalid token resource ID")?;
    let internal = token.get("resourceInternalId").and_then(Value::as_str).ok_or("missing token resource sequence")?;
    let (bucket_sequence, file_sequence) = internal
        .split_once(':')
        .filter(|(bucket, file)| valid_sequence(bucket) && valid_sequence(file))
        .ok_or("invalid token resource sequence")?;
    let field_time = |field: &str| -> Result<Option<(&str, i64)>> {
        match token.get(field) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(date)) if date.is_empty() => Ok(None),
            Some(Value::String(date)) => Ok(Some((date, timestamp(date)?))),
            _ => Err(format!("invalid timestamp for {field}").into()),
        }
    };
    let (created, issued_at) = field_time("$createdAt")?
        .filter(|(_, timestamp)| *timestamp >= 0)
        .ok_or("missing or invalid token creation timestamp")?;
    let updated = field_time("$updatedAt")?.map_or(created, |(date, _)| date);
    let expiry = field_time("expire")?;
    let accessed = field_time("accessedAt")?;
    let response = literal(&serde_json::to_string(&json!({
        "$id": id,
        "$createdAt": created,
        "$updatedAt": updated,
        "resourceId": format!("{bucket}:{file}"),
        "resourceType": "files",
        "expire": expiry.map(|(date, _)| date),
        "accessedAt": accessed.map(|(date, _)| date),
    }))?);
    let issued_at = issued_at / 1000;
    let millis = |value: Option<(&str, i64)>| value.map_or_else(|| "NULL".to_owned(), |(_, ms)| ms.to_string());
    let (expiry, accessed) = (millis(expiry), millis(accessed));
    let [project, id, bucket, file, internal, bucket_sequence, file_sequence] =
        [project, id, bucket, file, internal, bucket_sequence, file_sequence].map(literal);
    let sequence = source_sequence(&token)
        .map_err(|_| "invalid token sequence")?
        .map_or_else(|| "NULL".to_owned(), |value| literal(&value));
    let object = if orphaned {
        "NULL".to_owned()
    } else {
        format!(
            "COALESCE((SELECT f.object_key FROM platform_storage_files f JOIN platform_storage_buckets b
              ON f.project_id = b.project_id AND f.bucket_id = b.id AND f.bucket_generation = b.generation
              WHERE f.project_id = {project} AND f.bucket_id = {bucket} AND f.id = {file}
                AND b.source_sequence = {bucket_sequence} AND f.source_sequence = {file_sequence}), '')"
        )
    };
    Ok(format!("INSERT INTO platform_file_tokens (project_id, id, bucket_id, file_id, object_key, resource_internal_id,
                    issued_at, expires_at_ms, accessed_at_ms, legacy, source_sequence, response)
                VALUES ({project}, {id}, {bucket}, {file}, {object}, {internal}, {issued_at}, {expiry}, {accessed}, 1, {sequence}, {response})
                ON CONFLICT(project_id, id) DO UPDATE SET
                    object_key = excluded.object_key, expires_at_ms = excluded.expires_at_ms,
                    accessed_at_ms = excluded.accessed_at_ms, source_sequence = excluded.source_sequence,
                    response = excluded.response,
                    resource_internal_id = CASE WHEN platform_file_tokens.legacy = 1
                      AND platform_file_tokens.resource_internal_id = excluded.resource_internal_id
                      AND platform_file_tokens.bucket_id = excluded.bucket_id AND platform_file_tokens.file_id = excluded.file_id
                      AND platform_file_tokens.issued_at = excluded.issued_at THEN excluded.resource_internal_id END;"))
}

fn source_sequence(resource: &Map<String, Value>) -> std::result::Result<Option<String>, &'static str> {
    let Some(sequence) = resource.get("$sequence") else { return Ok(None) };
    let sequence = sequence.as_str().map(str::to_owned).or_else(|| sequence.as_u64().map(|value| value.to_string()));
    sequence.filter(|value| valid_sequence(value)).map(Some).ok_or("invalid storage resource sequence")
}

fn valid_sequence(value: &str) -> bool {
    value.parse::<u64>().is_ok_and(|number| number > 0 && number.to_string() == value)
}

fn nullable_text(value: Option<&str>) -> String {
    value.map_or_else(|| "NULL".to_owned(), literal)
}

fn validate_metadata(metadata: &Map<String, Value>) -> std::result::Result<(), &'static str> {
    if !["$createdAt", "$updatedAt", "name"].iter().all(|field| metadata.get(*field).is_some_and(Value::is_string)) {
        return Err("incomplete metadata");
    }
    if !metadata.get("$permissions").and_then(Value::as_array).is_some_and(|values| values.iter().all(Value::is_string))
    {
        return Err("invalid permissions");
    }
    Ok(())
}

fn identifier<'a>(value: &'a Map<String, Value>, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str).filter(|id| valid_id(id))
}

fn valid_id(id: &str) -> bool {
    id.len() <= 36
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

fn is_md5(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn verify_blob(path: &Path, expected: u64) -> Result<BlobDigests> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() || meta.len() != expected {
        return Err("expected a regular file with the exported original size".into());
    }
    let mut input = File::open(path)?;
    let mut sha = Sha256::new();
    let mut md5 = Md5::new();
    let mut part = Md5::new();
    let mut combined = Md5::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut size = 0u64;
    let mut remaining = CHUNK_SIZE;
    loop {
        let limit = buffer.len().min(remaining);
        let n = input.read(&mut buffer[..limit])?;
        if n == 0 {
            break;
        }
        size += n as u64;
        sha.update(&buffer[..n]);
        md5.update(&buffer[..n]);
        part.update(&buffer[..n]);
        remaining -= n;
        if remaining == 0 {
            combined.update(part.finalize_reset());
            remaining = CHUNK_SIZE;
        }
    }
    if size != expected {
        return Err("the blob size changed while it was read".into());
    }
    if remaining != CHUNK_SIZE {
        combined.update(part.finalize());
    }
    let count = size.div_ceil(CHUNK_SIZE as u64);
    Ok(BlobDigests {
        sha256: format!("{:x}", sha.finalize()),
        md5: format!("{:x}", md5.finalize()),
        multipart_md5: format!("{:x}-{count}", combined.finalize()),
    })
}
