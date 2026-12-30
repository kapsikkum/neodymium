use std::collections::HashMap;

use axum::extract::{Path, RawQuery, State};
use axum::http::HeaderMap;
use axum::Json;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;

use crate::auth::{self, ApiScope};
use crate::db::TorrentRecord;
use crate::taxonomy;
use crate::torrents::{self, ParsedQuery, SearchFilters, SortDir, SortField};
use crate::web::error::ApiError;
use crate::web::middleware::{extract_api_key, extract_session, parse_lowercase_query};
use crate::web::state::AppState;

const JSON_API_LIMIT: usize = 50;

/// Magnetissimo-compatible JSON torrent item.
#[derive(Debug, Serialize)]
pub struct MagnetissimoTorrent {
    pub id: u64,
    pub name: String,
    pub description: Option<String>,
    pub canonical_url: Option<String>,
    pub published_at: String,
    pub seeders: u32,
    pub leechers: u32,
    pub size_in_bytes: u64,
    pub magnet_hash: String,
    pub magnet_url: String,
    pub category: &'static str,
    pub category_id: u32,
    pub source: String,
}

/// Magnetissimo-compatible JSON envelope `{"data": [...]}`.
#[derive(Debug, Serialize)]
pub struct MagnetissimoResponse {
    pub data: Vec<MagnetissimoTorrent>,
}

/// `GET /api/latest` — 50 most recent non-DHT torrents in Magnetissimo JSON format.
pub async fn get_latest(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
) -> Result<Json<MagnetissimoResponse>, ApiError> {
    enforce_json_api_auth(&state, &headers, raw_query.as_deref()).await?;

    let filters = SearchFilters {
        include_dht: false,
        sort: SortField::PublishedAt,
        dir: SortDir::Desc,
        limit: JSON_API_LIMIT,
        offset: 0,
        ..Default::default()
    };

    let (records, sources) = state
        .store
        .blocking(move |s| {
            let (items, _) = torrents::list_latest(&s, &filters)?;
            let sources = load_source_name_map(&s)?;
            Ok((items, sources))
        })
        .await?;

    Ok(Json(MagnetissimoResponse {
        data: records
            .into_iter()
            .map(|rec| to_magnetissimo(rec, &sources))
            .collect(),
    }))
}

/// `GET /api/search/{term}` — live search + top 50 ranked matches in Magnetissimo JSON format.
pub async fn get_search(
    State(state): State<AppState>,
    Path(term): Path<String>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
) -> Result<Json<MagnetissimoResponse>, ApiError> {
    enforce_json_api_auth(&state, &headers, raw_query.as_deref()).await?;

    let trimmed = term.trim().to_string();
    if trimmed.is_empty() {
        return Ok(Json(MagnetissimoResponse { data: Vec::new() }));
    }

    let parsed = ParsedQuery::plain(&trimmed);
    let _ = state.search.await_search(&parsed).await;

    let filters = SearchFilters {
        limit: JSON_API_LIMIT,
        offset: 0,
        ..Default::default()
    };

    let (records, sources) = state
        .store
        .blocking(move |s| {
            let res = torrents::search_torrents(&s, &parsed, &filters)?;
            let sources = load_source_name_map(&s)?;
            Ok((res.items, sources))
        })
        .await?;

    Ok(Json(MagnetissimoResponse {
        data: records
            .into_iter()
            .map(|rec| to_magnetissimo(rec, &sources))
            .collect(),
    }))
}

async fn enforce_json_api_auth(
    state: &AppState,
    headers: &HeaderMap,
    raw_query: Option<&str>,
) -> Result<(), ApiError> {
    let require_key = state
        .store
        .blocking(|s| Ok(s.get_app_setting("require_json_api_key")?.as_deref() != Some("false")))
        .await?;

    if !require_key {
        return Ok(());
    }

    let params = parse_lowercase_query(raw_query);
    if let Some(raw_key) = extract_api_key(headers, &params) {
        let verified = state
            .store
            .blocking(move |s| Ok(auth::verify_api_key(&s, &raw_key, ApiScope::JsonRead)))
            .await??;
        if verified.is_some() {
            return Ok(());
        }
    }

    if let Some((_, user)) = extract_session(state, headers).await? {
        if user.role.eq_ignore_ascii_case("admin") {
            return Ok(());
        }
    }

    Err(ApiError::unauthorized("invalid or missing API key"))
}

fn load_source_name_map(
    store: &crate::db::Store,
) -> Result<HashMap<u64, String>, crate::db::DbError> {
    Ok(store
        .list_sources()?
        .into_iter()
        .map(|s| (s.id, s.name))
        .collect())
}

fn to_magnetissimo(rec: TorrentRecord, sources: &HashMap<u64, String>) -> MagnetissimoTorrent {
    let category = taxonomy::by_id(rec.category_id)
        .map(|c| c.name)
        .unwrap_or("Other");
    let source = sources
        .get(&rec.source_id)
        .cloned()
        .unwrap_or_else(|| "Unknown".to_string());
    let published_at = DateTime::<Utc>::from_timestamp(rec.published_at, 0)
        .unwrap_or_else(Utc::now)
        .to_rfc3339_opts(SecondsFormat::Secs, true);

    MagnetissimoTorrent {
        id: rec.id,
        name: rec.name,
        description: rec.description,
        canonical_url: rec.canonical_url,
        published_at,
        seeders: rec.seeders.unwrap_or(0),
        leechers: rec.leechers.unwrap_or(0),
        size_in_bytes: rec.size_in_bytes,
        magnet_hash: rec.magnet_hash,
        magnet_url: rec.magnet_url,
        category,
        category_id: rec.category_id,
        source,
    }
}
