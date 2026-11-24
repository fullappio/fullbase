# The `utopia` PHP extension (`crates/extension`)

**Status: read-only audit, 2026-11-24.** This report maps the classes registered by
`crates/extension` to the Rust crates, PHP stubs and package tests they serve. It does **not**
claim measured parity: no PHP runtime with the extension, no `php-config` and no built
`libutopia.so` exist on this machine (see [Verification status](#verification-status)). No code,
stub, test, configuration, RFC or existing document was changed to produce it.

## 1. Registration model

`crates/extension/src/lib.rs` registers one PHP module named `utopia`. Its classes are all
registered **unconditionally**:

- Five `#[php_class]` classes in `get_module()`
  ([`lib.rs:40-51`](../crates/extension/src/lib.rs)): `Utopia\Image\Canvas`, `Utopia\Image\Font`,
  `Utopia\DSN\DSN`, `Utopia\Domains\Domain`, `Utopia\Emails\Email`.
- Forty-three hand-built classes in `startup()`
  ([`lib.rs:53-68`](../crates/extension/src/lib.rs)): `Utopia\Locale\Locale`,
  `Utopia\UserAgent\UserAgent`, `Utopia\Validator\Validator` and its 31 leaves, and
  `Utopia\Auth\Hash` with its eight hashes.

| Measure | Count |
|---|---:|
| Registered PHP classes | **48** |
| `#[php_class]` classes | 5 |
| Hand-built classes (`ClassBuilder`/`leaf`) | 43 |
| Validator classes (1 abstract base + 31 leaves) | 32 |
| Password-hash classes (1 abstract base + 8 hashes) | 9 |
| Image / DSN / Domains / Emails / Locale / UserAgent | 2 / 1 / 1 / 1 / 1 / 1 |
| Rust crates exposed | 8 |
| Declared methods across the 48 classes | 299 |
| Declared class constants | 35 (8 classes) |
| Classes a PHP subclass may extend (opcache test) | 45 |

`enabled()` ([`lib.rs:30-37`](../crates/extension/src/lib.rs)) is the canary switch keyed by
`_APP_EXTENSION_LIBRARIES`. **There are zero `enabled("<package>")` call sites in the repository
today.** The function is marked `#[allow(dead_code)]`; the README says the same
([`README.md:29-31`](../crates/extension/README.md)). The extension is therefore the only
implementation of these 48 classes, not a switchable overlay.

`crates/extension/src/classes/` contains no PHP class registration. `mod.rs` and `leaf.rs` build
and register hand-written classes; `engine.rs` wraps Zend engine calls that ext-php-rs does not
expose. They are infrastructure for `locale`, `user_agent`, `validators` and `auth`.

## 2. Class inventory

Stub paths are the ones PHPStan scans: the eight canonical files in
[`phpstan.neon:11-19`](../phpstan.neon) are the contract. "Tests" lists the tests that exercise
the class **when the extension is loaded**; they were not run for this audit.

### 2.1 Image — crate `utopia-image`

Source: [`src/canvas.rs`](../crates/extension/src/canvas.rs). Stub:
[`packages/image/stubs/Canvas.php`](../packages/image/stubs/Canvas.php).

| PHP class | Registration | PHP-visible surface | Tests |
|---|---|---|---|
| `Utopia\Image\Canvas` | `#[php_class]`, final readonly, not serializable ([`canvas.rs:159-163`](../crates/extension/src/canvas.rs)) | `__construct(string\|Blank, ?Limits)`, `apply`, `draw`, `encode`; public `width`, `height`, `orientation`, `?Format` `format` | [`CanvasTest.php`](../packages/image/tests/CanvasTest.php) (55 tests), [`tests/canvas.php`](../crates/extension/tests/canvas.php) (37 checks) |
| `Utopia\Image\Font` | `#[php_class]`, final readonly, not serializable ([`canvas.rs:133-137`](../crates/extension/src/canvas.rs)) | `__construct(string $path)`, `has(string $character)` | [`tests/canvas.php`](../crates/extension/tests/canvas.php); no package test |

The value objects a canvas takes (`Blank`, `Limits`, `Transform`, `Border`, `Point`, `Path`,
`Text`) and the `Format`/`Gravity` enums remain PHP in `packages/image/src`; the binding reads
their public properties. Functionally, the binding validates those objects itself with
`InvalidArgumentException` (see `crates/extension/tests/canvas.php`), not with the engine's
`TypeError` a `Transform`/`Format` parameter would raise — an intentional API difference.

### 2.2 DSN — crate `utopia-dsn`

Source: [`src/dsn.rs`](../crates/extension/src/dsn.rs). Stub:
[`stubs/DSN.php`](../crates/extension/stubs/DSN.php). Package `packages/dsn` was removed; its
tests went with it.

| PHP class | Registration | PHP-visible surface | Tests |
|---|---|---|---|
| `Utopia\DSN\DSN` | `#[php_class]`, `Clone` ([`dsn.rs:26-31`](../crates/extension/src/dsn.rs)) | `__construct(string)`, static `from(...)`, `getScheme/User/Password/Host/Port/Path/Query/Param`, `__toString`; 8 protected properties | **No dedicated test or parity corpus.** Indirect only: [`NatsBrokerDsnTest.php`](../packages/queue/tests/NatsBrokerDsnTest.php) and [`E2E/RedisClusterDsnTest.php`](../packages/queue/tests/E2E/RedisClusterDsnTest.php), which resolve the Packagist `utopia-php/dsn` unless the run is linked against this monorepo |

### 2.3 Domains — crate `utopia-domains`

Source: [`src/domains.rs`](../crates/extension/src/domains.rs). Stub:
[`packages/domains/stubs/Domain.php`](../packages/domains/stubs/Domain.php). The same stub is
copied to [`packages/dns/stubs/Domain.php`](../packages/dns/stubs/Domain.php) and
[`packages/emails/stubs/Domain.php`](../packages/emails/stubs/Domain.php).

| PHP class | Registration | PHP-visible surface | Tests |
|---|---|---|---|
| `Utopia\Domains\Domain` | `#[php_class]`, `Clone` ([`domains.rs:21-27`](../crates/extension/src/domains.rs)) | `__construct`, `get`, `getApex`, `getTLD`, `getSuffix`, `getRule`, `getRegisterable`, `getName`, `getSub`, `isKnown`, `isICANN`, `isPrivate`, `isTest`; 7 protected properties | [`DomainTest.php`](../packages/domains/tests/DomainTest.php) (25 tests) |

The registrars and validators of `packages/domains` stay PHP (they make network calls or are
`Utopia\Validator` subclasses). The Public Suffix List is embedded in
`crates/utopia/domains/data/public-suffix-list.txt`; `packages/domains/data/data.php` remains the
exported source.

### 2.4 Emails — crate `utopia-emails`

Source: [`src/emails.rs`](../crates/extension/src/emails.rs). Stub:
[`packages/emails/stubs/Email.php`](../packages/emails/stubs/Email.php).

| PHP class | Registration | PHP-visible surface | Tests |
|---|---|---|---|
| `Utopia\Emails\Email` | `#[php_class]`, manual shallow `Clone` ([`emails.rs:94-107`](../crates/extension/src/emails.rs)) | 7 constants; `__construct`, `get`, `getLocal`, `getDomain`, `isValid`, `hasValidLocal`, `hasValidDomain`, `isDisposable`, `isFree`, `isCorporate`, `getProvider`, `getSubdomain`, `hasSubdomain`, `getCanonical`, `isCanonicalSupported`, `getCanonicalDomain`, `getFormatted`; 5 protected properties | [`EmailTest.php`](../packages/emails/tests/EmailTest.php) (46 tests) |

`Email` composes whichever `Utopia\Domains\Domain` class is registered and calls
`isKnown()`, `isTest()`, `getRegisterable()` and `getSub()` on it through the engine. The
`Canonicals` providers and the email validators remain PHP.

### 2.5 Locale — crate `utopia-locale`

Source: [`src/locale.rs`](../crates/extension/src/locale.rs). Stub:
[`stubs/Locale.php`](../crates/extension/stubs/Locale.php). Package `packages/locale` was
removed.

| PHP class | Registration | PHP-visible surface | Tests |
|---|---|---|---|
| `Utopia\Locale\Locale` | hand-built, not serializable ([`locale.rs:675-681`](../crates/extension/src/locale.rs)) | `DEFAULT_DYNAMIC_KEY`; public static `$exceptions`; public `$default`, `$fallback`; `getLanguages`, `setLanguageFromArray`, `setLanguageFromJSON`, `__construct`, `setFallback`, `setDefault`, `getText`, `getTranslations` | [`tests/locale.php`](../crates/extension/tests/locale.php) against the pinned [`locale.expected.jsonl`](../crates/extension/tests/locale.expected.jsonl) (2,419 cases); [`tests/unit/Locale/FallbackTest.php`](../tests/unit/Locale/FallbackTest.php) |

Languages are one Rust state per process (thread-local), cleared by `request_shutdown`;
`Locale::$exceptions` remains a real PHP static property
([`locale.rs:645-654`](../crates/extension/src/locale.rs)). The protected static `$language`
property of the removed PHP class is **not** declared.

### 2.6 User-Agent — crate `utopia-user-agent`

Source: [`src/user_agent.rs`](../crates/extension/src/user_agent.rs). Stub:
[`packages/user-agent/stubs/UserAgent.php`](../packages/user-agent/stubs/UserAgent.php).

| PHP class | Registration | PHP-visible surface | Tests |
|---|---|---|---|
| `Utopia\UserAgent\UserAgent` | hand-built, final, private constructor ([`user_agent.rs:346-350`](../crates/extension/src/user_agent.rs)) | `parse`, `raw`, `operatingSystem`, `client`, `device`, `bot`, `isBot`, `toArray`; 6 private properties (`operatingSystem`, `client`, `device`, `bot`, `botResolved`, readonly `value`) | [`UserAgentTest.php`](../packages/user-agent/tests/UserAgentTest.php) (17), plus `BrowserDetectionTest`, `PlatformDetectionTest`, `BotDetectorTest`, `MatomoCompatibilityTest` (26 total) |

The returned `OperatingSystem`, `Client`, `Device` and `Bot` objects are PHP value objects from
the package, constructed once per agent and returned by the same object on later calls.

### 2.7 Validators — crate `utopia-validators`

Rust sources: [`mod.rs`](../crates/extension/src/validators/mod.rs) (base),
[`scalar.rs`](../crates/extension/src/validators/scalar.rs),
[`text.rs`](../crates/extension/src/validators/text.rs),
[`network.rs`](../crates/extension/src/validators/network.rs),
[`compose.rs`](../crates/extension/src/validators/compose.rs). Stub:
[`packages/validators/stubs/Validators.php`](../packages/validators/stubs/Validators.php)
(1,554 lines).

The base `Utopia\Validator\Validator` is built by `ClassBuilder` with the seven `TYPE_*`
constants and four abstract methods ([`mod.rs:28-85`](../crates/extension/src/validators/mod.rs)).
The 31 leaves are built by `leaf::build` and extend it. All classes are listed here because each
has its own test contract.

| PHP class | Rust source | Package test |
|---|---|---|
| `Utopia\Validator\Validator` | `validators/mod.rs` | no dedicated test; exercised by every leaf and [`CompatTest.php`](../packages/validators/tests/CompatTest.php) |
| `AllOf` | `validators/compose.rs` | [`MultipleOfTest.php`](../packages/validators/tests/MultipleOfTest.php) (shared, 2 tests) |
| `AnyOf` | `validators/compose.rs` | `MultipleOfTest.php` |
| `NoneOf` | `validators/compose.rs` | `MultipleOfTest.php` |
| `Nullable` | `validators/compose.rs` | [`NullableTest.php`](../packages/validators/tests/NullableTest.php) (2) |
| `ArrayList` | `validators/compose.rs` | [`ArrayListTest.php`](../packages/validators/tests/ArrayListTest.php) (4) |
| `Multiple` | `validators/compose.rs` | **no package test**; exercised by [`tests/unit/GraphQL/BuilderTest.php`](../tests/unit/GraphQL/BuilderTest.php) and [`tests/unit/SDK/Specification/FormatTest.php`](../tests/unit/SDK/Specification/FormatTest.php) |
| `Assoc` | `validators/compose.rs` | [`AssocTest.php`](../packages/validators/tests/AssocTest.php) (3) |
| `JSON` | `validators/compose.rs` | [`JSONTest.php`](../packages/validators/tests/JSONTest.php) (1) |
| `JSON\ArrayValidator` | `validators/compose.rs` | [`JSON/ArrayValidatorTest.php`](../packages/validators/tests/JSON/ArrayValidatorTest.php) (10) |
| `JSON\ObjectValidator` | `validators/compose.rs` | [`JSON/ObjectValidatorTest.php`](../packages/validators/tests/JSON/ObjectValidatorTest.php) (10) |
| `JSON\FCM` | `validators/compose.rs` | [`JSON/FCMTest.php`](../packages/validators/tests/JSON/FCMTest.php) (8) |
| `Globstar` | `validators/compose.rs` | [`GlobstarTest.php`](../packages/validators/tests/GlobstarTest.php) (72) |
| `Boolean` | `validators/scalar.rs` | [`BooleanTest.php`](../packages/validators/tests/BooleanTest.php) (2) |
| `Integer` | `validators/scalar.rs` | [`IntegerTest.php`](../packages/validators/tests/IntegerTest.php) (7) |
| `FloatValidator` | `validators/scalar.rs` | [`FloatValidatorTest.php`](../packages/validators/tests/FloatValidatorTest.php) (2) |
| `Numeric` | `validators/scalar.rs` | [`NumericTest.php`](../packages/validators/tests/NumericTest.php) (1) |
| `Range` | `validators/scalar.rs` | [`RangeTest.php`](../packages/validators/tests/RangeTest.php) (2) |
| `Port` | `validators/scalar.rs` | [`PortTest.php`](../packages/validators/tests/PortTest.php) (3) |
| `HexColor` | `validators/scalar.rs` | [`HexColorTest.php`](../packages/validators/tests/HexColorTest.php) (1) |
| `Wildcard` | `validators/scalar.rs` | [`WildcardTest.php`](../packages/validators/tests/WildcardTest.php) (1) |
| `Text` | `validators/text.rs` | [`TextTest.php`](../packages/validators/tests/TextTest.php) (4) |
| `Identifier` | `validators/text.rs` | [`IdentifierTest.php`](../packages/validators/tests/IdentifierTest.php) (3) |
| `WhiteList` | `validators/text.rs` | [`WhiteListTest.php`](../packages/validators/tests/WhiteListTest.php) (2) |
| `Contains` | `validators/text.rs` | [`ContainsTest.php`](../packages/validators/tests/ContainsTest.php) (11) |
| `Label` | `validators/text.rs` | [`LabelTest.php`](../packages/validators/tests/LabelTest.php) (3) |
| `Hostname` | `validators/network.rs` | [`HostnameTest.php`](../packages/validators/tests/HostnameTest.php) (3) |
| `Domain` | `validators/network.rs` | [`DomainTest.php`](../packages/validators/tests/DomainTest.php) (6) |
| `Host` | `validators/network.rs` | [`HostTest.php`](../packages/validators/tests/HostTest.php) (1) |
| `IP` | `validators/network.rs` | [`IPTest.php`](../packages/validators/tests/IPTest.php) (4) |
| `URL` | `validators/network.rs` | [`URLTest.php`](../packages/validators/tests/URLTest.php) (10) |
| `Phone` | `validators/network.rs` | [`PhoneTest.php`](../packages/validators/tests/PhoneTest.php) (4) |

The full package suite is 186 tests across 29 files. `Utopia\Validator` (the old base name) is
not a registered class: `packages/validators/src/compat.php` aliases it with `class_alias` when
the extension's base is loaded.

### 2.8 Auth — crate `utopia-auth` (with `php-std`)

Sources: [`src/auth/mod.rs`](../crates/extension/src/auth/mod.rs) (base) and
[`src/auth/hashes.rs`](../crates/extension/src/auth/hashes.rs) (hashes). Stub:
[`packages/auth/stubs/Hash.php`](../packages/auth/stubs/Hash.php).

| PHP class | Rust source | Package test |
|---|---|---|
| `Utopia\Auth\Hash` | `auth/mod.rs` | [`HashTest.php`](../packages/auth/tests/HashTest.php) (4) |
| `Utopia\Auth\Hashes\Argon2` | `auth/hashes.rs` | [`Algorithms/Argon2Test.php`](../packages/auth/tests/Algorithms/Argon2Test.php) (5) |
| `Utopia\Auth\Hashes\Bcrypt` | `auth/hashes.rs` | [`Algorithms/BcryptTest.php`](../packages/auth/tests/Algorithms/BcryptTest.php) (2) |
| `Utopia\Auth\Hashes\MD5` | `auth/hashes.rs` | [`Algorithms/MD5Test.php`](../packages/auth/tests/Algorithms/MD5Test.php) (6) |
| `Utopia\Auth\Hashes\PHPass` | `auth/hashes.rs` | [`Algorithms/PHPassTest.php`](../packages/auth/tests/Algorithms/PHPassTest.php) (9) |
| `Utopia\Auth\Hashes\Plaintext` | `auth/hashes.rs` | [`Algorithms/PlaintextTest.php`](../packages/auth/tests/Algorithms/PlaintextTest.php) (5) |
| `Utopia\Auth\Hashes\Scrypt` | `auth/hashes.rs` | [`Algorithms/ScryptTest.php`](../packages/auth/tests/Algorithms/ScryptTest.php) (4) |
| `Utopia\Auth\Hashes\ScryptModified` | `auth/hashes.rs` | [`Algorithms/ScryptModifiedTest.php`](../packages/auth/tests/Algorithms/ScryptModifiedTest.php) (3) |
| `Utopia\Auth\Hashes\Sha` | `auth/hashes.rs` | [`Algorithms/ShaTest.php`](../packages/auth/tests/Algorithms/ShaTest.php) (4) |

The 42 package tests exercise both directions where relevant: hashes PHP made verify on the
extension, and the extension's hashes verify on PHP. `Utopia\Auth\Hash` is abstract; `$options`
is a typed protected property and `PHPass::$itoa64` is declared after it, as in the removed PHP
classes.

## 3. Signature, constant and property audit

### 3.1 What matched

The method **name sets** of all 48 classes match the stubs and, for the seven packages that had
a PHP implementation, the classes removed from `packages/`:

| Area | Classes | Methods | Constants | Properties | Result |
|---|---:|---:|---:|---|---|
| Image | 2 | 6 | 0 | 4 public (readonly canvas) | match |
| DSN | 1 | 11 | 0 | 8 protected | match except `Stringable` (3.3.1) |
| Domains | 1 | 13 | 0 | 7 protected | match |
| Emails | 1 | 17 | 7 | 5 protected | method/constant match; one property type (3.3.4) |
| Locale | 1 | 8 | 1 typed | 2 public + 1 public static | match |
| User-Agent | 1 | 9 | 0 | 6 private (stub omits them) | match |
| Validators | 32 | 174 | 17 | typed protected/promoted, 2 private/readonly | match |
| Auth | 9 | 61 | 10 (9 public, 1 private) | 2 protected | match except one parameter (3.3.3) |
| **Total** | **48** | **299** | **35** | — | — |

Constants were checked by name, value and visibility: `Validator::TYPE_*` (7, including
`TYPE_FLOAT = 'double'`), `Text::NUMBERS/ALPHABET_UPPER/ALPHABET_LOWER`, `Label::MAX_LENGTH`
(typed `int`), `IP::ALL/V4/V6`, `JSON\FCM`'s three private typed arrays,
`Sha::SHA1…SHA3_512` plus private `VALID_VERSIONS`, `Email::FORMAT_*` and length constants, and
`Locale::DEFAULT_DYNAMIC_KEY` (typed `string`).

Properties were checked by visibility, type and default: DSN's protected cached fields, Domain's
getter-filled protected fields, Email's protected address fields, Locale's public fields and
static `$exceptions`, UserAgent's private typed fields (including promoted readonly `$value`),
the validators' promoted typed properties, `PHPass::$itoa64` and `Hash::$options`.

### 3.2 Stubs that are intentionally not the removed PHP class

- [`packages/emails/stubs/Email.php`](../packages/emails/stubs/Email.php) omits the removed
  protected helpers `initializeProviders()`, `getProviderForDomain()`, `isDomainSupported()` and
  the protected static `$freeDomains`, `$disposableDomains`, `$providers`. This matches the
  extension (the README documents the removal) but means PHPStan sees a smaller class than the
  last `utopia-php/emails` release.
- [`packages/user-agent/stubs/UserAgent.php`](../packages/user-agent/stubs/UserAgent.php) omits
  the six private properties that the runtime class declares. Public behavior matches; reflection
  and `(array)` inside the class differ from the stub.
- [`crates/extension/stubs/Locale.php`](../crates/extension/stubs/Locale.php) omits the removed
  `protected static $language`; the extension holds languages outside the object.
- [`packages/validators/stubs/Validators.php`](../packages/validators/stubs/Validators.php)
  declares `Utopia\Validator` as an `abstract class … extends Validator\Validator` for PHPStan,
  while [`packages/validators/src/compat.php`](../packages/validators/src/compat.php) makes it a
  `class_alias` at runtime. The stub also carries `#[\Override]` attributes that the native
  methods do not have (the README notes this).
- Three copies of the Domain stub exist (`packages/domains`, `packages/dns`,
  `packages/emails`). They are currently identical except for the comment; a future signature
  change needs all three edited.

### 3.3 Divergences found

1. **`Utopia\DSN\DSN` does not declare `Stringable` in Rust.** The stub says
   `class DSN implements \Stringable` ([`stubs/DSN.php:11`](../crates/extension/stubs/DSN.php)).
   The `#[php_class]` has no `implements`/`#[php(implements = ...)]`
   ([`dsn.rs:26-31`](../crates/extension/src/dsn.rs)), and ext-php-rs registers no interface for a
   `__toString` method. PHP adds `Stringable` automatically only to userland classes at compile
   time; internal classes declare it explicitly. Expected consequence: `(string) $dsn` works, but
   `$dsn instanceof \Stringable` and `ReflectionClass::getInterfaceNames()` may not. **Requires
   runtime verification.**
2. **Getter-backed protected properties are read-only.** `DSN`, `Domain` and `Email` expose
   their protected properties through `#[php(getter, …)]` without setters
   ([`dsn.rs:164-205`](../crates/extension/src/dsn.rs),
   [`domains.rs:70-104`](../crates/extension/src/domains.rs),
   [`emails.rs:143-167`](../crates/extension/src/emails.rs)). The removed PHP classes had ordinary
   writable protected properties. A subclass assigning `$this->path`/`$this->TLD`/`$this->email`
   now gets an error, and `ReflectionProperty::setValue()` fails. Nothing in the repository
   subclasses these classes.
3. **`ScryptModified::generateDerivedKey` parameter type.** The stub (and the removed PHP class)
   declares `private function generateDerivedKey(string $value): string`
   ([`packages/auth/stubs/Hash.php:396`](../packages/auth/stubs/Hash.php)); the Rust method uses
   the untyped `VALUE` parameter ([`auth/hashes.rs:683-688`](../crates/extension/src/auth/hashes.rs)).
   Only reflection and a reflective call can observe this, but an `int`/`array` argument is not
   rejected the way a `string` parameter would reject it.
4. **`Email::$domainInstance` property type.** The stub declares
   `protected ?Domain $domainInstance = null`
   ([`packages/emails/stubs/Email.php:41`](../packages/emails/stubs/Email.php)); the getter returns
   `Value`, an ext-php-rs `mixed` wrapper ([`string.rs:72-83`](../crates/extension/src/string.rs),
   [`emails.rs:164-167`](../crates/extension/src/emails.rs)). The runtime property is expected to
   be untyped/mixed rather than `?Utopia\Domains\Domain`; a subclass could assign a non-Domain.
   Runtime-verification needed.
5. **`Domain` and `Email` are not serializable in the extension.** ext-php-rs marks every
   `#[php_class]` with an object override `NotSerializable`
   (`ext-php-rs 0.16.5`, `builders/class.rs`), so `serialize(new Domain(...))` and
   `serialize(new Email(...))` should throw, while the removed PHP classes serialized their
   protected properties. The README documents this for `DSN` and `Canvas`/`Font`, but not for
   `Domain`/`Email`.
6. **Removed protected static state.** `Domain::$list` and `Locale::$language` no longer exist,
   so a subclass reading them gets an undefined-property error. The README documents the larger
   `Email` removal, not these two.
7. **`Argon2::verify`/`Bcrypt::verify` argument-count message.** Both share
   `password_verify`, whose `strings(...)` names `Utopia\Auth\Hash::verify`
   ([`auth/hashes.rs:236`](../crates/extension/src/auth/hashes.rs)). The method is declared in the
   subclass, so PHP's `ArgumentCountError` would name `Utopia\Auth\Hashes\Argon2::verify` or
   `…\Bcrypt::verify`. The message text differs; behavior does not.
8. **Hand-built methods are internal functions.** Their typed parameters are parsed with Zend's
   internal-function helpers (`str_arg`, `long_arg`, `bool_arg` in
   [`classes/engine.rs:516-591`](../crates/extension/src/classes/engine.rs)), which are weak-mode;
   the `scalar_arg`/`caller_strict` path and `Hash::setOptions()`'s integer-key check compensate
   in specific places. A call from a `declare(strict_types=1)` file that passes a wrong scalar to
   a hand-built method may therefore coerce where the removed userland class raised `TypeError`.
   No test matrix covers caller strictness. **Runtime verification needed.**

## 4. User-visible behavior differences

### 4.1 Differences documented by the extension README

The README is the authoritative list; this audit re-read it, it did not execute it. It documents
**20 known differences** across the always-registered classes:

| Module | Documented differences | Where |
|---|---|---|
| DSN | 5: non-UTF-8 DSN refused; `from()` string parameters only; `serialize()` refused; `$params` stays `null`; non-UTF-8 parts are lossy through `var_dump()` | [`README.md:58-77`](../crates/extension/README.md) |
| Locale | 4: non-string translations refused; non-UTF-8 names/keys/text refused; missing default language lacks PHP's warning; `serialize()` refused. Warning locations name the caller's file/line | [`README.md:79-111`](../crates/extension/README.md) |
| User-Agent | 1: `Closure::bind()` to the class scope cannot touch private properties | [`README.md:113-130`](../crates/extension/README.md) |
| Domains | 1: non-UTF-8 URL bytes appear as U+FFFD in the exception | [`README.md:132-149`](../crates/extension/README.md) |
| Emails | 1: protected helpers/static lists absent | [`README.md:152-174`](../crates/extension/README.md) |
| Validators — base/scalar | 0 | [`README.md:176-219`](../crates/extension/README.md) |
| Validators — text | 1: `preg_last_error()` is not changed by `Text`'s blank check or `Identifier::isValid()` | [`README.md:221-248`](../crates/extension/README.md) |
| Validators — network | 1: `Phone` leaves `preg_last_error()` unchanged | [`README.md:250-273`](../crates/extension/README.md) |
| Validators — compose | 1: an internal `TypeError` lacks PHP's “, called in … on line …” suffix | [`README.md:275-309`](../crates/extension/README.md) |
| Auth | 5: `setOptions()` integer-key message; Scrypt without PECL; Argon2 >4 GiB; PHPass `/dev/urandom` and `open_basedir`; Argon2 lane cap | [`README.md:311-362`](../crates/extension/README.md) |

The Canvas/Font section separately documents the intended design: immutable canvases, lazy
decode, per-canvas limits, bytes out only, one-line text drawing, panics surfaced as `Error`,
no process-wide thread pool, and AVIF/HEIC following the system libheif
([`README.md:374-426`](../crates/extension/README.md)).

All classes are `internal` from PHP's point of view, so `ReflectionClass::isInternal()` is true,
`getFileName()` is false, and doc comments/attributes differ. The README calls this out only for
the scalar validators ([`README.md:216-218`](../crates/extension/README.md)); it applies to every
class here.

### 4.2 Differences found by this audit (not all README-documented)

- `Domain`/`Email` serialization and the missing protected statics (§3.3.5, §3.3.6).
- `DSN`'s missing `Stringable` interface (§3.3.1).
- `ScryptModified::generateDerivedKey` and `Email::$domainInstance` signature/type differences
  (§3.3.3, §3.3.4).
- `Argon2`/`Bcrypt` `verify` argument-count message (§3.3.7).
- The caller-`strict_types` caveat for hand-built methods (§3.3.8).

## 5. Build and test requirements

### 5.1 Toolchain

| Requirement | Why | Source |
|---|---|---|
| Rust 1.97.1 (CI pins this; workspace MSRV is 1.97) | Workspace edition 2024 / MSRV | [`Cargo.toml:23`](../Cargo.toml), [`.github/workflows/ci.yml:456-460`](../.github/workflows/ci.yml) |
| PHP 8.5 **development headers** and `php-config` | ext-php-rs compiles against the Zend API; the CI uses setup-php 8.5 | [`README.md:18-19`](../crates/extension/README.md), [`.github/workflows/ci.yml:428-437`](../.github/workflows/ci.yml) |
| libclang (clang ≥ 18), `libclang-dev` | bindgen for Zend headers | [`.github/workflows/ci.yml:437`](../.github/workflows/ci.yml) |
| `libheif-dev` at build, `libheif1` at run time | `utopia-image` features `libwebp`, `libheif` | [`Cargo.toml:24`](../crates/extension/Cargo.toml), [`Dockerfile:55-68`](../Dockerfile) |
| `pkg-config`, `build-base`/C toolchain | native codecs and bindgen | [`Dockerfile:57`](../Dockerfile) |
| `.cargo/config.toml` flags | macOS `dynamic_lookup`; musl `-crt-static` disabled so a shared library can be produced | [`.cargo/config.toml`](../.cargo/config.toml) |

Build and load:

```sh
cargo build --release --locked -p utopia-extension
php -d extension="$PWD/target/release/libutopia.so" ...   # libutopia.dylib on macOS
php --ri utopia
```

The Docker image builds the same cdylib in the `extension-build` stage, strips it, copies it to
`/usr/local/lib/php/utopia.so` and writes `conf.d/utopia.ini` ([`Dockerfile:55-68,201-202`](../Dockerfile)).

The extension crate is excluded from `cargo test --workspace` because it is a PHP `cdylib`
([`.github/workflows/ci.yml:564-575`](../.github/workflows/ci.yml),
[`docs/unit-test-coverage.md:349-354`](unit-test-coverage.md)).

### 5.2 CI jobs

| Job | What it does |
|---|---|
| `Packages / Extension` ([`.github/workflows/ci.yml:410-468`](../.github/workflows/ci.yml)) | Installs PHP 8.5 + clang/libclang/libheif, builds `libutopia.so`, uploads the artifact. Runs when any native package or linked dependent changes. |
| `Packages / <name>` ([`.github/workflows/ci.yml:471-547`](../.github/workflows/ci.yml)) | Downloads the artifact when the package `require`s `ext-utopia` (`auth`, `domains`, `emails`, `user-agent`, `validators`; `image` is excluded and runs in the Extension job) or is a linked dependent; installs Composer deps with `--ignore-platform-reqs`; runs `bin/monorepo check` and `bin/monorepo test`. |
| `Extension` ([`.github/workflows/ci.yml:551-582`](../.github/workflows/ci.yml)) | Builds the toolchain image, runs `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test --workspace --exclude utopia-extension`, builds the development image, runs [`crates/extension/tests/run.sh`](../crates/extension/tests/run.sh). |

The extension path filter is `packages/image/`, `packages/validators/`, `packages/auth/`,
`crates/`, `Cargo.toml`, `Cargo.lock`, `.cargo/`, `rustfmt.toml`, `Dockerfile`, `.dockerignore`
([`.github/ci/e2e.json:23-34`](../.github/ci/e2e.json)).

PHPStan without the extension reads the eight stubs from [`phpstan.neon:11-19`](../phpstan.neon).
`bin/monorepo check` also adds the stubs of a package's installed `utopia-php/*` dependencies
([`bin/monorepo:960-975`](../bin/monorepo)).

### 5.3 What `tests/run.sh` actually runs

1. `php --ri utopia` (module loaded).
2. [`tests/canvas.php`](../crates/extension/tests/canvas.php) and
   `packages/image/tests`.
3. For every library found by grepping `enabled("<name>")` in `src/lib.rs`: require
   `tests/<name>.php`, run `packages/<name>/tests` on the extension, run the corpus on PHP and on
   the extension, diff the JSONL, reject empty output; then run the corpus with all switches on
   and diff again.
4. `tests/opcache.php` with opcache on, once without switches and once with all switches.
5. `packages/{user-agent,domains,emails,validators,auth}/tests` on the extension.
6. `tests/locale.php` diffed against the pinned `tests/locale.expected.jsonl`.

[`run.sh:6-8`](../crates/extension/tests/run.sh) derives the library list from `lib.rs`. Because
there are no `enabled()` calls, **the loop is empty today**: steps 3 and the “all switches”
iteration are dormant. The corpus model is therefore latent, and the `_APP_EXTENSION_LIBRARIES`
contract has no live test.

### 5.4 Corpus and coverage gaps

- **DSN has no test or parity corpus.** Its package was removed whole; `packages/queue`'s DSN
  tests resolve `utopia-php/dsn` from Packagist unless the queue job is linked, which the
  monorepo does not do for a package that no longer exists in the tree.
- **Locale's corpus is pinned, not regenerable here.** `locale.expected.jsonl` was produced by
  the deleted PHP class; any future locale change can only be compared against that frozen
  output, not re-derived from PHP.
- **`Multiple` has no package test.** `MultipleOfTest` covers `AllOf`/`AnyOf`/`NoneOf` only;
  `Multiple` is exercised indirectly by `tests/unit/GraphQL/BuilderTest.php` and
  `tests/unit/SDK/Specification/FormatTest.php`.
- **`Font` has no package test**; it is covered by `tests/canvas.php` only.
- **The opcache test covers 45 of 48 classes.** `Canvas`, `Font` and `UserAgent` are final and
  cannot be extended, so they are excluded by design
  ([`tests/opcache.php:1-10`](../crates/extension/tests/opcache.php)).
- **No benchmark scripts exist.** `crates/extension/bench/run.py` is present, but
  `bench/<name>.php` scripts were removed with the PHP implementations; the README's
  “Benchmarks” section has no runnable target
  ([`README.md:364-372`](../crates/extension/README.md)).
- **The root `composer.json` does not require `ext-utopia`**, unlike the six packages that do
  (`packages/{auth,domains,emails,image,user-agent,validators}/composer.json`). Because the root
  `replace`s those packages, a bare root install can succeed without the extension and fail only
  at runtime with a missing `Utopia\Validator\*` class. Production and CI always load the
  extension.

## 6. Verification status

**Runtime verification is BLOCKED on this machine.** This audit did not build, load or execute
the extension.

| Check | Result |
|---|---|
| `php` on `PATH` | not found; no `php-config`, no `phpize` |
| PHP development headers (`php.h`, `php-config`) | absent |
| Composer / `vendor/autoload.php` / `vendor/bin/phpunit` | absent |
| Built extension (`libutopia.so` / `.dylib`) | none in the repository or the filesystem |
| `target/release` | only build artefacts; no `libutopia.so` |
| Rust | 1.95.0 default; 1.99.1 installed; workspace MSRV 1.97 |
| clang / libclang | clang-18 and `libclang-18.so.18` present |
| libheif | runtime `libheif.so.1` 1.17.6; **no** `libheif.pc`/development headers (`pkg-config --modversion libheif` fails) |
| Static PHP | three static-php-cli 8.5 binaries under `/tmp` (8.5.6/8.5.7/8.5.8) from earlier sessions; they are not on `PATH`, have no headers and cannot build a Zend extension |

What *was* checked statically:

- All ten stub files (`crates/extension/stubs/*.php` and `packages/*/stubs/*.php`) pass `php -l`.
- The registration inventory, method tables, constants and property declarations in
  `crates/extension/src` were read and compared by hand and with scripts against the stubs and the
  pre-removal PHP classes recovered from Git (`git show <commit>^:packages/...`).
- The removals are `0e6f8f4167` (DSN), `ed3b4743bb` (Locale), `83215b5da3` (Domain),
  `d0784b85d9` (Email), `a81094cc32` (UserAgent), `546cc47995` (validators),
  `dd8f1dd827` (auth hashes).

The following commands remain **unexecuted** and must be run on a host with PHP 8.5 headers, the
extension built, and `vendor/` installed:

```sh
cargo +1.97.1 build --release --locked -p utopia-extension
php -d extension=target/release/libutopia.so crates/extension/tests/canvas.php
crates/extension/tests/run.sh
vendor/bin/phpunit packages/{auth,domains,emails,image,user-agent,validators}/tests
```

Consequently, all statements about runtime behavior in this document are derived from source,
stubs, tests and the README; they are not measurements.

## 7. Risk register

| Rank | Risk | Impact | Evidence |
|---:|---|---|---|
| 1 | No runtime parity run on this machine | All parity claims, including the README's known-difference lists, are unverified here | §6; `docs/unit-test-coverage.md:349-354` |
| 2 | DSN has no corpus/package test and likely misses `Stringable` | `instanceof Stringable`/reflection differences; regressions in a class used by queue, storage and messaging DSN parsing go untested in the extension job | §2.2, §3.3.1; [`tests/run.sh:16-30,39-43`](../crates/extension/tests/run.sh) |
| 3 | Domain/Email serialization and getter-only properties | `serialize()`/`unserialize()` and subclass writes differ from the removed PHP classes; documented only for DSN/Canvas | §3.3.2, §3.3.5 |
| 4 | Hand-built methods are internal functions | Caller `strict_types` and reflection (`isInternal`, file/line) can differ for all 43 hand-built classes; only partly compensated | §3.3.8; [`engine.rs:516-591`](../crates/extension/src/classes/engine.rs) |
| 5 | `ScryptModified::generateDerivedKey` untyped parameter | Reflective misuse is accepted instead of raising the stub's `TypeError` | §3.3.3 |
| 6 | Latent switchable-library pipeline | No `enabled()` call exists; `_APP_EXTENSION_LIBRARIES`, the corpus requirement and the multi-library diff never execute | §1, §5.3 |
| 7 | Stub drift | Domain stub triplicated; UserAgent private props, Email removed members, `Email::$domainInstance` type and the `Utopia\Validator` alias differ from runtime | §3.2, §3.3.4 |
| 8 | Missing focused tests | No `MultipleTest`; no `Font` package test; no DSN test; no benchmark scripts | §5.4 |
| 9 | Root install without `ext-utopia` | A bare `composer install` on the root cannot detect that validators/auth/domain classes will be missing at runtime | §5.4 |
| 10 | Pinned Locale corpus | The expected output cannot be regenerated from PHP in this tree | §5.4 |

## 8. Sources

- Registration: [`crates/extension/src/lib.rs`](../crates/extension/src/lib.rs), module sources
  under [`crates/extension/src/`](../crates/extension/src).
- Stubs: [`crates/extension/stubs/`](../crates/extension/stubs),
  [`packages/auth/stubs/Hash.php`](../packages/auth/stubs/Hash.php),
  [`packages/domains/stubs/Domain.php`](../packages/domains/stubs/Domain.php),
  [`packages/emails/stubs/`](../packages/emails/stubs),
  [`packages/image/stubs/Canvas.php`](../packages/image/stubs/Canvas.php),
  [`packages/user-agent/stubs/UserAgent.php`](../packages/user-agent/stubs/UserAgent.php),
  [`packages/validators/stubs/Validators.php`](../packages/validators/stubs/Validators.php),
  plus copies at [`packages/dns/stubs/Domain.php`](../packages/dns/stubs/Domain.php) and
  [`packages/emails/stubs/Domain.php`](../packages/emails/stubs/Domain.php).
- Tests: [`crates/extension/tests/`](../crates/extension/tests) and the `packages/*/tests`
  directories listed in §2.
- Build: [`crates/extension/README.md`](../crates/extension/README.md),
  [`crates/extension/Cargo.toml`](../crates/extension/Cargo.toml),
  [`Cargo.toml`](../Cargo.toml), [`.cargo/config.toml`](../.cargo/config.toml),
  [`Dockerfile`](../Dockerfile), [`.github/workflows/ci.yml`](../.github/workflows/ci.yml),
  [`.github/ci/e2e.json`](../.github/ci/e2e.json), [`bin/monorepo`](../bin/monorepo),
  [`phpstan.neon`](../phpstan.neon).
- Related docs: [`docs/architecture.md`](architecture.md) §7.1/§7.5,
  [`docs/unit-test-coverage.md`](unit-test-coverage.md) §6.