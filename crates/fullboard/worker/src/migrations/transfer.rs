use std::collections::BTreeMap;

use chrono::{DateTime, SecondsFormat, Utc};
use md5::{Digest, Md5};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Env, HttpMetadata, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::jobs::{self, Draft};
use super::{Grant, invalid_parameter, query_invalid};
use crate::{
    access::Denial,
    compat,
    database_queries::{Catalog, QueryPlan},
    databases::{Family, valid_id},
    http, identifiers, permissions, records,
    storage::{encryption, keys},
};

const TABLES_RESOURCES: &[&str] = &["database", "table", "index", "column", "row"];
const DOCUMENTS_RESOURCES: &[&str] = &["documentsdb", "collection", "index", "document"];
const VECTORS_RESOURCES: &[&str] = &["vectorsdb", "collection", "attribute", "index", "document"];
const INTERNALS: &[&str] = &["$id", "$permissions", "$createdAt", "$updatedAt"];
const IMPORT_LIMIT: usize = 20_000_000;
const EXPORT_LIMIT: usize = 5000;

fn stored_limit() -> u64 {
    IMPORT_LIMIT as u64 + encryption::segments(IMPORT_LIMIT as u64) * encryption::OVERHEAD
}

#[derive(Clone, Copy)]
pub(super) enum Format {
    Json,
    Csv,
}

impl Format {
    fn name(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::Csv => "CSV",
        }
    }

    fn mime(self) -> &'static str {
        match self {
            Self::Json => "application/json",
            Self::Csv => "text/csv",
        }
    }
}

#[derive(Deserialize)]
struct StoredFile {
    object_key: String,
    response: String,
}

#[derive(Deserialize)]
struct DatabaseRow {
    #[serde(rename = "type")]
    kind: String,
    internal_id: String,
}

#[derive(Deserialize)]
struct CollectionRow {
    internal_id: String,
}

#[derive(Deserialize)]
struct AttributeRow {
    definition: String,
}

pub(super) async fn create_import(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant,
    format: Format,
) -> Result<Response> {
    let plan = http::format_plan(request, env)?;
    let mut body = match super::body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    if let Err(error) =
        compat::shape_request(&plan, migration_action(format, true), &mut body, &compat::Context::default())
    {
        return http::request_error(error);
    }
    let Some(bucket_id) = super::text(&body, "bucketId", 1, 36).filter(|id| valid_id(id)) else {
        return invalid_parameter("bucketId");
    };
    let Some(file_id) = super::text(&body, "fileId", 1, 36).filter(|id| valid_id(id)) else {
        return invalid_parameter("fileId");
    };
    let Some(database_id) = super::text(&body, "databaseId", 1, 36).filter(|id| valid_id(id)) else {
        return invalid_parameter("databaseId");
    };
    let Some(collection_id) = super::text(&body, "collectionId", 1, 36).filter(|id| valid_id(id)) else {
        return invalid_parameter("collectionId");
    };
    let Some(internal_file) = super::boolean(&body, "internalFile", false) else {
        return invalid_parameter("internalFile");
    };
    let on_duplicate = super::text(&body, "onDuplicate", 1, 16).unwrap_or_else(|| "fail".to_owned());
    if !matches!(on_duplicate.as_str(), "fail" | "skip" | "overwrite") {
        return invalid_parameter("onDuplicate");
    }
    let (database, collection, family) =
        match resolve_collection(db, &grant.project, &database_id, &collection_id).await? {
            Ok(value) => value,
            Err(response) => return Ok(response),
        };
    let parent_type = parent_resource_type(family);
    let (file_project, file) = match resolve_import_file(db, grant, &bucket_id, &file_id, internal_file).await? {
        Ok(file) => file,
        Err(response) => return Ok(response),
    };
    if !grant.has_any(grant.data_write(parent_type)) {
        return Denial::Scope { names: grant.data_write(parent_type), role: "applications" }.response();
    }
    if !internal_file && !grant.has_any(&["files.read"]) {
        return Denial::Scope { names: &["files.read"], role: "applications" }.response();
    }
    let size = serde_json::from_str::<Value>(&file.response)
        .ok()
        .and_then(|model| model.get("sizeActual").and_then(Value::as_u64))
        .unwrap_or(0);
    let options = json!({
        "bucketId": "default",
        "fileProject": file_project,
        "fileId": file_id,
        "objectKey": file.object_key,
        "size": size,
        "onDuplicate": on_duplicate,
        "actor": grant.actor,
        "scopes": if grant.is_key() { json!(grant.scopes) } else { Value::Null },
    });
    let mut draft = Draft::new(format.name(), "Appwrite");
    draft.resources = resources(family).iter().map(|resource| (*resource).to_owned()).collect();
    draft.resource_id = collection_id;
    draft.resource_internal_id = collection.internal_id;
    draft.resource_type = "collection".to_owned();
    draft.parent_resource_id = database_id;
    draft.parent_resource_internal_id = database.internal_id;
    draft.parent_resource_type = parent_type.to_owned();
    draft.destination_resource_id = draft.parent_resource_id.clone();
    draft.destination_resource_internal_id = draft.parent_resource_internal_id.clone();
    draft.destination_resource_type = draft.parent_resource_type.clone();
    draft.options = options;
    let model = jobs::create(db, &grant.project, draft).await?;
    Ok(http::json_response_shaped(plan.selection(), "migration", &compat::Context::default(), &model)?
        .with_status(202))
}

pub(super) async fn create_export(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant,
    format: Format,
) -> Result<Response> {
    let plan = http::format_plan(request, env)?;
    let mut body = match super::body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    if let Err(error) =
        compat::shape_request(&plan, migration_action(format, false), &mut body, &compat::Context::default())
    {
        return http::request_error(error);
    }
    let Some(database_id) = super::text(&body, "databaseId", 1, 36).filter(|id| valid_id(id)) else {
        return invalid_parameter("databaseId");
    };
    let Some(collection_id) = super::text(&body, "collectionId", 1, 36).filter(|id| valid_id(id)) else {
        return invalid_parameter("collectionId");
    };
    let Some(filename) = super::text(&body, "filename", 1, 255) else {
        return invalid_parameter("filename");
    };
    let columns = match body.get("columns") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => {
            let Some(columns) = values
                .iter()
                .map(|value| value.as_str().filter(|value| value.chars().count() <= 128).map(str::to_owned))
                .collect::<Option<Vec<_>>>()
            else {
                return invalid_parameter("columns");
            };
            columns
        }
        _ => return invalid_parameter("columns"),
    };
    let queries = match body.get("queries") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => {
            let Some(queries) =
                values.iter().map(|value| value.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>()
            else {
                return invalid_parameter("queries");
            };
            queries
        }
        _ => return invalid_parameter("queries"),
    };
    let Some(notify) = super::boolean(&body, "notify", true) else {
        return invalid_parameter("notify");
    };
    let delimiter = match body.get("delimiter") {
        None | Some(Value::Null) => ",".to_owned(),
        Some(Value::String(value)) if value.chars().count() == 1 => value.clone(),
        _ => return invalid_parameter("delimiter"),
    };
    let enclosure = match body.get("enclosure") {
        None | Some(Value::Null) => "\"".to_owned(),
        Some(Value::String(value)) if value.chars().count() == 1 => value.clone(),
        _ => return invalid_parameter("enclosure"),
    };
    let escape = match body.get("escape") {
        None | Some(Value::Null) => "\"".to_owned(),
        Some(Value::String(value)) if value.chars().count() == 1 => value.clone(),
        _ => return invalid_parameter("escape"),
    };
    let Some(header) = super::boolean(&body, "header", true) else {
        return invalid_parameter("header");
    };
    let (database, collection, family) =
        match resolve_collection(db, &grant.project, &database_id, &collection_id).await? {
            Ok(value) => value,
            Err(response) => return Ok(response),
        };
    if matches!(format, Format::Csv) && family == Family::Documents {
        return http::error(
            400,
            "migration_database_type_unsupported",
            "The specified database type is not supported for CSV import or export operations.",
        );
    }
    let record_columns = records::columns(db, &[&grant.project, &database_id, &collection_id]).await?;
    if !queries.is_empty() {
        match QueryPlan::mutation(&queries, Catalog::Records(&record_columns, family), 3) {
            Ok(_) => (),
            Err(_) => return query_invalid("Invalid query"),
        }
    }
    let parent_type = parent_resource_type(family);
    if !grant.has_any(grant.data_read(parent_type)) {
        return Denial::Scope { names: grant.data_read(parent_type), role: "applications" }.response();
    }
    let options = json!({
        "bucketId": "default",
        "filename": filename,
        "columns": columns,
        "queries": queries,
        "delimiter": delimiter,
        "enclosure": enclosure,
        "escape": escape,
        "header": header,
        "notify": notify,
        "actor": grant.actor,
        "scopes": if grant.is_key() { json!(grant.scopes) } else { Value::Null },
    });
    let mut draft = Draft::new("Appwrite", format.name());
    draft.resources = resources(family).iter().map(|resource| (*resource).to_owned()).collect();
    draft.resource_id = collection_id;
    draft.resource_internal_id = collection.internal_id;
    draft.resource_type = "collection".to_owned();
    draft.parent_resource_id = database_id;
    draft.parent_resource_internal_id = database.internal_id;
    draft.parent_resource_type = parent_type.to_owned();
    draft.options = options;
    let model = jobs::create(db, &grant.project, draft).await?;
    Ok(http::json_response_shaped(plan.selection(), "migration", &compat::Context::default(), &model)?
        .with_status(202))
}

/// The reference action id a transfer uses in the request filters.
fn migration_action(format: Format, import: bool) -> &'static str {
    match (format, import) {
        (Format::Csv, true) => "migrations.createCSVImport",
        (Format::Json, true) => "migrations.createJSONImport",
        (Format::Csv, false) => "migrations.createCSVExport",
        (Format::Json, false) => "migrations.createJSONExport",
    }
}

const BATCH_ROWS: u32 = 100;

/// Run one claimed batch. The claim lease and idempotency key live in the job row; `jobs::save`
/// only publishes the new response while the lease is still ours.
pub(super) async fn run_batch(env: &Env, db: &D1Database, grant: &Grant, claim: &mut jobs::Claim) -> Result<()> {
    let project = grant.project.clone();
    let source = claim.model.get("source").and_then(Value::as_str).unwrap_or_default().to_owned();
    let destination = claim.model.get("destination").and_then(Value::as_str).unwrap_or_default().to_owned();
    if destination == "JSON" || destination == "CSV" {
        let job_id = claim.id.clone();
        let outcome = export(
            env,
            db,
            grant,
            &mut claim.model,
            &job_id,
            if destination == "CSV" { Format::Csv } else { Format::Json },
        )
        .await;
        let previous_total = claim.total;
        return save_outcome(db, grant, claim, outcome, previous_total).await;
    }
    if source == "JSON" || source == "CSV" {
        let start = claim.processed;
        let outcome =
            import_batch(env, db, grant, &claim.model, if source == "CSV" { Format::Csv } else { Format::Json }, start)
                .await;
        return save_batch(db, grant, claim, outcome).await;
    }
    let message = if super::providers::is_provider(&source) {
        super::PROVIDER_UNAVAILABLE.to_owned()
    } else {
        "The migration source is not supported in this deployment.".to_owned()
    };
    set_errors(&mut claim.model, vec![error_entry(400, &message, None)]);
    set_counters(&mut claim.model, "row", 0, &Counters::default());
    let id = claim.id.clone();
    let token = claim.token.clone();
    jobs::save(db, &project, &id, &token, &mut claim.model, 0, 0, "failed", "finished").await?;
    Ok(())
}

async fn save_outcome(
    db: &D1Database,
    grant: &Grant,
    claim: &mut jobs::Claim,
    outcome: std::result::Result<Report, String>,
    previous_total: u32,
) -> Result<()> {
    match outcome {
        Ok(report) => {
            set_counters(&mut claim.model, &report.resource, report.total, &report.counters);
            set_errors(&mut claim.model, report.errors);
            let id = claim.id.clone();
            let token = claim.token.clone();
            jobs::save(
                db,
                &grant.project,
                &id,
                &token,
                &mut claim.model,
                report.total,
                report.total,
                report.status,
                "finished",
            )
            .await?;
        }
        Err(message) => {
            let total = previous_total;
            set_errors(&mut claim.model, vec![error_entry(500, &message, None)]);
            set_counters(&mut claim.model, "row", total, &Counters::default());
            let id = claim.id.clone();
            let token = claim.token.clone();
            jobs::save(db, &grant.project, &id, &token, &mut claim.model, 0, total, "failed", "finished").await?;
        }
    }
    Ok(())
}

async fn save_batch(
    db: &D1Database,
    grant: &Grant,
    claim: &mut jobs::Claim,
    outcome: std::result::Result<BatchReport, String>,
) -> Result<()> {
    match outcome {
        Ok(report) => {
            let resource = report.resource.clone();
            let mut counters = counters_from(&claim.model, &resource);
            counters.add(&report.counters);
            set_counters(&mut claim.model, &resource, report.total, &counters);
            let mut errors = errors_from(&claim.model);
            errors.extend(report.errors);
            set_errors(&mut claim.model, errors.clone());
            let (status, stage) = if report.more {
                ("pending", "migrating")
            } else if errors.is_empty() {
                ("completed", "finished")
            } else {
                ("failed", "finished")
            };
            let id = claim.id.clone();
            let token = claim.token.clone();
            jobs::save(
                db,
                &grant.project,
                &id,
                &token,
                &mut claim.model,
                report.processed,
                report.total,
                status,
                stage,
            )
            .await?;
        }
        Err(message) => {
            set_errors(&mut claim.model, vec![error_entry(400, &message, None)]);
            set_counters(&mut claim.model, "row", 0, &Counters::default());
            let id = claim.id.clone();
            let token = claim.token.clone();
            jobs::save(db, &grant.project, &id, &token, &mut claim.model, 0, 0, "failed", "finished").await?;
        }
    }
    Ok(())
}

fn counters_from(model: &Value, resource: &str) -> Counters {
    let counters = model.get("statusCounters").and_then(|value| value.get(resource));
    Counters {
        success: counters.and_then(|value| value.get("success")).and_then(Value::as_u64).unwrap_or(0) as u32,
        skip: counters.and_then(|value| value.get("skip")).and_then(Value::as_u64).unwrap_or(0) as u32,
        error: counters.and_then(|value| value.get("error")).and_then(Value::as_u64).unwrap_or(0) as u32,
    }
}

fn errors_from(model: &Value) -> Vec<String> {
    model
        .get("errors")
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

fn set_errors(model: &mut Value, errors: Vec<String>) {
    if let Some(object) = model.as_object_mut() {
        object.insert("errors".to_owned(), json!(errors));
    }
}

fn set_counters(model: &mut Value, resource: &str, total: u32, counters: &Counters) {
    if let Some(object) = model.as_object_mut() {
        object.insert("statusCounters".to_owned(), status_counters(resource, total, counters));
        object.insert("resourceData".to_owned(), resource_data(resource, counters));
    }
}

struct Report {
    resource: String,
    total: u32,
    counters: Counters,
    errors: Vec<String>,
    status: &'static str,
}

#[derive(Default)]
struct Counters {
    success: u32,
    skip: u32,
    error: u32,
}

impl Counters {
    fn add(&mut self, other: &Counters) {
        self.success += other.success;
        self.skip += other.skip;
        self.error += other.error;
    }
}

struct BatchReport {
    resource: String,
    total: u32,
    processed: u32,
    counters: Counters,
    errors: Vec<String>,
    more: bool,
}

fn status_counters(resource: &str, total: u32, counters: &Counters) -> Value {
    let pending = total.saturating_sub(counters.success + counters.skip + counters.error);
    json!({
        resource: {
            "pending": pending,
            "success": counters.success,
            "error": counters.error,
            "skip": counters.skip,
            "processing": 0,
            "warning": 0
        }
    })
}

fn resource_data(resource: &str, counters: &Counters) -> Value {
    let mut statuses = Map::new();
    if counters.success > 0 {
        statuses.insert("success".to_owned(), json!(counters.success.to_string()));
    }
    if counters.skip > 0 {
        statuses.insert("skip".to_owned(), json!(counters.skip.to_string()));
    }
    if counters.error > 0 {
        statuses.insert("error".to_owned(), json!(counters.error.to_string()));
    }
    json!({resource: Value::Object(statuses)})
}

fn error_entry(code: u16, message: &str, resource_id: Option<&str>) -> String {
    json!({
        "code": code,
        "message": message,
        "resourceName": "row",
        "resourceGroup": "databases",
        "resourceId": resource_id,
        "trace": null
    })
    .to_string()
}

fn resources(family: Family) -> &'static [&'static str] {
    match family {
        Family::Documents => DOCUMENTS_RESOURCES,
        Family::Vectors => VECTORS_RESOURCES,
        Family::Legacy | Family::Tables => TABLES_RESOURCES,
    }
}

fn parent_resource_type(family: Family) -> &'static str {
    match family {
        Family::Documents => "documentsdb",
        Family::Vectors => "vectorsdb",
        Family::Legacy | Family::Tables => "database",
    }
}

fn record_resource(family: Family) -> &'static str {
    match family {
        Family::Documents | Family::Vectors => "document",
        Family::Legacy | Family::Tables => "row",
    }
}

fn family(kind: &str) -> Option<Family> {
    match kind {
        "legacy" => Some(Family::Legacy),
        "tablesdb" => Some(Family::Tables),
        "documentsdb" => Some(Family::Documents),
        "vectorsdb" => Some(Family::Vectors),
        _ => None,
    }
}

async fn resolve_collection(
    db: &D1Database,
    project: &str,
    database_id: &str,
    collection_id: &str,
) -> Result<std::result::Result<(DatabaseRow, CollectionRow, Family), Response>> {
    let database = db
        .prepare(
            "SELECT type, CAST(coalesce(source_sequence, id) AS TEXT) AS internal_id
             FROM platform_database_catalog WHERE project_id = ?1 AND id = ?2",
        )
        .bind_refs([project, database_id].map(D1Type::Text).iter())?
        .first::<DatabaseRow>(None)
        .await?;
    let Some(database) = database else {
        return Ok(Err(jobs::resource_missing("database", database_id)?));
    };
    let Some(family) = family(&database.kind) else {
        return Ok(Err(jobs::resource_missing("database", database_id)?));
    };
    let collection = db
        .prepare(
            "SELECT CAST(coalesce(source_sequence, rowid) AS TEXT) AS internal_id
             FROM platform_collection_catalog
             WHERE project_id = ?1 AND database_id = ?2 AND id = ?3",
        )
        .bind_refs([project, database_id, collection_id].map(D1Type::Text).iter())?
        .first::<CollectionRow>(None)
        .await?;
    let Some(collection) = collection else {
        return Ok(Err(jobs::resource_missing("collection", collection_id)?));
    };
    Ok(Ok((database, collection, family)))
}

async fn resolve_import_file(
    db: &D1Database,
    grant: &Grant,
    bucket_id: &str,
    file_id: &str,
    internal: bool,
) -> Result<std::result::Result<(String, StoredFile), Response>> {
    let project = grant.project.as_str();
    if internal {
        if let Some(file) = find_file(db, "console", "default", file_id).await? {
            if !grant.actor.is_empty() && file.0 == grant.actor {
                return Ok(Ok(("console".to_owned(), file.1)));
            }
            return Ok(Err(jobs::resource_missing("file", file_id)?));
        }
        if bucket_exists(db, project, "default").await? {
            if let Some((_, file)) = find_file(db, project, "default", file_id).await? {
                return Ok(Ok((project.to_owned(), file)));
            }
            return Ok(Err(jobs::resource_missing("file", file_id)?));
        }
        if bucket_exists(db, "console", "default").await? {
            return Ok(Err(jobs::resource_missing("file", file_id)?));
        }
        return Ok(Err(jobs::resource_missing("bucket", bucket_id)?));
    }
    if !bucket_exists(db, project, bucket_id).await? {
        return Ok(Err(jobs::resource_missing("bucket", bucket_id)?));
    }
    match find_file(db, project, bucket_id, file_id).await? {
        Some((_, file)) => Ok(Ok((project.to_owned(), file))),
        None => Ok(Err(jobs::resource_missing("file", file_id)?)),
    }
}

async fn bucket_exists(db: &D1Database, project: &str, bucket: &str) -> Result<bool> {
    Ok(db
        .prepare("SELECT 1 AS present FROM platform_storage_buckets WHERE project_id = ?1 AND id = ?2")
        .bind_refs([project, bucket].map(D1Type::Text).iter())?
        .first::<u8>(Some("present"))
        .await?
        == Some(1))
}

async fn find_file(db: &D1Database, project: &str, bucket: &str, id: &str) -> Result<Option<(String, StoredFile)>> {
    #[derive(Deserialize)]
    struct Row {
        actor_id: String,
        object_key: String,
        response: String,
    }
    let row = db
        .prepare(
            "SELECT actor_id, object_key, response FROM platform_storage_files
             WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3 AND state = 'ready'",
        )
        .bind_refs([project, bucket, id].map(D1Type::Text).iter())?
        .first::<Row>(None)
        .await?;
    Ok(row.map(|row| (row.actor_id, StoredFile { object_key: row.object_key, response: row.response })))
}

#[derive(Deserialize, Clone)]
struct Attribute {
    key: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    array: bool,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    default: Value,
    #[serde(default)]
    encrypt: bool,
    #[serde(default)]
    filters: Vec<String>,
    status: Option<String>,
    size: Option<usize>,
    signed: Option<bool>,
    format: Option<String>,
    #[serde(default)]
    elements: Vec<String>,
    min: Option<Value>,
    max: Option<Value>,
    #[serde(rename = "relationType")]
    relation_type: Option<String>,
    #[serde(default)]
    two_way: bool,
    side: Option<String>,
}

impl Attribute {
    fn encrypts(&self) -> bool {
        self.encrypt || self.filters.iter().any(|filter| filter == "encrypt")
    }

    fn stores_relation_key(&self) -> bool {
        let parent = self.side.as_deref().unwrap_or("parent") == "parent";
        match self.relation_type.as_deref().unwrap_or("oneToOne") {
            "oneToOne" => parent || self.two_way,
            "oneToMany" => !parent,
            "manyToOne" => parent,
            "manyToMany" => false,
            _ => true,
        }
    }

    fn available(&self) -> bool {
        self.status.as_deref().is_none_or(|status| status == "available")
    }
}

async fn load_attributes(db: &D1Database, project: &str, database: &str, collection: &str) -> Result<Vec<Attribute>> {
    let rows = db
        .prepare(
            "SELECT definition FROM platform_collection_schema
             WHERE project_id = ?1 AND database_id = ?2 AND collection_id = ?3 AND kind = 'attribute'
             ORDER BY position",
        )
        .bind_refs([project, database, collection].map(D1Type::Text).iter())?
        .all()
        .await?
        .results::<AttributeRow>()?;
    rows.into_iter().map(|row| serde_json::from_str(&row.definition).map_err(worker::Error::from)).collect()
}

async fn import_batch(
    env: &Env,
    db: &D1Database,
    grant: &Grant,
    model: &Value,
    format: Format,
    start: u32,
) -> std::result::Result<BatchReport, String> {
    let options = model.get("options").cloned().unwrap_or_else(|| json!({}));
    let object_key = options.get("objectKey").and_then(Value::as_str).ok_or("Missing import file path.")?;
    let file_project = options.get("fileProject").and_then(Value::as_str).unwrap_or(&grant.project);
    let on_duplicate = options.get("onDuplicate").and_then(Value::as_str).unwrap_or("fail");
    let database_id = model
        .get("parentResourceId")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or("The migration has no target database.")?;
    let collection_id = model
        .get("resourceId")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or("The migration has no target collection.")?;
    let (_, _, family) = resolve_collection(db, &grant.project, database_id, collection_id)
        .await
        .map_err(|error| error.to_string())?
        .map_err(|_| "The target database or collection no longer exists.".to_owned())?;
    if file_project != grant.project && file_project != "console" {
        return Err("The import file belongs to another project.".to_owned());
    }
    if file_project == "console" && grant.actor.is_empty() {
        return Err("The import file is not owned by this caller.".to_owned());
    }
    let attributes =
        load_attributes(db, &grant.project, database_id, collection_id).await.map_err(|error| error.to_string())?;
    let bytes = read_object(env, object_key).await?;
    let rows = match format {
        Format::Json => match json_rows(&bytes) {
            Ok(rows) => rows,
            Err(message) => return Err(message),
        },
        Format::Csv => match csv_rows(&bytes, &attributes) {
            Ok(rows) => rows,
            Err(message) => return Err(message),
        },
    };
    let total = rows.len() as u32;
    if start >= total {
        return Ok(BatchReport {
            resource: record_resource(family).to_owned(),
            total,
            processed: total,
            counters: Counters::default(),
            errors: Vec::new(),
            more: false,
        });
    }
    let take = (total - start).min(BATCH_ROWS) as usize;
    let mut counters = Counters::default();
    let mut errors = Vec::new();
    let mut sequence =
        next_sequence(db, &grant.project, database_id, collection_id).await.map_err(|error| error.to_string())?;
    let now = super::now().map_err(|error| error.to_string())?;
    let mut stop = false;
    let mut attempted = 0u32;
    for (offset, row) in rows.into_iter().skip(start as usize).take(take).enumerate() {
        attempted += 1;
        if stop {
            counters.skip += 1;
            continue;
        }
        let index = start as usize + offset;
        let effective = if effective_on_duplicate(on_duplicate, start) { "skip" } else { on_duplicate };
        match store_row(
            env,
            db,
            &grant.project,
            database_id,
            collection_id,
            &attributes,
            row,
            effective,
            sequence,
            &now,
        )
        .await
        {
            Ok(outcome) => match outcome {
                RowOutcome::Created | RowOutcome::Overwritten => {
                    counters.success += 1;
                    sequence += 1;
                }
                RowOutcome::Skipped => counters.skip += 1,
            },
            Err(message) => {
                counters.error += 1;
                errors.push(error_entry(400, &message, Some(&format!("item-{index}"))));
                if on_duplicate == "fail" {
                    stop = true;
                }
            }
        }
    }
    let processed = start + attempted;
    Ok(BatchReport {
        resource: record_resource(family).to_owned(),
        total,
        processed,
        counters,
        errors,
        more: processed < total,
    })
}

/// A replayed claim can revisit rows a previous attempt already wrote when its acknowledgement was
/// lost. Treat them as duplicates instead of failing the whole job again.
fn effective_on_duplicate(on_duplicate: &str, start: u32) -> bool {
    on_duplicate == "fail" && start > 0
}

#[derive(Clone)]
enum Cell {
    Json(Value),
    Text(String),
}

type Row = BTreeMap<String, Cell>;

fn json_rows(bytes: &[u8]) -> std::result::Result<Vec<Row>, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| "Invalid JSON import file.".to_owned())?;
    let Value::Array(items) = value else {
        return Err("Invalid JSON import file: expected an array of objects.".to_owned());
    };
    let mut rows = Vec::with_capacity(items.len());
    for (index, item) in items.into_iter().enumerate() {
        let Value::Object(item) = item else {
            return Err(format!("JSON item at index {index} is not an object."));
        };
        rows.push(item.into_iter().map(|(key, value)| (key, Cell::Json(value))).collect());
    }
    Ok(rows)
}

fn csv_rows(bytes: &[u8], attributes: &[Attribute]) -> std::result::Result<Vec<Row>, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "The CSV file is not valid UTF-8.".to_owned())?;
    let delimiter = detect_delimiter(text);
    let mut records = parse_csv(text, delimiter)?;
    if records.is_empty() {
        return Err("Invalid CSV import file: the file is empty.".to_owned());
    }
    let headers = records.remove(0);
    let missing = attributes
        .iter()
        .filter(|attribute| attribute.required)
        .filter(|attribute| !headers.iter().any(|header| header == &attribute.key))
        .map(|attribute| attribute.key.clone())
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        let label = if missing.len() == 1 { "Missing required column" } else { "Missing required columns" };
        return Err(format!("CSV header validation failed: {label}: '{}'", missing.join("', '")));
    }
    let known = headers
        .iter()
        .enumerate()
        .filter_map(|(index, header)| {
            (INTERNALS.contains(&header.as_str())
                || attributes.iter().any(|attribute| &attribute.key == header && attribute.available()))
            .then_some((index, header.clone()))
        })
        .collect::<Vec<_>>();
    let mut rows = Vec::with_capacity(records.len());
    for record in records {
        if record.len() == 1 && record[0].is_empty() {
            continue;
        }
        if record.len() != headers.len() {
            return Err("CSV row does not match the number of header columns.".to_owned());
        }
        let mut row = Row::new();
        for (index, header) in &known {
            row.insert(header.clone(), Cell::Text(record[*index].clone()));
        }
        rows.push(row);
    }
    Ok(rows)
}

async fn read_object(env: &Env, key: &str) -> std::result::Result<Vec<u8>, String> {
    let bucket = env.bucket("FILES").map_err(|error| error.to_string())?;
    let Some(head) = bucket.head(key).await.map_err(|error| error.to_string())? else {
        return Err("The import file is no longer available in storage.".to_owned());
    };
    if head.size() > stored_limit() {
        return Err(oversized());
    }
    let metadata = head.custom_metadata().map_err(|error| error.to_string())?;
    let envelope = encryption::Envelope::open(env, &metadata).await.map_err(|error| error.to_string())?;
    let Some(object) = bucket.get(key).execute().await.map_err(|error| error.to_string())? else {
        return Err("The import file is no longer available in storage.".to_owned());
    };
    let Some(body) = object.body() else {
        return Err("The import file is no longer available in storage.".to_owned());
    };
    let stored = body.bytes().await.map_err(|error| error.to_string())?;
    if stored.len() as u64 > stored_limit() {
        return Err(oversized());
    }
    let bytes = match envelope {
        Some(envelope) => envelope.decrypt_all(&stored).await.map_err(|error| error.to_string())?,
        None => stored,
    };
    if bytes.len() > IMPORT_LIMIT {
        return Err(oversized());
    }
    Ok(bytes)
}

fn oversized() -> String {
    format!("The import file exceeds the {} byte limit of this deployment.", IMPORT_LIMIT)
}

async fn next_sequence(db: &D1Database, project: &str, database: &str, collection: &str) -> Result<i64> {
    let value = db
        .prepare(
            "SELECT coalesce(
                (SELECT last_sequence FROM platform_record_sequences
                  WHERE project_id = ?1 AND database_id = ?2 AND collection_id = ?3),
                (SELECT max(coalesce(source_sequence, rowid)) FROM platform_data_records
                  WHERE project_id = ?1 AND database_id = ?2 AND collection_id = ?3),
                0) AS last",
        )
        .bind_refs([project, database, collection].map(D1Type::Text).iter())?
        .first::<i64>(Some("last"))
        .await?;
    Ok(value.unwrap_or(0) + 1)
}

enum RowOutcome {
    Created,
    Overwritten,
    Skipped,
}

#[allow(clippy::too_many_arguments)]
async fn store_row(
    env: &Env,
    db: &D1Database,
    project: &str,
    database: &str,
    collection: &str,
    attributes: &[Attribute],
    row: Row,
    on_duplicate: &str,
    sequence: i64,
    now: &str,
) -> std::result::Result<RowOutcome, String> {
    let id = match row.get("$id") {
        Some(Cell::Json(Value::String(id))) | Some(Cell::Text(id)) if !id.is_empty() && id != "unique()" => {
            if !valid_id(id) {
                return Err("Invalid `$id` value.".to_owned());
            }
            id.clone()
        }
        Some(Cell::Json(Value::Null)) | Some(Cell::Text(_)) | None => {
            identifiers::unique().map_err(|error| error.to_string())?
        }
        Some(Cell::Json(_)) => return Err("Invalid `$id` value.".to_owned()),
    };
    let permissions = match row.get("$permissions") {
        None => Vec::new(),
        Some(Cell::Json(value)) => super::permissions_list(Some(value)).map_err(|message| message)?,
        Some(Cell::Text(value)) => parse_csv_permissions(value),
    };
    if permissions.iter().any(|value| permissions::parse(value, true).is_none()) {
        return Err("Invalid permission value.".to_owned());
    }
    if on_duplicate == "fail" {
        let exists = db
            .prepare(
                "SELECT 1 AS present FROM platform_data_records
                 WHERE project_id = ?1 AND database_id = ?2 AND collection_id = ?3 AND id = ?4",
            )
            .bind_refs([project, database, collection, id.as_str()].map(D1Type::Text).iter())
            .map_err(|error| error.to_string())?
            .first::<u8>(Some("present"))
            .await
            .map_err(|error| error.to_string())?;
        if exists == Some(1) {
            return Err("Document already exists".to_owned());
        }
    }
    let created_at =
        row.get("$createdAt").and_then(|cell| cell.as_str()).filter(|value| !value.is_empty()).unwrap_or(now);
    let updated_at =
        row.get("$updatedAt").and_then(|cell| cell.as_str()).filter(|value| !value.is_empty()).unwrap_or(now);
    let mut document = Map::new();
    document.insert("$id".to_owned(), json!(id));
    document.insert("$databaseId".to_owned(), json!(database));
    document.insert("$collectionId".to_owned(), json!(collection));
    document.insert("$createdAt".to_owned(), json!(created_at));
    document.insert("$updatedAt".to_owned(), json!(updated_at));
    document.insert("$permissions".to_owned(), json!(permissions));
    document.insert("$sequence".to_owned(), json!(sequence.to_string()));
    for attribute in attributes.iter().filter(|attribute| attribute.available()) {
        if matches!(attribute.kind.as_str(), "relationship") {
            let value = row.get(&attribute.key).map(|cell| cell.to_value());
            let normalized = normalize_relationship(attribute, value.as_ref());
            if attribute.stores_relation_key()
                && let Some(value) = normalized
            {
                document.insert(attribute.key.clone(), value);
            }
            continue;
        }
        let value = match row.get(&attribute.key) {
            Some(cell) => cell.to_value(),
            None => attribute.default.clone(),
        };
        let mut value = if matches!(cell_kind(&row, &attribute.key), Some('t')) {
            csv_schema_value(attribute, value)?
        } else {
            value
        };
        validate(attribute, &mut value)?;
        if attribute.encrypts() && !value.is_null() {
            value = records::encrypt_value(env, &value).map_err(|error| error.to_string())?;
        }
        document.insert(attribute.key.clone(), value);
    }
    let payload = serde_json::to_string(&document).map_err(|error| error.to_string())?;
    if payload.len() > 2_000_000 {
        return Err("Record exceeds D1's 2 MB row limit.".to_owned());
    }
    let token = identifiers::mutation_token().map_err(|error| error.to_string())?;
    let sql = match on_duplicate {
        "overwrite" => {
            "INSERT INTO platform_data_records
               (project_id, database_id, collection_id, id, source_sequence, response, mutation_token)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (project_id, database_id, collection_id, id) DO UPDATE SET
               response = json_set(
                 excluded.response,
                 '$.\"$createdAt\"', json_extract(platform_data_records.response, '$.\"$createdAt\"'),
                 '$.\"$sequence\"', json_extract(platform_data_records.response, '$.\"$sequence\"')),
               mutation_token = excluded.mutation_token
             RETURNING id"
        }
        _ => {
            "INSERT INTO platform_data_records
               (project_id, database_id, collection_id, id, source_sequence, response, mutation_token)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (project_id, database_id, collection_id, id) DO NOTHING
             RETURNING id"
        }
    };
    let sequence = i32::try_from(sequence).map_err(|_| "Sequence overflow.".to_owned())?;
    let values = [
        D1Type::Text(project),
        D1Type::Text(database),
        D1Type::Text(collection),
        D1Type::Text(&id),
        D1Type::Integer(sequence),
        D1Type::Text(&payload),
        D1Type::Text(&token),
    ];
    let inserted = db
        .prepare(sql)
        .bind_refs(values.iter())
        .map_err(|error| error.to_string())?
        .first::<String>(Some("id"))
        .await
        .map_err(|error| error.to_string())?;
    if inserted.is_some() {
        return Ok(if on_duplicate == "overwrite" { RowOutcome::Overwritten } else { RowOutcome::Created });
    }
    if on_duplicate == "skip" || on_duplicate == "overwrite" {
        Ok(RowOutcome::Skipped)
    } else {
        Err("Document already exists".to_owned())
    }
}

fn cell_kind<'a>(row: &'a Row, key: &str) -> Option<char> {
    match row.get(key) {
        Some(Cell::Text(_)) => Some('t'),
        Some(Cell::Json(_)) => Some('j'),
        None => None,
    }
}

impl Cell {
    fn to_value(&self) -> Value {
        match self {
            Self::Json(value) => value.clone(),
            Self::Text(value) => Value::String(value.clone()),
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Json(Value::String(value)) | Self::Text(value) => Some(value),
            _ => None,
        }
    }
}

fn parse_csv_permissions(value: &str) -> Vec<String> {
    let value = value.trim();
    if value.is_empty() {
        return Vec::new();
    }
    if let Ok(Value::Array(values)) = serde_json::from_str::<Value>(value) {
        return values.into_iter().filter_map(|value| value.as_str().map(str::to_owned)).collect();
    }
    value.split(',').map(|value| value.trim().trim_matches('"').to_owned()).filter(|value| !value.is_empty()).collect()
}

fn csv_schema_value(attribute: &Attribute, value: Value) -> std::result::Result<Value, String> {
    let Value::String(text) = value else {
        return Ok(value);
    };
    if text == "null" {
        return Ok(Value::Null);
    }
    if attribute.array {
        if text.is_empty() {
            return Ok(json!([]));
        }
        let values = match serde_json::from_str::<Value>(&text) {
            Ok(Value::Array(values)) => values,
            _ => text
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| Value::String(value.to_owned()))
                .collect(),
        };
        return Ok(Value::Array(
            values
                .into_iter()
                .map(|value| csv_scalar(attribute, value))
                .collect::<std::result::Result<Vec<_>, String>>()?,
        ));
    }
    if text.is_empty()
        && matches!(
            attribute.kind.as_str(),
            "int" | "integer" | "bigint" | "float" | "double" | "bool" | "boolean" | "datetime" | "relationship"
        )
    {
        return Ok(Value::Null);
    }
    csv_scalar(attribute, Value::String(text))
}

fn csv_scalar(attribute: &Attribute, value: Value) -> std::result::Result<Value, String> {
    let Value::String(text) = &value else {
        return Ok(value);
    };
    let text = text
        .strip_prefix('\'')
        .filter(|rest| rest.chars().next().is_some_and(|first| matches!(first, '=' | '+' | '-' | '@' | '\t' | '\r')))
        .unwrap_or(text);
    Ok(match attribute.kind.as_str() {
        "int" | "integer" | "bigint" => text.parse::<i64>().map_or(Value::Null, |number| json!(number)),
        "float" | "double" => text.parse::<f64>().map_or(Value::Null, |number| json!(number)),
        "bool" | "boolean" => match text.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Value::Bool(true),
            "false" | "0" | "no" | "off" => Value::Bool(false),
            _ => Value::Null,
        },
        "object" | "point" | "linestring" | "polygon" | "vector" => {
            serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
        }
        _ => Value::String(text.to_owned()),
    })
}

fn normalize_relationship(attribute: &Attribute, value: Option<&Value>) -> Option<Value> {
    let ids = match value {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => values
            .iter()
            .filter_map(|value| {
                value
                    .as_str()
                    .or_else(|| value.get("$id").and_then(Value::as_str))
                    .filter(|id| valid_id(id))
                    .map(|id| Value::String(id.to_owned()))
            })
            .collect(),
        Some(value) => value
            .as_str()
            .or_else(|| value.get("$id").and_then(Value::as_str))
            .filter(|id| valid_id(id))
            .map(|id| vec![Value::String(id.to_owned())])
            .unwrap_or_default(),
    };
    if attribute.stores_relation_key() {
        if attribute.array { Some(Value::Array(ids)) } else { Some(ids.into_iter().next().unwrap_or(Value::Null)) }
    } else {
        None
    }
}

fn validate(attribute: &Attribute, value: &mut Value) -> std::result::Result<(), String> {
    if value.is_null() {
        if attribute.required {
            return Err(format!("Missing required attribute \"{}\"", attribute.key));
        }
        return Ok(());
    }
    if attribute.array {
        let Some(values) = value.as_array_mut() else {
            return Err(format!("Attribute \"{}\" must be an array", attribute.key));
        };
        for value in values.iter_mut() {
            if !value.is_null() {
                scalar(attribute, value)?;
            }
        }
    } else {
        scalar(attribute, value)?;
    }
    Ok(())
}

fn scalar(attribute: &Attribute, value: &mut Value) -> std::result::Result<(), String> {
    if attribute.kind == "bigint"
        && let Some(number) = value.as_str().and_then(|value| value.parse::<i64>().ok())
    {
        *value = json!(number);
    }
    let valid = match attribute.kind.as_str() {
        "string" | "varchar" => {
            value.as_str().is_some_and(|text| attribute.size.is_none_or(|size| text.chars().count() <= size))
        }
        "text" | "mediumtext" | "longtext" => {
            value.as_str().is_some_and(|text| attribute.size.is_none_or(|size| text.len() <= size))
        }
        "int" | "integer" => value.as_i64().is_some_and(|number| {
            let limit = i64::from(i32::MAX);
            (if attribute.signed == Some(false) { 0 } else { -limit }..=limit).contains(&number)
                && in_integer_range(attribute, number)
        }),
        "bigint" => value.as_i64().is_some_and(|number| {
            (attribute.signed != Some(false) || number >= 0) && in_integer_range(attribute, number)
        }),
        "double" | "float" => value.as_f64().is_some_and(|number| {
            (attribute.signed != Some(false) || number >= 0.0)
                && attribute.min.as_ref().and_then(Value::as_f64).is_none_or(|min| number >= min)
                && attribute.max.as_ref().and_then(Value::as_f64).is_none_or(|max| number <= max)
        }),
        "bool" | "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "vector" => value.as_array().is_some_and(|values| {
            attribute.size == Some(values.len())
                && values.iter().all(|value| value.as_f64().is_some_and(|value| (value as f32).is_finite()))
        }),
        "datetime" => {
            if let Some(normalized) = value.as_str().and_then(normalize_timestamp) {
                *value = Value::String(normalized);
                true
            } else {
                false
            }
        }
        "point" | "linestring" | "polygon" | "relationship" => true,
        _ => return Err(format!("Attribute \"{}\" has an unsupported type.", attribute.key)),
    };
    if !valid {
        return Err(format!("Attribute \"{}\" has invalid type. Expected {}.", attribute.key, attribute.kind));
    }
    if let Some(format) = attribute.format.as_deref() {
        match format {
            "" | "datetime" | "intRange" | "bigintRange" | "floatRange" => (),
            "enum" => {
                if !value.as_str().is_some_and(|text| attribute.elements.iter().any(|item| item == text)) {
                    return Err(format!("Attribute \"{}\" has invalid format.", attribute.key));
                }
            }
            "ip" => {
                if !value.as_str().is_some_and(|text| text.parse::<std::net::IpAddr>().is_ok()) {
                    return Err(format!("Attribute \"{}\" has invalid format.", attribute.key));
                }
            }
            _ => (),
        }
    }
    Ok(())
}

fn in_integer_range(attribute: &Attribute, number: i64) -> bool {
    attribute.min.as_ref().and_then(Value::as_i64).is_none_or(|min| number >= min)
        && attribute.max.as_ref().and_then(Value::as_i64).is_none_or(|max| number <= max)
}

fn normalize_timestamp(value: &str) -> Option<String> {
    let value = value.trim();
    if let Ok(date) = DateTime::parse_from_rfc3339(value) {
        return Some(date.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::Millis, true));
    }
    for format in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S"] {
        if let Ok(date) = chrono::NaiveDateTime::parse_from_str(value, format) {
            return Some(date.and_utc().to_rfc3339_opts(SecondsFormat::Millis, true));
        }
    }
    value.parse::<chrono::NaiveDate>().ok().map(|date| {
        date.and_hms_opt(0, 0, 0)
            .expect("midnight is a valid time")
            .and_utc()
            .to_rfc3339_opts(SecondsFormat::Millis, true)
    })
}

async fn export(
    env: &Env,
    db: &D1Database,
    grant: &Grant,
    model: &mut Value,
    job_id: &str,
    format: Format,
) -> std::result::Result<Report, String> {
    let options = model.get("options").cloned().unwrap_or_else(|| json!({}));
    let database_id = model.get("parentResourceId").and_then(Value::as_str).unwrap_or_default();
    let collection_id = model.get("resourceId").and_then(Value::as_str).unwrap_or_default();
    let (_, _, family) = resolve_collection(db, &grant.project, database_id, collection_id)
        .await
        .map_err(|error| error.to_string())?
        .map_err(|_| "The source database or collection no longer exists.".to_owned())?;
    let attributes =
        load_attributes(db, &grant.project, database_id, collection_id).await.map_err(|error| error.to_string())?;
    let columns = options
        .get("columns")
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>())
        .unwrap_or_default();
    let queries = options
        .get("queries")
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>())
        .unwrap_or_default();
    let records = export_records(db, &grant.project, database_id, collection_id, family, &queries)
        .await
        .map_err(|error| error.to_string())?;
    if records.is_empty() {
        return Err(format!("No data to export for resource: {collection_id}"));
    }
    let selected = attributes
        .iter()
        .filter(|attribute| attribute.available() && attribute.kind != "relationship")
        .filter(|attribute| {
            columns.is_empty() || columns.iter().any(|column| column == "*" || column == &attribute.key)
        })
        .collect::<Vec<_>>();
    let mut rows = Vec::with_capacity(records.len());
    for mut record in records {
        decrypt_record(env, &attributes, &mut record).map_err(|error| error.to_string())?;
        let mut row = Map::new();
        for field in INTERNALS {
            row.insert((*field).to_owned(), record.get(*field).cloned().unwrap_or(Value::Null));
        }
        for attribute in &selected {
            if let Some(value) = record.get(&attribute.key) {
                row.insert(attribute.key.clone(), value.clone());
            }
        }
        rows.push(row);
    }
    let bytes = match format {
        Format::Json => serde_json::to_vec(&rows).map_err(|error| error.to_string())?,
        Format::Csv => {
            let header = options.get("header").and_then(Value::as_bool).unwrap_or(true);
            let delimiter = options.get("delimiter").and_then(Value::as_str).unwrap_or(",");
            let enclosure = options.get("enclosure").and_then(Value::as_str).unwrap_or("\"");
            csv_bytes(&rows, header, delimiter, enclosure)
        }
    };
    if bytes.len() > IMPORT_LIMIT {
        return Err(format!("The export exceeds the {} byte limit of this deployment.", IMPORT_LIMIT));
    }
    let filename = options.get("filename").and_then(Value::as_str).unwrap_or("export");
    let filename = sanitize_filename(filename);
    let file = create_export_file(env, db, grant, &format!("m{job_id}"), &filename, format, &bytes)
        .await
        .map_err(|error| error.to_string())?;
    if let Some(options) = model.get_mut("options").and_then(Value::as_object_mut) {
        options.insert("fileId".to_owned(), json!(file));
        options.insert("bucketId".to_owned(), json!("default"));
        options.insert("size".to_owned(), json!(bytes.len()));
    }
    let total = rows.len() as u32;
    Ok(Report {
        resource: record_resource(family).to_owned(),
        total,
        counters: Counters { success: total, skip: 0, error: 0 },
        errors: Vec::new(),
        status: "completed",
    })
}

#[allow(clippy::too_many_arguments)]
async fn export_records(
    db: &D1Database,
    project: &str,
    database: &str,
    collection: &str,
    family: Family,
    queries: &[String],
) -> Result<Vec<Map<String, Value>>> {
    let columns = records::columns(db, &[project, database, collection]).await?;
    let mut plan = QueryPlan::mutation(queries, Catalog::Records(&columns, family), 3)
        .map_err(|_| worker::Error::RustError("Invalid export query".to_owned()))?;
    if plan.limit < 0 {
        plan.limit = EXPORT_LIMIT as i32;
    }
    let source = "SELECT id AS cursor_key, response, coalesce(source_sequence, rowid) AS sequence, 1 AS eligible
                  FROM platform_data_records WHERE project_id = ?1 AND database_id = ?2 AND collection_id = ?3";
    let predicates = if plan.predicates.is_empty() { "1".to_owned() } else { plan.predicates.join(" AND ") };
    let order = plan
        .order
        .iter()
        .map(|order| format!("{} {}", order.field.sql(), if order.descending { "DESC" } else { "ASC" }))
        .collect::<Vec<_>>()
        .join(", ");
    let limit_parameter = plan.values.len() + 4;
    let offset_parameter = limit_parameter + 1;
    let mut values = vec![D1Type::Text(project), D1Type::Text(database), D1Type::Text(collection)];
    for value in &plan.values {
        values.push(D1Type::Text(value));
    }
    let limit = D1Type::Integer(plan.limit);
    let offset = D1Type::Integer(plan.offset);
    values.push(limit);
    values.push(offset);
    #[derive(Deserialize)]
    struct Exported {
        response: String,
    }
    let rows = db
        .prepare(format!(
            "SELECT response FROM ({source}) WHERE {predicates}
             ORDER BY {order} LIMIT ?{limit_parameter} OFFSET ?{offset_parameter}"
        ))
        .bind_refs(values.iter())?
        .all()
        .await?
        .results::<Exported>()?;
    rows.into_iter().map(|row| serde_json::from_str(&row.response).map_err(worker::Error::from)).collect()
}

fn decrypt_record(env: &Env, attributes: &[Attribute], record: &mut Map<String, Value>) -> Result<()> {
    for attribute in attributes.iter().filter(|attribute| attribute.encrypts()) {
        let Some(value) = record.get_mut(&attribute.key) else { continue };
        if value.is_null() {
            continue;
        }
        *value = records::decrypt_value(env, value)?;
    }
    Ok(())
}

fn csv_bytes(rows: &[Map<String, Value>], header: bool, delimiter: &str, enclosure: &str) -> Vec<u8> {
    let mut output = String::new();
    if rows.is_empty() {
        return output.into_bytes();
    }
    let keys = rows[0].keys().cloned().collect::<Vec<_>>();
    if header {
        write_csv_line(&mut output, &keys, delimiter, enclosure);
    }
    for row in rows {
        let values = keys.iter().map(|key| csv_value(row.get(key).unwrap_or(&Value::Null))).collect::<Vec<_>>();
        write_csv_line(&mut output, &values, delimiter, enclosure);
    }
    output.into_bytes()
}

fn csv_value(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        Value::String(value) => {
            let unquoted = value.trim_start_matches('\'');
            if unquoted.chars().next().is_some_and(|first| matches!(first, '=' | '+' | '-' | '@' | '\t' | '\r')) {
                format!("'{value}")
            } else {
                value.clone()
            }
        }
        Value::Array(values) => {
            if let Some(id) = values.iter().find_map(|value| value.get("$id").and_then(Value::as_str)) {
                id.to_owned()
            } else {
                serde_json::to_string(values).unwrap_or_default()
            }
        }
        Value::Object(value) => serde_json::to_string(value).unwrap_or_default(),
    }
}

fn write_csv_line(output: &mut String, fields: &[String], delimiter: &str, enclosure: &str) {
    let escaped = fields
        .iter()
        .map(|field| {
            if field.contains(delimiter) || field.contains('\n') || field.contains('\r') || field.contains(enclosure) {
                format!("{enclosure}{}{enclosure}", field.replace(enclosure, &format!("{enclosure}{enclosure}")))
            } else {
                field.clone()
            }
        })
        .collect::<Vec<_>>();
    output.push_str(&escaped.join(delimiter));
    output.push('\n');
}

fn sanitize_filename(filename: &str) -> String {
    let mut value = String::with_capacity(filename.len());
    for character in filename.chars() {
        if matches!(character, ':' | '/' | '\\' | '<' | '>' | '"' | '|' | '*' | '?')
            || !(' '..='~').contains(&character)
        {
            value.push('_');
        } else {
            value.push(character);
        }
    }
    let value = value.trim().to_owned();
    if value.is_empty() { "export".to_owned() } else { value }
}

async fn create_export_file(
    env: &Env,
    db: &D1Database,
    grant: &Grant,
    file_id: &str,
    filename: &str,
    format: Format,
    bytes: &[u8],
) -> Result<String> {
    ensure_default_bucket(env, db, &grant.project).await?;
    let generation = db
        .prepare("SELECT generation FROM platform_storage_buckets WHERE project_id = ?1 AND id = 'default'")
        .bind_refs([&D1Type::Text(&grant.project)])?
        .first::<String>(Some("generation"))
        .await?
        .ok_or_else(|| worker::Error::RustError("default storage bucket is missing".to_owned()))?;
    let id = file_id.to_owned();
    let key = keys::object(&grant.project, "migrations", &[&id])
        .ok_or_else(|| worker::Error::RustError("the export key is invalid".to_owned()))?;
    let envelope =
        if encryption::master_key(env).is_some() { Some(encryption::Envelope::create(env).await?) } else { None };
    let stored = match &envelope {
        Some(envelope) => envelope.encrypt(bytes, 0, true).await?,
        None => bytes.to_vec(),
    };
    let bucket = env.bucket("FILES")?;
    let mut put = bucket
        .put(&key, stored.clone())
        .http_metadata(HttpMetadata { content_type: Some(format.mime().to_owned()), ..HttpMetadata::default() });
    if let Some(envelope) = &envelope {
        put = put.custom_metadata(envelope.fields());
    }
    put.execute().await?;
    let timestamp = super::now()?;
    let signature = format!("{:x}", Md5::digest(bytes));
    let permissions = if grant.actor.is_empty() {
        Vec::new()
    } else {
        vec![crate::permissions::format("read", &format!("user:{}", grant.actor))]
    };
    let model = json!({
        "$id": id,
        "bucketId": "default",
        "$createdAt": timestamp,
        "$updatedAt": timestamp,
        "$permissions": permissions,
        "name": filename,
        "folder": "",
        "key": filename,
        "signature": signature,
        "mimeType": format.mime(),
        "sizeOriginal": bytes.len(),
        "sizeActual": stored.len(),
        "chunksTotal": 1,
        "chunksUploaded": 1,
        "compression": "none",
        "encryption": envelope.is_some()
    });
    let payload = serde_json::to_string(&model)?;
    db.prepare(
        "INSERT INTO platform_storage_files
           (project_id, bucket_id, bucket_generation, id, object_key, state, reserved_until_ms, revision, actor_id, response)
         VALUES (?1, 'default', ?2, ?3, ?4, 'ready', 0, 0, ?5, ?6)
         ON CONFLICT (project_id, bucket_id, id) DO NOTHING",
    )
    .bind_refs(
        [
            D1Type::Text(&grant.project),
            D1Type::Text(&generation),
            D1Type::Text(&id),
            D1Type::Text(&key),
            D1Type::Text(&grant.actor),
            D1Type::Text(&payload),
        ]
        .iter(),
    )?
    .run()
    .await?;
    Ok(id)
}

async fn ensure_default_bucket(env: &Env, db: &D1Database, project: &str) -> Result<()> {
    let timestamp = super::now()?;
    let generation = identifiers::mutation_token()?;
    let encrypted = encryption::master_key(env).is_some();
    let model = json!({
        "$id": "default",
        "name": "Default",
        "description": "",
        "$createdAt": timestamp,
        "$updatedAt": timestamp,
        "$permissions": [],
        "fileSecurity": true,
        "enabled": true,
        "encryption": encrypted,
        "antivirus": true,
        "transformations": true,
        "stripMetadata": false,
        "maximumFileSize": 30_000_000,
        "compression": "none",
        "allowedFileExtensions": [],
        "totalSize": 0
    });
    let payload = serde_json::to_string(&model)?;
    db.prepare(
        "INSERT INTO platform_storage_buckets (project_id, id, generation, policy_revision, response)
         VALUES (?1, 'default', ?2, 0, ?3) ON CONFLICT (project_id, id) DO NOTHING",
    )
    .bind_refs([D1Type::Text(project), D1Type::Text(&generation), D1Type::Text(&payload)].iter())?
    .run()
    .await?;
    Ok(())
}

fn detect_delimiter(text: &str) -> char {
    let lines = text.lines().map(str::trim).filter(|line| !line.is_empty()).take(5).collect::<Vec<_>>();
    if lines.is_empty() {
        return ',';
    }
    let mut best = (',', 0.0);
    for delimiter in [',', ';', '\t', '|'] {
        let mut counts = Vec::new();
        let mut total = 0usize;
        let mut usable = 0usize;
        for line in &lines {
            let Ok(fields) = parse_csv(line, delimiter) else { continue };
            let Some(fields) = fields.first() else { continue };
            counts.push(fields.len());
            total += fields.len();
            usable += fields.iter().filter(|field| field.trim().len() > 1).count();
        }
        if counts.is_empty() || total == 0 {
            continue;
        }
        let average = total as f64 / counts.len() as f64;
        if average <= 1.0 {
            continue;
        }
        let consistency = if counts.len() <= 1 {
            1.0
        } else {
            let variance =
                counts.iter().map(|count| (*count as f64 - average).powi(2)).sum::<f64>() / counts.len() as f64;
            let deviation = variance.sqrt();
            1.0 / (1.0 + deviation / average * 2.0)
        };
        let score = consistency * (usable as f64 / total as f64);
        if score > best.1 {
            best = (delimiter, score);
        }
    }
    best.0
}

fn parse_csv(text: &str, delimiter: char) -> std::result::Result<Vec<Vec<String>>, String> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut chars = text.chars().peekable();
    let mut quoted = false;
    while let Some(character) = chars.next() {
        if quoted {
            if character == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            } else {
                field.push(character);
            }
            continue;
        }
        if character == '"' && field.is_empty() {
            quoted = true;
        } else if character == delimiter {
            row.push(std::mem::take(&mut field));
        } else if character == '\n' {
            if field.ends_with('\r') {
                field.pop();
            }
            row.push(std::mem::take(&mut field));
            rows.push(std::mem::take(&mut row));
        } else {
            field.push(character);
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    if quoted {
        return Err("The CSV file ended inside a quoted field.".to_owned());
    }
    Ok(rows)
}
