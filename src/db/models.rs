use serde::{Deserialize, Serialize};

/// Configured torrent indexer source (builtin DHT or site scraper).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRecord {
    pub id: u64,
    pub slug: String,
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub definition_yaml: Option<String>,
    #[serde(default)]
    pub is_builtin: bool,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

/// Persisted DHT crawler settings singleton.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DhtSettingsRecord {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub preset: String,
    #[serde(default)]
    pub max_pps: u32,
    #[serde(default)]
    pub max_fetches: u32,
    #[serde(default)]
    pub updated_at: i64,
}

/// Local administrator or user account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserRecord {
    pub id: u64,
    pub username: String,
    pub password_hash: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

/// Authenticated UI session stored by hashed session token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub token_hash: String,
    pub user_id: u64,
    pub csrf_token: String,
    pub expires_at: i64,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub last_seen_at: i64,
    #[serde(default)]
    pub ip_addr: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
}

/// Scoped API key metadata and hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiKeyRecord {
    pub id: u64,
    pub name: String,
    pub key_prefix: String,
    pub key_hash: String,
    #[serde(default)]
    pub scopes: String,
    #[serde(default)]
    pub revoked_at: Option<i64>,
    #[serde(default)]
    pub last_used_at: Option<i64>,
    #[serde(default)]
    pub created_at: i64,
}

/// Individual file entry inside a torrent payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentFile {
    pub path: String,
    #[serde(default, alias = "size_in_bytes")]
    pub size: u64,
}

/// Bounded activity event recorded on a torrent (discovery, view, scrape, edit).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentEvent {
    pub ts: i64,
    pub kind: String,
    pub detail: String,
}

/// Indexed torrent metadata stored in `fjall`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentRecord {
    pub id: u64,
    pub magnet_hash: String,
    pub magnet_url: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub canonical_url: Option<String>,
    #[serde(default)]
    pub published_at: i64,
    #[serde(default)]
    pub size_in_bytes: u64,
    #[serde(default)]
    pub seeders: Option<u32>,
    #[serde(default)]
    pub leechers: Option<u32>,
    #[serde(default)]
    pub category_id: u32,
    #[serde(default)]
    pub source_id: u64,
    #[serde(default)]
    pub is_dht: bool,
    #[serde(default)]
    pub files: Vec<TorrentFile>,
    #[serde(default)]
    pub file_names: String,
    #[serde(default)]
    pub view_count: u64,
    #[serde(default)]
    pub last_viewed_at: Option<i64>,
    #[serde(default)]
    pub last_scraped_at: Option<i64>,
    #[serde(default)]
    pub event_log: Vec<TorrentEvent>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}
