mod fixture;

use std::{
    io::{ErrorKind, Write},
    net::{SocketAddr, TcpListener},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use http::{HeaderMap, Request, Uri};
use serde_json::{Value, json};
use ureq::Agent;

use crate::{Result, parity_http::loopback_origin, write_record};

const PROJECT: &str = "parity-proxy-a";
const FOREIGN: &str = "parity-proxy-b";
const KEY: &str = "standard_synthetic_proxy_a_writer";
const FOREIGN_KEY: &str = "standard_synthetic_proxy_b_writer";
const CLAIM_DOMAIN: &str = "edge-lifecycle.proxy.example.com";
const RETRY_DOMAIN: &str = "edge-retry.proxy.example.com";
const ADOPT_DOMAIN: &str = "edge-adopt.proxy.example.com";
const ADOPT_RULE: &str = "imported-cloudflare-a";
const ADOPT_HOST_ID: &str = "00000000-0000-4000-8000-000000000003";
const ORPHAN_DOMAIN: &str = "edge-orphan.proxy.example.com";
const ORPHAN_HOST_ID: &str = "00000000-0000-4000-8000-000000000004";
const TARGET: &str = "saas.example.com";
const RULES: &str = "/v1/proxy/rules";

pub fn run(args: &[String], mut output: impl Write) -> Result<()> {
    let [candidate, fixture_address] = args else {
        return Err("usage: fullboard-migration proxy-edge-proof <http://loopback:port> <loopback:fixture-port>".into());
    };
    let candidate = loopback_origin(candidate)?;
    let address: SocketAddr = fixture_address.parse()?;
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err("proxy fixture requires a numeric loopback address and a fixed port".into());
    }
    let listener = TcpListener::bind(address)?;
    listener.set_nonblocking(true)?;
    let stop = AtomicBool::new(false);
    let state = Mutex::new(fixture::State::default());
    thread::scope(|scope| -> Result<()> {
        let serve = scope.spawn(|| -> std::result::Result<(), String> {
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => fixture::respond(stream, &state).map_err(|error| error.to_string())?,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(10)),
                    Err(error) => return Err(error.to_string()),
                }
            }
            Ok(())
        });
        let config = Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
            .build();
        let worker = Client { agent: Agent::new_with_config(config), base: &candidate };
        let result = orphan(&worker, &state, &mut output)
            .and_then(|()| lifecycle(&worker, &state, &mut output))
            .and_then(|()| recovery(&worker, &state, &mut output))
            .and_then(|()| adoption(&worker, &state, &mut output));
        stop.store(true, Ordering::Relaxed);
        serve.join().map_err(|_| "the local Cloudflare fixture panicked")??;
        result?;
        output.flush()?;
        Ok(())
    })
}

fn orphan(worker: &Client<'_>, fixture: &Mutex<fixture::State>, output: &mut impl Write) -> Result<()> {
    fixture
        .lock()
        .expect("fixture state")
        .hosts
        .insert(ORPHAN_HOST_ID.to_owned(), json!({"id": ORPHAN_HOST_ID, "hostname": ORPHAN_DOMAIN}));
    let path = worker.create(ORPHAN_DOMAIN, 201)?;
    expect(&worker.rule("GET", &path, 200)?, "/status", json!("unverified"))?;
    worker.origin(ORPHAN_DOMAIN, PROJECT, 403)?;
    {
        let mut state = fixture.lock().expect("fixture state");
        state.orphan_has_proof = true;
        state.ssl_status = "active";
    }
    let active = worker.rule("PATCH", &format!("{path}/status"), 200)?;
    expect(&active, "/status", json!("verified"))?;
    worker.origin(ORPHAN_DOMAIN, PROJECT, 200)?;
    worker.rule("DELETE", &path, 204)?;
    worker.tick()?;
    {
        let mut state = fixture.lock().expect("fixture state");
        if state.creates != 0 || state.deletes != 1 || !state.hosts.is_empty() {
            return Err("claiming an orphan after project deletion did not preserve the hostname until its new owner removed it".into());
        }
        *state = fixture::State::default();
    }
    write_record(
        output,
        &json!({"id":"proxy_native_reclaims_orphaned_hostname","state":"passed","target":"local_edge_fixture"}),
    )
}

fn lifecycle(worker: &Client<'_>, fixture: &Mutex<fixture::State>, output: &mut impl Write) -> Result<()> {
    let path = worker.create(CLAIM_DOMAIN, 201)?;
    let status = format!("{path}/status");
    let alias = format!("{path}/verification");
    let draft = worker.rule("GET", &path, 200)?;
    expect(&draft, "/status", json!("unverified"))?;
    expect(&draft, "/records/0/status", json!("verified"))?;
    worker.origin(CLAIM_DOMAIN, PROJECT, 403)?;
    fixture.lock().expect("fixture state").owner = Some(FOREIGN);
    let denied = worker.rule("PATCH", &status, 400)?;
    expect(&denied, "/type", json!("rule_verification_failed"))?;
    if fixture.lock().expect("fixture state").creates != 0 {
        return Err("hostname creation proceeded without the owning project's DNS proof".into());
    }
    let (_, foreign) = worker.request(
        "PATCH",
        &status,
        404,
        &[("X-Appwrite-Project", FOREIGN), ("X-Appwrite-Key", FOREIGN_KEY)],
        None,
    )?;
    expect(&foreign, "/type", json!("rule_not_found"))?;

    {
        let mut provider = fixture.lock().expect("fixture state");
        provider.owner = Some(PROJECT);
        provider.routing = false;
    }
    let denied = worker.rule("PATCH", &status, 400)?;
    expect(&denied, "/type", json!("rule_verification_failed"))?;
    if fixture.lock().expect("fixture state").creates != 0 {
        return Err("hostname creation proceeded without a matching DNS destination".into());
    }
    fixture.lock().expect("fixture state").routing = true;
    let checking = worker.rule("PATCH", &alias, 200)?;
    expect(&checking, "/status", json!("verifying"))?;
    expect(&checking, "/certificateStatus", json!("pending"))?;
    worker.origin(CLAIM_DOMAIN, PROJECT, 403)?;
    {
        let mut provider = fixture.lock().expect("fixture state");
        provider.host_status = "pending";
        provider.ssl_status = "active";
    }
    let checking = worker.rule("PATCH", &status, 200)?;
    expect(&checking, "/status", json!("verifying"))?;
    worker.origin(CLAIM_DOMAIN, PROJECT, 403)?;
    fixture.lock().expect("fixture state").host_status = "active";
    let ready = worker.rule("PATCH", &status, 200)?;
    expect(&ready, "/status", json!("verified"))?;
    expect(&ready, "/certificateStatus", json!("issued"))?;
    worker.origin(CLAIM_DOMAIN, PROJECT, 200)?;
    worker.origin(CLAIM_DOMAIN, FOREIGN, 403)?;

    let transferred = transfer(worker, fixture, &path, output)?;
    worker.request("DELETE", &transferred, 204, &foreign_headers(), None)?;
    worker.origin(CLAIM_DOMAIN, FOREIGN, 403)?;
    worker.create(CLAIM_DOMAIN, 409)?;
    worker.tick()?;
    {
        let state = fixture.lock().expect("fixture state");
        if state.creates != 1 || state.deletes != 1 || !state.hosts.is_empty() {
            return Err("native deletion did not converge to one removal".into());
        }
    }
    write_record(
        output,
        &json!({"id":"proxy_native_dns_tls_and_deletion","state":"passed","target":"local_edge_fixture"}),
    )
}

fn transfer(
    worker: &Client<'_>,
    fixture: &Mutex<fixture::State>,
    old_path: &str,
    output: &mut impl Write,
) -> Result<String> {
    worker.create_for(CLAIM_DOMAIN, 409, &foreign_headers())?;
    {
        let mut provider = fixture.lock().expect("fixture state");
        provider.owner = Some(FOREIGN);
        provider.second_owner = Some(PROJECT);
    }
    worker.create_for(CLAIM_DOMAIN, 409, &foreign_headers())?;
    fixture.lock().expect("fixture state").second_owner = None;
    worker.create(CLAIM_DOMAIN, 409)?;
    let new_path = worker.create_for(CLAIM_DOMAIN, 201, &foreign_headers())?;
    expect(&worker.rule("GET", old_path, 404)?, "/type", json!("rule_not_found"))?;
    expect(&worker.rule("DELETE", &new_path, 404)?, "/type", json!("rule_not_found"))?;
    let (_, updated) = worker.request("GET", &new_path, 200, &foreign_headers(), None)?;
    expect(&updated, "/status", json!("verified"))?;
    expect(&updated, "/certificateStatus", json!("issued"))?;
    worker.origin(CLAIM_DOMAIN, PROJECT, 403)?;
    worker.origin(CLAIM_DOMAIN, FOREIGN, 200)?;
    {
        let state = fixture.lock().expect("fixture state");
        if state.creates != 1 || state.deletes != 0 || state.hosts.len() != 1 {
            return Err("domain transfer replaced the Cloudflare hostname".into());
        }
    }
    write_record(output, &json!({"id":"proxy_native_dns_transfer","state":"passed","target":"local_edge_fixture"}))?;
    Ok(new_path)
}

fn recovery(worker: &Client<'_>, fixture: &Mutex<fixture::State>, output: &mut impl Write) -> Result<()> {
    fixture.lock().expect("fixture state").lose_create_response = true;
    let path = worker.create(RETRY_DOMAIN, 201)?;
    let retried = worker.rule("PATCH", &format!("{path}/status"), 200)?;
    expect(&retried, "/status", json!("verified"))?;
    worker.origin(RETRY_DOMAIN, PROJECT, 200)?;
    {
        let state = fixture.lock().expect("fixture state");
        if state.creates != 2 || state.hosts.len() != 1 {
            return Err("reconciliation duplicated the Cloudflare hostname after a lost response".into());
        }
    }
    worker.rule("DELETE", &path, 204)?;
    worker.tick()?;
    if fixture.lock().expect("fixture state").deletes != 2 {
        return Err("the recovered hostname was not cleaned up".into());
    }
    write_record(output, &json!({"id":"proxy_native_create_ack_loss","state":"passed","target":"local_edge_fixture"}))
}

fn adoption(worker: &Client<'_>, fixture: &Mutex<fixture::State>, output: &mut impl Write) -> Result<()> {
    let path = format!("{RULES}/{ADOPT_RULE}");
    worker.origin(ADOPT_DOMAIN, PROJECT, 403)?;
    let imported = worker.rule("GET", &path, 200)?;
    expect(&imported, "/domain", json!(ADOPT_DOMAIN))?;
    fixture
        .lock()
        .expect("fixture state")
        .hosts
        .insert(ADOPT_HOST_ID.to_owned(), json!({"id": ADOPT_HOST_ID, "hostname": ADOPT_DOMAIN}));
    let linked = worker.rule("PATCH", &format!("{path}/status"), 200)?;
    expect(&linked, "/status", json!("verified"))?;
    expect(&linked, "/certificateStatus", json!("issued"))?;
    if linked.get("cloudflareHostnameId").is_some() {
        return Err("Cloudflare binding was exposed in the public Proxy rule".into());
    }
    worker.origin(ADOPT_DOMAIN, PROJECT, 200)?;
    worker.origin(ADOPT_DOMAIN, FOREIGN, 403)?;
    {
        let state = fixture.lock().expect("fixture state");
        if state.creates != 2 || state.deletes != 2 || state.hosts.len() != 1 {
            return Err("binding a Cloudflare hostname changed the existing provider resource".into());
        }
    }
    worker.rule("DELETE", &path, 204)?;
    worker.tick()?;
    if fixture.lock().expect("fixture state").deletes != 3 {
        return Err("the bound hostname was not cleaned up".into());
    }
    write_record(
        output,
        &json!({"id":"proxy_native_adopts_bound_hostname","state":"passed","target":"local_edge_fixture"}),
    )
}

struct Client<'a> {
    agent: Agent,
    base: &'a str,
}

impl Client<'_> {
    fn create(&self, domain: &str, status: u16) -> Result<String> {
        self.create_for(domain, status, &project_headers())
    }

    fn create_for(&self, domain: &str, status: u16, headers: &[(&str, &str)]) -> Result<String> {
        let (_, rule) =
            self.request("POST", &format!("{RULES}/api"), status, headers, Some(json!({"domain":domain})))?;
        if status == 409 {
            expect(&rule, "/type", json!("rule_already_exists"))?;
            return Ok(String::new());
        }
        let id = rule["$id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or("create response did not return a usable rule ID")?;
        Ok(format!("{RULES}/{id}"))
    }

    fn rule(&self, method: &str, path: &str, expected: u16) -> Result<Value> {
        self.request(method, path, expected, &project_headers(), None).map(|(_, body)| body)
    }

    fn origin(&self, domain: &str, project: &str, expected: u16) -> Result<()> {
        let origin = format!("https://{domain}");
        let (headers, body) = self.request(
            "GET",
            "/v1/locale/countries",
            expected,
            &[("X-Appwrite-Project", project), ("Origin", &origin)],
            None,
        )?;
        let reflected = headers.get("Access-Control-Allow-Origin").and_then(|value| value.to_str().ok());
        if reflected != (expected == 200).then_some(origin.as_str()) {
            return Err("unexpected CORS reflection on native hostname".into());
        }
        if expected == 403 {
            expect(&body, "/type", json!("general_unknown_origin"))?;
        }
        Ok(())
    }

    fn tick(&self) -> Result<()> {
        let (_, result) = self.request("GET", "/cdn-cgi/local/scheduled?format=json&cron=*+*+*+*+*", 200, &[], None)?;
        expect(&result, "/outcome", json!("ok"))
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        expected: u16,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Result<(HeaderMap, Value)> {
        let uri: Uri = format!("{}{path}", self.base).parse()?;
        let mut request = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        if body.is_some() {
            request = request.header("Content-Type", "application/json");
        }
        let body = body.map_or(Vec::new(), |body| body.to_string().into_bytes());
        let mut response = self.agent.run(request.body(body)?)?;
        if response.status().as_u16() != expected {
            return Err(format!("{method} {path}: expected {expected}, got {}", response.status()).into());
        }
        let bytes = response.body_mut().read_to_vec()?;
        let body = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes)? };
        Ok((response.headers().clone(), body))
    }
}

fn project_headers() -> [(&'static str, &'static str); 2] {
    [("X-Appwrite-Project", PROJECT), ("X-Appwrite-Key", KEY)]
}

fn foreign_headers() -> [(&'static str, &'static str); 2] {
    [("X-Appwrite-Project", FOREIGN), ("X-Appwrite-Key", FOREIGN_KEY)]
}

fn expect(body: &Value, pointer: &str, expected: Value) -> Result<()> {
    if body.pointer(pointer) != Some(&expected) {
        return Err(format!("expected {pointer} = {expected}, got {:?}", body.pointer(pointer)).into());
    }
    Ok(())
}
