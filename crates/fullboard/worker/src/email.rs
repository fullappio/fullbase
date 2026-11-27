use std::collections::BTreeMap;

use serde_json::json;
use utopia_auth::otp::EmailToken;
use worker::{
    Env, Error, Request, Result,
    js_sys::{Function, JSON, Promise, Reflect},
    wasm_bindgen::{JsCast, JsValue},
    wasm_bindgen_futures::JsFuture,
};

use crate::locale;

/// The published email templates, in `app/config/locale/templates.php` order.
pub const TEMPLATES: [&str; 9] = [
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

/// One published template. The identifiers and the layout each uses are the
/// reference's: `email-inner-base.tpl` for invitation, recovery and
/// verification, and a dedicated layout for magic links, session alerts,
/// MFA challenges and the three one-time codes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Template {
    Verification,
    MagicSession,
    Recovery,
    Invitation,
    MfaChallenge,
    SessionAlert,
    OtpSession,
    OtpVerification,
    OtpRecovery,
}

impl Template {
    pub const ALL: [Self; 9] = [
        Self::Verification,
        Self::MagicSession,
        Self::Recovery,
        Self::Invitation,
        Self::MfaChallenge,
        Self::SessionAlert,
        Self::OtpSession,
        Self::OtpVerification,
        Self::OtpRecovery,
    ];

    pub fn parse(id: &str) -> Option<Self> {
        Some(match id {
            "verification" => Self::Verification,
            "magicSession" => Self::MagicSession,
            "recovery" => Self::Recovery,
            "invitation" => Self::Invitation,
            "mfaChallenge" => Self::MfaChallenge,
            "sessionAlert" => Self::SessionAlert,
            "otpSession" => Self::OtpSession,
            "otpVerification" => Self::OtpVerification,
            "otpRecovery" => Self::OtpRecovery,
            _ => return None,
        })
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Verification => "verification",
            Self::MagicSession => "magicSession",
            Self::Recovery => "recovery",
            Self::Invitation => "invitation",
            Self::MfaChallenge => "mfaChallenge",
            Self::SessionAlert => "sessionAlert",
            Self::OtpSession => "otpSession",
            Self::OtpVerification => "otpVerification",
            Self::OtpRecovery => "otpRecovery",
        }
    }

    fn source(self) -> &'static str {
        match self {
            Self::MagicSession => MAGIC,
            Self::MfaChallenge => MFA,
            Self::SessionAlert => ALERT,
            Self::OtpSession | Self::OtpVerification | Self::OtpRecovery => OTP,
            Self::Verification | Self::Recovery | Self::Invitation => INNER,
        }
    }

    fn fields(self) -> &'static [Field] {
        match self {
            Self::MagicSession => MAGIC_FIELDS,
            Self::MfaChallenge => MFA_FIELDS,
            Self::SessionAlert => ALERT_FIELDS,
            Self::OtpSession | Self::OtpVerification | Self::OtpRecovery => OTP_FIELDS,
            Self::Verification | Self::Recovery | Self::Invitation => INNER_FIELDS,
        }
    }
}

/// A template placeholder taken from the localized catalogue. `escape` is the
/// reference `setParam(..., escapeHtml:)` decision; `phrase` is rendered only
/// when the caller supplied a non-empty security phrase.
struct Field {
    name: &'static str,
    escape: bool,
    phrase: bool,
}

const fn field(name: &'static str, escape: bool) -> Field {
    Field { name, escape, phrase: false }
}

const fn phrase_field() -> Field {
    Field { name: "securityPhrase", escape: true, phrase: true }
}

const INNER_FIELDS: &[Field] = &[field("buttonText", true), field("body", false), field("footer", false)];
const MAGIC_FIELDS: &[Field] = &[
    field("optionButton", true),
    field("buttonText", true),
    field("optionUrl", true),
    field("clientInfo", false),
    phrase_field(),
];
const MFA_FIELDS: &[Field] = &[field("description", false), field("clientInfo", false)];
const OTP_FIELDS: &[Field] = &[field("description", false), field("clientInfo", false), phrase_field()];
const ALERT_FIELDS: &[Field] = &[
    field("body", false),
    field("listDevice", true),
    field("listIpAddress", true),
    field("listCountry", true),
    field("footer", false),
];

/// The values a mail producer supplies. They are substituted once; a value
/// that itself contains `{{name}}` stays literal.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Variables(BTreeMap<String, String>);

impl Variables {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, name: &str, value: impl Into<String>) {
        self.0.insert(name.to_owned(), value.into());
    }

    pub fn with(mut self, name: &str, value: impl Into<String>) -> Self {
        self.insert(name, value);
        self
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A deterministic rendering of one template: the subject and preview are
/// single lines, `html` is the reference layout, and `text` is the plain-text
/// alternative.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Message {
    pub subject: String,
    pub preview: String,
    pub html: String,
    pub text: String,
}

/// Render a published mail template for one locale.
///
/// Localization is `locale::translate` with its English fallback; values are
/// HTML-escaped with the reference `htmlspecialchars(ENT_QUOTES)` rule, except
/// the localized rich-text blocks (`body`, `footer`, `description`,
/// `clientInfo`) and the `{{b}}`/`{{/b}}` markers, as in `Mails.php`. The text
/// alternative is built from the same localized strings without markup.
pub fn render(template: Template, locale: &str, variables: &Variables) -> Message {
    let subject = line(&substitute(&localized(locale, template, "subject"), variables, false, false, false));
    let preview = line(&substitute(&localized(locale, template, "preview"), variables, false, false, false));
    Message { subject, preview, html: html(template, locale, variables), text: text(template, locale, variables) }
}

fn localized(locale: &str, template: Template, name: &str) -> String {
    let key = format!("emails.{}.{}", template.id(), name);
    locale::translate(locale, &key).map(str::to_owned).unwrap_or_else(|| format!("{{{{{key}}}}}"))
}

/// `htmlspecialchars($value, ENT_QUOTES, 'UTF-8')`.
pub fn escape_html(value: &str) -> String {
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

/// Substitute `{{name}}` in one pass. `escape_text` and `escape_values`
/// implement the reference `escapeHtml:` decisions; `markup` turns the rich
/// text markers into `<strong>` and `</strong>` (or removes them in plain text).
/// Unknown placeholders stay literal, and a value never introduces another
/// placeholder.
fn substitute(text: &str, variables: &Variables, escape_text: bool, escape_values: bool, markup: bool) -> String {
    let text = if escape_text { escape_html(text) } else { text.to_owned() };
    let mut rendered = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(start) = rest.find("{{") {
        rendered.push_str(&rest[..start]);
        let Some(end) = rest[start + 2..].find("}}") else {
            rendered.push_str(&rest[start..]);
            return rendered;
        };
        let key = &rest[start + 2..start + 2 + end];
        match key {
            "b" if markup => rendered.push_str("<strong>"),
            "/b" if markup => rendered.push_str("</strong>"),
            "b" | "/b" => {}
            _ => match variables.get(key) {
                Some(value) if escape_values => rendered.push_str(&escape_html(value)),
                Some(value) => rendered.push_str(value),
                None => rendered.push_str(&rest[start..start + 2 + end + 2]),
            },
        }
        rest = &rest[start + 2 + end + 2..];
    }
    rendered.push_str(rest);
    rendered
}

fn html(template: Template, locale: &str, variables: &Variables) -> String {
    let mut params: BTreeMap<String, String> = BTreeMap::new();
    for placeholder in template.fields() {
        let mut value = localized(locale, template, placeholder.name);
        if placeholder.phrase && variables.get("phrase").is_none_or(str::is_empty) {
            value.clear();
        } else {
            value = substitute(&value, variables, placeholder.escape, true, true);
        }
        params.insert(placeholder.name.to_owned(), value);
    }
    for name in ["hello", "thanks", "signature"] {
        params.insert(name.to_owned(), substitute(&localized(locale, template, name), variables, true, true, true));
    }
    for (name, value) in &variables.0 {
        params.entry(name.clone()).or_insert_with(|| escape_html(value));
    }
    let pairs: Vec<(&str, &str)> = params.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
    locale::interpolate(template.source(), &pairs)
}

fn text(template: Template, locale: &str, variables: &Variables) -> String {
    let plain = |name: &str| substitute(&localized(locale, template, name), variables, false, false, false);
    let security = |name: &str| {
        variables.get("phrase").filter(|phrase| !phrase.is_empty()).map_or_else(String::new, |_| plain(name))
    };
    let thanks = format!("{}\n{}", plain("thanks"), plain("signature"));
    let redirect = variables.get("redirect").unwrap_or_default();
    let otp = variables.get("otp").unwrap_or_default().to_owned();
    let mut blocks: Vec<String> = match template {
        Template::MagicSession => {
            let mut blocks = vec![plain("hello"), plain("optionButton")];
            if !redirect.is_empty() {
                blocks.push(format!("{}: {redirect}", plain("buttonText")));
            }
            let url = plain("optionUrl");
            blocks.push(if redirect.is_empty() { url } else { format!("{url}\n{redirect}") });
            blocks.push(plain("clientInfo"));
            blocks.push(thanks);
            blocks.push(security("securityPhrase"));
            blocks
        }
        Template::SessionAlert => vec![
            plain("hello"),
            plain("body"),
            format!("- {}\n- {}\n- {}", plain("listDevice"), plain("listIpAddress"), plain("listCountry")),
            plain("footer"),
            thanks,
        ],
        Template::MfaChallenge => vec![plain("hello"), plain("description"), otp, plain("clientInfo"), thanks],
        Template::OtpSession | Template::OtpVerification | Template::OtpRecovery => {
            vec![plain("hello"), plain("description"), otp, plain("clientInfo"), thanks, security("securityPhrase")]
        }
        Template::Verification | Template::Recovery | Template::Invitation => {
            let mut blocks = vec![plain("hello"), plain("body")];
            if !redirect.is_empty() {
                blocks.push(format!("{}: {redirect}", plain("buttonText")));
            }
            blocks.push(plain("footer"));
            blocks.push(thanks);
            blocks
        }
    };
    blocks.retain(|block| !block.is_empty());
    blocks.join("\n\n")
}

/// `strip_tags()` plus the one-line normalization the reference mailer applies
/// before a subject is handed to the transport.
fn line(value: &str) -> String {
    let mut stripped = String::with_capacity(value.len());
    let mut in_tag = false;
    for character in value.chars() {
        match character {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            other if !in_tag => stripped.push(other),
            _ => {}
        }
    }
    stripped.replace(['\r', '\n'], " ").trim().to_owned()
}

pub fn sender(env: &Env) -> Option<String> {
    let address = env.var("AUTH_EMAIL_FROM").ok()?.to_string();
    (!address.is_empty()).then_some(address)
}

pub fn otp_origin(request: &Request) -> Result<Option<String>> {
    let Some(origin) = request.headers().get("Origin")? else { return Ok(None) };
    Ok(EmailToken::new("000000", &origin).map(|token| token.origin().to_owned()))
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
            && let Some(token) = EmailToken::new(code, origin)
        {
            let (name, value) = token.header();
            message["headers"] = json!({ name: value });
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

#[cfg(test)]
mod tests {
    use super::{TEMPLATES, Template, Variables, escape_html, render};

    fn variables() -> Variables {
        Variables::new()
            .with("project", "Proof <Project>")
            .with("user", "Ada")
            .with("team", "Core")
            .with("owner", "Grace")
            .with("redirect", "https://proof.test/reset?a=1&b=2")
            .with("otp", "123456")
            .with("phrase", "purple-lantern")
            .with("device", "Firefox")
            .with("ipAddress", "203.0.113.7")
            .with("country", "France")
            .with("agentClient", "Firefox")
            .with("agentDevice", "Desktop")
            .with("agentOs", "Linux")
    }

    #[test]
    fn escapes_like_php() {
        assert_eq!(escape_html("a&b<c>\"d'"), "a&amp;b&lt;c&gt;&quot;d&#039;");
    }

    #[test]
    fn published_templates_match_the_catalog() {
        assert_eq!(TEMPLATES.len(), Template::ALL.len());
        for (id, template) in TEMPLATES.iter().zip(Template::ALL) {
            assert_eq!(*id, template.id());
            assert_eq!(Template::parse(id), Some(template));
        }
        assert_eq!(Template::parse("unknown"), None);
    }

    #[test]
    fn every_template_renders_localized_html_and_text() {
        for template in Template::ALL {
            for locale in ["en", "fr", "he", "ja"] {
                let message = render(template, locale, &variables());
                assert!(!message.subject.is_empty(), "{} {locale} subject", template.id());
                assert!(!message.preview.is_empty(), "{} {locale} preview", template.id());
                assert!(message.html.contains("<p>"), "{} {locale} html", template.id());
                assert!(!message.text.is_empty(), "{} {locale} text", template.id());
                assert!(!message.subject.contains('\n'), "{} {locale} subject is one line", template.id());
                assert!(!message.html.contains("{{hello}}"), "{} {locale} hello", template.id());
                assert!(!message.html.contains("{{project}}"), "{} {locale} project", template.id());
            }
        }
    }

    #[test]
    fn html_escapes_variables_and_keeps_rich_text_markers() {
        let message = render(Template::Verification, "en", &variables());
        assert!(message.html.contains("Proof &lt;Project&gt;"));
        assert!(message.html.contains("<strong>Proof &lt;Project&gt;</strong>"));
        assert!(message.html.contains("https://proof.test/reset?a=1&amp;b=2"));
        assert!(!message.html.contains("<Project>"));
        assert!(!message.html.contains("{{b}}"));
    }

    #[test]
    fn text_has_no_markup_and_no_escaping() {
        let message = render(Template::Verification, "en", &variables());
        assert!(message.text.contains("Proof <Project>"));
        assert!(message.text.contains("https://proof.test/reset?a=1&b=2"));
        assert!(!message.text.contains("<strong>"));
        assert!(!message.text.contains("{{b}}"));
    }

    #[test]
    fn subjects_strip_tags_and_stay_on_one_line() {
        let message = render(Template::Verification, "en", &variables().with("project", "A\nB <b>C</b>"));
        assert_eq!(message.subject, "Account Verification for A B C");
    }

    #[test]
    fn interpolation_is_one_pass() {
        // `emails.verification.signature` is `{{project}} team`; a project named
        // `{{user}}` must stay literal rather than expand to the user's name.
        let message = render(Template::Verification, "en", &variables().with("project", "{{user}}"));
        assert!(message.html.contains("{{user}}"));
        assert!(message.text.contains("{{user}} team"));
        assert!(!message.text.contains("Ada team"));
        assert!(!message.subject.contains("Ada"));
    }

    #[test]
    fn security_phrase_is_only_rendered_when_present() {
        let without = variables().with("phrase", "");
        let magic = render(Template::MagicSession, "en", &without);
        assert!(!magic.html.contains("security-phrase"));
        assert!(!magic.text.to_lowercase().contains("security phrase"));
        let otp = render(Template::OtpSession, "en", &without);
        assert!(!otp.text.to_lowercase().contains("security phrase"));

        let with = render(Template::MagicSession, "en", &variables());
        assert!(with.html.contains("purple-lantern"));
        assert!(with.text.contains("purple-lantern"));
    }

    #[test]
    fn localized_text_falls_back_to_english_per_key() {
        // `he.json` translates the OTP subject and greeting but not the preview,
        // so only the preview falls back to `en.json`.
        let message = render(Template::OtpSession, "he", &variables().with("project", "Proof Project"));
        assert_eq!(message.subject, "התחברות למערכת Proof Project");
        assert_eq!(message.preview, "Use OTP 123456 to sign in to Proof Project. Expires in 15 minutes.");
        assert!(message.text.starts_with("שלום,"));
        let french = render(Template::Verification, "fr", &variables());
        assert_eq!(french.subject, "Vérification du compte");
        assert!(french.html.contains("Confirmez l&#039;adresse e-mail"));
    }

    #[test]
    fn templates_leave_unknown_runtime_placeholders_literal() {
        let message = render(Template::SessionAlert, "en", &Variables::new());
        assert!(message.html.contains("{{project}}"));
        assert!(message.text.contains("{{project}}"));
    }
}
