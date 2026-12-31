use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Instant;

use chrono::Utc;
use neodymium::db::{SourceRecord, Store, TorrentFile};
use neodymium::dht::{bencode, classifier, table::NodeTable};
use neodymium::sites::{
    dry_run_test_paced, SiteDefinition, SiteHttpClient, SitePacer, SiteRegistry,
};
use neodymium::torrents::{
    compute_facet_counts, index_torrents, list_fresh, list_latest, search_torrents, NewTorrent,
    ParsedQuery, SearchFilters, SortDir, SortField,
};

fn make_hash(i: usize) -> String {
    format!("{i:040x}")
}

fn seed_corpus(store: &Store, count: usize) -> Vec<u64> {
    let mut source_ids = Vec::new();
    for s in 0..4 {
        let src = store
            .upsert_source(&SourceRecord {
                id: 0,
                slug: format!("bench-site-{s}"),
                name: format!("Bench Site {s}"),
                kind: "site".to_string(),
                url: Some(format!("https://bench{s}.example")),
                enabled: true,
                definition_yaml: Some(format!("name: bench-{s}\n# {}", "x".repeat(1200))),
                is_builtin: false,
                created_at: 0,
                updated_at: 0,
            })
            .expect("upsert source");
        source_ids.push(src.id);
    }

    let now = Utc::now().timestamp();
    let titles = [
        "Ubuntu Desktop 24.04 LTS x86_64 ISO Release",
        "Debian Bookworm 12.8 Netinst DVD Official",
        "Fedora Workstation 41 Live Image Linux",
        "Arch Linux 2026 Monthly Snapshot Beta ISO",
        "Big Buck Bunny 2160p Remux HEVC HDR10",
        "Sintel Open Movie 1080p BluRay x265",
        "Linux Kernel Source Tarball 6.12 LTS",
        "NixOS Minimal 24.11 Unstable Live ISO",
    ];
    let cats = [2040u32, 2045, 5040, 4000, 4020, 3010, 7020, 5070];

    let mut batch = Vec::with_capacity(500);
    for i in 0..count {
        let is_dht = i % 3 == 0;
        let title = titles[i % titles.len()];
        let cat = cats[i % cats.len()];
        let source_id = if is_dht {
            store
                .get_source_by_slug("dht")
                .expect("dht source")
                .expect("dht exists")
                .id
        } else {
            source_ids[i % source_ids.len()]
        };
        let files: Vec<TorrentFile> = (0..12)
            .map(|f| TorrentFile {
                path: format!("release_{i}/part_{f:02}/media_track_{f:02}.mkv"),
                size: 100_000_000 + (f as u64 * 1024),
            })
            .collect();
        batch.push(NewTorrent {
            magnet_hash: make_hash(i + 1),
            magnet_url: format!("magnet:?xt=urn:btih:{}", make_hash(i + 1)),
            name: format!("{title} #{i}"),
            description: Some(format!(
                "Benchmark release number {i} for performance testing Linux media archive"
            )),
            canonical_url: Some(format!("https://bench.example/t/{i}")),
            published_at: now - ((i as i64) * 30),
            size_in_bytes: 1_200_000_000 + ((i as u64) * 4096),
            seeders: Some(((i * 37) % 500) as u32),
            leechers: Some(((i * 13) % 100) as u32),
            category_id: cat,
            source_id,
            is_dht,
            files,
        });
        if batch.len() >= 500 {
            index_torrents(store, std::mem::take(&mut batch)).expect("index batch");
        }
    }
    if !batch.is_empty() {
        index_torrents(store, batch).expect("index tail");
    }
    source_ids
}

#[test]
#[ignore]
fn perf_baseline_suite() {
    let _dir = tempfile::TempDir::new().expect("temp dir");
    let store =
        Store::open(&_dir.path().join("db"), &_dir.path().join("index")).expect("open temp store");

    let t_seed = Instant::now();
    let _sources = seed_corpus(&store, 5_000);
    let seed_ms = t_seed.elapsed().as_secs_f64() * 1000.0;
    println!("BENCH seed_5000_torrents: {seed_ms:.2} ms");

    // 1. Search benchmarks
    let cases = [
        ("search_word", "ubuntu 24", 40usize),
        ("search_phrase", "\"ubuntu desktop\" 24", 40),
        ("search_excl", "ubuntu -beta", 40),
        ("search_pure_excl", "-beta", 15),
        ("search_wildcard", "ubunt*", 30),
    ];
    for (label, raw_q, iters) in cases {
        let q = ParsedQuery::parse(raw_q);
        let filters = SearchFilters {
            include_dht: true,
            limit: 50,
            ..SearchFilters::default()
        };
        // Warmup
        let res = search_torrents(&store, &q, &filters).expect("warmup");
        let start = Instant::now();
        for _ in 0..iters {
            let r = search_torrents(&store, &q, &filters).expect("search");
            std::hint::black_box(r.total);
        }
        let avg_ms = (start.elapsed().as_secs_f64() * 1000.0) / (iters as f64);
        println!(
            "BENCH {label}: {avg_ms:.3} ms/op (total={}, items={})",
            res.total,
            res.items.len()
        );
    }

    // 2. list_latest & list_fresh
    {
        let f_default = SearchFilters {
            include_dht: true,
            limit: 50,
            ..SearchFilters::default()
        };
        let iters = 100;
        let start = Instant::now();
        for _ in 0..iters {
            let r = list_latest(&store, &f_default).expect("latest default");
            std::hint::black_box(r.1);
        }
        println!(
            "BENCH list_latest_default: {:.3} ms/op",
            (start.elapsed().as_secs_f64() * 1000.0) / (iters as f64)
        );

        let f_seeders = SearchFilters {
            include_dht: true,
            sort: SortField::Seeders,
            dir: SortDir::Desc,
            limit: 50,
            ..SearchFilters::default()
        };
        let iters = 20;
        let start = Instant::now();
        for _ in 0..iters {
            let r = list_latest(&store, &f_seeders).expect("latest seeders");
            std::hint::black_box(r.1);
        }
        println!(
            "BENCH list_latest_seeders: {:.3} ms/op",
            (start.elapsed().as_secs_f64() * 1000.0) / (iters as f64)
        );

        let f_filtered = SearchFilters {
            include_dht: true,
            category_ids: vec![2000],
            min_seeders: Some(10),
            limit: 50,
            ..SearchFilters::default()
        };
        let iters = 20;
        let start = Instant::now();
        for _ in 0..iters {
            let r = list_latest(&store, &f_filtered).expect("latest filtered");
            std::hint::black_box(r.1);
        }
        println!(
            "BENCH list_latest_filtered: {:.3} ms/op",
            (start.elapsed().as_secs_f64() * 1000.0) / (iters as f64)
        );

        let now = Utc::now().timestamp();
        let iters = 20;
        let start = Instant::now();
        for _ in 0..iters {
            let r = list_fresh(&store, 86_400, &[], true, 50, 0, now).expect("list_fresh");
            std::hint::black_box(r.total);
        }
        println!(
            "BENCH list_fresh_24h: {:.3} ms/op",
            (start.elapsed().as_secs_f64() * 1000.0) / (iters as f64)
        );
    }

    // 3. compute_facet_counts
    {
        let iters = 100;
        let start = Instant::now();
        for _ in 0..iters {
            let c = compute_facet_counts(&store).expect("facets");
            std::hint::black_box(c.by_source.len());
        }
        println!(
            "BENCH compute_facet_counts: {:.3} ms/op",
            (start.elapsed().as_secs_f64() * 1000.0) / (iters as f64)
        );
    }

    // 4. DHT NodeTable (15,000 nodes)
    {
        let mut table = NodeTable::new();
        let now = 1_700_000_000u64;
        for i in 0..15_000u32 {
            let a = ((i / 65025) % 200 + 11) as u8;
            let b = ((i / 255) % 250 + 1) as u8;
            let c = (i % 250 + 1) as u8;
            let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(a, b, c, 1)), 6881);
            table.insert_discovered(addr, None, now - u64::from(i % 1000));
            if i % 3 == 0 {
                table.mark_verified(addr, now);
            }
        }
        let excluded: HashSet<IpAddr> = HashSet::new();
        let active: HashSet<SocketAddr> = HashSet::new();

        let iters = 200;
        let start = Instant::now();
        for _ in 0..iters {
            let c = table.pick_sample_candidates_excluding(4, now, &active, &excluded);
            std::hint::black_box(c.len());
        }
        println!(
            "BENCH dht_table_pick_sample_15k: {:.3} ms/op",
            (start.elapsed().as_secs_f64() * 1000.0) / (iters as f64)
        );

        let start = Instant::now();
        for _ in 0..iters {
            let c = table.pick_bootstrap_candidates(3);
            std::hint::black_box(c.len());
        }
        println!(
            "BENCH dht_table_pick_bootstrap_15k: {:.3} ms/op",
            (start.elapsed().as_secs_f64() * 1000.0) / (iters as f64)
        );
    }

    // 5. DHT bencode encode
    {
        use std::collections::BTreeMap;
        let mut a = BTreeMap::new();
        a.insert(b"id".to_vec(), bencode::BValue::Bytes(vec![0x11; 20]));
        a.insert(b"target".to_vec(), bencode::BValue::Bytes(vec![0x22; 20]));
        let mut root = BTreeMap::new();
        root.insert(b"a".to_vec(), bencode::BValue::Dict(a));
        root.insert(
            b"q".to_vec(),
            bencode::BValue::Bytes(b"sample_infohashes".to_vec()),
        );
        root.insert(b"ro".to_vec(), bencode::BValue::Int(1));
        root.insert(b"t".to_vec(), bencode::BValue::Bytes(vec![1, 2, 3, 4]));
        root.insert(b"y".to_vec(), bencode::BValue::Bytes(b"q".to_vec()));
        let val = bencode::BValue::Dict(root);

        let iters = 100_000;
        let start = Instant::now();
        for _ in 0..iters {
            let out = bencode::encode(&val);
            std::hint::black_box(out.len());
        }
        println!(
            "BENCH dht_bencode_encode_100k: {:.2} ms ({:.3} us/op)",
            start.elapsed().as_secs_f64() * 1000.0,
            (start.elapsed().as_secs_f64() * 1_000_000.0) / (iters as f64)
        );
    }

    // 6. DHT classifier on 200-file torrent + 20 custom keywords
    {
        let files: Vec<TorrentFile> = (0..200)
            .map(|i| TorrentFile {
                path: format!(
                    "Season_01/Episode_{i:03}/Show.Name.S01E{i:03}.1080p.WEB-DL.x265.MKV"
                ),
                size: 500_000_000,
            })
            .collect();
        let custom: Vec<String> = (0..20).map(|i| format!("BlockedKeyword_{i}")).collect();
        let iters = 500;
        let start = Instant::now();
        for _ in 0..iters {
            let blocked = classifier::classify_torrent(
                "Complete Television Series Season 01 1080p WEB-DL",
                &files,
                &custom,
            );
            std::hint::black_box(blocked);
        }
        println!(
            "BENCH dht_classifier_200files: {:.3} ms/op",
            (start.elapsed().as_secs_f64() * 1000.0) / (iters as f64)
        );
    }

    // 7. HTML site engine dry_run_test (50 rows x 40 iters)
    {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        rt.block_on(async {
            let server = wiremock::MockServer::start().await;
            let mut html = String::from("<html><body><table><tbody>");
            for i in 0..50 {
                html.push_str(&format!(
                    "<tr class=\"row\"><td><a class=\"title\" href=\"/t/{i}\">Ubuntu 24.04 Release {i}</a></td>\
                    <td><a class=\"mag\" href=\"magnet:?xt=urn:btih:{h}\">M</a></td>\
                    <td class=\"size\">1.5 GB</td><td class=\"seeds\">42</td><td class=\"leeches\">7</td>\
                    <td class=\"age\">2 hours ago</td></tr>",
                    h = make_hash(90_000 + i)
                ));
            }
            html.push_str("</tbody></table></body></html>");
            wiremock::Mock::given(wiremock::matchers::method("GET"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_string(html))
                .mount(&server)
                .await;

            let yaml = format!(
                r#"
slug: bench-html
name: BenchHTML
base_url: "{}"
enabled: true
pacing:
  min_interval_ms: 0
request:
  method: GET
  url: "{{{{base_url}}}}/search?q={{{{query_encoded}}}}"
response:
  format: html
  item_selector: "tr.row"
fields:
  name:
    selector: "a.title"
    transforms: [trim]
  canonical_url:
    selector: "a.title@href"
    transforms: [trim]
  magnet_url:
    selector: "a.mag@href"
    transforms: [trim]
  size_in_bytes:
    selector: "td.size"
    transforms: [trim, parse_size]
  seeders:
    selector: "td.seeds"
    transforms: [trim, parse_int]
  leechers:
    selector: "td.leeches"
    transforms: [trim, parse_int]
  published_at:
    selector: "td.age"
    transforms:
      - trim
      - parse_date: relative
categories:
  fallback: 8000
  map: {{}}
"#,
                server.uri()
            );
            let def = SiteDefinition::from_yaml(&yaml).expect("parse yaml");
            let client = SiteHttpClient::new_allow_private();
            let pacer = SitePacer::new();
            let _reg = SiteRegistry::open(store.clone(), _dir.path().join("sites")).expect("reg");

            let iters = 40;
            let start = Instant::now();
            for _ in 0..iters {
                let res = dry_run_test_paced(&def, "ubuntu", &client, &pacer, &store)
                    .await
                    .expect("dry run");
                std::hint::black_box(res.torrents.len());
            }
            println!(
                "BENCH html_site_50rows: {:.3} ms/op",
                (start.elapsed().as_secs_f64() * 1000.0) / (iters as f64)
            );
        });
    }
}
