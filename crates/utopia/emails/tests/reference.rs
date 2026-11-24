//! The reference vectors of `packages/emails/tests`: `Email::getCanonical()`, the
//! providers' canonical forms, the free and disposable provider lists, and the
//! classification and validation cases of `EmailTest.php`.

use utopia_emails::{Email, Lists, Provider};

/// `EmailTest::test_get_unique_*()`: `getCanonical()` of each address.
#[test]
fn canonical_vectors() {
    let cases: &[(&str, &str)] = &[
        ("user.name@gmail.com", "username@gmail.com"),
        ("user.name+tag@gmail.com", "username@gmail.com"),
        ("user.name+spam@gmail.com", "username@gmail.com"),
        ("user.name+newsletter@gmail.com", "username@gmail.com"),
        ("user.name+work@gmail.com", "username@gmail.com"),
        ("user.name+personal@gmail.com", "username@gmail.com"),
        ("user.name+test123@gmail.com", "username@gmail.com"),
        ("user.name+anything@gmail.com", "username@gmail.com"),
        ("user.name+verylongtag@gmail.com", "username@gmail.com"),
        ("user.name+tag.with.dots@gmail.com", "username@gmail.com"),
        ("user.name+tag-with-hyphens@gmail.com", "username@gmail.com"),
        ("user.name+tag_with_underscores@gmail.com", "username@gmail.com"),
        ("user.name+tag123@gmail.com", "username@gmail.com"),
        ("user.name+tag@googlemail.com", "username@gmail.com"),
        ("user.name+tag@googlemail.com", "username@gmail.com"),
        ("user.name+spam@googlemail.com", "username@gmail.com"),
        ("user.name@googlemail.com", "username@gmail.com"),
        ("u.s.e.r.n.a.m.e@gmail.com", "username@gmail.com"),
        ("u.s.e.r.n.a.m.e+tag@gmail.com", "username@gmail.com"),
        ("user+@gmail.com", "user@gmail.com"),
        ("user.@gmail.com", "user@gmail.com"),
        (".user@gmail.com", "user@gmail.com"),
        ("user..name@gmail.com", "username@gmail.com"),
        ("user.name+tag@outlook.com", "user.name@outlook.com"),
        ("user.name+spam@outlook.com", "user.name@outlook.com"),
        ("user.name+newsletter@outlook.com", "user.name@outlook.com"),
        ("user.name+work@outlook.com", "user.name@outlook.com"),
        ("user.name+personal@outlook.com", "user.name@outlook.com"),
        ("user.name+test123@outlook.com", "user.name@outlook.com"),
        ("user.name+anything@outlook.com", "user.name@outlook.com"),
        ("user.name+verylongtag@outlook.com", "user.name@outlook.com"),
        ("user.name+tag.with.dots@outlook.com", "user.name@outlook.com"),
        ("user.name+tag-with-hyphens@outlook.com", "user.name@outlook.com"),
        ("user.name+tag_with_underscores@outlook.com", "user.name@outlook.com"),
        ("user.name+tag123@outlook.com", "user.name@outlook.com"),
        ("user.name+tag@hotmail.com", "user.name@outlook.com"),
        ("user.name+spam@hotmail.com", "user.name@outlook.com"),
        ("user.name@hotmail.com", "user.name@outlook.com"),
        ("user.name+tag@live.com", "user.name@outlook.com"),
        ("user.name+spam@live.com", "user.name@outlook.com"),
        ("user.name@live.com", "user.name@outlook.com"),
        ("user.name+tag@outlook.co.uk", "user.name@outlook.com"),
        ("user.name+tag@hotmail.co.uk", "user.name@outlook.com"),
        ("user.name+tag@live.co.uk", "user.name@outlook.com"),
        ("user.name@outlook.com", "user.name@outlook.com"),
        ("u.s.e.r.n.a.m.e@outlook.com", "u.s.e.r.n.a.m.e@outlook.com"),
        ("user+@outlook.com", "user@outlook.com"),
        ("user.@outlook.com", "user.@outlook.com"),
        (".user@outlook.com", ".user@outlook.com"),
        ("user.name@hotmail.com", "user.name@outlook.com"),
        ("user.name@live.com", "user.name@outlook.com"),
        ("user.name@outlook.co.uk", "user.name@outlook.com"),
        ("user.name@hotmail.co.uk", "user.name@outlook.com"),
        ("user.name@live.co.uk", "user.name@outlook.com"),
        ("user-name@yahoo.com", "user-name@yahoo.com"),
        ("user-name-tag@yahoo.com", "user-name-tag@yahoo.com"),
        ("user-name-spam@yahoo.com", "user-name-spam@yahoo.com"),
        ("user-name-newsletter@yahoo.com", "user-name-newsletter@yahoo.com"),
        ("user-name-work@yahoo.com", "user-name-work@yahoo.com"),
        ("user-name-personal@yahoo.com", "user-name-personal@yahoo.com"),
        ("user-name-test123@yahoo.com", "user-name-test123@yahoo.com"),
        ("user-name-anything@yahoo.com", "user-name-anything@yahoo.com"),
        ("user-name-verylongtag@yahoo.com", "user-name-verylongtag@yahoo.com"),
        ("user-name-tag.with.dots@yahoo.com", "user-name-tag.with.dots@yahoo.com"),
        ("user-name-tag-with-hyphens@yahoo.com", "user-name-tag-with-hyphens@yahoo.com"),
        ("user-name-tag_with_underscores@yahoo.com", "user-name-tag_with_underscores@yahoo.com"),
        ("user-name-tag123@yahoo.com", "user-name-tag123@yahoo.com"),
        ("u-s-e-r-n-a-m-e@yahoo.com", "u-s-e-r-n-a-m-e@yahoo.com"),
        ("u-s-e-r-n-a-m-e-tag@yahoo.com", "u-s-e-r-n-a-m-e-tag@yahoo.com"),
        ("user-name-tag@yahoo.co.uk", "user-name-tag@yahoo.com"),
        ("user-name-tag@yahoo.ca", "user-name-tag@yahoo.com"),
        ("user-name-tag@ymail.com", "user-name-tag@yahoo.com"),
        ("user-name-tag@rocketmail.com", "user-name-tag@yahoo.com"),
        ("user-@yahoo.com", "user-@yahoo.com"),
        ("user.name@yahoo.com", "user.name@yahoo.com"),
        ("user-name@yahoo.com", "user-name@yahoo.com"),
        ("u.s.e.r.n.a.m.e@yahoo.com", "u.s.e.r.n.a.m.e@yahoo.com"),
        ("u-s-e-r-n-a-m-e@yahoo.com", "u-s-e-r-n-a-m-e@yahoo.com"),
        ("user.@yahoo.com", "user.@yahoo.com"),
        (".user@yahoo.com", ".user@yahoo.com"),
        ("user.name@yahoo.co.uk", "user.name@yahoo.com"),
        ("user.name@yahoo.ca", "user.name@yahoo.com"),
        ("user.name@ymail.com", "user.name@yahoo.com"),
        ("user.name@rocketmail.com", "user.name@yahoo.com"),
        ("user.name+tag@icloud.com", "user.name@icloud.com"),
        ("user.name+spam@icloud.com", "user.name@icloud.com"),
        ("user.name+newsletter@icloud.com", "user.name@icloud.com"),
        ("user.name+work@icloud.com", "user.name@icloud.com"),
        ("user.name+personal@icloud.com", "user.name@icloud.com"),
        ("user.name+test123@icloud.com", "user.name@icloud.com"),
        ("user.name+anything@icloud.com", "user.name@icloud.com"),
        ("user.name+verylongtag@icloud.com", "user.name@icloud.com"),
        ("user.name+tag.with.dots@icloud.com", "user.name@icloud.com"),
        ("user.name+tag-with-hyphens@icloud.com", "user.name@icloud.com"),
        ("user.name+tag_with_underscores@icloud.com", "user.name@icloud.com"),
        ("user.name+tag123@icloud.com", "user.name@icloud.com"),
        ("user.name+tag@me.com", "user.name@icloud.com"),
        ("user.name+tag@mac.com", "user.name@icloud.com"),
        ("user.name@icloud.com", "user.name@icloud.com"),
        ("u.s.e.r.n.a.m.e@icloud.com", "u.s.e.r.n.a.m.e@icloud.com"),
        ("user+@icloud.com", "user@icloud.com"),
        ("user.@icloud.com", "user.@icloud.com"),
        (".user@icloud.com", ".user@icloud.com"),
        ("user.name@me.com", "user.name@icloud.com"),
        ("user.name@mac.com", "user.name@icloud.com"),
        ("user.name@protonmail.com", "user.name@protonmail.com"),
        ("user.name+tag@protonmail.com", "user.name@protonmail.com"),
        ("user.name+spam@protonmail.com", "user.name@protonmail.com"),
        ("user.name+newsletter@protonmail.com", "user.name@protonmail.com"),
        ("user.name+work@protonmail.com", "user.name@protonmail.com"),
        ("user.name+personal@protonmail.com", "user.name@protonmail.com"),
        ("user.name+test123@protonmail.com", "user.name@protonmail.com"),
        ("user.name+anything@protonmail.com", "user.name@protonmail.com"),
        ("user.name+verylongtag@protonmail.com", "user.name@protonmail.com"),
        ("user.name+tag.with.dots@protonmail.com", "user.name@protonmail.com"),
        ("user.name+tag-with-hyphens@protonmail.com", "user.name@protonmail.com"),
        ("user.name+tag_with_underscores@protonmail.com", "user.name@protonmail.com"),
        ("user.name+tag123@protonmail.com", "user.name@protonmail.com"),
        ("u.s.e.r.n.a.m.e@protonmail.com", "u.s.e.r.n.a.m.e@protonmail.com"),
        ("u.s.e.r.n.a.m.e+tag@protonmail.com", "u.s.e.r.n.a.m.e@protonmail.com"),
        ("user+@protonmail.com", "user@protonmail.com"),
        ("user.@protonmail.com", "user.@protonmail.com"),
        (".user@protonmail.com", ".user@protonmail.com"),
        ("user.name+tag@proton.me", "user.name@proton.me"),
        ("user.name+tag@pm.me", "user.name@pm.me"),
        ("user.name@proton.me", "user.name@proton.me"),
        ("user.name@pm.me", "user.name@pm.me"),
        ("user.name@protonmail.ch", "user.name@protonmail.ch"),
        ("user.name+tag@protonmail.ch", "user.name@protonmail.ch"),
        ("user.name@fastmail.com", "user.name@fastmail.com"),
        ("user.name+tag@fastmail.com", "user.name+tag@fastmail.com"),
        ("user.name+spam@fastmail.com", "user.name+spam@fastmail.com"),
        ("user.name+newsletter@fastmail.com", "user.name+newsletter@fastmail.com"),
        ("user.name+work@fastmail.com", "user.name+work@fastmail.com"),
        ("user.name+personal@fastmail.com", "user.name+personal@fastmail.com"),
        ("user.name+test123@fastmail.com", "user.name+test123@fastmail.com"),
        ("user.name+anything@fastmail.com", "user.name+anything@fastmail.com"),
        ("user.name+verylongtag@fastmail.com", "user.name+verylongtag@fastmail.com"),
        ("user.name+tag.with.dots@fastmail.com", "user.name+tag.with.dots@fastmail.com"),
        ("user.name+tag-with-hyphens@fastmail.com", "user.name+tag-with-hyphens@fastmail.com"),
        ("user.name+tag_with_underscores@fastmail.com", "user.name+tag_with_underscores@fastmail.com"),
        ("user.name+tag123@fastmail.com", "user.name+tag123@fastmail.com"),
        ("user.name+tag@fastmail.fm", "user.name+tag@fastmail.com"),
        ("u.s.e.r.n.a.m.e@fastmail.com", "u.s.e.r.n.a.m.e@fastmail.com"),
        ("u.s.e.r.n.a.m.e+tag@fastmail.com", "u.s.e.r.n.a.m.e+tag@fastmail.com"),
        ("user+@fastmail.com", "user+@fastmail.com"),
        ("user.@fastmail.com", "user.@fastmail.com"),
        (".user@fastmail.com", ".user@fastmail.com"),
        ("user.name@fastmail.fm", "user.name@fastmail.com"),
        ("user.name@example.com", "user.name@example.com"),
        ("user.name+tag@example.com", "user.name+tag@example.com"),
        ("user.name+spam@example.com", "user.name+spam@example.com"),
        ("user.name+newsletter@example.com", "user.name+newsletter@example.com"),
        ("user.name+work@example.com", "user.name+work@example.com"),
        ("user.name+personal@example.com", "user.name+personal@example.com"),
        ("user.name+test123@example.com", "user.name+test123@example.com"),
        ("user.name+anything@example.com", "user.name+anything@example.com"),
        ("user.name+verylongtag@example.com", "user.name+verylongtag@example.com"),
        ("user.name+tag.with.dots@example.com", "user.name+tag.with.dots@example.com"),
        ("user.name+tag-with-hyphens@example.com", "user.name+tag-with-hyphens@example.com"),
        ("user.name+tag_with_underscores@example.com", "user.name+tag_with_underscores@example.com"),
        ("user.name+tag123@example.com", "user.name+tag123@example.com"),
        ("u.s.e.r.n.a.m.e@example.com", "u.s.e.r.n.a.m.e@example.com"),
        ("u.s.e.r.n.a.m.e+tag@example.com", "u.s.e.r.n.a.m.e+tag@example.com"),
        ("user-name@example.com", "user-name@example.com"),
        ("user-name+tag@example.com", "user-name+tag@example.com"),
        ("user+@example.com", "user+@example.com"),
        ("user.@example.com", "user.@example.com"),
        (".user@example.com", ".user@example.com"),
        ("user+@gmail.com", "user@gmail.com"),
        ("user+@outlook.com", "user@outlook.com"),
        ("user+@yahoo.com", "user+@yahoo.com"),
        ("user+@icloud.com", "user@icloud.com"),
        ("user+@protonmail.com", "user@protonmail.com"),
        ("user+@fastmail.com", "user+@fastmail.com"),
        ("user+@example.com", "user+@example.com"),
        ("+user@gmail.com", "+user@gmail.com"),
        ("+user@outlook.com", "+user@outlook.com"),
        ("+user@yahoo.com", "+user@yahoo.com"),
        ("+user@icloud.com", "+user@icloud.com"),
        ("+user@protonmail.com", "+user@protonmail.com"),
        ("+user@fastmail.com", "+user@fastmail.com"),
        ("+user@example.com", "+user@example.com"),
        ("user+tag+more@gmail.com", "user@gmail.com"),
        ("user+tag+more@outlook.com", "user@outlook.com"),
        ("user+tag+more@yahoo.com", "user+tag+more@yahoo.com"),
        ("user+tag+more@icloud.com", "user@icloud.com"),
        ("user+tag+more@protonmail.com", "user@protonmail.com"),
        ("user+tag+more@fastmail.com", "user+tag+more@fastmail.com"),
        ("user+tag+more@example.com", "user+tag+more@example.com"),
        ("user+tag!@gmail.com", "user@gmail.com"),
        ("user+tag#@gmail.com", "user@gmail.com"),
        ("user+tag$@gmail.com", "user@gmail.com"),
        ("user+tag%@gmail.com", "user@gmail.com"),
        ("user+tag&@gmail.com", "user@gmail.com"),
        ("user+tag*@gmail.com", "user@gmail.com"),
        ("user+tag(@gmail.com", "user@gmail.com"),
        ("user+tag)@gmail.com", "user@gmail.com"),
        ("user+tag=@gmail.com", "user@gmail.com"),
        ("user+tag[@gmail.com", "user@gmail.com"),
        ("user+tag]@gmail.com", "user@gmail.com"),
        ("user+tag{@gmail.com", "user@gmail.com"),
        ("user+tag}@gmail.com", "user@gmail.com"),
        ("user+tag|@gmail.com", "user@gmail.com"),
        ("user+tag\\@gmail.com", "user@gmail.com"),
        ("user+tag/@gmail.com", "user@gmail.com"),
        ("user+tag?@gmail.com", "user@gmail.com"),
        ("user+tag<@gmail.com", "user@gmail.com"),
        ("user+tag>@gmail.com", "user@gmail.com"),
        ("user+tag,@gmail.com", "user@gmail.com"),
        ("user+tag;@gmail.com", "user@gmail.com"),
        ("user+tag:@gmail.com", "user@gmail.com"),
        ("user+tag\"@gmail.com", "user@gmail.com"),
        ("user+tag\\'@gmail.com", "user@gmail.com"),
        ("user+tag~@gmail.com", "user@gmail.com"),
        ("user+tag`@gmail.com", "user@gmail.com"),
        ("USER.NAME+TAG@GMAIL.COM", "username@gmail.com"),
        ("User.Name+Tag@Gmail.Com", "username@gmail.com"),
        ("user.name+tag@Gmail.com", "username@gmail.com"),
        ("USER.NAME+TAG@OUTLOOK.COM", "user.name@outlook.com"),
        ("User.Name+Tag@Outlook.Com", "user.name@outlook.com"),
        ("user.name+tag@Outlook.com", "user.name@outlook.com"),
        ("USER.NAME@OUTLOOK.COM", "user.name@outlook.com"),
        ("User.Name@Outlook.Com", "user.name@outlook.com"),
        ("user.name@Outlook.com", "user.name@outlook.com"),
        ("USER-NAME+TAG@YAHOO.COM", "user-name+tag@yahoo.com"),
        ("User-Name+Tag@Yahoo.Com", "user-name+tag@yahoo.com"),
        ("user-name+tag@Yahoo.com", "user-name+tag@yahoo.com"),
        ("USER.NAME+TAG@ICLOUD.COM", "user.name@icloud.com"),
        ("User.Name+Tag@Icloud.Com", "user.name@icloud.com"),
        ("user.name+tag@Icloud.com", "user.name@icloud.com"),
        ("USER.NAME+TAG@PROTONMAIL.COM", "user.name@protonmail.com"),
        ("User.Name+Tag@Protonmail.Com", "user.name@protonmail.com"),
        ("user.name+tag@Protonmail.com", "user.name@protonmail.com"),
        ("USER.NAME+TAG@FASTMAIL.COM", "user.name+tag@fastmail.com"),
        ("User.Name+Tag@Fastmail.Com", "user.name+tag@fastmail.com"),
        ("user.name+tag@Fastmail.com", "user.name+tag@fastmail.com"),
        ("USER.NAME+TAG@EXAMPLE.COM", "user.name+tag@example.com"),
        ("User.Name+Tag@Example.Com", "user.name+tag@example.com"),
        ("user.name+tag@Example.com", "user.name+tag@example.com"),
        ("USER.NAME@YAHOO.COM", "user.name@yahoo.com"),
        ("User.Name@Yahoo.Com", "user.name@yahoo.com"),
        ("user.name@Yahoo.com", "user.name@yahoo.com"),
        ("USER.NAME@ICLOUD.COM", "user.name@icloud.com"),
        ("User.Name@Icloud.Com", "user.name@icloud.com"),
        ("user.name@Icloud.com", "user.name@icloud.com"),
        ("USER.NAME@PROTONMAIL.COM", "user.name@protonmail.com"),
        ("User.Name@Protonmail.Com", "user.name@protonmail.com"),
        ("user.name@Protonmail.com", "user.name@protonmail.com"),
        ("USER.NAME@FASTMAIL.COM", "user.name@fastmail.com"),
        ("User.Name@Fastmail.Com", "user.name@fastmail.com"),
        ("user.name@Fastmail.com", "user.name@fastmail.com"),
        ("USER.NAME@EXAMPLE.COM", "user.name@example.com"),
        ("User.Name@Example.Com", "user.name@example.com"),
        ("user.name@Example.com", "user.name@example.com"),
    ];
    for (input, expected) in cases {
        let email = Email::new(input).unwrap_or_else(|e| panic!("{input}: {e}"));
        assert_eq!(&*email.canonical().unwrap().address(), expected.as_bytes(), "{input}");
    }
}

/// The providers' test vectors: `getCanonical()` of each local part and domain.
#[test]
fn provider_vectors() {
    for (local, domain, expected_local, expected_domain) in &[
        ("user.name", "fastmail.com", "user.name", "fastmail.com"),
        ("user.name+tag", "fastmail.com", "user.name+tag", "fastmail.com"),
        ("user.name+spam", "fastmail.com", "user.name+spam", "fastmail.com"),
        ("user.name+newsletter", "fastmail.com", "user.name+newsletter", "fastmail.com"),
        ("user.name+work", "fastmail.com", "user.name+work", "fastmail.com"),
        ("user.name+personal", "fastmail.com", "user.name+personal", "fastmail.com"),
        ("user.name+test123", "fastmail.com", "user.name+test123", "fastmail.com"),
        ("user.name+anything", "fastmail.com", "user.name+anything", "fastmail.com"),
        ("user.name+verylongtag", "fastmail.com", "user.name+verylongtag", "fastmail.com"),
        ("user.name+tag.with.dots", "fastmail.com", "user.name+tag.with.dots", "fastmail.com"),
        ("user.name+tag-with-hyphens", "fastmail.com", "user.name+tag-with-hyphens", "fastmail.com"),
        ("user.name+tag_with_underscores", "fastmail.com", "user.name+tag_with_underscores", "fastmail.com"),
        ("user.name+tag123", "fastmail.com", "user.name+tag123", "fastmail.com"),
        ("u.s.e.r.n.a.m.e", "fastmail.com", "u.s.e.r.n.a.m.e", "fastmail.com"),
        ("u.s.e.r.n.a.m.e+tag", "fastmail.com", "u.s.e.r.n.a.m.e+tag", "fastmail.com"),
        ("user+", "fastmail.com", "user+", "fastmail.com"),
        ("user.", "fastmail.com", "user.", "fastmail.com"),
        (".user", "fastmail.com", ".user", "fastmail.com"),
        ("user..name", "fastmail.com", "user..name", "fastmail.com"),
        ("user.name+tag", "fastmail.fm", "user.name+tag", "fastmail.com"),
        ("user.name", "fastmail.fm", "user.name", "fastmail.com"),
    ] {
        let canonical = Provider::FASTMAIL.canonical(local.as_bytes(), domain.as_bytes()).unwrap();
        assert_eq!(std::str::from_utf8(&canonical.local).unwrap(), *expected_local, "{local}@{domain}");
        assert_eq!(std::str::from_utf8(&canonical.domain).unwrap(), *expected_domain, "{local}@{domain}");
    }
    for (local, domain, expected_local, expected_domain) in &[
        ("user.name", "example.com", "user.name", "example.com"),
        ("user.name+tag", "example.com", "user.name+tag", "example.com"),
        ("user.name+spam", "example.com", "user.name+spam", "example.com"),
        ("user.name+newsletter", "example.com", "user.name+newsletter", "example.com"),
        ("user.name+work", "example.com", "user.name+work", "example.com"),
        ("user.name+personal", "example.com", "user.name+personal", "example.com"),
        ("user.name+test123", "example.com", "user.name+test123", "example.com"),
        ("user.name+anything", "example.com", "user.name+anything", "example.com"),
        ("user.name+verylongtag", "example.com", "user.name+verylongtag", "example.com"),
        ("user.name+tag.with.dots", "example.com", "user.name+tag.with.dots", "example.com"),
        ("user.name+tag-with-hyphens", "example.com", "user.name+tag-with-hyphens", "example.com"),
        ("user.name+tag_with_underscores", "example.com", "user.name+tag_with_underscores", "example.com"),
        ("user.name+tag123", "example.com", "user.name+tag123", "example.com"),
        ("u.s.e.r.n.a.m.e", "example.com", "u.s.e.r.n.a.m.e", "example.com"),
        ("u.s.e.r.n.a.m.e+tag", "example.com", "u.s.e.r.n.a.m.e+tag", "example.com"),
        ("user-name", "example.com", "user-name", "example.com"),
        ("user-name+tag", "example.com", "user-name+tag", "example.com"),
        ("user+", "example.com", "user+", "example.com"),
        ("user.", "example.com", "user.", "example.com"),
        (".user", "example.com", ".user", "example.com"),
        ("user..name", "example.com", "user..name", "example.com"),
        ("user.name+tag", "test.org", "user.name+tag", "test.org"),
        ("user.name+tag", "company.net", "user.name+tag", "company.net"),
        ("user.name+tag", "business.co.uk", "user.name+tag", "business.co.uk"),
        ("user.name", "test.org", "user.name", "test.org"),
        ("user.name", "company.net", "user.name", "company.net"),
        ("user.name", "business.co.uk", "user.name", "business.co.uk"),
    ] {
        let canonical = Provider::GENERIC.canonical(local.as_bytes(), domain.as_bytes()).unwrap();
        assert_eq!(std::str::from_utf8(&canonical.local).unwrap(), *expected_local, "{local}@{domain}");
        assert_eq!(std::str::from_utf8(&canonical.domain).unwrap(), *expected_domain, "{local}@{domain}");
    }
    for (local, domain, expected_local, expected_domain) in &[
        ("user.name", "gmail.com", "username", "gmail.com"),
        ("user.name+tag", "gmail.com", "username", "gmail.com"),
        ("user.name+spam", "gmail.com", "username", "gmail.com"),
        ("user.name+newsletter", "gmail.com", "username", "gmail.com"),
        ("user.name+work", "gmail.com", "username", "gmail.com"),
        ("user.name+personal", "gmail.com", "username", "gmail.com"),
        ("user.name+test123", "gmail.com", "username", "gmail.com"),
        ("user.name+anything", "gmail.com", "username", "gmail.com"),
        ("user.name+verylongtag", "gmail.com", "username", "gmail.com"),
        ("user.name+tag.with.dots", "gmail.com", "username", "gmail.com"),
        ("user.name+tag-with-hyphens", "gmail.com", "username", "gmail.com"),
        ("user.name+tag_with_underscores", "gmail.com", "username", "gmail.com"),
        ("user.name+tag123", "gmail.com", "username", "gmail.com"),
        ("u.s.e.r.n.a.m.e", "gmail.com", "username", "gmail.com"),
        ("u.s.e.r.n.a.m.e+tag", "gmail.com", "username", "gmail.com"),
        ("user+", "gmail.com", "user", "gmail.com"),
        ("user.", "gmail.com", "user", "gmail.com"),
        (".user", "gmail.com", "user", "gmail.com"),
        ("user..name", "gmail.com", "username", "gmail.com"),
        ("user.name+tag", "googlemail.com", "username", "gmail.com"),
        ("user.name+spam", "googlemail.com", "username", "gmail.com"),
        ("user.name", "googlemail.com", "username", "gmail.com"),
    ] {
        let canonical = Provider::GMAIL.canonical(local.as_bytes(), domain.as_bytes()).unwrap();
        assert_eq!(std::str::from_utf8(&canonical.local).unwrap(), *expected_local, "{local}@{domain}");
        assert_eq!(std::str::from_utf8(&canonical.domain).unwrap(), *expected_domain, "{local}@{domain}");
    }
    for (local, domain, expected_local, expected_domain) in &[
        ("user.name+tag", "icloud.com", "user.name", "icloud.com"),
        ("user.name+spam", "icloud.com", "user.name", "icloud.com"),
        ("user.name+newsletter", "icloud.com", "user.name", "icloud.com"),
        ("user.name+work", "icloud.com", "user.name", "icloud.com"),
        ("user.name+personal", "icloud.com", "user.name", "icloud.com"),
        ("user.name+test123", "icloud.com", "user.name", "icloud.com"),
        ("user.name+anything", "icloud.com", "user.name", "icloud.com"),
        ("user.name+verylongtag", "icloud.com", "user.name", "icloud.com"),
        ("user.name+tag.with.dots", "icloud.com", "user.name", "icloud.com"),
        ("user.name+tag-with-hyphens", "icloud.com", "user.name", "icloud.com"),
        ("user.name+tag_with_underscores", "icloud.com", "user.name", "icloud.com"),
        ("user.name+tag123", "icloud.com", "user.name", "icloud.com"),
        ("u.s.e.r.n.a.m.e+tag", "icloud.com", "u.s.e.r.n.a.m.e", "icloud.com"),
        ("user+", "icloud.com", "user", "icloud.com"),
        ("user.name", "icloud.com", "user.name", "icloud.com"),
        ("u.s.e.r.n.a.m.e", "icloud.com", "u.s.e.r.n.a.m.e", "icloud.com"),
        ("user.", "icloud.com", "user.", "icloud.com"),
        (".user", "icloud.com", ".user", "icloud.com"),
        ("user.name+tag", "me.com", "user.name", "icloud.com"),
        ("user.name+tag", "mac.com", "user.name", "icloud.com"),
        ("user.name", "me.com", "user.name", "icloud.com"),
        ("user.name", "mac.com", "user.name", "icloud.com"),
    ] {
        let canonical = Provider::ICLOUD.canonical(local.as_bytes(), domain.as_bytes()).unwrap();
        assert_eq!(std::str::from_utf8(&canonical.local).unwrap(), *expected_local, "{local}@{domain}");
        assert_eq!(std::str::from_utf8(&canonical.domain).unwrap(), *expected_domain, "{local}@{domain}");
    }
    for (local, domain, expected_local, expected_domain) in &[
        ("user.name+tag", "outlook.com", "user.name", "outlook.com"),
        ("user.name+spam", "outlook.com", "user.name", "outlook.com"),
        ("user.name+newsletter", "outlook.com", "user.name", "outlook.com"),
        ("user.name+work", "outlook.com", "user.name", "outlook.com"),
        ("user.name+personal", "outlook.com", "user.name", "outlook.com"),
        ("user.name+test123", "outlook.com", "user.name", "outlook.com"),
        ("user.name+anything", "outlook.com", "user.name", "outlook.com"),
        ("user.name+verylongtag", "outlook.com", "user.name", "outlook.com"),
        ("user.name+tag.with.dots", "outlook.com", "user.name", "outlook.com"),
        ("user.name+tag-with-hyphens", "outlook.com", "user.name", "outlook.com"),
        ("user.name+tag_with_underscores", "outlook.com", "user.name", "outlook.com"),
        ("user.name+tag123", "outlook.com", "user.name", "outlook.com"),
        ("u.s.e.r.n.a.m.e+tag", "outlook.com", "u.s.e.r.n.a.m.e", "outlook.com"),
        ("user+", "outlook.com", "user", "outlook.com"),
        ("u.s.e.r.n.a.m.e", "outlook.com", "u.s.e.r.n.a.m.e", "outlook.com"),
        ("user.", "outlook.com", "user.", "outlook.com"),
        (".user", "outlook.com", ".user", "outlook.com"),
        ("user.name+tag", "hotmail.com", "user.name", "outlook.com"),
        ("user.name+spam", "hotmail.com", "user.name", "outlook.com"),
        ("user.name", "hotmail.com", "user.name", "outlook.com"),
        ("user.name+tag", "live.com", "user.name", "outlook.com"),
        ("user.name+spam", "live.com", "user.name", "outlook.com"),
        ("user.name", "live.com", "user.name", "outlook.com"),
        ("user.name+tag", "outlook.co.uk", "user.name", "outlook.com"),
        ("user.name+tag", "hotmail.co.uk", "user.name", "outlook.com"),
        ("user.name+tag", "live.co.uk", "user.name", "outlook.com"),
        ("user.name", "outlook.co.uk", "user.name", "outlook.com"),
        ("user.name", "hotmail.co.uk", "user.name", "outlook.com"),
        ("user.name", "live.co.uk", "user.name", "outlook.com"),
        ("user.name+tag", "msn.com", "user.name", "outlook.com"),
        ("user.name+tag", "passport.com", "user.name", "outlook.com"),
        ("user.name+tag", "outlook.de", "user.name", "outlook.com"),
        ("user.name+tag", "hotmail.fr", "user.name", "outlook.com"),
        ("user.name+tag", "live.it", "user.name", "outlook.com"),
    ] {
        let canonical = Provider::OUTLOOK.canonical(local.as_bytes(), domain.as_bytes()).unwrap();
        assert_eq!(std::str::from_utf8(&canonical.local).unwrap(), *expected_local, "{local}@{domain}");
        assert_eq!(std::str::from_utf8(&canonical.domain).unwrap(), *expected_domain, "{local}@{domain}");
    }
    for (local, domain, expected_local, expected_domain) in &[
        ("user.name", "protonmail.com", "user.name", "protonmail.com"),
        ("user.name+tag", "protonmail.com", "user.name", "protonmail.com"),
        ("user.name+spam", "protonmail.com", "user.name", "protonmail.com"),
        ("user.name+newsletter", "protonmail.com", "user.name", "protonmail.com"),
        ("user.name+work", "protonmail.com", "user.name", "protonmail.com"),
        ("user.name+personal", "protonmail.com", "user.name", "protonmail.com"),
        ("user.name+test123", "protonmail.com", "user.name", "protonmail.com"),
        ("user.name+anything", "protonmail.com", "user.name", "protonmail.com"),
        ("user.name+verylongtag", "protonmail.com", "user.name", "protonmail.com"),
        ("user.name+tag.with.dots", "protonmail.com", "user.name", "protonmail.com"),
        ("user.name+tag-with-hyphens", "protonmail.com", "user.name", "protonmail.com"),
        ("user.name+tag_with_underscores", "protonmail.com", "user.name", "protonmail.com"),
        ("user.name+tag123", "protonmail.com", "user.name", "protonmail.com"),
        ("u.s.e.r.n.a.m.e", "protonmail.com", "u.s.e.r.n.a.m.e", "protonmail.com"),
        ("u.s.e.r.n.a.m.e+tag", "protonmail.com", "u.s.e.r.n.a.m.e", "protonmail.com"),
        ("user+", "protonmail.com", "user", "protonmail.com"),
        ("user.", "protonmail.com", "user.", "protonmail.com"),
        (".user", "protonmail.com", ".user", "protonmail.com"),
        ("user..name", "protonmail.com", "user..name", "protonmail.com"),
        ("user.name+tag", "proton.me", "user.name", "proton.me"),
        ("user.name+tag", "pm.me", "user.name", "pm.me"),
        ("user.name", "proton.me", "user.name", "proton.me"),
        ("user.name", "pm.me", "user.name", "pm.me"),
        ("user.name", "protonmail.ch", "user.name", "protonmail.ch"),
        ("user.name+tag", "protonmail.ch", "user.name", "protonmail.ch"),
    ] {
        let canonical = Provider::PROTONMAIL.canonical(local.as_bytes(), domain.as_bytes()).unwrap();
        assert_eq!(std::str::from_utf8(&canonical.local).unwrap(), *expected_local, "{local}@{domain}");
        assert_eq!(std::str::from_utf8(&canonical.domain).unwrap(), *expected_domain, "{local}@{domain}");
    }
    for (local, domain, expected_local, expected_domain) in &[
        ("user.name", "walla.co.il", "user.name", "walla.co.il"),
        ("user.name+tag", "walla.co.il", "user.name+tag", "walla.co.il"),
        ("user.name+spam", "walla.co.il", "user.name+spam", "walla.co.il"),
        ("user.name+newsletter", "walla.co.il", "user.name+newsletter", "walla.co.il"),
        ("user.name+work", "walla.co.il", "user.name+work", "walla.co.il"),
        ("user.name+personal", "walla.co.il", "user.name+personal", "walla.co.il"),
        ("user.name+test123", "walla.co.il", "user.name+test123", "walla.co.il"),
        ("user.name+anything", "walla.co.il", "user.name+anything", "walla.co.il"),
        ("user.name+verylongtag", "walla.co.il", "user.name+verylongtag", "walla.co.il"),
        ("user.name+tag.with.dots", "walla.co.il", "user.name+tag.with.dots", "walla.co.il"),
        ("user.name+tag-with-hyphens", "walla.co.il", "user.name+tag-with-hyphens", "walla.co.il"),
        ("user.name+tag_with_underscores", "walla.co.il", "user.name+tag_with_underscores", "walla.co.il"),
        ("user.name+tag123", "walla.co.il", "user.name+tag123", "walla.co.il"),
        ("u.s.e.r.n.a.m.e", "walla.co.il", "u.s.e.r.n.a.m.e", "walla.co.il"),
        ("u.s.e.r.n.a.m.e+tag", "walla.co.il", "u.s.e.r.n.a.m.e+tag", "walla.co.il"),
        ("user+", "walla.co.il", "user+", "walla.co.il"),
        ("user.", "walla.co.il", "user.", "walla.co.il"),
        (".user", "walla.co.il", ".user", "walla.co.il"),
        ("user..name", "walla.co.il", "user..name", "walla.co.il"),
        ("user.name+tag", "walla.com", "user.name+tag", "walla.co.il"),
        ("user.name+spam", "walla.com", "user.name+spam", "walla.co.il"),
        ("user.name", "walla.com", "user.name", "walla.co.il"),
        ("u.s.e.r.n.a.m.e", "walla.com", "u.s.e.r.n.a.m.e", "walla.co.il"),
        ("u.s.e.r.n.a.m.e+tag", "walla.com", "u.s.e.r.n.a.m.e+tag", "walla.co.il"),
    ] {
        let canonical = Provider::WALLA.canonical(local.as_bytes(), domain.as_bytes()).unwrap();
        assert_eq!(std::str::from_utf8(&canonical.local).unwrap(), *expected_local, "{local}@{domain}");
        assert_eq!(std::str::from_utf8(&canonical.domain).unwrap(), *expected_domain, "{local}@{domain}");
    }
    for (local, domain, expected_local, expected_domain) in &[
        ("user-name", "yahoo.com", "user-name", "yahoo.com"),
        ("user-name-tag", "yahoo.com", "user-name-tag", "yahoo.com"),
        ("user-name-spam", "yahoo.com", "user-name-spam", "yahoo.com"),
        ("user-name-newsletter", "yahoo.com", "user-name-newsletter", "yahoo.com"),
        ("user-name-work", "yahoo.com", "user-name-work", "yahoo.com"),
        ("user-name-personal", "yahoo.com", "user-name-personal", "yahoo.com"),
        ("user-name-test123", "yahoo.com", "user-name-test123", "yahoo.com"),
        ("user-name-anything", "yahoo.com", "user-name-anything", "yahoo.com"),
        ("user-name-verylongtag", "yahoo.com", "user-name-verylongtag", "yahoo.com"),
        ("user-name-tag.with.dots", "yahoo.com", "user-name-tag.with.dots", "yahoo.com"),
        ("user-name-tag-with-hyphens", "yahoo.com", "user-name-tag-with-hyphens", "yahoo.com"),
        ("user-name-tag_with_underscores", "yahoo.com", "user-name-tag_with_underscores", "yahoo.com"),
        ("user-name-tag123", "yahoo.com", "user-name-tag123", "yahoo.com"),
        ("u-s-e-r-n-a-m-e", "yahoo.com", "u-s-e-r-n-a-m-e", "yahoo.com"),
        ("u-s-e-r-n-a-m-e-tag", "yahoo.com", "u-s-e-r-n-a-m-e-tag", "yahoo.com"),
        ("user.name", "yahoo.com", "user.name", "yahoo.com"),
        ("user.name-tag", "yahoo.com", "user.name-tag", "yahoo.com"),
        ("u.s.e.r.n.a.m.e", "yahoo.com", "u.s.e.r.n.a.m.e", "yahoo.com"),
        ("u.s.e.r.n.a.m.e-tag", "yahoo.com", "u.s.e.r.n.a.m.e-tag", "yahoo.com"),
        ("user.", "yahoo.com", "user.", "yahoo.com"),
        (".user", "yahoo.com", ".user", "yahoo.com"),
        ("user-", "yahoo.com", "user-", "yahoo.com"),
        ("user--tag", "yahoo.com", "user--tag", "yahoo.com"),
        ("user.name-tag", "yahoo.co.uk", "user.name-tag", "yahoo.com"),
        ("user.name-tag", "yahoo.ca", "user.name-tag", "yahoo.com"),
        ("user.name-tag", "ymail.com", "user.name-tag", "yahoo.com"),
        ("user.name-tag", "rocketmail.com", "user.name-tag", "yahoo.com"),
        ("user.name-tag", "yahoo.de", "user.name-tag", "yahoo.com"),
        ("user.name-tag", "yahoo.fr", "user.name-tag", "yahoo.com"),
        ("user.name-tag", "yahoo.in", "user.name-tag", "yahoo.com"),
        ("user.name-tag", "yahoo.it", "user.name-tag", "yahoo.com"),
    ] {
        let canonical = Provider::YAHOO.canonical(local.as_bytes(), domain.as_bytes()).unwrap();
        assert_eq!(std::str::from_utf8(&canonical.local).unwrap(), *expected_local, "{local}@{domain}");
        assert_eq!(std::str::from_utf8(&canonical.domain).unwrap(), *expected_domain, "{local}@{domain}");
    }
    for (local, domain, expected_local, expected_domain) in &[
        ("user.name", "yandex.ru", "user.name", "yandex.ru"),
        ("user.name+tag", "yandex.ru", "user.name+tag", "yandex.ru"),
        ("user.name-tag", "yandex.ru", "user.name-tag", "yandex.ru"),
        ("user.name_tag", "yandex.ru", "user.name_tag", "yandex.ru"),
        ("u.s.e.r.n.a.m.e", "yandex.ru", "u.s.e.r.n.a.m.e", "yandex.ru"),
        ("u-s-e-r-n-a-m-e", "yandex.ru", "u-s-e-r-n-a-m-e", "yandex.ru"),
        ("user.", "yandex.ru", "user.", "yandex.ru"),
        (".user", "yandex.ru", ".user", "yandex.ru"),
        ("user+", "yandex.ru", "user+", "yandex.ru"),
        ("user-", "yandex.ru", "user-", "yandex.ru"),
        ("user.name+tag", "yandex.ua", "user.name+tag", "yandex.ru"),
        ("user.name+tag", "yandex.kz", "user.name+tag", "yandex.ru"),
        ("user.name+tag", "yandex.com", "user.name+tag", "yandex.ru"),
        ("user.name+tag", "yandex.by", "user.name+tag", "yandex.ru"),
        ("user.name+tag", "ya.ru", "user.name+tag", "yandex.ru"),
    ] {
        let canonical = Provider::YANDEX.canonical(local.as_bytes(), domain.as_bytes()).unwrap();
        assert_eq!(std::str::from_utf8(&canonical.local).unwrap(), *expected_local, "{local}@{domain}");
        assert_eq!(std::str::from_utf8(&canonical.domain).unwrap(), *expected_domain, "{local}@{domain}");
    }
}

/// The providers' canonical domains, supported domains and `supports()`.
#[test]
fn provider_tables() {
    assert_eq!(Provider::FASTMAIL.canonical_domain, "fastmail.com");
    assert_eq!(Provider::FASTMAIL.domains, &["fastmail.com", "fastmail.fm"]);
    assert_eq!(Provider::FASTMAIL.supports(b"fastmail.com"), true, "fastmail.com");
    assert_eq!(Provider::FASTMAIL.supports(b"fastmail.fm"), true, "fastmail.fm");
    assert_eq!(Provider::FASTMAIL.supports(b"gmail.com"), false, "gmail.com");
    assert_eq!(Provider::FASTMAIL.supports(b"outlook.com"), false, "outlook.com");
    assert_eq!(Provider::FASTMAIL.supports(b"example.com"), false, "example.com");
    assert_eq!(Provider::GENERIC.canonical_domain, "");
    assert_eq!(Provider::GENERIC.domains, &[] as &[&str]);
    assert_eq!(Provider::GENERIC.supports(b"example.com"), true, "example.com");
    assert_eq!(Provider::GENERIC.supports(b"test.org"), true, "test.org");
    assert_eq!(Provider::GENERIC.supports(b"company.net"), true, "company.net");
    assert_eq!(Provider::GENERIC.supports(b"business.co.uk"), true, "business.co.uk");
    assert_eq!(Provider::GENERIC.supports(b"gmail.com"), true, "gmail.com");
    assert_eq!(Provider::GENERIC.supports(b"outlook.com"), true, "outlook.com");
    assert_eq!(Provider::GENERIC.supports(b"any-domain.com"), true, "any-domain.com");
    assert_eq!(Provider::GMAIL.canonical_domain, "gmail.com");
    assert_eq!(Provider::GMAIL.domains, &["gmail.com", "googlemail.com"]);
    assert_eq!(Provider::GMAIL.supports(b"gmail.com"), true, "gmail.com");
    assert_eq!(Provider::GMAIL.supports(b"googlemail.com"), true, "googlemail.com");
    assert_eq!(Provider::GMAIL.supports(b"outlook.com"), false, "outlook.com");
    assert_eq!(Provider::GMAIL.supports(b"yahoo.com"), false, "yahoo.com");
    assert_eq!(Provider::GMAIL.supports(b"example.com"), false, "example.com");
    assert_eq!(Provider::ICLOUD.canonical_domain, "icloud.com");
    assert_eq!(Provider::ICLOUD.domains, &["icloud.com", "me.com", "mac.com"]);
    assert_eq!(Provider::ICLOUD.supports(b"icloud.com"), true, "icloud.com");
    assert_eq!(Provider::ICLOUD.supports(b"me.com"), true, "me.com");
    assert_eq!(Provider::ICLOUD.supports(b"mac.com"), true, "mac.com");
    assert_eq!(Provider::ICLOUD.supports(b"gmail.com"), false, "gmail.com");
    assert_eq!(Provider::ICLOUD.supports(b"outlook.com"), false, "outlook.com");
    assert_eq!(Provider::ICLOUD.supports(b"example.com"), false, "example.com");
    assert_eq!(Provider::OUTLOOK.canonical_domain, "outlook.com");
    assert_eq!(
        Provider::OUTLOOK.domains,
        &[
            "outlook.com",
            "outlook.at",
            "outlook.be",
            "outlook.cl",
            "outlook.co.il",
            "outlook.co.nz",
            "outlook.co.th",
            "outlook.co.uk",
            "outlook.com.ar",
            "outlook.com.au",
            "outlook.com.br",
            "outlook.com.gr",
            "outlook.com.pe",
            "outlook.com.tr",
            "outlook.com.vn",
            "outlook.cz",
            "outlook.de",
            "outlook.dk",
            "outlook.es",
            "outlook.fr",
            "outlook.hu",
            "outlook.id",
            "outlook.ie",
            "outlook.in",
            "outlook.it",
            "outlook.jp",
            "outlook.kr",
            "outlook.lv",
            "outlook.my",
            "outlook.ph",
            "outlook.pt",
            "outlook.sa",
            "outlook.sg",
            "outlook.sk",
            "hotmail.com",
            "hotmail.at",
            "hotmail.be",
            "hotmail.ca",
            "hotmail.cl",
            "hotmail.co.il",
            "hotmail.co.nz",
            "hotmail.co.th",
            "hotmail.co.uk",
            "hotmail.com.ar",
            "hotmail.com.au",
            "hotmail.com.br",
            "hotmail.com.gr",
            "hotmail.com.mx",
            "hotmail.com.pe",
            "hotmail.com.tr",
            "hotmail.com.vn",
            "hotmail.cz",
            "hotmail.de",
            "hotmail.dk",
            "hotmail.es",
            "hotmail.fr",
            "hotmail.hu",
            "hotmail.id",
            "hotmail.ie",
            "hotmail.in",
            "hotmail.it",
            "hotmail.jp",
            "hotmail.kr",
            "hotmail.lv",
            "hotmail.my",
            "hotmail.ph",
            "hotmail.pt",
            "hotmail.sa",
            "hotmail.sg",
            "hotmail.sk",
            "live.com",
            "live.be",
            "live.co.uk",
            "live.com.ar",
            "live.com.mx",
            "live.de",
            "live.es",
            "live.eu",
            "live.fr",
            "live.it",
            "live.nl",
            "msn.com",
            "passport.com"
        ]
    );
    assert_eq!(Provider::OUTLOOK.supports(b"outlook.com"), true, "outlook.com");
    assert_eq!(Provider::OUTLOOK.supports(b"hotmail.com"), true, "hotmail.com");
    assert_eq!(Provider::OUTLOOK.supports(b"live.com"), true, "live.com");
    assert_eq!(Provider::OUTLOOK.supports(b"outlook.co.uk"), true, "outlook.co.uk");
    assert_eq!(Provider::OUTLOOK.supports(b"hotmail.co.uk"), true, "hotmail.co.uk");
    assert_eq!(Provider::OUTLOOK.supports(b"live.co.uk"), true, "live.co.uk");
    assert_eq!(Provider::OUTLOOK.supports(b"msn.com"), true, "msn.com");
    assert_eq!(Provider::OUTLOOK.supports(b"passport.com"), true, "passport.com");
    assert_eq!(Provider::OUTLOOK.supports(b"outlook.de"), true, "outlook.de");
    assert_eq!(Provider::OUTLOOK.supports(b"hotmail.fr"), true, "hotmail.fr");
    assert_eq!(Provider::OUTLOOK.supports(b"live.it"), true, "live.it");
    assert_eq!(Provider::OUTLOOK.supports(b"gmail.com"), false, "gmail.com");
    assert_eq!(Provider::OUTLOOK.supports(b"yahoo.com"), false, "yahoo.com");
    assert_eq!(Provider::OUTLOOK.supports(b"example.com"), false, "example.com");
    assert_eq!(Provider::PROTONMAIL.canonical_domain, "protonmail.com");
    assert_eq!(Provider::PROTONMAIL.domains, &["protonmail.com", "proton.me", "pm.me", "protonmail.ch"]);
    assert_eq!(Provider::PROTONMAIL.supports(b"protonmail.com"), true, "protonmail.com");
    assert_eq!(Provider::PROTONMAIL.supports(b"proton.me"), true, "proton.me");
    assert_eq!(Provider::PROTONMAIL.supports(b"pm.me"), true, "pm.me");
    assert_eq!(Provider::PROTONMAIL.supports(b"protonmail.ch"), true, "protonmail.ch");
    assert_eq!(Provider::PROTONMAIL.supports(b"gmail.com"), false, "gmail.com");
    assert_eq!(Provider::PROTONMAIL.supports(b"outlook.com"), false, "outlook.com");
    assert_eq!(Provider::PROTONMAIL.supports(b"example.com"), false, "example.com");
    assert_eq!(Provider::WALLA.canonical_domain, "walla.co.il");
    assert_eq!(Provider::WALLA.domains, &["walla.co.il", "walla.com"]);
    assert_eq!(Provider::WALLA.supports(b"walla.co.il"), true, "walla.co.il");
    assert_eq!(Provider::WALLA.supports(b"walla.com"), true, "walla.com");
    assert_eq!(Provider::WALLA.supports(b"gmail.com"), false, "gmail.com");
    assert_eq!(Provider::WALLA.supports(b"outlook.com"), false, "outlook.com");
    assert_eq!(Provider::WALLA.supports(b"yahoo.com"), false, "yahoo.com");
    assert_eq!(Provider::WALLA.supports(b"example.com"), false, "example.com");
    assert_eq!(Provider::YAHOO.canonical_domain, "yahoo.com");
    assert_eq!(
        Provider::YAHOO.domains,
        &[
            "yahoo.com",
            "yahoo.co.uk",
            "yahoo.ca",
            "yahoo.de",
            "yahoo.fr",
            "yahoo.in",
            "yahoo.it",
            "ymail.com",
            "rocketmail.com"
        ]
    );
    assert_eq!(Provider::YAHOO.supports(b"yahoo.com"), true, "yahoo.com");
    assert_eq!(Provider::YAHOO.supports(b"yahoo.co.uk"), true, "yahoo.co.uk");
    assert_eq!(Provider::YAHOO.supports(b"yahoo.ca"), true, "yahoo.ca");
    assert_eq!(Provider::YAHOO.supports(b"ymail.com"), true, "ymail.com");
    assert_eq!(Provider::YAHOO.supports(b"rocketmail.com"), true, "rocketmail.com");
    assert_eq!(Provider::YAHOO.supports(b"gmail.com"), false, "gmail.com");
    assert_eq!(Provider::YAHOO.supports(b"outlook.com"), false, "outlook.com");
    assert_eq!(Provider::YAHOO.supports(b"example.com"), false, "example.com");
    assert_eq!(Provider::YANDEX.canonical_domain, "yandex.ru");
    assert_eq!(Provider::YANDEX.domains, &["yandex.ru", "yandex.ua", "yandex.kz", "yandex.com", "yandex.by", "ya.ru"]);
    assert_eq!(Provider::YANDEX.supports(b"yandex.ru"), true, "yandex.ru");
    assert_eq!(Provider::YANDEX.supports(b"yandex.ua"), true, "yandex.ua");
    assert_eq!(Provider::YANDEX.supports(b"yandex.kz"), true, "yandex.kz");
    assert_eq!(Provider::YANDEX.supports(b"yandex.com"), true, "yandex.com");
    assert_eq!(Provider::YANDEX.supports(b"yandex.by"), true, "yandex.by");
    assert_eq!(Provider::YANDEX.supports(b"ya.ru"), true, "ya.ru");
    assert_eq!(Provider::YANDEX.supports(b"gmail.com"), false, "gmail.com");
    assert_eq!(Provider::YANDEX.supports(b"outlook.com"), false, "outlook.com");
    assert_eq!(Provider::YANDEX.supports(b"yahoo.com"), false, "yahoo.com");
    assert_eq!(Provider::YANDEX.supports(b"example.com"), false, "example.com");
}

/// `EmailTest::test_is_normalization_supported()` and `getCanonicalDomain()`.
#[test]
fn canonical_support_and_domains() {
    let supported = [
        "user@gmail.com",
        "user@googlemail.com",
        "user@outlook.com",
        "user@hotmail.com",
        "user@live.com",
        "user@outlook.co.uk",
        "user@hotmail.co.uk",
        "user@live.co.uk",
        "user@yahoo.com",
        "user@yahoo.co.uk",
        "user@yahoo.ca",
        "user@ymail.com",
        "user@rocketmail.com",
        "user@icloud.com",
        "user@me.com",
        "user@mac.com",
        "user@protonmail.com",
        "user@proton.me",
        "user@pm.me",
        "user@protonmail.ch",
        "user@fastmail.com",
        "user@fastmail.fm",
    ];
    for address in supported {
        let email = Email::new(address).unwrap();
        assert!(email.is_canonical_supported(), "{address}");
    }
    for address in ["user@example.com", "user@test.org", "user@company.net", "user@business.co.uk"] {
        assert!(!Email::new(address).unwrap().is_canonical_supported(), "{address}");
    }
    let domains: &[(&str, Option<&str>)] = &[
        ("user@gmail.com", Some("gmail.com")),
        ("user@googlemail.com", Some("gmail.com")),
        ("user@outlook.com", Some("outlook.com")),
        ("user@hotmail.com", Some("outlook.com")),
        ("user@live.com", Some("outlook.com")),
        ("user@outlook.co.uk", Some("outlook.com")),
        ("user@hotmail.co.uk", Some("outlook.com")),
        ("user@live.co.uk", Some("outlook.com")),
        ("user@yahoo.com", Some("yahoo.com")),
        ("user@yahoo.co.uk", Some("yahoo.com")),
        ("user@yahoo.ca", Some("yahoo.com")),
        ("user@ymail.com", Some("yahoo.com")),
        ("user@rocketmail.com", Some("yahoo.com")),
        ("user@icloud.com", Some("icloud.com")),
        ("user@me.com", Some("icloud.com")),
        ("user@mac.com", Some("icloud.com")),
        ("user@protonmail.com", Some("protonmail.com")),
        ("user@proton.me", Some("protonmail.com")),
        ("user@pm.me", Some("protonmail.com")),
        ("user@protonmail.ch", Some("protonmail.com")),
        ("user@fastmail.com", Some("fastmail.com")),
        ("user@fastmail.fm", Some("fastmail.com")),
        ("user@example.com", None),
        ("user@test.org", None),
        ("user@company.net", None),
        ("user@business.co.uk", None),
    ];
    for (address, expected) in domains {
        assert_eq!(Email::new(address).unwrap().canonical_domain(), *expected, "{address}");
    }
}

/// `EmailTest::test_free_email_providers()` and `test_disposable_email_providers()`.
#[test]
fn free_and_disposable_providers() {
    let free = [
        "gmail.com",
        "yahoo.com",
        "hotmail.com",
        "outlook.com",
        "live.com",
        "aol.com",
        "icloud.com",
        "protonmail.com",
        "zoho.com",
        "yandex.com",
        "mail.com",
        "gmx.com",
        "web.de",
        "tutanota.com",
        "fastmail.com",
        "hey.com",
    ];
    for domain in free {
        let lists = Lists::global();
        assert!(lists.is_on_free_list(domain.as_bytes()), "{domain}");
        assert!(!lists.is_disposable(domain.as_bytes(), domain.as_bytes()), "{domain}");
    }
    let disposable = [
        "10minutemail.com",
        "tempmail.org",
        "guerrillamail.com",
        "mailinator.com",
        "yopmail.com",
        "temp-mail.org",
        "throwaway.email",
        "getnada.com",
        "maildrop.cc",
        "sharklasers.com",
        "test.com",
    ];
    for domain in disposable {
        assert!(Lists::global().is_disposable(domain.as_bytes(), domain.as_bytes()), "{domain}");
    }
    for domain in ["company.com", "business.org", "enterprise.net", "corporation.co.uk", "organization.org"] {
        let lists = Lists::global();
        assert!(
            !lists.is_on_free_list(domain.as_bytes()) && !lists.is_disposable(domain.as_bytes(), domain.as_bytes()),
            "{domain}"
        );
    }
}
