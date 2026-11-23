use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use serde_json::Value;
use worker::{AbortSignal, Fetch, Headers, Method, Request, RequestInit, RequestRedirect, Result, Url};

const REQUEST_CODE: &str = "intentionally-invalid-code";
const CALLBACK_URL: &str = "https://invalid.appwrite.callback/intentionally-invalid";
const PKCE_VERIFIER: &str = "intentionally-invalid-verifier-intentionally-invalid";
const TRANSPORT_ERROR: &str = "The OAuth2 provider did not return a usable credential verification response.";

pub(super) async fn credentials(
    provider: &str,
    client_id: &str,
    client_secret: &str,
    extra: &Value,
) -> std::result::Result<(), &'static str> {
    match provider {
        "authentik" => required(extra, "authentikDomain", "Authentik endpoint is required."),
        "fusionauth" => required(extra, "fusionAuthDomain", "FusionAuth endpoint is required."),
        "keycloak" => {
            required(extra, "keycloakDomain", "Keycloak endpoint is required.")?;
            required(extra, "keycloakRealm", "Keycloak realm name is required.")
        }
        "microsoft" => required(extra, "tenantID", "Microsoft tenant is required."),
        _ => match Probe::for_provider(provider) {
            Some(probe) => probe.check(client_id, client_secret).await,
            None => Ok(()),
        },
    }
}

fn required(value: &Value, name: &str, message: &'static str) -> std::result::Result<(), &'static str> {
    if super::nonempty(&value[name]) { Ok(()) } else { Err(message) }
}

struct Probe {
    url: &'static str,
    invalid_client: &'static str,
    encoding: Encoding,
}

#[derive(Clone, Copy)]
enum Encoding {
    GitHubQuery,
    BasicAuthForm,
    PkceForm,
    KakaoForm,
    StandardForm,
}

impl Probe {
    fn for_provider(provider: &str) -> Option<Self> {
        let (url, invalid_client, encoding) = match provider {
            "github" => (
                "https://github.com/login/oauth/access_token",
                "GitHub application with provided Client ID is valid, but the provided Client Secret is incorrect.",
                Encoding::GitHubQuery,
            ),
            "bird" => (
                "https://platform.bird.com/v1/oauth/token",
                "Bird application with the provided Client ID and/or Client Secret is invalid.",
                Encoding::PkceForm,
            ),
            "cloudflare" => (
                "https://dash.cloudflare.com/oauth2/token",
                "Cloudflare application with the provided Client ID and/or Client Secret is invalid.",
                Encoding::PkceForm,
            ),
            "huggingface" => (
                "https://huggingface.co/oauth/token",
                "Hugging Face application with the provided Client ID and/or Client Secret is invalid.",
                Encoding::BasicAuthForm,
            ),
            "kakao" => (
                "https://kauth.kakao.com/oauth/token",
                "Kakao application with the provided REST API key and/or Client Secret is invalid.",
                Encoding::KakaoForm,
            ),
            "resend" => (
                "https://api.resend.com/oauth/token",
                "Resend application with the provided Client ID and/or Client Secret is invalid.",
                Encoding::PkceForm,
            ),
            "webflow" => (
                "https://api.webflow.com/oauth/access_token",
                "Webflow application with the provided Client ID and/or Client Secret is invalid.",
                Encoding::StandardForm,
            ),
            _ => return None,
        };
        Some(Self { url, invalid_client, encoding })
    }

    async fn check(&self, id: &str, secret: &str) -> std::result::Result<(), &'static str> {
        let data = self.request(id, secret).await.map_err(|_| TRANSPORT_ERROR)?;
        if !data.is_object() {
            return Err(TRANSPORT_ERROR);
        }
        match data["error"].as_str() {
            Some("invalid_client" | "incorrect_client_credentials") => Err(self.invalid_client),
            Some("Not Found") if matches!(self.encoding, Encoding::GitHubQuery) => {
                Err("GitHub application with provided Client ID is does not exist.")
            }
            _ => Ok(()),
        }
    }

    async fn request(&self, client_id: &str, secret: &str) -> Result<Value> {
        let mut url = Url::parse(self.url)?;
        let headers = Headers::new();
        headers.set("Accept", "application/json")?;
        let mut params = vec![("client_id", client_id), ("code", REQUEST_CODE), ("redirect_uri", CALLBACK_URL)];
        match self.encoding {
            Encoding::GitHubQuery => {
                params[2].1 = "intentionally-invalid-redirect";
                params.push(("client_secret", secret));
                url.query_pairs_mut().extend_pairs(params.iter().copied());
            }
            Encoding::BasicAuthForm => {
                params[2].1 = "intentionally-invalid-redirect";
                params.push(("grant_type", "authorization_code"));
                headers.set("Authorization", &format!("Basic {}", STANDARD.encode(format!("{client_id}:{secret}"))))?;
            }
            Encoding::PkceForm | Encoding::KakaoForm | Encoding::StandardForm => {
                params.extend([("grant_type", "authorization_code"), ("client_secret", secret)]);
                if matches!(self.encoding, Encoding::PkceForm) {
                    params.push(("code_verifier", PKCE_VERIFIER));
                }
            }
        }
        let mut init = RequestInit::new();
        if !matches!(self.encoding, Encoding::GitHubQuery) {
            let content_type = if matches!(self.encoding, Encoding::KakaoForm) {
                "application/x-www-form-urlencoded;charset=utf-8"
            } else {
                "application/x-www-form-urlencoded"
            };
            headers.set("Content-Type", content_type)?;
            url.query_pairs_mut().extend_pairs(params);
            let encoded = url.query().unwrap_or_default().to_owned();
            url.set_query(None);
            init.with_body(Some(encoded.into()));
        }
        init.with_method(Method::Post).with_headers(headers).with_redirect(RequestRedirect::Error);
        let signal: AbortSignal = web_sys::AbortSignal::timeout_with_u32(15_000).into();
        let mut response =
            Fetch::Request(Request::new_with_init(url.as_str(), &init)?).send_with_signal(&signal).await?;
        if matches!(response.status_code(), 408 | 429 | 500..=599) {
            return Err(worker::Error::RustError(TRANSPORT_ERROR.into()));
        }
        let mut body = Vec::new();
        let mut stream = response.stream()?;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            if chunk.len() > 65_536 - body.len() {
                return Err(worker::Error::RustError(TRANSPORT_ERROR.into()));
            }
            body.extend(chunk);
        }
        Ok(serde_json::from_slice(&body)?)
    }
}
