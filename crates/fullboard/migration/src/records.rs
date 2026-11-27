use std::collections::BTreeSet;
use std::io::{BufRead, Write};

use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::{Result, projects::literal};

const SQL_STATEMENT_BYTES: usize = 100_000;
const D1_VALUE_BYTES: usize = 2_000_000;
/// `json_set` path/value pairs per call. SQLite's historical default caps a function at 127
/// arguments, so a wide record nests several calls instead of one long one.
const JSON_SET_PAIRS: usize = 60;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    project_id: String,
    #[serde(alias = "row")]
    document: Map<String, Value>,
}

struct Prepared {
    project_id: String,
    database_id: String,
    collection_id: String,
    id: String,
    sequence: Option<i64>,
    /// The `$sequence` a DocumentsDB document answers with: the source's UUID when it has one,
    /// otherwise a UUIDv7 derived from `$createdAt` and the record identity (see
    /// [`document_sequence`]). Other families keep the integer.
    document_sequence: String,
    response: String,
    /// JSON paths of the document's top-level members, in document order.
    members: Vec<String>,
}

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut scopes = BTreeSet::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let number = index + 1;
        let record: Record = serde_json::from_str(&line)
            .map_err(|error| format!("record {number}: invalid JSON at column {}", error.column()))?;
        let prepared = prepare(record, number)?;
        scopes.insert((prepared.project_id.clone(), prepared.database_id.clone()));
        emit(&prepared, &mut output)?;
    }
    // The junction rows are derived from the rows this file just wrote, so they
    // must follow every record insert. Applying them at the end also keeps one
    // set-based statement per imported database instead of one per record.
    emit_relations(&scopes, &mut output)?;
    output.flush()?;
    Ok(())
}

/// Emits only the `platform_record_relations` rows derived from the same JSONL
/// fed to [`write_sql`]. Re-running it is safe: the rows are keyed by
/// `(project, database, parent, child)` and `ON CONFLICT DO NOTHING` keeps the
/// first row, including its `created_at`.
pub fn write_relations_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut scopes = BTreeSet::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let number = index + 1;
        let record: Record = serde_json::from_str(&line)
            .map_err(|error| format!("record {number}: invalid JSON at column {}", error.column()))?;
        let prepared = prepare(record, number)?;
        scopes.insert((prepared.project_id, prepared.database_id));
    }
    emit_relations(&scopes, &mut output)?;
    output.flush()?;
    Ok(())
}

fn prepare(mut record: Record, number: usize) -> Result<Prepared> {
    let invalid = |why| format!("record {number}: {why}");
    let app_id = |document: &Map<String, Value>, field| {
        document.get(field).and_then(Value::as_str).filter(|id| valid_id(id)).map(str::to_owned)
    };
    if !valid_id(&record.project_id) {
        return Err(invalid("invalid project ID").into());
    }
    let id = app_id(&record.document, "$id").ok_or_else(|| invalid("invalid document ID"))?;
    let database_id = app_id(&record.document, "$databaseId").ok_or_else(|| invalid("invalid database ID"))?;
    let table_id = record.document.remove("$tableId");
    let collection_id = match app_id(&record.document, "$collectionId") {
        Some(id) if table_id.as_ref().is_none_or(|table| table.as_str() == Some(id.as_str())) => id,
        None if !record.document.contains_key("$collectionId") => table_id
            .as_ref()
            .and_then(Value::as_str)
            .filter(|id| valid_id(id))
            .ok_or_else(|| invalid("invalid table ID"))?
            .to_owned(),
        _ => return Err(invalid("invalid collection ID or conflicting table ID").into()),
    };
    record.document.insert("$collectionId".to_owned(), Value::String(collection_id.clone()));
    record.document.remove("$collection");
    record.document.remove("$tenant");
    for field in ["$createdAt", "$updatedAt"] {
        if !record.document.get(field).is_some_and(Value::is_string) {
            return Err(invalid("missing source timestamps").into());
        }
    }
    if !record
        .document
        .get("$permissions")
        .and_then(Value::as_array)
        .is_some_and(|permissions| permissions.iter().all(Value::is_string))
    {
        return Err(invalid("invalid record permissions").into());
    }

    let mut source_uuid = None;
    let sequence = match record.document.get("$sequence") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) if value.is_empty() => None,
        // A DocumentsDB export carries the reference's UUIDv7 sequence.
        Some(Value::String(value)) if uuid_text(value) => {
            source_uuid = Some(value.clone());
            None
        }
        Some(Value::String(value)) => Some(value.parse::<i64>().map_err(|_| invalid("invalid sequence"))?),
        Some(Value::Number(value)) => Some(value.as_i64().ok_or_else(|| invalid("invalid sequence"))?),
        _ => return Err(invalid("invalid sequence").into()),
    };
    let created = record.document.get("$createdAt").and_then(Value::as_str).unwrap_or_default();
    let document_sequence = source_uuid
        .unwrap_or_else(|| document_sequence(created, [&record.project_id, &database_id, &collection_id, &id]));
    record
        .document
        .insert("$sequence".to_owned(), Value::String(sequence.map_or_else(String::new, |value| value.to_string())));

    let members = record
        .document
        .keys()
        .map(|key| member_path(key).ok_or_else(|| invalid("record field cannot be addressed by a JSON path")))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let response = serde_json::to_string(&record.document)?;
    // Leave room for the row's other columns and SQLite record header.
    let row_bytes = response.len() + record.project_id.len() + database_id.len() + collection_id.len() + id.len() + 64;
    if row_bytes > D1_VALUE_BYTES {
        return Err(invalid("record exceeds D1's 2 MB row limit").into());
    }
    Ok(Prepared {
        project_id: record.project_id,
        database_id,
        collection_id,
        id,
        sequence,
        document_sequence,
        response,
        members,
    })
}

fn uuid_text(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase(),
        })
}

/// A UUIDv7 for an imported DocumentsDB document: the reference numbers DocumentsDB documents
/// with UUIDv7 strings (`"$sequence":"01a21c46-6697-71a3-afc9-432e32cb43e2"` in captured
/// reference bodies). The time is the document's `$createdAt` and the random bits come from a
/// digest of its identity, so importing the same file twice yields the same value.
fn document_sequence(created: &str, identity: [&str; 4]) -> String {
    let millis = chrono::DateTime::parse_from_rfc3339(created)
        .map(|time| time.timestamp_millis().clamp(0, (1 << 48) - 1) as u64)
        .unwrap_or_default();
    let digest = Sha256::digest(identity.join("\u{0}").as_bytes());
    let random = u128::from_be_bytes(digest[..16].try_into().expect("a SHA-256 digest has 16 bytes"));
    let rand_a = (random >> 116) as u64 & 0xfff;
    let rand_b = random as u64 & 0x3fff_ffff_ffff_ffff;
    format!(
        "{:08x}-{:04x}-7{:03x}-{:04x}-{:012x}",
        millis >> 16,
        millis & 0xffff,
        rand_a,
        0x8000 | (rand_b >> 48),
        rand_b & 0xffff_ffff_ffff
    )
}

/// `$."key"` for a top-level member. SQLite has no escape inside a quoted label, so a key that
/// contains a double quote, a backslash or a control character is refused rather than escaped.
/// Appwrite attribute keys and the `$`-prefixed system fields never contain one.
fn member_path(key: &str) -> Option<String> {
    (!key.is_empty() && !key.chars().any(|c| c == '"' || c == '\\' || c.is_control())).then(|| format!("$.\"{key}\""))
}

fn emit(prepared: &Prepared, output: &mut impl Write) -> Result<()> {
    let project = literal(&prepared.project_id);
    let database = literal(&prepared.database_id);
    let collection = literal(&prepared.collection_id);
    let id = literal(&prepared.id);
    let source = prepared.sequence.map_or_else(|| "NULL".to_owned(), |value| value.to_string());
    let identity = format!("{project}, {database}, {collection}, {id}");
    // The reference's DocumentsDB adapter cannot keep a source sequence: it numbers documents in
    // the order they are written. A DocumentsDB record therefore takes the next internal
    // sequence of its collection (the one it already has when it is loaded again), so the
    // default order is the import order, and answers a UUIDv7 `$sequence` (below).
    let documents = format!(
        "EXISTS (SELECT 1 FROM platform_database_catalog d WHERE d.project_id = {project} AND d.id = {database} AND d.type = 'documentsdb')"
    );
    let sequence = format!(
        "CASE WHEN {documents} THEN coalesce(
           (SELECT e.source_sequence FROM platform_data_records e
            WHERE e.project_id = {project} AND e.database_id = {database} AND e.collection_id = {collection} AND e.id = {id}),
           (SELECT coalesce(max(s.last_sequence), 0) + 1 FROM platform_record_sequences s
            WHERE s.project_id = {project} AND s.database_id = {database} AND s.collection_id = {collection}))
         ELSE {source} END"
    );
    let scope = Scope { project: &project, database: &database, collection: &collection };
    // A record loaded again with the same sequence is updated in place, the way the reference's
    // `updateDocument` merges the stored document with the supplied one: the members this file
    // supplies replace the stored ones and every other stored member is kept. A different
    // sequence is a different record (the reference deletes and recreates it), so it is replaced.
    let mut merged = "platform_data_records.response".to_owned();
    for pairs in prepared.members.chunks(JSON_SET_PAIRS) {
        let pairs = pairs
            .iter()
            .map(|path| {
                let path = literal(path);
                format!("{path}, json(excluded.response -> {path})")
            })
            .collect::<Vec<_>>()
            .join(", ");
        merged = format!("json_set({merged}, {pairs})");
    }
    let upsert = format!(
        "ON CONFLICT(project_id, database_id, collection_id, id) DO UPDATE
                  SET source_sequence = excluded.source_sequence,
                      response = CASE WHEN platform_data_records.source_sequence IS excluded.source_sequence
                                      THEN {} ELSE excluded.response END,
                      mutation_token = NULL",
        complete(&scope, &merged),
    );
    let head =
        "INSERT INTO platform_data_records (project_id, database_id, collection_id, id, source_sequence, response)";
    let direct =
        format!("{head} VALUES ({identity}, {sequence}, {}) {upsert};", complete(&scope, &literal(&prepared.response)));
    let document_sequence = format!(
        "UPDATE platform_data_records SET response = json_set(response, '$.\"$sequence\"', {})
         WHERE project_id = {project} AND database_id = {database} AND collection_id = {collection} AND id = {id}
           AND {documents};",
        literal(&prepared.document_sequence)
    );
    if direct.len() <= SQL_STATEMENT_BYTES {
        writeln!(output, "{direct}")?;
        writeln!(output, "{document_sequence}")?;
        return Ok(());
    }

    let digest = format!("{:x}", Sha256::digest(prepared.response.as_bytes()));
    let filter = format!(
        "project_id = {project} AND database_id = {database} AND collection_id = {collection} AND id = {id} AND digest = '{digest}'",
    );
    let mut count = 0;
    let mut remaining = prepared.response.as_str();
    while !remaining.is_empty() {
        // An apostrophe can double in the SQL literal. This fragment size leaves
        // room for keys, quotes, and the insert under the 100 KB statement cap.
        let end = remaining.floor_char_boundary(40_000);
        let (fragment, tail) = remaining.split_at(end);
        writeln!(
            output,
            "INSERT INTO platform_record_import_parts (project_id, database_id, collection_id, id, digest, position, fragment) VALUES ({identity}, '{digest}', {count}, {}) ON CONFLICT DO NOTHING;",
            literal(fragment),
        )?;
        count += 1;
        remaining = tail;
    }
    writeln!(
        output,
        "{head} SELECT {identity}, {sequence}, {} FROM
         (SELECT group_concat(fragment, '') AS imported, count(*) AS parts FROM
           (SELECT fragment FROM platform_record_import_parts WHERE {filter} ORDER BY position))
         WHERE parts = {count} {upsert};",
        complete(&scope, "imported"),
    )?;
    writeln!(output, "DELETE FROM platform_record_import_parts WHERE {filter};")?;
    writeln!(output, "{document_sequence}")?;
    Ok(())
}

pub(crate) struct Scope<'a> {
    pub(crate) project: &'a str,
    pub(crate) database: &'a str,
    pub(crate) collection: &'a str,
}

/// Wraps `document` (an SQL expression yielding the record JSON) so that every available,
/// stored attribute of the collection's schema is present: a missing member takes the
/// attribute's default, or `null` without one. This is what the reference stores for a
/// document created without the attribute (`Database::encode` applies the default) and what
/// it answers for an attribute added after the document (`decode` sets every schema key), and
/// it is the invariant the Worker keeps itself: writes store complete documents and an
/// attribute added later is backfilled (`schema_writes/jobs.rs`). Relationship attributes are
/// virtual here and are left to the read path. A member already present is never touched.
///
/// The schema rows come from `collections-sql`, so a collection must be imported first.
pub(crate) fn complete(scope: &Scope<'_>, document: &str) -> String {
    let Scope { project, database, collection } = scope;
    format!(
        r#"(WITH RECURSIVE missing(step, path, value) AS (
    SELECT row_number() OVER (ORDER BY s.position, s.key), '$."' || s.key || '"', coalesce(s.definition -> '$.default', 'null')
    FROM platform_collection_schema s
    WHERE s.project_id = {project} AND s.database_id = {database} AND s.collection_id = {collection} AND s.kind = 'attribute'
      AND coalesce(s.definition ->> '$.type', '') <> 'relationship'
      AND coalesce(s.definition ->> '$.status', 'available') = 'available'
      AND instr(s.key, '"') = 0 AND instr(s.key, char(92)) = 0),
  filled(step, document) AS (
    SELECT 0, {document}
    UNION ALL
    SELECT filled.step + 1, CASE WHEN json_type(filled.document, missing.path) IS NULL
                                 THEN json_set(filled.document, missing.path, json(missing.value)) ELSE filled.document END
    FROM filled JOIN missing ON missing.step = filled.step + 1)
  SELECT document FROM filled ORDER BY step DESC LIMIT 1)"#
    )
}

/// One statement per imported `(project, database)` scope. It reads the schema
/// rows `collections-sql` wrote and the record values this file wrote, so it
/// must run last.
///
/// `platform_record_relations` only indexes `manyToMany` relations, the way the
/// live write path does: a scalar relation's inverse key lives in the peer's
/// record JSON, and `cascade.rs` reads `onDelete`/`relationType` from
/// `platform_collection_schema` rather than from the junction row. For a
/// two-way relation both sides derive the same row and the primary key collapses
/// it; a one-way relation is derived from its declaring (parent) side only.
/// The side decides the orientation, exactly like `relations::plan`:
/// `side='parent'` stores `key -> twoWayKey`, any other side stores
/// `twoWayKey -> key`. A pair whose parent or child record was not imported is
/// skipped: the table's foreign keys reject it, and keeping a dangling edge is
/// not useful.
fn emit_relations(scopes: &BTreeSet<(String, String)>, output: &mut impl Write) -> Result<()> {
    for (project, database) in scopes {
        let project = literal(project);
        let database = literal(database);
        writeln!(
            output,
            r#"WITH derived(parent_collection_id, parent_key, parent_id, child_collection_id, child_key, child_id, source_at) AS (
  SELECT CASE WHEN json_extract(a.definition,'$.side')='parent' THEN d.collection_id ELSE json_extract(a.definition,'$.relatedCollection') END,
         CASE WHEN json_extract(a.definition,'$.side')='parent' THEN a.key ELSE json_extract(a.definition,'$.twoWayKey') END,
         CASE WHEN json_extract(a.definition,'$.side')='parent' THEN d.id ELSE CASE WHEN item.type='object' THEN json_extract(item.value,'$."$id"') ELSE item.value END END,
         CASE WHEN json_extract(a.definition,'$.side')='parent' THEN json_extract(a.definition,'$.relatedCollection') ELSE d.collection_id END,
         CASE WHEN json_extract(a.definition,'$.side')='parent' THEN json_extract(a.definition,'$.twoWayKey') ELSE a.key END,
         CASE WHEN json_extract(a.definition,'$.side')='parent' THEN CASE WHEN item.type='object' THEN json_extract(item.value,'$."$id"') ELSE item.value END ELSE d.id END,
         json_extract(d.response,'$."$updatedAt"')
  FROM platform_data_records d
  JOIN platform_collection_schema a
    ON a.project_id=d.project_id AND a.database_id=d.database_id
   AND a.collection_id=d.collection_id AND a.kind='attribute'
   AND json_extract(a.definition,'$.type')='relationship'
   AND json_extract(a.definition,'$.relationType')='manyToMany'
   AND coalesce(json_extract(a.definition,'$.status'),'available')='available'
   AND json_extract(a.definition,'$.relatedCollection') IS NOT NULL
   AND json_extract(a.definition,'$.twoWayKey') IS NOT NULL
  JOIN json_each(d.response) AS member ON member.key=a.key
  JOIN json_each(member.value) AS item ON member.type='array'
   AND (item.type='text' OR (item.type='object' AND json_type(item.value,'$."$id"')='text'))
  WHERE d.project_id={project} AND d.database_id={database}
)
INSERT INTO platform_record_relations
  (project_id, database_id, parent_collection_id, parent_key, parent_id,
   child_collection_id, child_key, child_id, created_at)
SELECT {project}, {database}, m.parent_collection_id, m.parent_key, m.parent_id,
       m.child_collection_id, m.child_key, CAST(m.child_id AS TEXT),
       coalesce(
         (SELECT coalesce(strftime('%Y-%m-%dT%H:%M:%fZ',json_extract(p.response,'$."$updatedAt"')),json_extract(p.response,'$."$updatedAt"'))
          FROM platform_data_records p
          WHERE p.project_id={project} AND p.database_id={database}
            AND p.collection_id=m.parent_collection_id AND p.id=m.parent_id),
         coalesce(strftime('%Y-%m-%dT%H:%M:%fZ',m.source_at),m.source_at),
         strftime('%Y-%m-%dT%H:%M:%fZ','now'))
FROM (SELECT DISTINCT * FROM derived) AS m
WHERE m.parent_id IS NOT NULL AND m.child_id IS NOT NULL
  AND m.parent_collection_id IS NOT NULL AND m.child_collection_id IS NOT NULL
  AND m.parent_key IS NOT NULL AND m.child_key IS NOT NULL
  AND length(m.parent_id) BETWEEN 1 AND 36 AND length(m.child_id) BETWEEN 1 AND 36
  AND m.parent_id NOT GLOB '*[^A-Za-z0-9._-]*' AND m.child_id NOT GLOB '*[^A-Za-z0-9._-]*'
  AND substr(m.parent_id,1,1) GLOB '[A-Za-z0-9]' AND substr(m.child_id,1,1) GLOB '[A-Za-z0-9]'
  AND EXISTS (
        SELECT 1 FROM platform_data_records parent_record
        WHERE parent_record.project_id={project} AND parent_record.database_id={database}
          AND parent_record.collection_id=m.parent_collection_id AND parent_record.id=m.parent_id)
  AND EXISTS (
        SELECT 1 FROM platform_data_records child_record
        WHERE child_record.project_id={project} AND child_record.database_id={database}
          AND child_record.collection_id=m.child_collection_id AND child_record.id=m.child_id)
ORDER BY m.parent_collection_id, m.parent_key, m.parent_id,
         m.child_collection_id, m.child_key, m.child_id
ON CONFLICT DO NOTHING;"#
        )?;
    }
    Ok(())
}

fn valid_id(id: &str) -> bool {
    id.len() <= 36
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sql(input: &str) -> Result<String> {
        let mut output = Vec::new();
        write_sql(input.as_bytes(), &mut output)?;
        Ok(String::from_utf8(output).unwrap())
    }

    const RECORD: &str = r#"{"projectId":"p","document":{"$id":"r","$databaseId":"d","$collectionId":"c","$sequence":"7","$createdAt":"2026-01-01T00:00:00.000+00:00","$updatedAt":"2026-01-01T00:00:00.000+00:00","$permissions":[],"tag":"it's","count":null}}"#;

    #[test]
    fn a_reloaded_record_merges_the_supplied_members() {
        let sql = sql(RECORD).unwrap();
        let insert = sql.lines().take_while(|line| !line.starts_with("WITH derived")).collect::<Vec<_>>().join("\n");
        // Same sequence: the stored document keeps every member this file does not supply.
        assert!(
            insert.contains("CASE WHEN platform_data_records.source_sequence IS excluded.source_sequence"),
            "{insert}"
        );
        assert!(
            insert.contains(
                r#"json_set(platform_data_records.response, '$."$id"', json(excluded.response -> '$."$id"'), "#
            ),
            "{insert}"
        );
        assert!(insert.contains(r#"'$."tag"', json(excluded.response -> '$."tag"'), '$."count"', json(excluded.response -> '$."count"')"#), "{insert}");
        // A different sequence is a different record and replaces it.
        assert!(insert.contains("ELSE excluded.response END"), "{insert}");
        assert!(insert.contains(r#""tag":"it''s""#), "{insert}");
    }

    #[test]
    fn missing_schema_attributes_are_completed_on_insert_and_merge() {
        let sql = sql(RECORD).unwrap();
        // Once for the inserted document, once for the merged one.
        assert_eq!(sql.matches("WITH RECURSIVE missing(step, path, value)").count(), 2, "{sql}");
        assert!(
            sql.contains(
                "WHERE s.project_id = 'p' AND s.database_id = 'd' AND s.collection_id = 'c' AND s.kind = 'attribute'"
            ),
            "{sql}"
        );
        assert!(sql.contains("coalesce(s.definition -> '$.default', 'null')"), "{sql}");
        assert!(sql.contains("<> 'relationship'"), "{sql}");
        assert!(sql.contains("AND instr(s.key, char(92)) = 0"), "{sql}");
        assert!(sql.contains("CASE WHEN json_type(filled.document, missing.path) IS NULL"), "{sql}");
    }

    #[test]
    fn a_wide_record_nests_json_set_calls() {
        let fields = (0..130).map(|index| format!(r#","f{index}":{index}"#)).collect::<String>();
        let input = RECORD.replace(r#","count":null"#, &fields);
        let sql = sql(&input).unwrap();
        // 7 system members + tag + 130 fields = 138 members, 60 pairs per call.
        assert_eq!(sql.matches("json_set(json_set(json_set(platform_data_records.response, ").count(), 1, "{sql}");
    }

    #[test]
    fn a_large_record_completes_the_reassembled_document() {
        let input = RECORD.replace(r#""count":null"#, &format!(r#""blob":"{}""#, "x".repeat(150_000)));
        let sql = sql(&input).unwrap();
        assert!(sql.contains("SELECT group_concat(fragment, '') AS imported, count(*) AS parts"), "{sql}");
        assert!(sql.contains("SELECT 0, imported"));
        assert!(sql.contains("WHERE parts = 4 ON CONFLICT"));
    }

    #[test]
    fn a_documents_record_takes_the_next_sequence_and_a_stable_uuid_v7() {
        let sql = sql(RECORD).unwrap();
        // The internal sequence of a DocumentsDB record follows the import order.
        assert!(sql.contains("d.type = 'documentsdb')"), "{sql}");
        assert!(sql.contains("SELECT coalesce(max(s.last_sequence), 0) + 1 FROM platform_record_sequences s"), "{sql}");
        assert!(sql.contains("ELSE 7 END"), "{sql}");
        let uuid = document_sequence("2026-01-01T00:00:00.000+00:00", ["p", "d", "c", "r"]);
        assert!(sql.contains(&format!(r#"json_set(response, '$."$sequence"', '{uuid}')"#)), "{sql}");
        assert!(uuid_text(&uuid), "{uuid}");
        // Version 7, RFC 9562 variant, and the creation time in the first 48 bits.
        assert_eq!(&uuid[14..15], "7");
        assert!(matches!(&uuid[19..20], "8" | "9" | "a" | "b"), "{uuid}");
        let millis =
            u64::from_str_radix(&uuid[..8], 16).unwrap() << 16 | u64::from_str_radix(&uuid[9..13], 16).unwrap();
        assert_eq!(millis, 1_767_225_600_000);
        assert_eq!(uuid, document_sequence("2026-01-01T00:00:00.000+00:00", ["p", "d", "c", "r"]));
        assert_ne!(uuid, document_sequence("2026-01-01T00:00:00.000+00:00", ["p", "d", "c", "other"]));
    }

    #[test]
    fn a_documents_export_keeps_its_uuid_sequence() {
        let input = RECORD.replace(r#""$sequence":"7""#, r#""$sequence":"01a21c46-6697-71a3-afc9-432e32cb43e2""#);
        let sql = sql(&input).unwrap();
        assert!(sql.contains("ELSE NULL END"), "{sql}");
        assert!(sql.contains("'01a21c46-6697-71a3-afc9-432e32cb43e2')"), "{sql}");
    }

    #[test]
    fn a_member_that_cannot_be_a_json_path_is_refused() {
        assert!(sql(&RECORD.replace(r#""tag":"#, r#""ta\"g":"#)).is_err());
        assert!(sql(&RECORD.replace(r#""tag":"#, r#""ta\\g":"#)).is_err());
    }
}
