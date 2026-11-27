use std::{borrow::Cow, sync::LazyLock};

use argon2::{Params, PasswordHash};
use base64::{Engine, engine::general_purpose::STANDARD_PAD_INDIFFERENT};
use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{Grant, KEY_ACTIVE, duplicate};
use crate::{
    access::Denial,
    account::{
        authenticate::{account_profile, contact_target, email_policy, valid_email},
        input, invalid_parameter, iso, password, policy,
        sessions::private_json,
    },
    databases::valid_id,
    http, identifiers,
};

#[derive(Clone, Copy)]
pub(crate) enum Format {
    Plain,
    Argon2,
    Bcrypt,
    Md5,
    Sha,
    PHPass,
    Scrypt,
    ScryptModified,
}

impl Format {
    pub(super) fn lookup(path: &str) -> Option<Self> {
        Some(match path {
            "argon2" => Self::Argon2,
            "bcrypt" => Self::Bcrypt,
            "md5" => Self::Md5,
            "sha" => Self::Sha,
            "phpass" => Self::PHPass,
            "scrypt" => Self::Scrypt,
            "scrypt-modified" => Self::ScryptModified,
            _ => return None,
        })
    }

    fn algorithm(self) -> &'static str {
        match self {
            Self::Plain | Self::Argon2 => "argon2",
            Self::Bcrypt => "bcrypt",
            Self::Md5 => "md5",
            Self::Sha => "sha",
            Self::PHPass => "phpass",
            Self::Scrypt => "scrypt",
            Self::ScryptModified => "scryptMod",
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    #[serde(default)]
    user_id: String,
    name: Option<String>,
    email: Option<String>,
    phone: Option<String>,
    password: Option<String>,
    password_version: Option<String>,
    password_salt: Option<String>,
    password_cpu: Option<u32>,
    password_memory: Option<u32>,
    password_parallel: Option<u32>,
    password_length: Option<u32>,
    password_salt_separator: Option<String>,
    password_signer_key: Option<String>,
}

pub(super) async fn respond(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant,
    format: Format,
) -> Result<Response> {
    let body = match input::<Input>(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    if body.user_id != "unique()" && !valid_id(&body.user_id) {
        return invalid_parameter("userId", "Value is not a valid identifier");
    }
    let name = body.name.as_deref().unwrap_or_default();
    if name.chars().count() > 128 || name.contains('\0') {
        return invalid_parameter("name", "Value must be at most 128 characters");
    }
    let plain = matches!(format, Format::Plain);
    let email = match body.email.as_deref() {
        None if plain => None,
        Some(address) if valid_email(address).is_some() => valid_email(address),
        _ => return invalid_parameter("email", "Value must be a valid email address"),
    };
    let email_text = email.as_ref().map(|email| String::from_utf8_lossy(email.get()));
    let phone = if plain { body.phone.as_deref() } else { None };
    if phone.is_some_and(|value| !valid_phone(value)) {
        return invalid_parameter("phone", "Phone number must start with a '+' can have a maximum of fifteen digits.");
    }
    let Some(policy_document) = policy::policy_document(db, &grant.project).await? else {
        return Denial::ProjectNotFound.response();
    };
    let settings: policy::Policy = serde_json::from_str(&policy_document)?;
    let pass = body.password.as_deref().filter(|value| !value.is_empty());
    if plain && pass.is_some_and(|value| !settings.password_format(value)) {
        return invalid_parameter("password", "Password does not meet the project's strength requirements");
    }
    if !plain && !pass.is_some_and(policy::valid_password_length) {
        return invalid_parameter("password", "Password must be between 8 and 256 characters long.");
    }
    let options = match hash_options(format, &body, pass.unwrap_or_default()) {
        Ok(value) => value,
        Err((field, description)) => return invalid_parameter(field, description),
    };
    let user = if body.user_id == "unique()" { identifiers::unique()? } else { body.user_id };
    let email_address = email_text.as_deref().unwrap_or_default();
    if pass.is_some_and(|secret| {
        settings.personal_password_for_account(secret, &user, email_address, name, phone.unwrap_or_default(), plain)
    }) {
        return super::personal_password_error();
    }
    let now = Date::now().as_millis() as i64;
    let stamp = iso(now)?;
    let mut profile = account_profile(&user, name, email_text.as_deref(), now)?;
    profile["passwordUpdate"] = if pass.is_some() { json!(stamp) } else { json!("") };
    profile["passwordPwned"] = Value::Null;
    for key in ["emailCanonical", "emailIsCanonical", "emailIsCorporate", "emailIsDisposable", "emailIsFree"] {
        profile[key] = Value::Null;
    }
    if let Some(phone) = phone {
        profile["phone"] = json!(phone);
        let target = contact_target(&user, "sms", phone, &stamp)?;
        profile["targets"].as_array_mut().expect("user targets are an array").push(target);
    }
    if let Some(email) = &email {
        let metadata = match email_policy(email, &settings)? {
            Ok(value) => value,
            Err(response) => return Ok(response),
        };
        profile.as_object_mut().expect("user profile is an object").extend(metadata);
    }
    if plain && pass.is_some() {
        let breach = match policy::read_breach(&settings, env, pass.unwrap_or_default())? {
            Ok(result) => result,
            Err(response) => return Ok(response),
        };
        if settings.reject_pwned_users(breach) {
            return policy::pwned_error();
        }
        profile["passwordPwned"] = json!(breach);
    }
    let hash = match (plain, pass) {
        (true, Some(pass)) => Some(Cow::Owned(password::hash(pass)?)),
        (false, Some(hash)) => Some(Cow::Borrowed(hash)),
        (_, None) => None,
    };
    let history = if settings.password_history.unwrap_or_default() > 0 {
        hash.as_deref().map_or_else(|| "[]".to_owned(), |value| json!([value]).to_string())
    } else {
        "[]".to_owned()
    };
    let account = profile.to_string();
    let model = grant.read_model();
    let bindings = grant.bindings();
    let user_key = D1Type::Text(&user);
    let insert = db
        .prepare(format!(
            "INSERT INTO platform_users (project_id, id, enabled, password_reset_required, minimum_factors,
                                     prefs, account_profile, email, password_hash, password_algorithm,
                                     password_options, password_changed_at_ms, password_history)
         SELECT p.id, ?5, 1, 0, 1, '{{}}', ?6, ?7, ?8, ?9, ?10,
                iif(?8 IS NULL, NULL, ?11), ?12
         FROM platform_projects p WHERE p.id = ?1 AND p.auth_policy = ?13 AND {KEY_ACTIVE}
           AND NOT EXISTS (SELECT 1 FROM platform_identity_emails e WHERE e.project_id = ?1 AND e.email = ?7)
         ON CONFLICT DO NOTHING RETURNING {model} AS response",
        ))
        .bind_refs(bindings.iter().chain([
            &user_key,
            &D1Type::Text(&account),
            &email_text.as_deref().map_or(D1Type::Null, D1Type::Text),
            &hash.as_deref().map_or(D1Type::Null, D1Type::Text),
            &D1Type::Text(format.algorithm()),
            &D1Type::Text(&options),
            &D1Type::Real(now as f64),
            &D1Type::Text(&history),
            &D1Type::Text(&policy_document),
        ]))?;
    let audit = db.prepare(
        "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
         SELECT ?1, '', 'users.' || ?2 || '.create', 'user.create', 'user/' || ?2,
                json_remove(?3, '$.targets'), ?4 WHERE changes() = 1",
    ).bind_refs([
        &D1Type::Text(&grant.project), &user_key, &D1Type::Text(&account), &D1Type::Text(&stamp),
    ])?;
    let result = db.batch(vec![insert, audit]).await?;
    let [inserted, _] = result.as_slice() else {
        return Err(worker::Error::RustError("unexpected Users creation result count".into()));
    };
    #[derive(Deserialize)]
    struct Row {
        response: String,
    }
    let Some(row) = inserted.results::<Row>()?.into_iter().next() else {
        return rejected(db, grant, &user, email_text.as_deref(), phone).await;
    };
    private_json(&serde_json::from_str(&row.response)?, 201)
}

async fn rejected(
    db: &D1Database,
    grant: &Grant,
    user: &str,
    email: Option<&str>,
    phone: Option<&str>,
) -> Result<Response> {
    #[derive(Deserialize)]
    struct Cause {
        identity: u8,
        duplicate: u8,
    }

    let cause = db
        .prepare(format!(
        "SELECT EXISTS (SELECT 1 FROM platform_identity_emails e WHERE e.project_id = ?1 AND e.email = ?6) AS identity,
                EXISTS (SELECT 1 FROM platform_users u WHERE u.project_id = ?1 AND
                   (u.id = ?5 OR u.email = ?6 OR json_extract(u.account_profile, '$.phone') = ?7)) AS duplicate
         WHERE {KEY_ACTIVE}",
    ))
        .bind_refs(grant.bindings().iter().chain([
            &D1Type::Text(user),
            &email.map_or(D1Type::Null, D1Type::Text),
            &phone.map_or(D1Type::Null, D1Type::Text),
        ]))?
        .first::<Cause>(None)
        .await?;
    match cause {
        Some(cause) if cause.identity != 0 => http::error(
            409,
            "user_email_already_exists",
            "A user with the same email already exists in the current project.",
        ),
        Some(cause) if cause.duplicate != 0 => duplicate(),
        _ => Denial::Unauthorized.response(),
    }
}

fn hash_options(format: Format, body: &Input, hash: &str) -> std::result::Result<String, (&'static str, &'static str)> {
    let invalid_hash = ("password", "Value is not a valid hash for this algorithm");
    let options = match format {
        Format::Plain => return Ok(password::current_options().to_owned()),
        Format::Argon2 => {
            if !valid_argon2(hash) {
                return Err(invalid_hash);
            }
            let parsed = PasswordHash::new(hash).map_err(|_| invalid_hash)?;
            Params::try_from(&parsed).map_err(|_| invalid_hash)?;
            json!({"type":"argon2","memory_cost":65536,"time_cost":4,"threads":3})
        }
        Format::Bcrypt => {
            if !valid_bcrypt(hash) {
                return Err(invalid_hash);
            }
            json!({"type":"bcrypt","cost":8})
        }
        Format::Md5 => json!({"type":"md5"}),
        Format::Sha => {
            let version = body.password_version.as_deref().filter(|value| !value.is_empty()).unwrap_or("sha256");
            if !matches!(
                version,
                "sha1"
                    | "sha224"
                    | "sha256"
                    | "sha384"
                    | "sha512/224"
                    | "sha512/256"
                    | "sha512"
                    | "sha3-224"
                    | "sha3-256"
                    | "sha3-384"
                    | "sha3-512"
            ) {
                return Err(("passwordVersion", "Value is not a supported SHA version"));
            }
            json!({"version":version})
        }
        Format::PHPass => {
            const ALPHABET: &[u8] = utopia_auth::phpass::ITOA64;
            let bytes = hash.as_bytes();
            if !valid_bcrypt(hash)
                && !(bytes.len() == 34
                    && matches!(&bytes[..3], b"$P$" | b"$H$")
                    && ALPHABET[7..=16].contains(&bytes[3])
                    && bytes[4..].iter().all(|byte| ALPHABET.contains(byte)))
            {
                return Err(invalid_hash);
            }
            json!({"type":"phpass","iteration_count_log2":8,"portable_hashes":false})
        }
        Format::Scrypt => {
            let salt = body.password_salt.as_deref().unwrap_or_default();
            if salt.is_empty() || salt == "0" || salt.chars().count() > 128 {
                return Err(("passwordSalt", "Salt cannot be empty or exceed 128 characters"));
            }
            let cpu = body.password_cpu.unwrap_or(8);
            let memory = body.password_memory.unwrap_or(14);
            let parallel = body.password_parallel.unwrap_or(1);
            let length = body.password_length.unwrap_or(64);
            if !(2..=65_536).contains(&cpu) || !cpu.is_power_of_two() {
                return Err(("passwordCpu", "CPU cost must be > 1 and a power of 2"));
            }
            if !(1..=16).contains(&memory) {
                return Err(("passwordMemory", "Value must be between 1 and 16"));
            }
            if !(1..=4).contains(&parallel) {
                return Err(("passwordParallel", "Value must be between 1 and 4"));
            }
            if !(16..=128).contains(&length) {
                return Err(("passwordLength", "Value must be between 16 and 128"));
            }
            json!({"type":"scrypt","costCpu":cpu,"costMemory":memory,"costParallel":parallel,"length":length,"salt":salt})
        }
        Format::ScryptModified => {
            let decode = |value: &str, required, field| {
                if value.len() > 128
                    || (required && value.is_empty())
                    || STANDARD_PAD_INDIFFERENT.decode(value).is_err()
                {
                    return Err((field, "Value must be base64 encoded"));
                }
                Ok(())
            };
            let salt = body.password_salt.as_deref().unwrap_or_default();
            let Some(separator) = body.password_salt_separator.as_deref() else {
                return Err(("passwordSaltSeparator", "Value is required"));
            };
            let signer = body.password_signer_key.as_deref().unwrap_or_default();
            decode(salt, true, "passwordSalt")?;
            decode(separator, false, "passwordSaltSeparator")?;
            decode(signer, true, "passwordSignerKey")?;
            json!({"type":"scryptMod","salt":salt,"saltSeparator":separator,"signerKey":signer})
        }
    };
    Ok(options.to_string())
}

fn valid_argon2(hash: &str) -> bool {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let parts: Vec<&str> = hash.split('$').collect();
    if parts.len() != 6
        || !parts[0].is_empty()
        || !matches!(parts[1], "argon2i" | "argon2id")
        || !matches!(parts[2], "v=16" | "v=19")
    {
        return false;
    }
    let valid_part = |value: &str, minimum: usize| {
        let bytes = value.as_bytes();
        !bytes.is_empty()
            && bytes.len() % 4 != 1
            && bytes.iter().all(|byte| ALPHABET.contains(byte))
            && bytes.len() * 3 / 4 >= minimum
    };
    if !valid_part(parts[4], 8) || !valid_part(parts[5], 4) {
        return false;
    }
    let costs: Vec<&str> = parts[3].split(',').collect();
    if costs.len() != 3 {
        return false;
    }
    let mut values = [0_u32; 3];
    for (index, (cost, prefix)) in costs.iter().zip(["m=", "t=", "p="]).enumerate() {
        let Some(value) = cost
            .strip_prefix(prefix)
            .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        else {
            return false;
        };
        let Ok(value) = value.parse::<u32>() else {
            return false;
        };
        values[index] = value;
    }
    let [memory, time, threads] = values;
    (1..=262_144).contains(&memory) && (1..=10).contains(&time) && (1..=16).contains(&threads) && memory >= 8 * threads
}

fn valid_bcrypt(hash: &str) -> bool {
    let bytes = hash.as_bytes();
    bytes.len() == 60
        && matches!(&bytes[..4], b"$2a$" | b"$2b$" | b"$2x$" | b"$2y$")
        && bytes[6] == b'$'
        && std::str::from_utf8(&bytes[4..6])
            .ok()
            .and_then(|cost| cost.parse::<u8>().ok())
            .is_some_and(|cost| (4..=15).contains(&cost))
        && bytes[7..].iter().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'/'))
}

pub(crate) fn valid_phone(value: &str) -> bool {
    const SOURCE: &str = include_str!("../../../../../../packages/messaging/src/Adapter/SMS/GEOSMS/CallingCode.php");
    static CODES: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
        let (constants, mapping) =
            SOURCE.split_once("const CODES = [").expect("calling codes are declared in the reference");
        constants
            .lines()
            .filter_map(|line| {
                let declaration = line.trim().strip_prefix("public const ")?;
                let (name, code) = declaration.split_once(" = '")?;
                mapping.contains(&format!("self::{name} => true,")).then(|| code.trim_end_matches("';"))
            })
            .collect()
    });
    let Some(digits) = value.strip_prefix('+') else {
        return false;
    };
    (7..=15).contains(&digits.len())
        && !digits.starts_with('0')
        && digits.bytes().all(|digit| digit.is_ascii_digit())
        && CODES.iter().any(|code| digits.starts_with(code))
}
