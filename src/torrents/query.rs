use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::db::TorrentRecord;
use crate::taxonomy;

const MAX_REMOTE_QUERIES: usize = 3;

/// Sort axis for search results and latest listings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortField {
    #[default]
    Relevance,
    Seeders,
    Size,
    PublishedAt,
}

/// Sort direction for search results and latest listings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortDir {
    Asc,
    #[default]
    Desc,
}

/// Faceted filters and pagination options for listing or searching torrents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchFilters {
    pub category_ids: Vec<u32>,
    pub source_ids: Vec<u64>,
    pub include_dht: bool,
    pub names_only: bool,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    pub min_seeders: Option<u32>,
    pub max_seeders: Option<u32>,
    pub min_age_secs: Option<i64>,
    pub max_age_secs: Option<i64>,
    pub sort: SortField,
    pub dir: SortDir,
    pub limit: usize,
    pub offset: usize,
}

impl Default for SearchFilters {
    fn default() -> Self {
        Self {
            category_ids: Vec::new(),
            source_ids: Vec::new(),
            include_dht: false,
            names_only: false,
            min_size: None,
            max_size: None,
            min_seeders: None,
            max_seeders: None,
            min_age_secs: None,
            max_age_secs: None,
            sort: SortField::Relevance,
            dir: SortDir::Desc,
            limit: 50,
            offset: 0,
        }
    }
}

impl SearchFilters {
    /// Expand configured category filters via taxonomy parent/child rules.
    pub fn expanded_category_ids(&self) -> Vec<u32> {
        if self.category_ids.is_empty() {
            Vec::new()
        } else {
            taxonomy::expand_filter_ids(&self.category_ids)
        }
    }

    /// Check whether `record` satisfies all non-textual facet filters.
    ///
    /// When `query_has_terms` is `true`, DHT entries are included unless `source_ids` restricts
    /// sources. When `query_has_terms` is `false`, DHT entries are excluded unless `include_dht`
    /// is `true` or `source_ids` explicitly restricts to specific source IDs.
    pub fn matches_record(&self, record: &TorrentRecord, query_has_terms: bool, now: i64) -> bool {
        if !self.category_ids.is_empty()
            && !self.expanded_category_ids().contains(&record.category_id)
        {
            return false;
        }
        if !self.source_ids.is_empty() && !self.source_ids.contains(&record.source_id) {
            return false;
        }
        if !query_has_terms && !self.include_dht && self.source_ids.is_empty() && record.is_dht {
            return false;
        }
        if let Some(min_size) = self.min_size {
            if record.size_in_bytes < min_size {
                return false;
            }
        }
        if let Some(max_size) = self.max_size {
            if record.size_in_bytes > max_size {
                return false;
            }
        }
        let seeders = record.seeders.unwrap_or(0);
        if let Some(min_seeders) = self.min_seeders {
            if seeders < min_seeders {
                return false;
            }
        }
        if let Some(max_seeders) = self.max_seeders {
            if seeders > max_seeders {
                return false;
            }
        }
        if let Some(min_age) = self.min_age_secs {
            let max_published_at = now.saturating_sub(min_age.max(0));
            if record.published_at > max_published_at {
                return false;
            }
        }
        if let Some(max_age) = self.max_age_secs {
            let min_published_at = now.saturating_sub(max_age.max(0));
            if record.published_at < min_published_at {
                return false;
            }
        }
        true
    }
}

/// Positive search clause inside a [`ParsedQuery`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryTerm {
    Word(String),
    Wildcard(String),
    Or(Vec<QueryTerm>),
}

/// Parsed search query supporting either Web UI DSL operators or literal plain mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuery {
    pub raw: String,
    pub plain_mode: bool,
    pub terms: Vec<QueryTerm>,
    pub phrases: Vec<String>,
    pub excluded_words: Vec<String>,
    pub excluded_substrings: Vec<String>,
    remote_slots: Vec<Vec<String>>,
}

impl ParsedQuery {
    /// Parse a Web UI search query with quotes, `-word`, `-*sub`, `a|b`, and `*` wildcards.
    pub fn parse(text: &str) -> Self {
        let mut terms = Vec::new();
        let mut phrases = Vec::new();
        let mut excluded_words = Vec::new();
        let mut excluded_substrings = Vec::new();
        let mut remote_slots = Vec::new();

        for token in tokenize_dsl(text) {
            match token {
                RawToken::Quoted(phrase) => {
                    let trimmed = phrase.trim();
                    if !trimmed.is_empty() {
                        phrases.push(trimmed.to_string());
                        remote_slots.push(vec![trimmed.to_string()]);
                    }
                }
                RawToken::Bare(raw_tok) => {
                    if let Some(rest) = raw_tok.strip_prefix("-*") {
                        let sub = rest.trim_matches('*');
                        if !sub.is_empty() {
                            excluded_substrings.push(fold_text(sub));
                        }
                        continue;
                    }
                    if let Some(rest) = raw_tok.strip_prefix('-') {
                        if !rest.is_empty() {
                            excluded_words.push(fold_text(rest));
                            continue;
                        }
                    }

                    if raw_tok.contains('|') {
                        let mut branches = Vec::new();
                        let mut remote_branches = Vec::new();
                        for part in raw_tok.split('|') {
                            let part = part.trim();
                            if part.is_empty() {
                                continue;
                            }
                            if let Some(term) = parse_positive_atom(part) {
                                if let QueryTerm::Word(ref w) = term {
                                    remote_branches.push(w.clone());
                                }
                                branches.push(term);
                            }
                        }
                        if branches.len() == 1 {
                            terms.push(branches.remove(0));
                        } else if branches.len() > 1 {
                            terms.push(QueryTerm::Or(branches));
                        }
                        if !remote_branches.is_empty() {
                            remote_slots.push(remote_branches);
                        }
                        continue;
                    }

                    if let Some(term) = parse_positive_atom(&raw_tok) {
                        if let QueryTerm::Word(ref w) = term {
                            remote_slots.push(vec![w.clone()]);
                        }
                        terms.push(term);
                    }
                }
            }
        }

        Self {
            raw: text.to_string(),
            plain_mode: false,
            terms,
            phrases,
            excluded_words,
            excluded_substrings,
            remote_slots,
        }
    }

    /// Build a literal query for Torznab and JSON APIs where `-`, `"`, `|`, `*` are NOT operators.
    pub fn plain(text: &str) -> Self {
        let mut terms = Vec::new();
        let mut remote_parts = Vec::new();

        for part in text.split_whitespace() {
            if !part.is_empty() {
                terms.push(QueryTerm::Word(part.to_string()));
                remote_parts.push(part.to_string());
            }
        }

        let remote_slots = if remote_parts.is_empty() {
            Vec::new()
        } else {
            vec![vec![remote_parts.join(" ")]]
        };

        Self {
            raw: text.to_string(),
            plain_mode: true,
            terms,
            phrases: Vec::new(),
            excluded_words: Vec::new(),
            excluded_substrings: Vec::new(),
            remote_slots,
        }
    }

    /// Return `true` if the query contains at least one positive term or quoted phrase.
    pub fn has_positive_clauses(&self) -> bool {
        !self.terms.is_empty() || !self.phrases.is_empty()
    }

    /// Return `true` if the query contains any exclusion clause.
    pub fn has_exclusions(&self) -> bool {
        !self.excluded_words.is_empty() || !self.excluded_substrings.is_empty()
    }

    /// Expand plain positive terms for remote torrent sites, stripping operators, exclusions,
    /// and wildcards. Expands `|` alternations up to 3 distinct queries.
    pub fn remote_terms(&self) -> Vec<String> {
        if self.remote_slots.is_empty() {
            return Vec::new();
        }

        let mut combos: Vec<Vec<String>> = vec![Vec::new()];
        for slot in &self.remote_slots {
            let unique_choices: Vec<&String> = {
                let mut seen = HashSet::new();
                slot.iter()
                    .filter(|s| !s.is_empty() && seen.insert(s.as_str()))
                    .collect()
            };
            if unique_choices.is_empty() {
                continue;
            }
            let mut next = Vec::new();
            for existing in &combos {
                for choice in &unique_choices {
                    if next.len() >= MAX_REMOTE_QUERIES {
                        break;
                    }
                    let mut candidate = existing.clone();
                    candidate.push((*choice).clone());
                    next.push(candidate);
                }
                if next.len() >= MAX_REMOTE_QUERIES {
                    break;
                }
            }
            combos = next;
        }

        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for combo in combos {
            let joined = combo.join(" ");
            if !joined.is_empty() && seen.insert(joined.clone()) {
                out.push(joined);
                if out.len() >= MAX_REMOTE_QUERIES {
                    break;
                }
            }
        }
        out
    }

    /// Exact in-memory post-verifier for quoted phrases, exclusions, OR groups, and wildcards.
    pub fn matches_record(
        &self,
        name: &str,
        description: Option<&str>,
        file_names: &str,
        names_only: bool,
    ) -> bool {
        let haystack = build_haystack(name, description, file_names, names_only);
        let folded_haystack = fold_text(&haystack);
        let words: Vec<&str> = folded_haystack
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        let word_set: HashSet<&str> = words.iter().copied().collect();

        for sub in &self.excluded_substrings {
            if !sub.is_empty() && folded_haystack.contains(sub.as_str()) {
                return false;
            }
        }

        for ex_word in &self.excluded_words {
            if matches_word_or_phrase_tokens(ex_word, &folded_haystack, &words, &word_set) {
                return false;
            }
        }

        for phrase in &self.phrases {
            let folded_phrase = fold_text(phrase);
            if !folded_haystack.contains(&folded_phrase) {
                return false;
            }
        }

        for term in &self.terms {
            if !term_matches(term, self.plain_mode, &folded_haystack, &words, &word_set) {
                return false;
            }
        }

        true
    }
}

/// Parse a binary size filter string (e.g. `"500MiB"`, `"2.5 GB"`, or `"10"` meaning GiB).
pub fn parse_size_filter(input: &str) -> Option<u64> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    let split_idx = trimmed
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(trimmed.len());
    let num_str = trimmed[..split_idx].trim();
    let unit_str = trimmed[split_idx..].trim().to_ascii_lowercase();
    if num_str.is_empty() {
        return None;
    }

    let multiplier: u64 = match unit_str.as_str() {
        "b" | "byte" | "bytes" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024_u64.pow(2),
        "" | "g" | "gb" | "gib" => 1024_u64.pow(3),
        "t" | "tb" | "tib" => 1024_u64.pow(4),
        "p" | "pb" | "pib" => 1024_u64.pow(5),
        _ => return None,
    };

    if let Ok(int_val) = num_str.parse::<u64>() {
        return int_val.checked_mul(multiplier);
    }

    let float_val = num_str.parse::<f64>().ok()?;
    if !float_val.is_finite() || float_val < 0.0 {
        return None;
    }
    let bytes = float_val * multiplier as f64;
    if !bytes.is_finite() || bytes < 0.0 || bytes > u64::MAX as f64 {
        return None;
    }
    Some(bytes.round() as u64)
}

/// Parse an age filter string into seconds (`h`, `d`, `w`, `mo`, `y`; plain number = days).
pub fn parse_age_filter(input: &str) -> Option<i64> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    let split_idx = trimmed
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(trimmed.len());
    let num_str = trimmed[..split_idx].trim();
    let unit_str = trimmed[split_idx..].trim().to_ascii_lowercase();
    if num_str.is_empty() {
        return None;
    }

    let multiplier: i64 = match unit_str.as_str() {
        "h" | "hr" | "hrs" | "hour" | "hours" => 3_600,
        "" | "d" | "day" | "days" => 86_400,
        "w" | "wk" | "wks" | "week" | "weeks" => 604_800,
        "mo" | "mon" | "month" | "months" => 2_592_000,
        "y" | "yr" | "yrs" | "year" | "years" => 31_536_000,
        _ => return None,
    };

    if let Ok(int_val) = num_str.parse::<i64>() {
        if int_val < 0 {
            return None;
        }
        return int_val.checked_mul(multiplier);
    }

    let float_val = num_str.parse::<f64>().ok()?;
    if !float_val.is_finite() || float_val < 0.0 {
        return None;
    }
    let secs = float_val * multiplier as f64;
    if !secs.is_finite() || secs < 0.0 || secs > i64::MAX as f64 {
        return None;
    }
    Some(secs.round() as i64)
}

/// Parse an allowed Fresh feed window (`1h`, `6h`, `24h`, `7d`) into seconds.
pub fn parse_fresh_window(input: &str) -> Option<i64> {
    match input.trim().to_ascii_lowercase().as_str() {
        "1h" => Some(3_600),
        "6h" => Some(21_600),
        "24h" => Some(86_400),
        "7d" => Some(604_800),
        _ => None,
    }
}

/// Lowercase and fold common Latin diacritics/ligatures while preserving punctuation and CJK.
pub(crate) fn fold_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if is_combining_mark(ch) {
            continue;
        }
        if let Some(mapped) = fold_latin_char(ch) {
            out.push_str(mapped);
        } else {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        }
    }
    out
}

pub(crate) fn contains_cjk(input: &str) -> bool {
    input.chars().any(is_cjk_char)
}

pub(crate) fn has_operator_chars(input: &str) -> bool {
    input.chars().any(|c| matches!(c, '-' | '"' | '|' | '*'))
}

enum RawToken {
    Quoted(String),
    Bare(String),
}

fn tokenize_dsl(input: &str) -> Vec<RawToken> {
    let mut tokens = Vec::new();
    let mut chars = input.chars().peekable();

    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }

        if ch == '"' {
            chars.next();
            let mut buf = String::new();
            for next in chars.by_ref() {
                if next == '"' {
                    break;
                }
                buf.push(next);
            }
            tokens.push(RawToken::Quoted(buf));
            continue;
        }

        let mut buf = String::new();
        while let Some(&next) = chars.peek() {
            if next.is_whitespace() || next == '"' {
                break;
            }
            buf.push(next);
            chars.next();
        }
        if !buf.is_empty() {
            tokens.push(RawToken::Bare(buf));
        }
    }

    tokens
}

fn parse_positive_atom(raw: &str) -> Option<QueryTerm> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.contains('*') {
        let collapsed = collapse_stars(trimmed);
        if collapsed == "*" || collapsed.is_empty() {
            return None;
        }
        Some(QueryTerm::Wildcard(collapsed))
    } else {
        Some(QueryTerm::Word(trimmed.to_string()))
    }
}

fn collapse_stars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_star = false;
    for ch in input.chars() {
        if ch == '*' {
            if !prev_star {
                out.push('*');
                prev_star = true;
            }
        } else {
            out.push(ch);
            prev_star = false;
        }
    }
    out
}

fn build_haystack(
    name: &str,
    description: Option<&str>,
    file_names: &str,
    names_only: bool,
) -> String {
    if names_only {
        return name.to_string();
    }
    let mut out = String::from(name);
    if let Some(desc) = description {
        if !desc.is_empty() {
            out.push('\n');
            out.push_str(desc);
        }
    }
    if !file_names.is_empty() {
        out.push('\n');
        out.push_str(file_names);
    }
    out
}

fn term_matches(
    term: &QueryTerm,
    plain_mode: bool,
    folded_haystack: &str,
    words: &[&str],
    word_set: &HashSet<&str>,
) -> bool {
    match term {
        QueryTerm::Word(w) => {
            let folded = fold_text(w);
            if folded.is_empty() {
                return true;
            }
            if plain_mode && has_operator_chars(&folded) {
                return folded_haystack.contains(&folded);
            }
            matches_word_or_phrase_tokens(&folded, folded_haystack, words, word_set)
        }
        QueryTerm::Wildcard(pattern) => {
            let folded = fold_text(pattern);
            words.iter().any(|word| wildcard_matches(&folded, word))
        }
        QueryTerm::Or(branches) => branches
            .iter()
            .any(|b| term_matches(b, plain_mode, folded_haystack, words, word_set)),
    }
}

fn matches_word_or_phrase_tokens(
    folded_token: &str,
    folded_haystack: &str,
    words: &[&str],
    word_set: &HashSet<&str>,
) -> bool {
    if folded_token.is_empty() {
        return false;
    }
    if contains_cjk(folded_token) {
        return folded_haystack.contains(folded_token);
    }
    let parts: Vec<&str> = folded_token
        .split(|c: char| !c.is_alphanumeric())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return folded_haystack.contains(folded_token);
    }
    if parts.len() == 1 {
        word_set.contains(parts[0])
    } else {
        words
            .windows(parts.len())
            .any(|win| win == parts.as_slice())
    }
}

fn wildcard_matches(pattern: &str, word: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == word;
    }

    let first = parts[0];
    if !word.starts_with(first) {
        return false;
    }
    let mut remainder = &word[first.len()..];

    let last = parts[parts.len() - 1];
    if !remainder.ends_with(last) {
        return false;
    }
    remainder = &remainder[..remainder.len() - last.len()];

    for mid in &parts[1..parts.len() - 1] {
        if mid.is_empty() {
            continue;
        }
        let Some(pos) = remainder.find(mid) else {
            return false;
        };
        remainder = &remainder[pos + mid.len()..];
    }

    true
}

fn is_combining_mark(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE20..=0xFE2F
    )
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3040..=0x309F // Hiragana
            | 0x30A0..=0x30FF // Katakana
            | 0x3400..=0x4DBF // CJK Unified Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xAC00..=0xD7AF // Hangul Syllables
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0x3000..=0x303F // CJK Symbols and Punctuation
    )
}

fn fold_latin_char(ch: char) -> Option<&'static str> {
    let mapped = match ch {
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'Ā' | 'ā' | 'Ă'
        | 'ă' | 'Ą' | 'ą' => "a",
        'Æ' | 'æ' => "ae",
        'Ç' | 'ç' | 'Ć' | 'ć' | 'Ĉ' | 'ĉ' | 'Ċ' | 'ċ' | 'Č' | 'č' => "c",
        'Ď' | 'ď' | 'Đ' | 'đ' | 'Ð' | 'ð' => "d",
        'È' | 'É' | 'Ê' | 'Ë' | 'è' | 'é' | 'ê' | 'ë' | 'Ē' | 'ē' | 'Ĕ' | 'ĕ' | 'Ė' | 'ė' | 'Ę'
        | 'ę' | 'Ě' | 'ě' => "e",
        'Ĝ' | 'ĝ' | 'Ğ' | 'ğ' | 'Ġ' | 'ġ' | 'Ģ' | 'ģ' => "g",
        'Ĥ' | 'ĥ' | 'Ħ' | 'ħ' => "h",
        'Ì' | 'Í' | 'Î' | 'Ï' | 'ì' | 'í' | 'î' | 'ï' | 'Ĩ' | 'ĩ' | 'Ī' | 'ī' | 'Ĭ' | 'ĭ' | 'Į'
        | 'į' | 'İ' | 'ı' => "i",
        'Ĳ' | 'ĳ' => "ij",
        'Ĵ' | 'ĵ' => "j",
        'Ķ' | 'ķ' => "k",
        'Ĺ' | 'ĺ' | 'Ļ' | 'ļ' | 'Ľ' | 'ľ' | 'Ŀ' | 'ŀ' | 'Ł' | 'ł' => "l",
        'Ñ' | 'ñ' | 'Ń' | 'ń' | 'Ņ' | 'ņ' | 'Ň' | 'ň' => "n",
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'Ō' | 'ō' | 'Ŏ'
        | 'ŏ' | 'Ő' | 'ő' => "o",
        'Œ' | 'œ' => "oe",
        'Ŕ' | 'ŕ' | 'Ŗ' | 'ŗ' | 'Ř' | 'ř' => "r",
        'Ś' | 'ś' | 'Ŝ' | 'ŝ' | 'Ş' | 'ş' | 'Š' | 'š' | 'Ș' | 'ș' => "s",
        'ß' | 'ẞ' => "ss",
        'Ţ' | 'ţ' | 'Ť' | 'ť' | 'Ŧ' | 'ŧ' | 'Ț' | 'ț' => "t",
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'ù' | 'ú' | 'û' | 'ü' | 'Ũ' | 'ũ' | 'Ū' | 'ū' | 'Ŭ' | 'ŭ' | 'Ů'
        | 'ů' | 'Ű' | 'ű' | 'Ų' | 'ų' => "u",
        'Ŵ' | 'ŵ' => "w",
        'Ý' | 'ý' | 'ÿ' | 'Ŷ' | 'ŷ' | 'Ÿ' => "y",
        'Ź' | 'ź' | 'Ż' | 'ż' | 'Ž' | 'ž' => "z",
        'Þ' | 'þ' => "th",
        _ => return None,
    };
    Some(mapped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_exact_phrase_preserves_punctuation_and_folds_accents() {
        let q = ParsedQuery::parse("\"part two\"");
        assert!(q.matches_record("Dune Part Two 2024", None, "", false));
        assert!(q.matches_record("Dune Pàrt Two 2024", None, "", false));
        assert!(!q.matches_record("Dune.Part.Two.2024", None, "", false));
    }

    #[test]
    fn exclusions_distinguish_whole_word_from_substring() {
        let q_word = ParsedQuery::parse("el -cam");
        assert!(q_word.matches_record("El Camino A Breaking Bad Movie", None, "", false));
        assert!(!q_word.matches_record("El Movie CAM 2024", None, "", false));

        let q_sub = ParsedQuery::parse("-*cam");
        assert!(!q_sub.matches_record("Some Movie HDCAM", None, "", false));
        assert!(!q_sub.matches_record("El Camino", None, "", false));
        assert!(q_sub.matches_record("Dune 2024 Remux", None, "", false));
    }

    #[test]
    fn or_alternation_and_wildcards_match_accurately() {
        let q_or = ParsedQuery::parse("dune 2160p|4k remux");
        assert!(q_or.matches_record("Dune.2160p.REMUX", None, "", false));
        assert!(q_or.matches_record("Dune 4K Remux", None, "", false));
        assert!(!q_or.matches_record("Dune 1080p Remux", None, "", false));

        let q_prefix = ParsedQuery::parse("s05e1*");
        assert!(q_prefix.matches_record("Show.S05E14.1080p", None, "", false));
        assert!(q_prefix.matches_record("Show.S05E10.720p", None, "", false));
        assert!(!q_prefix.matches_record("Show.S05E09.1080p", None, "", false));

        let q_infix = ParsedQuery::parse("s0*e14");
        assert!(q_infix.matches_record("Show.S05E14.1080p", None, "", false));
        assert!(q_infix.matches_record("Show.S01E14.1080p", None, "", false));
        assert!(!q_infix.matches_record("Show.S05E140.1080p", None, "", false));
        assert!(!q_infix.matches_record("Show.S05 E14", None, "", false));
    }

    #[test]
    fn hyphen_inside_word_short_numbers_and_cjk_match() {
        let q_spider = ParsedQuery::parse("spider-man");
        assert!(q_spider.excluded_words.is_empty());
        assert!(q_spider.matches_record("Spider.Man.2002.1080p", None, "", false));
        assert!(q_spider.matches_record("Spider-Man 2002", None, "", false));

        let q_num = ParsedQuery::parse("toy story 4");
        assert!(q_num.matches_record("Toy.Story.4.2019", None, "", false));
        assert!(!q_num.matches_record("Toy.Story.40.2019", None, "", false));

        let q_cjk = ParsedQuery::parse("巨人");
        assert!(q_cjk.matches_record("進撃の巨人 第01話", None, "", false));
        assert!(!q_cjk.matches_record("別のアニメ", None, "", false));
    }

    #[test]
    fn plain_mode_treats_dsl_operators_literally() {
        let q_minus = ParsedQuery::plain("-cam");
        assert!(q_minus.plain_mode);
        assert!(q_minus.excluded_words.is_empty());
        assert!(q_minus.matches_record("test -cam release", None, "", false));
        assert!(!q_minus.matches_record("test cam release", None, "", false));

        let q_quote = ParsedQuery::plain("\"dune\"");
        assert!(q_quote.phrases.is_empty());
        assert!(q_quote.matches_record("literal \"dune\" title", None, "", false));
        assert!(!q_quote.matches_record("literal dune title", None, "", false));

        let q_or = ParsedQuery::plain("2160p|4k");
        assert!(q_or.matches_record("video 2160p|4k pack", None, "", false));
        assert!(!q_or.matches_record("video 2160p pack", None, "", false));

        let q_star = ParsedQuery::plain("s05e1*");
        assert!(q_star.matches_record("s05e1* literal", None, "", false));
        assert!(!q_star.matches_record("s05e14 literal", None, "", false));
    }

    #[test]
    fn remote_terms_strips_operators_and_caps_expansion_at_three() {
        let q = ParsedQuery::parse("dune 2160p|4k remux -cam -*ts s0*e14");
        assert_eq!(q.remote_terms(), vec!["dune 2160p remux", "dune 4k remux"]);

        let q_many = ParsedQuery::parse("a|b c|d");
        assert_eq!(q_many.remote_terms(), vec!["a c", "a d", "b c"]);

        let q_phrase = ParsedQuery::parse("\"part two\" -cam");
        assert_eq!(q_phrase.remote_terms(), vec!["part two"]);

        let q_only_excl = ParsedQuery::parse("-cam -*ts");
        assert!(q_only_excl.remote_terms().is_empty());
    }

    #[test]
    fn fresh_window_parser_accepts_only_allowed_windows() {
        assert_eq!(parse_fresh_window("1h"), Some(3_600));
        assert_eq!(parse_fresh_window("6h"), Some(21_600));
        assert_eq!(parse_fresh_window("24h"), Some(86_400));
        assert_eq!(parse_fresh_window("7d"), Some(604_800));
        assert_eq!(parse_fresh_window(" 24H "), Some(86_400));
        assert_eq!(parse_fresh_window("30m"), None);
        assert_eq!(parse_fresh_window("1d"), None);
        assert_eq!(parse_fresh_window(""), None);
    }

    #[test]
    fn size_and_age_filter_parsers() {
        assert_eq!(parse_size_filter("10"), Some(10 * 1024_u64.pow(3)));
        assert_eq!(parse_size_filter("500MiB"), Some(500 * 1024_u64.pow(2)));
        assert_eq!(parse_size_filter("1.5 gb"), Some(1_610_612_736));
        assert_eq!(parse_size_filter("2T"), Some(2 * 1024_u64.pow(4)));
        assert_eq!(parse_size_filter("bad"), None);
        assert_eq!(parse_size_filter("5x"), None);

        assert_eq!(parse_age_filter("7"), Some(7 * 86_400));
        assert_eq!(parse_age_filter("12h"), Some(12 * 3_600));
        assert_eq!(parse_age_filter("2w"), Some(2 * 604_800));
        assert_eq!(parse_age_filter("3mo"), Some(3 * 2_592_000));
        assert_eq!(parse_age_filter("1y"), Some(31_536_000));
        assert_eq!(parse_age_filter("3m"), None);
        assert_eq!(parse_age_filter("-5d"), None);
    }
}
