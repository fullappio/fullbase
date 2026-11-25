use std::collections::BTreeMap;
use std::sync::LazyLock;

use percent_encoding::percent_decode_str;
use serde_json::json;
use worker::{Env, Request, Response, Result};

use super::require_console;
use crate::{
    access::{Access, Scope},
    account::invalid_parameter,
    http, locale,
};

/// `Config::getParam('locale-templates')['email']`.
const TEMPLATES: &[&str] = &[
    "verification",
    "magicSession",
    "recovery",
    "invitation",
    "mfaChallenge",
    "sessionAlert",
    "otpSession",
    "otpVerification",
    "otpRecovery",
];

const INNER: &str =
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../app/config/locale/templates/email-inner-base.tpl"));
const MAGIC: &str =
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../app/config/locale/templates/email-magic-url.tpl"));
const MFA: &str =
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../app/config/locale/templates/email-mfa-challenge.tpl"));
const OTP: &str =
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../app/config/locale/templates/email-otp.tpl"));
const ALERT: &str =
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../app/config/locale/templates/email-session-alert.tpl"));

/// The English catalogue, which the generated locale subset may trim to the
/// keys the mailer itself needs. The console template route renders every key.
static EN: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../app/config/locale/translations/en.json"
    )))
    .expect("invalid English locale catalogue")
});

static LOCALE_CODES: LazyLock<Vec<String>> = LazyLock::new(|| {
    #[derive(serde::Deserialize)]
    struct Catalog {
        codes: Vec<Code>,
    }
    #[derive(serde::Deserialize)]
    struct Code {
        code: String,
    }
    let catalog: Catalog =
        serde_json::from_str(include_str!("../../data/locale.json")).expect("invalid locale catalog");
    catalog.codes.into_iter().map(|code| code.code).collect()
});

const PREFIX: &str = "/v1/console/templates/email/";

pub(crate) fn lookup(path: &str) -> Option<String> {
    let raw = path.strip_prefix(PREFIX)?;
    if raw.is_empty() || raw.contains('/') {
        return None;
    }
    Some(percent_decode_str(raw).decode_utf8().ok()?.into_owned())
}

pub(crate) async fn respond(request: &Request, env: &Env, template: &str) -> Result<Response> {
    if let Access::Denied(denial) = require_console(request, env, Scope::Public).await? {
        return denial.response();
    }
    if !TEMPLATES.contains(&template) {
        return invalid_parameter("templateId", &format!("Value must be one of ({})", TEMPLATES.join(", ")));
    }
    let url = request.url()?;
    let requested = url
        .query_pairs()
        .filter(|(name, _)| name == "locale")
        .last()
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default();
    // `$locale ?: System::getEnv('_APP_LOCALE', 'en')`: only the caller's value is
    // validated, and an empty fallback becomes the built-in default.
    let locale = if requested.is_empty() {
        env.var("_APP_LOCALE")
            .or_else(|_| env.var("APP_LOCALE"))
            .ok()
            .map(|value| value.to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "en".to_owned())
    } else if !LOCALE_CODES.iter().any(|code| code == &requested) {
        return invalid_parameter("locale", &format!("Value must be one of ({})", LOCALE_CODES.join(", ")));
    } else {
        requested
    };

    let (source, placeholders) = config(template);
    let mut params = BTreeMap::new();
    for name in placeholders {
        let key = format!("emails.{template}.{name}");
        let value = if template == "magicSession" && *name == "securityPhrase" {
            String::new()
        } else {
            let text = text(&locale, &key);
            if matches!(*name, "clientInfo" | "body" | "footer" | "description") { text } else { escape(&text) }
        };
        params.insert(*name, value);
    }
    for name in ["hello", "thanks", "signature"] {
        params.insert(name, escape(&text(&locale, &format!("emails.{template}.{name}"))));
    }

    http::json_response(&json!({
        "templateId":template,
        "locale":locale,
        "subject":text(&locale, &format!("emails.{template}.subject")),
        "message":render(source, &params),
        "senderName":"",
        "senderEmail":"",
        "replyToEmail":"",
        "replyToName":"",
    }))
}

fn config(template: &str) -> (&'static str, &'static [&'static str]) {
    match template {
        "magicSession" => (MAGIC, &["optionButton", "buttonText", "optionUrl", "clientInfo", "securityPhrase"]),
        "mfaChallenge" => (MFA, &["description", "clientInfo"]),
        "otpSession" | "otpVerification" | "otpRecovery" => (OTP, &["description", "clientInfo", "securityPhrase"]),
        "sessionAlert" => (ALERT, &["body", "listDevice", "listIpAddress", "listCountry", "footer"]),
        _ => (INNER, &["buttonText", "body", "footer"]),
    }
}

/// `Locale::getText` with its fallback to English, then the English catalogue
/// for keys the generated subset leaves out. A missing key keeps its placeholder.
fn text(locale: &str, key: &str) -> String {
    locale::translate(locale, key)
        .map(str::to_owned)
        .or_else(|| EN.get(key).cloned())
        .unwrap_or_else(|| format!("{{{{{key}}}}}"))
}

/// `htmlspecialchars($value, ENT_QUOTES, 'UTF-8')`.
fn escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#039;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// `strtr($template, $params)`: one pass, so placeholders inside a value stay literal.
fn render(template: &str, params: &BTreeMap<&'static str, String>) -> String {
    let mut rendered = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        rendered.push_str(&rest[..start]);
        let Some(end) = rest[start + 2..].find("}}") else {
            rendered.push_str(&rest[start..]);
            return rendered;
        };
        let key = &rest[start + 2..start + 2 + end];
        let placeholder = format!("{{{{{key}}}}}");
        if let Some(value) = params.get(key) {
            rendered.push_str(value);
        } else {
            rendered.push_str(&placeholder);
        }
        rest = &rest[start + 2 + end + 2..];
    }
    rendered.push_str(rest);
    rendered
}

#[cfg(test)]
mod tests {
    use super::{escape, render};
    use std::collections::BTreeMap;

    #[test]
    fn escapes_like_php() {
        assert_eq!(escape("a&b<c>\"d'"), "a&amp;b&lt;c&gt;&quot;d&#039;");
    }

    #[test]
    fn replaces_placeholders_once() {
        let mut params = BTreeMap::new();
        params.insert("hello", "{{body}}".to_owned());
        assert_eq!(render("x {{hello}} y", &params), "x {{body}} y");
    }

    #[test]
    fn keeps_unknown_placeholders() {
        assert_eq!(render("{{redirect}}", &BTreeMap::new()), "{{redirect}}");
    }
}
