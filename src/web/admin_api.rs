use std::io::Cursor;
use std::str::FromStr;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::auth::{self, ApiScope};
use crate::backup::{self, BackupMode, RestoreStats, StorageReport};
use crate::db::ApiKeyRecord;
use crate::net_safety;
use crate::sites::{self, LoadedSite, NetworkConfig, PacingConfig, ResponseFormat, SiteDefinition};
use crate::taxonomy;
use crate::torrents;
use crate::web::error::ApiError;
use crate::web::middleware::{
    attach_cookie, build_clear_session_cookie, require_admin, AdminAuth, OptionalConnectInfo,
};
use crate::web::state::AppState;

const SAMPLE_LIMIT: usize = 20;
const BACKUP_CHUNK_BYTES: usize = 64 * 1024;
const BACKUP_CHANNEL_CAPACITY: usize = 16;

#[derive(Serialize)]
pub struct SiteDefinitionSummary {
    pub base_url: String,
    pub format: ResponseFormat,
    pub pacing: PacingConfig,
    pub network: NetworkConfig,
}

#[derive(Serialize)]
pub struct AdminSiteDto {
    pub source_id: u64,
    pub slug: String,
    pub name: String,
    pub enabled: bool,
    pub is_builtin: bool,
    pub yaml: String,
    pub definition: SiteDefinitionSummary,
}

impl From<LoadedSite> for AdminSiteDto {
    fn from(site: LoadedSite) -> Self {
        Self {
            source_id: site.source_id,
            slug: site.slug,
            name: site.name,
            enabled: site.enabled,
            is_builtin: site.is_builtin,
            yaml: site.definition_yaml,
            definition: SiteDefinitionSummary {
                base_url: site.definition.base_url,
                format: site.definition.response.format,
                pacing: site.definition.pacing,
                network: site.definition.network,
            },
        }
    }
}

#[derive(Deserialize)]
pub struct SaveSiteRequest {
    pub yaml: String,
    pub enabled: Option<bool>,
}

#[derive(Deserialize)]
pub struct SetSiteEnabledRequest {
    pub enabled: bool,
}

#[derive(Deserialize)]
pub struct TestSiteRequest {
    pub yaml: String,
    pub query: String,
}

#[derive(Serialize)]
pub struct DryRunSampleItem {
    pub name: String,
    pub magnet_hash: String,
    pub magnet_url: String,
    pub size_in_bytes: u64,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
    pub category_id: u32,
    pub category: &'static str,
    pub published_at: i64,
    pub canonical_url: Option<String>,
}

#[derive(Serialize)]
pub struct TestSiteResponse {
    pub ok: bool,
    pub latency_ms: u64,
    pub raw_count: usize,
    pub parsed_count: usize,
    pub sample: Vec<DryRunSampleItem>,
    pub warnings: Vec<String>,
    pub error: Option<String>,
}

#[derive(Serialize)]
pub struct ApiKeyDto {
    pub id: u64,
    pub name: String,
    pub key_prefix: String,
    pub scopes: Vec<String>,
    pub revoked_at: Option<i64>,
    pub last_used_at: Option<i64>,
    pub created_at: i64,
}

impl From<ApiKeyRecord> for ApiKeyDto {
    fn from(rec: ApiKeyRecord) -> Self {
        let scopes = auth::parse_scopes(&rec.scopes)
            .into_iter()
            .map(|s| s.as_str().to_string())
            .collect();
        Self {
            id: rec.id,
            name: rec.name,
            key_prefix: rec.key_prefix,
            scopes,
            revoked_at: rec.revoked_at,
            last_used_at: rec.last_used_at,
            created_at: rec.created_at,
        }
    }
}

#[derive(Deserialize)]
pub struct CreateApiKeyRequest {
    pub name: String,
    pub scopes: Vec<String>,
}

#[derive(Serialize)]
pub struct CreateApiKeyResponse {
    pub record: ApiKeyDto,
    pub raw_key: String,
}

#[derive(Serialize)]
pub struct AdminSettingsDto {
    pub public_ui: bool,
    pub require_torznab_api_key: bool,
    pub require_json_api_key: bool,
    pub global_proxy: String,
    pub default_flaresolverr_url: String,
    pub custom_banned_keywords: String,
}

#[derive(Deserialize)]
pub struct UpdateAdminSettingsRequest {
    pub public_ui: Option<bool>,
    pub require_torznab_api_key: Option<bool>,
    pub require_json_api_key: Option<bool>,
    pub global_proxy: Option<String>,
    pub default_flaresolverr_url: Option<String>,
    pub custom_banned_keywords: Option<String>,
}

#[derive(Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

#[derive(Serialize)]
pub struct StorageCountsDto {
    pub non_dht: u64,
    pub dht: u64,
}

#[derive(Serialize)]
pub struct AdminStorageResponse {
    pub db_dir: String,
    pub index_dir: String,
    pub sites_dir: String,
    pub backup_dir: String,
    pub usage: StorageReport,
    pub counts: StorageCountsDto,
    pub tantivy_docs: u64,
}

#[derive(Deserialize)]
pub struct BackupQuery {
    pub mode: Option<String>,
}

/// `GET /api/v1/admin/sites`
pub async fn list_sites(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<AdminSiteDto>>, ApiError> {
    require_admin(&state, &headers, false, None).await?;
    let sites = state
        .registry
        .list_definitions()
        .into_iter()
        .map(AdminSiteDto::from)
        .collect();
    Ok(Json(sites))
}

/// `POST /api/v1/admin/sites`
pub async fn create_site(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    headers: HeaderMap,
    Json(body): Json<SaveSiteRequest>,
) -> Result<(StatusCode, Json<AdminSiteDto>), ApiError> {
    require_admin(&state, &headers, true, connect_info).await?;

    let registry = state.registry.clone();
    let loaded = state
        .store
        .blocking(move |_| Ok(registry.save_definition(&body.yaml, body.enabled)))
        .await??;

    Ok((StatusCode::CREATED, Json(AdminSiteDto::from(loaded))))
}

/// `PUT /api/v1/admin/sites/{slug}`
pub async fn update_site(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Json(body): Json<SaveSiteRequest>,
) -> Result<Json<AdminSiteDto>, ApiError> {
    require_admin(&state, &headers, true, connect_info).await?;

    let def = SiteDefinition::from_yaml(&body.yaml)?;
    if def.slug != slug {
        return Err(ApiError::bad_request(format!(
            "yaml slug {:?} does not match path slug {:?}",
            def.slug, slug
        )));
    }

    let registry = state.registry.clone();
    let loaded = state
        .store
        .blocking(move |_| Ok(registry.save_definition(&body.yaml, body.enabled)))
        .await??;

    Ok(Json(AdminSiteDto::from(loaded)))
}

/// `PATCH /api/v1/admin/sites/{slug}/enabled`
pub async fn set_site_enabled(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Json(body): Json<SetSiteEnabledRequest>,
) -> Result<Json<AdminSiteDto>, ApiError> {
    require_admin(&state, &headers, true, connect_info).await?;

    let registry = state.registry.clone();
    let loaded = state
        .store
        .blocking(move |_| Ok(registry.set_enabled(&slug, body.enabled)))
        .await??;

    Ok(Json(AdminSiteDto::from(loaded)))
}

/// `DELETE /api/v1/admin/sites/{slug}`
pub async fn delete_site(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_admin(&state, &headers, true, connect_info).await?;

    let registry = state.registry.clone();
    let deleted = state
        .store
        .blocking(move |_| Ok(registry.delete_definition(&slug)))
        .await??;

    if !deleted {
        return Err(ApiError::not_found("site not found"));
    }

    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `POST /api/v1/admin/sites/reload`
pub async fn reload_sites(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_admin(&state, &headers, true, connect_info).await?;

    let registry = state.registry.clone();
    let count = state
        .store
        .blocking(move |_| Ok(registry.reload_from_disk()))
        .await??;

    Ok(Json(serde_json::json!({ "count": count })))
}

/// `POST /api/v1/admin/sites/test`
pub async fn test_site(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    headers: HeaderMap,
    Json(body): Json<TestSiteRequest>,
) -> Result<Json<TestSiteResponse>, ApiError> {
    require_admin(&state, &headers, true, connect_info).await?;

    let def = SiteDefinition::from_yaml(&body.yaml)?;
    let started = std::time::Instant::now();
    match sites::dry_run_test_paced(
        &def,
        &body.query,
        &state.http_client,
        &state.pacer,
        &state.store,
    )
    .await
    {
        Ok(output) => {
            let parsed_count = output.torrents.len();
            let sample = output
                .torrents
                .into_iter()
                .take(SAMPLE_LIMIT)
                .map(|t| DryRunSampleItem {
                    name: t.name,
                    magnet_hash: t.magnet_hash,
                    magnet_url: t.magnet_url,
                    size_in_bytes: t.size_in_bytes,
                    seeders: t.seeders,
                    leechers: t.leechers,
                    category_id: t.category_id,
                    category: taxonomy::by_id(t.category_id)
                        .map(|c| c.name)
                        .unwrap_or("Other"),
                    published_at: t.published_at,
                    canonical_url: t.canonical_url,
                })
                .collect();

            Ok(Json(TestSiteResponse {
                ok: true,
                latency_ms: output.latency_ms,
                raw_count: output.raw_count,
                parsed_count,
                sample,
                warnings: output.warnings,
                error: None,
            }))
        }
        Err(err) => Ok(Json(TestSiteResponse {
            ok: false,
            latency_ms: started.elapsed().as_millis() as u64,
            raw_count: 0,
            parsed_count: 0,
            sample: Vec::new(),
            warnings: Vec::new(),
            error: Some(err.to_string()),
        })),
    }
}

/// `GET /api/v1/admin/api-keys`
pub async fn list_api_keys(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<ApiKeyDto>>, ApiError> {
    require_admin(&state, &headers, false, None).await?;

    let records = state
        .store
        .blocking(|s| Ok(auth::list_api_keys(&s)))
        .await??;

    Ok(Json(records.into_iter().map(ApiKeyDto::from).collect()))
}

/// `POST /api/v1/admin/api-keys`
pub async fn create_api_key(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    headers: HeaderMap,
    Json(body): Json<CreateApiKeyRequest>,
) -> Result<(StatusCode, Json<CreateApiKeyResponse>), ApiError> {
    require_admin(&state, &headers, true, connect_info).await?;

    let mut parsed_scopes = Vec::with_capacity(body.scopes.len());
    for raw in &body.scopes {
        let scope = ApiScope::from_str(raw)?;
        parsed_scopes.push(scope);
    }

    let created = state
        .store
        .blocking(move |s| Ok(auth::create_api_key(&s, &body.name, &parsed_scopes)))
        .await??;

    Ok((
        StatusCode::CREATED,
        Json(CreateApiKeyResponse {
            record: ApiKeyDto::from(created.record),
            raw_key: created.raw_key,
        }),
    ))
}

/// `DELETE /api/v1/admin/api-keys/{id}`
pub async fn revoke_api_key(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    Path(id): Path<u64>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_admin(&state, &headers, true, connect_info).await?;

    let revoked = state
        .store
        .blocking(move |s| Ok(auth::revoke_api_key(&s, id)))
        .await??;

    if !revoked {
        return Err(ApiError::not_found("api key not found"));
    }

    Ok(Json(serde_json::json!({ "revoked": true })))
}

/// `GET /api/v1/admin/settings`
pub async fn get_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<AdminSettingsDto>, ApiError> {
    require_admin(&state, &headers, false, None).await?;

    let dto = state.store.blocking(|s| load_settings_dto(&s)).await?;

    Ok(Json(dto))
}

/// `PUT /api/v1/admin/settings`
pub async fn put_settings(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    headers: HeaderMap,
    Json(body): Json<UpdateAdminSettingsRequest>,
) -> Result<Json<AdminSettingsDto>, ApiError> {
    require_admin(&state, &headers, true, connect_info).await?;

    if let Some(ref proxy) = body.global_proxy {
        let trimmed = proxy.trim();
        if !trimmed.is_empty() {
            net_safety::validate_proxy_or_sidecar_url(trimmed)
                .map_err(|err| ApiError::bad_request(format!("invalid global_proxy: {err}")))?;
        }
    }

    if let Some(ref fs_url) = body.default_flaresolverr_url {
        let trimmed = fs_url.trim();
        if !trimmed.is_empty() {
            net_safety::validate_flaresolverr_url(trimmed).map_err(|err| {
                ApiError::bad_request(format!("invalid default_flaresolverr_url: {err}"))
            })?;
        }
    }

    let dto = state
        .store
        .blocking(move |s| {
            if let Some(val) = body.public_ui {
                s.set_app_setting("public_ui", if val { "true" } else { "false" })?;
            }
            if let Some(val) = body.require_torznab_api_key {
                s.set_app_setting(
                    "require_torznab_api_key",
                    if val { "true" } else { "false" },
                )?;
            }
            if let Some(val) = body.require_json_api_key {
                s.set_app_setting("require_json_api_key", if val { "true" } else { "false" })?;
            }
            if let Some(val) = body.global_proxy {
                s.set_app_setting("global_proxy", val.trim())?;
            }
            if let Some(val) = body.default_flaresolverr_url {
                s.set_app_setting("default_flaresolverr_url", val.trim())?;
            }
            if let Some(val) = body.custom_banned_keywords {
                s.set_app_setting("custom_banned_keywords", val.trim())?;
            }
            load_settings_dto(&s)
        })
        .await?;

    Ok(Json(dto))
}

/// `POST /api/v1/admin/password`
pub async fn change_password(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    headers: HeaderMap,
    Json(body): Json<ChangePasswordRequest>,
) -> Result<Response, ApiError> {
    let admin = require_admin(&state, &headers, true, connect_info).await?;
    let user_id = match admin {
        AdminAuth::Session { user, .. } => user.id,
        AdminAuth::ApiKey(_) => {
            return Err(ApiError::forbidden(
                "password change requires an active user session",
            ));
        }
    };

    state
        .store
        .blocking(move |s| {
            Ok(auth::change_password(
                &s,
                user_id,
                &body.current_password,
                &body.new_password,
            ))
        })
        .await??;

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

/// `GET /api/v1/admin/storage`
pub async fn get_storage(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<AdminStorageResponse>, ApiError> {
    require_admin(&state, &headers, false, None).await?;

    let cfg = state.config.clone();
    let (usage, (non_dht, dht), tantivy_docs) = state
        .store
        .blocking(move |s| {
            let usage = backup::storage_usage(&cfg);
            let counts = torrents::count_torrents(&s)?;
            let docs = s.check_index_health()?;
            Ok((usage, counts, docs))
        })
        .await?;

    Ok(Json(AdminStorageResponse {
        db_dir: state.config.db_dir.display().to_string(),
        index_dir: state.config.index_dir.display().to_string(),
        sites_dir: state.config.sites_dir.display().to_string(),
        backup_dir: state.config.backup_dir.display().to_string(),
        usage,
        counts: StorageCountsDto { non_dht, dht },
        tantivy_docs,
    }))
}

/// `GET /api/v1/admin/backup?mode=full|config`
pub async fn export_backup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<BackupQuery>,
) -> Result<Response, ApiError> {
    require_admin(&state, &headers, false, None).await?;

    let mode_raw = query
        .mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("full");
    let (mode, mode_label) = match mode_raw.to_ascii_lowercase().as_str() {
        "full" => (BackupMode::Full, "full"),
        "config" | "config_only" => (BackupMode::ConfigOnly, "config"),
        other => {
            return Err(ApiError::bad_request(format!(
                "invalid backup mode {other:?}"
            )))
        }
    };

    let (tx, rx) =
        tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(BACKUP_CHANNEL_CAPACITY);
    let store = state.store.clone();
    tokio::task::spawn_blocking(move || {
        let tx_err = tx.clone();
        let mut writer = ChannelWriter::new(tx);
        let res = backup::export_backup(&store, mode, &mut writer).and_then(|stats| {
            std::io::Write::flush(&mut writer)?;
            Ok(stats)
        });
        if let Err(err) = res {
            tracing::error!(error = %err, "streaming backup export failed");
            let _ = tx_err.blocking_send(Err(std::io::Error::other("backup export failed")));
        }
    });

    let disposition = format!("attachment; filename=\"neodymium-{mode_label}.ndbak.gz\"");
    let resp = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "application/gzip")
        .header(CONTENT_DISPOSITION, disposition)
        .body(axum::body::Body::from_stream(ChannelStream(rx)))
        .map_err(|err| {
            tracing::error!(error = %err, "failed to build backup response");
            ApiError::internal("failed to build backup response")
        })?;

    Ok(resp)
}

/// `POST /api/v1/admin/restore`
pub async fn import_backup(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<RestoreStats>, ApiError> {
    require_admin(&state, &headers, true, connect_info).await?;

    if body.is_empty() {
        return Err(ApiError::bad_request("restore payload must not be empty"));
    }

    let registry = state.registry.clone();
    let stats = state
        .store
        .blocking(move |s| {
            let stats = backup::import_backup(&s, Cursor::new(body))?;
            if let Err(err) = registry.reload_from_disk() {
                tracing::warn!(error = %err, "failed to reload site registry after restore");
            }
            Ok(stats)
        })
        .await
        .map_err(|err| match err {
            crate::db::DbError::InvalidRecord(msg) => ApiError::bad_request(msg),
            crate::db::DbError::Json(e) => {
                ApiError::bad_request(format!("invalid backup json: {e}"))
            }
            crate::db::DbError::Io(e) => ApiError::bad_request(format!("invalid gzip stream: {e}")),
            other => ApiError::from(other),
        })?;

    Ok(Json(stats))
}

/// `POST /api/v1/admin/reindex`
pub async fn reindex(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_admin(&state, &headers, true, connect_info).await?;

    let reindexed = state
        .store
        .blocking(|s| torrents::rebuild_tantivy_index(&s))
        .await?;

    Ok(Json(serde_json::json!({ "reindexed": reindexed })))
}

struct ChannelStream(tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>);

impl futures_util::stream::Stream for ChannelStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

struct ChannelWriter {
    tx: tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>,
    buf: Vec<u8>,
}

impl ChannelWriter {
    fn new(tx: tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>) -> Self {
        Self {
            tx,
            buf: Vec::with_capacity(BACKUP_CHUNK_BYTES),
        }
    }

    fn send_buf(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = std::mem::replace(&mut self.buf, Vec::with_capacity(BACKUP_CHUNK_BYTES));
        self.tx
            .blocking_send(Ok(Bytes::from(chunk)))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "client disconnected"))
    }
}

impl std::io::Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let mut remaining = data;
        while !remaining.is_empty() {
            let space = BACKUP_CHUNK_BYTES.saturating_sub(self.buf.len());
            if space == 0 {
                self.send_buf()?;
                continue;
            }
            let take = remaining.len().min(space);
            self.buf.extend_from_slice(&remaining[..take]);
            remaining = &remaining[take..];
            if self.buf.len() >= BACKUP_CHUNK_BYTES {
                self.send_buf()?;
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.send_buf()
    }
}

fn load_settings_dto(store: &crate::db::Store) -> Result<AdminSettingsDto, crate::db::DbError> {
    let public_ui = store.get_app_setting("public_ui")?.as_deref() == Some("true");
    let require_torznab_api_key =
        store.get_app_setting("require_torznab_api_key")?.as_deref() != Some("false");
    let require_json_api_key =
        store.get_app_setting("require_json_api_key")?.as_deref() != Some("false");
    let global_proxy = store.get_app_setting("global_proxy")?.unwrap_or_default();
    let default_flaresolverr_url = store
        .get_app_setting("default_flaresolverr_url")?
        .unwrap_or_default();
    let custom_banned_keywords = store
        .get_app_setting("custom_banned_keywords")?
        .unwrap_or_default();

    Ok(AdminSettingsDto {
        public_ui,
        require_torznab_api_key,
        require_json_api_key,
        global_proxy,
        default_flaresolverr_url,
        custom_banned_keywords,
    })
}
