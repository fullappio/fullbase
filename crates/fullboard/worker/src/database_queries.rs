use std::borrow::Cow;

use serde::Deserialize;
use serde_json::Value;
use worker::Request;

use crate::{
    compute_catalog::Kind,
    compute_models,
    databases::{Family, valid_id},
};

#[derive(Clone, Copy)]
pub enum Catalog<'a> {
    Databases,
    Collections,
    Tables,
    Attributes,
    Indexes,
    Buckets,
    Files,
    FileTokens,
    Users,
    Identities,
    Passkeys,
    Projects,
    ProjectKeys,
    ProjectPlatforms,
    ProxyRules,
    ComputeResources(Kind),
    ComputeDeployments,
    ComputeVariables,
    SiteLogs,
    FunctionExecutions,
    Teams,
    Memberships,
    Presences,
    Messages,
    Providers,
    Topics,
    Subscribers,
    Targets,
    Transactions,
    Records(&'a [RecordColumn], Family),
}

#[derive(Clone, Copy)]
enum ValueKind {
    Text,
    TextArray,
    Integer,
    Boolean,
    Real,
    Dynamic,
}

#[derive(Clone)]
pub struct Field {
    sql: Cow<'static, str>,
    kind: ValueKind,
}

impl Field {
    const DEFAULT_SEQUENCE: Self = Self::new("sequence", ValueKind::Integer);
    const TIE_BREAKER: Self = Self::new("cursor_key", ValueKind::Text);

    const fn new(sql: &'static str, kind: ValueKind) -> Self {
        Self { sql: Cow::Borrowed(sql), kind }
    }

    fn parse(name: &str, catalog: Catalog<'_>) -> Result<Self, QueryError> {
        use Catalog::*;
        use ValueKind::*;
        let (sql, kind) = match (catalog, name) {
            (Attributes, "$id" | "$sequence") | (Indexes, "$sequence") => return Err(QueryError::Unsupported),
            (Indexes, "$id") => ("json_extract(response, '$.\"$id\"')", Text),
            (_, "$id") => ("cursor_key", Text),
            (Projects, "$createdAt") => ("project_created_at", Text),
            (_, "$createdAt") => ("json_extract(response, '$.\"$createdAt\"')", Text),
            (Projects, "$updatedAt") => ("project_updated_at", Text),
            (_, "$updatedAt") => ("json_extract(response, '$.\"$updatedAt\"')", Text),
            (_, "$sequence") => ("sequence", Integer),
            (Databases | Collections | Tables | Buckets | Files, "name") => ("json_extract(response, '$.name')", Text),
            (Collections | Tables | Buckets, "enabled") => ("json_extract(response, '$.enabled')", Boolean),
            (Buckets, "fileSecurity") => ("json_extract(response, '$.fileSecurity')", Boolean),
            (Buckets, "maximumFileSize") => ("json_extract(response, '$.maximumFileSize')", Integer),
            (Buckets, "totalSize") => ("json_extract(response, '$.totalSize')", Integer),
            (Buckets, "compression") | (Files, "compression") => ("json_extract(response, '$.compression')", Text),
            (Buckets | Files, "encryption") => ("json_extract(response, '$.encryption')", Boolean),
            (Files, "sizeOriginal") => ("json_extract(response, '$.sizeOriginal')", Integer),
            (Files, "sizeActual") => ("json_extract(response, '$.sizeActual')", Integer),
            (Files, "mimeType") => ("json_extract(response, '$.mimeType')", Text),
            (Files, "signature") => ("json_extract(response, '$.signature')", Text),
            (Files, "folder") => ("json_extract(response, '$.folder')", Text),
            (Files, "key") => ("json_extract(response, '$.key')", Text),
            (FileTokens, "expire") => ("json_extract(response, '$.expire')", Text),
            (Messages | Transactions, "status") => ("json_extract(response,'$.status')", Text),
            (Transactions, "expiresAt") => ("json_extract(response,'$.expiresAt')", Text),
            (Messages, "scheduledAt") => ("json_extract(response,'$.scheduledAt')", Text),
            (Messages, "deliveredAt") => ("json_extract(response,'$.deliveredAt')", Text),
            (Messages, "deliveredTotal") => ("json_extract(response,'$.deliveredTotal')", Integer),
            (Messages, "description") => ("description", Text),
            (Messages, "providerType") => ("json_extract(response,'$.providerType')", Text),
            (Messages, "users") => ("json_extract(response,'$.users')", TextArray),
            (Messages, "targets") => ("json_extract(response,'$.targets')", TextArray),
            (Providers | Topics, "name") => ("json_extract(response,'$.name')", Text),
            (Providers, "provider") => ("json_extract(response,'$.provider')", Text),
            (Providers, "type") => ("json_extract(response,'$.type')", Text),
            (Providers, "enabled") => ("json_extract(response,'$.enabled')", Boolean),
            (Topics, "description") => ("json_extract(response,'$.description')", Text),
            (Topics, "emailTotal") => ("json_extract(response,'$.emailTotal')", Integer),
            (Topics, "smsTotal") => ("json_extract(response,'$.smsTotal')", Integer),
            (Topics, "pushTotal") => ("json_extract(response,'$.pushTotal')", Integer),
            (Subscribers, "topicId") => ("topic_id", Text),
            (Subscribers, "targetId") => ("target_id", Text),
            (Subscribers, "userId") => ("user_id", Text),
            (Subscribers | Targets, "providerType") => ("provider_type", Text),
            (Targets, "providerId") => ("provider_id", Text),
            (Targets, "identifier") => ("identifier", Text),
            (Targets, "userId") => ("user_id", Text),
            (Users, "name") => ("json_extract(response, '$.name')", Text),
            (Users, "email") => ("contact_email", Text),
            (Users, "phone") => ("contact_phone", Text),
            (Users, "status") => ("enabled", Boolean),
            (Users, "passwordUpdate") => ("nullif(json_extract(response, '$.passwordUpdate'), '')", Text),
            (Users, "registration") => ("json_extract(response, '$.registration')", Text),
            (Users, "emailVerification") => ("json_extract(response, '$.emailVerification')", Boolean),
            (Users, "phoneVerification") => ("json_extract(response, '$.phoneVerification')", Boolean),
            (Users, "passwordPwned") => ("json_extract(response, '$.passwordPwned')", Boolean),
            (Users, "impersonator") => ("coalesce(json_extract(response, '$.impersonator'), 0)", Boolean),
            (Users, "accessedAt") => ("nullif(json_extract(response, '$.accessedAt'), '')", Text),
            (Users, "labels") => ("json_extract(response, '$.labels')", TextArray),
            (Projects, "name") => ("project_name", Text),
            (Projects, "teamId") => ("team_id", Text),
            (Projects, "labels") => ("project_labels", TextArray),
            (Projects, "accessedAt") => ("accessed_at", Text),
            (Identities, "userId") => ("identity_owner", Text),
            (Identities, "provider") => ("identity_provider", Text),
            (Identities, "providerUid") => ("identity_uid", Text),
            (Identities, "providerEmail") => ("identity_email", Text),
            (Identities, "providerAccessTokenExpiry") => {
                ("nullif(json_extract(response, '$.providerAccessTokenExpiry'), '')", Text)
            }
            (Passkeys, "name") => ("json_extract(response, '$.name')", Text),
            (Passkeys, "accessedAt") => ("nullif(json_extract(response, '$.accessedAt'), '')", Text),
            (ProjectKeys, "accessedAt") => ("nullif(json_extract(response, '$.accessedAt'), '')", Text),
            (ProjectKeys, "expire") => ("nullif(json_extract(response, '$.expire'), '')", Text),
            (ProjectKeys, "name") => ("json_extract(response, '$.name')", Text),
            (ProjectKeys, "scopes") => ("json_extract(response, '$.scopes')", TextArray),
            (ProjectPlatforms, "name") => ("json_extract(response, '$.name')", Text),
            (ProjectPlatforms, "type") => ("json_extract(response, '$.type')", Text),
            (ProjectPlatforms, "hostname") => ("nullif(json_extract(response, '$.hostname'), '')", Text),
            (ProjectPlatforms, "bundleIdentifier" | "applicationId" | "packageIdentifierName" | "packageName") => {
                ("json_extract(response, '$.key')", Text)
            }
            (ProxyRules, "domain") => ("domain", Text),
            (ComputeResources(_), "name") => ("json_extract(response, '$.name')", Text),
            (ComputeResources(_), "enabled") => ("json_extract(response, '$.enabled')", Boolean),
            (ComputeResources(_), "deploymentId") => ("json_extract(response, '$.deploymentId')", Text),
            (ComputeResources(_), "installationId") => ("json_extract(response, '$.installationId')", Text),
            (ComputeResources(Kind::Function), "runtime") => ("json_extract(response, '$.runtime')", Text),
            (ComputeResources(Kind::Function), "schedule") => ("json_extract(response, '$.schedule')", Text),
            (ComputeResources(Kind::Function), "scheduleNext") => ("schedule_next", Text),
            (ComputeResources(Kind::Function), "schedulePrevious") => ("schedule_previous", Text),
            (ComputeResources(Kind::Function), "timeout") => ("json_extract(response, '$.timeout')", Integer),
            (ComputeResources(Kind::Function), "entrypoint") => ("json_extract(response, '$.entrypoint')", Text),
            (ComputeResources(Kind::Function), "commands") => ("json_extract(response, '$.commands')", Text),
            (ComputeResources(Kind::Site), "framework") => ("json_extract(response, '$.framework')", Text),
            (ComputeResources(Kind::Site), "buildCommand") => ("json_extract(response, '$.buildCommand')", Text),
            (ComputeResources(Kind::Site), "installCommand") => ("json_extract(response, '$.installCommand')", Text),
            (ComputeResources(Kind::Site), "outputDirectory") => ("json_extract(response, '$.outputDirectory')", Text),
            (ComputeVariables, "key") => ("json_extract(response, '$.key')", Text),
            (ComputeVariables, "resourceType") => ("resource_kind", Text),
            (ComputeVariables, "resourceId") => ("resource_id", Text),
            (ComputeVariables, "secret") => ("json_extract(response, '$.secret')", Boolean),
            (ComputeDeployments, "buildSize") => ("json_extract(response, '$.buildSize')", Integer),
            (ComputeDeployments, "sourceSize") => ("json_extract(response, '$.sourceSize')", Integer),
            (ComputeDeployments, "totalSize") => ("json_extract(response, '$.totalSize')", Integer),
            (ComputeDeployments, "buildDuration") => ("json_extract(response, '$.buildDuration')", Integer),
            (ComputeDeployments, "activate") => ("json_extract(response, '$.activate')", Boolean),
            (ComputeDeployments, "type") => ("json_extract(response, '$.type')", Text),
            (ComputeDeployments, "status") => ("json_extract(response, '$.status')", Text),
            (SiteLogs | FunctionExecutions, "status") => ("json_extract(response, '$.status')", Text),
            (SiteLogs | FunctionExecutions, "responseStatusCode") => {
                ("json_extract(response, '$.responseStatusCode')", Integer)
            }
            (SiteLogs | FunctionExecutions, "duration") => ("json_extract(response, '$.duration')", Real),
            (SiteLogs | FunctionExecutions, "requestMethod") => ("json_extract(response, '$.requestMethod')", Text),
            (SiteLogs | FunctionExecutions, "requestPath") => ("json_extract(response, '$.requestPath')", Text),
            (SiteLogs | FunctionExecutions, "deploymentId") => ("json_extract(response, '$.deploymentId')", Text),
            (ProxyRules, "type") => ("json_extract(response, '$.type')", Text),
            (ProxyRules | FunctionExecutions, "trigger") => ("json_extract(response, '$.trigger')", Text),
            (ProxyRules, "deploymentResourceType") => ("json_extract(response, '$.deploymentResourceType')", Text),
            (ProxyRules, "deploymentResourceId") => ("json_extract(response, '$.deploymentResourceId')", Text),
            (ProxyRules, "deploymentId") => ("json_extract(response, '$.deploymentId')", Text),
            (ProxyRules, "deploymentVcsProviderBranch") => {
                ("json_extract(response, '$.deploymentVcsProviderBranch')", Text)
            }
            (Teams, "name") => ("json_extract(response, '$.name')", Text),
            (Teams, "total") => ("json_extract(response, '$.total')", Integer),
            (Teams, "billingPlan") => ("billing_plan", Text),
            (Memberships, "userId") => ("member_user", Text),
            (Memberships, "teamId") => ("member_team", Text),
            (Memberships, "invited") => ("member_invited", Text),
            (Memberships, "joined") => ("member_joined", Text),
            (Memberships, "confirm") => ("member_confirmed", Boolean),
            (Memberships, "roles") => ("member_roles", TextArray),
            (Presences, "userId") => ("presence_user", Text),
            (Presences, "status") => ("json_extract(response, '$.status')", Text),
            (Presences, "source") => ("json_extract(response, '$.source')", Text),
            (Presences, "expiresAt") => ("json_extract(response, '$.expiresAt')", Text),
            (Collections, "documentSecurity") | (Tables, "rowSecurity") => {
                ("json_extract(response, '$.documentSecurity')", Boolean)
            }
            (Attributes | Indexes, "key") => ("cursor_key", Text),
            (Attributes | Indexes, "type") => ("json_extract(response, '$.type')", Text),
            (Attributes | Indexes, "status") => ("json_extract(response, '$.status')", Text),
            (Attributes | Indexes, "error") => ("json_extract(response, '$.error')", Text),
            (Attributes, "size") => ("json_extract(response, '$.size')", Integer),
            (Attributes, "required") => ("json_extract(response, '$.required')", Boolean),
            (Attributes, "array") => ("json_extract(response, '$.array')", Boolean),
            (Indexes, "attributes") => return Err(QueryError::Unsupported),
            (Records(columns, family), name) => return record_field(name, columns, family),
            _ => return Err(QueryError::Invalid),
        };
        Ok(Self::new(sql, kind))
    }

    fn validate_value(&self, value: &Value) -> bool {
        match self.kind {
            ValueKind::Text | ValueKind::TextArray => value.is_string(),
            ValueKind::Integer => value.is_i64(),
            ValueKind::Boolean => value.is_boolean(),
            ValueKind::Real => value.is_number(),
            ValueKind::Dynamic => true,
        }
    }

    pub fn sql(&self) -> &str {
        &self.sql
    }
}

#[derive(Deserialize)]
pub struct RecordColumn {
    pub key: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub array: bool,
    status: Option<String>,
    #[serde(default, rename = "relationType")]
    pub relation_type: Option<String>,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default, rename = "twoWay")]
    two_way: bool,
    #[serde(default, rename = "twoWayKey")]
    pub two_way_key: Option<String>,
    #[serde(default, rename = "relatedCollection")]
    pub related_collection: Option<String>,
}

impl RecordColumn {
    pub fn available(&self) -> bool {
        self.status.as_deref().is_none_or(|status| status == "available")
    }

    /// Whether the relation value is stored on this record as a related id.
    pub fn stores_relation_key(&self) -> bool {
        let side = self.side.as_deref().unwrap_or("parent");
        match self.relation_type.as_deref().unwrap_or("oneToOne") {
            "oneToOne" => side == "parent" || self.two_way,
            "oneToMany" => side == "child",
            "manyToOne" => side == "parent",
            "manyToMany" => false,
            _ => true,
        }
    }

    /// Whether the expanded relation is a list of documents.
    pub fn relation_list(&self) -> bool {
        match self.relation_type.as_deref() {
            Some("oneToMany") => self.side.as_deref() != Some("child"),
            Some("manyToOne") => self.side.as_deref() != Some("parent"),
            Some("manyToMany") => true,
            _ => false,
        }
    }
}

pub(crate) const STORED_FIELDS: &[&str] =
    &["$id", "$sequence", "$databaseId", "$collectionId", "$tableId", "$createdAt", "$updatedAt", "$permissions"];

fn record_field(name: &str, columns: &[RecordColumn], family: Family) -> Result<Field, QueryError> {
    if family == Family::Documents || family == Family::Vectors && (name == "metadata" || name.starts_with("metadata."))
    {
        let path = document_path(name)?;
        return Ok(Field { sql: Cow::Owned(format!("json_extract(response, '{path}')")), kind: ValueKind::Dynamic });
    }
    let column = columns.iter().find(|column| column.key == name && column.available()).ok_or(QueryError::Invalid)?;
    // Only server-side schema keys from this alphabet can become SQL path
    // expressions. Filter values are bound independently as JSON.
    if !valid_id(name) || column.array {
        return Err(QueryError::Unsupported);
    }
    let kind = match column.kind.as_str() {
        "int" | "integer" | "bigint" => ValueKind::Integer,
        "double" | "float" => ValueKind::Real,
        "bool" | "boolean" => ValueKind::Boolean,
        "string" | "varchar" | "text" | "mediumtext" | "longtext" | "datetime" => ValueKind::Text,
        _ => return Err(QueryError::Unsupported),
    };
    Ok(Field { sql: Cow::Owned(format!("json_extract(response, '$.\"{name}\"')")), kind })
}

fn document_path(name: &str) -> Result<String, QueryError> {
    if name.len() > 256
        || name.split('.').any(|segment| {
            segment.is_empty()
                || !segment.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
    {
        return Err(QueryError::Invalid);
    }
    Ok(format!(r#"$."{}""#, name.replace('.', "\".\"")))
}

#[derive(Clone)]
pub struct Order {
    pub field: Field,
    pub descending: bool,
}

pub struct Cursor {
    pub id: String,
    pub before: bool,
}

pub struct QueryPlan<'a> {
    catalog: Catalog<'a>,
    fixed_parameters: usize,
    pub predicates: Vec<String>,
    pub values: Vec<String>,
    pub order: Vec<Order>,
    pub cursor: Option<Cursor>,
    pub limit: i32,
    pub offset: i32,
    pub include_total: bool,
    pub selections: Vec<String>,
    /// Relationship keys selected as `<key>.*`, expanded by the record read path.
    pub relations: Vec<String>,
    expire_compute_logs: bool,
}

#[derive(Debug)]
pub enum QueryError {
    Invalid,
    Unsupported,
}

#[derive(Deserialize)]
struct Wire {
    method: String,
    #[serde(default)]
    attribute: String,
    #[serde(default)]
    values: Vec<Value>,
}

pub fn pagination(request: &Request, default_limit: usize) -> Result<(usize, usize, bool), QueryError> {
    let url = request.url().map_err(|_| QueryError::Invalid)?;
    let (mut offset, mut limit, mut include_total) = (None, None, true);
    let mut queries = 0;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "total" => {
                include_total = match value.as_ref() {
                    "true" | "1" => true,
                    "false" | "0" => false,
                    _ => return Err(QueryError::Invalid),
                };
            }
            name if name == "queries" || (name.starts_with("queries[") && name.ends_with(']')) => {
                queries += 1;
                if queries > 100 || value.len() > 4096 {
                    return Err(QueryError::Invalid);
                }
                let query = serde_json::from_str::<Wire>(&value).map_err(|_| QueryError::Invalid)?;
                match query.method.as_str() {
                    "limit" => {
                        limit.get_or_insert(integer(&query, 1)? as usize);
                    }
                    "offset" => {
                        offset.get_or_insert(integer(&query, 0)? as usize);
                    }
                    _ => return Err(QueryError::Unsupported),
                }
            }
            _ => (),
        }
    }
    Ok((offset.unwrap_or(0), limit.unwrap_or(default_limit), include_total))
}

impl<'a> QueryPlan<'a> {
    pub fn parse(request: &Request, catalog: Catalog<'a>, fixed_parameters: usize) -> Result<Self, QueryError> {
        let url = request.url().map_err(|_| QueryError::Invalid)?;
        let limit = if matches!(catalog, Catalog::ProjectKeys) { 5000 } else { 25 };
        Self::parse_pairs(url.query_pairs(), catalog, fixed_parameters, limit)
    }

    pub fn mutation(filters: &[String], catalog: Catalog<'a>, fixed_parameters: usize) -> Result<Self, QueryError> {
        Self::parse_pairs(filters.iter().map(|filter| ("queries", filter.as_str())), catalog, fixed_parameters, -1)
    }

    fn parse_pairs<K: AsRef<str>, V: AsRef<str>>(
        pairs: impl Iterator<Item = (K, V)>,
        catalog: Catalog<'a>,
        fixed_parameters: usize,
        limit: i32,
    ) -> Result<Self, QueryError> {
        let mut query = Self {
            catalog,
            fixed_parameters,
            predicates: Vec::new(),
            values: Vec::new(),
            order: Vec::new(),
            cursor: None,
            limit,
            offset: 0,
            include_total: true,
            selections: Vec::new(),
            relations: Vec::new(),
            expire_compute_logs: matches!(catalog, Catalog::SiteLogs | Catalog::FunctionExecutions),
        };
        let mut count = 0;
        let mut limit_set = false;
        let mut offset_set = false;
        let mut expands_failed_logs = false;
        for (key, value) in pairs {
            let value = value.as_ref();
            match key.as_ref() {
                "total" => {
                    query.include_total = match value {
                        "true" | "1" => true,
                        "false" | "0" => false,
                        _ => return Err(QueryError::Invalid),
                    }
                }
                "search" if !value.is_empty() => {
                    if matches!(catalog, Catalog::Identities | Catalog::ComputeDeployments | Catalog::ComputeVariables)
                    {
                        return Err(QueryError::Invalid);
                    }
                    if !matches!(
                        catalog,
                        Catalog::Users
                            | Catalog::Projects
                            | Catalog::Teams
                            | Catalog::Memberships
                            | Catalog::Messages
                            | Catalog::Providers
                            | Catalog::Topics
                            | Catalog::Subscribers
                            | Catalog::ProxyRules
                            | Catalog::ComputeResources(_)
                    ) {
                        return Err(QueryError::Unsupported);
                    }
                    let condition = query.search(value)?;
                    query.predicates.push(condition);
                }
                name if name == "queries" || (name.starts_with("queries[") && name.ends_with(']')) => {
                    count += 1;
                    if count > 100 || value.len() > 4096 {
                        return Err(QueryError::Invalid);
                    }
                    let wire = serde_json::from_str::<Wire>(value).map_err(|_| QueryError::Invalid)?;
                    match wire.method.as_str() {
                        "limit" => {
                            let limit = integer(&wire, 1)?;
                            if limit > 5000 {
                                return Err(QueryError::Unsupported);
                            }
                            if !limit_set {
                                query.limit = limit;
                                limit_set = true;
                            }
                        }
                        "offset" => {
                            let offset = integer(&wire, 0)?;
                            if !offset_set {
                                query.offset = offset;
                                offset_set = true;
                            }
                        }
                        "orderAsc" | "orderDesc" => {
                            let field = match wire.attribute.as_str() {
                                "" => Field::DEFAULT_SEQUENCE,
                                attr => Field::parse(attr, catalog)?,
                            };
                            if matches!(field.kind, ValueKind::TextArray) {
                                return Err(QueryError::Invalid);
                            }
                            query.order.push(Order { field, descending: wire.method == "orderDesc" });
                        }
                        "cursorAfter" | "cursorBefore" => {
                            let [Value::String(id)] = wire.values.as_slice() else {
                                return Err(QueryError::Invalid);
                            };
                            if !valid_id(id) {
                                return Err(QueryError::Invalid);
                            }
                            if query.cursor.is_none() {
                                query.cursor = Some(Cursor { id: id.clone(), before: wire.method == "cursorBefore" });
                            }
                        }
                        "select" => match catalog {
                            Catalog::Projects => {
                                if wire.values.is_empty() {
                                    return Err(QueryError::Invalid);
                                }
                                for value in &wire.values {
                                    let name = value
                                        .as_str()
                                        .filter(|name| !name.is_empty() && !name.contains('.') && name.len() <= 128)
                                        .ok_or(QueryError::Invalid)?;
                                    query.selections.push(name.to_owned());
                                }
                            }
                            Catalog::ComputeDeployments => {
                                if wire.values.is_empty() {
                                    return Err(QueryError::Invalid);
                                }
                                let model = compute_models::defaults("deployment");
                                for value in &wire.values {
                                    let name = value.as_str().ok_or(QueryError::Invalid)?;
                                    if name != "*" && !model.contains_key(name) {
                                        return Err(QueryError::Invalid);
                                    }
                                    query.selections.push(name.to_owned());
                                }
                            }
                            Catalog::Records(columns, family) => {
                                if wire.values.is_empty() {
                                    return Err(QueryError::Invalid);
                                }
                                for value in &wire.values {
                                    let name = value.as_str().ok_or(QueryError::Invalid)?;
                                    if let Some(key) =
                                        name.strip_suffix(".*").filter(|key| !key.is_empty() && !key.contains('.'))
                                        && columns
                                            .iter()
                                            .any(|column| column.key == key && column.kind == "relationship")
                                    {
                                        if !columns.iter().any(|column| column.key == key && column.available()) {
                                            return Err(QueryError::Invalid);
                                        }
                                        if !query.relations.iter().any(|relation| relation == key) {
                                            query.relations.push(key.to_owned());
                                        }
                                        continue;
                                    }
                                    if name.contains('.') {
                                        return Err(QueryError::Unsupported);
                                    }
                                    if name != "*"
                                        && !STORED_FIELDS.contains(&name)
                                        && !(family == Family::Documents && document_path(name).is_ok())
                                        && !columns.iter().any(|column| {
                                            column.key == name && column.available() && column.kind != "relationship"
                                        })
                                    {
                                        return Err(QueryError::Invalid);
                                    }
                                    query.selections.push(name.to_owned());
                                }
                            }
                            Catalog::Users
                            | Catalog::Teams
                            | Catalog::Memberships
                            | Catalog::Identities
                            | Catalog::ProjectKeys
                            | Catalog::ProjectPlatforms
                            | Catalog::ProxyRules
                            | Catalog::ComputeResources(_)
                            | Catalog::ComputeVariables
                            | Catalog::SiteLogs
                            | Catalog::FunctionExecutions => {
                                return Err(QueryError::Invalid);
                            }
                            _ => return Err(QueryError::Unsupported),
                        },
                        _ => {
                            let mut include_expired = false;
                            if matches!(catalog, Catalog::SiteLogs | Catalog::FunctionExecutions)
                                && wire.method == "equal"
                                && wire.attribute == "status"
                            {
                                if wire.values.iter().any(|value| value != "failed") {
                                    query.expire_compute_logs = false;
                                }
                                if !expands_failed_logs && wire.values.iter().any(|value| value == "failed") {
                                    include_expired = true;
                                    expands_failed_logs = true;
                                }
                            }
                            let condition = query.compile(wire, 0)?;
                            query.predicates.push(if include_expired {
                                format!("({condition} OR json_extract(response,'$._fullboardTimedOut')=1)")
                            } else {
                                condition
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        if query.order.len() > 16 {
            return Err(QueryError::Unsupported);
        }
        if query.order.is_empty() {
            query.order.push(Order {
                field: Field::DEFAULT_SEQUENCE,
                descending: matches!(catalog, Catalog::SiteLogs | Catalog::FunctionExecutions),
            });
        }
        if matches!(catalog, Catalog::SiteLogs | Catalog::FunctionExecutions)
            && !query.order.iter().any(|order| matches!(order.field.sql(), "cursor_key" | "sequence"))
        {
            let first = &query.order[0];
            let descending = first.descending
                && matches!(
                    first.field.sql(),
                    "json_extract(response, '$.\"$createdAt\"')" | "json_extract(response, '$.\"$updatedAt\"')"
                );
            query.order.push(Order { field: Field::DEFAULT_SEQUENCE, descending });
        }
        if !matches!(catalog, Catalog::SiteLogs | Catalog::FunctionExecutions)
            || !query.order.iter().any(|order| order.field.sql() == "cursor_key")
        {
            let descending = if matches!(catalog, Catalog::SiteLogs | Catalog::FunctionExecutions) {
                query.order.last().is_some_and(|order| order.descending)
            } else {
                query.order[0].descending
            };
            query.order.push(Order { field: Field::TIE_BREAKER, descending });
        }
        Ok(query)
    }

    pub fn project(&self, record: &mut serde_json::Map<String, Value>) {
        if matches!(self.catalog, Catalog::SiteLogs | Catalog::FunctionExecutions)
            && record.remove("_fullboardTimedOut").and_then(|value| value.as_u64()) == Some(1)
            && self.expire_compute_logs
        {
            record.insert("status".to_owned(), "failed".into());
        }
        if self.selections.iter().any(|name| name == "*") || (self.selections.is_empty() && self.relations.is_empty()) {
            return;
        }
        record.retain(|name, _| {
            STORED_FIELDS.contains(&name.as_str()) || self.selections.contains(name) || self.relations.contains(name)
        });
    }

    fn compile(&mut self, query: Wire, depth: usize) -> Result<String, QueryError> {
        if depth > 12 {
            return Err(QueryError::Invalid);
        }
        if matches!(query.method.as_str(), "and" | "or") {
            if query.values.len() < 2 {
                return Err(QueryError::Invalid);
            }
            let connector = if query.method == "and" { " AND " } else { " OR " };
            let children = query
                .values
                .into_iter()
                .map(|value| {
                    let nested = match value {
                        Value::String(encoded) => serde_json::from_str(&encoded),
                        value => serde_json::from_value(value),
                    }
                    .map_err(|_| QueryError::Invalid)?;
                    self.compile(nested, depth + 1)
                })
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(format!("({})", children.join(connector)));
        }
        if matches!(
            query.method.as_str(),
            "search"
                | "notSearch"
                | "regex"
                | "orderRandom"
                | "select"
                | "join"
                | "innerJoin"
                | "leftJoin"
                | "distinct"
                | "groupBy"
                | "count"
                | "sum"
                | "min"
                | "max"
                | "avg"
        ) {
            if matches!(self.catalog, Catalog::Identities) {
                return Err(QueryError::Invalid);
            }
            if matches!(
                self.catalog,
                Catalog::Users
                    | Catalog::Teams
                    | Catalog::Memberships
                    | Catalog::Projects
                    | Catalog::Messages
                    | Catalog::Providers
                    | Catalog::Topics
                    | Catalog::Subscribers
            ) && matches!(query.method.as_str(), "search" | "notSearch")
            {
                let [Value::String(terms)] = query.values.as_slice() else {
                    return Err(QueryError::Invalid);
                };
                if query.attribute != "search" {
                    return Err(QueryError::Invalid);
                }
                let predicate = self.search(terms)?;
                return Ok(if query.method == "notSearch" { format!("NOT ({predicate})") } else { predicate });
            }
            return Err(QueryError::Unsupported);
        }

        let field = Field::parse(&query.attribute, self.catalog)?;
        let column = field.sql();
        let quantity = query.values.len();
        if quantity > 100 || !query.values.iter().all(|value| field.validate_value(value)) {
            return Err(QueryError::Invalid);
        }
        let dynamic_type = if matches!(field.kind, ValueKind::Dynamic) {
            let path = document_path(&query.attribute)?;
            let kind = format!("json_type(response, '{path}')");
            if matches!(
                query.method.as_str(),
                "equal" | "notEqual" | "contains" | "containsAny" | "notContains" | "containsAll"
            ) {
                return self.dynamic_match(&query, column, &path, &kind);
            }
            Some(kind)
        } else {
            None
        };
        if matches!(field.kind, ValueKind::TextArray) {
            if quantity == 0 {
                return Err(QueryError::Invalid);
            }
            let parameter = self.bind_values(&query.values)?;
            let matched = format!(
                "SELECT 1 FROM json_each({column}) label JOIN json_each(?{parameter}) wanted ON label.value = wanted.value"
            );
            return match query.method.as_str() {
                "contains" | "containsAny" => Ok(format!("EXISTS ({matched})")),
                "notContains" => Ok(format!("NOT EXISTS ({matched})")),
                "containsAll" => Ok(format!(
                    "NOT EXISTS (SELECT 1 FROM json_each(?{parameter}) wanted WHERE NOT EXISTS (
                        SELECT 1 FROM json_each({column}) label WHERE label.value = wanted.value))"
                )),
                _ => Err(QueryError::Invalid),
            };
        }
        let text_predicate = match query.method.as_str() {
            "startsWith" | "notStartsWith" => Some(format!("substr({column}, 1, length(needle.value)) = needle.value")),
            "endsWith" | "notEndsWith" => Some(format!(
                "length({column}) >= length(needle.value) AND substr({column}, length({column}) - length(needle.value) + 1) = needle.value",
            )),
            "contains" | "notContains" => Some(format!("instr({column}, needle.value) > 0")),
            _ => None,
        };
        if let Some(predicate) = text_predicate {
            if quantity == 0
                || !matches!(field.kind, ValueKind::Text | ValueKind::Dynamic)
                || !query.values.iter().all(Value::is_string)
            {
                return Err(QueryError::Invalid);
            }
            let index = self.bind_values(&query.values)?;
            let negation = if query.method.starts_with("not") { "NOT " } else { "" };
            let predicate = format!(
                "({column} IS NOT NULL AND {negation}EXISTS (SELECT 1 FROM json_each(?{index}) AS needle WHERE {predicate}))"
            );
            return Ok(if let Some(kind) = dynamic_type {
                format!("({kind}='text' AND {predicate})")
            } else {
                predicate
            });
        }
        let operator = match query.method.as_str() {
            "isNull" if quantity == 0 => return Ok(format!("{column} IS NULL")),
            "isNotNull" if quantity == 0 => return Ok(format!("{column} IS NOT NULL")),
            "equal" if quantity > 0 => "IN",
            "notEqual" if quantity > 0 => "NOT IN",
            "lessThan" if quantity == 1 => "<",
            "lessThanEqual" if quantity == 1 => "<=",
            "greaterThan" if quantity == 1 => ">",
            "greaterThanEqual" if quantity == 1 => ">=",
            "between" if quantity == 2 => "BETWEEN",
            "notBetween" if quantity == 2 => "NOT BETWEEN",
            _ => return Err(QueryError::Invalid),
        };
        let index = self.bind_values(&query.values)?;
        let predicate = match operator {
            "IN" | "NOT IN" => format!("{column} {operator} (SELECT value FROM json_each(?{index}))"),
            "BETWEEN" | "NOT BETWEEN" => {
                format!("{column} {operator} json_extract(?{index}, '$[0]') AND json_extract(?{index}, '$[1]')")
            }
            _ => format!("{column} {operator} json_extract(?{index}, '$[0]')"),
        };
        if let Some(kind) = dynamic_type {
            let guard = if query.values.iter().all(Value::is_string) {
                format!("{kind}='text'")
            } else if query.values.iter().all(Value::is_number) {
                format!("{kind} IN ('integer','real')")
            } else {
                return Err(QueryError::Invalid);
            };
            return Ok(format!("({guard} AND {predicate})"));
        }
        Ok(predicate)
    }

    fn dynamic_match(&mut self, query: &Wire, column: &str, path: &str, kind: &str) -> Result<String, QueryError> {
        if query.values.is_empty() {
            return Err(QueryError::Invalid);
        }
        let parameter = self.bind_values(&query.values)?;
        let numeric = "('integer','real')";
        let member = format!(
            "({kind}='array' AND EXISTS (
                SELECT 1 FROM json_each(response, '{path}') member
                WHERE (member.type=wanted.type OR (member.type IN {numeric} AND wanted.type IN {numeric}))
                  AND member.value IS wanted.value
             ))"
        );
        let compare = if matches!(query.method.as_str(), "equal" | "notEqual") {
            format!(
                "(({kind}=wanted.type OR ({kind} IN {numeric} AND wanted.type IN {numeric})
                    OR ({kind} IS NULL AND wanted.type='null')) AND {column} IS wanted.value) OR {member}"
            )
        } else {
            format!("({kind}='text' AND wanted.type='text' AND instr({column}, wanted.value)>0) OR {member}")
        };
        let wanted = format!("SELECT 1 FROM json_each(?{parameter}) wanted");
        Ok(match query.method.as_str() {
            "containsAll" => format!("NOT EXISTS ({wanted} WHERE NOT coalesce(({compare}),0))"),
            "notEqual" | "notContains" => format!("NOT EXISTS ({wanted} WHERE {compare})"),
            _ => format!("EXISTS ({wanted} WHERE {compare})"),
        })
    }
    fn bind_values(&mut self, values: &[Value]) -> Result<usize, QueryError> {
        if self.values.len() + self.fixed_parameters >= 97 {
            return Err(QueryError::Unsupported);
        }
        self.values.push(serde_json::to_string(values).map_err(|_| QueryError::Invalid)?);
        Ok(self.values.len() + self.fixed_parameters)
    }

    fn search(&mut self, terms: &str) -> Result<String, QueryError> {
        if terms.chars().count() > 256 {
            return Err(QueryError::Invalid);
        }
        let (record, table) = match self.catalog {
            Catalog::Users => ("user_rowid", "platform_users_search"),
            Catalog::Teams => ("team_rowid", "platform_teams_search"),
            Catalog::Projects => ("project_rowid", "platform_projects_search"),
            Catalog::Memberships => ("membership_rowid", "platform_memberships_search"),
            Catalog::Messages => ("message_rowid", "platform_messaging_message_search"),
            Catalog::Providers => ("provider_rowid", "platform_messaging_provider_search"),
            Catalog::Topics => ("topic_rowid", "platform_messaging_topic_search"),
            Catalog::Subscribers => ("subscriber_rowid", "platform_messaging_subscriber_search"),
            Catalog::ProxyRules => ("sequence", "platform_proxy_rules_search"),
            Catalog::ComputeResources(_) => ("resource_rowid", "platform_compute_search"),
            _ => return Err(QueryError::Unsupported),
        };
        let expression = terms
            .split_whitespace()
            .filter(|term| term.chars().any(char::is_alphanumeric))
            .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" AND ");
        if expression.is_empty() {
            return Ok("0".to_owned());
        }
        let index = self.bind_values(&[Value::String(expression)])?;
        Ok(format!("{record} IN (SELECT rowid FROM {table} WHERE {table} MATCH json_extract(?{index}, '$[0]'))"))
    }
}

fn integer(wire: &Wire, minimum: i64) -> Result<i32, QueryError> {
    let [value] = wire.values.as_slice() else {
        return Err(QueryError::Invalid);
    };
    let value = value.as_i64().filter(|value| *value >= minimum).ok_or(QueryError::Invalid)?;
    i32::try_from(value).map_err(|_| QueryError::Invalid)
}
