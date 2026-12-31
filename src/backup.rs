use std::collections::HashMap;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::net::SocketAddr;
use std::path::Path;

use chrono::Utc;
use fjall::Readable;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use url::Url;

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

/// Maximum decompressed size permitted when importing an `.ndbak.gz` archive (512 MiB).
pub const MAX_DECOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum byte length permitted for a single NDJSON line during restore (16 MiB).
pub const MAX_BACKUP_LINE_BYTES: usize = 16 * 1024 * 1024;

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
    let snapshot = store.database().snapshot();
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

    for guard in snapshot.iter(&ks.app_settings) {
        let (k, v) = guard.into_inner()?;
        let key = String::from_utf8(k.to_vec())
            .map_err(|err| DbError::InvalidRecord(format!("non-utf8 app_setting key: {err}")))?;
        let value = String::from_utf8(v.to_vec()).map_err(|err| {
            DbError::InvalidRecord(format!("non-utf8 app_setting value for {key:?}: {err}"))
        })?;
        write_line(&mut out, &BackupLine::AppSetting { key, value })?;
        stats.app_settings += 1;
    }

    if let Some(raw) = snapshot.get(&ks.dht_settings, DHT_SETTINGS_SINGLETON_KEY)? {
        let rec: DhtSettingsRecord = serde_json::from_slice(&raw)?;
        write_line(&mut out, &BackupLine::DhtSettings(rec))?;
        stats.dht_settings += 1;
    }

    for guard in snapshot.iter(&ks.dht_nodes) {
        let (raw_addr, raw_ts) = guard.into_inner()?;
        let addr = String::from_utf8(raw_addr.to_vec())
            .map_err(|err| DbError::InvalidRecord(format!("non-utf8 dht_node addr: {err}")))?;
        let last_seen = decode_u64(&raw_ts).ok_or_else(|| {
            DbError::InvalidRecord(format!("invalid dht_node timestamp for {addr:?}"))
        })?;
        write_line(&mut out, &BackupLine::DhtNode { addr, last_seen })?;
        stats.dht_nodes += 1;
    }

    for guard in snapshot.iter(&ks.sources) {
        let val = guard.value()?;
        let rec: SourceRecord = serde_json::from_slice(&val)?;
        write_line(&mut out, &BackupLine::Source(rec))?;
        stats.sources += 1;
    }

    for guard in snapshot.iter(&ks.users) {
        let val = guard.value()?;
        let rec: UserRecord = serde_json::from_slice(&val)?;
        write_line(&mut out, &BackupLine::User(rec))?;
        stats.users += 1;
    }

    for guard in snapshot.iter(&ks.api_keys) {
        let val = guard.value()?;
        let rec: ApiKeyRecord = serde_json::from_slice(&val)?;
        write_line(&mut out, &BackupLine::ApiKey(rec))?;
        stats.api_keys += 1;
    }

    if mode == BackupMode::Full {
        for guard in snapshot.iter(&ks.torrents) {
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
///
/// The entire decompressed stream is size-bounded and fully parsed/validated before acquiring the
/// store write lock or mutating any keyspace.
pub fn import_backup<R: Read>(store: &Store, reader: R) -> Result<RestoreStats, DbError> {
    import_backup_with_limits(store, reader, MAX_DECOMPRESSED_BYTES, MAX_BACKUP_LINE_BYTES)
}

fn import_backup_with_limits<R: Read>(
    store: &Store,
    reader: R,
    max_decompressed_bytes: u64,
    max_line_bytes: usize,
) -> Result<RestoreStats, DbError> {
    let mut reader =
        BufReader::new(GzDecoder::new(reader).take(max_decompressed_bytes.saturating_add(1)));
    let mut total_decompressed = 0u64;
    let mut stats = RestoreStats::default();

    let header_line = loop {
        match read_bounded_line(
            &mut reader,
            max_line_bytes,
            &mut total_decompressed,
            max_decompressed_bytes,
        )? {
            Some(line) if line.trim().is_empty() => continue,
            Some(line) => break line,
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

    // Parse and validate every record before acquiring write_lock or mutating fjall.
    let mut records = Vec::new();
    while let Some(line) = read_bounded_line(
        &mut reader,
        max_line_bytes,
        &mut total_decompressed,
        max_decompressed_bytes,
    )? {
        if line.trim().is_empty() {
            continue;
        }
        let mut entry: BackupLine = serde_json::from_str(&line)?;
        validate_backup_line(&mut entry)?;
        records.push(entry);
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
        let mut pending = PendingRestoreIndexes::default();

        for entry in records {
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
                    batch.insert(
                        &parts.dht_nodes,
                        addr.trim().as_bytes(),
                        encode_u64(last_seen),
                    );
                    stats.dht_nodes += 1;
                }
                BackupLine::Source(rec) => {
                    let id_key = encode_u64(rec.id);
                    if let Some(other_id) =
                        get_index_owner(&parts.source_slug_to_id, &pending.source_slugs, &rec.slug)?
                    {
                        if other_id != rec.id {
                            remove_source_by_id(parts, &mut batch, &mut pending, other_id)?;
                        }
                    }
                    if let Some(prev_slug) =
                        get_source_slug(&parts.sources, &pending.sources, rec.id)?
                    {
                        if prev_slug != rec.slug
                            && get_index_owner(
                                &parts.source_slug_to_id,
                                &pending.source_slugs,
                                &prev_slug,
                            )? == Some(rec.id)
                        {
                            batch.remove(&parts.source_slug_to_id, prev_slug.as_bytes());
                            pending.source_slugs.insert(prev_slug, None);
                        }
                    }
                    batch.insert(&parts.source_slug_to_id, rec.slug.as_bytes(), id_key);
                    batch.insert(&parts.sources, id_key, serde_json::to_vec(&rec)?);
                    pending.source_slugs.insert(rec.slug.clone(), Some(rec.id));
                    pending.sources.insert(rec.id, Some(rec.slug));
                    max_source_id = max_source_id.max(rec.id);
                    stats.sources += 1;
                }
                BackupLine::User(rec) => {
                    let id_key = encode_u64(rec.id);
                    let norm_username = rec.username.to_lowercase();
                    if let Some(other_id) =
                        get_index_owner(&parts.username_to_id, &pending.usernames, &norm_username)?
                    {
                        if other_id != rec.id {
                            remove_user_by_id(parts, &mut batch, &mut pending, other_id)?;
                        }
                    }
                    if let Some(prev_norm) =
                        get_user_norm_name(&parts.users, &pending.users, rec.id)?
                    {
                        if prev_norm != norm_username
                            && get_index_owner(
                                &parts.username_to_id,
                                &pending.usernames,
                                &prev_norm,
                            )? == Some(rec.id)
                        {
                            batch.remove(&parts.username_to_id, prev_norm.as_bytes());
                            pending.usernames.insert(prev_norm, None);
                        }
                    }
                    batch.insert(&parts.username_to_id, norm_username.as_bytes(), id_key);
                    batch.insert(&parts.users, id_key, serde_json::to_vec(&rec)?);
                    pending
                        .usernames
                        .insert(norm_username.clone(), Some(rec.id));
                    pending.users.insert(rec.id, Some(norm_username));
                    max_user_id = max_user_id.max(rec.id);
                    stats.users += 1;
                }
                BackupLine::ApiKey(rec) => {
                    let id_key = encode_u64(rec.id);
                    if let Some(other_id) = get_index_owner(
                        &parts.api_key_hash_to_id,
                        &pending.api_key_hashes,
                        &rec.key_hash,
                    )? {
                        if other_id != rec.id {
                            remove_api_key_by_id(parts, &mut batch, &mut pending, other_id)?;
                        }
                    }
                    if let Some(prev_hash) =
                        get_api_key_hash(&parts.api_keys, &pending.api_keys, rec.id)?
                    {
                        if prev_hash != rec.key_hash
                            && get_index_owner(
                                &parts.api_key_hash_to_id,
                                &pending.api_key_hashes,
                                &prev_hash,
                            )? == Some(rec.id)
                        {
                            batch.remove(&parts.api_key_hash_to_id, prev_hash.as_bytes());
                            pending.api_key_hashes.insert(prev_hash, None);
                        }
                    }
                    batch.insert(&parts.api_key_hash_to_id, rec.key_hash.as_bytes(), id_key);
                    batch.insert(&parts.api_keys, id_key, serde_json::to_vec(&rec)?);
                    pending
                        .api_key_hashes
                        .insert(rec.key_hash.clone(), Some(rec.id));
                    pending.api_keys.insert(rec.id, Some(rec.key_hash));
                    max_api_key_id = max_api_key_id.max(rec.id);
                    stats.api_keys += 1;
                }
                BackupLine::Torrent(rec) => {
                    let id_key = encode_u64(rec.id);
                    let new_url = normalized_opt_url(rec.canonical_url.as_deref());

                    if let Some(other_id) =
                        get_index_owner(&parts.hash_to_id, &pending.hashes, &rec.magnet_hash)?
                    {
                        if other_id != rec.id {
                            remove_torrent_by_id(parts, &mut batch, &mut pending, other_id)?;
                        }
                    }
                    if let Some(ref url) = new_url {
                        if let Some(other_id) =
                            get_index_owner(&parts.url_to_id, &pending.urls, url)?
                        {
                            if other_id != rec.id {
                                remove_torrent_by_id(parts, &mut batch, &mut pending, other_id)?;
                            }
                        }
                    }

                    if let Some(prev) =
                        get_torrent_index(&parts.torrents, &pending.torrents, rec.id)?
                    {
                        if prev.magnet_hash != rec.magnet_hash
                            && get_index_owner(
                                &parts.hash_to_id,
                                &pending.hashes,
                                &prev.magnet_hash,
                            )? == Some(rec.id)
                        {
                            batch.remove(&parts.hash_to_id, prev.magnet_hash.as_bytes());
                            pending.hashes.insert(prev.magnet_hash, None);
                        }
                        if prev.canonical_url != new_url {
                            if let Some(prev_url) = prev.canonical_url {
                                if get_index_owner(&parts.url_to_id, &pending.urls, &prev_url)?
                                    == Some(rec.id)
                                {
                                    batch.remove(&parts.url_to_id, prev_url.as_bytes());
                                    pending.urls.insert(prev_url, None);
                                }
                            }
                        }
                        if prev.published_at != rec.published_at || prev.is_dht != rec.is_dht {
                            let old_latest = encode_latest_key(prev.published_at, rec.id);
                            if prev.is_dht {
                                batch.remove(&parts.latest_dht, old_latest);
                            } else {
                                batch.remove(&parts.latest_non_dht, old_latest);
                            }
                        }
                    }

                    batch.insert(&parts.torrents, id_key, serde_json::to_vec(&rec)?);
                    batch.insert(&parts.hash_to_id, rec.magnet_hash.as_bytes(), id_key);
                    pending.hashes.insert(rec.magnet_hash.clone(), Some(rec.id));
                    if let Some(ref url) = new_url {
                        batch.insert(&parts.url_to_id, url.as_bytes(), id_key);
                        pending.urls.insert(url.clone(), Some(rec.id));
                    }
                    let latest_key = encode_latest_key(rec.published_at, rec.id);
                    if rec.is_dht {
                        batch.insert(&parts.latest_dht, latest_key, id_key);
                    } else {
                        batch.insert(&parts.latest_non_dht, latest_key, id_key);
                    }
                    pending.torrents.insert(
                        rec.id,
                        Some(TorrentIndexEntry {
                            magnet_hash: rec.magnet_hash,
                            canonical_url: new_url,
                            published_at: rec.published_at,
                            is_dht: rec.is_dht,
                        }),
                    );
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
        if stats.users > 0 {
            for guard in parts.sessions.iter() {
                let key = guard.key()?;
                meta_batch.remove(&parts.sessions, key);
            }
        }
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
    store.invalidate_caches();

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

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_line_bytes: usize,
    total_decompressed: &mut u64,
    max_total_bytes: u64,
) -> Result<Option<String>, DbError> {
    let mut buf = Vec::new();
    let read = reader
        .by_ref()
        .take((max_line_bytes as u64).saturating_add(1))
        .read_until(b'\n', &mut buf)?;
    if read == 0 {
        return Ok(None);
    }
    *total_decompressed = total_decompressed.saturating_add(read as u64);
    if *total_decompressed > max_total_bytes {
        return Err(DbError::InvalidRecord(format!(
            "backup exceeds maximum decompressed size of {max_total_bytes} bytes"
        )));
    }
    if buf.len() > max_line_bytes && buf.last() != Some(&b'\n') {
        return Err(DbError::InvalidRecord(format!(
            "backup line exceeds maximum size of {max_line_bytes} bytes"
        )));
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    if buf.len() > max_line_bytes {
        return Err(DbError::InvalidRecord(format!(
            "backup line exceeds maximum size of {max_line_bytes} bytes"
        )));
    }
    let line = String::from_utf8(buf)
        .map_err(|err| DbError::InvalidRecord(format!("non-utf8 backup line: {err}")))?;
    Ok(Some(line))
}

fn validate_optional_http_url(field: &str, raw: Option<&str>) -> Result<(), DbError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let parsed = Url::parse(trimmed)
        .map_err(|err| DbError::InvalidRecord(format!("invalid {field} {trimmed:?}: {err}")))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host().is_none() {
        return Err(DbError::InvalidRecord(format!(
            "invalid {field} {trimmed:?}: expected http or https URL"
        )));
    }
    Ok(())
}

fn validate_backup_line(entry: &mut BackupLine) -> Result<(), DbError> {
    match entry {
        BackupLine::Header { .. } => Err(DbError::InvalidRecord(
            "unexpected duplicate header record in backup stream".to_string(),
        )),
        BackupLine::AppSetting { key, .. } => {
            if key.trim().is_empty() {
                return Err(DbError::InvalidRecord(
                    "app_setting key must not be empty".to_string(),
                ));
            }
            Ok(())
        }
        BackupLine::DhtSettings(_) => Ok(()),
        BackupLine::DhtNode { addr, .. } => {
            let trimmed = addr.trim();
            if trimmed.is_empty() || trimmed.parse::<SocketAddr>().is_err() {
                return Err(DbError::InvalidRecord(format!(
                    "invalid dht_node address {addr:?}"
                )));
            }
            Ok(())
        }
        BackupLine::Source(rec) => {
            if rec.id == 0 {
                return Err(DbError::InvalidRecord(
                    "source id must be non-zero".to_string(),
                ));
            }
            if rec.kind == "dht" {
                if rec.slug != "dht" {
                    return Err(DbError::InvalidRecord(format!(
                        "dht source must use slug \"dht\", got {:?}",
                        rec.slug
                    )));
                }
            } else {
                if rec.slug.eq_ignore_ascii_case("dht") {
                    return Err(DbError::InvalidRecord(
                        "non-dht source must not use reserved slug \"dht\"".to_string(),
                    ));
                }
                crate::sites::schema::validate_slug(&rec.slug)
                    .map_err(|err| DbError::InvalidRecord(err.to_string()))?;
            }
            validate_optional_http_url("source url", rec.url.as_deref())
        }
        BackupLine::User(rec) => {
            if rec.id == 0 {
                return Err(DbError::InvalidRecord(
                    "user id must be non-zero".to_string(),
                ));
            }
            let trimmed = rec.username.trim();
            let len = trimmed.chars().count();
            if len == 0 {
                return Err(DbError::InvalidRecord(
                    "user username must not be empty".to_string(),
                ));
            }
            if len > 64 {
                return Err(DbError::InvalidRecord(
                    "user username must be at most 64 characters".to_string(),
                ));
            }
            if trimmed.chars().any(char::is_control) {
                return Err(DbError::InvalidRecord(
                    "user username must not contain control characters".to_string(),
                ));
            }
            rec.username = trimmed.to_string();
            Ok(())
        }
        BackupLine::ApiKey(rec) => {
            if rec.id == 0 {
                return Err(DbError::InvalidRecord(
                    "api_key id must be non-zero".to_string(),
                ));
            }
            if rec.key_hash.trim().is_empty() {
                return Err(DbError::InvalidRecord(
                    "api_key key_hash must not be empty".to_string(),
                ));
            }
            Ok(())
        }
        BackupLine::Torrent(rec) => {
            if rec.id == 0 {
                return Err(DbError::InvalidRecord(
                    "torrent id must be non-zero".to_string(),
                ));
            }
            rec.magnet_hash = normalize_info_hash(&rec.magnet_hash)?;
            validate_optional_http_url("torrent canonical_url", rec.canonical_url.as_deref())
        }
    }
}

#[derive(Debug, Clone)]
struct TorrentIndexEntry {
    magnet_hash: String,
    canonical_url: Option<String>,
    published_at: i64,
    is_dht: bool,
}

#[derive(Debug, Default)]
struct PendingRestoreIndexes {
    sources: HashMap<u64, Option<String>>,
    source_slugs: HashMap<String, Option<u64>>,
    users: HashMap<u64, Option<String>>,
    usernames: HashMap<String, Option<u64>>,
    api_keys: HashMap<u64, Option<String>>,
    api_key_hashes: HashMap<String, Option<u64>>,
    torrents: HashMap<u64, Option<TorrentIndexEntry>>,
    hashes: HashMap<String, Option<u64>>,
    urls: HashMap<String, Option<u64>>,
}

fn normalized_opt_url(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn get_index_owner(
    keyspace: &fjall::Keyspace,
    pending: &HashMap<String, Option<u64>>,
    key: &str,
) -> Result<Option<u64>, DbError> {
    if let Some(entry) = pending.get(key) {
        return Ok(*entry);
    }
    let Some(raw) = keyspace.get(key.as_bytes())? else {
        return Ok(None);
    };
    let id = decode_u64(&raw).ok_or_else(|| {
        DbError::InvalidRecord(format!("invalid id bytes in secondary index for {key:?}"))
    })?;
    Ok(Some(id))
}

fn get_source_slug(
    keyspace: &fjall::Keyspace,
    pending: &HashMap<u64, Option<String>>,
    id: u64,
) -> Result<Option<String>, DbError> {
    if let Some(entry) = pending.get(&id) {
        return Ok(entry.clone());
    }
    let Some(raw) = keyspace.get(encode_u64(id))? else {
        return Ok(None);
    };
    let rec: SourceRecord = serde_json::from_slice(&raw)?;
    Ok(Some(rec.slug))
}

fn get_user_norm_name(
    keyspace: &fjall::Keyspace,
    pending: &HashMap<u64, Option<String>>,
    id: u64,
) -> Result<Option<String>, DbError> {
    if let Some(entry) = pending.get(&id) {
        return Ok(entry.clone());
    }
    let Some(raw) = keyspace.get(encode_u64(id))? else {
        return Ok(None);
    };
    let rec: UserRecord = serde_json::from_slice(&raw)?;
    Ok(Some(rec.username.to_lowercase()))
}

fn get_api_key_hash(
    keyspace: &fjall::Keyspace,
    pending: &HashMap<u64, Option<String>>,
    id: u64,
) -> Result<Option<String>, DbError> {
    if let Some(entry) = pending.get(&id) {
        return Ok(entry.clone());
    }
    let Some(raw) = keyspace.get(encode_u64(id))? else {
        return Ok(None);
    };
    let rec: ApiKeyRecord = serde_json::from_slice(&raw)?;
    Ok(Some(rec.key_hash))
}

fn get_torrent_index(
    keyspace: &fjall::Keyspace,
    pending: &HashMap<u64, Option<TorrentIndexEntry>>,
    id: u64,
) -> Result<Option<TorrentIndexEntry>, DbError> {
    if let Some(entry) = pending.get(&id) {
        return Ok(entry.clone());
    }
    let Some(raw) = keyspace.get(encode_u64(id))? else {
        return Ok(None);
    };
    let rec: TorrentRecord = serde_json::from_slice(&raw)?;
    Ok(Some(TorrentIndexEntry {
        magnet_hash: rec.magnet_hash,
        canonical_url: normalized_opt_url(rec.canonical_url.as_deref()),
        published_at: rec.published_at,
        is_dht: rec.is_dht,
    }))
}

fn remove_source_by_id(
    parts: &crate::db::Keyspaces,
    batch: &mut fjall::OwnedWriteBatch,
    pending: &mut PendingRestoreIndexes,
    id: u64,
) -> Result<(), DbError> {
    if let Some(slug) = get_source_slug(&parts.sources, &pending.sources, id)? {
        if get_index_owner(&parts.source_slug_to_id, &pending.source_slugs, &slug)? == Some(id) {
            batch.remove(&parts.source_slug_to_id, slug.as_bytes());
            pending.source_slugs.insert(slug, None);
        }
    }
    batch.remove(&parts.sources, encode_u64(id));
    pending.sources.insert(id, None);
    Ok(())
}

fn remove_user_by_id(
    parts: &crate::db::Keyspaces,
    batch: &mut fjall::OwnedWriteBatch,
    pending: &mut PendingRestoreIndexes,
    id: u64,
) -> Result<(), DbError> {
    if let Some(norm) = get_user_norm_name(&parts.users, &pending.users, id)? {
        if get_index_owner(&parts.username_to_id, &pending.usernames, &norm)? == Some(id) {
            batch.remove(&parts.username_to_id, norm.as_bytes());
            pending.usernames.insert(norm, None);
        }
    }
    batch.remove(&parts.users, encode_u64(id));
    pending.users.insert(id, None);
    Ok(())
}

fn remove_api_key_by_id(
    parts: &crate::db::Keyspaces,
    batch: &mut fjall::OwnedWriteBatch,
    pending: &mut PendingRestoreIndexes,
    id: u64,
) -> Result<(), DbError> {
    if let Some(key_hash) = get_api_key_hash(&parts.api_keys, &pending.api_keys, id)? {
        if get_index_owner(
            &parts.api_key_hash_to_id,
            &pending.api_key_hashes,
            &key_hash,
        )? == Some(id)
        {
            batch.remove(&parts.api_key_hash_to_id, key_hash.as_bytes());
            pending.api_key_hashes.insert(key_hash, None);
        }
    }
    batch.remove(&parts.api_keys, encode_u64(id));
    pending.api_keys.insert(id, None);
    Ok(())
}

fn remove_torrent_by_id(
    parts: &crate::db::Keyspaces,
    batch: &mut fjall::OwnedWriteBatch,
    pending: &mut PendingRestoreIndexes,
    id: u64,
) -> Result<(), DbError> {
    if let Some(prev) = get_torrent_index(&parts.torrents, &pending.torrents, id)? {
        if get_index_owner(&parts.hash_to_id, &pending.hashes, &prev.magnet_hash)? == Some(id) {
            batch.remove(&parts.hash_to_id, prev.magnet_hash.as_bytes());
            pending.hashes.insert(prev.magnet_hash, None);
        }
        if let Some(prev_url) = prev.canonical_url {
            if get_index_owner(&parts.url_to_id, &pending.urls, &prev_url)? == Some(id) {
                batch.remove(&parts.url_to_id, prev_url.as_bytes());
                pending.urls.insert(prev_url, None);
            }
        }
        let latest_key = encode_latest_key(prev.published_at, id);
        if prev.is_dht {
            batch.remove(&parts.latest_dht, latest_key);
        } else {
            batch.remove(&parts.latest_non_dht, latest_key);
        }
    }
    batch.remove(&parts.torrents, encode_u64(id));
    pending.torrents.insert(id, None);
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
    let target = max_id;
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

        // Sequence counters store the last-allocated ID because alloc_id_in_batch pre-increments.
        let t_seq = decode_u64(
            &dst.keyspaces()
                .meta
                .get(TORRENT_SEQ_KEY.as_bytes())
                .expect("seq")
                .expect("present"),
        )
        .expect("decode");
        assert_eq!(t_seq, 1);

        // Next allocated torrent ID is 2 without colliding with restored ID 1.
        let h_next = sample_hash(0x23);
        let inserted = index_torrents(
            &dst,
            vec![NewTorrent {
                magnet_hash: h_next.clone(),
                magnet_url: format!("magnet:?xt=urn:btih:{h_next}"),
                name: "Post Restore Release".to_string(),
                description: None,
                canonical_url: None,
                published_at: 1_700_000_600,
                size_in_bytes: 1_000,
                seeders: Some(1),
                leechers: Some(0),
                category_id: 2040,
                source_id: source.id,
                is_dht: false,
                files: Vec::new(),
            }],
        )
        .expect("index next torrent");
        assert_eq!(inserted.len(), 1);
        assert_eq!(inserted[0].id, 2);
        assert_eq!(count_torrents(&dst).expect("counts after insert"), (2, 0));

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
            trusted_proxies: Vec::new(),
            cookie_secure: false,
        };
        let report = storage_usage(&cfg);
        assert_eq!(report.db_bytes, 10);
        assert_eq!(report.index_bytes, 25);
        assert_eq!(report.sites_bytes, 5);
        assert_eq!(report.backup_bytes, 0);
        assert_eq!(report.total_bytes, 40);
    }

    fn gzip_lines(lines: &[String]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut gz = GzEncoder::new(&mut buf, Compression::default());
            for line in lines {
                gz.write_all(line.as_bytes()).expect("write line");
                gz.write_all(b"\n").expect("write newline");
            }
            gz.finish().expect("finish gzip");
        }
        buf
    }

    fn header_json(mode: BackupMode) -> String {
        serde_json::to_string(&BackupLine::Header {
            version: BACKUP_FORMAT_VERSION,
            created_at: 0,
            mode,
        })
        .expect("ser header")
    }

    #[test]
    fn rejects_oversized_decompressed_stream_and_oversized_single_line() {
        let (store, _dir) = Store::open_temp().expect("open store");
        let initial_settings: Vec<(Vec<u8>, Vec<u8>)> = store
            .keyspaces()
            .app_settings
            .iter()
            .map(|g| {
                let (k, v) = g.into_inner().expect("kv");
                (k.to_vec(), v.to_vec())
            })
            .collect();

        // Decompressed payload bomb exceeding max_decompressed_bytes.
        let mut bomb = Vec::new();
        {
            let mut gz = GzEncoder::new(&mut bomb, Compression::default());
            gz.write_all(header_json(BackupMode::ConfigOnly).as_bytes())
                .expect("write header");
            gz.write_all(b"\n").expect("newline");
            let chunk = vec![b' '; 1024];
            for _ in 0..8 {
                gz.write_all(&chunk).expect("write spaces");
            }
            gz.finish().expect("finish");
        }
        let err = import_backup_with_limits(&store, bomb.as_slice(), 1024, 4096)
            .expect_err("bomb must be rejected");
        assert!(matches!(err, DbError::InvalidRecord(_)));
        assert!(err.to_string().contains("maximum decompressed size"));

        // Single line without newline exceeding max_line_bytes.
        let mut long_line = Vec::new();
        {
            let mut gz = GzEncoder::new(&mut long_line, Compression::default());
            gz.write_all(header_json(BackupMode::ConfigOnly).as_bytes())
                .expect("write header");
            gz.write_all(b"\n").expect("newline");
            gz.write_all(&vec![b'x'; 2048]).expect("write long line");
            gz.finish().expect("finish");
        }
        let err = import_backup_with_limits(&store, long_line.as_slice(), 1024 * 1024, 512)
            .expect_err("oversized line must be rejected");
        assert!(matches!(err, DbError::InvalidRecord(_)));
        assert!(err.to_string().contains("backup line exceeds maximum size"));
        let after_settings: Vec<(Vec<u8>, Vec<u8>)> = store
            .keyspaces()
            .app_settings
            .iter()
            .map(|g| {
                let (k, v) = g.into_inner().expect("kv");
                (k.to_vec(), v.to_vec())
            })
            .collect();
        assert_eq!(after_settings, initial_settings, "store untouched");
    }

    #[test]
    fn mid_stream_corrupt_json_leaves_store_and_sequences_untouched() {
        let (store, _dir) = Store::open_temp().expect("open store");
        let initial_source_seq = store
            .keyspaces()
            .meta
            .get(SOURCE_SEQ_KEY.as_bytes())
            .expect("seq lookup")
            .map(|v| v.to_vec());
        let mut lines = vec![header_json(BackupMode::ConfigOnly)];
        for i in 1..=(RESTORE_BATCH_SIZE as u64 + 10) {
            lines.push(
                serde_json::to_string(&BackupLine::Source(SourceRecord {
                    id: i + 100,
                    slug: format!("src-{i}"),
                    name: format!("Source {i}"),
                    kind: "yaml".to_string(),
                    url: Some(format!("https://example.test/{i}")),
                    enabled: true,
                    definition_yaml: None,
                    is_builtin: false,
                    created_at: 100,
                    updated_at: 100,
                }))
                .expect("ser source"),
            );
        }
        lines.push("{not-valid-json".to_string());
        let archive = gzip_lines(&lines);

        let err = import_backup(&store, archive.as_slice()).expect_err("corrupt mid-stream fails");
        assert!(matches!(err, DbError::Json(_)));
        assert!(store.get_source_by_slug("src-1").expect("lookup").is_none());
        let after_source_seq = store
            .keyspaces()
            .meta
            .get(SOURCE_SEQ_KEY.as_bytes())
            .expect("seq lookup")
            .map(|v| v.to_vec());
        assert_eq!(after_source_seq, initial_source_seq);
    }

    #[test]
    fn secondary_index_collisions_clean_old_records_and_users_restore_purges_sessions() {
        let (store, _dir) = Store::open_temp().expect("open store");
        let ks = store.keyspaces();

        // Seed existing colliding source (id=10), user (id=10), api_key (id=10), torrent (id=1),
        // and an active session that must be revoked when users are restored.
        let old_src = SourceRecord {
            id: 10,
            slug: "shared-slug".to_string(),
            name: "Old Source".to_string(),
            kind: "yaml".to_string(),
            url: Some("https://old.example".to_string()),
            enabled: true,
            definition_yaml: None,
            is_builtin: false,
            created_at: 1,
            updated_at: 1,
        };
        ks.sources
            .insert(encode_u64(10), serde_json::to_vec(&old_src).unwrap())
            .unwrap();
        ks.source_slug_to_id
            .insert(b"shared-slug", encode_u64(10))
            .unwrap();

        let old_user = UserRecord {
            id: 10,
            username: "Admin".to_string(),
            password_hash: "old-hash".to_string(),
            role: "admin".to_string(),
            created_at: 1,
            updated_at: 1,
        };
        ks.users
            .insert(encode_u64(10), serde_json::to_vec(&old_user).unwrap())
            .unwrap();
        ks.username_to_id.insert(b"admin", encode_u64(10)).unwrap();

        let old_key = ApiKeyRecord {
            id: 10,
            name: "old".to_string(),
            key_prefix: "nd_old".to_string(),
            key_hash: "same-key-hash".to_string(),
            scopes: "admin".to_string(),
            revoked_at: None,
            last_used_at: None,
            created_at: 1,
        };
        ks.api_keys
            .insert(encode_u64(10), serde_json::to_vec(&old_key).unwrap())
            .unwrap();
        ks.api_key_hash_to_id
            .insert(b"same-key-hash", encode_u64(10))
            .unwrap();

        let sess = SessionRecord {
            token_hash: "active-session".to_string(),
            user_id: 10,
            csrf_token: "csrf".to_string(),
            expires_at: 9_999_999_999,
            created_at: 1,
            last_seen_at: 1,
            ip_addr: None,
            user_agent: None,
        };
        ks.sessions
            .insert(b"active-session", serde_json::to_vec(&sess).unwrap())
            .unwrap();

        let h_shared = sample_hash(0x44);
        let h_other = sample_hash(0x55);
        let old_t = index_torrents(
            &store,
            vec![NewTorrent {
                magnet_hash: h_shared.clone(),
                magnet_url: format!("magnet:?xt=urn:btih:{h_shared}"),
                name: "Old Colliding Torrent".to_string(),
                description: None,
                canonical_url: Some("https://example.test/shared".to_string()),
                published_at: 1_700_000_001,
                size_in_bytes: 100,
                seeders: Some(1),
                leechers: Some(0),
                category_id: 2040,
                source_id: 10,
                is_dht: false,
                files: Vec::new(),
            }],
        )
        .expect("seed old torrent")[0]
            .clone();

        // Restore records with DIFFERENT primary IDs colliding with existing DB records and with
        // an earlier record inside the same backup batch.
        let new_src_a = SourceRecord {
            id: 20,
            slug: "shared-slug".to_string(),
            ..old_src.clone()
        };
        let new_src_b = SourceRecord {
            id: 21,
            slug: "shared-slug".to_string(),
            name: "Newest Source".to_string(),
            ..old_src
        };
        let new_user = UserRecord {
            id: 20,
            username: "admin".to_string(),
            password_hash: "new-hash".to_string(),
            ..old_user
        };
        let new_key = ApiKeyRecord {
            id: 20,
            name: "new".to_string(),
            ..old_key
        };
        let mut t_collide_hash = old_t.clone();
        t_collide_hash.id = 20;
        t_collide_hash.canonical_url = Some("https://example.test/new-url".to_string());
        t_collide_hash.published_at = 1_700_000_050;
        t_collide_hash.is_dht = true;

        let mut t_collide_batch_url = old_t.clone();
        t_collide_batch_url.id = 21;
        t_collide_batch_url.magnet_hash = h_other.clone();
        t_collide_batch_url.magnet_url = format!("magnet:?xt=urn:btih:{h_other}");
        t_collide_batch_url.canonical_url = Some("https://example.test/new-url".to_string());
        t_collide_batch_url.published_at = 1_700_000_060;
        t_collide_batch_url.is_dht = false;

        let lines = vec![
            header_json(BackupMode::Full),
            serde_json::to_string(&BackupLine::Source(new_src_a)).unwrap(),
            serde_json::to_string(&BackupLine::Source(new_src_b)).unwrap(),
            serde_json::to_string(&BackupLine::User(new_user)).unwrap(),
            serde_json::to_string(&BackupLine::ApiKey(new_key)).unwrap(),
            serde_json::to_string(&BackupLine::Torrent(t_collide_hash)).unwrap(),
            serde_json::to_string(&BackupLine::Torrent(t_collide_batch_url)).unwrap(),
        ];
        let archive = gzip_lines(&lines);

        // Restoring a config-only backup with no users keeps existing sessions.
        let no_users_archive = gzip_lines(&[
            header_json(BackupMode::ConfigOnly),
            serde_json::to_string(&BackupLine::AppSetting {
                key: "k".to_string(),
                value: "v".to_string(),
            })
            .unwrap(),
        ]);
        import_backup(&store, no_users_archive.as_slice()).expect("no-user restore");
        assert!(ks.sessions.get(b"active-session").unwrap().is_some());

        // Restoring users + colliding records cleans old primary/secondary/latest keys and clears sessions.
        let stats = import_backup(&store, archive.as_slice()).expect("collision restore");
        assert_eq!(stats.users, 1);
        assert!(ks.sessions.is_empty().expect("sessions purged"));

        assert!(ks.sources.get(encode_u64(10)).unwrap().is_none());
        assert!(ks.sources.get(encode_u64(20)).unwrap().is_none());
        assert!(ks.sources.get(encode_u64(21)).unwrap().is_some());
        assert_eq!(
            decode_u64(&ks.source_slug_to_id.get(b"shared-slug").unwrap().unwrap()),
            Some(21)
        );

        assert!(ks.users.get(encode_u64(10)).unwrap().is_none());
        assert!(ks.users.get(encode_u64(20)).unwrap().is_some());
        assert_eq!(
            decode_u64(&ks.username_to_id.get(b"admin").unwrap().unwrap()),
            Some(20)
        );

        assert!(ks.api_keys.get(encode_u64(10)).unwrap().is_none());
        assert!(ks.api_keys.get(encode_u64(20)).unwrap().is_some());
        assert_eq!(
            decode_u64(
                &ks.api_key_hash_to_id
                    .get(b"same-key-hash")
                    .unwrap()
                    .unwrap()
            ),
            Some(20)
        );

        // Old torrent 1 and intermediate torrent 20 must both be gone along with stale indexes.
        assert!(ks.torrents.get(encode_u64(old_t.id)).unwrap().is_none());
        assert!(ks.torrents.get(encode_u64(20)).unwrap().is_none());
        assert!(ks.torrents.get(encode_u64(21)).unwrap().is_some());
        assert!(ks.hash_to_id.get(h_shared.as_bytes()).unwrap().is_none());
        assert_eq!(
            decode_u64(&ks.hash_to_id.get(h_other.as_bytes()).unwrap().unwrap()),
            Some(21)
        );
        assert!(ks
            .url_to_id
            .get(b"https://example.test/shared")
            .unwrap()
            .is_none());
        assert_eq!(
            decode_u64(
                &ks.url_to_id
                    .get(b"https://example.test/new-url")
                    .unwrap()
                    .unwrap()
            ),
            Some(21)
        );
        assert!(ks
            .latest_non_dht
            .get(encode_latest_key(old_t.published_at, old_t.id))
            .unwrap()
            .is_none());
        assert!(ks
            .latest_dht
            .get(encode_latest_key(1_700_000_050, 20))
            .unwrap()
            .is_none());
        assert!(ks
            .latest_non_dht
            .get(encode_latest_key(1_700_000_060, 21))
            .unwrap()
            .is_some());
        assert_eq!(count_torrents(&store).expect("counts"), (1, 0));
    }

    #[test]
    fn rejects_invalid_source_slugs_and_zero_ids() {
        let (store, _dir) = Store::open_temp().expect("open store");
        let base_source = SourceRecord {
            id: 10,
            slug: "valid-site".to_string(),
            name: "Site".to_string(),
            kind: "yaml".to_string(),
            url: None,
            enabled: true,
            definition_yaml: None,
            is_builtin: false,
            created_at: 1,
            updated_at: 1,
        };
        let base_user = UserRecord {
            id: 10,
            username: "alice".to_string(),
            password_hash: "hash".to_string(),
            role: "admin".to_string(),
            created_at: 1,
            updated_at: 1,
        };
        let base_key = ApiKeyRecord {
            id: 10,
            name: "k".to_string(),
            key_prefix: "nd_x".to_string(),
            key_hash: "abc".to_string(),
            scopes: "admin".to_string(),
            revoked_at: None,
            last_used_at: None,
            created_at: 1,
        };
        let h = sample_hash(0x66);
        let base_torrent = TorrentRecord {
            id: 10,
            magnet_url: format!("magnet:?xt=urn:btih:{h}"),
            magnet_hash: h,
            name: "Zero ID".to_string(),
            description: None,
            canonical_url: None,
            published_at: 1,
            size_in_bytes: 10,
            seeders: None,
            leechers: None,
            category_id: 2040,
            source_id: 2,
            is_dht: false,
            files: Vec::new(),
            file_names: String::new(),
            view_count: 0,
            last_viewed_at: None,
            last_scraped_at: None,
            event_log: Vec::new(),
            created_at: 1,
            updated_at: 1,
        };

        let invalid_cases = vec![
            BackupLine::Source(SourceRecord {
                slug: "../../escape".to_string(),
                ..base_source.clone()
            }),
            BackupLine::Source(SourceRecord {
                slug: "DHT".to_string(),
                ..base_source.clone()
            }),
            BackupLine::Source(SourceRecord {
                kind: "dht".to_string(),
                slug: "other".to_string(),
                ..base_source.clone()
            }),
            BackupLine::Source(SourceRecord {
                id: 0,
                ..base_source
            }),
            BackupLine::User(UserRecord { id: 0, ..base_user }),
            BackupLine::ApiKey(ApiKeyRecord { id: 0, ..base_key }),
            BackupLine::Torrent(TorrentRecord {
                id: 0,
                ..base_torrent
            }),
        ];

        for record in invalid_cases {
            let archive = gzip_lines(&[
                header_json(BackupMode::Full),
                serde_json::to_string(&record).expect("ser invalid record"),
            ]);
            let err = import_backup(&store, archive.as_slice()).expect_err("must reject");
            assert!(
                matches!(err, DbError::InvalidRecord(_)),
                "expected InvalidRecord, got {err:?}"
            );
        }
    }

    #[test]
    fn normalizes_untrimmed_username_on_restore_for_auth() {
        let (store, _dir) = Store::open_temp().expect("open store");
        let pw_hash = crate::auth::hash_password("backup-pass-12345").expect("hash password");
        let user = UserRecord {
            id: 7,
            username: "  Alice  ".to_string(),
            password_hash: pw_hash,
            role: "admin".to_string(),
            created_at: 1,
            updated_at: 1,
        };
        let archive = gzip_lines(&[
            header_json(BackupMode::ConfigOnly),
            serde_json::to_string(&BackupLine::User(user)).expect("ser user"),
        ]);

        let stats = import_backup(&store, archive.as_slice()).expect("import user");
        assert_eq!(stats.users, 1);

        let stored_raw = store
            .keyspaces()
            .users
            .get(encode_u64(7))
            .expect("get user")
            .expect("user present");
        let stored: UserRecord = serde_json::from_slice(&stored_raw).expect("de user");
        assert_eq!(stored.username, "Alice");
        assert_eq!(
            decode_u64(
                &store
                    .keyspaces()
                    .username_to_id
                    .get(b"alice")
                    .expect("idx")
                    .expect("idx present")
            ),
            Some(7)
        );

        let authed = crate::auth::authenticate_user(&store, "alice", "backup-pass-12345")
            .expect("auth")
            .expect("user matched");
        assert_eq!(authed.id, 7);
        assert_eq!(authed.username, "Alice");

        let authed_mixed = crate::auth::authenticate_user(&store, "  ALICE  ", "backup-pass-12345")
            .expect("auth mixed")
            .expect("user matched");
        assert_eq!(authed_mixed.id, 7);
    }
}
