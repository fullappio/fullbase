use serde_json::json;
use worker::{
    Env, Error, Request, Result, Url,
    js_sys::{Function, JSON, Promise, Reflect},
    wasm_bindgen::{JsCast, JsValue},
    wasm_bindgen_futures::JsFuture,
};

pub fn sender(env: &Env) -> Option<String> {
    let address = env.var("AUTH_EMAIL_FROM").ok()?.to_string();
    (!address.is_empty()).then_some(address)
}

pub fn otp_origin(request: &Request) -> Result<Option<String>> {
    let Some(origin) = request.headers().get("Origin")? else { return Ok(None) };
    let Some((scheme, authority)) = origin.split_once("://") else { return Ok(None) };
    if !scheme.eq_ignore_ascii_case("https")
        || authority.is_empty()
        || authority.contains(['/', '?', '#', '\\', '@'])
        || !authority.bytes().all(|byte| (33..=126).contains(&byte))
    {
        return Ok(None);
    }
    Ok(Url::parse(&origin).ok().and_then(|url| url.host_str().map(|_| url.origin().ascii_serialization())))
}

pub struct Mailer {
    sender: String,
    binding: JsValue,
    send: Function,
}

impl Mailer {
    pub fn new(env: &Env) -> Result<Option<Self>> {
        let Some(sender) = sender(env) else {
            return Ok(None);
        };
        let binding = Reflect::get(env, &JsValue::from_str("AUTH_EMAIL"))
            .map_err(|_| Error::RustError("email binding unavailable".into()))?;
        let send: Function = Reflect::get(&binding, &JsValue::from_str("send"))
            .ok()
            .and_then(|value| value.dyn_into().ok())
            .ok_or_else(|| Error::RustError("email sending unavailable".into()))?;
        Ok(Some(Self { sender, binding, send }))
    }

    pub async fn send(&self, to: &str, subject: &str, text: &str) -> Result<(&'static str, Option<String>)> {
        self.send_with_otp(to, subject, text, None).await
    }

    pub async fn send_with_otp(
        &self,
        to: &str,
        subject: &str,
        text: &str,
        otp: Option<(&str, &str)>,
    ) -> Result<(&'static str, Option<String>)> {
        let mut message = json!({"to": to, "from": self.sender, "subject": subject, "text": text});
        if let Some((code, origin)) =
            otp.filter(|(code, _)| code.len() == 6 && code.bytes().all(|byte| byte.is_ascii_digit()))
        {
            message["headers"] = json!({"OTP-Token": format!("\"{code}\"; origin=\"{origin}\"")});
        }
        let message = JSON::parse(&message.to_string())?;
        let response = match self.send.call1(&self.binding, &message) {
            Ok(promise) => JsFuture::from(Promise::resolve(&promise)).await,
            Err(error) => Err(error),
        };
        Ok(match response {
            Ok(receipt) => {
                let id = Reflect::get(&receipt, &JsValue::from_str("messageId")).ok().and_then(|id| id.as_string());
                (if id.as_ref().is_some_and(|id| !id.is_empty()) { "sent" } else { "uncertain" }, id)
            }
            Err(error) => {
                let code = Reflect::get(&error, &JsValue::from_str("code")).ok().and_then(|code| code.as_string());
                // Retry only explicit rejections that guarantee this request did not send.
                let state = match code.as_deref() {
                    Some("E_RATE_LIMIT_EXCEEDED" | "E_EMAIL_SENDING_NOT_READY") => "pending",
                    Some(
                        "E_VALIDATION_ERROR"
                        | "E_SENDER_NOT_VERIFIED"
                        | "E_RECIPIENT_NOT_ALLOWED"
                        | "E_RECIPIENT_PLAN_RESTRICTED"
                        | "E_RECIPIENT_SUPPRESSED",
                    ) => "failed",
                    _ => "uncertain",
                };
                (state, None)
            }
        })
    }
}
