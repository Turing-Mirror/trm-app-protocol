use super::{secret, secret_eq, ErrorCode, LanError};
use url::Url;

/// allowed_hosts contains full origins configured for this listener, including scheme.
/// Host itself has no scheme; never populate this list from untrusted request headers.
pub fn check_origin(
    host_header: &str,
    origin_header: Option<&str>,
    allowed_hosts: &[&str],
) -> Result<(), ErrorCode> {
    let reject = ErrorCode::OriginRejected;
    let origin = parse_origin(origin_header.ok_or(reject)?).ok_or(reject)?;
    if host_header.is_empty()
        || host_header.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '/' | '\\' | '@' | '?' | '#' | '%' | ',')
        })
    {
        return Err(reject);
    }
    let host = parse_origin(&format!("{}://{host_header}", origin.scheme())).ok_or(reject)?;
    if host.origin() != origin.origin() {
        return Err(reject);
    }
    if allowed_hosts
        .iter()
        .any(|allowed| parse_origin(allowed).is_some_and(|url| url.origin() == origin.origin()))
    {
        Ok(())
    } else {
        Err(reject)
    }
}

fn parse_origin(value: &str) -> Option<Url> {
    if value
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\\' | '%' | ','))
    {
        return None;
    }
    let (scheme, authority) = value.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || authority.is_empty()
        || authority.contains(['/', '?', '#', '@'])
        || authority.ends_with(':')
    {
        return None;
    }
    let url = Url::parse(value).ok()?;
    (url.has_host() && url.username().is_empty() && url.password().is_none()).then_some(url)
}

/// Retain this object in the product's authenticated browser session.
/// It intentionally has no Deserialize implementation.
pub struct CsrfSession {
    token: String,
}

impl CsrfSession {
    pub fn new() -> Result<Self, LanError> {
        Ok(Self { token: secret()? })
    }

    /// Return from the authenticated session endpoint; keep only in browser memory.
    pub fn token(&self) -> &str {
        &self.token
    }
}

pub fn verify_csrf(session: &CsrfSession, token: Option<&str>) -> Result<(), ErrorCode> {
    if token.is_some_and(|token| secret_eq(session.token(), token)) {
        Ok(())
    } else {
        Err(ErrorCode::CsrfRejected)
    }
}

/// The first eight instance characters must be ASCII letters, digits or hyphens.
pub fn cookie_name(product: &str, instance: &str) -> Result<String, ErrorCode> {
    let valid = |value: &str| {
        !value.is_empty()
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    };
    let prefix = instance.get(..8).ok_or(ErrorCode::InvalidDevice)?;
    if !valid(product) || !valid(prefix) {
        return Err(ErrorCode::InvalidDevice);
    }
    Ok(format!("trm_{product}_{prefix}"))
}

/// Host-only session cookie. No Domain attribute is emitted.
pub fn set_cookie(name: &str, value: &str, https: bool) -> Result<String, ErrorCode> {
    let name_valid = !name.is_empty()
        && name.bytes().all(|c| {
            c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_~".contains(&c) || c == 0x60 || c == b'|'
        });
    let value_valid = !value.is_empty()
        && value.bytes().all(|c| {
            c == 0x21
                || (0x23..=0x2b).contains(&c)
                || (0x2d..=0x3a).contains(&c)
                || (0x3c..=0x5b).contains(&c)
                || (0x5d..=0x7e).contains(&c)
        });
    if !name_valid || !value_valid {
        return Err(ErrorCode::InvalidDevice);
    }
    Ok(format!(
        "{name}={value}; HttpOnly; SameSite=Strict; Path=/{}",
        if https { "; Secure" } else { "" }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_checks_scheme_host_port_missing_and_case() {
        let allowed = ["https://example.test:8443"];
        assert_eq!(
            check_origin(
                "EXAMPLE.test:8443",
                Some("HTTPS://Example.TEST:8443"),
                &allowed
            ),
            Ok(())
        );
        for origin in [
            None,
            Some("null"),
            Some("http://example.test:8443"),
            Some("https://example.test:8444"),
            Some("https://another.test:8443"),
            Some("https://example.test:8443/"),
            Some("https://example.test:8443/path"),
            Some("https://user@example.test:8443"),
            Some("https://example.test:8443?"),
            Some("https://example.test:8443#"),
            Some("https://example.test:8443 https://evil.test"),
            Some("https://example.test:8443\r\n"),
        ] {
            assert_eq!(
                check_origin("example.test:8443", origin, &allowed),
                Err(ErrorCode::OriginRejected)
            );
        }
        assert!(check_origin("evil.test:8443", Some(allowed[0]), &allowed).is_err());
        assert!(check_origin("example.test:8443", Some(allowed[0]), &[]).is_err());
        assert!(check_origin("https://example.test:8443", Some(allowed[0]), &allowed).is_err());
        assert_eq!(
            check_origin(
                "example.test:443",
                Some("https://example.test"),
                &["https://example.test"]
            ),
            Ok(())
        );
        assert_eq!(
            check_origin(
                "[::1]:8443",
                Some("https://[::1]:8443"),
                &["https://[::1]:8443"]
            ),
            Ok(())
        );
    }

    #[test]
    fn csrf_is_bound_to_the_session_and_case_sensitive() {
        let first = CsrfSession::new().unwrap();
        let second = CsrfSession::new().unwrap();
        assert_eq!(verify_csrf(&first, Some(first.token())), Ok(()));
        assert_eq!(
            verify_csrf(&second, Some(first.token())),
            Err(ErrorCode::CsrfRejected)
        );
        assert_eq!(verify_csrf(&first, None), Err(ErrorCode::CsrfRejected));
        assert_eq!(verify_csrf(&first, Some("")), Err(ErrorCode::CsrfRejected));
        let fixed = CsrfSession {
            token: "abc123".into(),
        };
        assert_eq!(
            verify_csrf(&fixed, Some("ABC123")),
            Err(ErrorCode::CsrfRejected)
        );
    }

    #[test]
    fn cookies_are_instance_specific_host_only_and_transport_aware() {
        let first = cookie_name("rvc", "12345678-rest").unwrap();
        let second = cookie_name("rvc", "abcdefgh-rest").unwrap();
        assert_ne!(first, second);
        assert_eq!(first, "trm_rvc_12345678");
        let plain = set_cookie(&first, "token", false).unwrap();
        assert_eq!(
            plain,
            "trm_rvc_12345678=token; HttpOnly; SameSite=Strict; Path=/"
        );
        assert_eq!(
            set_cookie(&first, "token", true).unwrap(),
            format!("{plain}; Secure")
        );
        assert!(!plain.contains("Domain"));
        assert!(cookie_name("invalid;name", "abcdefgh").is_err());
        assert!(cookie_name("rvc", "short").is_err());
        assert!(set_cookie("valid", "a; Domain=evil.test", true).is_err());
        assert!(set_cookie("bad\r\nname", "value", false).is_err());
    }
}
