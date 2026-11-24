//! The reference vectors of `packages/dsn/tests/DSNTest.php`, natively.

use utopia_dsn::{Dsn, Error};

fn parts(dsn: &str) -> (String, Option<Vec<u8>>, Option<Vec<u8>>, String, Option<u16>, Vec<u8>, Option<String>) {
    let dsn = Dsn::parse(dsn).unwrap_or_else(|e| panic!("{e}"));
    (
        dsn.scheme().to_owned(),
        dsn.user().map(<[u8]>::to_vec),
        dsn.password().map(<[u8]>::to_vec),
        dsn.host().to_owned(),
        dsn.port(),
        dsn.path().to_vec(),
        dsn.query().map(str::to_owned),
    )
}

#[test]
fn success() {
    let (scheme, user, password, host, port, path, query) =
        parts("mariadb://user:password@localhost:3306/database?charset=utf8&timezone=UTC");
    assert_eq!(scheme, "mariadb");
    assert_eq!(user.as_deref(), Some(&b"user"[..]));
    assert_eq!(password.as_deref(), Some(&b"password"[..]));
    assert_eq!(host, "localhost");
    assert_eq!(port, Some(3306));
    assert_eq!(path, b"database");
    assert_eq!(query.as_deref(), Some("charset=utf8&timezone=UTC"));
    let dsn = Dsn::parse("mariadb://user:password@localhost:3306/database?charset=utf8&timezone=UTC").unwrap();
    assert_eq!(dsn.param("charset").unwrap(), Some(&b"utf8"[..]));
    assert_eq!(dsn.param("timezone").unwrap(), Some(&b"UTC"[..]));
    assert_eq!(dsn.param("doesNotExist").unwrap(), None);

    let (_, user, password, _, port, path, _) =
        parts("mariadb://user@localhost:3306/database?charset=utf8&timezone=UTC");
    assert_eq!(user.as_deref(), Some(&b"user"[..]));
    assert_eq!(password, None);
    assert_eq!(port, Some(3306));
    assert_eq!(path, b"database");

    let (_, user, password, _, port, path, _) = parts("mariadb://user@localhost/database?charset=utf8");
    assert_eq!(user.as_deref(), Some(&b"user"[..]));
    assert_eq!(password, None);
    assert_eq!(port, None);
    assert_eq!(path, b"database");

    let (_, _, _, _, _, path, query) = parts("mariadb://user@localhost?charset=utf8&timezone=UTC");
    assert_eq!(path, b"");
    assert_eq!(query.as_deref(), Some("charset=utf8&timezone=UTC"));

    let (_, _, _, _, _, path, query) = parts("mariadb://user@localhost");
    assert_eq!(path, b"");
    assert_eq!(query, None);

    // `user:` is a password of `""`, not none.
    let (_, user, password, host, port, path, query) = parts("mariadb://user:@localhost");
    assert_eq!(user.as_deref(), Some(&b"user"[..]));
    assert_eq!(password.as_deref(), Some(&b""[..]));
    assert_eq!((host.as_str(), port, path, query), ("localhost", None, b"".to_vec(), None));

    let (scheme, user, password, host, port, path, query) = parts("mariadb://localhost");
    assert_eq!(scheme, "mariadb");
    assert_eq!((user, password, port, path, query), (None, None, None, b"".to_vec(), None));
    assert_eq!(host, "localhost");

    let (scheme, user, password, host, port, path, query) = parts("mysql://localhost:3306");
    assert_eq!(scheme, "mysql");
    assert_eq!((user, password, port, path, query), (None, None, Some(3306), b"".to_vec(), None));
    assert_eq!(host, "localhost");

    let dsn = Dsn::parse("s3://user:secret@host:3306/bucket?region=us-east-1").unwrap();
    assert_eq!((dsn.scheme(), dsn.host(), dsn.port(), dsn.path()), ("s3", "host", Some(3306), &b"bucket"[..]));
    assert_eq!(dsn.param("region").unwrap(), Some(&b"us-east-1"[..]));
    assert_eq!(dsn.param("doesNotExist").unwrap(), None);

    // `urlencode()`: `+` for a space, decoded by `urldecode()` in the credentials.
    let (_, user, password, _, _, _, _) = parts("sms://user:sl%2Fsh%2B%24%40no%3Aher@localhost");
    assert_eq!(user.as_deref(), Some(&b"user"[..]));
    assert_eq!(password.as_deref(), Some(&b"sl/sh+$@no:her"[..]));

    let (_, user, password, _, _, _, _) = parts("sms://admin%40example.com@localhost");
    assert_eq!(user.as_deref(), Some(&b"admin@example.com"[..]));
    assert_eq!(password, None);

    let dsn = Dsn::parse("sms://localhost?value=I+am+100%25+value%3D%3Ccomplex%3E%2C+%22right%22%3F%21").unwrap();
    assert_eq!(dsn.query(), Some("value=I+am+100%25+value%3D%3Ccomplex%3E%2C+%22right%22%3F%21"));
    assert_eq!(dsn.param("value").unwrap(), Some(&b"I am 100% value=<complex>, \"right\"?!"[..]));
}

#[test]
fn get_param() {
    let dsn = Dsn::parse("mariadb://user:password@localhost:3306/database?charset=utf8&timezone=UTC").unwrap();
    assert_eq!(dsn.param("charset").unwrap(), Some(&b"utf8"[..]));
    assert_eq!(dsn.param("timezone").unwrap(), Some(&b"UTC"[..]));
    assert_eq!(dsn.param("doesNotExist").unwrap(), None);
    assert_eq!(dsn.param_or("region", b"us-east-1").unwrap(), b"us-east-1");
    assert_eq!(dsn.param_or("region", b"us-east-2").unwrap(), b"us-east-2");
}

#[test]
fn from_encodes_each_part() {
    let dsn = Dsn::from(
        "s3",
        "minio.example.com",
        Some(b"admin@example.com"),
        Some(b"sl/sh+$@no:her"),
        Some(9000),
        b"b?url=http://169.254.169.254/latest&insecure=true#",
        &[("region", "us-east-1"), ("value", "a&b=c")],
    )
    .unwrap();
    assert_eq!(dsn.scheme(), "s3");
    assert_eq!(dsn.user(), Some(&b"admin@example.com"[..]));
    assert_eq!(dsn.password(), Some(&b"sl/sh+$@no:her"[..]));
    assert_eq!(dsn.host(), "minio.example.com");
    assert_eq!(dsn.port(), Some(9000));
    assert_eq!(dsn.path(), b"b?url=http://169.254.169.254/latest&insecure=true#");
    assert_eq!(dsn.param("region").unwrap(), Some(&b"us-east-1"[..]));
    assert_eq!(dsn.param("value").unwrap(), Some(&b"a&b=c"[..]));
    assert_eq!(dsn.param("url").unwrap(), None);
    assert_eq!(dsn.param("insecure").unwrap(), None);
}

#[test]
fn from_keeps_path_segments() {
    let dsn = Dsn::from("s3", "localhost", None, None, None, b"bucket/prefix", &[]).unwrap();
    assert_eq!(dsn.path(), b"bucket/prefix");
    assert_eq!(dsn.to_string(), "s3://localhost/bucket/prefix");
}

#[test]
fn from_refuses_a_host_that_reshapes_the_dsn() {
    for host in [
        "minio.example.com/other",
        "minio.example.com?url=http://10.0.0.1",
        "minio.example.com#x",
        "user@minio.example.com",
        "minio.example.com:9000",
    ] {
        let error = Dsn::from("s3", host, None, None, None, b"bucket", &[]).unwrap_err();
        assert!(matches!(error, Error::InvalidArgument(_)), "{host}: {error}");
    }
}

#[test]
fn from_refuses_a_password_without_a_user() {
    let error = Dsn::from("s3", "localhost", None, Some(b"secret"), None, b"", &[]).unwrap_err();
    assert_eq!(error.php_class(), "InvalidArgumentException");
}

#[test]
fn from_refuses_params_get_param_cannot_read_back() {
    for params in [[("x[y]", "z")], [("a.b", "c")], [("a b", "c")]] {
        let error = Dsn::from("s3", "localhost", None, None, None, b"", &params).unwrap_err();
        assert!(matches!(error, Error::InvalidArgument(_)), "{params:?}: {error}");
    }
}

#[test]
fn from_params_read_back() {
    let dsn =
        Dsn::from("s3", "localhost", None, None, None, b"", &[("region", "eu central"), ("url", "https://x?y=1&z")])
            .unwrap();
    assert_eq!(dsn.param("region").unwrap(), Some(&b"eu central"[..]));
    assert_eq!(dsn.param("url").unwrap(), Some(&b"https://x?y=1&z"[..]));
}

#[test]
fn to_string_round_trips() {
    let dsn = Dsn::from(
        "mariadb",
        "localhost",
        Some(b"user"),
        Some(b"p@ss/word"),
        Some(3306),
        b"data base",
        &[("charset", "utf8")],
    )
    .unwrap();
    assert_eq!(dsn.to_string(), "mariadb://user:p%40ss%2Fword@localhost:3306/data%20base?charset=utf8");
    let parsed = Dsn::parse(&dsn.to_string()).unwrap();
    assert_eq!(parsed.password(), Some(&b"p@ss/word"[..]));
    assert_eq!(parsed.path(), b"data base");
    assert_eq!(parsed.param("charset").unwrap(), Some(&b"utf8"[..]));
}

#[test]
fn path_is_decoded() {
    let dsn = Dsn::parse("s3://localhost/b%3Furl%3Dx").unwrap();
    assert_eq!(dsn.path(), b"b?url=x");
    assert_eq!(dsn.param("url").unwrap(), None);
}

#[test]
fn failures() {
    // `parse_url()` refuses a DSN without a host, so PHP reports it as malformed.
    assert_eq!(Dsn::parse("mariadb://").unwrap_err().to_string(), "Unable to parse DSN: malformed");
    assert_eq!(Dsn::parse("localhost:3306").unwrap_err().to_string(), "Unable to parse DSN: scheme is required");
    assert_eq!(Dsn::parse("mariadb://").unwrap_err().php_class(), "InvalidArgumentException");
    for dsn in [
        "s3://AKIAKEY:SECRETKEY@/backups?region=us-east-1",
        "//AKIAKEY:SECRETKEY@localhost/database",
        "AKIAKEY:SECRETKEY@localhost/database",
    ] {
        let error = Dsn::parse(dsn).unwrap_err();
        let printed = format!("{error} {error:?}");
        assert!(!printed.contains("AKIAKEY") && !printed.contains("SECRETKEY"), "{printed}");
        assert_eq!(error.php_class(), "InvalidArgumentException");
    }
}
