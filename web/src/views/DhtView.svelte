<script lang="ts">
  import { onMount } from 'svelte';
  import Icon from '../components/Icon.svelte';
  import PixelSkull from '../components/PixelSkull.svelte';
  import DhtTraffic from '../components/DhtTraffic.svelte';
  import SwarmBar from '../components/SwarmBar.svelte';
  import { apiFetch, ApiError } from '../lib/api';
  import { clearSession, isAdmin } from '../lib/auth.svelte';
  import {
    copyText,
    formatBytes,
    formatNumber,
    formatRelativeAge,
    sceneBadge,
  } from '../lib/format';
  import { navigate } from '../lib/router.svelte';
  import { isModernTheme, themeState } from '../lib/theme.svelte';
  import { pushToast } from '../lib/toast.svelte';
  import type {
    AuthStatusResponse,
    DhtPresetInfo,
    DhtSettingsRecord,
    DhtStatsSnapshot,
    DhtStatusResponse,
    DhtTrafficSample,
    TorrentSummaryDto,
  } from '../lib/types';

  interface Props {
    onStats?: (stats: DhtStatsSnapshot) => void;
  }

  let { onStats }: Props = $props();

  let settings = $state<DhtSettingsRecord | null>(null);
  let presets = $state<DhtPresetInfo[]>([]);
  let stats = $state<DhtStatsSnapshot | null>(null);
  let history = $state.raw<DhtTrafficSample[]>([]);
  let latest = $state.raw<TorrentSummaryDto[]>([]);
  const latestRows = $derived(
    latest.map((item) => ({
      item,
      badge: sceneBadge(item.category_id, item.category),
    })),
  );
  const nowSecs = $derived.by(() => {
    void latest;
    void stats;
    return Math.floor(Date.now() / 1000);
  });
  let loading = $state(true);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let streamState = $state<'connecting' | 'connected' | 'reconnecting'>('connecting');
  let copiedId = $state<number | null>(null);

  let editingCustom = $state(false);
  let customPps = $state(40);
  let customFetches = $state(16);

  let es: EventSource | null = null;
  let reconnectTimer: number | null = null;
  let statusAbort: AbortController | null = null;
  let destroyed = false;
  let streamRevision = 0;
  let hasServerTime = false;
  const modern = $derived(isModernTheme(themeState.current));
  const confirmedPreset = $derived(settings?.enabled ? settings.preset : 'off');
  const crawlerState = $derived.by(() => {
    if (!stats) return 'Awaiting telemetry';
    if (!stats.running) return 'Stopped';
    return stats.sampling_paused_backpressure ? 'Sampling paused' : 'Running';
  });

  const CONNTRACK_THRESHOLD = 4000;
  const gaugeMax = $derived(
    Math.max(10000, Math.ceil(((stats?.conntrack_estimate_2m ?? 0) * 1.15) / 1000) * 1000),
  );
  const conntrackPct = $derived(
    Math.min(100, Math.max(0, ((stats?.conntrack_estimate_2m ?? 0) / gaugeMax) * 100)),
  );
  const thresholdPct = $derived((CONNTRACK_THRESHOLD / gaugeMax) * 100);
  const conntrackLevel = $derived.by(() => {
    const val = stats?.conntrack_estimate_2m ?? 0;
    if (val >= CONNTRACK_THRESHOLD) return 'danger';
    if (val >= 2800) return 'warn';
    return 'ok';
  });

  function syncForm(rec: DhtSettingsRecord) {
    editingCustom = rec.enabled && rec.preset === 'custom';
    customPps = rec.max_pps > 0 ? rec.max_pps : 40;
    customFetches = rec.max_fetches > 0 ? rec.max_fetches : 16;
  }

  // Preset retained by the server while the crawler is off.
  function rememberedPreset(): string {
    const preset = settings?.preset;
    return preset === 'gentle' || preset === 'normal' || preset === 'max' || preset === 'custom'
      ? preset
      : 'gentle';
  }

  function validTime(ts: number | undefined): ts is number {
    return typeof ts === 'number' && Number.isFinite(ts) && ts > 0;
  }

  function isValidSample(sample: DhtTrafficSample): boolean {
    return (
      validTime(sample.sampled_at) &&
      Number.isFinite(sample.bytes_in_per_sec) &&
      sample.bytes_in_per_sec >= 0 &&
      Number.isFinite(sample.bytes_out_per_sec) &&
      sample.bytes_out_per_sec >= 0 &&
      Number.isFinite(sample.packets_per_sec) &&
      sample.packets_per_sec >= 0
    );
  }

  function mergeTraffic(samples: DhtTrafficSample[], current?: DhtTrafficSample) {
    if (samples.length === 0) {
      if (!current || !isValidSample(current)) return;
      const last = history.at(-1);
      if (!last || current.sampled_at > last.sampled_at) {
        const cutoff = current.sampled_at - 120;
        let start = 0;
        while (start < history.length && history[start].sampled_at < cutoff) {
          start += 1;
        }
        if (history.length - start >= 121) {
          start = history.length - 120;
        }
        history = start === 0 ? [...history, current] : [...history.slice(start), current];
        return;
      }
    }

    const merged = new Map<number, DhtTrafficSample>();
    for (const sample of samples) {
      if (isValidSample(sample)) merged.set(sample.sampled_at, sample);
    }
    for (const sample of history) {
      if (isValidSample(sample)) merged.set(sample.sampled_at, sample);
    }
    if (current && isValidSample(current)) {
      merged.set(current.sampled_at, current);
    }
    const sorted = [...merged.values()].sort((a, b) => a.sampled_at - b.sampled_at);
    const end = sorted.at(-1)?.sampled_at;
    history = end === undefined
      ? []
      : sorted.filter((sample) => sample.sampled_at >= end - 120).slice(-121);
  }

  function ingestStats(snap: DhtStatsSnapshot, samples: DhtTrafficSample[], revision?: number) {
    if (destroyed) return;
    const fromStream = revision === undefined;
    const timestamp = validTime(snap.sampled_at) ? snap.sampled_at : undefined;
    const previous = stats?.sampled_at;
    const streamAdvanced = !fromStream && revision !== streamRevision;
    const accept = timestamp !== undefined && validTime(previous)
      ? timestamp > previous || (timestamp === previous && !streamAdvanced)
      : !streamAdvanced;

    if (!hasServerTime && (timestamp !== undefined || samples.some((s) => validTime(s.sampled_at)))) {
      history = [];
      hasServerTime = true;
    }
    // Old servers have no clock in their frames. Time only samples actually received on SSE.
    const sampleTime = timestamp ?? (fromStream && !hasServerTime ? Math.floor(Date.now() / 1000) : undefined);
    const current = sampleTime === undefined ? undefined : { ...snap, sampled_at: sampleTime };
    mergeTraffic(current && !accept ? [...samples, current] : samples, accept ? current : undefined);
    if (accept) {
      stats = snap;
      onStats?.(snap);
    }
  }

  async function loadStatus() {
    if (destroyed) return;
    statusAbort?.abort();
    const controller = new AbortController();
    statusAbort = controller;
    loading = true;
    error = null;
    const revision = streamRevision;
    try {
      const res = await apiFetch<DhtStatusResponse>('/api/v1/dht/status', {
        signal: controller.signal,
      });
      if (destroyed || controller.signal.aborted) return;
      settings = res.settings;
      presets = res.presets;
      ingestStats(res.stats, res.history ?? [], revision);
      const seenIds = new Set(latest.map((item) => item.id));
      const seenHashes = new Set(latest.map((item) => item.magnet_hash));
      latest = [...latest, ...res.latest.filter((item) => !seenIds.has(item.id) && !seenHashes.has(item.magnet_hash))]
        .slice(0, 100);
      syncForm(res.settings);
    } catch (err) {
      if (destroyed || controller.signal.aborted) return;
      error = err instanceof ApiError ? err.message : 'Failed to load DHT status';
    } finally {
      if (statusAbort === controller) {
        statusAbort = null;
        if (!destroyed && !controller.signal.aborted) {
          loading = false;
        }
      }
    }
  }

  function closeStream() {
    if (reconnectTimer !== null) {
      window.clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
    if (es) {
      es.close();
      es = null;
    }
  }

  async function handleStreamError() {
    try {
      const st = await apiFetch<AuthStatusResponse>('/api/v1/auth/status', {
        skipAuthRedirect: true,
      });
      if (destroyed) return;
      if (!st.authenticated && !st.public_ui) {
        closeStream();
        clearSession('Session expired. Please sign in again.');
        navigate(st.initialized ? '/login' : '/setup', { replace: true });
        return;
      }
    } catch {
      // Transient error checking auth status; fall through to reconnect if still mounted.
      if (destroyed) return;
    }
    if (destroyed || es !== null || reconnectTimer !== null) return;
    streamState = 'reconnecting';
    reconnectTimer = window.setTimeout(connectStream, 2200);
  }

  function connectStream() {
    if (destroyed) return;
    closeStream();
    streamState = stats ? 'reconnecting' : 'connecting';

    const src = new EventSource('/api/v1/events/dht', { withCredentials: true });
    es = src;

    src.onopen = () => {
      streamState = 'connected';
    };

    src.addEventListener('stats', (ev) => {
      streamState = 'connected';
      try {
        const snap = JSON.parse((ev as MessageEvent<string>).data) as DhtStatsSnapshot;
        streamRevision += 1;
        ingestStats(snap, []);
      } catch {
        // Ignore malformed stats frame.
      }
    });

    src.addEventListener('discovered', (ev) => {
      try {
        const item = JSON.parse((ev as MessageEvent<string>).data) as TorrentSummaryDto;
        if (latest.some((x) => x.id === item.id || x.magnet_hash === item.magnet_hash)) {
          return;
        }
        latest = [item, ...latest].slice(0, 100);
      } catch {
        // Ignore malformed discovered frame.
      }
    });

    src.onerror = () => {
      if (es) {
        es.close();
        es = null;
      }
      if (!destroyed) {
        void handleStreamError();
      }
    };
  }

  async function saveSettings(nextEnabled: boolean, nextPreset: string) {
    if (!isAdmin() || saving) return;
    saving = true;
    error = null;
    const revision = streamRevision;
    try {
      const effectiveEnabled = nextEnabled && nextPreset !== 'off';
      const remembered = effectiveEnabled ? nextPreset : rememberedPreset();
      const customLimits = effectiveEnabled
        ? {
            max_pps: Math.max(1, Math.min(500, Number(customPps) || 20)),
            max_fetches: Math.max(1, Math.min(128, Number(customFetches) || 8)),
          }
        : {
            max_pps: settings?.max_pps || Math.max(1, Math.min(500, Number(customPps) || 20)),
            max_fetches: settings?.max_fetches || Math.max(1, Math.min(128, Number(customFetches) || 8)),
          };
      const payload = {
        enabled: effectiveEnabled,
        preset: remembered,
        max_pps: remembered === 'custom' ? customLimits.max_pps : undefined,
        max_fetches: remembered === 'custom' ? customLimits.max_fetches : undefined,
      };
      const res = await apiFetch<DhtStatusResponse>('/api/v1/dht/settings', {
        method: 'PUT',
        body: payload,
      });
      settings = res.settings;
      presets = res.presets;
      ingestStats(res.stats, res.history ?? [], revision);
      syncForm(res.settings);
      pushToast(
        res.settings.enabled
          ? `DHT crawler set to ${res.settings.preset}`
          : 'DHT crawler disabled',
        'ok',
      );
    } catch (err) {
      error = err instanceof ApiError ? err.message : 'Failed to update DHT settings';
      pushToast(error, 'error');
    } finally {
      saving = false;
    }
  }

  function handlePresetClick(presetId: string) {
    if (presetId === 'custom') {
      // Editing limits does not change the running preset until submission.
      editingCustom = !editingCustom;
      return;
    }
    void saveSettings(presetId !== 'off', presetId);
  }

  function togglePower() {
    if (!settings || saving) return;
    if (settings.enabled) {
      void saveSettings(false, 'off');
      return;
    }
    const target = editingCustom ? 'custom' : rememberedPreset();
    void saveSettings(true, target);
  }

  async function copyMagnet(item: TorrentSummaryDto, ev: Event) {
    ev.stopPropagation();
    const ok = await copyText(item.magnet_url);
    if (ok) {
      copiedId = item.id;
      pushToast('Magnet URI copied', 'ok');
      window.setTimeout(() => {
        if (copiedId === item.id) copiedId = null;
      }, 1500);
    }
  }

  onMount(() => {
    void loadStatus();
    connectStream();
    return () => {
      destroyed = true;
      statusAbort?.abort();
      statusAbort = null;
      closeStream();
    };
  });
</script>

<div class="dht-page">
  <div class="page-head">
    <h1 class="page-title">DHT Control Deck</h1>

    {#if streamState === 'reconnecting'}
      <div class="stream-note" role="status">Reconnecting to updates…</div>
    {/if}
  </div>

  {#if error}
    <div class="alert alert-error" role="alert">
      <Icon name="alert-triangle" size={16} />
      <span>{error}</span>
    </div>
  {/if}

  {#if !settings}
    <div class="panel">
      <div class="panel-body unavailable">
        <span class="muted">{loading ? 'Loading DHT telemetry…' : 'DHT telemetry unavailable'}</span>
        {#if !loading}
          <button type="button" class="btn" onclick={() => void loadStatus()}>Retry</button>
        {/if}
      </div>
    </div>
  {:else}
    <section class="panel" aria-labelledby="dht-control-heading">
      <div class="section-header">
        <h2 class="section-title" id="dht-control-heading">
          <Icon name="bolt" size={16} />
          <span>Crawler control</span>
        </h2>

        <div class="power-row">
          <span>{crawlerState}</span>
          {#if isAdmin()}
            <button
              type="button"
              class={['btn', settings.enabled ? 'btn-danger' : 'btn-primary']}
              disabled={saving}
              onclick={togglePower}
            >
              {settings.enabled ? 'Disable DHT' : 'Enable DHT'}
            </button>
          {:else}
            <span class="muted">Read only</span>
          {/if}
        </div>
      </div>

      <div class="panel-body">
        <div class="preset-grid" role="group" aria-label="Crawler rate preset">
          {#each presets as p (p.id)}
            <button
              type="button"
              class={['preset-card', confirmedPreset === p.id && 'selected', p.id === 'max' && 'max-card']}
              aria-pressed={confirmedPreset === p.id}
              disabled={!isAdmin() || saving}
              title={p.note}
              onclick={() => handlePresetClick(p.id)}
            >
              <span class="preset-name">{p.label}</span>
              <span class="preset-nums mono">
                {p.id === 'off' ? 'No crawling' : `${p.max_pps} pps · ${p.max_fetches} fetches`}
              </span>
              {#if p.id === 'max'}<span class="preset-risk">Router risk</span>{/if}
            </button>
          {/each}
          <button
            type="button"
            class={['preset-card', confirmedPreset === 'custom' && 'selected', editingCustom && 'editing']}
            aria-pressed={confirmedPreset === 'custom'}
            aria-expanded={isAdmin() ? editingCustom : undefined}
            aria-controls={isAdmin() && editingCustom ? 'dht-custom-limits' : undefined}
            disabled={!isAdmin() || saving}
            onclick={() => handlePresetClick('custom')}
          >
            <span class="preset-name">Custom</span>
            <span class="preset-nums mono">
              {confirmedPreset === 'custom' ? `${settings.max_pps} pps · ${settings.max_fetches} fetches` : 'Manual limits'}
            </span>
          </button>
        </div>

        {#if confirmedPreset === 'max'}
          <div class="hazard-box">
            <div class="hazard-stripe"></div>
            <div class="hazard-box-body">
              <Icon name="alert-triangle" size={16} />
              <span>
                Max preset targets 6,500 steady and ~8,950 peak 2-minute NAT conntrack entries.
                This exceeds typical 4,000-entry consumer router tables and can drop home LAN connections.
                Use only on a VPS or behind a capable router.
              </span>
            </div>
          </div>
        {/if}

        {#if isAdmin() && editingCustom}
          <form
            class="custom-bar"
            id="dht-custom-limits"
            onsubmit={(e) => {
              e.preventDefault();
              void saveSettings(true, 'custom');
            }}
          >
            <div class="field">
              <label for="dht-pps">Max packets/s (1–500)</label>
              <input id="dht-pps" class="input mono" type="number" min="1" max="500" bind:value={customPps} />
            </div>
            <div class="field">
              <label for="dht-fetches">Max fetches (1–128)</label>
              <input id="dht-fetches" class="input mono" type="number" min="1" max="128" bind:value={customFetches} />
            </div>
            <button type="submit" class="btn btn-primary" disabled={saving}>Apply custom limits</button>
          </form>
        {/if}
      </div>
    </section>

    <div class="monitor-grid">
      <section class="panel" aria-labelledby="dht-traffic-heading">
        <div class="section-header">
          <h2 class="section-title" id="dht-traffic-heading">
            <Icon name="layers" size={16} />
            <span>Traffic monitor</span>
          </h2>
        </div>
        <div class="panel-body">
          <DhtTraffic {history} {stats} />
        </div>
      </section>

      <section class="panel" aria-labelledby="dht-stats-heading">
        <div class="section-header">
          <h2 class="section-title" id="dht-stats-heading">
            <Icon name="server" size={16} />
            <span>Router load &amp; statistics</span>
          </h2>
        </div>
        <div class="panel-body">
          <div class="gauge-head">
            <span>Conntrack <span class="muted">/ 2 min</span></span>
            <strong class="mono">{formatNumber(stats?.conntrack_estimate_2m)}</strong>
          </div>
          {#if stats}
            <div class="gauge-track" role="meter" aria-valuenow={stats.conntrack_estimate_2m} aria-valuemin={0} aria-valuemax={gaugeMax} aria-label="Estimated 2-minute conntrack entries" aria-describedby="dht-threshold">
              <div class="gauge-fill gauge-{conntrackLevel}" style:width={`${conntrackPct}%`}></div>
              <div class="gauge-marker" style:left={`${thresholdPct}%`}></div>
            </div>
            <div class="gauge-axis mono muted" aria-hidden="true">
              <span>0</span>
              <span>{formatNumber(gaugeMax)}</span>
            </div>
          {/if}
          <p class="threshold" id="dht-threshold">{formatNumber(CONNTRACK_THRESHOLD)} entries · consumer router threshold</p>

          <dl class="stats-list">
            <div><dt>Packets sent</dt><dd>{formatNumber(stats?.packets_sent_total)}</dd></div>
            <div><dt>Known nodes</dt><dd>{formatNumber(stats?.known_nodes)}</dd></div>
            <div><dt>Hashes sampled</dt><dd>{formatNumber(stats?.hashes_sampled)}</dd></div>
            <div><dt>Queued / active fetches</dt><dd>{formatNumber(stats?.fetch_queue_len)} / {formatNumber(stats?.active_fetches)}</dd></div>
            <div><dt>Indexed / blocked</dt><dd>{formatNumber(stats?.torrents_indexed)} / {formatNumber(stats?.torrents_blocked)}</dd></div>
            <div><dt>Metadata timeouts</dt><dd>{formatNumber(stats?.metadata_timeouts)}</dd></div>
          </dl>
          {#if stats?.sampling_paused_backpressure}
            <p class="threshold">Hash sampling paused while the fetch queue drains.</p>
          {/if}
        </div>
      </section>
    </div>

    <!-- Latest discoveries table -->
    <section class="panel" aria-labelledby="dht-discoveries-heading">
      <div class="section-header">
        <h2 class="section-title" id="dht-discoveries-heading">
          <Icon name="layers" size={16} />
          <span>Latest DHT discoveries</span>
        </h2>
        <span class="mono">{latest.length} / 100</span>
      </div>

      <div class="panel-body discoveries-body">
        <div class="table-scroll">
          <table class="tracker-table discoveries">
            <thead>
              <tr>
                <th class="hide-sm" style="width: 112px">Category</th>
                <th>Name</th>
                <th class="right" style="width: 96px">Size</th>
                <th class="right hide-sm" style="width: 88px">Swarm</th>
                <th class="right hide-sm" style="width: 64px">Age</th>
                <th class="right" style="width: 54px">Copy</th>
              </tr>
            </thead>
            <tbody>
              {#if latest.length === 0}
                <tr>
                  <td colspan="6" class="muted" style="padding: var(--sp-6); text-align: center">
                    No DHT discoveries recorded yet
                  </td>
                </tr>
              {:else}
                {#each latestRows as { item, badge } (item.id)}
                  <tr>
                    <td class="hide-sm">
                      <span class={['scene-badge', modern && 'modern', `tone-${badge.tone}`]}>
                        {modern ? badge.short : badge.label}
                      </span>
                    </td>
                    <td>
                      <a
                        href={`/torrents/${item.id}`}
                        class="dht-link"
                        onclick={(e) => {
                          if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
                          e.preventDefault();
                          navigate(`/torrents/${item.id}`);
                        }}
                      >
                        {item.name}
                      </a>
                      {#if item.risk}
                        <span class="virus-flag" title="Potential virus" role="img" aria-label="Potential virus">
                          <PixelSkull size={16} />
                        </span>
                      {/if}
                      <span class="hash mono muted hide-sm">
                        {item.magnet_hash.slice(0, 8)}
                      </span>
                    </td>
                    <td class="right mono" style="font-size: 13px; white-space: nowrap">
                      {formatBytes(item.size_in_bytes)}
                    </td>
                    <td class="right hide-sm">
                      <SwarmBar seeders={item.seeders} leechers={item.leechers} compact />
                    </td>
                    <td class="right mono muted hide-sm">{formatRelativeAge(item.published_at, nowSecs)}</td>
                    <td class="right">
                      <button
                        type="button"
                        class="btn btn-icon copy-button"
                        aria-label={`Copy magnet URI for ${item.name}`}
                        title="Copy magnet URI"
                        onclick={(e) => copyMagnet(item, e)}
                      >
                        <Icon name={copiedId === item.id ? 'check' : 'copy'} size={14} />
                      </button>
                    </td>
                  </tr>
                {/each}
              {/if}
            </tbody>
          </table>
        </div>
      </div>
    </section>
  {/if}
</div>

<style>
  .dht-page {
    container: dht-deck / inline-size;
    display: flex;
    flex-direction: column;
    gap: var(--sp-4);
    min-width: 0;
    font-size: 13px;
    font-weight: 500;
  }

  .page-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--sp-3);
    flex-wrap: wrap;
  }

  .stream-note {
    align-self: center;
    font-weight: 600;
    color: var(--amber-text);
  }

  .unavailable,
  .power-row {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 4px var(--sp-3);
  }

  .section-title,
  .dht-page .btn,
  .dht-page .alert,
  .dht-page .hazard-box-body {
    font-size: 13px;
  }

  :global(:is([data-theme='metalheart'], [data-theme='aluminum'])) .section-title,
  :global(:is([data-theme='metalheart'], [data-theme='aluminum'])) .discoveries thead th {
    font-size: 13px;
  }

  .power-row .btn-danger {
    color: var(--text-primary);
  }

  .power-row .btn-danger:hover:not(:disabled) {
    color: white;
  }

  :global(:is([data-theme='metalheart'], [data-theme='aluminum'])) .power-row .btn-danger:not(:hover) {
    color: #ffcfbf;
  }

  .preset-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 142px), 1fr));
    gap: var(--sp-2);
  }

  .preset-card {
    position: relative;
    text-align: left;
    padding: 7px 10px;
    background: var(--bg-well);
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    cursor: pointer;
    display: grid;
    align-content: center;
    grid-template-columns: minmax(0, 1fr) auto;
    column-gap: var(--sp-2);
    min-height: 52px;
    transition: border-color var(--dur-fast) var(--ease),
      background-color var(--dur-fast) var(--ease);
  }

  .preset-card:hover:not(:disabled) {
    border-color: var(--accent-border);
    background: var(--bg-well-hover);
  }

  .preset-card:disabled {
    cursor: default;
  }

  .preset-card.selected {
    border-color: var(--accent);
    background: var(--bg-well-active);
    box-shadow: inset 0 -2px var(--accent);
  }

  .preset-card.editing:not(.selected) {
    border-color: var(--accent-border);
  }

  .preset-card.max-card::before {
    content: '';
    position: absolute;
    inset: 0 0 auto;
    height: 3px;
    background: repeating-linear-gradient(-45deg, var(--hazard-a) 0 5px, var(--hazard-b) 5px 10px);
  }

  .preset-card.max-card.selected {
    border-color: var(--amber);
    box-shadow: inset 0 -2px var(--amber);
  }

  .preset-name {
    font-weight: 600;
    color: var(--text-primary);
  }

  .preset-nums {
    grid-column: 1 / -1;
    color: var(--text-secondary);
    font-weight: 600;
  }

  .selected .preset-nums {
    color: var(--accent-strong);
  }

  .preset-risk {
    grid-area: 1 / 2;
    color: var(--amber-text);
  }

  .hazard-box {
    margin-top: var(--sp-3);
  }

  .custom-bar {
    display: flex;
    align-items: flex-end;
    gap: var(--sp-3);
    flex-wrap: wrap;
    margin-top: var(--sp-3);
    padding-top: var(--sp-3);
    border-top: 1px solid var(--border-subtle);
  }

  .custom-bar .field {
    flex: 0 1 170px;
  }

  .monitor-grid {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(296px, 0.38fr);
    gap: var(--sp-4);
  }

  .monitor-grid .panel {
    min-width: 0;
  }

  .gauge-head {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: var(--sp-2);
    margin-bottom: 6px;
    font-weight: 600;
  }

  .gauge-head strong {
    font-size: 18px;
    line-height: 1.1;
  }

  .gauge-track {
    position: relative;
    height: 12px;
    background: var(--bg-well);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-sm);
    box-shadow: var(--well-shadow);
  }

  .gauge-fill {
    height: 100%;
    transition: width var(--dur-med) var(--ease), background-color var(--dur-med) var(--ease);
    border-radius: 1px;
  }

  .gauge-ok {
    background: var(--accent);
  }

  .gauge-warn {
    background: var(--amber);
  }

  .gauge-danger {
    background: var(--oxide);
  }

  .gauge-marker {
    position: absolute;
    top: -2px;
    bottom: -2px;
    width: 2px;
    background: var(--amber);
  }

  .gauge-axis {
    display: flex;
    justify-content: space-between;
    font-size: 13px;
    font-weight: 600;
    margin-top: 3px;
  }

  .threshold {
    color: var(--amber-text);
    font-weight: 600;
    margin: 4px 0 0;
  }

  .stats-list {
    margin: var(--sp-2) 0 0;
    border-top: 1px solid var(--border);
  }

  .stats-list div {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    gap: var(--sp-2);
    padding-block: clamp(4px, 0.65cqw, 9px);
  }

  .stats-list div + div {
    border-top: 1px solid var(--border-subtle);
  }

  .stats-list dt {
    color: var(--text-secondary);
  }

  .stats-list dd {
    margin: 0;
    font-family: var(--font-mono);
    font-variant-numeric: tabular-nums;
    font-weight: 600;
    text-align: right;
  }

  .discoveries,
  .discoveries thead th,
  .discoveries .scene-badge {
    font-size: 13px;
  }

  .discoveries-body > .table-scroll {
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--bg-well);
    box-shadow: var(--well-shadow);
  }

  .dht-link {
    color: var(--text-primary);
    font-size: 14px;
    font-weight: 600;
    overflow-wrap: anywhere;
  }

  .dht-link:hover {
    color: var(--accent-strong);
  }

  .hash {
    margin-left: 8px;
  }

  .virus-flag {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    vertical-align: middle;
    margin-left: 6px;
    color: #e53935;
    cursor: help;
    line-height: 0;
  }

  .virus-flag :global(svg) {
    width: 16px;
    height: 16px;
  }

  @container dht-deck (max-width: 740px) {
    .monitor-grid { grid-template-columns: minmax(0, 1fr); }
  }

  @container dht-deck (max-width: 540px) {
    .preset-grid { grid-template-columns: repeat(2, minmax(0, 1fr)); }
    .preset-card:last-child:nth-child(odd) { grid-column: 1 / -1; }
    .discoveries th, .discoveries td { padding-inline: 7px; }
    .copy-button { width: 36px; height: 36px; }
  }

  @media (prefers-reduced-motion: reduce) {
    .gauge-fill { transition: none; }
  }
</style>
