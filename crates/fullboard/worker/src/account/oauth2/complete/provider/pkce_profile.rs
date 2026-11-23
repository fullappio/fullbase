use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use worker::{Method, RequestInit, Url, url::form_urlencoded};

use super::{
    Code, Failure, Transport, identifier, provider_headers, provider_json, unavailable, user_info, user_info_with,
};

pub(super) async fn read(code: &Code<'_>, token: &Value, access: &str) -> Result<Value, Failure> {
    profile(code.transport, code.provider, code.app_id, code.secret, token, access).await
}

pub(super) async fn profile(
    transport: &Transport,
    provider: &str,
    client: &str,
    secret: &str,
    token: &Value,
    access: &str,
) -> Result<Value, Failure> {
    match provider {
        "appwrite" => {
            let mut claims = oidc(transport, "https://cloud.appwrite.io/v1/oauth2/console/userinfo", access).await?;
            claims["picture"] = Value::Null;
            Ok(claims)
        }
        "bird" => {
            let workspace = user_info(transport, "https://platform.bird.com/v1/workspace", "Bearer", access)
                .await
                .unwrap_or_default();
            let id = if token["workspace_id"].is_null() { &workspace["id"] } else { &token["workspace_id"] };
            Ok(claims(id, &workspace["name"], &Value::Null, &Value::Null, false))
        }
        "cloudflare" => {
            let data = user_info(transport, "https://api.cloudflare.com/client/v4/user", "Bearer", access).await?;
            let user = &data["result"];
            if data["success"] != true || !user.is_object() {
                return Err(Failure::Rejected("Cloudflare did not return valid user information"));
            }
            Ok(claims(&user["id"], &json!(full_name(user)), &user["email"], &Value::Null, false))
        }
        "etsy" => {
            let id = access
                .split('.')
                .next()
                .filter(|value| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
                .ok_or(Failure::MissingSubject)?;
            let mut url = Url::parse("https://api.etsy.com/v3/application/users/").expect("Etsy profile endpoint");
            url.path_segments_mut().expect("Etsy HTTP endpoint").pop_if_empty().push(id);
            let key = format!("{client}:{secret}");
            let user = user_info_with(transport, url.as_str(), "Bearer", access, &[("x-api-key", &key)]).await?;
            Ok(claims(&json!(id), &user["login_name"], &user["primary_email"], &user["image_url_75x75"], false))
        }
        "kick" => {
            let data = user_info(transport, "https://api.kick.com/public/v1/users", "Bearer", access).await?;
            let user = &data["data"][0];
            Ok(claims(&user["user_id"], &user["name"], &user["email"], &user["profile_picture"], false))
        }
        "line" => {
            let id = token["id_token"]
                .as_str()
                .filter(|value| !value.is_empty() && value.len() <= 8192)
                .ok_or(Failure::MissingSubject)?;
            let user =
                post(transport, "https://api.line.me/oauth2/v2.1/verify", &[("id_token", id), ("client_id", client)])
                    .await?;
            if !user["aud"].is_null() && user["aud"] != client {
                return Err(Failure::Rejected("LINE returned an identity for another client"));
            }
            Ok(claims(&user["sub"], &user["name"], &user["email"], &user["picture"], false))
        }
        "linear" => {
            let headers = provider_headers()?;
            header(&headers, "Authorization", &format!("Bearer {access}"))?;
            header(&headers, "Content-Type", "application/json")?;
            let body = json!({"query":"{ viewer { id name email avatarUrl } }"}).to_string();
            let mut init = RequestInit::new();
            init.with_method(Method::Post).with_headers(headers).with_body(Some(body.into()));
            let data = provider_json(transport, "https://api.linear.app/graphql", init).await?;
            let user = &data["data"]["viewer"];
            Ok(claims(&user["id"], &user["name"], &user["email"], &user["avatarUrl"], false))
        }
        "railway" => oidc(transport, "https://backboard.railway.com/oauth/me", access).await,
        "resend" => {
            // This is the token returned by the pinned token endpoint after code exchange.
            let payload = access
                .split('.')
                .nth(1)
                .and_then(|data| URL_SAFE_NO_PAD.decode(data).ok())
                .ok_or(Failure::MissingSubject)?;
            let data: Value = serde_json::from_slice(&payload).map_err(|_| Failure::MissingSubject)?;
            Ok(claims(&data["sub"], &Value::Null, &Value::Null, &Value::Null, false))
        }
        "roblox" => {
            let user = user_info(transport, "https://apis.roblox.com/oauth/v1/userinfo", "Bearer", access).await?;
            let name = if user["nickname"].is_null() { &user["name"] } else { &user["nickname"] };
            Ok(claims(&user["sub"], name, &Value::Null, &user["picture"], false))
        }
        "vercel" => oidc(transport, "https://api.vercel.com/login/oauth/userinfo", access).await,
        "vk" => {
            let data = post(
                transport,
                "https://id.vk.ru/oauth2/user_info",
                &[("client_id", client), ("access_token", access)],
            )
            .await?;
            let user = &data["user"];
            Ok(claims(&user["user_id"], &json!(full_name(user)), &user["email"], &user["avatar"], false))
        }
        "x" => {
            let data = user_info(
                transport,
                "https://api.x.com/2/users/me?user.fields=confirmed_email,profile_image_url",
                "Bearer",
                access,
            )
            .await?;
            let user = &data["data"];
            let email = &user["confirmed_email"];
            Ok(claims(
                &user["id"],
                &user["name"],
                email,
                &user["profile_image_url"],
                email.as_str().is_some_and(|value| !value.is_empty()),
            ))
        }
        _ => Err(Failure::Unsupported),
    }
}

fn claims(id: &Value, name: &Value, email: &Value, picture: &Value, verified: bool) -> Value {
    json!({"sub":identifier(id),"name":name,"email":email,"picture":picture,"email_verified":verified})
}

async fn oidc(transport: &Transport, endpoint: &str, access: &str) -> Result<Value, Failure> {
    let user = user_info(transport, endpoint, "Bearer", access).await?;
    Ok(claims(&user["sub"], &user["name"], &user["email"], &user["picture"], user["email_verified"] == true))
}

fn full_name(user: &Value) -> String {
    let first = user["first_name"].as_str().unwrap_or_default();
    let last = user["last_name"].as_str().unwrap_or_default();
    format!("{first} {last}").trim().to_owned()
}

async fn post(transport: &Transport, endpoint: &str, params: &[(&str, &str)]) -> Result<Value, Failure> {
    let headers = provider_headers()?;
    header(&headers, "Content-Type", "application/x-www-form-urlencoded")?;
    let encoded = form_urlencoded::Serializer::new(String::new()).extend_pairs(params.iter().copied()).finish();
    let mut init = RequestInit::new();
    init.with_method(Method::Post).with_headers(headers).with_body(Some(encoded.into()));
    provider_json(transport, endpoint, init).await
}

fn header(headers: &worker::Headers, key: &str, value: &str) -> Result<(), Failure> {
    headers.set(key, value).map_err(|_| unavailable())
}
