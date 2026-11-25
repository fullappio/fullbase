use serde::Deserialize;
use serde_json::json;
use worker::{
    AbortSignal, Date, Env, Error, Fetch, Method, Request, RequestInit, RequestRedirect, Response, Result, d1::D1Type,
};

use crate::{
    access::Denial,
    http::{self, API_VERSION, json_response},
    project::console_proof,
};

/// The instance-wide aggregates carry the reference `root` scope: no project
/// key, project session or guest may read them.
const AGGREGATE_SCOPE: &[&str] = &["root"];

/// The reference default for `threshold` on the queue routes. The health
/// dispatch does not forward the query string, so `APP_HEALTH_QUEUE_THRESHOLD`
/// replaces it for a deployment that needs a different bound.
const QUEUE_THRESHOLD: i64 = 5_000;

/// Queue names accepted by `GET /v1/health/queue/failed/:name`, matching the
/// reference `WhiteList` of `Event` queue names. Only `v1-messaging` has a
/// failed-job store in this deployment; the other queues report the empty
/// reference shape.
const QUEUE_NAMES: [&str; 15] = [
    "v1-database",
    "v1-deletes",
    "v1-audits",
    "v1-mails",
    "v1-functions",
    "v1-stats-resources",
    "v1-stats-usage",
    "v1-webhooks",
    "v1-certificates",
    "v1-builds",
    "v1-screenshots",
    "v1-messaging",
    "v1-migrations",
    "v1-notifications",
    "v1-videos",
];

const BUCKETS: [&str; 4] = ["FILES", "FUNCTIONS", "SITES", "BUILDS"];
const UPLOAD_PREFIX: &str = ".fullboard/health/";
const LOCAL_PREFIX: &str = ".fullboard/health/local/";

#[derive(Clone, Copy)]
pub enum Route<'a> {
    Version,
    Http,
    Database,
    Storage,
    StorageLocal,
    Time,
    Cache,
    PubSub,
    Certificate,
    AntiVirus,
    Usage,
    Stats,
    QueueVideos,
    QueueFailed(&'a str),
    Geo,
}

impl<'a> Route<'a> {
    pub fn lookup(path: &'a str) -> Option<Self> {
        match path {
            "/v1/health/version" => Some(Self::Version),
            "/v1/health" => Some(Self::Http),
            "/v1/health/db" => Some(Self::Database),
            "/v1/health/cache" => Some(Self::Cache),
            "/v1/health/pubsub" => Some(Self::PubSub),
            "/v1/health/time" => Some(Self::Time),
            "/v1/health/certificate" => Some(Self::Certificate),
            "/v1/health/storage/local" => Some(Self::StorageLocal),
            "/v1/health/storage" => Some(Self::Storage),
            "/v1/health/anti-virus" => Some(Self::AntiVirus),
            "/v1/health/geo" => Some(Self::Geo),
            "/v1/health/usage" => Some(Self::Usage),
            "/v1/health/stats" => Some(Self::Stats),
            "/v1/health/queue/videos" => Some(Self::QueueVideos),
            _ => path
                .strip_prefix("/v1/health/queue/failed/")
                .filter(|name| !name.is_empty() && !name.contains('/'))
                .map(Self::QueueFailed),
        }
    }

    pub async fn respond(self, request: &Request, env: &Env) -> Result<Response> {
        match self {
            Self::Version => json_response(&json!({ "version": API_VERSION })),
            Self::Http => json_response(&json!({ "name": "http", "status": "pass", "ping": 0 })),
            Self::Database => database(env).await,
            Self::Storage => storage(env, UPLOAD_PREFIX).await,
            Self::StorageLocal => storage(env, LOCAL_PREFIX).await,
            Self::Time => time(),
            Self::Cache => cache(env).await,
            Self::PubSub => pubsub(env).await,
            Self::Certificate => certificate(env),
            Self::AntiVirus => antivirus(env),
            Self::Usage | Self::Stats => {
                if let Err(response) = authorize_aggregate(request, env).await? {
                    return Ok(response);
                }
                if matches!(self, Self::Stats) { stats(env).await } else { usage(env).await }
            }
            Self::QueueVideos => json_response(&json!({ "size": 0 })),
            Self::QueueFailed(name) => failed_queue(env, name).await,
            Self::Geo => geo(env).await,
        }
    }
}

/// The reference exposes `usage` to `health.read` and `stats` to `root`, but both
/// of our responses are instance-wide aggregates. A project key holding
/// `health.read` must not read them: only a signed-in console user with an
/// owner, admin or developer console role may. Everything else is denied with
/// the reference scope shape.
async fn authorize_aggregate(request: &Request, env: &Env) -> Result<std::result::Result<(), Response>> {
    let headers = request.headers();
    if headers.get("x-appwrite-key")?.is_some_and(|value| !value.is_empty()) {
        return Ok(Err(Denial::Scope { names: AGGREGATE_SCOPE, role: "applications" }.response()?));
    }
    if headers.get("x-appwrite-jwt")?.is_some_and(|value| !value.is_empty())
        || headers.get("authorization")?.is_some_and(|value| !value.is_empty())
    {
        return Ok(Err(Denial::Scope { names: AGGREGATE_SCOPE, role: "users" }.response()?));
    }

    let database = env.d1("PLATFORM")?;
    let (_, user) = match console_proof(request, &database).await? {
        Ok(proof) => proof,
        Err(Denial::Unauthorized) => {
            return Ok(Err(Denial::Scope { names: AGGREGATE_SCOPE, role: "guests" }.response()?));
        }
        Err(denial) => return Ok(Err(denial.response()?)),
    };
    let allowed = database
        .prepare(
            "SELECT 1 AS allowed FROM platform_memberships m
             WHERE m.project_id='console' AND m.user_id=?1 AND m.confirmed=1
               AND EXISTS (SELECT 1 FROM json_each(m.roles) role
                 WHERE role.value IN ('owner','admin','developer'))",
        )
        .bind_refs([D1Type::Text(&user)].iter())?
        .first::<u8>(Some("allowed"))
        .await?;
    if allowed != Some(1) {
        return Ok(Err(Denial::Scope { names: AGGREGATE_SCOPE, role: "users" }.response()?));
    }
    Ok(Ok(()))
}

async fn database(env: &Env) -> Result<Response> {
    let database = env.d1("PLATFORM")?;
    let started_at = Date::now().as_millis();
    let result =
        database.prepare("SELECT 1 AS ok FROM platform_projects WHERE id = 'console'").first::<u8>(Some("ok")).await?;
    if result != Some(1) {
        return Err(Error::RustError("platform data is unavailable".to_owned()));
    }
    let elapsed = Date::now().as_millis().saturating_sub(started_at);
    json_response(&json!({
        "statuses": [{ "name": "Console.DB (PLATFORM)", "status": "pass", "ping": elapsed }],
        "total": 1
    }))
}

async fn storage(env: &Env, prefix: &str) -> Result<Response> {
    let started_at = Date::now().as_millis();
    for name in BUCKETS {
        probe_bucket(env, name, prefix).await?;
    }
    let elapsed = Date::now().as_millis().saturating_sub(started_at);
    json_response(&json!({ "name": "", "status": "pass", "ping": elapsed }))
}

async fn probe_bucket(env: &Env, name: &str, prefix: &str) -> Result<()> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|error| Error::RustError(error.to_string()))?;
    let key = format!("{prefix}{:032x}", u128::from_be_bytes(random));

    let bucket = env.bucket(name)?;
    let check = async {
        bucket.put(&key, "test".to_owned()).execute().await?;
        let object = bucket
            .get(&key)
            .execute()
            .await?
            .ok_or_else(|| Error::RustError("health probe object is missing".to_owned()))?;
        let body = object.body().ok_or_else(|| Error::RustError("health probe body is missing".to_owned()))?;
        if body.bytes().await? != b"test" {
            return Err(Error::RustError("health probe content differs".to_owned()));
        }
        Ok(())
    }
    .await;
    let cleanup = bucket.delete(&key).await;
    check?;
    cleanup?;
    Ok(())
}

/// Unix seconds from the runtime clock: `worker::Date::now()`, the isolate's
/// wall clock rather than a monotonic timer. This route has a single time
/// source, so `remoteTime` and `localTime` carry the same reading and `diff`
/// is zero by construction; the value is not a clock-drift measurement.
fn time() -> Result<Response> {
    let local = (Date::now().as_millis() / 1_000) as i64;
    json_response(&json!({
        "remoteTime": local,
        "localTime": local,
        "diff": 0,
    }))
}

/// Round-trips a row through the D1-backed list cache, the cache this
/// deployment actually has. The probe key can never collide with a list query
/// hash and the row is deleted immediately; an interrupted probe leaves an
/// expired row that the scheduler prunes.
async fn cache(env: &Env) -> Result<Response> {
    let started_at = Date::now().as_millis();
    if let Err(error) = cache_round_trip(env).await {
        worker::console_error!("Health cache probe failed: {error}");
        return http::error(500, "general_server_error", "Cache failure on: cache");
    }
    let elapsed = Date::now().as_millis().saturating_sub(started_at);
    json_response(&json!({
        "statuses": [{ "name": "Cache", "status": "pass", "ping": elapsed }],
        "total": 1
    }))
}

async fn cache_round_trip(env: &Env) -> Result<()> {
    let database = env.d1("PLATFORM")?;
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(|error| Error::RustError(error.to_string()))?;
    let key = format!("health:cache:{:016x}", u64::from_be_bytes(random));

    let written = database
        .prepare(
            "INSERT INTO platform_list_cache
             (project_id,cache_key,database_id,collection_id,family,kind,privileged,roles,total,expires_at_ms)
             VALUES('console',?1,'','','legacy','total',0,'[]',1,0)
             ON CONFLICT(project_id,cache_key) DO UPDATE SET total=excluded.total
             RETURNING total",
        )
        .bind_refs([D1Type::Text(&key)].iter())?
        .first::<i64>(Some("total"))
        .await?;

    database
        .prepare("DELETE FROM platform_list_cache WHERE project_id='console' AND cache_key=?1")
        .bind_refs([D1Type::Text(&key)].iter())?
        .run()
        .await?;

    if written != Some(1) {
        return Err(Error::RustError("cache probe returned a different value".to_owned()));
    }
    Ok(())
}

/// Realtime fan-out runs in the project's Durable Object. A pulse resolves the
/// binding and the object stub; it delivers nothing when no socket is open.
async fn pubsub(env: &Env) -> Result<Response> {
    let started_at = Date::now().as_millis();
    if let Err(error) = crate::realtime::pulse(env, "console").await {
        worker::console_error!("Health pubsub probe failed: {error}");
        return http::error(500, "general_server_error", "Pubsub failure on: realtime");
    }
    let elapsed = Date::now().as_millis().saturating_sub(started_at);
    json_response(&json!({
        "statuses": [{ "name": "PubSub (realtime)", "status": "pass", "ping": elapsed }],
        "total": 1
    }))
}

/// Reports the validity of the certificate configured for this deployment.
/// `APP_CERTIFICATE_*` (or `_APP_CERTIFICATE_*`) carries the metadata; nothing
/// is dialled, so a domain with no configured certificate gets the reference
/// unreachable-host answer.
fn certificate(env: &Env) -> Result<Response> {
    let subject = setting(env, "CERTIFICATE_SUBJECT").unwrap_or_default();
    let unavailable = || {
        let message = if subject.is_empty() {
            "Failed to connect to host.".to_owned()
        } else {
            format!("Failed to connect to host {subject}.")
        };
        http::error(404, "health_invalid_host", &message)
    };

    let Some(valid_to) = setting(env, "CERTIFICATE_VALID_TO").and_then(|value| value.parse::<i64>().ok()) else {
        return unavailable();
    };
    let now = (Date::now().as_millis() / 1_000) as i64;
    if valid_to < now {
        return http::error(
            404,
            "health_certificate_expired",
            "The SSL certificate for the specified domain has expired and is no longer valid.",
        );
    }

    let name = setting(env, "CERTIFICATE_NAME")
        .unwrap_or_else(|| if subject.is_empty() { String::new() } else { format!("/CN={subject}") });
    let valid_from = setting(env, "CERTIFICATE_VALID_FROM").and_then(|value| value.parse::<i64>().ok()).unwrap_or(0);
    json_response(&json!({
        "name": name,
        "subjectSN": subject,
        "issuerOrganisation": setting(env, "CERTIFICATE_ISSUER").unwrap_or_default(),
        "validFrom": valid_from,
        "validTo": valid_to,
        "signatureTypeSN": setting(env, "CERTIFICATE_SIGNATURE_TYPE").unwrap_or_default(),
    }))
}

/// This deployment has no antivirus service; it reports the reference's
/// disabled shape instead of inventing a scan. Enabled without a service is
/// the reference's "not available" server error.
fn antivirus(env: &Env) -> Result<Response> {
    match setting(env, "STORAGE_ANTIVIRUS").as_deref() {
        None | Some("disabled") => json_response(&json!({ "status": "disabled", "version": "" })),
        Some(_) => http::error(500, "general_server_error", "Antivirus is not available"),
    }
}

/// Usage aggregation runs on D1 in this deployment, so the probe is one
/// aggregate read over the project, user, record and storage tables. The
/// counts are not returned: the reference response model only carries the
/// status entry.
async fn usage(env: &Env) -> Result<Response> {
    let database = env.d1("PLATFORM")?;
    let started_at = Date::now().as_millis();
    let result = database
        .prepare(
            "SELECT
               (SELECT count(*) FROM platform_projects) AS projects,
               (SELECT count(*) FROM platform_users) AS users,
               (SELECT count(*) FROM platform_data_records) AS records,
               (SELECT count(*) FROM platform_storage_files WHERE state='ready') AS files",
        )
        .first::<Counts>(None)
        .await;
    match result {
        Ok(Some(_)) => (),
        Ok(None) => return http::error(500, "general_server_error", "Usage storage is not ready"),
        Err(error) => {
            worker::console_error!("Health usage probe failed: {error}");
            return http::error(500, "general_server_error", &format!("Usage storage failure: {error}"));
        }
    }
    let elapsed = Date::now().as_millis().saturating_sub(started_at);
    json_response(&json!({
        "statuses": [{ "name": "Usage.D1", "status": "pass", "ping": elapsed }],
        "total": 1
    }))
}

#[allow(dead_code)]
#[derive(Deserialize)]
struct Counts {
    projects: i64,
    users: i64,
    records: i64,
    files: i64,
}

#[derive(Deserialize)]
struct Storage {
    used: i64,
    footprint: i64,
    cache_bytes: i64,
}

/// Filesystem and Redis counters do not exist in Workers. `storage.used` is
/// the real payload of ready files, `partitionTotal` the measured D1 payload of
/// the projects, users, records and storage tables, and `partitionFree` is
/// empty because no quota is exposed. Cache memory is the real D1 list-cache
/// payload; the counters the platform does not track fall back to the
/// reference's missing-metric default of 0.
async fn stats(env: &Env) -> Result<Response> {
    let database = env.d1("PLATFORM")?;
    let storage = database
        .prepare(
            "SELECT
               coalesce((SELECT sum(json_extract(response,'$.sizeActual'))
                         FROM platform_storage_files WHERE state='ready'),0) AS used,
               coalesce((SELECT sum(length(id)+length(services)) FROM platform_projects),0)
             + coalesce((SELECT sum(length(coalesce(email,''))+length(account_profile)+length(prefs))
                         FROM platform_users),0)
             + coalesce((SELECT sum(length(response)) FROM platform_data_records),0)
             + coalesce((SELECT sum(length(object_key)+length(response)) FROM platform_storage_files),0)
             + coalesce((SELECT sum(length(response)) FROM platform_storage_buckets),0) AS footprint,
               coalesce((SELECT sum(length(documents)) FROM platform_list_cache),0) AS cache_bytes",
        )
        .first::<Storage>(None)
        .await?
        .unwrap_or(Storage { used: 0, footprint: 0, cache_bytes: 0 });

    json_response(&json!({
        "storage": {
            "used": human(storage.used),
            "partitionTotal": human(storage.footprint),
            "partitionFree": "",
        },
        "cache": {
            "uptime": 0,
            "clients": 0,
            "hits": 0,
            "misses": 0,
            "memory_used": storage.cache_bytes,
            "memory_used_human": human(storage.cache_bytes),
            "memory_used_peak": 0,
            "memory_used_peak_human": 0,
        }
    }))
}

/// Mirrors `Appwrite\Storage\Bytes::human`: decimal units, two decimals, no
/// space before the unit.
fn human(bytes: i64) -> String {
    const UNITS: [&str; 9] = ["B", "kB", "MB", "GB", "TB", "PB", "EB", "ZB", "YB"];
    let bytes = bytes.max(0);
    let factor = ((bytes.to_string().len() - 1) / 3).min(UNITS.len() - 1);
    format!("{:.2}{}", bytes as f64 / 1000_f64.powi(factor as i32), UNITS[factor])
}

/// Only the messaging delivery plans have a failed state in this deployment;
/// every other reference queue is absent and reports zero failed jobs.
async fn failed_queue(env: &Env, name: &str) -> Result<Response> {
    if !QUEUE_NAMES.contains(&name) {
        return http::error(
            400,
            "general_argument_invalid",
            "Invalid `name` param: Value must be one of the supported queue names.",
        );
    }

    let size = if name == "v1-messaging" { failed_messaging(env).await? } else { 0 };
    let threshold = setting(env, "HEALTH_QUEUE_THRESHOLD")
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(QUEUE_THRESHOLD);
    if size >= threshold {
        return http::error(
            503,
            "health_queue_size_exceeded",
            &format!("Queue failed jobs threshold hit. Current value is {size} and threshold is {threshold}."),
        );
    }
    json_response(&json!({ "size": size }))
}

async fn failed_messaging(env: &Env) -> Result<i64> {
    let database = env.d1("PLATFORM")?;
    Ok(database
        .prepare("SELECT count(*) AS size FROM platform_messaging_delivery_plans WHERE phase='failed'")
        .first::<i64>(Some("size"))
        .await?
        .unwrap_or(0))
}

/// Pings the configured geo service, exactly as the reference does. Without an
/// endpoint the route reports the reference's unconfigured error.
async fn geo(env: &Env) -> Result<Response> {
    let Some(endpoint) = setting(env, "GEO_ENDPOINT") else {
        return http::error(500, "general_server_error", "Geo service is not configured");
    };
    let started_at = Date::now().as_millis();

    let mut init = RequestInit::new();
    init.with_method(Method::Get).with_redirect(RequestRedirect::Follow);
    let request = match Request::new_with_init(format!("{}/health", endpoint.trim_end_matches('/')).as_str(), &init) {
        Ok(request) => request,
        Err(error) => {
            return http::error(500, "general_server_error", &format!("Geo service is unreachable: {error}"));
        }
    };
    let signal: AbortSignal = web_sys::AbortSignal::timeout_with_u32(3_000).into();
    let response = match Fetch::Request(request).send_with_signal(&signal).await {
        Ok(response) => response,
        Err(error) => {
            return http::error(500, "general_server_error", &format!("Geo service is unreachable: {error}"));
        }
    };
    if response.status_code() != 200 {
        return http::error(
            500,
            "general_server_error",
            &format!("Geo service returned status {}", response.status_code()),
        );
    }
    let elapsed = Date::now().as_millis().saturating_sub(started_at);
    json_response(&json!({ "name": "geo", "status": "pass", "ping": elapsed }))
}

/// Reads a deployment setting under the Worker (`APP_*`) or reference
/// (`_APP_*`) prefix.
fn setting(env: &Env, name: &str) -> Option<String> {
    [format!("APP_{name}"), format!("_APP_{name}")]
        .into_iter()
        .find_map(|key| env.var(&key).ok().map(|value| value.to_string()))
        .filter(|value| !value.is_empty())
}
