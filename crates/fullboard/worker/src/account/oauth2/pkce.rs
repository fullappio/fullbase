use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use worker::{Env, Error, Result};

use crate::auth_secrets;

const PURPOSE: &str = "oauth2-pkce";

pub(super) struct Provider {
    pub id: &'static str,
    pub name: &'static str,
    pub authorization: &'static str,
    pub token: &'static str,
    pub scopes: &'static [&'static str],
}

impl Provider {
    pub fn get(id: &str) -> Option<Self> {
        let (id, name, authorization, token, scopes): (_, _, _, _, &[_]) = match id {
            "appwrite" => (
                "appwrite",
                "Appwrite",
                "https://cloud.appwrite.io/v1/oauth2/console/authorize",
                "https://cloud.appwrite.io/v1/oauth2/console/token",
                &["openid", "profile", "email"],
            ),
            "bird" => (
                "bird",
                "Bird",
                "https://platform.bird.com/v1/oauth/authorize",
                "https://platform.bird.com/v1/oauth/token",
                &["workspace:read"],
            ),
            "cloudflare" => (
                "cloudflare",
                "Cloudflare",
                "https://dash.cloudflare.com/oauth2/auth",
                "https://dash.cloudflare.com/oauth2/token",
                &["user-details.read", "offline_access"],
            ),
            "etsy" => (
                "etsy",
                "Etsy",
                "https://www.etsy.com/oauth/connect",
                "https://api.etsy.com/v3/public/oauth/token",
                &["email_r", "profile_r"],
            ),
            "kick" => (
                "kick",
                "Kick",
                "https://id.kick.com/oauth/authorize",
                "https://id.kick.com/oauth/token",
                &["user:read"],
            ),
            "line" => (
                "line",
                "LINE",
                "https://access.line.me/oauth2/v2.1/authorize",
                "https://api.line.me/oauth2/v2.1/token",
                &["openid", "profile", "email"],
            ),
            "linear" => (
                "linear",
                "Linear",
                "https://linear.app/oauth/authorize",
                "https://api.linear.app/oauth/token",
                &["read"],
            ),
            "railway" => (
                "railway",
                "Railway",
                "https://backboard.railway.com/oauth/auth",
                "https://backboard.railway.com/oauth/token",
                &["openid", "email", "profile", "offline_access"],
            ),
            "resend" => (
                "resend",
                "Resend",
                "https://api.resend.com/oauth/authorize",
                "https://api.resend.com/oauth/token",
                &[],
            ),
            "roblox" => (
                "roblox",
                "Roblox",
                "https://apis.roblox.com/oauth/v1/authorize",
                "https://apis.roblox.com/oauth/v1/token",
                &["openid", "profile"],
            ),
            "vercel" => (
                "vercel",
                "Vercel",
                "https://vercel.com/oauth/authorize",
                "https://api.vercel.com/login/oauth/token",
                &["openid", "email", "profile", "offline_access"],
            ),
            "vk" => (
                "vk",
                "VK",
                "https://id.vk.ru/authorize",
                "https://id.vk.ru/oauth2/auth",
                &["vkid.personal_info", "email"],
            ),
            "x" => (
                "x",
                "X",
                "https://x.com/i/oauth2/authorize",
                "https://api.x.com/2/oauth2/token",
                &["tweet.read", "users.read", "users.email", "offline.access"],
            ),
            _ => return None,
        };
        Some(Self { id, name, authorization, token, scopes })
    }
}

pub(super) struct Proof {
    pub challenge: String,
    pub sealed: String,
}

impl Proof {
    pub fn new(env: &Env, project: &str, user: &str, provider: &str, nonce: &str) -> Result<Self> {
        let mut random = [0_u8; 64];
        getrandom::fill(&mut random).map_err(|error| Error::RustError(error.to_string()))?;
        let verifier = URL_SAFE_NO_PAD.encode(random);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let sealed = auth_secrets::seal(env, project, user, PURPOSE, &format!("{provider}:{nonce}"), &verifier)?;
        Ok(Self { challenge, sealed })
    }
}

pub(super) fn open(env: &Env, project: &str, user: &str, provider: &str, nonce: &str, sealed: &str) -> Result<String> {
    let verifier = auth_secrets::open(env, project, user, PURPOSE, &format!("{provider}:{nonce}"), sealed)?;
    if !(43..=128).contains(&verifier.len())
        || !verifier.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~'))
    {
        return Err(Error::RustError("invalid OAuth2 code verifier".to_owned()));
    }
    Ok(verifier)
}

pub(super) fn encodes_state(provider: &str) -> bool {
    matches!(provider, "vk" | "x")
}

pub(super) fn encode_state(state: &str) -> String {
    URL_SAFE_NO_PAD.encode(state)
}

pub(super) fn decode_state(state: &str) -> Option<String> {
    String::from_utf8(URL_SAFE_NO_PAD.decode(state).ok()?).ok()
}
