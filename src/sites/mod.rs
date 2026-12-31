pub mod engine;
pub mod http;
pub mod magnet;
pub mod pacer;
pub mod registry;
pub mod schema;

pub use engine::{
    dry_run_test, dry_run_test_paced, execute_site, execute_site_compiled, CompiledSite,
    SiteSearchOutput,
};
pub use http::{NetworkSettings, SiteHttpClient, MAX_RESPONSE_BODY_BYTES};
pub use magnet::{
    build_magnet_url, decode_base32_btih, ensure_magnet, extract_infohash, normalize_btih,
};
pub use pacer::SitePacer;
pub use registry::{EmbeddedSites, LoadedSite, SiteRegistry};
pub use schema::{
    CategoryMapping, DetailFetchConfig, FieldMappings, FieldRule, FieldSource, FlareSolverrConfig,
    NetworkConfig, PacingConfig, RequestConfig, ResponseConfig, ResponseFormat, SiteDefinition,
    SiteError, Transform,
};

#[cfg(test)]
mod tests;
