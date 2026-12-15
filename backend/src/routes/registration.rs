use super::{ApiResponse, bearer_token};
use crate::{AppState, auth, db, models::ServerInput};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub struct Window {
    hash: String,
    expires_at: i64,
    remaining: u32,
    group: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Options {
    limit: u32,
    group: String,
}

pub async fn open(
    State(state): State<Arc<AppState>>,
    Json(options): Json<Options>,
) -> Result<Json<Value>, ApiResponse> {
    if !(1..=100).contains(&options.limit) || options.group.chars().count() > 40 {
        return Err(ApiResponse::bad_request("批量注册数量或分组无效"));
    }
    let code = auth::random_token(32);
    let expires_at = db::now() + 600;
    *state.registration.lock().await = Some(Window {
        hash: auth::token_hash(&code),
        expires_at,
        remaining: options.limit,
        group: options.group.trim().into(),
    });
    Ok(Json(
        json!({"code":code,"expires_at":expires_at,"remaining":options.limit}),
    ))
}

pub async fn close(State(state): State<Arc<AppState>>) -> StatusCode {
    state.registration.lock().await.take();
    StatusCode::NO_CONTENT
}

pub async fn status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let guard = state.registration.lock().await;
    match guard.as_ref().filter(|w| w.expires_at > db::now()) {
        Some(window) => Json(json!({"expires_at":window.expires_at,"remaining":window.remaining})),
        None => Json(json!({"expires_at":0,"remaining":0})),
    }
}

pub async fn register(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    name: String,
) -> Result<String, ApiResponse> {
    let name = name.trim();
    if !(1..=80).contains(&name.chars().count()) || name.chars().any(char::is_control) {
        return Err(ApiResponse::bad_request("节点名称无效"));
    }
    let denied = || ApiResponse::forbidden("注册窗口已关闭或注册码无效");
    let code = bearer_token(&headers).ok_or_else(denied)?;
    let mut guard = state.registration.lock().await;
    let window = guard
        .as_mut()
        .filter(|w| {
            w.expires_at > db::now() && w.remaining > 0 && w.hash == auth::token_hash(&code)
        })
        .ok_or_else(denied)?;
    let input = ServerInput {
        name: name.into(),
        group_name: window.group.clone(),
        hidden: true,
        report_interval: 60,
        collect_interval: nodeflare_telemetry::MIN_UPLOAD_INTERVAL as i64,
        traffic_limit_type: "sum".into(),
        reset_day: 1,
        reset_timezone: "UTC".into(),
        billing_cycle: 30,
        currency: "CNY".into(),
        ..Default::default()
    };
    let (_, token) = db::queries::create_server(&state.db, &input)
        .await
        .map_err(ApiResponse::internal)?;
    window.remaining -= 1;
    if window.remaining == 0 {
        guard.take();
    }
    state.snapshots.clear().await;
    Ok(token)
}
