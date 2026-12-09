use anyhow::{Context, Result};
use clap::Parser;
use serde::Deserialize;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};

pub const VERSION: &str = match option_env!("NODEFLARE_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};

#[derive(Debug, Parser)]
#[command(version = VERSION, about = "NodeFlare monitoring server")]
pub struct Args {
    /// Path to the TOML configuration file.
    #[arg(short, long, default_value_os_t = default_config_path())]
    pub config: PathBuf,

    /// Override the configured bind address.
    #[arg(long)]
    pub bind: Option<SocketAddr>,

    /// Override the configured SQLite or PostgreSQL URL.
    #[arg(long)]
    pub database: Option<String>,

    /// Check the local HTTP service is ready, then exit without opening a database.
    #[arg(long)]
    pub check_ready: bool,

    /// Check the container's server using its actual --config and --bind arguments (Linux, including --init).
    #[arg(long)]
    pub check_container: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    #[serde(default = "default_database_url")]
    pub database_url: String,
    #[serde(default = "default_bind_addr")]
    pub bind_addr: String,
    pub admin_username: String,
    #[serde(default)]
    pub admin_password: String,
    #[serde(default)]
    pub turnstile_site_key: String,
    #[serde(default)]
    pub turnstile_secret_key: String,
    #[serde(default = "default_public_frontend_dir")]
    pub frontend_dir: PathBuf,
    #[serde(default = "default_admin_frontend_dir")]
    pub admin_frontend_dir: PathBuf,
    #[serde(default = "default_theme_dir")]
    pub theme_dir: PathBuf,
    #[serde(default = "default_session_hours")]
    pub session_ttl_hours: i64,
    #[serde(default = "default_trusted_proxies")]
    pub trusted_proxies: Vec<ipnet::IpNet>,
}

fn default_database_url() -> String {
    "sqlite://nodeflare.db".to_string()
}

fn default_bind_addr() -> String {
    "127.0.0.1:2206".to_string()
}

fn default_data_dir() -> PathBuf {
    #[cfg(windows)]
    return std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("NodeFlare")
        .join("Server");
    #[cfg(target_os = "macos")]
    return PathBuf::from("/Library/Application Support/NodeFlare/Server");
    #[cfg(target_os = "freebsd")]
    return PathBuf::from("/var/db/nodeflare/server");
    #[cfg(not(any(windows, target_os = "macos", target_os = "freebsd")))]
    PathBuf::from("/etc/nodeflare")
}

fn default_config_path() -> PathBuf {
    default_data_dir().join("config.toml")
}

fn default_share_dir() -> PathBuf {
    #[cfg(windows)]
    return std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
        .join("NodeFlare")
        .join("share");
    #[cfg(target_os = "macos")]
    return PathBuf::from("/usr/local/libexec/nodeflare/share");
    #[cfg(target_os = "freebsd")]
    return PathBuf::from("/usr/local/share/nodeflare");
    #[cfg(not(any(windows, target_os = "macos", target_os = "freebsd")))]
    PathBuf::from("/opt/nodeflare/share")
}

fn default_public_frontend_dir() -> PathBuf {
    default_share_dir().join("frontend")
}

fn default_admin_frontend_dir() -> PathBuf {
    default_share_dir().join("admin")
}

fn default_theme_dir() -> PathBuf {
    default_data_dir().join("themes")
}

fn default_session_hours() -> i64 {
    7 * 24
}

fn default_trusted_proxies() -> Vec<ipnet::IpNet> {
    vec![
        ipnet::IpNet::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 32)
            .expect("valid IPv4 loopback network"),
        ipnet::IpNet::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 128)
            .expect("valid IPv6 loopback network"),
    ]
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read configuration {}", path.display()))?;
        let mut config: Self = toml::from_str(&content)
            .with_context(|| format!("failed to parse configuration {}", path.display()))?;
        let base = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        config.frontend_dir = resolve_path(base, &config.frontend_dir);
        config.admin_frontend_dir = resolve_path(base, &config.admin_frontend_dir);
        config.theme_dir = resolve_path(base, &config.theme_dir);
        config.database_url = resolve_database_url(base, &config.database_url)?;
        config.session_ttl_hours = config.session_ttl_hours.clamp(1, 24 * 90);
        if config.trusted_proxies.len() > 64 {
            anyhow::bail!("trusted_proxies cannot contain more than 64 networks");
        }
        if config.admin_username.trim().is_empty()
            || config.admin_username.chars().any(char::is_whitespace)
            || config.admin_username.chars().count() > 64
        {
            anyhow::bail!("admin_username must be 1-64 characters without whitespace");
        }
        if !config.admin_password.is_empty()
            && !(8..=128).contains(&config.admin_password.chars().count())
        {
            anyhow::bail!("admin_password must be 8-128 characters");
        }
        if !config.admin_password.is_empty() && is_example_password(&config.admin_password) {
            anyhow::bail!(
                "admin_password still contains the example placeholder; replace it before starting NodeFlare"
            );
        }
        Ok(config)
    }
}

fn update_string_setting(path: &Path, key: &str, value: &str, insert: bool) -> Result<bool> {
    let mut content = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read configuration {}", path.display()))?;
    let root: std::collections::BTreeMap<String, toml::Spanned<toml::Value>> =
        toml::from_str(&content).context("invalid TOML configuration")?;
    let assignment = toml::to_string(&std::collections::BTreeMap::from([(key, value)]))?;
    if let Some(current) = root.get(key) {
        let current_value = current
            .get_ref()
            .as_str()
            .context("configuration value must be a string")?;
        if current_value == value {
            return Ok(false);
        }
        let (_, encoded) = assignment
            .split_once(" = ")
            .context("missing serialized TOML value")?;
        content.replace_range(current.span(), encoded.trim_end_matches('\n'));
    } else if insert {
        // Root fields must precede any named tables.
        let start = if content.starts_with('\u{feff}') {
            '\u{feff}'.len_utf8()
        } else {
            0
        };
        content.insert_str(start, &assignment);
    } else {
        return Ok(false);
    }

    let updated: toml::Table =
        toml::from_str(&content).context("updated TOML configuration is invalid")?;
    anyhow::ensure!(
        updated.get(key).and_then(toml::Value::as_str) == Some(value),
        "updated value is missing from the TOML root"
    );
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let permissions = std::fs::metadata(path)?.permissions();
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    std::fs::set_permissions(temporary.path(), permissions)?;
    temporary.write_all(content.as_bytes())?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(path)
        .map_err(|error| anyhow::anyhow!(error.error))?;
    Ok(true)
}

pub fn clear_bootstrap_password(path: &Path) -> Result<bool> {
    update_string_setting(path, "admin_password", "", false)
}

pub fn update_database_url(path: &Path, database_url: &str) -> Result<()> {
    if database_url.chars().any(char::is_control) {
        anyhow::bail!("database URL contains control characters");
    }
    update_string_setting(path, "database_url", database_url, true)?;
    Ok(())
}

fn is_example_password(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "change_me_with_a_strong_password" | "change-me-with-a-strong-password"
    )
}

fn resolve_path(base: &Path, value: &Path) -> PathBuf {
    if value.is_absolute() {
        value.to_path_buf()
    } else {
        base.join(value)
    }
}

pub fn resolve_database_url(base: &Path, value: &str) -> Result<String> {
    let value = value.trim();
    if value.starts_with("postgres://") || value.starts_with("postgresql://") {
        return Ok(value.to_string());
    }
    if value == "sqlite::memory:" {
        return Ok(value.to_string());
    }
    if value.starts_with("sqlite:///") {
        return Ok(value.to_string());
    }
    let Some(relative) = value.strip_prefix("sqlite://") else {
        anyhow::bail!("database_url must use sqlite://, postgres://, or postgresql://");
    };
    let (path, query) = relative.split_once('?').unwrap_or((relative, ""));
    if path.is_empty() {
        anyhow::bail!("SQLite database path is empty");
    }
    let resolved = resolve_path(base, Path::new(path));
    let resolved = resolved
        .to_str()
        .context("SQLite database path is not valid UTF-8")?;
    Ok(if query.is_empty() {
        format!("sqlite://{resolved}")
    } else {
        format!("sqlite://{resolved}?{query}")
    })
}

#[cfg(test)]
mod tests {
    use super::{
        Args, clear_bootstrap_password, default_admin_frontend_dir, default_bind_addr,
        default_config_path, default_data_dir, default_database_url, default_public_frontend_dir,
        default_share_dir, default_theme_dir, is_example_password, resolve_database_url,
        update_database_url,
    };
    use clap::Parser;
    use std::path::Path;

    #[test]
    fn defaults_to_platform_install_paths() {
        let args = Args::try_parse_from(["nodeflare"]).unwrap();
        assert_eq!(args.config, default_config_path());
        assert_eq!(default_database_url(), "sqlite://nodeflare.db");
        assert_eq!(default_bind_addr(), "127.0.0.1:2206");
        assert_eq!(
            default_public_frontend_dir(),
            default_share_dir().join("frontend")
        );
        assert_eq!(
            default_admin_frontend_dir(),
            default_share_dir().join("admin")
        );
        assert_eq!(default_theme_dir(), default_data_dir().join("themes"));
    }

    #[test]
    fn resolves_database_relative_to_config() {
        assert_eq!(
            resolve_database_url(Path::new("/srv/nodeflare/backend"), "sqlite://nodeflare.db")
                .unwrap(),
            "sqlite:///srv/nodeflare/backend/nodeflare.db"
        );
    }

    #[test]
    fn accepts_database_url_examples() {
        assert_eq!(
            resolve_database_url(Path::new("."), "sqlite:///etc/nodeflare/nodeflare.db").unwrap(),
            "sqlite:///etc/nodeflare/nodeflare.db"
        );
        assert_eq!(
            resolve_database_url(
                Path::new("."),
                "postgres://nodeflare:password@127.0.0.1:5432/nodeflare?sslmode=prefer",
            )
            .unwrap(),
            "postgres://nodeflare:password@127.0.0.1:5432/nodeflare?sslmode=prefer"
        );
    }

    #[test]
    fn detects_example_password_placeholders() {
        assert!(is_example_password("CHANGE_ME_WITH_A_STRONG_PASSWORD"));
        assert!(!is_example_password("a-real-password-123"));
    }

    #[test]
    fn clears_only_the_bootstrap_password() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        std::fs::write(
            &path,
            "admin_username = \"admin\"\nadmin_password = \"secret-value\"\n# admin_password = \"comment\"\ndatabase_url = \"sqlite::memory:\"\n",
        )
        .unwrap();
        assert!(clear_bootstrap_password(&path).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "admin_username = \"admin\"\nadmin_password = \"\"\n# admin_password = \"comment\"\ndatabase_url = \"sqlite::memory:\"\n"
        );
        assert!(!clear_bootstrap_password(&path).unwrap());
    }

    #[test]
    fn edits_quoted_and_multiline_root_settings() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        std::fs::write(
            &path,
            concat!(
                "'database_url' = '''sqlite://old.db''' # keep this\n",
                "admin_password = '''\nold-password\n'''\n",
                "[extra]\ndatabase_url = 'unrelated'\n",
            ),
        )
        .unwrap();
        update_database_url(&path, "sqlite://new.db").unwrap();
        assert!(clear_bootstrap_password(&path).unwrap());
        let content = std::fs::read_to_string(&path).unwrap();
        let parsed: toml::Table = toml::from_str(&content).unwrap();
        assert_eq!(parsed["database_url"].as_str(), Some("sqlite://new.db"));
        assert_eq!(parsed["admin_password"].as_str(), Some(""));
        assert_eq!(parsed["extra"]["database_url"].as_str(), Some("unrelated"));
        assert!(content.contains("# keep this"));
        assert!(!content.contains("old-password"));
    }

    #[test]
    fn inserts_omitted_database_url_at_the_root() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        std::fs::write(
            &path,
            "admin_username = 'admin'\n[extra]\ndatabase_url = 'unrelated'\n",
        )
        .unwrap();
        update_database_url(&path, "sqlite://new.db").unwrap();
        let parsed: toml::Table = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed["database_url"].as_str(), Some("sqlite://new.db"));
        assert_eq!(parsed["extra"]["database_url"].as_str(), Some("unrelated"));
        assert!(!clear_bootstrap_password(&path).unwrap());
    }

    #[test]
    fn updates_only_the_database_url() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        std::fs::write(
            &path,
            "database_url = \"sqlite://nodeflare.db\"\n# database_url = \"ignored\"\nbind_addr = \"127.0.0.1:8080\"\n",
        )
        .unwrap();
        update_database_url(
            &path,
            "postgres://nodeflare:p%40ss@127.0.0.1:5432/nodeflare?sslmode=prefer",
        )
        .unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains(
            "database_url = \"postgres://nodeflare:p%40ss@127.0.0.1:5432/nodeflare?sslmode=prefer\""
        ));
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("# database_url = \"ignored\"")
        );
    }
}
