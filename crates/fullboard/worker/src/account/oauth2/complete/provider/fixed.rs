use serde_json::{Value, json};
use worker::{Method, RequestInit, Url};

use crate::account::oauth2::html_entities;

use super::{Failure, Transport, identifier, provider_headers, provider_json, unavailable, user_info, user_info_with};

pub(super) async fn profile(
    transport: &Transport,
    provider: &str,
    client: &str,
    access: &str,
) -> Result<Value, Failure> {
    match provider {
        "amazon" => {
            let mut url = Url::parse("https://api.amazon.com/user/profile").expect("static Amazon profile endpoint");
            url.query_pairs_mut().append_pair("access_token", access);
            let mut init = RequestInit::new();
            init.with_method(Method::Get).with_headers(provider_headers()?);
            let profile = provider_json(transport, url.as_str(), init).await?;
            Ok(claims(&profile["user_id"], &profile["name"], &profile["email"], &Value::Null))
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
        "gitlab" => gitlab(transport, access).await,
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

async fn gitlab(transport: &Transport, access: &str) -> Result<Value, Failure> {
    if let Ok(mut profile) = user_info(transport, "https://gitlab.com/oauth/userinfo", "Bearer", access).await {
        let subject = identifier(&profile["sub"]);
        if let Some(profile) = profile.as_object_mut() {
            profile.insert("sub".to_owned(), json!(subject));
            let verified = profile.get("email_verified").is_some_and(|field| field == true);
            profile.insert("email_verified".to_owned(), json!(verified));
        }
        return Ok(profile);
    }
    let user = user_info(transport, "https://gitlab.com/api/v4/user", "Bearer", access).await?;
    if !user.is_object() {
        return Err(unavailable());
    }
    Ok(claims(&user["id"], &user["name"], &user["email"], &user["avatar_url"]))
}

pub(super) fn reddit_agent(client: &str) -> String {
    format!("web:{client}:1.0 (by Appwrite)")
}
