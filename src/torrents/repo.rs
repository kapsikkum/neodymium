use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};

use chrono::Utc;
use fjall::{Iter, Keyspace, Readable};
use serde::{Deserialize, Serialize};
use tantivy::{TantivyDocument, Term};

use crate::db::models::TorrentEvent;
use crate::db::{
    decode_latest_key, decode_u64, encode_latest_key, encode_u64, DbError, Keyspaces, SearchFields,
    Store, TorrentFile, TorrentRecord,
};
use crate::taxonomy;
use crate::torrents::query::{SearchFilters, SortDir, SortField};
use crate::torrents::search::LatestSortKey;

/// Maximum number of activity events retained per torrent record.
pub const MAX_EVENTS_PER_TORRENT: usize = 50;

pub(crate) const TORRENT_SEQ_KEY: &str = "torrents_seq";
pub(crate) const NON_DHT_COUNT_KEY: &str = "torrents_non_dht_count";
pub(crate) const DHT_COUNT_KEY: &str = "torrents_dht_count";

const VIEW_COALESCE_SECS: i64 = 60;

/// Input payload for inserting or upserting a torrent record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTorrent {
    pub magnet_hash: String,
    pub magnet_url: String,
    pub name: String,
    pub description: Option<String>,
    pub canonical_url: Option<String>,
    pub published_at: i64,
    pub size_in_bytes: u64,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
    pub category_id: u32,
    pub source_id: u64,
    pub is_dht: bool,
    pub files: Vec<TorrentFile>,
}

/// Optional admin patch fields applied via [`admin_update_torrent`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TorrentPatch {
    pub name: Option<String>,
    pub description: Option<String>,
    pub category_id: Option<u32>,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
}

/// Normalize and validate a 40-character hexadecimal v1 BitTorrent info-hash.
pub(crate) fn normalize_info_hash(raw: &str) -> Result<String, DbError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.len() != 40 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DbError::InvalidRecord(format!(
            "invalid magnet_hash {raw:?}: expected 40 hex chars"
        )));
    }
    Ok(trimmed)
}

/// Derive newline-separated file names from a torrent's file list.
pub(crate) fn derive_file_names(files: &[TorrentFile]) -> String {
    files
        .iter()
        .map(|f| f.path.as_str())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Build the skinny Tantivy document corresponding to `record`.
pub(crate) fn build_document(fields: &SearchFields, record: &TorrentRecord) -> TantivyDocument {
    let body = match record.description.as_deref() {
        Some(desc) if !desc.is_empty() && !record.file_names.is_empty() => {
            format!("{desc}\n{}", record.file_names)
        }
        Some(desc) if !desc.is_empty() => desc.to_string(),
        _ => record.file_names.clone(),
    };

    let mut doc = TantivyDocument::new();
    doc.add_u64(fields.id, record.id);
    doc.add_text(fields.magnet_hash, &record.magnet_hash);
    doc.add_text(fields.name_words, &record.name);
    doc.add_text(fields.name_ngrams, &record.name);
    if !body.is_empty() {
        doc.add_text(fields.body_words, &body);
        doc.add_text(fields.body_ngrams, &body);
    }
    doc.add_u64(fields.category_id, u64::from(record.category_id));
    doc.add_u64(fields.source_id, record.source_id);
    doc.add_u64(fields.is_dht, u64::from(record.is_dht));
    doc.add_u64(fields.size_in_bytes, record.size_in_bytes);
    doc.add_u64(fields.seeders, u64::from(record.seeders.unwrap_or(0)));
    doc.add_u64(fields.file_count, record.files.len() as u64);
    doc.add_i64(fields.published_at, record.published_at);
    doc
}

/// Atomically insert or upsert torrents into `fjall` and immediately flush Tantivy.
pub fn index_torrents(
    store: &Store,
    items: Vec<NewTorrent>,
) -> Result<Vec<TorrentRecord>, DbError> {
    index_torrents_with_mode(store, items, true)
}

/// Atomically insert or upsert torrents into `fjall` + `outbox`, leaving Tantivy flush deferred.
pub fn index_torrents_deferred(
    store: &Store,
    items: Vec<NewTorrent>,
) -> Result<Vec<TorrentRecord>, DbError> {
    index_torrents_with_mode(store, items, false)
}

/// Atomically insert or upsert torrents into `fjall` and `outbox`.
///
/// When `immediate_commit` is `true`, calls [`flush_outbox`] before returning so Tantivy reflects
/// the writes immediately. When `false`, leaves entries in `outbox` for the background committer.
pub fn index_torrents_with_mode(
    store: &Store,
    items: Vec<NewTorrent>,
    immediate_commit: bool,
) -> Result<Vec<TorrentRecord>, DbError> {
    if items.is_empty() {
        return Ok(Vec::new());
    }

    let mut normalized_items = Vec::with_capacity(items.len());
    for item in items {
        let hash = normalize_info_hash(&item.magnet_hash)?;
        normalized_items.push((hash, item));
    }

    let _guard = store
        .write_lock()
        .lock()
        .map_err(|_| DbError::LockPoisoned)?;
    let ks = store.keyspaces();
    let mut batch = store.database().batch();
    let now = Utc::now().timestamp();
    let other_cat = taxonomy::other_id();

    let initial_seq = read_meta_u64(&ks.meta, TORRENT_SEQ_KEY)?;
    let mut next_seq = initial_seq;
    let initial_non_dht = read_meta_u64(&ks.meta, NON_DHT_COUNT_KEY)?;
    let initial_dht = read_meta_u64(&ks.meta, DHT_COUNT_KEY)?;
    let mut non_dht_count = initial_non_dht;
    let mut dht_count = initial_dht;

    let mut pending_by_hash: HashMap<String, TorrentRecord> = HashMap::new();
    let mut results = Vec::with_capacity(normalized_items.len());

    for (hash, item) in normalized_items {
        let existing = if let Some(rec) = pending_by_hash.get(&hash) {
            Some(rec.clone())
        } else {
            load_by_hash_raw(ks, &hash)?
        };

        if let Some(mut rec) = existing {
            let mut changes = Vec::new();

            if item.seeders.is_some() {
                if rec.seeders != item.seeders {
                    changes.push(format!("seeders={:?}", item.seeders));
                }
                rec.seeders = item.seeders;
            }
            if item.leechers.is_some() {
                if rec.leechers != item.leechers {
                    changes.push(format!("leechers={:?}", item.leechers));
                }
                rec.leechers = item.leechers;
            }
            if rec.files.is_empty() && !item.files.is_empty() {
                rec.file_names = derive_file_names(&item.files);
                changes.push(format!("files={}", item.files.len()));
                rec.files = item.files;
                if rec.size_in_bytes == 0 && item.size_in_bytes > 0 {
                    rec.size_in_bytes = item.size_in_bytes;
                }
            }
            let incoming_cat = if item.category_id == 0 {
                other_cat
            } else {
                item.category_id
            };
            let should_replace_cat = (rec.category_id == other_cat && incoming_cat != other_cat)
                || (rec.is_dht && !item.is_dht && incoming_cat != other_cat);
            if should_replace_cat && rec.category_id != incoming_cat {
                changes.push(format!("category {}->{}", rec.category_id, incoming_cat));
                rec.category_id = incoming_cat;
            }
            if rec.description.is_none() {
                if let Some(desc) = item.description.filter(|d| !d.trim().is_empty()) {
                    rec.description = Some(desc);
                    changes.push("description".to_string());
                }
            }
            if rec.canonical_url.is_none() {
                if let Some(url) = item.canonical_url.filter(|u| !u.trim().is_empty()) {
                    let trimmed = url.trim().to_string();
                    batch.insert(&ks.url_to_id, trimmed.as_bytes(), encode_u64(rec.id));
                    rec.canonical_url = Some(trimmed);
                    changes.push("canonical_url".to_string());
                }
            }

            let detail = if changes.is_empty() {
                format!("source={} seen", item.source_id)
            } else {
                format!("source={} {}", item.source_id, changes.join(", "))
            };
            push_event(
                &mut rec.event_log,
                TorrentEvent {
                    ts: now,
                    kind: "updated".to_string(),
                    detail,
                },
            );
            rec.updated_at = now;

            tracing::info!(
                torrent_id = rec.id,
                hash = %rec.magnet_hash,
                source_id = item.source_id,
                changes = %changes.join(", "),
                "torrent metadata updated"
            );

            let id_bytes = encode_u64(rec.id);
            batch.insert(&ks.torrents, id_bytes, serde_json::to_vec(&rec)?);
            batch.insert(&ks.outbox, hash.as_bytes(), id_bytes);
            pending_by_hash.insert(hash, rec.clone());
            results.push(rec);
        } else {
            next_seq = next_seq.checked_add(1).ok_or_else(|| {
                DbError::InvalidRecord("sequence overflow for torrents_seq".to_string())
            })?;
            let id = next_seq;
            let published_at = if item.published_at > 0 {
                item.published_at
            } else {
                now
            };
            let category_id = if item.category_id == 0 {
                other_cat
            } else {
                item.category_id
            };
            let canonical_url = item
                .canonical_url
                .map(|u| u.trim().to_string())
                .filter(|u| !u.is_empty());
            let file_names = derive_file_names(&item.files);
            let event_log = vec![TorrentEvent {
                ts: now,
                kind: "discovered".to_string(),
                detail: format!("source={} dht={}", item.source_id, item.is_dht),
            }];

            let rec = TorrentRecord {
                id,
                magnet_hash: hash.clone(),
                magnet_url: item.magnet_url,
                name: item.name,
                description: item.description.filter(|d| !d.trim().is_empty()),
                canonical_url: canonical_url.clone(),
                published_at,
                size_in_bytes: item.size_in_bytes,
                seeders: item.seeders,
                leechers: item.leechers,
                category_id,
                source_id: item.source_id,
                is_dht: item.is_dht,
                files: item.files,
                file_names,
                view_count: 0,
                last_viewed_at: None,
                last_scraped_at: None,
                event_log,
                created_at: now,
                updated_at: now,
            };

            let id_bytes = encode_u64(id);
            batch.insert(&ks.torrents, id_bytes, serde_json::to_vec(&rec)?);
            batch.insert(&ks.hash_to_id, hash.as_bytes(), id_bytes);
            batch.insert(&ks.outbox, hash.as_bytes(), id_bytes);
            if let Some(ref url) = canonical_url {
                batch.insert(&ks.url_to_id, url.as_bytes(), id_bytes);
            }
            let latest_key = encode_latest_key(published_at, id);
            if item.is_dht {
                batch.insert(&ks.latest_dht, latest_key, id_bytes);
                dht_count = dht_count.saturating_add(1);
            } else {
                batch.insert(&ks.latest_non_dht, latest_key, id_bytes);
                non_dht_count = non_dht_count.saturating_add(1);
            }

            tracing::info!(
                torrent_id = rec.id,
                hash = %rec.magnet_hash,
                source_id = rec.source_id,
                is_dht = rec.is_dht,
                name = %rec.name,
                "torrent discovered"
            );

            pending_by_hash.insert(hash, rec.clone());
            results.push(rec);
        }
    }

    if next_seq != initial_seq {
        batch.insert(&ks.meta, TORRENT_SEQ_KEY.as_bytes(), encode_u64(next_seq));
    }
    if non_dht_count != initial_non_dht {
        batch.insert(
            &ks.meta,
            NON_DHT_COUNT_KEY.as_bytes(),
            encode_u64(non_dht_count),
        );
    }
    if dht_count != initial_dht {
        batch.insert(&ks.meta, DHT_COUNT_KEY.as_bytes(), encode_u64(dht_count));
    }

    batch.commit()?;
    store.mark_outbox_dirty();
    if immediate_commit {
        flush_outbox_locked(store)?;
    }

    Ok(results)
}

/// Replay all pending `outbox` entries into Tantivy idempotently and clear committed keys.
///
/// Serialized under `store.write_lock()` so no concurrent write can be lost between reading and
/// clearing `outbox`.
pub fn flush_outbox(store: &Store) -> Result<usize, DbError> {
    let _guard = store
        .write_lock()
        .lock()
        .map_err(|_| DbError::LockPoisoned)?;
    flush_outbox_locked(store)
}

fn flush_outbox_locked(store: &Store) -> Result<usize, DbError> {
    let ks = store.keyspaces();
    let mut pending: Vec<(String, u64)> = Vec::new();
    for guard in ks.outbox.iter() {
        let (raw_hash, raw_id) = guard.into_inner()?;
        let hash = String::from_utf8(raw_hash.to_vec())
            .map_err(|err| DbError::InvalidRecord(format!("non-utf8 outbox hash: {err}")))?;
        let id = decode_u64(&raw_id)
            .ok_or_else(|| DbError::InvalidRecord(format!("invalid outbox id for {hash:?}")))?;
        pending.push((hash, id));
    }

    if pending.is_empty() {
        store.mark_outbox_clean();
        return Ok(0);
    }

    let fields = store.search_fields();
    let mut writer = store
        .tantivy_writer()
        .lock()
        .map_err(|_| DbError::LockPoisoned)?;

    let mut indexed = 0usize;
    for (hash, id) in &pending {
        writer.delete_term(Term::from_field_text(fields.magnet_hash, hash));
        if let Some(rec) = get_torrent(store, *id)? {
            writer.add_document(build_document(fields, &rec))?;
            indexed += 1;
        }
    }

    writer.commit()?;
    drop(writer);
    store.reload_reader()?;

    let mut clear_batch = store.database().batch();
    for (hash, _) in &pending {
        clear_batch.remove(&ks.outbox, hash.as_bytes());
    }
    clear_batch.commit()?;
    store.mark_outbox_clean();

    tracing::debug!(
        outbox_entries = pending.len(),
        indexed,
        "flushed tantivy outbox"
    );
    Ok(indexed)
}

/// Fetch a torrent by numeric ID.
pub fn get_torrent(store: &Store, id: u64) -> Result<Option<TorrentRecord>, DbError> {
    let Some(raw) = store.keyspaces().torrents.get(encode_u64(id))? else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_slice(&raw)?))
}

/// Fetch a torrent by 40-character hex info-hash (case-insensitive).
pub fn get_torrent_by_hash(store: &Store, hash: &str) -> Result<Option<TorrentRecord>, DbError> {
    let Ok(norm) = normalize_info_hash(hash) else {
        return Ok(None);
    };
    load_by_hash_raw(store.keyspaces(), &norm)
}

/// Return the subset of `hashes` (normalized lowercase) that already exist in storage.
pub fn existing_hashes(store: &Store, hashes: &[String]) -> Result<HashSet<String>, DbError> {
    let mut found = HashSet::new();
    let hash_to_id = &store.keyspaces().hash_to_id;
    for raw in hashes {
        let norm = raw.trim().to_ascii_lowercase();
        if norm.len() == 40
            && norm.bytes().all(|b| b.is_ascii_hexdigit())
            && hash_to_id.contains_key(norm.as_bytes())?
        {
            found.insert(norm);
        }
    }
    Ok(found)
}

/// Return the subset of `urls` (trimmed) that already exist in `url_to_id`.
pub fn existing_canonical_urls(store: &Store, urls: &[String]) -> Result<HashSet<String>, DbError> {
    let mut found = HashSet::new();
    let url_to_id = &store.keyspaces().url_to_id;
    for raw in urls {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && url_to_id.contains_key(trimmed.as_bytes())? {
            found.insert(trimmed.to_string());
        }
    }
    Ok(found)
}

/// Record a user view on a torrent, coalescing `"viewed"` events within 60 seconds.
pub fn record_view(store: &Store, id: u64) -> Result<Option<TorrentRecord>, DbError> {
    let _guard = store
        .write_lock()
        .lock()
        .map_err(|_| DbError::LockPoisoned)?;
    let Some(mut rec) = get_torrent(store, id)? else {
        return Ok(None);
    };

    let now = Utc::now().timestamp();
    let should_coalesce = rec
        .last_viewed_at
        .is_some_and(|prev| now.saturating_sub(prev) < VIEW_COALESCE_SECS);
    rec.view_count = rec.view_count.saturating_add(1);
    rec.last_viewed_at = Some(now);

    let detail = format!("view_count={}", rec.view_count);
    if should_coalesce {
        if let Some(last_view) = rec.event_log.iter_mut().rev().find(|e| e.kind == "viewed") {
            last_view.ts = now;
            last_view.detail = detail;
        } else {
            push_event(
                &mut rec.event_log,
                TorrentEvent {
                    ts: now,
                    kind: "viewed".to_string(),
                    detail,
                },
            );
        }
    } else {
        push_event(
            &mut rec.event_log,
            TorrentEvent {
                ts: now,
                kind: "viewed".to_string(),
                detail,
            },
        );
    }

    store
        .keyspaces()
        .torrents
        .insert(encode_u64(rec.id), serde_json::to_vec(&rec)?)?;
    tracing::info!(
        torrent_id = rec.id,
        view_count = rec.view_count,
        coalesced = should_coalesce,
        "torrent viewed"
    );
    Ok(Some(rec))
}

/// Apply swarm or file-list updates from a scrape/refresh run via `outbox` and flush Tantivy.
pub fn apply_scrape_update(
    store: &Store,
    id: u64,
    seeders: Option<u32>,
    leechers: Option<u32>,
    files: Option<Vec<TorrentFile>>,
    detail: &str,
) -> Result<Option<TorrentRecord>, DbError> {
    let _guard = store
        .write_lock()
        .lock()
        .map_err(|_| DbError::LockPoisoned)?;
    let Some(mut rec) = get_torrent(store, id)? else {
        return Ok(None);
    };

    let now = Utc::now().timestamp();
    if seeders.is_some() {
        rec.seeders = seeders;
    }
    if leechers.is_some() {
        rec.leechers = leechers;
    }
    if let Some(new_files) = files {
        if !new_files.is_empty() {
            rec.file_names = derive_file_names(&new_files);
            if rec.size_in_bytes == 0 {
                let total_size: u64 = new_files
                    .iter()
                    .fold(0u64, |acc, f| acc.saturating_add(f.size));
                if total_size > 0 {
                    rec.size_in_bytes = total_size;
                }
            }
            rec.files = new_files;
        }
    }

    rec.last_scraped_at = Some(now);
    rec.updated_at = now;
    push_event(
        &mut rec.event_log,
        TorrentEvent {
            ts: now,
            kind: "refreshed".to_string(),
            detail: detail.to_string(),
        },
    );

    let ks = store.keyspaces();
    let id_bytes = encode_u64(rec.id);
    let mut batch = store.database().batch();
    batch.insert(&ks.torrents, id_bytes, serde_json::to_vec(&rec)?);
    batch.insert(&ks.outbox, rec.magnet_hash.as_bytes(), id_bytes);
    batch.commit()?;
    store.mark_outbox_dirty();
    flush_outbox_locked(store)?;

    tracing::info!(
        torrent_id = rec.id,
        seeders = ?rec.seeders,
        leechers = ?rec.leechers,
        detail = %detail,
        "torrent scrape update applied"
    );
    Ok(Some(rec))
}

/// Batch-apply periodic scrape `(id, seeders, leechers)` updates in one `fjall` batch and one
/// Tantivy commit. Returns the number of modified torrent records.
pub fn apply_scrape_updates_batch(
    store: &Store,
    updates: &[(u64, Option<u32>, Option<u32>)],
) -> Result<usize, DbError> {
    if updates.is_empty() {
        return Ok(0);
    }
    let _guard = store
        .write_lock()
        .lock()
        .map_err(|_| DbError::LockPoisoned)?;
    let ks = store.keyspaces();
    let now = Utc::now().timestamp();
    let mut modified: Vec<TorrentRecord> = Vec::new();
    let mut pending_idx: HashMap<u64, usize> = HashMap::new();

    for &(id, seeders, leechers) in updates {
        let idx = if let Some(&existing) = pending_idx.get(&id) {
            existing
        } else {
            let Some(rec) = get_torrent(store, id)? else {
                continue;
            };
            let idx = modified.len();
            modified.push(rec);
            pending_idx.insert(id, idx);
            idx
        };
        let rec = &mut modified[idx];
        let mut changed = false;
        if let Some(s) = seeders {
            if rec.seeders != Some(s) {
                rec.seeders = Some(s);
                changed = true;
            }
        }
        if let Some(l) = leechers {
            if rec.leechers != Some(l) {
                rec.leechers = Some(l);
                changed = true;
            }
        }
        rec.last_scraped_at = Some(now);
        if changed {
            rec.updated_at = now;
        }
    }

    if modified.is_empty() {
        return Ok(0);
    }

    let mut batch = store.database().batch();
    for rec in &modified {
        let id_bytes = encode_u64(rec.id);
        batch.insert(&ks.torrents, id_bytes, serde_json::to_vec(rec)?);
        batch.insert(&ks.outbox, rec.magnet_hash.as_bytes(), id_bytes);
    }
    batch.commit()?;
    store.mark_outbox_dirty();
    flush_outbox_locked(store)?;

    tracing::debug!(updated = modified.len(), "applied batch scrape updates");
    Ok(modified.len())
}

/// Apply an admin metadata edit via `outbox`, append an `"edited"` audit event, and flush Tantivy.
pub fn admin_update_torrent(
    store: &Store,
    id: u64,
    patch: TorrentPatch,
    actor: &str,
) -> Result<Option<TorrentRecord>, DbError> {
    let _guard = store
        .write_lock()
        .lock()
        .map_err(|_| DbError::LockPoisoned)?;
    let Some(mut rec) = get_torrent(store, id)? else {
        return Ok(None);
    };

    let now = Utc::now().timestamp();
    let mut changes = Vec::new();

    if let Some(name) = patch.name {
        let trimmed = name.trim();
        if !trimmed.is_empty() && rec.name != trimmed {
            rec.name = trimmed.to_string();
            changes.push("name");
        }
    }
    if let Some(desc) = patch.description {
        let normalized = {
            let t = desc.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        };
        if rec.description != normalized {
            rec.description = normalized;
            changes.push("description");
        }
    }
    if let Some(category_id) = patch.category_id {
        if rec.category_id != category_id {
            rec.category_id = category_id;
            changes.push("category_id");
        }
    }
    if let Some(seeders) = patch.seeders {
        if rec.seeders != Some(seeders) {
            rec.seeders = Some(seeders);
            changes.push("seeders");
        }
    }
    if let Some(leechers) = patch.leechers {
        if rec.leechers != Some(leechers) {
            rec.leechers = Some(leechers);
            changes.push("leechers");
        }
    }

    rec.updated_at = now;
    let detail = if changes.is_empty() {
        format!("actor={actor} (no field changes)")
    } else {
        format!("actor={actor} fields={}", changes.join(","))
    };
    push_event(
        &mut rec.event_log,
        TorrentEvent {
            ts: now,
            kind: "edited".to_string(),
            detail: detail.clone(),
        },
    );

    let ks = store.keyspaces();
    let id_bytes = encode_u64(rec.id);
    let mut batch = store.database().batch();
    batch.insert(&ks.torrents, id_bytes, serde_json::to_vec(&rec)?);
    batch.insert(&ks.outbox, rec.magnet_hash.as_bytes(), id_bytes);
    batch.commit()?;
    store.mark_outbox_dirty();
    flush_outbox_locked(store)?;

    tracing::info!(torrent_id = rec.id, detail = %detail, "torrent edited by admin");
    Ok(Some(rec))
}

/// List latest torrents using `latest_non_dht` (and `latest_dht` only when opted in).
pub fn list_latest(
    store: &Store,
    filters: &SearchFilters,
) -> Result<(Vec<TorrentRecord>, usize), DbError> {
    let now = Utc::now().timestamp();
    let (scan_non_dht, scan_dht) = resolve_latest_keyspaces(store, filters)?;
    let ks = store.keyspaces();

    let mut matched = Vec::new();
    let is_default_newest_first =
        matches!(filters.sort, SortField::Relevance | SortField::PublishedAt)
            && filters.dir == SortDir::Desc;
    let is_unfiltered = filters.category_ids.is_empty()
        && filters.source_ids.is_empty()
        && !filters.names_only
        && filters.min_size.is_none()
        && filters.max_size.is_none()
        && filters.min_seeders.is_none()
        && filters.max_seeders.is_none()
        && filters.min_age_secs.is_none()
        && filters.max_age_secs.is_none();
    if (!is_unfiltered || !is_default_newest_first) && store.is_outbox_empty() {
        return crate::torrents::search::list_latest_from_fast_fields(store, filters, now);
    }

    if is_default_newest_first {
        let snapshot = store.database().snapshot();
        let known_total = if is_unfiltered {
            // The counts, latest keys, and records are inserted in one batch.
            let count = |key: &str| {
                decode_meta_u64(snapshot.get(&ks.meta, key.as_bytes())?.as_deref(), key)
            };
            let non_dht = count(NON_DHT_COUNT_KEY)?;
            let dht = if scan_dht { count(DHT_COUNT_KEY)? } else { 0 };
            Some(usize::try_from(non_dht.saturating_add(dht)).unwrap_or(usize::MAX))
        } else {
            None
        };
        if let Some(total) = known_total {
            if filters.limit == 0 || filters.offset >= total {
                return Ok((matched, total));
            }
        }

        let mut total = 0usize;
        let end = filters.offset.saturating_add(filters.limit);
        let ids = merge_latest_ids(
            scan_non_dht.then(|| snapshot.iter(&ks.latest_non_dht)),
            scan_dht.then(|| snapshot.iter(&ks.latest_dht)),
        );
        for id in ids {
            let id = id?;
            if known_total.is_some() && total < filters.offset {
                total += 1;
                continue;
            }
            let Some(raw) = snapshot.get(&ks.torrents, encode_u64(id))? else {
                continue;
            };
            if known_total.is_none() {
                let probe: LatestProbe = serde_json::from_slice(&raw)?;
                if !probe.matches_filters(filters, now) {
                    continue;
                }
                if total >= filters.offset && total < end {
                    matched.push(serde_json::from_slice(&raw)?);
                }
            } else if total >= filters.offset && total < end {
                matched.push(serde_json::from_slice(&raw)?);
            }
            total += 1;
            if known_total.is_some() && total >= end {
                break;
            }
        }
        return Ok((matched, known_total.unwrap_or(total)));
    }

    let snapshot = store.database().snapshot();
    let page_end = filters.offset.saturating_add(filters.limit);
    let desc = filters.dir == SortDir::Desc;
    let mut heap: BinaryHeap<LatestSortKey> = BinaryHeap::new();
    let mut total = 0usize;

    let mut scan_keyspace = |keyspace: &Keyspace| -> Result<(), DbError> {
        for guard in snapshot.iter(keyspace) {
            let id_bytes = guard.value()?;
            let id = decode_u64(&id_bytes).ok_or_else(|| {
                DbError::InvalidRecord("corrupt id bytes in latest index".to_string())
            })?;
            let Some(raw) = snapshot.get(&ks.torrents, encode_u64(id))? else {
                continue;
            };
            let probe: LatestProbe = serde_json::from_slice(&raw)?;
            if !probe.matches_filters(filters, now) {
                continue;
            }
            total += 1;
            if page_end == 0 {
                continue;
            }
            let primary = match filters.sort {
                SortField::Relevance | SortField::PublishedAt => 0,
                SortField::Seeders => u64::from(probe.seeders.unwrap_or(0)),
                SortField::Size => probe.size_in_bytes,
            };
            let sort_key = LatestSortKey::new(primary, probe.published_at, probe.id, desc);
            if heap.len() < page_end {
                heap.push(sort_key);
            } else if let Some(worst) = heap.peek() {
                if sort_key < *worst {
                    heap.pop();
                    heap.push(sort_key);
                }
            }
        }
        Ok(())
    };

    if scan_non_dht {
        scan_keyspace(&ks.latest_non_dht)?;
    }
    if scan_dht {
        scan_keyspace(&ks.latest_dht)?;
    }

    let mut page = Vec::new();
    for entry in heap
        .into_sorted_vec()
        .into_iter()
        .skip(filters.offset)
        .take(filters.limit)
    {
        let id = entry.id();
        if let Some(raw) = snapshot.get(&ks.torrents, encode_u64(id))? {
            page.push(serde_json::from_slice(&raw)?);
        }
    }
    Ok((page, total))
}

/// Lightweight projection used for filtering and ranking in `list_latest` without retaining full
/// torrent payloads (files, descriptions, event logs) in memory.
#[derive(Debug, Deserialize)]
struct LatestProbe {
    id: u64,
    published_at: i64,
    size_in_bytes: u64,
    #[serde(default)]
    seeders: Option<u32>,
    category_id: u32,
    source_id: u64,
    is_dht: bool,
}

impl LatestProbe {
    fn matches_filters(&self, filters: &SearchFilters, now: i64) -> bool {
        let stub = TorrentRecord {
            id: self.id,
            magnet_hash: String::new(),
            magnet_url: String::new(),
            name: String::new(),
            description: None,
            canonical_url: None,
            published_at: self.published_at,
            size_in_bytes: self.size_in_bytes,
            seeders: self.seeders,
            leechers: None,
            category_id: self.category_id,
            source_id: self.source_id,
            is_dht: self.is_dht,
            files: Vec::new(),
            file_names: String::new(),
            view_count: 0,
            last_viewed_at: None,
            last_scraped_at: None,
            event_log: Vec::new(),
            created_at: 0,
            updated_at: 0,
        };
        filters.matches_record(&stub, false, now)
    }
}

/// Lightweight projection returned by [`list_latest_wire`] for the live `/api/v1/meta` wire feed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WireRecord {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub category_id: u32,
    #[serde(default)]
    pub source_id: u64,
    #[serde(default)]
    pub is_dht: bool,
    #[serde(default)]
    pub size_in_bytes: u64,
    #[serde(default)]
    pub seeders: Option<u32>,
    #[serde(default)]
    pub leechers: Option<u32>,
    #[serde(default)]
    pub published_at: i64,
}

/// Load up to `limit` newest torrent wire summaries without deserializing full records.
pub fn list_latest_wire(
    store: &Store,
    include_dht: bool,
    limit: usize,
) -> Result<Vec<WireRecord>, DbError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let ks = store.keyspaces();
    let snapshot = store.database().snapshot();
    let mut out: Vec<WireRecord> = Vec::with_capacity(if include_dht { limit * 2 } else { limit });

    let mut take_from = |keyspace: &Keyspace| -> Result<(), DbError> {
        let mut taken = 0usize;
        for guard in snapshot.iter(keyspace) {
            if taken >= limit {
                break;
            }
            let id_bytes = guard.value()?;
            let id = decode_u64(&id_bytes).ok_or_else(|| {
                DbError::InvalidRecord("corrupt id bytes in latest index".to_string())
            })?;
            let Some(raw) = snapshot.get(&ks.torrents, encode_u64(id))? else {
                continue;
            };
            out.push(serde_json::from_slice(&raw)?);
            taken += 1;
        }
        Ok(())
    };

    take_from(&ks.latest_non_dht)?;
    if include_dht {
        take_from(&ks.latest_dht)?;
    }

    out.sort_by(|a, b| {
        b.published_at
            .cmp(&a.published_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    out.truncate(limit);
    Ok(out)
}

/// Category counts for a Fresh feed window, ignoring category selection and pagination.
///
/// `categories` maps taxonomy IDs to counts and includes both child IDs and their rolled-up
/// parent IDs. Serializes with string keys (`"5000"`), as JSON object keys require.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FreshCounts {
    pub total: u64,
    pub categories: BTreeMap<u32, u64>,
}

/// One page of Fresh feed results plus the window-wide counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreshResult {
    pub items: Vec<TorrentRecord>,
    pub total: usize,
    pub counts: FreshCounts,
}

/// Lightweight projection used for counting, avoiding full payload retention per window record.
#[derive(Debug, Deserialize)]
struct FreshProbe {
    published_at: i64,
    category_id: u32,
}

/// List newest-first local torrents published within the rolling window `[now - window_secs, now]`.
///
/// A merged range scan counts every in-window record and only materializes full records for the
/// requested page. When `include_dht` is false the DHT keyspace is not scanned and DHT records
/// are excluded from counts and items. `category_ids` filters items, not counts: selecting a
/// parent includes its children, but selecting a child does not include parent-only records.
pub fn list_fresh(
    store: &Store,
    window_secs: i64,
    category_ids: &[u32],
    include_dht: bool,
    limit: usize,
    offset: usize,
    now: i64,
) -> Result<FreshResult, DbError> {
    if store.is_outbox_empty() {
        return crate::torrents::search::list_fresh_from_fast_fields(
            store,
            window_secs,
            category_ids,
            include_dht,
            limit,
            offset,
            now,
        );
    }

    let cutoff = now.saturating_sub(window_secs.max(0));
    let selected: HashSet<u32> = category_ids.iter().copied().collect();
    let page_end = offset.saturating_add(limit);
    let ks = store.keyspaces();

    let snapshot = store.database().snapshot();
    let first = encode_latest_key(now, 0);
    let last = encode_latest_key(cutoff, u64::MAX);
    let ids = merge_latest_ids(
        Some(snapshot.range(&ks.latest_non_dht, first..=last)),
        include_dht.then(|| snapshot.range(&ks.latest_dht, first..=last)),
    );

    let mut counts = FreshCounts::default();
    let mut items = Vec::new();
    let mut total = 0usize;

    for id in ids {
        let Some(raw) = snapshot.get(&ks.torrents, encode_u64(id?))? else {
            continue;
        };
        let probe: FreshProbe = serde_json::from_slice(&raw)?;
        if !(cutoff..=now).contains(&probe.published_at) {
            continue;
        }

        counts.total += 1;
        let parent = taxonomy::by_id(probe.category_id).and_then(|cat| cat.parent_id);
        for category in std::iter::once(probe.category_id).chain(parent) {
            *counts.categories.entry(category).or_default() += 1;
        }

        if selected.is_empty()
            || selected.contains(&probe.category_id)
            || parent.is_some_and(|id| selected.contains(&id))
        {
            if total >= offset && total < page_end {
                items.push(serde_json::from_slice(&raw)?);
            }
            total += 1;
        }
    }

    Ok(FreshResult {
        items,
        total,
        counts,
    })
}

fn merge_latest_ids(
    non_dht: Option<Iter>,
    dht: Option<Iter>,
) -> impl Iterator<Item = Result<u64, DbError>> {
    let read_key = |guard: fjall::Guard| -> Result<_, DbError> {
        let key = guard.key()?;
        let (published_at, id) = decode_latest_key(&key).ok_or_else(|| {
            DbError::InvalidRecord("corrupt key bytes in latest index".to_string())
        })?;
        Ok((Reverse(published_at), id))
    };
    let mut non_dht = non_dht.into_iter().flatten().map(read_key).peekable();
    let mut dht = dht.into_iter().flatten().map(read_key).peekable();
    std::iter::from_fn(move || {
        let next = match (non_dht.peek(), dht.peek()) {
            (None, None) => None,
            (Some(Ok(local)), Some(Ok(remote))) if remote < local => dht.next(),
            (_, Some(Err(_))) | (None, Some(_)) => dht.next(),
            (Some(_), _) => non_dht.next(),
        };
        next.map(|key| key.map(|(_, id)| id))
    })
}

/// Return `(non_dht_count, dht_count)` from `meta`.
pub fn count_torrents(store: &Store) -> Result<(u64, u64), DbError> {
    let meta = &store.keyspaces().meta;
    Ok((
        read_meta_u64(meta, NON_DHT_COUNT_KEY)?,
        read_meta_u64(meta, DHT_COUNT_KEY)?,
    ))
}

/// Clear Tantivy, re-index every torrent record stored in `fjall`, and clear `outbox`.
pub fn rebuild_tantivy_index(store: &Store) -> Result<u64, DbError> {
    let _guard = store
        .write_lock()
        .lock()
        .map_err(|_| DbError::LockPoisoned)?;
    let mut writer = store
        .tantivy_writer()
        .lock()
        .map_err(|_| DbError::LockPoisoned)?;
    writer.delete_all_documents()?;

    let ks = store.keyspaces();
    let fields = store.search_fields();
    let mut indexed = 0u64;
    for guard in ks.torrents.iter() {
        let val = guard.value()?;
        let rec: TorrentRecord = serde_json::from_slice(&val)?;
        writer.add_document(build_document(fields, &rec))?;
        indexed = indexed.saturating_add(1);
    }

    writer.commit()?;
    drop(writer);
    store.reload_reader()?;

    let mut clear_batch = store.database().batch();
    for guard in ks.outbox.iter() {
        let key = guard.key()?;
        clear_batch.remove(&ks.outbox, key);
    }
    if !clear_batch.is_empty() {
        clear_batch.commit()?;
    }
    store.mark_outbox_clean();

    tracing::info!(indexed, "rebuilt tantivy index");
    Ok(indexed)
}

fn resolve_latest_keyspaces(
    store: &Store,
    filters: &SearchFilters,
) -> Result<(bool, bool), DbError> {
    if filters.source_ids.is_empty() {
        return Ok((true, filters.include_dht));
    }
    let dht_id = store.dht_source_id_cached()?;
    let includes_dht_source = dht_id.is_some_and(|id| filters.source_ids.contains(&id));
    let includes_non_dht_source = filters.source_ids.iter().any(|id| Some(*id) != dht_id);
    Ok((includes_non_dht_source, includes_dht_source))
}

fn load_by_hash_raw(
    ks: &Keyspaces,
    normalized_hash: &str,
) -> Result<Option<TorrentRecord>, DbError> {
    let Some(id_bytes) = ks.hash_to_id.get(normalized_hash.as_bytes())? else {
        return Ok(None);
    };
    let id = decode_u64(&id_bytes).ok_or_else(|| {
        DbError::InvalidRecord(format!("invalid id bytes for hash {normalized_hash:?}"))
    })?;
    let Some(raw) = ks.torrents.get(encode_u64(id))? else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_slice(&raw)?))
}

fn push_event(events: &mut Vec<TorrentEvent>, event: TorrentEvent) {
    events.push(event);
    if events.len() > MAX_EVENTS_PER_TORRENT {
        let excess = events.len() - MAX_EVENTS_PER_TORRENT;
        events.drain(..excess);
    }
}

pub(crate) fn read_meta_u64(meta: &Keyspace, key: &str) -> Result<u64, DbError> {
    decode_meta_u64(meta.get(key.as_bytes())?.as_deref(), key)
}

fn decode_meta_u64(raw: Option<&[u8]>, key: &str) -> Result<u64, DbError> {
    match raw {
        Some(raw) => decode_u64(raw)
            .ok_or_else(|| DbError::InvalidRecord(format!("invalid u64 for meta key {key:?}"))),
        None => Ok(0),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::sync::watch;

    use super::*;
    use crate::torrents::committer::spawn_outbox_committer;
    use crate::torrents::search::search_torrents;
    use crate::torrents::ParsedQuery;

    fn sample_hash(n: u8) -> String {
        format!("{n:02x}").repeat(20)
    }

    fn make_new(hash: String, name: &str, source_id: u64, is_dht: bool) -> NewTorrent {
        NewTorrent {
            magnet_url: format!("magnet:?xt=urn:btih:{hash}"),
            magnet_hash: hash,
            name: name.to_string(),
            description: None,
            canonical_url: None,
            published_at: 1_700_000_000,
            size_in_bytes: 1_000,
            seeders: None,
            leechers: None,
            category_id: taxonomy::other_id(),
            source_id,
            is_dht,
            files: Vec::new(),
        }
    }

    #[test]
    fn upsert_preserves_swarm_upgrades_dht_category_and_keeps_files() {
        let (store, _dir) = Store::open_temp().expect("open temp store");
        let hash = sample_hash(0xab);

        let mut first = make_new(hash.clone(), "Show S01E01", 1, true);
        first.category_id = 5000;
        first.seeders = Some(42);
        first.leechers = Some(7);
        first.files = vec![TorrentFile {
            path: "Show/S01E01.mkv".to_string(),
            size: 1_000,
        }];
        let inserted = index_torrents(&store, vec![first]).expect("insert dht");
        assert_eq!(inserted.len(), 1);
        let id = inserted[0].id;
        assert_eq!(count_torrents(&store).expect("counts"), (0, 1));

        let mut second = make_new(hash.clone(), "Show S01E01", 2, false);
        second.category_id = 5040;
        second.canonical_url = Some("https://example.test/t/1".to_string());
        second.seeders = None;
        second.leechers = None;
        second.files = Vec::new();
        let updated = index_torrents(&store, vec![second]).expect("upsert site");
        assert_eq!(updated[0].id, id);
        assert_eq!(updated[0].seeders, Some(42));
        assert_eq!(updated[0].leechers, Some(7));
        assert_eq!(updated[0].category_id, 5040);
        assert_eq!(updated[0].files.len(), 1);
        assert_eq!(updated[0].file_names, "Show/S01E01.mkv");
        assert_eq!(count_torrents(&store).expect("counts unchanged"), (0, 1));
        assert!(store.keyspaces().outbox.is_empty().expect("outbox flushed"));

        let hashes = existing_hashes(&store, &[hash.to_uppercase(), sample_hash(0xff)])
            .expect("existing hashes");
        assert!(hashes.contains(&hash));
        assert_eq!(hashes.len(), 1);

        let urls = existing_canonical_urls(
            &store,
            &[
                "https://example.test/t/1".to_string(),
                "https://example.test/missing".to_string(),
            ],
        )
        .expect("existing urls");
        assert_eq!(urls.len(), 1);
        assert!(urls.contains("https://example.test/t/1"));
    }

    #[test]
    fn deferred_write_outbox_flush_is_idempotent_and_sets_file_count() {
        let (store, _dir) = Store::open_temp().expect("open temp store");
        let hash = sample_hash(0x77);
        let mut item = make_new(hash.clone(), "Deferred Pack Alpha", 1, true);
        item.files = vec![
            TorrentFile {
                path: "a.mkv".to_string(),
                size: 100,
            },
            TorrentFile {
                path: "b.srt".to_string(),
                size: 20,
            },
        ];

        let saved = index_torrents_deferred(&store, vec![item.clone()]).expect("deferred insert");
        assert_eq!(saved.len(), 1);
        assert_eq!(store.keyspaces().outbox.len().expect("outbox len"), 1);

        // Not visible in Tantivy yet until outbox flushes.
        let before = search_torrents(
            &store,
            &ParsedQuery::parse("Deferred Pack Alpha"),
            &SearchFilters::default(),
        )
        .expect("search before flush");
        assert_eq!(before.total, 0);

        // Flush replays outbox into Tantivy and empties outbox.
        assert_eq!(flush_outbox(&store).expect("first flush"), 1);
        assert!(store.keyspaces().outbox.is_empty().expect("outbox empty"));
        assert_eq!(store.check_index_health().expect("num_docs"), 1);

        let after = search_torrents(
            &store,
            &ParsedQuery::parse("Deferred Pack Alpha"),
            &SearchFilters::default(),
        )
        .expect("search after flush");
        assert_eq!(after.total, 1);

        // Verify file_count fast field matches 2.
        let searcher = store.tantivy_reader().searcher();
        let seg = searcher.segment_reader(0);
        let col = seg
            .fast_fields()
            .u64("file_count")
            .expect("file_count fast field");
        assert_eq!(col.first(0), Some(2));

        // Re-running flush_outbox is a no-op.
        assert_eq!(flush_outbox(&store).expect("second flush"), 0);

        // Re-queuing and flushing the same hash leaves zero duplicate Tantivy docs.
        index_torrents_deferred(&store, vec![item]).expect("deferred upsert");
        assert_eq!(flush_outbox(&store).expect("replay flush"), 1);
        assert_eq!(store.check_index_health().expect("no duplicates"), 1);
        assert!(store.keyspaces().outbox.is_empty().expect("outbox cleared"));
    }

    #[tokio::test]
    async fn outbox_committer_recovers_startup_and_handles_flush_now_and_shutdown() {
        let (store, _dir) = Store::open_temp().expect("open temp store");
        let h1 = sample_hash(0x81);
        let h2 = sample_hash(0x82);

        // Seed outbox before starting committer (simulates crash recovery).
        index_torrents_deferred(&store, vec![make_new(h1, "Recovered Item", 1, true)])
            .expect("seed deferred");
        assert_eq!(store.check_index_health().expect("not indexed yet"), 0);

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handle =
            spawn_outbox_committer(store.clone(), Duration::from_secs(60), 10, shutdown_rx);

        // Wait briefly for startup replay by calling flush_now (runs after startup replay).
        let _ = handle.flush_now().await.expect("flush_now after startup");
        assert_eq!(store.check_index_health().expect("recovered doc"), 1);
        assert!(store.keyspaces().outbox.is_empty().expect("outbox empty"));

        // Deferred write flushed cleanly via shutdown signal.
        index_torrents_deferred(&store, vec![make_new(h2, "Shutdown Flushed", 1, true)])
            .expect("seed second deferred");
        shutdown_tx.send(true).expect("signal shutdown");
        handle.wait_stopped().await;
        assert_eq!(store.check_index_health().expect("flushed on shutdown"), 2);
        assert!(store.keyspaces().outbox.is_empty().expect("outbox empty"));
    }

    #[test]
    fn dht_excluded_from_latest_by_default_but_searchable_by_text_and_files() {
        let (store, _dir) = Store::open_temp().expect("open temp store");

        let mut dht = make_new(sample_hash(0x01), "DHT Release Alpha", 1, true);
        dht.published_at = 1_700_000_200;
        dht.files = vec![TorrentFile {
            path: "extras/hidden_needle_file.mkv".to_string(),
            size: 500,
        }];

        let mut site = make_new(sample_hash(0x02), "Site Release Beta", 2, false);
        site.published_at = 1_700_000_100;

        index_torrents(&store, vec![dht, site]).expect("index both");

        let (latest_default, total_default) =
            list_latest(&store, &SearchFilters::default()).expect("latest default");
        assert_eq!(total_default, 1);
        assert_eq!(latest_default[0].name, "Site Release Beta");

        let with_dht = SearchFilters {
            include_dht: true,
            ..SearchFilters::default()
        };
        let (latest_all, total_all) = list_latest(&store, &with_dht).expect("latest with dht");
        assert_eq!(total_all, 2);
        assert_eq!(latest_all[0].name, "DHT Release Alpha");

        let found = search_torrents(
            &store,
            &ParsedQuery::parse("hidden_needle_file"),
            &SearchFilters::default(),
        )
        .expect("search dht filename");
        assert_eq!(found.total, 1);
        assert_eq!(found.items[0].name, "DHT Release Alpha");

        let names_only = SearchFilters {
            names_only: true,
            ..SearchFilters::default()
        };
        let missed = search_torrents(
            &store,
            &ParsedQuery::parse("hidden_needle_file"),
            &names_only,
        )
        .expect("search names only");
        assert_eq!(missed.total, 0);
    }

    #[test]
    fn latest_newest_pages_merge_dht_and_local_with_id_ties() {
        let (store, _dir) = Store::open_temp().expect("open temp store");
        let item = |n, ts, is_dht| {
            let mut item = make_new(
                sample_hash(n),
                "Latest item",
                if is_dht { 1 } else { 2 },
                is_dht,
            );
            item.published_at = ts;
            item
        };
        let records = index_torrents_deferred(
            &store,
            vec![
                item(1, 200, true),
                item(2, 300, false),
                item(3, 200, false),
                item(4, 100, true),
            ],
        )
        .expect("insert latest records");

        for sort in [SortField::Relevance, SortField::PublishedAt] {
            for (offset, expected) in [
                (0, vec![records[1].id, records[0].id]),
                (2, vec![records[2].id, records[3].id]),
                (4, vec![]),
            ] {
                let filters = SearchFilters {
                    include_dht: true,
                    sort,
                    limit: 2,
                    offset,
                    ..SearchFilters::default()
                };
                let (page, total) = list_latest(&store, &filters).expect("list latest page");
                assert_eq!(total, 4);
                assert_eq!(page.iter().map(|rec| rec.id).collect::<Vec<_>>(), expected);
            }
        }
    }

    #[test]
    fn latest_newest_totals_honor_facets_and_explicit_dht_source() {
        let (store, _dir) = Store::open_temp().expect("open temp store");
        let mut newest = make_new(sample_hash(1), "Newest DHT", 1, true);
        newest.published_at += 2;
        newest.seeders = Some(5);
        let mut middle = make_new(sample_hash(2), "Middle local", 2, false);
        middle.published_at += 1;
        let mut oldest = make_new(sample_hash(3), "Oldest local", 2, false);
        oldest.seeders = Some(5);
        let records = index_torrents_deferred(&store, vec![newest, middle, oldest])
            .expect("insert latest records");

        let filters = SearchFilters {
            include_dht: true,
            limit: 1,
            offset: 1,
            ..SearchFilters::default()
        };
        let (page, total) = list_latest(&store, &filters).expect("unfiltered page");
        assert_eq!(total, 3);
        assert_eq!(page, vec![records[1].clone()]);

        let mut filtered = SearchFilters {
            min_seeders: Some(1),
            ..filters
        };
        let (page, total) = list_latest(&store, &filtered).expect("filtered page");
        assert_eq!(total, 2);
        assert_eq!(page, vec![records[2].clone()]);
        filtered.offset = 0;
        let (page, total) = list_latest(&store, &filtered).expect("first filtered page");
        assert_eq!(total, 2);
        assert_eq!(page, vec![records[0].clone()]);

        let dht_source = SearchFilters {
            source_ids: vec![1],
            ..SearchFilters::default()
        };
        let (page, total) = list_latest(&store, &dht_source).expect("explicit DHT source");
        assert_eq!(total, 1);
        assert_eq!(page, vec![records[0].clone()]);
    }

    #[test]
    fn record_view_coalesces_events_and_scrape_and_admin_updates_sync_tantivy() {
        let (store, _dir) = Store::open_temp().expect("open temp store");
        let rec = index_torrents(
            &store,
            vec![make_new(sample_hash(0x10), "Old Name", 2, false)],
        )
        .expect("insert")[0]
            .clone();

        let v1 = record_view(&store, rec.id)
            .expect("view 1")
            .expect("exists");
        let v2 = record_view(&store, rec.id)
            .expect("view 2")
            .expect("exists");
        assert_eq!(v1.view_count, 1);
        assert_eq!(v2.view_count, 2);
        let view_events = v2.event_log.iter().filter(|e| e.kind == "viewed").count();
        assert_eq!(view_events, 1);

        let scraped = apply_scrape_update(
            &store,
            rec.id,
            Some(99),
            Some(12),
            Some(vec![TorrentFile {
                path: "bonus/scraped_clip.mp4".to_string(),
                size: 2_048,
            }]),
            "tracker refresh",
        )
        .expect("scrape update")
        .expect("exists");
        assert_eq!(scraped.seeders, Some(99));
        assert_eq!(scraped.leechers, Some(12));
        assert_eq!(scraped.size_in_bytes, 1_000);
        assert!(scraped.last_scraped_at.is_some());
        assert!(scraped.event_log.iter().any(|e| e.kind == "refreshed"));
        assert!(store.keyspaces().outbox.is_empty().expect("outbox flushed"));

        let file_hit = search_torrents(
            &store,
            &ParsedQuery::parse("scraped_clip"),
            &SearchFilters::default(),
        )
        .expect("search scraped file");
        assert_eq!(file_hit.total, 1);

        let edited = admin_update_torrent(
            &store,
            rec.id,
            TorrentPatch {
                name: Some("Renamed Masterpiece".to_string()),
                description: Some("Restored director cut".to_string()),
                category_id: Some(2045),
                seeders: Some(120),
                leechers: Some(5),
            },
            "admin",
        )
        .expect("admin update")
        .expect("exists");
        assert_eq!(edited.name, "Renamed Masterpiece");
        assert_eq!(edited.category_id, 2045);
        assert!(edited
            .event_log
            .iter()
            .any(|e| e.kind == "edited" && e.detail.contains("actor=admin")));
        assert!(store.keyspaces().outbox.is_empty().expect("outbox flushed"));

        let old_hit = search_torrents(
            &store,
            &ParsedQuery::parse("\"Old Name\""),
            &SearchFilters::default(),
        )
        .expect("search old name");
        assert_eq!(old_hit.total, 0);

        let new_hit = search_torrents(
            &store,
            &ParsedQuery::parse("\"Renamed Masterpiece\""),
            &SearchFilters::default(),
        )
        .expect("search new name");
        assert_eq!(new_hit.total, 1);
    }

    #[test]
    fn fresh_counts_ignore_category_and_paging_but_honor_window_and_dht() {
        let (store, _dir) = Store::open_temp().expect("open temp store");
        let now = 1_900_000_000i64;

        let item = |n: u8, cat: u32, ago: i64, is_dht: bool| {
            let mut t = make_new(sample_hash(n), &format!("Fresh {n}"), 2, is_dht);
            t.category_id = cat;
            t.published_at = now - ago;
            t
        };
        // DHT newest, then local items; E outside 24h, F in the future.
        let items = vec![
            item(0x61, 5040, 0, true),       // G: DHT TV/HD, inclusive upper bound
            item(0x62, 5040, 100, false),    // A: TV/HD, 100s ago
            item(0x63, 2040, 100, true),     // H: DHT Movies/HD, ties A but has a higher ID
            item(0x64, 5045, 200, false),    // B: TV/UHD, 200s ago
            item(0x65, 5000, 7_200, false),  // C: TV parent-tagged, 2h ago
            item(0x66, 2045, 86_400, false), // D: Movies/UHD, inclusive lower bound
            item(0x67, 5040, 90_000, false), // E: TV/HD, 25h ago
            item(0x68, 5040, -100, false),   // F: TV/HD, future
        ];
        index_torrents(&store, items).expect("seed fresh items");

        // 24h, category=TV (5000), no DHT, first page of 2: newest-first local TV items.
        let page1 = list_fresh(&store, 86_400, &[5000], false, 2, 0, now).expect("fresh page 1");
        assert_eq!(page1.total, 3);
        assert_eq!(
            page1
                .items
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Fresh 98", "Fresh 100"]
        );
        // Counts ignore category + paging; DHT excluded; E/F excluded by window.
        assert_eq!(page1.counts.total, 4);
        assert_eq!(page1.counts.categories.get(&5040), Some(&1));
        assert_eq!(page1.counts.categories.get(&5045), Some(&1));
        assert_eq!(page1.counts.categories.get(&5000), Some(&3)); // A + B rolled up + C own
        assert_eq!(page1.counts.categories.get(&2045), Some(&1));
        assert_eq!(page1.counts.categories.get(&2000), Some(&1));

        // Second page: same counts, next item.
        let page2 = list_fresh(&store, 86_400, &[5000], false, 2, 2, now).expect("fresh page 2");
        assert_eq!(page2.total, 3);
        assert_eq!(
            page2
                .items
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Fresh 101"]
        );
        assert_eq!(page2.counts, page1.counts);

        // Child filter excludes parent-only and sibling records, matching its badge count.
        let child = list_fresh(&store, 86_400, &[5040], false, 10, 0, now).expect("fresh child");
        assert_eq!(child.total as u64, child.counts.categories[&5040]);
        assert_eq!(child.items.len(), 1);
        assert_eq!(child.items[0].name, "Fresh 98");
        assert_eq!(child.counts, page1.counts);

        // 1h window drops the 2h/24h items from items and counts alike.
        let hour = list_fresh(&store, 3_600, &[], false, 10, 0, now).expect("fresh 1h");
        assert_eq!(hour.total, 2);
        assert_eq!(hour.counts.total, 2);
        assert_eq!(hour.counts.categories.get(&5000), Some(&2));

        // include_dht=true merges DHT newest-first and adds them to counts.
        let with_dht = list_fresh(&store, 86_400, &[], true, 10, 0, now).expect("fresh with dht");
        assert_eq!(with_dht.total, 6);
        assert_eq!(
            with_dht
                .items
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            vec![
                "Fresh 97",
                "Fresh 98",
                "Fresh 99",
                "Fresh 100",
                "Fresh 101",
                "Fresh 102"
            ]
        );
        assert_eq!(with_dht.counts.total, 6);
        assert_eq!(with_dht.counts.categories.get(&5040), Some(&2)); // G + A
        assert_eq!(with_dht.counts.categories.get(&5000), Some(&4)); // G + A + B + C
        assert_eq!(with_dht.counts.categories.get(&2000), Some(&2)); // H + D

        // 7d window admits the 25h item (still not the future one).
        let week = list_fresh(&store, 604_800, &[], false, 10, 0, now).expect("fresh 7d");
        assert_eq!(week.total, 5);
        assert_eq!(week.counts.total, 5);
        assert_eq!(week.counts.categories.get(&5040), Some(&2)); // A + E
    }

    #[test]
    fn rejects_invalid_info_hash_and_caps_event_log() {
        let (store, _dir) = Store::open_temp().expect("open temp store");
        let err = index_torrents(
            &store,
            vec![make_new("not-a-hash".to_string(), "Bad", 2, false)],
        )
        .expect_err("invalid hash should fail");
        assert!(err.to_string().contains("invalid magnet_hash"));

        let hash = sample_hash(0x55);
        let mut rec_id = 0;
        for i in 0..60u32 {
            let mut item = make_new(hash.clone(), "Busy Torrent", 2, false);
            item.seeders = Some(i);
            let saved = index_torrents(&store, vec![item]).expect("upsert");
            rec_id = saved[0].id;
        }
        let final_rec = get_torrent(&store, rec_id).expect("get").expect("exists");
        assert_eq!(final_rec.event_log.len(), MAX_EVENTS_PER_TORRENT);
    }

    #[test]
    fn list_latest_non_default_sorts_rank_with_bounded_heap_and_tie_breakers() {
        let (store, _dir) = Store::open_temp().expect("open temp store");
        let make = |n: u8, ts: i64, size: u64, seeders: Option<u32>, is_dht: bool| {
            let mut item = make_new(
                sample_hash(n),
                &format!("Item {n}"),
                if is_dht { 1 } else { 2 },
                is_dht,
            );
            item.published_at = ts;
            item.size_in_bytes = size;
            item.seeders = seeders;
            item
        };
        let recs = index_torrents_deferred(
            &store,
            vec![
                make(1, 200, 500, Some(10), false),
                make(2, 200, 500, Some(10), false),
                make(3, 300, 900, Some(50), true),
                make(4, 100, 100, None, false),
                make(5, 250, 700, Some(30), false),
            ],
        )
        .expect("insert items");

        // Size Desc including DHT: id3 (900), id5 (700), id1 (500, lower id first on desc tie), id2 (500), id4 (100).
        let (page, total) = list_latest(
            &store,
            &SearchFilters {
                include_dht: true,
                sort: SortField::Size,
                dir: SortDir::Desc,
                offset: 1,
                limit: 2,
                ..SearchFilters::default()
            },
        )
        .expect("size desc");
        assert_eq!(total, 5);
        assert_eq!(
            page.iter().map(|r| r.id).collect::<Vec<_>>(),
            vec![recs[4].id, recs[0].id]
        );

        // Seeders Asc excluding DHT: id4 (0), id2 (10, higher id first on asc tie), id1 (10), id5 (30).
        let (page, total) = list_latest(
            &store,
            &SearchFilters {
                include_dht: false,
                sort: SortField::Seeders,
                dir: SortDir::Asc,
                offset: 0,
                limit: 3,
                ..SearchFilters::default()
            },
        )
        .expect("seeders asc");
        assert_eq!(total, 4);
        assert_eq!(
            page.iter().map(|r| r.id).collect::<Vec<_>>(),
            vec![recs[3].id, recs[1].id, recs[0].id]
        );

        // Limit 0 still counts exact total matches.
        let (page, total) = list_latest(
            &store,
            &SearchFilters {
                include_dht: true,
                sort: SortField::PublishedAt,
                dir: SortDir::Asc,
                min_seeders: Some(10),
                offset: 0,
                limit: 0,
                ..SearchFilters::default()
            },
        )
        .expect("limit zero");
        assert!(page.is_empty());
        assert_eq!(total, 4);
    }
}
