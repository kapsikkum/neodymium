pub mod models;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use chrono::Utc;
use fjall::{Database, Keyspace, KeyspaceCreateOptions, KvSeparationOptions, OwnedWriteBatch};
use tantivy::directory::MmapDirectory;
use tantivy::schema::{
    Field, IndexRecordOption, NumericOptions, Schema, TextFieldIndexing, TextOptions, FAST,
    INDEXED, STORED, STRING,
};
use tantivy::tokenizer::{
    AsciiFoldingFilter, LowerCaser, NgramTokenizer, RemoveLongFilter, SimpleTokenizer, TextAnalyzer,
};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy};
use thiserror::Error;

pub use models::{
    ApiKeyRecord, DhtSettingsRecord, SessionRecord, SourceRecord, TorrentFile, TorrentRecord,
    UserRecord,
};

pub const TOKENIZER_WORDS: &str = "neo_words";
pub const TOKENIZER_TRIGRAM: &str = "neo_trigram";

const DHT_SETTINGS_SINGLETON_KEY: &[u8] = b"singleton";
const TANTIVY_WRITER_HEAP_BYTES: usize = 30_000_000;
const FJALL_CACHE_BYTES: u64 = 64 * 1024 * 1024;
const SOURCE_SEQ_KEY: &str = "sources_seq";

/// Errors produced by `fjall` or `tantivy` storage operations.
#[derive(Debug, Error)]
pub enum DbError {
    #[error("fjall storage error: {0}")]
    Fjall(#[from] fjall::Error),
    #[error("tantivy error: {0}")]
    Tantivy(#[from] tantivy::TantivyError),
    #[error("tantivy directory error: {0}")]
    TantivyDir(#[from] tantivy::directory::error::OpenDirectoryError),
    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("corrupt or invalid database record: {0}")]
    InvalidRecord(String),
    #[error("blocking task join error: {0}")]
    BlockingJoin(String),
    #[error("storage write lock poisoned")]
    LockPoisoned,
}

/// Encode a `u64` as big-endian bytes for lexicographic ordering in `fjall`.
pub fn encode_u64(v: u64) -> [u8; 8] {
    v.to_be_bytes()
}

/// Decode a big-endian 8-byte `u64` key or value.
pub fn decode_u64(b: &[u8]) -> Option<u64> {
    let bytes: [u8; 8] = b.try_into().ok()?;
    Some(u64::from_be_bytes(bytes))
}

/// Encode a 9-byte `seen` keyspace value: `[ts_be8 | flags_u8]`.
pub fn encode_seen_value(ts: i64, flags: u8) -> [u8; 9] {
    let mut out = [0u8; 9];
    out[..8].copy_from_slice(&ts.to_be_bytes());
    out[8] = flags;
    out
}

/// Decode a 9-byte `seen` keyspace value back into `(ts, flags)`.
pub fn decode_seen_value(b: &[u8]) -> Option<(i64, u8)> {
    if b.len() != 9 {
        return None;
    }
    let ts_bytes: [u8; 8] = b[..8].try_into().ok()?;
    Some((i64::from_be_bytes(ts_bytes), b[8]))
}

/// Encode `(published_at, id)` so lexicographic iteration visits newest items first.
pub fn encode_latest_key(published_at: i64, id: u64) -> [u8; 16] {
    let ts = published_at.max(0) as u64;
    let inv_ts = u64::MAX - ts;
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&inv_ts.to_be_bytes());
    out[8..].copy_from_slice(&id.to_be_bytes());
    out
}

/// Decode a 16-byte `latest_*` index key back into `(published_at, id)`.
pub fn decode_latest_key(b: &[u8]) -> Option<(i64, u64)> {
    if b.len() != 16 {
        return None;
    }
    let inv_ts = decode_u64(&b[..8])?;
    let id = decode_u64(&b[8..])?;
    let ts = u64::MAX - inv_ts;
    let published_at = i64::try_from(ts).unwrap_or(i64::MAX);
    Some((published_at, id))
}

/// Named `fjall` v3 keyspace handles backing Neodymium's state.
#[derive(Clone)]
pub struct Keyspaces {
    pub torrents: Keyspace,
    pub hash_to_id: Keyspace,
    pub url_to_id: Keyspace,
    pub latest_non_dht: Keyspace,
    pub latest_dht: Keyspace,
    pub meta: Keyspace,
    pub sources: Keyspace,
    pub source_slug_to_id: Keyspace,
    pub dht_settings: Keyspace,
    pub dht_nodes: Keyspace,
    pub users: Keyspace,
    pub username_to_id: Keyspace,
    pub sessions: Keyspace,
    pub api_keys: Keyspace,
    pub api_key_hash_to_id: Keyspace,
    pub app_settings: Keyspace,
    pub seen: Keyspace,
    pub outbox: Keyspace,
}

impl Keyspaces {
    fn open_all(db: &Database) -> Result<Self, DbError> {
        let opts = KeyspaceCreateOptions::default;
        let torrents_opts = || {
            KeyspaceCreateOptions::default()
                .with_kv_separation(Some(KvSeparationOptions::default()))
        };
        Ok(Self {
            torrents: db.keyspace("torrents", torrents_opts)?,
            hash_to_id: db.keyspace("hash_to_id", opts)?,
            url_to_id: db.keyspace("url_to_id", opts)?,
            latest_non_dht: db.keyspace("latest_non_dht", opts)?,
            latest_dht: db.keyspace("latest_dht", opts)?,
            meta: db.keyspace("meta", opts)?,
            sources: db.keyspace("sources", opts)?,
            source_slug_to_id: db.keyspace("source_slug_to_id", opts)?,
            dht_settings: db.keyspace("dht_settings", opts)?,
            dht_nodes: db.keyspace("dht_nodes", opts)?,
            users: db.keyspace("users", opts)?,
            username_to_id: db.keyspace("username_to_id", opts)?,
            sessions: db.keyspace("sessions", opts)?,
            api_keys: db.keyspace("api_keys", opts)?,
            api_key_hash_to_id: db.keyspace("api_key_hash_to_id", opts)?,
            app_settings: db.keyspace("app_settings", opts)?,
            seen: db.keyspace("seen", opts)?,
            outbox: db.keyspace("outbox", opts)?,
        })
    }
}

/// Skinny Tantivy field handles for torrent full-text and faceted search.
#[derive(Debug, Clone, Copy)]
pub struct SearchFields {
    pub id: Field,
    pub magnet_hash: Field,
    pub name_words: Field,
    pub name_ngrams: Field,
    pub body_words: Field,
    pub body_ngrams: Field,
    pub category_id: Field,
    pub source_id: Field,
    pub is_dht: Field,
    pub size_in_bytes: Field,
    pub seeders: Field,
    pub file_count: Field,
    pub published_at: Field,
}

/// Lightweight cached source metadata for request-time lookups without deserializing YAML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSummary {
    pub id: u64,
    pub slug: String,
    pub name: String,
    pub kind: String,
    pub enabled: bool,
    pub is_builtin: bool,
}

struct StoreInner {
    db: Database,
    keyspaces: Keyspaces,
    write_lock: Arc<Mutex<()>>,
    index: Index,
    reader: IndexReader,
    writer: Arc<Mutex<IndexWriter>>,
    fields: SearchFields,
    app_settings_cache: RwLock<Option<HashMap<String, String>>>,
    source_lookup_cache: RwLock<Option<Arc<HashMap<u64, SourceSummary>>>>,
    index_gen: AtomicU64,
    outbox_pending: AtomicBool,
    facet_counts_cache: RwLock<Option<(u64, Arc<crate::torrents::search::FacetCounts>)>>,
}

/// Pure-Rust persistent store backed by `fjall` v3 and `tantivy`.
#[derive(Clone)]
pub struct Store {
    inner: Arc<StoreInner>,
}

impl Store {
    /// Open or create the `fjall` v3 database at `db_dir` and `tantivy` index at `index_dir`,
    /// opening all keyspaces (with KV separation on `torrents`) and seeding defaults idempotently.
    pub fn open(db_dir: &Path, index_dir: &Path) -> Result<Self, DbError> {
        std::fs::create_dir_all(db_dir)?;
        std::fs::create_dir_all(index_dir)?;

        let db = Database::builder(db_dir)
            .cache_size(FJALL_CACHE_BYTES)
            .open()?;
        let keyspaces = Keyspaces::open_all(&db)?;
        seed_defaults(&db, &keyspaces)?;

        let (schema, fields) = build_search_schema();
        let dir = MmapDirectory::open(index_dir)?;
        let index = Index::open_or_create(dir, schema)?;
        register_tokenizers(&index)?;

        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        let writer = index.writer_with_num_threads(1, TANTIVY_WRITER_HEAP_BYTES)?;

        let outbox_has_items = !keyspaces.outbox.is_empty()?;

        Ok(Self {
            inner: Arc::new(StoreInner {
                db,
                keyspaces,
                write_lock: Arc::new(Mutex::new(())),
                index,
                reader,
                writer: Arc::new(Mutex::new(writer)),
                fields,
                app_settings_cache: RwLock::new(None),
                source_lookup_cache: RwLock::new(None),
                index_gen: AtomicU64::new(0),
                outbox_pending: AtomicBool::new(outbox_has_items),
                facet_counts_cache: RwLock::new(None),
            }),
        })
    }

    /// Open an isolated temporary `Store` for unit and integration tests.
    #[cfg(test)]
    pub fn open_temp() -> Result<(Self, tempfile::TempDir), DbError> {
        let dir = tempfile::TempDir::new()?;
        let db_dir = dir.path().join("db");
        let index_dir = dir.path().join("index");
        let store = Self::open(&db_dir, &index_dir)?;
        Ok((store, dir))
    }

    /// Run blocking `fjall` or `tantivy` work off Tokio worker threads via `spawn_blocking`.
    pub async fn blocking<F, T>(&self, f: F) -> Result<T, DbError>
    where
        F: FnOnce(Self) -> Result<T, DbError> + Send + 'static,
        T: Send + 'static,
    {
        let store = self.clone();
        tokio::task::spawn_blocking(move || f(store))
            .await
            .map_err(|err| DbError::BlockingJoin(err.to_string()))?
    }

    /// Access the underlying `fjall::Database`.
    pub fn database(&self) -> &Database {
        &self.inner.db
    }

    /// Access all named `fjall` v3 keyspace handles.
    pub fn keyspaces(&self) -> &Keyspaces {
        &self.inner.keyspaces
    }

    /// Access the mutex serializing multi-keyspace read-modify-write batches.
    pub fn write_lock(&self) -> &Arc<Mutex<()>> {
        &self.inner.write_lock
    }

    /// Access the underlying `tantivy::Index`.
    pub fn tantivy_index(&self) -> &Index {
        &self.inner.index
    }

    /// Access the mutex-guarded `tantivy::IndexWriter`.
    pub fn tantivy_writer(&self) -> &Arc<Mutex<IndexWriter>> {
        &self.inner.writer
    }

    /// Access the manual `tantivy::IndexReader`.
    pub fn tantivy_reader(&self) -> &IndexReader {
        &self.inner.reader
    }

    /// Access the Tantivy schema field handles.
    pub fn search_fields(&self) -> &SearchFields {
        &self.inner.fields
    }

    fn lock_write(&self) -> Result<MutexGuard<'_, ()>, DbError> {
        self.inner
            .write_lock
            .lock()
            .map_err(|_| DbError::LockPoisoned)
    }

    /// Atomically increment and return the next 1-based ID for `key` in `meta` inside `batch`.
    ///
    /// Caller must hold `self.write_lock()` and call once per `key` within the same `batch`.
    pub fn alloc_id_in_batch(
        &self,
        batch: &mut OwnedWriteBatch,
        key: &str,
    ) -> Result<u64, DbError> {
        let current = read_meta_u64(&self.inner.keyspaces.meta, key)?;
        let next = current.checked_add(1).ok_or_else(|| {
            DbError::InvalidRecord(format!("sequence overflow for meta key {key}"))
        })?;
        batch.insert(&self.inner.keyspaces.meta, key.as_bytes(), encode_u64(next));
        Ok(next)
    }

    /// Atomically allocate and persist the next 1-based ID for `key` in `meta`.
    pub fn alloc_id(&self, key: &str) -> Result<u64, DbError> {
        let _guard = self.lock_write()?;
        let mut batch = self.inner.db.batch();
        let next = self.alloc_id_in_batch(&mut batch, key)?;
        batch.commit()?;
        Ok(next)
    }

    /// Record DHT/ingest info-hashes in the `seen` keyspace as `[ts_be8 | flags_u8]`.
    pub fn mark_seen(&self, entries: &[(String, i64, u8)]) -> Result<(), DbError> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut batch = self.inner.db.batch();
        for (hash, ts, flags) in entries {
            let norm = hash.trim().to_ascii_lowercase();
            if norm.is_empty() {
                continue;
            }
            batch.insert(
                &self.inner.keyspaces.seen,
                norm.as_bytes(),
                encode_seen_value(*ts, *flags),
            );
        }
        if !batch.is_empty() {
            batch.commit()?;
        }
        Ok(())
    }

    /// Return the subset of `hashes` (normalized lowercase) present in the `seen` keyspace.
    pub fn seen_hashes(&self, hashes: &[String]) -> Result<HashSet<String>, DbError> {
        let mut found = HashSet::new();
        let seen = &self.inner.keyspaces.seen;
        for raw in hashes {
            let norm = raw.trim().to_ascii_lowercase();
            if !norm.is_empty() && seen.contains_key(norm.as_bytes())? {
                found.insert(norm);
            }
        }
        Ok(found)
    }

    /// Read an application setting by key from the lazily populated RAM cache.
    pub fn get_app_setting(&self, key: &str) -> Result<Option<String>, DbError> {
        {
            let guard = self
                .inner
                .app_settings_cache
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(cache) = guard.as_ref() {
                return Ok(cache.get(key).cloned());
            }
        }
        let mut write = self
            .inner
            .app_settings_cache
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(cache) = write.as_ref() {
            return Ok(cache.get(key).cloned());
        }
        let loaded = self.load_app_settings_map()?;
        let value = loaded.get(key).cloned();
        *write = Some(loaded);
        Ok(value)
    }

    fn load_app_settings_map(&self) -> Result<HashMap<String, String>, DbError> {
        let mut map = HashMap::new();
        for guard in self.inner.keyspaces.app_settings.iter() {
            let (raw_key, raw_val) = guard.into_inner()?;
            let key = String::from_utf8(raw_key.to_vec()).map_err(|err| {
                DbError::InvalidRecord(format!("non-utf8 app_setting key: {err}"))
            })?;
            let val = String::from_utf8(raw_val.to_vec()).map_err(|err| {
                DbError::InvalidRecord(format!("non-utf8 app_setting value for {key:?}: {err}"))
            })?;
            map.insert(key, val);
        }
        Ok(map)
    }

    /// Write or overwrite an application setting by key and update the RAM cache.
    pub fn set_app_setting(&self, key: &str, value: &str) -> Result<(), DbError> {
        let _guard = self.lock_write()?;
        self.inner
            .keyspaces
            .app_settings
            .insert(key.as_bytes(), value.as_bytes())?;
        let mut write = self
            .inner
            .app_settings_cache
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(cache) = write.as_mut() {
            cache.insert(key.to_string(), value.to_string());
        }
        Ok(())
    }

    /// Return all persisted application settings sorted by key.
    pub fn all_app_settings(&self) -> Result<BTreeMap<String, String>, DbError> {
        let mut settings = BTreeMap::new();
        for guard in self.inner.keyspaces.app_settings.iter() {
            let (raw_key, raw_val) = guard.into_inner()?;
            let key = String::from_utf8(raw_key.to_vec()).map_err(|err| {
                DbError::InvalidRecord(format!("non-utf8 app_setting key: {err}"))
            })?;
            let val = String::from_utf8(raw_val.to_vec()).map_err(|err| {
                DbError::InvalidRecord(format!("non-utf8 app_setting value for {key:?}: {err}"))
            })?;
            settings.insert(key, val);
        }
        Ok(settings)
    }

    /// Read the singleton DHT settings record.
    pub fn get_dht_settings(&self) -> Result<DhtSettingsRecord, DbError> {
        let raw = self
            .inner
            .keyspaces
            .dht_settings
            .get(DHT_SETTINGS_SINGLETON_KEY)?
            .ok_or_else(|| DbError::InvalidRecord("missing dht_settings singleton".to_string()))?;
        Ok(serde_json::from_slice(&raw)?)
    }

    /// Persist the singleton DHT settings record.
    pub fn save_dht_settings(&self, settings: &DhtSettingsRecord) -> Result<(), DbError> {
        let _guard = self.lock_write()?;
        let payload = serde_json::to_vec(settings)?;
        self.inner
            .keyspaces
            .dht_settings
            .insert(DHT_SETTINGS_SINGLETON_KEY, payload)?;
        Ok(())
    }

    /// List all configured sources ordered by ascending ID.
    pub fn list_sources(&self) -> Result<Vec<SourceRecord>, DbError> {
        let mut sources = Vec::new();
        for guard in self.inner.keyspaces.sources.iter() {
            let (_, val) = guard.into_inner()?;
            sources.push(serde_json::from_slice(&val)?);
        }
        Ok(sources)
    }

    /// Return a cached `id -> SourceSummary` map loaded lazily from `sources`.
    pub fn source_lookup_cached(&self) -> Result<Arc<HashMap<u64, SourceSummary>>, DbError> {
        {
            let guard = self
                .inner
                .source_lookup_cache
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(map) = guard.as_ref() {
                return Ok(Arc::clone(map));
            }
        }
        let mut write = self
            .inner
            .source_lookup_cache
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(map) = write.as_ref() {
            return Ok(Arc::clone(map));
        }
        let mut map = HashMap::new();
        for guard in self.inner.keyspaces.sources.iter() {
            let (_, val) = guard.into_inner()?;
            let rec: SourceRecord = serde_json::from_slice(&val)?;
            map.insert(
                rec.id,
                SourceSummary {
                    id: rec.id,
                    slug: rec.slug,
                    name: rec.name,
                    kind: rec.kind,
                    enabled: rec.enabled,
                    is_builtin: rec.is_builtin,
                },
            );
        }
        let arc = Arc::new(map);
        *write = Some(Arc::clone(&arc));
        Ok(arc)
    }

    /// Return the cached numeric ID of the built-in `"dht"` source, if present.
    pub fn dht_source_id_cached(&self) -> Result<Option<u64>, DbError> {
        let map = self.source_lookup_cached()?;
        Ok(map.values().find(|s| s.slug == "dht").map(|s| s.id))
    }

    /// Fetch a source by numeric ID.
    pub fn get_source(&self, id: u64) -> Result<Option<SourceRecord>, DbError> {
        let Some(val) = self.inner.keyspaces.sources.get(encode_u64(id))? else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_slice(&val)?))
    }

    /// Fetch a source by unique slug.
    pub fn get_source_by_slug(&self, slug: &str) -> Result<Option<SourceRecord>, DbError> {
        let Some(id_bytes) = self
            .inner
            .keyspaces
            .source_slug_to_id
            .get(slug.as_bytes())?
        else {
            return Ok(None);
        };
        let id = decode_u64(&id_bytes).ok_or_else(|| {
            DbError::InvalidRecord(format!("invalid source id bytes for slug {slug:?}"))
        })?;
        self.get_source(id)
    }

    /// Insert or update a source record.
    ///
    /// When `source.id == 0`, matches an existing source by `slug` or allocates a new ID.
    /// Keeps `source_slug_to_id` and `meta["sources_seq"]` consistent atomically.
    pub fn upsert_source(&self, source: &SourceRecord) -> Result<SourceRecord, DbError> {
        let _guard = self.lock_write()?;
        let ks = &self.inner.keyspaces;

        let existing_by_id = if source.id != 0 {
            ks.sources
                .get(encode_u64(source.id))?
                .map(|val| serde_json::from_slice::<SourceRecord>(&val))
                .transpose()?
        } else {
            None
        };

        let existing_by_slug_id = match ks.source_slug_to_id.get(source.slug.as_bytes())? {
            Some(bytes) => Some(decode_u64(&bytes).ok_or_else(|| {
                DbError::InvalidRecord(format!(
                    "invalid source id bytes for slug {:?}",
                    source.slug
                ))
            })?),
            None => None,
        };

        if let (Some(by_id), Some(by_slug_id)) = (&existing_by_id, existing_by_slug_id) {
            if by_id.id != by_slug_id {
                return Err(DbError::InvalidRecord(format!(
                    "source slug {:?} already belongs to source id {}",
                    source.slug, by_slug_id
                )));
            }
        }

        let mut batch = self.inner.db.batch();
        let resolved_id = if source.id != 0 {
            source.id
        } else if let Some(id) = existing_by_slug_id {
            id
        } else {
            self.alloc_id_in_batch(&mut batch, SOURCE_SEQ_KEY)?
        };

        let existing_record = match existing_by_id {
            Some(rec) => Some(rec),
            None if source.id == 0 && existing_by_slug_id.is_some() => ks
                .sources
                .get(encode_u64(resolved_id))?
                .map(|val| serde_json::from_slice::<SourceRecord>(&val))
                .transpose()?,
            None => None,
        };

        let now = Utc::now().timestamp();
        let created_at = existing_record
            .as_ref()
            .map(|r| r.created_at)
            .unwrap_or_else(|| {
                if source.created_at > 0 {
                    source.created_at
                } else {
                    now
                }
            });
        let updated_at = if source.updated_at > 0 {
            source.updated_at
        } else {
            now
        };

        let mut to_save = source.clone();
        to_save.id = resolved_id;
        to_save.created_at = created_at;
        to_save.updated_at = updated_at;

        let payload = serde_json::to_vec(&to_save)?;
        if let Some(prev) = existing_record {
            if prev.slug != to_save.slug {
                batch.remove(&ks.source_slug_to_id, prev.slug.as_bytes());
            }
        }
        batch.insert(
            &ks.source_slug_to_id,
            to_save.slug.as_bytes(),
            encode_u64(to_save.id),
        );
        batch.insert(&ks.sources, encode_u64(to_save.id), payload);

        let seq = read_meta_u64(&ks.meta, SOURCE_SEQ_KEY)?;
        if to_save.id > seq {
            batch.insert(&ks.meta, SOURCE_SEQ_KEY.as_bytes(), encode_u64(to_save.id));
        }

        batch.commit()?;
        *self
            .inner
            .source_lookup_cache
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
        Ok(to_save)
    }

    /// Delete a source and its slug index entry by ID. Returns `true` if it existed.
    pub fn delete_source(&self, id: u64) -> Result<bool, DbError> {
        let _guard = self.lock_write()?;
        let ks = &self.inner.keyspaces;
        let id_key = encode_u64(id);
        let Some(raw) = ks.sources.get(id_key)? else {
            return Ok(false);
        };
        let existing: SourceRecord = serde_json::from_slice(&raw)?;
        let mut batch = self.inner.db.batch();
        batch.remove(&ks.sources, id_key);
        batch.remove(&ks.source_slug_to_id, existing.slug.as_bytes());
        batch.commit()?;
        *self
            .inner
            .source_lookup_cache
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
        Ok(true)
    }

    /// Upsert DHT node addresses with their `last_seen` unix timestamps.
    pub fn save_dht_nodes(&self, nodes: &[(String, u64)]) -> Result<(), DbError> {
        if nodes.is_empty() {
            return Ok(());
        }
        let _guard = self.lock_write()?;
        let mut batch = self.inner.db.batch();
        for (addr, last_seen) in nodes {
            batch.insert(
                &self.inner.keyspaces.dht_nodes,
                addr.as_bytes(),
                encode_u64(*last_seen),
            );
        }
        batch.commit()?;
        Ok(())
    }

    /// Load up to `limit` DHT node addresses ordered by most recently seen (`last_seen` desc).
    pub fn load_dht_nodes(&self, limit: usize) -> Result<Vec<String>, DbError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut entries = Vec::new();
        for guard in self.inner.keyspaces.dht_nodes.iter() {
            let (raw_addr, raw_ts) = guard.into_inner()?;
            let addr = String::from_utf8(raw_addr.to_vec())
                .map_err(|err| DbError::InvalidRecord(format!("non-utf8 dht_node addr: {err}")))?;
            let ts = decode_u64(&raw_ts).ok_or_else(|| {
                DbError::InvalidRecord(format!("invalid timestamp for dht_node {addr:?}"))
            })?;
            entries.push((ts, addr));
        }
        entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        entries.truncate(limit);
        Ok(entries.into_iter().map(|(_, addr)| addr).collect())
    }

    /// Reload the manual Tantivy `IndexReader` so newly committed segments become visible.
    pub fn reload_reader(&self) -> Result<(), DbError> {
        self.inner.reader.reload()?;
        self.inner.index_gen.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    /// Return the current monotonic Tantivy reader generation counter.
    pub fn index_generation(&self) -> u64 {
        self.inner.index_gen.load(Ordering::Acquire)
    }

    /// Return `true` when no deferred writes are known to be pending in `outbox`.
    pub fn is_outbox_empty(&self) -> bool {
        !self.inner.outbox_pending.load(Ordering::Acquire)
    }

    /// Mark `outbox` as containing uncommitted deferred writes.
    pub fn mark_outbox_dirty(&self) {
        self.inner.outbox_pending.store(true, Ordering::Release);
    }

    /// Mark `outbox` as completely flushed to Tantivy.
    pub fn mark_outbox_clean(&self) {
        self.inner.outbox_pending.store(false, Ordering::Release);
    }

    /// Return cached facet counts if they match the current Tantivy reader generation.
    pub fn cached_facet_counts(&self) -> Option<Arc<crate::torrents::search::FacetCounts>> {
        let current = self.index_generation();
        let guard = self
            .inner
            .facet_counts_cache
            .read()
            .unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some((cached_gen, counts)) if *cached_gen == current => Some(Arc::clone(counts)),
            _ => None,
        }
    }

    /// Cache facet counts computed for `generation` if it is still the current generation.
    pub fn store_facet_counts(
        &self,
        generation: u64,
        counts: Arc<crate::torrents::search::FacetCounts>,
    ) {
        if self.index_generation() != generation {
            return;
        }
        let mut guard = self
            .inner
            .facet_counts_cache
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if self.index_generation() == generation {
            *guard = Some((generation, counts));
        }
    }

    /// Clear all in-memory read caches and advance `index_generation()`.
    pub fn invalidate_caches(&self) {
        *self
            .inner
            .app_settings_cache
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self
            .inner
            .source_lookup_cache
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self
            .inner
            .facet_counts_cache
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.inner.index_gen.fetch_add(1, Ordering::AcqRel);
    }

    /// Verify Tantivy reader health and return the total number of indexed documents.
    pub fn check_index_health(&self) -> Result<u64, DbError> {
        self.reload_reader()?;
        let searcher = self.inner.reader.searcher();
        Ok(searcher.num_docs())
    }
}

fn read_meta_u64(meta: &Keyspace, key: &str) -> Result<u64, DbError> {
    match meta.get(key.as_bytes())? {
        Some(raw) => decode_u64(&raw)
            .ok_or_else(|| DbError::InvalidRecord(format!("invalid u64 for meta key {key:?}"))),
        None => Ok(0),
    }
}

fn seed_defaults(db: &Database, ks: &Keyspaces) -> Result<(), DbError> {
    let now = Utc::now().timestamp();
    let mut batch = db.batch();

    if ks.source_slug_to_id.get(b"dht")?.is_none() && ks.sources.get(encode_u64(1))?.is_none() {
        let dht_source = SourceRecord {
            id: 1,
            slug: "dht".to_string(),
            name: "DHT".to_string(),
            kind: "dht".to_string(),
            url: None,
            enabled: false,
            definition_yaml: None,
            is_builtin: true,
            created_at: now,
            updated_at: now,
        };
        let payload = serde_json::to_vec(&dht_source)?;
        batch.insert(&ks.sources, encode_u64(1), payload);
        batch.insert(&ks.source_slug_to_id, b"dht", encode_u64(1));
    }

    if read_meta_u64(&ks.meta, SOURCE_SEQ_KEY)? < 1 {
        batch.insert(&ks.meta, SOURCE_SEQ_KEY.as_bytes(), encode_u64(1));
    }

    if ks.dht_settings.get(DHT_SETTINGS_SINGLETON_KEY)?.is_none() {
        let defaults = DhtSettingsRecord {
            enabled: false,
            preset: "off".to_string(),
            max_pps: 20,
            max_fetches: 8,
            updated_at: now,
        };
        let payload = serde_json::to_vec(&defaults)?;
        batch.insert(&ks.dht_settings, DHT_SETTINGS_SINGLETON_KEY, payload);
    }

    let default_app_settings = [
        ("public_ui", "false"),
        ("require_torznab_api_key", "true"),
        ("require_json_api_key", "true"),
        ("global_proxy", ""),
        ("default_flaresolverr_url", ""),
        ("custom_banned_keywords", ""),
    ];
    for (key, value) in default_app_settings {
        if ks.app_settings.get(key.as_bytes())?.is_none() {
            batch.insert(&ks.app_settings, key.as_bytes(), value.as_bytes());
        }
    }

    if !batch.is_empty() {
        batch.commit()?;
    }
    Ok(())
}

fn build_search_schema() -> (Schema, SearchFields) {
    let mut builder = Schema::builder();

    let words_opts = TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer(TOKENIZER_WORDS)
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    );
    let trigram_opts = TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer(TOKENIZER_TRIGRAM)
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    );
    let u64_indexed_fast = NumericOptions::default().set_indexed().set_fast();
    let u64_fast = NumericOptions::default().set_fast();
    let i64_fast = NumericOptions::default().set_fast();
    let u64_stored_indexed_fast = STORED | INDEXED | FAST;

    let id = builder.add_u64_field("id", u64_stored_indexed_fast);
    let magnet_hash = builder.add_text_field("magnet_hash", STRING | STORED);
    let name_words = builder.add_text_field("name_words", words_opts.clone());
    let name_ngrams = builder.add_text_field("name_ngrams", trigram_opts.clone());
    let body_words = builder.add_text_field("body_words", words_opts);
    let body_ngrams = builder.add_text_field("body_ngrams", trigram_opts);
    let category_id = builder.add_u64_field("category_id", u64_indexed_fast.clone());
    let source_id = builder.add_u64_field("source_id", u64_indexed_fast.clone());
    let is_dht = builder.add_u64_field("is_dht", u64_indexed_fast);
    let size_in_bytes = builder.add_u64_field("size_in_bytes", u64_fast.clone());
    let seeders = builder.add_u64_field("seeders", u64_fast.clone());
    let file_count = builder.add_u64_field("file_count", u64_fast);
    let published_at = builder.add_i64_field("published_at", i64_fast);

    let schema = builder.build();
    let fields = SearchFields {
        id,
        magnet_hash,
        name_words,
        name_ngrams,
        body_words,
        body_ngrams,
        category_id,
        source_id,
        is_dht,
        size_in_bytes,
        seeders,
        file_count,
        published_at,
    };
    (schema, fields)
}

fn register_tokenizers(index: &Index) -> Result<(), DbError> {
    let words_analyzer = TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(RemoveLongFilter::limit(64))
        .filter(LowerCaser)
        .filter(AsciiFoldingFilter)
        .build();
    index.tokenizers().register(TOKENIZER_WORDS, words_analyzer);

    let trigram_analyzer = TextAnalyzer::builder(NgramTokenizer::all_ngrams(3, 3)?)
        .filter(LowerCaser)
        .build();
    index
        .tokenizers()
        .register(TOKENIZER_TRIGRAM, trigram_analyzer);
    Ok(())
}

#[cfg(test)]
mod tests {
    use tantivy::collector::Count;
    use tantivy::doc;
    use tantivy::query::QueryParser;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn open_initializes_keyspaces_kv_separation_and_seeds_defaults_idempotently() {
        let dir = TempDir::new().expect("create temp dir");
        let db_dir = dir.path().join("db");
        let index_dir = dir.path().join("index");

        {
            let store = Store::open(&db_dir, &index_dir).expect("first open");
            assert!(store.keyspaces().torrents.is_kv_separated());

            let dht_source = store
                .get_source_by_slug("dht")
                .expect("query dht source")
                .expect("dht source seeded");
            assert_eq!(dht_source.id, 1);
            assert_eq!(dht_source.kind, "dht");
            assert!(!dht_source.enabled);
            assert!(dht_source.is_builtin);

            let dht_settings = store.get_dht_settings().expect("read dht settings");
            assert!(!dht_settings.enabled);
            assert_eq!(dht_settings.preset, "off");
            assert_eq!(dht_settings.max_pps, 20);
            assert_eq!(dht_settings.max_fetches, 8);

            assert_eq!(
                store.get_app_setting("public_ui").expect("get public_ui"),
                Some("false".to_string())
            );
            assert_eq!(
                store
                    .get_app_setting("require_torznab_api_key")
                    .expect("get require_torznab_api_key"),
                Some("true".to_string())
            );
            assert_eq!(
                store
                    .get_app_setting("require_json_api_key")
                    .expect("get require_json_api_key"),
                Some("true".to_string())
            );
            assert_eq!(
                store
                    .get_app_setting("global_proxy")
                    .expect("get global_proxy"),
                Some(String::new())
            );

            let all_settings = store.all_app_settings().expect("list all app settings");
            assert_eq!(all_settings.len(), 6);

            store
                .set_app_setting("public_ui", "true")
                .expect("override app setting");
            assert_eq!(store.check_index_health().expect("index health"), 0);
        }

        // Reopen and confirm seeded data is not overwritten and keyspaces remain intact.
        let store2 = Store::open(&db_dir, &index_dir).expect("second open");
        assert!(store2.keyspaces().torrents.is_kv_separated());
        let sources = store2.list_sources().expect("list sources");
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].slug, "dht");
        assert_eq!(
            store2
                .get_app_setting("public_ui")
                .expect("get public_ui after reopen"),
            Some("true".to_string())
        );
        assert_eq!(
            store2
                .check_index_health()
                .expect("index health after reopen"),
            0
        );
    }

    #[test]
    fn latest_key_encoding_sorts_newest_first_in_fjall() {
        let (store, _dir) = Store::open_temp().expect("open temp store");
        let latest = &store.keyspaces().latest_non_dht;

        latest
            .insert(encode_latest_key(1_700_000_000, 10), b"10")
            .expect("insert oldest");
        latest
            .insert(encode_latest_key(1_700_000_200, 12), b"12")
            .expect("insert newest");
        latest
            .insert(encode_latest_key(1_700_000_100, 11), b"11")
            .expect("insert middle");
        latest
            .insert(encode_latest_key(-50, 9), b"9")
            .expect("insert clamped negative ts");

        let ordered: Vec<(i64, u64)> = latest
            .iter()
            .map(|guard| {
                let key = guard.key().expect("read key");
                decode_latest_key(&key).expect("decode latest key")
            })
            .collect();

        assert_eq!(
            ordered,
            vec![
                (1_700_000_200, 12),
                (1_700_000_100, 11),
                (1_700_000_000, 10),
                (0, 9),
            ]
        );
    }

    #[test]
    fn seen_keyspace_marks_encodes_and_looks_up_in_batch() {
        let (store, _dir) = Store::open_temp().expect("open temp store");
        let h1 = "aa".repeat(20);
        let h2 = "bb".repeat(20);
        let h3 = "cc".repeat(20);

        store
            .mark_seen(&[
                (h1.to_uppercase(), 1_700_000_100, 0x03),
                (h2.clone(), 1_700_000_200, 0x01),
            ])
            .expect("mark seen");

        let found = store
            .seen_hashes(&[h1.clone(), h2.to_uppercase(), h3])
            .expect("seen hashes");
        assert_eq!(found.len(), 2);
        assert!(found.contains(&h1));
        assert!(found.contains(&h2));

        let raw = store
            .keyspaces()
            .seen
            .get(h1.as_bytes())
            .expect("get seen")
            .expect("present");
        assert_eq!(raw.len(), 9);
        assert_eq!(decode_seen_value(&raw), Some((1_700_000_100, 0x03)));
    }

    #[tokio::test]
    async fn blocking_wrapper_runs_off_tokio_worker() {
        let (store, _dir) = Store::open_temp().expect("open temp store");
        let val = store
            .blocking(|s| {
                s.set_app_setting("blocking_check", "ok")?;
                s.get_app_setting("blocking_check")
            })
            .await
            .expect("blocking task");
        assert_eq!(val, Some("ok".to_string()));
    }

    #[test]
    fn app_settings_dht_settings_sources_and_nodes_roundtrip() {
        let (store, _dir) = Store::open_temp().expect("open temp store");

        store
            .set_app_setting("custom_banned_keywords", "spam,cam")
            .expect("set setting");
        assert_eq!(
            store
                .get_app_setting("custom_banned_keywords")
                .expect("get setting"),
            Some("spam,cam".to_string())
        );
        assert_eq!(store.get_app_setting("missing").expect("get missing"), None);
        assert_eq!(
            store
                .all_app_settings()
                .expect("all settings")
                .get("custom_banned_keywords")
                .map(String::as_str),
            Some("spam,cam")
        );

        let updated_dht = DhtSettingsRecord {
            enabled: true,
            preset: "balanced".to_string(),
            max_pps: 50,
            max_fetches: 16,
            updated_at: 1_700_000_123,
        };
        store
            .save_dht_settings(&updated_dht)
            .expect("save dht settings");
        assert_eq!(
            store.get_dht_settings().expect("read updated dht settings"),
            updated_dht
        );

        let inserted = store
            .upsert_source(&SourceRecord {
                id: 0,
                slug: "nyaa".to_string(),
                name: "Nyaa".to_string(),
                kind: "site".to_string(),
                url: Some("https://nyaa.si".to_string()),
                enabled: true,
                definition_yaml: Some("name: Nyaa".to_string()),
                is_builtin: false,
                created_at: 0,
                updated_at: 0,
            })
            .expect("insert source");
        assert_eq!(inserted.id, 2);
        assert_eq!(
            store.get_source(2).expect("get source by id"),
            Some(inserted.clone())
        );
        assert_eq!(
            store
                .get_source_by_slug("nyaa")
                .expect("get source by slug"),
            Some(inserted.clone())
        );

        let mut modified = inserted.clone();
        modified.name = "Nyaa Renamed".to_string();
        modified.enabled = false;
        let updated = store.upsert_source(&modified).expect("update source");
        assert_eq!(updated.id, 2);
        assert_eq!(updated.name, "Nyaa Renamed");
        assert!(!updated.enabled);
        assert_eq!(store.list_sources().expect("list sources").len(), 2);

        assert!(store.delete_source(2).expect("delete source"));
        assert!(!store.delete_source(2).expect("delete missing source"));
        assert_eq!(store.get_source(2).expect("deleted source by id"), None);
        assert_eq!(
            store
                .get_source_by_slug("nyaa")
                .expect("deleted source by slug"),
            None
        );
        assert_eq!(store.alloc_id("torrents_seq").expect("alloc id 1"), 1);
        assert_eq!(store.alloc_id("torrents_seq").expect("alloc id 2"), 2);

        store
            .save_dht_nodes(&[
                ("1.2.3.4:6881".to_string(), 100),
                ("5.6.7.8:6881".to_string(), 300),
                ("9.10.11.12:6881".to_string(), 200),
            ])
            .expect("save dht nodes");
        let top_nodes = store.load_dht_nodes(2).expect("load top 2 nodes");
        assert_eq!(
            top_nodes,
            vec!["5.6.7.8:6881".to_string(), "9.10.11.12:6881".to_string()]
        );
    }

    #[test]
    fn tantivy_skinny_schema_tokenizers_commit_and_reload() {
        let (store, _dir) = Store::open_temp().expect("open temp store");
        let f = *store.search_fields();
        let schema = store.tantivy_index().schema();
        assert!(schema.get_field_entry(f.magnet_hash).is_stored());
        assert!(schema.get_field_entry(f.file_count).is_fast());
        assert!(!schema.get_field_entry(f.name_words).is_stored());
        assert!(!schema.get_field_entry(f.name_ngrams).is_stored());
        assert!(!schema.get_field_entry(f.body_words).is_stored());
        assert!(!schema.get_field_entry(f.body_ngrams).is_stored());

        {
            let mut writer = store.tantivy_writer().lock().expect("lock tantivy writer");
            writer
                .add_document(doc!(
                    f.id => 42u64,
                    f.magnet_hash => "ab".repeat(20),
                    f.name_words => "Café Ubuntu 24.04 LTS Desktop",
                    f.name_ngrams => "Café Ubuntu 24.04 LTS Desktop",
                    f.body_words => "ubuntu-24.04-desktop-amd64.iso Official release",
                    f.body_ngrams => "ubuntu-24.04-desktop-amd64.iso Official release",
                    f.category_id => 4000u64,
                    f.source_id => 2u64,
                    f.is_dht => 0u64,
                    f.size_in_bytes => 4_000_000_000u64,
                    f.seeders => 120u64,
                    f.file_count => 3u64,
                    f.published_at => 1_714_000_000i64,
                ))
                .expect("add document");
            writer.commit().expect("commit document");
        }

        assert_eq!(store.check_index_health().expect("health after commit"), 1);

        let searcher = store.tantivy_reader().searcher();
        // ASCII folding + lowercase via neo_words ("Café" -> "cafe")
        let words_parser =
            QueryParser::for_index(store.tantivy_index(), vec![f.name_words, f.body_words]);
        let words_query = words_parser.parse_query("cafe").expect("parse words query");
        assert_eq!(searcher.search(&words_query, &Count).expect("count"), 1);

        // Substring trigram match via neo_trigram ("24.04" or "amd")
        let trigram_parser =
            QueryParser::for_index(store.tantivy_index(), vec![f.name_ngrams, f.body_ngrams]);
        let trigram_query = trigram_parser
            .parse_query("24.04")
            .expect("parse trigram query");
        assert_eq!(searcher.search(&trigram_query, &Count).expect("count"), 1);
    }
}
