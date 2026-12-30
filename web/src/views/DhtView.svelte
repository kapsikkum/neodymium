<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import Icon from '../components/Icon.svelte';
  import SwarmBar from '../components/SwarmBar.svelte';
  import { apiFetch, ApiError } from '../lib/api';
  import { isAdmin } from '../lib/auth.svelte';
  import {
    copyText,
    formatBytes,
    formatNumber,
    formatRate,
    formatRelativeAge,
    sceneBadge,
  } from '../lib/format';
  import { navigate } from '../lib/router.svelte';
  import { isModernTheme, themeState } from '../lib/theme.svelte';
  import { pushToast } from '../lib/toast.svelte';
  import type {
    DhtPresetInfo,
    DhtSettingsRecord,
    DhtStatsSnapshot,
    DhtStatusResponse,
    TorrentSummaryDto,
  } from '../lib/types';

  interface Props {
    onStats?: (stats: DhtStatsSnapshot) => void;
  }

  let { onStats }: Props = $props();

  let settings = $state<DhtSettingsRecord | null>(null);
  let presets = $state<DhtPresetInfo[]>([]);
  let stats = $state<DhtStatsSnapshot | null>(null);
  let latest = $state<TorrentSummaryDto[]>([]);
  let loading = $state(true);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let streamState = $state<'connecting' | 'live' | 'reconnecting'>('connecting');
  let copiedId = $state<number | null>(null);

  let selectedPreset = $state('off');
  let enabled = $state(false);
  let customPps = $state(40);
  let customFetches = $state(16);

  let es: EventSource | null = null;
  let reconnectTimer: number | null = null;
  let destroyed = false;
  const modern = $derived(isModernTheme(themeState.current));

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
    enabled = rec.enabled;
    selectedPreset = rec.enabled ? rec.preset : 'off';
    customPps = rec.max_pps > 0 ? rec.max_pps : 40;
    customFetches = rec.max_fetches > 0 ? rec.max_fetches : 16;
  }

  async function loadStatus() {
    loading = true;
    error = null;
    try {
      const res = await apiFetch<DhtStatusResponse>('/api/v1/dht/status');
      settings = res.settings;
      presets = res.presets;
      stats = res.stats;
      latest = res.latest;
      syncForm(res.settings);
      onStats?.(res.stats);
    } catch (err) {
      error = err instanceof ApiError ? err.message : 'Failed to load DHT status';
    } finally {
      loading = false;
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

  function connectStream() {
    if (destroyed) return;
    closeStream();
    streamState = stats ? 'reconnecting' : 'connecting';

    const src = new EventSource('/api/v1/events/dht', { withCredentials: true });
    es = src;

    src.onopen = () => {
      streamState = 'live';
    };

    src.addEventListener('stats', (ev) => {
      streamState = 'live';
      try {
        const snap = JSON.parse((ev as MessageEvent<string>).data) as DhtStatsSnapshot;
        stats = snap;
        onStats?.(snap);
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
        streamState = 'reconnecting';
        reconnectTimer = window.setTimeout(connectStream, 2200);
      }
    };
  }

  async function saveSettings(nextEnabled: boolean, nextPreset: string) {
    if (!isAdmin() || saving) return;
    saving = true;
    error = null;
    try {
      const effectiveEnabled = nextEnabled && nextPreset !== 'off';
      const payload = {
        enabled: effectiveEnabled,
        preset: effectiveEnabled ? nextPreset : 'off',
        max_pps: nextPreset === 'custom' ? Math.max(1, Math.min(500, Number(customPps) || 20)) : undefined,
        max_fetches:
          nextPreset === 'custom' ? Math.max(1, Math.min(128, Number(customFetches) || 8)) : undefined,
      };
      const res = await apiFetch<DhtStatusResponse>('/api/v1/dht/settings', {
        method: 'PUT',
        body: payload,
      });
      settings = res.settings;
      presets = res.presets;
      stats = res.stats;
      syncForm(res.settings);
      onStats?.(res.stats);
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
    selectedPreset = presetId;
    if (presetId === 'off') {
      enabled = false;
      void saveSettings(false, 'off');
    } else if (presetId === 'custom') {
      enabled = true;
    } else {
      enabled = true;
      void saveSettings(true, presetId);
    }
  }

  function togglePower() {
    if (enabled) {
      void saveSettings(false, 'off');
    } else {
      const target = selectedPreset === 'off' ? 'gentle' : selectedPreset;
      void saveSettings(true, target);
    }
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
      closeStream();
    };
  });

  onDestroy(() => {
    destroyed = true;
    closeStream();
  });
</script>

<div class="dht-page">
  <div class="page-head">
    <div>
      <h1 class="page-title">DHT Control Deck</h1>
      <div class="muted" style="font-size: 12px">
        Live BitTorrent DHT crawler pacing, router conntrack load, and stream output
      </div>
    </div>

    <div class="stream-badge mono">
      <span
        class={[
          'led',
          streamState === 'live' && stats?.running && 'ok',
          streamState === 'live' && !stats?.running && 'active',
          streamState !== 'live' && 'warn',
        ]}
      ></span>
      <span>
        {#if streamState === 'live'}
          telemetry live
        {:else if streamState === 'reconnecting'}
          reconnecting
        {:else}
          connecting
        {/if}
      </span>
    </div>
  </div>

  {#if error}
    <div class="alert alert-error" role="alert">
      <Icon name="alert-triangle" size={16} />
      <span>{error}</span>
    </div>
  {/if}

  {#if loading && !stats}
    <div class="panel muted">Loading DHT telemetry</div>
  {:else}
    <!-- Control Deck -->
    <section class="panel">
      <div class="section-header">
        <h2 class="section-title">
          <Icon name="bolt" size={16} />
          <span>Crawler control</span>
        </h2>

        <div class="power-row">
          <span class="mono muted" style="font-size: 12px">
            {stats?.running ? `active · ${stats.preset}` : 'stopped'}
          </span>
          {#if isAdmin()}
            <button
              type="button"
              class={['btn btn-sm', enabled ? 'btn-danger' : 'btn-primary']}
              disabled={saving}
              onclick={togglePower}
            >
              <span>{enabled ? 'Disable DHT' : 'Enable DHT'}</span>
            </button>
          {:else}
            <span class="tag">Read only</span>
          {/if}
        </div>
      </div>

      <div>
        <div class="preset-grid">
        {#each presets as p (p.id)}
          <button
            type="button"
            class={[
              'preset-card',
              selectedPreset === p.id && (p.id === 'off' ? !enabled : enabled) && 'selected',
              p.id === 'max' && 'max-card',
            ]}
            disabled={!isAdmin() || saving}
            onclick={() => handlePresetClick(p.id)}
          >
            {#if p.id === 'max'}
              <div class="hazard-stripe"></div>
            {/if}
            <div class="preset-body">
              <div class="preset-top">
                <span class="preset-name">{p.label}</span>
                <span
                  class={[
                    'led',
                    selectedPreset === p.id && (p.id === 'off' ? !enabled : enabled) && p.id !== 'off' && p.id !== 'max' && 'ok',
                    selectedPreset === p.id && enabled && p.id === 'max' && 'warn',
                    (!(selectedPreset === p.id && (p.id === 'off' ? !enabled : enabled)) || p.id === 'off') && 'off',
                  ]}
                ></span>
              </div>
              <div class="preset-nums mono">
                {p.max_pps} pps · {p.max_fetches} fetch
              </div>
              <div class="preset-sub mono muted">
                conntrack ~{formatNumber(p.conntrack_steady)} ({formatNumber(p.conntrack_peak)} peak)
              </div>
              <div class="preset-note">{p.note}</div>
            </div>
          </button>
        {/each}

        <button
          type="button"
          class={['preset-card', selectedPreset === 'custom' && enabled && 'selected']}
          disabled={!isAdmin() || saving}
          onclick={() => handlePresetClick('custom')}
        >
          <div class="preset-body">
            <div class="preset-top">
              <span class="preset-name">Custom</span>
              <span class={['led', selectedPreset === 'custom' && enabled ? 'active' : 'off']}></span>
            </div>
            <div class="preset-nums mono">
              {customPps} pps · {customFetches} fetch
            </div>
            <div class="preset-sub mono muted">
              bounds 1–500 pps / 1–128 fetch
            </div>
            <div class="preset-note">Manual packet rate and metadata fetch cap.</div>
          </div>
        </button>
      </div>

      {#if selectedPreset === 'max' && enabled}
        <div class="hazard-box" style="margin-top: var(--sp-3)">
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

      {#if isAdmin() && selectedPreset === 'custom'}
        <form
          class="custom-bar"
          onsubmit={(e) => {
            e.preventDefault();
            void saveSettings(true, 'custom');
          }}
        >
          <div class="field" style="max-width: 160px">
            <label for="dht-pps">Max packets/s (1–500)</label>
            <input
              id="dht-pps"
              class="input input-sm mono"
              type="number"
              min="1"
              max="500"
              bind:value={customPps}
            />
          </div>

          <div class="field" style="max-width: 180px">
            <label for="dht-fetches">Max fetches (1–128)</label>
            <input
              id="dht-fetches"
              class="input input-sm mono"
              type="number"
              min="1"
              max="128"
              bind:value={customFetches}
            />
          </div>

          <button type="submit" class="btn btn-primary btn-sm" disabled={saving} style="align-self: flex-end">
            Apply custom limits
          </button>
        </form>
      {/if}

      {#if settings}
        <div class="muted mono" style="font-size: 11px; margin-top: var(--sp-3)">
          Effective caps: {stats?.max_pps ?? settings.max_pps} pps · {stats?.max_fetches ?? settings.max_fetches} concurrent metadata fetches
        </div>
      {/if}
      </div>
    </section>

    <!-- Router Conntrack Gauge -->
    <section class="panel">
      <div class="section-header">
        <h2 class="section-title">
          <Icon name="server" size={16} />
          <span>Router conntrack telemetry (2m rolling window)</span>
        </h2>
        <span class="mono" style="font-size: 12px; font-weight: 500">
          {formatNumber(stats?.conntrack_estimate_2m ?? 0)} / {formatNumber(gaugeMax)}
        </span>
      </div>

      <div>
      <div class="gauge-wrap">
        <div class="gauge-track" role="meter" aria-valuenow={stats?.conntrack_estimate_2m ?? 0} aria-valuemin={0} aria-valuemax={gaugeMax} aria-label="Estimated 2-minute conntrack entries">
          <div class="gauge-fill gauge-{conntrackLevel}" style="transform: scaleX({conntrackPct / 100})"></div>
          <div class="gauge-marker" style="left: {thresholdPct}%">
            <span class="marker-label mono">4,000 consumer limit</span>
          </div>
        </div>
        <div class="gauge-axis mono muted">
          <span>0</span>
          <span>{formatNumber(Math.round(gaugeMax / 2))}</span>
          <span>{formatNumber(gaugeMax)}</span>
        </div>
      </div>

      <div class="stat-grid" style="margin-top: var(--sp-4)">
        <div class="stat-card">
          <span class="stat-label">Packets/s</span>
          <span class="stat-value">{(stats?.packets_per_sec ?? 0).toFixed(1)}</span>
          <span class="stat-sub">total {formatNumber(stats?.packets_sent_total ?? 0)}</span>
        </div>

        <div class="stat-card">
          <span class="stat-label">Bandwidth out / in</span>
          <span class="stat-value" style="font-size: 15px">
            {formatRate(stats?.bytes_out_per_sec ?? 0)}
          </span>
          <span class="stat-sub">in {formatRate(stats?.bytes_in_per_sec ?? 0)}</span>
        </div>

        <div class="stat-card">
          <span class="stat-label">Known nodes</span>
          <span class="stat-value">{formatNumber(stats?.known_nodes ?? 0)}</span>
          <span class="stat-sub">sampled {formatNumber(stats?.hashes_sampled ?? 0)}</span>
        </div>

        <div class="stat-card">
          <span class="stat-label">
            <span>Fetch queue</span>
            <span
              class={[
                'led',
                stats?.sampling_paused_backpressure && 'warn',
                !stats?.sampling_paused_backpressure && stats?.running && 'ok',
                !stats?.running && 'off',
              ]}
              title={stats?.sampling_paused_backpressure ? 'Backpressure active' : 'Normal'}
            ></span>
          </span>
          <span class="stat-value">{formatNumber(stats?.fetch_queue_len ?? 0)}</span>
          <span class="stat-sub">
            active {stats?.active_fetches ?? 0}{#if stats?.sampling_paused_backpressure} · paused{/if}
          </span>
        </div>

        <div class="stat-card">
          <span class="stat-label">Indexed / Blocked</span>
          <span class="stat-value">{formatNumber(stats?.torrents_indexed ?? 0)}</span>
          <span class="stat-sub">
            blocked {formatNumber(stats?.torrents_blocked ?? 0)} · timeouts {formatNumber(stats?.metadata_timeouts ?? 0)}
          </span>
        </div>
      </div>
      </div>
    </section>

    <!-- Live Stream Table -->
    <section class="panel">
      <div class="section-header">
        <h2 class="section-title">
          <Icon name="layers" size={16} />
          <span>Latest DHT discoveries ({latest.length}/100)</span>
        </h2>
      </div>

      <div class="well">
        <div class="table-scroll">
          <table class="tracker-table">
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
                {#each latest as item (item.id)}
                  <tr>
                    <td class="hide-sm">
                      <span class={['scene-badge', modern && 'modern', `tone-${sceneBadge(item.category_id, item.category).tone}`]}>
                        {modern ? sceneBadge(item.category_id, item.category).short : sceneBadge(item.category_id, item.category).label}
                      </span>
                    </td>
                    <td style="min-width: 220px">
                      <a
                        href={`/torrents/${item.id}`}
                        class="dht-link"
                        onclick={(e) => {
                          e.preventDefault();
                          navigate(`/torrents/${item.id}`);
                        }}
                      >
                        {item.name}
                      </a>
                      <span class="mono muted" style="font-size: 11px; margin-left: 8px">
                        {item.magnet_hash.slice(0, 8)}
                      </span>
                    </td>
                    <td class="right mono" style="font-size: 12px; white-space: nowrap">
                      {formatBytes(item.size_in_bytes)}
                    </td>
                    <td class="right hide-sm">
                      <SwarmBar seeders={item.seeders} leechers={item.leechers} compact />
                    </td>
                    <td class="right mono muted hide-sm">{formatRelativeAge(item.published_at)}</td>
                    <td class="right">
                      <button
                        type="button"
                        class="btn btn-sm btn-icon"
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
    display: flex;
    flex-direction: column;
    gap: var(--sp-4);
  }

  .page-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--sp-3);
    flex-wrap: wrap;
  }

  .stream-badge {
    display: inline-flex;
    align-items: center;
    gap: var(--sp-2);
    height: 28px;
    padding: 0 var(--sp-3);
    background: var(--bg-plate);
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    font-size: 12px;
    color: var(--text-secondary);
  }

  .power-row {
    display: inline-flex;
    align-items: center;
    gap: var(--sp-3);
  }

  .preset-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(185px, 1fr));
    gap: var(--sp-3);
  }

  .preset-card {
    text-align: left;
    padding: 0;
    background: var(--bg-well);
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    overflow: hidden;
    cursor: pointer;
    display: flex;
    flex-direction: column;
    transition: border-color var(--dur-fast) var(--ease),
      background-color var(--dur-fast) var(--ease);
  }

  .preset-card:hover:not(:disabled) {
    border-color: var(--accent-border);
    background: var(--bg-well-hover);
  }

  .preset-card:disabled {
    cursor: not-allowed;
    opacity: 0.72;
  }

  .preset-card.selected {
    border-color: var(--accent);
    background: var(--bg-well-active);
  }

  .preset-card.max-card.selected {
    border-color: rgba(201, 152, 30, 0.85);
  }

  .preset-body {
    padding: var(--sp-3);
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .preset-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sp-2);
  }

  .preset-name {
    font-size: 13px;
    font-weight: 500;
    color: var(--text-primary);
  }

  .preset-nums {
    font-size: 12px;
    color: var(--accent-strong);
  }

  .preset-sub {
    font-size: 11px;
  }

  .preset-note {
    font-size: 11px;
    color: var(--text-secondary);
    margin-top: 2px;
    line-height: 1.35;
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

  .gauge-wrap {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding-top: var(--sp-4);
  }

  .gauge-track {
    position: relative;
    height: 18px;
    background: var(--bg-well);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-sm);
    box-shadow: var(--well-shadow);
  }

  .gauge-fill {
    width: 100%;
    height: 100%;
    transform-origin: left center;
    transition: transform var(--dur-med) var(--ease), background-color var(--dur-med) var(--ease);
    border-radius: 1px;
  }

  .gauge-ok {
    background: var(--accent);
  }

  .gauge-warn {
    background: var(--warn);
  }

  .gauge-danger {
    background: var(--oxide);
  }

  .gauge-marker {
    position: absolute;
    top: -4px;
    bottom: -4px;
    width: 2px;
    background: var(--warn);
  }

  .marker-label {
    position: absolute;
    top: -18px;
    left: 50%;
    transform: translateX(-50%);
    font-size: 10px;
    color: var(--warn);
    white-space: nowrap;
  }

  .gauge-axis {
    display: flex;
    justify-content: space-between;
    font-size: 11px;
  }

  .dht-link {
    color: var(--text-primary);
    font-weight: 500;
    word-break: break-word;
  }

  .dht-link:hover {
    color: var(--accent-strong);
  }
</style>
