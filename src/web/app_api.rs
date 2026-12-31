use std::collections::HashMap;
use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::stream::Stream;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;

use crate::auth::{self, ApiScope};
use crate::db::models::TorrentEvent;
use crate::db::{
    DhtSettingsRecord, SourceRecord, SourceSummary, TorrentFile, TorrentRecord, UserRecord,
};
use crate::dht::{self, DhtEvent, DhtPresetInfo, DhtRateSample, DhtStatsSnapshot};
use crate::search::{SearchEvent, SourceStatus};
use crate::taxonomy;
use crate::torrents::{self, ParsedQuery, SearchFilters, SortDir, SortField, TorrentPatch};
use crate::web::error::ApiError;
use crate::web::middleware::{
    attach_cookie, build_clear_session_cookie, build_session_cookie, extract_client_ip,
    extract_session, extract_session_token, extract_user_agent, require_admin, require_ui_action,
    require_ui_read, verify_origin_against_host, verify_session_csrf, OptionalConnectInfo,
};
use crate::web::state::AppState;

const REFRESH_STALE_SECS: i64 = 300;
const REFRESH_COOLDOWN: Duration = Duration::from_secs(60);
const DHT_LATEST_LIMIT: usize = 100;
const WIRE_LATEST_LIMIT: usize = 10;
const DEFAULT_TORRENTS_LIMIT: usize = 50;
const MAX_TORRENTS_LIMIT: usize = 100;
const MAX_TORRENTS_OFFSET: usize = 100_000;

#[derive(Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub version: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct UserDto {
    pub id: u64,
    pub username: String,
    pub role: String,
}

impl From<&UserRecord> for UserDto {
    fn from(u: &UserRecord) -> Self {
        Self {
            id: u.id,
            username: u.username.clone(),
            role: u.role.clone(),
        }
    }
}

#[derive(Serialize)]
pub struct AuthStatusResponse {
    pub initialized: bool,
    pub authenticated: bool,
    pub public_ui: bool,
    pub user: Option<UserDto>,
    pub csrf_token: Option<String>,
}

#[derive(Deserialize)]
pub struct AuthCredentialsRequest {
    pub username: String,
    pub password: String,
}

#[derive(Serialize)]
pub struct SetupResponse {
    pub user: UserDto,
    pub csrf_token: String,
    pub initial_api_key: String,
}

#[derive(Serialize)]
pub struct LoginResponse {
    pub user: UserDto,
    pub csrf_token: String,
}

#[derive(Serialize)]
pub struct CategoryDto {
    pub id: u32,
    pub name: &'static str,
    pub parent_id: Option<u32>,
    pub count: u64,
}

#[derive(Serialize)]
pub struct CategoryNodeDto {
    pub id: u32,
    pub name: &'static str,
    pub parent_id: Option<u32>,
    pub count: u64,
    pub children: Vec<CategoryDto>,
}

#[derive(Serialize)]
pub struct SourceMetaDto {
    pub id: u64,
    pub slug: String,
    pub name: String,
    pub kind: String,
    pub enabled: bool,
    pub is_builtin: bool,
    pub count: u64,
}

#[derive(Serialize)]
pub struct TorrentCountsDto {
    pub non_dht: u64,
    pub dht: u64,
    pub total: u64,
}

#[derive(Serialize)]
pub struct WireItemDto {
    pub id: u64,
    pub name: String,
    pub source: String,
    pub source_slug: String,
    pub size_in_bytes: u64,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
    pub is_dht: bool,
    pub published_at: String,
}

#[derive(Serialize)]
pub struct MetaDhtDto {
    pub enabled: bool,
    pub running: bool,
    pub known_nodes: usize,
    pub conntrack_estimate_2m: usize,
}

#[derive(Serialize)]
pub struct MetaResponse {
    pub categories: Vec<CategoryNodeDto>,
    pub sources: Vec<SourceMetaDto>,
    pub counts: TorrentCountsDto,
    pub wire: Vec<WireItemDto>,
    pub dht: MetaDhtDto,
}

#[derive(Deserialize)]
pub struct MetaQuery {
    pub include_dht: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct TorrentsQuery {
    pub q: Option<String>,
    pub fresh: Option<String>,
    pub category: Option<String>,
    pub sources: Option<String>,
    pub include_dht: Option<String>,
    #[serde(rename = "in")]
    pub search_in: Option<String>,
    pub min_size: Option<String>,
    pub max_size: Option<String>,
    pub min_seeders: Option<String>,
    pub max_seeders: Option<String>,
    pub min_age: Option<String>,
    pub max_age: Option<String>,
    pub sort: Option<String>,
    pub dir: Option<String>,
    pub page: Option<String>,
    pub limit: Option<String>,
}

#[derive(Serialize)]
pub struct TorrentSummaryDto {
    pub id: u64,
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
    pub category: &'static str,
    pub source_id: u64,
    pub source: String,
    pub source_slug: String,
    pub is_dht: bool,
    pub file_count: usize,
    pub view_count: u64,
    pub last_scraped_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub risk: Option<torrents::RiskAssessment>,
}

#[derive(Serialize)]
pub struct TorrentDetailDto {
    pub id: u64,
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
    pub category: &'static str,
    pub source_id: u64,
    pub source: String,
    pub source_slug: String,
    pub is_dht: bool,
    pub files: Vec<TorrentFile>,
    pub view_count: u64,
    pub last_viewed_at: Option<i64>,
    pub last_scraped_at: Option<i64>,
    pub event_log: Vec<TorrentEvent>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub risk: Option<torrents::RiskAssessment>,
}

#[derive(Serialize)]
pub struct TorrentsListResponse {
    pub items: Vec<TorrentSummaryDto>,
    pub total: usize,
    pub page: usize,
    pub limit: usize,
    pub remote_terms: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fresh_counts: Option<torrents::FreshCounts>,
}

#[derive(Deserialize)]
pub struct PatchTorrentRequest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub category_id: Option<u32>,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
}

#[derive(Deserialize)]
pub struct SearchEventsQuery {
    pub q: Option<String>,
}

#[derive(Serialize)]
pub struct DhtStatusResponse {
    pub settings: DhtSettingsRecord,
    pub presets: &'static [DhtPresetInfo],
    pub stats: DhtStatsSnapshot,
    pub history: Vec<DhtRateSample>,
    pub latest: Vec<TorrentSummaryDto>,
}

#[derive(Deserialize)]
pub struct UpdateDhtSettingsRequest {
    pub enabled: bool,
    pub preset: String,
    pub max_pps: Option<u32>,
    pub max_fetches: Option<u32>,
}

/// `GET /healthz`
pub async fn healthz() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
    })
}

/// `GET /api/v1/auth/status`
pub async fn auth_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<AuthStatusResponse>, ApiError> {
    let public_ui = state.store.get_app_setting("public_ui")?.as_deref() == Some("true");
    let initialized = state
        .store
        .blocking(|s| {
            auth::has_any_user(&s).map_err(|e| match e {
                auth::AuthError::Db(db) => db,
                other => crate::db::DbError::InvalidRecord(other.to_string()),
            })
        })
        .await?;

    let session_opt = extract_session(&state, &headers).await?;
    let (authenticated, user, csrf_token) = match session_opt {
        Some((session, user)) => (true, Some(UserDto::from(&user)), Some(session.csrf_token)),
        None => (false, None, None),
    };

    Ok(Json(AuthStatusResponse {
        initialized,
        authenticated,
        public_ui,
        user,
        csrf_token,
    }))
}

/// `POST /api/v1/auth/setup`
pub async fn auth_setup(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    headers: HeaderMap,
    Json(body): Json<AuthCredentialsRequest>,
) -> Result<Response, ApiError> {
    verify_origin_against_host(&headers, connect_info, &state.config.trusted_proxies)?;

    let ip = extract_client_ip(&headers, connect_info, &state.config.trusted_proxies).to_string();
    let ua = extract_user_agent(&headers);

    let (user, session_token, session_rec, created_key) = state
        .store
        .blocking(move |s| {
            let user = match auth::setup_first_admin(&s, &body.username, &body.password) {
                Ok(u) => u,
                Err(err) => return Ok(Err(err)),
            };
            let (raw_token, session) = match auth::create_session(&s, user.id, Some(ip), ua) {
                Ok(pair) => pair,
                Err(err) => return Ok(Err(err)),
            };
            let api_key = match auth::create_api_key(
                &s,
                "Prowlarr",
                &[ApiScope::Torznab, ApiScope::JsonRead],
            ) {
                Ok(key) => key,
                Err(err) => return Ok(Err(err)),
            };
            Ok(Ok((user, raw_token, session, api_key)))
        })
        .await??;

    let cookie_val = build_session_cookie(
        &session_token,
        &headers,
        connect_info,
        &state.config.trusted_proxies,
        state.config.cookie_secure,
    );
    let mut resp = Json(SetupResponse {
        user: UserDto::from(&user),
        csrf_token: session_rec.csrf_token,
        initial_api_key: created_key.raw_key,
    })
    .into_response();
    attach_cookie(&mut resp, cookie_val);
    Ok(resp)
}

/// `POST /api/v1/auth/login`
pub async fn auth_login(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    headers: HeaderMap,
    Json(body): Json<AuthCredentialsRequest>,
) -> Result<Response, ApiError> {
    verify_origin_against_host(&headers, connect_info, &state.config.trusted_proxies)?;

    let ip = extract_client_ip(&headers, connect_info, &state.config.trusted_proxies);
    let attempt = match state.rate_limiter.try_begin(ip) {
        Ok(guard) => guard,
        Err(retry_after) => return Err(ApiError::too_many_requests(retry_after)),
    };

    let username = body.username;
    let password = body.password;
    let user_opt = state
        .store
        .blocking(move |s| Ok(auth::authenticate_user(&s, &username, &password)))
        .await??;

    let Some(user) = user_opt else {
        attempt.record_failure();
        return Err(ApiError::unauthorized("invalid username or password"));
    };

    attempt.record_success();
    let ip_str = ip.to_string();
    let ua = extract_user_agent(&headers);
    let user_id = user.id;

    let (raw_token, session) = state
        .store
        .blocking(move |s| Ok(auth::create_session(&s, user_id, Some(ip_str), ua)))
        .await??;

    let cookie_val = build_session_cookie(
        &raw_token,
        &headers,
        connect_info,
        &state.config.trusted_proxies,
        state.config.cookie_secure,
    );
    let mut resp = Json(LoginResponse {
        user: UserDto::from(&user),
        csrf_token: session.csrf_token,
    })
    .into_response();
    attach_cookie(&mut resp, cookie_val);
    Ok(resp)
}

/// `POST /api/v1/auth/logout`
pub async fn auth_logout(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let Some((session, _)) = extract_session(&state, &headers).await? else {
        return Err(ApiError::unauthorized("authentication required"));
    };
    verify_origin_against_host(&headers, connect_info, &state.config.trusted_proxies)?;
    verify_session_csrf(&session, &headers)?;

    if let Some(raw_token) = extract_session_token(&headers) {
        state
            .store
            .blocking(move |s| Ok(auth::delete_session(&s, &raw_token)))
            .await??;
    }

    let mut resp = Json(serde_json::json!({ "ok": true })).into_response();
    attach_cookie(
        &mut resp,
        build_clear_session_cookie(
            &headers,
            connect_info,
            &state.config.trusted_proxies,
            state.config.cookie_secure,
        ),
    );
    Ok(resp)
}

/// `GET /api/v1/meta` (`include_dht=true` includes DHT in category counts.)
pub async fn get_meta(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<MetaQuery>,
) -> Result<Json<MetaResponse>, ApiError> {
    require_ui_read(&state, &headers).await?;
    let include_dht = parse_opt_bool(query.include_dht.as_deref())?.unwrap_or(false);

    let (source_map, (non_dht, dht), facets, wire_records, dht_enabled) = state
        .store
        .blocking(|s| {
            let source_map = s.source_lookup_cached()?;
            let counts = torrents::count_torrents(&s)?;
            let facets = torrents::compute_facet_counts(&s)?;
            let latest = torrents::list_latest_wire(&s, true, WIRE_LATEST_LIMIT)?;
            let dht_enabled = s.get_dht_settings()?.enabled;
            Ok((source_map, counts, facets, latest, dht_enabled))
        })
        .await?;

    let category_counts = if include_dht {
        &facets.by_category_all
    } else {
        &facets.by_category_non_dht
    };

    let categories = taxonomy::tree()
        .into_iter()
        .map(|node| {
            let own_count = category_counts.get(&node.category.id).copied().unwrap_or(0);
            let children: Vec<CategoryDto> = node
                .children
                .into_iter()
                .map(|c| {
                    let count = category_counts.get(&c.id).copied().unwrap_or(0);
                    CategoryDto {
                        id: c.id,
                        name: c.name,
                        parent_id: c.parent_id,
                        count,
                    }
                })
                .collect();
            let children_sum: u64 = children.iter().map(|c| c.count).sum();
            CategoryNodeDto {
                id: node.category.id,
                name: node.category.name,
                parent_id: node.category.parent_id,
                count: own_count.saturating_add(children_sum),
                children,
            }
        })
        .collect();

    let mut source_dtos: Vec<SourceMetaDto> = source_map
        .values()
        .map(|s| {
            let count = facets.by_source.get(&s.id).copied().unwrap_or(0);
            SourceMetaDto {
                id: s.id,
                slug: s.slug.clone(),
                name: s.name.clone(),
                kind: s.kind.clone(),
                enabled: s.enabled,
                is_builtin: s.is_builtin,
                count,
            }
        })
        .collect();
    source_dtos.sort_by_key(|s| s.id);

    let wire = wire_records
        .into_iter()
        .map(|rec| {
            let (source_slug, source) = source_map
                .get(&rec.source_id)
                .map(|s| (s.slug.clone(), s.name.clone()))
                .unwrap_or_else(|| ("unknown".to_string(), "Unknown".to_string()));
            let published_at = DateTime::<Utc>::from_timestamp(rec.published_at, 0)
                .unwrap_or_else(Utc::now)
                .to_rfc3339_opts(SecondsFormat::Secs, true);
            WireItemDto {
                id: rec.id,
                name: rec.name,
                source,
                source_slug,
                size_in_bytes: rec.size_in_bytes,
                seeders: rec.seeders,
                leechers: rec.leechers,
                is_dht: rec.is_dht,
                published_at,
            }
        })
        .collect();

    let dht_snap = state.dht.status();
    let dht_dto = MetaDhtDto {
        enabled: dht_enabled,
        running: dht_snap.running,
        known_nodes: dht_snap.known_nodes,
        conntrack_estimate_2m: dht_snap.conntrack_estimate_2m,
    };

    Ok(Json(MetaResponse {
        categories,
        sources: source_dtos,
        counts: TorrentCountsDto {
            non_dht,
            dht,
            total: non_dht.saturating_add(dht),
        },
        wire,
        dht: dht_dto,
    }))
}

/// `GET /api/v1/torrents`
pub async fn list_or_search_torrents(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TorrentsQuery>,
) -> Result<Json<TorrentsListResponse>, ApiError> {
    require_ui_read(&state, &headers).await?;

    if let Some(window_secs) = parse_opt_fresh_window(query.fresh.as_deref())? {
        // Fresh feed: local newest-first only. Query text, sort, and other filters are ignored;
        // only category, include_dht, page, and limit shape the result.
        let category_ids = parse_csv_u32(query.category.as_deref())?;
        let include_dht = parse_opt_bool(query.include_dht.as_deref())?.unwrap_or(false);
        let page = parse_page_param(query.page.as_deref())?;
        let limit = parse_limit_param(query.limit.as_deref())?;
        let offset = compute_bounded_offset(page, limit)?;
        let now = Utc::now().timestamp();

        let (result, source_map) = state
            .store
            .blocking(move |s| {
                let source_map = s.source_lookup_cached()?;
                let res = torrents::list_fresh(
                    &s,
                    window_secs,
                    &category_ids,
                    include_dht,
                    limit,
                    offset,
                    now,
                )?;
                Ok((res, source_map))
            })
            .await?;

        let items = result
            .items
            .into_iter()
            .map(|rec| to_summary_dto_cached(rec, &source_map))
            .collect();

        return Ok(Json(TorrentsListResponse {
            items,
            total: result.total,
            page,
            limit,
            remote_terms: Vec::new(),
            fresh_counts: Some(result.counts),
        }));
    }

    let q_str = query.q.unwrap_or_default();
    let parsed = ParsedQuery::parse(&q_str);
    let remote_terms = parsed.remote_terms();

    let category_ids = parse_csv_u32(query.category.as_deref())?;
    let source_slugs = parse_csv_strings(query.sources.as_deref());
    let include_dht = parse_opt_bool(query.include_dht.as_deref())?.unwrap_or(false);
    let names_only = query
        .search_in
        .as_deref()
        .map(str::trim)
        .is_some_and(|v| v.eq_ignore_ascii_case("name"));
    let min_size = parse_opt_filter(
        query.min_size.as_deref(),
        torrents::parse_size_filter,
        "min_size",
    )?;
    let max_size = parse_opt_filter(
        query.max_size.as_deref(),
        torrents::parse_size_filter,
        "max_size",
    )?;
    let min_seeders = parse_opt_u32(query.min_seeders.as_deref(), "min_seeders")?;
    let max_seeders = parse_opt_u32(query.max_seeders.as_deref(), "max_seeders")?;
    let min_age_secs = parse_opt_filter(
        query.min_age.as_deref(),
        torrents::parse_age_filter,
        "min_age",
    )?;
    let max_age_secs = parse_opt_filter(
        query.max_age.as_deref(),
        torrents::parse_age_filter,
        "max_age",
    )?;

    let sort = match query
        .sort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("relevance") => {
            if parsed.has_positive_clauses() {
                SortField::Relevance
            } else {
                SortField::PublishedAt
            }
        }
        Some("seeders") => SortField::Seeders,
        Some("size") => SortField::Size,
        Some("age") | Some("published_at") => SortField::PublishedAt,
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "invalid sort field {other:?}"
            )))
        }
    };

    let dir = match query
        .dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("desc") => SortDir::Desc,
        Some("asc") => SortDir::Asc,
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "invalid sort direction {other:?}"
            )))
        }
    };

    let page = parse_page_param(query.page.as_deref())?;
    let limit = parse_limit_param(query.limit.as_deref())?;

    let offset = compute_bounded_offset(page, limit)?;

    let (result, source_map) = state
        .store
        .blocking(move |s| {
            let source_map = s.source_lookup_cached()?;
            let source_ids = if source_slugs.is_empty() {
                Vec::new()
            } else {
                let mut ids: Vec<u64> = source_map
                    .values()
                    .filter(|src| source_slugs.iter().any(|slug| slug == &src.slug))
                    .map(|src| src.id)
                    .collect();
                if ids.is_empty() {
                    ids.push(u64::MAX);
                }
                ids
            };

            let filters = SearchFilters {
                category_ids,
                source_ids,
                include_dht,
                names_only,
                min_size,
                max_size,
                min_seeders,
                max_seeders,
                min_age_secs,
                max_age_secs,
                sort,
                dir,
                limit,
                offset,
            };

            let res = torrents::search_torrents(&s, &parsed, &filters)?;
            Ok((res, source_map))
        })
        .await?;

    let items = result
        .items
        .into_iter()
        .map(|rec| to_summary_dto_cached(rec, &source_map))
        .collect();

    Ok(Json(TorrentsListResponse {
        items,
        total: result.total,
        page,
        limit,
        remote_terms,
        fresh_counts: None,
    }))
}

/// `GET /api/v1/torrents/{id}`
pub async fn get_torrent_detail(
    State(state): State<AppState>,
    Path(id): Path<u64>,
    headers: HeaderMap,
) -> Result<Json<TorrentDetailDto>, ApiError> {
    require_ui_read(&state, &headers).await?;

    let (rec_opt, source_map) = state
        .store
        .blocking(move |s| {
            let rec = torrents::record_view(&s, id)?;
            let sources = s.source_lookup_cached()?;
            Ok((rec, sources))
        })
        .await?;

    let Some(rec) = rec_opt else {
        return Err(ApiError::not_found(format!("torrent {id} not found")));
    };

    let now = Utc::now().timestamp();
    let needs_refresh = rec
        .last_scraped_at
        .is_none_or(|ts| now.saturating_sub(ts) > REFRESH_STALE_SECS);
    if needs_refresh && state.try_claim_refresh(id, REFRESH_COOLDOWN) {
        let dht = state.dht.clone();
        tokio::spawn(async move {
            if let Err(err) = dht.refresh_torrent(id).await {
                tracing::debug!(torrent_id = id, error = %err, "background torrent refresh failed");
            }
        });
    }

    Ok(Json(to_detail_dto_cached(rec, &source_map)))
}

/// `POST /api/v1/torrents/{id}/refresh`
pub async fn refresh_torrent(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    Path(id): Path<u64>,
    headers: HeaderMap,
) -> Result<Json<TorrentDetailDto>, ApiError> {
    require_ui_action(&state, &headers, connect_info).await?;

    let rec_opt = state.dht.refresh_torrent(id).await?;
    let Some(rec) = rec_opt else {
        return Err(ApiError::not_found(format!("torrent {id} not found")));
    };

    let source_map = state.store.source_lookup_cached()?;

    Ok(Json(to_detail_dto_cached(rec, &source_map)))
}

/// `PATCH /api/v1/torrents/{id}`
pub async fn patch_torrent(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    Path(id): Path<u64>,
    headers: HeaderMap,
    Json(body): Json<PatchTorrentRequest>,
) -> Result<Json<TorrentDetailDto>, ApiError> {
    let admin = require_admin(&state, &headers, true, connect_info).await?;

    if let Some(cat_id) = body.category_id {
        if taxonomy::by_id(cat_id).is_none() {
            return Err(ApiError::bad_request(format!(
                "unknown category_id {cat_id}"
            )));
        }
    }

    let actor = admin.actor_label();
    let patch = TorrentPatch {
        name: body.name,
        description: body.description,
        category_id: body.category_id,
        seeders: body.seeders,
        leechers: body.leechers,
    };

    let (rec_opt, source_map) = state
        .store
        .blocking(move |s| {
            let rec = torrents::admin_update_torrent(&s, id, patch, &actor)?;
            let sources = s.source_lookup_cached()?;
            Ok((rec, sources))
        })
        .await?;

    let Some(rec) = rec_opt else {
        return Err(ApiError::not_found(format!("torrent {id} not found")));
    };

    Ok(Json(to_detail_dto_cached(rec, &source_map)))
}

/// `GET /api/v1/events/search?q=...`
pub async fn search_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<SearchEventsQuery>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    require_ui_read(&state, &headers).await?;

    let parsed = ParsedQuery::parse(query.q.as_deref().unwrap_or(""));
    let (initial_statuses, maybe_rx) = state.search.start_and_subscribe(&parsed);

    let stream = async_stream_search(initial_statuses, maybe_rx);
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

fn async_stream_search(
    initial_statuses: Vec<SourceStatus>,
    maybe_rx: Option<tokio::sync::broadcast::Receiver<SearchEvent>>,
) -> impl Stream<Item = Result<Event, Infallible>> {
    futures_util::stream::unfold(
        SearchStreamState::Snapshot {
            initial_statuses: Some(initial_statuses),
            rx: maybe_rx,
        },
        |state| async move {
            match state {
                SearchStreamState::Snapshot {
                    mut initial_statuses,
                    rx,
                } => {
                    let statuses = initial_statuses.take().unwrap_or_default();
                    let payload =
                        serde_json::to_string(&statuses).unwrap_or_else(|_| "[]".to_string());
                    let event = Event::default().event("snapshot").data(payload);
                    let next = match rx {
                        Some(rx) => SearchStreamState::Live { rx },
                        None => SearchStreamState::EmitCachedComplete(Some(statuses)),
                    };
                    Some((Ok(event), next))
                }
                SearchStreamState::EmitCachedComplete(mut statuses_opt) => {
                    if let Some(statuses) = statuses_opt.take() {
                        let complete = SearchEvent::SearchComplete { statuses };
                        let payload =
                            serde_json::to_string(&complete).unwrap_or_else(|_| "{}".to_string());
                        let event = Event::default().event("update").data(payload);
                        Some((Ok(event), SearchStreamState::Done))
                    } else {
                        None
                    }
                }
                SearchStreamState::Live { mut rx } => loop {
                    match rx.recv().await {
                        Ok(evt) => {
                            let is_done = matches!(evt, SearchEvent::SearchComplete { .. });
                            let payload =
                                serde_json::to_string(&evt).unwrap_or_else(|_| "{}".to_string());
                            let event = Event::default().event("update").data(payload);
                            let next = if is_done {
                                SearchStreamState::Done
                            } else {
                                SearchStreamState::Live { rx }
                            };
                            break Some((Ok(event), next));
                        }
                        Err(RecvError::Lagged(_)) => continue,
                        Err(RecvError::Closed) => break None,
                    }
                },
                SearchStreamState::Done => None,
            }
        },
    )
}

enum SearchStreamState {
    Snapshot {
        initial_statuses: Option<Vec<SourceStatus>>,
        rx: Option<tokio::sync::broadcast::Receiver<SearchEvent>>,
    },
    EmitCachedComplete(Option<Vec<SourceStatus>>),
    Live {
        rx: tokio::sync::broadcast::Receiver<SearchEvent>,
    },
    Done,
}

/// `GET /api/v1/dht/status`
pub async fn get_dht_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<DhtStatusResponse>, ApiError> {
    require_ui_read(&state, &headers).await?;
    let payload = load_dht_status_payload(&state).await?;
    Ok(Json(payload))
}

/// `PUT /api/v1/dht/settings`
pub async fn put_dht_settings(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    headers: HeaderMap,
    Json(body): Json<UpdateDhtSettingsRequest>,
) -> Result<Json<DhtStatusResponse>, ApiError> {
    require_admin(&state, &headers, true, connect_info).await?;

    let record = DhtSettingsRecord {
        enabled: body.enabled,
        preset: body.preset,
        max_pps: body.max_pps.unwrap_or(20),
        max_fetches: body.max_fetches.unwrap_or(8),
        updated_at: Utc::now().timestamp(),
    };
    let _stats = state.dht.update_settings(record).await?;
    let payload = load_dht_status_payload(&state).await?;
    Ok(Json(payload))
}

/// `GET /api/v1/events/dht`
pub async fn dht_events(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    require_ui_read(&state, &headers).await?;

    let initial = state.dht.status();
    let rx = state.dht.subscribe();
    let stream = futures_util::stream::unfold(
        DhtStreamState::Snapshot {
            initial: Some(initial),
            rx,
        },
        |stream_state| async move {
            match stream_state {
                DhtStreamState::Snapshot { mut initial, rx } => {
                    let snap = initial.take().unwrap();
                    let payload = serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string());
                    let event = Event::default().event("stats").data(payload);
                    Some((Ok(event), DhtStreamState::Live { rx }))
                }
                DhtStreamState::Live { mut rx } => loop {
                    match rx.recv().await {
                        Ok(DhtEvent::Stats(snap)) => {
                            let payload =
                                serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string());
                            let event = Event::default().event("stats").data(payload);
                            break Some((Ok(event), DhtStreamState::Live { rx }));
                        }
                        Ok(DhtEvent::Discovered(rec)) => {
                            let mut sources = HashMap::new();
                            sources.insert(1, ("dht".to_string(), "DHT".to_string()));
                            let dto = to_summary_dto(rec, &sources);
                            let payload =
                                serde_json::to_string(&dto).unwrap_or_else(|_| "{}".to_string());
                            let event = Event::default().event("discovered").data(payload);
                            break Some((Ok(event), DhtStreamState::Live { rx }));
                        }
                        Err(RecvError::Lagged(_)) => continue,
                        Err(RecvError::Closed) => break None,
                    }
                },
            }
        },
    );

    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

enum DhtStreamState {
    Snapshot {
        initial: Option<DhtStatsSnapshot>,
        rx: tokio::sync::broadcast::Receiver<DhtEvent>,
    },
    Live {
        rx: tokio::sync::broadcast::Receiver<DhtEvent>,
    },
}

async fn load_dht_status_payload(state: &AppState) -> Result<DhtStatusResponse, ApiError> {
    let (settings, latest_records, source_map) = state
        .store
        .blocking(|s| {
            let settings = s.get_dht_settings()?;
            let source_map = s.source_lookup_cached()?;
            // The monitor only needs the latest discoveries, not a full index count.
            let latest = take_latest_records(&s, &s.keyspaces().latest_dht, DHT_LATEST_LIMIT)?;
            Ok((settings, latest, source_map))
        })
        .await?;

    let latest = latest_records
        .into_iter()
        .map(|rec| to_summary_dto_cached(rec, &source_map))
        .collect();

    Ok(DhtStatusResponse {
        settings,
        presets: dht::PRESETS,
        stats: state.dht.status(),
        history: state.dht.history(),
        latest,
    })
}

fn take_latest_records(
    store: &crate::db::Store,
    keyspace: &fjall::Keyspace,
    limit: usize,
) -> Result<Vec<TorrentRecord>, crate::db::DbError> {
    let mut out = Vec::with_capacity(limit);
    for guard in keyspace.iter() {
        if out.len() >= limit {
            break;
        }
        let id_bytes = guard.value()?;
        let id = crate::db::decode_u64(&id_bytes).ok_or_else(|| {
            crate::db::DbError::InvalidRecord("corrupt id bytes in latest index".to_string())
        })?;
        if let Some(rec) = torrents::get_torrent(store, id)? {
            out.push(rec);
        }
    }
    Ok(out)
}

pub fn source_lookup_map(sources: &[SourceRecord]) -> HashMap<u64, (String, String)> {
    sources
        .iter()
        .map(|s| (s.id, (s.slug.clone(), s.name.clone())))
        .collect()
}

fn to_summary_dto_cached(
    rec: TorrentRecord,
    source_map: &HashMap<u64, SourceSummary>,
) -> TorrentSummaryDto {
    let (source_slug, source) = source_map
        .get(&rec.source_id)
        .map(|s| (s.slug.clone(), s.name.clone()))
        .unwrap_or_else(|| ("unknown".to_string(), "Unknown".to_string()));
    build_summary_dto(rec, source_slug, source)
}

fn to_detail_dto_cached(
    rec: TorrentRecord,
    source_map: &HashMap<u64, SourceSummary>,
) -> TorrentDetailDto {
    let (source_slug, source) = source_map
        .get(&rec.source_id)
        .map(|s| (s.slug.clone(), s.name.clone()))
        .unwrap_or_else(|| ("unknown".to_string(), "Unknown".to_string()));
    build_detail_dto(rec, source_slug, source)
}

pub fn to_summary_dto(
    rec: TorrentRecord,
    source_map: &HashMap<u64, (String, String)>,
) -> TorrentSummaryDto {
    let (source_slug, source) = source_map
        .get(&rec.source_id)
        .cloned()
        .unwrap_or_else(|| ("unknown".to_string(), "Unknown".to_string()));
    build_summary_dto(rec, source_slug, source)
}

fn build_summary_dto(rec: TorrentRecord, source_slug: String, source: String) -> TorrentSummaryDto {
    let category = taxonomy::by_id(rec.category_id)
        .map(|c| c.name)
        .unwrap_or("Other");
    let risk = torrents::assess_torrent(&rec.name, &rec.files, rec.category_id);

    TorrentSummaryDto {
        id: rec.id,
        magnet_hash: rec.magnet_hash,
        magnet_url: rec.magnet_url,
        name: rec.name,
        description: rec.description,
        canonical_url: rec.canonical_url,
        published_at: rec.published_at,
        size_in_bytes: rec.size_in_bytes,
        seeders: rec.seeders,
        leechers: rec.leechers,
        category_id: rec.category_id,
        category,
        source_id: rec.source_id,
        source,
        source_slug,
        is_dht: rec.is_dht,
        file_count: rec.files.len(),
        view_count: rec.view_count,
        last_scraped_at: rec.last_scraped_at,
        created_at: rec.created_at,
        updated_at: rec.updated_at,
        risk,
    }
}

pub fn to_detail_dto(
    rec: TorrentRecord,
    source_map: &HashMap<u64, (String, String)>,
) -> TorrentDetailDto {
    let (source_slug, source) = source_map
        .get(&rec.source_id)
        .cloned()
        .unwrap_or_else(|| ("unknown".to_string(), "Unknown".to_string()));
    build_detail_dto(rec, source_slug, source)
}

fn build_detail_dto(rec: TorrentRecord, source_slug: String, source: String) -> TorrentDetailDto {
    let category = taxonomy::by_id(rec.category_id)
        .map(|c| c.name)
        .unwrap_or("Other");
    let risk = torrents::assess_torrent(&rec.name, &rec.files, rec.category_id);

    TorrentDetailDto {
        id: rec.id,
        magnet_hash: rec.magnet_hash,
        magnet_url: rec.magnet_url,
        name: rec.name,
        description: rec.description,
        canonical_url: rec.canonical_url,
        published_at: rec.published_at,
        size_in_bytes: rec.size_in_bytes,
        seeders: rec.seeders,
        leechers: rec.leechers,
        category_id: rec.category_id,
        category,
        source_id: rec.source_id,
        source,
        source_slug,
        is_dht: rec.is_dht,
        files: rec.files,
        view_count: rec.view_count,
        last_viewed_at: rec.last_viewed_at,
        last_scraped_at: rec.last_scraped_at,
        event_log: rec.event_log,
        created_at: rec.created_at,
        updated_at: rec.updated_at,
        risk,
    }
}

fn parse_opt_fresh_window(raw: Option<&str>) -> Result<Option<i64>, ApiError> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    torrents::parse_fresh_window(val).map(Some).ok_or_else(|| {
        ApiError::bad_request(format!(
            "invalid fresh window {val:?}: expected one of 1h, 6h, 24h, 7d"
        ))
    })
}

fn parse_page_param(raw: Option<&str>) -> Result<usize, ApiError> {
    Ok(raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse::<usize>()
                .map_err(|_| ApiError::bad_request("invalid page"))
        })
        .transpose()?
        .unwrap_or(1)
        .max(1))
}

fn parse_limit_param(raw: Option<&str>) -> Result<usize, ApiError> {
    Ok(raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse::<usize>()
                .map_err(|_| ApiError::bad_request("invalid limit"))
        })
        .transpose()?
        .unwrap_or(DEFAULT_TORRENTS_LIMIT)
        .clamp(1, MAX_TORRENTS_LIMIT))
}

fn compute_bounded_offset(page: usize, limit: usize) -> Result<usize, ApiError> {
    let offset = page.saturating_sub(1).saturating_mul(limit);
    if offset > MAX_TORRENTS_OFFSET {
        return Err(ApiError::bad_request(format!(
            "page offset exceeds maximum of {MAX_TORRENTS_OFFSET}"
        )));
    }
    Ok(offset)
}

fn parse_csv_u32(raw: Option<&str>) -> Result<Vec<u32>, ApiError> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for part in val.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let id = trimmed
            .parse::<u32>()
            .map_err(|_| ApiError::bad_request(format!("invalid category id {trimmed:?}")))?;
        if !out.contains(&id) {
            out.push(id);
        }
    }
    Ok(out)
}

fn parse_csv_strings(raw: Option<&str>) -> Vec<String> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    val.split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

fn parse_opt_bool(raw: Option<&str>) -> Result<Option<bool>, ApiError> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    match val.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(Some(true)),
        "false" | "0" | "no" => Ok(Some(false)),
        other => Err(ApiError::bad_request(format!("invalid boolean {other:?}"))),
    }
}

fn parse_opt_u32(raw: Option<&str>, field: &str) -> Result<Option<u32>, ApiError> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    val.parse::<u32>()
        .map(Some)
        .map_err(|_| ApiError::bad_request(format!("invalid integer for {field}: {val:?}")))
}

fn parse_opt_filter<T>(
    raw: Option<&str>,
    parser: fn(&str) -> Option<T>,
    field: &str,
) -> Result<Option<T>, ApiError> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    parser(val)
        .ok_or_else(|| ApiError::bad_request(format!("invalid filter for {field}: {val:?}")))
        .map(Some)
}
