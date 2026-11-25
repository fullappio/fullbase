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
            || !valid_relying_party(&passkey.relying_party)
        {
            return Err(invalid().into());
        }
        let payload: Value = serde_json::from_str(&passkey.state).map_err(|_| invalid())?;
        let proof = state_challenge(&payload).ok_or_else(invalid)?;
        if !valid_state(&payload) {
            return Err(invalid().into());
        }
        let expires = timestamp(&expire).map_err(|_| invalid())?;
        let project = literal(&project_id);
        let id = literal(&id);
        let proof = literal(proof);
        let configuration = literal(&passkey.relying_party.to_ascii_lowercase());
        let statement = match (kind.as_str(), user_id) {
            ("passkeyAuthentication", None) if binding_empty(&passkey.binding) => {
                format!(
                    "INSERT INTO platform_passkey_challenges(project_id,id,configuration,challenge,expires_at_ms)
                 VALUES ({project},{id},{configuration},{proof},{expires}) ON CONFLICT DO NOTHING;"
                )
            }
            ("passkeyRegistration", Some(user)) if valid_id(&user) => {
                let binding = passkey.binding.as_object().ok_or_else(invalid)?;
                let session = binding.get("sessionId").and_then(Value::as_str).filter(|id| valid_id(id)).ok_or_else(invalid)?;
                let passkey = binding.get("passkeyId").and_then(Value::as_str).filter(|id| valid_id(id)).ok_or_else(invalid)?;
                let handle = payload["user"]["id"]
                    .as_str()
                    .filter(|handle| decode(handle).is_some_and(|data| !data.is_empty() && data.len() <= 64))
                    .ok_or_else(invalid)?;
                let user = literal(&user);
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

fn state_challenge(payload: &Value) -> Option<&str> {
    payload.as_object()?;
    let proof = payload.get("challenge")?.as_str()?;
    (16..=64).contains(&decode(proof)?.len()).then_some(proof)
}

// The payload is stored by the reference verbatim, so only the fields this importer understands are
// checked. Older challenge states that predate the passkey profiles remain importable.
fn valid_state(payload: &Value) -> bool {
    payload.as_object().is_some_and(|fields| {
        fields.get("rpId").is_none_or(|rp| rp.as_str().is_some_and(valid_relying_party_id))
            && fields.get("userVerification").is_none_or(|uv| {
                matches!(uv.as_str(), Some("required" | "preferred" | "discouraged"))
            })
            && fields.get("timeout").is_none_or(|timeout| {
                timeout.as_u64().is_some_and(|value| (1..=600_000).contains(&value))
            })
    })
}

fn binding_empty(binding: &Value) -> bool {
    binding.as_array().is_some_and(Vec::is_empty) || binding.as_object().is_some_and(serde_json::Map::is_empty)
}

fn valid_relying_party(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_relying_party_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && !value.contains(['/', '\\', ' ', '\0'])
        && !value.contains("://")
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 255 && !id.contains('\0')
}

#[cfg(test)]
mod tests {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use serde_json::json;

    use super::*;

    const RP: &str = "64e0b16045fe2a6ab9d8e1e5e15e48f42be4e80244edc80a15e38dd039ebf26f";

    fn proof(len: usize) -> String {
        URL_SAFE_NO_PAD.encode(vec![7; len])
    }

    fn state(challenge: &str) -> Value {
        json!({
            "challenge":challenge,"rpId":"localhost","userVerification":"required","timeout":300_000,
        })
    }

    fn record(kind: &str, user: Option<&str>, binding: Value, payload: Value) -> String {
        json!({
            "projectId":"parity-passkeys-a",
            "challenge":{
                "$id":"historic-passkey-challenge","type":kind,"userId":user,
                "expire":"2099-01-01T00:00:00.000+00:00",
                "passkey":{"version":1,"relyingParty":RP,"binding":binding,"state":payload.to_string()},
            },
        })
        .to_string()
    }

    fn run(input: &str) -> Result<String> {
        let mut output = Vec::new();
        write_sql(input.as_bytes(), &mut output)?;
        Ok(String::from_utf8(output)?)
    }

    #[test]
    fn passkey_challenges_authentication_insert_is_scoped_to_the_project() {
        let input = record("passkeyAuthentication", None, json!([]), state(&proof(32)));
        let sql = run(&input).expect("valid challenge");
        assert!(sql.contains("INSERT INTO platform_passkey_challenges(project_id,id,configuration,challenge,expires_at_ms)"));
        assert!(sql.contains("'parity-passkeys-a'"));
        assert!(sql.contains("'historic-passkey-challenge'"));
        assert!(sql.contains(&format!("'{proof(32)}'")));
        assert!(sql.contains(RP));
        assert!(sql.contains("4070908800000"));
        assert!(!sql.contains("user_id"));
    }

    #[test]
    fn passkey_challenges_registration_requires_the_pending_passkey_and_session_row() {
        let input = record(
            "passkeyRegistration",
            Some("webauthn-regular"),
            json!({"sessionId":"recent-session","passkeyId":"new-passkey"}),
            json!({"challenge":proof(32),"user":{"id":proof(32)}}),
        );
        let sql = run(&input).expect("valid challenge");
        assert!(sql.contains("(project_id,id,user_id,session_id,passkey_id,configuration,challenge,user_handle,expires_at_ms)"));
        assert!(sql.contains("FROM platform_passkeys"));
        assert!(sql.contains("verified=0 AND challenge_id='historic-passkey-challenge'"));
        assert!(sql.contains("FROM platform_sessions"));
        assert!(sql.contains("'recent-session'"));
        assert!(sql.contains("'new-passkey'"));
    }

    #[test]
    fn passkey_challenges_lowercase_the_relying_party_configuration() {
        let input = record("passkeyAuthentication", None, json!({}), state(&proof(32)))
            .replace(RP, &RP.to_ascii_uppercase());
        let sql = run(&input).expect("valid challenge");
        assert!(sql.contains(&format!("'{RP}'")));
        assert!(!sql.contains(&RP.to_ascii_uppercase()));
    }

    #[test]
    fn passkey_challenges_escape_literals() {
        let input = record("passkeyAuthentication", None, json!([]), state(&proof(32)))
            .replace("parity-passkeys-a", "parity'passkeys");
        let sql = run(&input).expect("valid challenge");
        assert!(sql.contains("'parity''passkeys'"));
    }

    #[test]
    fn passkey_challenges_reject_unknown_versions() {
        let input = record("passkeyAuthentication", None, json!([]), state(&proof(32))).replace(
            r#""version":1"#,
            r#""version":2"#,
        );
        assert!(run(&input).is_err());
    }

    #[test]
    fn passkey_challenges_reject_invalid_relying_party() {
        let input = record("passkeyAuthentication", None, json!([]), state(&proof(32))).replace(RP, &RP[..62]);
        assert!(run(&input).is_err());
    }

    #[test]
    fn passkey_challenges_reject_short_and_long_proofs() {
        for len in [8, 65] {
            let input = record("passkeyAuthentication", None, json!([]), state(&proof(len)));
            assert!(run(&input).is_err(), "accepted a {len}-byte challenge");
        }
    }

    #[test]
    fn passkey_challenges_reject_duplicate_records() {
        let input = record("passkeyAuthentication", None, json!([]), state(&proof(32)));
        assert!(run(&format!("{input}\n{input}")).is_err());
    }

    #[test]
    fn passkey_challenges_reject_unknown_ceremonies() {
        let input = record("passkeyVerify", None, json!([]), state(&proof(32)));
        assert!(run(&input).is_err());
    }

    #[test]
    fn passkey_challenges_reject_registration_without_its_binding() {
        let input = record(
            "passkeyRegistration",
            Some("webauthn-regular"),
            json!({"sessionId":"recent-session"}),
            json!({"challenge":proof(32),"user":{"id":proof(32)}}),
        );
        assert!(run(&input).is_err());
    }

    #[test]
    fn passkey_challenges_reject_registration_without_a_user_handle() {
        let input = record(
            "passkeyRegistration",
            Some("webauthn-regular"),
            json!({"sessionId":"recent-session","passkeyId":"new-passkey"}),
            json!({"challenge":proof(32)}),
        );
        assert!(run(&input).is_err());
    }

    #[test]
    fn passkey_challenges_reject_authentication_with_a_binding() {
        let input = record("passkeyAuthentication", None, json!({"sessionId":"recent-session"}), state(&proof(32)));
        assert!(run(&input).is_err());
    }

    #[test]
    fn passkey_challenges_reject_an_unparseable_expiry() {
        let input = record("passkeyAuthentication", None, json!([]), state(&proof(32)))
            .replace("2099-01-01T00:00:00.000+00:00", "not-a-date");
        assert!(run(&input).is_err());
    }

    #[test]
    fn passkey_challenges_reject_invalid_state_constraints() {
        for payload in [
            json!({"challenge":proof(32),"rpId":"https://localhost"}),
            json!({"challenge":proof(32),"rpId":"localhost/path"}),
            json!({"challenge":proof(32),"userVerification":"sometimes"}),
            json!({"challenge":proof(32),"timeout":0}),
            json!({"challenge":proof(32),"timeout":600_001}),
        ] {
            let input = record("passkeyAuthentication", None, json!([]), payload);
            assert!(run(&input).is_err());
        }
    }

    #[test]
    fn passkey_challenges_accept_historical_states_without_profile_fields() {
        let input = record("passkeyAuthentication", None, json!([]), json!({"challenge":proof(32)}));
        assert!(run(&input).is_ok());
    }

    #[test]
    fn passkey_challenges_ignore_blank_lines() {
        let input = record("passkeyAuthentication", None, json!([]), state(&proof(32)));
        assert_eq!(run(&format!("\n{input}\n\n")).expect("valid input").lines().count(), 1);
        assert_eq!(run("\n\n").expect("empty input"), "");
    }
}