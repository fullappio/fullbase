//! Deterministic static analysis of a project's database schema.
//!
//! The engine reads the project's collection catalog and its stored attributes, indexes and
//! permissions, and turns them into findings. It never calls a model, a network service or the
//! clock: the same schema always produces the same findings, in the same order. Every rule is
//! bounded and local, so a review or an Advisor report can be produced synchronously.

use std::collections::{BTreeSet, HashSet};

use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Result,
    d1::{D1Database, D1Type},
};

use super::query;
use crate::{collections::COLLECTION_RESPONSE, permissions};

/// One analysis reads at most this many collections and record groups, keeping a large project
/// from turning a review into an unbounded scan.
const MAX_COLLECTIONS: usize = 500;
const MAX_RECORD_GROUPS: usize = 5000;
/// An attribute longer than this without a format accepts arbitrary text.
const MAX_BOUNDED_STRING: u64 = 2048;

#[derive(Deserialize)]
struct CollectionRow {
    database_id: String,
    database_type: String,
    id: String,
    response: String,
}

#[derive(Deserialize)]
struct RecordGroup {
    database_id: String,
    collection_id: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Legacy,
    Tables,
    Documents,
    Vectors,
}

impl Family {
    fn from_type(value: &str) -> Self {
        match value {
            "tablesdb" => Self::Tables,
            "documentsdb" => Self::Documents,
            "vectorsdb" => Self::Vectors,
            _ => Self::Legacy,
        }
    }

    fn collection_noun(self) -> &'static str {
        if self == Self::Tables { "tables" } else { "collections" }
    }

    fn collection_label(self) -> &'static str {
        if self == Self::Tables { "Table" } else { "Collection" }
    }

    fn attribute_noun(self) -> &'static str {
        if self == Self::Tables { "columns" } else { "attributes" }
    }

    fn attribute_label(self) -> &'static str {
        if self == Self::Tables { "Column" } else { "Attribute" }
    }

    fn index_insight(self) -> &'static str {
        match self {
            Self::Legacy => "databaseIndex",
            Self::Tables => "tablesDBIndex",
            Self::Documents => "documentsDBIndex",
            Self::Vectors => "vectorsDBIndex",
        }
    }

    fn cta_service(self) -> &'static str {
        match self {
            Self::Legacy => "databases",
            Self::Tables => "tablesDB",
            Self::Documents => "documentsDB",
            Self::Vectors => "vectorsDB",
        }
    }

    fn row_identifier(self) -> &'static str {
        if self == Self::Tables { "tableId" } else { "collectionId" }
    }
}

/// A deterministic finding. The review, its findings and the Advisor insight are three views of
/// the same fact, so the engine carries the fields all three models need.
pub(crate) struct Finding {
    pub(crate) path: String,
    pub(crate) line: i64,
    pub(crate) severity: &'static str,
    pub(crate) category: &'static str,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) suggestion: String,
    pub(crate) insight_type: &'static str,
    pub(crate) resource_type: &'static str,
    pub(crate) resource_id: String,
    pub(crate) parent_resource_type: &'static str,
    pub(crate) parent_resource_id: String,
    pub(crate) cta: Option<Value>,
}

impl Finding {
    /// Advisor has three severities; a review has four. Minor findings are informational to the
    /// Advisor model, major ones are warnings.
    pub(crate) fn insight_severity(&self) -> &'static str {
        match self.severity {
            "critical" => "critical",
            "major" => "warning",
            _ => "info",
        }
    }
}

pub(crate) struct Analysis {
    pub(crate) findings: Vec<Finding>,
    pub(crate) summary: String,
    pub(crate) verdict: &'static str,
    pub(crate) tier: &'static str,
    pub(crate) tier_reason: String,
    pub(crate) walkthrough: Vec<Value>,
    pub(crate) categories: Vec<String>,
    pub(crate) collections: usize,
    pub(crate) attributes: usize,
    pub(crate) indexes: usize,
}

pub(crate) async fn analyze(db: &D1Database, project: &str) -> Result<Analysis> {
    let sql = format!(
        "SELECT c.database_id, d.type AS database_type, c.id, {COLLECTION_RESPONSE} AS response
         FROM platform_collection_catalog AS c
         JOIN platform_database_catalog AS d
           ON d.project_id = c.project_id AND d.id = c.database_id
         WHERE c.project_id = ?1
         ORDER BY c.database_id ASC, c.id ASC
         LIMIT {MAX_COLLECTIONS}"
    );
    let rows = query::rows::<CollectionRow>(db, &sql, &[D1Type::Text(project)]).await?;
    let record_groups = query::rows::<RecordGroup>(
        db,
        &format!(
            "SELECT database_id, collection_id FROM platform_data_records
             WHERE project_id = ?1 GROUP BY database_id, collection_id
             LIMIT {MAX_RECORD_GROUPS}"
        ),
        &[D1Type::Text(project)],
    )
    .await?;
    let with_records: HashSet<(String, String)> =
        record_groups.into_iter().map(|group| (group.database_id, group.collection_id)).collect();

    let mut findings: Vec<Finding> = Vec::new();
    let mut walkthrough: Vec<Value> = Vec::new();
    let mut attributes_total = 0usize;
    let mut indexes_total = 0usize;

    for row in &rows {
        let family = Family::from_type(&row.database_type);
        let value: Value = serde_json::from_str(&row.response)?;
        let Some(object) = value.as_object() else { continue };
        let database_id = row.database_id.as_str();
        let collection_id = row.id.as_str();
        let collection_path = collection_path(family, database_id, collection_id);
        let before = findings.len();

        let attributes = object.get("attributes").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        let indexes = object.get("indexes").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        attributes_total += attributes.len();
        indexes_total += indexes.len();

        let mut indexed: HashSet<&str> = HashSet::new();
        for index in indexes {
            for field in ["attributes", "columns"] {
                for key in index.get(field).and_then(Value::as_array).into_iter().flatten() {
                    if let Some(key) = key.as_str() {
                        indexed.insert(key);
                    }
                }
            }
        }

        let document_security = object
            .get("documentSecurity")
            .or_else(|| object.get("rowSecurity"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut public_read = false;
        let mut public_write = false;
        let mut authenticated_read = false;
        let mut authenticated_write = false;
        for grant in object.get("$permissions").and_then(Value::as_array).into_iter().flatten() {
            let Some(grant) = grant.as_str() else { continue };
            let Some((action, role)) = permissions::parse(grant, true) else { continue };
            let public = matches!(role, "any" | "guests");
            let authenticated = role == "users" || role.starts_with("users/");
            match action {
                "read" => {
                    public_read |= public;
                    authenticated_read |= authenticated;
                }
                "create" | "update" | "delete" | "write" => {
                    public_write |= public;
                    authenticated_write |= authenticated;
                }
                _ => (),
            }
        }

        let collection_type = family.collection_noun();
        let collection_label = family.collection_label();
        if public_read {
            findings.push(Finding {
                path: collection_path.clone(),
                line: 1,
                severity: "critical",
                category: "security",
                title: format!("{collection_label} `{collection_id}` is publicly readable"),
                body: format!(
                    "The {collection_type} `{database_id}/{collection_id}` grants `read(\"any\")` or \
                     `read(\"guests\")`, so unauthenticated callers can read every row that inherits \
                     its permissions."
                ),
                suggestion: "Remove the `any` and `guests` read grants, or enable document security \
                             and grant reads per row."
                    .to_owned(),
                insight_type: "databasePerformance",
                resource_type: collection_type,
                resource_id: collection_id.to_owned(),
                parent_resource_type: "databases",
                parent_resource_id: database_id.to_owned(),
                cta: None,
            });
        }
        if public_write {
            findings.push(Finding {
                path: collection_path.clone(),
                line: 1,
                severity: "critical",
                category: "security",
                title: format!("{collection_label} `{collection_id}` is publicly writable"),
                body: format!(
                    "The {collection_type} `{database_id}/{collection_id}` grants a write action to \
                     `any` or `guests`, so unauthenticated callers can create, update or delete its rows."
                ),
                suggestion: "Remove the `any` and `guests` write grants; grant writes to a team or \
                             user role instead."
                    .to_owned(),
                insight_type: "databasePerformance",
                resource_type: collection_type,
                resource_id: collection_id.to_owned(),
                parent_resource_type: "databases",
                parent_resource_id: database_id.to_owned(),
                cta: None,
            });
        }
        if authenticated_write {
            findings.push(Finding {
                path: collection_path.clone(),
                line: 1,
                severity: "major",
                category: "security",
                title: format!("{collection_label} `{collection_id}` is writable by every signed-in user"),
                body: format!(
                    "The {collection_type} `{database_id}/{collection_id}` grants a write action to \
                     `users`, so any account in the project can change its rows."
                ),
                suggestion: "Grant writes to `member:<teamId>` or `user:<userId>` instead of every \
                             signed-in user."
                    .to_owned(),
                insight_type: "databasePerformance",
                resource_type: collection_type,
                resource_id: collection_id.to_owned(),
                parent_resource_type: "databases",
                parent_resource_id: database_id.to_owned(),
                cta: None,
            });
        }
        if authenticated_read {
            findings.push(Finding {
                path: collection_path.clone(),
                line: 1,
                severity: if document_security { "minor" } else { "major" },
                category: "security",
                title: format!("{collection_label} `{collection_id}` is readable by every signed-in user"),
                body: if document_security {
                    format!(
                        "The {collection_type} `{database_id}/{collection_id}` grants reads to `users`; \
                         document security lets each row narrow that, but the default is broad."
                    )
                } else {
                    format!(
                        "The {collection_type} `{database_id}/{collection_id}` grants reads to `users` \
                         and does not use document security, so every row is readable by every account."
                    )
                },
                suggestion: "Enable document security and grant reads per row, or replace `users` with \
                             `member:<teamId>`."
                    .to_owned(),
                insight_type: "databasePerformance",
                resource_type: collection_type,
                resource_id: collection_id.to_owned(),
                parent_resource_type: "databases",
                parent_resource_id: database_id.to_owned(),
                cta: None,
            });
        }
        if with_records.contains(&(database_id.to_owned(), collection_id.to_owned())) && indexes.is_empty() {
            findings.push(Finding {
                path: collection_path.clone(),
                line: 1,
                severity: "major",
                category: "performance",
                title: format!("{collection_label} `{collection_id}` has rows but no index"),
                body: format!(
                    "The {collection_type} `{database_id}/{collection_id}` contains rows and declares \
                     no index, so every filtered or sorted query scans the whole {collection_type}."
                ),
                suggestion: "Add an index for the attributes this collection filters or sorts by.".to_owned(),
                insight_type: family.index_insight(),
                resource_type: collection_type,
                resource_id: collection_id.to_owned(),
                parent_resource_type: "databases",
                parent_resource_id: database_id.to_owned(),
                cta: Some(index_cta(family, database_id, collection_id)),
            });
        }

        for (position, attribute) in attributes.iter().enumerate() {
            let Some(attribute) = attribute.as_object() else { continue };
            let Some(key) = attribute.get("key").and_then(Value::as_str).filter(|key| !key.is_empty()) else {
                continue;
            };
            let kind = attribute.get("type").and_then(Value::as_str).unwrap_or("");
            let format = attribute.get("format").and_then(Value::as_str).unwrap_or("");
            let encrypt = attribute.get("encrypt").and_then(Value::as_bool).unwrap_or(false);
            let size = attribute.get("size").and_then(Value::as_u64).unwrap_or(0);
            let line = i64::try_from(position).unwrap_or(0) + 1;
            // The insight path is built from the catalog route, which keeps
            // the `attributes` segment even when the collection is a table.
            let attribute_path = format!("{collection_path}/attributes/{key}");
            let attribute_type = family.attribute_noun();
            let attribute_label = family.attribute_label();
            let emit_path = |path: &str| path.to_owned();

            if matches!(kind, "string" | "varchar" | "text" | "mediumtext" | "longtext")
                && !encrypt
                && sensitive_name(key)
            {
                findings.push(Finding {
                    path: emit_path(&attribute_path),
                    line,
                    severity: "critical",
                    category: "security",
                    title: format!("{attribute_label} `{key}` looks sensitive but is not encrypted"),
                    body: format!(
                        "`{key}` in `{database_id}/{collection_id}` is named like a credential and is \
                         stored as plaintext; a database or backup read exposes it."
                    ),
                    suggestion: "Create the attribute with `encrypt: true`, or store a one-way hash if \
                                 the value does not need to be read back."
                        .to_owned(),
                    insight_type: "databasePerformance",
                    resource_type: attribute_type,
                    resource_id: key.to_owned(),
                    parent_resource_type: collection_type,
                    parent_resource_id: collection_id.to_owned(),
                    cta: None,
                });
            }
            if matches!(kind, "string" | "varchar") && format.is_empty() && size > MAX_BOUNDED_STRING {
                findings.push(Finding {
                    path: emit_path(&attribute_path),
                    line,
                    severity: "minor",
                    category: "schema",
                    title: format!("{attribute_label} `{key}` accepts unbounded values"),
                    body: format!(
                        "`{key}` in `{database_id}/{collection_id}` is a string of up to {size} bytes \
                         with no format, so no validator bounds the value it accepts."
                    ),
                    suggestion: "Set `size` to 2048 or less, or use a `format` such as `email`, `url`, \
                                 `ip` or `enum`."
                        .to_owned(),
                    insight_type: "databasePerformance",
                    resource_type: attribute_type,
                    resource_id: key.to_owned(),
                    parent_resource_type: collection_type,
                    parent_resource_id: collection_id.to_owned(),
                    cta: None,
                });
            }
            if kind == "relationship" && !indexed.contains(key) {
                findings.push(Finding {
                    path: emit_path(&attribute_path),
                    line,
                    severity: "minor",
                    category: "performance",
                    title: format!("Relationship {attribute_label} `{key}` is not indexed"),
                    body: format!(
                        "`{key}` in `{database_id}/{collection_id}` is a relationship and no index \
                         covers it, so resolving it scans the {collection_type}."
                    ),
                    suggestion: "Add a key index on the relationship attribute.".to_owned(),
                    insight_type: family.index_insight(),
                    resource_type: attribute_type,
                    resource_id: key.to_owned(),
                    parent_resource_type: collection_type,
                    parent_resource_id: collection_id.to_owned(),
                    cta: Some(index_cta(family, database_id, collection_id)),
                });
            }
            if format == "email" && !indexed.contains(key) {
                findings.push(Finding {
                    path: emit_path(&attribute_path),
                    line,
                    severity: "info",
                    category: "performance",
                    title: format!("Email {attribute_label} `{key}` is not indexed"),
                    body: format!(
                        "`{key}` in `{database_id}/{collection_id}` is an email attribute with no \
                         index; looking an account up by email scans the {collection_type}."
                    ),
                    suggestion: "Add a key or unique index on the email attribute.".to_owned(),
                    insight_type: family.index_insight(),
                    resource_type: attribute_type,
                    resource_id: key.to_owned(),
                    parent_resource_type: collection_type,
                    parent_resource_id: collection_id.to_owned(),
                    cta: Some(index_cta(family, database_id, collection_id)),
                });
            }
        }

        let count = findings.len() - before;
        walkthrough.push(json!({
            "path": collection_path,
            "change": format!(
                "{attributes} {noun}, {indexes} {index_noun}, {count} {finding_noun}",
                attributes = attributes.len(),
                noun = plural(attributes.len(), "attribute"),
                indexes = indexes.len(),
                index_noun = plural(indexes.len(), "index"),
                count = count,
                finding_noun = plural(count, "finding"),
            ),
        }));
    }

    findings.sort_by(|left, right| {
        severity_rank(right.severity)
            .cmp(&severity_rank(left.severity))
            .then_with(|| left.path.cmp(&right.path))
            .then_with(|| left.title.cmp(&right.title))
    });
    walkthrough.sort_by(|left, right| left["path"].as_str().cmp(&right["path"].as_str()));

    let critical = count(&findings, "critical");
    let major = count(&findings, "major");
    let minor = count(&findings, "minor");
    let info = count(&findings, "info");
    let collections = rows.len();
    let attributes = attributes_total;
    let indexes = indexes_total;

    let total = critical + major + minor + info;
    let mut summary = format!(
        "Analyzed {collections} {collection_noun}, {attributes} {attribute_noun} and {indexes} {index_noun}: \
         {critical} critical, {major} major, {minor} minor and {info} info across {total} {finding_noun}.",
        collection_noun = plural(collections, "collection"),
        attribute_noun = plural(attributes, "attribute"),
        index_noun = plural(indexes, "index"),
        finding_noun = plural(total, "finding"),
    );
    if !findings.is_empty() {
        summary.push_str("\n\n");
        for finding in findings.iter().take(10) {
            summary.push_str(&format!("- **{}** `{}` — {}\n", finding.severity, finding.path, finding.title));
        }
        if findings.len() > 10 {
            summary.push_str(&format!("- {} more findings.\n", findings.len() - 10));
        }
    }

    let tier = if critical >= 2 {
        "F"
    } else if critical == 1 {
        "D"
    } else if major > 0 {
        "C"
    } else if minor > 0 {
        "B"
    } else if info > 0 {
        "A"
    } else {
        "S"
    };
    let tier_reason = if total == 0 {
        "No schema findings.".to_owned()
    } else {
        format!(
            "{total} {finding_noun} {verb} open: {critical} critical, {major} major, {minor} minor and {info} info.",
            finding_noun = plural(total, "finding"),
            verb = if total == 1 { "is" } else { "are" },
        )
    };
    let verdict = if critical + major > 0 {
        "request_changes"
    } else if minor + info > 0 {
        "comment"
    } else {
        "approve"
    };
    let categories: Vec<String> =
        findings.iter().map(|finding| finding.category.to_owned()).collect::<BTreeSet<_>>().into_iter().collect();

    Ok(Analysis {
        findings,
        summary,
        verdict,
        tier,
        tier_reason,
        walkthrough,
        categories,
        collections,
        attributes,
        indexes,
    })
}

fn collection_path(family: Family, database_id: &str, collection_id: &str) -> String {
    format!("databases/{database_id}/{}/{collection_id}", family.collection_noun())
}

fn index_cta(family: Family, database_id: &str, collection_id: &str) -> Value {
    let mut params = serde_json::Map::new();
    params.insert("databaseId".to_owned(), Value::String(database_id.to_owned()));
    params.insert(family.row_identifier().to_owned(), Value::String(collection_id.to_owned()));
    json!({
        "label": format!("Create an index on {collection_id}"),
        "service": family.cta_service(),
        "method": "createIndex",
        "params": params,
    })
}

fn sensitive_name(key: &str) -> bool {
    let key: String =
        key.chars().filter(|character| character.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
    ["password", "passwd", "secret", "token", "apikey", "privatekey", "credential"]
        .iter()
        .any(|marker| key.contains(marker))
}

fn count(findings: &[Finding], severity: &str) -> usize {
    findings.iter().filter(|finding| finding.severity == severity).count()
}

fn severity_rank(severity: &str) -> u8 {
    match severity {
        "critical" => 4,
        "major" => 3,
        "minor" => 2,
        _ => 1,
    }
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("{noun}")
    } else if noun == "index" {
        format!("{noun}es")
    } else {
        format!("{noun}s")
    }
}
