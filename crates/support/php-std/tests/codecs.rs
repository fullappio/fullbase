//! Regressions for the PHP 8.5 codecs: JSON, serialize/igbinary,
//! `parse_url` and PCRE.
//!
//! Expected values were produced by PHP 8.5.11 (`json_*`, `serialize`,
//! `var_export`, `unserialize`, `parse_url`, `preg_*`), and by the
//! `filter_var` cases it shares. Each block names the PHP expression.

use php_std::filter::{self, Options as FilterOptions, Value as FilterValue};
use php_std::json::{self, ErrorCode, Flags};
use php_std::pcre::{self, Array as PregArray, StrOrArray, Value as PregValue};
use php_std::serialize::{self, Error as SerError, Options};
use php_std::types::{Array, ArrayKey, Str, Value};
use php_std::url::{Component, ComponentValue, parse_url};

type V = Value<php_std::Never>;

fn s(x: &str) -> V {
    V::from(x)
}

fn arr(items: Vec<V>) -> V {
    V::Array(Array::from_list(items))
}

fn obj(pairs: Vec<(&str, V)>) -> V {
    V::Object(Array::from_entries(pairs.into_iter().map(|(k, v)| (ArrayKey::from(k), v)), None))
}

fn array_of(v: V) -> Array {
    match v {
        V::Array(a) => a,
        other => panic!("not an array: {other:?}"),
    }
}

fn dec(json: &str) -> Result<V, json::Error> {
    json::decode(json.as_bytes(), Some(true), json::DEFAULT_DEPTH, Flags::NONE)
}

fn dec_flags(json: &[u8], assoc: bool, depth: i64, flags: Flags) -> Result<V, json::Error> {
    json::decode(json, Some(assoc), depth, flags)
}

fn enc(v: &V, flags: Flags) -> Result<String, json::Error> {
    json::encode(v, flags, json::DEFAULT_DEPTH)
}

// ---------------------------------------------------------------------------
// json_decode
// ---------------------------------------------------------------------------

#[test]
fn json_decode_matches_php() {
    assert_eq!(dec("1").unwrap(), V::Int(1));
    assert_eq!(dec("-0").unwrap(), V::Int(0));
    assert_eq!(dec("9223372036854775807").unwrap(), V::Int(i64::MAX));
    assert_eq!(dec("-9223372036854775808").unwrap(), V::Int(i64::MIN));
    // Past i64: a float, unless `JSON_BIGINT_AS_STRING`.
    assert_eq!(dec("9223372036854775808").unwrap(), V::Float(9223372036854775808.0));
    assert_eq!(
        dec_flags(b"9223372036854775808", true, 512, Flags::BIGINT_AS_STRING).unwrap(),
        s("9223372036854775808")
    );
    assert_eq!(dec("1e999").unwrap(), V::Float(f64::INFINITY));
    assert_eq!(dec("0.1").unwrap(), V::Float(0.1));
    // Objects: keys normalised ("7" is 7), a repeated key replaces the value
    // in place, a list of 0..n-1 keys is a plain list.
    assert_eq!(dec(r#"{"0":1,"1":2}"#).unwrap(), arr(vec![V::Int(1), V::Int(2)]));
    let mixed = array_of(dec(r#"{"1":1,"0":2}"#).unwrap());
    assert_eq!(mixed.keys().map(|k| k.to_owned()).collect::<Vec<_>>(), vec![ArrayKey::Int(1), ArrayKey::Int(0)]);
    assert_eq!(
        dec(r#"{"a":1,"a":2,"b":3}"#).unwrap(),
        V::Array(Array::from_entries(vec![(ArrayKey::from("a"), V::Int(2)), (ArrayKey::from("b"), V::Int(3))], None))
    );
    // With `$assoc = true` an empty object decodes to `[]`, as in PHP.
    assert_eq!(dec("{}").unwrap(), V::Array(Array::new()));
    assert_eq!(dec_flags(b"{}", false, 512, Flags::NONE).unwrap(), V::Object(Array::new()));
    assert_eq!(dec("[]").unwrap(), arr(vec![]));
    assert_eq!(dec(r#""a\u0000b""#).unwrap(), s("a\0b"));
    // `JSON_OBJECT_AS_ARRAY` / `$assoc = false` override each other.
    let object = dec_flags(br#"{"a":1}"#, false, 512, Flags::NONE).unwrap();
    assert!(matches!(object, V::Object(_)));
    let array = dec_flags(br#"{"a":1}"#, true, 512, Flags::OBJECT_AS_ARRAY).unwrap();
    assert!(matches!(array, V::Array(_)));
    // A property name starting with NUL is refused for stdClass, accepted
    // for arrays.
    assert_eq!(
        dec_flags(br#"{"\u0000a":1}"#, false, 512, Flags::NONE).unwrap_err().code(),
        ErrorCode::InvalidPropertyName
    );
    assert!(dec_flags(br#"{"\u0000a":1}"#, true, 512, Flags::NONE).is_ok());
    // Invalid UTF-8 in a string: an error, ignored, or substituted.
    assert_eq!(dec_flags(b"\"\xff\"", true, 512, Flags::NONE).unwrap_err().code(), ErrorCode::Utf8);
    assert_eq!(dec_flags(b"\"a\xffb\"", true, 512, Flags::INVALID_UTF8_IGNORE).unwrap(), s("ab"));
    assert_eq!(dec_flags(b"\"a\xffb\"", true, 512, Flags::INVALID_UTF8_SUBSTITUTE).unwrap(), s("a\u{fffd}b"));
}

#[test]
fn json_decode_errors_match_php() {
    let err = |text: &str| dec(text).unwrap_err().code();
    // `json_last_error()`: 4 SYNTAX, 3 CTRL_CHAR, 5 UTF8, 2 STATE_MISMATCH,
    // 10 UTF16, 1 DEPTH.
    assert_eq!(err(""), ErrorCode::Syntax);
    assert_eq!(err("01"), ErrorCode::Syntax);
    assert_eq!(err("1."), ErrorCode::Syntax);
    assert_eq!(err(".5"), ErrorCode::Syntax);
    assert_eq!(err("1e"), ErrorCode::Syntax);
    assert_eq!(err("1 2"), ErrorCode::Syntax);
    assert_eq!(err("[1,]"), ErrorCode::Syntax);
    assert_eq!(err("[1}"), ErrorCode::StateMismatch);
    assert_eq!(err("{\"a\" 1}"), ErrorCode::Syntax);
    assert_eq!(err("\"abc"), ErrorCode::CtrlChar);
    assert_eq!(err("\0"), ErrorCode::CtrlChar);
    assert_eq!(err("\"a\x01b\""), ErrorCode::CtrlChar);
    assert_eq!(dec_flags(b"\"\xff\"", true, 512, Flags::NONE).unwrap_err().code(), ErrorCode::Utf8);
    assert_eq!(err("\"\\ud800\""), ErrorCode::Utf16);
    assert_eq!(err("\"\\udc00\""), ErrorCode::Utf16);
    assert_eq!(err("\"\\ud800\\u0041\""), ErrorCode::Utf16);
    // Depth: the default 512 accepts 510 nested arrays but not 512.
    let nest = |n: usize| "[".repeat(n) + &"]".repeat(n);
    assert!(dec(&nest(510)).is_ok());
    assert_eq!(dec(&nest(512)).unwrap_err().code(), ErrorCode::Depth);
    assert_eq!(dec_flags(b"[]", true, 1, Flags::NONE).unwrap_err().code(), ErrorCode::Depth);
    // Argument errors are ValueErrors, with PHP's messages.
    let e = dec_flags(b"1", true, 0, Flags::NONE).unwrap_err();
    assert_eq!(e.php_class(), "ValueError");
    assert_eq!(e.message(), "json_decode(): Argument #3 ($depth) must be greater than 0");
    let e = dec_flags(b"1", true, i64::from(i32::MAX) + 1, Flags::NONE).unwrap_err();
    assert_eq!(e.php_class(), "ValueError");
    assert_eq!(e.message(), "json_decode(): Argument #3 ($depth) must be less than or equal to 2147483647");
    // An empty string is a syntax error, checked before the depth.
    let e = dec_flags(b"", true, 0, Flags::NONE).unwrap_err();
    assert_eq!(e.code(), ErrorCode::Syntax);
}

// ---------------------------------------------------------------------------
// json_encode
// ---------------------------------------------------------------------------

#[test]
fn json_encode_matches_php() {
    assert_eq!(enc(&arr(vec![V::Int(1)]), Flags::NONE).unwrap(), "[1]");
    assert_eq!(enc(&V::Float(1.0), Flags::NONE).unwrap(), "1");
    assert_eq!(enc(&V::Float(1.0), Flags::PRESERVE_ZERO_FRACTION).unwrap(), "1.0");
    assert_eq!(enc(&V::Float(1e25), Flags::NONE).unwrap(), "1.0e+25");
    assert_eq!(enc(&s("a/b"), Flags::NONE).unwrap(), r#""a\/b""#);
    assert_eq!(enc(&s("a/b"), Flags::UNESCAPED_SLASHES).unwrap(), r#""a/b""#);
    assert_eq!(enc(&s("é"), Flags::NONE).unwrap(), r#""\u00e9""#);
    assert_eq!(enc(&s("é"), Flags::UNESCAPED_UNICODE).unwrap(), "\"é\"");
    // U+2028 stays escaped unless both UNESCAPED_* flags are given.
    assert_eq!(enc(&s("\u{2028}"), Flags::UNESCAPED_UNICODE).unwrap(), r#""\u2028""#);
    assert_eq!(
        enc(&s("\u{2028}"), Flags::UNESCAPED_UNICODE | Flags::UNESCAPED_LINE_TERMINATORS).unwrap(),
        "\"\u{2028}\""
    );
    assert_eq!(
        enc(&s("<&'\""), Flags::HEX_TAG | Flags::HEX_AMP | Flags::HEX_APOS | Flags::HEX_QUOT).unwrap(),
        r#""\u003C\u0026\u0027\u0022""#
    );
    // `JSON_NUMERIC_CHECK` encodes numeric strings only.
    assert_eq!(enc(&s("1e3"), Flags::NUMERIC_CHECK).unwrap(), "1000");
    assert_eq!(enc(&s("  12  "), Flags::NUMERIC_CHECK).unwrap(), "12");
    assert_eq!(enc(&s("0x1A"), Flags::NUMERIC_CHECK).unwrap(), r#""0x1A""#);
    // `JSON_FORCE_OBJECT` turns a list into an object; a non-list array is
    // already one.
    assert_eq!(enc(&arr(vec![V::Int(1)]), Flags::FORCE_OBJECT).unwrap(), r#"{"0":1}"#);
    assert_eq!(
        enc(&V::Array(Array::from_entries(vec![(ArrayKey::from("a"), V::Int(1))], None)), Flags::NONE).unwrap(),
        r#"{"a":1}"#
    );
    // `JSON_PRETTY_PRINT`.
    assert_eq!(
        enc(&arr(vec![V::Int(1), V::Object(Array::new())]), Flags::PRETTY_PRINT).unwrap(),
        "[\n    1,\n    {}\n]"
    );
    // `stdClass` with a protected-style property name: NUL-prefixed members
    // of an object are skipped.
    let object = obj(vec![("a", V::Int(1)), ("\0b", V::Int(2)), ("", V::Int(3))]);
    assert_eq!(enc(&object, Flags::NONE).unwrap(), r#"{"a":1,"":3}"#);
}

#[test]
fn json_encode_errors_match_php() {
    // INF/NAN: JSON_ERROR_INF_OR_NAN, `0` in the partial output.
    assert_eq!(enc(&V::Float(f64::NAN), Flags::NONE).unwrap_err().code(), ErrorCode::InfOrNan);
    assert_eq!(
        enc(&V::Float(f64::INFINITY), Flags::PARTIAL_OUTPUT_ON_ERROR),
        Err(json::Error::Partial { json: "0".into(), code: ErrorCode::InfOrNan })
    );
    // Invalid UTF-8: JSON_ERROR_UTF8, `null` in the partial output.
    assert_eq!(enc(&V::Str(Str::copy_from(b"\xff")), Flags::NONE).unwrap_err().code(), ErrorCode::Utf8);
    assert_eq!(
        enc(&arr(vec![V::Int(1), V::Str(Str::copy_from(b"\xff"))]), Flags::PARTIAL_OUTPUT_ON_ERROR),
        Err(json::Error::Partial { json: "[1,null]".into(), code: ErrorCode::Utf8 })
    );
    assert_eq!(
        enc(&obj(vec![("a", V::Float(f64::NAN))]), Flags::PARTIAL_OUTPUT_ON_ERROR),
        Err(json::Error::Partial { json: r#"{"a":0}"#.into(), code: ErrorCode::InfOrNan })
    );
    assert_eq!(enc(&V::Str(Str::copy_from(b"\xff")), Flags::INVALID_UTF8_IGNORE).unwrap(), "\"\"");
    assert_eq!(enc(&V::Str(Str::copy_from(b"\xff")), Flags::INVALID_UTF8_SUBSTITUTE).unwrap(), r#""\ufffd""#);
    // Depth: `json_encode([[1]], 0, 1)` fails, `..., 2)` does not.
    assert_eq!(enc(&arr(vec![arr(vec![V::Int(1)])]), Flags::NONE).unwrap(), "[[1]]");
    assert_eq!(json::encode(&arr(vec![arr(vec![V::Int(1)])]), Flags::NONE, 1).unwrap_err().code(), ErrorCode::Depth);
    // `ZEND_LONG_EXCEEDS_INT`: a ValueError, not a truncation.
    let e = json::encode(&V::Int(1), Flags::NONE, i64::from(i32::MAX) + 1).unwrap_err();
    assert_eq!(e.php_class(), "ValueError");
    assert_eq!(e.message(), "json_encode(): Argument #3 ($depth) must be between -2147483648 and 2147483647");
    let e = json::encode(&V::Int(1), Flags::NONE, i64::from(i32::MIN) - 1).unwrap_err();
    assert_eq!(e.php_class(), "ValueError");
}

#[test]
fn json_validate_matches_php() {
    assert!(json::validate(b"[1,2]", 512, Flags::NONE).is_ok());
    assert_eq!(json::validate(b"[1,]", 512, Flags::NONE).unwrap_err().code(), ErrorCode::Syntax);
    assert_eq!(json::validate(b"", 512, Flags::NONE).unwrap_err().code(), ErrorCode::Syntax);
    // Only `JSON_INVALID_UTF8_IGNORE` is allowed.
    let e = json::validate(b"1", 512, Flags::PRETTY_PRINT).unwrap_err();
    assert_eq!(e.php_class(), "ValueError");
    assert_eq!(
        e.message(),
        "json_validate(): Argument #3 ($flags) must be a valid flag (allowed flags: JSON_INVALID_UTF8_IGNORE)"
    );
    assert!(json::validate(b"1", 512, Flags::INVALID_UTF8_IGNORE).is_ok());
    let e = json::validate(b"1", 0, Flags::NONE).unwrap_err();
    assert_eq!(e.message(), "json_validate(): Argument #2 ($depth) must be greater than 0");
}

// ---------------------------------------------------------------------------
// serialize / var_export / unserialize
// ---------------------------------------------------------------------------

#[test]
fn serialize_matches_php() {
    let ser = |v: &V| String::from_utf8(serialize::serialize(v)).unwrap();
    assert_eq!(ser(&V::Null), "N;");
    assert_eq!(ser(&V::Bool(true)), "b:1;");
    assert_eq!(ser(&V::Bool(false)), "b:0;");
    assert_eq!(ser(&V::Int(i64::MIN)), "i:-9223372036854775808;");
    assert_eq!(ser(&s("a")), "s:1:\"a\";");
    assert_eq!(ser(&s("a\0b")), "s:3:\"a\0b\";");
    // Floats at `serialize_precision = -1`, with the uppercase exponent
    // `zend_gcvt` is called with.
    assert_eq!(ser(&V::Float(0.0)), "d:0;");
    assert_eq!(ser(&V::Float(-0.0)), "d:-0;");
    assert_eq!(ser(&V::Float(1.0)), "d:1;");
    assert_eq!(ser(&V::Float(1e25)), "d:1.0E+25;");
    assert_eq!(ser(&V::Float(f64::NAN)), "d:NAN;");
    assert_eq!(ser(&V::Float(f64::INFINITY)), "d:INF;");
    assert_eq!(ser(&V::Float(f64::NEG_INFINITY)), "d:-INF;");
    assert_eq!(ser(&arr(vec![V::Int(1), V::Int(2)])), "a:2:{i:0;i:1;i:1;i:2;}");
    assert_eq!(
        ser(&V::Array(Array::from_entries(vec![(ArrayKey::from("a"), V::Int(1))], None))),
        "a:1:{s:1:\"a\";i:1;}"
    );
    assert_eq!(ser(&V::Object(Array::new())), "O:8:\"stdClass\":0:{}");
    assert_eq!(ser(&obj(vec![("a", V::Int(1))])), "O:8:\"stdClass\":1:{s:1:\"a\";i:1;}");
}

#[test]
fn var_export_matches_php() {
    let ve = |v: &V| String::from_utf8(serialize::var_export(v)).unwrap();
    assert_eq!(ve(&V::Null), "NULL");
    assert_eq!(ve(&V::Bool(true)), "true");
    assert_eq!(ve(&V::Bool(false)), "false");
    assert_eq!(ve(&V::Int(i64::MIN)), "-9223372036854775807-1");
    assert_eq!(ve(&s("a'b\\c")), r#"'a\'b\\c'"#);
    // A NUL byte is concatenated, as `var_export` writes it.
    assert_eq!(ve(&s("a\0b")), r#"'a' . "\0" . 'b'"#);
    assert_eq!(ve(&V::Float(0.0)), "0.0");
    assert_eq!(ve(&V::Float(-0.0)), "-0.0");
    assert_eq!(ve(&V::Float(1.0)), "1.0");
    assert_eq!(ve(&V::Float(1e25)), "1.0E+25");
    assert_eq!(ve(&V::Float(f64::NAN)), "NAN");
    assert_eq!(ve(&V::Float(f64::INFINITY)), "INF");
    assert_eq!(ve(&arr(vec![V::Int(1), V::Int(2)])), "array (\n  0 => 1,\n  1 => 2,\n)");
    assert_eq!(ve(&V::Array(Array::new())), "array (\n)");
    assert_eq!(ve(&V::Object(Array::new())), "(object) array(\n)");
    assert_eq!(ve(&obj(vec![("a", V::Int(1))])), "(object) array(\n   'a' => 1,\n)");
    assert_eq!(ve(&arr(vec![arr(vec![V::Int(1)])])), "array (\n  0 => \n  array (\n    0 => 1,\n  ),\n)");
}

#[test]
fn unserialize_matches_php() {
    let u = |text: &[u8]| serialize::unserialize(text, &Options::default());
    assert_eq!(u(b"N;").unwrap().value, V::Null);
    assert_eq!(u(b"b:0;").unwrap().value, V::Bool(false));
    assert_eq!(u(b"i:+1;").unwrap().value, V::Int(1));
    assert_eq!(u(b"i:01;").unwrap().value, V::Int(1));
    assert_eq!(u(b"d:.5;").unwrap().value, V::Float(0.5));
    assert_eq!(u(b"d:1e3;").unwrap().value, V::Float(1000.0));
    assert_eq!(u(b"d:-INF;").unwrap().value, V::Float(f64::NEG_INFINITY));
    assert_eq!(u(b"s:0:\"\";").unwrap().value, s(""));
    assert_eq!(u(b"s:3:\"a\0b\";").unwrap().value, s("a\0b"));
    assert_eq!(u(b"a:0:{}").unwrap().value, arr(vec![]));
    assert_eq!(u(b"O:8:\"stdClass\":0:{}").unwrap().value, V::Object(Array::new()));
    // `S:` hex escapes, with the deprecation warning.
    let out = u(b"S:1:\"\\61\";").unwrap();
    assert_eq!(out.value, s("a"));
    assert_eq!(out.warnings, vec!["unserialize(): Unserializing the 'S' format is deprecated".to_string()]);
    // Extra data is a warning, and the value is kept.
    let out = u(b"i:1;x").unwrap();
    assert_eq!(out.value, V::Int(1));
    assert_eq!(out.warnings, vec!["unserialize(): Extra data starting at offset 4 of 5 bytes".to_string()]);
    // Out of range integers clamp with a warning.
    let out = u(b"i:9223372036854775808;").unwrap();
    assert_eq!(out.value, V::Int(i64::MAX));
    assert_eq!(out.warnings, vec!["unserialize(): Numerical result out of range".to_string()]);
    // A repeated key keeps its first position and the last value.
    assert_eq!(u(b"a:2:{i:0;i:1;i:0;i:2;}").unwrap().value, arr(vec![V::Int(2)]));
    // A `C:` of a class without an unserializer warns and yields an empty
    // object, as `stdClass` does.
    let out = u(b"C:8:\"stdClass\":3:{abc}").unwrap();
    assert_eq!(out.value, V::Object(Array::new()));
    assert_eq!(out.warnings, vec!["Class stdClass has no unserializer".to_string()]);
}

#[test]
fn unserialize_errors_match_php() {
    let failed = |text: &[u8]| match serialize::unserialize(text, &Options::default()) {
        Err(SerError::Failed { offset, .. }) => offset,
        other => panic!("{other:?}"),
    };
    // Empty input fails without a warning.
    assert_eq!(failed(b""), None);
    assert_eq!(failed(b"x"), Some(0));
    assert_eq!(failed(b"N"), Some(0));
    assert_eq!(failed(b"b:2;"), Some(0));
    assert_eq!(failed(b"i:;"), Some(0));
    assert_eq!(failed(b"i:1"), Some(0));
    assert_eq!(failed(b"d:1e;"), Some(0));
    assert_eq!(failed(b"s:1:\"a\""), Some(7));
    assert_eq!(failed(b"s:2:\"a\";"), Some(7));
    assert_eq!(failed(b"s:3:\"a\";"), Some(8));
    assert_eq!(failed(b"a:1:{i:0;i:1;"), Some(13));
    assert_eq!(failed(b"a:2:{i:0;i:1;}"), Some(13));
    assert_eq!(failed(b"O:0:\"\";0:{}"), Some(2));
    assert_eq!(failed(b"E:1:\"A\";"), Some(0));
    // `max_depth` stops nested data with PHP's warning.
    let err = serialize::unserialize(b"a:1:{i:0;a:1:{i:0;a:0:{}}}", &Options { max_depth: 1 }).unwrap_err();
    match err {
        SerError::Failed { offset: Some(_), warnings } => {
            assert!(warnings[0].contains("Maximum depth of 1 exceeded"), "{warnings:?}");
        }
        other => panic!("{other:?}"),
    }
    // A negative `max_depth` is a ValueError.
    let err = serialize::unserialize(b"N;", &Options { max_depth: -1 }).unwrap_err();
    assert_eq!(err.php_class(), "ValueError");
    assert_eq!(err.to_string(), "unserialize(): Option \"max_depth\" must be greater than or equal to 0");
    // Objects of other classes and recursive containers are unsupported.
    assert!(matches!(serialize::unserialize(b"O:3:\"Foo\":0:{}", &Options::default()), Err(SerError::Unsupported(_))));
    assert!(matches!(serialize::unserialize(b"a:1:{i:0;R:1;}", &Options::default()), Err(SerError::Unsupported(_))));
}

#[test]
fn serialization_round_trips() {
    let values = vec![
        V::Null,
        V::Bool(true),
        V::Int(-7),
        V::Float(0.1),
        s("a\0b"),
        arr(vec![V::Int(1), arr(vec![s("x")])]),
        obj(vec![("a", arr(vec![V::Float(1.5)]))]),
    ];
    for v in values {
        let bytes = serialize::serialize(&v);
        let back = serialize::unserialize(&bytes, &Options::default()).unwrap();
        assert_eq!(back.value, v);
        assert!(back.warnings.is_empty());
    }
}

// ---------------------------------------------------------------------------
// parse_url
// ---------------------------------------------------------------------------

fn parts(url: &str) -> Option<Vec<(&'static str, String)>> {
    let u = parse_url(url.as_bytes())?;
    let text = |v: Option<std::borrow::Cow<'_, [u8]>>| v.map(|v| String::from_utf8(v.into_owned()).unwrap());
    let mut out = Vec::new();
    for (name, value) in [
        ("scheme", text(u.scheme())),
        ("host", text(u.host())),
        ("port", u.port().map(|p| p.to_string())),
        ("user", text(u.user())),
        ("pass", text(u.pass())),
        ("path", text(u.path())),
        ("query", text(u.query())),
        ("fragment", text(u.fragment())),
    ] {
        if let Some(value) = value {
            out.push((name, value));
        }
    }
    Some(out)
}

#[test]
fn parse_url_matches_php() {
    let p = |url: &str| {
        parts(url).unwrap_or_else(|| panic!("PHP accepts {url:?}")).into_iter().map(|(k, v)| (k, v)).collect::<Vec<_>>()
    };
    assert_eq!(
        p("https://u:p@h:81/x?y#z"),
        vec![
            ("scheme", "https".into()),
            ("host", "h".into()),
            ("port", "81".into()),
            ("user", "u".into()),
            ("pass", "p".into()),
            ("path", "/x".into()),
            ("query", "y".into()),
            ("fragment", "z".into()),
        ]
    );
    // `file:` and Windows drive letters; `file://c:/dir` reads "c" as host.
    assert_eq!(p("file:///c:/dir"), vec![("scheme", "file".into()), ("path", "c:/dir".into())]);
    assert_eq!(p("file://c:/dir"), vec![("scheme", "file".into()), ("host", "c".into()), ("path", "/dir".into())]);
    assert_eq!(p("file://host/x"), vec![("scheme", "file".into()), ("host", "host".into()), ("path", "/x".into())]);
    // mailto-style schemes have no authority; a "host:port" is not a scheme.
    assert_eq!(p("mailto:a@b.c"), vec![("scheme", "mailto".into()), ("path", "a@b.c".into())]);
    assert_eq!(p("a.com:80"), vec![("host", "a.com".into()), ("port", "80".into())]);
    assert_eq!(p("a.com:0"), vec![("host", "a.com".into()), ("port", "0".into())]);
    assert_eq!(p("a.com:65535"), vec![("host", "a.com".into()), ("port", "65535".into())]);
    // A six-digit port is not a port (5 digits max): "a.com" becomes a scheme.
    assert_eq!(p("a.com:123456"), vec![("scheme", "a.com".into()), ("path", "123456".into())]);
    // IPv6 literals keep their brackets; the port after `]` is read.
    assert_eq!(
        p("http://[::1]:8080/x"),
        vec![("scheme", "http".into()), ("host", "[::1]".into()), ("port", "8080".into()), ("path", "/x".into())]
    );
    // Empty query/fragment are present but empty.
    assert_eq!(p("x?"), vec![("path", "x".into()), ("query", "".into())]);
    assert_eq!(p("x#"), vec![("path", "x".into()), ("fragment", "".into())]);
    // The empty URL is a path; a bare ":" and an empty host are refused.
    assert_eq!(p(""), vec![("path", "".into())]);
    assert!(parts(":").is_none());
    // "::" is a path, not a port.
    assert_eq!(p("::"), vec![("path", "::".into())]);
    assert!(parts("//").is_none());
    assert!(parts("http://").is_none());
    assert!(parts("http://:80").is_none());
    assert!(parts("a.com:65536").is_none());
    // Control characters become '_' in every component.
    assert_eq!(
        parts("http://h/\u{1}").unwrap(),
        vec![("scheme", "http".into()), ("host", "h".into()), ("path", "/_".into())]
    );
    // Component accessors agree with the whole-URL result.
    let u = parse_url(b"https://h:81/x").unwrap();
    assert_eq!(u.component(Component::Port), Some(ComponentValue::Port(81)));
    assert_eq!(u.component(Component::Query), None);
}

#[test]
fn rfc3986_uri_matches_php() {
    use php_std::url::rfc3986::Uri;
    let text = |v: Option<std::borrow::Cow<'_, [u8]>>| v.map(|v| String::from_utf8(v.into_owned()).unwrap());
    // `Uri\Rfc3986\Uri::parse()`: the ported parser and the scheme/host
    // normalization (the normalized path, port, query and fragment getters
    // are not ported, see the module docs).
    let u = Uri::parse(b"HTTP://ExAmPle.COM/A").unwrap();
    assert_eq!(text(u.scheme()).as_deref(), Some("http"));
    assert_eq!(text(u.host()).as_deref(), Some("example.com"));
    assert_eq!(String::from_utf8(u.raw_path().into_owned()).unwrap(), "/A");
    let u = Uri::parse(b"mailto:a@b.c").unwrap();
    assert_eq!(text(u.scheme()).as_deref(), Some("mailto"));
    assert_eq!(u.host(), None);
    assert_eq!(String::from_utf8(u.raw_path().into_owned()).unwrap(), "a@b.c");
    // The private-use scheme check of `URL::isPrivateUseSchemeURI()`.
    let u = Uri::parse(b"a.b://host").unwrap();
    assert_eq!(text(u.scheme()).as_deref(), Some("a.b"));
    assert_eq!(text(u.host()).as_deref(), Some("host"));
    let u = Uri::parse(b"a.b:/path").unwrap();
    assert_eq!(text(u.scheme()).as_deref(), Some("a.b"));
    assert_eq!(u.host(), None);
    // Refusals: an unterminated IP literal, a space in the host, a scheme
    // starting with a digit, and a port beyond a PHP integer.
    assert!(Uri::parse(b"http://[::1").is_none());
    assert!(Uri::parse(b"http://exa mple.com").is_none());
    assert!(Uri::parse(b"1http://x").is_none());
    assert!(Uri::parse(b"http://h:999999999999999999999").is_none());
    // Relative references, and an empty file host.
    let u = Uri::parse(b"/x").unwrap();
    assert_eq!(u.scheme(), None);
    assert_eq!(u.host(), None);
    assert_eq!(String::from_utf8(u.raw_path().into_owned()).unwrap(), "/x");
    let u = Uri::parse(b"file:///c:/x").unwrap();
    assert_eq!(text(u.host()).as_deref(), Some(""));
    assert_eq!(String::from_utf8(u.raw_path().into_owned()).unwrap(), "/c:/x");
    let u = Uri::parse(b"//h/p?q").unwrap();
    assert_eq!(text(u.host()).as_deref(), Some("h"));
    assert_eq!(text(u.raw_query()).as_deref(), Some("q"));
}

// ---------------------------------------------------------------------------
// preg_*
// ---------------------------------------------------------------------------

fn pm(pattern: &[u8], subject: &[u8], flags: i64, offset: i64) -> pcre::Preg<pcre::MatchResult> {
    pcre::preg_match(pattern, subject, flags, offset).unwrap()
}

fn matches(p: &pcre::Preg<pcre::MatchResult>) -> &PregArray {
    p.value.matches.as_ref().expect("matches were set")
}

fn text(v: &PregValue) -> &[u8] {
    match v {
        PregValue::Str(s) => s,
        other => panic!("not a string: {other:?}"),
    }
}

#[test]
fn preg_delimiters_and_modifiers_match_php() {
    // Paired delimiters nest; a `*` delimiter is not special.
    assert_eq!(pm(b"{a{2}}", b"aa", 0, 0).value.result, PregValue::Int(1));
    assert_eq!(pm(b"[a]", b"a", 0, 0).value.result, PregValue::Int(1));
    assert_eq!(pm(b"<a>", b"a", 0, 0).value.result, PregValue::Int(1));
    assert_eq!(pm(b"(a)", b"a", 0, 0).value.result, PregValue::Int(1));
    assert_eq!(pm(b"#a#", b"a", 0, 0).value.result, PregValue::Int(1));
    assert_eq!(pm(b"*/a/*", b"/a/", 0, 0).value.result, PregValue::Int(1));
    // Leading whitespace before the delimiter is skipped; whitespace after
    // the closing delimiter is a valid (ignored) modifier.
    assert_eq!(pm(b"  /a/i  ", b"A", 0, 0).value.result, PregValue::Int(1));
    assert_eq!(pm(b"/a/SXU", b"a", 0, 0).value.result, PregValue::Int(1));
    assert_eq!(pm(b"/a/D", b"a", 0, 0).value.result, PregValue::Int(1));
    assert_eq!(pm(b"/a/A", b"ba", 0, 0).value.result, PregValue::Int(0));
    // Errors: the delimiter checks, an unknown modifier, a NUL modifier, a
    // compile failure and the `u` + `\C` combination.
    let e = pm(b"abc", b"x", 0, 0);
    assert_eq!(e.value.result, PregValue::Bool(false));
    assert_eq!(
        e.warning.unwrap(),
        b"preg_match(): Delimiter must not be alphanumeric, backslash, or NUL byte".to_vec()
    );
    for pattern in [&b"/a/k"[..], b"/a/e", b"/a/z"] {
        let e = pm(pattern, b"a", 0, 0);
        assert_eq!(e.value.result, PregValue::Bool(false));
        assert_eq!(e.warning.unwrap(), format!("preg_match(): Unknown modifier '{}'", pattern[3] as char).into_bytes());
    }
    let e = pm(b"/a/\0", b"a", 0, 0);
    assert_eq!(e.warning.unwrap(), b"preg_match(): NUL byte is not a valid modifier".to_vec());
    let e = pm(b"/(abc/", b"x", 0, 0);
    assert_eq!(
        e.warning.unwrap(),
        b"preg_match(): Compilation failed: missing closing parenthesis at offset 4".to_vec()
    );
    let e = pm(b"/\\C/u", b"x", 0, 0);
    assert_eq!(
        e.warning.unwrap(),
        b"preg_match(): Compilation failed: using \\C is incompatible with the 'u' modifier at offset 2".to_vec()
    );
    let e = pm(b"/(?<x>a)(?<x>b)/", b"ab", 0, 0);
    assert_eq!(
        e.warning.unwrap(),
        b"preg_match(): Compilation failed: two named subpatterns have the same name (PCRE2_DUPNAMES not set) at offset 12".to_vec()
    );
    // `J` allows the duplicate names; the last group wins.
    let p = pm(b"/(?<x>a)(?<x>b)/J", b"ab", 0, 0);
    assert_eq!(p.value.result, PregValue::Int(1));
    assert_eq!(matches(&p).len(), 4);
}

#[test]
fn preg_matches_match_php() {
    // `$matches` holds the groups the match set; named groups also appear
    // under their name before the numbered one.
    let p = pm(b"/(a)(b)?/", b"a", 0, 0);
    assert_eq!(p.value.result, PregValue::Int(1));
    assert_eq!(matches(&p).len(), 2);
    assert_eq!(text(&matches(&p).get(&pcre::Key::Int(1)).unwrap()), b"a");
    let p = pm(b"/(a)(b)?/", b"a", pcre::PREG_UNMATCHED_AS_NULL, 0);
    assert_eq!(matches(&p).len(), 3);
    assert_eq!(matches(&p).get(&pcre::Key::Int(2)).unwrap().clone(), PregValue::Null);
    let p = pm(b"/(a)(b)?/", b"a", pcre::PREG_OFFSET_CAPTURE, 0);
    let PregValue::Array(pair) = &matches(&p).get(&pcre::Key::Int(0)).unwrap() else { panic!() };
    assert_eq!(pair.get(&pcre::Key::Int(0)).unwrap().clone(), PregValue::Str(b"a".to_vec()));
    assert_eq!(pair.get(&pcre::Key::Int(1)).unwrap().clone(), PregValue::Int(0));
    let p = pm(b"/(a)(b)?/", b"a", pcre::PREG_OFFSET_CAPTURE | pcre::PREG_UNMATCHED_AS_NULL, 0);
    let PregValue::Array(pair) = &matches(&p).get(&pcre::Key::Int(2)).unwrap() else { panic!() };
    assert_eq!(pair.get(&pcre::Key::Int(0)).unwrap().clone(), PregValue::Null);
    assert_eq!(pair.get(&pcre::Key::Int(1)).unwrap().clone(), PregValue::Int(-1));

    // Named groups: `0`, `x`, `1` for `(?<x>a)`.
    let p = pm(b"/(?<x>a)(?<y>b)?/", b"a", 0, 0);
    assert_eq!(matches(&p).len(), 3);
    assert_eq!(text(&matches(&p).get(&pcre::Key::Str(b"x".to_vec())).unwrap()), b"a");
    // MARK.
    let p = pm(b"/(*MARK:A)x|(*MARK:B)y/", b"y", 0, 0);
    assert_eq!(text(&matches(&p).get(&pcre::Key::Str(b"MARK".to_vec())).unwrap()), b"B");
    // `preg_match_all` with `PREG_SET_ORDER` and `PREG_PATTERN_ORDER`.
    let all = pcre::preg_match_all(b"/a/", b"aa", 0, 0).unwrap();
    assert_eq!(all.value.result, PregValue::Int(2));
    assert_eq!(matches(&all).len(), 1);
    let all = pcre::preg_match_all(b"/a/", b"aa", pcre::PREG_SET_ORDER, 0).unwrap();
    assert_eq!(matches(&all).len(), 2);
}

#[test]
fn preg_offsets_and_utf8_match_php() {
    // A `/u` pattern checks an invalid subject: PREG_BAD_UTF8_ERROR (4).
    let p = pm(b"/./u", b"\xff", 0, 0);
    assert_eq!(p.value.result, PregValue::Bool(false));
    assert_eq!(p.error.code(), 4);
    // At the very end of the subject PHP skips the check and matches "".
    let p = pm(b"/x*/u", b"\xff", 0, 1);
    assert_eq!(p.value.result, PregValue::Int(1));
    assert_eq!(text(&matches(&p).get(&pcre::Key::Int(0)).unwrap()), b"");
    // Before the end it checks, and fails.
    let p = pm(b"/./u", b"a\xff", 0, 1);
    assert_eq!(p.error.code(), 4);
    // Offsets: negative counts from the end; past the length is an internal
    // error (1) and `false`.
    let p = pm(b"/a/", b"aa", 0, -1);
    assert_eq!(p.value.result, PregValue::Int(1));
    let p = pm(b"/a/", b"aa", 0, 3);
    assert_eq!(p.value.result, PregValue::Bool(false));
    assert_eq!(p.error.code(), 1);
    // An integer overflow offset is a ValueError.
    let e = pcre::preg_match(b"/a/", b"a", 0, i64::MIN).unwrap_err();
    assert_eq!(e.php_class(), "ValueError");
    // An invalid `$flags` is a ValueError naming the argument.
    let e = pcre::preg_match(b"/a/", b"a", 999, 0).unwrap_err();
    assert_eq!(e.php_class(), "ValueError");
    assert_eq!(e.to_string(), "preg_match(): Argument #4 ($flags) must be a PREG_* constant");
}

#[test]
fn preg_replace_and_split_match_php() {
    // Replacement templates: `$n`, `${n}`, `\n`, `$0`, an escaped backslash
    // and a lone `$`.
    let r = pcre::preg_replace(
        &StrOrArray::Str(b"/(a)(b)/"),
        &StrOrArray::Str(b"[$0]|$1|${2}|\\1|\\\\|$"),
        &StrOrArray::Str(b"ab"),
        -1,
    )
    .unwrap();
    assert_eq!(r.value.result, PregValue::Str(b"[ab]|a|b|a|\\|$".to_vec()));
    assert_eq!(r.value.count, 1);
    // A limit bounds the replacements; the count is the number done.
    let r = pcre::preg_replace(&StrOrArray::Str(b"/a/"), &StrOrArray::Str(b"X"), &StrOrArray::Str(b"aaaa"), 2).unwrap();
    assert_eq!(r.value.result, PregValue::Str(b"XXaa".to_vec()));
    assert_eq!(r.value.count, 2);
    // A pattern array is applied in order, each to the previous result.
    let r = pcre::preg_replace(
        &StrOrArray::Array(vec![(pcre::Key::Int(0), b"/a/".to_vec()), (pcre::Key::Int(1), b"/b/".to_vec())]),
        &StrOrArray::Str(b"X"),
        &StrOrArray::Str(b"ab"),
        -1,
    )
    .unwrap();
    assert_eq!(r.value.result, PregValue::Str(b"XX".to_vec()));
    // An array of replacements is walked in iteration order (not by key):
    // PHP takes the first value for the first pattern, whatever its key.
    let r = pcre::preg_replace(
        &StrOrArray::Array(vec![(pcre::Key::Int(0), b"/a/".to_vec()), (pcre::Key::Int(1), b"/b/".to_vec())]),
        &StrOrArray::Array(vec![(pcre::Key::Str(b"k".to_vec()), b"X".to_vec()), (pcre::Key::Int(0), b"Y".to_vec())]),
        &StrOrArray::Str(b"ab"),
        -1,
    )
    .unwrap();
    assert_eq!(r.value.result, PregValue::Str(b"XY".to_vec()));
    // preg_split: limit, NO_EMPTY, DELIM_CAPTURE, OFFSET_CAPTURE.
    let split =
        |pattern: &[u8], subject: &[u8], limit: i64, flags: i64| match pcre::preg_split(pattern, subject, limit, flags)
            .value
        {
            PregValue::Array(a) => a.entries().iter().map(|(_, v)| v.clone()).collect::<Vec<_>>(),
            other => panic!("{other:?}"),
        };
    assert_eq!(
        split(b"/,/", b"a,b,c", -1, 0),
        vec![PregValue::Str(b"a".to_vec()), PregValue::Str(b"b".to_vec()), PregValue::Str(b"c".to_vec())]
    );
    assert_eq!(split(b"/,/", b"a,b,c", 2, 0), vec![PregValue::Str(b"a".to_vec()), PregValue::Str(b"b,c".to_vec())]);
    assert_eq!(split(b"/,/", b",a,", -1, pcre::PREG_SPLIT_NO_EMPTY), vec![PregValue::Str(b"a".to_vec())]);
    assert_eq!(
        split(b"/(,)/", b"a,b", -1, pcre::PREG_SPLIT_DELIM_CAPTURE),
        vec![PregValue::Str(b"a".to_vec()), PregValue::Str(b",".to_vec()), PregValue::Str(b"b".to_vec())]
    );
    let p = pcre::preg_split(b"/,/", b"a,b", -1, pcre::PREG_SPLIT_OFFSET_CAPTURE).value;
    let PregValue::Array(a) = p else { panic!() };
    let PregValue::Array(pair) = a.get(&pcre::Key::Int(1)).unwrap() else { panic!() };
    assert_eq!(pair.get(&pcre::Key::Int(1)).unwrap().clone(), PregValue::Int(2));
}

#[test]
fn preg_quote_matches_php() {
    // The punctuation set PHP escapes, NUL as `\000`, plus the delimiter.
    assert_eq!(pcre::preg_quote(b"a.b*c/\0", Some(b"/")), b"a\\.b\\*c\\/\\000".to_vec());
    assert_eq!(pcre::preg_quote(b"a-b#c!d", Some(b"/")), b"a\\-b\\#c\\!d".to_vec());
    assert_eq!(pcre::preg_quote(b"a.b", None), b"a\\.b".to_vec());
    // Only the first byte of the delimiter is quoted.
    assert_eq!(pcre::preg_quote(b"ab", Some(b"ab")), b"\\ab".to_vec());
    assert_eq!(pcre::preg_quote(b"", Some(b"/")), b"".to_vec());
}

// ---------------------------------------------------------------------------
// filter_var
// ---------------------------------------------------------------------------

fn fv(value: FilterValue, filter: i64, options: FilterOptions) -> Result<FilterValue, filter::Error> {
    filter::filter_var(&value, filter, &options).map(|r| r.value)
}

fn fs(x: &str) -> FilterValue {
    FilterValue::Str(x.as_bytes().to_vec())
}

#[test]
fn filter_validators_match_php() {
    let flags = FilterOptions::Flags(filter::FILTER_FLAG_NONE);
    assert_eq!(
        fv(FilterValue::Str(b"123".to_vec()), filter::FILTER_VALIDATE_INT, flags.clone()),
        Ok(FilterValue::Int(123))
    );
    // Octal and hex are opt-in: "0123" is not a plain decimal int.
    assert_eq!(fv(fs("0123"), filter::FILTER_VALIDATE_INT, flags.clone()), Ok(FilterValue::Bool(false)));
    assert_eq!(
        fv(fs("0123"), filter::FILTER_VALIDATE_INT, FilterOptions::Flags(filter::FILTER_FLAG_ALLOW_OCTAL)),
        Ok(FilterValue::Int(83))
    );
    assert_eq!(fv(fs("0x1A"), filter::FILTER_VALIDATE_INT, flags.clone()), Ok(FilterValue::Bool(false)));
    assert_eq!(
        fv(fs("0x1A"), filter::FILTER_VALIDATE_INT, FilterOptions::Flags(filter::FILTER_FLAG_ALLOW_HEX)),
        Ok(FilterValue::Int(26))
    );
    // A range makes out-of-range values fail; NULL_ON_FAILURE changes false
    // to null; "default" replaces a failure.
    // Ranges live under the "options" entry, as `filter_var` reads them.
    let range = FilterOptions::Array(vec![(
        pcre::Key::Str(b"options".to_vec()),
        FilterValue::Array(vec![
            (pcre::Key::Str(b"min_range".to_vec()), FilterValue::Int(10)),
            (pcre::Key::Str(b"max_range".to_vec()), FilterValue::Int(20)),
        ]),
    )]);
    assert_eq!(fv(fs("5"), filter::FILTER_VALIDATE_INT, range.clone()), Ok(FilterValue::Bool(false)));
    assert_eq!(fv(fs("15"), filter::FILTER_VALIDATE_INT, range), Ok(FilterValue::Int(15)));
    let null_on_failure = FilterOptions::Array(vec![(
        pcre::Key::Str(b"flags".to_vec()),
        FilterValue::Int(filter::FILTER_NULL_ON_FAILURE),
    )]);
    assert_eq!(fv(fs("x"), filter::FILTER_VALIDATE_INT, null_on_failure), Ok(FilterValue::Null));
    let default = FilterOptions::Array(vec![(
        pcre::Key::Str(b"options".to_vec()),
        FilterValue::Array(vec![(pcre::Key::Str(b"default".to_vec()), fs("d"))]),
    )]);
    assert_eq!(fv(fs("x"), filter::FILTER_VALIDATE_INT, default), Ok(FilterValue::Str(b"d".to_vec())));
    // Floats.
    assert_eq!(fv(fs("12.5"), filter::FILTER_VALIDATE_FLOAT, flags.clone()), Ok(FilterValue::Float(12.5)));
    assert_eq!(
        fv(fs("1,234.5"), filter::FILTER_VALIDATE_FLOAT, FilterOptions::Flags(filter::FILTER_FLAG_ALLOW_THOUSAND)),
        Ok(FilterValue::Float(1234.5))
    );
    // Booleans: true/yes/on and false/no/off/0 are accepted.
    for yes in ["true", "yes", "on", "1"] {
        assert_eq!(fv(fs(yes), filter::FILTER_VALIDATE_BOOL, flags.clone()), Ok(FilterValue::Bool(true)));
    }
    for no in ["false", "no", "off", "0"] {
        assert_eq!(fv(fs(no), filter::FILTER_VALIDATE_BOOL, flags.clone()), Ok(FilterValue::Bool(false)));
    }
    // IP, with family flags.
    assert_eq!(fv(fs("127.0.0.1"), filter::FILTER_VALIDATE_IP, flags.clone()), Ok(fs("127.0.0.1")));
    assert_eq!(fv(fs("::1"), filter::FILTER_VALIDATE_IP, flags.clone()), Ok(fs("::1")));
    assert_eq!(
        fv(fs("127.0.0.1"), filter::FILTER_VALIDATE_IP, FilterOptions::Flags(filter::FILTER_FLAG_IPV6)),
        Ok(FilterValue::Bool(false))
    );
    // URL and domain: "example.com" is not a URL.
    assert_eq!(
        fv(fs("http://example.com/x"), filter::FILTER_VALIDATE_URL, flags.clone()),
        Ok(fs("http://example.com/x"))
    );
    assert_eq!(fv(fs("example.com"), filter::FILTER_VALIDATE_URL, flags.clone()), Ok(FilterValue::Bool(false)));
    assert_eq!(fv(fs("example.com"), filter::FILTER_VALIDATE_DOMAIN, flags.clone()), Ok(fs("example.com")));
    // Email and MAC.
    assert_eq!(fv(fs("a@b.com"), filter::FILTER_VALIDATE_EMAIL, flags.clone()), Ok(fs("a@b.com")));
    assert_eq!(fv(fs("a b@c.com"), filter::FILTER_VALIDATE_EMAIL, flags.clone()), Ok(FilterValue::Bool(false)));
    assert_eq!(fv(fs("01:23:45:67:89:ab"), filter::FILTER_VALIDATE_MAC, flags), Ok(fs("01:23:45:67:89:ab")));
}

#[test]
fn filter_sanitizers_match_php() {
    let flags = FilterOptions::Flags(filter::FILTER_FLAG_NONE);
    // SPECIAL_CHARS encodes quotes, tags and ampersands as entities.
    assert_eq!(
        fv(fs("<b>hi</b>"), filter::FILTER_SANITIZE_SPECIAL_CHARS, flags.clone()),
        Ok(fs("&#60;b&#62;hi&#60;/b&#62;"))
    );
    // FULL_SPECIAL_CHARS is htmlentities(): accents are named too.
    assert_eq!(fv(fs("é"), filter::FILTER_SANITIZE_FULL_SPECIAL_CHARS, flags.clone()), Ok(fs("&eacute;")));
    assert_eq!(fv(fs("ab<>"), filter::FILTER_SANITIZE_FULL_SPECIAL_CHARS, flags.clone()), Ok(fs("ab&lt;&gt;")));
    // ENCODED is urlencode() over bytes.
    assert_eq!(fv(fs("a b"), filter::FILTER_SANITIZE_ENCODED, flags.clone()), Ok(fs("a%20b")));
    assert_eq!(fv(fs("é"), filter::FILTER_SANITIZE_ENCODED, flags.clone()), Ok(fs("%C3%A9")));
    // Every byte outside [A-Za-z0-9-._] is encoded, 0xFF included (PHP
    // 8.5.6-8.5.9 left 0xFF as it was: an uninitialised table entry).
    assert_eq!(fv(FilterValue::Str(vec![0xff]), filter::FILTER_SANITIZE_ENCODED, flags.clone()), Ok(fs("%FF")));
    // EMAIL and URL keep their allowed character sets.
    assert_eq!(fv(fs("(a) b"), filter::FILTER_SANITIZE_EMAIL, flags.clone()), Ok(fs("ab")));
    assert_eq!(fv(fs("a b/c"), filter::FILTER_SANITIZE_URL, flags.clone()), Ok(fs("ab/c")));
    // NUMBER_FLOAT keeps the fraction only with the flag.
    assert_eq!(fv(fs("-1.5x2"), filter::FILTER_SANITIZE_NUMBER_FLOAT, flags.clone()), Ok(fs("-152")));
    assert_eq!(
        fv(
            fs("-1.5x2"),
            filter::FILTER_SANITIZE_NUMBER_FLOAT,
            FilterOptions::Flags(filter::FILTER_FLAG_ALLOW_FRACTION)
        ),
        Ok(fs("-1.52"))
    );
    // STRING strips tags and NUL bytes; UNSAFE_RAW with STRIP_LOW does not.
    assert_eq!(fv(fs("a\0b"), filter::FILTER_SANITIZE_STRING, flags.clone()), Ok(fs("ab")));
    assert_eq!(
        fv(fs("a\0b"), filter::FILTER_UNSAFE_RAW, FilterOptions::Flags(filter::FILTER_FLAG_STRIP_LOW)),
        Ok(fs("ab"))
    );
    assert_eq!(fv(fs("<b>x</b>"), filter::FILTER_UNSAFE_RAW, flags), Ok(fs("<b>x</b>")));
    // `FILTER_THROW_ON_FAILURE` (PHP 8.5) throws `Filter\FilterFailedException`
    // with PHP's messages instead of returning false.
    let thrown = |v: FilterValue, flags: i64| match filter::filter_var(
        &v,
        filter::FILTER_VALIDATE_INT,
        &FilterOptions::Flags(flags),
    ) {
        Err(e) => (e.php_class(), String::from_utf8_lossy(e.message()).into_owned()),
        Ok(r) => panic!("no exception: {r:?}"),
    };
    assert_eq!(
        thrown(fs("x"), filter::FILTER_THROW_ON_FAILURE),
        ("Filter\\FilterFailedException", "filter validation failed: filter int not satisfied by 'x'".to_string())
    );
    assert_eq!(
        thrown(FilterValue::Array(vec![]), filter::FILTER_THROW_ON_FAILURE).1,
        "filter validation failed: not a scalar value (got an array)"
    );
    assert_eq!(
        thrown(FilterValue::Object, filter::FILTER_THROW_ON_FAILURE).1,
        "filter validation failed: object of type stdClass has no __toString() method"
    );
    let e = filter::filter_var(
        &fs("x"),
        filter::FILTER_VALIDATE_INT,
        &FilterOptions::Flags(filter::FILTER_THROW_ON_FAILURE | filter::FILTER_NULL_ON_FAILURE),
    )
    .unwrap_err();
    assert_eq!(e.php_class(), "ValueError");
    assert_eq!(
        String::from_utf8_lossy(e.message()),
        "filter_var(): Argument #3 ($options) cannot use both FILTER_NULL_ON_FAILURE and FILTER_THROW_ON_FAILURE"
    );
    // An unknown filter ID is a warning and false.
    let out = filter::filter_var(&fs("x"), 9999, &FilterOptions::Flags(0)).unwrap();
    assert_eq!(out.value, FilterValue::Bool(false));
    assert_eq!(out.warning.unwrap(), b"filter_var(): Unknown filter with ID 9999".to_vec());
}
