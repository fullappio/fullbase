use serde_json::{Value, json};
use worker::{
    Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Access, Denial, Scope},
    catalog_page::{self, Page},
    collections::{database_missing, decode_id},
    database_queries::Catalog,
    http, project,
};

/// A UUIDv7 (RFC 9562) as lowercase text: the statement's Unix time in milliseconds, the
/// version nibble, 12 random bits, the `10` variant, then 62 random bits. It is an expression,
/// not a subquery, so SQLite draws new random bits for every row of a multi-row write.
pub(crate) const UUID_V7_SQL: &str = "printf('%08x-%04x-7%03x-%04x-%012x', \
     CAST(unixepoch('subsec') * 1000 AS INTEGER) >> 16, CAST(unixepoch('subsec') * 1000 AS INTEGER) & 65535, \
     random() & 4095, 32768 | (random() & 16383), random() & 281474976710655)";

/// [`Family::sequence_text`] when only the database type column is at hand (a commit replays
/// the operations of every collection it touched).
pub(crate) fn sequence_text_for_type(database_type: &str, integer: &str) -> String {
    format!("CASE WHEN {database_type} = 'documentsdb' THEN {UUID_V7_SQL} ELSE CAST({integer} AS TEXT) END")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Family {
    Legacy,
    Tables,
    Documents,
    Vectors,
}

impl Family {
    pub(crate) fn from_namespace(namespace: &str) -> Option<Self> {
        match namespace {
            "databases" => Some(Self::Legacy),
            "tablesdb" => Some(Self::Tables),
            "documentsdb" => Some(Self::Documents),
            "vectorsdb" => Some(Self::Vectors),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::Tables => "tablesdb",
            Self::Documents => "documentsdb",
            Self::Vectors => "vectorsdb",
        }
    }

    /// SQL text of a new record's `$sequence`, from its integer sequence. The reference's
    /// DocumentsDB adapter numbers documents with a UUIDv7 string (captured reference bodies:
    /// `"$sequence":"01a21c46-6697-71a3-afc9-432e32cb43e2"`); Legacy, TablesDB and VectorsDB
    /// answer the integer. The integer stays the internal order and cursor key of every family.
    pub(crate) fn sequence_text(self, integer: &str) -> String {
        if self == Self::Documents { UUID_V7_SQL.to_owned() } else { format!("CAST({integer} AS TEXT)") }
    }

    pub(crate) fn allowed_types(self) -> &'static str {
        match self {
            Self::Legacy | Self::Tables => "('legacy', 'tablesdb')",
            Self::Documents => "('documentsdb')",
            Self::Vectors => "('vectorsdb')",
        }
    }

    pub(crate) fn collection_segment(self) -> &'static str {
        if self == Self::Tables { "tables" } else { "collections" }
    }

    pub(crate) fn collection_scope(self, write: bool) -> Scope {
        match (self, write) {
            (Self::Legacy, false) => Scope::CollectionsRead,
            (Self::Legacy, true) => Scope::CollectionsWrite,
            (Self::Tables, false) => Scope::TablesRead,
            (Self::Tables, true) => Scope::TablesWrite,
            (Self::Documents, false) => Scope::DocumentsDbCollectionsRead,
            (Self::Documents, true) => Scope::DocumentsDbCollectionsWrite,
            (Self::Vectors, false) => Scope::VectorsDbCollectionsRead,
            (Self::Vectors, true) => Scope::VectorsDbCollectionsWrite,
        }
    }

    pub(crate) fn record_scope(self, write: bool) -> Scope {
        match (self, write) {
            (Self::Legacy, false) => Scope::DocumentsRead,
            (Self::Legacy, true) => Scope::DocumentsWrite,
            (Self::Tables, false) => Scope::RowsRead,
            (Self::Tables, true) => Scope::RowsWrite,
            (Self::Documents, false) => Scope::DocumentsDbDocumentsRead,
            (Self::Documents, true) => Scope::DocumentsDbDocumentsWrite,
            (Self::Vectors, false) => Scope::VectorsDbDocumentsRead,
            (Self::Vectors, true) => Scope::VectorsDbDocumentsWrite,
        }
    }

    fn read_scope(self) -> Scope {
        match self {
            Self::Legacy | Self::Tables => Scope::DatabasesRead,
            Self::Documents => Scope::DocumentsDbRead,
            Self::Vectors => Scope::VectorsDbRead,
        }
    }

    pub(crate) fn write_scope(self) -> Scope {
        match self {
            Self::Legacy | Self::Tables => Scope::DatabasesWrite,
            Self::Documents => Scope::DocumentsDbWrite,
            Self::Vectors => Scope::VectorsDbWrite,
        }
    }
}

pub(crate) struct Grant {
    pub(crate) project: String,
    pub(crate) proof: String,
    pub(crate) scopes: String,
    pub(crate) actor: String,
}

impl Grant {
    pub(crate) async fn authenticate(
        request: &Request,
        env: &Env,
        db: &D1Database,
        scope: Scope,
    ) -> Result<std::result::Result<Self, Denial>> {
        let project = access::request_project(request)?;
        let (proof, actor) = if access::admin_mode(request, &project)? {
            match project::console_proof(request, db).await? {
                Ok(proof) => proof,
                Err(denial) => return Ok(Err(denial)),
            }
        } else {
            match access::require_project(request, env, scope, &project).await? {
                Access::Granted { key_digest: Some(key), .. } => (json!({"key":key}).to_string(), String::new()),
                Access::Denied(denial) => return Ok(Err(denial)),
                Access::Granted { .. } => return Ok(Err(Denial::Unauthorized)),
            }
        };
        let scopes = serde_json::to_string(scope.names())?;
        let grant = Self { project, proof, scopes, actor };
        let gate = project::GRANTED;
        if db
            .prepare(format!("SELECT 1 AS allowed WHERE {gate}"))
            .bind_refs(grant.args().map(D1Type::Text).iter())?
            .first::<u8>(Some("allowed"))
            .await?
            .is_none()
        {
            return Ok(Err(Denial::Unauthorized));
        }
        Ok(Ok(grant))
    }

    pub(crate) fn args(&self) -> [&str; 3] {
        [&self.project, &self.proof, &self.scopes]
    }
}

pub(crate) struct Route<'a> {
    family: Family,
    id: Option<&'a str>,
}

impl<'a> Route<'a> {
    pub(crate) fn lookup(path: &'a str) -> Option<Self> {
        let mut segments = path.strip_prefix("/v1/")?.splitn(2, '/');
        let namespace = segments.next()?;
        let id = segments.next();
        if id.is_some_and(|id| id.is_empty() || id.contains('/')) {
            return None;
        }
        Some(Self { family: Family::from_namespace(namespace)?, id })
    }

    pub(crate) async fn respond(self, request: &Request, env: &Env) -> Result<Response> {
        let db = env.d1("PLATFORM")?;
        let grant = match Grant::authenticate(request, env, &db, self.family.read_scope()).await? {
            Ok(grant) => grant,
            Err(denial) => return denial.response(),
        };
        let gate = project::GRANTED;
        let args = grant.args();
        let types = self.family.allowed_types();
        if let Some(encoded) = self.id {
            let Some(id) = decode_id(encoded) else {
                return http::error(
                    400,
                    "general_argument_invalid",
                    "Invalid `databaseId` param: Expected a valid database ID",
                );
            };
            let item = db
                .prepare(format!(
                    "SELECT response FROM platform_database_catalog
                 WHERE project_id=?1 AND id=?4 AND type IN {types} AND {gate}"
                ))
                .bind_refs(args.map(D1Type::Text).iter().chain([&D1Type::Text(&id)]))?
                .first::<String>(Some("response"))
                .await?;
            return match item {
                Some(item) => http::json_response(&serde_json::from_str::<Value>(&item)?),
                None => database_missing(&id),
            };
        }
        let source = format!(
            "SELECT id AS cursor_key, response, coalesce(source_sequence, rowid) AS sequence,
                    type IN {types} AS eligible
             FROM platform_database_catalog WHERE project_id=?1 AND {gate}"
        );
        match catalog_page::read(request, &db, Catalog::Databases, &source, &args, "Database").await? {
            Page::Rows { total, documents } => http::json_response(&json!({"total":total,"databases":documents})),
            Page::Rejected(response) => Ok(response),
        }
    }
}

pub fn valid_id(id: &str) -> bool {
    id.len() <= 36
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

/// Schema keys follow the reference `Key` validator rather than `CustomId`:
/// system indexes (`_key_metadata`, `_fulltext_search`, ...) start with an
/// underscore, so the first byte may be alphanumeric or `_`.
pub(crate) fn valid_key(key: &str) -> bool {
    key.len() <= 36
        && key.as_bytes().first().is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        && key.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}
