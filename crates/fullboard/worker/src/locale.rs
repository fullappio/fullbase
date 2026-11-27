use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use worker::{Request, Response, Result};

use crate::http;

/// The language every lookup falls back to when the requested one has no text.
pub(crate) const FALLBACK: &str = "en";

static CATALOG: LazyLock<Catalog> =
    LazyLock::new(|| serde_json::from_str(include_str!("../data/locale.json")).expect("invalid locale catalog"));
/// Every registered language, filtered by `build.rs` to the namespaces the
/// Worker serves: countries, continents and the published mail templates.
static TRANSLATIONS: LazyLock<BTreeMap<String, BTreeMap<String, String>>> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/geo-translations.json")))
        .expect("invalid translations")
});
/// The complete English catalogue. `TRANSLATIONS` keeps the same mail keys but
/// drops everything outside the served namespaces, so this is what makes
/// `translate` answer for keys such as `emails.sender` and `settings.direction`.
static ENGLISH: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../app/config/locale/translations/en.json"
    )))
    .expect("invalid English locale catalogue")
});

#[derive(Deserialize)]
struct Catalog {
    codes: Vec<Code>,
    continents: Vec<String>,
    countries: Vec<String>,
    currencies: Vec<Currency>,
    eu: Vec<String>,
    languages: Vec<Language>,
    phones: Vec<(String, String)>,
}

#[derive(Deserialize, Serialize)]
struct Code {
    code: String,
    name: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Language {
    name: String,
    code: String,
    native_name: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Currency {
    symbol: String,
    name: String,
    symbol_native: String,
    decimal_digits: i64,
    rounding: serde_json::Number,
    code: String,
    name_plural: String,
    #[serde(default, skip_serializing)]
    locations: Vec<String>,
}

#[derive(Clone, Copy)]
pub enum Route {
    Geo,
    Codes,
    Continents,
    Countries,
    EuropeanCountries,
    Phones,
    Currencies,
    Languages,
}

impl Route {
    pub fn lookup(path: &str) -> Option<Self> {
        match path {
            "/v1/locale" => Some(Self::Geo),
            "/v1/locale/codes" => Some(Self::Codes),
            "/v1/locale/continents" => Some(Self::Continents),
            "/v1/locale/countries" => Some(Self::Countries),
            "/v1/locale/countries/eu" => Some(Self::EuropeanCountries),
            "/v1/locale/countries/phones" => Some(Self::Phones),
            "/v1/locale/currencies" => Some(Self::Currencies),
            "/v1/locale/languages" => Some(Self::Languages),
            _ => None,
        }
    }

    pub fn respond(self, request: &Request, default_locale: &str) -> Result<Response> {
        let (header, query) = locale_params(request)?;
        let requested = explicit(&query, &header, default_locale);
        let locale = catalog_code(&requested).unwrap_or(default_locale);
        let total = match total_param(request)? {
            None => true,
            Some(value) => match value.as_str() {
                "true" | "1" => true,
                "false" | "0" => false,
                _ => {
                    return http::error(
                        400,
                        "general_argument_invalid",
                        "Invalid `total` param: Value must be a valid boolean",
                    );
                }
            },
        };

        if matches!(self, Self::Geo) {
            return http::json_response(&geo(request, locale)?);
        }

        let value = match self {
            Self::Geo => unreachable!(),
            Self::Codes => list("localeCodes", &CATALOG.codes, total),
            Self::Continents => {
                list("continents", &named_codes(locale, "continents", &CATALOG.continents, true), total)
            }
            Self::Countries => list("countries", &named_codes(locale, "countries", &CATALOG.countries, true), total),
            Self::EuropeanCountries => list("countries", &named_codes(locale, "countries", &CATALOG.eu, false), total),
            Self::Phones => list("phones", &phones(locale), total),
            Self::Currencies => list("currencies", &CATALOG.currencies, total),
            Self::Languages => list("languages", &CATALOG.languages, total),
        };
        http::json_response(&value)
    }
}

fn list<T: Serialize>(field: &str, items: &[T], include_total: bool) -> Value {
    let total = if include_total { items.len() } else { 0 };
    json!({ "total": total, field: items })
}

fn total_param(request: &Request) -> Result<Option<String>> {
    let mut total = None;
    for (key, value) in request.url()?.query_pairs() {
        match key.as_ref() {
            "total" => total = Some(value.into_owned()),
            // The reference Boolean validator sees `total[]` as an array and rejects it.
            "total[]" => total = Some("[]".to_owned()),
            _ => {}
        }
    }
    Ok(total)
}

/// The `locale` query parameter and the `X-Appwrite-Locale` header, in the
/// order the reference reads them.
fn locale_params(request: &Request) -> Result<(String, String)> {
    let header = request.headers().get("x-appwrite-locale")?.unwrap_or_default();
    let query = request
        .url()?
        .query_pairs()
        .filter(|(key, _)| key == "locale")
        .last()
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default();
    Ok((header, query))
}

/// The reference precedence for the locale API and session country names: an
/// explicit query parameter wins, then the header, then the instance default.
fn explicit<'a>(query: &'a str, header: &'a str, default: &'a str) -> &'a str {
    let requested = if query.is_empty() { header } else { query };
    if catalog_code(requested).is_some() { requested } else { default }
}

/// The canonical spelling of a supported code, compared case-insensitively as
/// HTTP tags are.
fn catalog_code(value: &str) -> Option<&'static str> {
    if value.is_empty() {
        return None;
    }
    CATALOG.codes.iter().find(|code| code.code.eq_ignore_ascii_case(value)).map(|code| code.code.as_str())
}

/// The negotiation used where the Worker chooses a language on the caller's
/// behalf (transactional mail): an explicit query parameter, then
/// `X-Appwrite-Locale`, then the best supported `Accept-Language` entry, then
/// `APP_LOCALE`, then English.
pub(crate) fn negotiate(query: &str, header: &str, accept: &str, default: &str) -> String {
    let requested = if query.is_empty() { header } else { query };
    if let Some(code) = catalog_code(requested) {
        return code.to_owned();
    }
    if let Some(code) = accept_language(accept, default) {
        return code;
    }
    catalog_code(default).unwrap_or(FALLBACK).to_owned()
}

/// The best supported language range of an `Accept-Language` value.
///
/// Entries are ordered by descending quality, then by their position in the
/// header, as RFC 9110 asks. A malformed quality or `q=0` excludes that entry.
/// Matching accepts the exact code, the base language (`fr-CA` to `fr`) and,
/// for a language with only regional catalog entries (`zh-Hans`), the first
/// such entry in catalog order. `*` selects the default locale.
fn accept_language(value: &str, default: &str) -> Option<String> {
    let mut ranges: Vec<(f32, &str)> = Vec::new();
    for entry in value.split(',') {
        let mut parts = entry.split(';');
        let range = parts.next().unwrap_or_default().trim();
        if range.is_empty() {
            continue;
        }
        let mut quality = 1.0f32;
        for parameter in parts {
            let Some((name, value)) = parameter.split_once('=') else { continue };
            if !name.trim().eq_ignore_ascii_case("q") {
                continue;
            }
            match value.trim().trim_matches('"').parse::<f32>() {
                Ok(parsed) if (0.0..=1.0).contains(&parsed) => quality = parsed,
                _ => quality = 0.0,
            }
        }
        if quality > 0.0 {
            ranges.push((quality, range));
        }
    }
    ranges.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (_, range) in ranges {
        if range == "*" {
            return Some(catalog_code(default).unwrap_or(FALLBACK).to_owned());
        }
        if let Some(code) = match_range(range) {
            return Some(code);
        }
    }
    None
}

fn match_range(range: &str) -> Option<String> {
    let range = range.trim().to_ascii_lowercase();
    if let Some(code) = catalog_code(&range) {
        return Some(code.to_owned());
    }
    let (language, _) = range.split_once('-')?;
    if let Some(code) = catalog_code(language) {
        return Some(code.to_owned());
    }
    let prefix = format!("{language}-");
    CATALOG.codes.iter().find(|code| code.code.starts_with(&prefix)).map(|code| code.code.clone())
}

/// `Locale::getText`: the requested language's registered file, then English.
/// An empty text is missing, and an unknown locale falls straight to English.
pub(crate) fn translate(locale: &str, key: &str) -> Option<&'static str> {
    let canonical = catalog_code(locale);
    let dictionary = canonical.and_then(|code| TRANSLATIONS.get(code)).or_else(|| {
        canonical.and_then(|code| code.split_once('-')).and_then(|(language, _)| TRANSLATIONS.get(language))
    });
    dictionary
        .and_then(|values| values.get(key))
        .filter(|value| !value.is_empty())
        .or_else(|| TRANSLATIONS.get(FALLBACK).and_then(|values| values.get(key)).filter(|value| !value.is_empty()))
        .or_else(|| ENGLISH.get(key).filter(|value| !value.is_empty()))
        .map(String::as_str)
}

/// The selected language for a caller who has not chosen one explicitly:
/// `Accept-Language` first, then the instance default.
pub(crate) fn requested_locale(request: &Request, env: &worker::Env) -> Result<String> {
    let (header, query) = locale_params(request)?;
    let accept = request.headers().get("accept-language")?.unwrap_or_default();
    let default = env.var("APP_LOCALE").map_or_else(|_| FALLBACK.to_owned(), |value| value.to_string());
    Ok(negotiate(&query, &header, &accept, &default))
}

pub fn country_name(request: &Request, default: &str, country: &str) -> Result<&'static str> {
    let (header, query) = locale_params(request)?;
    let locale = catalog_code(explicit(&query, &header, default)).unwrap_or(FALLBACK);
    let country = format!("countries.{}", country.to_ascii_lowercase());
    Ok(translate(locale, &country).or_else(|| translate(locale, "locale.country.unknown")).unwrap_or("Unknown"))
}

/// `strtr()`-style interpolation: one pass over `{{name}}`, so a value never
/// introduces another placeholder. Unknown placeholders stay literal.
pub(crate) fn interpolate(template: &str, values: &[(&str, &str)]) -> String {
    let mut rendered = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        rendered.push_str(&rest[..start]);
        let Some(end) = rest[start + 2..].find("}}") else {
            rendered.push_str(&rest[start..]);
            return rendered;
        };
        let key = &rest[start + 2..start + 2 + end];
        match values.iter().find(|(name, _)| !name.is_empty() && *name == key) {
            Some((_, value)) => rendered.push_str(value),
            None => rendered.push_str(&rest[start..start + 2 + end + 2]),
        }
        rest = &rest[start + 2 + end + 2..];
    }
    rendered.push_str(rest);
    rendered
}

fn named_codes(locale: &str, group: &str, codes: &[String], keep_missing: bool) -> Vec<Code> {
    let mut items = Vec::with_capacity(codes.len());
    for code in codes {
        let key = format!("{group}.{}", code.to_ascii_lowercase());
        let name = match translate(locale, &key) {
            Some(name) => name.to_owned(),
            None if keep_missing => format!("{{{{{key}}}}}"),
            None => continue,
        };
        items.push(Code { code: code.clone(), name });
    }
    items.sort_by(|a, b| a.name.cmp(&b.name));
    items
}

fn phones(locale: &str) -> Vec<Value> {
    let mut phones: Vec<_> = CATALOG.phones.iter().collect();
    // PHP asort compares the catalog's numeric strings by value and retains tie order.
    phones.sort_by_key(|(_, number)| number.parse::<u64>().unwrap_or_default());
    phones
        .into_iter()
        .filter_map(|(country, number)| {
            let name = translate(locale, &format!("countries.{}", country.to_ascii_lowercase()))?;
            Some(json!({
                "code": format!("+{number}"),
                "countryCode": country,
                "countryName": name,
            }))
        })
        .collect()
}

fn geo(request: &Request, locale: &str) -> Result<Value> {
    let ip = request
        .headers()
        .get("cf-connecting-ip")?
        .filter(|ip| ip.parse::<IpAddr>().is_ok())
        .unwrap_or_else(|| "0.0.0.0".to_owned());
    let country = request.cf().and_then(|cf| cf.country()).unwrap_or_else(|| "--".to_owned()).to_ascii_uppercase();
    let continent = request.cf().and_then(|cf| cf.continent()).unwrap_or_else(|| "--".to_owned()).to_ascii_uppercase();
    let unknown = translate(locale, "locale.country.unknown").unwrap_or("");
    let country_name = translate(locale, &format!("countries.{}", country.to_ascii_lowercase())).unwrap_or(unknown);
    let continent_name =
        translate(locale, &format!("continents.{}", continent.to_ascii_lowercase())).unwrap_or(unknown);
    let currency = CATALOG
        .currencies
        .iter()
        .find(|currency| currency.locations.iter().any(|location| location == &country))
        .map_or("", |currency| currency.code.as_str());

    Ok(json!({
        "ip": ip,
        "countryCode": country,
        "country": country_name,
        "continentCode": continent,
        "continent": continent_name,
        "eu": CATALOG.eu.contains(&country),
        "currency": currency,
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{FALLBACK, accept_language, catalog_code, interpolate, negotiate, translate};

    #[test]
    fn explicit_locale_precedes_accept_language() {
        assert_eq!(negotiate("es", "fr", "de-DE,de;q=0.9", "en"), "es");
        assert_eq!(negotiate("", "fr", "de-DE,de;q=0.9", "en"), "fr");
        assert_eq!(negotiate("", "", "de-DE,de;q=0.9", "en"), "de");
        assert_eq!(negotiate("", "", "", "fr"), "fr");
        assert_eq!(negotiate("", "", "", "unknown"), FALLBACK);
    }

    #[test]
    fn unsupported_explicit_locale_falls_through() {
        assert_eq!(negotiate("xx", "fr", "de", "en"), "de");
        assert_eq!(negotiate("", "xx", "de", "en"), "de");
        assert_eq!(negotiate("xx", "fr", "", "en"), FALLBACK);
    }

    #[test]
    fn accept_language_orders_by_quality_and_position() {
        assert_eq!(accept_language("fr;q=0.5, de;q=0.9, es", "en").as_deref(), Some("es"));
        assert_eq!(accept_language("fr;q=0.9, de;q=0.9", "en").as_deref(), Some("fr"));
        assert_eq!(accept_language("zz, *;q=0.1", "it").as_deref(), Some("it"));
        assert_eq!(accept_language("*", "unknown").as_deref(), Some(FALLBACK));
    }

    #[test]
    fn accept_language_matches_exact_base_and_region() {
        assert_eq!(accept_language("fr-CA", "en").as_deref(), Some("fr-ca"));
        assert_eq!(accept_language("fr-FR", "en").as_deref(), Some("fr"));
        assert_eq!(accept_language("zh-Hans", "en").as_deref(), Some("zh-cn"));
        assert_eq!(accept_language("EN-us,en;q=0.9", "en").as_deref(), Some("en-us"));
        assert_eq!(accept_language("xx, yy;q=0.9", "en"), None);
    }

    #[test]
    fn accept_language_ignores_zero_and_malformed_quality() {
        assert_eq!(accept_language("fr;q=0, de;q=0.1", "en").as_deref(), Some("de"));
        assert_eq!(accept_language("fr;q=oops, de", "en").as_deref(), Some("de"));
        assert_eq!(accept_language("fr;q=3, de", "en").as_deref(), Some("de"));
        assert_eq!(accept_language("", "en"), None);
    }

    #[test]
    fn interpolation_is_one_pass() {
        assert_eq!(interpolate("x {{a}} y", &[("a", "{{b}}"), ("b", "end")]), "x {{b}} y");
        assert_eq!(interpolate("{{a}} {{a}}", &[("a", "v")]), "v v");
        assert_eq!(interpolate("{{unknown}}", &[("a", "v")]), "{{unknown}}");
        assert_eq!(interpolate("{{open", &[]), "{{open");
        assert_eq!(interpolate("{{}}", &[("", "empty")]), "{{}}");
    }

    #[test]
    fn catalog_codes_are_case_insensitive() {
        assert_eq!(catalog_code("FR"), Some("fr"));
        assert_eq!(catalog_code("fr-ca"), Some("fr-ca"));
        assert_eq!(catalog_code("xx"), None);
        assert_eq!(catalog_code(""), None);
    }

    #[test]
    fn translations_fall_back_to_english_per_key() {
        let english = translate("en", "emails.verification.subject").expect("English subject");
        // `fr` has its own file; `fr-ca` reuses it, as `app/init/locales.php` does.
        assert_eq!(translate("fr", "emails.verification.subject"), Some("Vérification du compte"));
        assert_eq!(translate("fr-ca", "emails.verification.subject"), Some("Vérification du compte"));
        // `he.json` has its own `otpSession.subject` but leaves `otpVerification.subject`
        // out; the missing key resolves to the English text rather than a placeholder.
        assert_eq!(translate("he", "emails.otpSession.subject"), Some("התחברות למערכת {{project}}"));
        assert_eq!(
            translate("he", "emails.otpVerification.subject"),
            Some(translate("en", "emails.otpVerification.subject").unwrap())
        );
        assert_eq!(translate("en", "emails.otpVerification.subject"), Some("Verify your email for {{project}}"));
        assert_eq!(
            translate("ar-ma", "emails.magicSession.optionButton"),
            Some(translate("en", "emails.magicSession.optionButton").unwrap())
        );
        assert_eq!(translate("unknown", "emails.verification.subject"), Some(english));
    }

    #[test]
    fn every_published_mail_key_resolves_for_every_locale() {
        const TEMPLATES: [&str; 9] = [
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
        const FIELDS: [&str; 9] =
            ["subject", "preview", "hello", "body", "footer", "thanks", "buttonText", "signature", "securityPhrase"];
        let english: BTreeMap<String, String> = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../app/config/locale/translations/en.json"
        )))
        .unwrap();
        for code in super::CATALOG.codes.iter().map(|code| code.code.as_str()) {
            for template in TEMPLATES {
                for field in FIELDS {
                    let key = format!("emails.{template}.{field}");
                    let resolved = translate(code, &key);
                    if english.get(&key).is_some_and(|text| !text.is_empty()) {
                        assert!(resolved.is_some_and(|text| !text.is_empty()), "{code} {key}");
                    } else {
                        // This family does not publish the field (for example
                        // `recovery` has no `securityPhrase`).
                        assert!(resolved.is_none(), "{code} must not invent {key}");
                    }
                }
            }
        }
    }

    #[test]
    fn country_and_continent_catalogs_are_complete() {
        for code in super::CATALOG.codes.iter().map(|code| code.code.as_str()) {
            for country in &super::CATALOG.countries {
                let key = format!("countries.{}", country.to_ascii_lowercase());
                assert!(translate(code, &key).is_some(), "{code} {key}");
            }
            for continent in &super::CATALOG.continents {
                let key = format!("continents.{}", continent.to_ascii_lowercase());
                assert!(translate(code, &key).is_some(), "{code} {key}");
            }
            assert!(translate(code, "locale.country.unknown").is_some(), "{code} unknown country");
        }
    }
}
