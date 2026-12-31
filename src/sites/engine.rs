use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use quick_xml::events::Event;
use quick_xml::Reader;
use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};
use serde_json::Value;
use url::Url;

use crate::db::Store;
use crate::net_safety;
use crate::sites::http::{NetworkSettings, SiteHttpClient};
use crate::sites::magnet;
use crate::sites::pacer::SitePacer;
use crate::sites::schema::{
    split_selector_attr, FieldRule, FieldSource, ResponseFormat, SiteDefinition, SiteError,
    Transform,
};
use crate::torrents::{self, NewTorrent};

const MAX_XML_DEPTH: usize = 64;

/// Output returned by executing a declarative site definition against a query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteSearchOutput {
    pub torrents: Vec<NewTorrent>,
    pub raw_count: usize,
    pub warnings: Vec<String>,
    pub latency_ms: u64,
}

/// Pre-parsed CSS selector paired with an optional `@attr` suffix.
#[derive(Debug)]
struct CompiledSelector {
    selector: Option<Selector>,
    attr: Option<String>,
}

impl CompiledSelector {
    fn parse(raw: &str) -> Result<Self, SiteError> {
        let (sel_part, attr_opt) = split_selector_attr(raw);
        let selector = if sel_part.is_empty() {
            if attr_opt.is_none() {
                return Err(SiteError::InvalidSelector {
                    selector: raw.to_string(),
                    reason: "selector must not be empty".to_string(),
                });
            }
            None
        } else {
            Some(
                Selector::parse(sel_part).map_err(|err| SiteError::InvalidSelector {
                    selector: raw.to_string(),
                    reason: err.to_string(),
                })?,
            )
        };
        Ok(Self {
            selector,
            attr: attr_opt.map(ToString::to_string),
        })
    }
}

/// Pre-parsed HTML CSS selectors for list items, optional detail links, and named field rules.
#[derive(Debug)]
struct CompiledHtmlSelectors {
    item_selector: Selector,
    detail_link_selector: Option<CompiledSelector>,
    field_selectors: [Option<CompiledSelector>; 10],
}

impl CompiledHtmlSelectors {
    fn from_definition(def: &SiteDefinition) -> Result<Self, SiteError> {
        let item_sel_str =
            def.response.item_selector.as_deref().ok_or_else(|| {
                SiteError::InvalidField("missing response.item_selector".to_string())
            })?;
        let item_selector =
            Selector::parse(item_sel_str).map_err(|err| SiteError::InvalidSelector {
                selector: item_sel_str.to_string(),
                reason: err.to_string(),
            })?;

        let detail_link_selector = match &def.response.detail {
            Some(detail_cfg) => Some(CompiledSelector::parse(&detail_cfg.url_selector)?),
            None => None,
        };

        let mut field_selectors: [Option<CompiledSelector>; 10] = std::array::from_fn(|_| None);
        for (slot, (_field_name, rule_opt)) in def.fields.named_rules().into_iter().enumerate() {
            if let Some(selector_raw) = rule_opt
                .and_then(|rule| rule.selector.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                field_selectors[slot] = Some(CompiledSelector::parse(selector_raw)?);
            }
        }

        Ok(Self {
            item_selector,
            detail_link_selector,
            field_selectors,
        })
    }
}

/// Precompiled regex cache keyed by pattern string for a site definition.
#[derive(Debug)]
struct CompiledRegexes {
    map: HashMap<String, Regex>,
}

impl CompiledRegexes {
    fn from_definition(def: &SiteDefinition) -> Result<Self, SiteError> {
        let mut map = HashMap::new();
        for (_, rule_opt) in def.fields.named_rules() {
            let Some(rule) = rule_opt else {
                continue;
            };
            for transform in &rule.transforms {
                if let Transform::Regex { pattern, .. } = transform {
                    if !map.contains_key(pattern) {
                        let re = Regex::new(pattern).map_err(|err| SiteError::InvalidRegex {
                            pattern: pattern.clone(),
                            reason: err.to_string(),
                        })?;
                        map.insert(pattern.clone(), re);
                    }
                }
            }
        }
        Ok(Self { map })
    }

    fn get(&self, pattern: &str) -> Option<&Regex> {
        self.map.get(pattern)
    }
}

/// Pre-compiled regex transforms and HTML CSS selectors reusable across searches.
#[derive(Debug)]
pub struct CompiledSite {
    regexes: CompiledRegexes,
    html: Option<CompiledHtmlSelectors>,
}

impl CompiledSite {
    /// Compile all regex transforms and, for HTML sites, CSS selectors for `def`.
    pub fn from_definition(def: &SiteDefinition) -> Result<Self, SiteError> {
        let regexes = CompiledRegexes::from_definition(def)?;
        let html = if def.response.format == ResponseFormat::Html {
            Some(CompiledHtmlSelectors::from_definition(def)?)
        } else {
            None
        };
        Ok(Self { regexes, html })
    }
}

#[derive(Debug, Default)]
struct ExtractedFields {
    name: Option<String>,
    magnet_url: Option<String>,
    magnet_hash: Option<String>,
    size_in_bytes: Option<String>,
    seeders: Option<String>,
    leechers: Option<String>,
    published_at: Option<String>,
    canonical_url: Option<String>,
    category_raw: Option<String>,
    description: Option<String>,
}

impl ExtractedFields {
    fn field_mut(&mut self, field_name: &str) -> &mut Option<String> {
        match field_name {
            "name" => &mut self.name,
            "magnet_url" => &mut self.magnet_url,
            "magnet_hash" => &mut self.magnet_hash,
            "size_in_bytes" => &mut self.size_in_bytes,
            "seeders" => &mut self.seeders,
            "leechers" => &mut self.leechers,
            "published_at" => &mut self.published_at,
            "canonical_url" => &mut self.canonical_url,
            "category_raw" => &mut self.category_raw,
            "description" => &mut self.description,
            _ => unreachable!("unknown field name {field_name}"),
        }
    }
}

/// Execute a site definition against the given query using `http`, `pacer`, and `store`
/// (read-only on `store` for network settings and `existing_canonical_urls` skip checks).
pub async fn execute_site(
    def: &SiteDefinition,
    source_id: u64,
    query: &str,
    http: &SiteHttpClient,
    pacer: &SitePacer,
    store: &Store,
) -> Result<SiteSearchOutput, SiteError> {
    let compiled = CompiledSite::from_definition(def)?;
    execute_site_inner(def, &compiled, source_id, query, http, pacer, store, true).await
}

/// Execute a site definition reusing pre-compiled regexes and HTML CSS selectors.
pub async fn execute_site_compiled(
    def: &SiteDefinition,
    compiled: &CompiledSite,
    source_id: u64,
    query: &str,
    http: &SiteHttpClient,
    pacer: &SitePacer,
    store: &Store,
) -> Result<SiteSearchOutput, SiteError> {
    execute_site_inner(def, compiled, source_id, query, http, pacer, store, true).await
}

#[allow(clippy::too_many_arguments)]
async fn execute_site_inner(
    def: &SiteDefinition,
    compiled: &CompiledSite,
    source_id: u64,
    query: &str,
    http: &SiteHttpClient,
    pacer: &SitePacer,
    store: &Store,
    skip_existing: bool,
) -> Result<SiteSearchOutput, SiteError> {
    let started = Instant::now();
    let settings = store.blocking(|s| NetworkSettings::load(&s)).await?;
    let target_url = def.render_url(query);

    let body = {
        let _permit = pacer.acquire(&def.slug, &def.pacing).await;
        http.fetch_text(
            &target_url,
            &def.request.method,
            &def.request.headers,
            def.pacing.timeout_secs,
            &def.network,
            &settings,
        )
        .await?
    };

    let mut warnings = Vec::new();
    let (raw_count, torrents) = match def.response.format {
        ResponseFormat::Json => {
            parse_json(def, source_id, &body, &compiled.regexes, &mut warnings)?
        }
        ResponseFormat::Rss => parse_rss(def, source_id, &body, &compiled.regexes, &mut warnings)?,
        ResponseFormat::Html => {
            parse_html(
                def,
                source_id,
                &body,
                compiled,
                http,
                pacer,
                store,
                &settings,
                skip_existing,
                &mut warnings,
            )
            .await?
        }
    };

    Ok(SiteSearchOutput {
        torrents,
        raw_count,
        warnings,
        latency_ms: started.elapsed().as_millis() as u64,
    })
}

/// Run a live dry-run test of `def` without writing any records to the database.
pub async fn dry_run_test(
    def: &SiteDefinition,
    query: &str,
    http: &SiteHttpClient,
    store: &Store,
) -> Result<SiteSearchOutput, SiteError> {
    let pacer = SitePacer::new();
    dry_run_test_paced(def, query, http, &pacer, store).await
}

/// Run a live dry-run test of `def` sharing an existing [`SitePacer`], without writing to DB.
pub async fn dry_run_test_paced(
    def: &SiteDefinition,
    query: &str,
    http: &SiteHttpClient,
    pacer: &SitePacer,
    store: &Store,
) -> Result<SiteSearchOutput, SiteError> {
    def.validate()?;
    let compiled = CompiledSite::from_definition(def)?;
    execute_site_inner(def, &compiled, 0, query, http, pacer, store, false).await
}

fn parse_json(
    def: &SiteDefinition,
    source_id: u64,
    body: &str,
    regexes: &CompiledRegexes,
    warnings: &mut Vec<String>,
) -> Result<(usize, Vec<NewTorrent>), SiteError> {
    let root: Value = serde_json::from_str(body)
        .map_err(|err| SiteError::Parse(format!("invalid json from {}: {err}", def.slug)))?;

    let items_node = match def
        .response
        .items_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(path) => match json_get_path(&root, path) {
            Some(val) if !val.is_null() => val,
            _ => return Ok((0, Vec::new())),
        },
        None => &root,
    };

    let Some(items) = items_node.as_array() else {
        return Ok((0, Vec::new()));
    };

    let expand_path = def
        .response
        .expand_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut pairs: Vec<(&Value, Option<&Value>)> = Vec::new();
    for item in items {
        if let Some(exp) = expand_path {
            if let Some(children) = json_get_path(item, exp).and_then(Value::as_array) {
                for child in children {
                    pairs.push((child, Some(item)));
                }
            }
        } else {
            pairs.push((item, None));
        }
    }

    let raw_count = pairs.len();
    let mut torrents = Vec::with_capacity(raw_count);
    for (item, parent) in pairs {
        let mut extracted = ExtractedFields::default();
        for (field_name, rule_opt) in def.fields.named_rules() {
            let Some(rule) = rule_opt else {
                continue;
            };
            let raw = extract_json_rule(item, parent, rule);
            *extracted.field_mut(field_name) = apply_transforms(raw, rule, &def.base_url, regexes);
        }
        if let Some(torrent) = finalize_torrent(def, source_id, extracted, warnings) {
            torrents.push(torrent);
        }
    }

    Ok((raw_count, torrents))
}

fn extract_json_rule(item: &Value, parent: Option<&Value>, rule: &FieldRule) -> Option<String> {
    let selector = rule
        .selector
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let (target_node, path) = if let Some(stripped) = selector.strip_prefix("parent.") {
        (parent?, stripped)
    } else if rule.from == FieldSource::Parent {
        (parent?, selector)
    } else {
        (item, selector)
    };
    let val = json_get_path(target_node, path)?;
    json_value_to_string(val)
}

fn json_get_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = root;
    for segment in path.split('.').map(str::trim).filter(|s| !s.is_empty()) {
        match current {
            Value::Object(map) => {
                current = map.get(segment)?;
            }
            Value::Array(arr) => {
                let idx = segment.parse::<usize>().ok()?;
                current = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(current)
}

fn json_value_to_string(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Array(_) | Value::Object(_) => None,
    }
}

#[derive(Debug, Default)]
struct XmlNode {
    tag: String,
    attrs: Vec<(String, String)>,
    text: String,
    children: Vec<XmlNode>,
}

impl Drop for XmlNode {
    fn drop(&mut self) {
        let mut stack = std::mem::take(&mut self.children);
        while let Some(mut node) = stack.pop() {
            stack.append(&mut node.children);
        }
    }
}

impl XmlNode {
    fn tag_matches(&self, pattern: &str) -> bool {
        let pat = pattern.trim();
        if pat.is_empty() {
            return false;
        }
        if self.tag.eq_ignore_ascii_case(pat) {
            return true;
        }
        if !pat.contains(':') {
            let local = self
                .tag
                .split_once(':')
                .map(|(_, l)| l)
                .unwrap_or(&self.tag);
            if local.eq_ignore_ascii_case(pat) {
                return true;
            }
        }
        false
    }

    fn attr(&self, name: &str) -> Option<&str> {
        let target = name.trim();
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(target))
            .map(|(_, v)| v.as_str())
    }

    fn collect_text(&self) -> String {
        let mut out = String::new();
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            out.push_str(&node.text);
            for child in node.children.iter().rev() {
                stack.push(child);
            }
        }
        out
    }

    fn find_descendants<'a>(&'a self, tags: &[&str], out: &mut Vec<&'a XmlNode>) {
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if tags.iter().any(|t| node.tag_matches(t)) {
                out.push(node);
                continue;
            }
            for child in node.children.iter().rev() {
                stack.push(child);
            }
        }
    }

    fn find_child_path<'a>(&'a self, path: &str) -> Option<&'a XmlNode> {
        let parts: Vec<&str> = path
            .split(['>', '/'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if parts.is_empty() {
            return Some(self);
        }
        let mut current = self;
        for part in parts {
            current = current.children.iter().find(|c| c.tag_matches(part))?;
        }
        Some(current)
    }
}

fn parse_xml_tree(xml: &str) -> Result<XmlNode, SiteError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut stack = vec![XmlNode {
        tag: "__root__".to_string(),
        attrs: Vec::new(),
        text: String::new(),
        children: Vec::new(),
    }];

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                if stack.len() > MAX_XML_DEPTH {
                    return Err(SiteError::Parse(format!(
                        "xml nesting exceeds max depth ({MAX_XML_DEPTH})"
                    )));
                }
                let tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let mut attrs = Vec::new();
                for attr_res in e.attributes() {
                    let attr = attr_res
                        .map_err(|err| SiteError::Parse(format!("xml attr error: {err}")))?;
                    let k = String::from_utf8_lossy(attr.key.as_ref()).into_owned();
                    let v = attr
                        .unescape_value()
                        .map_err(|err| SiteError::Parse(format!("xml attr value error: {err}")))?
                        .into_owned();
                    attrs.push((k, v));
                }
                stack.push(XmlNode {
                    tag,
                    attrs,
                    text: String::new(),
                    children: Vec::new(),
                });
            }
            Ok(Event::Empty(e)) => {
                if stack.len() > MAX_XML_DEPTH {
                    return Err(SiteError::Parse(format!(
                        "xml nesting exceeds max depth ({MAX_XML_DEPTH})"
                    )));
                }
                let tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let mut attrs = Vec::new();
                for attr_res in e.attributes() {
                    let attr = attr_res
                        .map_err(|err| SiteError::Parse(format!("xml attr error: {err}")))?;
                    let k = String::from_utf8_lossy(attr.key.as_ref()).into_owned();
                    let v = attr
                        .unescape_value()
                        .map_err(|err| SiteError::Parse(format!("xml attr value error: {err}")))?
                        .into_owned();
                    attrs.push((k, v));
                }
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(XmlNode {
                        tag,
                        attrs,
                        text: String::new(),
                        children: Vec::new(),
                    });
                }
            }
            Ok(Event::Text(e)) => {
                let text = e
                    .unescape()
                    .map_err(|err| SiteError::Parse(format!("xml text error: {err}")))?
                    .into_owned();
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&text);
                }
            }
            Ok(Event::CData(e)) => {
                let text = String::from_utf8_lossy(e.as_ref()).into_owned();
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&text);
                }
            }
            Ok(Event::End(_)) => {
                if stack.len() > 1 {
                    let node = stack.pop().expect("stack len checked > 1");
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => {
                return Err(SiteError::Parse(format!("xml parse error: {err}")));
            }
            _ => {}
        }
    }

    while stack.len() > 1 {
        let node = stack.pop().expect("stack len checked > 1");
        if let Some(parent) = stack.last_mut() {
            parent.children.push(node);
        }
    }

    Ok(stack.pop().unwrap_or_default())
}

fn parse_rss(
    def: &SiteDefinition,
    source_id: u64,
    body: &str,
    regexes: &CompiledRegexes,
    warnings: &mut Vec<String>,
) -> Result<(usize, Vec<NewTorrent>), SiteError> {
    let root = parse_xml_tree(body)?;
    let selector_raw = def
        .response
        .item_selector
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("item");
    let tags: Vec<&str> = selector_raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    let mut items = Vec::new();
    root.find_descendants(&tags, &mut items);

    let raw_count = items.len();
    let mut torrents = Vec::with_capacity(raw_count);
    for item in items {
        let mut extracted = ExtractedFields::default();
        for (field_name, rule_opt) in def.fields.named_rules() {
            let Some(rule) = rule_opt else {
                continue;
            };
            let raw = extract_rss_rule(item, rule);
            *extracted.field_mut(field_name) = apply_transforms(raw, rule, &def.base_url, regexes);
        }
        if let Some(torrent) = finalize_torrent(def, source_id, extracted, warnings) {
            torrents.push(torrent);
        }
    }

    Ok((raw_count, torrents))
}

fn extract_rss_rule(item: &XmlNode, rule: &FieldRule) -> Option<String> {
    let selector = rule
        .selector
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let (path, attr) = split_selector_attr(selector);
    let node = if path.is_empty() {
        item
    } else {
        item.find_child_path(path)?
    };
    if let Some(attr_name) = attr {
        node.attr(attr_name).map(ToString::to_string)
    } else {
        Some(node.collect_text())
    }
}

#[allow(clippy::too_many_arguments)]
async fn parse_html(
    def: &SiteDefinition,
    source_id: u64,
    body: &str,
    compiled: &CompiledSite,
    http: &SiteHttpClient,
    pacer: &SitePacer,
    store: &Store,
    settings: &NetworkSettings,
    skip_existing: bool,
    warnings: &mut Vec<String>,
) -> Result<(usize, Vec<NewTorrent>), SiteError> {
    struct PendingHtmlItem {
        extracted: ExtractedFields,
        detail_url: Option<String>,
    }

    let html = compiled
        .html
        .as_ref()
        .ok_or_else(|| SiteError::InvalidField("missing response.item_selector".to_string()))?;

    let mut pending: Vec<PendingHtmlItem> = Vec::new();
    {
        let doc = Html::parse_document(body);
        for el in doc.select(&html.item_selector) {
            let mut extracted = ExtractedFields::default();
            for (slot, (field_name, rule_opt)) in def.fields.named_rules().into_iter().enumerate() {
                let Some(rule) = rule_opt else {
                    continue;
                };
                if rule.from == FieldSource::Detail {
                    continue;
                }
                let raw = html.field_selectors[slot]
                    .as_ref()
                    .and_then(|sel| extract_html_element_rule(el, sel));
                *extracted.field_mut(field_name) =
                    apply_transforms(raw, rule, &def.base_url, &compiled.regexes);
            }

            let detail_url = if def.response.detail.is_some() {
                html.detail_link_selector
                    .as_ref()
                    .and_then(|sel| extract_detail_url(el, sel, &def.base_url))
            } else {
                None
            };

            pending.push(PendingHtmlItem {
                extracted,
                detail_url,
            });
        }
    }

    let raw_count = pending.len();
    let Some(detail_cfg) = &def.response.detail else {
        let mut torrents = Vec::with_capacity(raw_count);
        for item in pending {
            if let Some(torrent) = finalize_torrent(def, source_id, item.extracted, warnings) {
                torrents.push(torrent);
            }
        }
        return Ok((raw_count, torrents));
    };

    let candidate_urls: Vec<String> = {
        let mut seen = HashSet::new();
        let mut urls = Vec::new();
        for item in &pending {
            let url = item
                .extracted
                .canonical_url
                .as_deref()
                .or(item.detail_url.as_deref());
            if let Some(u) = url.map(str::trim).filter(|s| !s.is_empty()) {
                if seen.insert(u.to_string()) {
                    urls.push(u.to_string());
                }
            }
        }
        urls
    };

    let existing = if !skip_existing || candidate_urls.is_empty() {
        HashSet::new()
    } else {
        let urls_clone = candidate_urls.clone();
        store
            .blocking(move |s| torrents::existing_canonical_urls(&s, &urls_clone))
            .await?
    };

    let mut torrents = Vec::new();
    let mut fetched_count = 0usize;
    for mut item in pending {
        let Some(detail_url) = item.detail_url.clone() else {
            warnings.push(format!("{}: item missing detail url", def.slug));
            continue;
        };
        let canonical_key = item
            .extracted
            .canonical_url
            .as_deref()
            .unwrap_or(&detail_url)
            .trim()
            .to_string();

        if existing.contains(&canonical_key) || existing.contains(detail_url.trim()) {
            continue;
        }
        if fetched_count >= detail_cfg.max_fetches {
            break;
        }

        if fetched_count > 0 && detail_cfg.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(detail_cfg.delay_ms)).await;
        }
        fetched_count += 1;

        let detail_html = {
            let _permit = pacer.acquire(&def.slug, &def.pacing).await;
            http.fetch_text(
                &detail_url,
                "GET",
                &def.request.headers,
                def.pacing.timeout_secs,
                &def.network,
                settings,
            )
            .await
        };

        let detail_body = match detail_html {
            Ok(html) => html,
            Err(err) => {
                warnings.push(format!(
                    "{}: detail fetch failed for {}: {err}",
                    def.slug,
                    net_safety::redact_url_for_log(&detail_url)
                ));
                continue;
            }
        };

        {
            let detail_doc = Html::parse_document(&detail_body);
            for (slot, (field_name, rule_opt)) in def.fields.named_rules().into_iter().enumerate() {
                let Some(rule) = rule_opt else {
                    continue;
                };
                if rule.from != FieldSource::Detail {
                    continue;
                }
                let raw = html.field_selectors[slot]
                    .as_ref()
                    .and_then(|sel| extract_html_doc_rule(&detail_doc, sel));
                let transformed = apply_transforms(raw, rule, &def.base_url, &compiled.regexes);
                if transformed.is_some() {
                    *item.extracted.field_mut(field_name) = transformed;
                }
            }
        }

        if item
            .extracted
            .canonical_url
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
        {
            item.extracted.canonical_url = Some(detail_url);
        }

        if let Some(torrent) = finalize_torrent(def, source_id, item.extracted, warnings) {
            torrents.push(torrent);
        }
    }

    Ok((raw_count, torrents))
}

fn extract_detail_url(
    el: ElementRef<'_>,
    compiled_sel: &CompiledSelector,
    base_url: &str,
) -> Option<String> {
    let target_el = match &compiled_sel.selector {
        Some(sel) => el.select(sel).next()?,
        None => el,
    };
    let raw = match compiled_sel.attr.as_deref() {
        Some(attr) => target_el.value().attr(attr)?.to_string(),
        None => target_el
            .value()
            .attr("href")
            .map(ToString::to_string)
            .unwrap_or_else(|| target_el.text().collect::<String>()),
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    join_url(base_url, trimmed)
}

fn extract_html_element_rule(
    el: ElementRef<'_>,
    compiled_sel: &CompiledSelector,
) -> Option<String> {
    let target = match &compiled_sel.selector {
        Some(sel) => el.select(sel).next()?,
        None => el,
    };
    read_element_value(target, compiled_sel.attr.as_deref())
}

fn extract_html_doc_rule(doc: &Html, compiled_sel: &CompiledSelector) -> Option<String> {
    let target = match &compiled_sel.selector {
        Some(sel) => doc.select(sel).next()?,
        None => doc.root_element(),
    };
    read_element_value(target, compiled_sel.attr.as_deref())
}

fn read_element_value(el: ElementRef<'_>, attr_opt: Option<&str>) -> Option<String> {
    match attr_opt {
        Some(attr) => el.value().attr(attr).map(ToString::to_string),
        None => {
            let mut out = String::new();
            let mut stack: Vec<_> = el.children().rev().collect();
            while let Some(node) = stack.pop() {
                match node.value() {
                    Node::Text(text) => out.push_str(&text.text),
                    Node::Element(element) => {
                        let name = element.name();
                        if name == "br" {
                            if !out.is_empty() && !out.ends_with(char::is_whitespace) {
                                out.push(' ');
                            }
                            continue;
                        }
                        if is_block_html_element(name)
                            && !out.is_empty()
                            && !out.ends_with(char::is_whitespace)
                        {
                            out.push(' ');
                        }
                        stack.extend(node.children().rev());
                    }
                    _ => {}
                }
            }
            Some(out)
        }
    }
}

fn is_block_html_element(name: &str) -> bool {
    matches!(
        name,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "dd"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hr"
            | "li"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "ul"
    )
}

fn apply_transforms(
    mut value: Option<String>,
    rule: &FieldRule,
    base_url: &str,
    regexes: &CompiledRegexes,
) -> Option<String> {
    for transform in &rule.transforms {
        let Some(current) = value else {
            break;
        };
        value = apply_single_transform(current, transform, base_url, regexes);
    }

    match value {
        Some(s) if !s.is_empty() => Some(s),
        _ => rule.default.clone().filter(|d| !d.is_empty()),
    }
}

fn apply_single_transform(
    value: String,
    transform: &Transform,
    base_url: &str,
    regexes: &CompiledRegexes,
) -> Option<String> {
    match transform {
        Transform::Trim => Some(value.trim().to_string()),
        Transform::Lowercase => Some(value.to_lowercase()),
        Transform::Regex { pattern, group } => {
            let re = regexes.get(pattern)?;
            let caps = re.captures(&value)?;
            caps.get(*group).map(|m| m.as_str().to_string())
        }
        Transform::Replace { from, to } => Some(value.replace(from, to)),
        Transform::UrlJoin => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                None
            } else {
                join_url(base_url, trimmed)
            }
        }
        Transform::ParseSize => parse_size_bytes(&value).map(|b| b.to_string()),
        Transform::ParseInt => parse_int_lenient(&value).map(|n| n.to_string()),
        Transform::ParseDate(fmt) => parse_date_unix(&value, fmt).map(|ts| ts.to_string()),
        Transform::Prefix(prefix) => Some(format!("{prefix}{value}")),
        Transform::Suffix(suffix) => Some(format!("{value}{suffix}")),
    }
}

fn sanitize_http_url(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw.trim()).ok()?;
    match parsed.scheme() {
        "http" | "https" if parsed.host().is_some() => Some(parsed.to_string()),
        _ => None,
    }
}

fn join_url(base_url: &str, candidate: &str) -> Option<String> {
    let trimmed = candidate.trim();
    if let Ok(parsed) = Url::parse(trimmed) {
        return match parsed.scheme() {
            "http" | "https" if parsed.host().is_some() => Some(parsed.to_string()),
            _ => None,
        };
    }
    if let Ok(base) = Url::parse(base_url) {
        if let Ok(joined) = base.join(trimmed) {
            return match joined.scheme() {
                "http" | "https" if joined.host().is_some() => Some(joined.to_string()),
                _ => None,
            };
        }
    }
    None
}

fn parse_size_bytes(input: &str) -> Option<u64> {
    let cleaned = input.replace('\u{a0}', " ").replace(',', "");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }

    let num_start = trimmed.find(|c: char| c.is_ascii_digit())?;
    let rest = &trimmed[num_start..];
    let split_idx = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(rest.len());
    let num_str = rest[..split_idx].trim();
    let unit_raw = rest[split_idx..]
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    let multiplier: f64 = match unit_raw.as_str() {
        "" | "b" | "byte" | "bytes" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0_f64.powi(2),
        "g" | "gb" | "gib" => 1024.0_f64.powi(3),
        "t" | "tb" | "tib" => 1024.0_f64.powi(4),
        "p" | "pb" | "pib" => 1024.0_f64.powi(5),
        _ => return None,
    };

    let num = num_str.parse::<f64>().ok()?;
    if !num.is_finite() || num < 0.0 {
        return None;
    }
    let bytes = num * multiplier;
    if !bytes.is_finite() || bytes > u64::MAX as f64 {
        return None;
    }
    Some(bytes.round() as u64)
}

fn parse_int_lenient(input: &str) -> Option<u64> {
    let cleaned = input.replace('\u{a0}', " ").replace(',', "");
    let trimmed = cleaned.trim();
    if let Ok(exact) = trimmed.parse::<u64>() {
        return Some(exact);
    }
    let start = trimmed.find(|c: char| c.is_ascii_digit())?;
    let digits: String = trimmed[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<u64>().ok()
}

fn parse_date_unix(input: &str, fmt: &str) -> Option<i64> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    match fmt.trim().to_ascii_lowercase().as_str() {
        "rfc2822" => DateTime::parse_from_rfc2822(trimmed)
            .ok()
            .map(|dt| dt.timestamp()),
        "rfc3339" => DateTime::parse_from_rfc3339(trimmed)
            .ok()
            .map(|dt| dt.timestamp()),
        "unix" => {
            let raw = trimmed
                .parse::<i64>()
                .or_else(|_| trimmed.parse::<f64>().map(|f| f as i64))
                .ok()?;
            if raw > 10_000_000_000 {
                Some(raw / 1000)
            } else {
                Some(raw)
            }
        }
        "relative" => parse_relative_date(trimmed),
        _ => {
            if let Ok(dt) = DateTime::parse_from_str(trimmed, fmt) {
                return Some(dt.timestamp());
            }
            if let Ok(ndt) = NaiveDateTime::parse_from_str(trimmed, fmt) {
                return Some(ndt.and_utc().timestamp());
            }
            if let Ok(nd) = NaiveDate::parse_from_str(trimmed, fmt) {
                return Some(nd.and_hms_opt(0, 0, 0)?.and_utc().timestamp());
            }
            None
        }
    }
}

fn parse_relative_date(input: &str) -> Option<i64> {
    let now = Utc::now().timestamp();
    let lower = input.trim().to_ascii_lowercase();
    if lower == "just now" || lower == "now" {
        return Some(now);
    }
    if lower.starts_with("today") {
        return Some(now);
    }
    if lower.starts_with("yesterday") {
        return Some(now.saturating_sub(86_400));
    }

    let mut s = lower.as_str();
    let mut total_secs = 0_i64;
    let mut matched_any = false;
    loop {
        s = s.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        if s.is_empty() || s == "ago" || s.starts_with("ago ") {
            break;
        }
        let digit_len = s.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digit_len == 0 {
            if matched_any {
                break;
            }
            return None;
        }
        let amount = s[..digit_len].parse::<i64>().ok()?;
        s = s[digit_len..].trim_start();
        let unit_len = s.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
        if unit_len == 0 {
            return None;
        }
        let unit = &s[..unit_len];
        let secs_per_unit = match unit {
            "s" | "sec" | "secs" | "second" | "seconds" => 1_i64,
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600,
            "d" | "day" | "days" => 86_400,
            "w" | "wk" | "wks" | "week" | "weeks" => 604_800,
            "mo" | "mon" | "month" | "months" => 2_592_000,
            "y" | "yr" | "yrs" | "year" | "years" => 31_536_000,
            _ => return None,
        };
        total_secs = total_secs.saturating_add(amount.saturating_mul(secs_per_unit));
        matched_any = true;
        s = &s[unit_len..];
    }

    if matched_any {
        Some(now.saturating_sub(total_secs))
    } else {
        None
    }
}

fn finalize_torrent(
    def: &SiteDefinition,
    source_id: u64,
    extracted: ExtractedFields,
    warnings: &mut Vec<String>,
) -> Option<NewTorrent> {
    let name = extracted
        .name
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty());
    let Some(name) = name else {
        warnings.push(format!("{}: skipped item with empty name", def.slug));
        return None;
    };

    let Some((magnet_hash, magnet_url)) = magnet::ensure_magnet(
        extracted.magnet_url.as_deref(),
        extracted.magnet_hash.as_deref(),
        &name,
    ) else {
        // Placeholder zero-hash rows (e.g. TPB "No results returned") are skipped quietly.
        let is_zero_placeholder = extracted
            .magnet_hash
            .as_deref()
            .is_some_and(|h| h.trim().chars().all(|c| c == '0') && !h.trim().is_empty());
        if !is_zero_placeholder {
            warnings.push(format!(
                "{}: skipped {:?} due to missing/invalid infohash",
                def.slug, name
            ));
        }
        return None;
    };

    let size_in_bytes = extracted
        .size_in_bytes
        .as_deref()
        .and_then(|s| s.trim().parse::<u64>().ok().or_else(|| parse_size_bytes(s)))
        .unwrap_or(0);
    let seeders = extracted
        .seeders
        .as_deref()
        .and_then(|s| s.trim().parse::<u32>().ok());
    let leechers = extracted
        .leechers
        .as_deref()
        .and_then(|s| s.trim().parse::<u32>().ok());
    let published_at = extracted
        .published_at
        .as_deref()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|&ts| ts > 0)
        .unwrap_or_else(|| Utc::now().timestamp());
    let category_id = def.categories.resolve(extracted.category_raw.as_deref());
    let canonical_url = extracted
        .canonical_url
        .as_deref()
        .and_then(sanitize_http_url);
    let description = extracted
        .description
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty());

    Some(NewTorrent {
        magnet_hash,
        magnet_url,
        name,
        description,
        canonical_url,
        published_at,
        size_in_bytes,
        seeders,
        leechers,
        category_id,
        source_id,
        is_dht: false,
        files: Vec::new(),
    })
}
