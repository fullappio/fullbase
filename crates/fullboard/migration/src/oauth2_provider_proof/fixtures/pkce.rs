use serde_json::json;

use super::{Case, SECRET, Step};

pub(super) const LINE_ID_TOKEN: &str = "synthetic-line-id-token";

pub(super) fn profiles(case: &Case, client: &str, access: &str, id: &str, name: &str, email: &str) -> Vec<Step> {
    let verified = case.verifies_email();
    let oidc = || json!({"sub":id,"name":name,"email":email,"email_verified":verified,"picture":"https://example.test/avatar"});
    vec![match case.name {
        "appwrite" => Step::bearer("/cloud.appwrite.io/v1/oauth2/console/userinfo", access, oidc()),
        "bird" => {
            let mut unavailable = Step::bearer("/platform.bird.com/v1/workspace", access, json!({"error":"scope"}));
            unavailable.status = 403;
            unavailable
        }
        "cloudflare" => Step::bearer(
            "/api.cloudflare.com/client/v4/user",
            access,
            json!({
                "success":true,"result":{"id":id,"first_name":"Fixture","last_name":"cloudflare","email":email}
            }),
        ),
        "etsy" => {
            let mut user = Step::bearer(
                "/api.etsy.com/v3/application/users/42",
                access,
                json!({"login_name":name,"primary_email":email,"image_url_75x75":"https://example.test/etsy"}),
            );
            user.headers.push(("x-api-key", format!("{client}:{SECRET}")));
            user
        }
        "kick" => Step::bearer(
            "/api.kick.com/public/v1/users",
            access,
            json!({"data":[{"user_id":id,"name":name,"email":email}]}),
        ),
        "line" => {
            let mut verify = Step::new(
                "POST",
                "/api.line.me/oauth2/v2.1/verify",
                json!({"sub":id,"name":name,"email":email,"aud":client,"picture":"https://example.test/line"}),
            );
            verify.headers.push(("content-type", "application/x-www-form-urlencoded".into()));
            verify.form.extend([("id_token".into(), LINE_ID_TOKEN.into()), ("client_id".into(), client.into())]);
            verify
        }
        "linear" => {
            let mut viewer = Step::new(
                "POST",
                "/api.linear.app/graphql",
                json!({"data":{"viewer":{"id":id,"name":name,"email":email}}}),
            );
            viewer
                .headers
                .extend([("authorization", format!("Bearer {access}")), ("content-type", "application/json".into())]);
            viewer.json = Some(json!({"query":"{ viewer { id name email avatarUrl } }"}));
            viewer
        }
        "railway" => Step::bearer("/backboard.railway.com/oauth/me", access, oidc()),
        "resend" => return Vec::new(),
        "roblox" => Step::bearer(
            "/apis.roblox.com/oauth/v1/userinfo",
            access,
            json!({"sub":id,"nickname":name,"email":"ignored@example.test"}),
        ),
        "vercel" => Step::bearer("/api.vercel.com/login/oauth/userinfo", access, oidc()),
        "vk" => {
            let mut user = Step::new(
                "POST",
                "/id.vk.ru/oauth2/user_info",
                json!({"user":{"user_id":id,"first_name":"Fixture","last_name":"vk","email":email}}),
            );
            user.headers.push(("content-type", "application/x-www-form-urlencoded".into()));
            user.form.extend([("client_id".into(), client.into()), ("access_token".into(), access.into())]);
            user
        }
        "x" => {
            let mut user = Step::bearer(
                "/api.x.com/2/users/me",
                access,
                json!({"data":{"id":id,"name":name,"confirmed_email":email}}),
            );
            user.query.insert("user.fields".into(), "confirmed_email,profile_image_url".into());
            user
        }
        _ => unreachable!("PKCE fixture case without profile"),
    }]
}
