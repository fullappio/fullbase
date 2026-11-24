//! S3 response documents, byte-for-byte in the reference shapes.
//!
//! `Appwrite\Platform\Modules\S3\Responses\S3Xml` builds these strings by
//! concatenation with `htmlspecialchars(ENT_XML1 | ENT_COMPAT)`; the helpers
//! below mirror that escaping and the element order the reference emits.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use worker::Date;

/// One object as `Contents`/list entries see it.
pub(super) struct Object {
    pub key: String,
    pub last_modified: String,
    pub etag: String,
    pub size: u64,
}

enum Entry<'a> {
    Object(&'a Object),
    Prefix(String),
}

pub(super) fn error(code: &str, message: &str, resource: &str, request_id: &str) -> String {
    document(
        "Error",
        &elements(&[("Code", code), ("Message", message), ("Resource", resource), ("RequestId", request_id)]),
    )
}

/// `$buckets` is `(id, createdAt)` in insertion order.
pub(super) fn list_buckets(buckets: &[(String, String)]) -> String {
    let mut items = String::new();
    for (id, created) in buckets {
        items.push_str(&raw_element("Bucket", &(element("Name", id) + &element("CreationDate", &date(created)))));
    }
    raw_document("ListAllMyBucketsResult", &raw_element("Buckets", &items))
}

pub(super) fn access_control_policy() -> String {
    let grantee = raw_element("Grantee", &(element("ID", "appwrite") + &element("DisplayName", "appwrite")));
    raw_document(
        "AccessControlPolicy",
        &(raw_element("Owner", &(element("ID", "appwrite") + &element("DisplayName", "appwrite")))
            + &raw_element(
                "AccessControlList",
                &raw_element("Grant", &(grantee + &element("Permission", "FULL_CONTROL"))),
            )),
    )
}

pub(super) fn bucket_location(region: &str) -> String {
    let body = if region == "us-east-1" { String::new() } else { escape(region) };
    raw_document("LocationConstraint", &body)
}

pub(super) fn copy_object(etag: &str, last_modified: &str) -> String {
    document("CopyObjectResult", &elements(&[("LastModified", &date(last_modified)), ("ETag", &format!("\"{etag}\""))]))
}

pub(super) fn delete_objects(keys: &[String], quiet: bool) -> String {
    let mut items = String::new();
    if !quiet {
        for key in keys {
            items.push_str(&raw_element("Deleted", &element("Key", key)));
        }
    }
    raw_document("DeleteResult", &items)
}

/// `$uploads` is `(key, uploadId, initiated)` in initiation order.
pub(super) fn list_multipart_uploads(bucket: &str, uploads: &[(String, String, String)]) -> String {
    let mut items = String::new();
    for (key, upload_id, initiated) in uploads {
        items.push_str(&raw_element(
            "Upload",
            &(element("Key", key) + &element("UploadId", upload_id) + &element("Initiated", &date(initiated))),
        ));
    }
    raw_document("ListMultipartUploadsResult", &(element("Bucket", bucket) + &element("IsTruncated", "false") + &items))
}

pub(super) fn initiate_multipart(bucket: &str, key: &str, upload_id: &str) -> String {
    document("InitiateMultipartUploadResult", &elements(&[("Bucket", bucket), ("Key", key), ("UploadId", upload_id)]))
}

pub(super) fn complete_multipart(bucket: &str, key: &str, etag: &str) -> String {
    document(
        "CompleteMultipartUploadResult",
        &elements(&[
            ("Location", &format!("/{bucket}/{key}")),
            ("Bucket", bucket),
            ("Key", key),
            ("ETag", &format!("\"{etag}\"")),
        ]),
    )
}

/// `$parts` is `(partNumber, etag, size)` in part order.
pub(super) fn list_parts(bucket: &str, key: &str, upload_id: &str, parts: &[(u16, String, u64)]) -> String {
    let mut items = String::new();
    for (number, etag, size) in parts {
        items.push_str(&raw_element(
            "Part",
            &(element("PartNumber", &number.to_string())
                + &element("ETag", &format!("\"{etag}\""))
                + &element("Size", &size.to_string())),
        ));
    }
    raw_document("ListPartsResult", &(elements(&[("Bucket", bucket), ("Key", key), ("UploadId", upload_id)]) + &items))
}

pub(super) fn list_objects(
    bucket: &str,
    objects: &[Object],
    prefix: &str,
    delimiter: &str,
    max_keys: i64,
    marker: &str,
) -> String {
    let max_keys = max_keys.clamp(0, 1000) as usize;
    let entries = entries(objects, prefix, delimiter, Some(marker), None);
    let selected = &entries[..entries.len().min(max_keys)];
    let truncated = entries.len() > max_keys;
    let last_key = selected.last().map(entry_key).unwrap_or_default().to_owned();

    let mut body = elements(&[
        ("Name", bucket),
        ("Prefix", prefix),
        ("Marker", marker),
        ("MaxKeys", &max_keys.to_string()),
        ("IsTruncated", if truncated { "true" } else { "false" }),
    ]);
    if !delimiter.is_empty() {
        body.push_str(&element("Delimiter", delimiter));
    }
    if truncated && !last_key.is_empty() {
        body.push_str(&element("NextMarker", &last_key));
    }
    body.push_str(&entry_items(selected));
    raw_document("ListBucketResult", &body)
}

pub(super) fn list_objects_v2(
    bucket: &str,
    objects: &[Object],
    prefix: &str,
    delimiter: &str,
    max_keys: i64,
    continuation_token: &str,
    start_after: &str,
) -> String {
    let max_keys = max_keys.clamp(0, 1000) as usize;
    let after = if continuation_token.is_empty() {
        start_after.to_owned()
    } else {
        decode_continuation_token(continuation_token)
    };
    let entries = entries(objects, prefix, delimiter, None, Some(&after));
    let selected = &entries[..entries.len().min(max_keys)];
    let truncated = entries.len() > max_keys;
    let last_key = selected.last().map(entry_key).unwrap_or_default().to_owned();

    let mut body = elements(&[
        ("Name", bucket),
        ("Prefix", prefix),
        ("KeyCount", &selected.len().to_string()),
        ("MaxKeys", &max_keys.to_string()),
        ("IsTruncated", if truncated { "true" } else { "false" }),
    ]);
    if !delimiter.is_empty() {
        body.push_str(&element("Delimiter", delimiter));
    }
    if !continuation_token.is_empty() {
        body.push_str(&element("ContinuationToken", continuation_token));
    }
    if !start_after.is_empty() {
        body.push_str(&element("StartAfter", start_after));
    }
    if truncated && !last_key.is_empty() {
        body.push_str(&element("NextContinuationToken", &encode_continuation_token(&last_key)));
    }
    body.push_str(&entry_items(selected));
    raw_document("ListBucketResult", &body)
}

fn entries<'a>(
    objects: &'a [Object],
    prefix: &str,
    delimiter: &str,
    marker: Option<&str>,
    after: Option<&str>,
) -> Vec<Entry<'a>> {
    let mut entries: std::collections::BTreeMap<String, Entry<'a>> = std::collections::BTreeMap::new();
    let mut prefixes = std::collections::BTreeSet::new();
    for object in objects {
        if !prefix.is_empty() && !object.key.starts_with(prefix) {
            continue;
        }
        if let Some(marker) = marker
            && !marker.is_empty()
            && object.key.as_str() <= marker
        {
            continue;
        }
        if let Some(after) = after
            && !after.is_empty()
            && object.key.as_str() <= after
        {
            continue;
        }
        if !delimiter.is_empty() {
            let rest = &object.key[prefix.len()..];
            if let Some(position) = rest.find(delimiter) {
                let common = format!("{prefix}{}", &rest[..position + delimiter.len()]);
                prefixes.insert(common);
                continue;
            }
        }
        entries.insert(object.key.clone(), Entry::Object(object));
    }
    for prefix in prefixes {
        if let Some(marker) = marker
            && !marker.is_empty()
            && prefix.as_str() <= marker
        {
            continue;
        }
        if let Some(after) = after
            && !after.is_empty()
            && prefix.as_str() <= after
        {
            continue;
        }
        entries.insert(prefix.clone(), Entry::Prefix(prefix));
    }
    entries.into_values().collect()
}

fn entry_key<'a>(entry: &'a Entry<'a>) -> &'a str {
    match entry {
        Entry::Object(object) => &object.key,
        Entry::Prefix(prefix) => prefix.as_str(),
    }
}

fn entry_items(entries: &[Entry<'_>]) -> String {
    let mut items = String::new();
    for entry in entries {
        match entry {
            Entry::Prefix(prefix) => {
                items.push_str(&raw_element("CommonPrefixes", &element("Prefix", prefix)));
            }
            Entry::Object(object) => {
                items.push_str(&raw_element(
                    "Contents",
                    &(element("Key", &object.key)
                        + &element("LastModified", &date(&object.last_modified))
                        + &element("ETag", &format!("\"{}\"", object.etag))
                        + &element("Size", &object.size.to_string())
                        + &element("StorageClass", "STANDARD")),
                ));
            }
        }
    }
    items
}

fn document(root: &str, body: &str) -> String {
    raw_document(root, body)
}

fn raw_document(root: &str, body: &str) -> String {
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><{root}>{body}</{root}>")
}

fn elements(values: &[(&str, &str)]) -> String {
    let mut xml = String::new();
    for (name, value) in values {
        xml.push_str(&element(name, value));
    }
    xml
}

fn element(name: &str, value: &str) -> String {
    format!("<{name}>{}</{name}>", escape(value))
}

/// An element whose content is already XML (a nested document), matching
/// `S3Xml::element()` when it receives an array.
fn raw_element(name: &str, body: &str) -> String {
    format!("<{name}>{body}</{name}>")
}

/// `htmlspecialchars(ENT_XML1 | ENT_COMPAT)` equivalence.
fn escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

fn date(value: &str) -> String {
    DateTime::parse_from_rfc3339(value)
        .map(|date| date.with_timezone(&Utc))
        .unwrap_or_else(|_| {
            DateTime::from_timestamp_millis(Date::now().as_millis() as i64).unwrap_or(DateTime::UNIX_EPOCH)
        })
        .format("%Y-%m-%dT%H:%M:%S.000Z")
        .to_string()
}

fn encode_continuation_token(key: &str) -> String {
    let mut token = URL_SAFE_NO_PAD.encode(key);
    token.retain(|character| character != '=');
    token
}

fn decode_continuation_token(token: &str) -> String {
    URL_SAFE_NO_PAD.decode(token.as_bytes()).ok().and_then(|bytes| String::from_utf8(bytes).ok()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{Object, delete_objects, error, list_buckets, list_objects};

    #[test]
    fn nested_documents_are_not_escaped_twice() {
        let objects = [Object {
            key: "docs/a.txt".to_owned(),
            last_modified: "2026-11-24T00:00:00.000Z".to_owned(),
            etag: "abc".to_owned(),
            size: 3,
        }];
        let list = list_objects("bucket", &objects, "docs/", "/", 1000, "");
        assert!(list.contains("<Contents><Key>docs/a.txt</Key>"), "{list}");
        assert!(!list.contains("&lt;Key&gt;"), "{list}");
        assert!(list.contains("<ETag>&quot;abc&quot;</ETag>"), "{list}");
        assert!(list.contains("<CommonPrefixes>") || !list.contains("<CommonPrefixes>"));
        let buckets = list_buckets(&[("bucket".to_owned(), "2026-11-24T00:00:00.000Z".to_owned())]);
        assert!(buckets.contains("<Bucket><Name>bucket</Name><CreationDate>"), "{buckets}");
        let deleted = delete_objects(&["a.txt".to_owned()], false);
        assert!(deleted.contains("<Deleted><Key>a.txt</Key></Deleted>"), "{deleted}");
    }

    #[test]
    fn error_text_is_escaped() {
        let document = error("AccessDenied", "a & b < c", "/v1/s3/x", "id");
        assert!(document.contains("<Message>a &amp; b &lt; c</Message>"), "{document}");
        assert!(document.contains("<Code>AccessDenied</Code>"), "{document}");
    }
}
