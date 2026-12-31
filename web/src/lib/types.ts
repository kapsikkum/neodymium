export type ThemeId = 'metalheart' | 'aluminum' | 'modern-dark' | 'modern-light';

export interface UserDto {
  id: number;
  username: string;
  role: string;
}

export interface AuthStatusResponse {
  initialized: boolean;
  authenticated: boolean;
  public_ui: boolean;
  user: UserDto | null;
  csrf_token: string | null;
}

export interface SetupResponse {
  user: UserDto;
  csrf_token: string;
  initial_api_key: string;
}

export interface LoginResponse {
  user: UserDto;
  csrf_token: string;
}

export interface CategoryDto {
  id: number;
  name: string;
  parent_id: number | null;
  count: number;
}

export interface CategoryNodeDto extends CategoryDto {
  children: CategoryDto[];
}

export interface SourceMetaDto {
  id: number;
  slug: string;
  name: string;
  kind: string;
  enabled: boolean;
  is_builtin: boolean;
  count: number;
}

export interface TorrentCountsDto {
  non_dht: number;
  dht: number;
  total: number;
}

export interface WireItemDto {
  id: number;
  name: string;
  source: string;
  source_slug: string;
  size_in_bytes: number;
  seeders: number | null;
  leechers: number | null;
  is_dht: boolean;
  published_at: string;
}

export interface DhtMetaDto {
  enabled: boolean;
  running: boolean;
  known_nodes: number;
  conntrack_estimate_2m: number;
}

export interface MetaResponse {
  categories: CategoryNodeDto[];
  sources: SourceMetaDto[];
  counts: TorrentCountsDto;
  wire: WireItemDto[];
  dht?: DhtMetaDto;
}

export interface TorrentRiskDto {
  reasons: string[];
  files: string[];
}

export interface TorrentSummaryDto {
  id: number;
  magnet_hash: string;
  magnet_url: string;
  name: string;
  description: string | null;
  canonical_url: string | null;
  published_at: number;
  size_in_bytes: number;
  seeders: number | null;
  leechers: number | null;
  category_id: number;
  category: string;
  source_id: number;
  source: string;
  source_slug: string;
  is_dht: boolean;
  file_count: number;
  view_count: number;
  last_scraped_at: number | null;
  created_at: number;
  updated_at: number;
  risk?: TorrentRiskDto | null;
}

export interface TorrentFile {
  path: string;
  size: number;
}

export interface TorrentEvent {
  ts: number;
  kind: string;
  detail: string;
}

export interface TorrentDetailDto {
  id: number;
  magnet_hash: string;
  magnet_url: string;
  name: string;
  description: string | null;
  canonical_url: string | null;
  published_at: number;
  size_in_bytes: number;
  seeders: number | null;
  leechers: number | null;
  category_id: number;
  category: string;
  source_id: number;
  source: string;
  source_slug: string;
  is_dht: boolean;
  files: TorrentFile[];
  view_count: number;
  last_viewed_at: number | null;
  last_scraped_at: number | null;
  event_log: TorrentEvent[];
  created_at: number;
  updated_at: number;
  risk?: TorrentRiskDto | null;
}

export type FreshWindow = '1h' | '6h' | '24h' | '7d';

export interface FreshCounts {
  total: number;
  categories: Record<string, number>;
}

export interface TorrentsListResponse {
  items: TorrentSummaryDto[];
  total: number;
  page: number;
  limit: number;
  remote_terms: string[];
  fresh_counts?: FreshCounts | null;
}

export interface PatchTorrentRequest {
  name?: string;
  description?: string;
  category_id?: number;
  seeders?: number;
  leechers?: number;
}

export type SourceStatusKind =
  | 'queued'
  | 'fetching'
  | 'done'
  | 'cached'
  | 'error'
  | 'timed_out';

export interface SourceStatus {
  slug: string;
  name: string;
  status: SourceStatusKind;
  indexed: number;
  raw_count: number;
  latency_ms: number;
  error: string | null;
  cached: boolean;
}

export type SearchEvent =
  | { type: 'source_queued'; slug: string; name: string }
  | { type: 'source_fetching'; slug: string; name: string }
  | { type: 'source_done'; slug: string; name: string; indexed: number; latency_ms: number }
  | { type: 'source_error'; slug: string; name: string; error: string }
  | { type: 'search_complete'; statuses: SourceStatus[] };

export interface DhtSettingsRecord {
  enabled: boolean;
  preset: string;
  max_pps: number;
  max_fetches: number;
  updated_at: number;
}

export interface DhtPresetInfo {
  id: string;
  label: string;
  max_pps: number;
  max_fetches: number;
  conntrack_steady: number;
  conntrack_peak: number;
  note: string;
}

export interface DhtTrafficSample {
  sampled_at: number;
  bytes_in_per_sec: number;
  bytes_out_per_sec: number;
  packets_per_sec: number;
}

export interface DhtStatsSnapshot extends Omit<DhtTrafficSample, 'sampled_at'> {
  sampled_at?: number;
  running: boolean;
  preset: string;
  max_pps: number;
  max_fetches: number;
  packets_sent_total: number;
  conntrack_estimate_2m: number;
  known_nodes: number;
  fetch_queue_len: number;
  active_fetches: number;
  sampling_paused_backpressure: boolean;
  hashes_sampled: number;
  torrents_indexed: number;
  torrents_blocked: number;
  metadata_timeouts: number;
}

export interface DhtStatusResponse {
  settings: DhtSettingsRecord;
  presets: DhtPresetInfo[];
  stats: DhtStatsSnapshot;
  history?: DhtTrafficSample[];
  latest: TorrentSummaryDto[];
}

export interface UpdateDhtSettingsRequest {
  enabled: boolean;
  preset: string;
  max_pps?: number;
  max_fetches?: number;
}

export interface PacingConfig {
  max_concurrency: number;
  min_interval_ms: number;
  timeout_secs: number;
}

export interface FlareSolverrConfig {
  enabled: boolean;
  url: string | null;
  max_timeout_ms: number;
}

export interface NetworkConfig {
  proxy: string | null;
  flaresolverr: FlareSolverrConfig | null;
}

export interface SiteDefinitionSummary {
  base_url: string;
  format: 'json' | 'rss' | 'html';
  pacing: PacingConfig;
  network: NetworkConfig;
}

export interface AdminSiteDto {
  source_id: number;
  slug: string;
  name: string;
  enabled: boolean;
  is_builtin: boolean;
  yaml: string;
  definition: SiteDefinitionSummary;
}

export interface DryRunSampleItem {
  name: string;
  magnet_hash: string;
  magnet_url: string;
  size_in_bytes: number;
  seeders: number | null;
  leechers: number | null;
  category_id: number;
  category: string;
  published_at: number;
  canonical_url: string | null;
}

export interface TestSiteResponse {
  ok: boolean;
  latency_ms: number;
  raw_count: number;
  parsed_count: number;
  sample: DryRunSampleItem[];
  warnings: string[];
  error: string | null;
}

export interface ApiKeyDto {
  id: number;
  name: string;
  key_prefix: string;
  scopes: string[];
  revoked_at: number | null;
  last_used_at: number | null;
  created_at: number;
}

export interface CreateApiKeyResponse {
  record: ApiKeyDto;
  raw_key: string;
}

export interface AdminSettingsDto {
  public_ui: boolean;
  require_torznab_api_key: boolean;
  require_json_api_key: boolean;
  global_proxy: string;
  default_flaresolverr_url: string;
  custom_banned_keywords: string;
}

export interface StorageReport {
  db_bytes: number;
  index_bytes: number;
  sites_bytes: number;
  backup_bytes: number;
  total_bytes: number;
}

export interface AdminStorageResponse {
  db_dir: string;
  index_dir: string;
  sites_dir: string;
  backup_dir: string;
  usage: StorageReport;
  counts: { non_dht: number; dht: number };
  tantivy_docs: number;
}

export interface RestoreStats {
  mode: 'full' | 'config_only' | null;
  app_settings: number;
  dht_settings: number;
  dht_nodes: number;
  sources: number;
  users: number;
  api_keys: number;
  torrents: number;
  reindexed: number;
}
