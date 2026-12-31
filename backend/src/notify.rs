use crate::db::{self, Database, Settings, queries};
use crate::models::{TelegramSettingsView, WebhookPreset};
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

pub async fn test_telegram(db: &Database, client: &reqwest::Client) -> Result<()> {
    let telegram = queries::raw_telegram_settings(db)
        .await?
        .context("尚未配置 Telegram")?;
    let global = db::load_settings(db).await?;
    send_telegram(
        &telegram,
        client,
        "NodeFlare 测试通知",
        "NodeFlare",
        "Telegram 通知配置有效。",
        &global.notification_timezone,
    )
    .await
}

pub async fn test_webhook(
    db: &Database,
    client: &reqwest::Client,
    preset: WebhookPreset,
) -> Result<()> {
    // settings 指 webhook 自身配置，global 是站点级设置（站点名、通知时区）。
    let settings = queries::raw_webhook_settings(db, preset)
        .await?
        .context("尚未配置 Webhook")?;
    let global = db::load_settings(db).await?;
    crate::webhook::send(
        client,
        &settings,
        &crate::webhook::Message {
            title: "NodeFlare 测试通知",
            node: "NodeFlare",
            message: "Webhook 通知配置有效。",
            event: "test",
            site: &global.site_name,
        },
        &global.notification_timezone,
    )
    .await
}

pub async fn evaluate_resource_alerts(
    db: &Database,
    settings: &Settings,
    server_id: &str,
    server_name: &str,
) -> Result<()> {
    if !settings.notification_enabled || settings.maintenance_window.active(server_id, db::now()) {
        return Ok(());
    }
    for evaluation in queries::evaluate_resource_rules(db, server_id).await? {
        let key = format!("resource:{}:{server_id}", evaluation.rule.id);
        let details = serde_json::json!({
            "value": evaluation.value,
            "threshold": evaluation.rule.threshold,
            "metric": evaluation.rule.metric,
        });
        let unit = if evaluation.rule.metric.starts_with("net_") {
            "MiB/s"
        } else {
            "%"
        };
        let (title, message) = if evaluation.triggered {
            (
                "资源告警",
                format!(
                    "{}：{:.2} {}，阈值 {:.2} {}（{} 分钟{}）",
                    evaluation.rule.name,
                    evaluation.value,
                    unit,
                    evaluation.rule.threshold,
                    unit,
                    evaluation.rule.duration_minutes,
                    if evaluation.rule.aggregation == "continuous" {
                        "持续超限"
                    } else {
                        "平均值"
                    }
                ),
            )
        } else {
            (
                "资源恢复",
                format!(
                    "{} 已恢复，当前值 {:.2} {}",
                    evaluation.rule.name, evaluation.value, unit
                ),
            )
        };
        record_observation(
            db,
            queries::AlertObservation {
                key: &key,
                server_id,
                rule_id: Some(&evaluation.rule.id),
                active: evaluation.triggered,
                details,
                notification: Some(queries::AlertNotification {
                    title,
                    server_name,
                    message: &message,
                }),
            },
        )
        .await;
    }
    Ok(())
}

pub async fn run_periodic(
    db: &Database,
    settings: &Settings,
    last_reports: &HashMap<String, i64>,
    started_at: i64,
) -> Result<()> {
    run_periodic_at(db, settings, last_reports, started_at, db::now()).await
}

async fn run_periodic_at(
    db: &Database,
    settings: &Settings,
    last_reports: &HashMap<String, i64>,
    started_at: i64,
    current: i64,
) -> Result<()> {
    if !settings.notification_enabled {
        return Ok(());
    }
    let mut expiry = Vec::new();
    for server in queries::servers_for_alerts(db).await? {
        if settings.maintenance_window.active(&server.id, current) {
            continue;
        }
        if !server.offline_notify_disabled
            && let Some((offline, last_seen)) = offline_status(
                server.timestamp,
                last_reports.get(&server.id).copied(),
                started_at,
                current,
                settings.offline_alert_minutes * 60,
            )
        {
            let key = format!("offline:{}", server.id);
            let (title, message) = if offline {
                (
                    "服务器离线",
                    format!(
                        "超过 {} 分钟未收到 Agent 上报",
                        settings.offline_alert_minutes
                    ),
                )
            } else {
                ("服务器恢复在线", "已重新收到 Agent 上报".to_string())
            };
            record_observation(
                db,
                queries::AlertObservation {
                    key: &key,
                    server_id: &server.id,
                    rule_id: None,
                    active: offline,
                    details: serde_json::json!({"timestamp": last_seen}),
                    notification: Some(queries::AlertNotification {
                        title,
                        server_name: &server.name,
                        message: &message,
                    }),
                },
            )
            .await;
        }

        if let Some(expires_at) = server.expires_at
            && !(server.auto_renewal && server.billing_cycle > 0)
        {
            let expiring = settings.expiry_alert_days > 0
                && expires_at >= current
                && expires_at.saturating_sub(current)
                    <= settings.expiry_alert_days.saturating_mul(86_400);
            let key = format!("expiry:{}", server.id);
            if settings.expiry_digest && expiring {
                expiry.push((expires_at, server.name.clone()));
            }
            let message = (expiring && !settings.expiry_digest).then(|| {
                let days = expires_at.saturating_sub(current).saturating_add(86_399) / 86_400;
                format!("预计还有 {days} 天到期")
            });
            record_observation(
                db,
                queries::AlertObservation {
                    key: &key,
                    server_id: &server.id,
                    rule_id: None,
                    active: expiring && !settings.expiry_digest,
                    details: serde_json::json!({"expires_at": expires_at}),
                    notification: message.as_deref().map(|text| queries::AlertNotification {
                        title: "服务器即将到期",
                        server_name: &server.name,
                        message: text,
                    }),
                },
            )
            .await;
        }

        if server.traffic_limit > 0 {
            let rx = server.net_rx_total.unwrap_or_default().max(0);
            let tx = server.net_tx_total.unwrap_or_default().max(0);
            let used = match server.traffic_limit_type.as_str() {
                "max" => rx.max(tx),
                "min" => rx.min(tx),
                "up" => tx,
                "down" => rx,
                _ => rx.saturating_add(tx),
            };
            let percentage = used as f64 / server.traffic_limit as f64 * 100.0;
            for milestone in traffic_milestones(settings.traffic_alert_percentage) {
                let exceeded = percentage >= milestone as f64;
                let key = format!("traffic:{}:{milestone}", server.id);
                record_observation(db, queries::AlertObservation {
                    key: &key,
                    server_id: &server.id,
                    rule_id: None,
                    active: exceeded,
                    details: serde_json::json!({"percentage": percentage, "milestone": milestone}),
                    notification: exceeded.then_some(queries::AlertNotification {
                        title: "流量告警",
                        server_name: &server.name,
                        message: &format!(
                            "当前周期已使用 {:.1}% 的流量额度（达到 {milestone}% 提醒线）",
                            percentage
                        ),
                    }),
                }).await;
            }
        }
    }
    if !expiry.is_empty() {
        let zone = db::iana_timezone(&settings.notification_timezone)?;
        let local = zone.to_datetime(jiff::Timestamp::from_second(current)?);
        if local.hour() >= 9 {
            expiry.sort();
            let mut lines = expiry
                .iter()
                .take(12)
                .map(|(time, name)| {
                    let date = zone
                        .to_datetime(jiff::Timestamp::from_second(*time)?)
                        .date();
                    Ok(format!("{date} · {name}"))
                })
                .collect::<Result<Vec<_>>>()?;
            if expiry.len() > 12 {
                lines.push(format!("另有 {} 台", expiry.len() - 12));
            }
            queries::site_notification(
                db,
                "每日到期汇总",
                &settings.site_name,
                &lines.join("\n"),
                Some(&local.date().to_string()),
            )
            .await?;
        }
    }
    Ok(())
}

async fn record_observation(db: &Database, observation: queries::AlertObservation<'_>) {
    let key = observation.key;
    if let Err(error) = queries::record_alert(db, observation).await {
        tracing::error!(%error, alert_key = key, "failed to record alert observation");
    }
}

fn offline_status(
    persisted_at: Option<i64>,
    received_at: Option<i64>,
    started_at: i64,
    current: i64,
    delay: i64,
) -> Option<(bool, i64)> {
    // No status transition until the first report or the end of the restart grace period.
    let last_seen = received_at.or(persisted_at)?;
    if received_at.is_none() && current.saturating_sub(started_at) < delay {
        return None;
    }
    let elapsed = current.saturating_sub(last_seen);
    Some((elapsed >= delay, last_seen))
}

fn traffic_milestones(start: i64) -> Vec<i64> {
    let mut milestones = vec![start.clamp(50, 100)];
    while *milestones.last().unwrap_or(&100) < 100 {
        let next = (*milestones.last().unwrap_or(&100) + 5).min(100);
        milestones.push(next);
    }
    milestones
}

pub async fn deliver_next(
    db: &Database,
    activity: &crate::activity::DatabaseActivity,
    settings: &Settings,
    client: &reqwest::Client,
    webhook_client: &reqwest::Client,
) -> Result<bool> {
    // Requests have a ten-second timeout. Keep the activity guard until their
    // receipts are committed so maintenance cannot copy or restore a stale outbox.
    let Ok(_guard) = activity.write() else {
        return Ok(false);
    };
    let telegram = queries::raw_telegram_settings(db)
        .await?
        .filter(|settings| settings.enabled);
    let webhooks = queries::list_raw_webhook_settings(db)
        .await?
        .into_iter()
        .filter(|settings| settings.enabled)
        .map(|settings| (settings.preset.as_str(), settings))
        .collect::<std::collections::BTreeMap<_, _>>();
    if telegram.is_none() && webhooks.is_empty() {
        return Ok(false);
    }
    let due = queries::due_notifications(db, &settings.maintenance_window).await?;
    let Some(first) = due.first() else {
        return Ok(false);
    };
    let merge = matches!(
        first.title.as_str(),
        "服务器离线" | "服务器恢复在线" | "服务器即将到期"
    );
    let mut batch = Vec::new();
    for item in &due {
        if item.title != first.title || (!merge && !batch.is_empty()) {
            continue;
        }
        batch.push((
            item,
            queries::delivered_notification_channels(db, &item.id).await?,
        ));
        if batch.len() == 8 {
            break;
        }
    }
    let channels = telegram
        .as_ref()
        .map(|_| "telegram")
        .into_iter()
        .chain(webhooks.keys().copied());
    let site = settings.site_name.as_str();
    let tz = settings.notification_timezone.as_str();
    let telegram_ref = telegram.as_ref();
    let webhooks_ref = &webhooks;
    let items = &batch;
    let results = futures_util::future::join_all(channels.map(|channel| async move {
        let pending = items
            .iter()
            .filter(|(_, done)| !done.iter().any(|c| c == channel))
            .map(|(item, _)| *item)
            .collect::<Vec<_>>();
        if pending.is_empty() {
            return (channel, pending, Ok(()));
        }
        let (name, message) = combined_message(&pending);
        let outcome = match channel {
            "telegram" => {
                send_telegram(
                    telegram_ref.unwrap(),
                    client,
                    &first.title,
                    &name,
                    &message,
                    tz,
                )
                .await
            }
            channel => {
                crate::webhook::send(
                    webhook_client,
                    &webhooks_ref[channel],
                    &crate::webhook::Message {
                        title: &first.title,
                        node: &name,
                        message: &message,
                        event: notification_event(&first.title),
                        site,
                    },
                    tz,
                )
                .await
            }
        };
        (channel, pending, outcome)
    }))
    .await;

    let mut failed = std::collections::HashSet::new();
    for (channel, pending, outcome) in results {
        let reason = outcome
            .as_ref()
            .err()
            .map(delivery_failure)
            .unwrap_or_default();
        for item in pending {
            if outcome.is_ok() {
                queries::mark_notification_delivered(db, &item.id, channel).await?;
            } else {
                failed.insert(&item.id);
            }
            if let Err(error) =
                queries::log_delivery(db, &item.title, &item.server_name, channel, &reason).await
            {
                tracing::warn!(%error, "delivery record failed");
            }
        }
    }
    for (item, _) in &batch {
        if failed.contains(&item.id) {
            queries::retry_notification(db, &item.id, item.attempts).await?;
        } else {
            queries::complete_notification(db, &item.id).await?;
        }
    }
    Ok(failed.is_empty())
}

fn combined_message(items: &[&queries::PendingAlertNotification]) -> (String, String) {
    if let [one] = items {
        return (one.server_name.clone(), one.message.clone());
    }
    let lines = items
        .iter()
        .map(|item| format!("{} · {}", item.server_name, item.message))
        .collect::<Vec<_>>();
    (format!("{} 台节点", items.len()), lines.join("\n"))
}

// Keep request URLs, headers and third-party response bodies out of the log.
fn delivery_failure(error: &anyhow::Error) -> String {
    if let Some(e) = error.downcast_ref::<reqwest::Error>() {
        if e.is_timeout() {
            return "Timeout".into();
        }
        if e.is_connect() {
            return "Connection failed".into();
        }
    }
    let message = error.to_string();
    if let Some((_, status)) = message.split_once("HTTP ")
        && let Some(code) = status.get(..3).and_then(|s| s.parse::<u16>().ok())
    {
        return format!("HTTP {code}");
    }
    "Delivery rejected or invalid configuration".into()
}

fn notification_event(title: &str) -> &'static str {
    match title {
        "服务器离线" => "offline",
        "服务器恢复在线" => "online",
        "服务器即将到期" | "每日到期汇总" => "expiry",
        "管理员登录" => "login",
        "自动续期" => "renewal",
        "流量告警" => "traffic",
        "资源告警" => "resource",
        "资源恢复" => "resource_recovery",
        _ => "test",
    }
}

async fn send_telegram(
    settings: &TelegramSettingsView,
    client: &reqwest::Client,
    title: &str,
    server: &str,
    message: &str,
    tz: &str,
) -> Result<()> {
    validate_settings(settings)?;
    let text = render_template(
        &settings.template,
        &[
            ("title", title),
            ("server", server),
            ("message", message),
            ("time", &format_notification_time(tz)),
        ],
        TemplateFormat::Text,
    )?;
    let mut payload = serde_json::json!({
        "chat_id": settings.chat_id,
        "text": text,
        "disable_web_page_preview": true,
    });
    if let Some(thread_id) = settings.message_thread_id {
        payload["message_thread_id"] = Value::from(thread_id);
    }
    let response = client
        .post(format!(
            "https://api.telegram.org/bot{}/sendMessage",
            settings.bot_token
        ))
        .timeout(Duration::from_secs(10))
        .json(&payload)
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    let status = response.status();
    let body = crate::read_bounded_body(response, 64 * 1024, "Telegram response is too large")
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let value = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
    if !status.is_success() || value.get("ok").and_then(Value::as_bool) != Some(true) {
        // Surface Telegram's error_code/description (e.g. "chat not found",
        // "bot was blocked by the user") so admins can act on the failure;
        // neither field contains the bot token.
        let description = value
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("no description");
        let status_text = if status.is_success() {
            String::new()
        } else {
            format!(" HTTP {}", status.as_u16())
        };
        match value.get("error_code").and_then(Value::as_i64) {
            Some(code) => {
                anyhow::bail!(
                    "Telegram rejected the message{status_text} (error {code}): {description}"
                )
            }
            None => anyhow::bail!("Telegram rejected the message{status_text}: {description}"),
        }
    }
    Ok(())
}

pub fn valid_telegram_bot_token(token: &str) -> bool {
    let token = token.trim();
    if token.is_empty() || token.len() > 512 {
        return false;
    }
    let Some((bot_id, secret)) = token.split_once(':') else {
        return false;
    };
    !bot_id.is_empty()
        && bot_id.len() <= 32
        && bot_id.bytes().all(|byte| byte.is_ascii_digit())
        && !secret.is_empty()
        && secret
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub fn validate_telegram_input(input: &crate::models::TelegramSettingsInput) -> Result<()> {
    if !valid_telegram_bot_token(&input.bot_token) {
        anyhow::bail!("Telegram Bot Token 无效");
    }
    if input.chat_id.trim().is_empty() || input.chat_id.len() > 128 {
        anyhow::bail!("Telegram Chat ID 无效");
    }
    if input.template.trim().is_empty() || input.template.chars().count() > 4000 {
        anyhow::bail!("Telegram 消息模板无效");
    }
    if input.message_thread_id.is_some_and(|value| value <= 0) {
        anyhow::bail!("Telegram 配置格式无效");
    }
    Ok(())
}

fn validate_settings(settings: &TelegramSettingsView) -> Result<()> {
    if !valid_telegram_bot_token(&settings.bot_token) {
        anyhow::bail!("Telegram Bot Token 无效");
    }
    if settings.chat_id.trim().is_empty() || settings.chat_id.len() > 128 {
        anyhow::bail!("Telegram Chat ID 无效");
    }
    if settings.template.trim().is_empty() || settings.template.chars().count() > 4000 {
        anyhow::bail!("Telegram 消息模板无效");
    }
    Ok(())
}

/// 用配置的时区格式化通知时间，输出 "2026-10-30 22:15:00"。
/// 默认北京时间，非法时区回退到默认，避免通知因格式化失败而发不出去。
pub(crate) fn format_notification_time(tz: &str) -> String {
    notification_time_at(tz, jiff::Timestamp::now())
}

fn notification_time_at(tz: &str, time: jiff::Timestamp) -> String {
    let zone = crate::db::iana_timezone(tz.trim()).unwrap_or_else(|_| {
        jiff::tz::TimeZone::get(crate::db::DEFAULT_NOTIFICATION_TIMEZONE).unwrap()
    });
    zone.to_datetime(time)
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string()
}

pub(crate) enum TemplateFormat {
    Text,
    Json,
}

// Only scan the original template. A value containing {{tokens}} is literal data.
pub(crate) fn render_template(
    template: &str,
    fields: &[(&str, &str)],
    format: TemplateFormat,
) -> Result<String> {
    let mut remaining = template;
    let mut output = String::with_capacity(template.len());
    while let Some((prefix, token)) = remaining.split_once("{{") {
        let Some((key, rest)) = token.split_once("}}") else {
            break;
        };
        output.push_str(prefix);
        match fields.iter().find(|(name, _)| *name == key) {
            Some((_, value)) => match format {
                TemplateFormat::Text => output.push_str(value),
                TemplateFormat::Json => {
                    let encoded = serde_json::to_string(value)?;
                    output.push_str(&encoded[1..encoded.len() - 1]);
                }
            },
            None => {
                output.push_str("{{");
                output.push_str(key);
                output.push_str("}}");
            }
        }
        remaining = rest;
    }
    output.push_str(remaining);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::format_notification_time;

    #[test]
    fn plain_text_preserves_unrecognized_and_incomplete_tokens() {
        let text = super::render_template(
            "{{server}} {{message}} {{node}} {{unfinished",
            &[("server", "A"), ("message", "line1\n\"{{server}}\"")],
            super::TemplateFormat::Text,
        )
        .unwrap();
        assert_eq!(text, "A line1\n\"{{server}}\" {{node}} {{unfinished");
    }

    #[test]
    fn notification_time_uses_configured_timezone() {
        // 格式为 "YYYY-MM-DD HH:MM:SS"，不带时区后缀。
        for tz in ["Asia/Shanghai", "UTC", "America/New_York"] {
            let text = format_notification_time(tz);
            assert_eq!(text.len(), 19, "{tz}: {text}");
            assert_eq!(&text[4..5], "-");
            assert_eq!(&text[10..11], " ");
            assert_eq!(&text[13..14], ":");
        }
    }

    #[test]
    fn invalid_notification_timezone_falls_back_without_panicking() {
        let text = format_notification_time("Not/AZone");
        assert_eq!(text.len(), 19);
        let empty = format_notification_time("");
        assert_eq!(empty.len(), 19);
    }

    #[test]
    fn shanghai_is_eight_hours_ahead_of_utc() {
        // 确保不只是改了格式：同一时刻在不同时区下的小时必须真的不同。
        let ts = jiff::Timestamp::from_second(1_700_000_000).unwrap();
        assert_eq!(
            super::notification_time_at("UTC", ts),
            "2023-11-14 22:13:20"
        );
        for zone in ["Asia/Shanghai", "Not/AZone", ""] {
            assert_eq!(super::notification_time_at(zone, ts), "2023-11-15 06:13:20");
        }
    }

    #[tokio::test]
    async fn enabled_services_receive_the_same_event_and_only_failures_are_retried() {
        use axum::{
            Json, Router, extract::Path, http::StatusCode, response::IntoResponse, routing::post,
        };
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        };
        crate::install_tls_provider();
        let received = Arc::new(Mutex::new(Vec::new()));
        let captured = received.clone();
        let fail_discord = Arc::new(AtomicBool::new(true));
        let arrived = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let request_arrived = arrived.clone();
        let release_request = release.clone();
        let app = Router::new().route(
            "/{channel}",
            post(
                move |Path(channel): Path<String>, Json(body): Json<serde_json::Value>| {
                    captured.lock().unwrap().push((channel.clone(), body));
                    let fail = channel == "discord" && fail_discord.swap(false, Ordering::Relaxed);
                    let arrived = request_arrived.clone();
                    let release = release_request.clone();
                    async move {
                        if fail {
                            arrived.notify_one();
                            release.notified().await;
                        }
                        if fail {
                            StatusCode::SERVICE_UNAVAILABLE.into_response()
                        } else {
                            Json(serde_json::json!({"code": 200})).into_response()
                        }
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let db = crate::db::connect("sqlite::memory:").await.unwrap();
        db.migrate().await.unwrap();
        for (preset, enabled) in [
            (super::WebhookPreset::Bark, true),
            (super::WebhookPreset::Discord, true),
            (super::WebhookPreset::Slack, false),
        ] {
            crate::db::queries::save_webhook_settings(
                &db,
                &crate::models::WebhookSettingsInput {
                    enabled,
                    preset,
                    url: format!("http://{address}/{}", preset.as_str()),
                    headers: String::new(),
                    body: r#"{"title":"{{title}}","message":"{{message}}","event":"{{event}}"}"#
                        .into(),
                    clear_headers: false,
                },
            )
            .await
            .unwrap();
        }
        for (id, name) in [("one", "East"), ("two", "West")] {
            sqlx::query(
                "INSERT INTO servers(id,name,token_hash,created_at,updated_at) VALUES (?,?,?,1,1)",
            )
            .bind(id)
            .bind(name)
            .bind(id)
            .execute(db.pool())
            .await
            .unwrap();
            crate::db::queries::record_alert(
                &db,
                crate::db::queries::AlertObservation {
                    key: &format!("offline:{id}"),
                    server_id: id,
                    rule_id: None,
                    active: true,
                    details: serde_json::json!({}),
                    notification: Some(crate::db::queries::AlertNotification {
                        title: "服务器离线",
                        server_name: name,
                        message: "Offline \"quoted\"\nNext line",
                    }),
                },
            )
            .await
            .unwrap();
        }
        let pending = crate::db::queries::due_notifications(&db, &Default::default())
            .await
            .unwrap();
        assert_eq!(pending.len(), 2);
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let settings = crate::db::load_settings(&db).await.unwrap();
        let activity = crate::activity::DatabaseActivity::default();
        let delivery = super::deliver_next(&db, &activity, &settings, &http, &http);
        let maintenance = async {
            arrived.notified().await;
            let exclusive = activity.maintenance();
            tokio::pin!(exclusive);
            assert!(futures_util::poll!(&mut exclusive).is_pending());
            release.notify_one();
            let _guard = exclusive.await.unwrap();
            for event in &pending {
                assert_eq!(
                    crate::db::queries::delivered_notification_channels(&db, &event.id)
                        .await
                        .unwrap(),
                    vec!["bark"]
                );
            }
        };
        let (delivered, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(delivery, maintenance)
        })
        .await
        .unwrap();
        assert!(!delivered.unwrap());
        sqlx::query("UPDATE notification_outbox SET next_attempt_at=0")
            .execute(db.pool())
            .await
            .unwrap();
        assert!(
            super::deliver_next(&db, &activity, &settings, &http, &http)
                .await
                .unwrap()
        );
        assert!(
            crate::db::queries::next_notification(&db)
                .await
                .unwrap()
                .is_none()
        );
        let attempts: Vec<(String, String)> = sqlx::query_as(
            "SELECT channel, failure FROM notification_log ORDER BY channel, failure",
        )
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert_eq!(
            attempts,
            [
                ("bark".into(), "".into()),
                ("bark".into(), "".into()),
                ("discord".into(), "".into()),
                ("discord".into(), "".into()),
                ("discord".into(), "HTTP 503".into()),
                ("discord".into(), "HTTP 503".into()),
            ]
        );
        for event in &pending {
            assert!(
                crate::db::queries::delivered_notification_channels(&db, &event.id)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
        let received = received.lock().unwrap();
        assert_eq!(
            received
                .iter()
                .filter(|(channel, _)| channel == "bark")
                .count(),
            1
        );
        assert_eq!(
            received
                .iter()
                .filter(|(channel, _)| channel == "discord")
                .count(),
            2
        );
        assert_eq!(received.len(), 3);
        for (_, body) in received.iter() {
            let message = body["message"].as_str().unwrap();
            for name in ["East", "West"] {
                assert!(message.contains(&format!("{name} · Offline \"quoted\"\nNext line")));
            }
            assert_eq!(body["event"], "offline");
        }
        server.abort();
    }

    use super::{offline_status, traffic_milestones};

    #[tokio::test]
    async fn maintenance_pauses_retries_and_digest_is_sent_once_per_day() {
        let db = crate::db::connect("sqlite::memory:").await.unwrap();
        assert_maintenance_and_digest(&db).await;
    }

    #[tokio::test]
    #[ignore = "requires NODEFLARE_TEST_POSTGRES_URL with CREATE DATABASE permission"]
    async fn postgres_maintenance_pauses_retries_and_digest_is_sent_once_per_day() {
        crate::db::with_postgres(assert_maintenance_and_digest).await;
    }

    #[tokio::test]
    async fn expiry_reminders_and_digest_skip_only_effective_auto_renewals() {
        use crate::db::queries;
        let db = crate::db::connect("sqlite::memory:").await.unwrap();
        db.migrate().await.unwrap();
        let mut settings = crate::db::load_settings(&db).await.unwrap();
        settings.notification_enabled = true;
        settings.notification_timezone = "UTC".into();
        settings.expiry_alert_days = 3;
        settings.expiry_digest = false;
        let current = crate::db::now().div_euclid(86_400) * 86_400 + 9 * 3600;
        let mut input = crate::models::ServerInput {
            name: "Renewing".into(),
            billing_cycle: 30,
            expires_at: Some(current + 3 * 86_400),
            reset_timezone: "UTC".into(),
            reset_day: 1,
            traffic_limit_type: "sum".into(),
            currency: "CNY".into(),
            report_interval: 60,
            collect_interval: 3,
            ..Default::default()
        };
        let (id, _) = queries::create_server(&db, &input).await.unwrap();
        let reports = Default::default();
        super::run_periodic_at(&db, &settings, &reports, current, current)
            .await
            .unwrap();
        assert_eq!(
            queries::next_notification(&db)
                .await
                .unwrap()
                .unwrap()
                .title,
            "服务器即将到期"
        );
        input.auto_renewal = true;
        queries::update_server(&db, &id, &input).await.unwrap();
        assert!(queries::next_notification(&db).await.unwrap().is_none());
        super::run_periodic_at(&db, &settings, &reports, current, current)
            .await
            .unwrap();
        assert!(queries::next_notification(&db).await.unwrap().is_none());

        input.name = "One-time".into();
        input.billing_cycle = 0;
        queries::create_server(&db, &input).await.unwrap();
        super::run_periodic_at(&db, &settings, &reports, current, current)
            .await
            .unwrap();
        assert_eq!(
            queries::next_notification(&db)
                .await
                .unwrap()
                .unwrap()
                .server_name,
            "One-time"
        );
        settings.expiry_digest = true;
        super::run_periodic_at(&db, &settings, &reports, current, current)
            .await
            .unwrap();
        let due = queries::due_notifications(&db, &Default::default())
            .await
            .unwrap();
        let summary = due.iter().find(|n| n.title == "每日到期汇总").unwrap();
        assert!(summary.message.contains("One-time"));
        assert!(!summary.message.contains("Renewing"));
    }

    async fn assert_maintenance_and_digest(db: &crate::db::Database) {
        use crate::db::queries;
        db.migrate().await.unwrap();
        sqlx::query(
            "INSERT INTO servers(id,name,token_hash,created_at,updated_at) VALUES \
            ('one','One','token1',1,1), ('two','Two','token2',1,1)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let mut settings = crate::db::load_settings(db).await.unwrap();
        settings.notification_enabled = true;
        settings.offline_alert_minutes = 1;
        let now = crate::db::now();
        let reports = [("one".to_owned(), now - 120), ("two".to_owned(), now - 120)].into();
        let window = crate::models::MaintenanceWindow {
            start: now - 60,
            end: now + 3600,
            server_ids: vec!["one".into()],
        };
        settings.maintenance_window = window.clone();
        super::run_periodic(db, &settings, &reports, now - 3600)
            .await
            .unwrap();
        let due = queries::due_notifications(db, &Default::default())
            .await
            .unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].server_name, "Two");

        settings.maintenance_window = Default::default();
        super::run_periodic(db, &settings, &reports, now - 3600)
            .await
            .unwrap();
        let due = queries::due_notifications(db, &settings.maintenance_window)
            .await
            .unwrap();
        assert_eq!(due.len(), 2);
        let (name, text) = super::combined_message(&[&due[0], &due[1]]);
        assert_eq!(name, "2 台节点");
        assert!(text.contains("One · ") && text.contains("Two · "));

        for day in ["2026-06-01", "2026-06-01", "2026-06-02"] {
            queries::site_notification(db, "到期汇总", "site", "summary", Some(day))
                .await
                .unwrap();
        }
        queries::site_notification(db, "登录", "site", "login", None)
            .await
            .unwrap();
        let pending = queries::due_notifications(db, &window).await.unwrap();
        assert_eq!(pending.len(), 4);
        assert_eq!(
            pending
                .iter()
                .filter(|event| event.title == "到期汇总")
                .count(),
            2
        );
        assert!(pending.iter().all(|event| event.server_name != "One"));
        assert_eq!(
            queries::due_notifications(db, &Default::default())
                .await
                .unwrap()
                .len(),
            5
        );
    }

    #[tokio::test]
    async fn offline_alerts_start_only_after_the_first_valid_report() {
        let db = crate::db::connect("sqlite::memory:").await.unwrap();
        db.migrate().await.unwrap();
        sqlx::query("INSERT INTO servers(id,name,token_hash,created_at,updated_at) VALUES ('node','Node','token',1,1)")
            .execute(db.pool()).await.unwrap();
        let mut settings = crate::db::load_settings(&db).await.unwrap();
        settings.notification_enabled = true;
        settings.offline_alert_minutes = 1;
        let now = crate::db::now();
        let mut reports = std::collections::HashMap::new();
        super::run_periodic(&db, &settings, &reports, now - 3_600)
            .await
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM alert_states")
                .fetch_one(db.pool())
                .await
                .unwrap(),
            0
        );
        for (received_at, expected_active) in [(now, 0), (now - 120, 1), (now - 120, 1), (now, 0)] {
            reports.insert("node".to_string(), received_at);
            super::run_periodic(&db, &settings, &reports, now - 3_600)
                .await
                .unwrap();
            assert_eq!(
                sqlx::query_scalar::<_, i64>(
                    "SELECT active FROM alert_states WHERE state_key='offline:node'"
                )
                .fetch_one(db.pool())
                .await
                .unwrap(),
                expected_active
            );
        }
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT title FROM notification_outbox ORDER BY sequence"
            )
            .fetch_all(db.pool())
            .await
            .unwrap(),
            ["服务器离线", "服务器恢复在线"]
        );
        let first = crate::db::queries::next_notification(&db)
            .await
            .unwrap()
            .unwrap();
        crate::db::queries::retry_notification(&db, &first.id, first.attempts)
            .await
            .unwrap();
        assert!(
            crate::db::queries::next_notification(&db)
                .await
                .unwrap()
                .is_none(),
            "recovery must wait for the failed offline notification"
        );
        let (attempts, next_attempt): (i64, i64) = sqlx::query_as(
            "SELECT attempts, next_attempt_at FROM notification_outbox WHERE sequence=1",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(attempts, 1);
        assert!(next_attempt >= now + 5);
        sqlx::query("UPDATE alert_states SET updated_at=1")
            .execute(db.pool())
            .await
            .unwrap();
        crate::db::queries::cleanup_database(&db, 1).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM notification_outbox")
                .fetch_one(db.pool())
                .await
                .unwrap(),
            2,
            "cleanup must keep undelivered notifications"
        );
        sqlx::query("UPDATE notification_outbox SET next_attempt_at=0")
            .execute(db.pool())
            .await
            .unwrap();
        for expected in ["服务器离线", "服务器恢复在线"] {
            let pending = crate::db::queries::next_notification(&db)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(pending.title, expected);
            crate::db::queries::complete_notification(&db, &pending.id)
                .await
                .unwrap();
        }
        assert!(
            crate::db::queries::next_notification(&db)
                .await
                .unwrap()
                .is_none()
        );
        crate::db::queries::cleanup_database(&db, 1).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM alert_states")
                .fetch_one(db.pool())
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn a_full_notification_queue_does_not_block_other_servers() {
        let db = crate::db::connect("sqlite::memory:").await.unwrap();
        db.migrate().await.unwrap();
        sqlx::query("INSERT INTO servers(id,name,token_hash,sort_order,created_at,updated_at) VALUES ('full','Full','full',0,1,1),('next','Next','next',1,1,1)")
            .execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO alert_states(state_key,server_id,active,updated_at) VALUES ('offline:full','full',0,1)")
            .execute(db.pool()).await.unwrap();
        sqlx::query("WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n<64) \
            INSERT INTO notification_outbox(id,state_key,sequence,title,server_name,message,created_at,next_attempt_at) \
            SELECT CAST(n AS TEXT),'offline:full',n,'Offline','Full','Event',1,1 FROM seq")
            .execute(db.pool()).await.unwrap();
        let mut settings = crate::db::load_settings(&db).await.unwrap();
        settings.notification_enabled = true;
        settings.offline_alert_minutes = 1;
        let now = crate::db::now();
        let reports = std::collections::HashMap::from([
            ("full".to_string(), now - 120),
            ("next".to_string(), now - 120),
        ]);
        super::run_periodic(&db, &settings, &reports, now - 3600)
            .await
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM notification_outbox WHERE state_key='offline:full'"
            )
            .fetch_one(db.pool())
            .await
            .unwrap(),
            64
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM notification_outbox WHERE state_key='offline:next'"
            )
            .fetch_one(db.pool())
            .await
            .unwrap(),
            1
        );
    }

    #[test]
    fn live_reports_override_old_persisted_history() {
        assert_eq!(
            offline_status(Some(100), Some(999), 100, 1_000, 300),
            Some((false, 999))
        );
        assert_eq!(
            offline_status(None, Some(999), 100, 1_000, 300),
            Some((false, 999))
        );
        assert_eq!(
            offline_status(Some(100), Some(600), 100, 1_000, 300),
            Some((true, 600))
        );
    }

    #[test]
    fn backend_restart_allows_agents_time_to_reconnect() {
        assert_eq!(offline_status(Some(100), None, 900, 1_000, 300), None);
        assert_eq!(
            offline_status(Some(100), Some(999), 900, 1_000, 300),
            Some((false, 999))
        );
        assert_eq!(
            offline_status(Some(100), None, 900, 1_200, 300),
            Some((true, 100))
        );
    }

    #[test]
    fn traffic_alerts_advance_in_five_percent_steps() {
        assert_eq!(traffic_milestones(80), vec![80, 85, 90, 95, 100]);
        assert_eq!(traffic_milestones(98), vec![98, 100]);
        assert_eq!(traffic_milestones(100), vec![100]);
    }
}
