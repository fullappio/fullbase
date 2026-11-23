use serde::{Deserialize, Serialize};

const MAX_AGE: u64 = 86400 * 365 * 10;
const CLOCK_TOLERANCE: u64 = 10;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Claims<'a> {
    #[serde(borrow)]
    pub token_id: &'a str,
    pub resource_id: &'a str,
    pub resource_internal_id: &'a str,
    pub resource_type: &'a str,
    pub project: Option<&'a str>,
    pub iat: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exp: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nbf: Option<i64>,
}

pub(super) fn validate(payload: &[u8], now: u64) -> Option<()> {
    let claims = serde_json::from_slice::<Claims<'_>>(payload).ok()?;
    (now < claims.iat.saturating_add(MAX_AGE - CLOCK_TOLERANCE)
        && claims.exp.is_none_or(|exp| now < exp.saturating_add(CLOCK_TOLERANCE))
        && claims.nbf.is_none_or(|nbf| (now as i64) > nbf.saturating_sub(CLOCK_TOLERANCE as i64)))
    .then_some(())
}
