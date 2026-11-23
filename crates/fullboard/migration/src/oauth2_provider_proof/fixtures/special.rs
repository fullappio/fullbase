use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};

use super::{Case, SECRET, Step};

const INSTAGRAM_SHORT: &str = "instagram-short-token";
const ROTATED_ACCESS: &str = "rotated-access";

pub(super) fn token_response(case: &Case, mut token: Value) -> Value {
    match case.name {
        "instagram" => json!({"data":[{"access_token":INSTAGRAM_SHORT,"user_id":774}]}),
        "stripe" => {
            token["stripe_user_id"] = json!(case.subject());
            token
        }
        "workos" => {
            token["user"] = workos_user(case, "https://example.test/workos-start");
            token
        }
        "zoho" => {
            token["id_token"] = json!(zoho_token(case, "https://example.test/zoho-start"));
            token
        }
        _ => token,
    }
}

pub(super) fn profile_steps(case: &Case, access: &str) -> Option<Vec<Step>> {
    let id = case.subject();
    let email = case.email();
    let name = case.display_name();
    Some(match case.name {
        "instagram" => {
            let mut exchange = Step::new(
                "GET",
                "/graph.instagram.com/access_token",
                json!({"access_token":access,"expires_in":5184000}),
            );
            exchange.query.extend([
                ("grant_type".into(), "ig_exchange_token".into()),
                ("client_secret".into(), SECRET.into()),
                ("access_token".into(), INSTAGRAM_SHORT.into()),
            ]);
            vec![exchange, instagram_profile(access, "https://example.test/instagram-start")]
        }
        "kakao" => vec![Step::bearer(
            "/kapi.kakao.com/v2/user/me",
            access,
            json!({"id":775,"kakao_account":{"email":email,"is_email_valid":true,"is_email_verified":true,
                "profile":{"nickname":name,"profile_image_url":"https://example.test/kakao"}}}),
        )],
        "paypal" | "paypalSandbox" => {
            let path = if case.name == "paypalSandbox" {
                "/api.sandbox.paypal.com/v1/identity/oauth2/userinfo"
            } else {
                "/api.paypal.com/v1/identity/oauth2/userinfo"
            };
            let mut step = Step::bearer(
                path,
                access,
                json!({"payer_id":id,"name":name,"verified_account":true,"emails":[
                    {"primary":false,"value":"secondary@oauth-wire.example.test"},
                    {"primary":true,"value":email}
                ]}),
            );
            step.query.insert("schema".into(), "paypalv1.1".into());
            step.headers.push(("content-type", "application/json".into()));
            vec![step]
        }
        "salesforce" => {
            let mut step = Step::new(
                "GET",
                "/login.salesforce.com/services/oauth2/userinfo",
                json!({"user_id":id,"name":name,"email":email,"email_verified":true}),
            );
            step.query.insert("access_token".into(), access.into());
            vec![step]
        }
        "stripe" => vec![Step::bearer(
            "/api.stripe.com/v1/accounts/acct_Synthetic",
            access,
            json!({"id":id,"name":name,"email":email}),
        )],
        "tiktok" => {
            let mut step = Step::bearer(
                "/open.tiktokapis.com/v2/user/info/",
                access,
                json!({"data":{"user":{"open_id":id,"display_name":name,"avatar_url":"https://example.test/tiktok"}}}),
            );
            step.query.insert("fields".into(), "open_id,union_id,display_name,avatar_url".into());
            vec![step]
        }
        "tradeshift" | "tradeshiftBox" => {
            let path = if case.name == "tradeshiftBox" {
                "/api-sandbox.tradeshift.com/tradeshift/rest/external/account/info/user"
            } else {
                "/api.tradeshift.com/tradeshift/rest/external/account/info/user"
            };
            let mut user = Step::bearer(
                path,
                access,
                json!({"Id":id,"Username":email,"FirstName":"Fixture","LastName":case.name}),
            );
            user.headers.push(("content-type", "application/json".into()));
            vec![user]
        }
        "vipps" | "vippsSandbox" => {
            let path = if case.name == "vippsSandbox" {
                "/apitest.vipps.no/vipps-userinfo-api/userinfo"
            } else {
                "/api.vipps.no/vipps-userinfo-api/userinfo"
            };
            vec![Step::bearer(path, access, json!({"sub":id,"name":name,"email":email,"email_verified":true}))]
        }
        "auth0" => {
            vec![oidc_profile(case, "/auth0.issuer.example.test/userinfo", access, "https://example.test/auth0-start")]
        }
        "authentik" => vec![oidc_profile(
            case,
            "/authentik.issuer.example.test/application/o/userinfo/",
            access,
            "https://example.test/authentik-start",
        )],
        "fusionauth" => vec![oidc_profile(
            case,
            "/fusionauth.issuer.example.test/sso/oauth2/userinfo",
            access,
            "https://example.test/fusionauth-start",
        )],
        "keycloak" => vec![oidc_profile(
            case,
            "/keycloak.issuer.example.test/realms/my%20realm/protocol/openid-connect/userinfo",
            access,
            "https://example.test/keycloak-start",
        )],
        "okta" => vec![oidc_profile(
            case,
            "/okta.issuer.example.test/oauth2/fixture/v1/userinfo",
            access,
            "https://example.test/okta-start",
        )],
        "gitlab_custom" => vec![oidc_profile(
            case,
            "/gitlab.issuer.example.test/code/oauth/userinfo",
            access,
            "https://example.test/gitlab_custom-start",
        )],
        "workos" | "zoho" => Vec::new(),
        "yammer" => vec![Step::bearer(
            "/www.yammer.com/api/v1/users/current.json",
            access,
            json!({"id":id,"full_name":name,"email":email,"mugshot_url":"https://example.test/yammer"}),
        )],
        _ => return None,
    })
}

pub(super) fn renewal_steps(case: &Case, mut exchange: Step) -> Vec<Step> {
    match case.name {
        "instagram" => {
            let mut renewal = Step::new(
                "GET",
                "/graph.instagram.com/refresh_access_token",
                json!({"access_token":ROTATED_ACCESS,"expires_in":5184000}),
            );
            renewal
                .query
                .extend([("grant_type".into(), "ig_refresh_token".into()), ("access_token".into(), case.refresh())]);
            vec![renewal, instagram_profile(ROTATED_ACCESS, "https://example.test/instagram-renewed")]
        }
        "auth0" => {
            exchange.form.extend([("client_id".into(), case.client()), ("client_secret".into(), SECRET.into())]);
            vec![
                exchange,
                oidc_profile(
                    case,
                    "/auth0.issuer.example.test/userinfo",
                    ROTATED_ACCESS,
                    "https://example.test/auth0-renewed",
                ),
            ]
        }
        "workos" | "zoho" => {
            exchange.form.extend([("client_id".into(), case.client()), ("client_secret".into(), SECRET.into())]);
            if case.name == "workos" {
                exchange.response["user"] = workos_user(case, "https://example.test/workos-renewed");
            } else {
                exchange.response["id_token"] = json!(zoho_token(case, "https://example.test/zoho-renewed"));
            }
            vec![exchange]
        }
        _ => unreachable!("special OAuth2 renewal must have a fixture"),
    }
}

fn oidc_profile(case: &Case, path: &'static str, access: &str, photo: &str) -> Step {
    Step::bearer(
        path,
        access,
        json!({
            "sub":case.subject(),"name":case.display_name(),"email":case.email(),"email_verified":true,"picture":photo,
        }),
    )
}

fn instagram_profile(access: &str, photo: &str) -> Step {
    let mut step = Step::new(
        "GET",
        "/graph.instagram.com/me",
        json!({"user_id":774,"username":"Fixture instagram","profile_picture_url":photo}),
    );
    step.query.extend([
        ("fields".into(), "user_id,username,name,profile_picture_url".into()),
        ("access_token".into(), access.into()),
    ]);
    step
}

fn workos_user(case: &Case, photo: &str) -> Value {
    json!({
        "id":case.subject(),"first_name":"Fixture","last_name":"workos","email":case.email(),
        "email_verified":true,"profile_picture_url":photo,
    })
}

fn zoho_token(case: &Case, photo: &str) -> String {
    let claims = json!({
        "sub":case.subject(),"name":case.display_name(),"email":case.email(),"email_verified":true,"picture":photo,
    });
    format!("fixture.{}.fixture", URL_SAFE_NO_PAD.encode(claims.to_string()))
}
