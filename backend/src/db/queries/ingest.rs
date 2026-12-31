use super::super::{Database, now};
use super::history::{HISTORY_AGGREGATE_COLUMNS, HistoryRow, aggregate_history};
use super::{AgentIdentity, PersistResult, TrafficState};
use crate::models::AgentReport;
use anyhow::{Context, Result, ensure};
use nodeflare_telemetry::MAX_SAMPLES;
use sqlx::any::AnyArguments;
use sqlx::{Any, Arguments, AssertSqlSafe, Row, Transaction};
use std::collections::HashMap;

const HISTORY_INSERT_BATCH_ROWS: usize = 500;
const LATENCY_INSERT_BATCH_ROWS: usize = 500;

struct InvalidateHistory<'a> {
    db: &'a Database,
    since: i64,
}

impl Drop for InvalidateHistory<'_> {
    fn drop(&mut self) {
        self.db.history_compaction.mark_dirty_since(self.since);
    }
}

/// The buffer validates each arrival against its own clock. A pending batch can
/// span several minutes, so no single validation time applies to every sample.
pub(crate) async fn save_agent_batch(
    db: &Database,
    identity: &AgentIdentity,
    batch_id: &str,
    reports: &[AgentReport],
    remote_ip: &str,
) -> Result<PersistResult> {
    ensure!(!reports.is_empty(), "report batch contains no samples");
    ensure!(reports.len() <= MAX_SAMPLES, "too many telemetry samples");
    debug_assert!(
        reports
            .windows(2)
            .all(|pair| pair[0].timestamp < pair[1].timestamp)
    );

    let mut transaction = db.begin_write().await?;
    if db.is_postgres() {
        sqlx::query("SELECT id FROM servers WHERE id=$1 FOR UPDATE")
            .bind(&identity.server_id)
            .fetch_one(&mut *transaction)
            .await?;
    }
    let latest_row = sqlx::query(
        db.sql("SELECT latest_timestamp, last_batch_id FROM server_latest_state WHERE server_id=?"),
    )
    .bind(&identity.server_id)
    .fetch_optional(&mut *transaction)
    .await?;
    let persisted_before = latest_row
        .as_ref()
        .and_then(|row| row.try_get::<i64, _>("latest_timestamp").ok())
        .unwrap_or(0);
    let replay = latest_row.as_ref().is_some_and(|row| {
        row.try_get::<String, _>("last_batch_id").ok().as_deref() == Some(batch_id)
    });
    let start = reports.partition_point(|report| report.timestamp <= persisted_before);
    if replay || start == reports.len() {
        transaction.rollback().await?;
        return Ok(PersistResult::new(identity, persisted_before, Vec::new()));
    }

    let mut reports = reports[start..].to_vec();
    let current = now();
    let mut traffic = load_traffic_state(db, &mut *transaction, &identity.server_id).await?;
    // Read once under the transaction's write lock. A previous flush may have
    // cleared the corrections while the connection still holds the old identity.
    let mut identity = identity.clone();
    if let Some((rx_correction, tx_correction)) =
        load_corrections(db, &mut transaction, &identity.server_id).await?
    {
        identity.rx_correction = rx_correction;
        identity.tx_correction = tx_correction;
    }
    let mut rolled_over = false;
    for report in &mut reports {
        rolled_over |= apply_traffic(report, &mut traffic, &identity);
    }
    if rolled_over {
        // 落库清零，避免下批上报又加回来。
        sqlx::query(db.sql(
            "UPDATE servers SET rx_correction=0, tx_correction=0, updated_at=? \
             WHERE id=? AND (rx_correction<>0 OR tx_correction<>0)",
        ))
        .bind(current)
        .bind(&identity.server_id)
        .execute(&mut *transaction)
        .await?;
    }

    // Persistence/upload cadence is independent of the stored history resolution.
    let history_rows = aggregate_history(&reports, 60);
    save_history_rows(db, &mut transaction, &identity.server_id, &history_rows).await?;
    save_latency_rows(db, &mut transaction, &identity.server_id, &reports).await?;
    let latest = reports.last().context("report batch became empty")?;
    let persisted_through = latest.timestamp;
    let latest_json = serde_json::to_string(latest)?;
    sqlx::query(db.sql(
        "INSERT INTO server_latest_state(server_id, latest_timestamp, latest_json, last_batch_id) \
         VALUES (?, ?, ?, ?) \
         ON CONFLICT(server_id) DO UPDATE SET latest_timestamp=excluded.latest_timestamp, \
         latest_json=excluded.latest_json, last_batch_id=excluded.last_batch_id",
    ))
    .bind(&identity.server_id)
    .bind(latest.timestamp)
    .bind(latest_json)
    .bind(batch_id)
    .execute(&mut *transaction)
    .await?;
    save_traffic_state(db, &mut transaction, &identity.server_id, &traffic).await?;
    // Node metadata is not a heartbeat: last-seen comes from latest_timestamp.
    // Avoid rewriting this wide row on every persistence batch when its IPs
    // have not changed. Empty reported addresses still preserve known IPs.
    sqlx::query(db.sql(
        "UPDATE servers SET last_ip=?, ip_v4=CASE WHEN ?='' THEN ip_v4 ELSE ? END, \
         ip_v6=CASE WHEN ?='' THEN ip_v6 ELSE ? END, updated_at=? WHERE id=? \
         AND (last_ip<>? OR (?<>'' AND ip_v4<>?) OR (?<>'' AND ip_v6<>?))",
    ))
    .bind(remote_ip)
    .bind(&latest.ip_v4)
    .bind(&latest.ip_v4)
    .bind(&latest.ip_v6)
    .bind(&latest.ip_v6)
    .bind(current)
    .bind(&identity.server_id)
    .bind(remote_ip)
    .bind(&latest.ip_v4)
    .bind(&latest.ip_v4)
    .bind(&latest.ip_v6)
    .bind(&latest.ip_v6)
    .execute(&mut *transaction)
    .await?;
    // Rewind cached compaction cursors after the commit. A cancelled commit
    // can still reach the database, so invalidate on Drop even on that path.
    let _invalidate_history =
        InvalidateHistory {
            db,
            since: history_rows
                .iter()
                .map(|row| row.report.timestamp)
                .chain(reports.iter().flat_map(|report| {
                    report.latency_results.iter().map(|sample| sample.timestamp)
                }))
                .min()
                .unwrap_or(latest.timestamp),
        };
    transaction.commit().await?;
    Ok(PersistResult::new(&identity, persisted_through, reports))
}

pub(crate) async fn load_traffic_state<'e, E>(
    db: &Database,
    executor: E,
    server_id: &str,
) -> Result<TrafficState>
where
    E: sqlx::Executor<'e, Database = Any>,
{
    let row = sqlx::query(db.sql(
        "SELECT cycle_key, reset_day, reset_timezone, timestamp, raw_rx, raw_tx, used_rx, used_tx, baseline_pending \
         FROM server_traffic_state WHERE server_id=?",
    ))
    .bind(server_id)
    .fetch_optional(executor)
    .await?;
    row.map(|row| {
        Ok::<TrafficState, sqlx::Error>(TrafficState {
            cycle_key: row.try_get("cycle_key")?,
            reset_day: row.try_get("reset_day")?,
            reset_timezone: row.try_get("reset_timezone")?,
            timestamp: row.try_get("timestamp")?,
            raw_rx: row.try_get("raw_rx")?,
            raw_tx: row.try_get("raw_tx")?,
            used_rx: row.try_get("used_rx")?,
            used_tx: row.try_get("used_tx")?,
            baseline_pending: row.try_get::<i64, _>("baseline_pending")? != 0,
            corrections_expired: false,
        })
    })
    .transpose()
    .map(Option::unwrap_or_default)
    .map_err(Into::into)
}

/// 读取节点当前的手动校准量。与连接上的缓存分开取，保证账期切换后
/// 的清零能立刻被后续批次看到。
async fn load_corrections(
    db: &Database,
    transaction: &mut Transaction<'_, Any>,
    server_id: &str,
) -> Result<Option<(i64, i64)>> {
    let row = sqlx::query(db.sql("SELECT rx_correction, tx_correction FROM servers WHERE id=?"))
        .bind(server_id)
        .fetch_optional(&mut **transaction)
        .await?;
    row.map(|row| {
        Ok::<_, sqlx::Error>((
            row.try_get::<i64, _>("rx_correction")?,
            row.try_get::<i64, _>("tx_correction")?,
        ))
    })
    .transpose()
    .map_err(Into::into)
}

pub(crate) async fn agent_traffic_state(db: &Database, server_id: &str) -> Result<TrafficState> {
    load_traffic_state(db, db.pool(), server_id).await
}

/// 把一批上报折算成"本周期已用流量"，并把结果写回 report 的累计字段。
///
/// 返回值表示本次是否跨入了新的账期：手动校准只对设置它时所在的那个账期有意义，
/// 调用方收到 true 后要把节点上的校准量清掉，否则新周期会凭空多出上一周期的量。
pub(crate) fn apply_traffic(
    report: &mut AgentReport,
    state: &mut TrafficState,
    identity: &AgentIdentity,
) -> bool {
    if report.timestamp <= state.timestamp {
        apply_corrections(report, state, identity);
        return false;
    }
    let timezone_name = identity
        .reset_timezone
        .iana_name()
        .expect("validated IANA timezone");
    let cycle_key = traffic_cycle_key(
        report.timestamp,
        identity.reset_day,
        &identity.reset_timezone,
    );
    let same_reset_rule =
        state.reset_day == identity.reset_day && state.reset_timezone == timezone_name;
    // An offline edit can already place the calibration in the current cycle.
    // Backfilled samples from the previous cycle still advance raw counters,
    // but must not rewind that cycle or expire its new calibration.
    if state.timestamp != 0 && same_reset_rule && cycle_key < state.cycle_key {
        state.timestamp = report.timestamp;
        state.raw_rx = report.net_rx_total.max(0);
        state.raw_tx = report.net_tx_total.max(0);
        apply_corrections(report, state, identity);
        return false;
    }
    let awaiting_baseline = state.timestamp != 0
        && same_reset_rule
        && traffic_cycle_key(
            state.timestamp,
            identity.reset_day,
            &identity.reset_timezone,
        ) < state.cycle_key;
    // 换账期或换了重置规则都要重新开始计数。
    let rolled_over = state.timestamp != 0 && (state.cycle_key != cycle_key || !same_reset_rule);
    if state.timestamp == 0 {
        // The first counters include traffic from before enrollment, possibly
        // from earlier billing cycles. Establish a baseline without charging it
        // to this cycle; explicit corrections can supply known prior usage.
        state.used_rx = 0;
        state.used_tx = 0;
    } else if rolled_over {
        state.used_rx = 0;
        state.used_tx = 0;
        state.corrections_expired = true;
    } else if !awaiting_baseline && !state.baseline_pending {
        let rx_delta = if report.net_rx_total >= state.raw_rx {
            report.net_rx_total - state.raw_rx
        } else {
            report.net_rx_total
        };
        let tx_delta = if report.net_tx_total >= state.raw_tx {
            report.net_tx_total - state.raw_tx
        } else {
            report.net_tx_total
        };
        state.used_rx = state.used_rx.saturating_add(rx_delta.max(0));
        state.used_tx = state.used_tx.saturating_add(tx_delta.max(0));
    }
    state.cycle_key = cycle_key;
    state.baseline_pending = false;
    state.reset_day = identity.reset_day;
    state.reset_timezone = timezone_name.to_string();
    state.timestamp = report.timestamp;
    state.raw_rx = report.net_rx_total.max(0);
    state.raw_tx = report.net_tx_total.max(0);
    apply_corrections(report, state, identity);
    rolled_over
}

fn apply_corrections(report: &mut AgentReport, state: &TrafficState, identity: &AgentIdentity) {
    let (rx, tx) = if state.corrections_expired {
        (0, 0)
    } else {
        (identity.rx_correction, identity.tx_correction)
    };
    report.net_rx_total = state.used_rx.saturating_add(rx).max(0);
    report.net_tx_total = state.used_tx.saturating_add(tx).max(0);
}
pub(crate) async fn save_traffic_state(
    db: &Database,
    transaction: &mut Transaction<'_, Any>,
    server_id: &str,
    state: &TrafficState,
) -> Result<()> {
    sqlx::query(db.sql(
        "INSERT INTO server_traffic_state(server_id, cycle_key, reset_day, reset_timezone, timestamp, raw_rx, \
         raw_tx, used_rx, used_tx, baseline_pending) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(server_id) DO UPDATE SET cycle_key=excluded.cycle_key, \
         reset_day=excluded.reset_day, reset_timezone=excluded.reset_timezone, \
         timestamp=excluded.timestamp, raw_rx=excluded.raw_rx, \
         raw_tx=excluded.raw_tx, used_rx=excluded.used_rx, used_tx=excluded.used_tx, \
         baseline_pending=excluded.baseline_pending",
    ))
    .bind(server_id)
    .bind(state.cycle_key)
    .bind(state.reset_day)
    .bind(&state.reset_timezone)
    .bind(state.timestamp)
    .bind(state.raw_rx)
    .bind(state.raw_tx)
    .bind(state.used_rx)
    .bind(state.used_tx)
    .bind(i64::from(state.baseline_pending))
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

/// Builds one row's `($1,$2,…)` value group, advancing the shared counter.
///
/// PostgreSQL needs numbered placeholders while SQLite (and the `Any` driver
/// on it) uses `?`, so batch inserts cannot use a single static statement.
pub(crate) fn placeholder_group(
    db: &Database,
    parameter_index: &mut usize,
    columns: usize,
) -> String {
    let mut placeholders = Vec::with_capacity(columns);
    for _ in 0..columns {
        if db.is_postgres() {
            placeholders.push(format!("${}", *parameter_index));
            *parameter_index += 1;
        } else {
            placeholders.push("?".to_string());
        }
    }
    format!("({})", placeholders.join(","))
}
pub(crate) async fn save_history_rows(
    db: &Database,
    transaction: &mut Transaction<'_, Any>,
    server_id: &str,
    rows: &[HistoryRow],
) -> Result<()> {
    let merge_sql = history_merge_sql();
    for batch in rows.chunks(HISTORY_INSERT_BATCH_ROWS) {
        let mut arguments = AnyArguments::default();
        let mut parameter_index = 1_usize;
        let mut value_groups = Vec::with_capacity(batch.len());
        for row in batch {
            let report = &row.report;
            value_groups.push(placeholder_group(
                db,
                &mut parameter_index,
                27 + HISTORY_AGGREGATE_COLUMNS.len(),
            ));
            macro_rules! add {
                ($value:expr) => {
                    arguments.add($value).map_err(|error| {
                        anyhow::anyhow!("无法编码历史指标数据库字段：{error}")
                    })?
                };
            }
            add!(server_id.to_string());
            add!(report.timestamp);
            add!(report.cpu);
            add!(report.load1);
            add!(report.load5);
            add!(report.load15);
            add!(report.mem_used);
            add!(report.mem_total);
            add!(report.swap_used);
            add!(report.swap_total);
            add!(report.disk_used);
            add!(report.disk_total);
            add!(report.net_in);
            add!(report.net_out);
            add!(report.net_rx_total);
            add!(report.net_tx_total);
            add!(report.uptime);
            add!(report.processes);
            add!(report.tcp_connections);
            add!(report.udp_connections);
            add!(report.gpu_usage);
            add!(report.disk_read_bps);
            add!(report.disk_write_bps);
            add!(report.disk_read_iops);
            add!(report.disk_write_iops);
            add!(report.disk_await_ms);
            add!(report.disk_utilization);
            add!(row.sample_count);
            add!(row.first_timestamp);
            add!(row.last_timestamp);
            add!(row.cpu_min);
            add!(row.cpu_max);
            add!(row.mem_used_max);
            add!(row.memory_avg);
            add!(row.memory_min);
            add!(row.disk_avg);
            add!(row.disk_min);
            add!(row.net_in_avg);
            add!(row.net_in_min);
            add!(row.net_out_avg);
            add!(row.net_out_min);
        }
        let sql = format!(
            "INSERT INTO metric_history(server_id, timestamp, cpu, load1, load5, load15, \
             mem_used, mem_total, swap_used, swap_total, disk_used, disk_total, net_in, net_out, \
             net_rx_total, net_tx_total, uptime, processes, tcp_connections, udp_connections, \
             gpu_usage, disk_read_bps, disk_write_bps, disk_read_iops, disk_write_iops, \
             disk_await_ms, disk_utilization, {}) VALUES {} \
             ON CONFLICT(server_id, timestamp) DO UPDATE SET {}",
            HISTORY_AGGREGATE_COLUMNS.join(","),
            value_groups.join(","),
            merge_sql,
        );
        sqlx::query_with(AssertSqlSafe(sql), arguments)
            .persistent(false)
            .execute(&mut **transaction)
            .await?;
    }
    Ok(())
}
pub(crate) fn history_merge_sql() -> String {
    let mut updates = Vec::new();
    for column in [
        "cpu",
        "load1",
        "load5",
        "load15",
        "gpu_usage",
        "mem_used",
        "swap_used",
    ] {
        let mean = format!(
            "(CAST(metric_history.{column} AS DOUBLE PRECISION)*metric_history.sample_count \
             +excluded.{column}*excluded.sample_count)/(metric_history.sample_count+excluded.sample_count)"
        );
        let value = if matches!(column, "mem_used" | "swap_used") {
            format!("CAST(ROUND({mean}) AS BIGINT)")
        } else {
            mean
        };
        updates.push(format!("{column}={value}"));
    }
    for column in [
        "mem_total",
        "swap_total",
        "disk_used",
        "disk_total",
        "net_in",
        "net_out",
        "processes",
        "tcp_connections",
        "udp_connections",
        "disk_read_bps",
        "disk_write_bps",
        "disk_read_iops",
        "disk_write_iops",
        "disk_await_ms",
        "disk_utilization",
    ] {
        updates.push(format!(
            "{column}=CASE WHEN metric_history.{column}>excluded.{column} \
            THEN metric_history.{column} ELSE excluded.{column} END"
        ));
    }
    for (column, fallback, minimum) in [
        ("cpu_min", "metric_history.cpu", true),
        ("cpu_max", "metric_history.cpu", false),
        ("mem_used_max", "metric_history.mem_used", false),
    ] {
        let old = format!("COALESCE(metric_history.{column},{fallback})");
        let comparison = if minimum { "<" } else { ">" };
        updates.push(format!(
            "{column}=CASE WHEN {old}{comparison}excluded.{column} \
            THEN {old} ELSE excluded.{column} END"
        ));
    }
    for (prefix, fallback) in [
        (
            "memory",
            "CASE WHEN metric_history.mem_total>0 THEN CAST(metric_history.mem_used AS DOUBLE PRECISION)*100.0/metric_history.mem_total ELSE 0.0 END",
        ),
        (
            "disk",
            "CASE WHEN metric_history.disk_total>0 THEN CAST(metric_history.disk_used AS DOUBLE PRECISION)*100.0/metric_history.disk_total ELSE 0.0 END",
        ),
        ("net_in", "metric_history.net_in"),
        ("net_out", "metric_history.net_out"),
    ] {
        let mean = format!("COALESCE(metric_history.{prefix}_avg,{fallback})");
        let min = format!("COALESCE(metric_history.{prefix}_min,{fallback})");
        updates.push(format!(
            "{prefix}_avg=({mean}*metric_history.sample_count \
            +excluded.{prefix}_avg*excluded.sample_count)/(metric_history.sample_count+excluded.sample_count)"
        ));
        updates.push(format!(
            "{prefix}_min=CASE WHEN {min}<excluded.{prefix}_min \
            THEN {min} ELSE excluded.{prefix}_min END"
        ));
    }
    for column in ["net_rx_total", "net_tx_total", "uptime", "last_timestamp"] {
        updates.push(format!("{column}=excluded.{column}"));
    }
    updates.push(
        "first_timestamp=CASE WHEN COALESCE(NULLIF(metric_history.first_timestamp,0),metric_history.timestamp)<excluded.first_timestamp THEN \
        COALESCE(NULLIF(metric_history.first_timestamp,0),metric_history.timestamp) \
        ELSE excluded.first_timestamp END"
            .to_string(),
    );
    updates.push("sample_count=metric_history.sample_count+excluded.sample_count".to_string());
    updates.join(",")
}
async fn save_latency_rows(
    db: &Database,
    transaction: &mut Transaction<'_, Any>,
    server_id: &str,
    reports: &[AgentReport],
) -> Result<()> {
    let mut unique = HashMap::new();
    for result in reports.iter().flat_map(|report| &report.latency_results) {
        unique.insert((result.task_id.as_str(), result.timestamp), result);
    }
    let results = unique.into_values().collect::<Vec<_>>();
    for batch in results.chunks(LATENCY_INSERT_BATCH_ROWS) {
        let mut arguments = AnyArguments::default();
        let mut parameter_index = 1_usize;
        let mut value_groups = Vec::with_capacity(batch.len());
        for result in batch {
            value_groups.push(placeholder_group(db, &mut parameter_index, 5));
            for value in [result.task_id.as_str(), server_id] {
                arguments
                    .add(value)
                    .map_err(|error| anyhow::anyhow!("无法编码延迟结果数据库字段：{error}"))?;
            }
            arguments
                .add(result.timestamp)
                .map_err(|error| anyhow::anyhow!("无法编码延迟结果数据库字段：{error}"))?;
            arguments
                .add(result.latency_ms)
                .map_err(|error| anyhow::anyhow!("无法编码延迟结果数据库字段：{error}"))?;
            arguments
                .add(result.packet_loss)
                .map_err(|error| anyhow::anyhow!("无法编码延迟结果数据库字段：{error}"))?;
        }
        let sql = format!(
            "WITH incoming(task_id, server_id, timestamp, latency_ms, packet_loss) AS (VALUES {}) \
             INSERT INTO latency_results(task_id, server_id, timestamp, latency_ms, packet_loss) \
             SELECT task_id, server_id, timestamp, latency_ms, packet_loss FROM incoming \
             WHERE EXISTS (SELECT 1 FROM latency_task_servers assigned \
               WHERE assigned.task_id=incoming.task_id AND assigned.server_id=incoming.server_id) \
             ON CONFLICT(task_id, server_id, timestamp) DO UPDATE SET \
             latency_ms=excluded.latency_ms, packet_loss=excluded.packet_loss",
            value_groups.join(",")
        );
        sqlx::query_with(AssertSqlSafe(sql), arguments)
            .persistent(false)
            .execute(&mut **transaction)
            .await?;
    }
    Ok(())
}
pub(crate) fn traffic_cycle_key(
    timestamp: i64,
    reset_day: i64,
    timezone: &jiff::tz::TimeZone,
) -> i64 {
    let Ok(timestamp) = jiff::Timestamp::from_second(timestamp) else {
        return 0;
    };
    let date = timezone.to_datetime(timestamp).date();
    let year = i64::from(date.year());
    let month = i64::from(date.month());
    let day = i64::from(date.day());
    let boundary = reset_day.clamp(1, 31).min(i64::from(date.days_in_month()));
    let current_month = year * 12 + month - 1;
    if day >= boundary {
        current_month
    } else {
        current_month - 1
    }
}

#[cfg(test)]
mod traffic_tests {
    use super::*;

    fn timestamp(value: &str) -> i64 {
        value.parse::<jiff::Timestamp>().unwrap().as_second()
    }

    #[test]
    fn reset_uses_the_nodes_timezone_not_the_hosts_timezone() {
        let utc = jiff::tz::TimeZone::UTC;
        let shanghai = jiff::tz::TimeZone::get("Asia/Shanghai").unwrap();
        let before = timestamp("2026-09-30T15:59:59Z");
        let boundary = before + 1;
        assert_eq!(
            traffic_cycle_key(before, 1, &utc),
            traffic_cycle_key(boundary, 1, &utc)
        );
        assert_eq!(
            traffic_cycle_key(before, 1, &shanghai) + 1,
            traffic_cycle_key(boundary, 1, &shanghai)
        );
        let utc_boundary = timestamp("2026-10-01T00:00:00Z");
        assert_eq!(
            traffic_cycle_key(utc_boundary - 1, 1, &utc) + 1,
            traffic_cycle_key(utc_boundary, 1, &utc)
        );
        // Non-integer-hour timezones also reset at their own midnight.
        let india_boundary = timestamp("2026-09-30T18:30:00Z");
        let india = jiff::tz::TimeZone::get("Asia/Kolkata").unwrap();
        assert_eq!(
            traffic_cycle_key(india_boundary - 1, 1, &india) + 1,
            traffic_cycle_key(india_boundary, 1, &india)
        );
    }

    #[test]
    fn reset_follows_daylight_saving_and_short_months() {
        let pacific = jiff::tz::TimeZone::get("America/Los_Angeles").unwrap();
        for value in ["2026-01-15T08:00:00Z", "2026-07-15T07:00:00Z"] {
            let boundary = timestamp(value);
            assert_eq!(
                traffic_cycle_key(boundary - 1, 15, &pacific) + 1,
                traffic_cycle_key(boundary, 15, &pacific)
            );
        }
        for value in [
            "2026-02-28T00:00:00+08:00",
            "2028-02-29T00:00:00+08:00",
            "2026-04-30T00:00:00+08:00",
        ] {
            let boundary = timestamp(value);
            assert_eq!(
                traffic_cycle_key(
                    boundary - 1,
                    31,
                    &jiff::tz::TimeZone::get("Asia/Shanghai").unwrap()
                ) + 1,
                traffic_cycle_key(
                    boundary,
                    31,
                    &jiff::tz::TimeZone::get("Asia/Shanghai").unwrap()
                )
            );
        }
    }

    #[test]
    fn previous_cycle_replay_cannot_erase_an_offline_calibration() {
        let boundary = timestamp("2026-12-01T00:00:00Z");
        let identity = AgentIdentity {
            agent_instance: String::new(),
            server_id: "node".into(),
            hidden: false,
            report_interval: 60,
            reset_day: 1,
            reset_timezone: jiff::tz::TimeZone::UTC,
            rx_correction: 500,
            tx_correction: 700,
        };
        let mut state = TrafficState {
            cycle_key: traffic_cycle_key(boundary, 1, &jiff::tz::TimeZone::UTC),
            reset_day: 1,
            reset_timezone: "UTC".into(),
            timestamp: boundary - 3,
            raw_rx: 100,
            raw_tx: 200,
            ..Default::default()
        };
        for (ts, raw, rx, tx) in [
            (boundary - 2, 110, 500, 700),
            (boundary - 1, 120, 500, 700),
            (boundary, 130, 500, 700),
            (boundary + 1, 140, 510, 720),
        ] {
            let mut report = AgentReport {
                timestamp: ts,
                net_rx_total: raw,
                net_tx_total: raw * 2,
                ..Default::default()
            };
            assert!(!apply_traffic(&mut report, &mut state, &identity));
            assert_eq!((report.net_rx_total, report.net_tx_total), (rx, tx));
        }
    }

    #[test]
    fn manual_correction_does_not_carry_into_the_next_cycle() {
        // 回归：手动校准只属于设置它的那个账期。跨周期后继续套用，
        // 新周期的已用流量会凭空多出上个月那部分（实测看板 134 GB 对实际 4.7 GB）。
        let identity = AgentIdentity {
            agent_instance: String::new(),
            server_id: "node".into(),
            hidden: false,
            report_interval: 60,
            reset_day: 1,
            reset_timezone: jiff::tz::TimeZone::get("Asia/Shanghai").unwrap(),
            rx_correction: 131_000_000_000,
            tx_correction: 0,
        };
        let mut state = TrafficState::default();
        let mut report = AgentReport {
            timestamp: timestamp("2026-10-15T00:00:00+08:00"),
            net_rx_total: 100,
            net_tx_total: 50,
            ..Default::default()
        };
        assert!(
            !apply_traffic(&mut report, &mut state, &identity),
            "周期内不算切换"
        );
        assert_eq!(
            report.net_rx_total, identity.rx_correction,
            "周期内应计入校准量"
        );

        // The first sample and subsequent calls must work with the unchanged
        // connection identity; callers do not repair/recalculate the report.
        let mut report = AgentReport {
            timestamp: timestamp("2026-11-01T00:00:01+08:00"),
            net_rx_total: 1_000,
            net_tx_total: 600,
            ..Default::default()
        };
        assert!(
            apply_traffic(&mut report, &mut state, &identity),
            "跨账期应报告切换"
        );
        assert_eq!(report.net_rx_total, 0, "新周期从 0 起算，不叠加旧校准量");
        apply_traffic(&mut report, &mut state, &identity);
        assert_eq!(report.net_rx_total, 0, "重复样本也不能恢复旧校准量");

        // 之后正常累计增量。
        let mut report = AgentReport {
            timestamp: timestamp("2026-11-02T00:00:00+08:00"),
            net_rx_total: 1_500,
            net_tx_total: 900,
            ..Default::default()
        };
        assert!(!apply_traffic(&mut report, &mut state, &identity));
        assert_eq!(report.net_rx_total, 500, "1_500 - 1_000 的增量");
        assert_eq!(report.net_tx_total, 300);
    }

    #[test]
    fn traffic_resets_once_at_local_midnight_and_remembers_timezone_changes() {
        let mut identity = AgentIdentity {
            agent_instance: String::new(),
            server_id: "node".into(),
            hidden: false,
            report_interval: 60,
            reset_day: 1,
            reset_timezone: jiff::tz::TimeZone::get("Asia/Shanghai").unwrap(),
            rx_correction: 0,
            tx_correction: 0,
        };
        let boundary = timestamp("2026-09-30T16:00:00Z");
        let mut state = TrafficState::default();
        for (ts, raw, used) in [
            (boundary - 1, 100, 0),
            (boundary, 150, 0),
            (boundary + 1, 180, 30),
        ] {
            let mut report = AgentReport {
                timestamp: ts,
                net_rx_total: raw,
                net_tx_total: raw * 2,
                ..Default::default()
            };
            apply_traffic(&mut report, &mut state, &identity);
            assert_eq!(report.net_rx_total, used);
            assert_eq!(report.net_tx_total, used * 2);
        }
        assert_eq!(state.reset_timezone, "Asia/Shanghai");
        // Tokyo is in the same month, but changing the configured reset rule
        // must still create a fresh baseline, just like changing reset_day.
        identity.reset_timezone = jiff::tz::TimeZone::get("Asia/Tokyo").unwrap();
        let mut report = AgentReport {
            timestamp: boundary + 2,
            net_rx_total: 200,
            ..Default::default()
        };
        apply_traffic(&mut report, &mut state, &identity);
        assert_eq!(report.net_rx_total, 0);
        assert_eq!(state.reset_timezone, "Asia/Tokyo");
    }
}

#[cfg(test)]
mod tests;
