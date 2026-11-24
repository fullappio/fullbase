# Utopia Auth

[![Discord](https://img.shields.io/discord/564160730845151244?label=discord)][discord]

The Rust auth foundation of Appwrite and `utopia-php/auth`: the password hash
algorithms PHP does not ship, the Appwrite password validators, token and code
proofs, PKCE, TOTP, and the versioned secret envelopes.

The password hash and envelope functions return what the PHP reference returns
for the same input, byte for byte, including where PHP fails. The higher-level
helpers document the few places where Rust returns an `Option` or is stricter.

| PHP | Rust |
|---|---|
| `Utopia\Auth\Hashes\Scrypt`, PECL `scrypt()` | [`scrypt::scrypt`] |
| `Utopia\Auth\Hashes\ScryptModified` | [`firebase::derived_key`], [`firebase::hash`], [`firebase::aes_256_ctr`] |
| `Utopia\Auth\Hashes\PHPass` | [`phpass::encode64`], [`phpass::blowfish_salt`], [`phpass::md5_rounds`], [`phpass::verify`], [`phpass::portable_hash`] |
| `Utopia\Auth\Proofs\Token` | [`token::token`] |
| `Utopia\Auth\Proofs\Code` | [`token::code`] |
| `Appwrite\Auth\OAuth2\PKCE` | [`pkce::verifier`], [`pkce::challenge`], [`pkce::verify`] |
| `Appwrite\Auth\Validator\Password` | [`password::valid`] |
| `Appwrite\Auth\Validator\PasswordStrength` | [`password::Strength`] |
| `Appwrite\Auth\Validator\PasswordDictionary` | [`password::blocked_by_dictionary`] |
| `Appwrite\Auth\Validator\PersonalData` | [`password::PersonalData`] |
| `Appwrite\Auth\Validator\PasswordHistory` | [`password::matches_history`] |
| `Appwrite\Auth\MFA\Challenge\TOTP`, OTPHP | [`totp::generate_secret`], [`totp::valid_secret`], [`totp::at`], [`totp::verify`] |
| `Appwrite\Auth\OTPToken` | [`otp::EmailToken`] |
| `Appwrite\Auth\JobsSecret` | [`jobs::sign`], [`jobs::verify`], [`jobs::resolve`] |
| database `encrypt` filter, `Appwrite\Auth\EncryptionKey` | [`secrets::Legacy`] |
| Worker auth records | [`secrets::Sealed`], [`secrets::associated_data`] |

`password_hash()`, `password_verify()`, `crypt()`, `hash()` and the Argon2,
Bcrypt and SHA-3 implementations are PHP's own functions, ported in `php-std`
and the Worker; this crate never adds a native-only dependency.

## Getting started

```toml
[dependencies]
utopia-auth = { git = "https://github.com/appwrite/appwrite" }
```

## scrypt

`scrypt::scrypt` is PECL scrypt's `scrypt($password, $salt, $N, $r, $p, $keyLength, true)`: the raw key, or the failure PHP raises (its `Error`, its warning and `false`, or a silent `false` when the memory cannot be allocated), checked in PECL's order.

```rust
use utopia_auth::scrypt::scrypt;

let key = scrypt(b"password", b"NaCl", 1024, 8, 16, 64).unwrap();
assert_eq!(key.len(), 64);
```

## Password validators

`password` follows `Appwrite\Auth\Validator` exactly: byte lengths (`strlen()`),
ASCII `[A-Z]`/`[a-z]`/`\d` for the strength checks, Unicode letters and numbers
for symbols, ASCII-only `strtolower()`, and `str_replace('+', '', $phone)`.

## Tokens and PKCE

`token::token` is `Token::generate()` (`bin2hex(random_bytes(ceil($length / 2)))`
truncated to `$length`); `token::code` is `Code::generate()` with rejection
sampling so every digit is uniform. `pkce` is RFC 7636 S256 with a 64-byte
verifier in unpadded base64url. Compare secrets with the crate's
`hash_equals()`, never `==`.

## TOTP

`totp::generate_secret` is OTPHP's `Base32::encodeUpper(random_bytes(64))`: 64
random bytes, 103 Base32 symbols and one `=` padding, 104 characters. `totp::at`
is `TOTP::at()` and `totp::verify` is `Challenge\TOTP::step()` without the
persistence: the returned step must be stored atomically so it cannot be
redeemed twice.

## Secret envelopes

`secrets::Legacy` reads and writes the database filter's AES-128-GCM envelope:
base64 data, lowercase-hex IV and tag, a decimal version (string or number), and
OpenSSL's zero-padded/truncated 16-byte key. `secrets::Sealed` is the Worker's
AES-256-GCM envelope, bound to the project, user, purpose and record through
`associated_data`.

## Firebase's modified scrypt

`firebase::hash` is what `Utopia\Auth\Hashes\ScryptModified` stores before `base64_encode()`: the signer key encrypted with AES-256-CTR under the scrypt (N = 16384, r = 8, p = 1) of the password and the salt with its separator.

## phpass

`phpass::encode64`, `phpass::blowfish_salt`, `phpass::md5_rounds`, `phpass::verify`
and `phpass::portable_hash` are Openwall's phpass that `Utopia\Auth\Hashes\PHPass`
implements, past-the-end reads included: each is reported to a callback, in the
order PHP raises its `Uninitialized string offset` warnings.

## Contributing

### Test

```bash
cargo test -p utopia-auth
cargo clippy -p utopia-auth --all-targets -- -D warnings
cargo fmt --all --check
```

The tests hold RFC 7914's scrypt vectors, RFC 6238's TOTP vectors, RFC 7636's
PKCE vector, outputs of PECL scrypt 2.0.1, phpass known-answer vectors, AES-GCM
envelopes produced by OpenSSL, and Firebase's published vector.

### Compare with PHP

The utopia PHP extension serves this crate and `php-std` as `Utopia\Auth\Hash` and
`Utopia\Auth\Hashes\*`, which no longer have a PHP implementation.
`crates/extension/tests/run.sh` runs `packages/auth/tests` on them in the
development image.

[discord]: https://discord.gg/GSeTUeA