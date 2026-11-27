use std::borrow::Cow;

use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{Request, Response};

use crate::{
    compute_catalog::Kind,
    compute_models,
    databases::{Family, valid_id},
    http,
    records::pattern::{self, Pattern},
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
    /// A record read carries the collection's index definitions so `search`
    /// can be scoped to a declared fulltext index. Writes keep `Records`: a
    /// search filter on a bulk mutation is refused rather than answered
    /// against the wrong fulltext state.
    RecordList(&'a [RecordColumn], &'a [RecordIndex], Family),
}

impl<'a> Catalog<'a> {
    fn record_fields(self) -> Option<(&'a [RecordColumn], Family)> {
        match self {
            Self::Records(columns, family) => Some((columns, family)),
            Self::RecordList(columns, _, family) => Some((columns, family)),
            _ => None,
        }
    }

    fn record_indexes(self) -> &'a [RecordIndex] {
        match self {
            Self::RecordList(_, indexes, _) => indexes,
            _ => &[],
        }
    }
}

#[derive(Clone, Copy)]
enum ValueKind {
    Text,
    TextArray,
    /// A scalar or mixed array attribute. Only the containment methods and
    /// `isNull`/`isNotNull` apply, as the reference array rule says.
    Array,
    Integer,
    Boolean,
    Real,
    Dynamic,
    /// A spatial attribute of the given declared type.
    Spatial(&'static str),
    /// A vector attribute of the declared dimension.
    Vector(usize),
}

impl ValueKind {
    fn spatial(self) -> Option<&'static str> {
        match self {
            Self::Spatial(kind) => Some(kind),
            _ => None,
        }
    }

    fn vector(self) -> Option<usize> {
        match self {
            Self::Vector(size) => Some(size),
            _ => None,
        }
    }

    fn array(self) -> bool {
        matches!(self, Self::TextArray | Self::Array)
    }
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
            (Attributes, "$id") => ("cursor_key", Text),
            (Indexes, "$id") => ("json_extract(response, '$.\"$id\"')", Text),
            (Attributes | Indexes, "$sequence") => ("sequence", Integer),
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
            // `Queries\Platforms` lists bundleIdentifier, applicationId,
            // packageIdentifierName and packageName, but `Queries\Base` keeps only
            // the allowed keys the `platforms` collection declares (type, name,
            // hostname; app/config/collections/platform.php), so the reference
            // refuses every other attribute as missing from the schema.
            (ProjectPlatforms, name) => {
                return Err(QueryError::Reason(format!("Attribute not found in schema: {name}")));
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
            (Indexes, "attributes") => ("json_extract(response, '$.attributes')", TextArray),
            (Records(..) | RecordList(..), name) => {
                let (columns, family) = catalog.record_fields().ok_or(QueryError::Invalid)?;
                return record_field(name, columns, family);
            }
            _ => return Err(QueryError::Invalid),
        };
        Ok(Self::new(sql, kind))
    }

    fn validate_value(&self, value: &Value) -> bool {
        match self.kind {
            ValueKind::Text | ValueKind::TextArray => value.is_string(),
            ValueKind::Array => {
                matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null)
            }
            ValueKind::Integer => value.is_i64(),
            ValueKind::Boolean => value.is_boolean(),
            ValueKind::Real => value.is_number(),
            ValueKind::Dynamic => true,
            ValueKind::Spatial(_) => value.is_array(),
            ValueKind::Vector(size) => {
                value.as_array().is_some_and(|values| values.len() == size && values.iter().all(Value::is_number))
            }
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
    /// The declared dimension of a `vector` attribute.
    #[serde(default)]
    pub size: Option<u64>,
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

/// The definition of an index declared on a record collection, as stored in
/// `platform_collection_schema`. A read only needs the fulltext ones.
#[derive(Deserialize)]
pub struct RecordIndex {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub attributes: Vec<String>,
    status: Option<String>,
}

impl RecordIndex {
    pub fn available(&self) -> bool {
        self.status.as_deref().is_none_or(|status| status == "available")
    }

    pub fn fulltext(&self) -> bool {
        self.kind == "fulltext"
    }

    /// Whether this index makes `attribute` searchable.
    pub fn covers(&self, attribute: &str) -> bool {
        self.available() && self.fulltext() && self.attributes.iter().any(|key| key == attribute)
    }
}

impl RecordColumn {
    pub fn available(&self) -> bool {
        self.status.as_deref().is_none_or(|status| status == "available")
    }

    /// An attribute still being added: the reference's collection already lists it.
    pub fn provisioning(&self) -> bool {
        self.status.as_deref() == Some("processing")
    }

    /// Whether the relationship is readable from both collections.
    pub fn two_way(&self) -> bool {
        self.two_way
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

/// Record stamps and `datetime` attributes are stored as `Z` text and answered
/// as `+00:00` (`crate::http::wire_datetime`). A comparison against a value a
/// client read back from a response compares the stored form, so the two spellings
/// of one instant match and order the same way.
/// Transactions keep the same `Z` text for their stamps in `platform_transactions`;
/// their `expiresAt` is rendered by `MODEL` in the wire form already, so a `Z`
/// value is turned into `+00:00` there instead.
fn stored_datetime_form(attribute: &str, catalog: Catalog<'_>) -> Option<fn(&str) -> Option<String>> {
    let stored: fn(&str) -> Option<String> = crate::http::stored_datetime;
    if matches!(catalog, Catalog::Transactions) {
        return match attribute {
            "$createdAt" | "$updatedAt" => Some(stored),
            "expiresAt" => Some(crate::http::wire_datetime),
            _ => None,
        };
    }
    let (columns, _) = catalog.record_fields()?;
    (matches!(attribute, "$createdAt" | "$updatedAt")
        || columns.iter().any(|column| column.key == attribute && column.kind == "datetime" && column.available()))
    .then_some(stored)
}

pub(crate) const STORED_FIELDS: &[&str] =
    &["$id", "$sequence", "$databaseId", "$collectionId", "$tableId", "$createdAt", "$updatedAt", "$permissions"];

fn record_field(name: &str, columns: &[RecordColumn], family: Family) -> Result<Field, QueryError> {
    if family == Family::Documents || family == Family::Vectors && (name == "metadata" || name.starts_with("metadata."))
    {
        let path = document_path(name)?;
        // A dotted path into the VectorsDB `metadata` object attribute is validated
        // as text (`Filter::isValid()`, `$isDottedOnObject`); DocumentsDB declares no
        // attributes, so its paths take any value.
        let kind = if family == Family::Vectors && name.contains('.') { ValueKind::Text } else { ValueKind::Dynamic };
        return Ok(Field { sql: Cow::Owned(format!("json_extract(response, '{path}')")), kind });
    }
    let column = columns.iter().find(|column| column.key == name && column.available()).ok_or_else(|| {
        // A dotted path on a declared object attribute is a reference feature
        // this runtime does not evaluate; an ordinary unknown key is invalid.
        if let Some((prefix, _)) = name.split_once('.') {
            if columns.iter().any(|column| column.key == prefix && column.available() && column.kind == "object") {
                return QueryError::Unsupported;
            }
        }
        QueryError::Invalid
    })?;
    // Only server-side schema keys from this alphabet can become SQL path
    // expressions. Filter values are bound independently as JSON.
    if !valid_id(name) {
        return Err(QueryError::Invalid);
    }
    if column.kind == "object" {
        // Object containment/equality filters need JSON object comparison the
        // D1 query compiler does not implement.
        return Err(QueryError::Unsupported);
    }
    let sql = Cow::Owned(format!("json_extract(response, '$.\"{name}\"')"));
    if column.array {
        // Array attributes only accept the containment methods and null
        // checks, so no element type has to be resolved here.
        return Ok(Field { sql, kind: ValueKind::Array });
    }
    let kind = match column.kind.as_str() {
        "int" | "integer" | "bigint" => ValueKind::Integer,
        "double" | "float" => ValueKind::Real,
        "bool" | "boolean" => ValueKind::Boolean,
        "string" | "varchar" | "text" | "mediumtext" | "longtext" | "datetime" => ValueKind::Text,
        "point" => ValueKind::Spatial("point"),
        "linestring" => ValueKind::Spatial("linestring"),
        "polygon" => ValueKind::Spatial("polygon"),
        "vector" => {
            let size = usize::try_from(column.size.unwrap_or(0)).map_err(|_| QueryError::Invalid)?;
            ValueKind::Vector(size)
        }
        _ => return Err(QueryError::Unsupported),
    };
    Ok(Field { sql, kind })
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
    /// The attribute the caller ordered by, empty for the implicit sequence
    /// order and the cursor tie-breaker. Aggregate reads resolve it to an
    /// output alias.
    pub name: String,
}

pub struct Cursor {
    pub id: String,
    pub before: bool,
}

/// One inner join. `main_attribute`/`joined_attribute` are column keys, or
/// `$id` for the record id.
pub struct Join {
    pub collection: String,
    pub alias: String,
    pub main_attribute: String,
    pub joined_attribute: String,
}

/// One `regex` filter. D1 has no `REGEXP` function, so the read fetches the
/// rows its other predicates select and evaluates the pattern here.
pub struct RegexFilter {
    pub attribute: String,
    pub pattern: Pattern,
}

/// One aggregate expression of an `aggregate()` read.
#[derive(Clone)]
pub struct Aggregate {
    pub function: &'static str,
    pub attribute: String,
    pub alias: String,
}

/// A HAVING comparison on an aggregate alias or a group-by column.
pub struct Having {
    pub method: String,
    pub attribute: String,
    pub values: Vec<Value>,
}

/// A vector similarity query. It orders rows by distance and adds `$distance`
/// to each row; the reference never turns it into a WHERE predicate.
pub struct VectorQuery {
    pub field: Field,
    pub metric: &'static str,
    pub values: Vec<f64>,
}

pub struct QueryPlan<'a> {
    catalog: Catalog<'a>,
    fixed_parameters: usize,
    pub predicates: Vec<String>,
    pub values: Vec<String>,
    pub order: Vec<Order>,
    /// Whether the caller supplied an order method, as opposed to the implicit
    /// sequence order a record read uses.
    pub order_explicit: bool,
    pub cursor: Option<Cursor>,
    pub limit: i32,
    pub offset: i32,
    /// `orderRandom` asks the database for a random order. The reference drops
    /// a cursor given with it, so this plan carries no cursor either.
    pub random: bool,
    /// Patterns the read evaluates after the SQL predicates, in query order.
    pub regex: Vec<RegexFilter>,
    pub include_total: bool,
    pub selections: Vec<String>,
    /// Relationship keys selected as `<key>.*`, expanded by the record read path.
    pub relations: Vec<String>,
    /// Whether the plan filters on the collection fulltext index. A pending
    /// transaction view does not carry fulltext rows, so the read path refuses
    /// that combination instead of dropping staged records.
    pub fulltext: bool,
    /// Inner joins declared by `join`/`innerJoin`. Only equality ON conditions
    /// on a main attribute and a joined attribute are represented; the read
    /// path turns each into a filtered EXISTS over the joined collection.
    pub joins: Vec<Join>,
    pub aggregates: Vec<Aggregate>,
    /// Group expressions paired with the response key they are read under.
    pub group_by: Vec<(Field, String)>,
    pub having: Vec<Having>,
    pub distinct: bool,
    pub vector: Option<VectorQuery>,
    expire_compute_logs: bool,
}

#[derive(Debug)]
pub enum QueryError {
    Invalid,
    /// An invalid query whose reason the reference's query validator states; it
    /// answers `Invalid query: <reason>`.
    Reason(String),
    Unsupported,
}

#[derive(Deserialize)]
struct Wire {
    method: String,
    #[serde(default)]
    attribute: String,
    #[serde(default)]
    alias: String,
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

/// The reason the reference gives for an invalid catalog list query, when it
/// has one. Its list actions append `Query::search('search', $term)` after
/// parsing `queries`, so a collection without a `search` attribute fails in
/// `Database::find` with the Utopia `Documents` validator description, but
/// only once every other query is valid.
pub fn invalid_message(request: &Request, catalog: Catalog<'_>) -> String {
    const GENERIC: &str = "Invalid query";
    if !matches!(catalog, Catalog::Identities | Catalog::ComputeDeployments) {
        return GENERIC.to_owned();
    }
    let Ok(url) = request.url() else { return GENERIC.to_owned() };
    if !url.query_pairs().any(|(key, value)| key == "search" && !value.is_empty()) {
        return GENERIC.to_owned();
    }
    let others = url.query_pairs().filter(|(key, _)| key != "search");
    match QueryPlan::parse_pairs(others, catalog, 0, 25) {
        Ok(_) => "Invalid query: Attribute not found in schema: search".to_owned(),
        Err(_) => GENERIC.to_owned(),
    }
}

impl<'a> QueryPlan<'a> {
    pub fn parse(request: &Request, catalog: Catalog<'a>, fixed_parameters: usize) -> Result<Self, QueryError> {
        let url = request.url().map_err(|_| QueryError::Invalid)?;
        let limit = if matches!(catalog, Catalog::ProjectKeys) { 5000 } else { 25 };
        Self::parse_pairs(url.query_pairs(), catalog, fixed_parameters, limit)
    }

    pub fn mutation(filters: &[String], catalog: Catalog<'a>, fixed_parameters: usize) -> Result<Self, QueryError> {
        let plan = Self::parse_pairs(
            filters.iter().map(|filter| ("queries", filter.as_str())),
            catalog,
            fixed_parameters,
            -1,
        )?;
        // A bulk mutation compiles its filters straight to SQL; a pattern has no
        // SQL form in D1, so it cannot decide which rows the write touches.
        if !plan.regex.is_empty() {
            return Err(QueryError::Unsupported);
        }
        Ok(plan)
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
            order_explicit: false,
            cursor: None,
            limit,
            offset: 0,
            random: false,
            regex: Vec::new(),
            include_total: true,
            selections: Vec::new(),
            relations: Vec::new(),
            fulltext: false,
            joins: Vec::new(),
            aggregates: Vec::new(),
            group_by: Vec::new(),
            having: Vec::new(),
            distinct: false,
            vector: None,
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
                            | Catalog::Databases
                            | Catalog::Collections
                            | Catalog::Tables
                            | Catalog::Buckets
                            | Catalog::Files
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
                            if field.kind.array() {
                                return Err(QueryError::Invalid);
                            }
                            if field.kind.spatial().is_some() {
                                return Err(QueryError::Unsupported);
                            }
                            query.order.push(Order {
                                field,
                                descending: wire.method == "orderDesc",
                                name: wire.attribute.clone(),
                            });
                            query.order_explicit = true;
                        }
                        "orderRandom" => {
                            // Query::orderRandom() carries no attribute; a random order
                            // is the whole clause. The reference accepts it on every
                            // adapter with the OrderRandom capability.
                            query.random = true;
                            query.order_explicit = true;
                        }
                        "cursorAfter" | "cursorBefore" => {
                            let id = cursor_id(&wire.values).ok_or(QueryError::Invalid)?;
                            if !valid_id(id) {
                                return Err(QueryError::Invalid);
                            }
                            if query.cursor.is_none() {
                                query.cursor =
                                    Some(Cursor { id: id.to_owned(), before: wire.method == "cursorBefore" });
                            }
                        }
                        "join" | "innerJoin" => {
                            if !matches!(catalog, Catalog::RecordList(..)) {
                                return Err(QueryError::Invalid);
                            }
                            let join = parse_join(&wire)?;
                            if query.joins.iter().any(|existing| existing.alias == join.alias) {
                                return Err(QueryError::Invalid);
                            }
                            query.joins.push(join);
                        }
                        "leftJoin" => {
                            // A left join keeps unmatched main rows, so it is not an
                            // existence filter; the joined row would have to be
                            // projected. The reference accepts it.
                            return Err(QueryError::Unsupported);
                        }
                        "count" | "countDistinct" | "sum" | "avg" | "min" | "max" => {
                            if !matches!(catalog, Catalog::RecordList(..)) {
                                return Err(QueryError::Invalid);
                            }
                            query.aggregates.push(query.aggregate_of(&wire)?);
                        }
                        "groupBy" => {
                            if !matches!(catalog, Catalog::RecordList(..)) {
                                return Err(QueryError::Invalid);
                            }
                            if wire.values.is_empty() || wire.values.len() > 16 {
                                return Err(QueryError::Invalid);
                            }
                            for value in &wire.values {
                                let name = value.as_str().ok_or(QueryError::Invalid)?;
                                let field = Field::parse(name, catalog)?;
                                if field.kind.array() || field.kind.spatial().is_some() || field.kind.vector().is_some()
                                {
                                    return Err(QueryError::Invalid);
                                }
                                if !query.group_by.iter().any(|(_, key)| key == name) {
                                    query.group_by.push((field, name.to_owned()));
                                }
                            }
                        }
                        "having" => {
                            if !matches!(catalog, Catalog::RecordList(..)) {
                                return Err(QueryError::Invalid);
                            }
                            if wire.values.is_empty() || wire.values.len() > 32 {
                                return Err(QueryError::Invalid);
                            }
                            for value in &wire.values {
                                let nested = match value {
                                    Value::String(encoded) => serde_json::from_str(encoded),
                                    value => serde_json::from_value(value.clone()),
                                }
                                .map_err(|_| QueryError::Invalid)?;
                                query.having.push(having_of(nested)?);
                            }
                        }
                        "distinct" => {
                            if !matches!(catalog, Catalog::RecordList(..)) {
                                return Err(QueryError::Unsupported);
                            }
                            if !wire.values.is_empty() || !wire.attribute.is_empty() {
                                return Err(QueryError::Invalid);
                            }
                            query.distinct = true;
                        }
                        "vectorDot" | "vectorCosine" | "vectorEuclidean" => {
                            if !matches!(catalog, Catalog::RecordList(..)) {
                                return Err(QueryError::Invalid);
                            }
                            if query.vector.is_some() {
                                return Err(QueryError::Invalid);
                            }
                            query.vector = Some(vector_of(&wire, catalog)?);
                        }
                        "regex" => {
                            let field = Field::parse(&wire.attribute, catalog)?;
                            if !matches!(field.kind, ValueKind::Text | ValueKind::Dynamic) {
                                return Err(QueryError::Invalid);
                            }
                            let [Value::String(pattern)] = wire.values.as_slice() else {
                                return Err(QueryError::Invalid);
                            };
                            let compiled = Pattern::compile(pattern).map_err(|()| QueryError::Invalid)?;
                            let predicate = query.regex_prefilter(&field, &wire.attribute, pattern)?;
                            query.predicates.push(predicate);
                            query.regex.push(RegexFilter { attribute: wire.attribute.clone(), pattern: compiled });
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
                            Catalog::Records(..) | Catalog::RecordList(..) => {
                                let (columns, family) = catalog.record_fields().ok_or(QueryError::Invalid)?;
                                if wire.values.is_empty() {
                                    return Err(QueryError::Invalid);
                                }
                                for value in &wire.values {
                                    let name = value.as_str().ok_or(QueryError::Invalid)?;
                                    if let Some(key) = name.strip_suffix(".*").filter(|key| !key.is_empty())
                                        && let Some((root, _)) = key.split_once('.')
                                    {
                                        // A wildcard under a relationship (`key.*` or a
                                        // nested `key.related.*`) expands that relation.
                                        if columns.iter().any(|column| {
                                            column.key == root && column.kind == "relationship" && column.available()
                                        }) {
                                            if !query.relations.iter().any(|relation| relation == root) {
                                                query.relations.push(root.to_owned());
                                            }
                                            continue;
                                        }
                                    }
                                    if let Some((root, _)) = name.split_once('.') {
                                        if columns
                                            .iter()
                                            .any(|column| column.key == root && column.kind == "relationship")
                                        {
                                            // The reference validates the nested path and
                                            // selects it inside the related documents; this
                                            // runtime expands the relationship whole.
                                            if !columns.iter().any(|column| column.key == root && column.available()) {
                                                return Err(QueryError::Invalid);
                                            }
                                            if !query.relations.iter().any(|relation| relation == root) {
                                                query.relations.push(root.to_owned());
                                            }
                                            continue;
                                        }
                                        if family == Family::Documents && document_path(name).is_ok() {
                                            // Schemaless documents keep the top-level object
                                            // that holds the selected path.
                                            let root = root.to_owned();
                                            if !query.selections.contains(&root) {
                                                query.selections.push(root);
                                            }
                                            continue;
                                        }
                                        if family != Family::Documents
                                            && !columns.iter().any(|column| column.key == root)
                                        {
                                            return Err(QueryError::Reason(format!(
                                                "Attribute not found in schema: {root}"
                                            )));
                                        }
                                        return Err(QueryError::Invalid);
                                    }
                                    if name != "*"
                                        && family != Family::Documents
                                        && !STORED_FIELDS.contains(&name)
                                        && !columns.iter().any(|column| column.key == name)
                                    {
                                        return Err(QueryError::Reason(format!(
                                            "Attribute not found in schema: {name}"
                                        )));
                                    }
                                    if name != "*"
                                        && !STORED_FIELDS.contains(&name)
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
                            _ => return Err(QueryError::Invalid),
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
        // The reference drops a cursor given with orderRandom: a random order
        // cannot be paged, and 7.x read the request as a random page from the
        // start.
        if query.random {
            query.cursor = None;
        }
        if query.order.is_empty() && !query.random {
            query.order.push(Order {
                field: Field::DEFAULT_SEQUENCE,
                descending: matches!(catalog, Catalog::SiteLogs | Catalog::FunctionExecutions),
                name: String::new(),
            });
        }
        // The reference always ends the order with `$sequence`, using the leading
        // `$createdAt`/`$updatedAt` direction (ASC otherwise), then `$id` in the same
        // direction. A cursor captured on two rows with equal sort values therefore
        // addresses the same boundary on both engines. Random orders need neither:
        // the tie-breakers cannot make a random page stable and no cursor survives.
        if !query.random {
            if !query.order.iter().any(|order| order.field.sql() == "sequence") {
                let leading = &query.order[0];
                let descending = leading.descending
                    && matches!(
                        leading.field.sql(),
                        "json_extract(response, '$.\"$createdAt\"')" | "json_extract(response, '$.\"$updatedAt\"')"
                    );
                query.order.push(Order { field: Field::DEFAULT_SEQUENCE, descending, name: String::new() });
            }
            let sequence_descending =
                query.order.iter().find(|order| order.field.sql() == "sequence").is_some_and(|order| order.descending);
            if !query.order.iter().any(|order| order.field.sql() == "cursor_key") {
                query.order.push(Order {
                    field: Field::TIE_BREAKER,
                    descending: sequence_descending,
                    name: String::new(),
                });
            }
        }
        let joins = std::mem::take(&mut query.joins);
        for join in &joins {
            let predicate = query.join_predicate(join)?;
            query.predicates.push(predicate);
        }
        query.joins = joins;
        query.validate_shape()?;
        Ok(query)
    }

    /// Whether the read returns shaped rows (aggregates, groups or distinct
    /// values) instead of record documents.
    pub fn shaped(&self) -> bool {
        !self.aggregates.is_empty() || !self.group_by.is_empty() || !self.having.is_empty() || self.distinct
    }

    pub fn aggregate_mode(&self) -> bool {
        !self.aggregates.is_empty() || !self.group_by.is_empty() || !self.having.is_empty()
    }

    /// The ORDER BY of an aggregate/group/distinct read. Only output names can
    /// be ordered by, because the input columns no longer exist after the
    /// grouping.
    pub fn shaped_order_sql(&self) -> Result<Option<String>, QueryError> {
        if !self.order_explicit {
            return Ok(None);
        }
        let mut parts = Vec::new();
        if self.random {
            parts.push("RANDOM()".to_owned());
        }
        for order in &self.order {
            if order.name.is_empty() {
                continue;
            }
            let known = self.aggregates.iter().any(|aggregate| aggregate.alias == order.name)
                || self.group_by.iter().any(|(_, name)| name == &order.name)
                || self.selections.contains(&order.name);
            if !known {
                return Err(QueryError::Unsupported);
            }
            parts.push(format!("{} {}", quote_alias(&order.name), if order.descending { "DESC" } else { "ASC" }));
        }
        Ok((!parts.is_empty()).then(|| parts.join(", ")))
    }

    fn validate_shape(&self) -> Result<(), QueryError> {
        let shaped = self.aggregate_mode();
        if self.vector.is_some() && (shaped || self.distinct) {
            return Err(QueryError::Invalid);
        }
        if self.random && self.distinct {
            // `SELECT DISTINCT ... ORDER BY RANDOM()` is rejected by SQL itself;
            // the reference surfaces the database error.
            return Err(QueryError::Invalid);
        }
        if shaped {
            // An aggregation row holds its groups and aggregates only. A select
            // may name `*` or one of the groupBy attributes, as `Select::
            // isGroupedSelection()` requires; anything else is ungrouped.
            for selection in &self.selections {
                if selection != "*" && !self.group_by.iter().any(|(_, name)| name == selection) {
                    return Err(QueryError::Invalid);
                }
            }
        }
        for having in &self.having {
            let aggregate = self.aggregates.iter().any(|aggregate| aggregate.alias == having.attribute);
            let grouped = self.group_by.iter().any(|(_, name)| name == &having.attribute);
            if !aggregate && !grouped {
                return Err(QueryError::Invalid);
            }
        }
        Ok(())
    }

    fn join_predicate(&mut self, join: &Join) -> Result<String, QueryError> {
        let (_, family) = self.catalog.record_fields().ok_or(QueryError::Invalid)?;
        let parameter = self.bind_values(&[Value::String(join.collection.clone())])?;
        // `bind_values` binds a JSON array; `records()` compares `?3` to the
        // collection id as a scalar, so read the id out of the array.
        let joined = crate::records::records(family).replace("?3", &format!("json_extract(?{parameter}, '$[0]')"));
        let main = if join.main_attribute == "$id" {
            "cursor_key".to_owned()
        } else {
            Field::parse(&join.main_attribute, self.catalog)?.sql().to_owned()
        };
        // The joined source also exposes `response` and `cursor_key`. A bare
        // name in the EXISTS would resolve to the joined row, so project only
        // the joined key under a private name and keep the main side correlated
        // to the outer list source.
        let joined_attribute = if join.joined_attribute == "$id" {
            "json_extract(response, '$.$id')".to_owned()
        } else {
            if !valid_id(&join.joined_attribute) {
                return Err(QueryError::Invalid);
            }
            format!("json_extract(response, '$.{}')", join.joined_attribute)
        };
        Ok(format!(
            "EXISTS (SELECT 1 FROM (SELECT {joined_attribute} AS joined_key FROM ({joined})) AS joined WHERE {main} = joined.joined_key)"
        ))
    }

    fn aggregate_of(&self, wire: &Wire) -> Result<Aggregate, QueryError> {
        let function = match wire.method.as_str() {
            "count" => "COUNT",
            "countDistinct" => "COUNT_DISTINCT",
            "sum" => "SUM",
            "avg" => "AVG",
            "min" => "MIN",
            "max" => "MAX",
            _ => return Err(QueryError::Invalid),
        };
        let attribute = wire.attribute.trim();
        let attribute = if attribute.is_empty() {
            if function == "COUNT" || function == "COUNT_DISTINCT" {
                "*"
            } else {
                return Err(QueryError::Invalid);
            }
        } else {
            attribute
        };
        if attribute == "*" && function == "COUNT_DISTINCT" {
            return Err(QueryError::Invalid);
        }
        if attribute != "*" {
            let field = Field::parse(attribute, self.catalog)?;
            let countable = matches!(function, "COUNT" | "COUNT_DISTINCT");
            let extremum = matches!(function, "MIN" | "MAX");
            if !countable && (field.kind.spatial().is_some() || field.kind.vector().is_some()) {
                return Err(QueryError::Invalid);
            }
            if extremum && (field.kind.array() || matches!(field.kind, ValueKind::Boolean)) {
                return Err(QueryError::Invalid);
            }
            if matches!(function, "SUM" | "AVG")
                && !matches!(field.kind, ValueKind::Integer | ValueKind::Real | ValueKind::Dynamic)
            {
                return Err(QueryError::Invalid);
            }
        }
        let alias = if wire.alias.is_empty() {
            function.to_ascii_lowercase().replace('_', "")
        } else {
            if !valid_alias(&wire.alias) {
                return Err(QueryError::Invalid);
            }
            wire.alias.clone()
        };
        Ok(Aggregate { function, attribute: attribute.to_owned(), alias })
    }

    /// The SQL select expressions and the GROUP BY/HAVING tail of an aggregate
    /// or distinct read. The caller places the select list after `SELECT` and
    /// the tail after the source and predicates.
    pub fn shape_sql(&mut self) -> Result<(String, String), QueryError> {
        if !self.aggregate_mode() && !self.distinct {
            return Err(QueryError::Invalid);
        }
        let mut selects = Vec::new();
        for aggregate in &self.aggregates {
            let column = aggregate_column(&aggregate.attribute, self.catalog)?;
            let expression = match aggregate.function {
                "COUNT_DISTINCT" => format!("COUNT(DISTINCT {column})"),
                function => format!("{function}({column})"),
            };
            selects.push(format!("{expression} AS {}", quote_alias(&aggregate.alias)));
        }
        for (field, name) in &self.group_by {
            selects.push(format!("{} AS {}", field.sql(), quote_alias(name)));
        }
        if self.distinct && self.aggregates.is_empty() && self.group_by.is_empty() {
            if self.selections.iter().any(|name| name == "*") {
                selects.push("response".to_owned());
            } else if self.selections.is_empty() {
                selects.push("response".to_owned());
            } else {
                for name in &self.selections {
                    if name.contains('.') {
                        return Err(QueryError::Unsupported);
                    }
                    let field = Field::parse(name, self.catalog)?;
                    selects.push(format!("{} AS {}", field.sql(), quote_alias(name)));
                }
            }
        }
        if selects.is_empty() {
            return Err(QueryError::Invalid);
        }
        let sql = selects.join(", ");
        let mut tail = String::new();
        if !self.group_by.is_empty() {
            let groups = self.group_by.iter().map(|(field, _)| field.sql().to_owned()).collect::<Vec<_>>().join(", ");
            tail.push_str(&format!(" GROUP BY {groups}"));
        }
        if !self.having.is_empty() {
            let having = std::mem::take(&mut self.having);
            let mut conditions = Vec::with_capacity(having.len());
            for condition in &having {
                conditions.push(self.having_sql(condition)?);
            }
            tail.push_str(&format!(" HAVING {}", conditions.join(" AND ")));
        }
        Ok((sql, tail))
    }

    fn having_sql(&mut self, having: &Having) -> Result<String, QueryError> {
        let column = quote_alias(&having.attribute);
        let method = having.method.as_str();
        let values = &having.values;
        let valid = match method {
            "equal" | "notEqual" => !values.is_empty(),
            "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" => values.len() == 1,
            "between" | "notBetween" => values.len() == 2,
            "isNull" | "isNotNull" => values.is_empty(),
            _ => return Err(QueryError::Invalid),
        };
        if !valid
            || !values
                .iter()
                .all(|value| matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null))
        {
            return Err(QueryError::Invalid);
        }
        Ok(match method {
            "equal" | "notEqual" => {
                let parameter = self.bind_values(values)?;
                format!(
                    "{column} {} (SELECT value FROM json_each(?{parameter}))",
                    if method == "equal" { "IN" } else { "NOT IN" }
                )
            }
            "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" => {
                let parameter = self.bind_values(&values[..1])?;
                let operator = match method {
                    "lessThan" => "<",
                    "lessThanEqual" => "<=",
                    "greaterThan" => ">",
                    _ => ">=",
                };
                format!("{column} {operator} json_extract(?{parameter}, '$[0]')")
            }
            "between" | "notBetween" => {
                let parameter = self.bind_values(values)?;
                format!(
                    "{column} {} json_extract(?{parameter}, '$[0]') AND json_extract(?{parameter}, '$[1]')",
                    if method == "between" { "BETWEEN" } else { "NOT BETWEEN" }
                )
            }
            "isNull" => format!("{column} IS NULL"),
            _ => format!("{column} IS NOT NULL"),
        })
    }

    fn regex_prefilter(&mut self, field: &Field, attribute: &str, pattern: &str) -> Result<String, QueryError> {
        let column = field.sql().to_owned();
        let guard = if matches!(field.kind, ValueKind::Dynamic) {
            let path = document_path(attribute)?;
            Some(format!("json_type(response, '{path}')='text'"))
        } else {
            None
        };
        let Some((anchored, literal)) = pattern::literal_run(pattern) else {
            return Ok(guard.unwrap_or_else(|| format!("{column} IS NOT NULL")));
        };
        let length = i64::try_from(literal.chars().count()).map_err(|_| QueryError::Invalid)?;
        let parameter = self.bind_values(&[Value::String(literal)])?;
        let coarse = if anchored {
            format!("substr({column}, 1, {length}) = json_extract(?{parameter}, '$[0]')")
        } else {
            format!("instr({column}, json_extract(?{parameter}, '$[0]')) > 0")
        };
        Ok(match guard {
            Some(guard) => format!("({guard} AND {coarse})"),
            None => coarse,
        })
    }

    /// Whether a record matches every `regex` filter of this plan. A pattern
    /// only matches a string value, as PostgreSQL's `~` yields NULL for any
    /// other type and drops the row.
    pub fn matches(&self, document: &Map<String, Value>) -> bool {
        self.regex.iter().all(|filter| {
            document_value(document, &filter.attribute)
                .and_then(Value::as_str)
                .is_some_and(|value| filter.pattern.is_match(value))
        })
    }

    /// Whether a serialized record matches every `regex` filter of this plan.
    pub fn matches_response(&self, response: &str) -> bool {
        serde_json::from_str::<Map<String, Value>>(response).is_ok_and(|document| self.matches(&document))
    }

    /// Whether the read must evaluate patterns in the Worker after the SQL
    /// predicates. Shaped reads cannot: SQL already aggregated the candidates.
    pub fn post_filtered(&self) -> bool {
        !self.regex.is_empty()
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

    fn compile(&mut self, mut query: Wire, depth: usize) -> Result<String, QueryError> {
        if depth > 12 {
            return Err(QueryError::Invalid);
        }
        if let Some((alias, _)) = query.attribute.split_once('.')
            && self.joins.iter().any(|join| join.alias == alias)
        {
            // Filters on a joined column need the joined row in the SELECT; the
            // single-table read plan only uses the join for existence.
            return Err(QueryError::Unsupported);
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
        if matches!(query.method.as_str(), "search" | "notSearch") {
            if matches!(self.catalog, Catalog::Records(..) | Catalog::RecordList(..)) {
                return self.compile_search(&query);
            }
            if let Some(fields) = catalog_search_fields(self.catalog) {
                if query.method == "notSearch" {
                    return Err(QueryError::Unsupported);
                }
                let [Value::String(terms)] = query.values.as_slice() else {
                    return Err(QueryError::Invalid);
                };
                if query.attribute != "search" {
                    return Err(QueryError::Invalid);
                }
                return self.catalog_search(terms, fields);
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
            ) {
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
        if matches!(
            query.method.as_str(),
            "regex"
                | "orderRandom"
                | "select"
                | "join"
                | "innerJoin"
                | "leftJoin"
                | "rightJoin"
                | "fullOuterJoin"
                | "crossJoin"
                | "naturalJoin"
                | "distinct"
                | "groupBy"
                | "having"
                | "count"
                | "countDistinct"
                | "sum"
                | "min"
                | "max"
                | "avg"
                | "vectorDot"
                | "vectorCosine"
                | "vectorEuclidean"
        ) {
            if matches!(self.catalog, Catalog::Identities) {
                return Err(QueryError::Invalid);
            }
            return Err(QueryError::Unsupported);
        }

        let field = Field::parse(&query.attribute, self.catalog)?;
        if let Some(stored_form) = stored_datetime_form(&query.attribute, self.catalog)
            && matches!(
                query.method.as_str(),
                "equal"
                    | "notEqual"
                    | "lessThan"
                    | "lessThanEqual"
                    | "greaterThan"
                    | "greaterThanEqual"
                    | "between"
                    | "notBetween"
            )
        {
            for value in &mut query.values {
                if let Value::String(text) = value
                    && let Some(stored) = stored_form(text)
                {
                    *text = stored;
                }
            }
        }
        if field.kind.spatial().is_some() || field.kind.vector().is_some() {
            if query.values.is_empty() && matches!(query.method.as_str(), "isNull" | "isNotNull") {
                return Ok(format!("{} IS {}NULL", field.sql(), if query.method == "isNull" { "" } else { "NOT " }));
            }
            let Some(kind) = field.kind.spatial() else {
                return Err(QueryError::Invalid);
            };
            return self.compile_spatial(&query, field.sql(), kind);
        }
        let column = field.sql();
        let quantity = query.values.len();
        // `Validator\Query\Filter` names the attribute, or the object attribute a dotted
        // path starts with.
        let reported = query.attribute.split_once('.').map_or(query.attribute.as_str(), |(prefix, _)| prefix);
        if quantity > 100 {
            return Err(QueryError::Reason(format!("Query on attribute has greater than 100 values: {reported}")));
        }
        if !query.values.iter().all(|value| field.validate_value(value)) {
            return Err(QueryError::Reason(format!("Query value is invalid for attribute \"{reported}\"")));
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
        if matches!(query.method.as_str(), "isNull" | "isNotNull") {
            if quantity != 0 {
                return Err(QueryError::Invalid);
            }
            return Ok(format!("{column} IS {}NULL", if query.method == "isNull" { "" } else { "NOT " }));
        }
        if field.kind.array() {
            if quantity == 0 {
                return Err(QueryError::Invalid);
            }
            let parameter = self.bind_values(&query.values)?;
            let matched = format!(
                "SELECT 1 FROM json_each({column}) label JOIN json_each(?{parameter}) wanted ON label.value = wanted.value"
            );
            return match query.method.as_str() {
                "contains" | "containsAny" => Ok(format!("EXISTS ({matched})")),
                "notContains" => Ok(format!("({column} IS NOT NULL AND NOT EXISTS ({matched}))")),
                "containsAll" => Ok(format!(
                    "({column} IS NOT NULL AND NOT EXISTS (SELECT 1 FROM json_each(?{parameter}) wanted WHERE NOT EXISTS (
                        SELECT 1 FROM json_each({column}) label WHERE label.value = wanted.value)))"
                )),
                _ => Err(QueryError::Invalid),
            };
        }
        let text_predicate = match query.method.as_str() {
            "startsWith" | "notStartsWith" => Some(format!("substr({column}, 1, length(needle.value)) = needle.value")),
            "endsWith" | "notEndsWith" => Some(format!(
                "length({column}) >= length(needle.value) AND substr({column}, length({column}) - length(needle.value) + 1) = needle.value",
            )),
            "contains" | "containsAny" | "notContains" | "containsAll" => {
                Some(format!("instr({column}, needle.value) > 0"))
            }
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
            // `contains`/`containsAny` match any value, `containsAll` every
            // value, `notContains` none of them — the reference's OR, AND and
            // negated OR of LIKE patterns.
            let predicate = match query.method.as_str() {
                "containsAll" => format!(
                    "({column} IS NOT NULL AND NOT EXISTS (SELECT 1 FROM json_each(?{index}) AS needle WHERE NOT ({predicate})))"
                ),
                method if method.starts_with("not") => format!(
                    "({column} IS NOT NULL AND NOT EXISTS (SELECT 1 FROM json_each(?{index}) AS needle WHERE {predicate}))"
                ),
                _ => format!(
                    "({column} IS NOT NULL AND EXISTS (SELECT 1 FROM json_each(?{index}) AS needle WHERE {predicate}))"
                ),
            };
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

    fn catalog_search(&mut self, terms: &str, fields: &[&str]) -> Result<String, QueryError> {
        if terms.chars().count() > 256 {
            return Err(QueryError::Invalid);
        }
        let tokens = terms
            .split_whitespace()
            .filter(|token| token.chars().any(char::is_alphanumeric))
            .map(str::to_lowercase)
            .collect::<Vec<_>>();
        if tokens.is_empty() {
            return Ok("0".to_owned());
        }
        let haystack =
            fields.iter().map(|field| format!("lower(coalesce({field}, ''))")).collect::<Vec<_>>().join(" || ' ' || ");
        let mut predicates = Vec::with_capacity(tokens.len());
        for token in tokens {
            let parameter = self.bind_values(&[Value::String(token)])?;
            predicates.push(format!("instr(({haystack}), json_extract(?{parameter}, '$[0]')) > 0"));
        }
        Ok(format!("({})", predicates.join(" AND ")))
    }

    fn search(&mut self, terms: &str) -> Result<String, QueryError> {
        if let Some(fields) = catalog_search_fields(self.catalog) {
            return self.catalog_search(terms, fields);
        }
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
        let expression = if matches!(self.catalog, Catalog::ProxyRules) {
            rule_search_expression(terms)
        } else {
            terms
                .split_whitespace()
                .filter(|term| term.chars().any(char::is_alphanumeric))
                .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(" AND ")
        };
        if expression.is_empty() {
            return Ok("0".to_owned());
        }
        let index = self.bind_values(&[Value::String(expression)])?;
        Ok(format!("{record} IN (SELECT rowid FROM {table} WHERE {table} MATCH json_extract(?{index}, '$[0]'))"))
    }

    /// Fulltext search over the attributes a `fulltext` index declares.
    ///
    /// `platform_record_search_index` holds one row per (record, indexed
    /// attribute) and `platform_record_search` indexes its terms by
    /// `search_rowid`. `?1`/`?2`/`?3` are the project, database and collection
    /// for every record source in this runtime (`records()`, the bulk-write
    /// selection and the transaction view all bind them first).
    fn compile_search(&mut self, query: &Wire) -> Result<String, QueryError> {
        let [Value::String(terms)] = query.values.as_slice() else {
            return Err(QueryError::Invalid);
        };
        let attribute = query.attribute.as_str();
        if !self.catalog.record_indexes().iter().any(|index| index.covers(attribute)) {
            return Err(QueryError::Invalid);
        }
        let expression = fulltext_expression(terms);
        if expression.is_empty() {
            return Ok(if query.method == "notSearch" { "1".to_owned() } else { "0".to_owned() });
        }
        let parameter = self.bind_values(&[Value::String(expression), Value::String(attribute.to_owned())])?;
        self.fulltext = true;
        let matched = format!(
            "cursor_key IN (
               SELECT mapping.record_id
               FROM platform_record_search
               JOIN platform_record_search_index AS mapping ON mapping.search_rowid = platform_record_search.rowid
               WHERE platform_record_search MATCH json_extract(?{parameter}, '$[0]')
                 AND mapping.project_id = ?1
                 AND mapping.database_id = ?2
                 AND mapping.collection_id = ?3
                 AND mapping.attribute = json_extract(?{parameter}, '$[1]'))"
        );
        Ok(if query.method == "notSearch" { format!("NOT ({matched})") } else { matched })
    }

    /// Spatial filters compile against the coordinates stored in the record
    /// response. `equal`/`contains` follow the reference spatial mapping
    /// (`spatialEquals` and `covers`); every predicate is exact and runs before
    /// the page is cut.
    fn compile_spatial(&mut self, query: &Wire, column: &str, kind: &'static str) -> Result<String, QueryError> {
        let method = query.method.as_str();
        if matches!(method, "distanceEqual" | "distanceNotEqual" | "distanceGreaterThan" | "distanceLessThan") {
            return self.compile_distance(query, column, kind);
        }
        let (predicate, negate) = match method {
            "equal" | "spatialEquals" => ("equals", false),
            "notEqual" | "notSpatialEquals" => ("equals", true),
            "contains" | "covers" => ("covers", false),
            "notContains" | "notCovers" => ("covers", true),
            "intersects" => ("intersects", false),
            "notIntersects" => ("intersects", true),
            "crosses" => ("crosses", false),
            "notCrosses" => ("crosses", true),
            "overlaps" => ("overlaps", false),
            "notOverlaps" => ("overlaps", true),
            "touches" => ("touches", false),
            "notTouches" => ("touches", true),
            _ => return Err(QueryError::Invalid),
        };
        let [value] = query.values.as_slice() else {
            return Err(QueryError::Invalid);
        };
        let geometry = Geometry::parse(value).ok_or(QueryError::Invalid)?;
        let parameter = self.bind_values(std::slice::from_ref(value))?;
        let query_expr = format!("json_extract(?{parameter}, '$[0]')");
        let predicate = geometry_predicate(kind, column, &geometry, &query_expr, predicate);
        Ok(if negate {
            // The reference computes `NOT ST_*(NULL, ...)`, which is NULL and
            // drops a record without the attribute; keep that behaviour.
            format!("({column} IS NOT NULL AND NOT ({predicate}))")
        } else {
            predicate
        })
    }

    /// Point distance in coordinate units (planar, degrees) or metres
    /// (great-circle, WGS84 mean radius). The reference computes metres with
    /// PostGIS geography; the difference from the ellipsoid is below 0.5 %.
    fn compile_distance(&mut self, query: &Wire, column: &str, kind: &'static str) -> Result<String, QueryError> {
        let (geometry, distance, meters) = distance_tuple(&query.values)?;
        let Geometry::Point((x, y)) = geometry else {
            return Err(QueryError::Unsupported);
        };
        if kind != "point" {
            return Err(QueryError::Unsupported);
        }
        let operator = match query.method.as_str() {
            "distanceLessThan" => "<",
            "distanceGreaterThan" => ">",
            "distanceEqual" => "=",
            "distanceNotEqual" => "!=",
            _ => return Err(QueryError::Invalid),
        };
        if distance < 0.0 {
            return Ok(match operator {
                "<" | "=" => "0".to_owned(),
                _ => "1".to_owned(),
            });
        }
        let parameter = self.bind_values(&[Value::from(x), Value::from(y)])?;
        let gx = format!("json_extract({column}, '$[0]')");
        let gy = format!("json_extract({column}, '$[1]')");
        let qx = format!("json_extract(?{parameter}, '$[0]')");
        let qy = format!("json_extract(?{parameter}, '$[1]')");
        if meters {
            // Compare the haversine term against sin(distance / 2R)^2 so the
            // predicate avoids asin and stays indexable by SQLite.
            let threshold = (distance / (2.0 * 6_371_008.8)).sin().powi(2);
            let delta_y = format!("radians(({gy}) - ({qy}))");
            let delta_x = format!("radians(({gx}) - ({qx}))");
            let haversine = format!(
                "(sin(({delta_y}) / 2.0) * sin(({delta_y}) / 2.0)
                  + cos(radians({qy})) * cos(radians({gy}))
                    * sin(({delta_x}) / 2.0) * sin(({delta_x}) / 2.0))"
            );
            Ok(format!("(({haversine}) {operator} {threshold})"))
        } else {
            let squared = format!("((({gx}) - ({qx})) * (({gx}) - ({qx})) + (({gy}) - ({qy})) * (({gy}) - ({qy})))");
            let threshold = distance * distance;
            Ok(format!("({squared} {operator} {threshold})"))
        }
    }

    /// The pgvector distance expression for the plan's vector query. The read
    /// path orders by it ascending, adds it as `$distance`, and never uses it
    /// as a filter, matching the reference.
    pub fn vector_distance(&mut self) -> Result<String, QueryError> {
        let Some((column, metric, values)) =
            self.vector.as_ref().map(|vector| (vector.field.sql().to_owned(), vector.metric, vector.values.clone()))
        else {
            return Err(QueryError::Invalid);
        };
        let values = values.into_iter().map(Value::from).collect::<Vec<_>>();
        let parameter = self.bind_values(&[Value::Array(values)])?;
        let query = format!("json_extract(?{parameter}, '$[0]')");
        let dot = format!(
            "(SELECT sum(CAST(first.value AS REAL) * CAST(second.value AS REAL))
               FROM json_each({column}) AS first, json_each({query}) AS second
              WHERE first.key = second.key)"
        );
        let left_norm = format!(
            "(SELECT sum(CAST(first.value AS REAL) * CAST(first.value AS REAL))
               FROM json_each({column}) AS first)"
        );
        let right_norm = format!(
            "(SELECT sum(CAST(second.value AS REAL) * CAST(second.value AS REAL))
               FROM json_each({query}) AS second)"
        );
        Ok(match metric {
            // pgvector `<#>` is the negative inner product.
            "dot" => format!("(- {dot})"),
            // pgvector `<=>` is the cosine distance.
            "cosine" => format!("(1.0 - ({dot}) / (sqrt({left_norm}) * sqrt({right_norm})))"),
            // pgvector `<->` is the Euclidean distance.
            _ => format!(
                "sqrt((SELECT sum((CAST(first.value AS REAL) - CAST(second.value AS REAL))
                    * (CAST(first.value AS REAL) - CAST(second.value AS REAL)))
                   FROM json_each({column}) AS first, json_each({query}) AS second
                  WHERE first.key = second.key))"
            ),
        })
    }
}

/// The value at a dotted document path, as `document_path()` spells it.
fn document_value<'a>(document: &'a Map<String, Value>, path: &str) -> Option<&'a Value> {
    let mut segments = path.split('.');
    let mut value = document.get(segments.next()?)?;
    for segment in segments {
        value = value.as_object()?.get(segment)?;
    }
    Some(value)
}

fn valid_alias(alias: &str) -> bool {
    !alias.is_empty()
        && alias.len() <= 128
        && alias.as_bytes()[0].is_ascii_alphanumeric()
        && alias.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn quote_alias(alias: &str) -> String {
    format!("\"{}\"", alias.replace('"', "\"\""))
}

fn aggregate_column(attribute: &str, catalog: Catalog<'_>) -> Result<String, QueryError> {
    if attribute == "*" {
        return Ok("*".to_owned());
    }
    Ok(Field::parse(attribute, catalog)?.sql().to_owned())
}

fn having_of(wire: Wire) -> Result<Having, QueryError> {
    if !valid_alias(&wire.attribute) {
        return Err(QueryError::Invalid);
    }
    if !matches!(
        wire.method.as_str(),
        "equal"
            | "notEqual"
            | "lessThan"
            | "lessThanEqual"
            | "greaterThan"
            | "greaterThanEqual"
            | "between"
            | "notBetween"
            | "isNull"
            | "isNotNull"
    ) {
        return Err(QueryError::Unsupported);
    }
    Ok(Having { method: wire.method, attribute: wire.attribute, values: wire.values })
}

fn vector_of(wire: &Wire, catalog: Catalog<'_>) -> Result<VectorQuery, QueryError> {
    let field = Field::parse(&wire.attribute, catalog)?;
    let size = field.kind.vector().ok_or(QueryError::Invalid)?;
    let [Value::Array(values)] = wire.values.as_slice() else {
        return Err(QueryError::Invalid);
    };
    if size == 0 || values.len() != size {
        return Err(QueryError::Invalid);
    }
    let mut vector = Vec::with_capacity(values.len());
    for value in values {
        let number = value.as_f64().filter(|number| number.is_finite()).ok_or(QueryError::Invalid)?;
        vector.push(number);
    }
    let metric = match wire.method.as_str() {
        "vectorDot" => "dot",
        "vectorCosine" => "cosine",
        "vectorEuclidean" => "euclidean",
        _ => return Err(QueryError::Invalid),
    };
    Ok(VectorQuery { field, metric, values: vector })
}

/// A cursor value is either the record id string or the PHP server SDK's
/// `Document` shape `{"$id": "..."}`.
fn cursor_id(values: &[Value]) -> Option<&str> {
    match values {
        [Value::String(id)] => Some(id),
        [Value::Object(document)] => document.get("$id").and_then(Value::as_str),
        _ => None,
    }
}

fn parse_join(wire: &Wire) -> Result<Join, QueryError> {
    if !valid_id(&wire.attribute) {
        return Err(QueryError::Invalid);
    }
    let alias = if wire.alias.is_empty() { &wire.attribute } else { &wire.alias };
    if !valid_alias(alias) {
        return Err(QueryError::Invalid);
    }
    let [value] = wire.values.as_slice() else {
        return Err(QueryError::Unsupported);
    };
    let condition = match value {
        Value::String(encoded) => serde_json::from_str::<Wire>(encoded),
        value => serde_json::from_value::<Wire>(value.clone()),
    }
    .map_err(|_| QueryError::Invalid)?;
    if condition.method != "on" {
        return Err(QueryError::Unsupported);
    }
    let [Value::String(left), Value::String(operator), Value::String(right)] = condition.values.as_slice() else {
        return Err(QueryError::Invalid);
    };
    if operator != "=" {
        return Err(QueryError::Unsupported);
    }
    let (main_attribute, joined_attribute) = match (left.as_str(), right.as_str()) {
        ("$id", "$id") => ("$id".to_owned(), "$id".to_owned()),
        (left, "$id") if valid_id(left) => (left.to_owned(), "$id".to_owned()),
        ("$id", right) if valid_id(right) => ("$id".to_owned(), right.to_owned()),
        (left, right) if valid_id(left) && valid_id(right) => (left.to_owned(), right.to_owned()),
        _ => return Err(QueryError::Unsupported),
    };
    Ok(Join { collection: wire.attribute.clone(), alias: alias.clone(), main_attribute, joined_attribute })
}

fn integer(wire: &Wire, minimum: i64) -> Result<i32, QueryError> {
    let [value] = wire.values.as_slice() else {
        return Err(QueryError::Invalid);
    };
    let value = value.as_i64().filter(|value| *value >= minimum).ok_or(QueryError::Invalid)?;
    i32::try_from(value).map_err(|_| QueryError::Invalid)
}

/// The FTS5 expression the SQLite reference builds from a search term: an
/// exact phrase when the term is wrapped in a second pair of quotes, otherwise
/// the OR of its tokens with a prefix match on the last one. Tokens are split
/// on everything but letters, numbers, `_` and whitespace; FTS5 folds case.
/// Catalogs whose reference list exposes `search` through the `search`
/// attribute but has no dedicated FTS table in this runtime. The filter below
/// tokenizes the term and matches every token as a case-folded substring over
/// the id/name (or identity provider) fields. It is the documented D1
/// approximation of the reference fulltext index.
fn catalog_search_fields(catalog: Catalog<'_>) -> Option<&'static [&'static str]> {
    match catalog {
        Catalog::Databases | Catalog::Collections | Catalog::Tables | Catalog::Buckets | Catalog::Files => {
            Some(&["cursor_key", "json_extract(response, '$.name')"])
        }
        Catalog::Identities => Some(&[
            "json_extract(response, '$.provider')",
            "json_extract(response, '$.providerUid')",
            "json_extract(response, '$.providerEmail')",
        ]),
        _ => None,
    }
}

/// PostgreSQL's `english` text-search stop words (`tsearch_data/english.stop`).
const ENGLISH_STOP_WORDS: &str = "i me my myself we our ours ourselves you your yours yourself yourselves he him his himself she her \
     hers herself it its itself they them their theirs themselves what which who whom this that these \
     those am is are was were be been being have has had having do does did doing a an the and but if or \
     because as until while of at by for with about against between into through during before after \
     above below to from up down in out on off over under again further then once here there when where \
     why how all any both each few more most other some such no nor not only own same so than too very s \
     t can will just don should now";

/// The rule list's `search` as the reference PostgreSQL builder runs it:
/// `PreparesSearchTerms` turns every character other than a letter, digit,
/// underscore or space into a separator, and `Builder\PostgreSQL::
/// compileSearchExpression()` joins the words with ` or ` for
/// `websearch_to_tsquery`, which drops English stop words. A term wrapped in
/// double quotes stays one phrase. Stemming is not reproduced.
fn rule_search_expression(terms: &str) -> String {
    let exact = terms.len() >= 2 && terms.starts_with('"') && terms.ends_with('"');
    let words = terms
        .split(|character: char| !(character.is_alphanumeric() || character == '_'))
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .filter(|word| !ENGLISH_STOP_WORDS.split_whitespace().any(|stop| stop == word))
        .collect::<Vec<_>>();
    if words.is_empty() {
        return String::new();
    }
    if exact {
        return format!("\"{}\"", words.join(" "));
    }
    words.iter().map(|word| format!("\"{word}\"")).collect::<Vec<_>>().join(" OR ")
}

fn fulltext_expression(terms: &str) -> String {
    let exact = terms.len() >= 2 && terms.starts_with('"') && terms.ends_with('"') && terms.matches('"').count() == 2;
    let mut sanitized = String::with_capacity(terms.len());
    let mut separator = false;
    for character in terms.chars() {
        if character.is_alphanumeric() || character == '_' {
            sanitized.push(character);
            separator = false;
        } else if !separator && !sanitized.is_empty() {
            sanitized.push(' ');
            separator = true;
        }
    }
    let sanitized = sanitized.trim();
    if sanitized.is_empty() {
        return String::new();
    }
    if exact {
        return format!("\"{sanitized}\"");
    }
    let tokens = sanitized.split(' ').collect::<Vec<_>>();
    let mut expression = Vec::with_capacity(tokens.len());
    for (index, token) in tokens.iter().enumerate() {
        let last = index + 1 == tokens.len();
        let quoted = token.eq_ignore_ascii_case("AND")
            || token.eq_ignore_ascii_case("OR")
            || token.eq_ignore_ascii_case("NOT")
            || token.eq_ignore_ascii_case("NEAR");
        let mut rendered = if quoted { format!("\"{token}\"") } else { (*token).to_owned() };
        if last && !rendered.starts_with('"') {
            rendered.push('*');
        }
        expression.push(rendered);
    }
    expression.join(" OR ")
}

#[derive(Clone, Copy, PartialEq)]
enum GeomKind {
    Point,
    Line,
    Polygon,
}

impl GeomKind {
    fn parse(kind: &str) -> Option<Self> {
        match kind {
            "point" => Some(Self::Point),
            "linestring" => Some(Self::Line),
            "polygon" => Some(Self::Polygon),
            _ => None,
        }
    }
}

/// A query geometry, in the shape the reference infers from its coordinates:
/// `[x, y]` and `[[x, y]]` are a point, a deeper list of points a linestring,
/// a list of rings a polygon.
enum Geometry {
    Point((f64, f64)),
    Line,
    Polygon,
}

impl Geometry {
    fn kind(&self) -> GeomKind {
        match self {
            Self::Point(_) => GeomKind::Point,
            Self::Line => GeomKind::Line,
            Self::Polygon => GeomKind::Polygon,
        }
    }

    fn parse(value: &Value) -> Option<Self> {
        let items = value.as_array().filter(|items| !items.is_empty())?;
        let Some(first) = items[0].as_array() else {
            return coordinate_pair(value).map(Self::Point);
        };
        if first.first().is_some_and(Value::is_array) {
            return polygon_rings(items).map(|_| Self::Polygon);
        }
        if items.len() == 1 {
            return coordinate_pair(&items[0]).map(Self::Point);
        }
        linestring_points(items).map(|_| Self::Line)
    }
}

fn coordinate_pair(value: &Value) -> Option<(f64, f64)> {
    let pair = value.as_array().filter(|pair| pair.len() == 2)?;
    Some((longitude(&pair[0])?, latitude(&pair[1])?))
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
    .filter(|number| number.is_finite())
}

fn longitude(value: &Value) -> Option<f64> {
    number(value).filter(|number| (-180.0..=180.0).contains(number))
}

fn latitude(value: &Value) -> Option<f64> {
    number(value).filter(|number| (-90.0..=90.0).contains(number))
}

fn linestring_points(items: &[Value]) -> Option<Vec<(f64, f64)>> {
    if items.len() < 2 {
        return None;
    }
    items
        .iter()
        .map(|point| {
            let pair = point.as_array().filter(|pair| pair.len() == 2)?;
            Some((longitude(&pair[0])?, latitude(&pair[1])?))
        })
        .collect()
}

fn polygon_rings(items: &[Value]) -> Option<Vec<Vec<(f64, f64)>>> {
    items
        .iter()
        .map(|ring| {
            let points = ring.as_array().filter(|points| points.len() >= 4)?;
            let points = points
                .iter()
                .map(|point| {
                    let pair = point.as_array().filter(|pair| pair.len() == 2)?;
                    Some((longitude(&pair[0])?, latitude(&pair[1])?))
                })
                .collect::<Option<Vec<_>>>()?;
            if points.first() != points.last() {
                return None;
            }
            Some(points)
        })
        .collect()
}

fn distance_tuple(values: &[Value]) -> Result<(Geometry, f64, bool), QueryError> {
    let [tuple] = values else {
        return Err(QueryError::Invalid);
    };
    let tuple = tuple.as_array().filter(|tuple| tuple.len() == 3).ok_or(QueryError::Invalid)?;
    let geometry = match &tuple[0] {
        Value::String(text) => {
            let kind = wkt_kind(text).ok_or(QueryError::Invalid)?;
            if kind != "point" {
                return Err(QueryError::Unsupported);
            }
            Geometry::Point(wkt_point(text).ok_or(QueryError::Invalid)?)
        }
        value => Geometry::parse(value).ok_or(QueryError::Invalid)?,
    };
    let distance = match &tuple[1] {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
    .filter(|distance| distance.is_finite())
    .ok_or(QueryError::Invalid)?;
    let meters = match &tuple[2] {
        Value::Bool(meters) => *meters,
        _ => return Err(QueryError::Invalid),
    };
    Ok((geometry, distance, meters))
}

fn wkt_kind(text: &str) -> Option<&'static str> {
    let text = text.trim();
    let open = text.find('(')?;
    if !text.ends_with(')') {
        return None;
    }
    match text[..open].trim().to_ascii_uppercase().as_str() {
        "POINT" => Some("point"),
        "LINESTRING" => Some("linestring"),
        "POLYGON" => Some("polygon"),
        _ => None,
    }
}

fn wkt_point(text: &str) -> Option<(f64, f64)> {
    let text = text.trim();
    let open = text.find('(')?;
    if !text.ends_with(')') || !text[..open].trim().eq_ignore_ascii_case("POINT") {
        return None;
    }
    let body = &text[open + 1..text.len() - 1];
    let mut tokens = body.split_whitespace();
    let x = tokens.next()?.parse::<f64>().ok()?;
    let y = tokens.next()?.parse::<f64>().ok()?;
    if tokens.next().is_some() {
        return None;
    }
    if !x.is_finite() || !(-180.0..=180.0).contains(&x) || !y.is_finite() || !(-90.0..=90.0).contains(&y) {
        return None;
    }
    Some((x, y))
}

#[derive(Clone)]
struct GeomSql {
    kind: GeomKind,
    expr: String,
}

#[derive(Clone)]
struct SqlPoint {
    x: String,
    y: String,
}

fn sql_point(expr: &str) -> SqlPoint {
    SqlPoint { x: format!("json_extract({expr}, '$[0]')"), y: format!("json_extract({expr}, '$[1]')") }
}

fn node_point(alias: &str) -> SqlPoint {
    SqlPoint { x: format!("json_extract({alias}.value, '$[0]')"), y: format!("json_extract({alias}.value, '$[1]')") }
}

fn next_point(collection: &str, alias: &str) -> SqlPoint {
    SqlPoint {
        x: format!("json_extract({collection}, '$[' || ({alias}.key + 1) || '][0]')"),
        y: format!("json_extract({collection}, '$[' || ({alias}.key + 1) || '][1]')"),
    }
}

fn mid_point(collection: &str, alias: &str) -> SqlPoint {
    let first = node_point(alias);
    let second = next_point(collection, alias);
    SqlPoint {
        x: format!("(({}) + ({})) / 2.0", first.x, second.x),
        y: format!("(({}) + ({})) / 2.0", first.y, second.y),
    }
}

fn edge_where(collection: &str, alias: &str) -> String {
    format!("{alias}.key + 1 < json_array_length({collection})")
}

fn point_on_segment(point: &SqlPoint, start: &SqlPoint, end: &SqlPoint) -> String {
    format!(
        "(abs((({}) - ({})) * (({}) - ({})) - (({}) - ({})) * (({}) - ({})))
            <= 1e-9 * (1 + abs(({}) - ({})) + abs(({}) - ({})))
          AND ({}) BETWEEN min(({}), ({})) AND max(({}), ({}))
          AND ({}) BETWEEN min(({}), ({})) AND max(({}), ({})))",
        end.x,
        start.x,
        point.y,
        start.y,
        end.y,
        start.y,
        point.x,
        start.x,
        end.x,
        start.x,
        end.y,
        start.y,
        point.x,
        start.x,
        end.x,
        start.x,
        end.x,
        point.y,
        start.y,
        end.y,
        start.y,
        end.y,
    )
}

fn orient(start: &SqlPoint, end: &SqlPoint, point: &SqlPoint) -> String {
    format!(
        "((({}) - ({})) * (({}) - ({})) - (({}) - ({})) * (({}) - ({})))",
        end.x, start.x, point.y, start.y, end.y, start.y, point.x, start.x
    )
}

fn segments_intersect(a: &SqlPoint, b: &SqlPoint, c: &SqlPoint, d: &SqlPoint) -> String {
    let first = orient(a, b, c);
    let second = orient(a, b, d);
    let third = orient(c, d, a);
    let fourth = orient(c, d, b);
    format!(
        "(max(({}), ({})) >= min(({}), ({})) AND max(({}), ({})) >= min(({}), ({}))
          AND max(({}), ({})) >= min(({}), ({})) AND max(({}), ({})) >= min(({}), ({}))
          AND (((({}) > 0 AND ({}) < 0) OR (({}) < 0 AND ({}) > 0))
               AND ((({}) > 0 AND ({}) < 0) OR (({}) < 0 AND ({}) > 0))
               OR {}
               OR {}
               OR {}
               OR {}))",
        a.x,
        b.x,
        c.x,
        d.x,
        c.x,
        d.x,
        a.x,
        b.x,
        a.y,
        b.y,
        c.y,
        d.y,
        c.y,
        d.y,
        a.y,
        b.y,
        first,
        second,
        first,
        second,
        third,
        fourth,
        third,
        fourth,
        point_on_segment(c, a, b),
        point_on_segment(d, a, b),
        point_on_segment(a, c, d),
        point_on_segment(b, c, d),
    )
}

fn proper_crossing(a: &SqlPoint, b: &SqlPoint, c: &SqlPoint, d: &SqlPoint) -> String {
    let first = orient(a, b, c);
    let second = orient(a, b, d);
    let third = orient(c, d, a);
    let fourth = orient(c, d, b);
    format!(
        "(((({} > 0 AND {} < 0) OR ({} < 0 AND {} > 0))
           AND (({} > 0 AND {} < 0) OR ({} < 0 AND {} > 0))))",
        first, second, first, second, third, fourth, third, fourth
    )
}

fn collinear_overlap(a: &SqlPoint, b: &SqlPoint, c: &SqlPoint, d: &SqlPoint) -> String {
    let first = orient(a, b, c);
    let second = orient(a, b, d);
    let third = orient(c, d, a);
    let fourth = orient(c, d, b);
    format!(
        "(abs({first}) <= 1e-9 AND abs({second}) <= 1e-9
          AND abs({third}) <= 1e-9 AND abs({fourth}) <= 1e-9
          AND (CASE WHEN abs(({bx}) - ({ax})) >= abs(({by}) - ({ay}))
               THEN min(max(({ax}), ({bx})), max(({cx}), ({dx})))
                    - max(min(({ax}), ({bx})), min(({cx}), ({dx})))
               ELSE min(max(({ay}), ({by})), max(({cy}), ({dy})))
                    - max(min(({ay}), ({by})), min(({cy}), ({dy})))
               END) > 1e-12)",
        ax = a.x,
        ay = a.y,
        bx = b.x,
        by = b.y,
        cx = c.x,
        cy = c.y,
        dx = d.x,
        dy = d.y,
    )
}

fn polygon_boundary_contains(polygon: &str, point: &SqlPoint) -> String {
    format!(
        "EXISTS (SELECT 1 FROM json_each({polygon}) AS _geo_ring, json_each(_geo_ring.value) AS _geo_node
           WHERE {} AND {})",
        edge_where("_geo_ring.value", "_geo_node"),
        point_on_segment(point, &node_point("_geo_node"), &next_point("_geo_ring.value", "_geo_node"))
    )
}

fn polygon_crossings(polygon: &str, point: &SqlPoint) -> String {
    let start = node_point("_geo_node");
    let end = next_point("_geo_ring.value", "_geo_node");
    format!(
        "(SELECT count(*) FROM json_each({polygon}) AS _geo_ring, json_each(_geo_ring.value) AS _geo_node
           WHERE {}
             AND ((({}) > ({})) <> (({}) > ({})))
             AND ({}) < (({}) - ({})) * (({}) - ({})) / (({}) - ({})) + ({}))",
        edge_where("_geo_ring.value", "_geo_node"),
        end.y,
        point.y,
        start.y,
        point.y,
        point.x,
        end.x,
        start.x,
        point.y,
        start.y,
        end.y,
        start.y,
        start.x,
    )
}

fn point_in_polygon_region(polygon: &str, point: &SqlPoint) -> String {
    format!("({} OR (({}) % 2 = 1))", polygon_boundary_contains(polygon, point), polygon_crossings(polygon, point))
}

fn point_strictly_inside_polygon(polygon: &str, point: &SqlPoint) -> String {
    format!(
        "(NOT ({}) AND (({}) % 2 = 1))",
        polygon_boundary_contains(polygon, point),
        polygon_crossings(polygon, point)
    )
}

fn point_on_line(line: &str, point: &SqlPoint) -> String {
    format!(
        "EXISTS (SELECT 1 FROM json_each({line}) AS _geo_node WHERE {} AND {})",
        edge_where(line, "_geo_node"),
        point_on_segment(point, &node_point("_geo_node"), &next_point(line, "_geo_node"))
    )
}

fn point_is_line_endpoint(line: &str, point: &SqlPoint) -> String {
    let last = format!("(json_array_length({line}) - 1)");
    format!(
        "((({}) = json_extract({line}, '$[0][0]') AND ({}) = json_extract({line}, '$[0][1]'))
          OR (({}) = json_extract({line}, '$[' || {last} || '][0]')
              AND ({}) = json_extract({line}, '$[' || {last} || '][1]')))",
        point.x, point.y, point.x, point.y
    )
}

fn point_interior_to_line(line: &str, point: &SqlPoint) -> String {
    format!("({} AND NOT {})", point_on_line(line, point), point_is_line_endpoint(line, point))
}

fn lines_intersect(a: &str, b: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM json_each({a}) AS _geo_a, json_each({b}) AS _geo_b
           WHERE {} AND {} AND {})",
        edge_where(a, "_geo_a"),
        edge_where(b, "_geo_b"),
        segments_intersect(
            &node_point("_geo_a"),
            &next_point(a, "_geo_a"),
            &node_point("_geo_b"),
            &next_point(b, "_geo_b")
        )
    )
}

fn proper_crossings_between_lines(a: &str, b: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM json_each({a}) AS _geo_a, json_each({b}) AS _geo_b
           WHERE {} AND {} AND {})",
        edge_where(a, "_geo_a"),
        edge_where(b, "_geo_b"),
        proper_crossing(
            &node_point("_geo_a"),
            &next_point(a, "_geo_a"),
            &node_point("_geo_b"),
            &next_point(b, "_geo_b")
        )
    )
}

fn collinear_overlaps_between_lines(a: &str, b: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM json_each({a}) AS _geo_a, json_each({b}) AS _geo_b
           WHERE {} AND {} AND {})",
        edge_where(a, "_geo_a"),
        edge_where(b, "_geo_b"),
        collinear_overlap(
            &node_point("_geo_a"),
            &next_point(a, "_geo_a"),
            &node_point("_geo_b"),
            &next_point(b, "_geo_b")
        )
    )
}

fn line_intersects_polygon_boundary(line: &str, polygon: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM json_each({line}) AS _geo_line, json_each({polygon}) AS _geo_ring,
             json_each(_geo_ring.value) AS _geo_edge
           WHERE {} AND {} AND {})",
        edge_where(line, "_geo_line"),
        edge_where("_geo_ring.value", "_geo_edge"),
        segments_intersect(
            &node_point("_geo_line"),
            &next_point(line, "_geo_line"),
            &node_point("_geo_edge"),
            &next_point("_geo_ring.value", "_geo_edge")
        )
    )
}

fn proper_crossings_line_polygon(line: &str, polygon: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM json_each({line}) AS _geo_line, json_each({polygon}) AS _geo_ring,
             json_each(_geo_ring.value) AS _geo_edge
           WHERE {} AND {} AND {})",
        edge_where(line, "_geo_line"),
        edge_where("_geo_ring.value", "_geo_edge"),
        proper_crossing(
            &node_point("_geo_line"),
            &next_point(line, "_geo_line"),
            &node_point("_geo_edge"),
            &next_point("_geo_ring.value", "_geo_edge")
        )
    )
}

fn polygons_intersect_boundary(a: &str, b: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM json_each({a}) AS _geo_ra, json_each(_geo_ra.value) AS _geo_a,
             json_each({b}) AS _geo_rb, json_each(_geo_rb.value) AS _geo_b
           WHERE {} AND {} AND {})",
        edge_where("_geo_ra.value", "_geo_a"),
        edge_where("_geo_rb.value", "_geo_b"),
        segments_intersect(
            &node_point("_geo_a"),
            &next_point("_geo_ra.value", "_geo_a"),
            &node_point("_geo_b"),
            &next_point("_geo_rb.value", "_geo_b")
        )
    )
}

fn proper_crossings_polygons(a: &str, b: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM json_each({a}) AS _geo_ra, json_each(_geo_ra.value) AS _geo_a,
             json_each({b}) AS _geo_rb, json_each(_geo_rb.value) AS _geo_b
           WHERE {} AND {} AND {})",
        edge_where("_geo_ra.value", "_geo_a"),
        edge_where("_geo_rb.value", "_geo_b"),
        proper_crossing(
            &node_point("_geo_a"),
            &next_point("_geo_ra.value", "_geo_a"),
            &node_point("_geo_b"),
            &next_point("_geo_rb.value", "_geo_b")
        )
    )
}

fn polygon_vertex_in_region(vertices: &str, region: &str, strict: bool) -> String {
    let point_in_region = if strict {
        point_strictly_inside_polygon(region, &node_point("node"))
    } else {
        point_in_polygon_region(region, &node_point("node"))
    };
    format!(
        "EXISTS (SELECT 1 FROM json_each({vertices}) AS ring, json_each(ring.value) AS node
           WHERE {point_in_region})"
    )
}

fn line_vertex_in_region(line: &str, region: &str, strict: bool) -> String {
    let point_in_region = if strict {
        point_strictly_inside_polygon(region, &node_point("node"))
    } else {
        point_in_polygon_region(region, &node_point("node"))
    };
    format!("EXISTS (SELECT 1 FROM json_each({line}) AS node WHERE {point_in_region})")
}

fn line_sample_strictly_inside(line: &str, polygon: &str) -> String {
    format!(
        "({} OR {})",
        format!(
            "EXISTS (SELECT 1 FROM json_each({line}) AS node WHERE {})",
            point_strictly_inside_polygon(polygon, &node_point("node"))
        ),
        format!(
            "EXISTS (SELECT 1 FROM json_each({line}) AS node WHERE {} AND {})",
            edge_where(line, "node"),
            point_strictly_inside_polygon(polygon, &mid_point(line, "node"))
        )
    )
}

fn line_sample_outside(line: &str, polygon: &str) -> String {
    format!(
        "({} OR {})",
        format!(
            "EXISTS (SELECT 1 FROM json_each({line}) AS node WHERE NOT {})",
            point_in_polygon_region(polygon, &node_point("node"))
        ),
        format!(
            "EXISTS (SELECT 1 FROM json_each({line}) AS node WHERE {} AND NOT {})",
            edge_where(line, "node"),
            point_in_polygon_region(polygon, &mid_point(line, "node"))
        )
    )
}

fn polygon_probe(polygon: &str) -> String {
    format!(
        "(SELECT json_array(avg(json_extract(node.value, '$[0]')), avg(json_extract(node.value, '$[1]')))
           FROM json_each({polygon}) AS ring, json_each(ring.value) AS node
          WHERE ring.key = 0)"
    )
}

fn point_covers_point(a: &GeomSql, b: &GeomSql) -> String {
    let first = sql_point(&a.expr);
    let second = sql_point(&b.expr);
    format!("(({}) = ({}) AND ({}) = ({}))", first.x, second.x, first.y, second.y)
}

fn line_covers_point(line: &GeomSql, point: &GeomSql) -> String {
    point_on_line(&line.expr, &sql_point(&point.expr))
}

fn line_covers_line(line: &GeomSql, query: &GeomSql) -> String {
    let on_vertex = point_on_line(&line.expr, &node_point("node"));
    let on_midpoint = point_on_line(&line.expr, &mid_point(&query.expr, "node"));
    format!(
        "(NOT EXISTS (SELECT 1 FROM json_each({q}) AS node WHERE NOT {on_vertex})
          AND NOT EXISTS (SELECT 1 FROM json_each({q}) AS node WHERE {edge} AND NOT {on_midpoint}))",
        q = query.expr,
        edge = edge_where(&query.expr, "node")
    )
}

fn polygon_covers_point(polygon: &GeomSql, point: &GeomSql) -> String {
    point_in_polygon_region(&polygon.expr, &sql_point(&point.expr))
}

fn polygon_covers_line(polygon: &GeomSql, line: &GeomSql) -> String {
    let inside = point_in_polygon_region(&polygon.expr, &node_point("node"));
    let crossing = proper_crossings_line_polygon(&line.expr, &polygon.expr);
    format!(
        "(NOT EXISTS (SELECT 1 FROM json_each({line}) AS node WHERE NOT {inside}) AND NOT {crossing})",
        line = line.expr
    )
}

fn polygon_covers_polygon(polygon: &GeomSql, query: &GeomSql) -> String {
    let inside = point_in_polygon_region(&polygon.expr, &node_point("node"));
    let crossing = proper_crossings_polygons(&polygon.expr, &query.expr);
    let hole = point_strictly_inside_polygon(&query.expr, &node_point("node"));
    format!(
        "(NOT EXISTS (SELECT 1 FROM json_each({query}) AS ring, json_each(ring.value) AS node
            WHERE NOT {inside})
          AND NOT {crossing}
          AND NOT EXISTS (SELECT 1 FROM json_each({polygon}) AS hole
            WHERE hole.key > 0
              AND EXISTS (SELECT 1 FROM json_each(hole.value) AS node WHERE {hole})))",
        query = query.expr,
        polygon = polygon.expr
    )
}

fn covers(container: &GeomSql, contained: &GeomSql) -> String {
    match (container.kind, contained.kind) {
        (GeomKind::Point, GeomKind::Point) => point_covers_point(container, contained),
        (GeomKind::Point, _) => "0".to_owned(),
        (GeomKind::Line, GeomKind::Point) => line_covers_point(container, contained),
        (GeomKind::Line, GeomKind::Line) => line_covers_line(container, contained),
        (GeomKind::Line, GeomKind::Polygon) => "0".to_owned(),
        (GeomKind::Polygon, GeomKind::Point) => polygon_covers_point(container, contained),
        (GeomKind::Polygon, GeomKind::Line) => polygon_covers_line(container, contained),
        (GeomKind::Polygon, GeomKind::Polygon) => polygon_covers_polygon(container, contained),
    }
}

fn intersects(a: &GeomSql, b: &GeomSql) -> String {
    match (a.kind, b.kind) {
        (GeomKind::Point, GeomKind::Point) => point_covers_point(a, b),
        (GeomKind::Point, GeomKind::Line) => point_on_line(&b.expr, &sql_point(&a.expr)),
        (GeomKind::Point, GeomKind::Polygon) => point_in_polygon_region(&b.expr, &sql_point(&a.expr)),
        (GeomKind::Line, GeomKind::Point) => point_on_line(&a.expr, &sql_point(&b.expr)),
        (GeomKind::Line, GeomKind::Line) => lines_intersect(&a.expr, &b.expr),
        (GeomKind::Line, GeomKind::Polygon) => format!(
            "({} OR {})",
            line_intersects_polygon_boundary(&a.expr, &b.expr),
            line_vertex_in_region(&a.expr, &b.expr, false)
        ),
        (GeomKind::Polygon, GeomKind::Point) => point_in_polygon_region(&a.expr, &sql_point(&b.expr)),
        (GeomKind::Polygon, GeomKind::Line) => format!(
            "({} OR {})",
            line_intersects_polygon_boundary(&b.expr, &a.expr),
            line_vertex_in_region(&b.expr, &a.expr, false)
        ),
        (GeomKind::Polygon, GeomKind::Polygon) => format!(
            "({} OR {} OR {})",
            polygons_intersect_boundary(&a.expr, &b.expr),
            polygon_vertex_in_region(&a.expr, &b.expr, false),
            polygon_vertex_in_region(&b.expr, &a.expr, false)
        ),
    }
}

fn touches(a: &GeomSql, b: &GeomSql) -> String {
    match (a.kind, b.kind) {
        (GeomKind::Point, GeomKind::Point) => "0".to_owned(),
        (GeomKind::Point, GeomKind::Line) => point_is_line_endpoint(&b.expr, &sql_point(&a.expr)),
        (GeomKind::Line, GeomKind::Point) => point_is_line_endpoint(&a.expr, &sql_point(&b.expr)),
        (GeomKind::Point, GeomKind::Polygon) => polygon_boundary_contains(&b.expr, &sql_point(&a.expr)),
        (GeomKind::Polygon, GeomKind::Point) => polygon_boundary_contains(&a.expr, &sql_point(&b.expr)),
        (GeomKind::Line, GeomKind::Line) => format!(
            "({} AND NOT {} AND NOT {}
              AND NOT EXISTS (SELECT 1 FROM json_each({}) AS node WHERE {})
              AND NOT EXISTS (SELECT 1 FROM json_each({}) AS node WHERE {}))",
            lines_intersect(&a.expr, &b.expr),
            proper_crossings_between_lines(&a.expr, &b.expr),
            collinear_overlaps_between_lines(&a.expr, &b.expr),
            a.expr,
            point_interior_to_line(&b.expr, &node_point("node")),
            b.expr,
            point_interior_to_line(&a.expr, &node_point("node")),
        ),
        (GeomKind::Line, GeomKind::Polygon) => format!(
            "({} AND NOT {}
              AND NOT EXISTS (SELECT 1 FROM json_each({}) AS node WHERE {})
              AND NOT EXISTS (SELECT 1 FROM json_each({}) AS node WHERE {} AND {}))",
            line_intersects_polygon_boundary(&a.expr, &b.expr),
            proper_crossings_line_polygon(&a.expr, &b.expr),
            a.expr,
            point_strictly_inside_polygon(&b.expr, &node_point("node")),
            a.expr,
            edge_where(&a.expr, "node"),
            point_strictly_inside_polygon(&b.expr, &mid_point(&a.expr, "node")),
        ),
        (GeomKind::Polygon, GeomKind::Line) => format!(
            "({} AND NOT {}
              AND NOT EXISTS (SELECT 1 FROM json_each({}) AS node WHERE {})
              AND NOT EXISTS (SELECT 1 FROM json_each({}) AS node WHERE {} AND {}))",
            line_intersects_polygon_boundary(&b.expr, &a.expr),
            proper_crossings_line_polygon(&b.expr, &a.expr),
            b.expr,
            point_strictly_inside_polygon(&a.expr, &node_point("node")),
            b.expr,
            edge_where(&b.expr, "node"),
            point_strictly_inside_polygon(&a.expr, &mid_point(&b.expr, "node")),
        ),
        (GeomKind::Polygon, GeomKind::Polygon) => format!(
            "({} AND NOT {}
              AND NOT {}
              AND NOT {}
              AND NOT {}
              AND NOT {})",
            intersects(a, b),
            proper_crossings_polygons(&a.expr, &b.expr),
            polygon_vertex_in_region(&a.expr, &b.expr, true),
            polygon_vertex_in_region(&b.expr, &a.expr, true),
            point_strictly_inside_polygon(&b.expr, &sql_point(&polygon_probe(&a.expr))),
            point_strictly_inside_polygon(&a.expr, &sql_point(&polygon_probe(&b.expr))),
        ),
    }
}

fn crosses(a: &GeomSql, b: &GeomSql) -> String {
    match (a.kind, b.kind) {
        (GeomKind::Point, GeomKind::Line) => {
            let point = sql_point(&a.expr);
            format!("({} AND NOT {})", point_on_line(&b.expr, &point), point_is_line_endpoint(&b.expr, &point))
        }
        (GeomKind::Line, GeomKind::Point) => {
            let point = sql_point(&b.expr);
            format!("({} AND NOT {})", point_on_line(&a.expr, &point), point_is_line_endpoint(&a.expr, &point))
        }
        (GeomKind::Point, GeomKind::Polygon) => point_strictly_inside_polygon(&b.expr, &sql_point(&a.expr)),
        (GeomKind::Polygon, GeomKind::Point) => point_strictly_inside_polygon(&a.expr, &sql_point(&b.expr)),
        (GeomKind::Line, GeomKind::Line) => proper_crossings_between_lines(&a.expr, &b.expr),
        (GeomKind::Line, GeomKind::Polygon) => {
            format!("({} AND {})", line_sample_strictly_inside(&a.expr, &b.expr), line_sample_outside(&a.expr, &b.expr))
        }
        (GeomKind::Polygon, GeomKind::Line) => {
            format!("({} AND {})", line_sample_strictly_inside(&b.expr, &a.expr), line_sample_outside(&b.expr, &a.expr))
        }
        (GeomKind::Polygon, GeomKind::Polygon) | (GeomKind::Point, GeomKind::Point) => "0".to_owned(),
    }
}

fn overlaps(a: &GeomSql, b: &GeomSql) -> String {
    match (a.kind, b.kind) {
        (GeomKind::Line, GeomKind::Line) => format!(
            "({} AND NOT {} AND NOT {})",
            collinear_overlaps_between_lines(&a.expr, &b.expr),
            covers(a, b),
            covers(b, a)
        ),
        (GeomKind::Polygon, GeomKind::Polygon) => format!(
            "(({} OR {} OR {}) AND NOT {} AND NOT {})",
            proper_crossings_polygons(&a.expr, &b.expr),
            polygon_vertex_in_region(&a.expr, &b.expr, true),
            polygon_vertex_in_region(&b.expr, &a.expr, true),
            covers(a, b),
            covers(b, a)
        ),
        _ => "0".to_owned(),
    }
}

fn equals(a: &GeomSql, b: &GeomSql) -> String {
    format!("({} AND {})", covers(a, b), covers(b, a))
}

fn geometry_predicate(stored_kind: &str, stored: &str, query: &Geometry, query_expr: &str, predicate: &str) -> String {
    let a = GeomSql { kind: GeomKind::parse(stored_kind).unwrap_or(GeomKind::Point), expr: stored.to_owned() };
    let b = GeomSql { kind: query.kind(), expr: query_expr.to_owned() };
    match predicate {
        "intersects" => intersects(&a, &b),
        "touches" => touches(&a, &b),
        "crosses" => crosses(&a, &b),
        "overlaps" => overlaps(&a, &b),
        "covers" => covers(&a, &b),
        "equals" => equals(&a, &b),
        _ => "0".to_owned(),
    }
}

/// A record read is refused with the reference error when its `search` filter
/// names an attribute no declared fulltext index covers.
fn missing_fulltext(request: &Request, catalog: Catalog<'_>) -> Option<String> {
    let indexes = catalog.record_indexes();
    for (_, value) in request.url().ok()?.query_pairs() {
        let Ok(wire) = serde_json::from_str::<Wire>(&value) else { continue };
        if !matches!(wire.method.as_str(), "search" | "notSearch") {
            continue;
        }
        if !indexes.iter().any(|index| index.covers(&wire.attribute)) {
            return Some("Searching requires a fulltext index on the searched attributes".to_owned());
        }
    }
    None
}

/// Maps a record query failure the way the reference read path does, keeping
/// the fulltext index error a 400 instead of the generic 501.
pub fn reject(error: QueryError, request: &Request, catalog: Catalog<'_>) -> worker::Result<Response> {
    match error {
        QueryError::Invalid => {
            let message = missing_fulltext(request, catalog).unwrap_or_else(|| invalid_message(request, catalog));
            http::error(400, "general_query_invalid", &message)
        }
        QueryError::Reason(reason) => http::error(400, "general_query_invalid", &format!("Invalid query: {reason}")),
        QueryError::Unsupported => http::error(
            501,
            "general_query_unsupported",
            &unsupported_reason(request)
                .unwrap_or_else(|| "This catalog query method has not been ported to D1.".to_owned()),
        ),
    }
}

/// The reason a record query method has no D1 implementation, when the request
/// names one. Every method the reference accepts is evaluated somewhere; these
/// are the shapes the single-table read plan cannot express.
fn unsupported_reason(request: &Request) -> Option<String> {
    for (_, value) in request.url().ok()?.query_pairs() {
        let Ok(wire) = serde_json::from_str::<Wire>(&value) else { continue };
        match wire.method.as_str() {
            "regex" => {
                return Some(
                    "REGEXP filters are evaluated in the Worker for list and single-record reads; a pattern nested in and/or, or used as a bulk-mutation filter, has no D1 form."
                        .to_owned(),
                );
            }
            "leftJoin" | "rightJoin" | "fullOuterJoin" | "crossJoin" | "naturalJoin" => {
                return Some(
                    "Only inner equality joins (join, innerJoin) are evaluated by the D1 record read plan. Every other join type keeps or duplicates main rows and needs joined-row projection, which this runtime does not implement."
                        .to_owned(),
                );
            }
            "orderRandom" => {
                return Some("orderRandom cannot be combined with this query shape.".to_owned());
            }
            "select" if wire.values.iter().any(|value| value.as_str().is_some_and(|name| name.contains('.'))) => {
                return Some(
                    "Selecting a joined column (`alias.attribute`) needs joined-row projection, which the D1 record read plan does not implement."
                        .to_owned(),
                );
            }
            _ => {}
        }
    }
    None
}
