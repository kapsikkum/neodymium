use std::collections::BTreeSet;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::header::{
    AUTHORIZATION, CONTENT_TYPE, COOKIE, HOST, ORIGIN, RETRY_AFTER, SET_COOKIE,
};
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::watch;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::auth::LoginRateLimiter;
use crate::config::Config;
use crate::db::{SourceRecord, Store, TorrentFile};
use crate::dht::node::BoxFuture;
use crate::dht::{DhtRunner, Transport};
use crate::search::SearchCoordinator;
use crate::sites::{SiteHttpClient, SitePacer, SiteRegistry};
use crate::torrents::{self, NewTorrent, OutboxCommitterHandle};
use crate::web::{build_router, AppState};

struct NoopTransport;

impl Transport for NoopTransport {
    fn send_to<'a>(&'a self, buf: &'a [u8], _addr: SocketAddr) -> BoxFuture<'a, io::Result<usize>> {
        let len = buf.len();
        Box::pin(async move { Ok(len) })
    }

    fn recv_from<'a>(
        &'a self,
        _buf: &'a mut [u8],
    ) -> BoxFuture<'a, io::Result<(usize, SocketAddr)>> {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Err(io::Error::new(io::ErrorKind::TimedOut, "noop"))
        })
    }
}

struct TestHarness {
    _dir: TempDir,
    state: AppState,
    router: Router,
    comm_stop: watch::Sender<bool>,
    committer: OutboxCommitterHandle,
}

impl TestHarness {
    async fn new() -> Self {
        let dir = TempDir::new().expect("create tempdir");
        let root = dir.path();
        let cfg = Config {
            data_dir: root.to_path_buf(),
            db_dir: root.join("db"),
            index_dir: root.join("index"),
            sites_dir: root.join("sites"),
            backup_dir: root.join("backups"),
            bind_addr: "127.0.0.1:4000".parse().unwrap(),
            dht_port: 0,
            dht_bind_ip: "127.0.0.1".parse().unwrap(),
            admin_user: None,
            admin_password: None,
            trusted_proxies: Vec::new(),
            cookie_secure: false,
        };
        std::fs::create_dir_all(&cfg.sites_dir).unwrap();
        std::fs::create_dir_all(&cfg.backup_dir).unwrap();

        let store = Store::open(&cfg.db_dir, &cfg.index_dir).expect("open store");
        let registry =
            SiteRegistry::open(store.clone(), cfg.sites_dir.clone()).expect("open registry");
        for site in registry.list_definitions() {
            registry
                .set_enabled(&site.slug, false)
                .expect("disable builtin");
        }

        let http_client = SiteHttpClient::new_allow_private();
        let pacer = SitePacer::new();
        let search = Arc::new(SearchCoordinator::with_limits(
            store.clone(),
            registry.clone(),
            http_client.clone(),
            pacer.clone(),
            Duration::from_secs(300),
            Duration::from_secs(5),
        ));

        let (comm_stop, comm_rx) = watch::channel(false);
        let committer =
            torrents::spawn_outbox_committer(store.clone(), Duration::from_secs(2), 100, comm_rx);

        let transport_factory = Arc::new(|| Ok(Arc::new(NoopTransport) as Arc<dyn Transport>));
        let dht = Arc::new(
            DhtRunner::start_offline(store.clone(), committer.clone(), transport_factory, vec![])
                .await,
        );

        let state = AppState::new(
            cfg,
            store,
            registry,
            search,
            dht,
            LoginRateLimiter::new(),
            http_client,
            pacer,
        );
        let router = build_router(state.clone());

        Self {
            _dir: dir,
            state,
            router,
            comm_stop,
            committer,
        }
    }

    async fn shutdown(self) {
        self.state.dht.shutdown().await;
        let _ = self.comm_stop.send(true);
        self.committer.wait_stopped().await;
    }

    async fn send(&self, req: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let resp = self
            .router
            .clone()
            .oneshot(req)
            .await
            .expect("oneshot request");
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = resp
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes()
            .to_vec();
        (status, headers, body)
    }

    async fn setup_admin(&self) -> (String, String, String) {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/auth/setup")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "username": "admin",
                    "password": "correct-horse-password"
                })
                .to_string(),
            ))
            .unwrap();
        let (status, headers, body) = self.send(req).await;
        assert_eq!(status, StatusCode::OK);
        let cookie = extract_cookie_pair(&headers).expect("session cookie");
        let json_body: Value = serde_json::from_slice(&body).unwrap();
        let csrf = json_body["csrf_token"].as_str().unwrap().to_string();
        let api_key = json_body["initial_api_key"].as_str().unwrap().to_string();
        (cookie, csrf, api_key)
    }

    async fn seed_source(&self, slug: &str, name: &str) -> SourceRecord {
        let slug = slug.to_string();
        let name = name.to_string();
        self.state
            .store
            .blocking(move |s| {
                s.upsert_source(&SourceRecord {
                    id: 0,
                    slug,
                    name,
                    kind: "site".to_string(),
                    url: Some("https://example.test".to_string()),
                    enabled: false,
                    definition_yaml: None,
                    is_builtin: false,
                    created_at: 0,
                    updated_at: 0,
                })
            })
            .await
            .unwrap()
    }
}

fn extract_cookie_pair(headers: &axum::http::HeaderMap) -> Option<String> {
    for val in headers.get_all(SET_COOKIE) {
        let s = val.to_str().ok()?;
        if s.starts_with("nd_session=") {
            return Some(s.split(';').next()?.to_string());
        }
    }
    None
}

fn assert_security_headers(headers: &axum::http::HeaderMap) {
    assert!(headers.get("content-security-policy").is_some());
    assert_eq!(
        headers
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        headers.get("x-frame-options").and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    assert_eq!(
        headers.get("referrer-policy").and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );
}

#[tokio::test]
async fn healthz_security_headers_and_spa_fallback() {
    let app = TestHarness::new().await;

    let (status, headers, body) = app
        .send(
            Request::builder()
                .uri("/healthz")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_security_headers(&headers);
    let parsed: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(parsed["status"], "ok");

    let (status, headers, body) = app
        .send(
            Request::builder()
                .uri("/torrents/42")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_security_headers(&headers);
    assert!(String::from_utf8_lossy(&body).contains("Neodymium"));

    let (status, headers, _) = app
        .send(
            Request::builder()
                .uri("/api/does-not-exist")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_security_headers(&headers);

    app.shutdown().await;
}

#[tokio::test]
async fn auth_setup_private_mode_csrf_rate_limit_and_https_cookie() {
    let app = TestHarness::new().await;

    // Private mode blocks unauthenticated reads.
    let (status, _, _) = app
        .send(
            Request::builder()
                .uri("/api/v1/torrents")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, body) = app
        .send(
            Request::builder()
                .uri("/api/v1/auth/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let st: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(st["initialized"], false);
    assert_eq!(st["authenticated"], false);
    assert_eq!(st["public_ui"], false);

    // Invalid password rejected with 400.
    let (status, _, _) = app
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/setup")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"username":"admin","password":"123"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // First setup succeeds and sets HttpOnly cookie (not Secure over plain HTTP).
    let (status, headers, body) = app
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/setup")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"username":"admin","password":"super-secret-password"}).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let set_cookie = headers
        .get(SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Lax"));
    assert!(!set_cookie.contains("Secure"));
    let cookie = extract_cookie_pair(&headers).unwrap();
    let setup_json: Value = serde_json::from_slice(&body).unwrap();
    let csrf = setup_json["csrf_token"].as_str().unwrap().to_string();
    assert!(setup_json["initial_api_key"]
        .as_str()
        .unwrap()
        .starts_with("nd_"));

    // Second setup is blocked with 409 Conflict.
    let (status, _, _) = app
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/setup")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"username":"other","password":"super-secret-password"}).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Authenticated read succeeds.
    let (status, _, _) = app
        .send(
            Request::builder()
                .uri("/api/v1/torrents")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // Admin mutation without CSRF fails with 403.
    let (status, _, _) = app
        .send(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/v1/admin/settings")
                .header(COOKIE, &cookie)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"public_ui":false}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Cross-origin Origin header fails with 403 even with valid CSRF.
    let (status, _, _) = app
        .send(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/v1/admin/settings")
                .header(COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .header(HOST, "neodymium.local")
                .header(ORIGIN, "https://evil.example")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"public_ui":false}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Valid CSRF + matching Origin succeeds with 200.
    let (status, _, _) = app
        .send(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/v1/admin/settings")
                .header(COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .header(HOST, "neodymium.local")
                .header(ORIGIN, "https://neodymium.local")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"public_ui":false}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // Logout revokes session.
    let (status, _, _) = app
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/logout")
                .header(COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = app
        .send(
            Request::builder()
                .uri("/api/v1/torrents")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Login over X-Forwarded-Proto: https sets Secure cookie.
    let (status, headers, _) = app
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/login")
                .header("x-forwarded-proto", "https")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"username":"admin","password":"super-secret-password"}).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let https_cookie = headers.get(SET_COOKIE).unwrap().to_str().unwrap();
    assert!(https_cookie.contains("Secure"));

    // Rate limiter triggers 429 with Retry-After after 5 failed attempts.
    for _ in 0..5 {
        let (st_fail, _, _) = app
            .send(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/auth/login")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"username":"admin","password":"wrong"}"#))
                    .unwrap(),
            )
            .await;
        assert_eq!(st_fail, StatusCode::UNAUTHORIZED);
    }

    let (status, headers, _) = app
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/login")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"username":"admin","password":"wrong"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.get(RETRY_AFTER).is_some());

    app.shutdown().await;
}

#[tokio::test]
async fn torznab_caps_errors_placeholder_search_and_xml_escaping() {
    let app = TestHarness::new().await;
    let (_, _, api_key) = app.setup_admin().await;

    // Missing API key -> HTTP 200 XML error 100.
    let (status, headers, body) = app
        .send(
            Request::builder()
                .uri("/api?t=caps")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers
        .get(CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .contains("application/xml"));
    let body_str = String::from_utf8(body).unwrap();
    assert!(body_str.contains(r#"<error code="100""#));

    // Missing t -> error 200.
    let (status, _, body) = app
        .send(
            Request::builder()
                .uri(format!("/api?apikey={api_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8(body)
        .unwrap()
        .contains(r#"<error code="200""#));

    // Unavailable func -> error 203.
    let (status, _, body) = app
        .send(
            Request::builder()
                .uri(format!("/api?t=details&apikey={api_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8(body)
        .unwrap()
        .contains(r#"<error code="203""#));

    // Unknown func -> error 202.
    let (status, _, body) = app
        .send(
            Request::builder()
                .uri(format!("/api?t=unknownfunc&apikey={api_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8(body)
        .unwrap()
        .contains(r#"<error code="202""#));

    // Caps with case-insensitive param and X-Api-Key header.
    let (status, _, body) = app
        .send(
            Request::builder()
                .uri("/api/torznab?T=CAPS")
                .header("x-api-key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let caps = String::from_utf8(body).unwrap();
    assert!(caps.contains(r#"<server title="Neodymium"/>"#));
    assert!(caps.contains(r#"supportedParams="q,season,ep""#));
    assert!(caps.contains(r#"<subcat id="5040" name="TV/HD"/>"#));

    // Empty search (Prowlarr Test) on fresh DB returns placeholder item.
    let (status, _, body) = app
        .send(
            Request::builder()
                .uri(format!("/api?t=search&apikey={api_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let placeholder = String::from_utf8(body).unwrap();
    assert!(placeholder.contains("Neodymium has nothing indexed in these categories yet"));
    assert!(placeholder.contains("neodymium-placeholder-all"));
    assert!(placeholder.contains(r#"<torznab:attr name="seeders" value="0"/>"#));
    assert!(placeholder.contains(r#"<torznab:attr name="peers" value="0"/>"#));

    // Unsupported ID-only search -> empty RSS feed.
    let (status, _, body) = app
        .send(
            Request::builder()
                .uri(format!("/api?t=tvsearch&imdbid=tt1234567&apikey={api_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let empty_id = String::from_utf8(body).unwrap();
    assert!(empty_id.contains(r#"<newznab:response offset="0" total="0"/>"#));
    assert!(!empty_id.contains("<item>"));

    // Unknown cat -> empty RSS feed.
    let (status, _, body) = app
        .send(
            Request::builder()
                .uri(format!("/api?t=search&q=dune&cat=99999&apikey={api_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let empty_cat = String::from_utf8(body).unwrap();
    assert!(empty_cat.contains(r#"<newznab:response offset="0" total="0"/>"#));
    assert!(!empty_cat.contains("<item>"));

    // Index real torrents including illegal XML control chars + TV episodes.
    let src = app.seed_source("test-site", "Test Site").await;
    let h1 = "11".repeat(20);
    let h2 = "22".repeat(20);
    let h3 = "33".repeat(20);
    app.state
        .store
        .blocking(move |s| {
            torrents::index_torrents(
                &s,
                vec![
                    NewTorrent {
                        magnet_hash: h1.clone(),
                        magnet_url: format!("magnet:?xt=urn:btih:{h1}&dn=Dune"),
                        name: "\u{0007}Dune\u{000B} Part Two & <4K>".to_string(),
                        description: None,
                        canonical_url: None,
                        published_at: 1_712_378_383,
                        size_in_bytes: 5_000_000,
                        seeders: Some(42),
                        leechers: Some(8),
                        category_id: 2040,
                        source_id: src.id,
                        is_dht: false,
                        files: Vec::new(),
                    },
                    NewTorrent {
                        magnet_hash: h2.clone(),
                        magnet_url: format!("magnet:?xt=urn:btih:{h2}"),
                        name: "Severance S01E02 1080p".to_string(),
                        description: None,
                        canonical_url: None,
                        published_at: 1_712_378_400,
                        size_in_bytes: 2_000_000,
                        seeders: Some(15),
                        leechers: Some(3),
                        category_id: 5040,
                        source_id: src.id,
                        is_dht: false,
                        files: Vec::new(),
                    },
                    NewTorrent {
                        magnet_hash: h3.clone(),
                        magnet_url: format!("magnet:?xt=urn:btih:{h3}"),
                        name: "Daily Show 2024.04.06 720p".to_string(),
                        description: None,
                        canonical_url: None,
                        published_at: 1_712_378_500,
                        size_in_bytes: 1_000_000,
                        seeders: Some(9),
                        leechers: Some(1),
                        category_id: 5030,
                        source_id: src.id,
                        is_dht: false,
                        files: Vec::new(),
                    },
                ],
            )
        })
        .await
        .unwrap();

    // Search returns real item with stripped control chars, XML escaping, and all Torznab attrs.
    let (status, _, body) = app
        .send(
            Request::builder()
                .uri(format!("/api?t=search&q=Dune&apikey={api_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let rss = String::from_utf8(body).unwrap();
    assert!(!rss.contains('\u{0007}'));
    assert!(!rss.contains('\u{000B}'));
    assert!(rss.contains("<title>Dune Part Two &amp; &lt;4K&gt;</title>"));
    assert!(rss.contains(r#"<torznab:attr name="category" value="2000"/>"#));
    assert!(rss.contains(r#"<torznab:attr name="category" value="2040"/>"#));
    assert!(rss.contains(r#"<torznab:attr name="seeders" value="42"/>"#));
    assert!(rss.contains(r#"<torznab:attr name="peers" value="50"/>"#));
    assert!(rss.contains(r#"<torznab:attr name="downloadvolumefactor" value="0"/>"#));
    assert!(rss.contains(r#"<torznab:attr name="uploadvolumefactor" value="1"/>"#));
    assert!(rss.contains("type=\"application/x-bittorrent\""));
    assert!(rss.contains("+0000</pubDate>"));

    // tvsearch S01E02 formatting
    let (status, _, body) = app
        .send(
            Request::builder()
                .uri(format!(
                    "/api?t=tvsearch&q=Severance&season=1&ep=2&apikey={api_key}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8(body)
        .unwrap()
        .contains("Severance S01E02 1080p"));

    // tvsearch daily YYYY.MM.DD formatting
    let (status, _, body) = app
        .send(
            Request::builder()
                .uri(format!(
                    "/api?t=tvsearch&q=Daily+Show&season=2024&ep=04/06&apikey={api_key}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8(body)
        .unwrap()
        .contains("Daily Show 2024.04.06 720p"));

    app.shutdown().await;
}

#[tokio::test]
async fn magnetissimo_json_api_enforces_auth_and_returns_exact_shape() {
    let app = TestHarness::new().await;
    let (_, _, api_key) = app.setup_admin().await;
    let src = app.seed_source("leet", "1337x").await;

    let h_non_dht = "aa".repeat(20);
    let h_dht = "bb".repeat(20);
    app.state
        .store
        .blocking(move |s| {
            torrents::index_torrents(
                &s,
                vec![
                    NewTorrent {
                        magnet_hash: h_non_dht.clone(),
                        magnet_url: format!("magnet:?xt=urn:btih:{h_non_dht}"),
                        name: "Dune 2021 2160p".to_string(),
                        description: Some("HDR release".to_string()),
                        canonical_url: Some("https://example.test/dune".to_string()),
                        published_at: 1_712_378_383,
                        size_in_bytes: 12_345_678,
                        seeders: Some(100),
                        leechers: Some(12),
                        category_id: 2045,
                        source_id: src.id,
                        is_dht: false,
                        files: Vec::new(),
                    },
                    NewTorrent {
                        magnet_hash: h_dht.clone(),
                        magnet_url: format!("magnet:?xt=urn:btih:{h_dht}"),
                        name: "DHT Noise Release".to_string(),
                        description: None,
                        canonical_url: None,
                        published_at: 1_712_378_500,
                        size_in_bytes: 1000,
                        seeders: Some(1),
                        leechers: Some(0),
                        category_id: 8000,
                        source_id: 1,
                        is_dht: true,
                        files: Vec::new(),
                    },
                ],
            )
        })
        .await
        .unwrap();

    // Unauthenticated rejected with 401.
    let (status, _, _) = app
        .send(
            Request::builder()
                .uri("/api/latest")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // /api/latest returns non-DHT only with exact 13 fields.
    let (status, _, body) = app
        .send(
            Request::builder()
                .uri(format!("/api/latest?apikey={api_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_slice(&body).unwrap();
    let items = parsed["data"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    let obj = items[0].as_object().unwrap();
    let keys: BTreeSet<&str> = obj.keys().map(|k| k.as_str()).collect();
    let expected: BTreeSet<&str> = [
        "id",
        "name",
        "description",
        "canonical_url",
        "published_at",
        "seeders",
        "leechers",
        "size_in_bytes",
        "magnet_hash",
        "magnet_url",
        "category",
        "category_id",
        "source",
    ]
    .into_iter()
    .collect();
    assert_eq!(keys, expected);
    assert_eq!(obj["published_at"], "2024-04-06T04:39:43Z");
    assert_eq!(obj["category"], "Movies/UHD");
    assert_eq!(obj["source"], "1337x");

    // /api/search/{term} with Bearer token.
    let (status, _, body) = app
        .send(
            Request::builder()
                .uri("/api/search/dune")
                .header(AUTHORIZATION, format!("Bearer {api_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let search_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(search_json["data"].as_array().unwrap().len(), 1);

    app.shutdown().await;
}

#[tokio::test]
async fn torrent_detail_view_patch_meta_and_search_filters() {
    let app = TestHarness::new().await;
    let (cookie, csrf, _) = app.setup_admin().await;
    let src = app.seed_source("yts", "YTS").await;

    let h = "cc".repeat(20);
    let recs = app
        .state
        .store
        .blocking(move |s| {
            torrents::index_torrents(
                &s,
                vec![NewTorrent {
                    magnet_hash: h.clone(),
                    magnet_url: format!("magnet:?xt=urn:btih:{h}"),
                    name: "Arrival 2016 1080p".to_string(),
                    description: Some("Sci-fi film".to_string()),
                    canonical_url: None,
                    published_at: 1_712_000_000,
                    size_in_bytes: 2_000_000_000,
                    seeders: Some(55),
                    leechers: Some(4),
                    category_id: 2040,
                    source_id: src.id,
                    is_dht: false,
                    files: vec![TorrentFile {
                        path: "Arrival.2016.mkv".to_string(),
                        size: 2_000_000_000,
                    }],
                }],
            )
        })
        .await
        .unwrap();
    let tid = recs[0].id;

    // Meta endpoint.
    let (status, _, body) = app
        .send(
            Request::builder()
                .uri("/api/v1/meta")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let meta: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(meta["counts"]["non_dht"], 1);
    assert_eq!(meta["categories"].as_array().unwrap().len(), 8);

    // Search with DSL + filters.
    let (status, _, body) = app
        .send(
            Request::builder()
                .uri("/api/v1/torrents?q=Arrival&category=2000&sources=yts&min_seeders=10&sort=seeders&dir=desc")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(list["total"], 1);
    assert_eq!(list["items"][0]["id"], tid);
    assert!(list["items"][0].get("risk").is_none());

    // Detail view increments view_count and logs "viewed".
    let (status, _, body) = app
        .send(
            Request::builder()
                .uri(format!("/api/v1/torrents/{tid}"))
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let detail: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(detail["view_count"], 1);
    assert!(detail.get("risk").is_none());
    assert!(detail["event_log"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "viewed"));

    // PATCH updates metadata and logs "edited".
    let (status, _, body) = app
        .send(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/api/v1/torrents/{tid}"))
                .header(COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "name": "Arrival 2016 Remastered 2160p",
                        "category_id": 2045
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let patched: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(patched["name"], "Arrival 2016 Remastered 2160p");
    assert_eq!(patched["category_id"], 2045);
    assert_eq!(patched["category"], "Movies/UHD");
    assert!(patched["event_log"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "edited"));

    app.shutdown().await;
}

#[tokio::test]
async fn torrent_risk_metadata_is_exposed_when_flagged() {
    let app = TestHarness::new().await;
    let (cookie, _, _) = app.setup_admin().await;
    let src = app.seed_source("yts", "YTS").await;

    let h = "ab".repeat(20);
    let recs = app
        .state
        .store
        .blocking(move |s| {
            torrents::index_torrents(
                &s,
                vec![NewTorrent {
                    magnet_hash: h.clone(),
                    magnet_url: format!("magnet:?xt=urn:btih:{h}"),
                    name: "Film.2024.1080p".to_string(),
                    description: None,
                    canonical_url: None,
                    published_at: 1_712_000_000,
                    size_in_bytes: 2_000_000_000,
                    seeders: Some(10),
                    leechers: Some(1),
                    category_id: 2040,
                    source_id: src.id,
                    is_dht: false,
                    files: vec![
                        TorrentFile {
                            path: "Film.2024.1080p.mkv".to_string(),
                            size: 2_000_000_000,
                        },
                        TorrentFile {
                            path: "Codec.Installer.exe".to_string(),
                            size: 5_000_000,
                        },
                    ],
                }],
            )
        })
        .await
        .unwrap();
    let tid = recs[0].id;

    let (status, _, body) = app
        .send(
            Request::builder()
                .uri("/api/v1/torrents")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(list["items"][0]["id"], tid);
    let reasons = list["items"][0]["risk"]["reasons"].as_array().unwrap();
    assert!(reasons
        .iter()
        .any(|r| r == "Program or script inside a video torrent"));
    let files = list["items"][0]["risk"]["files"].as_array().unwrap();
    assert!(files.iter().any(|f| f == "Codec.Installer.exe"));

    let (status, _, body) = app
        .send(
            Request::builder()
                .uri(format!("/api/v1/torrents/{tid}"))
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let detail: Value = serde_json::from_slice(&body).unwrap();
    assert!(detail["risk"]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r == "Program or script inside a video torrent"));
    assert!(detail["risk"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f == "Codec.Installer.exe"));

    app.shutdown().await;
}

#[tokio::test]
async fn admin_sites_keys_settings_backup_restore_reindex_and_password() {
    let app = TestHarness::new().await;
    let (cookie, csrf, _) = app.setup_admin().await;

    // Mock site server for dry-run test and SSE search.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "name": "Matrix 1999 1080p",
                "info_hash": "0123456789abcdef0123456789abcdef01234567",
                "size": 4096,
                "seeders": 33
            }
        ])))
        .mount(&server)
        .await;

    let site_yaml = format!(
        r#"slug: mock_site
name: Mock Site
base_url: {uri}
enabled: true
pacing:
  max_concurrency: 2
  min_interval_ms: 0
  timeout_secs: 5
request:
  method: GET
  url: "{{{{base_url}}}}/search?q={{{{query_encoded}}}}"
response:
  format: json
fields:
  name:
    selector: name
  magnet_hash:
    selector: info_hash
  size_in_bytes:
    selector: size
    transforms: [parse_int]
  seeders:
    selector: seeders
    transforms: [parse_int]
categories:
  fallback: 2000
  map: {{}}
"#,
        uri = server.uri()
    );

    // Dry-run site test writes nothing to DB.
    let (status, _, body) = app
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/admin/sites/test")
                .header(COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "yaml": site_yaml, "query": "matrix" }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let test_res: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(test_res["ok"], true);
    assert_eq!(test_res["parsed_count"], 1);
    assert_eq!(test_res["sample"].as_array().unwrap().len(), 1);
    let (non_dht, dht) = app
        .state
        .store
        .blocking(|s| torrents::count_torrents(&s))
        .await
        .unwrap();
    assert_eq!((non_dht, dht), (0, 0));

    // Create site -> 201.
    let (status, _, _) = app
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/admin/sites")
                .header(COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "yaml": site_yaml }).to_string()))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);

    // SSE search streams snapshot + update(SearchComplete) and indexes result.
    let (status, headers, body) = app
        .send(
            Request::builder()
                .uri("/api/v1/events/search?q=matrix")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers
        .get(CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .contains("text/event-stream"));
    let sse_text = String::from_utf8(body).unwrap();
    assert!(sse_text.contains("event: snapshot"));
    assert!(sse_text.contains("event: update"));
    assert!(sse_text.contains("search_complete"));

    // Create Admin API key & use it without CSRF.
    let (status, _, body) = app
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/admin/api-keys")
                .header(COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"name":"cli","scopes":["admin"]}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let created_key: Value = serde_json::from_slice(&body).unwrap();
    let admin_raw_key = created_key["raw_key"].as_str().unwrap().to_string();
    let key_id = created_key["record"]["id"].as_u64().unwrap();

    // Settings validation: bad proxy -> 400, valid proxy -> 200 (using Admin API key, CSRF exempt).
    let (status, _, _) = app
        .send(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/v1/admin/settings")
                .header("x-api-key", &admin_raw_key)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"global_proxy":"ftp://bad"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _, body) = app
        .send(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/v1/admin/settings")
                .header("x-api-key", &admin_raw_key)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"public_ui":true,"global_proxy":"socks5://127.0.0.1:1080"}"#,
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let settings_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(settings_json["public_ui"], true);
    assert_eq!(settings_json["global_proxy"], "socks5://127.0.0.1:1080");

    // Storage endpoint.
    let (status, _, body) = app
        .send(
            Request::builder()
                .uri("/api/v1/admin/storage")
                .header("x-api-key", &admin_raw_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let storage: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(storage["counts"]["non_dht"], 1);
    assert_eq!(storage["tantivy_docs"], 1);

    // Backup download -> restore into a second fresh TestHarness -> reindex.
    let (status, headers, backup_bytes) = app
        .send(
            Request::builder()
                .uri("/api/v1/admin/backup?mode=full")
                .header("x-api-key", &admin_raw_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(CONTENT_TYPE).unwrap().to_str().unwrap(),
        "application/gzip"
    );
    assert!(headers
        .get("content-disposition")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("neodymium-full.ndbak.gz"));

    let app2 = TestHarness::new().await;
    let (cookie2, csrf2, _) = app2.setup_admin().await;
    let (status, _, body) = app2
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/admin/restore")
                .header(COOKIE, &cookie2)
                .header("x-csrf-token", &csrf2)
                .body(Body::from(backup_bytes))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let restore_stats: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(restore_stats["torrents"], 1);
    assert_eq!(restore_stats["reindexed"], 1);

    // Restoring users invalidates pre-restore sessions; old cookie must be rejected.
    let (status, _, _) = app2
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/admin/reindex")
                .header(COOKIE, &cookie2)
                .header("x-csrf-token", &csrf2)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Re-authenticate with restored admin credentials, then reindex.
    let (status, login_hdrs, login_body) = app2
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/login")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "username": "admin",
                        "password": "correct-horse-password"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let cookie2 = extract_cookie_pair(&login_hdrs).expect("re-login cookie");
    let login_json: Value = serde_json::from_slice(&login_body).unwrap();
    let csrf2 = login_json["csrf_token"].as_str().unwrap().to_string();

    let (status, _, body) = app2
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/admin/reindex")
                .header(COOKIE, &cookie2)
                .header("x-csrf-token", &csrf2)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let reindexed: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(reindexed["reindexed"], 1);

    // Revoke API key.
    let (status, _, _) = app
        .send(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/v1/admin/api-keys/{key_id}"))
                .header(COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // Change password revokes session.
    let (status, _, _) = app
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/admin/password")
                .header(COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "current_password": "correct-horse-password",
                        "new_password": "new-even-better-password"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = app
        .send(
            Request::builder()
                .uri("/api/v1/admin/settings")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    app2.shutdown().await;
    app.shutdown().await;
}

#[tokio::test]
async fn dht_status_settings_and_sse_stream() {
    let app = TestHarness::new().await;
    let (cookie, csrf, _) = app.setup_admin().await;

    let (status, _, body) = app
        .send(
            Request::builder()
                .uri("/api/v1/dht/status")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let dht_status: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(dht_status["settings"]["enabled"], false);
    assert_eq!(dht_status["presets"].as_array().unwrap().len(), 4);

    // Enable DHT offline crawler via PUT /api/v1/dht/settings.
    let (status, _, body) = app
        .send(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/v1/dht/settings")
                .header(COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"enabled":true,"preset":"gentle"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let updated: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(updated["stats"]["running"], true);
    assert_eq!(updated["stats"]["preset"], "gentle");

    // Disable DHT before reading SSE stream snapshot, retaining the active preset for re-enable.
    let (status, _, body) = app
        .send(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/v1/dht/settings")
                .header(COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"enabled":false,"preset":"gentle"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let disabled: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(disabled["settings"]["enabled"], false);
    assert_eq!(disabled["settings"]["preset"], "gentle");
    assert_eq!(disabled["stats"]["running"], false);
    assert_eq!(disabled["stats"]["preset"], "off");

    // Check first SSE frame from /api/v1/events/dht without hanging indefinitely.
    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/events/dht")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body();
    let frame = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .expect("initial sse frame")
        .expect("frame option")
        .expect("frame result");
    let data = frame.into_data().expect("data frame");
    let text = String::from_utf8_lossy(&data);
    assert!(text.contains("event: stats"));

    app.shutdown().await;
}

#[tokio::test]
async fn meta_returns_facet_counts_rolled_up_categories_and_live_wire() {
    let app = TestHarness::new().await;
    let (cookie, _, _) = app.setup_admin().await;
    let yts = app.seed_source("yts", "YTS").await;
    let nyaa = app.seed_source("nyaa", "Nyaa").await;

    let mut batch = Vec::new();
    // 8 non-DHT items: 2 in Movies/HD (2040), 1 in Movies/UHD (2045), 1 in Movies root (2000),
    // 4 in TV/Anime (5070).
    let non_dht_specs = [
        (1u8, yts.id, 2040u32, 1_712_000_010i64),
        (2u8, yts.id, 2040u32, 1_712_000_020i64),
        (3u8, yts.id, 2045u32, 1_712_000_030i64),
        (4u8, nyaa.id, 2000u32, 1_712_000_040i64),
        (5u8, nyaa.id, 5070u32, 1_712_000_050i64),
        (6u8, nyaa.id, 5070u32, 1_712_000_060i64),
        (7u8, nyaa.id, 5070u32, 1_712_000_070i64),
        (8u8, nyaa.id, 5070u32, 1_712_000_120i64),
    ];
    for (idx, source_id, category_id, published_at) in non_dht_specs {
        let h = format!("{idx:02x}").repeat(20);
        batch.push(NewTorrent {
            magnet_hash: h.clone(),
            magnet_url: format!("magnet:?xt=urn:btih:{h}"),
            name: format!("Site Release {idx}"),
            description: None,
            canonical_url: None,
            published_at,
            size_in_bytes: 1_000 * u64::from(idx),
            seeders: Some(u32::from(idx) * 10),
            leechers: Some(u32::from(idx)),
            category_id,
            source_id,
            is_dht: false,
            files: Vec::new(),
        });
    }

    // 5 DHT items (source_id = 1) including the newest overall item.
    for idx in 9u8..=13u8 {
        let h = format!("{idx:02x}").repeat(20);
        let published_at = if idx == 13 {
            1_712_000_200
        } else {
            1_712_000_000 + i64::from(idx) * 10
        };
        batch.push(NewTorrent {
            magnet_hash: h.clone(),
            magnet_url: format!("magnet:?xt=urn:btih:{h}"),
            name: format!("DHT Release {idx}"),
            description: None,
            canonical_url: None,
            published_at,
            size_in_bytes: 500 * u64::from(idx),
            seeders: Some(1),
            leechers: Some(0),
            category_id: 4020,
            source_id: 1,
            is_dht: true,
            files: Vec::new(),
        });
    }

    app.state
        .store
        .blocking(move |s| torrents::index_torrents(&s, batch))
        .await
        .unwrap();

    let (status, _, body) = app
        .send(
            Request::builder()
                .uri("/api/v1/meta")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let meta: Value = serde_json::from_slice(&body).unwrap();

    // Per-source counts (both site sources and DHT).
    let sources = meta["sources"].as_array().unwrap();
    let find_src = |slug: &str| {
        sources
            .iter()
            .find(|s| s["slug"] == slug)
            .expect("source present")
    };
    assert_eq!(find_src("dht")["count"], 5);
    assert_eq!(find_src("yts")["count"], 3);
    assert_eq!(find_src("nyaa")["count"], 5);

    // Rolled-up non-DHT category counts.
    let categories = meta["categories"].as_array().unwrap();
    let movies = categories.iter().find(|c| c["id"] == 2000).unwrap();
    assert_eq!(movies["count"], 4);
    let movies_children = movies["children"].as_array().unwrap();
    assert_eq!(
        movies_children.iter().find(|c| c["id"] == 2040).unwrap()["count"],
        2
    );
    assert_eq!(
        movies_children.iter().find(|c| c["id"] == 2045).unwrap()["count"],
        1
    );

    let tv = categories.iter().find(|c| c["id"] == 5000).unwrap();
    assert_eq!(tv["count"], 4);

    // DHT items (4020) are excluded from non-DHT category counts.
    let pc = categories.iter().find(|c| c["id"] == 4000).unwrap();
    assert_eq!(pc["count"], 0);

    // Wire feed contains latest 10 merged items sorted by published_at DESC.
    let wire = meta["wire"].as_array().unwrap();
    assert_eq!(wire.len(), 10);
    assert_eq!(wire[0]["name"], "DHT Release 13");
    assert_eq!(wire[0]["source"], "DHT");
    assert_eq!(wire[0]["source_slug"], "dht");
    assert_eq!(wire[0]["is_dht"], true);
    assert_eq!(wire[0]["published_at"], "2024-04-01T19:36:40Z");
    assert_eq!(wire[1]["name"], "DHT Release 12");
    assert_eq!(wire[2]["name"], "Site Release 8");
    assert_eq!(wire[2]["source"], "Nyaa");
    assert_eq!(wire[2]["source_slug"], "nyaa");
    assert_eq!(wire[2]["is_dht"], false);
    assert_eq!(wire[9]["name"], "Site Release 4");

    app.shutdown().await;
}
