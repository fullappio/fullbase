use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};

use base64::{Engine, engine::general_purpose::STANDARD_PAD_INDIFFERENT};
use serde::Deserialize;
use serde_json::{Map, Value};
use utopia_auth::phpass::ITOA64;

use crate::{
    Result,
    databases::{Sequence, parse_sequence},
    projects::{literal, nullable_number, timestamp},
};

mod identities;
mod mfa;
pub(crate) mod passkeys;
pub(crate) mod secrets;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserRecord {
    project_id: String,
    user: User,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct User {
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "$sequence")]
    sequence: Option<Sequence>,
    status: bool,
    #[serde(default)]
    reset: bool,
    #[serde(default)]
    mfa: bool,
    #[serde(default)]
    email_verification: bool,
    #[serde(default)]
    phone_verification: bool,
    #[serde(default)]
    authenticators: Vec<Authenticator>,
    #[serde(default)]
    memberships: Vec<Membership>,
    #[serde(default)]
    prefs: Value,
    #[serde(default)]
    sessions: Vec<Session>,
    #[serde(flatten)]
    fields: Map<String, Value>,
}

#[derive(Deserialize)]
struct Authenticator {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    verified: bool,
    #[serde(rename = "$id")]
    id: Option<String>,
    #[serde(rename = "$createdAt")]
    created_at: Option<String>,
    #[serde(rename = "$updatedAt")]
    updated_at: Option<String>,
    name: Option<String>,
    identifier: Option<String>,
    #[serde(rename = "accessedAt")]
    accessed_at: Option<String>,
    #[serde(default)]
    data: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Membership {
    #[serde(rename = "$id")]
    id: String,
    team_id: String,
    #[serde(rename = "$sequence")]
    sequence: Option<Sequence>,
    #[serde(rename = "$createdAt")]
    created_at: Option<String>,
    #[serde(rename = "$updatedAt")]
    updated_at: Option<String>,
    invited: Option<String>,
    joined: Option<String>,
    secret: Option<Value>,
    #[serde(default)]
    confirm: bool,
    #[serde(default)]
    roles: Vec<String>,
}

#[derive(Deserialize)]
struct Session {
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "$sequence")]
    sequence: Option<Sequence>,
    #[serde(rename = "$createdAt")]
    created_at: String,
    secret: Value,
    expire: String,
    provider: String,
    factors: Vec<String>,
    #[serde(flatten)]
    fields: Map<String, Value>,
}

struct UserRows {
    record: UserRecord,
    sequence: Option<i64>,
    created_at: Option<i64>,
    preferences: String,
    account_profile: String,
    alerts_unsubscribed: String,
    memberships: Vec<MembershipRow>,
    sessions: Vec<SessionRow>,
    target_sessions: Vec<(String, String)>,
    tokens: Option<Vec<AccountToken>>,
    credentials: Credentials,
    identities: Option<identities::Snapshot>,
    mfa: mfa::MfaRows,
    passkeys: Vec<passkeys::Passkey>,
}

struct SessionRow {
    id: String,
    digest: String,
    created_at: i64,
    expires_at: i64,
    factors: usize,
    response: String,
    provider_credentials: Option<String>,
    mfa_checked_at: Option<i64>,
    device_id: String,
    source_sequence: Option<i64>,
}

struct AccountToken {
    id: String,
    kind: &'static str,
    proof: String,
    expiry: i64,
    created_at: i64,
    model: String,
}

struct MembershipRow {
    id: String,
    team: String,
    roles: String,
    confirmed: bool,
    created: String,
    updated: String,
    invited: String,
    joined: Option<String>,
    sequence: Option<i64>,
    digest: Option<String>,
}

struct Credentials {
    email: String,
    hash: String,
    algorithm: String,
    options: String,
    changed_at: Option<i64>,
    history: String,
}

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut records = BTreeMap::new();
    let mut membership_ids = BTreeSet::new();
    let mut emails = BTreeMap::new();
    let mut phones = BTreeMap::new();
    for (line, item) in input.lines().enumerate() {
        let item = item?;
        let line = line + 1;
        if item.trim().is_empty() {
            continue;
        }
        let record: UserRecord = serde_json::from_str(&item)
            .map_err(|err| format!("user record {line}: invalid JSON at column {}", err.column()))?;
        let key = (record.project_id.clone(), record.user.id.clone());
        let rows = prepare(record, line)?;
        for member in &rows.memberships {
            if !membership_ids.insert((key.0.clone(), member.id.clone())) {
                return Err(format!("user record {line}: duplicate membership ID in project").into());
            }
        }
        if !rows.credentials.email.is_empty()
            && emails.insert((key.0.clone(), rows.credentials.email.clone()), line).is_some()
        {
            return Err(format!("user record {line}: duplicate email in project").into());
        }
        let phone = rows.record.user.fields.get("phone").and_then(Value::as_str).unwrap_or_default();
        if !phone.is_empty() && phones.insert((key.0.clone(), phone.to_owned()), line).is_some() {
            return Err(format!("user record {line}: duplicate phone in project").into());
        }
        if records.insert(key, rows).is_some() {
            return Err(format!("user record {line}: duplicate user in project").into());
        }
    }

    let mut users = records.values().collect::<Vec<_>>();
    // Imported sequences take precedence over chronological fallback for older exports.
    users.sort_by(|left, right| {
        (&left.record.project_id, left.sequence.is_none(), left.sequence, left.created_at, &left.record.user.id).cmp(&(
            &right.record.project_id,
            right.sequence.is_none(),
            right.sequence,
            right.created_at,
            &right.record.user.id,
        ))
    });
    for rows in users {
        let project = literal(&rows.record.project_id);
        let user = &rows.record.user;
        let id = literal(&user.id);
        let prefs = literal(&rows.preferences);
        let account = literal(&rows.account_profile);
        let alerts_unsubscribed = literal(&rows.alerts_unsubscribed);
        let credentials = &rows.credentials;
        let email = optional_literal(&credentials.email);
        let hash = optional_literal(&credentials.hash);
        let algorithm = literal(&credentials.algorithm);
        let options = literal(&credentials.options);
        let changed_at = nullable_number(credentials.changed_at);
        let history = literal(&credentials.history);
        let sequence = nullable_number(rows.sequence);
        let enabled = u8::from(user.status);
        let reset = u8::from(user.reset);
        let totp_verified = rows.mfa.verified();
        let minimum_factors =
            if user.mfa && (user.email_verification || user.phone_verification || totp_verified) { 2 } else { 1 };
        // Replacing imported sessions must leave the incoming snapshot's targets available for rebinding.
        if !rows.target_sessions.is_empty() || user.fields.contains_key("targets") {
            writeln!(
                output,
                "DELETE FROM platform_messaging_target_sessions WHERE project_id={project} AND user_id={id};"
            )?;
        }
        writeln!(
            output,
            "INSERT INTO platform_users (project_id, id, enabled, password_reset_required, minimum_factors, prefs, account_profile, alerts_unsubscribed, email, password_hash, password_algorithm, password_options, password_changed_at_ms, password_history, source_sequence) VALUES ({project}, {id}, {enabled}, {reset}, {minimum_factors}, {prefs}, {account}, {alerts_unsubscribed}, {email}, {hash}, {algorithm}, {options}, {changed_at}, {history}, {sequence}) ON CONFLICT(project_id, id) DO UPDATE SET enabled = excluded.enabled, password_reset_required = excluded.password_reset_required, minimum_factors = excluded.minimum_factors, prefs = excluded.prefs, account_profile = excluded.account_profile, alerts_unsubscribed = excluded.alerts_unsubscribed, email = excluded.email, password_hash = excluded.password_hash, password_algorithm = excluded.password_algorithm, password_options = excluded.password_options, password_changed_at_ms = excluded.password_changed_at_ms, password_history = excluded.password_history, source_sequence = coalesce(excluded.source_sequence, platform_users.source_sequence);"
        )?;
        writeln!(output, "DELETE FROM platform_memberships WHERE project_id = {project} AND user_id = {id};")?;
        for member in &rows.memberships {
            let member_id = literal(&member.id);
            let team = literal(&member.team);
            let roles = literal(&member.roles);
            let confirmed = u8::from(member.confirmed);
            let created = literal(&member.created);
            let updated = literal(&member.updated);
            let invited = literal(&member.invited);
            let joined = optional_literal(member.joined.as_deref().unwrap_or_default());
            let sequence = nullable_number(member.sequence);
            let digest = optional_literal(member.digest.as_deref().unwrap_or_default());
            writeln!(output, "INSERT INTO platform_memberships (project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at,source_sequence,invite_digest)
                VALUES ({project},{member_id},{team},{id},{roles},{confirmed},{created},{updated},{invited},{joined},{sequence},{digest});")?;
        }
        rows.mfa.write_sql(&mut output, &project, &id)?;
        passkeys::write_sql(&rows.passkeys, &mut output, &project, &id)?;
        if let Some(tokens) = &rows.tokens {
            writeln!(output, "DELETE FROM platform_account_tokens WHERE project_id={project} AND user_id={id};")?;
            writeln!(output, "DELETE FROM platform_passkey_tokens WHERE project_id={project} AND user_id={id};")?;
            writeln!(
                output,
                "DELETE FROM platform_oauth2_login_proofs WHERE project_id={project} AND user_id={id}
                AND provider IS NULL AND consumed_at_ms IS NULL;"
            )?;
            for token in tokens {
                let token_id = literal(&token.id);
                let kind = literal(token.kind);
                let proof = literal(&token.proof);
                let expiry = token.expiry;
                if token.kind == "oauth2" {
                    let created = token.created_at;
                    let expiry = expiry.min(created.saturating_add(60_000));
                    writeln!(
                        output,
                        "INSERT INTO platform_oauth2_login_proofs(project_id,user_id,id,proof_digest,created_at_ms,expires_at_ms)
                         VALUES ({project},{id},{token_id},{proof},{created},{expiry}) ON CONFLICT DO NOTHING;"
                    )?;
                    continue;
                }
                if token.kind == "passkey" {
                    writeln!(
                        output,
                        "INSERT INTO platform_passkey_tokens(project_id,user_id,id,proof_digest,expires_at_ms)
                        VALUES ({project},{id},{token_id},{proof},{expiry});"
                    )?;
                    continue;
                }
                let destination = if token.kind == "generic" { "NULL" } else { &email };
                let model = literal(&token.model);
                writeln!(output, "INSERT INTO platform_account_tokens (project_id,user_id,id,kind,proof_digest,destination,expires_at_ms,response)
                    VALUES ({project},{id},{token_id},{kind},{proof},{destination},{expiry},{model});")?;
            }
        }
        if let Some(snapshot) = &rows.identities {
            snapshot.write_sql(&mut output, &project, &id)?;
        }
        writeln!(output, "DELETE FROM platform_sessions WHERE project_id = {project} AND user_id = {id};")?;
        for session in &rows.sessions {
            let session_id = literal(&session.id);
            let digest = &session.digest;
            let created_at = session.created_at;
            let expires_at = session.expires_at;
            let factors = session.factors;
            let response = literal(&session.response);
            let provider_credentials =
                session.provider_credentials.as_deref().map_or_else(|| "NULL".to_owned(), literal);
            let mfa_checked_at = nullable_number(session.mfa_checked_at);
            let device_id = optional_literal(&session.device_id);
            let sequence = nullable_number(session.source_sequence);
            writeln!(
                output,
                "INSERT INTO platform_sessions (project_id, user_id, id, secret_digest, created_at_ms, expires_at_ms, factors, response, mfa_checked_at_ms, device_id, source_session_sequence, provider_credentials) VALUES ({project}, {id}, {session_id}, '{digest}', {created_at}, {expires_at}, {factors}, {response}, {mfa_checked_at}, {device_id}, {sequence}, {provider_credentials});"
            )?;
        }
        for (target, session) in &rows.target_sessions {
            writeln!(
                output,
                "INSERT INTO platform_messaging_target_sessions(project_id,user_id,target_id,session_id)
              VALUES ({project},{id},{},{})
              ON CONFLICT(project_id,user_id,target_id) DO UPDATE SET session_id=excluded.session_id;",
                literal(target),
                literal(session)
            )?;
        }
    }
    output.flush()?;
    Ok(())
}

fn prepare(mut record: UserRecord, line: usize) -> Result<UserRows> {
    if !valid_id(&record.project_id) || !valid_id(&record.user.id) {
        return Err(format!("user record {line}: invalid project or user ID").into());
    }
    let sequence =
        parse_sequence(&record.user.sequence).map_err(|_| format!("user record {line}: invalid sequence"))?;
    if sequence.is_some_and(|sequence| sequence <= 0) {
        return Err(format!("user record {line}: sequence must be positive").into());
    }
    let created_at = string_field(&record.user.fields, "$createdAt", line)?;
    let created_at = (!created_at.is_empty())
        .then(|| timestamp(created_at).map_err(|_| format!("user record {line}: invalid creation date")))
        .transpose()?;

    let prefs = match std::mem::take(&mut record.user.prefs) {
        Value::Object(prefs) => prefs,
        Value::Null => Map::new(),
        Value::Array(items) if items.is_empty() => Map::new(),
        _ => return Err(format!("user record {line}: preferences must be an object").into()),
    };
    let preferences = serde_json::to_string(&prefs)?;
    let account_profile = serde_json::to_string(&profile(&record.user, prefs, line)?)?;
    let alerts_unsubscribed = match record.user.fields.get("alertsUnsubscribed") {
        None | Some(Value::Null) => "[]".to_owned(),
        Some(Value::Array(items)) => {
            for (index, item) in items.iter().enumerate() {
                let entry =
                    item.as_str().filter(|entry| !entry.is_empty() && !entry.contains('\0')).ok_or_else(|| {
                        format!("user record {line}: alertsUnsubscribed[{index}] must be a non-empty string")
                    })?;
                if entry.chars().count() > 255 {
                    return Err(format!("user record {line}: alertsUnsubscribed[{index}] is too long").into());
                }
            }
            serde_json::to_string(items)?
        }
        Some(_) => return Err(format!("user record {line}: alertsUnsubscribed must be a string array").into()),
    };
    let mut session_ids = BTreeSet::new();
    let mut session_digests = BTreeSet::new();
    let mut sessions = Vec::new();
    for (index, session) in std::mem::take(&mut record.user.sessions).into_iter().enumerate() {
        let problem = |message: &str| format!("user record {line}, session {}: {message}", index + 1);
        if !valid_id(&session.id) || session.provider.is_empty() || session.provider.contains('\0') {
            return Err(problem("invalid session ID or provider").into());
        }
        if session.factors.iter().any(|factor| factor.is_empty() || factor.contains('\0')) {
            return Err(problem("invalid session factor").into());
        }
        let digest = secrets::decoded_digest(&session.secret)
            .map_err(|_| problem("expected the SHA-256 digest stored by Appwrite, not a plaintext secret"))?;
        if !session_ids.insert(session.id.clone()) || !session_digests.insert(digest.clone()) {
            return Err(problem("duplicate session ID or digest").into());
        }
        let created_at = timestamp(&session.created_at).map_err(|_| problem("invalid creation timestamp"))?;
        let expires_at = timestamp(&session.expire).map_err(|_| problem("invalid expiration timestamp"))?;
        let response = session_response(&session, line)?;
        let provider_credentials = session_credentials(&record.project_id, &record.user.id, &session)
            .map_err(|error| problem(&error.to_string()))?;
        let device_id = string_field(&session.fields, "deviceId", line)?;
        if device_id.contains('\0') {
            return Err(problem("invalid device ID").into());
        }
        let source_sequence = parse_sequence(&session.sequence).map_err(|_| problem("invalid session sequence"))?;
        if source_sequence.is_some_and(|sequence| sequence <= 0) {
            return Err(problem("session sequence must be positive").into());
        }
        let mfa_checked_at = string_field(&session.fields, "mfaUpdatedAt", line)?;
        let mfa_checked_at = if mfa_checked_at.is_empty() {
            None
        } else {
            Some(timestamp(mfa_checked_at).map_err(|_| problem("invalid MFA confirmation timestamp"))?)
        };
        sessions.push(SessionRow {
            id: session.id,
            digest,
            created_at,
            expires_at,
            factors: session.factors.len(),
            response,
            provider_credentials,
            mfa_checked_at,
            device_id: device_id.to_owned(),
            source_sequence,
        });
    }
    let target_sessions = target_sessions(&record.user, &session_ids, line)?;
    let memberships = memberships(&record.user, line)?;
    let credentials = credentials(&record.user, line)?;
    let tokens = account_tokens(&record.user, &credentials.email, line)?;
    let identities = identities::Snapshot::prepare(&record.project_id, &record.user, line)?;
    let mfa = mfa::MfaRows::prepare(&record.project_id, &record.user)
        .map_err(|error| format!("user record {line}: {error}"))?;
    let passkeys =
        passkeys::prepare(&record.project_id, &record.user).map_err(|error| format!("user record {line}: {error}"))?;
    Ok(UserRows {
        record,
        sequence,
        created_at,
        preferences,
        account_profile,
        alerts_unsubscribed,
        memberships,
        sessions,
        target_sessions,
        tokens,
        credentials,
        identities,
        mfa,
        passkeys,
    })
}

fn account_tokens(user: &User, email: &str, line: usize) -> Result<Option<Vec<AccountToken>>> {
    let Some(value) = user.fields.get("tokens").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let rows = value.as_array().ok_or_else(|| format!("user record {line}: tokens must be an array"))?;
    let mut tokens = Vec::new();
    let mut ids = BTreeSet::new();
    for (index, row) in rows.iter().enumerate() {
        let problem = |message| format!("user record {line}, token {}: {message}", index + 1);
        let row = row.as_object().ok_or_else(|| problem("expected a token document"))?;
        let kind = match row.get("type").and_then(Value::as_i64) {
            Some(2) => "verification",
            Some(3) => "recovery",
            Some(5) => "magicUrl",
            Some(7) => "oauth2",
            Some(8) => "generic",
            Some(9) => "loginOtp",
            Some(10) => "verificationOtp",
            Some(11) => "recoveryOtp",
            Some(12) => "passkey",
            Some(_) => continue,
            None => return Err(problem("expected Appwrite's numeric token type").into()),
        };
        let id = string_field(row, "$id", line)?;
        let owner = string_field(row, "userId", line)?;
        let destination = string_field(row, "destination", line)?;
        let valid_destination = if matches!(kind, "generic" | "passkey" | "oauth2") {
            destination.is_empty()
        } else {
            !email.is_empty() && (destination.is_empty() || destination.eq_ignore_ascii_case(email))
        };
        if !valid_id(id) || !ids.insert(id.to_owned()) || (!owner.is_empty() && owner != user.id) || !valid_destination
        {
            return Err(problem("invalid or duplicate identity or destination").into());
        }
        let saved = row.get("secret").ok_or_else(|| problem("missing historical token digest"))?;
        let digest = secrets::decoded_digest(saved)
            .map_err(|_| problem("expected the stored SHA-256 digest, not a plaintext secret"))?;
        let expire = string_field(row, "expire", line)?;
        let stamp = string_field(row, "$createdAt", line)?;
        let expiry = timestamp(expire).map_err(|_| problem("invalid expiration date"))?;
        let created_at = timestamp(stamp).map_err(|_| problem("invalid creation date"))?;
        let phrase = string_field(row, "phrase", line)?;
        let model = serde_json::json!({
            "$id":id, "$createdAt":stamp, "userId":user.id, "secret":"", "expire":expire, "phrase":phrase
        })
        .to_string();
        tokens.push(AccountToken {
            id: id.to_owned(),
            kind,
            proof: digest.to_ascii_lowercase(),
            expiry,
            created_at,
            model,
        });
    }
    Ok(Some(tokens))
}

fn credentials(user: &User, line: usize) -> Result<Credentials> {
    let fields = &user.fields;
    let email = string_field(fields, "email", line)?.to_ascii_lowercase();
    let hash = fields
        .get("password")
        .filter(|value| !value.is_null())
        .map(secrets::decoded_text)
        .transpose()
        .map_err(|_| format!("user record {line}: could not open the historical password hash"))?
        .unwrap_or_default();
    let algorithm = match string_field(fields, "hash", line)? {
        "" => "argon2".to_owned(),
        value => value.to_owned(),
    };
    let error = |field| format!("user record {line}: invalid {field} field");
    if !hash.is_empty() && !valid_algorithm(&algorithm) {
        return Err(error("hash algorithm").into());
    }
    let options = match fields.get("hashOptions") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(Value::Array(items)) if items.is_empty() => Value::Object(Map::new()),
        Some(value @ Value::Object(_)) => value.clone(),
        _ => return Err(error("hashOptions").into()),
    };
    if !hash.is_empty() && !password_hash(&hash, &algorithm, &options) {
        return Err(
            format!("user record {line}: password is not a {algorithm} hash; plaintext secrets are refused").into()
        );
    }
    let history = match fields.get("passwordHistory") {
        None | Some(Value::Null) => "[]".to_owned(),
        Some(Value::Array(values)) if values.iter().all(Value::is_string) => {
            for (index, value) in values.iter().enumerate() {
                let value = value.as_str().expect("checked string array");
                if !looks_hashed(value) {
                    return Err(format!(
                        "user record {line}: passwordHistory[{index}] is not a hash; plaintext secrets are refused"
                    )
                    .into());
                }
            }
            serde_json::to_string(values)?
        }
        _ => return Err(error("passwordHistory").into()),
    };
    let options = serde_json::to_string(&options)?;
    let date = string_field(fields, "passwordUpdate", line)?;
    let changed_at = if date.is_empty() { None } else { Some(timestamp(date).map_err(|_| error("passwordUpdate"))?) };
    Ok(Credentials { email, hash, algorithm, options, changed_at, history })
}

fn valid_algorithm(algorithm: &str) -> bool {
    matches!(algorithm, "argon2" | "bcrypt" | "md5" | "sha" | "scrypt" | "scryptMod" | "phpass")
}

fn password_hash(hash: &str, algorithm: &str, options: &Value) -> bool {
    match algorithm {
        "argon2" => argon2_hash(hash),
        "bcrypt" => bcrypt_hash(hash),
        "md5" => hex_hash(hash, 32),
        "sha" => {
            let version = options.get("version").and_then(Value::as_str).unwrap_or("sha256");
            let length = match version {
                "sha1" => 40,
                "sha224" | "sha512/224" | "sha3-224" => 56,
                "sha256" | "sha512/256" | "sha3-256" => 64,
                "sha384" | "sha3-384" => 96,
                "sha512" | "sha3-512" => 128,
                _ => return false,
            };
            hex_hash(hash, length)
        }
        "scrypt" => {
            let length = options.get("length").and_then(Value::as_u64).unwrap_or(64);
            (16..=128).contains(&length) && hex_hash(hash, length as usize * 2)
        }
        "scryptMod" => base64_hash(hash),
        "phpass" => phpass_hash(hash) || bcrypt_hash(hash),
        _ => false,
    }
}

fn looks_hashed(value: &str) -> bool {
    argon2_hash(value)
        || bcrypt_hash(value)
        || phpass_hash(value)
        || base64_hash(value)
        || ((32..=256).contains(&value.len())
            && value.len() % 2 == 0
            && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn hex_hash(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn base64_hash(value: &str) -> bool {
    STANDARD_PAD_INDIFFERENT.decode(value).is_ok_and(|bytes| (16..=128).contains(&bytes.len()))
}

fn argon2_hash(value: &str) -> bool {
    let parts: Vec<&str> = value.split('$').collect();
    if parts.len() != 6
        || !parts[0].is_empty()
        || !matches!(parts[1], "argon2i" | "argon2id")
        || !matches!(parts[2], "v=16" | "v=19")
    {
        return false;
    }
    let costs: Vec<&str> = parts[3].split(',').collect();
    if costs.len() != 3
        || !costs.iter().all(|cost| {
            cost.split_once('=').is_some_and(|(key, value)| {
                matches!(key, "m" | "t" | "p") && !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
    {
        return false;
    }
    base64_part(parts[4], 8) && base64_part(parts[5], 4)
}

fn base64_part(value: &str, minimum: usize) -> bool {
    !value.is_empty()
        && value.len() % 4 != 1
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
        && value.len() * 3 / 4 >= minimum
}

fn bcrypt_hash(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 60
        || !matches!(&bytes[..4], b"$2a$" | b"$2b$" | b"$2y$")
        || !bytes[4].is_ascii_digit()
        || !bytes[5].is_ascii_digit()
        || bytes[6] != b'$'
    {
        return false;
    }
    let cost = u32::from(bytes[4] - b'0') * 10 + u32::from(bytes[5] - b'0');
    (4..=31).contains(&cost)
        && bytes[7..].iter().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'/'))
}

fn phpass_hash(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 34
        && matches!(&bytes[..3], b"$P$" | b"$H$")
        && ITOA64[7..=16].contains(&bytes[3])
        && bytes[4..].iter().all(|byte| ITOA64.contains(byte))
}

fn session_response(session: &Session, line: usize) -> Result<String> {
    let mut model = serde_json::json!({
        "$id": session.id,
        "$createdAt": session.created_at,
        "expire": session.expire,
        "provider": session.provider,
        "factors": session.factors,
    });
    for field in [
        "$updatedAt",
        "providerUid",
        "providerAccessTokenExpiry",
        "ip",
        "osCode",
        "osName",
        "osVersion",
        "clientType",
        "clientCode",
        "clientName",
        "clientVersion",
        "clientEngine",
        "clientEngineVersion",
        "deviceName",
        "deviceBrand",
        "deviceModel",
        "countryCode",
        "mfaUpdatedAt",
    ] {
        let value = string_field(&session.fields, field, line)?;
        if !value.is_empty() {
            model[field] = Value::from(value);
        }
    }
    Ok(serde_json::to_string(&model)?)
}

fn session_credentials(project: &str, user: &str, session: &Session) -> Result<Option<String>> {
    let mut credentials = Map::new();
    for field in ["providerAccessToken", "providerRefreshToken"] {
        if let Some(value) = session.fields.get(field).filter(|value| !value.is_null()) {
            let token = secrets::decoded_text(value).map_err(|_| format!("could not open historical {field}"))?;
            if !token.is_empty() {
                credentials.insert(field.to_owned(), Value::String(token));
            }
        }
    }
    if credentials.is_empty() {
        return Ok(None);
    }
    let sealed = secrets::seal(project, user, "session-provider", &session.id, &serde_json::to_string(&credentials)?)?;
    Ok(Some(sealed))
}

fn optional_literal(value: &str) -> String {
    if value.is_empty() { "NULL".to_owned() } else { literal(value) }
}

fn memberships(user: &User, line: usize) -> Result<Vec<MembershipRow>> {
    let mut teams = BTreeSet::new();
    let mut rows = Vec::new();
    for membership in &user.memberships {
        if !role_part(&membership.id)
            || !role_part(&membership.team_id)
            || membership.roles.len() > 100
            || !membership.roles.iter().all(|role| valid_role(role))
            || !teams.insert(&membership.team_id)
        {
            return Err(format!("user record {line}: invalid or duplicate membership for a team").into());
        }
        let sequence = parse_sequence(&membership.sequence)
            .map_err(|_| format!("user record {line}: invalid membership sequence"))?;
        if sequence.is_some_and(|sequence| sequence <= 0) {
            return Err(format!("user record {line}: membership sequence must be positive").into());
        }
        let date = |value: Option<&str>| -> Result<String> {
            let value = value.unwrap_or_default();
            if !value.is_empty() {
                timestamp(value).map_err(|_| format!("user record {line}: invalid membership timestamp"))?;
            }
            Ok(value.to_owned())
        };
        let digest = membership
            .secret
            .as_ref()
            .filter(|secret| !secret.is_null() && secret.as_str() != Some(""))
            .map(secrets::decoded_digest)
            .transpose()
            .map_err(|_| format!("user record {line}: invalid membership digest; plaintext secrets are refused"))?;
        let created = date(membership.created_at.as_deref().or(membership.invited.as_deref()))?;
        let invited = date(membership.invited.as_deref().filter(|value| !value.is_empty()).or(Some(&created)))?;
        let updated = date(
            membership
                .updated_at
                .as_deref()
                .or(membership.joined.as_deref())
                .or(membership.invited.as_deref())
                .or(Some(&created)),
        )?;
        rows.push(MembershipRow {
            id: membership.id.clone(),
            team: membership.team_id.clone(),
            roles: serde_json::to_string(&membership.roles)?,
            confirmed: membership.confirm,
            created,
            updated,
            invited,
            joined: membership
                .joined
                .as_deref()
                .filter(|value| !value.is_empty())
                .map(|joined| date(Some(joined)))
                .transpose()?,
            sequence,
            digest,
        });
    }
    rows.sort_by(|a, b| {
        (a.sequence.is_none(), a.sequence, &a.created, &a.id).cmp(&(
            b.sequence.is_none(),
            b.sequence,
            &b.created,
            &b.id,
        ))
    });
    Ok(rows)
}

fn role_part(value: &str) -> bool {
    !value.is_empty() && !value.contains([':', '/', '"', '\\']) && !value.chars().any(char::is_control)
}

fn valid_role(value: &str) -> bool {
    (1..=81).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && !id.contains('\0')
}

fn profile(user: &User, prefs: Map<String, Value>, line: usize) -> Result<Value> {
    let mut profile = serde_json::json!({
        "$id": user.id,
        "status": user.status,
        "emailVerification": user.email_verification,
        "phoneVerification": user.phone_verification,
        "mfa": user.mfa,
        "prefs": prefs,
    });
    for name in ["$createdAt", "$updatedAt", "name", "registration", "passwordUpdate", "email", "phone", "accessedAt"] {
        let value = string_field(&user.fields, name, line)?;
        if matches!(name, "$createdAt" | "$updatedAt" | "registration" | "passwordUpdate" | "accessedAt")
            && !value.is_empty()
            && timestamp(value).is_err()
        {
            return Err(format!("user record {line}: invalid {name} date").into());
        }
        profile[name] = Value::from(value);
    }
    if let Some(labels) = user.fields.get("labels").filter(|value| !value.is_null()) {
        if !labels.as_array().is_some_and(|items| items.iter().all(Value::is_string)) {
            return Err(format!("user record {line}: invalid labels").into());
        }
        profile["labels"] = labels.clone();
    } else {
        profile["labels"] = Value::from(Vec::<String>::new());
    }
    if let Some(photo_id) = user.fields.get("photoId").filter(|value| !value.is_null()) {
        if !photo_id.is_string() {
            return Err(format!("user record {line}: invalid photoId").into());
        }
        profile["photoId"] = photo_id.clone();
    }
    if let Some(photo_size) = user.fields.get("photoSize").filter(|value| !value.is_null()) {
        if !photo_size.as_u64().is_some_and(|size| size <= i64::MAX as u64) {
            return Err(format!("user record {line}: invalid photoSize").into());
        }
        profile["photoSize"] = photo_size.clone();
    }
    for name in [
        "emailCanonical",
        "emailIsFree",
        "emailIsDisposable",
        "emailIsCorporate",
        "emailIsCanonical",
        "passwordPwned",
        "impersonator",
    ] {
        let Some(value) = user.fields.get(name) else {
            // The reference document carries every declared attribute; an absent
            // fixture field is the attribute default in its response, not an
            // omitted key. `impersonator` defaults to false, the rest to null.
            profile[name] = if name == "impersonator" { Value::Bool(false) } else { Value::Null };
            continue;
        };
        let valid = value.is_null() || if name == "emailCanonical" { value.is_string() } else { value.is_boolean() };
        if !valid {
            return Err(format!("user record {line}: invalid {name} field").into());
        }
        profile[name] = value.clone();
    }
    let targets = match user.fields.get("targets") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(targets)) => {
            targets.iter().map(|item| target(item, &user.id, line)).collect::<Result<_>>()?
        }
        _ => return Err(format!("user record {line}: invalid account targets").into()),
    };
    profile["targets"] = Value::Array(targets);
    Ok(profile)
}

fn target_sessions(user: &User, session_ids: &BTreeSet<String>, line: usize) -> Result<Vec<(String, String)>> {
    let mut bindings = Vec::new();
    let mut ids = BTreeSet::new();
    for target in user.fields.get("targets").and_then(Value::as_array).into_iter().flatten() {
        let Some(fields) = target.as_object() else {
            return Err(format!("user record {line}: invalid target document").into());
        };
        let target = string_field(fields, "$id", line)?;
        let owner = string_field(fields, "userId", line)?;
        if !valid_id(target) || !ids.insert(target) {
            return Err(format!("user record {line}: duplicate target identifier").into());
        }
        if !owner.is_empty() && owner != user.id {
            return Err(format!("user record {line}: target belongs to another user").into());
        }
        let session = string_field(fields, "sessionId", line)?;
        if session.is_empty() {
            continue;
        }
        if !valid_id(session) || !session_ids.contains(session) {
            return Err(
                format!("user record {line}: target {target} is bound to a session owned by another user").into()
            );
        }
        bindings.push((target.to_owned(), session.to_owned()));
    }
    Ok(bindings)
}

fn target(value: &Value, user_id: &str, line: usize) -> Result<Value> {
    let Some(fields) = value.as_object() else {
        return Err(format!("user record {line}: invalid target document").into());
    };
    let id = string_field(fields, "$id", line)?;
    if !valid_id(id) {
        return Err(format!("user record {line}: invalid target identifier").into());
    }
    let owner = string_field(fields, "userId", line)?;
    if !owner.is_empty() && owner != user_id {
        return Err(format!("user record {line}: target {id} belongs to another user").into());
    }
    let provider = string_field(fields, "providerType", line)?;
    if !matches!(provider, "email" | "sms" | "push") {
        return Err(format!("user record {line}: invalid target provider type").into());
    }
    let identifier = string_field(fields, "identifier", line)?;
    if identifier.is_empty() || identifier.contains('\0') {
        return Err(format!("user record {line}: invalid target identifier").into());
    }
    let created = string_field(fields, "$createdAt", line)?;
    if created.is_empty() || timestamp(created).is_err() {
        return Err(format!("user record {line}: invalid target creation date").into());
    }
    let mut updated = string_field(fields, "$updatedAt", line)?;
    if updated.is_empty() {
        updated = created;
    } else {
        timestamp(updated).map_err(|_| format!("user record {line}: invalid target update date"))?;
    }
    let mut public = Map::new();
    public.insert("$id".to_owned(), Value::from(id));
    public.insert("$createdAt".to_owned(), Value::from(created));
    public.insert("$updatedAt".to_owned(), Value::from(updated));
    for name in ["name", "userId", "providerType", "identifier"] {
        public.insert(name.to_owned(), Value::from(string_field(fields, name, line)?));
    }
    // The reference orders recipients by this project-wide sequence; the target triggers record it.
    if let Some(sequence) = fields.get("$sequence").filter(|value| !value.is_null()) {
        let sequence: Sequence = serde_json::from_value(sequence.clone())
            .map_err(|_| format!("user record {line}: invalid target sequence"))?;
        let sequence =
            parse_sequence(&Some(sequence)).map_err(|_| format!("user record {line}: invalid target sequence"))?;
        match sequence {
            Some(sequence) if sequence > 0 => {
                public.insert("$sequence".to_owned(), Value::from(sequence));
            }
            _ => return Err(format!("user record {line}: target sequence must be positive").into()),
        }
    }
    if fields.contains_key("providerId") {
        public.insert("providerId".to_owned(), Value::from(string_field(fields, "providerId", line)?));
    }
    let expired = match fields.get("expired") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        _ => return Err(format!("user record {line}: invalid target expiry state").into()),
    };
    public.insert("expired".to_owned(), Value::from(expired));
    Ok(Value::Object(public))
}

fn string_field<'a>(fields: &'a Map<String, Value>, name: &str, line: usize) -> Result<&'a str> {
    match fields.get(name) {
        None | Some(Value::Null) => Ok(""),
        Some(Value::String(value)) => Ok(value),
        _ => Err(format!("user record {line}: invalid {name} field").into()),
    }
}
