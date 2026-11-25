//! The password validators of `Appwrite\Auth\Validator`, with PHP's byte semantics:
//! `Password`, `PasswordStrength`, `PasswordDictionary`, `PersonalData` and
//! `PasswordHistory`, plus `Utopia\Auth\Proofs\Password::generate()`.
//!
//! | PHP | Rust |
//! |---|---|
//! | `Password::isValid()` | [`valid`] |
//! | `PasswordStrength::isValid()`, `getDescription()` | [`Strength::is_valid`], [`Strength::description`] |
//! | `PasswordDictionary::isValid()` | [`blocked_by_dictionary`] |
//! | `PersonalData::isValid()` | [`PersonalData::is_valid`] |
//! | `PasswordHistory::isValid()` | [`matches_history`] |
//! | `Proofs\Password::generate()` | [`generate`] |
//!
//! Lengths are `strlen()`: bytes, not characters. `PasswordStrength` reads `[A-Z]`,
//! `[a-z]` and `\d` without `/u`, so those checks are ASCII; its symbol class is
//! `[^\p{L}\p{N}\s]` with `/u`, so letters and numbers are Unicode and `\s` is the
//! ASCII whitespace PCRE matches unless `PCRE2_UCP` is set. [`is_letter`] is
//! PCRE2's `\p{L}`: the standard library's `char::is_alphabetic` is the wider
//! `Alphabetic` property, whose `Other_Alphabetic` characters are listed in
//! `other_alphabetic.rs`.

mod other_alphabetic;

/// `Password`: the shortest accepted password, in bytes.
pub const MIN_LENGTH: usize = 8;

/// `Password`: the longest accepted password, in bytes.
pub const MAX_LENGTH: usize = 256;

/// `Password::getDescription()`.
pub const DESCRIPTION: &str = "Password must be between 8 and 256 characters long.";

/// `PasswordDictionary::getDescription()`.
pub const DICTIONARY_DESCRIPTION: &str =
    "Password must be between 8 and 256 characters long, and must not be a common or custom blocked password.";

/// `PersonalData::getDescription()`.
pub const PERSONAL_DATA_DESCRIPTION: &str =
    "Password must not include any personal data like your name, email, phone number, or custom blocked terms.";

/// `PasswordHistory::getDescription()`.
pub const HISTORY_DESCRIPTION: &str = "Password shouldn't be in the history.";

/// `Proofs\Password::$defaultLength`: generated passwords are 16 characters.
pub const GENERATED_LENGTH: usize = 16;

/// `Proofs\Password::$defaultCharset`.
pub const GENERATED_CHARSET: &str =
    "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789!@#$%^&*()_+-=[]{}|;:,.<>?";

/// `Password::isValid()`: between [`MIN_LENGTH`] and [`MAX_LENGTH`] bytes, or the
/// empty string when `allow_empty` is set.
#[must_use]
pub fn valid(value: &str, allow_empty: bool) -> bool {
    (allow_empty && value.is_empty()) || (MIN_LENGTH..=MAX_LENGTH).contains(&value.len())
}

/// `PasswordStrength`: a project's minimum length and character requirements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Strength {
    /// `PasswordStrength::$min`.
    pub min: usize,
    /// `PasswordStrength::$uppercase`.
    pub uppercase: bool,
    /// `PasswordStrength::$lowercase`.
    pub lowercase: bool,
    /// `PasswordStrength::$number`.
    pub number: bool,
    /// `PasswordStrength::$symbols`.
    pub symbols: bool,
}

impl Default for Strength {
    fn default() -> Self {
        Self { min: MIN_LENGTH, uppercase: false, lowercase: false, number: false, symbols: false }
    }
}

impl Strength {
    /// The project policy, as `PasswordStrength::__construct()` reads it.
    #[must_use]
    pub const fn new(min: usize, uppercase: bool, lowercase: bool, number: bool, symbols: bool) -> Self {
        Self { min, uppercase, lowercase, number, symbols }
    }

    /// `PasswordStrength::isValid()`.
    #[must_use]
    pub fn is_valid(&self, value: &str, allow_empty: bool) -> bool {
        if !valid(value, allow_empty) {
            return false;
        }
        if allow_empty && value.is_empty() {
            return true;
        }
        if value.len() < self.min {
            return false;
        }
        if self.uppercase && !value.bytes().any(|byte| byte.is_ascii_uppercase()) {
            return false;
        }
        if self.lowercase && !value.bytes().any(|byte| byte.is_ascii_lowercase()) {
            return false;
        }
        if self.number && !value.bytes().any(|byte| byte.is_ascii_digit()) {
            return false;
        }
        if self.symbols && !value.chars().any(is_symbol) {
            return false;
        }
        true
    }

    /// `PasswordStrength::getDescription()`.
    #[must_use]
    pub fn description(&self) -> String {
        let mut requirements = vec![format!("between {} and {MAX_LENGTH} characters long", self.min)];
        for (required, requirement) in [
            (self.uppercase, "include an uppercase letter"),
            (self.lowercase, "include a lowercase letter"),
            (self.number, "include a number"),
            (self.symbols, "include a symbol"),
        ] {
            if required {
                requirements.push(requirement.to_owned());
            }
        }
        format!("Password must be {}.", requirements.join(", "))
    }
}

/// `[^\p{L}\p{N}\s]` with `/u`: not a letter, a number, or PCRE's ASCII whitespace.
fn is_symbol(value: char) -> bool {
    !(is_letter(value) || value.is_numeric() || is_space(value))
}

/// `\p{L}`, PCRE2's General_Category `Letter`.
fn is_letter(value: char) -> bool {
    value.is_alphabetic() && !other_alphabetic::contains(value as u32)
}

/// `\s` without `PCRE2_UCP`: space, `\t`, `\n`, `\r`, `\f` and `\v`.
fn is_space(value: char) -> bool {
    matches!(value, ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}')
}

/// `Proofs\Password::generate()`: `length` characters drawn uniformly from
/// `charset` by byte index, as the reference indexes the string.
///
/// `None` where the reference throws: `length` below 8 (`setLength()`) or a
/// charset shorter than 10 bytes (`setCharset()`). A charset whose bytes do not
/// form valid UTF-8 is also refused, where PHP would return a malformed string.
#[must_use]
pub fn generate(length: usize, charset: &str) -> Option<String> {
    if length < MIN_LENGTH || charset.len() < 10 {
        return None;
    }
    let alphabet = charset.as_bytes();
    let mut password = Vec::with_capacity(length);
    while password.len() < length {
        for byte in crate::random_bytes(64) {
            // `random_int(0, count - 1)` by rejection sampling, so no byte of
            // the charset is more likely than another.
            let limit = 256 - (256 % alphabet.len());
            if usize::from(byte) < limit {
                password.push(alphabet[usize::from(byte) % alphabet.len()]);
                if password.len() == length {
                    break;
                }
            }
        }
    }
    String::from_utf8(password).ok()
}

/// `PasswordDictionary::isValid()`: an exact, case-sensitive match against the
/// embedded common-password list or the project's deny list, when enabled.
#[must_use]
pub fn blocked_by_dictionary<'a>(
    value: &str,
    enabled: bool,
    dictionary: impl IntoIterator<Item = &'a str>,
    deny_list: &[String],
) -> bool {
    enabled && (dictionary.into_iter().any(|entry| entry == value) || deny_list.iter().any(|entry| entry == value))
}

/// `PersonalData`: the account values a password must not contain.
#[derive(Clone, Copy, Debug, Default)]
pub struct PersonalData<'a> {
    /// The account's user ID, or `""`.
    pub user: &'a str,
    /// The account's email address, or `""`.
    pub email: &'a str,
    /// The account's name, or `""`.
    pub name: &'a str,
    /// The account's phone number, or `""`.
    pub phone: &'a str,
    /// `PersonalData::$strict`: keep the case of the password and the account values.
    pub strict: bool,
    /// `PersonalData::$allowEmpty`: accept the empty password.
    pub allow_empty: bool,
    /// `PersonalData::$denyList`: project terms, matched as substrings.
    pub deny_list: &'a [String],
}

impl PersonalData<'_> {
    /// `PersonalData::isValid()`.
    #[must_use]
    pub fn is_valid(&self, password: &str) -> bool {
        if !valid(password, self.allow_empty) {
            return false;
        }

        let (password, user, email, name, phone) = if self.strict {
            (
                password.to_owned(),
                self.user.to_owned(),
                self.email.to_owned(),
                self.name.to_owned(),
                self.phone.to_owned(),
            )
        } else {
            (
                password.to_ascii_lowercase(),
                self.user.to_ascii_lowercase(),
                self.email.to_ascii_lowercase(),
                self.name.to_ascii_lowercase(),
                self.phone.to_ascii_lowercase(),
            )
        };
        let (user, email, name) = (user.as_str(), email.as_str(), name.as_str());
        let phone = phone.as_str();

        // The reference guards these with `if ($value && ...)`, so the string
        // "0" is skipped exactly as PHP's truthiness skips it.
        if truthy(user) && contains(&password, user) {
            return false;
        }
        if truthy(email) {
            if contains(&password, email) {
                return false;
            }
            // PHP's strpos() finds the empty string at 0: an email that starts with
            // '@' would reject every password, exactly as the reference does.
            if contains(&password, email.split_once('@').map_or(email, |(local, _)| local)) {
                return false;
            }
        }
        if truthy(name) && contains(&password, name) {
            return false;
        }
        if truthy(phone) {
            let digits = phone.replace('+', "");
            if contains(&password, &digits) || contains(&password, phone) {
                return false;
            }
        }
        for term in self.deny_list {
            let term = if self.strict { term.clone() } else { term.to_ascii_lowercase() };
            if !term.is_empty() && contains(&password, &term) {
                return false;
            }
        }
        true
    }
}

/// PHP truthiness for the account values: `""` and `"0"` are false.
fn truthy(value: &str) -> bool {
    !value.is_empty() && value != "0"
}

/// `strpos($haystack, $needle) !== false`. Rust's `contains("")` is true, as
/// PHP's `strpos($haystack, "")` is 0.
fn contains(haystack: &str, needle: &str) -> bool {
    haystack.contains(needle)
}

/// `PasswordHistory::isValid()`: whether any stored hash still verifies the password.
/// `verify` is the hash named by the account's `hash` attribute.
#[must_use]
pub fn matches_history<'a>(
    value: &str,
    history: impl IntoIterator<Item = &'a str>,
    mut verify: impl FnMut(&str, &str) -> bool,
) -> bool {
    history.into_iter().any(|hash| truthy(hash) && verify(value, hash))
}

#[cfg(test)]
mod tests {
    use super::{
        MIN_LENGTH, PersonalData, Strength, blocked_by_dictionary, generate, is_symbol, matches_history, valid,
    };

    #[test]
    fn length_is_measured_in_bytes() {
        assert!(!valid("1234567", false));
        assert!(valid("12345678", false));
        assert!(valid(&"a".repeat(256), false));
        assert!(!valid(&"a".repeat(257), false));
        assert!(!valid("", false));
        assert!(valid("", true));
        // "é" is two bytes: seven characters but eight bytes.
        assert!(valid("ééééééé", false));
    }

    #[test]
    fn strength_matches_the_reference_classes() {
        let policy = Strength::new(12, true, true, true, true);
        assert!(!policy.is_valid("Short1!", false));
        assert!(!policy.is_valid("longenough1!", false));
        assert!(!policy.is_valid("Longenough!", false));
        assert!(!policy.is_valid("Longenough1", false));
        assert!(policy.is_valid("Longenough1!", false));
        assert!(policy.is_valid("", true));

        // [A-Z], [a-z] and \d are ASCII without /u.
        assert!(!Strength::new(8, true, false, false, false).is_valid("éééééééé", false));
        assert!(!Strength::new(8, false, true, false, false).is_valid("ÉÉÉÉÉÉÉÉ", false));
        assert!(!Strength::new(8, false, false, true, false).is_valid("١٢٣٤٥٦٧٨", false));

        // Symbols are Unicode letters/numbers excluded, ASCII whitespace excluded.
        assert!(Strength::new(8, false, false, false, true).is_valid("password€", false));
        assert!(!Strength::new(8, false, false, false, true).is_valid("passwordé", false));
        assert!(!Strength::new(8, false, false, false, true).is_valid("password ", false));
        // PCRE's \s is ASCII unless (*UCP) is set; /u alone does not change it.
        assert!(Strength::new(8, false, false, false, true).is_valid("password\u{a0}", false));
    }

    /// `\p{L}` is General_Category `Letter`, not the wider `Alphabetic`
    /// property: combining marks and letter-like symbols are symbols to PCRE.
    #[test]
    fn symbols_use_pcre_letter_categories() {
        let symbols = Strength::new(8, false, false, false, true);
        // Letters and numbers of every script are not symbols.
        for letter in ['é', 'α', '中', 'א', 'ا', 'अ', 'Ⅷ', '½', '١', '𝟙'] {
            assert!(!is_symbol(letter), "{letter:?} is a letter or a number");
        }
        // Other_Alphabetic: combining marks (Arabic, Hebrew, Devanagari) and
        // circled letters. `char::is_alphabetic()` accepts all of these.
        for mark in ['\u{0345}', '\u{05B0}', '\u{064B}', '\u{093E}', '\u{0E31}', '\u{24B6}', '\u{1F130}'] {
            assert!(mark.is_alphabetic(), "{mark:?} is Alphabetic");
            assert!(is_symbol(mark), "{mark:?} is not a Letter");
        }
        assert!(symbols.is_valid("password\u{0345}", false));
        assert!(symbols.is_valid("password\u{24B6}", false));
        // `src/Appwrite/Auth/Validator/PasswordStrength.php:83` matches a symbol
        // with `/[^\p{L}\p{N}\s]/u`: punctuation and currency signs are symbols,
        // ASCII whitespace is not.
        assert!(!is_symbol(' '));
        assert!(!is_symbol('\t'));
        assert!(!is_symbol('\u{b}'));
        assert!(is_symbol('!'));
        assert!(is_symbol('€'));
    }

    /// The embedded table is sorted, non-overlapping, and only lists
    /// characters the standard library calls alphabetic.
    #[test]
    fn the_letter_table_is_exactly_alphabetic_minus_letter() {
        use super::other_alphabetic::{NON_LETTERS, contains};

        let mut previous = 0;
        let mut total = 0;
        for (index, &(start, end)) in NON_LETTERS.iter().enumerate() {
            assert!(start <= end, "range {index} is inverted");
            assert!(start > previous, "range {index} overlaps or is unsorted");
            previous = end;
            for codepoint in start..=end {
                let character = char::from_u32(codepoint).expect("a scalar value");
                assert!(character.is_alphabetic(), "U+{codepoint:04X} is not Alphabetic");
                assert!(contains(codepoint), "U+{codepoint:04X} is missing");
                total += 1;
            }
        }
        assert_eq!(NON_LETTERS.len(), 241);
        assert_eq!(total, 1458);
    }

    #[test]
    fn descriptions_are_the_reference_sentences() {
        assert_eq!(super::DESCRIPTION, "Password must be between 8 and 256 characters long.");
        assert_eq!(
            super::DICTIONARY_DESCRIPTION,
            "Password must be between 8 and 256 characters long, and must not be a common or custom blocked password."
        );
        assert_eq!(
            super::PERSONAL_DATA_DESCRIPTION,
            "Password must not include any personal data like your name, email, phone number, or custom blocked terms."
        );
        assert_eq!(super::HISTORY_DESCRIPTION, "Password shouldn't be in the history.");
    }

    /// `Proofs\Password::generate()`: the configured length, every character
    /// from the charset, and the reference's two rejection rules.
    #[test]
    fn generated_passwords_use_the_reference_charset_and_length() {
        let generated = generate(24, super::GENERATED_CHARSET).expect("generated");
        assert_eq!(generated.len(), 24);
        assert!(generated.bytes().all(|byte| super::GENERATED_CHARSET.as_bytes().contains(&byte)));
        assert_ne!(generate(24, super::GENERATED_CHARSET), Some(generated));
        assert_eq!(super::GENERATED_LENGTH, 16);
        // `packages/auth/src/Proofs/Password.php:38` — `strlen()` is 88 bytes.
        assert_eq!(super::GENERATED_CHARSET.len(), 88);

        // Every byte of a charset that divides 256 is reachable.
        let binary = generate(200, "0123456789abcdef").expect("generated");
        assert_eq!(binary.len(), 200);
        assert!(binary.bytes().all(|byte| byte.is_ascii_hexdigit()));

        assert_eq!(generate(7, super::GENERATED_CHARSET), None);
        assert_eq!(generate(16, "short"), None);
        assert_eq!(generate(16, ""), None);
    }

    #[test]
    fn strength_description_is_the_reference_sentence() {
        assert_eq!(Strength::default().description(), "Password must be between 8 and 256 characters long.");
        assert_eq!(
            Strength::new(10, true, false, true, false).description(),
            "Password must be between 10 and 256 characters long, include an uppercase letter, include a number."
        );
    }

    #[test]
    fn dictionary_matches_are_exact_and_case_sensitive() {
        let dictionary = ["password", "123456"];
        assert!(blocked_by_dictionary("password", true, dictionary, &[]));
        assert!(!blocked_by_dictionary("Password", true, dictionary, &[]));
        assert!(!blocked_by_dictionary("password", false, dictionary, &[]));
        assert!(blocked_by_dictionary("custom", true, dictionary, &["custom".to_owned()]));
        assert!(!blocked_by_dictionary("custom", true, dictionary, &[]));
    }

    #[test]
    fn personal_data_matches_the_reference_checks() {
        let deny = ["Project Name".to_owned(), "".to_owned()];
        let policy = PersonalData {
            user: "user-1",
            email: "Alice@Example.com",
            name: "Alice Smith",
            phone: "+1 (555) 0100",
            deny_list: &deny,
            ..Default::default()
        };

        assert!(!policy.is_valid("user-1-password"));
        assert!(!policy.is_valid("alice@example.com"));
        assert!(!policy.is_valid("prefix-alice-password"));
        assert!(!policy.is_valid("xxalice smithxx"));
        assert!(!policy.is_valid("1 (555) 0100"));
        assert!(!policy.is_valid("+1 (555) 0100"));
        assert!(!policy.is_valid("project name password"));
        assert!(policy.is_valid("unrelated password"));

        // Only ASCII is lowercased, as strtolower() does: É is left alone on both sides.
        let unicode = PersonalData { email: "Élodie@Example.com", ..Default::default() };
        assert!(!unicode.is_valid("Élodie-password"));
        assert!(unicode.is_valid("élodie-password"));
        // strpos($password, "") is 0, so an empty local part or a phone made only of
        // '+' rejects every password, as the reference does.
        let at_only = PersonalData { email: "@example.com", ..Default::default() };
        assert!(!at_only.is_valid("anything"));
        let plus_only = PersonalData { phone: "+", ..Default::default() };
        assert!(!plus_only.is_valid("anything"));
        // PHP's `if ($value && ...)` skips "0"; the deny list's `$term !== ''`
        // does not.
        let zero_user = PersonalData { user: "0", ..Default::default() };
        assert!(zero_user.is_valid("password0"));
        let zero_deny = ["0".to_owned()];
        let zero_term = PersonalData { deny_list: &zero_deny, ..Default::default() };
        assert!(!zero_term.is_valid("password0"));
    }

    #[test]
    fn personal_data_strict_keeps_case() {
        let policy = PersonalData { user: "Alice", strict: true, ..Default::default() };
        assert!(!policy.is_valid("xAlicexx"));
        assert!(policy.is_valid("xalicexx"));
    }

    #[test]
    fn personal_data_accepts_empty_when_allowed() {
        let allowing = PersonalData { name: "Alice", allow_empty: true, ..Default::default() };
        assert!(allowing.is_valid(""));
        let refusing = PersonalData { name: "Alice", ..Default::default() };
        assert!(!refusing.is_valid(""));
    }

    #[test]
    fn history_uses_the_account_hash_and_skips_empty_entries() {
        let history = ["", "hash-a", "hash-b"];
        let mut seen = Vec::new();
        let matched = matches_history("secret", history, |value, hash| {
            seen.push((value.to_owned(), hash.to_owned()));
            hash == "hash-b"
        });
        assert!(matched);
        assert_eq!(seen.len(), 2);
        assert!(!matches_history("secret", history, |_, _| false));
        // !empty("0") is false, so PHP never asks the hash to verify it.
        assert!(!matches_history("secret", ["0"], |_, _| true));
    }

    #[test]
    fn min_length_is_the_reference_constant() {
        assert_eq!(MIN_LENGTH, 8);
    }
}
