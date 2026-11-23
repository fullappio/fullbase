use std::collections::BTreeSet;
use std::io::{BufRead, Write};

use serde::Deserialize;
use serde_json::Value;

use crate::{
    Result,
    projects::{literal, timestamp},
    users::passkeys::decode,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    project_id: String,
    challenge: Challenge,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Challenge {
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "type")]
    kind: String,
    user_id: Option<String>,
    expire: String,
    passkey: State,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct State {
    version: u32,
    relying_party: String,
    binding: Value,
    state: String,
}

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut seen = BTreeSet::new();
    let mut statements = Vec::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let number = index + 1;
        let invalid = || format!("invalid passkey challenge record {number}");
        let Record { project_id, challenge } = serde_json::from_str(&line).map_err(|_| invalid())?;
        let Challenge { id, kind, user_id, expire, passkey } = challenge;
        if !valid_id(&id)
            || !valid_id(&project_id)
            || !seen.insert((project_id.clone(), id.clone()))
            || passkey.version != 1
            || passkey.relying_party.len() != 64
            || !passkey.relying_party.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(invalid().into());
        }
        let payload: Value = serde_json::from_str(&passkey.state).map_err(|_| invalid())?;
        let proof = payload["challenge"]
            .as_str()
            .filter(|proof| decode(proof).is_some_and(|bytes| (16..=64).contains(&bytes.len())))
            .ok_or_else(invalid)?;
        let expires = timestamp(&expire).map_err(|_| invalid())?;
        let project = literal(&project_id);
        let id = literal(&id);
        let proof = literal(proof);
        let configuration = literal(&passkey.relying_party.to_ascii_lowercase());
        let statement = match (kind.as_str(), user_id) {
            ("passkeyAuthentication", None)
                if passkey.binding.as_array().is_some_and(Vec::is_empty)
                    || passkey.binding.as_object().is_some_and(serde_json::Map::is_empty) =>
            {
                format!(
                    "INSERT INTO platform_passkey_challenges(project_id,id,configuration,challenge,expires_at_ms)
                 VALUES ({project},{id},{configuration},{proof},{expires}) ON CONFLICT DO NOTHING;"
                )
            }
            ("passkeyRegistration", Some(user)) if valid_id(&user) => {
                let user = literal(&user);
                let session = passkey.binding["sessionId"].as_str().filter(|id| valid_id(id)).ok_or_else(invalid)?;
                let passkey = passkey.binding["passkeyId"].as_str().filter(|id| valid_id(id)).ok_or_else(invalid)?;
                let handle = payload["user"]["id"]
                    .as_str()
                    .filter(|handle| decode(handle).is_some_and(|data| !data.is_empty() && data.len() <= 64))
                    .ok_or_else(invalid)?;
                let [session, passkey, handle] = [session, passkey, handle].map(literal);
                format!(
                    "INSERT INTO platform_passkey_challenges
                     (project_id,id,user_id,session_id,passkey_id,configuration,challenge,user_handle,expires_at_ms)
                     SELECT {project},{id},{user},{session},{passkey},{configuration},{proof},{handle},{expires}
                     WHERE EXISTS (SELECT 1 FROM platform_passkeys WHERE project_id={project} AND user_id={user}
                                   AND id={passkey} AND verified=0 AND challenge_id={id})
                     AND EXISTS (SELECT 1 FROM platform_sessions WHERE project_id={project}
                                  AND user_id={user} AND id={session}) ON CONFLICT DO NOTHING;"
                )
            }
            _ => return Err(invalid().into()),
        };
        statements.push(statement);
    }
    for statement in statements {
        writeln!(output, "{statement}")?;
    }
    output.flush()?;
    Ok(())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && !id.contains('\0')
}
