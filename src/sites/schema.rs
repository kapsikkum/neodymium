use std::collections::HashMap;

use regex::Regex;
use scraper::Selector;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

use crate::db::DbError;
use crate::net_safety;
use crate::sites::magnet::{form_urlencode, percent_encode};
use crate::taxonomy;

const MAX_PACING_MIN_INTERVAL_MS: u64 = 60_000;
const MAX_PACING_TIMEOUT_SECS: u64 = 120;
const MAX_PACING_CONCURRENCY: usize = 16;
const MAX_DETAIL_DELAY_MS: u64 = 30_000;
const MAX_DETAIL_FETCHES: usize = 100;
const MIN_FLARESOLVERR_TIMEOUT_MS: u64 = 1_000;
const MAX_FLARESOLVERR_TIMEOUT_MS: u64 = 120_000;

fn default_true() -> bool {
    true
}

fn default_max_concurrency() -> usize {
    2
}

fn default_min_interval_ms() -> u64 {
    1000
}

fn default_timeout_secs() -> u64 {
    15
}

fn default_flaresolverr_timeout_ms() -> u64 {
    30_000
}

fn default_method() -> String {
    "GET".to_string()
}

fn default_detail_max_fetches() -> usize {
    15
}

fn default_detail_delay_ms() -> u64 {
    300
}

/// Errors produced by site YAML parsing, validation, HTTP fetches, parsing, or registry ops.
#[derive(Debug, Error)]
pub enum SiteError {
    #[error("yaml error: {0}")]
    Yaml(#[from] serde_yaml_ng::Error),
    #[error("invalid site slug {0:?}: must match [a-z0-9_-]+ and not be 'dht'")]
    InvalidSlug(String),
    #[error("invalid site url {0:?}: {1}")]
    InvalidUrl(String, String),
    #[error("invalid regex {pattern:?}: {reason}")]
    InvalidRegex { pattern: String, reason: String },
    #[error("invalid selector {selector:?}: {reason}")]
    InvalidSelector { selector: String, reason: String },
    #[error("invalid category id {id} in {context}")]
    InvalidCategory { context: String, id: u32 },
    #[error("invalid site definition field: {0}")]
    InvalidField(String),
    #[error("http error: {0}")]
    Http(String),
    #[error("parse error: {0}")]
    Parse(String),
    #[error("store error: {0}")]
    Store(#[from] DbError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("site not found: {0}")]
    NotFound(String),
}

/// Per-site concurrency, spacing, and request timeout settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PacingConfig {
    #[serde(default = "default_max_concurrency")]
    pub max_concurrency: usize,
    #[serde(default = "default_min_interval_ms")]
    pub min_interval_ms: u64,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
}

impl Default for PacingConfig {
    fn default() -> Self {
        Self {
            max_concurrency: default_max_concurrency(),
            min_interval_ms: default_min_interval_ms(),
            timeout_secs: default_timeout_secs(),
        }
    }
}

/// Optional FlareSolverr sidecar configuration for a site.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlareSolverrConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default = "default_flaresolverr_timeout_ms")]
    pub max_timeout_ms: u64,
}

impl Default for FlareSolverrConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: None,
            max_timeout_ms: default_flaresolverr_timeout_ms(),
        }
    }
}

/// Optional per-site proxy and FlareSolverr network routing overrides.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkConfig {
    #[serde(default)]
    pub proxy: Option<String>,
    #[serde(default)]
    pub flaresolverr: Option<FlareSolverrConfig>,
}

/// HTTP request template configuration for a site search endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestConfig {
    #[serde(default = "default_method")]
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
}

/// Response payload format supported by the declarative engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResponseFormat {
    Json,
    Rss,
    Html,
}

/// Configuration for optional per-item HTML detail-page follow fetches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetailFetchConfig {
    pub url_selector: String,
    #[serde(default = "default_detail_max_fetches")]
    pub max_fetches: usize,
    #[serde(default = "default_detail_delay_ms")]
    pub delay_ms: u64,
}

/// Response parsing configuration for JSON, RSS/XML, or HTML payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseConfig {
    pub format: ResponseFormat,
    #[serde(default)]
    pub items_path: Option<String>,
    #[serde(default)]
    pub expand_path: Option<String>,
    #[serde(default)]
    pub item_selector: Option<String>,
    #[serde(default)]
    pub detail: Option<DetailFetchConfig>,
}

/// Source node for extracting a field rule.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldSource {
    #[default]
    Item,
    Parent,
    Detail,
}

/// Declarative transform step applied sequentially to extracted field text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transform {
    Trim,
    Lowercase,
    Regex { pattern: String, group: usize },
    Replace { from: String, to: String },
    UrlJoin,
    ParseSize,
    ParseInt,
    ParseDate(String),
    Prefix(String),
    Suffix(String),
}

impl Serialize for Transform {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;

        match self {
            Transform::Trim => serializer.serialize_str("trim"),
            Transform::Lowercase => serializer.serialize_str("lowercase"),
            Transform::UrlJoin => serializer.serialize_str("url_join"),
            Transform::ParseSize => serializer.serialize_str("parse_size"),
            Transform::ParseInt => serializer.serialize_str("parse_int"),
            Transform::Regex { pattern, group } => {
                #[derive(Serialize)]
                struct RegexArgs<'a> {
                    pattern: &'a str,
                    group: usize,
                }
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry(
                    "regex",
                    &RegexArgs {
                        pattern,
                        group: *group,
                    },
                )?;
                map.end()
            }
            Transform::Replace { from, to } => {
                #[derive(Serialize)]
                struct ReplaceArgs<'a> {
                    from: &'a str,
                    to: &'a str,
                }
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("replace", &ReplaceArgs { from, to })?;
                map.end()
            }
            Transform::ParseDate(fmt) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("parse_date", fmt)?;
                map.end()
            }
            Transform::Prefix(val) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("prefix", val)?;
                map.end()
            }
            Transform::Suffix(val) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("suffix", val)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for Transform {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{self, MapAccess, Visitor};

        const VARIANTS: &[&str] = &[
            "trim",
            "lowercase",
            "regex",
            "replace",
            "url_join",
            "parse_size",
            "parse_int",
            "parse_date",
            "prefix",
            "suffix",
        ];

        struct TransformVisitor;

        impl<'de> Visitor<'de> for TransformVisitor {
            type Value = Transform;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a transform name or single-key transform map")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                match value {
                    "trim" => Ok(Transform::Trim),
                    "lowercase" => Ok(Transform::Lowercase),
                    "url_join" => Ok(Transform::UrlJoin),
                    "parse_size" => Ok(Transform::ParseSize),
                    "parse_int" => Ok(Transform::ParseInt),
                    other => Err(E::unknown_variant(other, VARIANTS)),
                }
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let key: String = map
                    .next_key()?
                    .ok_or_else(|| de::Error::custom("empty transform map"))?;
                let out = match key.as_str() {
                    "trim" => {
                        let _: de::IgnoredAny = map.next_value()?;
                        Transform::Trim
                    }
                    "lowercase" => {
                        let _: de::IgnoredAny = map.next_value()?;
                        Transform::Lowercase
                    }
                    "url_join" => {
                        let _: de::IgnoredAny = map.next_value()?;
                        Transform::UrlJoin
                    }
                    "parse_size" => {
                        let _: de::IgnoredAny = map.next_value()?;
                        Transform::ParseSize
                    }
                    "parse_int" => {
                        let _: de::IgnoredAny = map.next_value()?;
                        Transform::ParseInt
                    }
                    "regex" => {
                        #[derive(Deserialize)]
                        struct RegexArgs {
                            pattern: String,
                            #[serde(default)]
                            group: usize,
                        }
                        let args: RegexArgs = map.next_value()?;
                        Transform::Regex {
                            pattern: args.pattern,
                            group: args.group,
                        }
                    }
                    "replace" => {
                        #[derive(Deserialize)]
                        struct ReplaceArgs {
                            from: String,
                            to: String,
                        }
                        let args: ReplaceArgs = map.next_value()?;
                        Transform::Replace {
                            from: args.from,
                            to: args.to,
                        }
                    }
                    "parse_date" => Transform::ParseDate(map.next_value()?),
                    "prefix" => Transform::Prefix(map.next_value()?),
                    "suffix" => Transform::Suffix(map.next_value()?),
                    other => return Err(de::Error::unknown_variant(other, VARIANTS)),
                };
                if map.next_key::<de::IgnoredAny>()?.is_some() {
                    return Err(de::Error::custom(
                        "transform map must contain exactly one key",
                    ));
                }
                Ok(out)
            }
        }

        deserializer.deserialize_any(TransformVisitor)
    }
}

/// Extraction rule for a single torrent field.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldRule {
    #[serde(default)]
    pub selector: Option<String>,
    #[serde(default)]
    pub from: FieldSource,
    #[serde(default)]
    pub transforms: Vec<Transform>,
    #[serde(default)]
    pub default: Option<String>,
}

/// Field mapping rules turning raw site items into `NewTorrent` records.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldMappings {
    #[serde(default)]
    pub name: Option<FieldRule>,
    #[serde(default)]
    pub magnet_url: Option<FieldRule>,
    #[serde(default)]
    pub magnet_hash: Option<FieldRule>,
    #[serde(default)]
    pub size_in_bytes: Option<FieldRule>,
    #[serde(default)]
    pub seeders: Option<FieldRule>,
    #[serde(default)]
    pub leechers: Option<FieldRule>,
    #[serde(default)]
    pub published_at: Option<FieldRule>,
    #[serde(default)]
    pub canonical_url: Option<FieldRule>,
    #[serde(default)]
    pub category_raw: Option<FieldRule>,
    #[serde(default)]
    pub description: Option<FieldRule>,
}

impl FieldMappings {
    /// Return all named field rules for validation and regex precompilation.
    pub fn named_rules(&self) -> [(&'static str, Option<&FieldRule>); 10] {
        [
            ("name", self.name.as_ref()),
            ("magnet_url", self.magnet_url.as_ref()),
            ("magnet_hash", self.magnet_hash.as_ref()),
            ("size_in_bytes", self.size_in_bytes.as_ref()),
            ("seeders", self.seeders.as_ref()),
            ("leechers", self.leechers.as_ref()),
            ("published_at", self.published_at.as_ref()),
            ("canonical_url", self.canonical_url.as_ref()),
            ("category_raw", self.category_raw.as_ref()),
            ("description", self.description.as_ref()),
        ]
    }
}

/// Case-insensitive mapping from raw site categories to Torznab taxonomy IDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryMapping {
    pub fallback: u32,
    #[serde(default)]
    pub map: HashMap<String, u32>,
}

impl CategoryMapping {
    /// Resolve a raw category label to a validated Torznab category ID (case-insensitive).
    pub fn resolve(&self, raw: Option<&str>) -> u32 {
        let Some(value) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return self.fallback;
        };
        if let Some(&id) = self.map.get(value) {
            return id;
        }
        let lowered = value.to_ascii_lowercase();
        for (key, &id) in &self.map {
            if key.trim().to_ascii_lowercase() == lowered {
                return id;
            }
        }
        self.fallback
    }
}

/// Complete declarative YAML definition for a torrent indexer site.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteDefinition {
    pub slug: String,
    pub name: String,
    pub base_url: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub pacing: PacingConfig,
    #[serde(default)]
    pub network: NetworkConfig,
    pub request: RequestConfig,
    pub response: ResponseConfig,
    pub fields: FieldMappings,
    pub categories: CategoryMapping,
}

impl SiteDefinition {
    /// Parse and strictly validate a YAML site definition document.
    pub fn from_yaml(yaml: &str) -> Result<Self, SiteError> {
        let def: Self = serde_yaml_ng::from_str(yaml)?;
        def.validate()?;
        Ok(def)
    }

    /// Validate slug, URLs, pacing, network overrides, selectors, regexes, and categories.
    pub fn validate(&self) -> Result<(), SiteError> {
        validate_slug(&self.slug)?;

        if self.name.trim().is_empty() {
            return Err(SiteError::InvalidField(
                "name must not be empty".to_string(),
            ));
        }

        let base = Url::parse(self.base_url.trim()).map_err(|err| {
            SiteError::InvalidUrl(
                net_safety::redact_url_for_log(&self.base_url),
                err.to_string(),
            )
        })?;
        match base.scheme() {
            "http" | "https" if base.host().is_some() => {}
            _ => {
                return Err(SiteError::InvalidUrl(
                    net_safety::redact_url_for_log(&self.base_url),
                    "base_url must be an http or https URL with a host".to_string(),
                ));
            }
        }

        if self.pacing.max_concurrency == 0 || self.pacing.max_concurrency > MAX_PACING_CONCURRENCY
        {
            return Err(SiteError::InvalidField(format!(
                "pacing.max_concurrency must be between 1 and {MAX_PACING_CONCURRENCY}"
            )));
        }
        if self.pacing.min_interval_ms > MAX_PACING_MIN_INTERVAL_MS {
            return Err(SiteError::InvalidField(format!(
                "pacing.min_interval_ms must be at most {MAX_PACING_MIN_INTERVAL_MS}"
            )));
        }
        if self.pacing.timeout_secs == 0 || self.pacing.timeout_secs > MAX_PACING_TIMEOUT_SECS {
            return Err(SiteError::InvalidField(format!(
                "pacing.timeout_secs must be between 1 and {MAX_PACING_TIMEOUT_SECS}"
            )));
        }

        if let Some(proxy) = self.network.proxy.as_deref().map(str::trim) {
            if !proxy.is_empty() && !proxy.eq_ignore_ascii_case("global") {
                net_safety::validate_proxy_or_sidecar_url(proxy).map_err(|err| {
                    SiteError::InvalidUrl(net_safety::redact_url_for_log(proxy), err.to_string())
                })?;
            }
        }

        if let Some(fs) = &self.network.flaresolverr {
            if let Some(fs_url) = fs.url.as_deref().map(str::trim) {
                if !fs_url.is_empty() {
                    net_safety::validate_flaresolverr_url(fs_url).map_err(|err| {
                        SiteError::InvalidUrl(
                            net_safety::redact_url_for_log(fs_url),
                            err.to_string(),
                        )
                    })?;
                }
            }
            if !(MIN_FLARESOLVERR_TIMEOUT_MS..=MAX_FLARESOLVERR_TIMEOUT_MS)
                .contains(&fs.max_timeout_ms)
            {
                return Err(SiteError::InvalidField(format!(
                    "network.flaresolverr.max_timeout_ms must be between {MIN_FLARESOLVERR_TIMEOUT_MS} and {MAX_FLARESOLVERR_TIMEOUT_MS}"
                )));
            }
        }

        let method = self.request.method.trim().to_ascii_uppercase();
        if method != "GET" && method != "POST" {
            return Err(SiteError::InvalidField(format!(
                "unsupported request.method {:?}: expected GET or POST",
                self.request.method
            )));
        }

        if has_unescaped_query_placeholder(&self.request.url) {
            return Err(SiteError::InvalidField(
                "request.url must use {{query_encoded}} or {{query_plus}} instead of raw {{query}}"
                    .to_string(),
            ));
        }

        let rendered_sample = self.render_url("test");
        let req_url = Url::parse(&rendered_sample).map_err(|err| {
            SiteError::InvalidUrl(
                net_safety::redact_url_for_log(&rendered_sample),
                err.to_string(),
            )
        })?;
        match req_url.scheme() {
            "http" | "https" if req_url.host().is_some() => {}
            _ => {
                return Err(SiteError::InvalidUrl(
                    net_safety::redact_url_for_log(&rendered_sample),
                    "request.url must render to an http or https URL with a host".to_string(),
                ));
            }
        }

        let rendered_probe = self.render_url("x@evil.example/y#z?k=v");
        let probe_url = Url::parse(&rendered_probe).map_err(|err| {
            SiteError::InvalidUrl(
                net_safety::redact_url_for_log(&rendered_probe),
                format!("request.url failed host-preservation check: {err}"),
            )
        })?;
        if probe_url.scheme() != req_url.scheme()
            || probe_url.host_str() != req_url.host_str()
            || probe_url.port_or_known_default() != req_url.port_or_known_default()
        {
            return Err(SiteError::InvalidUrl(
                net_safety::redact_url_for_log(&rendered_probe),
                "query substitution must not alter request.url scheme, host, or port".to_string(),
            ));
        }

        if self.response.format == ResponseFormat::Html {
            if let Some(sel) = self.response.item_selector.as_deref() {
                validate_css_selector(sel)?;
            } else {
                return Err(SiteError::InvalidField(
                    "response.item_selector is required for html format".to_string(),
                ));
            }
        }

        if let Some(detail) = &self.response.detail {
            if self.response.format != ResponseFormat::Html {
                return Err(SiteError::InvalidField(
                    "response.detail is only supported for html format".to_string(),
                ));
            }
            if detail.delay_ms > MAX_DETAIL_DELAY_MS {
                return Err(SiteError::InvalidField(format!(
                    "response.detail.delay_ms must be at most {MAX_DETAIL_DELAY_MS}"
                )));
            }
            if detail.max_fetches > MAX_DETAIL_FETCHES {
                return Err(SiteError::InvalidField(format!(
                    "response.detail.max_fetches must be at most {MAX_DETAIL_FETCHES}"
                )));
            }
            validate_css_selector(&detail.url_selector)?;
        }

        if self.fields.name.is_none() {
            return Err(SiteError::InvalidField(
                "fields.name rule is required".to_string(),
            ));
        }
        if self.fields.magnet_url.is_none() && self.fields.magnet_hash.is_none() {
            return Err(SiteError::InvalidField(
                "at least one of fields.magnet_url or fields.magnet_hash is required".to_string(),
            ));
        }

        for (field_name, rule_opt) in self.fields.named_rules() {
            let Some(rule) = rule_opt else {
                continue;
            };
            if rule.from == FieldSource::Detail && self.response.detail.is_none() {
                return Err(SiteError::InvalidField(format!(
                    "fields.{field_name} uses from: detail without response.detail configured"
                )));
            }
            if let Some(sel) = rule.selector.as_deref() {
                if self.response.format == ResponseFormat::Html || rule.from == FieldSource::Detail
                {
                    validate_css_selector(sel)?;
                }
            }
            for transform in &rule.transforms {
                if let Transform::Regex { pattern, .. } = transform {
                    Regex::new(pattern).map_err(|err| SiteError::InvalidRegex {
                        pattern: pattern.clone(),
                        reason: err.to_string(),
                    })?;
                }
            }
        }

        if taxonomy::by_id(self.categories.fallback).is_none() {
            return Err(SiteError::InvalidCategory {
                context: "categories.fallback".to_string(),
                id: self.categories.fallback,
            });
        }
        for (raw_key, &cat_id) in &self.categories.map {
            if taxonomy::by_id(cat_id).is_none() {
                return Err(SiteError::InvalidCategory {
                    context: format!("categories.map[{raw_key:?}]"),
                    id: cat_id,
                });
            }
        }

        Ok(())
    }

    /// Render `request.url` in a single pass, replacing `{{base_url}}`, `{{query_encoded}}`,
    /// `{{query_plus}}`, and (for callers bypassing `validate()`) `{{query}}` without recursive
    /// re-substitution.
    pub fn render_url(&self, query: &str) -> String {
        let base_trimmed = self.base_url.trim().trim_end_matches('/');
        let encoded = percent_encode(query);
        let plus = form_urlencode(query);
        let template = self.request.url.as_str();
        let mut out = String::with_capacity(template.len() + query.len() + 32);
        let mut rest = template;

        while let Some(start) = rest.find("{{") {
            out.push_str(&rest[..start]);
            let after_open = &rest[start + 2..];
            let Some(end) = after_open.find("}}") else {
                out.push_str(&rest[start..]);
                return out;
            };
            let token = after_open[..end].trim();
            match token {
                "base_url" => out.push_str(base_trimmed),
                "query" => out.push_str(query),
                "query_encoded" => out.push_str(&encoded),
                "query_plus" => out.push_str(&plus),
                _ => {
                    out.push_str("{{");
                    out.push_str(&after_open[..end]);
                    out.push_str("}}");
                }
            }
            rest = &after_open[end + 2..];
        }
        out.push_str(rest);
        out
    }
}

fn has_unescaped_query_placeholder(template: &str) -> bool {
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            break;
        };
        if after_open[..end].trim() == "query" {
            return true;
        }
        rest = &after_open[end + 2..];
    }
    false
}

/// Validate that a site slug matches `[a-z0-9_-]+` and is not reserved (`"dht"`).
pub fn validate_slug(slug: &str) -> Result<(), SiteError> {
    if slug.is_empty()
        || slug == "dht"
        || !slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err(SiteError::InvalidSlug(slug.to_string()));
    }
    Ok(())
}

/// Split an optional `@attr` suffix outside CSS attribute brackets (`[...]`).
pub(crate) fn split_selector_attr(raw: &str) -> (&str, Option<&str>) {
    let trimmed = raw.trim();
    let mut bracket_depth = 0usize;
    let mut last_at = None;
    for (idx, ch) in trimmed.char_indices() {
        match ch {
            '[' => bracket_depth += 1,
            ']' => bracket_depth = bracket_depth.saturating_sub(1),
            '@' if bracket_depth == 0 => last_at = Some(idx),
            _ => {}
        }
    }
    if let Some(at_idx) = last_at {
        let sel = trimmed[..at_idx].trim();
        let attr = trimmed[at_idx + 1..].trim();
        if attr.is_empty() {
            (sel, None)
        } else {
            (sel, Some(attr))
        }
    } else {
        (trimmed, None)
    }
}

fn validate_css_selector(raw: &str) -> Result<(), SiteError> {
    let (selector, attr) = split_selector_attr(raw);
    if selector.is_empty() {
        // Pure `@attr` reads an attribute directly from the current element.
        if attr.is_some() {
            return Ok(());
        }
        return Err(SiteError::InvalidSelector {
            selector: raw.to_string(),
            reason: "selector must not be empty".to_string(),
        });
    }
    Selector::parse(selector).map_err(|err| SiteError::InvalidSelector {
        selector: raw.to_string(),
        reason: err.to_string(),
    })?;
    Ok(())
}
