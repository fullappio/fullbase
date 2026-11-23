use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde_json::{Value, json};
use worker::{Method, RequestInit, Url};

use crate::account::oauth2::{configured::Endpoints, form_component, html_entities};

use super::{Failure, Transport, identifier, provider_headers, provider_json, unavailable, user_info, user_info_with};

pub(super) async fn profile(
    transport: &Transport,
    provider: &str,
    client: &str,
    secret: &str,
    access: &str,
) -> Result<Value, Failure> {
    match provider {
        "amazon" => {
            let user =
                query_profile(transport, "https://api.amazon.com/user/profile", &[("access_token", access)]).await?;
            Ok(claims(&user["user_id"], &user["name"], &user["email"], &Value::Null))
        }
        "atlassian" => {
            let user = user_info(transport, "https://api.atlassian.com/me", "Bearer", access).await?;
            Ok(attested(&user["account_id"], &user["name"], &user["email"], &user["picture"], &user["email_verified"]))
        }
        "dropbox" => {
            let headers = provider_headers()?;
            headers.set("Authorization", &format!("Bearer {access}")).map_err(|_| unavailable())?;
            let mut init = RequestInit::new();
            init.with_method(Method::Post).with_headers(headers);
            let user = provider_json(transport, "https://api.dropboxapi.com/2/users/get_current_account", init).await?;
            Ok(attested(
                &user["account_id"],
                &user["name"]["display_name"],
                &user["email"],
                &user["profile_photo_url"],
                &user["email_verified"],
            ))
        }
        "figma" => {
            let user = user_info(transport, "https://api.figma.com/v1/me", "Bearer", access).await?;
            Ok(claims(&user["id"], &user["handle"], &user["email"], &user["img_url"]))
        }
        "notion" => {
            let profile = user_info_with(
                transport,
                "https://api.notion.com/v1/users/me",
                "Bearer",
                access,
                &[("Notion-Version", "2021-08-16")],
            )
            .await?;
            let user = &profile["bot"]["owner"]["user"];
            Ok(claims(&user["id"], &user["name"], &user["person"]["email"], &user["avatar_url"]))
        }
        "patreon" => {
            let profile=user_info(transport,"https://www.patreon.com/api/oauth2/v2/identity?fields%5Buser%5D=full_name%2Cemail%2Cimage_url%2Cis_email_verified","Bearer",access).await?;
            let user = &profile["data"]["attributes"];
            Ok(attested(
                &profile["data"]["id"],
                &user["full_name"],
                &user["email"],
                &user["image_url"],
                &user["is_email_verified"],
            ))
        }
        "bitbucket" => bitbucket(transport, access).await,
        "box" => {
            let profile = user_info(transport, "https://api.box.com/2.0/users/me", "Bearer", access).await?;
            Ok(claims(&profile["id"], &profile["name"], &profile["login"], &profile["avatar_url"]))
        }
        "facebook" => {
            let user = query_profile(
                transport,
                "https://graph.facebook.com/v2.8/me",
                &[("fields", "email,name,picture"), ("access_token", access)],
            )
            .await?;
            Ok(claims(&user["id"], &user["name"], &user["email"], &user["picture"]["data"]["url"]))
        }
        "huggingface" => {
            let user = user_info(transport, "https://huggingface.co/oauth/userinfo", "Bearer", access).await?;
            if !user.is_object() || !user["error"].is_null() {
                return Err(unavailable());
            }
            Ok(attested(&user["sub"], &user["name"], &user["email"], &user["picture"], &user["email_verified"]))
        }
        "naver" => {
            let envelope = user_info(transport, "https://openapi.naver.com/v1/nid/me", "Bearer", access).await?;
            let user = &envelope["response"];
            if !user.is_object() {
                return Err(unavailable());
            }
            let name = user["name"].as_str().or_else(|| user["nickname"].as_str());
            Ok(claims(&user["id"], &json!(name), &user["email"], &user["profile_image"]))
        }
        "strava" => {
            let user = user_info(transport, "https://www.strava.com/api/v3/athlete", "Bearer", access).await?;
            let name = profile_name(&user, "firstname", "lastname");
            let picture = user["profile"].as_str().filter(|url| url.starts_with("https://"));
            Ok(claims(&user["id"], &json!(name.trim()), &Value::Null, &json!(picture)))
        }
        "wordpress" => {
            let user = user_info(transport, "https://public-api.wordpress.com/rest/v1/me", "Bearer", access).await?;
            let email = if user["verified"] == true { &user["email"] } else { &Value::Null };
            Ok(attested(&user["ID"], &user["username"], email, &user["avatar_URL"], &user["email_verified"]))
        }
        "zoom" => {
            let user = user_info(transport, "https://api.zoom.us/v2/users/me", "Bearer", access).await?;
            let name = profile_name(&user, "first_name", "last_name");
            let verified = json!(user["verified"].as_i64() == Some(1));
            Ok(attested(&user["id"], &json!(name), &user["email"], &user["pic_url"], &verified))
        }
        "autodesk" => {
            let user = user_info(
                transport,
                "https://developer.api.autodesk.com/userprofile/v1/users/@me",
                "Bearer",
                &form_component(access),
            )
            .await?;
            let picture = [
                "sizeX360", "sizeX240", "sizeX176", "sizeX160", "sizeX120", "sizeX80", "sizeX58", "sizeX50", "sizeX40",
                "sizeX20",
            ]
            .into_iter()
            .find_map(|size| user["profileImages"][size].as_str());
            Ok(attested(&user["userId"], &user["userName"], &user["emailId"], &json!(picture), &user["emailVerified"]))
        }
        "bitly" => {
            let user =
                user_info(transport, "https://api-ssl.bitly.com/v4/user", "Bearer", &form_component(access)).await?;
            let email = user["emails"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|row| row["is_verified"] == true)
                .and_then(|row| row["email"].as_str());
            Ok(attested(&user["login"], &user["name"], &json!(email), &Value::Null, &json!(email.is_some())))
        }
        "dailymotion" => {
            let user = user_info(
                transport,
                "https://api.dailymotion.com/user/me?fields=email,id,fullname,verified,avatar_720_url",
                "Bearer",
                &form_component(access),
            )
            .await?;
            Ok(attested(&user["id"], &user["fullname"], &user["email"], &user["avatar_720_url"], &user["verified"]))
        }
        "disqus" => {
            let envelope = query_profile(
                transport,
                "https://disqus.com/api/3.0/users/details.json",
                &[("access_token", access), ("api_key", client), ("api_secret", secret)],
            )
            .await?;
            let user = &envelope["response"];
            Ok(claims(&user["id"], &user["name"], &user["email"], &user["avatar"]["permalink"]))
        }
        "netlify" => {
            let user =
                user_info(transport, "https://api.netlify.com/api/v1/user", "Bearer", &form_component(access)).await?;
            Ok(claims(&user["id"], &user["full_name"], &user["email"], &user["avatar_url"]))
        }
        "podio" => {
            let token = form_component(access);
            let user = user_info(transport, "https://api.podio.com/user", "Bearer", &token).await?;
            let profile = user_info(transport, "https://api.podio.com/user/profile", "Bearer", &token).await?;
            let main = &user["mail"];
            let verified = main.as_str().is_some_and(|email| {
                !email.is_empty()
                    && user["mails"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|row| row["mail"] == email)
                        .is_some_and(|row| row["verified"] == true)
            });
            Ok(attested(&user["user_id"], &profile["name"], main, &Value::Null, &json!(verified)))
        }
        "webflow" => {
            let user = user_info(transport, "https://api.webflow.com/v2/token/authorized_by", "Bearer", access).await?;
            let name = profile_name(&user, "firstName", "lastName");
            Ok(claims(&user["id"], &json!(name.trim()), &user["email"], &Value::Null))
        }
        "yahoo" => {
            let user = user_info(
                transport,
                "https://api.login.yahoo.com/openid/v1/userinfo",
                "Bearer",
                &form_component(access),
            )
            .await?;
            Ok(attested(&user["sub"], &user["name"], &user["email"], &user["picture"], &user["email_verified"]))
        }
        "yandex" => {
            let user = query_profile(
                transport,
                "https://login.yandex.ru/info",
                &[("format", "json"), ("oauth_token", access)],
            )
            .await?;
            let id = user["default_avatar_id"].as_str().unwrap_or_default();
            let picture = (user["is_avatar_empty"] != true && !id.is_empty())
                .then(|| format!("https://avatars.yandex.net/get-yapic/{id}/islands-200"));
            Ok(claims(&user["id"], &user["display_name"], &user["default_email"], &json!(picture)))
        }
        "instagram" => {
            let user = query_profile(
                transport,
                "https://graph.instagram.com/me",
                &[("fields", "user_id,username,name,profile_picture_url"), ("access_token", access)],
            )
            .await?;
            let name = user["name"].as_str().or_else(|| user["username"].as_str());
            Ok(claims(&user["user_id"], &json!(name), &Value::Null, &user["profile_picture_url"]))
        }
        "kakao" => {
            let user = user_info(transport, "https://kapi.kakao.com/v2/user/me", "Bearer", access).await?;
            let account = &user["kakao_account"];
            let verified = account["is_email_valid"] == true && account["is_email_verified"] == true;
            Ok(attested(
                &user["id"],
                &account["profile"]["nickname"],
                &account["email"],
                &account["profile"]["profile_image_url"],
                &json!(verified),
            ))
        }
        "paypal" | "paypalSandbox" => {
            let endpoint = if provider == "paypalSandbox" {
                "https://api.sandbox.paypal.com/v1/identity/oauth2/userinfo?schema=paypalv1.1"
            } else {
                "https://api.paypal.com/v1/identity/oauth2/userinfo?schema=paypalv1.1"
            };
            let user = user_info_with(
                transport,
                endpoint,
                "Bearer",
                &form_component(access),
                &[("Content-Type", "application/json")],
            )
            .await?;
            let email = user["emails"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|row| row["primary"] == true)
                .and_then(|row| row["value"].as_str());
            Ok(attested(&user["payer_id"], &user["name"], &json!(email), &user["picture"], &user["verified_account"]))
        }
        "salesforce" => {
            let user = query_profile(
                transport,
                "https://login.salesforce.com/services/oauth2/userinfo",
                &[("access_token", access)],
            )
            .await?;
            Ok(attested(&user["user_id"], &user["name"], &user["email"], &user["picture"], &user["email_verified"]))
        }
        "tiktok" => {
            let data = user_info(
                transport,
                "https://open.tiktokapis.com/v2/user/info/?fields=open_id,union_id,display_name,avatar_url",
                "Bearer",
                access,
            )
            .await?;
            let user = &data["data"]["user"];
            if !user.is_object() {
                return Err(unavailable());
            }
            Ok(claims(&user["open_id"], &user["display_name"], &Value::Null, &user["avatar_url"]))
        }
        "yammer" => {
            let user = user_info(
                transport,
                "https://www.yammer.com/api/v1/users/current.json",
                "Bearer",
                &form_component(access),
            )
            .await?;
            Ok(claims(&user["id"], &user["full_name"], &user["email"], &user["mugshot_url"]))
        }
        "tradeshift" | "tradeshiftBox" => {
            let endpoint = if provider == "tradeshiftBox" {
                "https://api-sandbox.tradeshift.com/tradeshift/rest/external/account/info/user"
            } else {
                "https://api.tradeshift.com/tradeshift/rest/external/account/info/user"
            };
            let user =
                user_info_with(transport, endpoint, "Bearer", access, &[("Content-Type", "application/json")]).await?;
            let name = profile_name(&user, "FirstName", "LastName");
            Ok(claims(&user["Id"], &json!(name), &user["Username"], &Value::Null))
        }
        "vipps" | "vippsSandbox" => {
            let endpoint = if provider == "vippsSandbox" {
                "https://apitest.vipps.no/vipps-userinfo-api/userinfo"
            } else {
                "https://api.vipps.no/vipps-userinfo-api/userinfo"
            };
            let user = user_info(transport, endpoint, "Bearer", &form_component(access)).await?;
            Ok(attested(&user["sub"], &user["name"], &user["email"], &Value::Null, &user["email_verified"]))
        }
        "reddit" => {
            let agent = reddit_agent(client);
            let profile = user_info_with(
                transport,
                "https://oauth.reddit.com/api/v1/me",
                "Bearer",
                access,
                &[("User-Agent", &agent)],
            )
            .await?;
            let photo = json!(html_entities(profile["icon_img"].as_str().unwrap_or_default()));
            Ok(claims(&profile["id"], &profile["name"], &Value::Null, &photo))
        }
        "slack" => {
            let envelope = user_info(transport, "https://slack.com/api/users.identity", "Bearer", access).await?;
            let user = &envelope["user"];
            let photo = ["image_512", "image_192", "image_72"]
                .iter()
                .find_map(|field| user[field].as_str().filter(|url| !url.is_empty()));
            Ok(claims(&user["id"], &user["name"], &user["email"], &json!(photo)))
        }
        "spotify" => {
            let profile = user_info(transport, "https://api.spotify.com/v1/me", "Bearer", access).await?;
            Ok(claims(&profile["id"], &profile["display_name"], &profile["email"], &profile["images"][0]["url"]))
        }
        "twitch" => {
            let envelope = user_info_with(
                transport,
                "https://api.twitch.tv/helix/users",
                "Bearer",
                access,
                &[("Client-Id", client)],
            )
            .await?;
            let user = &envelope["data"][0];
            Ok(claims(&user["id"], &user["display_name"], &user["email"], &user["profile_image_url"]))
        }
        _ => Err(Failure::Unsupported),
    }
}

pub(super) async fn stripe_profile(transport: &Transport, account: &Value, access: &str) -> Result<Value, Failure> {
    let account = account
        .as_str()
        .filter(|id| {
            id.starts_with("acct_")
                && id.len() > 5
                && id.len() <= 128
                && id[5..].bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
        .ok_or(Failure::MissingSubject)?;
    let endpoint = format!("https://api.stripe.com/v1/accounts/{account}");
    let user = user_info(transport, &endpoint, "Bearer", &form_component(access)).await?;
    if user["id"] != account {
        return Err(Failure::MissingSubject);
    }
    Ok(claims(&user["id"], &user["name"], &user["email"], &Value::Null))
}

pub(super) fn inline_claims(provider: &str, token: &Value) -> Option<Value> {
    match provider {
        "workos" => {
            let user = &token["user"];
            user["id"].as_str().filter(|id| !id.is_empty())?;
            let name = profile_name(user, "first_name", "last_name");
            Some(attested(
                &user["id"],
                &json!(name.trim()),
                &user["email"],
                &user["profile_picture_url"],
                &user["email_verified"],
            ))
        }
        "zoho" => {
            // Accepted only from the fixed HTTPS token exchange or its renewal.
            let jwt = token["id_token"].as_str().filter(|token| token.len() <= 8192)?;
            let payload = jwt.split('.').nth(1)?;
            let claims =
                URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).or_else(|_| STANDARD.decode(payload)).ok()?;
            let user: Value = serde_json::from_slice(&claims).ok()?;
            user["sub"].as_str().filter(|id| !id.is_empty())?;
            Some(attested(&user["sub"], &user["name"], &user["email"], &user["picture"], &user["email_verified"]))
        }
        _ => None,
    }
}

pub(super) async fn query_profile(
    transport: &Transport,
    endpoint: &str,
    fields: &[(&str, &str)],
) -> Result<Value, Failure> {
    let mut url = Url::parse(endpoint).map_err(|_| unavailable())?;
    url.query_pairs_mut().extend_pairs(fields.iter().copied());
    let mut init = RequestInit::new();
    init.with_method(Method::Get).with_headers(provider_headers()?);
    provider_json(transport, url.as_str(), init).await
}

fn profile_name(user: &Value, first: &str, last: &str) -> String {
    format!("{} {}", user[first].as_str().unwrap_or_default(), user[last].as_str().unwrap_or_default())
}

fn claims(id: &Value, name: &Value, email: &Value, picture: &Value) -> Value {
    json!({"sub":identifier(id),"name":name,"email":email,"email_verified":false,"picture":picture})
}

fn attested(id: &Value, name: &Value, email: &Value, picture: &Value, verified: &Value) -> Value {
    let mut profile = claims(id, name, email, picture);
    profile["email_verified"] = json!(verified == true);
    profile
}

async fn bitbucket(transport: &Transport, access: &str) -> Result<Value, Failure> {
    let user = user_info(transport, "https://api.bitbucket.org/2.0/user", "Bearer", access).await?;
    let emails = user_info(transport, "https://api.bitbucket.org/2.0/user/emails", "Bearer", access).await?;
    let email = emails["values"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["is_confirmed"] == true)
        .and_then(|row| row["email"].as_str());
    let mut profile = claims(&user["uuid"], &user["display_name"], &json!(email), &user["links"]["avatar"]["href"]);
    profile["email_verified"] = json!(email.is_some());
    Ok(profile)
}

pub(super) async fn configured_profile(
    transport: &Transport,
    provider: &str,
    endpoints: &Endpoints,
    access: &str,
) -> Result<Value, Failure> {
    let token = if provider == "gitlab" { access.to_owned() } else { form_component(access) };
    let response = user_info(transport, endpoints.userinfo.as_str(), "Bearer", &token).await;
    match response {
        Ok(user) if user["sub"].is_string() || user["sub"].is_number() => {
            let photo = if matches!(provider, "auth0" | "gitlab") { &user["picture"] } else { &Value::Null };
            Ok(attested(&user["sub"], &user["name"], &user["email"], photo, &user["email_verified"]))
        }
        _ if endpoints.fallback_userinfo.is_some() => {
            let endpoint = endpoints.fallback_userinfo.as_ref().expect("GitLab user API");
            let user = user_info(transport, endpoint.as_str(), "Bearer", &token).await?;
            Ok(claims(&user["id"], &user["name"], &user["email"], &user["avatar_url"]))
        }
        Ok(_) => Err(Failure::MissingSubject),
        Err(error) => Err(error),
    }
}

pub(super) fn reddit_agent(client: &str) -> String {
    format!("web:{client}:1.0 (by Appwrite)")
}
