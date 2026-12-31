use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::db::Store;
use crate::sites::{
    build_magnet_url, decode_base32_btih, dry_run_test, ensure_magnet, execute_site,
    extract_infohash, normalize_btih, EmbeddedSites, NetworkSettings, PacingConfig, SiteDefinition,
    SiteHttpClient, SitePacer, SiteRegistry, MAX_RESPONSE_BODY_BYTES,
};
use crate::taxonomy;
use crate::torrents::{self, NewTorrent, ParsedQuery, SearchFilters};

fn load_embedded(name: &str) -> String {
    let asset = EmbeddedSites::get(name).unwrap_or_else(|| panic!("missing embedded {name}"));
    std::str::from_utf8(asset.data.as_ref())
        .expect("utf8 yaml")
        .to_string()
}

#[test]
fn all_embedded_sites_validate_and_map_valid_categories() {
    let expected = [
        "acgrip.yaml",
        "animetosho.yaml",
        "audiobookbay.yaml",
        "btdig.yaml",
        "dmhy.yaml",
        "eztv.yaml",
        "knaben.yaml",
        "limetorrents.yaml",
        "linuxtracker.yaml",
        "nyaa.yaml",
        "oxtorrent.yaml",
        "sukebei.yaml",
        "thepiratebay.yaml",
        "torrentdownloads.yaml",
        "torrents_csv.yaml",
        "yts.yaml",
    ];
    for file in expected {
        let yaml = load_embedded(file);
        let def = SiteDefinition::from_yaml(&yaml)
            .unwrap_or_else(|err| panic!("failed to validate {file}: {err}"));
        assert!(taxonomy::by_id(def.categories.fallback).is_some());
        for &cat_id in def.categories.map.values() {
            assert!(
                taxonomy::by_id(cat_id).is_some(),
                "{file} has invalid category id {cat_id}"
            );
        }
    }
    assert_eq!(EmbeddedSites::iter().count(), 16);
}

#[test]
fn schema_validation_rejects_bad_definitions() {
    let base = load_embedded("thepiratebay.yaml");

    assert!(SiteDefinition::from_yaml(&base.replace("slug: thepiratebay", "slug: dht")).is_err());
    assert!(
        SiteDefinition::from_yaml(&base.replace("slug: thepiratebay", "slug: BadSlug")).is_err()
    );
    assert!(
        SiteDefinition::from_yaml(&base.replace("https://apibay.org", "ftp://apibay.org")).is_err()
    );
    assert!(SiteDefinition::from_yaml(&base.replace("fallback: 8000", "fallback: 99999")).is_err());

    let bad_regex = base.replace(
        "- trim",
        "- regex:\n          pattern: \"[unclosed\"\n          group: 0",
    );
    assert!(SiteDefinition::from_yaml(&bad_regex).is_err());

    let bad_proxy = base.replace(
        "request:",
        "network:\n  proxy: ftp://127.0.0.1:21\nrequest:",
    );
    assert!(SiteDefinition::from_yaml(&bad_proxy).is_err());

    // Single-pass template rendering does not re-substitute query content.
    let def = SiteDefinition::from_yaml(&base).expect("valid tpb");
    let rendered = def.render_url("hello {{base_url}}");
    assert!(rendered.contains("hello%20%7B%7Bbase_url%7D%7D"));
}

fn encode_base32_20(bytes: &[u8; 20]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::with_capacity(32);
    let mut buffer: u32 = 0;
    let mut bits_left: u8 = 0;
    for &byte in bytes {
        buffer = (buffer << 8) | u32::from(byte);
        bits_left += 8;
        while bits_left >= 5 {
            bits_left -= 5;
            out.push(ALPHABET[((buffer >> bits_left) & 0x1f) as usize] as char);
        }
    }
    out
}

#[test]
fn magnet_handles_base32_hex_zero_hash_and_builder() {
    let raw: [u8; 20] = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd,
        0xef, 0x01, 0x23, 0x45, 0x67,
    ];
    let hex_hash = hex::encode(raw);
    let base32_hash = encode_base32_20(&raw);
    assert_eq!(base32_hash.len(), 32);
    assert_eq!(
        hex::encode(decode_base32_btih(&base32_hash).expect("b32")),
        hex_hash
    );
    assert_eq!(
        normalize_btih(&base32_hash).as_deref(),
        Some(hex_hash.as_str())
    );
    assert_eq!(
        normalize_btih(&hex_hash.to_uppercase()).as_deref(),
        Some(hex_hash.as_str())
    );
    assert!(normalize_btih("0000000000000000000000000000000000000000").is_none());

    let b32_magnet = format!("magnet:?xt=urn:btih:{base32_hash}&dn=Ubuntu");
    assert_eq!(
        extract_infohash(&b32_magnet).as_deref(),
        Some(hex_hash.as_str())
    );

    let built = build_magnet_url(&hex_hash, "Dune Part Two");
    assert!(built.starts_with(&format!(
        "magnet:?xt=urn:btih:{hex_hash}&dn=Dune%20Part%20Two"
    )));
    assert!(built.contains("&tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337%2Fannounce"));

    let (resolved_hash, resolved_url) =
        ensure_magnet(None, Some(&base32_hash), "Test Release").expect("ensure");
    assert_eq!(resolved_hash, hex_hash);
    assert!(resolved_url.starts_with("magnet:?xt=urn:btih:"));
    assert!(ensure_magnet(None, Some("0000000000000000000000000000000000000000"), "x").is_none());
}

#[tokio::test]
async fn pacer_enforces_concurrency_cap_and_start_interval() {
    let pacer = SitePacer::new();
    let pacing = PacingConfig {
        max_concurrency: 2,
        min_interval_ms: 80,
        timeout_secs: 5,
    };

    let active = Arc::new(AtomicUsize::new(0));
    let max_seen = Arc::new(AtomicUsize::new(0));
    let started = Instant::now();

    let mut handles = Vec::new();
    for _ in 0..4 {
        let p = pacer.clone();
        let cfg = pacing.clone();
        let active = active.clone();
        let max_seen = max_seen.clone();
        handles.push(tokio::spawn(async move {
            let _permit = p.acquire("demo", &cfg).await;
            let now_active = active.fetch_add(1, Ordering::SeqCst) + 1;
            max_seen.fetch_max(now_active, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(25)).await;
            active.fetch_sub(1, Ordering::SeqCst);
        }));
    }

    for h in handles {
        h.await.expect("task ok");
    }

    assert!(max_seen.load(Ordering::SeqCst) <= 2);
    assert!(
        started.elapsed() >= Duration::from_millis(220),
        "expected >= 3 intervals of 80ms, got {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn default_http_client_blocks_ssrf_redirects_retries_and_oversized_bodies() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ok"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let strict_http = SiteHttpClient::new();
    let empty_net = Default::default();
    let empty_settings = NetworkSettings::default();
    let headers = Default::default();

    for target in [
        format!("{}/ok", server.uri()),
        "http://localhost/admin".to_string(),
        "http://10.0.0.1/secret".to_string(),
        "http://169.254.169.254/latest/meta-data/".to_string(),
    ] {
        assert!(
            strict_http
                .fetch_text(&target, "GET", &headers, 5, &empty_net, &empty_settings)
                .await
                .is_err(),
            "expected {target} to be blocked"
        );
    }

    // Zero retries on HTTP 500.
    Mock::given(method("GET"))
        .and(path("/fail"))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&server)
        .await;

    let test_http = SiteHttpClient::new_allow_private();
    assert!(test_http
        .fetch_text(
            &format!("{}/fail", server.uri()),
            "GET",
            &headers,
            5,
            &empty_net,
            &empty_settings
        )
        .await
        .is_err());

    // 4 MiB body cap.
    Mock::given(method("GET"))
        .and(path("/huge"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string("a".repeat(MAX_RESPONSE_BODY_BYTES + 10)),
        )
        .mount(&server)
        .await;
    let huge_err = test_http
        .fetch_text(
            &format!("{}/huge", server.uri()),
            "GET",
            &headers,
            5,
            &empty_net,
            &empty_settings,
        )
        .await
        .expect_err("oversized body must fail");
    assert!(huge_err.to_string().contains("4 MiB"));
}

#[tokio::test]
async fn engine_parses_yts_nested_json_and_tpb_json_fixtures() {
    let (store, _dir) = Store::open_temp().expect("temp store");
    let server = MockServer::start().await;
    let http = SiteHttpClient::new_allow_private();
    let pacer = SitePacer::new();

    // YTS fixture with expand_path + parent.*
    let yts_body = json!({
        "status": "ok",
        "data": {
            "movies": [
                {
                    "title_long": "Dune (2021)",
                    "url": "https://yts.mx/movies/dune-2021",
                    "summary": "Desert planet epic.",
                    "torrents": [
                        {
                            "hash": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                            "quality": "1080p",
                            "size_bytes": 2147483648u64,
                            "seeds": 120,
                            "peers": 30,
                            "date_uploaded_unix": 1700000000
                        },
                        {
                            "hash": "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
                            "quality": "2160p",
                            "size_bytes": 5368709120u64,
                            "seeds": 45,
                            "peers": 10,
                            "date_uploaded_unix": 1700000100
                        }
                    ]
                }
            ]
        }
    });
    Mock::given(method("GET"))
        .and(path("/api/v2/list_movies.json"))
        .and(query_param("query_term", "dune"))
        .respond_with(ResponseTemplate::new(200).set_body_json(yts_body))
        .mount(&server)
        .await;

    let yts_yaml = load_embedded("yts.yaml").replace("https://yts.mx", &server.uri());
    let yts_def = SiteDefinition::from_yaml(&yts_yaml).expect("yts valid");
    let yts_out = execute_site(&yts_def, 2, "dune", &http, &pacer, &store)
        .await
        .expect("yts exec");
    assert_eq!(yts_out.raw_count, 2);
    assert_eq!(yts_out.torrents.len(), 2);
    assert_eq!(yts_out.torrents[0].name, "Dune (2021)");
    assert_eq!(
        yts_out.torrents[0].magnet_hash,
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    );
    assert_eq!(yts_out.torrents[0].category_id, 2040);
    assert_eq!(yts_out.torrents[1].category_id, 2045);
    assert_eq!(
        yts_out.torrents[0].description.as_deref(),
        Some("Desert planet epic.")
    );
    assert_eq!(
        yts_out.torrents[0].canonical_url.as_deref(),
        Some("https://yts.mx/movies/dune-2021")
    );

    // TPB fixture including empty all-zero placeholder row.
    let tpb_body = json!([
        {
            "id": "0",
            "name": "No results returned",
            "info_hash": "0000000000000000000000000000000000000000",
            "leechers": "0",
            "seeders": "0",
            "size": "0",
            "added": "0",
            "category": "0"
        },
        {
            "id": "12345",
            "name": "Ubuntu 24.04 LTS",
            "info_hash": "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC",
            "leechers": "5",
            "seeders": "99",
            "size": "6000000000",
            "added": "1714000000",
            "category": "301"
        }
    ]);
    Mock::given(method("GET"))
        .and(path("/q.php"))
        .and(query_param("q", "ubuntu"))
        .respond_with(ResponseTemplate::new(200).set_body_json(tpb_body))
        .mount(&server)
        .await;

    let tpb_yaml = load_embedded("thepiratebay.yaml").replace("https://apibay.org", &server.uri());
    let tpb_def = SiteDefinition::from_yaml(&tpb_yaml).expect("tpb valid");
    let tpb_out = execute_site(&tpb_def, 3, "ubuntu", &http, &pacer, &store)
        .await
        .expect("tpb exec");
    assert_eq!(tpb_out.raw_count, 2);
    assert_eq!(tpb_out.torrents.len(), 1);
    assert!(tpb_out.warnings.is_empty());
    assert_eq!(tpb_out.torrents[0].name, "Ubuntu 24.04 LTS");
    assert_eq!(tpb_out.torrents[0].category_id, 4010);
    assert_eq!(tpb_out.torrents[0].seeders, Some(99));
    assert_eq!(tpb_out.torrents[0].leechers, Some(5));
    assert_eq!(
        tpb_out.torrents[0].canonical_url.as_deref(),
        Some("https://thepiratebay.org/description.php?id=12345")
    );
}

#[tokio::test]
async fn engine_parses_btdig_html_fixture() {
    let (store, _dir) = Store::open_temp().expect("temp store");
    let server = MockServer::start().await;
    let http = SiteHttpClient::new_allow_private();
    let pacer = SitePacer::new();

    let html = r#"<html><body>
      <div class="one_result">
        <div class="torrent_name"><a href="/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/debian"><b>debian</b>-12-bookworm-collection</a></div>
        <div><span class="torrent_files">2558</span> files <span class="torrent_size">516.67&nbsp;GB</span><span class="torrent_age">7개월 전 발견</span></div>
        <div class="torrent_magnet"><div class="fa fa-magnet"><a href="magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa&amp;dn=debian-12-bookworm-collection&amp;tr=udp://tracker.openbittorrent.com:80">magnet:?xt=urn:btih:aaaaaaaa...</a></div></div>
      </div>
      <div class="one_result">
        <div class="torrent_name"><a href="/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/ubuntu">Ubuntu 24.04 LTS</a></div>
        <div><span class="torrent_size">1.50 GB</span><span class="torrent_age">3 days ago</span></div>
        <div class="torrent_magnet"><div class="fa fa-magnet"><a href="magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb&amp;dn=Ubuntu%2024.04%20LTS">magnet:?xt=urn:btih:bbbb...</a></div></div>
      </div>
    </body></html>"#;

    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "debian"))
        .respond_with(ResponseTemplate::new(200).set_body_string(html))
        .mount(&server)
        .await;

    let yaml = load_embedded("btdig.yaml")
        .replace("https://btdig.com", &server.uri())
        .replace("min_interval_ms: 1200", "min_interval_ms: 0");
    let def = SiteDefinition::from_yaml(&yaml).expect("btdig valid");
    let before = chrono::Utc::now().timestamp();
    let out = execute_site(&def, 9, "debian", &http, &pacer, &store)
        .await
        .expect("btdig exec");
    let after = chrono::Utc::now().timestamp();

    assert_eq!(out.raw_count, 2);
    assert_eq!(out.torrents.len(), 2);
    assert!(out.warnings.is_empty());

    let first = &out.torrents[0];
    assert_eq!(first.name, "debian-12-bookworm-collection");
    assert_eq!(first.magnet_hash, "a".repeat(40));
    assert_eq!(
        first.magnet_url,
        "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa&dn=debian-12-bookworm-collection&tr=udp%3A%2F%2Ftracker.openbittorrent.com%3A80"
    );
    assert_eq!(
        first.size_in_bytes,
        (516.67_f64 * 1024_f64.powi(3)).round() as u64
    );
    assert_eq!(first.category_id, 8000);
    assert_eq!(first.seeders, None);
    assert_eq!(first.leechers, None);
    let expected_canonical = format!(
        "{}/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/debian",
        server.uri()
    );
    assert_eq!(
        first.canonical_url.as_deref(),
        Some(expected_canonical.as_str())
    );
    let seven_months = 7 * 2_592_000;
    assert!(first.published_at >= before - seven_months);
    assert!(first.published_at <= after - seven_months);

    let second = &out.torrents[1];
    assert_eq!(second.name, "Ubuntu 24.04 LTS");
    assert_eq!(second.magnet_hash, "b".repeat(40));
    assert_eq!(
        second.size_in_bytes,
        (1.5_f64 * 1024_f64.powi(3)).round() as u64
    );
    assert!(second.published_at >= before - 3 * 86_400);
    assert!(second.published_at <= after - 3 * 86_400);
}

#[tokio::test]
async fn engine_parses_nyaa_namespaced_rss_fixture() {
    let (store, _dir) = Store::open_temp().expect("temp store");
    let server = MockServer::start().await;
    let http = SiteHttpClient::new_allow_private();
    let pacer = SitePacer::new();

    let rss = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:nyaa="https://nyaa.si/xmlns/nyaa">
  <channel>
    <title>Nyaa</title>
    <item>
      <title>[SubsPlease] Frieren - 01 (1080p)</title>
      <guid isPermaLink="true">https://nyaa.si/view/123456</guid>
      <pubDate>Fri, 29 Sep 2023 15:00:00 -0000</pubDate>
      <nyaa:seeders>420</nyaa:seeders>
      <nyaa:leechers>17</nyaa:leechers>
      <nyaa:infoHash>dddddddddddddddddddddddddddddddddddddddd</nyaa:infoHash>
      <nyaa:categoryId>1_2</nyaa:categoryId>
      <nyaa:size>1.4 GiB</nyaa:size>
      <description><![CDATA[<b>Episode 1</b> English sub]]></description>
    </item>
  </channel>
</rss>"#;

    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200).set_body_string(rss))
        .mount(&server)
        .await;

    let nyaa_yaml = load_embedded("nyaa.yaml").replace("https://nyaa.si", &server.uri());
    let nyaa_def = SiteDefinition::from_yaml(&nyaa_yaml).expect("nyaa valid");
    let out = execute_site(&nyaa_def, 4, "frieren", &http, &pacer, &store)
        .await
        .expect("nyaa exec");
    assert_eq!(out.torrents.len(), 1);
    let t = &out.torrents[0];
    assert_eq!(t.name, "[SubsPlease] Frieren - 01 (1080p)");
    assert_eq!(t.magnet_hash, "dddddddddddddddddddddddddddddddddddddddd");
    assert_eq!(t.seeders, Some(420));
    assert_eq!(t.leechers, Some(17));
    assert_eq!(t.category_id, 5070);
    let expected_ts = chrono::DateTime::parse_from_rfc2822("Fri, 29 Sep 2023 15:00:00 -0000")
        .expect("rfc2822")
        .timestamp();
    assert_eq!(t.published_at, expected_ts);
    assert_eq!(t.size_in_bytes, 1_503_238_554);
    assert_eq!(
        t.description.as_deref(),
        Some("<b>Episode 1</b> English sub")
    );
}

#[tokio::test]
async fn engine_html_detail_follow_skips_indexed_urls_and_dry_run_does_not_write() {
    let (store, _dir) = Store::open_temp().expect("temp store");
    let server = MockServer::start().await;
    let http = SiteHttpClient::new_allow_private();

    let indexed_url = format!("{}/ab/existing", server.uri());
    store
        .blocking({
            let url = indexed_url.clone();
            move |s| {
                torrents::index_torrents(
                    &s,
                    vec![NewTorrent {
                        magnet_hash: "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".to_string(),
                        magnet_url: build_magnet_url(
                            "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                            "Already Indexed",
                        ),
                        name: "Already Indexed".to_string(),
                        description: None,
                        canonical_url: Some(url),
                        published_at: 1700000000,
                        size_in_bytes: 100,
                        seeders: Some(1),
                        leechers: Some(0),
                        category_id: 3030,
                        source_id: 2,
                        is_dht: false,
                        files: vec![],
                    }],
                )
                .map(|_| ())
            }
        })
        .await
        .expect("seed existing");

    let list_html = r#"<html><body>
      <div class="post">
        <div class="postTitle"><h2><a href="/ab/existing">Old Book</a></h2></div>
        <div class="postContent"><p>Posted: 10 Jan 2024</p>File Size: 100 MB</div>
      </div>
      <div class="post">
        <div class="postTitle"><h2><a href="/ab/new-book">Dune Audiobook</a></h2></div>
        <div class="postContent"><p>Posted: 15 Mar 2024</p>File Size: 512 MB</div>
      </div>
    </body></html>"#;

    let detail_html = r#"<html><body>
      <table class="torrent_info"><tr><td>Info Hash: 1111111111111111111111111111111111111111</td></tr></table>
      <div class="desc">Full unabridged recording.</div>
    </body></html>"#;

    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200).set_body_string(list_html))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/ab/existing"))
        .respond_with(ResponseTemplate::new(200).set_body_string(detail_html))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/ab/new-book"))
        .respond_with(ResponseTemplate::new(200).set_body_string(detail_html))
        .expect(2)
        .mount(&server)
        .await;

    let yaml = load_embedded("audiobookbay.yaml")
        .replace("https://audiobookbay.lu", &server.uri())
        .replace("min_interval_ms: 1200", "min_interval_ms: 0")
        .replace("delay_ms: 300", "delay_ms: 0");
    let def = SiteDefinition::from_yaml(&yaml).expect("abb valid");

    // execute_site skips already-indexed canonical URLs.
    let pacer = SitePacer::new();
    let exec_out = execute_site(&def, 2, "dune", &http, &pacer, &store)
        .await
        .expect("exec ok");
    assert_eq!(exec_out.raw_count, 2);
    assert_eq!(exec_out.torrents.len(), 1);
    assert_eq!(exec_out.torrents[0].name, "Dune Audiobook");

    // dry_run_test disables skip_existing so detail pages of indexed items are still tested.
    let out = dry_run_test(&def, "dune", &http, &store)
        .await
        .expect("dry run ok");
    assert_eq!(out.raw_count, 2);
    assert_eq!(out.torrents.len(), 2);
    assert_eq!(out.torrents[1].name, "Dune Audiobook");
    assert_eq!(
        out.torrents[1].magnet_hash,
        "1111111111111111111111111111111111111111"
    );
    assert_eq!(out.torrents[1].category_id, 3030);
    assert_eq!(
        out.torrents[1].description.as_deref(),
        Some("Full unabridged recording.")
    );

    // dry_run_test must not persist the newly fetched torrent.
    let (non_dht, _) = torrents::count_torrents(&store).expect("count");
    assert_eq!(non_dht, 1);
    let search_res = torrents::search_torrents(
        &store,
        &ParsedQuery::plain("audiobook"),
        &SearchFilters::default(),
    )
    .expect("search");
    assert_eq!(search_res.total, 0);
}

#[tokio::test]
async fn flaresolverr_posts_expected_payload_and_extracts_solution_html() {
    let (store, _dir) = Store::open_temp().expect("temp store");
    let fs_server = MockServer::start().await;
    let target_url = "https://example.com/search?q=dune";

    Mock::given(method("POST"))
        .and(path("/v1"))
        .and(body_json(json!({
            "cmd": "request.get",
            "url": target_url,
            "maxTimeout": 12000
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "ok",
            "message": "Challenge solved!",
            "solution": {
                "response": "<html><body>Solved</body></html>"
            }
        })))
        .expect(1)
        .mount(&fs_server)
        .await;

    let net = crate::sites::NetworkConfig {
        proxy: None,
        flaresolverr: Some(crate::sites::FlareSolverrConfig {
            enabled: true,
            url: Some(format!("{}/v1", fs_server.uri())),
            max_timeout_ms: 12000,
        }),
    };
    let settings = NetworkSettings::load(&store).expect("settings");
    let http = SiteHttpClient::new(); // even strict mode allows sidecar localhost URL
    let html = http
        .fetch_text(target_url, "GET", &Default::default(), 15, &net, &settings)
        .await
        .expect("flaresolverr ok");
    assert_eq!(html, "<html><body>Solved</body></html>");
}

#[test]
fn registry_syncs_builtins_preserves_edits_and_hot_reloads_disk() {
    let (store, _db_dir) = Store::open_temp().expect("temp store");
    let sites_dir = TempDir::new().expect("sites dir");

    let reg = SiteRegistry::open(store.clone(), sites_dir.path().to_path_buf()).expect("open");
    assert_eq!(reg.list_definitions().len(), 16);

    // Disable & edit a builtin.
    reg.set_enabled("yts", false).expect("disable yts");
    let edited_yts = load_embedded("yts.yaml").replace("name: YTS", "name: YTS Custom");
    reg.save_definition(&edited_yts, None).expect("save yts");
    assert_eq!(reg.get_definition("yts").expect("yts").name, "YTS Custom");
    assert!(!reg.get_definition("yts").expect("yts").enabled);

    // Add a custom YAML on disk and reload.
    let custom_yaml = load_embedded("thepiratebay.yaml")
        .replace("slug: thepiratebay", "slug: custom_json")
        .replace("name: The Pirate Bay", "name: Custom JSON");
    std::fs::write(sites_dir.path().join("custom_json.yaml"), &custom_yaml).expect("write");
    let count = reg.reload_from_disk().expect("reload");
    assert_eq!(count, 17);
    assert!(reg.get_definition("custom_json").is_some());

    // Reopen registry: builtin edit & enabled flag must persist.
    let reg2 = SiteRegistry::open(store, sites_dir.path().to_path_buf()).expect("reopen");
    assert_eq!(reg2.list_definitions().len(), 17);
    assert_eq!(reg2.get_definition("yts").expect("yts").name, "YTS Custom");
    assert!(!reg2.get_definition("yts").expect("yts").enabled);

    // Deleting builtin resets to embedded; deleting custom removes it.
    assert!(reg2.delete_definition("yts").expect("reset yts"));
    assert_eq!(reg2.get_definition("yts").expect("yts").name, "YTS");
    assert!(reg2
        .delete_definition("custom_json")
        .expect("delete custom"));
    assert!(reg2.get_definition("custom_json").is_none());
}

#[test]
fn schema_caps_and_flaresolverr_validation_reject_excessive_or_socks_values() {
    let mut def = SiteDefinition::from_yaml(&load_embedded("thepiratebay.yaml")).expect("tpb");

    def.pacing.min_interval_ms = 60_001;
    assert!(def.validate().is_err());
    def.pacing.min_interval_ms = 1_000;

    def.pacing.timeout_secs = 121;
    assert!(def.validate().is_err());
    def.pacing.timeout_secs = 0;
    assert!(def.validate().is_err());
    def.pacing.timeout_secs = 15;

    def.pacing.max_concurrency = 17;
    assert!(def.validate().is_err());
    def.pacing.max_concurrency = 2;

    def.network.flaresolverr = Some(crate::sites::FlareSolverrConfig {
        enabled: true,
        url: Some("socks5://127.0.0.1:1080".to_string()),
        max_timeout_ms: 15_000,
    });
    assert!(def.validate().is_err());

    def.network.flaresolverr = Some(crate::sites::FlareSolverrConfig {
        enabled: true,
        url: Some("http://127.0.0.1:8191/v1".to_string()),
        max_timeout_ms: 500,
    });
    assert!(def.validate().is_err());

    def.network.flaresolverr = Some(crate::sites::FlareSolverrConfig {
        enabled: true,
        url: Some("http://127.0.0.1:8191/v1".to_string()),
        max_timeout_ms: 120_001,
    });
    assert!(def.validate().is_err());

    let mut abb = SiteDefinition::from_yaml(&load_embedded("audiobookbay.yaml")).expect("abb");
    let detail = abb.response.detail.as_mut().expect("abb has detail");
    detail.delay_ms = 30_001;
    assert!(abb.validate().is_err());
    let detail = abb.response.detail.as_mut().expect("abb has detail");
    detail.delay_ms = 300;
    detail.max_fetches = 101;
    assert!(abb.validate().is_err());
}

#[tokio::test]
async fn engine_rejects_deep_xml_drops_unsafe_canonical_urls_and_parses_compact_relative_dates() {
    let (store, _dir) = Store::open_temp().expect("temp store");
    let server = MockServer::start().await;
    let http = SiteHttpClient::new_allow_private();
    let pacer = SitePacer::new();

    // Deeply nested XML beyond MAX_XML_DEPTH (64) must fail cleanly without stack overflow.
    let deep_xml = format!("{}<item/>{}", "<a>".repeat(80), "</a>".repeat(80));
    Mock::given(method("GET"))
        .and(path("/deep"))
        .respond_with(ResponseTemplate::new(200).set_body_string(deep_xml))
        .mount(&server)
        .await;
    let rss_yaml = format!(
        r#"slug: deep_rss
name: Deep RSS
base_url: {base}
pacing:
  max_concurrency: 1
  min_interval_ms: 0
  timeout_secs: 5
request:
  method: GET
  url: "{{{{base_url}}}}/deep"
response:
  format: rss
  item_selector: item
fields:
  name:
    selector: title
  magnet_hash:
    selector: infoHash
categories:
  fallback: 8000
  map: {{}}
"#,
        base = server.uri()
    );
    let rss_def = SiteDefinition::from_yaml(&rss_yaml).expect("valid rss yaml");
    let err = execute_site(&rss_def, 4, "x", &http, &pacer, &store)
        .await
        .expect_err("deep xml must fail");
    assert!(err.to_string().contains("depth"));

    // Unsafe canonical_url schemes are dropped; compact relative dates parse cleanly.
    let json_body = json!([
        {
            "name": "Safe Item",
            "info_hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "url": "javascript:alert(1)",
            "age": "2h 30m"
        }
    ]);
    Mock::given(method("GET"))
        .and(path("/compact"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json_body))
        .mount(&server)
        .await;
    let yaml = format!(
        r#"slug: compact_test
name: Compact Test
base_url: {base}
pacing:
  max_concurrency: 1
  min_interval_ms: 0
  timeout_secs: 5
request:
  method: GET
  url: "{{{{base_url}}}}/compact"
response:
  format: json
fields:
  name:
    selector: name
  magnet_hash:
    selector: info_hash
  canonical_url:
    selector: url
  published_at:
    selector: age
    transforms:
      - parse_date: relative
categories:
  fallback: 8000
  map: {{}}
"#,
        base = server.uri()
    );
    let def = SiteDefinition::from_yaml(&yaml).expect("valid yaml");
    let before = chrono::Utc::now().timestamp();
    let out = execute_site(&def, 5, "x", &http, &pacer, &store)
        .await
        .expect("exec ok");
    let after = chrono::Utc::now().timestamp();
    assert_eq!(out.torrents.len(), 1);
    assert_eq!(out.torrents[0].canonical_url, None);
    let expected = 2 * 3600 + 30 * 60;
    assert!(out.torrents[0].published_at >= before - expected);
    assert!(out.torrents[0].published_at <= after - expected);
}

#[tokio::test]
async fn flaresolverr_rejects_post_and_metadata_endpoints() {
    let (store, _dir) = Store::open_temp().expect("temp store");
    let settings = NetworkSettings::load(&store).expect("settings");
    let http = SiteHttpClient::new_allow_private();

    let net_ok = crate::sites::NetworkConfig {
        proxy: None,
        flaresolverr: Some(crate::sites::FlareSolverrConfig {
            enabled: true,
            url: Some("http://127.0.0.1:8191/v1".to_string()),
            max_timeout_ms: 10_000,
        }),
    };
    let err = http
        .fetch_text(
            "https://example.com/",
            "POST",
            &Default::default(),
            5,
            &net_ok,
            &settings,
        )
        .await
        .expect_err("POST must be rejected for flaresolverr");
    assert!(err.to_string().contains("GET"));

    let net_meta = crate::sites::NetworkConfig {
        proxy: None,
        flaresolverr: Some(crate::sites::FlareSolverrConfig {
            enabled: true,
            url: Some("http://169.254.169.254/v1".to_string()),
            max_timeout_ms: 10_000,
        }),
    };
    assert!(http
        .fetch_text(
            "https://example.com/",
            "GET",
            &Default::default(),
            5,
            &net_meta,
            &settings
        )
        .await
        .is_err());
}

#[test]
fn registry_save_definition_is_atomic_on_disk_write_failure() {
    let (store, _db_dir) = Store::open_temp().expect("temp store");
    let tmp = TempDir::new().expect("temp dir");
    let blocking_file = tmp.path().join("not-a-dir");
    std::fs::write(&blocking_file, "blocker").expect("write blocker");

    let reg = SiteRegistry::open(store.clone(), blocking_file).expect("open");
    let custom_yaml = load_embedded("thepiratebay.yaml")
        .replace("slug: thepiratebay", "slug: atomic_fail")
        .replace("name: The Pirate Bay", "name: Atomic Fail");
    assert!(reg.save_definition(&custom_yaml, Some(true)).is_err());
    assert!(reg.get_definition("atomic_fail").is_none());
    assert!(store.get_source_by_slug("atomic_fail").unwrap().is_none());
}

#[test]
fn schema_validation_rejects_raw_query_placeholder_and_host_override() {
    let base = load_embedded("thepiratebay.yaml");

    let raw_query = base.replace("{{query_encoded}}", "{{query}}");
    assert!(SiteDefinition::from_yaml(&raw_query).is_err());

    let spaced_raw_query = base.replace("{{query_encoded}}", "{{ query }}");
    assert!(SiteDefinition::from_yaml(&spaced_raw_query).is_err());

    let host_override = base.replace(
        "{{base_url}}/q.php?q={{query_encoded}}",
        "https://{{query_encoded}}.apibay.org/q.php",
    );
    assert!(SiteDefinition::from_yaml(&host_override).is_err());
}

#[tokio::test]
async fn proxy_host_resolver_allows_configured_proxy_hostname_and_blocks_others() {
    let proxy_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/proxied"))
        .respond_with(ResponseTemplate::new(200).set_body_string("via-proxy"))
        .expect(1)
        .mount(&proxy_server)
        .await;

    let proxy_port = proxy_server.address().port();
    let net = crate::sites::NetworkConfig {
        proxy: Some(format!("http://localhost:{proxy_port}")),
        flaresolverr: None,
    };
    let settings = NetworkSettings::default();
    let strict_http = SiteHttpClient::new();

    let body = strict_http
        .fetch_text(
            "http://example.com/proxied",
            "GET",
            &Default::default(),
            5,
            &net,
            &settings,
        )
        .await
        .expect("configured proxy hostname localhost should resolve in strict mode");
    assert_eq!(body, "via-proxy");

    // Target URL SSRF checks remain enforced even when a proxy is configured.
    for blocked in ["http://api.localhost/blocked", "http://127.0.0.1/blocked"] {
        assert!(
            strict_http
                .fetch_text(blocked, "GET", &Default::default(), 5, &net, &settings)
                .await
                .is_err(),
            "expected {blocked} to remain blocked"
        );
    }
}
