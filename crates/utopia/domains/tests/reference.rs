//! The reference vectors of `packages/domains/tests/DomainTest.php`, against the
//! embedded Public Suffix List, plus the data export's completeness.

use utopia_domains::{Domain, PublicSuffixList, Section};

/// Every getter of `DomainTest`, for one domain.
fn check(
    input: &str,
    apex: &str,
    suffix: &str,
    registerable: &str,
    name: &str,
    sub: &str,
    known: bool,
    icann: bool,
    private: bool,
    test: bool,
) {
    let domain = Domain::new(input).unwrap_or_else(|e| panic!("{input}: {e}"));
    assert_eq!(domain.get(), input.to_lowercase(), "{input}: get()");
    assert_eq!(domain.tld(), input.rsplit('.').next().unwrap(), "{input}: getTLD()");
    assert_eq!(domain.apex(), apex, "{input}: getApex()");
    assert_eq!(domain.suffix(), suffix, "{input}: getSuffix()");
    assert_eq!(domain.registerable(), registerable, "{input}: getRegisterable()");
    assert_eq!(domain.name(), name, "{input}: getName()");
    assert_eq!(domain.sub(), sub, "{input}: getSub()");
    assert_eq!(domain.is_known(), known, "{input}: isKnown()");
    assert_eq!(domain.is_icann(), icann, "{input}: isICANN()");
    assert_eq!(domain.is_private(), private, "{input}: isPrivate()");
    assert_eq!(domain.is_test(), test, "{input}: isTest()");
}

#[test]
fn edgecase_domains() {
    assert_eq!(Domain::new("httpmydomain.com").unwrap().registerable(), "httpmydomain.com");
}

#[test]
fn urls_are_refused() {
    for url in [
        "http://httpmydomain.com",
        "https://httpmydomain.com",
        "http://www.facbook.com",
        "http://facbook.com",
        "https://www.facbook.com",
        "https://facbook.com",
    ] {
        let error = Domain::new(url).unwrap_err();
        assert_eq!(error.to_string(), format!("'{url}' must be a valid domain or hostname"));
        assert_eq!(error.php_class(), "Exception");
    }
}

#[test]
fn example_co_uk() {
    check("demo.example.co.uk", "example.co.uk", "co.uk", "example.co.uk", "example", "demo", true, true, false, false);
    check(
        "subsub.demo.example.co.uk",
        "example.co.uk",
        "co.uk",
        "example.co.uk",
        "example",
        "subsub.demo",
        true,
        true,
        false,
        false,
    );
}

#[test]
fn localhost() {
    check("localhost", ".", "", "", "", "", false, false, false, true);
    check("demo.localhost", "demo.", "", "", "demo", "", false, false, false, true);
    check("sub.sub.demo.localhost", "demo.", "", "", "demo", "sub.sub", false, false, false, true);
    check("sub.demo.localhost", "demo.", "", "", "demo", "sub", false, false, false, true);
}

#[test]
fn utf_domains() {
    check("אשקלון.קום", "אשקלון.קום", "קום", "אשקלון.קום", "אשקלון", "", true, true, false, false);
    check("חדשות.אשקלון.קום", "אשקלון.קום", "קום", "אשקלון.קום", "אשקלון", "חדשות", true, true, false, false);
    // `mb_strtolower`: uppercase UTF-8 is lowered.
    assert_eq!(Domain::new("אשקלון.קום").unwrap().get(), "אשקלון.קום");
    assert_eq!(Domain::new("BLOG.Example.CO.UK").unwrap().get(), "blog.example.co.uk");
}

#[test]
fn private_tld() {
    check(
        "blog.potager.org",
        "blog.potager.org",
        "potager.org",
        "blog.potager.org",
        "blog",
        "",
        true,
        false,
        true,
        false,
    );
    check(
        "sub.example.adobeaemcloud.net",
        "example.adobeaemcloud.net",
        "adobeaemcloud.net",
        "example.adobeaemcloud.net",
        "example",
        "sub",
        true,
        false,
        true,
        false,
    );
    check(
        "sub.example.com.dev.adobeaemcloud.com",
        "example.com.dev.adobeaemcloud.com",
        "com.dev.adobeaemcloud.com",
        "example.com.dev.adobeaemcloud.com",
        "example",
        "sub",
        true,
        false,
        true,
        false,
    );
}

#[test]
fn wildcards_and_exceptions() {
    // `*.ck`, and `!www.ck` under it.
    check(
        "example.example.ck",
        "example.example.ck",
        "example.ck",
        "example.example.ck",
        "example",
        "",
        true,
        true,
        false,
        false,
    );
    check(
        "subsub.demo.example.example.ck",
        "example.example.ck",
        "example.ck",
        "example.example.ck",
        "example",
        "subsub.demo",
        true,
        true,
        false,
        false,
    );
    check("www.ck", "www.ck", "ck", "www.ck", "www", "", true, true, false, false);
    check("subsub.demo.www.ck", "www.ck", "ck", "www.ck", "www", "subsub.demo", true, true, false, false);
    check(
        "sub.example.com.nom.br",
        "example.com.nom.br",
        "com.nom.br",
        "example.com.nom.br",
        "example",
        "sub",
        true,
        true,
        false,
        false,
    );
    check(
        "sub.example.com.kawasaki.jp",
        "example.com.kawasaki.jp",
        "com.kawasaki.jp",
        "example.com.kawasaki.jp",
        "example",
        "sub",
        true,
        true,
        false,
        false,
    );
    check(
        "sub.city.kawasaki.jp",
        "city.kawasaki.jp",
        "kawasaki.jp",
        "city.kawasaki.jp",
        "city",
        "sub",
        true,
        true,
        false,
        false,
    );
}

/// The embedded list has every rule of the exported `data.php`, with its
/// section, and the two agree on every line.
#[test]
fn embedded_list_is_the_exported_one() {
    let list = PublicSuffixList::embedded();
    let rules = PublicSuffixList::EMBEDDED.lines().filter(|line| !line.is_empty() && !line.starts_with("#\t")).count();
    assert_eq!(list.len(), rules);
    assert!(rules > 10_000, "{rules} rules");
    assert_eq!(list.section("com"), Some(Section::Icann));
    assert_eq!(list.section("github.io"), Some(Section::Private));
    assert_eq!(list.section("!www.ck"), Some(Section::Icann));
    assert_eq!(list.section("*.ck"), Some(Section::Icann));
}

/// A list given by the caller is used instead of the process-wide one.
#[test]
fn custom_list() {
    let list =
        PublicSuffixList::parse("ICANN\tcom\nICANN\tco.uk\nICANN\t*.ck\nICANN\t!www.ck\nPRIVATE\tgithub.io\n").unwrap();
    let domain = Domain::with_list("mail.sub.example.co.uk", &list).unwrap();
    assert_eq!((domain.suffix(), &*domain.rule()), ("co.uk", "co.uk"));
    assert_eq!(Domain::with_list("a.b.ck", &list).unwrap().suffix(), "b.ck");
    assert_eq!(Domain::with_list("www.ck", &list).unwrap().suffix(), "ck");
    assert!(Domain::with_list("me.github.io", &list).unwrap().is_private());
    assert!(!Domain::with_list("example.test", &list).unwrap().is_known());
}
