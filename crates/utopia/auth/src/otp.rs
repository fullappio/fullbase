//! `Appwrite\Auth\OTPToken`: the `OTP-Token` mail header of
//! `draft-goto-otp-token`, binding a one-time code to the origin that asked for
//! it.
//!
//! | PHP | Rust |
//! |---|---|
//! | `OTPToken::from($code, $origin)` | [`EmailToken::new`] |
//! | `OTPToken::toHeaders()` | [`EmailToken::header`] |
//! | `OTPToken::getValue()` | [`EmailToken::value`] |
//!
//! The origin is canonicalized as RFC 6454 serializes it: scheme and host
//! lowercased, the default port omitted, and nothing past the authority. The
//! draft admits only potentially trustworthy origins, so `http` is accepted for
//! loopback hosts only (`localhost`, `*.localhost`, `[::1]` and `127.0.0.0/8`).
//! Anything that is not printable ASCII, or that carries credentials, a path, a
//! query or a fragment, is refused.

use std::net::Ipv4Addr;

/// The header name.
pub const HEADER: &str = "OTP-Token";

/// A one-time code bound to the origin that asked for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmailToken {
    code: String,
    origin: String,
}

impl EmailToken {
    /// `OTPToken::from()`: `None` when the code or the origin cannot be sent.
    #[must_use]
    pub fn new(code: &str, origin: &str) -> Option<Self> {
        if !printable(code) {
            return None;
        }
        Some(Self { code: code.to_owned(), origin: canonicalize(origin)? })
    }

    /// `OTPToken::toHeaders()`: the header name and its value.
    #[must_use]
    pub fn header(&self) -> (&'static str, String) {
        (HEADER, self.value())
    }

    /// `OTPToken::getValue()`: an RFC 9651 Structured Field String with an
    /// `origin` parameter.
    #[must_use]
    pub fn value(&self) -> String {
        format!("{}; origin={}", quoted(&self.code), quoted(&self.origin))
    }

    /// The code this token carries.
    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }

    /// The canonical origin this token is bound to.
    #[must_use]
    pub fn origin(&self) -> &str {
        &self.origin
    }
}

/// `ctype_print()` in the C locale: nonempty ASCII from space through `~`.
fn printable(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
}

/// `'"' . addcslashes($value, '"\\') . '"'`.
fn quoted(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for character in value.chars() {
        if matches!(character, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

/// `OTPToken::canonicalize()`.
fn canonicalize(origin: &str) -> Option<String> {
    if !printable(origin) {
        return None;
    }
    let (scheme, rest) = origin.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "https" => 443,
        "http" => 80,
        _ => return None,
    };
    if rest.is_empty() || rest.contains(['/', '?', '#', '\\', '@']) {
        return None;
    }

    let (host, port) = split_authority(rest)?;
    // parse_url() is lenient about the authority; an RFC 6454 origin is not.
    if host.is_empty()
        || host.starts_with('[') != host.ends_with(']')
        || host.trim_start_matches('[').contains('[')
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b':' | b'[' | b']'))
    {
        return None;
    }
    let host = host.to_ascii_lowercase();
    let port = match port {
        Some(port) => Some(port.parse::<u16>().ok()?),
        None => None,
    };
    if scheme == "http" && !loopback(&host) {
        return None;
    }

    let mut serialized = format!("{scheme}://{host}");
    if port.is_some_and(|port| port != default_port) {
        serialized.push(':');
        serialized.push_str(&port.expect("checked").to_string());
    }
    Some(serialized)
}

/// Split `host[:port]`, keeping IPv6 literals in brackets. `None` for an empty
/// host or an unterminated bracket.
fn split_authority(authority: &str) -> Option<(&str, Option<&str>)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let host = &authority[..host.len() + 2];
        return match after {
            "" => Some((host, None)),
            after => Some((host, Some(after.strip_prefix(':')?))),
        };
    }
    match authority.split_once(':') {
        Some((host, port)) if !host.is_empty() && !port.is_empty() && !port.contains(':') => Some((host, Some(port))),
        Some(_) => None,
        None if !authority.is_empty() => Some((authority, None)),
        None => None,
    }
}

/// The Secure Contexts loopback test of `OTPToken::isLoopback()`.
fn loopback(host: &str) -> bool {
    if host == "localhost" || host.ends_with(".localhost") || host == "[::1]" {
        return true;
    }
    host.parse::<Ipv4Addr>().is_ok_and(|address| address.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::{EmailToken, HEADER, canonicalize};

    #[test]
    fn header_matches_the_reference() {
        let token = EmailToken::new("123456", "https://example.com").expect("token");
        assert_eq!(token.header(), (HEADER, "\"123456\"; origin=\"https://example.com\"".to_owned()));
        assert_eq!(token.code(), "123456");
        assert_eq!(token.origin(), "https://example.com");
    }

    #[test]
    fn origins_are_canonicalized() {
        assert_eq!(canonicalize("HTTPS://Example.COM").as_deref(), Some("https://example.com"));
        assert_eq!(canonicalize("https://example.com:443").as_deref(), Some("https://example.com"));
        assert_eq!(canonicalize("https://example.com:8443").as_deref(), Some("https://example.com:8443"));
        assert_eq!(canonicalize("http://localhost:80").as_deref(), Some("http://localhost"));
        assert_eq!(canonicalize("http://LOCALHOST:3000").as_deref(), Some("http://localhost:3000"));
        assert_eq!(canonicalize("http://api.localhost").as_deref(), Some("http://api.localhost"));
        assert_eq!(canonicalize("http://127.0.0.1").as_deref(), Some("http://127.0.0.1"));
        assert_eq!(canonicalize("http://127.255.0.1:8080").as_deref(), Some("http://127.255.0.1:8080"));
        assert_eq!(canonicalize("http://[::1]:8080").as_deref(), Some("http://[::1]:8080"));
    }

    #[test]
    fn untrustworthy_or_non_origin_urls_are_refused() {
        for origin in [
            "",
            "example.com",
            "ftp://example.com",
            "http://example.com",
            "http://10.0.0.1",
            "http://[2001:db8::1]",
            "http://127.0.0.1/",
            "http://127.0.0.1/path",
            "http://127.0.0.1?query",
            "http://127.0.0.1#fragment",
            "http://user@127.0.0.1",
            "http://127.0.0.1\\path",
            "http://127.0.0.1:abc",
            "http://127.0.0.1:70000",
            "http://",
            "http://[::1",
            "http://127.0.0.1:",
            "https://exa mple.com",
            "https://example.com\n",
        ] {
            assert_eq!(canonicalize(origin), None, "{origin:?}");
        }
    }

    #[test]
    fn codes_are_printable_and_quoted_like_addcslashes() {
        assert!(EmailToken::new("", "https://example.com").is_none());
        assert!(EmailToken::new("12\n34", "https://example.com").is_none());
        assert!(EmailToken::new("12é34", "https://example.com").is_none());

        let token = EmailToken::new("12\"34\\56", "https://example.com").expect("token");
        assert_eq!(token.value(), "\"12\\\"34\\\\56\"; origin=\"https://example.com\"");
    }
}
