use std::{collections::BTreeSet, io::Write};

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    User,
    secrets::{decoded_text, seal},
    valid_id,
};
use crate::{
    Result,
    projects::{literal, timestamp},
};

pub(super) struct Passkey {
    id: String,
    verified: bool,
    created_at: i64,
    document: String,
    digest: Option<String>,
    challenge_id: Option<String>,
}

pub(super) fn prepare(project: &str, user: &User) -> Result<Vec<Passkey>> {
    let mut ids = BTreeSet::new();
    let mut passkeys = Vec::new();
    for auth in user.authenticators.iter().filter(|auth| auth.kind == "passkey") {
        let id = auth.id.as_deref().filter(|id| valid_id(id)).ok_or("missing passkey identifier")?;
        if !ids.insert(id) {
            return Err("duplicate passkey identifier".into());
        }
        let created = auth.created_at.as_deref().ok_or("missing passkey creation date")?;
        let created_at = timestamp(created).map_err(|_| "invalid passkey creation date")?;
        let updated = auth.updated_at.as_deref().unwrap_or(created);
        timestamp(updated).map_err(|_| "invalid passkey update date")?;
        let data = if auth.data.is_object() && auth.data.get("method").is_none() {
            auth.data.clone()
        } else {
            serde_json::from_str::<Value>(&decoded_text(&auth.data)?).map_err(|_| "invalid historical passkey data")?
        };
        if !data.is_object() {
            return Err("historical passkey data must be an object".into());
        }
        let (digest, challenge_id) = if auth.verified {
            let id = data["record"]["publicKeyCredentialId"]
                .as_str()
                .and_then(decode)
                .filter(|id| !id.is_empty() && id.len() <= 1023)
                .ok_or("invalid historical credential identifier")?;
            let digest = format!("{:x}", Sha256::digest(id));
            if auth.identifier.as_deref().is_some_and(|id| !id.eq_ignore_ascii_case(&digest)) {
                return Err("historical credential identifier does not match its digest".into());
            }
            (Some(digest), None)
        } else {
            let challenge_id = data["challengeId"]
                .as_str()
                .filter(|id| valid_id(id))
                .ok_or("missing identifier for pending passkey verification")?;
            (None, Some(challenge_id.to_owned()))
        };
        let accessed_at = auth.accessed_at.as_deref().unwrap_or_default();
        if !accessed_at.is_empty() {
            timestamp(accessed_at).map_err(|_| "invalid passkey access date")?;
        }
        let sealed = seal(project, &user.id, "passkey", id, &data.to_string())?;
        let document = json!({
            "$id": id, "$createdAt": created, "$updatedAt": updated, "type": "passkey",
            "userId": user.id, "name": auth.name.as_deref().unwrap_or_default(), "verified": auth.verified,
            "accessedAt": accessed_at,
            "data": serde_json::from_str::<Value>(&sealed)?,
        });
        passkeys.push(Passkey {
            id: id.to_owned(),
            verified: auth.verified,
            created_at,
            document: document.to_string(),
            digest,
            challenge_id,
        });
    }
    Ok(passkeys)
}

pub(super) fn write_sql(passkeys: &[Passkey], output: &mut impl Write, project: &str, user: &str) -> Result<()> {
    writeln!(output, "DELETE FROM platform_passkeys WHERE project_id={project} AND user_id={user};")?;
    writeln!(output, "DELETE FROM platform_passkey_handles WHERE project_id={project} AND user_id={user};")?;
    for passkey in passkeys {
        let id = literal(&passkey.id);
        let verified = u8::from(passkey.verified);
        let created = passkey.created_at;
        let document = literal(&passkey.document);
        let digest = super::optional_literal(passkey.digest.as_deref().unwrap_or_default());
        let challenge = super::optional_literal(passkey.challenge_id.as_deref().unwrap_or_default());
        writeln!(
            output,
            "INSERT INTO platform_passkeys(project_id,user_id,id,verified,created_at_ms,document,credential_digest,challenge_id)
             VALUES ({project},{user},{id},{verified},{created},{document},{digest},{challenge});"
        )?;
    }
    Ok(())
}

pub(crate) fn decode(value: &str) -> Option<Vec<u8>> {
    [URL_SAFE_NO_PAD, URL_SAFE, STANDARD, STANDARD_NO_PAD].into_iter().find_map(|engine| engine.decode(value).ok())
}
