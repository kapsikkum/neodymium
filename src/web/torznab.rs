use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::SocketAddr;

use axum::extract::{RawQuery, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};

use crate::auth::{self, ApiScope};
use crate::db::TorrentRecord;
use crate::taxonomy;
use crate::torrents::{self, ParsedQuery, SearchFilters, SortDir, SortField};
use crate::web::middleware::{
    extract_api_key, parse_lowercase_query, request_base_url, OptionalConnectInfo,
};
use crate::web::state::AppState;

const XML_CONTENT_TYPE: &str = "application/xml; charset=utf-8";
const DEFAULT_TORZNAB_LIMIT: usize = 100;

/// Handle `GET /api` and `GET /api/torznab` Torznab XML requests.
pub async fn handle_torznab(
    State(state): State<AppState>,
    OptionalConnectInfo(connect_info): OptionalConnectInfo,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let params = parse_lowercase_query(raw_query.as_deref());

    let require_key = match state
        .store
        .blocking(|s| Ok(s.get_app_setting("require_torznab_api_key")?.as_deref() != Some("false")))
        .await
    {
        Ok(val) => val,
        Err(err) => {
            tracing::error!(error = %err, "failed to read require_torznab_api_key");
            return xml_error(900, "Internal error");
        }
    };

    if require_key {
        let Some(raw_key) = extract_api_key(&headers, &params) else {
            return xml_error(100, "Incorrect user credentials");
        };
        let verified = state
            .store
            .blocking(move |s| Ok(auth::verify_api_key(&s, &raw_key, ApiScope::Torznab)))
            .await;
        match verified {
            Ok(Ok(Some(_))) => {}
            Ok(Ok(None)) => return xml_error(100, "Incorrect user credentials"),
            Ok(Err(err)) => {
                tracing::error!(error = %err, "torznab api key verification error");
                return xml_error(900, "Internal error");
            }
            Err(err) => {
                tracing::error!(error = %err, "torznab store blocking error");
                return xml_error(900, "Internal error");
            }
        }
    }

    let Some(t_raw) = params.get("t").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return xml_error(200, "Missing parameter (t)");
    };

    let func = t_raw.to_ascii_lowercase();
    match func.as_str() {
        "caps" => xml_response(build_caps_xml()),
        "details" | "getnfo" | "get" | "cartadd" | "cartdel" | "comments" | "commentadd"
        | "register" | "user" => xml_error(203, "Function not available"),
        "search" | "tvsearch" | "movie" | "music" | "audio" | "book" => {
            handle_search_func(&state, connect_info, &headers, &params, &func).await
        }
        _ => xml_error(202, "No such function"),
    }
}

async fn handle_search_func(
    state: &AppState,
    connect_info: Option<SocketAddr>,
    headers: &HeaderMap,
    params: &HashMap<String, String>,
    func: &str,
) -> Response {
    let base_url = request_base_url(headers, connect_info, &state.config.trusted_proxies);
    let term = build_search_term(func, params);

    if term.is_none() && has_unsupported_id_param(params) {
        return xml_response(build_rss_xml(&base_url, 0, 0, &[]));
    }

    let raw_cat = params
        .get("cat")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());

    let category_ids = match raw_cat {
        Some(cat_str) => {
            let mut ids = Vec::new();
            for part in cat_str.split(',') {
                if let Ok(id) = part.trim().parse::<u32>() {
                    if taxonomy::by_id(id).is_some() && !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
            if ids.is_empty() {
                return xml_response(build_rss_xml(&base_url, 0, 0, &[]));
            }
            ids
        }
        None => Vec::new(),
    };

    let limit = params
        .get("limit")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_TORZNAB_LIMIT)
        .clamp(1, DEFAULT_TORZNAB_LIMIT);

    let offset = params
        .get("offset")
        .and_then(|s| s.trim().parse::<i64>().ok())
        .map(|v| v.max(0) as usize)
        .unwrap_or(0);

    let filters = SearchFilters {
        category_ids: category_ids.clone(),
        include_dht: false,
        sort: SortField::PublishedAt,
        dir: SortDir::Desc,
        limit,
        offset,
        ..Default::default()
    };

    if let Some(term_str) = term {
        let parsed = ParsedQuery::plain(&term_str);
        if offset == 0 {
            let _ = state.search.await_search(&parsed).await;
        }
        let search_filters = SearchFilters {
            sort: SortField::Relevance,
            ..filters
        };
        let res = state
            .store
            .blocking(move |s| torrents::search_torrents(&s, &parsed, &search_filters))
            .await;
        match res {
            Ok(result) => xml_response(build_rss_xml(
                &base_url,
                offset,
                result.total,
                &result.items,
            )),
            Err(err) => {
                tracing::error!(error = %err, "torznab search failed");
                xml_error(900, "Search failed")
            }
        }
    } else {
        let res = state
            .store
            .blocking(move |s| torrents::list_latest(&s, &filters))
            .await;
        match res {
            Ok((items, total)) => {
                if items.is_empty() && offset == 0 {
                    let cat_label = raw_cat.unwrap_or("all");
                    let placeholder_cat = category_ids
                        .first()
                        .copied()
                        .unwrap_or_else(taxonomy::other_id);
                    xml_response(build_placeholder_rss_xml(
                        &base_url,
                        cat_label,
                        placeholder_cat,
                    ))
                } else {
                    xml_response(build_rss_xml(&base_url, offset, total, &items))
                }
            }
            Err(err) => {
                tracing::error!(error = %err, "torznab latest listing failed");
                xml_error(900, "Latest listing failed")
            }
        }
    }
}

fn param_non_empty<'a>(params: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    params.get(key).map(|s| s.trim()).filter(|s| !s.is_empty())
}

fn has_unsupported_id_param(params: &HashMap<String, String>) -> bool {
    const ID_PARAMS: &[&str] = &[
        "imdbid", "tvdbid", "tmdbid", "rid", "tvmazeid", "traktid", "doubanid",
    ];
    ID_PARAMS
        .iter()
        .any(|k| param_non_empty(params, k).is_some())
}

fn build_search_term(func: &str, params: &HashMap<String, String>) -> Option<String> {
    let q = param_non_empty(params, "q");
    let mut parts: Vec<String> = Vec::new();
    if let Some(q_str) = q {
        parts.push(q_str.to_string());
    }

    match func {
        "tvsearch" => {
            let season = param_non_empty(params, "season");
            let ep = param_non_empty(params, "ep");
            if let Some(token) = format_tv_episode_token(season, ep) {
                parts.push(token);
            }
        }
        "movie" => {
            if let Some(year) = param_non_empty(params, "year") {
                let already_present = q.is_some_and(|q_str| {
                    q_str
                        .split(|c: char| !c.is_alphanumeric())
                        .any(|tok| tok == year)
                });
                if !already_present {
                    parts.push(year.to_string());
                }
            }
        }
        "music" | "audio" => {
            for key in ["artist", "album", "year"] {
                if let Some(val) = param_non_empty(params, key) {
                    parts.push(val.to_string());
                }
            }
        }
        "book" => {
            for key in ["author", "title"] {
                if let Some(val) = param_non_empty(params, key) {
                    parts.push(val.to_string());
                }
            }
        }
        _ => {}
    }

    let joined = parts.join(" ").trim().to_string();
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

fn format_tv_episode_token(season: Option<&str>, ep: Option<&str>) -> Option<String> {
    match (season, ep) {
        (Some(s), Some(e)) => {
            if s.len() == 4 && s.chars().all(|c| c.is_ascii_digit()) {
                if let Some((m_raw, d_raw)) = e.split_once('/').or_else(|| e.split_once('.')) {
                    if let (Ok(m), Ok(d)) =
                        (m_raw.trim().parse::<u32>(), d_raw.trim().parse::<u32>())
                    {
                        return Some(format!("{s}.{m:02}.{d:02}"));
                    }
                }
            }
            let s_num = s.trim_start_matches(['s', 'S']).parse::<u32>().ok();
            let e_num = e.trim_start_matches(['e', 'E']).parse::<u32>().ok();
            match (s_num, e_num) {
                (Some(sn), Some(en)) => Some(format!("S{sn:02}E{en:02}")),
                (Some(sn), None) => Some(format!("S{sn:02} {e}")),
                (None, _) => Some(format!("{s} {e}")),
            }
        }
        (Some(s), None) => {
            if let Ok(sn) = s.trim_start_matches(['s', 'S']).parse::<u32>() {
                Some(format!("S{sn:02}"))
            } else {
                Some(s.to_string())
            }
        }
        (None, Some(e)) => Some(e.to_string()),
        (None, None) => None,
    }
}

fn xml_response(body: String) -> Response {
    (StatusCode::OK, [(CONTENT_TYPE, XML_CONTENT_TYPE)], body).into_response()
}

fn xml_error(code: u32, description: &str) -> Response {
    let desc = escape_xml_attr(description);
    xml_response(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<error code=\"{code}\" description=\"{desc}\"/>\n"
    ))
}

fn build_caps_xml() -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <caps>\n\
           <server title=\"Neodymium\"/>\n\
           <limits default=\"100\" max=\"100\"/>\n\
           <searching>\n\
             <search available=\"yes\" supportedParams=\"q\"/>\n\
             <tv-search available=\"yes\" supportedParams=\"q,season,ep\"/>\n\
             <movie-search available=\"yes\" supportedParams=\"q\"/>\n\
             <music-search available=\"yes\" supportedParams=\"q,artist,album\"/>\n\
             <audio-search available=\"yes\" supportedParams=\"q,artist,album\"/>\n\
             <book-search available=\"yes\" supportedParams=\"q,author,title\"/>\n\
           </searching>\n\
           <categories>\n",
    );

    for node in taxonomy::tree() {
        let parent_name = escape_xml_attr(node.category.name);
        if node.children.is_empty() {
            let _ = writeln!(
                out,
                "    <category id=\"{}\" name=\"{parent_name}\"/>",
                node.category.id
            );
        } else {
            let _ = writeln!(
                out,
                "    <category id=\"{}\" name=\"{parent_name}\">",
                node.category.id
            );
            for child in node.children {
                let child_name = escape_xml_attr(child.name);
                let _ = writeln!(
                    out,
                    "      <subcat id=\"{}\" name=\"{child_name}\"/>",
                    child.id
                );
            }
            out.push_str("    </category>\n");
        }
    }

    out.push_str("  </categories>\n</caps>\n");
    out
}

fn build_rss_xml(base_url: &str, offset: usize, total: usize, items: &[TorrentRecord]) -> String {
    let mut out = rss_header(base_url, offset, total);

    for rec in items {
        let title = escape_xml_text(&rec.name);
        let guid = escape_xml_text(&rec.magnet_hash);
        let link = escape_xml_text(&rec.magnet_url);
        let comments = escape_xml_text(&format!("{base_url}/torrents/{}", rec.id));
        let pub_date = format_rfc822(rec.published_at);
        let enclosure_url = escape_xml_attr(&rec.magnet_url);
        let infohash = escape_xml_attr(&rec.magnet_hash);
        let root_cat = taxonomy::root_id(rec.category_id);
        let seeders = rec.seeders.unwrap_or(0);
        let leechers = rec.leechers.unwrap_or(0);
        let peers = seeders.saturating_add(leechers);

        let _ = writeln!(out, "    <item>");
        let _ = writeln!(out, "      <title>{title}</title>");
        let _ = writeln!(out, "      <guid isPermaLink=\"false\">{guid}</guid>");
        let _ = writeln!(out, "      <link>{link}</link>");
        let _ = writeln!(out, "      <comments>{comments}</comments>");
        let _ = writeln!(out, "      <pubDate>{pub_date}</pubDate>");
        let _ = writeln!(out, "      <size>{}</size>", rec.size_in_bytes);
        let _ = writeln!(out, "      <category>{}</category>", rec.category_id);
        let _ = writeln!(
            out,
            "      <enclosure url=\"{enclosure_url}\" length=\"{}\" type=\"application/x-bittorrent\"/>",
            rec.size_in_bytes
        );
        let _ = writeln!(
            out,
            "      <torznab:attr name=\"category\" value=\"{root_cat}\"/>"
        );
        if rec.category_id != root_cat {
            let _ = writeln!(
                out,
                "      <torznab:attr name=\"category\" value=\"{}\"/>",
                rec.category_id
            );
        }
        let _ = writeln!(
            out,
            "      <torznab:attr name=\"size\" value=\"{}\"/>",
            rec.size_in_bytes
        );
        let _ = writeln!(
            out,
            "      <torznab:attr name=\"seeders\" value=\"{seeders}\"/>"
        );
        let _ = writeln!(
            out,
            "      <torznab:attr name=\"leechers\" value=\"{leechers}\"/>"
        );
        let _ = writeln!(
            out,
            "      <torznab:attr name=\"peers\" value=\"{peers}\"/>"
        );
        let _ = writeln!(
            out,
            "      <torznab:attr name=\"infohash\" value=\"{infohash}\"/>"
        );
        let _ = writeln!(
            out,
            "      <torznab:attr name=\"magneturl\" value=\"{enclosure_url}\"/>"
        );
        let _ = writeln!(
            out,
            "      <torznab:attr name=\"downloadvolumefactor\" value=\"0\"/>"
        );
        let _ = writeln!(
            out,
            "      <torznab:attr name=\"uploadvolumefactor\" value=\"1\"/>"
        );
        let _ = writeln!(out, "    </item>");
    }

    out.push_str("  </channel>\n</rss>\n");
    out
}

fn build_placeholder_rss_xml(base_url: &str, cat_label: &str, cat_id: u32) -> String {
    let mut out = rss_header(base_url, 0, 1);
    let safe_cat_label = sanitize_guid_part(cat_label);
    let root_cat = taxonomy::root_id(cat_id);
    let link_text = escape_xml_text(&format!("{base_url}/"));
    let link_attr = escape_xml_attr(&format!("{base_url}/"));
    let pub_date = format_rfc822(Utc::now().timestamp());

    let _ = writeln!(out, "    <item>");
    let _ = writeln!(
        out,
        "      <title>Neodymium has nothing indexed in these categories yet</title>"
    );
    let _ = writeln!(
        out,
        "      <guid isPermaLink=\"false\">neodymium-placeholder-{safe_cat_label}</guid>"
    );
    let _ = writeln!(out, "      <link>{link_text}</link>");
    let _ = writeln!(out, "      <pubDate>{pub_date}</pubDate>");
    let _ = writeln!(out, "      <size>1</size>");
    let _ = writeln!(out, "      <category>{cat_id}</category>");
    let _ = writeln!(
        out,
        "      <enclosure url=\"{link_attr}\" length=\"1\" type=\"application/x-bittorrent\"/>"
    );
    let _ = writeln!(
        out,
        "      <torznab:attr name=\"category\" value=\"{root_cat}\"/>"
    );
    if cat_id != root_cat {
        let _ = writeln!(
            out,
            "      <torznab:attr name=\"category\" value=\"{cat_id}\"/>"
        );
    }
    let _ = writeln!(out, "      <torznab:attr name=\"size\" value=\"1\"/>");
    let _ = writeln!(out, "      <torznab:attr name=\"seeders\" value=\"0\"/>");
    let _ = writeln!(out, "      <torznab:attr name=\"leechers\" value=\"0\"/>");
    let _ = writeln!(out, "      <torznab:attr name=\"peers\" value=\"0\"/>");
    let _ = writeln!(
        out,
        "      <torznab:attr name=\"downloadvolumefactor\" value=\"0\"/>"
    );
    let _ = writeln!(
        out,
        "      <torznab:attr name=\"uploadvolumefactor\" value=\"1\"/>"
    );
    let _ = writeln!(out, "    </item>");
    out.push_str("  </channel>\n</rss>\n");
    out
}

fn rss_header(base_url: &str, offset: usize, total: usize) -> String {
    let self_href = escape_xml_attr(&format!("{base_url}/api"));
    let link = escape_xml_text(&format!("{base_url}/"));
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <rss version=\"2.0\" xmlns:atom=\"http://www.w3.org/2005/Atom\" xmlns:torznab=\"http://torznab.com/schemas/2015/feed\" xmlns:newznab=\"http://www.newznab.com/DTD/2010/feeds/attributes/\">\n\
           <channel>\n\
             <atom:link href=\"{self_href}\" rel=\"self\" type=\"application/rss+xml\"/>\n\
             <title>Neodymium</title>\n\
             <description>Neodymium Torznab Feed</description>\n\
             <link>{link}</link>\n\
             <newznab:response offset=\"{offset}\" total=\"{total}\"/>\n"
    )
}

fn format_rfc822(ts: i64) -> String {
    DateTime::<Utc>::from_timestamp(ts, 0)
        .unwrap_or_else(Utc::now)
        .to_rfc2822()
}

fn sanitize_guid_part(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ','))
        .collect();
    if cleaned.is_empty() {
        "all".to_string()
    } else {
        cleaned
    }
}

/// Strip illegal XML 1.0 characters before escaping.
pub fn strip_illegal_xml_chars(input: &str) -> String {
    input
        .chars()
        .filter(|&c| {
            matches!(c, '\t' | '\n' | '\r')
                || ('\u{0020}'..='\u{D7FF}').contains(&c)
                || ('\u{E000}'..='\u{FFFD}').contains(&c)
                || ('\u{10000}'..='\u{10FFFF}').contains(&c)
        })
        .collect()
}

fn escape_xml_text(input: &str) -> String {
    let clean = strip_illegal_xml_chars(input);
    let mut out = String::with_capacity(clean.len());
    for ch in clean.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_xml_attr(input: &str) -> String {
    let clean = strip_illegal_xml_chars(input);
    let mut out = String::with_capacity(clean.len());
    for ch in clean.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}
