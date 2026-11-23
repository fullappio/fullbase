use serde_json::json;
use worker::{Date, Env, Error, Response, Result};

use crate::http::{API_VERSION, json_response};

#[derive(Clone, Copy)]
pub enum Route {
    Version,
    Http,
    Database,
    Storage,
}

impl Route {
    pub fn lookup(path: &str) -> Option<Self> {
        match path {
            "/v1/health/version" => Some(Self::Version),
            "/v1/health" => Some(Self::Http),
            "/v1/health/db" => Some(Self::Database),
            "/v1/health/storage" => Some(Self::Storage),
            _ => None,
        }
    }

    pub async fn respond(self, env: &Env) -> Result<Response> {
        match self {
            Self::Version => json_response(&json!({ "version": API_VERSION })),
            Self::Http => json_response(&json!({ "name": "http", "status": "pass", "ping": 0 })),
            Self::Database => database(env).await,
            Self::Storage => storage(env).await,
        }
    }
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

async fn storage(env: &Env) -> Result<Response> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|error| Error::RustError(error.to_string()))?;
    let key = format!(".fullboard/health/{:032x}", u128::from_be_bytes(random));

    let started_at = Date::now().as_millis();
    for name in ["FILES", "FUNCTIONS", "SITES", "BUILDS"] {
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
    }
    let elapsed = Date::now().as_millis().saturating_sub(started_at);
    json_response(&json!({ "name": "", "status": "pass", "ping": elapsed }))
}
