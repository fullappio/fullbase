use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use worker::{Request, Response, Result};

use crate::http;

static CATALOG: LazyLock<Catalog> =
    LazyLock::new(|| serde_json::from_str(include_str!("../data/locale.json")).expect("invalid locale catalog"));
static TRANSLATIONS: LazyLock<BTreeMap<String, BTreeMap<String, String>>> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/geo-translations.json")))
        .expect("invalid translations")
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
        let header = request.headers().get("x-appwrite-locale")?.unwrap_or_default();
        let url = request.url()?;
        let mut requested = header.as_str().into();
        let mut total = None;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "locale" => requested = value,
                "total" => total = Some(value),
                "total[]" => total = Some("[]".into()),
                _ => {}
            }
        }

        let locale = if CATALOG.codes.iter().any(|item| item.code == requested) { &requested } else { default_locale };
        if matches!(self, Self::Geo) {
            return http::json_response(&geo(request, locale)?);
        }

        let total = match total.as_deref() {
            None | Some("true" | "1") => true,
            Some("false" | "0") => false,
            _ => {
                return http::error(
                    400,
                    "general_argument_invalid",
                    "Invalid `total` param: Value must be a valid boolean",
                );
            }
        };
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

pub(crate) fn translate(locale: &str, key: &str) -> Option<&'static str> {
    let dictionary =
        TRANSLATIONS.get(locale).or_else(|| locale.get(..2).and_then(|language| TRANSLATIONS.get(language)));
    dictionary
        .and_then(|values| values.get(key))
        .filter(|value| !value.is_empty())
        .or_else(|| TRANSLATIONS.get("en").and_then(|values| values.get(key)).filter(|value| !value.is_empty()))
        .map(String::as_str)
}

pub(crate) fn requested_locale(request: &Request, env: &worker::Env) -> Result<String> {
    let header = request.headers().get("x-appwrite-locale")?.unwrap_or_default();
    let query = request
        .url()?
        .query_pairs()
        .filter(|(key, _)| key == "locale")
        .last()
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default();
    let requested = if query.is_empty() { header } else { query };
    if CATALOG.codes.iter().any(|item| item.code == requested) {
        return Ok(requested);
    }
    Ok(env.var("APP_LOCALE")?.to_string())
}

pub fn country_name(request: &Request, default: &str, country: &str) -> Result<&'static str> {
    let header = request.headers().get("x-appwrite-locale")?.unwrap_or_default();
    let query = request
        .url()?
        .query_pairs()
        .filter(|(key, _)| key == "locale")
        .last()
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default();
    let requested = if query.is_empty() { header } else { query };
    let locale = if CATALOG.codes.iter().any(|item| item.code == requested) { requested.as_str() } else { default };
    let country = format!("countries.{}", country.to_ascii_lowercase());
    Ok(translate(locale, &country).or_else(|| translate(locale, "locale.country.unknown")).unwrap_or("Unknown"))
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
