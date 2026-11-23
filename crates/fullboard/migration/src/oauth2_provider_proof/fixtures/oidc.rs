use serde_json::json;

use super::{Case, SECRET, Step};

pub(in crate::oauth2_provider_proof) const DISCOVERY: &str = "oidc_discovery";
pub(in crate::oauth2_provider_proof) const DISCOVERY_AUTHORITY: &str = "discovery.issuer.example.test";
pub(super) const EXPLICIT_TOKEN: &str = "/explicit.issuer.example.test/token";
pub(super) const DISCOVERED_TOKEN: &str = "/discovery.issuer.example.test/v1/token";

pub(in crate::oauth2_provider_proof) fn metadata(changed: bool) -> Step {
    let prefix = if changed { "v2" } else { "v1" };
    let origin = format!("https://{DISCOVERY_AUTHORITY}");
    let mut step = Step::new(
        "GET",
        "/discovery.issuer.example.test/.well-known/openid-configuration",
        json!({
            "issuer":origin,
            "authorization_endpoint":format!("{origin}/{prefix}/authorize"),
            "token_endpoint":format!("{origin}/{prefix}/token"),
            "userinfo_endpoint":format!("{origin}/{prefix}/userinfo"),
        }),
    );
    step.headers.push(("accept", "application/json".into()));
    step
}

pub(super) fn profile(case: &Case, access: &str) -> Step {
    let path = if case.name == DISCOVERY {
        "/discovery.issuer.example.test/overrides/userinfo"
    } else {
        "/explicit.issuer.example.test/userinfo"
    };
    Step::bearer(
        path,
        access,
        json!({
            "sub":case.subject(),"name":case.display_name(),"email":case.email(),"email_verified":true,
        }),
    )
}

pub(super) fn token_fields(case: &Case, step: &mut Step) {
    if case.name == "oidc" {
        step.query.insert("realm".into(), "explicit".into());
        step.form.insert("client_secret".into(), String::new());
    }
}

pub(super) fn renewal(case: &Case, mut exchange: Step) -> Vec<Step> {
    exchange.form.extend([("client_id".into(), case.client()), ("client_secret".into(), SECRET.into())]);
    token_fields(case, &mut exchange);
    vec![exchange]
}

pub(in crate::oauth2_provider_proof) fn imported_renewal(previous: &str, access: &str, refresh: &str) -> Step {
    let mut step =
        Step::new("POST", EXPLICIT_TOKEN, json!({ "access_token":access, "refresh_token":refresh, "expires_in":300 }));
    step.headers.push(("content-type", "application/x-www-form-urlencoded".into()));
    step.query.insert("realm".into(), "explicit".into());
    step.form.extend([
        ("client_id".into(), "fixture-oidc-client".into()),
        ("client_secret".into(), String::new()),
        ("grant_type".into(), "refresh_token".into()),
        ("refresh_token".into(), previous.into()),
    ]);
    step
}
