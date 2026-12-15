use axum::{
    extract::{Request, State},
    http::{HeaderName, HeaderValue, Method, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::sync::Arc;

use crate::AppState;
use crate::routes::{ApiResponse, bearer_token, cookie};

fn business_write(method: &Method, path: &str) -> bool {
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
        && !matches!(
            path,
            "/api/admin/login"
                | "/api/admin/logout"
                | "/api/turnstile/verify"
                | "/api/admin/database/restart"
        )
}

pub async fn database_activity(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    let access = if business_write(request.method(), request.uri().path()) {
        state.database_activity.write()
    } else {
        state.database_activity.read()
    };
    let _access = match access {
        Ok(access) => access,
        Err(error) => return error.into_response(),
    };
    next.run(request).await
}

fn same_origin_cookie_request(method: &Method, headers: &axum::http::HeaderMap) -> bool {
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return true;
    }
    if let Some(site) = headers
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        && !site.eq_ignore_ascii_case("same-origin")
        && !site.eq_ignore_ascii_case("none")
    {
        return false;
    }
    if let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
    {
        let Ok(url) = url::Url::parse(origin) else {
            return false;
        };
        let Some(origin_host) = url.host_str() else {
            return false;
        };
        let Some(host_header) = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<axum::http::uri::Authority>().ok())
        else {
            return false;
        };
        let origin_host = origin_host.trim_start_matches('[').trim_end_matches(']');
        let expected_host = host_header
            .host()
            .trim_start_matches('[')
            .trim_end_matches(']');
        if !origin_host.eq_ignore_ascii_case(expected_host) {
            return false;
        }
        if let Some(expected_port) = host_header.port_u16()
            && url.port_or_known_default() != Some(expected_port)
        {
            return false;
        }
    }
    true
}

pub async fn auth_middleware(
    State(state): State<Arc<AppState>>,
    mut request: Request,
    next: Next,
) -> Response {
    let (token, from_cookie) = if let Some(token) = bearer_token(request.headers()) {
        (token, false)
    } else if let Some(token) = cookie(request.headers(), "nodeflare_admin") {
        (token, true)
    } else {
        return ApiResponse::unauthorized("请先登录").into_response();
    };
    if from_cookie && !same_origin_cookie_request(request.method(), request.headers()) {
        return ApiResponse::forbidden("跨源请求被拒绝").into_response();
    }
    match crate::db::session_identity(&state.db, &token).await {
        Ok(Some(identity)) => {
            request.extensions_mut().insert(AuthenticatedUser {
                username: identity.username,
                session_id: identity.id,
            });
            let invalidate = business_write(request.method(), request.uri().path());
            let response = next.run(request).await;
            if invalidate {
                state.snapshots.clear().await;
            }
            response
        }
        Ok(None) => ApiResponse::unauthorized("登录状态已过期").into_response(),
        Err(error) => ApiResponse::internal(error).into_response(),
    }
}

#[derive(Clone)]
pub struct AuthenticatedUser {
    pub username: String,
    pub session_id: String,
}

pub async fn security_headers(request: Request, next: Next) -> Response {
    let api_response = request.uri().path().starts_with("/api/");
    let mut response = next.run(request).await;
    let theme = response
        .extensions()
        .get::<crate::routes::site::SandboxedTheme>()
        .is_some();
    let headers = response.headers_mut();
    if api_response {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store, max-age=0"),
        );
        headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    }
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    if !theme {
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    }
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    headers.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(if theme {
            "sandbox allow-scripts; default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: https:; connect-src 'none'; frame-src 'none'; font-src 'self' data:; object-src 'none'; base-uri 'self'; frame-ancestors 'self'; form-action 'none'"
        } else {
            "default-src 'self'; script-src 'self' https://challenges.cloudflare.com; style-src 'self' 'unsafe-inline'; img-src 'self' data: https:; connect-src 'self' ws: wss:; frame-src 'self' https://challenges.cloudflare.com; font-src 'self' data:; object-src 'none'; base-uri 'self'; frame-ancestors 'none'; form-action 'self'"
        }),
    );
    response
}

/// Once a maintenance handler starts, keep its guards alive through completion,
/// including blocking ZIP work, even if the HTTP client disconnects.
pub async fn finish_maintenance(request: Request, next: Next) -> Response {
    match tokio::spawn(async move { next.run(request).await }).await {
        Ok(response) => response,
        Err(error) => ApiResponse::internal(error).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_migration_allows_login_and_restart_but_not_business_changes() {
        assert!(!business_write(&Method::POST, "/api/admin/login"));
        assert!(!business_write(
            &Method::POST,
            "/api/admin/database/restart"
        ));
        assert!(!business_write(&Method::GET, "/api/admin/database"));
        assert!(business_write(&Method::PATCH, "/api/admin/settings"));
        assert!(business_write(&Method::POST, "/api/admin/remote/task"));
        assert!(business_write(&Method::DELETE, "/api/admin/servers/node"));
    }

    #[test]
    fn cookie_csrf_rejects_same_site_and_mismatched_origin_mutations() {
        use axum::http::HeaderMap;
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("status.example.com"));
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-site"));
        assert!(!same_origin_cookie_request(&Method::POST, &headers));
        assert!(same_origin_cookie_request(&Method::GET, &headers));

        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("status.example.com"));
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://status.example.com"),
        );
        assert!(same_origin_cookie_request(&Method::POST, &headers));

        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://blog.example.com"),
        );
        assert!(!same_origin_cookie_request(&Method::POST, &headers));

        headers.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(!same_origin_cookie_request(&Method::POST, &headers));
    }
}
