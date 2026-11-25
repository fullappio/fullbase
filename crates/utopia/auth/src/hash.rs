//! `Utopia\Auth\Hash` and its eight algorithms as configuration, and the
//! `Appwrite\Auth\Validator\Hash` guards that accept an imported hash.
//!
//! | PHP | Rust |
//! |---|---|
//! | `Hashes\{Argon2,Bcrypt,Scrypt,ScryptModified,Sha,MD5,PHPass,Plaintext}::getName()` | [`Algorithm::name`], [`Algorithm::from_name`] |
//! | the eight constructors' defaults | [`Algorithm::default_options`] |
//! | `Validator\Hash\Argon2::isValid()` | [`parse_argon2`], [`valid_argon2`] |
//! | `Validator\Hash\Bcrypt::isValid()` | [`parse_bcrypt`], [`valid_bcrypt`] |
//! | `Validator\Hash\PHPass::isValid()` | [`parse_phpass`], [`valid_phpass`] |
//!
//! This module holds what PHP's classes decide before and after the primitive:
//! the option array each constructor sets, and the shape and cost bounds an
//! imported hash must have. Computing the hash itself is `password_hash()`,
//! `crypt()` and `hash()`, which live in `php-std`; [`crate::scrypt`],
//! [`crate::firebase`] and [`crate::phpass`] cover the rest.
//!
//! The bounds are the reference's import bounds (`Validator\Hash`), not a
//! runtime policy: a verifier may still cap below them, as the Worker does for
//! Argon2 threads and bcrypt cost.

use serde_json::{Map, Value, json};

/// The algorithms of `Utopia\Auth\Hashes`, in the order `Proofs\Password`
/// registers them (plaintext is a hash class but not a proof algorithm).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algorithm {
    /// `Hashes\Argon2`, `password_hash(PASSWORD_ARGON2ID)`.
    Argon2,
    /// `Hashes\Bcrypt`, `password_hash(PASSWORD_BCRYPT)`.
    Bcrypt,
    /// `Hashes\Scrypt`, PECL `scrypt()`.
    Scrypt,
    /// `Hashes\ScryptModified`, Firebase's modified scrypt.
    ScryptModified,
    /// `Hashes\Sha`, `hash()`.
    Sha,
    /// `Hashes\MD5`, `md5()`.
    Md5,
    /// `Hashes\PHPass`, phpass's portable and bcrypt hashes.
    Phpass,
    /// `Hashes\Plaintext`, the value itself.
    Plaintext,
}

/// The nine hash classes, `getName()` order.
pub const ALGORITHMS: [Algorithm; 8] = [
    Algorithm::Argon2,
    Algorithm::Bcrypt,
    Algorithm::Scrypt,
    Algorithm::ScryptModified,
    Algorithm::Sha,
    Algorithm::Md5,
    Algorithm::Phpass,
    Algorithm::Plaintext,
];

impl Algorithm {
    /// `getName()`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Argon2 => "argon2",
            Self::Bcrypt => "bcrypt",
            Self::Scrypt => "scrypt",
            Self::ScryptModified => "scryptMod",
            Self::Sha => "sha",
            Self::Md5 => "md5",
            Self::Phpass => "phpass",
            Self::Plaintext => "plaintext",
        }
    }

    /// The algorithm `getName()` (or a `Proofs\Password` constant) names.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        ALGORITHMS.into_iter().find(|algorithm| algorithm.name() == name)
    }

    /// The option array the reference constructor sets, with the fresh salts
    /// `Scrypt` and `ScryptModified` generate.
    ///
    /// `PHPass::$random_state` is absent: it seeds that class's `/dev/urandom`
    /// fallback, which this crate never uses.
    #[must_use]
    pub fn default_options(self) -> Map<String, Value> {
        let mut options = Map::new();
        let mut set = |key: &str, value: Value| {
            options.insert(key.to_owned(), value);
        };
        match self {
            Self::Argon2 => {
                set("type", json!("argon2"));
                set("memory_cost", json!(65_536));
                set("time_cost", json!(4));
                set("threads", json!(3));
            }
            Self::Bcrypt => {
                set("type", json!("bcrypt"));
                set("cost", json!(8));
            }
            Self::Scrypt => {
                set("type", json!("scrypt"));
                set("costCpu", json!(8));
                set("costMemory", json!(14));
                set("costParallel", json!(1));
                set("length", json!(64));
                set("salt", json!(crate::token::hex(&crate::random_bytes(16))));
            }
            Self::ScryptModified => {
                set("type", json!("scryptMod"));
                set("salt", json!(base64(&crate::random_bytes(16))));
                set("saltSeparator", json!(base64(&crate::random_bytes(16))));
                set("signerKey", json!(base64(&crate::random_bytes(32))));
            }
            Self::Sha => set("version", json!("sha256")),
            Self::Md5 => set("type", json!("md5")),
            Self::Phpass => {
                set("type", json!("phpass"));
                set("iteration_count_log2", json!(8));
                set("portable_hashes", json!(false));
            }
            Self::Plaintext => set("type", json!("plaintext")),
        }
        options
    }
}

/// `base64_encode()` of a random value: standard alphabet, padded.
fn base64(value: &[u8]) -> String {
    use base64::{Engine, engine::general_purpose::STANDARD};

    STANDARD.encode(value)
}

/// `Argon2`'s cost parameters, as a verified hash reports them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Argon2Costs {
    /// `m=`: memory in KiB.
    pub memory: u32,
    /// `t=`: passes.
    pub time: u32,
    /// `p=`: lanes.
    pub threads: u32,
}

/// `Validator\Hash\Argon2::MEMORY_MAX`.
pub const ARGON2_MEMORY_MAX: u32 = 262_144;
/// `Validator\Hash\Argon2::TIME_MAX`.
pub const ARGON2_TIME_MAX: u32 = 10;
/// `Validator\Hash\Argon2::THREADS_MAX`.
pub const ARGON2_THREADS_MAX: u32 = 16;
/// `Validator\Hash\Argon2::SALT_MIN`, in decoded bytes.
pub const ARGON2_SALT_MIN: usize = 8;
/// `Validator\Hash\Argon2::TAG_MIN`, in decoded bytes.
pub const ARGON2_TAG_MIN: usize = 4;
/// `Validator\Hash\Argon2::COST_VERSION` values: Argon2 1.0 and 1.3.
pub const ARGON2_VERSIONS: [&str; 2] = ["v=16", "v=19"];
/// `Validator\Hash\Bcrypt::COST_MIN`.
pub const BCRYPT_COST_MIN: u32 = 4;
/// `Validator\Hash\Bcrypt::COST_MAX`.
pub const BCRYPT_COST_MAX: u32 = 15;
/// `Validator\Hash\PHPass::ITERATIONS_MIN`, the `itoa64` index.
pub const PHPASS_ITERATIONS_MIN: u32 = 7;
/// `Validator\Hash\PHPass::ITERATIONS_MAX`, the `itoa64` index.
pub const PHPASS_ITERATIONS_MAX: u32 = 16;
/// `Hashes\Sha`'s accepted versions.
pub const SHA_VERSIONS: [&str; 9] =
    ["sha1", "sha224", "sha256", "sha384", "sha512", "sha3-224", "sha3-256", "sha3-384", "sha3-512"];

/// `Validator\Hash\Argon2::isValid()`, as the costs it validates.
///
/// `None` unless the value is a `$argon2i$`/`$argon2id$` PHC string of version
/// 16 or 19 with base64 salt and tag (8 and 4 decoded bytes at least), three
/// costs `m=`, `t=`, `p=` within [`ARGON2_MEMORY_MAX`], [`ARGON2_TIME_MAX`] and
/// [`ARGON2_THREADS_MAX`], and at least 8 KiB of memory per lane.
#[must_use]
pub fn parse_argon2(hash: &str) -> Option<Argon2Costs> {
    if !(8..=256).contains(&hash.len()) {
        return None;
    }
    let parts: Vec<&str> = hash.split('$').collect();
    let [empty, algorithm, version, costs, salt, tag] = parts.as_slice() else {
        return None;
    };
    if !empty.is_empty() || !matches!(*algorithm, "argon2i" | "argon2id") || !ARGON2_VERSIONS.contains(version) {
        return None;
    }
    if !encoded(salt, ARGON2_SALT_MIN) || !encoded(tag, ARGON2_TAG_MIN) {
        return None;
    }
    let costs: Vec<&str> = costs.split(',').collect();
    let [memory, time, threads] = costs.as_slice() else {
        return None;
    };
    let memory = prefixed(memory, "m=")?;
    let time = prefixed(time, "t=")?;
    let threads = prefixed(threads, "p=")?;
    if memory > ARGON2_MEMORY_MAX || time > ARGON2_TIME_MAX || threads > ARGON2_THREADS_MAX || memory < 8 * threads {
        return None;
    }
    Some(Argon2Costs { memory, time, threads })
}

/// `Validator\Hash\Argon2::isValid()`.
#[must_use]
pub fn valid_argon2(hash: &str) -> bool {
    parse_argon2(hash).is_some()
}

/// A base64 salt or tag: nonempty, inside the reference alphabet, not a lone
/// final character, and at least `minimum` decoded bytes.
fn encoded(value: &str, minimum: usize) -> bool {
    !value.is_empty()
        && value.len() % 4 != 1
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
        && value.len() * 3 / 4 >= minimum
}

/// A decimal cost after its prefix, `1..=u32::MAX` and at least 1.
fn prefixed(value: &str, prefix: &str) -> Option<u32> {
    let digits = value.strip_prefix(prefix)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let cost = digits.parse::<u32>().ok()?;
    (cost >= 1).then_some(cost)
}

/// `Validator\Hash\Bcrypt::isValid()`, as its cost.
///
/// `None` unless the value is 60 bytes of `$2a$`, `$2b$`, `$2x$` or `$2y$`,
/// a two-digit cost in [`BCRYPT_COST_MIN`]..=[`BCRYPT_COST_MAX`], and a salt
/// and digest inside crypt_blowfish's alphabet.
#[must_use]
pub fn parse_bcrypt(hash: &str) -> Option<u32> {
    /// crypt_blowfish's base64 alphabet.
    const ALPHABET: &[u8; 64] = b"./ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

    if !(8..=256).contains(&hash.len()) {
        return None;
    }
    let bytes = hash.as_bytes();
    if bytes.len() != 60 || !matches!(&bytes[..4], b"$2a$" | b"$2b$" | b"$2x$" | b"$2y$") || bytes[6] != b'$' {
        return None;
    }
    let cost = std::str::from_utf8(&bytes[4..6]).ok()?;
    if !cost.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let cost = cost.parse::<u32>().ok()?;
    if !(BCRYPT_COST_MIN..=BCRYPT_COST_MAX).contains(&cost) {
        return None;
    }
    bytes[7..].iter().all(|byte| ALPHABET.contains(byte)).then_some(cost)
}

/// `Validator\Hash\Bcrypt::isValid()`.
#[must_use]
pub fn valid_bcrypt(hash: &str) -> bool {
    parse_bcrypt(hash).is_some()
}

/// `Validator\Hash\PHPass::isValid()`, as the `itoa64` index of its iteration
/// count: 7 to 16, so at most `2^16` MD5 rounds.
///
/// A bcrypt hash (`$2…`) is accepted exactly as [`parse_bcrypt`] accepts it,
/// with `None` here: the reference delegates that branch to `Bcrypt`.
#[must_use]
pub fn parse_phpass(hash: &str) -> Option<u32> {
    if !(8..=256).contains(&hash.len()) {
        return None;
    }
    if hash.starts_with("$2") {
        return None;
    }
    let bytes = hash.as_bytes();
    if bytes.len() != 34 || !matches!(&bytes[..3], b"$P$" | b"$H$") {
        return None;
    }
    // The salt and digest must stay in phpass's alphabet, or the stored hash
    // could never match.
    if bytes[4..].iter().any(|byte| !crate::phpass::ITOA64.contains(byte)) {
        return None;
    }
    let iterations = crate::phpass::ITOA64.iter().position(|character| *character == bytes[3])? as u32;
    (PHPASS_ITERATIONS_MIN..=PHPASS_ITERATIONS_MAX).contains(&iterations).then_some(iterations)
}

/// `Validator\Hash\PHPass::isValid()` for the portable branch.
#[must_use]
pub fn valid_phpass(hash: &str) -> bool {
    parse_phpass(hash).is_some() || valid_bcrypt(hash)
}

#[cfg(test)]
mod tests {
    use super::{
        ALGORITHMS, Algorithm, Argon2Costs, SHA_VERSIONS, parse_argon2, parse_bcrypt, parse_phpass, valid_argon2,
        valid_bcrypt, valid_phpass,
    };

    /// A PHC string with a 16-byte salt, a 13-byte tag and the Worker's costs.
    const ARGON2: &str = "$argon2id$v=19$m=7168,t=5,p=1$c29tZXNhbHRzb21lc2FsdA$SGVsbG8gd29ybGQhIQ";
    /// The classic bcrypt vector, cost 10.
    const BCRYPT: &str = "$2a$10$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy";
    /// Portable phpass, count character `5` (`itoa64[7]`).
    const PHPASS: &str = "$P$5abcdefghTirbPJao7vjX0d/TOtGeU/";

    #[test]
    fn names_round_trip_and_match_the_reference() {
        for algorithm in ALGORITHMS {
            assert_eq!(Algorithm::from_name(algorithm.name()), Some(algorithm));
        }
        assert_eq!(Algorithm::Argon2.name(), "argon2");
        assert_eq!(Algorithm::ScryptModified.name(), "scryptMod");
        assert_eq!(Algorithm::Plaintext.name(), "plaintext");
        assert_eq!(Algorithm::from_name("sha3-256"), None);
        assert_eq!(Algorithm::from_name(""), None);
        assert_eq!(ALGORITHMS.len(), 8);
    }

    #[test]
    fn default_options_are_the_constructor_defaults() {
        let argon2 = Algorithm::Argon2.default_options();
        assert_eq!(argon2["type"], "argon2");
        assert_eq!(argon2["memory_cost"], 65_536);
        assert_eq!(argon2["time_cost"], 4);
        assert_eq!(argon2["threads"], 3);

        let bcrypt = Algorithm::Bcrypt.default_options();
        assert_eq!(bcrypt["cost"], 8);

        let scrypt = Algorithm::Scrypt.default_options();
        assert_eq!(scrypt["costCpu"], 8);
        assert_eq!(scrypt["costMemory"], 14);
        assert_eq!(scrypt["costParallel"], 1);
        assert_eq!(scrypt["length"], 64);
        // bin2hex(random_bytes(16)): 32 lowercase hex characters.
        let salt = scrypt["salt"].as_str().expect("salt");
        assert_eq!(salt.len(), 32);
        assert!(salt.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));

        let modified = Algorithm::ScryptModified.default_options();
        assert_eq!(modified["salt"].as_str().map(str::len), Some(24)); // 16 bytes, padded
        assert_eq!(modified["saltSeparator"].as_str().map(str::len), Some(24));
        assert_eq!(modified["signerKey"].as_str().map(str::len), Some(44)); // 32 bytes, padded

        // Sha sets only its version; every other constructor records its type.
        assert_eq!(Algorithm::Sha.default_options().len(), 1);
        assert_eq!(Algorithm::Sha.default_options()["version"], "sha256");
        for algorithm in [
            Algorithm::Argon2,
            Algorithm::Bcrypt,
            Algorithm::Scrypt,
            Algorithm::ScryptModified,
            Algorithm::Md5,
            Algorithm::Phpass,
            Algorithm::Plaintext,
        ] {
            assert_eq!(algorithm.default_options()["type"], algorithm.name());
        }
        assert_eq!(Algorithm::Phpass.default_options()["iteration_count_log2"], 8);
        assert_eq!(Algorithm::Phpass.default_options()["portable_hashes"], false);
        assert_eq!(Algorithm::Md5.default_options().len(), 1);
        assert_eq!(Algorithm::Plaintext.default_options().len(), 1);
    }

    #[test]
    fn argon2_accepts_the_reference_shapes() {
        assert_eq!(parse_argon2(ARGON2), Some(Argon2Costs { memory: 7168, time: 5, threads: 1 }));
        // argon2i, version 16, one-digit costs.
        assert_eq!(
            parse_argon2("$argon2i$v=16$m=8,t=1,p=1$YWJjZGVmZ2g$YWJjZA"),
            Some(Argon2Costs { memory: 8, time: 1, threads: 1 })
        );
        // Unpadded base64 is the reference's format; a 4-character salt is 3
        // bytes, below the minimum, but 12 characters are 9.
        assert!(valid_argon2("$argon2id$v=19$m=8,t=1,p=1$YWJjZGVmZ2hpamts$YWJjZA"));
        // Exactly 256 bytes is still a password.
        let padded = format!("$argon2id$v=19$m=8,t=1,p=1$YWJjZGVmZ2hpamts$YWJjZA{}", "A".repeat(256 - 48));
        assert!(padded.len() > 256 == false);
        assert!(valid_argon2(&padded));
    }

    #[test]
    fn argon2_refuses_what_the_reference_refuses() {
        for invalid in [
            "",
            "password",
            "$argon2id$v=19$m=7168,t=5,p=1$c29tZXNhbHRzb21lc2FsdA", // five parts
            "$argon2id$v=19$m=7168,t=5,p=1$c29tZXNhbHRzb21lc2FsdA$SGVsbG8$extra",
            "argon2id$v=19$m=7168,t=5,p=1$c29tZXNhbHRzb21lc2FsdA$SGVsbG8gd29ybGQhIQ",
            "$argon2d$v=19$m=7168,t=5,p=1$c29tZXNhbHRzb21lc2FsdA$SGVsbG8gd29ybGQhIQ",
            "$argon2id$v=18$m=7168,t=5,p=1$c29tZXNhbHRzb21lc2FsdA$SGVsbG8gd29ybGQhIQ",
            "$argon2id$v=19$m=0,t=5,p=1$c29tZXNhbHRzb21lc2FsdA$SGVsbG8gd29ybGQhIQ",
            "$argon2id$v=19$m=262145,t=5,p=1$c29tZXNhbHRzb21lc2FsdA$SGVsbG8gd29ybGQhIQ",
            "$argon2id$v=19$m=7168,t=11,p=1$c29tZXNhbHRzb21lc2FsdA$SGVsbG8gd29ybGQhIQ",
            "$argon2id$v=19$m=7168,t=5,p=17$c29tZXNhbHRzb21lc2FsdA$SGVsbG8gd29ybGQhIQ",
            "$argon2id$v=19$m=7168,t=5,p=0$c29tZXNhbHRzb21lc2FsdA$SGVsbG8gd29ybGQhIQ",
            // 8 KiB per lane: m=8 with p=2 is impossible.
            "$argon2id$v=19$m=8,t=5,p=2$c29tZXNhbHRzb21lc2FsdA$SGVsbG8gd29ybGQhIQ",
            // t= und p= swapped, a missing cost, a non-numeric cost.
            "$argon2id$v=19$t=5,m=7168,p=1$c29tZXNhbHRzb21lc2FsdA$SGVsbG8gd29ybGQhIQ",
            "$argon2id$v=19$m=7168,t=5$c29tZXNhbHRzb21lc2FsdA$SGVsbG8gd29ybGQhIQ",
            "$argon2id$v=19$m=abc,t=5,p=1$c29tZXNhbHRzb21lc2FsdA$SGVsbG8gd29ybGQhIQ",
            // A 3-byte salt, a 3-byte tag, a lone final base64 character.
            "$argon2id$v=19$m=7168,t=5,p=1$YWJj$SGVsbG8gd29ybGQhIQ",
            "$argon2id$v=19$m=7168,t=5,p=1$c29tZXNhbHRzb21lc2FsdA$YWJj",
            "$argon2id$v=19$m=7168,t=5,p=1$c29tZXNhbHRzb21lc2FsdA$SGVsbG8gd29ybGQhIRA",
            // A character outside the base64 alphabet, and the empty value.
            "$argon2id$v=19$m=7168,t=5,p=1$c29tZXNhbHRzb21lc2FsdA$SGVsbG8gd29ybGQhIR",
            "$argon2id$v=19$m=7168,t=5,p=1$$SGVsbG8gd29ybGQhIQ",
        ] {
            assert!(!valid_argon2(invalid), "{invalid:?}");
        }
    }

    #[test]
    fn bcrypt_accepts_the_reference_shapes() {
        assert_eq!(parse_bcrypt(BCRYPT), Some(10));
        assert_eq!(
            parse_bcrypt("$2y$04$abcdefghijklmnopqrstuuJ4J4J4J4J4J4J4J4J4J4J4J4J4J4J4J4"),
            Some(4)
        );
        assert_eq!(
            parse_bcrypt("$2x$15$abcdefghijklmnopqrstuuJ4J4J4J4J4J4J4J4J4J4J4J4J4J4J4J4"),
            Some(15)
        );
    }

    #[test]
    fn bcrypt_refuses_what_the_reference_refuses() {
        for invalid in [
            "",
            "$2a$10$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhW",  // 59 bytes
            "$2a$10$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy!", // 61 bytes
            "$2c$10$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy",  // prefix
            "$2a$10N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy",   // no '$' at 6
            "$2a$03$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy",  // cost below 4
            "$2a$16$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy",  // cost above 15
            "$2a$xx$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy",  // digits
            "$2a$10$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhW+",  // alphabet
        ] {
            assert!(!valid_bcrypt(invalid), "{invalid:?}");
        }
    }

    #[test]
    fn phpass_accepts_portable_and_bcrypt_hashes() {
        assert_eq!(parse_phpass(PHPASS), Some(7));
        assert_eq!(parse_phpass("$H$512345678dE48gKMku/TtfmWiAJpXn0"), Some(7));
        // itoa64[16] is 'F' (2^16 rounds), the reference's import maximum.
        assert_eq!(parse_phpass("$P$FabcdefghTirbPJao7vjX0d/TOtGeU/"), Some(16));
        // The bcrypt branch belongs to Bcrypt; PHPass::isValid() accepts it.
        assert_eq!(parse_phpass(BCRYPT), None);
        assert!(valid_phpass(BCRYPT));
    }

    #[test]
    fn phpass_refuses_what_the_reference_refuses() {
        for invalid in [
            "",
            "$P$5abcdefghTirbPJao7vjX0d/TOtGe",     // 33 bytes
            "$P$5abcdefghTirbPJao7vjX0d/TOtGeU/0", // 35 bytes
            "$S$5abcdefghTirbPJao7vjX0d/TOtGeU/",  // prefix
            "$P$3abcdefghTirbPJao7vjX0d/TOtGeU/",  // 6 rounds, below the import minimum
            "$P$gabcdefghTirbPJao7vjX0d/TOtGeU/",  // 17 rounds, above the import maximum
            "$P$!abcdefghTirbPJao7vjX0d/TOtGeU/",  // not in itoa64
            "$P$5abcdefghTirbPJao7vjX0d/TOtGeU!",  // alphabet in the digest
        ] {
            assert!(!valid_phpass(invalid), "{invalid:?}");
        }
    }

    #[test]
    fn sha_versions_are_the_reference_list() {
        assert_eq!(SHA_VERSIONS.len(), 9);
        assert!(SHA_VERSIONS.contains(&"sha256"));
        assert!(!SHA_VERSIONS.contains(&"sha512/224"));
        assert!(!SHA_VERSIONS.contains(&"sha3"));
    }
}