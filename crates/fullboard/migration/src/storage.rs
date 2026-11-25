use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    fs::{self, File},
    io::{BufRead, Read, Write},
    path::{Path, PathBuf},
};

use base64::{Engine, engine::general_purpose::STANDARD};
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
        #[serde(default)]
        blob: Option<PathBuf>,
        #[serde(default, rename = "customMetadata", alias = "custom_metadata")]
        custom_metadata: Map<String, Value>,
    },
    Part {
        #[serde(rename = "projectId")]
        project: String,
        #[serde(rename = "bucketId")]
        bucket: String,
        #[serde(rename = "fileId")]
        file: String,
        part: Map<String, Value>,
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
struct Object {
    bucket: &'static str,
    object_key: String,
    path: PathBuf,
    sha256: String,
    size: u64,
    mime_type: String,
    plaintext_size: u64,
    signature: String,
    encrypted: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    custom_metadata: BTreeMap<String, String>,
}

struct BlobDigests {
    sha256: String,
    md5: String,
    multipart_md5: String,
}

struct BucketRow {
    project: String,
    id: String,
    sequence: Option<u64>,
    generation: String,
    response: String,
}

struct FileRow {
    project: String,
    bucket: String,
    id: String,
    sequence: Option<u64>,
    object_key: String,
    response: String,
    preview_name: Option<String>,
    mime_type: String,
    signature: String,
    plaintext_size: u64,
    stored_size: u64,
    stored_sha256: String,
    encrypted: bool,
    custom_metadata: BTreeMap<String, String>,
    chunks_total: u64,
    blob: PathBuf,
}

struct PartRow {
    project: String,
    bucket: String,
    file: String,
    number: u64,
    length: u64,
    sha256: String,
    md5: String,
    etag: Option<String>,
}

struct TokenRow {
    project: String,
    id: String,
    sequence: Option<u64>,
    bucket: String,
    file: String,
    bucket_sequence: u64,
    file_sequence: u64,
    orphaned: bool,
    statement: String,
}

#[derive(Default)]
struct Rows {
    buckets: Vec<BucketRow>,
    files: Vec<FileRow>,
    parts: Vec<PartRow>,
    tokens: Vec<TokenRow>,
    resources: BTreeSet<(String, String, String)>,
    token_ids: BTreeSet<String>,
    part_keys: BTreeSet<(String, String, String, u64)>,
}

const CHUNK_SIZE: usize = 5 * 1024 * 1024;
const ENCRYPTION_SEGMENT: u64 = 65_536;
const ENCRYPTION_OVERHEAD: u64 = 28;
const ENCRYPTION_CIPHER: &str = "aes-256-gcm-segmented";
const ENCRYPTION_FIELDS: &[&str] = &["open-ssl-cipher", "open-ssl-key", "open-ssl-version"];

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
    let mut rows = Rows::default();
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
                if !valid_id(&project) || !rows.resources.insert((project.clone(), id.to_owned(), String::new())) {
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
                let generation = bucket_generation(&project, id)?;
                let response = serde_json::to_string(&bucket)?;
                reject_nul(&response).map_err(invalid)?;
                rows.buckets.push(BucketRow {
                    project,
                    id: id.to_owned(),
                    sequence,
                    generation,
                    response,
                });
            }
            Resource::File { project, mut file, blob, custom_metadata } => {
                let sequence = source_sequence(&file).map_err(invalid)?;
                let preview_name = file
                    .get("path")
                    .and_then(Value::as_str)
                    .and_then(|path| path.rsplit('/').next())
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned);
                if preview_name.as_deref().is_some_and(invalid_file_name) {
                    return Err(invalid("invalid historical preview path").into());
                }
                file.retain(|key, _| FILE_FIELDS.contains(&key.as_str()));
                let file_id = identifier(&file, "$id").ok_or_else(|| invalid("invalid file ID"))?;
                let bucket = identifier(&file, "bucketId").ok_or_else(|| invalid("invalid bucket ID"))?;
                if !valid_id(&project)
                    || !rows.resources.insert((project.clone(), bucket.to_owned(), file_id.to_owned()))
                {
                    return Err(invalid("invalid project or duplicate file").into());
                }
                validate_metadata(&file).map_err(invalid)?;
                let chunks_total = file["chunksTotal"]
                    .as_u64()
                    .filter(|total| *total > 0)
                    .ok_or_else(|| invalid("missing storage chunk count"))?;
                let chunks_uploaded = file["chunksUploaded"].as_u64().ok_or_else(|| invalid("missing chunk progress"))?;
                if chunks_total != chunks_uploaded {
                    return Err(invalid("incomplete upload or missing storage measurements").into());
                }
                let plaintext_size = file["sizeOriginal"].as_u64().ok_or_else(|| invalid("missing original size"))?;
                let actual_size = file["sizeActual"].as_u64().ok_or_else(|| invalid("missing stored size"))?;
                let mime_type = file["mimeType"]
                    .as_str()
                    .filter(|value| {
                        value.split_once('/').is_some_and(|(family, kind)| !family.is_empty() && !kind.is_empty())
                            && !value.bytes().any(|byte| byte < 32 || byte == 127)
                    })
                    .ok_or_else(|| invalid("invalid MIME type"))?;
                let signature = file["signature"]
                    .as_str()
                    .filter(|signature| !signature.is_empty())
                    .ok_or_else(|| invalid("missing historical signature"))?;
                signature_shape(signature, chunks_total).map_err(|error| format!("storage record {number}: {error}"))?;
                let encrypted = match file.get("encryption") {
                    None | Some(Value::Null) => false,
                    Some(Value::Bool(value)) => *value,
                    Some(_) => return Err(invalid("file encryption must be a boolean").into()),
                };
                let compression = file["compression"].as_str().unwrap_or("none");
                if compression != "none" && !compression.is_empty() {
                    return Err(invalid(
                        "compressed storage files must be exported as plaintext (compression=none); the port would not decompress an imported object",
                    )
                    .into());
                }
                if encrypted {
                    let expected = encrypted_size(plaintext_size)
                        .ok_or_else(|| invalid("encrypted size overflows the 64-bit size space"))?;
                    if actual_size != expected {
                        return Err(invalid(&format!(
                            "encrypted sizeActual {actual_size} does not match the segmented envelope size {expected} for {plaintext_size} plaintext bytes"
                        ))
                        .into());
                    }
                } else if actual_size != plaintext_size {
                    return Err(invalid("sizeActual does not match sizeOriginal for a plaintext object").into());
                }
                let custom_metadata = encryption_metadata(&custom_metadata, encrypted).map_err(|error| format!("storage record {number}: {error}"))?;
                let blob = blob.ok_or_else(|| invalid("missing local blob path"))?;
                let expected_size = if encrypted { actual_size } else { plaintext_size };
                let digests = verify_blob(&blob, expected_size)
                    .map_err(|error| format!("storage record {number}: failed to verify the local blob: {error}"))?;
                if !encrypted {
                    let expected = if chunks_total == 1 { &digests.md5 } else { &digests.multipart_md5 };
                    if !signature.eq_ignore_ascii_case(expected) {
                        return Err(invalid("historical signature does not match the plaintext blob").into());
                    }
                }
                let object_key = object_key(&project, bucket, file_id, &digests.sha256)?;
                let response = serde_json::to_string(&file)?;
                reject_nul(&response).map_err(invalid)?;
                let mime_type = mime_type.to_owned();
                let signature = signature.to_owned();
                rows.files.push(FileRow {
                    project,
                    bucket: bucket.to_owned(),
                    id: file_id.to_owned(),
                    sequence,
                    object_key,
                    response,
                    preview_name,
                    mime_type,
                    signature,
                    plaintext_size,
                    stored_size: expected_size,
                    stored_sha256: digests.sha256,
                    encrypted,
                    custom_metadata,
                    chunks_total,
                    blob,
                });
            }
            Resource::Part { project, bucket, file, part } => {
                let number = part
                    .get("number")
                    .and_then(Value::as_u64)
                    .filter(|number| (1..=10_000).contains(number))
                    .ok_or_else(|| invalid("part number must be between 1 and 10000"))?;
                let length = part
                    .get("length")
                    .and_then(Value::as_u64)
                    .filter(|length| *length > 0)
                    .ok_or_else(|| invalid("part length must be a positive whole number"))?;
                let sha256 = hex_digest(&part, "sha256", 64).map_err(|error| format!("storage record {number}: {error}"))?;
                let md5 = hex_digest(&part, "md5", 32).map_err(|error| format!("storage record {number}: {error}"))?;
                let etag = match part.get("etag") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(etag))
                        if !etag.is_empty()
                            && etag.len() <= 256
                            && !etag.bytes().any(|byte| byte < 32 || byte == 127) =>
                    {
                        Some(etag.clone())
                    }
                    Some(_) => return Err(invalid("part etag must be a non-empty string without control characters").into()),
                };
                if !valid_id(&project) || !valid_id(&bucket) || !valid_id(&file) {
                    return Err(invalid("invalid project, bucket or file ID for part").into());
                }
                if !rows.part_keys.insert((project.clone(), bucket.clone(), file.clone(), number)) {
                    return Err(invalid("duplicate multipart part number").into());
                }
                rows.parts.push(PartRow { project, bucket, file, number, length, sha256, md5, etag });
            }
            Resource::FileToken { project, token, orphaned } => {
                if !sql {
                    continue;
                }
                let id = identifier(&token, "$id").ok_or_else(|| invalid("invalid token ID"))?;
                let sequence = source_sequence(&token).map_err(invalid)?;
                if !valid_id(&project) || !rows.token_ids.insert(id.to_owned()) {
                    return Err(invalid("invalid project or ambiguous historical token ID").into());
                }
                let prepared = token_sql(&project, id, &token, orphaned)
                    .map_err(|error| format!("storage record {number}: {error}"))?;
                rows.tokens.push(TokenRow {
                    project,
                    id: id.to_owned(),
                    sequence,
                    bucket: prepared.bucket,
                    file: prepared.file,
                    bucket_sequence: prepared.bucket_sequence,
                    file_sequence: prepared.file_sequence,
                    orphaned,
                    statement: prepared.statement,
                });
            }
        }
    }
    rows.validate_parts()?;
    rows.validate_tokens()?;
    if sql {
        rows.write_sql(&mut output)?;
    } else {
        rows.write_objects(&mut output)?;
    }
    output.flush()?;
    Ok(())
}

struct PreparedToken {
    bucket: String,
    file: String,
    bucket_sequence: u64,
    file_sequence: u64,
    statement: String,
}

impl Rows {
    fn validate_parts(&self) -> Result<()> {
        let files: BTreeMap<(&str, &str, &str), &FileRow> = self
            .files
            .iter()
            .map(|file| ((file.project.as_str(), file.bucket.as_str(), file.id.as_str()), file))
            .collect();
        let mut grouped: BTreeMap<(&str, &str, &str), Vec<&PartRow>> = BTreeMap::new();
        for part in &self.parts {
            grouped
                .entry((part.project.as_str(), part.bucket.as_str(), part.file.as_str()))
                .or_default()
                .push(part);
        }
        for ((project, bucket, file), parts) in grouped {
            let Some(row) = files.get(&(project, bucket, file)) else { continue };
            if parts.len() as u64 != row.chunks_total {
                return Err(format!(
                    "storage part set for {project}/{bucket}/{file}: {} part(s) do not cover all {} chunks",
                    parts.len(),
                    row.chunks_total
                )
                .into());
            }
            let mut numbers = parts.iter().map(|part| part.number).collect::<Vec<_>>();
            numbers.sort_unstable();
            if numbers != (1..=row.chunks_total).collect::<Vec<_>>() {
                return Err(format!(
                    "storage part set for {project}/{bucket}/{file}: part numbers must be contiguous from 1 to {}",
                    row.chunks_total
                )
                .into());
            }
            let mut total = 0u64;
            for part in &parts {
                total = total
                    .checked_add(part.length)
                    .ok_or("storage part lengths overflow the 64-bit size space")?;
            }
            if total != row.plaintext_size {
                return Err(format!(
                    "storage part set for {project}/{bucket}/{file}: part lengths sum to {total} but the file declares {} plaintext bytes",
                    row.plaintext_size
                )
                .into());
            }
        }
        Ok(())
    }

    fn validate_tokens(&self) -> Result<()> {
        if self.tokens.is_empty() {
            return Ok(());
        }
        let buckets: BTreeMap<(&str, &str), Option<u64>> = self
            .buckets
            .iter()
            .map(|bucket| ((bucket.project.as_str(), bucket.id.as_str()), bucket.sequence))
            .collect();
        let files: BTreeMap<(&str, &str, &str), Option<u64>> = self
            .files
            .iter()
            .map(|file| ((file.project.as_str(), file.bucket.as_str(), file.id.as_str()), file.sequence))
            .collect();
        for token in &self.tokens {
            if token.orphaned {
                continue;
            }
            if let Some(sequence) = buckets.get(&(token.project.as_str(), token.bucket.as_str())) {
                if *sequence != Some(token.bucket_sequence) {
                    return Err(format!(
                        "storage token {}: bucket sequence {} does not match the imported bucket's {:?}",
                        token.id, token.bucket_sequence, sequence
                    )
                    .into());
                }
            }
            if let Some(sequence) = files.get(&(token.project.as_str(), token.bucket.as_str(), token.file.as_str())) {
                if *sequence != Some(token.file_sequence) {
                    return Err(format!(
                        "storage token {}: file sequence {} does not match the imported file's {:?}",
                        token.id, token.file_sequence, sequence
                    )
                    .into());
                }
            }
        }
        Ok(())
    }

    fn write_sql(mut self, output: &mut impl Write) -> Result<()> {
        self.buckets.sort_by(|left, right| {
            (&left.project, left.sequence.is_none(), left.sequence, &left.id)
                .cmp(&(&right.project, right.sequence.is_none(), right.sequence, &right.id))
        });
        self.files.sort_by(|left, right| {
            (&left.project, left.sequence.is_none(), left.sequence, &left.bucket, &left.id).cmp(&(
                &right.project,
                right.sequence.is_none(),
                right.sequence,
                &right.bucket,
                &right.id,
            ))
        });
        self.parts.sort_by(|left, right| {
            (&left.project, &left.bucket, &left.file, left.number).cmp(&(
                &right.project,
                &right.bucket,
                &right.file,
                right.number,
            ))
        });
        self.tokens.sort_by(|left, right| {
            (&left.project, left.sequence.is_none(), left.sequence, &left.id)
                .cmp(&(&right.project, right.sequence.is_none(), right.sequence, &right.id))
        });

        for bucket in &self.buckets {
            let project = literal(&bucket.project);
            let id = literal(&bucket.id);
            let generation = literal(&bucket.generation);
            let sequence = nullable_number(bucket.sequence);
            let response = literal(&bucket.response);
            writeln!(
                output,
                "INSERT INTO platform_storage_buckets (project_id, id, generation, source_sequence, response)
                 VALUES ({project}, {id}, {generation}, {sequence}, {response}) ON CONFLICT(project_id, id) DO UPDATE SET
                     source_sequence = excluded.source_sequence, response = excluded.response;"
            )?;
        }
        for file in &self.files {
            let project = literal(&file.project);
            let bucket = literal(&file.bucket);
            let file_id = literal(&file.id);
            let key = literal(&file.object_key);
            let sequence = nullable_number(file.sequence);
            let preview_name = file.preview_name.as_deref().map_or_else(|| "NULL".to_owned(), literal);
            let mime = literal(&file.mime_type);
            let multipart = u8::from(file.chunks_total > 1);
            let envelope = if file.encrypted {
                literal(&serde_json::to_string(&file.custom_metadata)?)
            } else {
                "''".to_owned()
            };
            let response = literal(&file.response);
            writeln!(
                output,
                "INSERT INTO platform_storage_files (project_id, bucket_id, bucket_generation, id, object_key, state,
                                                      reserved_until_ms, multipart, upload_mime, encryption_envelope,
                                                      source_sequence, preview_name, response)
                 VALUES ({project}, {bucket}, (SELECT generation FROM platform_storage_buckets WHERE project_id = {project} AND id = {bucket}),
                         {file_id}, {key}, 'ready', 0, {multipart}, {mime}, {envelope}, {sequence}, {preview_name}, {response})
                 ON CONFLICT(project_id, bucket_id, id) DO UPDATE SET
                     object_key = excluded.object_key, state = excluded.state, reserved_until_ms = 0,
                     multipart = excluded.multipart, upload_mime = excluded.upload_mime,
                     encryption_envelope = excluded.encryption_envelope, source_sequence = excluded.source_sequence,
                     preview_name = excluded.preview_name, response = excluded.response;"
            )?;
        }
        for part in &self.parts {
            let project = literal(&part.project);
            let bucket = literal(&part.bucket);
            let file = literal(&part.file);
            let sha256 = literal(&part.sha256);
            let md5 = literal(&part.md5);
            let etag = part.etag.as_deref().map_or_else(|| "NULL".to_owned(), literal);
            writeln!(
                output,
                "INSERT INTO platform_storage_parts (object_key, number, length, sha256, md5, etag)
                 VALUES ((SELECT object_key FROM platform_storage_files WHERE project_id = {project} AND bucket_id = {bucket} AND id = {file}),
                         {}, {}, {sha256}, {md5}, {etag})
                 ON CONFLICT(object_key, number) DO UPDATE SET length = excluded.length, sha256 = excluded.sha256,
                     md5 = excluded.md5, etag = excluded.etag;",
                part.number, part.length
            )?;
        }
        for token in &self.tokens {
            writeln!(output, "{}", token.statement)?;
        }
        Ok(())
    }

    fn write_objects(mut self, output: &mut impl Write) -> Result<()> {
        self.files.sort_by(|left, right| left.object_key.cmp(&right.object_key));
        for file in &self.files {
            write_record(
                output,
                &Object {
                    bucket: "FILES",
                    object_key: file.object_key.clone(),
                    path: file.blob.clone(),
                    sha256: file.stored_sha256.clone(),
                    size: file.stored_size,
                    mime_type: file.mime_type.clone(),
                    plaintext_size: file.plaintext_size,
                    signature: file.signature.clone(),
                    encrypted: file.encrypted,
                    custom_metadata: file.custom_metadata.clone(),
                },
            )?;
        }
        Ok(())
    }
}

fn token_sql(project: &str, id: &str, token: &Map<String, Value>, orphaned: bool) -> Result<PreparedToken> {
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
    let bucket_sequence = bucket_sequence.parse::<u64>()?;
    let file_sequence = file_sequence.parse::<u64>()?;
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
    let expiry = field_time("expire")?.filter(|(_, timestamp)| *timestamp >= 0);
    let accessed = field_time("accessedAt")?.filter(|(_, timestamp)| *timestamp >= 0);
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
    let project_literal = literal(project);
    let id_literal = literal(id);
    let bucket_literal = literal(bucket);
    let file_literal = literal(file);
    let internal_literal = literal(internal);
    let bucket_sequence_literal = bucket_sequence.to_string();
    let file_sequence_literal = file_sequence.to_string();
    let sequence = nullable_number(source_sequence(token).map_err(|_| "invalid token sequence")?);
    let object = if orphaned {
        "NULL".to_owned()
    } else {
        format!(
            "COALESCE((SELECT f.object_key FROM platform_storage_files f JOIN platform_storage_buckets b
              ON f.project_id = b.project_id AND f.bucket_id = b.id AND f.bucket_generation = b.generation
              WHERE f.project_id = {project_literal} AND f.bucket_id = {bucket_literal} AND f.id = {file_literal}
                AND b.source_sequence = {bucket_sequence_literal} AND f.source_sequence = {file_sequence_literal}),
              (SELECT '' FROM platform_projects WHERE id = {project_literal}))"
        )
    };
    Ok(PreparedToken {
        bucket: bucket.to_owned(),
        file: file.to_owned(),
        bucket_sequence,
        file_sequence,
        statement: format!(
            "INSERT INTO platform_file_tokens (project_id, id, bucket_id, file_id, object_key, resource_internal_id,
                    issued_at, expires_at_ms, accessed_at_ms, legacy, source_sequence, response)
                VALUES ({project_literal}, {id_literal}, {bucket_literal}, {file_literal}, {object}, {internal_literal},
                        {issued_at}, {expiry}, {accessed}, 1, {sequence}, {response})
                ON CONFLICT(project_id, id) DO UPDATE SET
                    object_key = excluded.object_key, expires_at_ms = excluded.expires_at_ms,
                    accessed_at_ms = excluded.accessed_at_ms, source_sequence = excluded.source_sequence,
                    response = excluded.response,
                    resource_internal_id = CASE WHEN platform_file_tokens.legacy = 1
                      AND platform_file_tokens.resource_internal_id = excluded.resource_internal_id
                      AND platform_file_tokens.bucket_id = excluded.bucket_id AND platform_file_tokens.file_id = excluded.file_id
                      AND platform_file_tokens.issued_at = excluded.issued_at THEN excluded.resource_internal_id END;"
        ),
    })
}

fn bucket_generation(project: &str, id: &str) -> Result<String> {
    Ok(format!("imported-{:x}", Sha256::digest(serde_json::to_vec(&(project, id))?)))
}

fn object_key(project: &str, bucket: &str, file: &str, sha256: &str) -> Result<String> {
    let key = Sha256::digest(serde_json::to_vec(&(project, bucket, file, sha256))?);
    Ok(format!("fullboard/imports/{key:x}"))
}

fn source_sequence(resource: &Map<String, Value>) -> std::result::Result<Option<u64>, &'static str> {
    match resource.get("$sequence") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if !value.is_empty() && valid_sequence(value) => Ok(value.parse().ok()),
        Some(Value::Number(value)) => value.as_u64().filter(|sequence| *sequence > 0).map(Some).ok_or("invalid storage resource sequence"),
        _ => Err("invalid storage resource sequence"),
    }
}

fn valid_sequence(value: &str) -> bool {
    value.parse::<u64>().is_ok_and(|number| number > 0 && number.to_string() == value)
}

fn nullable_number(value: Option<u64>) -> String {
    value.map_or_else(|| "NULL".to_owned(), |value| value.to_string())
}

fn nullable_text(value: Option<&str>) -> String {
    value.map_or_else(|| "NULL".to_owned(), literal)
}

fn validate_metadata(metadata: &Map<String, Value>) -> std::result::Result<(), &'static str> {
    if !["$createdAt", "$updatedAt", "name"].iter().all(|field| metadata.get(*field).is_some_and(Value::is_string)) {
        return Err("incomplete metadata");
    }
    if !metadata.get("$permissions").and_then(Value::as_array).is_some_and(|values| values.iter().all(Value::is_string)) {
        return Err("invalid permissions");
    }
    if ["$createdAt", "$updatedAt", "name"].iter().any(|field| {
        metadata.get(*field).and_then(Value::as_str).is_some_and(|value| value.contains('\0'))
    }) {
        return Err("metadata contains a NUL byte");
    }
    Ok(())
}

fn reject_nul(value: &str) -> std::result::Result<(), &'static str> {
    if value.contains('\0') { Err("metadata contains a NUL byte") } else { Ok(()) }
}

fn identifier<'a>(value: &'a Map<String, Value>, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str).filter(|id| valid_id(id))
}

fn valid_id(id: &str) -> bool {
    id.len() <= 36
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

fn invalid_file_name(name: &str) -> bool {
    name.bytes().any(|byte| byte < 32 || byte == 127 || byte == b'\\')
}

fn is_md5(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn hex_digest(map: &Map<String, Value>, field: &str, length: usize) -> std::result::Result<String, String> {
    map.get(field)
        .and_then(Value::as_str)
        .filter(|value| value.len() == length && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| format!("{field} must be {length} hexadecimal characters"))
}

fn signature_shape(signature: &str, chunks: u64) -> std::result::Result<(), String> {
    if chunks == 1 && is_md5(signature) {
        return Ok(());
    }
    if chunks > 1
        && signature.split_once('-').is_some_and(|(hash, count)| {
            is_md5(hash) && count.parse::<u64>().is_ok_and(|count| count == chunks)
        })
    {
        return Ok(());
    }
    Err(format!(
        "historical signature must be an MD5 digest for one chunk or an <md5>-<parts> multipart digest naming all {chunks} chunks"
    ))
}

fn encrypted_size(size: u64) -> Option<u64> {
    let segments = size.div_ceil(ENCRYPTION_SEGMENT).max(1);
    size.checked_add(segments.checked_mul(ENCRYPTION_OVERHEAD)?)
}

fn encryption_metadata(
    raw: &Map<String, Value>,
    encrypted: bool,
) -> std::result::Result<BTreeMap<String, String>, String> {
    let mut metadata = BTreeMap::new();
    for (key, value) in raw {
        let Value::String(value) = value else {
            return Err(format!("custom metadata {key} must be a string"));
        };
        if key.is_empty()
            || key.len() > 128
            || key.bytes().any(|byte| byte < 32 || byte == 127 || byte.is_ascii_uppercase())
        {
            return Err("custom metadata keys must be lowercase ASCII without control characters".to_owned());
        }
        if value.len() > 1024 || value.bytes().any(|byte| byte < 32 || byte == 127) {
            return Err(format!("custom metadata {key} is not a valid header value"));
        }
        metadata.insert(key.clone(), value.clone());
    }
    let envelope = ENCRYPTION_FIELDS.iter().any(|field| metadata.contains_key(*field));
    if encrypted {
        if metadata.get("open-ssl-cipher").map(String::as_str) != Some(ENCRYPTION_CIPHER) {
            return Err(format!(
                "encrypted file must carry open-ssl-cipher={ENCRYPTION_CIPHER}; plaintext is not importable for an encrypted file"
            ));
        }
        let version = metadata.get("open-ssl-version").ok_or("encrypted file is missing open-ssl-version")?;
        if version.parse::<u32>().is_err() || version.parse::<u32>() == Ok(0) {
            return Err("open-ssl-version must be a positive whole number".to_owned());
        }
        let wrapped = metadata.get("open-ssl-key").ok_or("encrypted file is missing open-ssl-key")?;
        let length = STANDARD.decode(wrapped).map_err(|_| "open-ssl-key is not base64")?.len();
        if length != 12 + 32 + 16 {
            return Err("open-ssl-key must wrap a 32-byte file key (60 bytes with nonce and tag)".to_owned());
        }
    } else if envelope {
        return Err(
            "plaintext object carries open-ssl encryption metadata; the port would try to decrypt plaintext and fail closed"
                .to_owned(),
        );
    }
    Ok(metadata)
}

fn verify_blob(path: &Path, expected: u64) -> Result<BlobDigests> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() || meta.len() != expected {
        return Err("expected a regular file with the exported size".into());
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
// ---------------------------------------------------------------------------
// Media object manifests: avatars-objects and videos-objects
// ---------------------------------------------------------------------------
//
// Both commands are prepare-only emitters: they read the JSONL rows that the
// matching SQL importer consumes, open every blob once, and write an R2 upload
// plan (`objects.jsonl`) plus deterministic coverage. They never talk to R2 and
// never emit SQL, so bytes always precede the rows that address them.
//
// The only object metadata they accept is the HTTP content type. An input that
// tries to carry R2 custom metadata, cache headers or the reference encryption
// envelope (`open-ssl-*`) is refused before a bundle is written: copying the
// envelope would make the port try to decrypt plaintext, and echoing the key
// would leak a secret into the manifest.

const MAX_AVATAR_BYTES: u64 = 5 * 1024 * 1024;
const MAX_MEDIA_BYTES: u64 = 5 * 1024 * 1024 * 1024;
const MAX_MEDIA_KEY: usize = 1024;

const AVATAR_MIME_TYPES: &[&str] = &["image/png", "image/jpeg", "image/webp"];
const RENDITION_SEGMENT_MIME_TYPES: &[&str] = &["video/mp2t", "video/iso.segment", "video/mp4"];
const TIMELINE_IMAGE_MIME_TYPES: &[&str] = &["image/jpeg", "image/png", "image/webp"];
const VIDEO_OUTPUTS: &[&str] = &["hls", "dash", "cmaf"];
const RENDITION_STATUSES: &[&str] = &["pending", "started", "ended", "ready", "error", "aborted"];
const CAPTION_STATUSES: &[&str] = &["pending", "started", "ready", "error", "aborted"];
const FORBIDDEN_METADATA: &[&str] = &[
    "custommetadata",
    "custom_metadata",
    "cachecontrol",
    "contentdisposition",
    "open-ssl-key",
    "open-ssl-cipher",
    "open-ssl-version",
    "presignedurl",
    "presigned_url",
];

/// A media command failure with the exit code the CLI contract requires: `2`
/// for an invalid invocation or malformed input, `1` for a rejected object
/// whose diagnostic bundle was written.
#[derive(Debug)]
pub struct MediaFailure {
    code: i32,
    message: String,
}

impl MediaFailure {
    pub fn code(&self) -> i32 {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for MediaFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for MediaFailure {}

fn malformed<T>(message: impl Into<String>) -> Result<T> {
    Err(MediaFailure { code: 2, message: message.into() }.into())
}

fn rejected_bundle<T>(message: impl Into<String>) -> Result<T> {
    Err(MediaFailure { code: 1, message: message.into() }.into())
}

#[derive(Serialize, Clone)]
struct MediaObject {
    object_key: String,
    path: String,
    sha256: String,
    size: u64,
    mime_type: String,
    bucket: &'static str,
    family: &'static str,
    project_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    video_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    row_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    photo_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    row_updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    row_revision: Option<i64>,
}

#[derive(Serialize)]
struct Coverage {
    version: u32,
    command: &'static str,
    objects: usize,
    bytes: u64,
    families: BTreeMap<String, usize>,
    rows: BTreeMap<String, usize>,
    missing: Vec<CoverageRow>,
    extra: Vec<CoverageRow>,
    rejected: usize,
    warnings: Vec<String>,
}

#[derive(Serialize, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CoverageRow {
    family: String,
    #[serde(rename = "projectId")]
    project: String,
    #[serde(rename = "videoId", skip_serializing_if = "Option::is_none")]
    video: Option<String>,
    #[serde(rename = "rowId")]
    row: String,
}

impl CoverageRow {
    fn new(family: &str, project: &str, video: Option<&str>, row: &str) -> Self {
        Self {
            family: family.to_owned(),
            project: project.to_owned(),
            video: video.map(str::to_owned),
            row: row.to_owned(),
        }
    }
}

#[derive(Serialize)]
struct Rejection {
    record: usize,
    reason: String,
    line: String,
}

#[derive(Serialize)]
struct Bundle {
    #[serde(rename = "objects.jsonl")]
    objects_jsonl: String,
    #[serde(rename = "coverage.json")]
    coverage_json: String,
    objects: usize,
    bytes: u64,
    objects_digest: String,
}

struct MediaBundle {
    command: &'static str,
    objects: Vec<MediaObject>,
    rows: BTreeMap<String, usize>,
    missing: Vec<CoverageRow>,
    warnings: Vec<String>,
    rejected: Vec<Rejection>,
}

impl MediaBundle {
    fn new(command: &'static str) -> Self {
        Self {
            command,
            objects: Vec::new(),
            rows: BTreeMap::new(),
            missing: Vec::new(),
            warnings: Vec::new(),
            rejected: Vec::new(),
        }
    }

    fn reject(&mut self, record: usize, reason: impl Into<String>, line: &str) {
        self.rejected.push(Rejection { record, reason: reason.into(), line: line.to_owned() });
    }

    fn write(mut self, output: &Path) -> Result<()> {
        self.objects.sort_by(|left, right| left.object_key.cmp(&right.object_key));
        self.missing.sort();
        self.missing.dedup();
        self.warnings.sort();
        self.warnings.dedup();
        let clean = self.rejected.is_empty() && self.missing.is_empty();
        let parent = output.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        let staged = tempfile::Builder::new().prefix(".fullboard-media-").tempdir_in(parent)?;
        let lines = self
            .objects
            .iter()
            .map(|object| serde_json::to_string(object))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let objects_body = if lines.is_empty() { String::new() } else { format!("{}\n", lines.join("\n")) };
        fs::write(staged.path().join("objects.jsonl"), &objects_body)?;
        let bytes = self.objects.iter().map(|object| object.size).sum();
        let families = self.objects.iter().fold(BTreeMap::new(), |mut families, object| {
            *families.entry(object.family.to_owned()).or_insert(0) += 1;
            families
        });
        let coverage = Coverage {
            version: 1,
            command: self.command,
            objects: self.objects.len(),
            bytes,
            families,
            rows: self.rows.clone(),
            missing: self.missing.clone(),
            extra: Vec::new(),
            rejected: self.rejected.len(),
            warnings: self.warnings.clone(),
        };
        let coverage_body = serde_json::to_vec_pretty(&coverage)?;
        fs::write(staged.path().join("coverage.json"), &coverage_body)?;
        let mut rejected_body = String::new();
        for rejection in &self.rejected {
            rejected_body.push_str(&serde_json::to_string(rejection)?);
            rejected_body.push('\n');
        }
        fs::write(staged.path().join("rejected.jsonl"), rejected_body)?;
        if clean {
            let bundle = Bundle {
                objects_jsonl: sha256_hex(objects_body.as_bytes()),
                coverage_json: sha256_hex(&coverage_body),
                objects: self.objects.len(),
                bytes,
                objects_digest: sha256_hex(lines.join("\n").as_bytes()),
            };
            fs::write(staged.path().join("bundle.json"), serde_json::to_vec_pretty(&bundle)?)?;
        }
        fs::rename(staged.path(), output)?;
        if clean {
            Ok(())
        } else {
            rejected_bundle(format!(
                "{}: {} rejected record(s) and {} missing object(s); see {}",
                self.command,
                self.rejected.len(),
                self.missing.len(),
                output.display()
            ))
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn media_root(root: &str) -> Result<PathBuf> {
    let root = fs::canonicalize(root).map_err(|error| MediaFailure {
        code: 2,
        message: format!("media blob root {root} is not readable: {error}"),
    })?;
    if !root.is_dir() {
        return malformed(format!("media blob root {} is not a directory", root.display()));
    }
    Ok(root)
}

fn check_output_outside(root: &Path, output: &Path) -> Result<()> {
    let parent = output.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    if let Ok(parent) = fs::canonicalize(parent)
        && parent.starts_with(root)
    {
        return malformed("media output must be outside the blob root");
    }
    Ok(())
}

fn read_manifest(path: &str, label: &str) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) => malformed(format!("cannot read the {label} manifest {path}: {error}")),
    }
}

fn forbidden_metadata(value: &Value) -> Option<String> {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                let normalized = key.to_ascii_lowercase().replace('_', "-");
                if FORBIDDEN_METADATA.contains(&key.to_ascii_lowercase().as_str())
                    || FORBIDDEN_METADATA.contains(&normalized.as_str())
                {
                    return Some(key.clone());
                }
                if let Some(found) = forbidden_metadata(value) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(values) => values.iter().find_map(forbidden_metadata),
        _ => None,
    }
}

fn reject_secret_metadata(kind: &str, record: usize, value: &Value) -> Result<()> {
    match forbidden_metadata(value) {
        Some(field) => malformed(format!(
            "{kind} record {record}: field {field} carries plaintext object metadata; media imports accept the HTTP content type only"
        )),
        None => Ok(()),
    }
}

fn media_text(map: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| map.get(*key).and_then(Value::as_str).map(str::to_owned))
}

fn media_text_value(map: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| map.get(*key).filter(|value| !value.is_null()).and_then(Value::as_str).map(str::to_owned))
}

fn media_integer_value(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => {
            number.as_i64().or_else(|| number.as_u64().and_then(|value| i64::try_from(value).ok())).or_else(|| {
                number.as_f64().filter(|value| value.is_finite() && value.fract() == 0.0).map(|value| value as i64)
            })
        }
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

fn media_integer(map: &Map<String, Value>, keys: &[&str]) -> Option<i64> {
    keys.iter().find_map(|key| map.get(*key).filter(|value| !value.is_null()).and_then(media_integer_value))
}

fn media_boolean(map: &Map<String, Value>, keys: &[&str], default: bool) -> Option<bool> {
    match keys.iter().find_map(|key| map.get(*key).filter(|value| !value.is_null())) {
        None => Some(default),
        Some(Value::Bool(value)) => Some(*value),
        Some(Value::Number(value)) if value.as_i64() == Some(0) => Some(false),
        Some(Value::Number(value)) if value.as_i64() == Some(1) => Some(true),
        Some(_) => None,
    }
}

fn media_manifest_object(raw: &str, kind: &str, record: usize) -> Result<Map<String, Value>> {
    match serde_json::from_str(raw) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => malformed(format!("{kind} record {record}: expected a JSON object")),
        Err(error) => malformed(format!("{kind} record {record}: invalid JSON at column {}", error.column())),
    }
}

fn manifest_error<T>(kind: &str, record: usize, reason: impl fmt::Display) -> Result<T> {
    malformed(format!("{kind} record {record}: {reason}"))
}

fn take_media_project(map: &mut Map<String, Value>, kind: &str, record: usize) -> Result<String> {
    match map.remove("projectId") {
        Some(Value::String(project)) if valid_id(&project) => Ok(project),
        Some(Value::String(project)) if !project.is_empty() && !project.contains('\0') => {
            manifest_error(kind, record, "projectId is not a valid object key segment")
        }
        _ => manifest_error(kind, record, "projectId must be a non-empty project identifier"),
    }
}

fn take_media_object(
    map: &mut Map<String, Value>,
    key: &str,
    kind: &str,
    record: usize,
) -> Result<Option<Map<String, Value>>> {
    match map.remove(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(document)) => Ok(Some(document)),
        Some(_) => manifest_error(kind, record, format_args!("{key} must be an object")),
    }
}

fn take_media_objects(
    map: &mut Map<String, Value>,
    key: &str,
    kind: &str,
    record: usize,
) -> Result<Vec<Map<String, Value>>> {
    match map.remove(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(values)) => values
            .into_iter()
            .enumerate()
            .map(|(index, value)| match value {
                Value::Object(document) => Ok(document),
                _ => manifest_error(kind, record, format_args!("{key}[{index}] must be an object")),
            })
            .collect(),
        Some(_) => manifest_error(kind, record, format_args!("{key} must be an array")),
    }
}

fn media_required_text(
    map: &Map<String, Value>,
    keys: &[&str],
    kind: &str,
    record: usize,
    label: &str,
) -> Result<String> {
    match media_text_value(map, keys) {
        Some(value) if !value.is_empty() => Ok(value),
        Some(_) => manifest_error(kind, record, format_args!("{label} must not be empty")),
        None => manifest_error(kind, record, format_args!("{label} is required")),
    }
}

fn media_timestamp(
    map: &Map<String, Value>,
    keys: &[&str],
    kind: &str,
    record: usize,
    label: &str,
    required: bool,
) -> Result<Option<String>> {
    match media_text_value(map, keys) {
        Some(value) if !value.is_empty() => {
            timestamp(&value).map_err(|_| MediaFailure {
                code: 2,
                message: format!("{kind} record {record}: invalid {label} timestamp"),
            })?;
            Ok(Some(value))
        }
        Some(_) if required => manifest_error(kind, record, format_args!("{label} must not be empty")),
        Some(_) => Ok(None),
        None if required => manifest_error(kind, record, format_args!("{label} is required")),
        None => Ok(None),
    }
}

fn media_times(map: &Map<String, Value>, kind: &str, record: usize) -> Result<(String, String)> {
    let created = media_timestamp(map, &["$createdAt", "createdAt"], kind, record, "creation", true)?
        .expect("required timestamp");
    let updated = media_timestamp(map, &["$updatedAt", "updatedAt"], kind, record, "update", false)?
        .unwrap_or_else(|| created.clone());
    Ok((created, updated))
}

fn valid_object_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_MEDIA_KEY
        && key.split('/').all(|segment| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && !segment.bytes().any(|byte| byte < 32 || byte == 127)
        })
}

fn valid_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.bytes().any(|byte| byte < 32 || byte == 127)
}

struct BlobFacts {
    sha256: String,
    size: u64,
    head: [u8; 16],
    head_len: usize,
}

fn digest_blob(path: &Path, label: &str, limit: u64) -> std::result::Result<BlobFacts, String> {
    let mut file = File::open(path).map_err(|error| format!("cannot open blob {label}: {error}"))?;
    let meta = file.metadata().map_err(|error| format!("cannot stat blob {label}: {error}"))?;
    if !meta.is_file() {
        return Err(format!("blob {label} is not a regular file"));
    }
    if meta.len() > limit {
        return Err(format!("blob {label} exceeds the {limit}-byte object limit"));
    }
    let mut hasher = Sha256::new();
    let mut head = [0u8; 16];
    let mut head_len = 0;
    let mut size = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| format!("cannot read blob {label}: {error}"))?;
        if read == 0 {
            break;
        }
        if head_len < head.len() {
            let copy = (head.len() - head_len).min(read);
            head[head_len..head_len + copy].copy_from_slice(&buffer[..copy]);
            head_len += copy;
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
        if size > limit {
            return Err(format!("blob {label} exceeds the {limit}-byte object limit"));
        }
    }
    Ok(BlobFacts { sha256: format!("{:x}", hasher.finalize()), size, head, head_len })
}

fn blob_under(root: &Path, relative: &str, limit: u64) -> std::result::Result<BlobFacts, String> {
    if relative.is_empty() || relative.starts_with('/') || relative.contains('\\') {
        return Err(format!("blob path {relative:?} must be a relative path under the blob root"));
    }
    if relative.bytes().any(|byte| byte < 32 || byte == 127) {
        return Err(format!("blob path {relative:?} contains a control character"));
    }
    if !relative.split('/').all(|segment| !segment.is_empty() && segment != "." && segment != "..") {
        return Err(format!("blob path {relative:?} must not contain empty, . or .. segments"));
    }
    let path = root.join(relative);
    let canonical = fs::canonicalize(&path).map_err(|_| format!("blob {relative} is missing under the blob root"))?;
    if !canonical.starts_with(root) {
        return Err(format!("blob {relative} resolves outside the blob root"));
    }
    digest_blob(&canonical, relative, limit)
}

fn avatar_image_mime(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

struct AvatarInput {
    kind: &'static str,
    project: String,
    owner: String,
    photo: String,
    mime: String,
    size: u64,
    updated_at: String,
    blob: String,
}

fn avatar_input(map: Map<String, Value>) -> std::result::Result<(AvatarInput, Vec<String>), String> {
    let project = match map.get("projectId") {
        Some(Value::String(project)) if valid_id(project) => project.clone(),
        Some(Value::String(project)) if !project.is_empty() && !project.contains('\0') => {
            return Err("projectId is not a valid object key segment".to_owned());
        }
        _ => return Err("projectId must be a non-empty project identifier".to_owned()),
    };
    let mut kind = media_text(&map, &["kind", "ownerKind"]);
    let document = if map.contains_key("photo") {
        match map.get("photo") {
            Some(Value::Object(document)) => document.clone(),
            _ => return Err("photo must be an object".to_owned()),
        }
    } else if let Some(Value::Object(document)) = map.get("user") {
        kind = Some("user".to_owned());
        document.clone()
    } else if let Some(Value::Object(document)) = map.get("team") {
        kind = Some("team".to_owned());
        document.clone()
    } else {
        return Err("expected photo, user or team".to_owned());
    };
    let kind = match kind.as_deref() {
        Some("user") => "user",
        Some("team") => "team",
        Some(_) => return Err("kind must be user or team".to_owned()),
        None => return Err("kind is required".to_owned()),
    };
    let owner = media_text(&document, &["ownerId", "userId", "teamId", "$id", "id"])
        .filter(|value| valid_id(value))
        .ok_or_else(|| "ownerId must be a valid identifier".to_owned())?;
    let photo = media_text(&document, &["photoId"])
        .filter(|value| valid_id(value))
        .ok_or_else(|| "photoId must be a valid identifier".to_owned())?;
    let mime = media_text(&document, &["mimeType", "mime", "contentType", "photoMimeType"])
        .filter(|value| AVATAR_MIME_TYPES.contains(&value.as_str()))
        .ok_or_else(|| "mimeType must be image/png, image/jpeg or image/webp".to_owned())?;
    let size = media_integer(&document, &["size", "photoSize"]).ok_or_else(|| "size must be an integer".to_owned())?;
    let size = u64::try_from(size).map_err(|_| "size must not be negative".to_owned())?;
    if !(1..=MAX_AVATAR_BYTES).contains(&size) {
        return Err(format!("size must be between 1 and {MAX_AVATAR_BYTES} bytes"));
    }
    let updated_at = media_text(&document, &["updatedAt", "$updatedAt"])
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "updatedAt is required".to_owned())?;
    timestamp(&updated_at).map_err(|_| "updatedAt must be an RFC-3339 timestamp".to_owned())?;
    let blob = media_text(&document, &["path"])
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "photo.path is required; an avatar object cannot be imported without a blob path".to_owned())?;
    let mut warnings = Vec::new();
    if !(photo.len() == 20 && photo.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))) {
        warnings.push(format!(
            "avatar {kind} {owner}: photoId {photo} does not have the port's 20-hex identifier shape; the value is imported verbatim"
        ));
    }
    Ok((AvatarInput { kind, project, owner, photo, mime, size, updated_at, blob }, warnings))
}

pub fn avatars_objects(args: &[String]) -> Result<()> {
    let [input, root, output] = args else {
        return malformed("usage: fullboard-migration avatars-objects <avatars-jsonl> <blob-root> <output-dir>");
    };
    if Path::new(output).try_exists()? {
        return malformed("avatar object output directory already exists");
    }
    let blob_root = media_root(root)?;
    check_output_outside(&blob_root, Path::new(output))?;
    let text = read_manifest(input, "avatar")?;
    let mut bundle = MediaBundle::new("avatars-objects");
    let mut owners = BTreeSet::new();
    let mut photos = BTreeSet::new();
    let mut inputs = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let record = index + 1;
        if raw.trim().is_empty() {
            continue;
        }
        let map = media_manifest_object(raw, "avatar", record)?;
        reject_secret_metadata("avatar", record, &Value::Object(map.clone()))?;
        match avatar_input(map) {
            Ok((input, warnings)) => {
                if !owners.insert((input.kind, input.project.clone(), input.owner.clone())) {
                    return malformed(format!("avatar record {record}: duplicate avatar owner"));
                }
                if !photos.insert((input.project.clone(), input.kind, input.owner.clone(), input.photo.clone())) {
                    return malformed(format!("avatar record {record}: one owner names the same photoId twice"));
                }
                inputs.push((record, raw, input, warnings));
            }
            Err(reason) => bundle.reject(record, reason, raw),
        }
    }
    if inputs.is_empty() && bundle.rejected.is_empty() {
        return malformed("avatar manifest contains no records");
    }
    for (record, raw, input, warnings) in inputs {
        bundle.warnings.extend(warnings);
        let blob = match blob_under(&blob_root, &input.blob, MAX_AVATAR_BYTES) {
            Ok(blob) => blob,
            Err(reason) => {
                bundle.reject(record, reason, raw);
                continue;
            }
        };
        if blob.size != input.size {
            bundle.reject(
                record,
                format!("declared size {} does not match the blob's {} bytes", input.size, blob.size),
                raw,
            );
            continue;
        }
        let detected = avatar_image_mime(&blob.head[..blob.head_len]);
        match detected {
            Some(detected) if detected == input.mime => {}
            Some(detected) => {
                bundle.reject(
                    record,
                    format!("declared mimeType {} disagrees with the {detected} bytes", input.mime),
                    raw,
                );
                continue;
            }
            None => {
                bundle.reject(record, "the blob is not a PNG, JPEG or WebP image", raw);
                continue;
            }
        }
        let family = match input.kind {
            "user" => "avatarUser",
            _ => "avatarTeam",
        };
        let key = format!(
            "{}/avatars/{}/{}/{}",
            input.project,
            if input.kind == "user" { "users" } else { "teams" },
            input.owner,
            input.photo
        );
        if !valid_object_key(&key) {
            bundle.reject(record, format!("derived object key {key} is not a valid R2 key"), raw);
            continue;
        }
        bundle.objects.push(MediaObject {
            object_key: key,
            path: input.blob,
            sha256: blob.sha256,
            size: blob.size,
            mime_type: input.mime,
            bucket: "AVATARS",
            family,
            project_id: input.project,
            video_id: None,
            row_id: Some(input.owner.clone()),
            owner_id: Some(input.owner),
            stream_id: None,
            photo_id: Some(input.photo),
            row_updated_at: Some(input.updated_at),
            row_revision: None,
        });
    }
    let users = bundle.objects.iter().filter(|object| object.family == "avatarUser").count();
    let teams = bundle.objects.iter().filter(|object| object.family == "avatarTeam").count();
    bundle.rows.insert("users".to_owned(), users);
    bundle.rows.insert("teams".to_owned(), teams);
    bundle.write(Path::new(output))
}

// ---------------------------------------------------------------------------
// Videos: row catalog
// ---------------------------------------------------------------------------

struct VideoMeta {
    updated_at: String,
}

struct RenditionMeta {
    video_id: String,
    status: String,
    size: u64,
    streams: BTreeSet<i64>,
}

struct SegmentMeta {
    owner_id: String,
    stream_id: i64,
    is_init: bool,
    file_name: String,
    path: String,
}

struct CaptionMeta {
    video_id: String,
    status: String,
    revision: i64,
    updated_at: String,
    path: String,
    size: u64,
}

struct TimelineMeta {
    video_id: String,
    name: String,
    path: String,
    size: u64,
}

#[derive(Default)]
struct VideoCatalog {
    profiles: BTreeSet<(String, String)>,
    videos: BTreeMap<(String, String), VideoMeta>,
    renditions: BTreeMap<(String, String), RenditionMeta>,
    rendition_segments: BTreeMap<(String, String), SegmentMeta>,
    captions: BTreeMap<(String, String), CaptionMeta>,
    caption_segments: BTreeMap<(String, String), SegmentMeta>,
    timelines: BTreeMap<(String, String), TimelineMeta>,
}

fn media_enum(
    map: &Map<String, Value>,
    keys: &[&str],
    allowed: &[&str],
    default: Option<&str>,
    kind: &str,
    record: usize,
    label: &str,
) -> Result<String> {
    match media_text_value(map, keys) {
        Some(value) if allowed.contains(&value.as_str()) => Ok(value),
        Some(_) => manifest_error(kind, record, format_args!("{label} must be one of: {}", allowed.join(", "))),
        None => match default {
            Some(default) => Ok(default.to_owned()),
            None => manifest_error(kind, record, format_args!("{label} is required")),
        },
    }
}

fn media_streams(metadata: &Value) -> BTreeSet<i64> {
    metadata
        .get("hls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|stream| stream.get("id").and_then(media_integer_value))
        .collect()
}

fn read_video_catalog(input: &str) -> Result<VideoCatalog> {
    const KIND: &str = "videos manifest";
    let mut catalog = VideoCatalog::default();
    for (index, raw) in input.lines().enumerate() {
        let record = index + 1;
        if raw.trim().is_empty() {
            continue;
        }
        let mut wrapper = media_manifest_object(raw, KIND, record)?;
        reject_secret_metadata(KIND, record, &Value::Object(wrapper.clone()))?;
        let project = take_media_project(&mut wrapper, KIND, record)?;
        if let Some(profile) = take_media_object(&mut wrapper, "profile", KIND, record)? {
            let id = media_required_text(&profile, &["$id", "id"], KIND, record, "profile ID")?;
            if !valid_id(&id) {
                return manifest_error(KIND, record, "profile ID is not a valid identifier");
            }
            if !catalog.profiles.insert((project.clone(), id)) {
                return manifest_error(KIND, record, "duplicate profile ID in project");
            }
        }
        if let Some(video) = take_media_object(&mut wrapper, "video", KIND, record)? {
            let id = media_required_text(&video, &["$id", "id"], KIND, record, "video ID")?;
            if !valid_id(&id) {
                return manifest_error(KIND, record, "video ID is not a valid identifier");
            }
            let (_, updated_at) = media_times(&video, KIND, record)?;
            if catalog.videos.insert((project.clone(), id), VideoMeta { updated_at }).is_some() {
                return manifest_error(KIND, record, "duplicate video ID in project");
            }
        }
        for rendition in take_media_objects(&mut wrapper, "renditions", KIND, record)? {
            let id = media_required_text(&rendition, &["$id", "id"], KIND, record, "rendition ID")?;
            if !valid_id(&id) {
                return manifest_error(KIND, record, "rendition ID is not a valid identifier");
            }
            let video_id = media_required_text(&rendition, &["videoId"], KIND, record, "videoId")?;
            if !valid_id(&video_id) {
                return manifest_error(KIND, record, "rendition videoId is not a valid identifier");
            }
            let status =
                media_enum(&rendition, &["status"], RENDITION_STATUSES, Some("pending"), KIND, record, "status")?;
            let revision = media_integer(&rendition, &["revision", "$revision"]).unwrap_or(0);
            let size = media_integer(&rendition, &["size"]).unwrap_or(0);
            if revision < 0 || size < 0 {
                return manifest_error(KIND, record, "rendition revision and size must not be negative");
            }
            media_times(&rendition, KIND, record)?;
            let metadata = rendition.get("metadata").cloned().unwrap_or(Value::Null);
            let meta = RenditionMeta {
                video_id,
                status,
                size: u64::try_from(size).expect("non-negative size"),
                streams: media_streams(&metadata),
            };
            if catalog.renditions.insert((project.clone(), id), meta).is_some() {
                return manifest_error(KIND, record, "duplicate rendition ID in project");
            }
        }
        for segment in take_media_objects(&mut wrapper, "renditionSegments", KIND, record)? {
            let id = media_required_text(&segment, &["$id", "id"], KIND, record, "rendition segment ID")?;
            if !valid_id(&id) {
                return manifest_error(KIND, record, "rendition segment ID is not a valid identifier");
            }
            let owner_id = media_required_text(&segment, &["renditionId"], KIND, record, "renditionId")?;
            if !valid_id(&owner_id) {
                return manifest_error(KIND, record, "rendition segment renditionId is not a valid identifier");
            }
            let stream_id = media_integer(&segment, &["streamId"]).unwrap_or(0);
            if stream_id < 0 {
                return manifest_error(KIND, record, "streamId must not be negative");
            }
            let is_init = match media_boolean(&segment, &["isInit"], false) {
                Some(value) => value,
                None => return manifest_error(KIND, record, "isInit must be a boolean"),
            };
            let file_name = media_required_text(&segment, &["fileName"], KIND, record, "fileName")?;
            if !valid_file_name(&file_name) {
                return manifest_error(KIND, record, "fileName must be a single path segment");
            }
            let path = media_required_text(&segment, &["path"], KIND, record, "path")?;
            let meta = SegmentMeta { owner_id, stream_id, is_init, file_name, path };
            if catalog.rendition_segments.insert((project.clone(), id), meta).is_some() {
                return manifest_error(KIND, record, "duplicate rendition segment ID in project");
            }
        }
        for caption in take_media_objects(&mut wrapper, "captions", KIND, record)? {
            let id = media_required_text(&caption, &["$id", "id"], KIND, record, "caption ID")?;
            if !valid_id(&id) {
                return manifest_error(KIND, record, "caption ID is not a valid identifier");
            }
            let video_id = media_required_text(&caption, &["videoId"], KIND, record, "videoId")?;
            if !valid_id(&video_id) {
                return manifest_error(KIND, record, "caption videoId is not a valid identifier");
            }
            let status = media_enum(&caption, &["status"], CAPTION_STATUSES, Some("pending"), KIND, record, "status")?;
            let revision = media_integer(&caption, &["revision", "$revision"]).unwrap_or(0);
            let size = media_integer(&caption, &["size"]).unwrap_or(0);
            if revision < 0 || size < 0 {
                return manifest_error(KIND, record, "caption revision and size must not be negative");
            }
            let (_, updated_at) = media_times(&caption, KIND, record)?;
            let meta = CaptionMeta {
                video_id,
                status,
                revision,
                updated_at,
                path: media_text(&caption, &["path"]).unwrap_or_default(),
                size: u64::try_from(size).expect("non-negative size"),
            };
            if catalog.captions.insert((project.clone(), id), meta).is_some() {
                return manifest_error(KIND, record, "duplicate caption ID in project");
            }
        }
        for segment in take_media_objects(&mut wrapper, "captionSegments", KIND, record)? {
            let id = media_required_text(&segment, &["$id", "id"], KIND, record, "caption segment ID")?;
            if !valid_id(&id) {
                return manifest_error(KIND, record, "caption segment ID is not a valid identifier");
            }
            let owner_id = media_required_text(&segment, &["captionId"], KIND, record, "captionId")?;
            if !valid_id(&owner_id) {
                return manifest_error(KIND, record, "caption segment captionId is not a valid identifier");
            }
            let file_name = media_required_text(&segment, &["fileName"], KIND, record, "fileName")?;
            if !valid_file_name(&file_name) {
                return manifest_error(KIND, record, "fileName must be a single path segment");
            }
            let path = media_required_text(&segment, &["path"], KIND, record, "path")?;
            let meta = SegmentMeta { owner_id, stream_id: 0, is_init: false, file_name, path };
            if catalog.caption_segments.insert((project.clone(), id), meta).is_some() {
                return manifest_error(KIND, record, "duplicate caption segment ID in project");
            }
        }
        for timeline in take_media_objects(&mut wrapper, "timelines", KIND, record)? {
            let id = media_required_text(&timeline, &["$id", "id"], KIND, record, "timeline ID")?;
            if !valid_id(&id) {
                return manifest_error(KIND, record, "timeline ID is not a valid identifier");
            }
            let video_id = media_required_text(&timeline, &["videoId"], KIND, record, "videoId")?;
            if !valid_id(&video_id) {
                return manifest_error(KIND, record, "timeline videoId is not a valid identifier");
            }
            let size = media_integer(&timeline, &["size"]).unwrap_or(0);
            if size < 0 {
                return manifest_error(KIND, record, "timeline size must not be negative");
            }
            let meta = TimelineMeta {
                video_id,
                name: media_text(&timeline, &["name"]).unwrap_or_default(),
                path: media_text(&timeline, &["path"]).unwrap_or_default(),
                size: u64::try_from(size).expect("non-negative size"),
            };
            if catalog.timelines.insert((project.clone(), id), meta).is_some() {
                return manifest_error(KIND, record, "duplicate timeline ID in project");
            }
        }
    }
    for ((project, id), rendition) in &catalog.renditions {
        if !catalog.videos.contains_key(&(project.clone(), rendition.video_id.clone())) {
            return malformed(format!(
                "videos manifest: rendition {id} references unknown video {}",
                rendition.video_id
            ));
        }
    }
    for ((project, id), segment) in &catalog.rendition_segments {
        if !catalog.renditions.contains_key(&(project.clone(), segment.owner_id.clone())) {
            return malformed(format!(
                "videos manifest: rendition segment {id} references unknown rendition {}",
                segment.owner_id
            ));
        }
    }
    for ((project, id), caption) in &catalog.captions {
        if !catalog.videos.contains_key(&(project.clone(), caption.video_id.clone())) {
            return malformed(format!("videos manifest: caption {id} references unknown video {}", caption.video_id));
        }
    }
    for ((project, id), segment) in &catalog.caption_segments {
        if !catalog.captions.contains_key(&(project.clone(), segment.owner_id.clone())) {
            return malformed(format!(
                "videos manifest: caption segment {id} references unknown caption {}",
                segment.owner_id
            ));
        }
    }
    for ((project, id), timeline) in &catalog.timelines {
        if !catalog.videos.contains_key(&(project.clone(), timeline.video_id.clone())) {
            return malformed(format!("videos manifest: timeline {id} references unknown video {}", timeline.video_id));
        }
    }
    Ok(catalog)
}

// ---------------------------------------------------------------------------
// Videos: artifact manifest
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    RenditionSegment,
    Caption,
    CaptionSegment,
    Timeline,
    Manifest,
}

impl Family {
    fn as_str(self) -> &'static str {
        match self {
            Self::RenditionSegment => "renditionSegment",
            Self::Caption => "caption",
            Self::CaptionSegment => "captionSegment",
            Self::Timeline => "timeline",
            Self::Manifest => "manifest",
        }
    }
}

struct ArtifactInput {
    project: String,
    family: Family,
    video: String,
    row: Option<String>,
    blob: String,
    sha256: Option<String>,
    size: Option<u64>,
    mime: Option<String>,
    output: Option<String>,
    object_path: Option<String>,
}

const ARTIFACT_FIELDS: &[&str] =
    &["projectId", "family", "videoId", "rowId", "blob", "sha256", "size", "mimeType", "output", "objectPath"];

fn parse_artifact(raw: &str, record: usize) -> Result<ArtifactInput> {
    const KIND: &str = "artifacts manifest";
    let mut map = media_manifest_object(raw, KIND, record)?;
    reject_secret_metadata(KIND, record, &Value::Object(map.clone()))?;
    let mut unknown = map.keys().filter(|key| !ARTIFACT_FIELDS.contains(&key.as_str())).cloned().collect::<Vec<_>>();
    unknown.sort();
    if let Some(field) = unknown.first() {
        return manifest_error(KIND, record, format_args!("unknown field {field}"));
    }
    let project = match map.remove("projectId") {
        Some(Value::String(project)) if valid_id(&project) => project,
        _ => return manifest_error(KIND, record, "projectId must be a valid project identifier"),
    };
    let family = match map.remove("family") {
        Some(Value::String(family)) => match family.as_str() {
            "renditionSegment" => Family::RenditionSegment,
            "caption" => Family::Caption,
            "captionSegment" => Family::CaptionSegment,
            "timeline" => Family::Timeline,
            "manifest" => Family::Manifest,
            "rendition" | "renditionPath" | "renditionArchive" => {
                return manifest_error(
                    KIND,
                    record,
                    format_args!(
                        "family {family} is not importable: this port has no rendition path column, so rendition bytes must be addressed by renditionSegment rows (there is no transcoder to rebuild a missing rendition)"
                    ),
                );
            }
            "master" | "playlist" | "package" | "packagedMaster" => {
                return manifest_error(
                    KIND,
                    record,
                    format_args!(
                        "family {family} is not importable: use family manifest with output and objectPath at the canonical outputs/ key"
                    ),
                );
            }
            "thumbnail" | "thumbnails" | "sprite" | "sprites" => {
                return manifest_error(
                    KIND,
                    record,
                    format_args!(
                        "family {family} is not importable as its own family: tile sheets are platform_video_timelines rows, use family timeline"
                    ),
                );
            }
            "source" | "video" | "storageFile" => {
                return manifest_error(
                    KIND,
                    record,
                    format_args!(
                        "family {family} is not a media artifact: the video source file is imported by storage-objects/storage-sql"
                    ),
                );
            }
            _ => {
                return manifest_error(
                    KIND,
                    record,
                    format_args!(
                        "unknown family {family}; supported families are renditionSegment, caption, captionSegment, timeline and manifest"
                    ),
                );
            }
        },
        _ => return manifest_error(KIND, record, "family is required"),
    };
    let video = match map.remove("videoId") {
        Some(Value::String(video)) if valid_id(&video) => video,
        _ => return manifest_error(KIND, record, "videoId must be a valid video identifier"),
    };
    let row = match map.remove("rowId") {
        Some(Value::String(row)) if valid_id(&row) => Some(row),
        Some(_) => return manifest_error(KIND, record, "rowId must be a valid identifier"),
        None => None,
    };
    let blob = match map.remove("blob") {
        Some(Value::String(blob)) if !blob.is_empty() => blob,
        _ => return manifest_error(KIND, record, "blob must be a non-empty relative path"),
    };
    let sha256 = match map.remove("sha256") {
        None => None,
        Some(Value::String(digest))
            if digest.len() == 64
                && digest.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()) =>
        {
            Some(digest)
        }
        Some(_) => return manifest_error(KIND, record, "sha256 must be 64 lowercase hex characters"),
    };
    let size = match map.remove("size") {
        None => None,
        Some(value) => match media_integer_value(&value).and_then(|size| u64::try_from(size).ok()) {
            Some(size) => Some(size),
            None => return manifest_error(KIND, record, "size must be a non-negative integer"),
        },
    };
    let mime = match map.remove("mimeType") {
        None => None,
        Some(Value::String(mime)) if !mime.is_empty() && !mime.chars().any(char::is_control) => Some(mime),
        Some(_) => return manifest_error(KIND, record, "mimeType must be a media type"),
    };
    let output = match map.remove("output") {
        None => None,
        Some(Value::String(output)) if VIDEO_OUTPUTS.contains(&output.as_str()) => Some(output),
        Some(_) => return manifest_error(KIND, record, "output must be hls, dash or cmaf"),
    };
    let object_path = match map.remove("objectPath") {
        None => None,
        Some(Value::String(path)) if !path.is_empty() => Some(path),
        Some(_) => return manifest_error(KIND, record, "objectPath must be a non-empty relative path"),
    };
    match family {
        Family::Manifest => {
            if row.is_some() {
                return manifest_error(
                    KIND,
                    record,
                    "manifest must not carry rowId: no row addresses a packaged master",
                );
            }
            if output.is_none() || object_path.is_none() {
                return manifest_error(KIND, record, "manifest requires output and objectPath");
            }
        }
        _ => {
            if row.is_none() {
                return manifest_error(KIND, record, "rowId is required for a row-addressed artifact");
            }
            if output.is_some() || object_path.is_some() {
                return manifest_error(KIND, record, "output and objectPath are only valid for family manifest");
            }
        }
    }
    Ok(ArtifactInput { project, family, video, row, blob, sha256, size, mime, output, object_path })
}

fn video_object_key(project: &str, row_path: &str, file_name: Option<&str>) -> std::result::Result<String, String> {
    let path = row_path.trim();
    if path.contains("://") {
        return Err("row path is a device URI; strip the device root before importing".to_owned());
    }
    let path = path.trim_start_matches('/');
    if path.is_empty() {
        return Err("row path is empty".to_owned());
    }
    if path.starts_with("storage/videos") {
        return Err("row path still contains the reference device root /storage/videos".to_owned());
    }
    let key = if let Some(rest) = path.strip_prefix("videos/") {
        let rest = rest
            .strip_prefix(project)
            .and_then(|rest| rest.strip_prefix('/'))
            .ok_or_else(|| format!("row path {path} names another project"))?;
        format!("videos/{project}/{rest}")
    } else {
        format!("videos/{project}/{path}")
    };
    let key = match file_name {
        Some(file_name) => {
            if !valid_file_name(file_name) {
                return Err(format!("file name {file_name:?} must be a single path segment"));
            }
            format!("{}/{}", key.trim_end_matches('/'), file_name.trim_start_matches('/'))
        }
        None => key,
    };
    if !valid_object_key(&key) {
        return Err(format!("derived object key {key} is not a valid R2 key"));
    }
    Ok(key)
}

fn manifest_object_key(
    project: &str,
    video: &str,
    output: &str,
    object_path: &str,
) -> std::result::Result<String, String> {
    let prefix = format!("{video}/outputs/{output}/");
    let rest =
        object_path.strip_prefix(&prefix).ok_or_else(|| format!("manifest objectPath must start with {prefix}"))?;
    let canonical = match (output, rest) {
        ("hls", "master.m3u8") | ("cmaf", "master.m3u8") | ("cmaf", "master.mpd") | ("dash", "master.mpd") => true,
        ("hls", rest) => rest.starts_with("renditions/") && rest.ends_with("/playlist.m3u8"),
        _ => false,
    };
    if !canonical {
        return Err(format!(
            "manifest objectPath must be {prefix}master.m3u8, {prefix}master.mpd or {prefix}renditions/{{renditionId}}/streams/{{streamId}}/playlist.m3u8"
        ));
    }
    let key = format!("videos/{project}/{object_path}");
    if !valid_object_key(&key) {
        return Err(format!("derived object key {key} is not a valid R2 key"));
    }
    Ok(key)
}

fn artifact_mime(
    input: &ArtifactInput,
    allowed: &[&str],
    default: &'static str,
) -> std::result::Result<String, String> {
    match input.mime.as_deref() {
        Some(mime) if allowed.contains(&mime) => Ok(mime.to_owned()),
        Some(mime) => Err(format!("mimeType {mime:?} is not allowed for family {}", input.family.as_str())),
        None => Ok(default.to_owned()),
    }
}

fn rendition_segment_mime(input: &ArtifactInput, is_init: bool) -> std::result::Result<String, String> {
    let default = match input.blob.rsplit_once('.').map(|(_, extension)| extension.to_ascii_lowercase()).as_deref() {
        Some("ts") => "video/mp2t",
        Some("m4s" | "m4v" | "cmfv" | "cmfa") => "video/iso.segment",
        Some("mp4") if is_init => "video/mp4",
        _ if is_init => "video/mp4",
        _ => {
            return Err(
                "mimeType is required because the segment extension does not identify the content type".to_owned()
            );
        }
    };
    let mime = artifact_mime(input, RENDITION_SEGMENT_MIME_TYPES, default)?;
    if mime == "video/mp4" && !is_init {
        return Err("video/mp4 is accepted for an HLS init segment only".to_owned());
    }
    Ok(mime)
}

fn timeline_mime(input: &ArtifactInput, name: &str) -> std::result::Result<String, String> {
    if name == "timeline.vtt" {
        return artifact_mime(input, &["text/vtt"], "text/vtt");
    }
    let default = match name.rsplit_once('.').map(|(_, extension)| extension.to_ascii_lowercase()).as_deref() {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        _ => "image/jpeg",
    };
    artifact_mime(input, TIMELINE_IMAGE_MIME_TYPES, default)
}

fn manifest_mime(input: &ArtifactInput) -> std::result::Result<String, String> {
    let object_path = input.object_path.as_deref().unwrap_or_default();
    let expected = if object_path.ends_with(".m3u8") {
        "application/x-mpegurl"
    } else if object_path.ends_with(".mpd") {
        "application/dash+xml"
    } else {
        return Err("manifest objectPath must end with .m3u8 or .mpd".to_owned());
    };
    match input.mime.as_deref() {
        Some(mime) if mime == expected => Ok(expected.to_owned()),
        Some(mime) => Err(format!("mimeType {mime:?} does not match the manifest extension ({expected})")),
        None => Ok(expected.to_owned()),
    }
}

struct ResolvedArtifact {
    object_key: String,
    row_id: Option<String>,
    owner_id: Option<String>,
    stream_id: Option<i64>,
    is_init: bool,
    row_updated_at: Option<String>,
    row_revision: Option<i64>,
    row_size: Option<u64>,
    mime_type: String,
}

struct AcceptedArtifact {
    family: &'static str,
    project: String,
    row: String,
    owner: Option<String>,
    is_init: bool,
    size: u64,
}

struct AcceptedObject {
    object: MediaObject,
    row: Option<AcceptedArtifact>,
    sha256: String,
    size: u64,
    mime: String,
}

fn accept_artifact(
    input: ArtifactInput,
    catalog: &VideoCatalog,
    blob_root: &Path,
) -> std::result::Result<AcceptedObject, String> {
    let project = &input.project;
    let video_id = &input.video;
    let video = catalog
        .videos
        .get(&(project.clone(), video_id.clone()))
        .ok_or_else(|| format!("video {video_id} does not exist in the videos manifest"))?;
    let resolved = match input.family {
        Family::RenditionSegment => {
            let row = input.row.as_deref().expect("validated rowId");
            let segment = catalog
                .rendition_segments
                .get(&(project.clone(), row.to_owned()))
                .ok_or_else(|| format!("rendition segment {row} does not exist in the videos manifest"))?;
            let rendition = catalog
                .renditions
                .get(&(project.clone(), segment.owner_id.clone()))
                .ok_or_else(|| format!("rendition {} does not exist in the videos manifest", segment.owner_id))?;
            if rendition.video_id != *video_id {
                return Err(format!("rendition segment {row} belongs to video {}, not {video_id}", rendition.video_id));
            }
            ResolvedArtifact {
                object_key: video_object_key(project, &segment.path, Some(&segment.file_name))?,
                row_id: Some(row.to_owned()),
                owner_id: Some(segment.owner_id.clone()),
                stream_id: Some(segment.stream_id),
                is_init: segment.is_init,
                row_updated_at: Some(video.updated_at.clone()),
                row_revision: None,
                row_size: None,
                mime_type: rendition_segment_mime(&input, segment.is_init)?,
            }
        }
        Family::Caption => {
            let row = input.row.as_deref().expect("validated rowId");
            let caption = catalog
                .captions
                .get(&(project.clone(), row.to_owned()))
                .ok_or_else(|| format!("caption {row} does not exist in the videos manifest"))?;
            if caption.video_id != *video_id {
                return Err(format!("caption {row} belongs to video {}, not {video_id}", caption.video_id));
            }
            if caption.path.is_empty() {
                return Err(format!("caption {row} has no path; import its captionSegment objects instead"));
            }
            ResolvedArtifact {
                object_key: video_object_key(project, &caption.path, None)?,
                row_id: Some(row.to_owned()),
                owner_id: None,
                stream_id: None,
                is_init: false,
                row_updated_at: Some(caption.updated_at.clone()),
                row_revision: Some(caption.revision),
                row_size: Some(caption.size),
                mime_type: artifact_mime(&input, &["text/vtt"], "text/vtt")?,
            }
        }
        Family::CaptionSegment => {
            let row = input.row.as_deref().expect("validated rowId");
            let segment = catalog
                .caption_segments
                .get(&(project.clone(), row.to_owned()))
                .ok_or_else(|| format!("caption segment {row} does not exist in the videos manifest"))?;
            let caption = catalog
                .captions
                .get(&(project.clone(), segment.owner_id.clone()))
                .ok_or_else(|| format!("caption {} does not exist in the videos manifest", segment.owner_id))?;
            if caption.video_id != *video_id {
                return Err(format!("caption segment {row} belongs to video {}, not {video_id}", caption.video_id));
            }
            ResolvedArtifact {
                object_key: video_object_key(project, &segment.path, Some(&segment.file_name))?,
                row_id: Some(row.to_owned()),
                owner_id: Some(segment.owner_id.clone()),
                stream_id: None,
                is_init: false,
                row_updated_at: Some(video.updated_at.clone()),
                row_revision: None,
                row_size: None,
                mime_type: artifact_mime(&input, &["text/vtt"], "text/vtt")?,
            }
        }
        Family::Timeline => {
            let row = input.row.as_deref().expect("validated rowId");
            let timeline = catalog
                .timelines
                .get(&(project.clone(), row.to_owned()))
                .ok_or_else(|| format!("timeline {row} does not exist in the videos manifest"))?;
            if timeline.video_id != *video_id {
                return Err(format!("timeline {row} belongs to video {}, not {video_id}", timeline.video_id));
            }
            if timeline.path.is_empty() {
                return Err(format!("timeline {row} has no path; there is no object to import"));
            }
            ResolvedArtifact {
                object_key: video_object_key(project, &timeline.path, None)?,
                row_id: Some(row.to_owned()),
                owner_id: None,
                stream_id: None,
                is_init: false,
                row_updated_at: Some(video.updated_at.clone()),
                row_revision: None,
                row_size: Some(timeline.size),
                mime_type: timeline_mime(&input, &timeline.name)?,
            }
        }
        Family::Manifest => {
            let output = input.output.as_deref().expect("validated output");
            let object_path = input.object_path.as_deref().expect("validated objectPath");
            ResolvedArtifact {
                object_key: manifest_object_key(project, video_id, output, object_path)?,
                row_id: None,
                owner_id: None,
                stream_id: None,
                is_init: false,
                row_updated_at: None,
                row_revision: None,
                row_size: None,
                mime_type: manifest_mime(&input)?,
            }
        }
    };
    let blob = blob_under(blob_root, &input.blob, MAX_MEDIA_BYTES)?;
    if blob.size == 0 {
        return Err("the blob is empty; an imported media object must carry at least one byte".to_owned());
    }
    if let Some(size) = input.size
        && blob.size != size
    {
        return Err(format!("declared size {size} does not match the blob's {} bytes", blob.size));
    }
    if let Some(row_size) = resolved.row_size
        && blob.size != row_size
    {
        return Err(format!("blob size {} does not match the row's {row_size} bytes", blob.size));
    }
    if let Some(expected) = &input.sha256
        && &blob.sha256 != expected
    {
        return Err(format!("sha256 {expected} does not match the blob's {}", blob.sha256));
    }
    let row = resolved.row_id.clone().map(|row| AcceptedArtifact {
        family: input.family.as_str(),
        project: input.project.clone(),
        row,
        owner: resolved.owner_id.clone(),
        is_init: resolved.is_init,
        size: blob.size,
    });
    let object = MediaObject {
        object_key: resolved.object_key,
        path: input.blob,
        sha256: blob.sha256.clone(),
        size: blob.size,
        mime_type: resolved.mime_type.clone(),
        bucket: "FILES",
        family: input.family.as_str(),
        project_id: input.project,
        video_id: Some(input.video),
        row_id: resolved.row_id,
        owner_id: resolved.owner_id,
        stream_id: resolved.stream_id,
        photo_id: None,
        row_updated_at: resolved.row_updated_at,
        row_revision: resolved.row_revision,
    };
    Ok(AcceptedObject { object, row, sha256: blob.sha256, size: blob.size, mime: resolved.mime_type })
}

struct ObjectIdentity {
    row: Option<String>,
    sha256: String,
    size: u64,
    mime: String,
}

fn video_coverage(catalog: &VideoCatalog, accepted: &[AcceptedArtifact], bundle: &mut MediaBundle) {
    let mut rows = BTreeSet::new();
    let mut init_renditions = BTreeSet::new();
    let mut caption_children = BTreeSet::new();
    let mut segment_bytes: BTreeMap<(String, String), u64> = BTreeMap::new();
    for artifact in accepted {
        rows.insert((artifact.project.clone(), artifact.family, artifact.row.clone()));
        match artifact.family {
            "renditionSegment" => {
                if let Some(owner) = &artifact.owner {
                    if artifact.is_init {
                        init_renditions.insert((artifact.project.clone(), owner.clone()));
                    }
                    *segment_bytes.entry((artifact.project.clone(), owner.clone())).or_insert(0) += artifact.size;
                }
            }
            "captionSegment" => {
                if let Some(owner) = &artifact.owner {
                    caption_children.insert((artifact.project.clone(), owner.clone()));
                }
            }
            _ => {}
        }
    }
    for ((project, id), segment) in &catalog.rendition_segments {
        if !rows.contains(&(project.clone(), "renditionSegment", id.clone())) {
            let video_id = catalog
                .renditions
                .get(&(project.clone(), segment.owner_id.clone()))
                .map(|rendition| rendition.video_id.as_str());
            bundle.missing.push(CoverageRow::new("renditionSegment", project, video_id, id));
        }
    }
    for ((project, id), segment) in &catalog.caption_segments {
        if !rows.contains(&(project.clone(), "captionSegment", id.clone())) {
            let video_id = catalog
                .captions
                .get(&(project.clone(), segment.owner_id.clone()))
                .map(|caption| caption.video_id.as_str());
            bundle.missing.push(CoverageRow::new("captionSegment", project, video_id, id));
        }
    }
    for ((project, id), timeline) in &catalog.timelines {
        if !timeline.path.is_empty() && !rows.contains(&(project.clone(), "timeline", id.clone())) {
            bundle.missing.push(CoverageRow::new("timeline", project, Some(&timeline.video_id), id));
        }
    }
    for ((project, id), caption) in &catalog.captions {
        if caption.status != "ready" {
            continue;
        }
        if caption.path.is_empty() {
            if !caption_children.contains(&(project.clone(), id.clone())) {
                bundle.missing.push(CoverageRow::new("captionSegment", project, Some(&caption.video_id), id));
            }
        } else if !rows.contains(&(project.clone(), "caption", id.clone())) {
            bundle.missing.push(CoverageRow::new("caption", project, Some(&caption.video_id), id));
        }
    }
    for ((project, id), rendition) in &catalog.renditions {
        if rendition.status != "ready" {
            continue;
        }
        let mut media_rows = 0;
        let mut init_rows = 0;
        let mut streams_with_rows = BTreeSet::new();
        let mut streams_with_media = BTreeSet::new();
        for segment in catalog
            .rendition_segments
            .iter()
            .filter(|((candidate, _), segment)| candidate == project && segment.owner_id == *id)
            .map(|(_, segment)| segment)
        {
            streams_with_rows.insert(segment.stream_id);
            if segment.is_init {
                init_rows += 1;
            } else {
                media_rows += 1;
                streams_with_media.insert(segment.stream_id);
            }
        }
        if media_rows == 0 {
            bundle.missing.push(CoverageRow::new("renditionSegment", project, Some(&rendition.video_id), id));
        }
        if init_rows > 0 && !init_renditions.contains(&(project.clone(), id.clone())) {
            bundle.missing.push(CoverageRow::new("renditionSegment", project, Some(&rendition.video_id), id));
        }
        for stream in &rendition.streams {
            if streams_with_rows.contains(stream) && !streams_with_media.contains(stream) {
                bundle.missing.push(CoverageRow::new("renditionSegment", project, Some(&rendition.video_id), id));
                break;
            }
        }
        let sum = segment_bytes.get(&(project.clone(), id.clone())).copied().unwrap_or(0);
        if rendition.size > 0 && sum != rendition.size as u64 {
            bundle.warnings.push(format!(
                "rendition {project}/{}/{}: imported segments total {sum} bytes, the row reports {} (delta {})",
                rendition.video_id,
                id,
                rendition.size,
                (sum as i64) - (rendition.size as i64)
            ));
        }
    }
    let mut videos_with_timelines = BTreeSet::new();
    let mut videos_with_images = BTreeSet::new();
    for (project, timeline) in catalog.timelines.iter().map(|((project, _), timeline)| (project, timeline)) {
        videos_with_timelines.insert((project.clone(), timeline.video_id.clone()));
        if timeline.name != "timeline.vtt" && !timeline.path.is_empty() {
            videos_with_images.insert((project.clone(), timeline.video_id.clone()));
        }
    }
    for (project, video) in videos_with_timelines {
        if !videos_with_images.contains(&(project.clone(), video.clone())) {
            bundle.warnings.push(format!(
                "video {project}/{video}: only a timeline.vtt row exists; the timeline route returns 404 until an image sheet row is present"
            ));
        }
    }
    bundle.rows.insert(
        "renditionsReady".to_owned(),
        catalog.renditions.values().filter(|rendition| rendition.status == "ready").count(),
    );
    bundle.rows.insert(
        "captionsReady".to_owned(),
        catalog.captions.values().filter(|caption| caption.status == "ready").count(),
    );
    bundle.rows.insert(
        "timelines".to_owned(),
        catalog.timelines.values().filter(|timeline| !timeline.path.is_empty()).count(),
    );
}

pub fn videos_objects(args: &[String]) -> Result<()> {
    let [videos, artifacts, root, output] = args else {
        return malformed(
            "usage: fullboard-migration videos-objects <videos-jsonl> <artifacts-jsonl> <blob-root> <output-dir>",
        );
    };
    if Path::new(output).try_exists()? {
        return malformed("video object output directory already exists");
    }
    let blob_root = media_root(root)?;
    check_output_outside(&blob_root, Path::new(output))?;
    let catalog = read_video_catalog(&read_manifest(videos, "videos")?)?;
    let text = read_manifest(artifacts, "artifacts")?;
    let mut bundle = MediaBundle::new("videos-objects");
    let mut identities: BTreeMap<String, ObjectIdentity> = BTreeMap::new();
    let mut accepted = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let record = index + 1;
        if raw.trim().is_empty() {
            continue;
        }
        let input = parse_artifact(raw, record)?;
        match accept_artifact(input, &catalog, &blob_root) {
            Ok(accepted_object) => {
                let identity = ObjectIdentity {
                    row: accepted_object.row.as_ref().map(|row| row.row.clone()),
                    sha256: accepted_object.sha256,
                    size: accepted_object.size,
                    mime: accepted_object.mime,
                };
                if let Some(previous) = identities.get(&accepted_object.object.object_key) {
                    if previous.row == identity.row
                        && previous.sha256 == identity.sha256
                        && previous.size == identity.size
                        && previous.mime == identity.mime
                    {
                        bundle.warnings.push(format!(
                            "artifact record {record}: object {} was deduplicated",
                            accepted_object.object.object_key
                        ));
                        continue;
                    }
                    return malformed(format!(
                        "artifact record {record}: object key {} is addressed twice with different rows or bytes",
                        accepted_object.object.object_key
                    ));
                }
                identities.insert(accepted_object.object.object_key.clone(), identity);
                if let Some(row) = accepted_object.row {
                    accepted.push(row);
                }
                bundle.objects.push(accepted_object.object);
            }
            Err(reason) => bundle.reject(record, reason, raw),
        }
    }
    if bundle.objects.is_empty() && bundle.rejected.is_empty() {
        return malformed("artifacts manifest contains no records");
    }
    video_coverage(&catalog, &accepted, &mut bundle);
    bundle.write(Path::new(output))
}
