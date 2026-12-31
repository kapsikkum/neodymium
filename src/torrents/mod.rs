pub mod committer;
pub mod query;
pub mod repo;
pub mod risk;
pub mod search;

pub use committer::{spawn_outbox_committer, OutboxCommitterHandle};
pub use query::{
    parse_age_filter, parse_fresh_window, parse_size_filter, CompiledFilters, MatchScratch,
    ParsedQuery, QueryTerm, SearchFilters, SortDir, SortField,
};
pub use repo::{
    admin_update_torrent, apply_scrape_update, apply_scrape_updates_batch, count_torrents,
    existing_canonical_urls, existing_hashes, flush_outbox, get_torrent, get_torrent_by_hash,
    index_torrents, index_torrents_deferred, index_torrents_with_mode, list_fresh, list_latest,
    list_latest_wire, rebuild_tantivy_index, record_view, FreshCounts, FreshResult, NewTorrent,
    TorrentPatch, WireRecord, MAX_EVENTS_PER_TORRENT,
};
pub use risk::{assess_torrent, RiskAssessment};
pub use search::{compute_facet_counts, search_torrents, FacetCounts, SearchResult};
