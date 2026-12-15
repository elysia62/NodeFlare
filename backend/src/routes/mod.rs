pub mod admin;
pub mod auth;
pub mod public;
pub mod registration;
pub mod remote;
pub mod site;

use crate::models::ApiError;
use axum::Json;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

#[derive(Debug)]
pub struct ApiResponse {
    status: StatusCode,
    message: String,
    /// Seconds a throttled caller should wait, sent as `Retry-After`.
    retry_after: Option<u64>,
}

impl ApiResponse {
    pub fn error(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            retry_after: None,
        }
    }

    /// A `429` that tells the caller when it may retry.
    pub fn throttled(message: impl Into<String>, seconds: u64) -> Self {
        Self {
            retry_after: Some(seconds.max(1)),
            ..Self::error(StatusCode::TOO_MANY_REQUESTS, message)
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::error(StatusCode::BAD_REQUEST, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::error(StatusCode::UNAUTHORIZED, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::error(StatusCode::FORBIDDEN, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::error(StatusCode::NOT_FOUND, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::error(StatusCode::CONFLICT, message)
    }

    pub fn unprocessable(message: impl Into<String>) -> Self {
        Self::error(StatusCode::UNPROCESSABLE_ENTITY, message)
    }

    pub fn internal(error: impl std::fmt::Display) -> Self {
        tracing::error!(error = %error, "request failed");
        Self::error(StatusCode::INTERNAL_SERVER_ERROR, "服务器内部错误")
    }
}

impl IntoResponse for ApiResponse {
    fn into_response(self) -> Response {
        let mut response = (self.status, Json(ApiError::new(self.message))).into_response();
        if let Some(seconds) = self.retry_after
            && let Ok(value) = axum::http::HeaderValue::from_str(&seconds.to_string())
        {
            response
                .headers_mut()
                .insert(axum::http::header::RETRY_AFTER, value);
        }
        response
    }
}

pub fn bearer_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

pub fn bearer_or_cookie(headers: &HeaderMap) -> Option<String> {
    bearer_token(headers).or_else(|| cookie(headers, "nodeflare_admin"))
}

pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .map(str::trim)
        .find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == name).then(|| value.to_string())
        })
}

pub fn hostname(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<axum::http::uri::Authority>().ok())
        .filter(|authority| !authority.as_str().contains('@'))
        .map(|authority| {
            authority
                .host()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_string()
        })
}

fn trusted_proxy(address: std::net::IpAddr, trusted: &[ipnet::IpNet]) -> bool {
    let canonical = address.to_canonical();
    trusted.iter().any(|network| network.contains(&canonical))
}

pub fn client_ip(
    headers: &HeaderMap,
    peer: std::net::SocketAddr,
    trusted: &[ipnet::IpNet],
) -> String {
    let peer_ip = peer.ip().to_canonical();
    if !trusted_proxy(peer_ip, trusted) {
        return peer_ip.to_string();
    }
    // Walk X-Forwarded-For from right to left so client-supplied garbage or
    // oversized prefixes on the left cannot force a fallback to `peer_ip`.
    let values = headers
        .get_all("x-forwarded-for")
        .iter()
        .collect::<Vec<_>>();
    let mut last_valid = None;
    let mut trusted_hops = 0usize;
    for value in values.into_iter().rev() {
        let Ok(value) = value.to_str() else {
            return last_valid.unwrap_or(peer_ip).to_string();
        };
        for raw in value.rsplit(',') {
            let Ok(address) = raw.trim().parse::<std::net::IpAddr>() else {
                return last_valid.unwrap_or(peer_ip).to_string();
            };
            let canonical = address.to_canonical();
            if !trusted_proxy(canonical, trusted) {
                return canonical.to_string();
            }
            last_valid = Some(canonical);
            trusted_hops += 1;
            if trusted_hops >= 32 {
                return canonical.to_string();
            }
        }
    }
    last_valid.unwrap_or(peer_ip).to_string()
}

pub fn request_is_secure(
    headers: &HeaderMap,
    peer: std::net::SocketAddr,
    trusted: &[ipnet::IpNet],
) -> bool {
    trusted_proxy(peer.ip(), trusted)
        && headers
            .get_all("x-forwarded-proto")
            .iter()
            .rev()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.rsplit(','))
            .map(str::trim)
            .find(|value| !value.is_empty())
            .is_some_and(|value| value.eq_ignore_ascii_case("https"))
}

pub fn admin_cookie(token: &str, max_age: i64, secure: bool) -> String {
    format!(
        "nodeflare_admin={token}; Path=/; Max-Age={max_age}; HttpOnly; SameSite=Strict{}",
        if secure { "; Secure" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    #[test]
    fn parses_ipv6_host_without_splitting_the_address() {
        for (value, expected) in [
            ("example.com:2206", Some("example.com")),
            ("[::1]:2206", Some("::1")),
            ("[2001:db8::1]", Some("2001:db8::1")),
            ("admin@example.com", None),
            ("[::1", None),
            ("example.com/path", None),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(
                axum::http::header::HOST,
                HeaderValue::from_str(value).unwrap(),
            );
            assert_eq!(hostname(&headers).as_deref(), expected, "{value}");
        }
    }

    #[test]
    fn trusted_proxy_uses_the_normalized_forwarded_chain() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.7, 192.0.2.10"),
        );
        let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 12345);
        let trusted = [
            "127.0.0.1/32".parse().unwrap(),
            "192.0.2.0/24".parse().unwrap(),
        ];
        assert_eq!(client_ip(&headers, peer, &trusted), "203.0.113.7");
    }

    #[test]
    fn public_peers_cannot_spoof_forwarded_headers() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.7"));
        headers.insert("x-real-ip", HeaderValue::from_static("203.0.113.8"));
        headers.insert("cf-connecting-ip", HeaderValue::from_static("203.0.113.9"));
        let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 20)), 12345);
        let trusted = ["127.0.0.1/32".parse().unwrap()];
        assert_eq!(client_ip(&headers, peer, &trusted), "198.51.100.20");
    }

    #[test]
    fn spoofable_vendor_headers_are_ignored() {
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", HeaderValue::from_static("203.0.113.7"));
        headers.insert("cf-connecting-ip", HeaderValue::from_static("198.51.100.9"));
        let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 12345);
        let trusted = ["127.0.0.1/32".parse().unwrap()];
        assert_eq!(client_ip(&headers, peer, &trusted), "127.0.0.1");
    }

    #[test]
    fn malformed_or_long_client_xff_prefix_cannot_spoof_proxy_ip() {
        let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 12345);
        let trusted = ["127.0.0.1/32".parse().unwrap()];

        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("not-an-ip, 203.0.113.9"),
        );
        assert_eq!(client_ip(&headers, peer, &trusted), "203.0.113.9");

        let long_prefix = (0..40)
            .map(|i| format!("198.51.100.{}", i % 250))
            .collect::<Vec<_>>()
            .join(", ");
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_str(&format!("{long_prefix}, 203.0.113.11")).unwrap(),
        );
        assert_eq!(client_ip(&headers, peer, &trusted), "203.0.113.11");
    }

    #[test]
    fn ipv4_mapped_ipv6_peer_matches_ipv4_trusted_proxy_and_rightmost_proto() {
        let mapped = Ipv4Addr::LOCALHOST.to_ipv6_mapped();
        let peer = SocketAddr::new(IpAddr::V6(mapped), 12345);
        let trusted = ["127.0.0.1/32".parse().unwrap()];

        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.7"));
        headers.insert("x-forwarded-proto", HeaderValue::from_static("http, https"));
        assert_eq!(client_ip(&headers, peer, &trusted), "203.0.113.7");
        assert!(request_is_secure(&headers, peer, &trusted));

        headers.insert("x-forwarded-proto", HeaderValue::from_static("https, http"));
        assert!(!request_is_secure(&headers, peer, &trusted));
    }

    #[test]
    fn reads_cookies_across_multiple_cookie_headers() {
        let mut headers = HeaderMap::new();
        headers.append(
            axum::http::header::COOKIE,
            HeaderValue::from_static("other=1"),
        );
        headers.append(
            axum::http::header::COOKIE,
            HeaderValue::from_static("nodeflare_admin=secret-token"),
        );
        assert_eq!(
            cookie(&headers, "nodeflare_admin").as_deref(),
            Some("secret-token")
        );
    }
}
