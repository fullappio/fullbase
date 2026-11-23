mod fixtures;

use std::{
    collections::{BTreeMap, VecDeque},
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
use ureq::{Agent, Body};

use crate::{Result, loopback_http, parity_http::loopback_origin, write_record};

const PROJECT: &str = "parity-oauth-wire";
const CODE: &str = "synthetic-authorization-code";
const SECRET: &str = "synthetic-oauth-wire-secret";
const SUCCESS: &str = "http://localhost/oauth-fixture-done";
const PREFIX: &str = "/v1/account/sessions/oauth2";

pub(super) fn append_test_ids(tests: &mut BTreeMap<String, Vec<String>>) {
    let contract = "http:src/Appwrite/Platform/Modules/Account/Http/Account/Sessions/OAuth2/Redirect/Get.php:66:GET";
    tests
        .entry(contract.to_owned())
        .or_default()
        .extend(fixtures::CASES.iter().map(|case| format!("oauth2_wire_{}", case.name)));
    let renewal = "http:src/Appwrite/Platform/Modules/Account/Http/Account/Sessions/Update.php:40:PATCH";
    tests
        .entry(renewal.to_owned())
        .or_default()
        .extend(fixtures::CASES.iter().filter(|case| case.renews()).map(|case| format!("oauth2_wire_{}", case.name)));
}

pub fn run(args: &[String], mut output: impl Write) -> Result<()> {
    let [candidate, address] = args else {
        return Err(
            "usage: fullboard-migration oauth2-provider-proof <http://loopback:port> <loopback:fixture-port>".into()
        );
    };
    let candidate = loopback_origin(candidate)?;
    let address: SocketAddr = address.parse()?;
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err("OAuth2 fixture requires a numeric loopback address and an explicit port".into());
    }
    let listener = TcpListener::bind(address)?;
    listener.set_nonblocking(true)?;
    let expected = Mutex::new(VecDeque::<fixtures::Step>::new());
    let stop = AtomicBool::new(false);
    thread::scope(|scope| -> Result<()> {
        let serve = scope.spawn(|| {
            (|| -> Result<()> {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let Some(request) = loopback_http::read(&mut stream)? else { continue };
                            let next = expected
                                .lock()
                                .map_err(|_| "OAuth2 fixture state lock unavailable")?
                                .pop_front()
                                .ok_or("unexpected outbound OAuth2 request")?;
                            next.check(&request)?;
                            loopback_http::json(&mut stream, next.status, &next.response)?;
                        }
                        Err(error) if error.kind() == ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(10)),
                        Err(error) => return Err(error.into()),
                    }
                }
                Ok(())
            })()
            .map_err(|error| error.to_string())
        });
        let config = Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(20)))
            .build();
        let agent = Agent::new_with_config(config);
        let result = fixtures::CASES.iter().try_for_each(|case| {
            let requests = case.steps(&candidate);
            let request_count = requests.len();
            *expected.lock().map_err(|_| "OAuth2 fixture state lock unavailable")? = requests.into();
            case.run(&agent, &candidate)?;
            if !expected.lock().map_err(|_| "OAuth2 fixture state lock unavailable")?.is_empty() {
                return Err(format!("{} did not make all expected provider requests", case.name).into());
            }
            write_record(
                &mut output,
                &json!({"id":format!("oauth2_wire_{}",case.name),"state":"passed",
                "target":"candidate_local_provider_fixture","upstream_requests":request_count}),
            )?;
            Ok::<(), Box<dyn std::error::Error>>(())
        });
        stop.store(true, Ordering::Relaxed);
        match serve.join().map_err(|_| "OAuth2 fixture panicked")? {
            Ok(()) => result?,
            Err(error) => return Err(error.into()),
        }
        output.flush()?;
        Ok(())
    })
}

impl fixtures::Case {
    fn run(&self, agent: &Agent, base: &str) -> Result<()> {
        let key = format!("a_oauth2_{PROJECT}");
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair("project", PROJECT)
            .append_pair("success", SUCCESS)
            .append_pair("state", "fixture-state")
            .finish();
        let start = request(agent, base, &format!("{PREFIX}/{}?{query}", self.name), &[], 301)?;
        let consent = location(start.headers())?;
        if consent.scheme_str() != Some("https") {
            return Err("provider authorization must use its HTTPS endpoint".into());
        }
        let encoded_state = field(consent.query().unwrap_or_default(), "state").ok_or("missing OAuth2 state")?;
        let state = form_urlencoded::parse(format!("state={encoded_state}").as_bytes())
            .next()
            .ok_or("invalid OAuth2 state")?
            .1
            .into_owned();
        let nonce = start
            .headers()
            .get_all("set-cookie")
            .iter()
            .find_map(|value| {
                let pair = value.to_str().ok()?.split(';').next()?;
                let (name, _) = pair.split_once('=')?;
                (name == key).then_some(pair)
            })
            .ok_or("missing OAuth2 nonce cookie")?;
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair("code", CODE)
            .append_pair("state", &state)
            .finish();
        let relay = request(agent, base, &format!("{PREFIX}/callback/{}/{PROJECT}?{query}", self.name), &[], 301)?;
        let landing = location(relay.headers())?;
        let expected_path = format!("{PREFIX}/{}/redirect", self.name);
        if landing.path() != expected_path
            || format!(
                "{}://{}",
                landing.scheme_str().unwrap_or_default(),
                landing.authority().ok_or("missing OAuth2 authority")?
            ) != base
        {
            return Err("OAuth2 callback did not stay on the original loopback origin".into());
        }
        let path = landing.path_and_query().ok_or("missing callback path")?.as_str();
        let signed_in = request(agent, base, path, &[("cookie", nonce)], 301)?;
        let success = location(signed_in.headers())?;
        if success.scheme_str() != Some("http")
            || success.host() != Some("localhost")
            || success.path() != "/oauth-fixture-done"
            || field(success.query().unwrap_or_default(), "state") != Some("fixture-state")
        {
            return Err(format!("{} did not return the application state to success", self.name).into());
        }
        let fallback =
            signed_in.headers().get("x-fallback-cookies").ok_or("missing OAuth2 session fallback")?.to_str()?;
        let fallback: Value = serde_json::from_str(fallback)?;
        let proof = fallback[format!("a_session_{PROJECT}")].as_str().ok_or("missing issued session proof")?;
        let mut session = request(
            agent,
            base,
            "/v1/account/sessions/current",
            &[("x-appwrite-project", PROJECT), ("x-appwrite-session", proof)],
            200,
        )?;
        let session: Value = serde_json::from_slice(&session.body_mut().read_to_vec()?)?;
        if session["provider"] != self.name
            || session["providerUid"] != self.subject()
            || session["providerAccessToken"] != self.access()
            || session["providerRefreshToken"] != self.refresh()
            || session["factors"] != json!(["email", "oauth2"])
        {
            return Err(format!("{} session did not preserve the provider credentials", self.name).into());
        }
        let mut account = request(
            agent,
            base,
            "/v1/account",
            &[("x-appwrite-project", PROJECT), ("x-appwrite-session", proof)],
            200,
        )?;
        let account: Value = serde_json::from_slice(&account.body_mut().read_to_vec()?)?;
        if account["name"] != self.display_name()
            || account["email"].as_str().unwrap_or_default() != self.email()
            || account["emailVerification"] != (self.name == "bitbucket")
        {
            return Err(format!("{} account did not preserve the provider profile", self.name).into());
        }
        if self.renews() {
            let path = "/v1/account/sessions/current";
            let headers = [("x-appwrite-project", PROJECT), ("x-appwrite-session", proof)];
            send(agent, base, "PATCH", path, &headers, 200)?;
            let mut readback = request(agent, base, path, &headers, 200)?;
            let readback: Value = serde_json::from_slice(&readback.body_mut().read_to_vec()?)?;
            if readback["providerAccessToken"] != "rotated-access"
                || readback["providerRefreshToken"] != "rotated-refresh"
            {
                return Err(format!("{} session lost the committed renewal credentials", self.name).into());
            }
        }
        Ok(())
    }
}

fn location(headers: &HeaderMap) -> Result<Uri> {
    Ok(headers.get("location").ok_or("missing redirect location")?.to_str()?.parse()?)
}

fn field<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query.split('&').filter_map(|part| part.split_once('=')).find_map(|(key, value)| (key == name).then_some(value))
}

fn request(
    agent: &Agent,
    base: &str,
    path: &str,
    headers: &[(&str, &str)],
    expected: u16,
) -> Result<http::Response<Body>> {
    send(agent, base, "GET", path, headers, expected)
}

fn send(
    agent: &Agent,
    base: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    expected: u16,
) -> Result<http::Response<Body>> {
    let mut request = Request::builder().method(method).uri(format!("{base}{path}"));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = agent.run(request.body(())?)?;
    if response.status().as_u16() != expected {
        return Err(format!("unexpected OAuth2 local status {}, expected {expected}", response.status()).into());
    }
    Ok(response)
}

fn parse_params(input: &[u8]) -> Result<BTreeMap<String, String>> {
    let mut params = BTreeMap::new();
    for (key, value) in form_urlencoded::parse(input) {
        if params.insert(key.into_owned(), value.into_owned()).is_some() {
            return Err("duplicate OAuth2 fixture parameter".into());
        }
    }
    Ok(params)
}
