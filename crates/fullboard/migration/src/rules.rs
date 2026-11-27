use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    io::{BufRead, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{
    Result,
    databases::{Sequence, parse_sequence},
    projects::{literal, timestamp},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Export {
    project_id: String,
    rule: Rule,
    certificate: Option<Certificate>,
    cloudflare_hostname_id: Option<String>,
    #[serde(default)]
    edge_routing_enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rule {
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "$sequence")]
    sequence: Option<Sequence>,
    #[serde(rename = "$createdAt")]
    created_at: String,
    #[serde(rename = "$updatedAt")]
    updated_at: String,
    project_id: Option<String>,
    project_internal_id: Option<Sequence>,
    domain: String,
    #[serde(rename = "type")]
    kind: String,
    trigger: Option<String>,
    redirect_url: Option<String>,
    redirect_status_code: Option<u16>,
    deployment_id: Option<String>,
    deployment_resource_type: Option<String>,
    deployment_resource_id: Option<String>,
    deployment_vcs_provider_branch: Option<String>,
    status: String,
    logs: Option<String>,
    #[serde(default)]
    records: Vec<Map<String, Value>>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Certificate {
    logs: Option<String>,
    renew_date: Option<String>,
    expire_date: Option<String>,
    status: Option<String>,
}

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut statements = Vec::new();
    let mut domains = HashSet::new();
    let mut ids = HashSet::new();
    let mut cloudflare_ids = HashSet::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let invalid = |reason| format!("proxy rule record {}: {reason}", index + 1);
        let Export { project_id, rule, certificate, cloudflare_hostname_id, edge_routing_enabled } =
            serde_json::from_str(&line).map_err(|_| invalid("invalid export JSON"))?;
        let cloudflare_id = cloudflare_hostname_id.map(|id| id.to_ascii_lowercase());
        if cloudflare_id.as_deref().is_some_and(|id| {
            !cloudflare_uuid(id)
                || rule.extra.get("owner").and_then(Value::as_str) == Some("Appwrite")
                || !cloudflare_ids.insert(id.to_owned())
        }) {
            return Err(invalid("invalid, duplicate or inapplicable Cloudflare hostname ID").into());
        }
        let domain = rule.domain.to_ascii_lowercase();
        if !identifier(&project_id) || rule.project_id.as_ref().is_some_and(|owner| owner != &project_id) {
            return Err(invalid("invalid project or inconsistent project ownership").into());
        }
        if !identifier(&rule.id)
            || !ids.insert(rule.id.clone())
            || !valid_domain(&domain)
            || !domains.insert(domain.clone())
        {
            return Err(invalid("invalid or duplicate rule ID or domain").into());
        }
        if !matches!(rule.kind.as_str(), "api" | "redirect" | "deployment")
            || !matches!(rule.status.as_str(), "created" | "unverified" | "verifying" | "verified")
            || (edge_routing_enabled && rule.status != "verified")
        {
            return Err(invalid("invalid rule type, verification state or routing activation").into());
        }
        let resource_type = rule.deployment_resource_type.as_deref().filter(|kind| !kind.is_empty());
        if resource_type.is_some_and(|kind| !matches!(kind, "function" | "site")) {
            return Err(invalid("invalid deployment resource type").into());
        }
        let redirect = rule.redirect_url.as_deref().unwrap_or_default();
        let redirect_code = rule.redirect_status_code.unwrap_or(301);
        if rule.kind == "redirect"
            && (!matches!(redirect_code, 301 | 302 | 307 | 308)
                || redirect.bytes().any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
                || !redirect.split_once("://").is_some_and(|(protocol, target)| {
                    matches!(protocol.to_ascii_lowercase().as_str(), "http" | "https") && !target.is_empty()
                }))
        {
            return Err(invalid("invalid redirect URL or status code").into());
        }
        let sequence = parse_sequence(&rule.sequence).map_err(|_| invalid("invalid historical order"))?;
        if sequence.is_some_and(|sequence| sequence <= 0) {
            return Err(invalid("historical order must be positive").into());
        }
        let project_sequence =
            parse_sequence(&rule.project_internal_id).map_err(|_| invalid("invalid project sequence"))?;
        if project_sequence.is_some_and(|sequence| sequence <= 0) {
            return Err(invalid("project sequence must be positive").into());
        }
        let created = timestamp(&rule.created_at).map_err(|_| invalid("invalid creation date"))?;
        timestamp(&rule.updated_at).map_err(|_| invalid("invalid update date"))?;

        let certificate =
            certificate.unwrap_or(Certificate { logs: None, renew_date: None, expire_date: None, status: None });
        let logs = certificate.logs.filter(|logs| !logs.is_empty() && logs != "0").or(rule.logs).unwrap_or_default();
        let records: Vec<_> = rule.records.into_iter().map(public_dns_record).collect();
        let document = json!({
            "$id": rule.id, "$createdAt": rule.created_at, "$updatedAt": rule.updated_at,
            "domain": domain, "type": rule.kind, "trigger": rule.trigger.unwrap_or_default(),
            "redirectUrl": redirect, "redirectStatusCode": redirect_code,
            "deploymentId": rule.deployment_id.unwrap_or_default(),
            "deploymentResourceType": resource_type,
            "deploymentResourceId": rule.deployment_resource_id.unwrap_or_default(),
            "deploymentVcsProviderBranch": rule.deployment_vcs_provider_branch.unwrap_or_default(),
            "status": rule.status, "logs": logs,
            "renewAt": certificate.renew_date.unwrap_or_default(),
            "expireAt": certificate.expire_date.unwrap_or_default(),
            "certificateStatus": certificate.status.unwrap_or_default(), "records": records,
        });
        let mut metadata = Map::new();
        for key in ["deploymentResourceInternalId", "deploymentInternalId", "certificateId", "owner", "region"] {
            if let Some(value @ Value::String(_)) = rule.extra.get(key) {
                metadata.insert(key.to_owned(), value.clone());
            }
        }
        if let Some(sequence) = sequence {
            metadata.insert("$sequence".to_owned(), json!(sequence));
        }
        if let Some(id) = &cloudflare_id {
            metadata.insert("nativeHostname".to_owned(), json!(1));
            metadata.insert("cloudflareHostnameId".to_owned(), json!(id));
        }
        let project = literal(&project_id);
        let owner = if let Some(sequence) = project_sequence {
            let sequence = literal(&sequence.to_string());
            metadata.insert("projectInternalId".to_owned(), json!(project_sequence));
            format!(
                "(SELECT id FROM platform_projects WHERE id={project} AND json_extract(project_metadata,'$.sourceSequence')={sequence})"
            )
        } else {
            project
        };
        let sql = format!(
            "INSERT INTO platform_proxy_rules(project_id,id,domain,route_enabled,metadata,document)
             VALUES ({owner},{},{},{},{},{})
             ON CONFLICT(id) DO UPDATE SET
               project_id=CASE WHEN project_id=excluded.project_id THEN project_id ELSE NULL END,
               domain=CASE WHEN domain=excluded.domain THEN domain ELSE NULL END,
               route_enabled=CASE WHEN EXISTS (
                 SELECT 1 FROM platform_proxy_hostnames h WHERE h.domain=excluded.domain
               ) THEN 0 ELSE excluded.route_enabled END,
               metadata=excluded.metadata,document=excluded.document;",
            literal(&rule.id),
            literal(&domain),
            u8::from(edge_routing_enabled && cloudflare_id.is_none()),
            literal(&serde_json::to_string(&metadata)?),
            literal(&document.to_string()),
        );
        if sql.len() > 100_000 {
            return Err(invalid("SQL statement exceeds 100000 bytes after escaping").into());
        }
        statements.push(((sequence.is_none(), sequence, created, rule.id), sql));
    }
    statements.sort_by(|a, b| a.0.cmp(&b.0));
    for (_, statement) in statements {
        writeln!(output, "{statement}")?;
    }
    output.flush()?;
    Ok(())
}

fn cloudflare_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

fn public_dns_record(mut raw: Map<String, Value>) -> Value {
    let mut record = Map::new();
    for key in ["$id", "$createdAt", "$updatedAt", "type", "name", "expected", "status", "message"] {
        let value = raw.remove(key).filter(Value::is_string).unwrap_or_else(|| json!(""));
        record.insert(key.to_owned(), value);
    }
    let current =
        raw.remove("current").filter(|value| value.as_array().is_some_and(|items| items.iter().all(Value::is_string)));
    record.insert("current".to_owned(), current.unwrap_or_else(|| json!([])));
    record.insert(
        "required".to_owned(),
        raw.remove("required").filter(Value::is_boolean).unwrap_or_else(|| json!(false)),
    );
    Value::Object(record)
}

fn identifier(value: &str) -> bool {
    (1..=36).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn valid_domain(value: &str) -> bool {
    value.len() <= 253
        && value.split_once('.').is_some()
        && value.parse::<std::net::IpAddr>().is_err()
        && value.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

// ---------------------------------------------------------------------------
// Migration lint
//
// Replays the DDL of `crates/fullboard/worker/migrations` in filename order
// into a small schema model, then checks the final shape and the statements
// that produced it. The lint never executes SQL: it is the static gate that
// runs on every change, while `fixtures/migrations-replay-proof.mjs` proves the
// same files apply to a real `node:sqlite` database.
//
// Rules, by identifier (`fullboard-migration lint --json` reports the same
// identifiers in `findings[].rule`):
//
//   numbering     `NNNN_lower_snake_case.sql`, four-digit number, unique
//   strict        every application table is `STRICT`
//   project-scope every tenant table has `project_id`, leads an index with it
//                 and carries it through a foreign key to `platform_projects`
//                 or to another project-scoped table
//   foreign-key   every target exists and is a key; a single-column reference
//                 into a project-scoped table is reported; `ON DELETE` must be
//                 explicit; the child columns need a leading index
//   index         indexes name existing columns; sweep columns (`expires_at_ms`,
//                 `lease_until_ms`, …) lead an index so retention never scans
//   unique        an explicit unique index on a project-scoped table leads with
//                 `project_id` when it covers a user-supplied identifier
//   secret        no credential literal in the migration text, no unsealed
//                 credential column, no non-empty credential default
//   replay        an object is created once (a replacement drops it first); a
//                 drop-and-rebuild does not lose an object created earlier and
//                 is flagged when a later migration adds objects it cannot
//                 restore
//   destructive   `DROP TABLE` without a rebuild, `DROP COLUMN`, `DELETE` or
//                 `UPDATE` without `WHERE`, `INSERT OR REPLACE`
//   limits        D1's 100 KB statement and 100 column limits
//   d1            `PRAGMA`, `VACUUM`, `ATTACH`, `DETACH` (unsupported on D1)
//   syntax        DDL the lint cannot parse, or a duplicate column
//   schema        a reference to an object no earlier migration creates
//
// A statement can opt out with a comment directive before it:
//
//   -- fullboard-lint: allow index
//
// The directive is deliberately narrow (one rule name, or `all`) and stays in
// the migration under review, so an exception is visible where it applies.

/// Default migration directory, relative to the repository root. Tests and the
/// crate directory use `../worker/migrations` instead; see [`default_directory`].
const MIGRATIONS: &str = "crates/fullboard/worker/migrations";

/// Tables that deliberately carry no `project_id`. A new global table must be
/// added here with a reason, which is what keeps tenant scoping from eroding.
const GLOBAL_TABLES: &[(&str, &str)] = &[
    ("platform_projects", "the tenant root itself"),
    ("platform_project_sequence", "global sequence allocator, keyed by project"),
    ("platform_outbox", "global event ledger; rows blank their project on delete"),
    ("platform_event_log", "outbox child keyed by the outbox id"),
    ("platform_realtime_acl", "outbox child keyed by the outbox id"),
    ("platform_jwt_session_owners", "security ledger for cross-project token reuse"),
    ("platform_proxy_hostnames", "domain ownership that must survive project deletion"),
    ("platform_storage_gc", "storage cleanup queue drained by the GC task"),
    ("platform_storage_parts", "multipart scratch keyed by the global object key"),
    ("platform_storage_upload_gc", "upload cleanup queue drained by the GC task"),
    ("platform_record_batch", "record batch scratch staged before the tenant is known"),
    ("platform_record_operator_rows", "operator scratch keyed by an opaque token"),
    ("platform_schedule_claims", "schedule claim cursor keyed by the global schedule id"),
    ("platform_worker_jobs", "scheduler ledger keyed by the job name"),
    ("platform_oidc_jwks", "provider URL cache shared by every project"),
];

/// Project-scoped tables whose rows are deliberately not cascaded. Each one is
/// documented in `docs/migration-lint.md` §6; the project deletion job or a GC
/// sweep owns them instead of the `platform_projects` foreign key.
const UNCASCADED_TABLES: &[(&str, &str)] = &[
    ("platform_outbox", "rows are blanked by the project deletion worker, not cascaded"),
    ("platform_proxy_hostnames", "must survive for the remote deletion path"),
    ("platform_jwt_session_owners", "security ledger that records cross-project reuse"),
    ("platform_function_input_gc", "GC queue deleted by the function GC task"),
    ("platform_compute_build_objects", "build object GC queue deleted by its sweep"),
    ("platform_project_deletions", "the deletion job must survive the project row"),
    ("platform_record_delete_plan", "scratch plan deleted inline by the delete path"),
    ("platform_identity_email_conflicts", "operator work list with no key by design (M-32)"),
    ("platform_record_search_index", "FTS mapping purged by the record-search triggers"),
    (
        "platform_s3_uploads",
        "cascades through platform_storage_files(object_key); the project deletion also removes its rows by project_id",
    ),
];

/// Foreign keys whose `NO ACTION` default is intentional.
const CASCADE_EXCEPTIONS: &[(&str, &str, &str)] =
    &[("platform_event_log", "outbox_id", "maintenance deletes the event log before the outbox (L-05)")];

/// Columns whose value is sealed by the Worker before it reaches the row. The
/// name does not say so (`secret`, not `sealed_secret`), so the lint records
/// the evidence here instead of reporting the column again.
const SEALED_COLUMNS: &[(&str, &str, &str)] = &[
    ("platform_webhooks", "secret", "the Worker seals the signing secret with auth_secrets"),
    ("platform_webhooks", "http_pass", "the Worker seals the basic-auth password"),
    ("platform_vcs_installations", "access_token", "the Worker stores the opened token sealed"),
    ("platform_vcs_installations", "refresh_token", "the Worker stores the refresh token sealed"),
];

/// Explicit unique indexes on a project-scoped table that do not lead with
/// `project_id` and are still safe, because the key is a random identifier the
/// API never lets a caller choose.
const GLOBAL_UNIQUE_EXCEPTIONS: &[(&str, &str)] = &[(
    "platform_file_tokens_legacy_ids",
    "legacy upload-token ids are random 128-bit values, never supplied by a client",
)];

/// Columns every retention or claim sweep filters on. A table that stores one
/// without a leading index makes the sweep scan the whole table.
const SWEEP_COLUMNS: &[&str] = &[
    "expires_at_ms",
    "lease_until_ms",
    "dispatch_after_ms",
    "next_due_ms",
    "touched_at_ms",
    "claim_until_ms",
    "retry_at_ms",
    "time_ms",
];

/// Column names that hold a bearer credential when they are not sealed.
const CREDENTIAL_COLUMNS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "api_key",
    "private_key",
    "access_token",
    "refresh_token",
    "client_secret",
    "http_pass",
];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
enum Severity {
    Error,
    Warning,
}

impl Severity {
    fn label(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

#[derive(Serialize)]
struct Finding {
    file: String,
    line: usize,
    rule: &'static str,
    severity: Severity,
    message: String,
}

#[derive(Serialize)]
struct Report {
    migrations: usize,
    errors: usize,
    warnings: usize,
    findings: Vec<Finding>,
}

pub fn lint(args: &[String], mut output: impl Write) -> Result<()> {
    let mut json = false;
    let mut directory: Option<PathBuf> = None;
    for argument in args {
        match argument.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err("usage: fullboard-migration lint [--json] [<migration-directory>]".into());
            }
            value => {
                if directory.is_some() {
                    return Err("usage: fullboard-migration lint [--json] [<migration-directory>]".into());
                }
                directory = Some(PathBuf::from(value));
            }
        }
    }
    let directory = directory.unwrap_or_else(default_directory);
    let report = lint_directory(&directory)?;
    if json {
        crate::write_record(&mut output, &report)?;
    } else {
        for finding in &report.findings {
            writeln!(
                output,
                "{:<7} {}:{} {} {}",
                finding.severity.label(),
                finding.file,
                finding.line,
                finding.rule,
                finding.message
            )?;
        }
        writeln!(output, "{} migrations: {} errors, {} warnings", report.migrations, report.errors, report.warnings)?;
    }
    output.flush()?;
    if report.errors > 0 {
        return Err(format!("lint failed: {} errors, {} warnings", report.errors, report.warnings).into());
    }
    Ok(())
}

fn default_directory() -> PathBuf {
    if Path::new(MIGRATIONS).is_dir() { PathBuf::from(MIGRATIONS) } else { PathBuf::from("../worker/migrations") }
}

fn lint_directory(directory: &Path) -> Result<Report> {
    let mut files: Vec<PathBuf> =
        fs::read_dir(directory)?.map(|entry| entry.map(|entry| entry.path())).collect::<std::io::Result<Vec<_>>>()?;
    files.retain(|path| path.extension().is_some_and(|extension| extension == "sql"));
    files.sort();
    if files.is_empty() {
        return Err(format!("no .sql migrations in {}", directory.display()).into());
    }
    let mut lint = Lint::default();
    let mut numbers: BTreeMap<u32, String> = BTreeMap::new();
    for path in &files {
        let name =
            path.file_name().and_then(|name| name.to_str()).ok_or("migration file names must be UTF-8")?.to_owned();
        match migration_number(&name) {
            Some(number) => {
                if let Some(first) = numbers.get(&number) {
                    lint.at(
                        name.clone(),
                        1,
                        "numbering",
                        Severity::Error,
                        format!(
                            "migration number {number:04} is already used by {first}; two files cannot share a number"
                        ),
                    );
                } else {
                    numbers.insert(number, name.clone());
                }
            }
            None => lint.at(
                name.clone(),
                1,
                "numbering",
                Severity::Error,
                "migration file name must be NNNN_lower_snake_case.sql with a four-digit number".to_owned(),
            ),
        }
        let sql = fs::read_to_string(path)?;
        lint.file(&name, &sql);
    }
    Ok(lint.finish(files.len()))
}

/// Whether `name` is `NNNN_lower_snake_case.sql`. Shared with the candidate
/// self-check, which audits the migration artifacts a frozen manifest carries.
pub(crate) fn migration_number(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(".sql")?;
    let (number, slug) = stem.split_once('_')?;
    if number.len() != 4 || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if slug.is_empty() || !slug.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_') {
        return None;
    }
    number.parse().ok()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    Identifier,
    Text,
    Number,
    Symbol,
}

#[derive(Clone)]
struct Token {
    text: String,
    kind: Kind,
    line: usize,
    start: usize,
    end: usize,
}

impl Token {
    fn is(&self, word: &str) -> bool {
        self.kind == Kind::Word && self.text.eq_ignore_ascii_case(word)
    }

    fn is_symbol(&self, symbol: &str) -> bool {
        self.kind == Kind::Symbol && self.text == symbol
    }
}

enum Item {
    Token(Token),
    Allow(String),
}

struct Statement {
    tokens: Vec<Token>,
    allows: BTreeSet<String>,
    start: usize,
    end: usize,
}

fn lex(sql: &str) -> Vec<Item> {
    let bytes = sql.as_bytes();
    let mut items = Vec::new();
    let mut index = 0usize;
    let mut line = 1usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'\n' {
            line += 1;
            index += 1;
            continue;
        }
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        if byte == b'-' && bytes.get(index + 1) == Some(&b'-') {
            let start = index + 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            let comment = sql[start..index].trim();
            if let Some(rest) = comment.strip_prefix("fullboard-lint: allow") {
                for rule in rest.split_whitespace() {
                    items.push(Item::Allow(rule.to_owned()));
                }
            }
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index += 2;
            while index < bytes.len() && !(bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/')) {
                if bytes[index] == b'\n' {
                    line += 1;
                }
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            continue;
        }
        let start = index;
        let start_line = line;
        if byte == b'\'' {
            let mut text = String::new();
            let mut chunk = index + 1;
            index += 1;
            loop {
                if index >= bytes.len() {
                    text.push_str(&sql[chunk..]);
                    break;
                }
                if bytes[index] == b'\'' {
                    if bytes.get(index + 1) == Some(&b'\'') {
                        text.push_str(&sql[chunk..index]);
                        text.push('\'');
                        index += 2;
                        chunk = index;
                        continue;
                    }
                    text.push_str(&sql[chunk..index]);
                    index += 1;
                    break;
                }
                if bytes[index] == b'\n' {
                    line += 1;
                }
                index += 1;
            }
            items.push(Item::Token(Token { text, kind: Kind::Text, line: start_line, start, end: index }));
            continue;
        }
        if matches!(byte, b'"' | b'`' | b'[') {
            let close = if byte == b'[' { b']' } else { byte };
            let mut text = String::new();
            let mut chunk = index + 1;
            index += 1;
            loop {
                if index >= bytes.len() {
                    text.push_str(&sql[chunk..]);
                    break;
                }
                if bytes[index] == close {
                    if byte != b'[' && bytes.get(index + 1) == Some(&close) {
                        text.push_str(&sql[chunk..index]);
                        text.push(close as char);
                        index += 2;
                        chunk = index;
                        continue;
                    }
                    text.push_str(&sql[chunk..index]);
                    index += 1;
                    break;
                }
                index += 1;
            }
            items.push(Item::Token(Token { text, kind: Kind::Identifier, line: start_line, start, end: index }));
            continue;
        }
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') {
            while index < bytes.len() && (bytes[index].is_ascii_alphanumeric() || matches!(bytes[index], b'_' | b'$')) {
                index += 1;
            }
            let kind = if byte.is_ascii_digit() { Kind::Number } else { Kind::Word };
            items.push(Item::Token(Token {
                text: sql[start..index].to_owned(),
                kind,
                line: start_line,
                start,
                end: index,
            }));
            continue;
        }
        let character = sql[index..].chars().next().unwrap_or('?');
        index += character.len_utf8();
        items.push(Item::Token(Token {
            text: character.to_string(),
            kind: Kind::Symbol,
            line: start_line,
            start,
            end: index,
        }));
    }
    items
}

fn split(items: Vec<Item>) -> Vec<Statement> {
    let mut statements = Vec::new();
    let mut tokens: Vec<Token> = Vec::new();
    let mut allows = BTreeSet::new();
    let mut paren = 0i32;
    let mut block = 0i32;
    let mut trigger = false;
    for item in items {
        let token = match item {
            Item::Allow(rule) => {
                allows.insert(rule);
                continue;
            }
            Item::Token(token) => token,
        };
        if tokens.is_empty() {
            paren = 0;
            block = 0;
            trigger = false;
        }
        if token.is("TRIGGER") && tokens.first().is_some_and(|first| first.is("CREATE")) {
            trigger = true;
        }
        if token.is_symbol("(") {
            paren += 1;
        }
        if token.is_symbol(")") {
            paren = (paren - 1).max(0);
        }
        if trigger && (token.is("BEGIN") || token.is("CASE")) {
            block += 1;
        }
        if trigger && token.is("END") {
            block = (block - 1).max(0);
        }
        if token.is_symbol(";") && paren == 0 && (!trigger || block == 0) {
            if !tokens.is_empty() {
                let statement = Statement {
                    start: tokens[0].start,
                    end: token.end,
                    tokens: std::mem::take(&mut tokens),
                    allows: std::mem::take(&mut allows),
                };
                statements.push(statement);
            }
            continue;
        }
        tokens.push(token);
    }
    if !tokens.is_empty() {
        let statement =
            Statement { start: tokens[0].start, end: tokens.last().map_or(0, |token| token.end), tokens, allows };
        statements.push(statement);
    }
    statements
}

#[derive(Clone)]
struct Column {
    name: String,
    file: String,
    line: usize,
}

#[derive(Clone)]
struct Unique {
    columns: Vec<String>,
    from_index: bool,
    name: String,
    file: String,
    line: usize,
}

#[derive(Clone)]
struct ForeignKey {
    columns: Vec<String>,
    parent: String,
    parent_columns: Vec<String>,
    on_delete: String,
    file: String,
    line: usize,
}

struct Table {
    name: String,
    file: String,
    line: usize,
    virtual_table: bool,
    strict: bool,
    columns: Vec<Column>,
    pk: Vec<String>,
    uniques: Vec<Unique>,
    fks: Vec<ForeignKey>,
}

#[derive(Clone)]
struct IndexColumn {
    /// `Some` when the entry is a plain column (`col`, `col DESC`), `None` when
    /// it is an expression (`lower(email)`).
    name: Option<String>,
    expression: String,
}

struct Index {
    name: String,
    table: String,
    columns: Vec<IndexColumn>,
    unique: bool,
    partial: bool,
    file: String,
    line: usize,
}

struct Trigger {
    name: String,
    table: Option<String>,
    file: String,
    line: usize,
}

struct Owner {
    file: String,
    line: usize,
}

/// A table dropped by a migration that recreates it in the same file.
struct Rebuild {
    table: String,
    file: String,
    line: usize,
    /// File that created the table the rebuild replaced.
    created: String,
    /// True when the dropped table was itself created or renamed in this file,
    /// so the drop is scratch cleanup rather than data loss.
    staged: bool,
    /// Indexes and triggers attached before the drop, with their creating file.
    indexes: Vec<(String, String)>,
    triggers: Vec<(String, String)>,
    recreated: bool,
}

#[derive(Default)]
struct Lint {
    findings: Vec<Finding>,
    file: String,
    /// Rules the current statement allowed with `-- fullboard-lint: allow`.
    active: BTreeSet<String>,
    /// Tables created or renamed by the current file.
    staged: BTreeSet<String>,
    tables: BTreeMap<String, Table>,
    indexes: BTreeMap<String, Index>,
    triggers: BTreeMap<String, Trigger>,
    views: BTreeMap<String, Owner>,
    rebuilds: Vec<Rebuild>,
    completed: Vec<Rebuild>,
    /// `CREATE TABLE ... AS SELECT` findings, kept only if the table survives.
    scratch: Vec<(String, Finding)>,
}

impl Lint {
    fn at(&mut self, file: String, line: usize, rule: &'static str, severity: Severity, message: String) {
        self.findings.push(Finding { file, line, rule, severity, message });
    }

    fn error(&mut self, line: usize, rule: &'static str, message: String) {
        if self.active.contains(rule) || self.active.contains("all") {
            return;
        }
        let file = self.file.clone();
        self.at(file, line, rule, Severity::Error, message);
    }

    fn warning(&mut self, line: usize, rule: &'static str, message: String) {
        if self.active.contains(rule) || self.active.contains("all") {
            return;
        }
        let file = self.file.clone();
        self.at(file, line, rule, Severity::Warning, message);
    }

    fn file(&mut self, name: &str, sql: &str) {
        self.file = name.to_owned();
        self.staged.clear();
        self.active.clear();
        for statement in split(lex(sql)) {
            self.active = statement.allows.clone();
            self.statement(&statement);
        }
        self.active.clear();
        for (table, finding) in std::mem::take(&mut self.scratch) {
            if self.tables.get(&table).is_some_and(|entry| entry.file == self.file) {
                self.findings.push(finding);
            }
        }
        for rebuild in std::mem::take(&mut self.rebuilds) {
            if !rebuild.recreated {
                if !rebuild.staged && rebuild.created != rebuild.file {
                    let file = rebuild.file.clone();
                    let table = rebuild.table.clone();
                    self.at(
                        file,
                        rebuild.line,
                        "destructive",
                        Severity::Warning,
                        format!("drops table {table} without recreating it; its rows and dependants are lost"),
                    );
                }
                continue;
            }
            for (name, owner) in &rebuild.indexes {
                if !self.indexes.contains_key(name) {
                    let file = rebuild.file.clone();
                    self.at(
                        file,
                        rebuild.line,
                        "replay",
                        Severity::Warning,
                        format!(
                            "rebuild of {} does not recreate index {name} created by {owner}; confirm the drop is intentional",
                            rebuild.table
                        ),
                    );
                }
            }
            for (name, owner) in &rebuild.triggers {
                if !self.triggers.contains_key(name) {
                    let file = rebuild.file.clone();
                    self.at(
                        file,
                        rebuild.line,
                        "replay",
                        Severity::Warning,
                        format!(
                            "rebuild of {} does not recreate trigger {name} created by {owner}; confirm the drop is intentional",
                            rebuild.table
                        ),
                    );
                }
            }
            self.completed.push(rebuild);
        }
    }

    fn statement(&mut self, statement: &Statement) {
        let tokens = statement.tokens.as_slice();
        let Some(first) = tokens.first() else {
            return;
        };
        let line = first.line;
        let size = statement.end.saturating_sub(statement.start);
        if size > 100_000 {
            self.error(line, "limits", format!("statement is {size} bytes; D1 rejects a statement over 100000 bytes"));
        }
        for token in tokens.iter().filter(|token| token.kind == Kind::Text) {
            if let Some(kind) = credential_literal(&token.text) {
                self.error(
                    token.line,
                    "secret",
                    format!("{kind} is committed in the migration text; read the value from configuration instead"),
                );
            }
        }
        if first.is("CREATE") {
            self.create(tokens, line);
            return;
        }
        if first.is("DROP") {
            self.drop_object(tokens, line);
            return;
        }
        if first.is("ALTER") {
            self.alter(tokens, line);
            return;
        }
        if first.is("INSERT") {
            if tokens.get(1).is_some_and(|token| token.is("OR"))
                && tokens.get(2).is_some_and(|token| token.is("REPLACE"))
            {
                self.warning(
                    line,
                    "destructive",
                    "INSERT OR REPLACE deletes the conflicting row before inserting; use ON CONFLICT DO UPDATE"
                        .to_owned(),
                );
            }
            return;
        }
        if first.is("DELETE") || first.is("UPDATE") {
            if !tokens.iter().any(|token| token.is("WHERE")) {
                self.warning(
                    line,
                    "destructive",
                    format!("{} without WHERE rewrites every row of the table", first.text.to_ascii_uppercase()),
                );
            }
            return;
        }
        if first.is("PRAGMA") || first.is("VACUUM") || first.is("ATTACH") || first.is("DETACH") {
            self.error(
                line,
                "d1",
                format!("{} is not supported on D1; keep it out of a migration", first.text.to_ascii_uppercase()),
            );
        }
    }

    fn create(&mut self, tokens: &[Token], line: usize) {
        let Some(kind) = (1..tokens.len().min(5))
            .find(|&index| ["TABLE", "INDEX", "TRIGGER", "VIEW"].iter().any(|word| tokens[index].is(word)))
        else {
            return;
        };
        let virtual_table = tokens[1..kind].iter().any(|token| token.is("VIRTUAL"));
        let unique = tokens[1..kind].iter().any(|token| token.is("UNIQUE"));
        let mut name_index = kind + 1;
        let mut if_not_exists = false;
        if tokens.get(name_index).is_some_and(|token| token.is("IF")) {
            if_not_exists = true;
            name_index += 3;
        }
        let Some(name) = tokens.get(name_index).map(|token| token.text.clone()) else {
            return;
        };
        match tokens[kind].text.to_ascii_uppercase().as_str() {
            "TABLE" => self.create_table(tokens, name_index, name, virtual_table, if_not_exists, line),
            "INDEX" => self.create_index(tokens, name_index, name, unique, if_not_exists, line),
            "TRIGGER" => self.create_trigger(tokens, name_index, name, line),
            "VIEW" => {
                if self.views.contains_key(&name) || self.tables.contains_key(&name) {
                    if !if_not_exists {
                        self.error(
                            line,
                            "replay",
                            format!("creates view {name} which already exists; drop it first or use IF NOT EXISTS"),
                        );
                    }
                    return;
                }
                self.views.insert(name, Owner { file: self.file.clone(), line });
            }
            _ => {}
        }
    }

    fn create_table(
        &mut self,
        tokens: &[Token],
        name_index: usize,
        name: String,
        virtual_table: bool,
        if_not_exists: bool,
        line: usize,
    ) {
        if self.tables.contains_key(&name) || self.views.contains_key(&name) {
            if !if_not_exists {
                self.error(
                    line,
                    "replay",
                    format!("creates table {name} which already exists; drop it first or use IF NOT EXISTS"),
                );
            }
            return;
        }
        if virtual_table {
            self.tables.insert(
                name.clone(),
                Table {
                    name,
                    file: self.file.clone(),
                    line,
                    virtual_table: true,
                    strict: true,
                    columns: Vec::new(),
                    pk: Vec::new(),
                    uniques: Vec::new(),
                    fks: Vec::new(),
                },
            );
            return;
        }
        let after = name_index + 1;
        if tokens.get(after).is_some_and(|token| token.is("AS")) {
            self.tables.insert(
                name.clone(),
                Table {
                    name: name.clone(),
                    file: self.file.clone(),
                    line,
                    virtual_table: false,
                    strict: false,
                    columns: Vec::new(),
                    pk: Vec::new(),
                    uniques: Vec::new(),
                    fks: Vec::new(),
                },
            );
            let finding = Finding {
                file: self.file.clone(),
                line,
                rule: "strict",
                severity: Severity::Warning,
                message: format!(
                    "table {name} is created with CREATE TABLE AS SELECT and cannot be STRICT; it is only valid as a scratch copy this migration drops"
                ),
            };
            self.scratch.push((name, finding));
            return;
        }
        let Some(open) = tokens[after..].iter().position(|token| token.is_symbol("(")).map(|position| after + position)
        else {
            self.error(line, "syntax", format!("cannot find the column list of table {name}"));
            return;
        };
        let Some(close) = paren_end(tokens, open) else {
            self.error(line, "syntax", format!("unbalanced column list in table {name}"));
            return;
        };
        let body = &tokens[open + 1..close];
        // Judged on the final schema (see the project-scope pass), so a table rebuilt as
        // STRICT and renamed into place by a later migration is not reported.
        let strict = tokens[close + 1..].iter().any(|token| token.is("STRICT"));
        let (columns, pk, uniques, fks) = self.columns(body, line, &name);
        if columns.len() > 100 {
            self.error(line, "limits", format!("table {name} has {} columns; D1 limits a table to 100", columns.len()));
        }
        self.tables.insert(
            name.clone(),
            Table {
                name: name.clone(),
                file: self.file.clone(),
                line,
                virtual_table: false,
                strict,
                columns,
                pk,
                uniques,
                fks,
            },
        );
        self.staged.insert(name.clone());
        if let Some(rebuild) = self
            .rebuilds
            .iter_mut()
            .find(|rebuild| rebuild.table == name && rebuild.file == self.file && !rebuild.recreated)
        {
            rebuild.recreated = true;
        }
    }

    fn columns(
        &mut self,
        body: &[Token],
        line: usize,
        table: &str,
    ) -> (Vec<Column>, Vec<String>, Vec<Unique>, Vec<ForeignKey>) {
        let mut columns: Vec<Column> = Vec::new();
        let mut pk = Vec::new();
        let mut uniques = Vec::new();
        let mut fks = Vec::new();
        for group in groups(body) {
            let mut item = group;
            if item.first().is_some_and(|token| token.is("CONSTRAINT")) {
                item = &item[2..];
            }
            let Some(first) = item.first() else {
                continue;
            };
            if first.is("PRIMARY") {
                if let Some(open) = item.iter().position(|token| token.is_symbol("(")) {
                    if let Some(close) = paren_end(item, open) {
                        pk = names(&item[open + 1..close]);
                    }
                }
                continue;
            }
            if first.is("UNIQUE") {
                if let Some(open) = item.iter().position(|token| token.is_symbol("(")) {
                    if let Some(close) = paren_end(item, open) {
                        let columns = names(&item[open + 1..close]);
                        if !columns.is_empty() {
                            uniques.push(Unique {
                                columns,
                                from_index: false,
                                name: table.to_owned(),
                                file: self.file.clone(),
                                line,
                            });
                        }
                    }
                }
                continue;
            }
            if first.is("FOREIGN") {
                if let Some(fk) = self.foreign_key(item, line) {
                    fks.push(fk);
                }
                continue;
            }
            if first.is("CHECK") {
                continue;
            }
            let name = first.text.clone();
            if columns.iter().any(|column| column.name == name) {
                self.error(line, "syntax", format!("table {table} declares column {name} twice"));
                continue;
            }
            if item.windows(2).any(|window| window[0].is("PRIMARY") && window[1].is("KEY")) {
                pk = vec![name.clone()];
            }
            if item.iter().any(|token| token.is("UNIQUE")) {
                uniques.push(Unique {
                    columns: vec![name.clone()],
                    from_index: false,
                    name: table.to_owned(),
                    file: self.file.clone(),
                    line,
                });
            }
            if let Some(position) = item.iter().position(|token| token.is("REFERENCES")) {
                let file = self.file.clone();
                if let Some(fk) = foreign_key_at(item, position, vec![name.clone()], &file, line) {
                    fks.push(fk);
                }
            }
            self.credential_column(item, table, &name, line);
            columns.push(Column { name, file: self.file.clone(), line });
        }
        (columns, pk, uniques, fks)
    }

    fn credential_column(&mut self, item: &[Token], table: &str, name: &str, line: usize) {
        if !CREDENTIAL_COLUMNS.contains(&name) {
            return;
        }
        if !SEALED_COLUMNS.iter().any(|(sealed_table, sealed, _)| *sealed_table == table && *sealed == name) {
            self.warning(line, "secret", format!("{table}.{name} stores a bearer credential; seal or hash it at rest"));
        }
        if let Some(position) = item.iter().position(|token| token.is("DEFAULT")) {
            if item.get(position + 1).is_some_and(|token| token.kind == Kind::Text && !token.text.is_empty()) {
                self.error(
                    line,
                    "secret",
                    format!(
                        "{table}.{name} has a non-empty literal default; a credential must never be committed in DDL"
                    ),
                );
            }
        }
    }

    fn foreign_key(&mut self, item: &[Token], line: usize) -> Option<ForeignKey> {
        let open = item.iter().position(|token| token.is_symbol("("))?;
        let close = paren_end(item, open)?;
        let columns = names(&item[open + 1..close]);
        let position = item.iter().position(|token| token.is("REFERENCES"))?;
        let file = self.file.clone();
        foreign_key_at(item, position, columns, &file, line)
    }

    fn create_index(
        &mut self,
        tokens: &[Token],
        name_index: usize,
        name: String,
        unique: bool,
        if_not_exists: bool,
        line: usize,
    ) {
        if self.indexes.contains_key(&name) {
            if !if_not_exists {
                self.error(
                    line,
                    "replay",
                    format!("creates index {name} which already exists; drop it first or use IF NOT EXISTS"),
                );
            }
            return;
        }
        let Some(on) =
            tokens.iter().enumerate().skip(name_index).find(|(_, token)| token.is("ON")).map(|(index, _)| index)
        else {
            self.error(line, "syntax", format!("cannot find the table of index {name}"));
            return;
        };
        let Some(table) = tokens.get(on + 1).map(|token| token.text.clone()) else {
            return;
        };
        if !self.tables.contains_key(&table) {
            self.error(
                line,
                "schema",
                format!("index {name} targets table {table}, which no earlier migration creates"),
            );
            return;
        }
        let Some(open) =
            tokens[on + 2..].iter().position(|token| token.is_symbol("(")).map(|position| on + 2 + position)
        else {
            self.error(line, "syntax", format!("cannot find the column list of index {name}"));
            return;
        };
        let Some(close) = paren_end(tokens, open) else {
            self.error(line, "syntax", format!("unbalanced column list in index {name}"));
            return;
        };
        let columns = groups(&tokens[open + 1..close]).into_iter().map(index_column).collect();
        let partial = tokens[close + 1..].iter().any(|token| token.is("WHERE"));
        self.indexes
            .insert(name.clone(), Index { name, table, columns, unique, partial, file: self.file.clone(), line });
    }

    fn create_trigger(&mut self, tokens: &[Token], name_index: usize, name: String, line: usize) {
        let table = tokens
            .iter()
            .enumerate()
            .skip(name_index + 1)
            .find(|(_, token)| token.is("ON"))
            .and_then(|(index, _)| tokens.get(index + 1))
            .map(|token| token.text.clone());
        if let Some(table) = &table {
            if !self.tables.contains_key(table) {
                self.error(
                    line,
                    "schema",
                    format!("trigger {name} runs on table {table}, which no earlier migration creates"),
                );
            }
        }
        if self.triggers.contains_key(&name) {
            self.error(line, "replay", format!("creates trigger {name} which already exists; drop it first"));
            return;
        }
        self.triggers.insert(name.clone(), Trigger { name, table, file: self.file.clone(), line });
    }

    fn drop_object(&mut self, tokens: &[Token], line: usize) {
        let Some(kind) = tokens.get(1).map(|token| token.text.to_ascii_uppercase()) else {
            return;
        };
        let (name_index, if_exists) =
            if tokens.get(2).is_some_and(|token| token.is("IF")) { (4, true) } else { (2, false) };
        let Some(name) = tokens.get(name_index).map(|token| token.text.clone()) else {
            return;
        };
        match kind.as_str() {
            "TABLE" => self.drop_table(name, if_exists, line),
            "INDEX" => {
                if self.indexes.remove(&name).is_none() && !if_exists {
                    self.error(line, "schema", format!("drops index {name} which does not exist"));
                }
            }
            "TRIGGER" => {
                if self.triggers.remove(&name).is_none() && !if_exists {
                    self.error(line, "schema", format!("drops trigger {name} which does not exist"));
                }
            }
            "VIEW" => {
                if self.views.remove(&name).is_none() && !if_exists {
                    self.error(line, "schema", format!("drops view {name} which does not exist"));
                }
            }
            _ => {}
        }
    }

    fn drop_table(&mut self, name: String, if_exists: bool, line: usize) {
        let Some(table) = self.tables.remove(&name) else {
            if !if_exists {
                self.error(line, "schema", format!("drops table {name} which does not exist"));
            }
            return;
        };
        let indexes: Vec<(String, String)> = self
            .indexes
            .values()
            .filter(|index| index.table == name)
            .map(|index| (index.name.clone(), index.file.clone()))
            .collect();
        let triggers: Vec<(String, String)> = self
            .triggers
            .values()
            .filter(|trigger| trigger.table.as_deref() == Some(name.as_str()))
            .map(|trigger| (trigger.name.clone(), trigger.file.clone()))
            .collect();
        self.indexes.retain(|_, index| index.table != name);
        self.triggers.retain(|_, trigger| trigger.table.as_deref() != Some(name.as_str()));
        let staged = self.staged.contains(&name) || table.file == self.file;
        self.rebuilds.push(Rebuild {
            table: name,
            file: self.file.clone(),
            line,
            created: table.file,
            staged,
            indexes,
            triggers,
            recreated: false,
        });
    }

    fn alter(&mut self, tokens: &[Token], line: usize) {
        if !tokens.get(1).is_some_and(|token| token.is("TABLE")) {
            return;
        }
        let Some(name) = tokens.get(2).map(|token| token.text.clone()) else {
            return;
        };
        let Some(action) = tokens.get(3) else {
            return;
        };
        if action.is("ADD") {
            let mut position = 4;
            if tokens.get(position).is_some_and(|token| token.is("COLUMN")) {
                position += 1;
            }
            let Some(column) = tokens.get(position).map(|token| token.text.clone()) else {
                return;
            };
            if !self.tables.contains_key(&name) {
                self.error(
                    line,
                    "schema",
                    format!("ALTER TABLE {name} targets a table that no earlier migration creates"),
                );
                return;
            }
            if self.tables.get(&name).is_some_and(|table| table.columns.iter().any(|existing| existing.name == column))
            {
                self.error(line, "syntax", format!("table {name} already has a column {column}"));
                return;
            }
            self.credential_column(&tokens[position..], &name, &column, line);
            if let Some(table) = self.tables.get_mut(&name) {
                table.columns.push(Column { name: column, file: self.file.clone(), line });
            }
            self.staged.insert(name);
            return;
        }
        if action.is("DROP") {
            let mut position = 4;
            if tokens.get(position).is_some_and(|token| token.is("COLUMN")) {
                position += 1;
            }
            let Some(column) = tokens.get(position).map(|token| token.text.clone()) else {
                return;
            };
            if let Some(table) = self.tables.get_mut(&name) {
                table.columns.retain(|existing| existing.name != column);
            } else {
                self.error(
                    line,
                    "schema",
                    format!("ALTER TABLE {name} targets a table that no earlier migration creates"),
                );
                return;
            }
            self.warning(
                line,
                "destructive",
                format!("ALTER TABLE {name} DROP COLUMN {column} discards every stored value"),
            );
            return;
        }
        if !action.is("RENAME") {
            return;
        }
        if tokens.get(4).is_some_and(|token| token.is("TO")) {
            let Some(new) = tokens.get(5).map(|token| token.text.clone()) else {
                return;
            };
            let Some(mut table) = self.tables.remove(&name) else {
                self.error(
                    line,
                    "schema",
                    format!("ALTER TABLE {name} targets a table that no earlier migration creates"),
                );
                return;
            };
            table.name = new.clone();
            self.tables.insert(new.clone(), table);
            for index in self.indexes.values_mut() {
                if index.table == name {
                    index.table = new.clone();
                }
            }
            for trigger in self.triggers.values_mut() {
                if trigger.table.as_deref() == Some(name.as_str()) {
                    trigger.table = Some(new.clone());
                }
            }
            self.staged.remove(&name);
            self.staged.insert(new);
            return;
        }
        if !tokens.get(4).is_some_and(|token| token.is("COLUMN")) {
            return;
        }
        let (Some(from), Some(to)) = (tokens.get(5), tokens.get(7)) else {
            return;
        };
        let from = from.text.clone();
        let to = to.text.clone();
        if let Some(table) = self.tables.get_mut(&name) {
            for column in &mut table.columns {
                if column.name == from {
                    column.name = to.clone();
                }
            }
            for column in &mut table.pk {
                if *column == from {
                    *column = to.clone();
                }
            }
            for unique in &mut table.uniques {
                for column in &mut unique.columns {
                    if *column == from {
                        *column = to.clone();
                    }
                }
            }
            for fk in &mut table.fks {
                for column in &mut fk.columns {
                    if *column == from {
                        *column = to.clone();
                    }
                }
            }
        } else {
            self.error(line, "schema", format!("ALTER TABLE {name} targets a table that no earlier migration creates"));
            return;
        }
        for index in self.indexes.values_mut() {
            if index.table == name {
                for column in &mut index.columns {
                    if column.name.as_deref() == Some(from.as_str()) {
                        column.name = Some(to.clone());
                    }
                }
            }
        }
    }

    fn finish(mut self, migrations: usize) -> Report {
        let findings = self.schema_findings();
        self.findings.extend(findings);
        self.findings.sort_by(|left, right| {
            (left.file.as_str(), left.line, left.rule, left.message.as_str()).cmp(&(
                right.file.as_str(),
                right.line,
                right.rule,
                right.message.as_str(),
            ))
        });
        self.findings.dedup_by(|left, right| {
            left.file == right.file
                && left.line == right.line
                && left.rule == right.rule
                && left.message == right.message
        });
        let errors = self.findings.iter().filter(|finding| finding.severity == Severity::Error).count();
        Report { migrations, errors, warnings: self.findings.len() - errors, findings: self.findings }
    }

    fn schema_findings(&self) -> Vec<Finding> {
        let mut findings = Vec::new();
        let project: BTreeSet<&str> = self
            .tables
            .values()
            .filter(|table| table.columns.iter().any(|column| column.name == "project_id"))
            .map(|table| table.name.as_str())
            .collect();
        for table in self.tables.values() {
            if table.virtual_table {
                continue;
            }
            if !table.strict && !table.virtual_table {
                findings.push(Finding {
                    file: table.file.clone(),
                    line: table.line,
                    rule: "strict",
                    severity: Severity::Error,
                    message: format!(
                        "table {} is not STRICT; every application table must end with STRICT",
                        table.name
                    ),
                });
            }
            let scoped = project.contains(table.name.as_str());
            if table.name.starts_with("platform_")
                && !scoped
                && !GLOBAL_TABLES.iter().any(|(name, _)| *name == table.name)
            {
                findings.push(Finding {
                    file: table.file.clone(),
                    line: table.line,
                    rule: "project-scope",
                    severity: Severity::Error,
                    message: format!(
                        "table {} has no project_id column; scope it to a tenant or document it in GLOBAL_TABLES",
                        table.name
                    ),
                });
            }
            if scoped && !UNCASCADED_TABLES.iter().any(|(name, _)| *name == table.name) {
                if table.pk.first().map(String::as_str) != Some("project_id") && !self.leads(table, "project_id") {
                    findings.push(Finding {
                        file: table.file.clone(),
                        line: table.line,
                        rule: "project-scope",
                        severity: Severity::Error,
                        message: format!(
                            "table {} stores project_id but no index leads with it; every tenant lookup would scan the table",
                            table.name
                        ),
                    });
                }
                let cascades = table.fks.iter().any(|fk| {
                    fk.columns.iter().any(|column| column == "project_id")
                        && (fk.parent == "platform_projects" || project.contains(fk.parent.as_str()))
                });
                if !cascades {
                    findings.push(Finding {
                        file: table.file.clone(),
                        line: table.line,
                        rule: "project-scope",
                        severity: Severity::Error,
                        message: format!(
                            "table {} has a project_id but no foreign key that carries it to platform_projects or another project-scoped table; project deletion would leave orphan rows",
                            table.name
                        ),
                    });
                }
            }
            for fk in &table.fks {
                self.foreign_key_findings(table, fk, &project, &mut findings);
            }
            for column in SWEEP_COLUMNS {
                if table.columns.iter().any(|existing| existing.name == *column) && !self.leads(table, column) {
                    findings.push(Finding {
                        file: table.file.clone(),
                        line: table.line,
                        rule: "index",
                        severity: Severity::Warning,
                        message: format!(
                            "table {} has no index led by {column}; the retention or claim sweep scans the whole table",
                            table.name
                        ),
                    });
                }
            }
        }
        for index in self.indexes.values() {
            let Some(table) = self.tables.get(&index.table) else {
                continue;
            };
            for column in &index.columns {
                if let Some(name) = &column.name {
                    if !table.columns.iter().any(|existing| &existing.name == name) {
                        findings.push(Finding {
                            file: index.file.clone(),
                            line: index.line,
                            rule: "index",
                            severity: Severity::Error,
                            message: format!(
                                "index {} uses column {name}, which table {} does not have",
                                index.name, table.name
                            ),
                        });
                    }
                }
            }
            if !index.unique || !project.contains(table.name.as_str()) {
                continue;
            }
            if index.columns.first().and_then(|column| column.name.as_deref()) == Some("project_id") {
                continue;
            }
            let identifiers = ["id", "email", "phone", "name", "key", "slug"];
            if !index.columns.iter().filter_map(|column| column.name.as_deref()).any(|name| identifiers.contains(&name))
            {
                continue;
            }
            if GLOBAL_UNIQUE_EXCEPTIONS.iter().any(|(name, _)| *name == index.name) {
                continue;
            }
            findings.push(Finding {
                file: index.file.clone(),
                line: index.line,
                rule: "unique",
                severity: Severity::Error,
                message: format!(
                    "unique index {} on project-scoped table {} does not lead with project_id; a value chosen in one project blocks the same value in another",
                    index.name, table.name
                ),
            });
        }
        for rebuild in &self.completed {
            for index in self.indexes.values().filter(|index| index.table == rebuild.table && index.file > rebuild.file)
            {
                findings.push(Finding {
                    file: rebuild.file.clone(),
                    line: rebuild.line,
                    rule: "replay",
                    severity: Severity::Warning,
                    message: format!(
                        "rebuild of {} predates index {} added by {}; replaying this migration after that one drops the index",
                        rebuild.table, index.name, index.file
                    ),
                });
            }
            for trigger in self.triggers.values().filter(|trigger| {
                trigger.table.as_deref() == Some(rebuild.table.as_str()) && trigger.file > rebuild.file
            }) {
                findings.push(Finding {
                    file: rebuild.file.clone(),
                    line: rebuild.line,
                    rule: "replay",
                    severity: Severity::Warning,
                    message: format!(
                        "rebuild of {} predates trigger {} added by {}; replaying this migration after that one drops the trigger",
                        rebuild.table, trigger.name, trigger.file
                    ),
                });
            }
        }
        findings
    }

    fn foreign_key_findings(
        &self,
        table: &Table,
        fk: &ForeignKey,
        project: &BTreeSet<&str>,
        findings: &mut Vec<Finding>,
    ) {
        let Some(parent) = self.tables.get(&fk.parent) else {
            findings.push(Finding {
                file: fk.file.clone(),
                line: fk.line,
                rule: "foreign-key",
                severity: Severity::Error,
                message: format!(
                    "foreign key on table {} references {}, which no migration creates",
                    table.name, fk.parent
                ),
            });
            return;
        };
        if fk.on_delete == "NO ACTION"
            && !CASCADE_EXCEPTIONS
                .iter()
                .any(|(name, column, _)| *name == table.name && fk.columns.iter().any(|candidate| candidate == column))
        {
            findings.push(Finding {
                file: fk.file.clone(),
                line: fk.line,
                rule: "foreign-key",
                severity: Severity::Warning,
                message: format!(
                    "foreign key ({}) on {} has no ON DELETE action; add CASCADE or RESTRICT explicitly",
                    fk.columns.join(", "),
                    table.name
                ),
            });
        }
        if project.contains(table.name.as_str())
            && project.contains(parent.name.as_str())
            && !fk.columns.iter().any(|column| column == "project_id")
        {
            findings.push(Finding {
                file: fk.file.clone(),
                line: fk.line,
                rule: "foreign-key",
                severity: Severity::Warning,
                message: format!(
                    "foreign key ({}) on {} references project-scoped {} without project_id; the referenced key must be globally unique",
                    fk.columns.join(", "),
                    table.name,
                    parent.name
                ),
            });
        }
        if !self.covers(table, &fk.columns) {
            findings.push(Finding {
                file: fk.file.clone(),
                line: fk.line,
                rule: "index",
                severity: Severity::Warning,
                message: format!(
                    "foreign key ({}) on {} has no leading index; deleting a parent scans the child table",
                    fk.columns.join(", "),
                    table.name
                ),
            });
        }
        if !fk.parent_columns.is_empty() {
            let matches = |candidate: &[String]| {
                candidate.len() == fk.parent_columns.len()
                    && candidate.iter().zip(&fk.parent_columns).all(|(left, right)| left == right)
            };
            // SQLite also accepts a parent key backed by a separate `CREATE UNIQUE INDEX`
            // on exactly those plain columns, as long as the index is not partial.
            let unique_index = self.indexes.values().any(|index| {
                index.unique
                    && !index.partial
                    && index.table == parent.name
                    && index.columns.len() == fk.parent_columns.len()
                    && index
                        .columns
                        .iter()
                        .zip(&fk.parent_columns)
                        .all(|(column, wanted)| column.name.as_ref() == Some(wanted))
            });
            if !matches(&parent.pk) && !parent.uniques.iter().any(|unique| matches(&unique.columns)) && !unique_index {
                findings.push(Finding {
                    file: fk.file.clone(),
                    line: fk.line,
                    rule: "foreign-key",
                    severity: Severity::Error,
                    message: format!(
                        "foreign key on {} references ({}), which is not a primary key or unique key of {}",
                        table.name,
                        fk.parent_columns.join(", "),
                        parent.name
                    ),
                });
            }
        }
    }

    fn leads(&self, table: &Table, column: &str) -> bool {
        if table.pk.first().map(String::as_str) == Some(column) {
            return true;
        }
        if table.uniques.iter().any(|unique| unique.columns.first().map(String::as_str) == Some(column)) {
            return true;
        }
        self.indexes.values().any(|index| {
            index.table == table.name && index.columns.first().and_then(|entry| entry.name.as_deref()) == Some(column)
        })
    }

    fn covers(&self, table: &Table, columns: &[String]) -> bool {
        let matches = |candidate: &[String]| {
            columns.len() <= candidate.len() && columns.iter().zip(candidate).all(|(left, right)| left == right)
        };
        if matches(&table.pk) {
            return true;
        }
        if table.uniques.iter().any(|unique| matches(&unique.columns)) {
            return true;
        }
        self.indexes.values().filter(|index| index.table == table.name && !index.partial).any(|index| {
            if index.columns.iter().any(|column| column.name.is_none()) {
                return false;
            }
            let names: Vec<String> = index.columns.iter().filter_map(|column| column.name.clone()).collect();
            matches(&names)
        })
    }
}

fn credential_literal(text: &str) -> Option<&'static str> {
    if text.starts_with("-----BEGIN") && text.contains("PRIVATE KEY") {
        return Some("a PEM private key");
    }
    if text.starts_with("sk_live_") || text.starts_with("sk_test_") {
        return Some("a Stripe secret key");
    }
    if text.starts_with("ghp_") || text.starts_with("gho_") || text.starts_with("github_pat_") {
        return Some("a GitHub token");
    }
    if text.starts_with("xoxb-") || text.starts_with("xoxp-") || text.starts_with("xoxa-") {
        return Some("a Slack token");
    }
    if text.starts_with("AKIA")
        && text.len() == 20
        && text[4..].bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
    {
        return Some("an AWS access key id");
    }
    if text.starts_with("AIza") && text.len() == 39 {
        return Some("a Google API key");
    }
    if text.starts_with("eyJ") && text.len() > 40 && text.split('.').count() == 3 {
        return Some("a JSON Web Token");
    }
    if let Some((scheme, rest)) = text.split_once("://") {
        if matches!(
            scheme.to_ascii_lowercase().as_str(),
            "http" | "https" | "postgres" | "postgresql" | "mysql" | "redis" | "amqp"
        ) {
            if let Some((userinfo, _)) = rest.split_once('@') {
                if let Some((_, password)) = userinfo.split_once(':') {
                    if password.len() >= 3 {
                        return Some("a URL with embedded credentials");
                    }
                }
            }
        }
    }
    None
}

fn find(tokens: &[Token], from: usize, word: &str) -> Option<usize> {
    tokens.iter().enumerate().skip(from).find(|(_, token)| token.is(word)).map(|(index, _)| index)
}

fn paren_end(tokens: &[Token], open: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        if token.is_symbol("(") {
            depth += 1;
        }
        if token.is_symbol(")") {
            depth -= 1;
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

fn groups(tokens: &[Token]) -> Vec<&[Token]> {
    let mut groups = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (index, token) in tokens.iter().enumerate() {
        if token.is_symbol("(") {
            depth += 1;
        }
        if token.is_symbol(")") {
            depth -= 1;
        }
        if token.is_symbol(",") && depth == 0 {
            groups.push(&tokens[start..index]);
            start = index + 1;
        }
    }
    if start < tokens.len() {
        groups.push(&tokens[start..]);
    }
    groups
}

fn names(tokens: &[Token]) -> Vec<String> {
    groups(tokens).into_iter().filter_map(column_name).collect()
}

fn column_name(tokens: &[Token]) -> Option<String> {
    let trimmed = strip_parens(tokens);
    let first = trimmed.first()?;
    match first.kind {
        Kind::Word | Kind::Identifier => Some(first.text.clone()),
        _ => None,
    }
}

fn strip_parens(tokens: &[Token]) -> &[Token] {
    if tokens.len() >= 3 && tokens[0].is_symbol("(") && paren_end(tokens, 0) == Some(tokens.len() - 1) {
        return &tokens[1..tokens.len() - 1];
    }
    tokens
}

fn index_column(tokens: &[Token]) -> IndexColumn {
    let trimmed = strip_parens(tokens);
    let expression = trimmed.iter().map(|token| token.text.as_str()).collect::<Vec<_>>().join(" ");
    if let Some(first) = trimmed.first() {
        if matches!(first.kind, Kind::Word | Kind::Identifier)
            && trimmed[1..].iter().all(|token| {
                token.is("ASC") || token.is("DESC") || token.is("COLLATE") || token.kind == Kind::Identifier
            })
        {
            return IndexColumn { name: Some(first.text.clone()), expression };
        }
    }
    IndexColumn { name: None, expression }
}

fn foreign_key_at(
    tokens: &[Token],
    position: usize,
    columns: Vec<String>,
    file: &str,
    line: usize,
) -> Option<ForeignKey> {
    let parent = tokens.get(position + 1)?.text.clone();
    let (parent_columns, after) = match tokens.get(position + 2) {
        Some(token) if token.is_symbol("(") => {
            let close = paren_end(tokens, position + 2)?;
            (names(&tokens[position + 3..close]), close + 1)
        }
        _ => (Vec::new(), position + 2),
    };
    let on_delete = action(tokens, after, "DELETE");
    Some(ForeignKey { columns, parent, parent_columns, on_delete, file: file.to_owned(), line })
}

fn action(tokens: &[Token], from: usize, event: &str) -> String {
    for index in from..tokens.len() {
        if tokens[index].is("ON") && tokens.get(index + 1).is_some_and(|token| token.is(event)) {
            let first = tokens.get(index + 2).map(|token| token.text.to_ascii_uppercase()).unwrap_or_default();
            let second = tokens.get(index + 3).map(|token| token.text.to_ascii_uppercase()).unwrap_or_default();
            return match first.as_str() {
                "NO" => format!("NO {second}"),
                "SET" => format!("SET {second}"),
                other => other.to_owned(),
            };
        }
    }
    "NO ACTION".to_owned()
}
