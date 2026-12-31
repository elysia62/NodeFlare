pub mod queries;

use crate::auth;
use crate::config::Config;
use crate::models::{LoginSessionView, PublicConfig, SettingsInput, SettingsView};
use anyhow::{Context, Result};
use sqlx::any::{AnyPoolOptions, install_default_drivers};
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{AnyPool, Row};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub const SECRET_MASK: &str = "********";
pub(crate) const PASSWORD_SCHEME: &str = "argon2-client-pbkdf2-v1";
/// 通知时间默认使用北京时间（UTC+8），与大多数国内用户的阅读习惯一致。
pub const DEFAULT_NOTIFICATION_TIMEZONE: &str = "Asia/Shanghai";
const SESSION_ACTIVITY_WRITE_INTERVAL_SECONDS: i64 = 60;

pub(super) static SQLITE_MIGRATOR: Migrator = sqlx::migrate!("./migrations/sqlite");
static POSTGRES_MIGRATOR: Migrator = sqlx::migrate!("./migrations/postgres");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseKind {
    Sqlite,
    Postgres,
}

impl DatabaseKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::Postgres => "postgresql",
        }
    }
}

#[derive(Clone)]
pub struct Database {
    pool: AnyPool,
    kind: DatabaseKind,
    sqlite_path: Option<PathBuf>,
    pub(crate) history_compaction: Arc<queries::HistoryCompaction>,
}

#[derive(Debug, Clone)]
pub struct SessionDevice {
    pub ip_address: String,
    pub user_agent: String,
}

#[derive(Debug, Clone)]
pub struct SessionIdentity {
    pub id: String,
    pub username: String,
}

/// Rewrites `?` placeholders to `$1`, `$2`, … while skipping quoted spans.
fn translate_placeholders(statement: &str) -> String {
    let mut output = String::with_capacity(statement.len() + 16);
    let mut index = 0_u32;
    let mut characters = statement.chars().peekable();
    let mut single_quoted = false;
    let mut double_quoted = false;
    while let Some(character) = characters.next() {
        if single_quoted || double_quoted {
            output.push(character);
            let delimiter = if single_quoted { '\'' } else { '"' };
            if character == delimiter {
                // A doubled delimiter is an escape, not the end of the span.
                if characters.peek() == Some(&delimiter) {
                    if let Some(escaped) = characters.next() {
                        output.push(escaped);
                    }
                } else {
                    single_quoted = false;
                    double_quoted = false;
                }
            }
            continue;
        }
        match character {
            '\'' => {
                single_quoted = true;
                output.push(character);
            }
            '"' => {
                double_quoted = true;
                output.push(character);
            }
            '?' => {
                index += 1;
                output.push('$');
                output.push_str(&index.to_string());
            }
            _ => output.push(character),
        }
    }
    output
}

impl Database {
    pub fn pool(&self) -> &AnyPool {
        &self.pool
    }

    pub fn kind(&self) -> DatabaseKind {
        self.kind
    }

    pub fn is_postgres(&self) -> bool {
        self.kind == DatabaseKind::Postgres
    }

    pub async fn stats(&self) -> Result<crate::models::DatabaseStats> {
        let (size_bytes, reclaimable_bytes) = match self.kind {
            DatabaseKind::Sqlite => {
                let page_count = sqlx::query_scalar::<_, i64>("PRAGMA page_count")
                    .fetch_one(&self.pool)
                    .await?;
                let page_size = sqlx::query_scalar::<_, i64>("PRAGMA page_size")
                    .fetch_one(&self.pool)
                    .await?;
                let free_pages = sqlx::query_scalar::<_, i64>("PRAGMA freelist_count")
                    .fetch_one(&self.pool)
                    .await?;
                let size = match self.sqlite_path.as_deref() {
                    Some(path) => sqlite_storage_size(path).await?,
                    None => page_count.saturating_mul(page_size),
                };
                (size, Some(free_pages.saturating_mul(page_size)))
            }
            DatabaseKind::Postgres => (
                sqlx::query_scalar::<_, i64>("SELECT pg_database_size(current_database())::BIGINT")
                    .fetch_one(&self.pool)
                    .await?,
                None,
            ),
        };
        Ok(crate::models::DatabaseStats {
            kind: self.kind.as_str().to_string(),
            size_bytes,
            reclaimable_bytes,
            // The database layer cannot see pending restarts; routes fill this
            // in from the activity state (see routes/admin.rs database_stats).
            restart_required: false,
        })
    }

    pub async fn reclaim_space(&self) -> Result<()> {
        match self.kind {
            DatabaseKind::Sqlite => {
                let mut connection = self.pool.acquire().await?;
                sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
                    .execute(&mut *connection)
                    .await?;
                sqlx::query("PRAGMA auto_vacuum = INCREMENTAL")
                    .execute(&mut *connection)
                    .await?;
                sqlx::query("VACUUM").execute(&mut *connection).await?;
                sqlx::query("PRAGMA optimize")
                    .execute(&mut *connection)
                    .await?;
                sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
                    .execute(&mut *connection)
                    .await?;
            }
            DatabaseKind::Postgres => {
                // Vacuum NodeFlare's own tables without FULL so reclamation does
                // not take database-wide ACCESS EXCLUSIVE locks, require 2x disk
                // space, or emit permission warnings on system catalogs.
                for table in [
                    "metric_history",
                    "latency_results",
                    "server_latest_state",
                    "server_traffic_state",
                    "remote_tasks",
                    "notification_outbox",
                    "notification_deliveries",
                    "alert_states",
                    "sessions",
                    "dashboard_proofs",
                    "theme_previews",
                    "servers",
                ] {
                    let statement = format!("VACUUM (ANALYZE) {table}");
                    sqlx::query(sqlx::AssertSqlSafe(statement.as_str()))
                        .execute(&self.pool)
                        .await?;
                }
            }
        }
        Ok(())
    }

    pub async fn optimize(&self) -> Result<()> {
        if self.kind == DatabaseKind::Sqlite {
            sqlx::query("PRAGMA optimize").execute(&self.pool).await?;
        }
        Ok(())
    }

    pub async fn reclaim_incremental(&self) -> Result<()> {
        if self.kind != DatabaseKind::Sqlite {
            return Ok(());
        }
        let mut connection = self.pool.acquire().await?;
        let free_pages = sqlx::query_scalar::<_, i64>("PRAGMA freelist_count")
            .fetch_one(&mut *connection)
            .await?;
        if free_pages == 0 {
            return Ok(());
        }
        let page_budget = (free_pages / 8).clamp(256, 8192).min(free_pages);
        let started = std::time::Instant::now();
        for _ in 0..(page_budget + 127) / 128 {
            if started.elapsed() >= Duration::from_millis(200) {
                break;
            }
            sqlx::query("PRAGMA incremental_vacuum(128)")
                .execute(&mut *connection)
                .await?;
            tokio::task::yield_now().await;
        }
        sqlx::query("PRAGMA wal_checkpoint(PASSIVE)")
            .execute(&mut *connection)
            .await?;
        Ok(())
    }

    pub async fn begin_write(&self) -> Result<sqlx::Transaction<'_, sqlx::Any>> {
        if self.is_postgres() {
            Ok(self.pool.begin().await?)
        } else {
            Ok(self.pool.begin_with("BEGIN IMMEDIATE").await?)
        }
    }

    /// Translates SQLite-style `?` placeholders to PostgreSQL `$N`.
    ///
    /// Placeholders inside single-quoted literals or double-quoted identifiers
    /// are left untouched, so a statement such as `WHERE label='?'` cannot
    /// silently shift the numbering of the real parameters.
    pub fn sql(&self, statement: &'static str) -> &'static str {
        if self.kind == DatabaseKind::Sqlite {
            return statement;
        }
        static TRANSLATED: OnceLock<std::sync::RwLock<HashMap<(usize, usize), &'static str>>> =
            OnceLock::new();
        let key = (statement.as_ptr() as usize, statement.len());
        let cache = TRANSLATED.get_or_init(|| std::sync::RwLock::new(HashMap::new()));
        if let Some(value) = cache
            .read()
            .expect("SQL translation lock poisoned")
            .get(&key)
        {
            return value;
        }
        let output = Box::leak(translate_placeholders(statement).into_boxed_str());
        cache
            .write()
            .expect("SQL translation lock poisoned")
            .insert(key, output);
        output
    }

    pub async fn migrate(&self) -> Result<()> {
        match self.kind {
            DatabaseKind::Sqlite => SQLITE_MIGRATOR.run(&self.pool).await,
            DatabaseKind::Postgres => POSTGRES_MIGRATOR.run(&self.pool).await,
        }?;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub site_name: String,
    pub site_description: String,
    pub site_announcement: String,
    pub logo_url: String,
    pub locale: String,
    pub public_dashboard: bool,
    pub offline_threshold_seconds: i64,
    pub history_retention_days: i64,
    pub default_theme: String,
    pub active_theme_id: String,
    pub background_url: String,
    pub theme_options: serde_json::Value,
    pub show_search: bool,
    pub show_groups: bool,
    pub show_stats: bool,
    pub show_assets: bool,
    pub show_traffic: bool,
    pub show_speed: bool,
    pub show_price: bool,
    pub show_expiry: bool,
    pub show_latency: bool,
    pub show_uptime: bool,
    pub admin_username: String,
    pub admin_password_hash: String,
    pub password_client_salt: String,
    pub turnstile_enabled: bool,
    pub turnstile_login_enabled: bool,
    pub turnstile_site_key: String,
    pub turnstile_secret_key: String,
    pub notification_enabled: bool,
    pub login_notifications: bool,
    pub expiry_digest: bool,
    pub renewal_notifications: bool,
    pub maintenance_window: crate::models::MaintenanceWindow,
    pub notification_timezone: String,
    pub offline_alert_minutes: i64,
    pub expiry_alert_days: i64,
    pub traffic_alert_percentage: i64,
}

impl Settings {
    pub fn public_config(&self) -> PublicConfig {
        let turnstile_configured = !self.turnstile_site_key.trim().is_empty()
            && !self.turnstile_secret_key.trim().is_empty();
        PublicConfig {
            site_name: self.site_name.clone(),
            site_description: self.site_description.clone(),
            site_announcement: self.site_announcement.clone(),
            logo_url: self.logo_url.clone(),
            locale: self.locale.clone(),
            public_dashboard: self.public_dashboard,
            offline_threshold_seconds: self.offline_threshold_seconds,
            history_retention_days: self.history_retention_days,
            default_theme: self.default_theme.clone(),
            active_theme_id: self.active_theme_id.clone(),
            background_url: self.background_url.clone(),
            theme_options: self.theme_options.clone(),
            show_search: self.show_search,
            show_groups: self.show_groups,
            show_stats: self.show_stats,
            show_assets: self.show_assets,
            show_traffic: self.show_traffic,
            show_speed: self.show_speed,
            show_price: self.show_price,
            show_expiry: self.show_expiry,
            show_latency: self.show_latency,
            show_uptime: self.show_uptime,
            turnstile_enabled: self.turnstile_enabled && turnstile_configured,
            turnstile_login_enabled: (self.turnstile_login_enabled || self.turnstile_enabled)
                && turnstile_configured,
            totp_login_enabled: false,
            turnstile_site_key: if turnstile_configured {
                self.turnstile_site_key.clone()
            } else {
                String::new()
            },
            password_client_salt: self.password_client_salt.clone(),
        }
    }

    pub fn admin_view(&self) -> SettingsView {
        let mut public = self.public_config();
        public.turnstile_enabled = self.turnstile_enabled;
        public.turnstile_login_enabled = self.turnstile_login_enabled;
        public.turnstile_site_key = mask_secret(&self.turnstile_site_key);
        public.password_client_salt.clear();
        SettingsView {
            public,
            admin_username: self.admin_username.clone(),
            admin_password_configured: !self.admin_password_hash.is_empty(),
            turnstile_secret_key: mask_secret(&self.turnstile_secret_key),
            notification_enabled: self.notification_enabled,
            login_notifications: self.login_notifications,
            expiry_digest: self.expiry_digest,
            renewal_notifications: self.renewal_notifications,
            maintenance_window: self.maintenance_window.clone(),
            notification_timezone: self.notification_timezone.clone(),
            offline_alert_minutes: self.offline_alert_minutes,
            expiry_alert_days: self.expiry_alert_days,
            traffic_alert_percentage: self.traffic_alert_percentage,
        }
    }
}

pub async fn connect(database_url: &str) -> Result<Database> {
    install_default_drivers();
    let kind = database_kind(database_url)?;
    let sqlite_in_memory =
        kind == DatabaseKind::Sqlite && database_url.trim_start().starts_with("sqlite::memory:");
    if kind == DatabaseKind::Sqlite && !sqlite_in_memory {
        ensure_sqlite_file(database_url)?;
    }
    let max_connections = match kind {
        DatabaseKind::Sqlite if sqlite_in_memory => 1,
        DatabaseKind::Sqlite => 4,
        DatabaseKind::Postgres => 10,
    };
    let mut options = AnyPoolOptions::new()
        .min_connections(1)
        .max_connections(max_connections)
        .acquire_timeout(Duration::from_secs(10));
    if kind == DatabaseKind::Sqlite {
        options = options.after_connect(|connection, _| {
            Box::pin(async move {
                // Configure busy_timeout first so subsequent WAL/PRAGMA statements
                // on lazily created pool connections wait instead of failing with SQLITE_BUSY.
                for statement in [
                    "PRAGMA busy_timeout = 10000",
                    "PRAGMA auto_vacuum = INCREMENTAL",
                    "PRAGMA foreign_keys = ON",
                    "PRAGMA journal_mode = WAL",
                    "PRAGMA synchronous = NORMAL",
                ] {
                    sqlx::query(statement).execute(&mut *connection).await?;
                }
                Ok(())
            })
        });
    }
    let pool = options.connect(database_url).await?;
    let sqlite_path = if kind == DatabaseKind::Sqlite {
        let databases = sqlx::query("PRAGMA database_list").fetch_all(&pool).await?;
        databases.iter().find_map(|row| {
            let name: String = row.try_get("name").ok()?;
            let file: String = row.try_get("file").ok()?;
            (name == "main" && !file.is_empty()).then(|| PathBuf::from(file))
        })
    } else {
        None
    };
    Ok(Database {
        pool,
        kind,
        sqlite_path,
        history_compaction: Arc::default(),
    })
}

async fn sqlite_storage_size(path: &std::path::Path) -> Result<i64> {
    let mut size = 0_i64;
    for suffix in ["", "-wal", "-shm"] {
        let mut candidate = path.as_os_str().to_os_string();
        candidate.push(suffix);
        match tokio::fs::metadata(&candidate).await {
            Ok(metadata) => size = size.saturating_add(metadata.len().min(i64::MAX as u64) as i64),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(size)
}

pub fn database_kind(database_url: &str) -> Result<DatabaseKind> {
    if database_url.starts_with("sqlite:") {
        Ok(DatabaseKind::Sqlite)
    } else if database_url.starts_with("postgres:") || database_url.starts_with("postgresql:") {
        Ok(DatabaseKind::Postgres)
    } else {
        anyhow::bail!("unsupported database URL")
    }
}

fn ensure_sqlite_file(database_url: &str) -> Result<()> {
    let has_mode = database_url
        .split_once('?')
        .is_some_and(|(_, query)| query.split('&').any(|item| item.starts_with("mode=")));
    if has_mode {
        return Ok(());
    }
    let options =
        SqliteConnectOptions::from_str(database_url).context("无法解析 SQLite 数据库 URL")?;
    let path = options.get_filename();
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        && !parent.is_dir()
    {
        anyhow::bail!("SQLite 数据库目录不存在：{}", parent.display());
    }
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .with_context(|| format!("无法创建 SQLite 数据库文件：{}", path.display()))?;
    Ok(())
}

pub async fn initialize(pool: &Database, config: &Config) -> Result<()> {
    let now = now();
    let salt = get_setting(pool, "password_client_salt")
        .await?
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| auth::random_token(16));

    let defaults = [
        ("site_name", "NodeFlare".to_string()),
        ("site_description", "轻量、实时的服务器运行状态".to_string()),
        ("site_announcement", String::new()),
        ("logo_url", String::new()),
        ("locale", "zh-CN".to_string()),
        ("public_dashboard", "true".to_string()),
        ("offline_threshold_seconds", "180".to_string()),
        ("history_retention_days", "30".to_string()),
        ("default_theme", "system".to_string()),
        ("active_theme_id", "builtin-nodeflare-glass".to_string()),
        ("background_url", String::new()),
        ("theme_options", "{}".to_string()),
        ("show_search", "true".to_string()),
        ("show_groups", "true".to_string()),
        ("show_stats", "true".to_string()),
        ("show_assets", "true".to_string()),
        ("show_traffic", "true".to_string()),
        ("show_speed", "true".to_string()),
        ("show_price", "true".to_string()),
        ("show_expiry", "true".to_string()),
        ("show_latency", "true".to_string()),
        ("show_uptime", "true".to_string()),
        ("admin_username", config.admin_username.trim().to_string()),
        ("password_client_salt", salt.clone()),
        ("turnstile_enabled", "false".to_string()),
        ("turnstile_login_enabled", "true".to_string()),
        (
            "turnstile_site_key",
            config.turnstile_site_key.trim().to_string(),
        ),
        (
            "turnstile_secret_key",
            config.turnstile_secret_key.trim().to_string(),
        ),
        ("notification_enabled", "false".to_string()),
        ("notification_timezone", "Asia/Shanghai".to_string()),
        ("offline_alert_minutes", "5".to_string()),
        ("expiry_alert_days", "7".to_string()),
        ("traffic_alert_percentage", "80".to_string()),
    ];

    let mut transaction = pool.pool().begin().await?;
    for (key, value) in defaults {
        sqlx::query(
            pool.sql("INSERT INTO settings(key, value) VALUES (?, ?) ON CONFLICT(key) DO NOTHING"),
        )
        .bind(key)
        .bind(value)
        .execute(&mut *transaction)
        .await?;
    }

    let password_hash =
        sqlx::query_scalar::<_, String>(pool.sql("SELECT value FROM settings WHERE key = ?"))
            .bind("admin_password_hash")
            .fetch_optional(&mut *transaction)
            .await?;
    let scheme =
        sqlx::query_scalar::<_, String>(pool.sql("SELECT value FROM settings WHERE key = ?"))
            .bind("password_scheme")
            .fetch_optional(&mut *transaction)
            .await?;
    if password_hash.is_none() {
        if !(8..=128).contains(&config.admin_password.chars().count()) {
            anyhow::bail!("admin_password is required when initializing a new database");
        }
        let derived = auth::derive_client_password(&config.admin_password, &salt);
        let password_hash = auth::hash_password(&derived)?;
        for (key, value) in [
            ("admin_username", config.admin_username.trim()),
            ("admin_password_hash", password_hash.as_str()),
            ("password_client_salt", salt.as_str()),
            ("password_scheme", PASSWORD_SCHEME),
        ] {
            sqlx::query(pool.sql(
                "INSERT INTO settings(key, value) VALUES (?, ?) \
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            ))
            .bind(key)
            .bind(value)
            .execute(&mut *transaction)
            .await?;
        }
        sqlx::query("DELETE FROM sessions")
            .execute(&mut *transaction)
            .await?;
        tracing::info!(timestamp = now, "initialized password scheme");
    } else if scheme.as_deref() != Some(PASSWORD_SCHEME) {
        anyhow::bail!("database uses an unsupported administrator password scheme");
    }
    transaction.commit().await?;
    Ok(())
}

pub async fn load_settings(pool: &Database) -> Result<Settings> {
    let rows = sqlx::query("SELECT key, value FROM settings")
        .fetch_all(pool.pool())
        .await?;
    let values = rows
        .into_iter()
        .map(|row| (row.get::<String, _>("key"), row.get::<String, _>("value")))
        .collect::<HashMap<_, _>>();
    Ok(Settings {
        site_name: string(&values, "site_name", "NodeFlare"),
        site_description: string(&values, "site_description", "轻量、实时的服务器运行状态"),
        site_announcement: string(&values, "site_announcement", ""),
        logo_url: string(&values, "logo_url", ""),
        locale: string(&values, "locale", "zh-CN"),
        public_dashboard: boolean(&values, "public_dashboard", true),
        offline_threshold_seconds: integer(&values, "offline_threshold_seconds", 180)
            .clamp(30, 3600),
        history_retention_days: integer(&values, "history_retention_days", 30).clamp(1, 3650),
        default_theme: string(&values, "default_theme", "system"),
        active_theme_id: string(&values, "active_theme_id", "builtin-nodeflare-glass"),
        background_url: string(&values, "background_url", ""),
        theme_options: values
            .get("theme_options")
            .and_then(|value| serde_json::from_str(value).ok())
            .filter(serde_json::Value::is_object)
            .unwrap_or_else(|| serde_json::json!({})),
        show_search: boolean(&values, "show_search", true),
        show_groups: boolean(&values, "show_groups", true),
        show_stats: boolean(&values, "show_stats", true),
        show_assets: boolean(&values, "show_assets", true),
        show_traffic: boolean(&values, "show_traffic", true),
        show_speed: boolean(&values, "show_speed", true),
        show_price: boolean(&values, "show_price", true),
        show_expiry: boolean(&values, "show_expiry", true),
        show_latency: boolean(&values, "show_latency", true),
        show_uptime: boolean(&values, "show_uptime", true),
        admin_username: string(&values, "admin_username", "admin"),
        admin_password_hash: string(&values, "admin_password_hash", ""),
        password_client_salt: string(&values, "password_client_salt", ""),
        turnstile_enabled: boolean(&values, "turnstile_enabled", false),
        turnstile_login_enabled: boolean(&values, "turnstile_login_enabled", true),
        turnstile_site_key: string(&values, "turnstile_site_key", ""),
        turnstile_secret_key: string(&values, "turnstile_secret_key", ""),
        notification_enabled: boolean(&values, "notification_enabled", false),
        login_notifications: boolean(&values, "login_notifications", false),
        expiry_digest: boolean(&values, "expiry_digest", false),
        renewal_notifications: boolean(&values, "renewal_notifications", false),
        maintenance_window: values
            .get("maintenance_window")
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default(),
        notification_timezone: timezone(&values, "notification_timezone"),
        offline_alert_minutes: integer(&values, "offline_alert_minutes", 5).clamp(2, 1440),
        expiry_alert_days: integer(&values, "expiry_alert_days", 7).clamp(0, 365),
        traffic_alert_percentage: integer(&values, "traffic_alert_percentage", 80).clamp(50, 100),
    })
}

pub async fn update_settings(
    pool: &Database,
    input: &SettingsInput,
    password_hash: Option<&str>,
    totp_rename: Option<(&str, &str)>,
) -> Result<()> {
    let mut updates = Vec::<(&str, String)>::new();
    macro_rules! text {
        ($field:ident, $key:literal) => {
            if let Some(value) = input.$field.as_deref() {
                updates.push(($key, value.trim().to_string()));
            }
        };
    }
    macro_rules! boolean {
        ($field:ident, $key:literal) => {
            if let Some(value) = input.$field {
                updates.push(($key, value.to_string()));
            }
        };
    }
    text!(site_name, "site_name");
    text!(site_description, "site_description");
    text!(site_announcement, "site_announcement");
    text!(logo_url, "logo_url");
    text!(locale, "locale");
    boolean!(public_dashboard, "public_dashboard");
    if let Some(value) = input.offline_threshold_seconds {
        updates.push((
            "offline_threshold_seconds",
            value.clamp(30, 3600).to_string(),
        ));
    }
    if let Some(value) = input.history_retention_days {
        updates.push(("history_retention_days", value.clamp(1, 3650).to_string()));
    }
    text!(default_theme, "default_theme");
    text!(active_theme_id, "active_theme_id");
    text!(background_url, "background_url");
    if let Some(value) = input.theme_options.as_ref() {
        updates.push(("theme_options", value.to_string()));
    }
    boolean!(show_search, "show_search");
    boolean!(show_groups, "show_groups");
    boolean!(show_stats, "show_stats");
    boolean!(show_assets, "show_assets");
    boolean!(show_traffic, "show_traffic");
    boolean!(show_speed, "show_speed");
    boolean!(show_price, "show_price");
    boolean!(show_expiry, "show_expiry");
    boolean!(show_latency, "show_latency");
    boolean!(show_uptime, "show_uptime");
    text!(admin_username, "admin_username");
    if let Some(value) = password_hash {
        updates.push(("admin_password_hash", value.to_string()));
        updates.push(("password_scheme", PASSWORD_SCHEME.to_string()));
    }
    boolean!(turnstile_enabled, "turnstile_enabled");
    boolean!(turnstile_login_enabled, "turnstile_login_enabled");
    if let Some(value) = input
        .turnstile_site_key
        .as_deref()
        .filter(|value| !value.trim().is_empty() && value.trim() != SECRET_MASK)
    {
        updates.push(("turnstile_site_key", value.trim().to_string()));
    }
    if let Some(value) = input
        .turnstile_secret_key
        .as_deref()
        .filter(|value| !value.trim().is_empty() && value.trim() != SECRET_MASK)
    {
        updates.push(("turnstile_secret_key", value.trim().to_string()));
    }
    boolean!(notification_enabled, "notification_enabled");
    boolean!(login_notifications, "login_notifications");
    boolean!(expiry_digest, "expiry_digest");
    boolean!(renewal_notifications, "renewal_notifications");
    if let Some(window) = &input.maintenance_window {
        updates.push(("maintenance_window", serde_json::to_string(window)?));
    }
    if let Some(value) = input.notification_timezone.as_deref() {
        let trimmed = value.trim();
        if iana_timezone(trimmed).is_ok() {
            updates.push(("notification_timezone", trimmed.to_string()));
        }
    }
    if let Some(value) = input.offline_alert_minutes {
        updates.push(("offline_alert_minutes", value.clamp(2, 1440).to_string()));
    }
    if let Some(value) = input.expiry_alert_days {
        updates.push(("expiry_alert_days", value.clamp(0, 365).to_string()));
    }
    if let Some(value) = input.traffic_alert_percentage {
        updates.push(("traffic_alert_percentage", value.clamp(50, 100).to_string()));
    }

    let mut transaction = pool.pool().begin().await?;
    for (key, value) in updates {
        sqlx::query(pool.sql(
            "INSERT INTO settings(key, value) VALUES (?, ?) \
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        ))
        .bind(key)
        .bind(value)
        .execute(&mut *transaction)
        .await?;
    }
    if password_hash.is_some() || input.admin_username.is_some() {
        sqlx::query("DELETE FROM sessions")
            .execute(&mut *transaction)
            .await?;
    }
    // The TOTP record must follow the admin rename atomically; otherwise a
    // failure between the two writes would leave login unable to find the
    // secret and silently skip two-factor verification.
    if let Some((previous, next)) = totp_rename
        && previous != next
    {
        sqlx::query(pool.sql("UPDATE admin_2fa SET username=? WHERE username=?"))
            .bind(next)
            .bind(previous)
            .execute(&mut *transaction)
            .await?;
    }
    transaction.commit().await?;
    Ok(())
}

pub async fn get_setting(pool: &Database, key: &str) -> Result<Option<String>> {
    Ok(
        sqlx::query_scalar::<_, String>(pool.sql("SELECT value FROM settings WHERE key = ?"))
            .bind(key)
            .fetch_optional(pool.pool())
            .await?,
    )
}

pub async fn set_setting(pool: &Database, key: &str, value: &str) -> Result<()> {
    sqlx::query(pool.sql(
        "INSERT INTO settings(key, value) VALUES (?, ?) \
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
    ))
    .bind(key)
    .bind(value)
    .execute(pool.pool())
    .await?;
    Ok(())
}

pub async fn create_session(
    pool: &Database,
    username: &str,
    ttl_hours: i64,
    device: &SessionDevice,
) -> Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    let token = auth::random_token(32);
    let created_at = now();
    let expires_at = created_at.saturating_add(ttl_hours.clamp(1, 24 * 90) * 3600);
    sqlx::query(pool.sql(
        "INSERT INTO sessions(\
         id, token_hash, username, ip_address, user_agent, created_at, last_seen_at, expires_at\
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    ))
    .bind(id)
    .bind(auth::token_hash(&token))
    .bind(username)
    .bind(&device.ip_address)
    .bind(&device.user_agent)
    .bind(created_at)
    .bind(created_at)
    .bind(expires_at)
    .execute(pool.pool())
    .await?;
    Ok(token)
}

pub async fn session_identity(pool: &Database, token: &str) -> Result<Option<SessionIdentity>> {
    if token.is_empty() || token.len() > 512 {
        return Ok(None);
    }
    let current = now();
    let row = sqlx::query(pool.sql(
        "SELECT id, username, last_seen_at FROM sessions \
         WHERE token_hash=? AND expires_at>?",
    ))
    .bind(auth::token_hash(token))
    .bind(current)
    .fetch_optional(pool.pool())
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let id: String = row.try_get("id")?;
    let username: String = row.try_get("username")?;
    let last_seen_at: i64 = row.try_get("last_seen_at")?;
    if current.saturating_sub(last_seen_at) >= SESSION_ACTIVITY_WRITE_INTERVAL_SECONDS {
        sqlx::query(pool.sql("UPDATE sessions SET last_seen_at=? WHERE id=? AND last_seen_at=?"))
            .bind(current)
            .bind(&id)
            .bind(last_seen_at)
            .execute(pool.pool())
            .await?;
    }
    Ok(Some(SessionIdentity { id, username }))
}

pub async fn session_username(pool: &Database, token: &str) -> Result<Option<String>> {
    Ok(session_identity(pool, token)
        .await?
        .map(|identity| identity.username))
}

pub async fn login_sessions(
    pool: &Database,
    username: &str,
    current_session_id: &str,
) -> Result<Vec<LoginSessionView>> {
    let rows = sqlx::query(pool.sql(
        "SELECT id, ip_address, user_agent, created_at, last_seen_at, expires_at \
         FROM sessions WHERE username=? AND expires_at>? \
         ORDER BY last_seen_at DESC, created_at DESC",
    ))
    .bind(username)
    .bind(now())
    .fetch_all(pool.pool())
    .await?;
    rows.into_iter()
        .map(|row| {
            let id: String = row.try_get("id")?;
            Ok(LoginSessionView {
                current: id == current_session_id,
                id,
                ip_address: row.try_get("ip_address")?,
                user_agent: row.try_get("user_agent")?,
                created_at: row.try_get("created_at")?,
                last_seen_at: row.try_get("last_seen_at")?,
                expires_at: row.try_get("expires_at")?,
            })
        })
        .collect::<std::result::Result<Vec<_>, sqlx::Error>>()
        .map_err(Into::into)
}

pub async fn revoke_login_session(
    pool: &Database,
    username: &str,
    session_id: &str,
) -> Result<bool> {
    let result = sqlx::query(pool.sql("DELETE FROM sessions WHERE id=? AND username=?"))
        .bind(session_id)
        .bind(username)
        .execute(pool.pool())
        .await?;
    Ok(result.rows_affected() > 0)
}

pub async fn revoke_session(pool: &Database, token: &str) -> Result<()> {
    sqlx::query(pool.sql("DELETE FROM sessions WHERE token_hash = ?"))
        .bind(auth::token_hash(token))
        .execute(pool.pool())
        .await?;
    Ok(())
}

pub async fn create_dashboard_proof(pool: &Database) -> Result<String> {
    let token = auth::random_token(32);
    let created_at = now();
    sqlx::query(
        pool.sql(
            "INSERT INTO dashboard_proofs(token_hash, created_at, expires_at) VALUES (?, ?, ?)",
        ),
    )
    .bind(auth::token_hash(&token))
    .bind(created_at)
    .bind(created_at + 3600)
    .execute(pool.pool())
    .await?;
    Ok(token)
}

pub async fn valid_dashboard_proof(pool: &Database, token: &str) -> Result<bool> {
    if token.is_empty() || token.len() > 512 {
        return Ok(false);
    }
    let count = sqlx::query_scalar::<_, i64>(
        pool.sql("SELECT COUNT(*) FROM dashboard_proofs WHERE token_hash = ? AND expires_at > ?"),
    )
    .bind(auth::token_hash(token))
    .bind(now())
    .fetch_one(pool.pool())
    .await?;
    Ok(count > 0)
}

pub async fn cleanup_auth(pool: &Database) -> Result<()> {
    let current = now();
    sqlx::query(pool.sql("DELETE FROM sessions WHERE expires_at <= ?"))
        .bind(current)
        .execute(pool.pool())
        .await?;
    sqlx::query(pool.sql("DELETE FROM dashboard_proofs WHERE expires_at <= ?"))
        .bind(current)
        .execute(pool.pool())
        .await?;
    Ok(())
}

pub fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// Preserve the exact IANA identifier, including aliases stored in traffic state.
pub fn iana_timezone(name: &str) -> Result<jiff::tz::TimeZone> {
    let zone = jiff::tz::TimeZone::get(name)?;
    anyhow::ensure!(zone.iana_name() == Some(name), "invalid IANA timezone");
    Ok(zone)
}

fn string(values: &HashMap<String, String>, key: &str, fallback: &str) -> String {
    values
        .get(key)
        .cloned()
        .unwrap_or_else(|| fallback.to_string())
}

/// 通知时间使用的 IANA 时区。非法值回退到默认（北京时间），保证通知时间始终可格式化。
fn timezone(values: &HashMap<String, String>, key: &str) -> String {
    values
        .get(key)
        .filter(|value| iana_timezone(value).is_ok())
        .cloned()
        .unwrap_or_else(|| DEFAULT_NOTIFICATION_TIMEZONE.to_string())
}

fn integer(values: &HashMap<String, String>, key: &str, fallback: i64) -> i64 {
    values
        .get(key)
        .and_then(|value| value.parse().ok())
        .unwrap_or(fallback)
}

fn boolean(values: &HashMap<String, String>, key: &str, fallback: bool) -> bool {
    values
        .get(key)
        .and_then(|value| value.parse().ok())
        .unwrap_or(fallback)
}

fn mask_secret(value: &str) -> String {
    if value.is_empty() {
        String::new()
    } else {
        SECRET_MASK.to_string()
    }
}

#[cfg(test)]
pub(crate) async fn with_postgres(test: impl AsyncFnOnce(&Database)) {
    use futures_util::FutureExt;
    use sqlx::AssertSqlSafe;

    let url = std::env::var("NODEFLARE_TEST_POSTGRES_URL").expect("PostgreSQL test URL");
    let control = connect(&url).await.unwrap();
    assert!(control.is_postgres());
    let name = format!("nodeflare_test_{}", uuid::Uuid::new_v4().simple());
    let mut url = reqwest::Url::parse(&url).unwrap();
    url.set_path(&name);

    sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(control.pool())
        .await
        .unwrap();
    let db = connect(url.as_str()).await.unwrap();
    // Close connections and drop the database before propagating test failures.
    let result = std::panic::AssertUnwindSafe(test(&db)).catch_unwind().await;
    db.pool().close().await;
    sqlx::query(AssertSqlSafe(format!("DROP DATABASE {name}")))
        .execute(control.pool())
        .await
        .unwrap();
    control.pool().close().await;
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_iana_names_round_trip_without_normalization() {
        for name in [
            "UTC",
            "Etc/UTC",
            "US/Pacific",
            "Asia/Calcutta",
            "Asia/Kolkata",
        ] {
            assert_eq!(iana_timezone(name).unwrap().iana_name(), Some(name));
        }
        for invalid in ["", "utc", "Asia/shanghai", "+08:00", "local"] {
            assert!(iana_timezone(invalid).is_err(), "{invalid}");
        }
    }

    #[tokio::test]
    async fn blank_or_masked_turnstile_keys_preserve_saved_values() {
        let db = connect("sqlite::memory:").await.unwrap();
        db.migrate().await.unwrap();
        set_setting(&db, "turnstile_site_key", "saved-site")
            .await
            .unwrap();
        set_setting(&db, "turnstile_secret_key", "saved-secret")
            .await
            .unwrap();
        for value in ["", "  ", SECRET_MASK] {
            let input: SettingsInput = serde_json::from_value(serde_json::json!({
                "turnstile_site_key": value, "turnstile_secret_key": value,
                "turnstile_login_enabled": false
            }))
            .unwrap();
            update_settings(&db, &input, None, None).await.unwrap();
            assert_eq!(
                get_setting(&db, "turnstile_site_key")
                    .await
                    .unwrap()
                    .as_deref(),
                Some("saved-site")
            );
            assert_eq!(
                get_setting(&db, "turnstile_secret_key")
                    .await
                    .unwrap()
                    .as_deref(),
                Some("saved-secret")
            );
        }
        let input: SettingsInput = serde_json::from_value(serde_json::json!({
            "turnstile_site_key": "new-site", "turnstile_secret_key": "new-secret"
        }))
        .unwrap();
        update_settings(&db, &input, None, None).await.unwrap();
        assert_eq!(
            get_setting(&db, "turnstile_secret_key")
                .await
                .unwrap()
                .as_deref(),
            Some("new-secret")
        );
    }

    #[test]
    fn placeholder_translation_skips_quoted_spans() {
        assert_eq!(
            translate_placeholders("SELECT '?' , ? FROM t WHERE a=? AND b='it''s ?'"),
            "SELECT '?' , $1 FROM t WHERE a=$2 AND b='it''s ?'"
        );
        assert_eq!(
            translate_placeholders("SELECT \"weird?col\" FROM t WHERE a=?"),
            "SELECT \"weird?col\" FROM t WHERE a=$1"
        );
        assert_eq!(translate_placeholders("SELECT 1"), "SELECT 1");
    }

    #[tokio::test]
    async fn sqlite_file_pool_configures_every_connection() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nodeflare.db");
        let database_url = format!("sqlite://{}", path.display());
        let db = connect(&database_url).await.unwrap();
        assert!(path.is_file());
        db.migrate().await.unwrap();

        let mut connections = Vec::new();
        for _ in 0..4 {
            connections.push(db.pool().acquire().await.unwrap());
        }
        for connection in &mut connections {
            let foreign_keys = sqlx::query_scalar::<_, i64>("PRAGMA foreign_keys")
                .fetch_one(&mut **connection)
                .await
                .unwrap();
            let synchronous = sqlx::query_scalar::<_, i64>("PRAGMA synchronous")
                .fetch_one(&mut **connection)
                .await
                .unwrap();
            let busy_timeout = sqlx::query_scalar::<_, i64>("PRAGMA busy_timeout")
                .fetch_one(&mut **connection)
                .await
                .unwrap();
            assert_eq!(foreign_keys, 1);
            assert_eq!(synchronous, 1);
            assert_eq!(busy_timeout, 10_000);
        }
        drop(connections);

        let journal_mode = sqlx::query_scalar::<_, String>("PRAGMA journal_mode")
            .fetch_one(db.pool())
            .await
            .unwrap();
        let auto_vacuum = sqlx::query_scalar::<_, i64>("PRAGMA auto_vacuum")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(journal_mode, "wal");
        assert_eq!(auto_vacuum, 2);

        let stats = db.stats().await.unwrap();
        assert_eq!(stats.kind, "sqlite");
        assert!(stats.size_bytes > 0);
        assert!(stats.reclaimable_bytes.is_some());
        let expected = ["nodeflare.db", "nodeflare.db-wal", "nodeflare.db-shm"]
            .into_iter()
            .map(|name| {
                std::fs::metadata(directory.path().join(name))
                    .unwrap()
                    .len() as i64
            })
            .sum::<i64>();
        assert_eq!(stats.size_bytes, expected);
        assert!(stats.size_bytes > std::fs::metadata(&path).unwrap().len() as i64);
        db.reclaim_space().await.unwrap();
        db.pool().close().await;
    }

    #[tokio::test]
    async fn incremental_reclaim_releases_pages_without_full_vacuum() {
        let directory = tempfile::tempdir().unwrap();
        let db = connect(&format!(
            "sqlite://{}",
            directory.path().join("reclaim.db").display()
        ))
        .await
        .unwrap();
        db.migrate().await.unwrap();
        sqlx::query("CREATE TABLE reclaim_test(id INTEGER PRIMARY KEY, data BLOB)")
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query(
            "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n<3000) \
            INSERT INTO reclaim_test SELECT n,zeroblob(4096) FROM seq",
        )
        .execute(db.pool())
        .await
        .unwrap();
        sqlx::query("DELETE FROM reclaim_test WHERE id>1")
            .execute(db.pool())
            .await
            .unwrap();
        let before = sqlx::query_scalar::<_, i64>("PRAGMA freelist_count")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert!(before > 256);
        db.reclaim_incremental().await.unwrap();
        let after = sqlx::query_scalar::<_, i64>("PRAGMA freelist_count")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert!(after < before, "before={before}, after={after}");
        assert!(before - after <= 8192);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM reclaim_test")
                .fetch_one(db.pool())
                .await
                .unwrap(),
            1
        );
        db.pool().close().await;
    }

    #[tokio::test]
    async fn initial_migration_contains_the_complete_schema() {
        let db = connect("sqlite::memory:").await.unwrap();
        for migrator in [&SQLITE_MIGRATOR, &POSTGRES_MIGRATOR] {
            assert_eq!(
                migrator
                    .iter()
                    .map(|migration| migration.version)
                    .collect::<Vec<_>>(),
                vec![1, 2, 3, 4, 5]
            );
        }
        db.migrate().await.unwrap();
        db.migrate().await.unwrap();
        let columns = sqlx::query("PRAGMA table_info(metric_history)")
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(columns.len(), 41);
        assert!(
            columns
                .iter()
                .skip(27)
                .map(|row| row.get::<String, _>("name"))
                .eq(queries::HISTORY_AGGREGATE_COLUMNS)
        );
        sqlx::query("INSERT INTO servers(id,name,token_hash,created_at,updated_at) VALUES ('node','Node','hash',1,1)")
            .execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO server_install_tokens(token_hash,server_id,created_at) VALUES ('install','node',1)")
            .execute(db.pool()).await.unwrap();
        queries::delete_server(&db, "node").await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM server_install_tokens")
                .fetch_one(db.pool())
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn migration_03_preserves_existing_notification_settings_and_traffic() {
        let db = connect("sqlite::memory:").await.unwrap();
        let previous = Migrator::with_migrations(
            SQLITE_MIGRATOR
                .iter()
                .filter(|migration| migration.version < 3)
                .cloned()
                .collect(),
        );
        previous.run(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO servers(id,name,token_hash,created_at,updated_at) VALUES ('node','Node','token',1,1)")
            .execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO server_traffic_state(server_id,cycle_key,reset_day,timestamp,raw_rx,raw_tx,used_rx,used_tx) VALUES ('node',24320,1,1789000000,1000,2000,123,456)")
            .execute(db.pool()).await.unwrap();
        let webhook = r#"{"enabled":true,"preset":"bark","url":"https://example.com/push","headers":"X-Key: private","body":"{\"message\":\"{{message}}\"}"}"#;
        set_setting(&db, "notification_webhook", webhook)
            .await
            .unwrap();
        db.migrate().await.unwrap();
        db.migrate().await.unwrap();
        assert!(
            get_setting(&db, "notification_webhook")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            get_setting(&db, "notification_webhook/bark")
                .await
                .unwrap()
                .unwrap(),
            webhook
        );
        assert!(
            queries::raw_webhook_settings(&db, crate::models::WebhookPreset::Bark)
                .await
                .unwrap()
                .unwrap()
                .enabled
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT agent_remote_control FROM servers WHERE id='node'"
            )
            .fetch_one(db.pool())
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT reset_timezone FROM servers WHERE id='node'")
                .fetch_one(db.pool())
                .await
                .unwrap(),
            "UTC"
        );
        let state = sqlx::query("SELECT reset_timezone,used_rx,used_tx FROM server_traffic_state WHERE server_id='node'")
            .fetch_one(db.pool()).await.unwrap();
        assert_eq!(state.get::<String, _>("reset_timezone"), "UTC");
        assert_eq!(state.get::<i64, _>("used_rx"), 123);
        assert_eq!(state.get::<i64, _>("used_tx"), 456);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT version FROM _sqlx_migrations ORDER BY version")
                .fetch_all(db.pool())
                .await
                .unwrap(),
            vec![1, 2, 3, 4, 5]
        );
    }

    #[tokio::test]
    async fn initial_schema_keeps_visibility_independent_and_rejects_negative_prices() {
        let db = connect("sqlite::memory:").await.unwrap();
        db.migrate().await.unwrap();
        for (index, price) in [0.0, 0.0, 12.5, 12.5].iter().enumerate() {
            sqlx::query("INSERT INTO servers(id,name,token_hash,created_at,updated_at,price,hidden) VALUES (?,'Node',?,1,1,?,?)")
                .bind(index.to_string()).bind(index.to_string()).bind(price).bind((index % 2) as i64)
                .execute(db.pool()).await.unwrap();
        }
        db.migrate().await.unwrap();
        let rows = sqlx::query("SELECT price,hidden FROM servers ORDER BY id")
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(rows.len(), 4);
        for (index, row) in rows.iter().enumerate() {
            assert_eq!(
                row.try_get::<f64, _>("price").unwrap(),
                if index >= 2 { 12.5 } else { 0.0 }
            );
            assert_eq!(row.try_get::<i64, _>("hidden").unwrap(), (index % 2) as i64);
        }
        assert!(
            sqlx::query("UPDATE servers SET price=-0.01 WHERE id='0'")
                .execute(db.pool())
                .await
                .is_err()
        );
        assert!(sqlx::query("INSERT INTO servers(id,name,token_hash,created_at,updated_at,price) VALUES ('new','New','new',1,1,-1)").execute(db.pool()).await.is_err());
        sqlx::query("UPDATE servers SET price=0 WHERE id='3'")
            .execute(db.pool())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn login_sessions_can_be_listed_and_revoked() {
        let db = connect("sqlite::memory:").await.unwrap();
        db.migrate().await.unwrap();
        let device = SessionDevice {
            ip_address: "203.0.113.8".to_string(),
            user_agent: "Test Browser".to_string(),
        };
        let token = create_session(&db, "admin", 24, &device).await.unwrap();
        let identity = session_identity(&db, &token).await.unwrap().unwrap();
        let sessions = login_sessions(&db, "admin", &identity.id).await.unwrap();

        assert_eq!(sessions.len(), 1);
        assert!(sessions[0].current);
        assert_eq!(sessions[0].ip_address, "203.0.113.8");
        assert_eq!(sessions[0].user_agent, "Test Browser");
        assert!(
            revoke_login_session(&db, "admin", &identity.id)
                .await
                .unwrap()
        );
        assert!(session_identity(&db, &token).await.unwrap().is_none());
    }
}
