use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::str::FromStr;

use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use thiserror::Error;

/// An IP address or CIDR network prefix used for trusted reverse-proxy matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpCidr(IpNet);

impl IpCidr {
    /// Return `true` if `ip` falls within this address or subnet (handling IPv4-mapped IPv6).
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.0, ip) {
            (IpNet::V4(net), IpAddr::V4(addr)) => net.contains(&addr),
            (IpNet::V6(net), IpAddr::V6(addr)) => net.contains(&addr),
            (IpNet::V4(net), IpAddr::V6(addr)) => {
                ipv6_to_ipv4_mapped(addr).is_some_and(|v4| net.contains(&v4))
            }
            (IpNet::V6(net), IpAddr::V4(addr)) => net.contains(&addr.to_ipv6_mapped()),
        }
    }
}

impl FromStr for IpCidr {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let trimmed = raw.trim();
        if let Ok(net) = trimmed.parse::<IpNet>() {
            return Ok(Self(net));
        }
        let ip = trimmed
            .parse::<IpAddr>()
            .map_err(|err| format!("invalid IP or CIDR {trimmed:?}: {err}"))?;
        let net = match ip {
            IpAddr::V4(v4) => IpNet::V4(Ipv4Net::new(v4, 32).expect("valid IPv4 /32 prefix")),
            IpAddr::V6(v6) => IpNet::V6(Ipv6Net::new(v6, 128).expect("valid IPv6 /128 prefix")),
        };
        Ok(Self(net))
    }
}

impl fmt::Display for IpCidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Return `true` if `ip` is loopback, including IPv4-mapped IPv6 loopback (`::ffff:127.0.0.1`).
pub fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || ipv6_to_ipv4_mapped(v6).is_some_and(|v4| v4.is_loopback())
        }
    }
}

fn ipv6_to_ipv4_mapped(addr: Ipv6Addr) -> Option<Ipv4Addr> {
    let segs = addr.segments();
    if segs[0] == 0
        && segs[1] == 0
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0
        && segs[5] == 0xffff
    {
        let hi = segs[6].to_be_bytes();
        let lo = segs[7].to_be_bytes();
        Some(Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]))
    } else {
        None
    }
}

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
    pub trusted_proxies: Vec<IpCidr>,
    pub cookie_secure: bool,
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

        let trusted_proxies = match lookup_non_empty(&lookup, "TRUSTED_PROXIES") {
            Some(raw) => {
                let mut list = Vec::new();
                for part in raw.split(',') {
                    let trimmed = part.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let cidr =
                        trimmed
                            .parse::<IpCidr>()
                            .map_err(|reason| ConfigError::InvalidValue {
                                var: "TRUSTED_PROXIES",
                                value: raw.clone(),
                                reason,
                            })?;
                    list.push(cidr);
                }
                list
            }
            None => Vec::new(),
        };

        let cookie_secure = match lookup_non_empty(&lookup, "COOKIE_SECURE") {
            Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" => true,
                "false" | "0" | "no" => false,
                _ => {
                    return Err(ConfigError::InvalidValue {
                        var: "COOKIE_SECURE",
                        value: raw,
                        reason: "expected true/false, 1/0, or yes/no".to_string(),
                    });
                }
            },
            None => false,
        };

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
            trusted_proxies,
            cookie_secure,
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
        assert!(cfg.trusted_proxies.is_empty());
        assert!(!cfg.cookie_secure);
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

    #[test]
    fn parses_trusted_proxies_and_cookie_secure() {
        let mut vars = HashMap::new();
        vars.insert("TRUSTED_PROXIES", "127.0.0.1, 172.16.0.0/12, ::1, ");
        vars.insert("COOKIE_SECURE", "true");

        let cfg = Config::from_lookup(|k| vars.get(k).map(|v| (*v).to_string()))
            .expect("proxy and cookie config should parse");
        assert_eq!(cfg.trusted_proxies.len(), 3);
        assert!(cfg.cookie_secure);
        assert!(cfg.trusted_proxies[0].contains("127.0.0.1".parse().unwrap()));
        assert!(cfg.trusted_proxies[0].contains("::ffff:127.0.0.1".parse().unwrap()));
        assert!(cfg.trusted_proxies[1].contains("172.20.1.5".parse().unwrap()));
        assert!(!cfg.trusted_proxies[1].contains("192.168.1.5".parse().unwrap()));
        assert!(cfg.trusted_proxies[2].contains("::1".parse().unwrap()));
        assert!(is_loopback_ip("::ffff:127.0.0.1".parse().unwrap()));

        let bad_proxy = Config::from_lookup(|k| match k {
            "TRUSTED_PROXIES" => Some("not-a-cidr".to_string()),
            _ => None,
        })
        .expect_err("invalid TRUSTED_PROXIES should fail");
        assert!(bad_proxy.to_string().contains("TRUSTED_PROXIES"));

        let bad_cookie = Config::from_lookup(|k| match k {
            "COOKIE_SECURE" => Some("maybe".to_string()),
            _ => None,
        })
        .expect_err("invalid COOKIE_SECURE should fail");
        assert!(bad_cookie.to_string().contains("COOKIE_SECURE"));
    }
}
