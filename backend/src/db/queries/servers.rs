use super::super::{Database, now};
use super::AgentIdentity;
use super::latency::latest_latency_map;
use crate::auth;
use crate::models::{AgentReport, LiveReports, ServerInput, ServerView};
use anyhow::Result;
use sqlx::Row;
use std::collections::{HashMap, HashSet};

fn renewed_expiry(
    expires_at: Option<i64>,
    billing_cycle: i64,
    auto_renewal: bool,
    current: i64,
) -> Option<i64> {
    let expires_at = expires_at?;
    if !auto_renewal || billing_cycle <= 0 || expires_at > current {
        return Some(expires_at);
    }
    // Billing cycles are stored in days. Preserve the original cycle boundary
    // and catch up in one step, even after several missed renewals.
    let cycle = i128::from(billing_cycle) * 86_400;
    let elapsed = i128::from(current) - i128::from(expires_at);
    let renewed = i128::from(expires_at) + (elapsed / cycle + 1) * cycle;
    Some(i64::try_from(renewed).unwrap_or(expires_at))
}

pub async fn renew_expired_servers(db: &Database, current: i64) -> Result<u64> {
    let rows = sqlx::query(db.sql(
        "SELECT id, expires_at, billing_cycle FROM servers \
         WHERE auto_renewal=1 AND billing_cycle>0 AND expires_at<=?",
    ))
    .bind(current)
    .fetch_all(db.pool())
    .await?;
    let mut renewed_count = 0;
    for row in rows {
        let id: String = row.try_get("id")?;
        let expires_at: i64 = row.try_get("expires_at")?;
        let billing_cycle: i64 = row.try_get("billing_cycle")?;
        let renewed = renewed_expiry(Some(expires_at), billing_cycle, true, current);
        if renewed == Some(expires_at) {
            continue;
        }
        // Do not overwrite an administrator's intervening edit or renew twice
        // if another maintenance worker has already processed this node.
        renewed_count += sqlx::query(db.sql(
            "UPDATE servers SET expires_at=?, updated_at=? \
             WHERE id=? AND auto_renewal=1 AND expires_at=? AND billing_cycle=?",
        ))
        .bind(renewed)
        .bind(current)
        .bind(&id)
        .bind(expires_at)
        .bind(billing_cycle)
        .execute(db.pool())
        .await?
        .rows_affected();
    }
    Ok(renewed_count)
}

pub async fn servers_for_alerts(db: &Database) -> Result<Vec<ServerView>> {
    server_views(db, true, None).await
}

#[cfg(test)]
pub async fn list_servers(db: &Database, include_hidden: bool) -> Result<Vec<ServerView>> {
    list_servers_with_live(db, include_hidden, &HashMap::new()).await
}

/// 站点设置里 `offline_threshold_seconds` 的默认值，与 `load_settings` 保持一致。
const DEFAULT_OFFLINE_THRESHOLD_SECONDS: i64 = 180;

/// 单个节点判定离线所需的静默时长。
///
/// 固定窗口在上报间隔较长的节点上会误判（例如 60 秒一报、窗口 30 秒，
/// 每次正常间隔都会短暂显示离线），所以取「站点下限」与「3 个上报周期」
/// 的较大者：既保留了站点级的兜底，又让窗口随节点节奏自适应。
fn offline_after_seconds(collect_interval: i64, site_threshold: i64) -> i64 {
    // report_interval controls persistence, not receipt of live telemetry.
    let interval = collect_interval.clamp(nodeflare_telemetry::MIN_UPLOAD_INTERVAL as i64, 60);
    let adaptive = interval.saturating_mul(3);
    site_threshold.clamp(30, 3600).max(adaptive).min(3600)
}

pub async fn list_servers_with_live(
    db: &Database,
    include_hidden: bool,
    live: &LiveReports,
) -> Result<Vec<ServerView>> {
    server_views(db, include_hidden, Some(live)).await
}

async fn server_views(
    db: &Database,
    include_hidden: bool,
    live: Option<&LiveReports>,
) -> Result<Vec<ServerView>> {
    let filter = if include_hidden {
        ""
    } else {
        "WHERE s.hidden=0 "
    };
    let statement = format!(
        "SELECT s.id, s.name, s.region, s.group_name, s.tags, s.hidden, s.expires_at, \
         s.traffic_limit, s.traffic_limit_type, s.price, s.billing_cycle, s.currency, \
         s.auto_renewal, s.last_ip, s.ip_v4, s.ip_v6, s.network_interface, s.reset_day, s.reset_timezone, \
         s.report_interval, s.collect_interval, s.rx_correction, s.tx_correction, \
         s.agent_mirror, s.agent_remote_control, s.offline_notify_disabled, s.auto_update, \
         l.latest_timestamp, l.latest_json, \
         (SELECT value FROM settings WHERE key='offline_threshold_seconds') AS offline_threshold \
         FROM servers s LEFT JOIN server_latest_state l ON l.server_id=s.id \
         {filter}ORDER BY s.sort_order, s.created_at"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(statement.as_str()))
        .fetch_all(db.pool())
        .await?;
    let mut latency = match live {
        Some(reports) if !rows.is_empty() => {
            latest_latency_map(db, reports, include_hidden).await?
        }
        _ => HashMap::new(),
    };
    rows.into_iter()
        .map(|row| {
            let id: String = row.try_get("id")?;
            let persisted_timestamp: Option<i64> = row.try_get("latest_timestamp")?;
            let live_report = live
                .and_then(|reports| reports.get(&id))
                .map(AsRef::as_ref)
                .filter(|current| current.timestamp >= persisted_timestamp.unwrap_or(0));
            let persisted_report = if live_report.is_some() {
                None
            } else {
                let latest_json: Option<String> = row.try_get("latest_json")?;
                latest_json
                    .as_deref()
                    .filter(|value| !value.is_empty() && *value != "{}")
                    .and_then(|value| serde_json::from_str::<AgentReport>(value).ok())
            };
            let report = live_report.or(persisted_report.as_ref());
            let value = |read: fn(&AgentReport) -> f64| report.map(read);
            let integer = |read: fn(&AgentReport) -> i64| report.map(read);
            let text = |read: fn(&AgentReport) -> &String| report.as_ref().map(|r| read(r).clone());
            Ok(ServerView {
                remote_control: None,
                id: id.clone(),
                name: row.try_get("name")?,
                region: row.try_get("region")?,
                group_name: row.try_get("group_name")?,
                tags: row.try_get("tags")?,
                hidden: row.try_get::<i64, _>("hidden")? != 0,
                expires_at: row.try_get("expires_at")?,
                traffic_limit: row.try_get("traffic_limit")?,
                traffic_limit_type: row.try_get("traffic_limit_type")?,
                price: row.try_get("price")?,
                billing_cycle: row.try_get("billing_cycle")?,
                currency: row.try_get("currency")?,
                auto_renewal: row.try_get::<i64, _>("auto_renewal")? != 0,
                last_ip: row.try_get("last_ip")?,
                ip_v4: row.try_get("ip_v4")?,
                ip_v6: row.try_get("ip_v6")?,
                network_interface: row.try_get("network_interface")?,
                reset_day: row.try_get("reset_day")?,
                reset_timezone: row.try_get("reset_timezone")?,
                report_interval: row.try_get("report_interval")?,
                offline_after_seconds: offline_after_seconds(
                    row.try_get::<i64, _>("collect_interval")?,
                    row.try_get::<Option<String>, _>("offline_threshold")?
                        .and_then(|value| value.trim().parse::<i64>().ok())
                        .unwrap_or(DEFAULT_OFFLINE_THRESHOLD_SECONDS),
                ),
                collect_interval: row
                    .try_get::<i64, _>("collect_interval")?
                    .max(nodeflare_telemetry::MIN_UPLOAD_INTERVAL as i64),
                rx_correction: row.try_get("rx_correction")?,
                tx_correction: row.try_get("tx_correction")?,
                agent_mirror: row.try_get("agent_mirror")?,
                agent_remote_control: row.try_get::<i64, _>("agent_remote_control")? != 0,
                offline_notify_disabled: row.try_get::<i64, _>("offline_notify_disabled")? != 0,
                auto_update: row.try_get::<i64, _>("auto_update")? != 0,
                timestamp: report.as_ref().map(|report| report.timestamp),
                cpu: value(|r| r.cpu),
                load1: value(|r| r.load1),
                load5: value(|r| r.load5),
                load15: value(|r| r.load15),
                mem_used: integer(|r| r.mem_used),
                mem_total: integer(|r| r.mem_total),
                swap_used: integer(|r| r.swap_used),
                swap_total: integer(|r| r.swap_total),
                disk_used: integer(|r| r.disk_used),
                disk_total: integer(|r| r.disk_total),
                net_in: value(|r| r.net_in),
                net_out: value(|r| r.net_out),
                net_rx_total: Some(
                    integer(|r| r.net_rx_total)
                        .unwrap_or(row.try_get::<i64, _>("rx_correction")?.max(0)),
                ),
                net_tx_total: Some(
                    integer(|r| r.net_tx_total)
                        .unwrap_or(row.try_get::<i64, _>("tx_correction")?.max(0)),
                ),
                uptime: integer(|r| r.uptime),
                processes: integer(|r| r.processes),
                tcp_connections: integer(|r| r.tcp_connections),
                udp_connections: integer(|r| r.udp_connections),
                cpu_cores: integer(|r| r.cpu_cores),
                cpu_model: text(|r| &r.cpu_model),
                os: text(|r| &r.os),
                kernel: text(|r| &r.kernel),
                arch: text(|r| &r.arch),
                virtualization: text(|r| &r.virtualization),
                gpu_usage: value(|r| r.gpu_usage),
                gpu_model: text(|r| &r.gpu_model),
                agent_version: text(|r| &r.agent_version),
                disk_read_bps: value(|r| r.disk_read_bps),
                disk_write_bps: value(|r| r.disk_write_bps),
                disk_read_iops: value(|r| r.disk_read_iops),
                disk_write_iops: value(|r| r.disk_write_iops),
                disk_await_ms: value(|r| r.disk_await_ms),
                disk_utilization: value(|r| r.disk_utilization),
                disks: report.as_ref().map(|r| r.disks.clone()).unwrap_or_default(),
                gpus: report.as_ref().map(|r| r.gpus.clone()).unwrap_or_default(),
                latency: latency.remove(&id).unwrap_or_default(),
            })
        })
        .collect::<std::result::Result<Vec<_>, sqlx::Error>>()
        .map_err(Into::into)
}

pub async fn all_server_ids(db: &Database) -> Result<HashSet<String>> {
    let rows = sqlx::query("SELECT id FROM servers")
        .fetch_all(db.pool())
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| row.try_get::<String, _>("id").ok())
        .collect())
}

type ServerQuery<'q> = sqlx::query::Query<'q, sqlx::Any, sqlx::any::AnyArguments>;

// INSERT and UPDATE share the placeholder order from name through auto_update.
fn bind_server_fields<'q>(
    query: ServerQuery<'q>,
    input: &ServerInput,
    timestamp: i64,
    rx_correction: i64,
    tx_correction: i64,
) -> ServerQuery<'q> {
    query
        .bind(input.name.trim())
        .bind(input.region.trim())
        .bind(input.group_name.trim())
        .bind(input.tags.trim())
        .bind(i64::from(input.hidden))
        .bind(renewed_expiry(
            input.expires_at,
            input.billing_cycle,
            input.auto_renewal,
            timestamp,
        ))
        .bind(input.traffic_limit)
        .bind(&input.traffic_limit_type)
        .bind(input.price)
        .bind(input.billing_cycle)
        .bind(input.currency.to_ascii_uppercase())
        .bind(i64::from(input.auto_renewal))
        .bind(input.network_interface.trim())
        .bind(input.reset_day)
        .bind(input.reset_timezone.trim())
        .bind(input.report_interval)
        .bind(input.collect_interval)
        .bind(rx_correction)
        .bind(tx_correction)
        .bind(input.agent_mirror.trim().trim_end_matches('/'))
        .bind(i64::from(input.agent_remote_control))
        .bind(i64::from(input.offline_notify_disabled))
        .bind(i64::from(input.auto_update))
}

pub async fn create_server(db: &Database, input: &ServerInput) -> Result<(String, String)> {
    let id = uuid::Uuid::new_v4().to_string();
    let token = auth::random_token(32);
    let token_hash = auth::token_hash(&token);
    let timestamp = now();
    let mut transaction = db.pool().begin().await?;
    let query = sqlx::query(db.sql(
        "INSERT INTO servers( \
         id, token_hash, name, region, group_name, tags, hidden, expires_at, traffic_limit, \
         traffic_limit_type, price, billing_cycle, currency, auto_renewal, last_ip, ip_v4, ip_v6, \
         network_interface, reset_day, reset_timezone, report_interval, collect_interval, rx_correction, \
         tx_correction, agent_mirror, agent_remote_control, offline_notify_disabled, auto_update, created_at, updated_at, \
         sort_order) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, '', '', '', ?, ?, ?, ?, ?, ?, \
         ?, ?, ?, ?, ?, ?, ?, (SELECT COALESCE(MAX(sort_order), -1) + 1 FROM servers))",
    ))
    .bind(&id)
    .bind(&token_hash);
    bind_server_fields(
        query,
        input,
        timestamp,
        input.net_rx_total.or(input.rx_correction).unwrap_or(0),
        input.net_tx_total.or(input.tx_correction).unwrap_or(0),
    )
    .bind(timestamp)
    .bind(timestamp)
    .execute(&mut *transaction)
    .await?;
    sqlx::query(db.sql(
        "INSERT INTO latency_task_servers(task_id, server_id, assigned_at) \
         SELECT id, ?, ? FROM latency_tasks WHERE default_enabled=1 \
         ON CONFLICT(task_id, server_id) DO NOTHING",
    ))
    .bind(&id)
    .bind(timestamp)
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok((id, token))
}

pub async fn update_server(db: &Database, id: &str, input: &ServerInput) -> Result<bool> {
    let timestamp = now();
    let mut transaction = db.begin_write().await?;
    let previous = sqlx::query(db.sql(if db.is_postgres() {
        "SELECT rx_correction, tx_correction FROM servers WHERE id=? FOR UPDATE"
    } else {
        "SELECT rx_correction, tx_correction FROM servers WHERE id=?"
    }))
    .bind(id)
    .fetch_optional(&mut *transaction)
    .await?;
    let Some(previous) = previous else {
        transaction.rollback().await?;
        return Ok(false);
    };
    let mut traffic = super::ingest::load_traffic_state(db, &mut *transaction, id).await?;
    let timezone_name = input.reset_timezone.trim();
    let timezone = crate::db::iana_timezone(timezone_name)?;
    let cycle_key = super::ingest::traffic_cycle_key(timestamp, input.reset_day, &timezone);
    let reset = traffic.timestamp != 0
        && (traffic.cycle_key != cycle_key
            || traffic.reset_day != input.reset_day
            || traffic.reset_timezone != timezone_name);
    if reset {
        traffic.cycle_key = cycle_key;
        traffic.reset_day = input.reset_day;
        traffic.reset_timezone = timezone_name.to_string();
        traffic.used_rx = 0;
        traffic.used_tx = 0;
        super::ingest::save_traffic_state(db, &mut transaction, id, &traffic).await?;
    }
    let rx_correction = input
        .net_rx_total
        .map(|total| total - traffic.used_rx)
        .or(input.rx_correction)
        .unwrap_or(if reset {
            0
        } else {
            previous.try_get("rx_correction")?
        });
    let tx_correction = input
        .net_tx_total
        .map(|total| total - traffic.used_tx)
        .or(input.tx_correction)
        .unwrap_or(if reset {
            0
        } else {
            previous.try_get("tx_correction")?
        });
    let query = sqlx::query(db.sql(
        "UPDATE servers SET name=?, region=?, group_name=?, tags=?, hidden=?, expires_at=?, \
         traffic_limit=?, traffic_limit_type=?, price=?, billing_cycle=?, currency=?, auto_renewal=?, \
         network_interface=?, reset_day=?, reset_timezone=?, report_interval=?, collect_interval=?, rx_correction=?, \
         tx_correction=?, agent_mirror=?, agent_remote_control=?, offline_notify_disabled=?, auto_update=?, updated_at=? \
         WHERE id=?",
    ));
    bind_server_fields(query, input, timestamp, rx_correction, tx_correction)
        .bind(timestamp)
        .bind(id)
        .execute(&mut *transaction)
        .await?;
    if input.expires_at.is_none() || (input.auto_renewal && input.billing_cycle > 0) {
        // Cancels retries too, via the notification outbox foreign key.
        sqlx::query(db.sql("DELETE FROM alert_states WHERE state_key=?"))
            .bind(format!("expiry:{id}"))
            .execute(&mut *transaction)
            .await?;
    }
    // Keep the snapshot and calibration atomic, without changing last-seen.
    let latest: Option<String> =
        sqlx::query_scalar(db.sql("SELECT latest_json FROM server_latest_state WHERE server_id=?"))
            .bind(id)
            .fetch_optional(&mut *transaction)
            .await?;
    if let Some(latest) = latest.filter(|value| !value.is_empty() && value != "{}") {
        let mut report: AgentReport = serde_json::from_str(&latest)?;
        report.net_rx_total = traffic.used_rx.saturating_add(rx_correction).max(0);
        report.net_tx_total = traffic.used_tx.saturating_add(tx_correction).max(0);
        sqlx::query(db.sql("UPDATE server_latest_state SET latest_json=? WHERE server_id=?"))
            .bind(serde_json::to_string(&report)?)
            .bind(id)
            .execute(&mut *transaction)
            .await?;
    }
    transaction.commit().await?;
    Ok(true)
}

pub async fn delete_server(db: &Database, id: &str) -> Result<bool> {
    let result = sqlx::query(db.sql("DELETE FROM servers WHERE id=?"))
        .bind(id)
        .execute(db.pool())
        .await?;
    Ok(result.rows_affected() > 0)
}

pub async fn patch_servers(
    db: &Database,
    ids: &[String],
    patch: &crate::models::ServerPatch,
) -> Result<bool> {
    let mut tx = db.begin_write().await?;
    let timestamp = now();
    let task = patch.assign_task.as_ref().or(patch.remove_task.as_ref());
    if let Some(task) = task {
        let sql = if db.is_postgres() {
            "SELECT id FROM latency_tasks WHERE id=? FOR UPDATE"
        } else {
            "SELECT id FROM latency_tasks WHERE id=?"
        };
        if sqlx::query(db.sql(sql))
            .bind(task)
            .fetch_optional(&mut *tx)
            .await?
            .is_none()
        {
            return Ok(false);
        }
    }
    for id in ids {
        let changed = sqlx::query(db.sql(
            "UPDATE servers SET group_name=COALESCE(?,group_name),tags=COALESCE(?,tags), \
             hidden=COALESCE(?,hidden),offline_notify_disabled=COALESCE(?,offline_notify_disabled), \
             auto_update=COALESCE(?,auto_update),collect_interval=COALESCE(?,collect_interval), \
             report_interval=COALESCE(?,report_interval),updated_at=? WHERE id=? \
             AND COALESCE(?,collect_interval)<=COALESCE(?,report_interval) \
             AND COALESCE(?,report_interval)<=COALESCE(?,collect_interval)*?"
        )).bind(patch.group_name.as_deref().map(str::trim)).bind(patch.tags.as_deref().map(str::trim))
          .bind(patch.hidden.map(i64::from)).bind(patch.offline_notify_disabled.map(i64::from))
          .bind(patch.auto_update.map(i64::from)).bind(patch.collect_interval).bind(patch.report_interval)
          .bind(timestamp).bind(id).bind(patch.collect_interval).bind(patch.report_interval)
          .bind(patch.report_interval).bind(patch.collect_interval).bind(nodeflare_telemetry::MAX_SAMPLES as i64)
          .execute(&mut *tx).await?;
        if changed.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(false);
        }
        if let Some(task) = &patch.assign_task {
            sqlx::query(db.sql("INSERT INTO latency_task_servers(task_id,server_id,assigned_at) VALUES(?,?,?) ON CONFLICT(task_id,server_id) DO NOTHING"))
                .bind(task).bind(id).bind(timestamp).execute(&mut *tx).await?;
        } else if let Some(task) = &patch.remove_task {
            sqlx::query(db.sql("DELETE FROM latency_task_servers WHERE task_id=? AND server_id=?"))
                .bind(task)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(true)
}

pub async fn delete_servers(db: &Database, ids: &[String]) -> Result<()> {
    let mut transaction = db.pool().begin().await?;
    for id in ids {
        sqlx::query(db.sql("DELETE FROM servers WHERE id=?"))
            .bind(id)
            .execute(&mut *transaction)
            .await?;
    }
    transaction.commit().await?;
    Ok(())
}

pub async fn reorder_servers(db: &Database, ids: &[String]) -> Result<()> {
    let mut transaction = db.pool().begin().await?;
    for (index, id) in ids.iter().enumerate() {
        sqlx::query(db.sql("UPDATE servers SET sort_order=?, updated_at=? WHERE id=?"))
            .bind(index as i64)
            .bind(now())
            .bind(id)
            .execute(&mut *transaction)
            .await?;
    }
    transaction.commit().await?;
    Ok(())
}

pub async fn agent_install_token(db: &Database, id: &str) -> Result<Option<String>> {
    // Install scripts persist this exact token for ongoing telemetry. It is not
    // an enrollment-only code: expiring it would disconnect installed agents.
    // A TTL requires a separate exchange for a durable reporting credential.
    let token = auth::random_token(32);
    // The existence check and the insert share one transaction so a server
    // deleted in between cannot turn a missing node into a foreign-key 500.
    let mut transaction = db.begin_write().await?;
    let exists = sqlx::query_scalar::<_, String>(db.sql(if db.is_postgres() {
        "SELECT id FROM servers WHERE id=? FOR UPDATE"
    } else {
        "SELECT id FROM servers WHERE id=?"
    }))
    .bind(id)
    .fetch_optional(&mut *transaction)
    .await?;
    if exists.is_none() {
        transaction.rollback().await?;
        return Ok(None);
    }
    sqlx::query(db.sql(
        "INSERT INTO server_install_tokens(token_hash, server_id, created_at) VALUES (?, ?, ?)",
    ))
    .bind(auth::token_hash(&token))
    .bind(id)
    .bind(now())
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(Some(token))
}

/// Explicit rotation revokes the primary credential and every installation
/// alias in one transaction. Generating an installation command does not rotate.
pub async fn rotate_agent_token(db: &Database, id: &str) -> Result<Option<String>> {
    let token = auth::random_token(32);
    let mut transaction = db.begin_write().await?;
    let result = sqlx::query(
        db.sql("UPDATE servers SET token_hash=?, agent_instance='', updated_at=? WHERE id=?"),
    )
    .bind(auth::token_hash(&token))
    .bind(now())
    .bind(id)
    .execute(&mut *transaction)
    .await?;
    if result.rows_affected() == 0 {
        transaction.rollback().await?;
        return Ok(None);
    }
    sqlx::query(db.sql("DELETE FROM server_install_tokens WHERE server_id=?"))
        .bind(id)
        .execute(&mut *transaction)
        .await?;
    // The new installation may report counters from a different machine.
    // Preserve this cycle's usage and calibration, but do not diff across hosts.
    sqlx::query(db.sql("UPDATE server_traffic_state SET baseline_pending=1 WHERE server_id=?"))
        .bind(id)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    Ok(Some(token))
}

pub async fn server_name(db: &Database, id: &str) -> Result<Option<String>> {
    Ok(
        sqlx::query_scalar::<_, String>(db.sql("SELECT name FROM servers WHERE id=?"))
            .bind(id)
            .fetch_optional(db.pool())
            .await?,
    )
}

pub async fn bind_agent_instance(db: &Database, id: &str, instance: &str) -> Result<bool> {
    let result =
        sqlx::query(db.sql("UPDATE servers SET agent_instance=? WHERE id=? AND agent_instance=''"))
            .bind(instance)
            .bind(id)
            .execute(db.pool())
            .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn agent_identity(db: &Database, token: &str) -> Result<Option<AgentIdentity>> {
    let token_hash = auth::token_hash(token);
    // Use UNION ALL so SQLite and PostgreSQL hit both `servers(token_hash)` and
    // `server_install_tokens(token_hash)` primary/unique indexes instead of scanning `servers`.
    let row = sqlx::query(db.sql(
        "SELECT id, hidden, report_interval, reset_day, reset_timezone, rx_correction, \
         tx_correction, agent_instance FROM servers WHERE token_hash=? \
         UNION ALL \
         SELECT s.id, s.hidden, s.report_interval, s.reset_day, s.reset_timezone, s.rx_correction, \
         s.tx_correction, s.agent_instance FROM server_install_tokens t \
         JOIN servers s ON s.id=t.server_id WHERE t.token_hash=? \
         LIMIT 1",
    ))
    .bind(&token_hash)
    .bind(&token_hash)
    .fetch_optional(db.pool())
    .await?;
    row.map(|row| {
        let stored_timezone: String = row.try_get("reset_timezone")?;
        // 时区非法（手改过数据库、从旧备份导入）时不能整体失败：那会让该节点的
        // agent 再也连不上，而修复它又需要后台本身能正常工作。回退到默认时区
        // 并留下日志，其余字段照常可用。
        let reset_timezone = match crate::db::iana_timezone(&stored_timezone) {
            Ok(timezone) => timezone,
            Err(_) => {
                tracing::warn!(
                    server_id = %row.try_get::<String, _>("id")?,
                    reset_timezone = %stored_timezone,
                    "invalid traffic reset timezone; falling back to the default"
                );
                crate::db::iana_timezone(crate::db::DEFAULT_NOTIFICATION_TIMEZONE)
                    .expect("default timezone is a valid IANA name")
            }
        };
        Ok::<AgentIdentity, anyhow::Error>(AgentIdentity {
            server_id: row.try_get("id")?,
            agent_instance: row.try_get("agent_instance")?,
            hidden: row.try_get::<i64, _>("hidden")? != 0,
            report_interval: row.try_get("report_interval")?,
            reset_day: row.try_get("reset_day")?,
            reset_timezone,
            rx_correction: row.try_get("rx_correction")?,
            tx_correction: row.try_get("tx_correction")?,
        })
    })
    .transpose()
}

pub async fn agent_config(db: &Database, id: &str) -> Result<Option<serde_json::Value>> {
    let row = sqlx::query(db.sql(
        "SELECT report_interval, collect_interval, network_interface, agent_mirror, auto_update \
         FROM servers WHERE id=?",
    ))
    .bind(id)
    .fetch_optional(db.pool())
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let tasks = super::latency::tasks_for_server(db, id).await?;
    Ok(Some(serde_json::json!({
        "report_interval": row.try_get::<i64, _>("report_interval")?,
        "collect_interval": row.try_get::<i64, _>("collect_interval")?.max(nodeflare_telemetry::MIN_UPLOAD_INTERVAL as i64),
        "network_interface": row.try_get::<String, _>("network_interface")?,
        "agent_mirror": row.try_get::<String, _>("agent_mirror")?,
        "auto_update": row.try_get::<i64, _>("auto_update")? != 0,
        "latency_tasks": tasks,
    })))
}

pub async fn public_server_exists(db: &Database, server_id: &str) -> Result<bool> {
    let count = sqlx::query_scalar::<_, i64>(
        db.sql("SELECT COUNT(*) FROM servers WHERE id=? AND hidden=0"),
    )
    .bind(server_id)
    .fetch_one(db.pool())
    .await?;
    Ok(count > 0)
}

#[cfg(test)]
mod credential_tests {
    use super::*;

    #[tokio::test]
    async fn rotation_revokes_all_old_credentials_for_only_the_selected_node() {
        let db = crate::db::connect("sqlite::memory:").await.unwrap();
        db.migrate().await.unwrap();
        for (id, token) in [("one", "primary-one"), ("two", "primary-two")] {
            sqlx::query(
                "INSERT INTO servers(id,name,token_hash,created_at,updated_at) VALUES (?,?,?,1,1)",
            )
            .bind(id)
            .bind(id)
            .bind(auth::token_hash(token))
            .execute(db.pool())
            .await
            .unwrap();
        }
        let alias = agent_install_token(&db, "one").await.unwrap().unwrap();
        let instance = "a".repeat(32);
        let other = "b".repeat(32);
        assert!(bind_agent_instance(&db, "one", &instance).await.unwrap());
        assert!(!bind_agent_instance(&db, "one", &other).await.unwrap());
        for credential in ["primary-one", &alias] {
            let identity = agent_identity(&db, credential).await.unwrap().unwrap();
            assert!(identity.accepts_instance(Some(&instance)));
            assert!(!identity.accepts_instance(Some(&other)));
            assert!(!identity.accepts_instance(None));
        }
        let token = rotate_agent_token(&db, "one").await.unwrap().unwrap();
        assert!(bind_agent_instance(&db, "one", &other).await.unwrap());
        for revoked in ["primary-one", &alias] {
            assert!(agent_identity(&db, revoked).await.unwrap().is_none());
        }
        assert_eq!(
            agent_identity(&db, &token)
                .await
                .unwrap()
                .unwrap()
                .server_id,
            "one"
        );
        assert!(agent_identity(&db, "primary-two").await.unwrap().is_some());
        assert!(rotate_agent_token(&db, "missing").await.unwrap().is_none());
        // A new installation command remains valid without revoking the new primary.
        let alias = agent_install_token(&db, "one").await.unwrap().unwrap();
        assert!(agent_identity(&db, &token).await.unwrap().is_some());
        assert!(agent_identity(&db, &alias).await.unwrap().is_some());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn offline_window_scales_with_the_live_upload_interval() {
        // 站点下限 180s：短周期节点用下限，长周期节点用 3 个周期。
        assert_eq!(super::offline_after_seconds(60, 180), 180);
        assert_eq!(super::offline_after_seconds(15, 180), 180);
        assert_eq!(super::offline_after_seconds(3, 30), 30);
        assert_eq!(super::offline_after_seconds(15, 30), 45);
        // 站点下限调低时也不能低于 3 个周期，避免长间隔节点被误判。
        assert_eq!(super::offline_after_seconds(60, 30), 180);
        // 站点下限调高时以站点为准。
        assert_eq!(super::offline_after_seconds(15, 600), 600);
        // 结果始终落在 30..=3600 内。
        assert_eq!(super::offline_after_seconds(3600, 3600), 3600);
    }

    use super::renewed_expiry;

    #[test]
    fn auto_renewal_handles_boundaries_and_timestamp_limits() {
        let cycle = 30 * 86_400;
        let expiry = 1_800_000_000;
        assert_eq!(
            renewed_expiry(Some(expiry), 30, true, expiry - 1),
            Some(expiry)
        );
        assert_eq!(
            renewed_expiry(Some(expiry), 30, true, expiry),
            Some(expiry + cycle)
        );
        assert_eq!(
            renewed_expiry(Some(expiry), 30, true, expiry + cycle),
            Some(expiry + 2 * cycle)
        );
        assert_eq!(
            renewed_expiry(Some(expiry), 30, false, expiry),
            Some(expiry)
        );
        assert_eq!(renewed_expiry(Some(expiry), 0, true, expiry), Some(expiry));
        assert_eq!(renewed_expiry(None, 30, true, expiry), None);

        let renewed = renewed_expiry(Some(i64::MIN), 30, true, expiry).unwrap();
        assert!(renewed > expiry && renewed <= expiry + cycle);
        assert_eq!(
            (i128::from(renewed) - i128::from(i64::MIN)) % i128::from(cycle),
            0
        );
        assert_eq!(
            renewed_expiry(Some(i64::MAX - 1), 30, true, i64::MAX),
            Some(i64::MAX - 1)
        );
    }
}
