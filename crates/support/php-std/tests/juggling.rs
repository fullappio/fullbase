//! Regressions for PHP 8.5 value semantics: type juggling, comparison,
//! numeric strings, sorting and the numeric/format functions.
//!
//! Expected values were produced by PHP 8.5.11 (`php -r`, with
//! `precision=-1` and `serialize_precision=-1`, as Appwrite's `php.ini`
//! sets them). Each block names the PHP expression it pins.

use php_std::format::{self, Arg, RoundingMode};
use php_std::sort::{self, SortFlags};
use php_std::types::{Array, ArrayKey, KeyRef, Str, Value};
use php_std::value::{self, Number};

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

fn map(pairs: Vec<(ArrayKey, V)>) -> V {
    // The next free index, as PHP tracks it (max integer key + 1).
    let next = pairs
        .iter()
        .filter_map(|(k, _)| match k {
            ArrayKey::Int(i) => Some(*i + 1),
            ArrayKey::Str(_) => None,
        })
        .max();
    V::Array(Array::from_entries(pairs, next))
}

fn array_of(v: V) -> Array {
    match v {
        V::Array(a) => a,
        other => panic!("not an array: {other:?}"),
    }
}

fn keys(a: &Array) -> Vec<ArrayKey> {
    a.keys().map(KeyRef::to_owned).collect()
}

fn values(a: &Array) -> Vec<V> {
    a.values().cloned().collect()
}

// ---------------------------------------------------------------------------
// `==` and `<=>` (`zend_compare`)
// ---------------------------------------------------------------------------

#[test]
fn loose_comparison_matches_php() {
    // `null == false`, `null == 0`, `null == ""`, `null == []`: truthiness.
    assert!(V::Null.loose_eq(&V::Bool(false)));
    assert!(V::Null.loose_eq(&V::Int(0)));
    assert!(V::Null.loose_eq(&s("")));
    assert!(V::Null.loose_eq(&arr(vec![])));
    // `null == "0"` is a string comparison: "" vs "0" is false.
    assert!(!V::Null.loose_eq(&s("0")));
    assert_eq!(V::Null.compare(&s("0")), -1);
    // `false == ""`, `false == "0"`, `false == []` (bool comparison).
    assert!(V::Bool(false).loose_eq(&s("")));
    assert!(V::Bool(false).loose_eq(&s("0")));
    assert!(V::Bool(false).loose_eq(&arr(vec![])));
    // Two numeric strings compare as numbers; a non-numeric string against a
    // number compares as a string.
    assert!(s("0").loose_eq(&V::Int(0)));
    assert!(!s("abc").loose_eq(&V::Int(0)));
    assert_eq!(s("abc").compare(&V::Int(0)), 1);
    assert!(s("1e3").loose_eq(&s("1000")));
    assert!(s(" 1").loose_eq(&V::Int(1)));
    assert!(!s("1.5abc").loose_eq(&V::Float(1.5)));
    // Both integers overflowed to the same side of the double range: string
    // comparison decides, so they are not equal.
    assert!(!s("9223372036854775808").loose_eq(&s("9223372036854775809")));
    // `PHP_INT_MIN == "-9223372036854775808"`.
    assert!(V::Int(i64::MIN).loose_eq(&s("-9223372036854775808")));
    // `0.0 == "0"`.
    assert!(V::Float(0.0).loose_eq(&s("0")));
    // NaN is never equal, and `<=>` reports it greater.
    assert!(!V::Float(f64::NAN).loose_eq(&V::Float(f64::NAN)));
    assert_eq!(V::Float(f64::NAN).compare(&V::Float(f64::NAN)), 1);
    assert_eq!(V::Float(f64::NAN).compare(&V::Int(1)), 1);
    assert_eq!(V::Int(1).compare(&V::Float(f64::NAN)), 1);
    // An array is greater than any scalar; scalars are uncomparable with it.
    assert!(!arr(vec![V::Int(1)]).loose_eq(&V::Int(1)));
    assert_eq!(arr(vec![V::Int(1)]).compare(&V::Int(1)), 1);
    assert_eq!(V::Int(1).compare(&arr(vec![V::Int(1)])), -1);
    // Arrays compare by size, then by key and value.
    assert_eq!(arr(vec![V::Int(1), V::Int(2)]).compare(&arr(vec![V::Int(1)])), 1);
    assert!(arr(vec![V::Int(1), V::Int(2)]).loose_eq(&arr(vec![V::Int(1), V::Float(2.0)])));
    assert_eq!(map(vec![(ArrayKey::from("a"), V::Int(1))]).compare(&map(vec![(ArrayKey::from("b"), V::Int(1))])), 1);
    // `stdClass` compares its properties; against a number it is 1, against
    // an array it is greater.
    assert!(obj(vec![]).loose_eq(&V::Int(1)));
    assert!(!obj(vec![]).loose_eq(&arr(vec![])));
    assert_eq!(obj(vec![]).compare(&arr(vec![])), 1);
    assert!(obj(vec![("a", V::Int(1))]).loose_eq(&obj(vec![("a", V::Int(1))])));
    assert!(!obj(vec![("a", V::Int(1))]).loose_eq(&obj(vec![("a", V::Int(2))])));
    assert_eq!(obj(vec![("a", V::Int(1))]).compare(&obj(vec![("a", V::Int(2))])), -1);
    // `===` is type-strict (float 1.0 is not int 1); arrays need identical
    // order and values. Objects are never identical here: a `Value` has no
    // object identity (the module documents this one deviation).
    assert!(!V::Int(1).strict_eq(&V::Float(1.0)));
    assert!(!s("1").strict_eq(&V::Int(1)));
    assert!(arr(vec![V::Int(1), s("a")]).strict_eq(&arr(vec![V::Int(1), s("a")])));
    assert!(
        !map(vec![(ArrayKey::from("a"), V::Int(1)), (ArrayKey::from("b"), V::Int(2))])
            .strict_eq(&map(vec![(ArrayKey::from("b"), V::Int(2)), (ArrayKey::from("a"), V::Int(1)),]))
    );
    assert!(
        map(vec![(ArrayKey::from("a"), V::Int(1)), (ArrayKey::from("b"), V::Int(2))])
            .loose_eq(&map(vec![(ArrayKey::from("b"), V::Int(2)), (ArrayKey::from("a"), V::Int(1)),]))
    );
}

#[test]
fn truthiness_and_casts_match_php() {
    // `(bool)`: only "" and "0" are false among strings; "0.0" and "00" are true.
    assert!(!s("0").truthy());
    assert!(!s("").truthy());
    assert!(s("0.0").truthy());
    assert!(s("00").truthy());
    assert!(!arr(vec![]).truthy());
    assert!(arr(vec![V::Int(0)]).truthy());
    assert!(obj(vec![]).truthy());
    assert!(!V::Float(f64::NAN).truthy() == false); // NaN is truthy
    assert!(V::Float(f64::NAN).truthy());
    // `(string)` of floats uses `precision = -1` (shortest round trip).
    assert_eq!(V::Float(1.0).to_php_string().unwrap(), *"1");
    assert_eq!(V::Float(1e25).to_php_string().unwrap(), *"1.0E+25");
    assert_eq!(V::Float(1e-5).to_php_string().unwrap(), *"1.0E-5");
    assert_eq!(V::Float(-0.0).to_php_string().unwrap(), *"-0");
    assert_eq!(V::Float(0.1 + 0.2).to_php_string().unwrap(), *"0.30000000000000004");
    assert_eq!(arr(vec![V::Int(1)]).to_php_string().unwrap(), *"Array");
    assert_eq!(obj(vec![]).to_php_string().unwrap_err().class, "Error");
    // `(float)` of a string takes its leading number; arrays are 0 or 1.
    assert_eq!(s(" 1.5x").to_double(), 1.5);
    assert_eq!(V::Float(f64::NAN).to_double().is_nan(), true);
    assert_eq!(arr(vec![]).to_double(), 0.0);
    assert_eq!(arr(vec![V::Int(0)]).to_double(), 1.0);
    assert_eq!(V::Int(i64::MAX).to_double(), i64::MAX as f64);
}

// ---------------------------------------------------------------------------
// Numeric strings (`is_numeric_string_ex`)
// ---------------------------------------------------------------------------

#[test]
fn numeric_strings_match_php() {
    // is_numeric() and `+ 0` agree on these: whitespace, signs, decimals,
    // exponents; no hex, binary, underscores or "Infinity".
    for ok in ["0", "-0", "+0", " 0", "0 ", "\n0\t", " 1e3 ", "1e+3", "1e-3", "  -12.5e2  ", ".5", "5."] {
        assert!(value::numeric_bytes_ex(ok.as_bytes()).is_some(), "{ok:?} is numeric");
    }
    for bad in ["", "1e", ".", "0x1A", "0b1", "1_000", "Infinity", "NAN", "1e+", "--1", "1.2.3"] {
        assert!(value::numeric_bytes_ex(bad.as_bytes()).is_none(), "{bad:?} is not numeric");
    }
    assert_eq!(value::numeric_str("0"), Some(Number::Int(0)));
    assert_eq!(value::numeric_str("-0"), Some(Number::Int(0)));
    assert_eq!(value::numeric_str(" 1e3 "), Some(Number::Float(1000.0)));
    assert_eq!(value::numeric_str(".5"), Some(Number::Float(0.5)));
    assert_eq!(value::numeric_str("5."), Some(Number::Float(5.0)));
    assert_eq!(value::numeric_str("1e-3"), Some(Number::Float(0.001)));
    // Integers that fit; `PHP_INT_MIN` is exactly "-9223372036854775808".
    assert_eq!(value::numeric_str("9223372036854775807"), Some(Number::Int(i64::MAX)));
    assert_eq!(value::numeric_bytes_ex(b"-9223372036854775808"), Some((Number::Int(i64::MIN), 0)));
    // An integer-looking string past the range becomes a float; the overflow
    // direction is -1 below `PHP_INT_MIN`, 1 above `PHP_INT_MAX`.
    let (n, oflow) = value::numeric_bytes_ex(b"9223372036854775808").unwrap();
    assert_eq!((n, oflow), (Number::Float(9223372036854775808.0), 1));
    assert_eq!(value::numeric_bytes_ex(b"-9223372036854775809"), Some((Number::Float(-9223372036854775809.0), -1)));
    // The engine's overflow check includes trailing whitespace in the
    // `strcmp`, so `PHP_INT_MIN` followed by a space becomes a float.
    assert_eq!(value::numeric_bytes_ex(b"-9223372036854775808 "), Some((Number::Float(-9223372036854775808.0), -1)));
}

// ---------------------------------------------------------------------------
// sort, ksort, array_unique, array_diff, array_intersect, in_array
// ---------------------------------------------------------------------------

fn mixed() -> Array {
    array_of(arr(vec![
        V::Int(10),
        s("9"),
        V::Float(1.5),
        V::Null,
        s(""),
        s(" 1"),
        s("1 "),
        s("-1"),
        s("abc"),
        V::Bool(true),
        V::Bool(false),
        arr(vec![]),
        arr(vec![V::Int(0)]),
    ]))
}

fn sorted(a: &Array, flags: SortFlags) -> Vec<V> {
    let mut a = a.clone();
    sort::sort(&mut a, flags).unwrap();
    values(&a)
}

#[test]
fn sort_matches_php() {
    // `sort($a)` with the seven `SORT_*` flag sets PHP accepts.
    assert_eq!(
        sorted(&mixed(), SortFlags::Regular),
        vec![
            V::Null,
            s(""),
            V::Bool(false),
            s("-1"),
            s(" 1"),
            s("1 "),
            V::Float(1.5),
            s("9"),
            V::Int(10),
            s("abc"),
            arr(vec![]),
            V::Bool(true),
            arr(vec![V::Int(0)]),
        ]
    );
    assert_eq!(
        sorted(&mixed(), SortFlags::Numeric),
        vec![
            s("-1"),
            V::Null,
            s(""),
            s("abc"),
            V::Bool(false),
            arr(vec![]),
            s(" 1"),
            s("1 "),
            V::Bool(true),
            arr(vec![V::Int(0)]),
            V::Float(1.5),
            s("9"),
            V::Int(10),
        ]
    );
    // `SORT_STRING`: byte order of the string forms.
    assert_eq!(
        sorted(&mixed(), SortFlags::String),
        vec![
            V::Null,
            s(""),
            V::Bool(false),
            s(" 1"),
            s("-1"),
            V::Bool(true),
            s("1 "),
            V::Float(1.5),
            V::Int(10),
            s("9"),
            arr(vec![]),
            arr(vec![V::Int(0)]),
            s("abc"),
        ]
    );
    // `SORT_NATURAL`
    assert_eq!(
        sorted(&mixed(), SortFlags::Natural),
        vec![
            V::Null,
            s(""),
            V::Bool(false),
            s("-1"),
            s(" 1"),
            V::Bool(true),
            s("1 "),
            V::Float(1.5),
            s("9"),
            V::Int(10),
            arr(vec![]),
            arr(vec![V::Int(0)]),
            s("abc"),
        ]
    );
    // `SORT_NATURAL | SORT_FLAG_CASE`
    let images = array_of(arr(vec![s("img12"), s("img10"), s("IMG2"), s("img1")]));
    assert_eq!(sorted(&images, SortFlags::Natural), vec![s("IMG2"), s("img1"), s("img10"), s("img12")]);
    assert_eq!(sorted(&images, SortFlags::NaturalFoldCase), vec![s("img1"), s("IMG2"), s("img10"), s("img12")]);
    // `SORT_REGULAR` on numeric-looking strings and numbers: the stable sort
    // keeps " 3" before "3 " even though they compare equal.
    let numbers = array_of(arr(vec![V::Int(3), s("3"), V::Float(3.0), s("3.0"), s("03"), s(" 3"), s("3 "), s("0x3")]));
    assert_eq!(
        sorted(&numbers, SortFlags::Regular),
        vec![V::Int(3), s("3"), V::Float(3.0), s("3.0"), s("03"), s(" 3"), s("0x3"), s("3 ")]
    );
    assert_eq!(
        sorted(&numbers, SortFlags::Numeric),
        vec![s("0x3"), V::Int(3), s("3"), V::Float(3.0), s("3.0"), s("03"), s(" 3"), s("3 ")]
    );
    assert_eq!(
        sorted(&numbers, SortFlags::String),
        vec![s(" 3"), s("03"), s("0x3"), V::Int(3), s("3"), V::Float(3.0), s("3 "), s("3.0")]
    );
    // `strcoll` (the C locale) stops at a NUL byte: "a\0b" and "a" tie, and
    // the stable sort keeps their original order.
    let nul = array_of(arr(vec![s("a\0b"), s("a"), s("ab")]));
    assert_eq!(sorted(&nul, SortFlags::Locale), vec![s("a\0b"), s("a"), s("ab")]);
    assert_eq!(sorted(&nul, SortFlags::String), vec![s("a"), s("a\0b"), s("ab")]);
}

#[test]
fn ksort_matches_php() {
    let keys_of = |flags: SortFlags| {
        let mut a = array_of(map(vec![
            (ArrayKey::from("b"), V::Int(1)),
            (ArrayKey::from("a"), V::Int(1)),
            (ArrayKey::from(10i64), V::Int(1)),
            (ArrayKey::from(9i64), V::Int(1)),
            (ArrayKey::from("x"), V::Int(1)),
            (ArrayKey::from("X"), V::Int(1)),
            (ArrayKey::from(-5i64), V::Int(1)),
            (ArrayKey::from(" 7"), V::Int(1)),
        ]));
        sort::ksort(&mut a, flags);
        keys(&a)
    };
    assert_eq!(
        keys_of(SortFlags::Regular),
        vec![
            ArrayKey::Int(-5),
            ArrayKey::from(" 7"),
            ArrayKey::Int(9),
            ArrayKey::Int(10),
            ArrayKey::from("X"),
            ArrayKey::from("a"),
            ArrayKey::from("b"),
            ArrayKey::from("x"),
        ]
    );
    assert_eq!(
        keys_of(SortFlags::String),
        vec![
            ArrayKey::from(" 7"),
            ArrayKey::Int(-5),
            ArrayKey::Int(10),
            ArrayKey::Int(9),
            ArrayKey::from("X"),
            ArrayKey::from("a"),
            ArrayKey::from("b"),
            ArrayKey::from("x"),
        ]
    );
    // `SORT_NUMERIC` compares " 7" and -5 as numbers; "x" and "X" are 0.
    assert_eq!(
        keys_of(SortFlags::Numeric),
        vec![
            ArrayKey::Int(-5),
            ArrayKey::from("b"),
            ArrayKey::from("a"),
            ArrayKey::from("x"),
            ArrayKey::from("X"),
            ArrayKey::from(" 7"),
            ArrayKey::Int(9),
            ArrayKey::Int(10),
        ]
    );
}

#[test]
fn reverse_and_associative_sorts_match_php() {
    // `rsort` renumbers, in reverse; `asort`/`arsort` keep keys and break
    // ties by the original position.
    let mut a = array_of(arr(vec![V::Int(3), V::Int(1), V::Int(2)]));
    sort::rsort(&mut a, SortFlags::Regular).unwrap();
    assert_eq!(values(&a), vec![V::Int(3), V::Int(2), V::Int(1)]);
    let pairs = || {
        map(vec![(ArrayKey::from("b"), V::Int(2)), (ArrayKey::from("a"), V::Int(2)), (ArrayKey::from("c"), V::Int(1))])
    };
    let mut a = array_of(pairs());
    sort::asort(&mut a, SortFlags::Regular).unwrap();
    assert_eq!(keys(&a), vec![ArrayKey::from("c"), ArrayKey::from("b"), ArrayKey::from("a")]);
    let mut a = array_of(pairs());
    sort::arsort(&mut a, SortFlags::Regular).unwrap();
    assert_eq!(keys(&a), vec![ArrayKey::from("b"), ArrayKey::from("a"), ArrayKey::from("c")]);
    // `krsort`.
    let mut a = array_of(map(vec![
        (ArrayKey::from("b"), V::Int(1)),
        (ArrayKey::from("a"), V::Int(2)),
        (ArrayKey::Int(10), V::Int(3)),
        (ArrayKey::Int(9), V::Int(4)),
    ]));
    sort::krsort(&mut a, SortFlags::Regular);
    assert_eq!(keys(&a), vec![ArrayKey::from("b"), ArrayKey::from("a"), ArrayKey::Int(10), ArrayKey::Int(9)]);
    // `natsort` / `natcasesort` are `asort` with the natural flags.
    let images = || array_of(arr(vec![s("img12"), s("img10"), s("IMG2"), s("img1")]));
    let mut a = images();
    sort::natsort(&mut a).unwrap();
    assert_eq!(keys(&a), vec![ArrayKey::Int(2), ArrayKey::Int(3), ArrayKey::Int(1), ArrayKey::Int(0)]);
    let mut a = images();
    sort::natcasesort(&mut a).unwrap();
    assert_eq!(keys(&a), vec![ArrayKey::Int(3), ArrayKey::Int(2), ArrayKey::Int(1), ArrayKey::Int(0)]);
    // `arsort` of the mixed array (regular comparison): the stable reverse
    // order is not simply the reverse of the ascending order.
    let mut a = mixed();
    sort::arsort(&mut a, SortFlags::Regular).unwrap();
    assert_eq!(
        keys(&a),
        vec![8, 0, 1, 2, 5, 6, 7, 9, 12, 3, 4, 10, 11].into_iter().map(ArrayKey::Int).collect::<Vec<_>>()
    );
}

#[test]
fn set_functions_match_php() {
    // `array_unique($a)` keeps the first of each group of equal values. With
    // `SORT_STRING` "" / false / "Array" collapse; with `SORT_REGULAR`
    // "" / "1 " / false / [0] collapse into the equivalent values.
    let a = array_of(arr(vec![
        s("a"),
        s("1"),
        V::Int(1),
        V::Float(1.0),
        s("b"),
        s("a"),
        s("0"),
        V::Null,
        s(""),
        V::Bool(false),
    ]));
    let unique = sort::array_unique(&a, SortFlags::String).unwrap();
    assert_eq!(
        keys(&unique),
        vec![ArrayKey::Int(0), ArrayKey::Int(1), ArrayKey::Int(4), ArrayKey::Int(6), ArrayKey::Int(7)]
    );
    assert_eq!(values(&unique), vec![s("a"), s("1"), s("b"), s("0"), V::Null]);
    let unique = sort::array_unique(&a, SortFlags::Regular).unwrap();
    assert_eq!(
        keys(&unique),
        vec![ArrayKey::Int(0), ArrayKey::Int(1), ArrayKey::Int(4), ArrayKey::Int(6), ArrayKey::Int(7)]
    );
    assert_eq!(values(&unique), vec![s("a"), s("1"), s("b"), s("0"), V::Null]);

    // The mixed array of `sort_matches_php`.
    let unique = sort::array_unique(&mixed(), SortFlags::Regular).unwrap();
    assert_eq!(keys(&unique), vec![0, 1, 2, 3, 5, 7, 8, 9, 11].into_iter().map(ArrayKey::Int).collect::<Vec<_>>());
    let unique = sort::array_unique(&mixed(), SortFlags::String).unwrap();
    assert_eq!(keys(&unique), vec![0, 1, 2, 3, 5, 6, 7, 8, 9, 11].into_iter().map(ArrayKey::Int).collect::<Vec<_>>());

    // `array_diff` and `array_intersect` compare string forms.
    let d = array_of(arr(vec![
        s("a"),
        s("1"),
        V::Int(1),
        V::Float(1.0),
        s("b"),
        s("a"),
        s("0"),
        V::Null,
        s(""),
        V::Bool(false),
        arr(vec![V::Int(1)]),
    ]));
    let other = array_of(arr(vec![s("1"), s("x"), V::Int(0)]));
    let diff = sort::array_diff(&d, &[&other]).unwrap();
    assert_eq!(values(&diff), vec![s("a"), s("b"), s("a"), V::Null, s(""), V::Bool(false), arr(vec![V::Int(1)])]);
    let inter = sort::array_intersect(&d, &[&other]).unwrap();
    assert_eq!(values(&inter), vec![s("1"), V::Int(1), V::Float(1.0), s("0")]);
    // `array_intersect($a)` returns the array itself: no value is converted.
    let inter = sort::array_intersect(&d, &[]).unwrap();
    assert_eq!(values(&inter), values(&d));

    // in_array / array_search.
    assert!(sort::in_array(&s("1e0"), &d, false));
    assert!(!sort::in_array(&s("1e0"), &d, true));
    assert!(sort::in_array(&s(" 1"), &d, false));
    let one = array_of(arr(vec![V::Int(1)]));
    assert_eq!(sort::array_search(&V::Int(1), &one, true), Some(KeyRef::Int(0)));
    assert_eq!(sort::array_search(&V::Int(2), &one, true), None);
}

#[test]
fn string_comparisons_used_by_sorts_match_php() {
    // strnatcmp / strnatcasecmp / strcasecmp / strcmp.
    assert_eq!(
        (
            sort::strnatcmp(b"img12", b"img10", false),
            sort::strnatcmp(b"img12", b"img10", true),
            sort::strcasecmp(b"img12", b"img10"),
            php_std::string::strcmp(b"img12", b"img10"),
        ),
        (1, 1, 2, 2)
    );
    // Leading zeros: "a1" > "a01".
    assert_eq!(sort::strnatcmp(b"a1", b"a01", false), 1);
    // A NUL byte ends both strings for `strcoll`, but not for `strnatcmp`.
    assert_eq!(sort::strnatcmp(b"a\0b", b"a", false), 1);
    // `strcasecmp` folds ASCII only; `strcmp` is byte order and returns the
    // difference at the first differing byte ("A" vs "a" is -32).
    assert_eq!(sort::strcasecmp(b"A", b"a"), 0);
    assert_eq!(php_std::string::strcmp(b"A", b"a"), -32);
    assert_eq!(php_std::string::strcmp(b"abc", b"abd"), -1);
    assert_eq!(php_std::string::strcmp(b"a", b"ab"), -1);
}

// ---------------------------------------------------------------------------
// number_format, round, sprintf, intval, floatval, float printing
// ---------------------------------------------------------------------------

#[test]
fn number_format_matches_php() {
    let nf = |n: Number, d: i64, a: &str, b: &str| {
        String::from_utf8(format::number_format(n, d, a.as_bytes(), b.as_bytes())).unwrap()
    };
    assert_eq!(nf(Number::Float(1234.5678), 2, ".", ","), "1,234.57");
    assert_eq!(nf(Number::Float(1234.5678), 2, ",", " "), "1 234,57");
    assert_eq!(nf(Number::Float(-1234.5678), 2, ".", ","), "-1,234.57");
    // Half away from zero, with `round`'s pre-rounding of the binary value.
    assert_eq!(nf(Number::Float(0.5), 0, ".", ","), "1");
    assert_eq!(nf(Number::Float(1.005), 2, ".", ","), "1.01");
    assert_eq!(nf(Number::Float(2.675), 2, ".", ","), "2.68");
    // Negative zero never prints a sign.
    assert_eq!(nf(Number::Float(-0.0), 2, ".", ","), "0.00");
    assert_eq!(nf(Number::Int(1000), 0, ".", ","), "1,000");
    assert_eq!(nf(Number::Float(999.999), 2, ".", ","), "1,000.00");
    // A float this large has no fractional digits left; PHP prints them as
    // zeros, group by group.
    assert_eq!(nf(Number::Float(1e25), 2, ".", ","), "10,000,000,000,000,000,905,969,664.00");
}

#[test]
fn round_matches_php() {
    let r = |n: f64, p: i64, m: RoundingMode| format::round(Number::Float(n), p, m);
    assert_eq!(r(2.5, 0, RoundingMode::HalfAwayFromZero), 3.0);
    assert_eq!(r(-2.5, 0, RoundingMode::HalfAwayFromZero), -3.0);
    assert_eq!(r(2.5, 0, RoundingMode::HalfTowardsZero), 2.0);
    assert_eq!(r(-2.5, 0, RoundingMode::HalfTowardsZero), -2.0);
    assert_eq!(r(2.5, 0, RoundingMode::HalfEven), 2.0);
    assert_eq!(r(3.5, 0, RoundingMode::HalfEven), 4.0);
    assert_eq!(r(2.5, 0, RoundingMode::HalfOdd), 3.0);
    assert_eq!(r(3.5, 0, RoundingMode::HalfOdd), 3.0);
    // The engine's pre-rounding makes 1.005 -> 1.01 and 1.45 -> 1.5.
    // (PHP 8.5.11's GH-22410 keeps an integral value rounded to 0 places as
    // it is; 8.5.6 to 8.5.10 rounded 2^52 up to 2^52 + 1 here.)
    assert_eq!(r(1.005, 2, RoundingMode::HalfAwayFromZero), 1.01);
    assert_eq!(r(1.45, 1, RoundingMode::HalfAwayFromZero), 1.5);
    // Integers with a non-negative precision are returned as they are.
    assert_eq!(format::round(Number::Int(7), 2, RoundingMode::HalfAwayFromZero), 7.0);
    // Negative precision rounds the integer digits.
    assert_eq!(r(1234.0, -2, RoundingMode::HalfAwayFromZero), 1200.0);
    assert_eq!(format::round(Number::Int(1234), -2, RoundingMode::HalfAwayFromZero), 1200.0);
}

#[test]
fn sprintf_matches_php() {
    let sp = |fmt: &str, args: &[Arg]| String::from_utf8(format::sprintf(fmt.as_bytes(), args).unwrap()).unwrap();
    assert_eq!(sp("%d", &[Arg::Int(42)]), "42");
    assert_eq!(sp("%05d", &[Arg::Int(42)]), "00042");
    assert_eq!(sp("%-5d|", &[Arg::Int(42)]), "42   |");
    assert_eq!(sp("%+d", &[Arg::Int(42)]), "+42");
    assert_eq!(sp("%u", &[Arg::Int(-1)]), "18446744073709551615");
    assert_eq!(sp("%x", &[Arg::Int(255)]), "ff");
    assert_eq!(sp("%b", &[Arg::Int(5)]), "101");
    assert_eq!(sp("%c", &[Arg::Int(65)]), "A");
    assert_eq!(sp("%s", &[Arg::Float(1.5)]), "1.5");
    assert_eq!(sp("%f", &[Arg::Float(1.5)]), "1.500000");
    assert_eq!(sp("%.2f", &[Arg::Float(1.005)]), "1.00");
    assert_eq!(sp("%e", &[Arg::Float(1234.5)]), "1.234500e+3");
    assert_eq!(sp("%g", &[Arg::Float(0.0001)]), "0.0001");
    assert_eq!(sp("%2$s %1$s", &[Arg::Str(b"a"), Arg::Str(b"b")]), "b a");
    assert_eq!(sp("%'#10s", &[Arg::Str(b"ab")]), "########ab");
    assert_eq!(sp("%.3s", &[Arg::Str(b"abcdef")]), "abc");
    assert_eq!(sp("%%", &[]), "%");
    // `%i` is not a PHP specifier: a ValueError naming it.
    let e = format::sprintf(b"%i", &[Arg::Int(1)]).unwrap_err();
    assert_eq!(e.php_class(), "ValueError");
    assert_eq!(e.message(), "Unknown format specifier \"i\"");
    // Too few arguments is an ArgumentCountError, counted like PHP.
    let e = format::sprintf(b"%d", &[]).unwrap_err();
    assert_eq!(e.php_class(), "ArgumentCountError");
    assert_eq!(e.message(), "2 arguments are required, 1 given");
}

#[test]
fn intval_and_floatval_match_php() {
    // Base 0 detects the 0x / 0b / 0 prefixes.
    assert_eq!(format::intval(Arg::Str(b"0x1A"), 0), 26);
    assert_eq!(format::intval(Arg::Str(b"0x1A"), 16), 26);
    assert_eq!(format::intval(Arg::Str(b"0123"), 0), 83);
    assert_eq!(format::intval(Arg::Str(b"0123"), 8), 83);
    assert_eq!(format::intval(Arg::Str(b"0b101"), 0), 5);
    assert_eq!(format::intval(Arg::Str(b"42abc"), 10), 42);
    assert_eq!(format::intval(Arg::Str(b" -12 "), 10), -12);
    assert_eq!(format::intval(Arg::Str(b"9223372036854775808"), 10), i64::MAX);
    assert_eq!(format::intval(Arg::Float(1.9), 10), 1);
    assert_eq!(format::intval(Arg::Float(-1.9), 10), -1);
    assert_eq!(format::intval(Arg::Float(f64::NAN), 10), 0);
    assert_eq!(format::intval(Arg::Null, 10), 0);
    assert_eq!(format::intval(Arg::Bool(true), 10), 1);
    assert_eq!(format::floatval(Arg::Str(b"1e3")), 1000.0);
    assert_eq!(format::floatval(Arg::Str(b"12abc")), 12.0);
    assert_eq!(format::floatval(Arg::Bool(true)), 1.0);
    assert_eq!(format::floatval(Arg::Null), 0.0);
}

#[test]
fn float_printing_matches_php() {
    // `(string)` (precision -1), `serialize`, `var_export` and json's
    // `serialize_precision = -1` each format the same double.
    use php_std::number::{serialize, to_string};
    assert_eq!(to_string(1.0), "1");
    assert_eq!(to_string(1e25), "1.0E+25");
    assert_eq!(to_string(1e-5), "1.0E-5");
    assert_eq!(to_string(-0.0), "-0");
    assert_eq!(to_string(0.1 + 0.2), "0.30000000000000004");
    assert_eq!(to_string(1690060720831323.3), "1690060720831323.2");
    assert_eq!(to_string(1e15), "1000000000000000");
    assert_eq!(to_string(f64::INFINITY), "INF");
    assert_eq!(to_string(f64::NAN), "NAN");
    assert_eq!(serialize(1e25), "1.0e+25");
    assert_eq!(serialize(-0.0), "-0");
    // `var_export` appends `.0` when no '.' is printed, and writes
    // `PHP_INT_MIN` as an expression PHP can parse back.
    assert_eq!(String::from_utf8(php_std::serialize::var_export(&V::Float(1.0))).unwrap(), "1.0");
    assert_eq!(String::from_utf8(php_std::serialize::var_export(&V::Int(i64::MIN))).unwrap(), "-9223372036854775807-1");
    assert_eq!(String::from_utf8(php_std::serialize::var_export(&V::Null)).unwrap(), "NULL");
    assert_eq!(
        String::from_utf8(php_std::serialize::var_export(&arr(vec![V::Int(1), V::Int(2)]))).unwrap(),
        "array (\n  0 => 1,\n  1 => 2,\n)"
    );
    assert_eq!(
        String::from_utf8(php_std::serialize::var_export(&obj(vec![("a", V::Int(1))]))).unwrap(),
        "(object) array(\n   'a' => 1,\n)"
    );
}

#[test]
fn string_helpers_match_php() {
    use php_std::string::{self, Ctype};
    // substr: negative offsets and lengths clamp like PHP 8.
    assert_eq!(string::substr(b"abc", 1, None), b"bc");
    assert_eq!(string::substr(b"abc", -1, None), b"c");
    assert_eq!(string::substr(b"abc", -5, None), b"abc");
    assert_eq!(string::substr(b"abc", 5, None), b"");
    assert_eq!(string::substr(b"abc", 1, Some(-1)), b"b");
    assert_eq!(string::substr(b"abc", 1, Some(-5)), b"");
    assert_eq!(string::substr(b"abc", 0, Some(i64::MAX)), b"abc");
    // explode limits.
    assert_eq!(string::explode(b",", b"a,b,c", 2).unwrap(), vec![&b"a"[..], b"b,c"]);
    assert_eq!(string::explode(b",", b"a,b,c", -1).unwrap(), vec![&b"a"[..], b"b"]);
    assert_eq!(string::explode(b",", b"a,b,c", 0).unwrap(), vec![&b"a,b,c"[..]]);
    assert_eq!(string::explode(b",", b"", -1).unwrap(), Vec::<&[u8]>::new());
    assert_eq!(string::explode(b",", b"", 1).unwrap(), vec![&b""[..]]);
    assert!(string::explode(b"", b"a", 1).is_err());
    // trim with a character range, and ucwords with custom separators.
    assert_eq!(string::trim(b"--abc--", b"-"), b"abc");
    assert_eq!(string::trim(b"abcxyz", b"a..z"), b"");
    assert_eq!(string::trim(b"  a  ", string::TRIM_CHARACTERS), b"a");
    assert_eq!(string::ucwords(b"aab", b"A").as_ref(), b"AAB");
    assert_eq!(string::ucfirst(b"abc").as_ref(), b"Abc");
    assert_eq!(string::lcfirst(b"ABC").as_ref(), b"aBC");
    // addcslashes / stripcslashes round trip through C escapes.
    assert_eq!(string::addcslashes(b"a\nb", b"\n").as_ref(), b"a\\nb");
    assert_eq!(string::addcslashes(b"a\0b", b"\0").as_ref(), b"a\\000b");
    assert_eq!(string::stripcslashes(b"a\\nb"), b"a\nb");
    assert_eq!(string::stripcslashes(b"\\x41\\101"), b"AA");
    assert_eq!(string::stripcslashes(b"\\q"), b"q");
    // str_ends_with / str_starts_with: the empty needle is always found.
    assert!(string::str_ends_with(b"abc", b"bc"));
    assert!(string::str_ends_with(b"abc", b""));
    assert!(!string::str_ends_with(b"abc", b"abcd"));
    assert!(string::str_starts_with(b"abc", b"a"));
    assert!(string::str_starts_with(b"abc", b""));
    // ctype: empty strings are false; integers use the character code.
    assert!(string::ctype_digit(b"0123"));
    assert!(!string::ctype_digit(b""));
    assert!(!string::ctype_digit(b"12a"));
    assert!(string::ctype_xdigit(b"aF0"));
    assert!(Ctype::Digit.on_int(53)); // '5'
    assert!(Ctype::Digit.on_int(500)); // every class here allows digits
    // escapeshellarg quotes single quotes the POSIX way.
    assert_eq!(string::escapeshellarg(b"it's").unwrap(), b"'it'\\''s'");
    assert_eq!(string::escapeshellarg(b"").unwrap(), b"''");
    assert_eq!(string::escapeshellarg(b"a\0b").unwrap_err().php_class(), "ValueError");
}

#[test]
fn set_helpers_keep_next_index() {
    // A sort renumbers keys; a ksort keeps them and the array's next index.
    let mut a =
        array_of(map(vec![(ArrayKey::Int(2), s("b")), (ArrayKey::Int(0), s("a")), (ArrayKey::from("k"), s("c"))]));
    sort::sort(&mut a, SortFlags::Regular).unwrap();
    assert_eq!(keys(&a), vec![ArrayKey::Int(0), ArrayKey::Int(1), ArrayKey::Int(2)]);
    let mut b = array_of(map(vec![(ArrayKey::Int(5), s("b")), (ArrayKey::Int(2), s("a"))]));
    sort::ksort(&mut b, SortFlags::Regular);
    assert_eq!(keys(&b), vec![ArrayKey::Int(2), ArrayKey::Int(5)]);
    assert_eq!(b.next_index(), Some(6));
    // `Str` shares the input bytes; a copy keeps them.
    assert_eq!(Str::copy_from(b"abc"), *"abc");
}
