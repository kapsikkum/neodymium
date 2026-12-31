<script lang="ts">
  import { untrack } from 'svelte';
  import CategorySelect from '../components/CategorySelect.svelte';
  import Icon from '../components/Icon.svelte';
  import PixelSkull from '../components/PixelSkull.svelte';
  import SwarmBar from '../components/SwarmBar.svelte';
  import { apiFetch, ApiError } from '../lib/api';
  import { isAdmin } from '../lib/auth.svelte';
  import {
    copyText,
    formatBytes,
    formatNumber,
    formatRelativeAge,
    formatRfc3339,
    PATH_COLLATOR,
    sanitizeExternalUrl,
    sanitizeMagnetUrl,
    sceneBadge,
  } from '../lib/format';
  import { navigate } from '../lib/router.svelte';
  import { isModernTheme, themeState } from '../lib/theme.svelte';
  import { pushToast } from '../lib/toast.svelte';
  import type { MetaResponse, PatchTorrentRequest, TorrentDetailDto } from '../lib/types';

  interface Props {
    id: number;
    meta: MetaResponse | null;
  }

  let { id, meta }: Props = $props();

  let torrent = $state<TorrentDetailDto | null>(null);
  let loading = $state(true);
  let refreshing = $state(false);
  let error = $state<string | null>(null);
  let copiedField = $state<string | null>(null);

  let fileFilter = $state('');
  let fileSort = $state<'path' | 'size'>('path');
  let fileDir = $state<'asc' | 'desc'>('asc');
  let fileRenderLimit = $state(200);

  let editOpen = $state(false);
  let editName = $state('');
  let editCategory = $state('');
  let editDescription = $state('');
  let editSeeders = $state<string | number | null>('');
  let editLeechers = $state<string | number | null>('');
  let savingEdit = $state(false);

  const returnToRaw =
    typeof window !== 'undefined'
      ? (window.history.state as { returnTo?: unknown } | null)?.returnTo
      : null;
  const backTo =
    typeof returnToRaw === 'string' &&
    returnToRaw.startsWith('/') &&
    !returnToRaw.startsWith('//')
      ? returnToRaw
      : '/';
  const backLabel = backTo.startsWith('/fresh') ? 'Back to Fresh' : 'Back to Browse';

  function goBack() {
    if (typeof returnToRaw === 'string' && returnToRaw.startsWith('/')) {
      window.history.back();
    } else {
      navigate(backTo);
    }
  }

  const safeMagnet = $derived(sanitizeMagnetUrl(torrent?.magnet_url));
  const safeCanonical = $derived(sanitizeExternalUrl(torrent?.canonical_url));
  const modern = $derived(isModernTheme(themeState.current));
  const badge = $derived(torrent ? sceneBadge(torrent.category_id, torrent.category) : null);

  const nowSecs = $derived.by(() => {
    void torrent;
    return Math.floor(Date.now() / 1000);
  });

  const filteredFiles = $derived.by(() => {
    if (!torrent) return [];
    const term = fileFilter.trim().toLowerCase();
    const list = term
      ? torrent.files.filter((f) => f.path.toLowerCase().includes(term))
      : [...torrent.files];
    list.sort((a, b) => {
      const cmp =
        fileSort === 'path' ? PATH_COLLATOR.compare(a.path, b.path) : a.size - b.size;
      return fileDir === 'asc' ? cmp : -cmp;
    });
    return list;
  });

  const visibleFiles = $derived(filteredFiles.slice(0, fileRenderLimit));

  const sortedEvents = $derived.by(() => {
    if (!torrent) return [];
    return [...torrent.event_log].sort((a, b) => b.ts - a.ts);
  });

  function syncEditForm(rec: TorrentDetailDto) {
    editName = rec.name;
    editCategory = String(rec.category_id);
    editDescription = rec.description ?? '';
    editSeeders = rec.seeders !== null ? String(rec.seeders) : '';
    editLeechers = rec.leechers !== null ? String(rec.leechers) : '';
  }

  async function loadDetail(torrentId: number, signal: AbortSignal) {
    loading = true;
    error = null;
    try {
      const rec = await apiFetch<TorrentDetailDto>(`/api/v1/torrents/${torrentId}`, { signal });
      if (signal.aborted) return;
      torrent = rec;
      syncEditForm(rec);
    } catch (err) {
      if (signal.aborted) return;
      torrent = null;
      error = err instanceof ApiError ? err.message : 'Failed to load torrent';
    } finally {
      if (!signal.aborted) {
        loading = false;
      }
    }
  }

  async function refreshSwarm() {
    if (!torrent || refreshing) return;
    refreshing = true;
    try {
      const updated = await apiFetch<TorrentDetailDto>(`/api/v1/torrents/${torrent.id}/refresh`, {
        method: 'POST',
      });
      torrent = updated;
      syncEditForm(updated);
      pushToast('Swarm and metadata refreshed', 'ok');
    } catch (err) {
      pushToast(err instanceof ApiError ? err.message : 'Refresh failed', 'error');
    } finally {
      refreshing = false;
    }
  }

  function parseOptionalNonNegInt(raw: string | number | null, label: string): number | undefined {
    const trimmed = String(raw ?? '').trim();
    if (trimmed === '') return undefined;
    if (!/^\d+$/.test(trimmed)) {
      throw new Error(`${label} must be a non-negative integer`);
    }
    const parsed = Number(trimmed);
    if (!Number.isFinite(parsed) || !Number.isSafeInteger(parsed) || parsed < 0) {
      throw new Error(`${label} must be a non-negative integer`);
    }
    return parsed;
  }

  async function saveAdminEdit(e: SubmitEvent) {
    e.preventDefault();
    if (!torrent || savingEdit) return;
    savingEdit = true;
    try {
      const payload: PatchTorrentRequest = {
        name: editName.trim(),
        description: editDescription,
      };
      if (editCategory) payload.category_id = Number.parseInt(editCategory, 10);
      const seeders = parseOptionalNonNegInt(editSeeders, 'Seeders');
      if (seeders !== undefined) payload.seeders = seeders;
      const leechers = parseOptionalNonNegInt(editLeechers, 'Leechers');
      if (leechers !== undefined) payload.leechers = leechers;

      const updated = await apiFetch<TorrentDetailDto>(`/api/v1/torrents/${torrent.id}`, {
        method: 'PATCH',
        body: payload,
      });
      torrent = updated;
      syncEditForm(updated);
      editOpen = false;
      pushToast('Torrent updated', 'ok');
    } catch (err) {
      pushToast(
        err instanceof ApiError ? err.message : err instanceof Error ? err.message : 'Update failed',
        'error',
      );
    } finally {
      savingEdit = false;
    }
  }

  async function copyValue(label: string, val: string) {
    const ok = await copyText(val);
    if (ok) {
      copiedField = label;
      pushToast(`${label} copied`, 'ok');
      window.setTimeout(() => {
        if (copiedField === label) copiedField = null;
      }, 1600);
    }
  }

  function cancelEdit() {
    if (torrent) syncEditForm(torrent);
    editOpen = false;
  }

  function toggleFileSort(col: 'path' | 'size') {
    if (fileSort === col) {
      fileDir = fileDir === 'asc' ? 'desc' : 'asc';
    } else {
      fileSort = col;
      fileDir = col === 'size' ? 'desc' : 'asc';
    }
  }

  $effect(() => {
    void id;
    void fileFilter;
    fileRenderLimit = 200;
  });

  $effect(() => {
    const currentId = id;
    const controller = new AbortController();
    untrack(() => {
      editOpen = false;
      fileFilter = '';
      copiedField = null;
      void loadDetail(currentId, controller.signal);
    });
    return () => {
      controller.abort();
    };
  });
</script>

<div class="detail-page">
  <div class="back-row">
    <button type="button" class="btn btn-sm" onclick={goBack}>
      <Icon name="arrow-left" size={14} />
      <span>{backLabel}</span>
    </button>
    {#if torrent}
      <span class="mono muted" style="font-size: 13px; font-weight: 600">ID #{torrent.id}</span>
    {/if}
  </div>

  {#if loading}
    <div class="panel muted">Loading torrent dossier</div>
  {:else if error}
    <div class="alert alert-error" role="alert">
      <Icon name="alert-triangle" size={16} />
      <span>{error}</span>
    </div>
  {:else if torrent}
    <section class="panel dossier-plate">
      <div class="section-header">
        <h2 class="section-title">
          <Icon name="layers" size={14} />
          <span>RELEASE DOSSIER // ID #{torrent.id}</span>
        </h2>
      </div>
      <div class="dossier-inner">
      {#if torrent.risk}
        <div class="alert alert-warning risk-warning" role="alert">
          <span class="risk-warning-icon" aria-hidden="true"><PixelSkull size={18} /></span>
          <div class="risk-warning-copy">
            <strong class="risk-title">Potential virus</strong>
            <span>This torrent contains files that can hide malware. Check the flagged files before opening anything.</span>
            {#if torrent.risk.reasons.length > 0}
              <ul class="risk-reasons">
                {#each torrent.risk.reasons as reason (reason)}
                  <li>{reason}</li>
                {/each}
              </ul>
            {/if}
            {#if torrent.risk.files.length > 0}
              <div class="risk-files mono">
                {#each torrent.risk.files as flagged (flagged)}
                  <code>{flagged}</code>
                {/each}
              </div>
            {/if}
          </div>
        </div>
      {/if}
      <div class="dossier-head">
        <div class="dossier-title-block">
          <h1 class="dossier-title">{torrent.name}</h1>
          <div class="badges">
            {#if badge}
              <span class={['scene-badge', modern && 'modern', `tone-${badge.tone}`]}>
                {modern ? badge.short : badge.label}
              </span>
            {/if}
            <span class="tag">{torrent.category}</span>
            <span class="tag">{torrent.source}</span>
            {#if torrent.is_dht}
              <span class="tag tag-accent">DHT</span>
            {/if}
          </div>
        </div>

        <div class="dossier-actions">
          <button
            type="button"
            class="btn"
            disabled={refreshing}
            onclick={refreshSwarm}
          >
            <Icon name="refresh" size={14} />
            <span>{refreshing ? 'Refreshing' : 'Refresh Swarm & Metadata'}</span>
          </button>

          {#if safeMagnet}
            <a class="btn" href={safeMagnet}>
              <Icon name="magnet" size={14} />
              <span>Open magnet</span>
            </a>
          {/if}

          {#if safeCanonical}
            <a class="btn" href={safeCanonical} target="_blank" rel="noopener noreferrer">
              <Icon name="external" size={14} />
              <span>Source</span>
            </a>
          {/if}

          {#if isAdmin()}
            <button
              type="button"
              class={['btn', editOpen && 'btn-primary']}
              aria-expanded={editOpen}
              aria-controls={editOpen ? 'admin-edit-form' : undefined}
              onclick={() => (editOpen = !editOpen)}
            >
              <Icon name="edit" size={14} />
              <span>{editOpen ? 'Close editor' : 'Edit metadata'}</span>
            </button>
          {/if}
        </div>
      </div>

      <div class="stat-grid">
        <div class="stat-card">
          <span class="stat-label">Payload size</span>
          <span class="stat-value">{formatBytes(torrent.size_in_bytes)}</span>
          <span class="stat-sub">{formatNumber(torrent.files.length)} files</span>
        </div>

        <div class="stat-card">
          <span class="stat-label">Swarm</span>
          <div
            style="padding-top: 4px"
            role="img"
            aria-label="{torrent.seeders ?? 'unknown'} seeders, {torrent.leechers ?? 'unknown'} leechers"
          >
            <SwarmBar seeders={torrent.seeders} leechers={torrent.leechers} />
          </div>
        </div>

        <div class="stat-card">
          <span class="stat-label">Published</span>
          <span class="stat-value">{formatRelativeAge(torrent.published_at, nowSecs)}</span>
          <span class="stat-sub">{formatRfc3339(torrent.published_at)}</span>
        </div>

        <div class="stat-card">
          <span class="stat-label">Views</span>
          <span class="stat-value">{formatNumber(torrent.view_count)}</span>
          <span class="stat-sub">last {formatRelativeAge(torrent.last_viewed_at, nowSecs)}</span>
        </div>

        <div class="stat-card">
          <span class="stat-label">Last scraped</span>
          <span class="stat-value">{formatRelativeAge(torrent.last_scraped_at, nowSecs)}</span>
          <span class="stat-sub">{formatRfc3339(torrent.last_scraped_at)}</span>
        </div>
      </div>

      <div class="hash-rows">
        <div class="hash-row">
          <span class="hash-label">Info hash</span>
          <code class="mono hash-val">{torrent.magnet_hash}</code>
          <button
            type="button"
            class="btn btn-sm btn-icon"
            title="Copy info hash"
            aria-label="Copy info hash"
            onclick={() => copyValue('Info hash', torrent!.magnet_hash)}
          >
            <Icon name={copiedField === 'Info hash' ? 'check' : 'copy'} size={14} />
          </button>
        </div>

        <div class="hash-row">
          <span class="hash-label">Magnet URI</span>
          <code class="mono hash-val truncate">{torrent.magnet_url}</code>
          <button
            type="button"
            class="btn btn-sm btn-icon"
            title="Copy magnet URI"
            aria-label="Copy magnet URI"
            onclick={() => copyValue('Magnet URI', torrent!.magnet_url)}
          >
            <Icon name={copiedField === 'Magnet URI' ? 'check' : 'copy'} size={14} />
          </button>
        </div>
      </div>

      {#if torrent.description}
        <div class="desc-block">
          <div class="field-label">Description / NFO</div>
          <p class="desc-text mono">{torrent.description}</p>
        </div>
      {/if}
      </div>
    </section>

    {#if isAdmin() && editOpen}
      <section class="panel" aria-label="Admin edit">
        <div class="panel-body">
        <form class="edit-form" id="admin-edit-form" onsubmit={saveAdminEdit}>
            <div class="field">
              <label for="edit-name">Title</label>
              <input id="edit-name" class="input" type="text" bind:value={editName} required />
            </div>

            <div class="edit-grid">
              <div class="field">
                <label for="edit-cat">Category</label>
                <CategorySelect
                  id="edit-cat"
                  categories={meta?.categories ?? []}
                  bind:value={editCategory}
                  includeAll={false}
                />
              </div>

              <div class="field">
                <label for="edit-seeders">Seeders</label>
                <input id="edit-seeders" class="input mono" type="number" min="0" bind:value={editSeeders} />
              </div>

              <div class="field">
                <label for="edit-leechers">Leechers</label>
                <input id="edit-leechers" class="input mono" type="number" min="0" bind:value={editLeechers} />
              </div>
            </div>

            <div class="field">
              <label for="edit-desc">Description</label>
              <textarea id="edit-desc" class="textarea" bind:value={editDescription}></textarea>
            </div>

            <div class="edit-actions">
              <button type="button" class="btn" onclick={cancelEdit}>Cancel</button>
              <button type="submit" class="btn btn-primary" disabled={savingEdit}>
                {savingEdit ? 'Saving' : 'Save changes'}
              </button>
            </div>
          </form>
        </div>
      </section>
    {/if}

    <section class="panel">
      <div class="section-header">
        <h2 class="section-title">
          <Icon name="folder" size={16} />
          <span>File tree ({formatNumber(torrent.files.length)})</span>
        </h2>
        {#if torrent.files.length > 5}
          <input
            class="input input-sm"
            style="max-width: 240px"
            type="search"
            placeholder="Filter file paths"
            aria-label="Filter file paths"
            bind:value={fileFilter}
          />
        {/if}
      </div>

      <div class="well">
        <div class="table-scroll">
          <table class="tracker-table">
            <thead>
              <tr>
                <th>
                  <button
                    type="button"
                    class={['sort-btn', fileSort === 'path' && 'active']}
                    onclick={() => toggleFileSort('path')}
                  >
                    <span>Path</span>
                    {#if fileSort === 'path'}
                      <Icon name={fileDir === 'asc' ? 'chevron-up' : 'chevron-down'} size={12} />
                    {/if}
                  </button>
                </th>
                <th class="right" style="width: 112px">
                  <button
                    type="button"
                    class={['sort-btn', fileSort === 'size' && 'active']}
                    onclick={() => toggleFileSort('size')}
                  >
                    <span>Size</span>
                    {#if fileSort === 'size'}
                      <Icon name={fileDir === 'asc' ? 'chevron-up' : 'chevron-down'} size={12} />
                    {/if}
                  </button>
                </th>
              </tr>
            </thead>
            <tbody>
              {#if filteredFiles.length === 0}
                <tr>
                  <td colspan="2" class="muted" style="padding: var(--sp-4); text-align: center">
                    No file manifest recorded yet
                  </td>
                </tr>
              {:else}
                {#each visibleFiles as f, i (`${f.path}:${f.size}:${i}`)}
                  <tr>
                    <td class="mono file-path">
                      <Icon name="file" size={14} class="file-icon" />
                      <span>{f.path}</span>
                    </td>
                    <td class="right mono">{formatBytes(f.size)}</td>
                  </tr>
                {/each}
              {/if}
            </tbody>
          </table>
        </div>
        {#if filteredFiles.length > fileRenderLimit}
          <div class="file-tree-more">
            <span class="mono muted" style="font-size: 12px">
              Showing {formatNumber(visibleFiles.length)} of {formatNumber(filteredFiles.length)} files
            </span>
            <div class="file-tree-more-actions">
              <button
                type="button"
                class="btn btn-sm"
                onclick={() => (fileRenderLimit += 200)}
              >
                Show {Math.min(200, filteredFiles.length - fileRenderLimit)} more
              </button>
              <button
                type="button"
                class="btn btn-sm"
                onclick={() => (fileRenderLimit = filteredFiles.length)}
              >
                Show all ({formatNumber(filteredFiles.length)})
              </button>
            </div>
          </div>
        {/if}
      </div>
    </section>

    <section class="panel">
      <div class="section-header">
        <h2 class="section-title">
          <Icon name="layers" size={16} />
          <span>Activity log ({sortedEvents.length})</span>
        </h2>
      </div>

      <div class="well">
        <div class="table-scroll">
          <table class="tracker-table">
            <thead>
              <tr>
                <th style="width: 180px">Timestamp</th>
                <th style="width: 120px">Kind</th>
                <th>Detail</th>
              </tr>
            </thead>
            <tbody>
              {#if sortedEvents.length === 0}
                <tr>
                  <td colspan="3" class="muted" style="padding: var(--sp-4); text-align: center">
                    No events logged
                  </td>
                </tr>
              {:else}
                {#each sortedEvents as ev, i (ev.ts + ':' + ev.kind + ':' + i)}
                  <tr>
                    <td class="mono muted" style="font-size: 13px">{formatRfc3339(ev.ts)}</td>
                    <td><span class="tag mono">{ev.kind}</span></td>
                    <td style="font-size: 13px">{ev.detail}</td>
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
  .detail-page {
    display: flex;
    flex-direction: column;
    gap: var(--sp-4);
  }

  .back-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sp-3);
  }

  .dossier-plate {
    display: flex;
    flex-direction: column;
  }

  .dossier-inner {
    display: flex;
    flex-direction: column;
    gap: var(--sp-4);
  }

  .dossier-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--sp-4);
    flex-wrap: wrap;
  }

  .dossier-title-block {
    flex: 1;
    min-width: 240px;
    display: flex;
    flex-direction: column;
    gap: var(--sp-2);
  }

  .dossier-title {
    margin: 0;
    font-size: 18px;
    font-weight: 500;
    word-break: break-word;
  }

  .badges {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sp-2);
  }

  .dossier-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sp-2);
  }

  .risk-warning {
    font-size: 13px;
  }

  .risk-warning-icon {
    color: #e53935;
    flex-shrink: 0;
    padding-top: 1px;
  }

  .risk-warning-copy {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }

  .risk-title {
    font-size: 14px;
    font-weight: 600;
    color: var(--text-primary);
  }

  .risk-reasons {
    margin: 0;
    padding-left: 18px;
    color: var(--text-secondary);
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .risk-files {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 8px;
    min-width: 0;
  }

  .risk-files code {
    font-size: 13px;
    color: var(--text-primary);
    background: var(--bg-well);
    border: 1px solid var(--border-subtle);
    padding: 1px 5px;
    max-width: 100%;
    overflow-wrap: anywhere;
  }

  .hash-rows {
    display: flex;
    flex-direction: column;
    gap: var(--sp-2);
  }

  .hash-row {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    padding: var(--sp-2) var(--sp-3);
    background: var(--bg-well);
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
  }

  .hash-label {
    font-size: 13px;
    font-weight: 600;
    color: var(--text-muted);
    width: 84px;
    flex-shrink: 0;
  }

  .hash-val {
    flex: 1;
    min-width: 0;
    font-size: 12px;
    color: var(--text-primary);
    word-break: break-all;
  }

  .hash-val.truncate {
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .desc-block {
    display: flex;
    flex-direction: column;
    gap: var(--sp-1);
    padding-top: var(--sp-2);
    border-top: 1px solid var(--border-subtle);
  }

  .desc-text {
    margin: 0;
    color: var(--text-secondary);
    white-space: pre-wrap;
    word-break: break-word;
  }

  .edit-form {
    display: flex;
    flex-direction: column;
    gap: var(--sp-3);
  }

  .edit-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
    gap: var(--sp-3);
  }

  .edit-actions {
    display: flex;
    justify-content: flex-end;
    gap: var(--sp-2);
  }

  .file-path {
    font-size: 12px;
    word-break: break-all;
    display: flex;
    align-items: center;
    gap: var(--sp-2);
  }

  .file-path :global(.file-icon) {
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .file-tree-more {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sp-2);
    padding: var(--sp-2) var(--sp-3);
    border-top: 1px solid var(--border-subtle);
    flex-wrap: wrap;
  }

  .file-tree-more-actions {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
  }
</style>
