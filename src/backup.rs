use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;

use chrono::Utc;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::db::{
    decode_u64, encode_latest_key, encode_u64, ApiKeyRecord, DbError, DhtSettingsRecord,
    SourceRecord, Store, TorrentRecord, UserRecord,
};
use crate::torrents::repo::{
    normalize_info_hash, rebuild_tantivy_index, DHT_COUNT_KEY, NON_DHT_COUNT_KEY, TORRENT_SEQ_KEY,
};

/// Current NDJSON backup format version.
pub const BACKUP_FORMAT_VERSION: u32 = 1;

const DHT_SETTINGS_SINGLETON_KEY: &[u8] = b"singleton";
const SOURCE_SEQ_KEY: &str = "sources_seq";
const USER_SEQ_KEY: &str = "users_seq";
const API_KEY_SEQ_KEY: &str = "api_keys_seq";
const RESTORE_BATCH_SIZE: usize = 500;

/// Scope of records included in an `.ndbak.gz` backup archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupMode {
    Full,
    ConfigOnly,
}

/// One NDJSON line inside an `.ndbak.gz` backup stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BackupLine {
    Header {
        version: u32,
        created_at: i64,
        mode: BackupMode,
    },
    AppSetting {
        key: String,
        value: String,
    },
    DhtSettings(DhtSettingsRecord),
    DhtNode {
        addr: String,
        last_seen: u64,
    },
    Source(SourceRecord),
    User(UserRecord),
    ApiKey(ApiKeyRecord),
    Torrent(TorrentRecord),
}

/// Record counts emitted by [`export_backup`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupStats {
    pub app_settings: u64,
    pub dht_settings: u64,
    pub dht_nodes: u64,
    pub sources: u64,
    pub users: u64,
    pub api_keys: u64,
    pub torrents: u64,
}

/// Record counts restored by [`import_backup`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreStats {
    pub mode: Option<BackupMode>,
    pub app_settings: u64,
    pub dht_settings: u64,
    pub dht_nodes: u64,
    pub sources: u64,
    pub users: u64,
    pub api_keys: u64,
    pub torrents: u64,
    pub reindexed: u64,
}

/// Recursive byte usage across Neodymium's configured storage directories.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageReport {
    pub db_bytes: u64,
    pub index_bytes: u64,
    pub sites_bytes: u64,
    pub backup_bytes: u64,
    pub total_bytes: u64,
}

/// Stream a gzipped NDJSON backup of `store` to `writer` without stopping writes.
///
/// Ephemeral `sessions` are always excluded.
pub fn export_backup<W: Write>(
    store: &Store,
    mode: BackupMode,
    writer: W,
) -> Result<BackupStats, DbError> {
    let gz = GzEncoder::new(writer, Compression::default());
    let mut out = BufWriter::new(gz);
    let mut stats = BackupStats::default();
    let ks = store.keyspaces();

    write_line(
        &mut out,
        &BackupLine::Header {
            version: BACKUP_FORMAT_VERSION,
            created_at: Utc::now().timestamp(),
            mode,
        },
    )?;

    for guard in ks.app_settings.iter() {
        let (k, v) = guard.into_inner()?;
        let key = String::from_utf8(k.to_vec())
            .map_err(|err| DbError::InvalidRecord(format!("non-utf8 app_setting key: {err}")))?;
        let value = String::from_utf8(v.to_vec()).map_err(|err| {
            DbError::InvalidRecord(format!("non-utf8 app_setting value for {key:?}: {err}"))
        })?;
        write_line(&mut out, &BackupLine::AppSetting { key, value })?;
        stats.app_settings += 1;
    }

    if let Some(raw) = ks.dht_settings.get(DHT_SETTINGS_SINGLETON_KEY)? {
        let rec: DhtSettingsRecord = serde_json::from_slice(&raw)?;
        write_line(&mut out, &BackupLine::DhtSettings(rec))?;
        stats.dht_settings += 1;
    }

    for guard in ks.dht_nodes.iter() {
        let (raw_addr, raw_ts) = guard.into_inner()?;
        let addr = String::from_utf8(raw_addr.to_vec())
            .map_err(|err| DbError::InvalidRecord(format!("non-utf8 dht_node addr: {err}")))?;
        let last_seen = decode_u64(&raw_ts).ok_or_else(|| {
            DbError::InvalidRecord(format!("invalid dht_node timestamp for {addr:?}"))
        })?;
        write_line(&mut out, &BackupLine::DhtNode { addr, last_seen })?;
        stats.dht_nodes += 1;
    }

    for guard in ks.sources.iter() {
        let val = guard.value()?;
        let rec: SourceRecord = serde_json::from_slice(&val)?;
        write_line(&mut out, &BackupLine::Source(rec))?;
        stats.sources += 1;
    }

    for guard in ks.users.iter() {
        let val = guard.value()?;
        let rec: UserRecord = serde_json::from_slice(&val)?;
        write_line(&mut out, &BackupLine::User(rec))?;
        stats.users += 1;
    }

    for guard in ks.api_keys.iter() {
        let val = guard.value()?;
        let rec: ApiKeyRecord = serde_json::from_slice(&val)?;
        write_line(&mut out, &BackupLine::ApiKey(rec))?;
        stats.api_keys += 1;
    }

    if mode == BackupMode::Full {
        for guard in ks.torrents.iter() {
            let val = guard.value()?;
            let rec: TorrentRecord = serde_json::from_slice(&val)?;
            write_line(&mut out, &BackupLine::Torrent(rec))?;
            stats.torrents += 1;
        }
    }

    let gz = out
        .into_inner()
        .map_err(|err| DbError::Io(err.into_error()))?;
    gz.finish()?;
    Ok(stats)
}

/// Restore an `.ndbak.gz` backup stream into `store`, updating `meta` sequences and rebuilding
/// the Tantivy index whenever torrents are restored.
pub fn import_backup<R: Read>(store: &Store, reader: R) -> Result<RestoreStats, DbError> {
    let mut lines = BufReader::new(GzDecoder::new(reader)).lines();
    let mut stats = RestoreStats::default();

    let header_line = loop {
        match lines.next() {
            Some(Ok(line)) if line.trim().is_empty() => continue,
            Some(Ok(line)) => break line,
            Some(Err(err)) => return Err(DbError::Io(err)),
            None => {
                return Err(DbError::InvalidRecord(
                    "backup stream is empty (missing header)".to_string(),
                ));
            }
        }
    };

    match serde_json::from_str::<BackupLine>(&header_line)? {
        BackupLine::Header { version, mode, .. } => {
            if version != BACKUP_FORMAT_VERSION {
                return Err(DbError::InvalidRecord(format!(
                    "unsupported backup version {version} (expected {BACKUP_FORMAT_VERSION})"
                )));
            }
            stats.mode = Some(mode);
        }
        _ => {
            return Err(DbError::InvalidRecord(
                "first line of backup must be a header record".to_string(),
            ));
        }
    }

    let mut max_source_id = 0u64;
    let mut max_user_id = 0u64;
    let mut max_api_key_id = 0u64;
    let mut max_torrent_id = 0u64;

    {
        let _guard = store
            .write_lock()
            .lock()
            .map_err(|_| DbError::LockPoisoned)?;
        let parts = store.keyspaces();
        let mut batch = store.database().batch();
        let mut pending_ops = 0usize;

        for raw_line in lines {
            let line = raw_line?;
            if line.trim().is_empty() {
                continue;
            }
            let entry: BackupLine = serde_json::from_str(&line)?;
            match entry {
                BackupLine::Header { .. } => {
                    return Err(DbError::InvalidRecord(
                        "unexpected duplicate header record in backup stream".to_string(),
                    ));
                }
                BackupLine::AppSetting { key, value } => {
                    batch.insert(&parts.app_settings, key.as_bytes(), value.as_bytes());
                    stats.app_settings += 1;
                }
                BackupLine::DhtSettings(rec) => {
                    batch.insert(
                        &parts.dht_settings,
                        DHT_SETTINGS_SINGLETON_KEY,
                        serde_json::to_vec(&rec)?,
                    );
                    stats.dht_settings += 1;
                }
                BackupLine::DhtNode { addr, last_seen } => {
                    batch.insert(&parts.dht_nodes, addr.as_bytes(), encode_u64(last_seen));
                    stats.dht_nodes += 1;
                }
                BackupLine::Source(rec) => {
                    let id_key = encode_u64(rec.id);
                    if let Some(prev_raw) = parts.sources.get(id_key)? {
                        let prev: SourceRecord = serde_json::from_slice(&prev_raw)?;
                        if prev.slug != rec.slug {
                            batch.remove(&parts.source_slug_to_id, prev.slug.as_bytes());
                        }
                    }
                    batch.insert(&parts.source_slug_to_id, rec.slug.as_bytes(), id_key);
                    batch.insert(&parts.sources, id_key, serde_json::to_vec(&rec)?);
                    max_source_id = max_source_id.max(rec.id);
                    stats.sources += 1;
                }
                BackupLine::User(rec) => {
                    let id_key = encode_u64(rec.id);
                    if let Some(prev_raw) = parts.users.get(id_key)? {
                        let prev: UserRecord = serde_json::from_slice(&prev_raw)?;
                        let prev_norm = prev.username.to_lowercase();
                        if prev_norm != rec.username.to_lowercase() {
                            batch.remove(&parts.username_to_id, prev_norm.as_bytes());
                        }
                    }
                    let norm_username = rec.username.to_lowercase();
                    batch.insert(&parts.username_to_id, norm_username.as_bytes(), id_key);
                    batch.insert(&parts.users, id_key, serde_json::to_vec(&rec)?);
                    max_user_id = max_user_id.max(rec.id);
                    stats.users += 1;
                }
                BackupLine::ApiKey(rec) => {
                    let id_key = encode_u64(rec.id);
                    if let Some(prev_raw) = parts.api_keys.get(id_key)? {
                        let prev: ApiKeyRecord = serde_json::from_slice(&prev_raw)?;
                        if prev.key_hash != rec.key_hash {
                            batch.remove(&parts.api_key_hash_to_id, prev.key_hash.as_bytes());
                        }
                    }
                    batch.insert(&parts.api_key_hash_to_id, rec.key_hash.as_bytes(), id_key);
                    batch.insert(&parts.api_keys, id_key, serde_json::to_vec(&rec)?);
                    max_api_key_id = max_api_key_id.max(rec.id);
                    stats.api_keys += 1;
                }
                BackupLine::Torrent(mut rec) => {
                    rec.magnet_hash = normalize_info_hash(&rec.magnet_hash)?;
                    let id_key = encode_u64(rec.id);
                    if let Some(prev_raw) = parts.torrents.get(id_key)? {
                        let prev: TorrentRecord = serde_json::from_slice(&prev_raw)?;
                        if prev.magnet_hash != rec.magnet_hash {
                            batch.remove(&parts.hash_to_id, prev.magnet_hash.as_bytes());
                        }
                        if prev.canonical_url != rec.canonical_url {
                            if let Some(prev_url) = prev.canonical_url {
                                batch.remove(&parts.url_to_id, prev_url.as_bytes());
                            }
                        }
                        if prev.published_at != rec.published_at || prev.is_dht != rec.is_dht {
                            let old_latest = encode_latest_key(prev.published_at, prev.id);
                            if prev.is_dht {
                                batch.remove(&parts.latest_dht, old_latest);
                            } else {
                                batch.remove(&parts.latest_non_dht, old_latest);
                            }
                        }
                    }

                    batch.insert(&parts.torrents, id_key, serde_json::to_vec(&rec)?);
                    batch.insert(&parts.hash_to_id, rec.magnet_hash.as_bytes(), id_key);
                    if let Some(ref url) = rec.canonical_url {
                        let trimmed = url.trim();
                        if !trimmed.is_empty() {
                            batch.insert(&parts.url_to_id, trimmed.as_bytes(), id_key);
                        }
                    }
                    let latest_key = encode_latest_key(rec.published_at, rec.id);
                    if rec.is_dht {
                        batch.insert(&parts.latest_dht, latest_key, id_key);
                    } else {
                        batch.insert(&parts.latest_non_dht, latest_key, id_key);
                    }
                    max_torrent_id = max_torrent_id.max(rec.id);
                    stats.torrents += 1;
                }
            }

            pending_ops += 1;
            if pending_ops >= RESTORE_BATCH_SIZE {
                batch.commit()?;
                batch = store.database().batch();
                pending_ops = 0;
            }
        }

        if pending_ops > 0 {
            batch.commit()?;
        }

        let mut meta_batch = store.database().batch();
        bump_seq_if_needed(&parts.meta, &mut meta_batch, SOURCE_SEQ_KEY, max_source_id)?;
        bump_seq_if_needed(&parts.meta, &mut meta_batch, USER_SEQ_KEY, max_user_id)?;
        bump_seq_if_needed(
            &parts.meta,
            &mut meta_batch,
            API_KEY_SEQ_KEY,
            max_api_key_id,
        )?;
        bump_seq_if_needed(
            &parts.meta,
            &mut meta_batch,
            TORRENT_SEQ_KEY,
            max_torrent_id,
        )?;

        if stats.torrents > 0 {
            let mut non_dht_count = 0u64;
            let mut dht_count = 0u64;
            for guard in parts.torrents.iter() {
                let val = guard.value()?;
                let rec: TorrentRecord = serde_json::from_slice(&val)?;
                if rec.is_dht {
                    dht_count = dht_count.saturating_add(1);
                } else {
                    non_dht_count = non_dht_count.saturating_add(1);
                }
            }
            meta_batch.insert(
                &parts.meta,
                NON_DHT_COUNT_KEY.as_bytes(),
                encode_u64(non_dht_count),
            );
            meta_batch.insert(&parts.meta, DHT_COUNT_KEY.as_bytes(), encode_u64(dht_count));
        }

        if !meta_batch.is_empty() {
            meta_batch.commit()?;
        }
    }

    if stats.torrents > 0 {
        stats.reindexed = rebuild_tantivy_index(store)?;
    }

    tracing::info!(
        mode = ?stats.mode,
        sources = stats.sources,
        users = stats.users,
        api_keys = stats.api_keys,
        torrents = stats.torrents,
        reindexed = stats.reindexed,
        "backup restore completed"
    );

    Ok(stats)
}

/// Calculate recursive byte totals for `db_dir`, `index_dir`, `sites_dir`, and `backup_dir`.
pub fn storage_usage(cfg: &Config) -> StorageReport {
    let db_bytes = dir_size(&cfg.db_dir);
    let index_bytes = dir_size(&cfg.index_dir);
    let sites_bytes = dir_size(&cfg.sites_dir);
    let backup_bytes = dir_size(&cfg.backup_dir);
    let total_bytes = db_bytes
        .saturating_add(index_bytes)
        .saturating_add(sites_bytes)
        .saturating_add(backup_bytes);
    StorageReport {
        db_bytes,
        index_bytes,
        sites_bytes,
        backup_bytes,
        total_bytes,
    }
}

fn write_line<W: Write>(out: &mut W, line: &BackupLine) -> Result<(), DbError> {
    serde_json::to_writer(&mut *out, line)?;
    out.write_all(b"\n")?;
    Ok(())
}

fn bump_seq_if_needed(
    meta: &fjall::Keyspace,
    batch: &mut fjall::OwnedWriteBatch,
    key: &str,
    max_id: u64,
) -> Result<(), DbError> {
    if max_id == 0 {
        return Ok(());
    }
    let current = match meta.get(key.as_bytes())? {
        Some(raw) => decode_u64(&raw)
            .ok_or_else(|| DbError::InvalidRecord(format!("invalid u64 for meta key {key:?}")))?,
        None => 0,
    };
    let target = max_id.saturating_add(1);
    if target > current {
        batch.insert(meta, key.as_bytes(), encode_u64(target));
    }
    Ok(())
}

fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_file() {
            if let Ok(meta) = entry.metadata() {
                total = total.saturating_add(meta.len());
            }
        } else if file_type.is_dir() {
            total = total.saturating_add(dir_size(&entry.path()));
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{SessionRecord, TorrentFile};
    use crate::torrents::{
        count_torrents, index_torrents, search_torrents, NewTorrent, ParsedQuery, SearchFilters,
    };

    fn sample_hash(n: u8) -> String {
        format!("{n:02x}").repeat(20)
    }

    #[test]
    fn full_backup_and_restore_preserves_all_state_and_searchability() {
        let (src, _src_dir) = Store::open_temp().expect("open src store");
        src.set_app_setting("public_ui", "true")
            .expect("set setting");

        let source = src
            .upsert_source(&SourceRecord {
                id: 0,
                slug: "example-site".to_string(),
                name: "Example Site".to_string(),
                kind: "yaml".to_string(),
                url: Some("https://example.test".to_string()),
                enabled: true,
                definition_yaml: Some("name: example".to_string()),
                is_builtin: false,
                created_at: 0,
                updated_at: 0,
            })
            .expect("upsert source");

        let user = UserRecord {
            id: 5,
            username: "Admin".to_string(),
            password_hash: "argon2-stub".to_string(),
            role: "admin".to_string(),
            created_at: 100,
            updated_at: 100,
        };
        src.keyspaces()
            .users
            .insert(encode_u64(user.id), serde_json::to_vec(&user).expect("ser"))
            .expect("insert user");
        src.keyspaces()
            .username_to_id
            .insert(b"admin", encode_u64(user.id))
            .expect("insert username index");

        let api_key = ApiKeyRecord {
            id: 3,
            name: "sonarr".to_string(),
            key_prefix: "nd_abc".to_string(),
            key_hash: "deadbeef".to_string(),
            scopes: "torznab".to_string(),
            revoked_at: None,
            last_used_at: None,
            created_at: 100,
        };
        src.keyspaces()
            .api_keys
            .insert(
                encode_u64(api_key.id),
                serde_json::to_vec(&api_key).expect("ser"),
            )
            .expect("insert key");
        src.keyspaces()
            .api_key_hash_to_id
            .insert(api_key.key_hash.as_bytes(), encode_u64(api_key.id))
            .expect("insert key hash index");

        // Ephemeral session must NOT be exported.
        let session = SessionRecord {
            token_hash: "ephemeral".to_string(),
            user_id: user.id,
            csrf_token: "csrf".to_string(),
            expires_at: 9_999_999_999,
            created_at: 100,
            last_seen_at: 100,
            ip_addr: None,
            user_agent: None,
        };
        src.keyspaces()
            .sessions
            .insert(b"ephemeral", serde_json::to_vec(&session).expect("ser"))
            .expect("insert session");

        src.save_dht_nodes(&[("198.51.100.1:6881".to_string(), 1_700_000_000)])
            .expect("save dht nodes");

        let h = sample_hash(0x22);
        index_torrents(
            &src,
            vec![NewTorrent {
                magnet_hash: h.clone(),
                magnet_url: format!("magnet:?xt=urn:btih:{h}"),
                name: "Backup Restored Documentary 2160p".to_string(),
                description: Some("Archived release".to_string()),
                canonical_url: Some("https://example.test/doc/1".to_string()),
                published_at: 1_700_000_500,
                size_in_bytes: 9_000,
                seeders: Some(77),
                leechers: Some(3),
                category_id: 5080,
                source_id: source.id,
                is_dht: false,
                files: vec![TorrentFile {
                    path: "doc/part1.mkv".to_string(),
                    size: 9_000,
                }],
            }],
        )
        .expect("index torrent");

        let mut archive = Vec::new();
        let exported = export_backup(&src, BackupMode::Full, &mut archive).expect("export");
        assert_eq!(exported.torrents, 1);
        assert_eq!(exported.users, 1);
        assert_eq!(exported.api_keys, 1);
        assert!(exported.sources >= 2);

        // Restore into a brand-new empty store.
        let (dst, _dst_dir) = Store::open_temp().expect("open dst store");
        let restored = import_backup(&dst, archive.as_slice()).expect("import");
        assert_eq!(restored.mode, Some(BackupMode::Full));
        assert_eq!(restored.torrents, 1);
        assert_eq!(restored.reindexed, 1);
        assert_eq!(
            dst.get_app_setting("public_ui").expect("setting"),
            Some("true".to_string())
        );
        assert_eq!(dst.load_dht_nodes(10).expect("nodes").len(), 1);
        assert!(dst
            .get_source_by_slug("example-site")
            .expect("src")
            .is_some());
        assert!(dst
            .keyspaces()
            .users
            .get(encode_u64(5))
            .expect("user")
            .is_some());
        assert!(dst
            .keyspaces()
            .api_keys
            .get(encode_u64(3))
            .expect("api key")
            .is_some());
        assert!(dst.keyspaces().sessions.is_empty().expect("sessions empty"));
        assert_eq!(count_torrents(&dst).expect("counts"), (1, 0));

        // Sequence counters bumped to max(id) + 1.
        let t_seq = decode_u64(
            &dst.keyspaces()
                .meta
                .get(TORRENT_SEQ_KEY.as_bytes())
                .expect("seq")
                .expect("present"),
        )
        .expect("decode");
        assert_eq!(t_seq, 2);

        // Restored torrent is immediately searchable in Tantivy.
        let found = search_torrents(
            &dst,
            &ParsedQuery::parse("\"Restored Documentary\" 2160p"),
            &SearchFilters::default(),
        )
        .expect("search restored");
        assert_eq!(found.total, 1);
        assert_eq!(found.items[0].magnet_hash, h);
    }

    #[test]
    fn config_only_backup_excludes_torrents_and_rejects_bad_version() {
        let (src, _src_dir) = Store::open_temp().expect("open src");
        let h = sample_hash(0x33);
        index_torrents(
            &src,
            vec![NewTorrent {
                magnet_hash: h.clone(),
                magnet_url: format!("magnet:?xt=urn:btih:{h}"),
                name: "Should Be Excluded".to_string(),
                description: None,
                canonical_url: None,
                published_at: 1_700_000_000,
                size_in_bytes: 1_000,
                seeders: Some(1),
                leechers: Some(0),
                category_id: 2040,
                source_id: 2,
                is_dht: false,
                files: Vec::new(),
            }],
        )
        .expect("insert");

        let mut buf = Vec::new();
        let stats = export_backup(&src, BackupMode::ConfigOnly, &mut buf).expect("export");
        assert_eq!(stats.torrents, 0);

        let (dst, _dst_dir) = Store::open_temp().expect("open dst");
        let restored = import_backup(&dst, buf.as_slice()).expect("import");
        assert_eq!(restored.mode, Some(BackupMode::ConfigOnly));
        assert_eq!(restored.torrents, 0);
        assert_eq!(restored.reindexed, 0);

        let mut bad = Vec::new();
        {
            let mut gz = GzEncoder::new(&mut bad, Compression::default());
            gz.write_all(br#"{"type":"header","version":99,"created_at":0,"mode":"full"}"#)
                .expect("write");
            gz.write_all(b"\n").expect("newline");
            gz.finish().expect("finish");
        }
        let err = import_backup(&dst, bad.as_slice()).expect_err("version mismatch");
        assert!(err.to_string().contains("unsupported backup version"));
    }

    #[test]
    fn storage_usage_sums_recursive_directory_bytes() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let db_dir = dir.path().join("db");
        let index_dir = dir.path().join("index");
        let sites_dir = dir.path().join("sites");
        let backup_dir = dir.path().join("backups");
        std::fs::create_dir_all(db_dir.join("nested")).expect("mkdir");
        std::fs::create_dir_all(&index_dir).expect("mkdir");
        std::fs::create_dir_all(&sites_dir).expect("mkdir");
        std::fs::write(db_dir.join("nested/a.bin"), [0u8; 10]).expect("write");
        std::fs::write(index_dir.join("b.bin"), [0u8; 25]).expect("write");
        std::fs::write(sites_dir.join("c.yaml"), [0u8; 5]).expect("write");

        let cfg = Config {
            data_dir: dir.path().to_path_buf(),
            db_dir,
            index_dir,
            sites_dir,
            backup_dir,
            bind_addr: "127.0.0.1:4000".parse().expect("addr"),
            dht_port: 0,
            dht_bind_ip: "0.0.0.0".parse().expect("ip"),
            admin_user: None,
            admin_password: None,
        };
        let report = storage_usage(&cfg);
        assert_eq!(report.db_bytes, 10);
        assert_eq!(report.index_bytes, 25);
        assert_eq!(report.sites_bytes, 5);
        assert_eq!(report.backup_bytes, 0);
        assert_eq!(report.total_bytes, 40);
    }
}
