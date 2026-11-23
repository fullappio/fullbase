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

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use http::{HeaderMap, Request, Uri};
use serde_json::{Value, json};
use ureq::{Agent, Body};

use crate::{Result, loopback_http, parity_http::loopback_origin, write_record};

const PROJECT: &str = "parity-oauth-wire";
const CODE: &str = "synthetic-authorization-code";
const SECRET: &str = "synthetic-oauth-wire-secret";
const SUCCESS: &str = "http://localhost/oauth-fixture-done";
const FAILURE: &str = "http://localhost/oauth-fixture-failed";
const VK_DEVICE: &str = "fixture-vk-device";
const BIRD_OWNER: &str = "parity-bird-owner";
const BIRD_SESSION: &str = "synthetic-bird-owner-session";
const OIDC_IMPORTED_USER: &str = "parity-oidc-imported";
const OIDC_IMPORTED_SECRET: &str = "synthetic-oidc-legacy-session";
const OIDC_IMPORTED: &str = "oauth2_wire_oidc_imported_rotation";
type Queue = Mutex<VecDeque<fixtures::Step>>;
const PREFIX: &str = "/v1/account/sessions/oauth2";

pub(super) fn append_test_ids(tests: &mut BTreeMap<String, Vec<String>>) {
    let contract = "http:src/Appwrite/Platform/Modules/Account/Http/Account/Sessions/OAuth2/Redirect/Get.php:66:GET";
    tests
        .entry("http:src/Appwrite/Platform/Modules/Account/Http/Account/Sessions/OAuth2/Get.php:42:GET".into())
        .or_default()
        .push("oauth2_wire_reject_private_endpoint".into());
    tests
        .entry(contract.to_owned())
        .or_default()
        .extend(fixtures::CASES.iter().map(|case| format!("oauth2_wire_{}", case.name)));
    let renewal = "http:src/Appwrite/Platform/Modules/Account/Http/Account/Sessions/Update.php:40:PATCH";
    tests.entry(renewal.to_owned()).or_default().extend(
        fixtures::CASES
            .iter()
            .filter(|case| case.renews())
            .map(|case| format!("oauth2_wire_{}", case.name))
            .chain(std::iter::once(OIDC_IMPORTED.to_owned())),
    );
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
                            if next.form_response {
                                let fields = next.response.as_object().ok_or("invalid OAuth2 form fixture")?;
                                let data = form_urlencoded::Serializer::new(String::new())
                                    .extend_pairs(fields.iter().map(|(key, value)| {
                                        let data = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
                                        (key, data)
                                    }))
                                    .finish();
                                loopback_http::respond(
                                    &mut stream,
                                    next.status,
                                    "application/x-www-form-urlencoded",
                                    data.as_bytes(),
                                )?;
                            } else {
                                loopback_http::json(&mut stream, next.status, &next.response)?;
                            }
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
        let result = (|| -> Result<()> {
            let denied = request(
                &agent,
                &candidate,
                "/v1/account/sessions/oauth2/auth0?project=parity-oauth-private",
                &[],
                400,
            )?;
            if denied.headers().contains_key("location") {
                return Err("unsafe OAuth2 authorization endpoint was accepted".into());
            }
            write_record(
                &mut output,
                &json!({"id":"oauth2_wire_reject_private_endpoint","state":"passed",
               "target":"candidate_local_provider_fixture","upstream_requests":0}),
            )?;
            prove_imported_oidc(&agent, &candidate, &expected)?;
            write_record(
                &mut output,
                &json!({
                    "id":OIDC_IMPORTED,"state":"passed","target":"candidate_local_provider_fixture","upstream_requests":2,
                }),
            )?;
            fixtures::CASES.iter().try_for_each(|case| {
                let request_count = case.run(&agent, &candidate, &expected)?;
                write_record(
                    &mut output,
                    &json!({"id":format!("oauth2_wire_{}",case.name),"state":"passed",
                "target":"candidate_local_provider_fixture","upstream_requests":request_count}),
                )?;
                Ok::<(), Box<dyn std::error::Error>>(())
            })
        })();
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
    fn attempt(
        &self,
        agent: &Agent,
        base: &str,
        expected: &Queue,
        session: Option<&str>,
    ) -> Result<(http::Response<Body>, usize)> {
        let session_headers: Vec<_> = session.into_iter().map(|proof| ("x-appwrite-session", proof)).collect();
        let project = self.project();
        let provider = self.provider();
        let key = format!("a_oauth2_{project}");
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair("project", project)
            .append_pair("success", SUCCESS)
            .append_pair("failure", FAILURE)
            .append_pair("state", "fixture-state")
            .finish();
        let path = format!("{PREFIX}/{provider}?{query}");
        let discovery = self.name == fixtures::oidc::DISCOVERY;
        if discovery {
            queue_steps(expected, vec![fixtures::oidc::metadata(false)])?;
        }
        let start = request(agent, base, &path, &session_headers, 301)?;
        if discovery {
            queue_steps(expected, vec![fixtures::oidc::metadata(true)])?;
            let newer = request(agent, base, &path, &session_headers, 301)?;
            let newer = location(newer.headers())?;
            if newer.host() != Some(fixtures::oidc::DISCOVERY_AUTHORITY) || newer.path() != "/v2/authorize" {
                return Err("new login did not observe the updated OpenID configuration".into());
            }
        }
        let consent = location(start.headers())?;
        if consent.scheme_str() != Some("https") {
            return Err("provider authorization must use its HTTPS endpoint".into());
        }
        if discovery
            && (consent.host() != Some(fixtures::oidc::DISCOVERY_AUTHORITY) || consent.path() != "/v1/authorize")
        {
            return Err("original login did not retain its OpenID authorization URL".into());
        }
        let encoded_state = field(consent.query().unwrap_or_default(), "state").ok_or("missing OAuth2 state")?;
        let state = form_urlencoded::parse(format!("state={encoded_state}").as_bytes())
            .next()
            .ok_or("invalid OAuth2 state")?
            .1
            .into_owned();
        let challenge = if self.pkce {
            let query = consent.query().unwrap_or_default();
            let challenge = field(query, "code_challenge")
                .filter(|value| {
                    value.len() == 43
                        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                })
                .ok_or("missing or invalid PKCE challenge")?;
            if field(query, "code_challenge_method") != Some("S256") || field(query, "code_verifier").is_some() {
                return Err("authorization leaked a verifier or omitted S256".into());
            }
            let wire = if matches!(self.name, "x" | "vk") {
                URL_SAFE_NO_PAD.decode(&state)?
            } else {
                state.as_bytes().to_vec()
            };
            let decoded: Value = serde_json::from_slice(&wire)?;
            if decoded.get("_pkce").is_some() || decoded.get("code_verifier").is_some() {
                return Err("provider state must not carry the PKCE verifier".into());
            }
            Some(challenge.to_owned())
        } else {
            None
        };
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
        let mut callback = form_urlencoded::Serializer::new(String::new());
        let returned_state = if matches!(self.name, "yahoo" | "yandex") {
            state.replace('&', "&amp;").replace('"', "&quot;")
        } else {
            state.clone()
        };
        callback.append_pair("code", CODE).append_pair("state", &returned_state);
        if self.name == "vk" {
            callback.append_pair("device_id", VK_DEVICE);
        }
        let query = callback.finish();
        let relay = request(agent, base, &format!("{PREFIX}/callback/{provider}/{project}?{query}"), &[], 301)?;
        let landing = location(relay.headers())?;
        let expected_path = format!("{PREFIX}/{provider}/redirect");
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
        let mut callback_headers = session_headers;
        callback_headers.push(("cookie", nonce));
        if self.name == "x" {
            let (head, separator) = path.split_once('?').ok_or("missing callback query")?;
            let tampered = form_urlencoded::parse(separator.as_bytes())
                .map(|(key, value)| if key == "state" { (key, "tampered".into()) } else { (key, value) });
            let tampered = form_urlencoded::Serializer::new(String::new()).extend_pairs(tampered).finish();
            request(agent, base, &format!("{head}?{tampered}"), &callback_headers, 401)?;
        }
        let steps = self.steps(base, &state, challenge);
        let count = steps.len() + if discovery { 2 } else { 0 };
        queue_steps(expected, steps)?;
        let signed_in = request(agent, base, path, &callback_headers, 301)?;
        if self.pkce {
            request(agent, base, path, &callback_headers, 401)?;
        }
        Ok((signed_in, count))
    }

    fn run(&self, agent: &Agent, base: &str, expected: &Queue) -> Result<usize> {
        let mut calls = 0;
        let session = if self.name == "bird" {
            let (denied, count) = self.attempt(agent, base, expected, None)?;
            calls += count;
            let location = location(denied.headers())?;
            let query = parse_params(location.query().unwrap_or_default().as_bytes())?;
            let error: Value = serde_json::from_str(query.get("error").ok_or("missing Bird guest refusal")?)?;
            if location.path() != "/oauth-fixture-failed"
                || error["type"] != "user_unauthorized"
                || denied.headers().contains_key("x-fallback-cookies")
            {
                return Err("Bird allowed unauthenticated sign-in".into());
            }
            Some(STANDARD.encode(json!({"id":BIRD_OWNER,"secret":BIRD_SESSION}).to_string()))
        } else {
            None
        };
        let (signed_in, count) = self.attempt(agent, base, expected, session.as_deref())?;
        calls += count;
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
        let project = self.project();
        let proof = fallback[format!("a_session_{project}")].as_str().ok_or("missing issued session proof")?;
        let mut session = request(
            agent,
            base,
            "/v1/account/sessions/current",
            &[("x-appwrite-project", project), ("x-appwrite-session", proof)],
            200,
        )?;
        let session: Value = serde_json::from_slice(&session.body_mut().read_to_vec()?)?;
        if session["provider"] != self.provider()
            || session["providerUid"] != self.subject()
            || session["providerAccessToken"] != self.access()
            || session["providerRefreshToken"] != self.refresh()
            || session["factors"] != json!(["email", "oauth2"])
            || session.get("oidcBinding").is_some()
        {
            return Err(format!("{} session did not preserve the provider credentials", self.name).into());
        }
        let mut account = request(
            agent,
            base,
            "/v1/account",
            &[("x-appwrite-project", project), ("x-appwrite-session", proof)],
            200,
        )?;
        let account: Value = serde_json::from_slice(&account.body_mut().read_to_vec()?)?;
        if account["name"] != self.display_name()
            || account["email"].as_str().unwrap_or_default() != self.email()
            || account["emailVerification"] != self.verifies_email()
        {
            return Err(format!("{} account did not preserve the provider profile", self.name).into());
        }
        if self.renews() {
            let path = "/v1/account/sessions/current";
            let headers = [("x-appwrite-project", project), ("x-appwrite-session", proof)];
            send(agent, base, "PATCH", path, &headers, 200)?;
            let mut readback = request(agent, base, path, &headers, 200)?;
            let readback: Value = serde_json::from_slice(&readback.body_mut().read_to_vec()?)?;
            let refresh = match self.name {
                "bitly" => self.refresh(),
                "instagram" => "rotated-access".into(),
                _ => "rotated-refresh".into(),
            };
            if readback["providerAccessToken"] != "rotated-access" || readback["providerRefreshToken"] != refresh {
                return Err(format!("{} session lost the committed renewal credentials", self.name).into());
            }
        }
        if self.name == "bird" && account["$id"] != BIRD_OWNER {
            return Err("Bird linked the workspace to a different account".into());
        }
        if !expected.lock().map_err(|_| "OAuth2 fixture state lock unavailable")?.is_empty() {
            return Err(format!("{} did not make all expected provider requests", self.name).into());
        }
        Ok(calls)
    }
}

fn prove_imported_oidc(agent: &Agent, base: &str, expected: &Queue) -> Result<()> {
    let proof = STANDARD.encode(json!({"id":OIDC_IMPORTED_USER,"secret":OIDC_IMPORTED_SECRET}).to_string());
    let path = "/v1/account/sessions/current";
    let headers = [("x-appwrite-project", PROJECT), ("x-appwrite-session", proof.as_str())];
    for (previous, access, refresh) in [
        ("oidc-legacy-refresh", "oidc-legacy-access-one", "oidc-legacy-refresh-one"),
        ("oidc-legacy-refresh-one", "oidc-legacy-access-two", "oidc-legacy-refresh-two"),
    ] {
        queue_steps(expected, vec![fixtures::oidc::imported_renewal(previous, access, refresh)])?;
        send(agent, base, "PATCH", path, &headers, 200)?;
        let mut response = request(agent, base, path, &headers, 200)?;
        let session: Value = serde_json::from_slice(&response.body_mut().read_to_vec()?)?;
        if session["provider"] != "oidc"
            || session["providerUid"] != "imported-oidc-subject"
            || session["providerAccessToken"] != access
            || session["providerRefreshToken"] != refresh
            || session.get("oidcBinding").is_some()
        {
            return Err("imported OpenID session renewal did not preserve the session contract".into());
        }
    }
    queue_steps(expected, Vec::new())
}

fn queue_steps(expected: &Queue, steps: Vec<fixtures::Step>) -> Result<()> {
    let mut pending = expected.lock().map_err(|_| "OAuth2 fixture state lock unavailable")?;
    if !pending.is_empty() {
        return Err("previous fixture did not make all expected provider requests".into());
    }
    *pending = steps.into();
    Ok(())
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
