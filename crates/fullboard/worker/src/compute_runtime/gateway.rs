use std::net::IpAddr;

use worker::{Request, Url, wasm_bindgen, wasm_bindgen::prelude::*, web_sys};

/// Where a guest's outbound request goes. Requests for the instance's own host take the
/// guarded loopback to the project API (`runtime_gateway_request`); any other public
/// http(s) destination goes to the Internet, as an Appwrite function's would. Loopback,
/// private, link-local and special-use destinations are refused (403).
#[wasm_bindgen]
pub fn runtime_gateway_route(url: &str, origin: &str) -> String {
    let Ok(target) = Url::parse(url) else { return "deny".into() };
    let Ok(instance) = Url::parse(origin) else { return "deny".into() };
    if target.host_str().is_some_and(|host| Some(host) == instance.host_str()) {
        return "api".into();
    }
    if public_destination(&target) { "internet".into() } else { "deny".into() }
}

const RESERVED_SUFFIXES: &[&str] = &["localhost", "local", "localdomain", "internal", "home.arpa", "invalid"];

fn public_destination(url: &Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else { return false };
    let host = host.trim_matches(['[', ']']).trim_end_matches('.').to_ascii_lowercase();
    if let Ok(address) = host.parse::<IpAddr>() {
        return public_address(address);
    }
    host.contains('.')
        && !RESERVED_SUFFIXES.iter().any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
}

fn public_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            !(ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
                || ip.is_documentation()
                || ip.is_multicast()
                || a == 0
                || (a == 100 && (64..128).contains(&b))
                || a >= 240)
        }
        IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return public_address(IpAddr::V4(mapped));
            }
            let first = ip.segments()[0];
            !(ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80)
        }
    }
}

#[wasm_bindgen]
pub fn runtime_gateway_request(
    request: web_sys::Request,
    origin: &str,
    project: &str,
) -> Result<Option<web_sys::Request>, JsValue> {
    let request = Request::from(request);
    let url = request.url()?;
    let headers = request.headers();
    let selected = headers.get("X-Appwrite-Project")?;
    if project.is_empty()
        || url.origin().ascii_serialization() != origin
        || !url.username().is_empty()
        || url.password().is_some()
        || !url.path().starts_with("/v1/")
        || url.path() == "/v1/projects"
        || url.path().starts_with("/v1/projects/")
        || request.inner().method() == "CONNECT"
        || headers.has("Upgrade")?
        || headers.get("X-Appwrite-Mode")?.as_deref() == Some("admin")
        || selected.is_some_and(|id| id != project)
        || url
            .query_pairs()
            .any(|(key, value)| (key == "project" && value != project) || (key == "mode" && value == "admin"))
    {
        return Ok(None);
    }
    let mut forwarded = request.clone_mut()?;
    let headers = forwarded.headers_mut()?;
    headers.delete("Host")?;
    headers.set("X-Appwrite-Project", project)?;
    Ok(Some(web_sys::Request::new_with_request_and_init(forwarded.inner(), &redirect_policy())?))
}

fn redirect_policy() -> web_sys::RequestInit {
    let options = web_sys::RequestInit::new();
    options.set_redirect(web_sys::RequestRedirect::Manual);
    options
}

#[cfg(test)]
mod tests {
    use super::runtime_gateway_route as route;

    const ORIGIN: &str = "https://api.example.dev";

    #[test]
    fn own_host_takes_the_guarded_api_path() {
        assert_eq!(route("https://api.example.dev/v1/users", ORIGIN), "api");
        assert_eq!(route("http://api.example.dev/v1/projects?mode=admin", ORIGIN), "api");
    }

    #[test]
    fn public_destinations_reach_the_internet() {
        for url in
            ["https://api.github.com/zen", "http://example.org/", "https://1.1.1.1/", "https://[2606:4700::1111]/"]
        {
            assert_eq!(route(url, ORIGIN), "internet", "{url}");
        }
    }

    #[test]
    fn private_and_special_destinations_are_refused() {
        for url in [
            "http://127.0.0.1:1/v1/users",
            "http://10.0.0.1/",
            "http://192.168.1.1/",
            "http://169.254.169.254/latest/meta-data",
            "http://100.64.0.1/",
            "http://0.0.0.0/",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://localhost:8080/",
            "http://metadata.internal/",
            "http://printer.local/",
            "http://intranet/",
            "ftp://example.org/",
            "https://user:secret@example.org/",
            "not a url",
        ] {
            assert_eq!(route(url, ORIGIN), "deny", "{url}");
        }
    }
}
