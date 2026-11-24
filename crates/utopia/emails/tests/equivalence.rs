//! Differential tests of the hand-written emulations in this crate: the
//! `hasValidLocal()` pattern, and the loose `in_array()` of the domain lists.
//!
//! Both run the PHP expression itself, through `php-std`, and compare it with
//! the native code on generated inputs.

use std::sync::Arc;

use php_std::pcre::Regex;
use utopia_emails::{Email, Lists};

/// `/^[a-zA-Z0-9._+-]+$/`: PHP's `hasValidLocal()` first check.
fn valid_local_pattern() -> Arc<Regex> {
    Regex::compiled(br"/^[a-zA-Z0-9._+-]+$/").expect("the pattern compiles")
}

/// Locals of up to three characters over the class's edges, so both the
/// class and the two dot rules are exercised.
fn locals() -> Vec<String> {
    let alphabet = ['a', 'Z', '0', '.', '_', '+', '-', '!', ' ', '\n', '\r', '\t', 'ü'];
    let mut out = vec![String::new()];
    for _ in 0..3 {
        let mut next = Vec::new();
        for prefix in &out {
            for c in alphabet {
                let mut s = prefix.clone();
                s.push(c);
                next.push(s);
            }
        }
        out.extend(next);
    }
    out.push("a".repeat(64));
    out.push("a".repeat(65));
    out.push(".".to_owned() + &"a".repeat(70));
    out
}

/// `hasValidLocal()`: at most 64 characters, the pattern, no `..`, no dot at
/// either end.
#[test]
fn has_valid_local_matches_the_php_expression() {
    let pattern = valid_local_pattern();
    for local in locals() {
        // `Email` refuses an empty local part and `"0"`, and splits at `@`.
        if local.is_empty() || local == "0" || local.contains('@') {
            continue;
        }
        let Ok(email) = Email::new(format!("{local}@example.com")) else { continue };
        // `Email` trims and lower-cases, so the local read back is not
        // always the generated one: compare on what both sides see.
        let seen = email.local();
        let expected = String::from_utf8_lossy(seen).chars().count() <= 64
            && pattern.is_match(seen)
            && !seen.windows(2).any(|pair| pair == b"..")
            && !seen.starts_with(b".")
            && !seen.ends_with(b".");
        assert_eq!(email.has_valid_local(), expected, "{:?}", String::from_utf8_lossy(seen));
    }
}

/// `DomainList::contains()`: PHP's `in_array($domain, $list)`, a loose string
/// comparison, so two numeric strings compare as numbers.
#[test]
fn list_membership_matches_in_array() {
    let entries = ["1000", "1e3", "0x1A", " 42 ", "0.5", "abc", "it's.com", "0", "007", "+7", "-0", "1_000"];
    let list = Lists::parse(&entries.join("\n"));
    let needles = [
        "1000", "1e3", " 1000", "1000 ", "1E3", "0x1A", "0x1a", "26", " 42 ", "42", "0.5", ".5", "0.50", "abc", "ABC",
        "it's.com", "0", "-0", "+0", "7", "007", "1_000", "1e309", "INF", "NAN", "", " ", "1e", "0e0",
    ];
    for needle in needles {
        let needle_value = serde_json::Value::from(needle);
        let expected =
            entries.iter().any(|entry| php_std::value::loose_eq(&needle_value, &serde_json::Value::from(*entry)));
        assert_eq!(list.contains(needle.as_bytes()), expected, "{needle:?}");
    }
}

/// A parsed list holds one entry per non-empty line; blank lines and repeats
/// do not add entries.
#[test]
fn parsed_lists_hold_their_lines() {
    let list = Lists::parse("a.com\n\nb.com\na.com\n");
    assert_eq!(list.len(), 2);
    assert!(list.contains(b"a.com") && list.contains(b"b.com"));
    assert!(!list.is_empty());
    assert!(Lists::parse("").is_empty() && Lists::parse("").len() == 0);
}

/// The manual additions of the reference list are present, and a subdomain of
/// a listed registrable domain is disposable through it.
#[test]
fn embedded_regressions() {
    let lists = Lists::global();
    for domain in ["euploading.com", "marchslurp.com", "tempmail.org", "throwaway.email"] {
        assert!(lists.is_disposable(domain.as_bytes(), domain.as_bytes()), "{domain}");
    }
    assert!(lists.is_disposable(b"x.6s.lucktaro.com", b"lucktaro.com"));
    assert!(!lists.is_disposable(b"appwrite.io", b"appwrite.io"));
}

/// `FILTER_VALIDATE_EMAIL` without `FILTER_FLAG_EMAIL_UNICODE` only has ASCII
/// classes, so a non-ASCII address is not valid; the Wasm fallback rejects
/// non-ASCII bytes explicitly to keep that.
#[test]
fn non_ascii_addresses_are_not_valid() {
    for address in ["üser@example.com", "user@bücher.example", "user@例え.テスト"] {
        let email = Email::new(address).unwrap_or_else(|e| panic!("{address}: {e}"));
        assert!(!email.is_valid(), "{address}");
    }
    // A non-ASCII domain fails `'test@' . $domain` too; a non-ASCII local
    // part does not make the domain invalid.
    assert!(!Email::new("user@bücher.example").unwrap().has_valid_domain_syntax());
    assert!(!Email::new("user@例え.テスト").unwrap().has_valid_domain_syntax());
    assert!(Email::new("üser@example.com").unwrap().has_valid_domain_syntax());
}
