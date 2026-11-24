use hmac::{Hmac, KeyInit, Mac};
use sha2_11::Sha256;
use worker::{Env, Request, Response, Result};

use crate::{http, origin};

const MAX_EVENT_BYTES: usize = 1_048_576;
const PLACEHOLDER: &str = "your-secret-key";

/// `POST /v1/jobs/event` ingests an open-runtimes jobs-service CloudEvent.
///
/// The reference verifies the HMAC of the raw payload and hands the event to
/// its jobs worker. The Worker build pipeline is native, so no jobs-service
/// callbacks complete a build here; a signed event is acknowledged with the
/// same 204 and an unsigned or unconfigured callback fails closed.
pub(super) async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    let secret = origin::variable(env, "_APP_JOBS_SECRET").unwrap_or_default();
    let signature = request.headers().get("x-signature-256")?.unwrap_or_default();
    if secret.is_empty() || secret == PLACEHOLDER || signature.is_empty() {
        return unauthorized();
    }
    let body = request.clone_mut()?.bytes().await?;
    if body.len() > MAX_EVENT_BYTES {
        return http::error(400, "general_argument_invalid", "The job event is too large.");
    }
    let Some(expected) = signature.strip_prefix("sha256=") else { return unauthorized() };
    let mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
        .map_err(|_| worker::Error::RustError("invalid jobs secret".into()))?;
    let mut mac = mac;
    mac.update(&body);
    let actual = mac.finalize().into_bytes().iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    if !constant_time_eq(expected.as_bytes(), actual.as_bytes()) {
        return unauthorized();
    }
    Ok(Response::empty()?.with_status(204))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter().zip(right).fold(0_u8, |difference, (left, right)| difference | (left ^ right)) == 0
}

fn unauthorized() -> Result<Response> {
    http::error(401, "user_unauthorized", "Invalid jobs signature.")
}
