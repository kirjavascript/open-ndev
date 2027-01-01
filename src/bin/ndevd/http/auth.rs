use super::{random, Error};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::io;
use std::net::{Ipv6Addr, SocketAddr};
use std::sync::Arc;

pub(super) struct Access {
    origins: Vec<String>,
    token: String,
    session: String,
}

fn proxy_origin(origin: &str) -> bool {
    let Some(authority) = origin.strip_prefix("https://") else {
        return false;
    };
    let Ok(parsed) = authority.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    let host = parsed.host();
    if let Some(port) = parsed.port_u16() {
        if port == 0 || authority != format!("{host}:{port}") {
            return false;
        }
    } else if authority != host {
        return false;
    }
    if let Some(ip) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return ip.parse::<Ipv6Addr>().is_ok();
    }
    host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn matches_secret(actual: &str, expected: &str) -> bool {
    actual.len() == expected.len()
        && actual
            .bytes()
            .zip(expected.bytes())
            .fold(0u8, |diff, (a, b)| diff | std::hint::black_box(a ^ b))
            == 0
}

fn single<'a>(headers: &'a HeaderMap, key: &'static str) -> Option<&'a str> {
    let mut values = headers.get_all(key).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

impl Access {
    pub(super) fn new(
        addr: SocketAddr,
        origin: Option<String>,
    ) -> io::Result<(Self, Option<String>)> {
        let origins = match origin {
            Some(origin) if proxy_origin(&origin) => vec![origin],
            Some(_) => return Err(io::Error::other("Expected --origin https://host[:port]")),
            None => {
                let ip = match addr {
                    SocketAddr::V4(a) => a.ip().to_string(),
                    SocketAddr::V6(a) => format!("[{}]", a.ip()),
                };
                let port = if addr.port() == 80 {
                    String::new()
                } else {
                    format!(":{}", addr.port())
                };
                vec![
                    format!("http://{ip}{port}"),
                    format!("http://localhost{port}"),
                ]
            }
        };
        if origins[0].starts_with("http://") {
            return Ok((
                Self {
                    origins,
                    token: String::new(),
                    session: String::new(),
                },
                None,
            ));
        }
        let (token, generated) = match std::env::var("NDEV_HTTP_TOKEN") {
            Ok(token) if token.len() >= 32 && token.bytes().all(|b| b.is_ascii_graphic()) => {
                (token, None)
            }
            Err(std::env::VarError::NotPresent) => {
                let token = random()?;
                (token.clone(), Some(token))
            }
            _ => {
                return Err(io::Error::other(
                    "NDEV_HTTP_TOKEN requires at least 32 non-space printable ASCII characters",
                ))
            }
        };
        Ok((
            Self {
                origins,
                token,
                session: random()?,
            },
            generated,
        ))
    }

    pub(super) fn requires_login(&self) -> bool {
        self.origins[0].starts_with("https://")
    }

    pub(super) fn cookie(&self) -> String {
        let secure = if self.origins[0].starts_with("https://") {
            "; Secure"
        } else {
            ""
        };
        format!(
            "ndev_session={}; Path=/api/v1; HttpOnly; SameSite=Strict{secure}",
            self.session
        )
    }

    fn authorize(&self, request: &Request) -> Result<(), Error> {
        let headers = request.headers();
        let forbidden = Error(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Invalid host, origin or X-Ndev header",
        );
        let host = single(headers, "host").ok_or(forbidden)?;
        let origin = self
            .origins
            .iter()
            .find(|o| o.split_once("://").unwrap().1 == host)
            .ok_or(forbidden)?;
        let has_origin = headers.contains_key(header::ORIGIN);
        if (has_origin && single(headers, "origin") != Some(origin.as_str()))
            || request
                .uri()
                .authority()
                .is_some_and(|a| a.as_str() != host)
        {
            return Err(forbidden);
        }
        let post = request.method() == Method::POST;
        if post && single(headers, "x-ndev") != Some("1") {
            return Err(forbidden);
        }
        let path = request.uri().path();
        if !self.requires_login() || matches!(path, "/" | "/app.js" | "/style.css") {
            return Ok(());
        }
        if headers.contains_key(header::AUTHORIZATION) {
            if single(headers, "authorization")
                .and_then(|s| s.strip_prefix("Bearer "))
                .is_some_and(|s| matches_secret(s, &self.token))
            {
                return Ok(());
            }
        } else if path != "/api/v1/session"
            && single(headers, "cookie").is_some_and(|s| {
                s.split(';').any(|part| {
                    part.trim()
                        .strip_prefix("ndev_session=")
                        .is_some_and(|v| matches_secret(v, &self.session))
                })
            })
        {
            if post && !has_origin {
                return Err(forbidden);
            }
            return Ok(());
        }
        Err(Error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Session required",
        ))
    }
}

pub(super) async fn check(
    State(access): State<Arc<Access>>,
    request: Request,
    next: Next,
) -> Response {
    let mut response = match access.authorize(&request) {
        Ok(()) => next.run(request).await,
        Err(err) => err.into_response(),
    };
    let status = response.status();
    if (status.is_client_error() || status.is_server_error())
        && response
            .headers()
            .get(header::CONTENT_TYPE)
            .is_none_or(|v| v != "application/json")
    {
        response = Error(
            status,
            "invalid_request",
            status.canonical_reason().unwrap_or("Request failed"),
        )
        .into_response();
    }
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    headers.insert(header::CONTENT_SECURITY_POLICY, "default-src 'self'; base-uri 'none'; frame-ancestors 'none'; object-src 'none'; form-action 'self'".parse().unwrap());
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    #[test]
    fn proxy_requires_https_authority_only() {
        for origin in [
            "https://console.test",
            "https://console.test:8843",
            "https://[::1]:8443",
        ] {
            assert!(proxy_origin(origin), "{origin}");
        }
        for origin in [
            "http://console.test",
            "https://",
            "https://user@host",
            "https://host/",
            "https://host?x",
            "https://host#x",
            "https://*.example",
            "https://a..b",
            "https://host:0",
            "https://host:65536",
            "https://host:",
        ] {
            assert!(!proxy_origin(origin), "{origin}");
        }
    }

    #[test]
    fn loopback_needs_no_token_but_checks_browser_requests() {
        let (a, token) = Access::new("127.0.0.1:8080".parse().unwrap(), None).unwrap();
        assert!(token.is_none());
        let mut req = Request::post("/api/v1/launcher")
            .header("host", "127.0.0.1:8080")
            .body(Body::empty())
            .unwrap();
        assert!(a.authorize(&req).is_err());
        req.headers_mut().insert("x-ndev", "1".parse().unwrap());
        a.authorize(&req).unwrap();
        req.headers_mut()
            .insert(header::ORIGIN, "http://other.test".parse().unwrap());
        assert!(a.authorize(&req).is_err());
        req.headers_mut().remove(header::ORIGIN);
        req.headers_mut()
            .insert(header::HOST, "other.test".parse().unwrap());
        assert!(a.authorize(&req).is_err());
    }

    #[test]
    fn login_requires_bearer_and_cookie_posts_require_same_origin() {
        let access = Access {
            origins: vec!["https://console.test:8843".into()],
            token: "test-token".into(),
            session: "test-session".into(),
        };
        let mut request = axum::http::Request::post("/api/v1/session")
            .header("host", "console.test:8843")
            .header("x-ndev", "1")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            access.authorize(&request).unwrap_err().0,
            StatusCode::UNAUTHORIZED
        );
        request
            .headers_mut()
            .insert(header::AUTHORIZATION, "Bearer test-token".parse().unwrap());
        access.authorize(&request).unwrap();
        request.headers_mut().insert(
            header::ORIGIN,
            "https://console.test:88430".parse().unwrap(),
        );
        assert!(access.authorize(&request).is_err());
        request
            .headers_mut()
            .insert(header::ORIGIN, access.origins[0].parse().unwrap());
        request
            .headers_mut()
            .append(header::HOST, "evil.test".parse().unwrap());
        assert!(access.authorize(&request).is_err());
        let cookie = access.cookie();
        for flag in ["HttpOnly", "SameSite=Strict", "Secure"] {
            assert!(cookie.contains(flag));
        }
        assert!(!cookie.contains(&access.token));
        let headers = request.headers_mut();
        headers.insert(header::HOST, "console.test:8843".parse().unwrap());
        headers.remove(header::AUTHORIZATION);
        headers.insert(
            header::COOKIE,
            cookie.split(';').next().unwrap().parse().unwrap(),
        );
        assert!(access.authorize(&request).is_err());
        *request.uri_mut() = "/api/v1/runs".parse().unwrap();
        access.authorize(&request).unwrap();
        request.headers_mut().remove("x-ndev");
        assert!(access.authorize(&request).is_err());
        request.headers_mut().insert("x-ndev", "1".parse().unwrap());
        request.headers_mut().remove(header::ORIGIN);
        assert!(access.authorize(&request).is_err());
    }
}
