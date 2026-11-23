use std::{collections::BTreeMap, net::TcpStream};

use serde_json::{Value, json};

use crate::Result;

use super::{ADOPT_DOMAIN, ADOPT_HOST_ID, CLAIM_DOMAIN, ORPHAN_DOMAIN, PROJECT, RETRY_DOMAIN, TARGET};

const ENDPOINT: &str = "/client/v4/zones/00000000000000000000000000000000/custom_hostnames";
const CLAIM_HOST_ID: &str = "00000000-0000-4000-8000-000000000001";
const RETRY_HOST_ID: &str = "00000000-0000-4000-8000-000000000002";

pub(super) struct State {
    pub(super) owner: Option<&'static str>,
    pub(super) second_owner: Option<&'static str>,
    pub(super) orphan_has_proof: bool,
    pub(super) routing: bool,
    pub(super) host_status: &'static str,
    pub(super) ssl_status: &'static str,
    pub(super) lose_create_response: bool,
    pub(super) hosts: BTreeMap<String, Value>,
    pub(super) creates: u32,
    pub(super) deletes: u32,
}

impl Default for State {
    fn default() -> Self {
        Self {
            owner: None,
            second_owner: None,
            orphan_has_proof: false,
            routing: true,
            host_status: "active",
            ssl_status: "pending_validation",
            lose_create_response: false,
            hosts: BTreeMap::new(),
            creates: 0,
            deletes: 0,
        }
    }
}

pub(super) fn respond(mut stream: TcpStream, state: &std::sync::Mutex<State>) -> Result<()> {
    let Some(request) = crate::loopback_http::read(&mut stream)? else { return Ok(()) };
    if request.headers().contains_key("authorization") {
        return Err("unexpected credential in fixture request".into());
    }
    let path = request.uri().path_and_query().ok_or("missing fixture request path")?.as_str();
    let payload = if request.body().is_empty() { Value::Null } else { serde_json::from_slice(request.body())? };
    let (status, response) =
        handle(request.method().as_str(), path, payload, &mut state.lock().expect("fixture state lock"))?;
    crate::loopback_http::json(&mut stream, status, &response)
}

fn handle(method: &str, path: &str, data: Value, state: &mut State) -> Result<(u16, Value)> {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let parameter = |name| {
        query.split('&').filter_map(|part| part.split_once('=')).find_map(|(key, value)| (key == name).then_some(value))
    };
    if path == "/dns-query" && method == "GET" {
        let name = parameter("name").unwrap_or("");
        let record = match (parameter("type"), name.strip_prefix("_appwrite.")) {
            (Some("TXT"), Some(CLAIM_DOMAIN)) => state.owner.map(|project| (16, format!("\"{project}\""))),
            (Some("TXT"), Some(RETRY_DOMAIN)) => Some((16, format!("\"{PROJECT}\""))),
            (Some("TXT"), Some(ORPHAN_DOMAIN)) if state.orphan_has_proof => Some((16, format!("\"{PROJECT}\""))),
            (Some("TXT"), Some(ADOPT_DOMAIN)) if state.hosts.contains_key(ADOPT_HOST_ID) => {
                Some((16, format!("\"{PROJECT}\"")))
            }
            (Some("CNAME"), None) if matches!(name, CLAIM_DOMAIN | RETRY_DOMAIN | ADOPT_DOMAIN | ORPHAN_DOMAIN) => {
                let target = if state.routing { TARGET } else { "other.example.com" };
                Some((5, format!("{target}.")))
            }
            _ => None,
        };
        let mut answers: Vec<_> = record
            .into_iter()
            .map(|(kind, data)| json!({"name": format!("{name}."), "type": kind, "TTL": 30, "data": data}))
            .collect();
        if name.strip_prefix("_appwrite.") == Some(CLAIM_DOMAIN)
            && parameter("type") == Some("TXT")
            && let Some(owner) = state.second_owner
        {
            answers.push(json!({"name": format!("{name}."), "type": 16, "TTL": 30, "data": format!("\"{owner}\"")}));
        }
        return Ok((200, json!({"Status": 0, "TC": false, "Answer": answers})));
    }
    if path == ENDPOINT && method == "GET" {
        let domain = parameter("hostname.exact").ok_or("expected an exact hostname lookup")?;
        let hostnames: Vec<_> = state
            .hosts
            .values()
            .filter(|value| value["hostname"].as_str() == Some(domain))
            .map(|value| view(state, value))
            .collect();
        return Ok(success(200, json!(hostnames)));
    }
    if path == ENDPOINT && method == "POST" {
        let id = match data["hostname"].as_str() {
            Some(CLAIM_DOMAIN) => CLAIM_HOST_ID,
            Some(RETRY_DOMAIN) => RETRY_HOST_ID,
            _ => return Err("unexpected domain in local Cloudflare fixture".into()),
        };
        state.creates += 1;
        if state.hosts.contains_key(id) {
            return Ok((409, json!({"success": false, "result": null})));
        }
        if data["ssl"]["method"] != "http"
            || data["ssl"]["type"] != "dv"
            || !data["custom_metadata"]["fullboard_claim"].as_str().is_some_and(|id| id.len() == 32)
        {
            return Err("unexpected local Cloudflare creation settings".into());
        }
        let entry = json!({
            "id": id, "hostname": data["hostname"], "custom_metadata": data["custom_metadata"],
        });
        state.hosts.insert(id.to_owned(), entry.clone());
        if std::mem::take(&mut state.lose_create_response) {
            return Ok((502, json!({"success": false, "result": null})));
        }
        return Ok(success(201, view(state, &entry)));
    }
    if let Some(id) = path.strip_prefix(ENDPOINT).and_then(|part| part.strip_prefix('/'))
        && let Some(entry) = state.hosts.get(id)
    {
        return Ok(match method {
            "GET" => success(200, view(state, entry)),
            "PATCH" => {
                if data["ssl"] != json!({"method": "http", "type": "dv", "settings": {"min_tls_version": "1.2"}}) {
                    return Err("refresh changed the certificate configuration".into());
                }
                success(202, view(state, entry))
            }
            "DELETE" => {
                state.hosts.remove(id);
                state.deletes += 1;
                success(200, json!({"id": id}))
            }
            _ => (405, json!({"success": false, "result": null})),
        });
    }
    Ok((404, json!({"success": false, "result": null})))
}

fn view(state: &State, entry: &Value) -> Value {
    let mut response = entry.clone();
    response["status"] = json!(state.host_status);
    response["ssl"] = json!({
        "status": state.ssl_status, "method": "http", "type": "dv",
        "settings": {"min_tls_version":"1.2"},
    });
    response
}

fn success(status: u16, result: Value) -> (u16, Value) {
    (status, json!({"success": true, "result": result}))
}
