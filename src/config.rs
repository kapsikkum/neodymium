use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use thiserror::Error;

/// Runtime configuration loaded from environment variables with zero required keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub data_dir: PathBuf,
    pub db_dir: PathBuf,
    pub index_dir: PathBuf,
    pub sites_dir: PathBuf,
    pub backup_dir: PathBuf,
    pub bind_addr: SocketAddr,
    pub dht_port: u16,
    pub dht_bind_ip: IpAddr,
    pub admin_user: Option<String>,
    pub admin_password: Option<String>,
}

/// Errors produced when parsing invalid configuration values from environment variables.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("invalid {var} value {value:?}: {reason}")]
    InvalidValue {
        var: &'static str,
        value: String,
        reason: String,
    },
}

impl Config {
    /// Load configuration from process environment variables using built-in defaults.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    fn from_lookup<F>(lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let data_dir = lookup_non_empty(&lookup, "NEODYMIUM_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("./data"));

        let db_dir = lookup_non_empty(&lookup, "DATABASE_PATH")
            .or_else(|| lookup_non_empty(&lookup, "DB_DIR"))
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("db"));

        let index_dir = lookup_non_empty(&lookup, "INDEX_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("index"));

        let sites_dir = lookup_non_empty(&lookup, "SITES_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("sites"));

        let backup_dir = lookup_non_empty(&lookup, "BACKUP_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("backups"));

        let bind_addr = if let Some(raw) = lookup_non_empty(&lookup, "BIND_ADDR") {
            raw.parse::<SocketAddr>()
                .map_err(|err| ConfigError::InvalidValue {
                    var: "BIND_ADDR",
                    value: raw,
                    reason: err.to_string(),
                })?
        } else if let Some(port_raw) = lookup_non_empty(&lookup, "PORT") {
            let port = port_raw
                .parse::<u16>()
                .map_err(|err| ConfigError::InvalidValue {
                    var: "PORT",
                    value: port_raw,
                    reason: err.to_string(),
                })?;
            SocketAddr::from(([0, 0, 0, 0], port))
        } else {
            SocketAddr::from(([0, 0, 0, 0], 4000))
        };

        let dht_port = match lookup_non_empty(&lookup, "DHT_PORT") {
            Some(raw) => raw
                .parse::<u16>()
                .map_err(|err| ConfigError::InvalidValue {
                    var: "DHT_PORT",
                    value: raw,
                    reason: err.to_string(),
                })?,
            None => 0,
        };

        let dht_bind_ip = match lookup_non_empty(&lookup, "DHT_BIND_IP") {
            Some(raw) => raw
                .parse::<IpAddr>()
                .map_err(|err| ConfigError::InvalidValue {
                    var: "DHT_BIND_IP",
                    value: raw,
                    reason: err.to_string(),
                })?,
            None => IpAddr::from([0, 0, 0, 0]),
        };

        let admin_user = lookup_non_empty(&lookup, "NEODYMIUM_ADMIN_USER");
        let admin_password = lookup_non_empty(&lookup, "NEODYMIUM_ADMIN_PASSWORD");

        Ok(Self {
            data_dir,
            db_dir,
            index_dir,
            sites_dir,
            backup_dir,
            bind_addr,
            dht_port,
            dht_bind_ip,
            admin_user,
            admin_password,
        })
    }
}

fn lookup_non_empty<F>(lookup: &F, key: &str) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    lookup(key).filter(|val| !val.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn defaults_require_no_env_vars() {
        let cfg = Config::from_lookup(|_| None).expect("defaults should parse");
        assert_eq!(cfg.data_dir, PathBuf::from("./data"));
        assert_eq!(cfg.db_dir, PathBuf::from("./data/db"));
        assert_eq!(cfg.index_dir, PathBuf::from("./data/index"));
        assert_eq!(cfg.sites_dir, PathBuf::from("./data/sites"));
        assert_eq!(cfg.backup_dir, PathBuf::from("./data/backups"));
        assert_eq!(
            cfg.bind_addr,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 4000)
        );
        assert_eq!(cfg.dht_port, 0);
        assert_eq!(cfg.dht_bind_ip, IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        assert_eq!(cfg.admin_user, None);
        assert_eq!(cfg.admin_password, None);
    }

    #[test]
    fn overrides_and_port_fallback() {
        let mut vars = HashMap::new();
        vars.insert("NEODYMIUM_DATA_DIR", "/var/lib/neodymium");
        vars.insert("PORT", "8080");
        vars.insert("DHT_PORT", "6881");
        vars.insert("DHT_BIND_IP", "127.0.0.1");
        vars.insert("NEODYMIUM_ADMIN_USER", "admin");
        vars.insert("NEODYMIUM_ADMIN_PASSWORD", "secret");

        let cfg = Config::from_lookup(|k| vars.get(k).map(|v| (*v).to_string()))
            .expect("overrides should parse");
        assert_eq!(cfg.data_dir, PathBuf::from("/var/lib/neodymium"));
        assert_eq!(cfg.db_dir, PathBuf::from("/var/lib/neodymium/db"));
        assert_eq!(cfg.index_dir, PathBuf::from("/var/lib/neodymium/index"));
        assert_eq!(cfg.sites_dir, PathBuf::from("/var/lib/neodymium/sites"));
        assert_eq!(cfg.bind_addr, "0.0.0.0:8080".parse().unwrap());
        assert_eq!(cfg.dht_port, 6881);
        assert_eq!(cfg.dht_bind_ip, "127.0.0.1".parse::<IpAddr>().unwrap());
        assert_eq!(cfg.admin_user.as_deref(), Some("admin"));
        assert_eq!(cfg.admin_password.as_deref(), Some("secret"));

        vars.insert("DB_DIR", "/custom/db-dir");
        let cfg_db_dir = Config::from_lookup(|k| vars.get(k).map(|v| (*v).to_string()))
            .expect("DB_DIR should override default db_dir");
        assert_eq!(cfg_db_dir.db_dir, PathBuf::from("/custom/db-dir"));

        vars.insert("BIND_ADDR", "127.0.0.1:4500");
        vars.insert("DATABASE_PATH", "/custom/db");
        vars.insert("INDEX_DIR", "/custom/idx");
        let cfg2 = Config::from_lookup(|k| vars.get(k).map(|v| (*v).to_string()))
            .expect("BIND_ADDR and DATABASE_PATH should take precedence");
        assert_eq!(cfg2.bind_addr, "127.0.0.1:4500".parse().unwrap());
        assert_eq!(cfg2.db_dir, PathBuf::from("/custom/db"));
        assert_eq!(cfg2.index_dir, PathBuf::from("/custom/idx"));
    }

    #[test]
    fn rejects_invalid_bind_addr() {
        let err = Config::from_lookup(|k| match k {
            "BIND_ADDR" => Some("not-an-addr".to_string()),
            _ => None,
        })
        .expect_err("invalid BIND_ADDR should fail");
        assert!(err.to_string().contains("BIND_ADDR"));
    }
}
