<script lang="ts">
  import { onMount } from 'svelte';
  import Icon from '../../components/Icon.svelte';
  import { apiDownloadBlob, apiFetch, ApiError } from '../../lib/api';
  import { applyAuthStatus, authState, clearSession } from '../../lib/auth.svelte';
  import { formatBytes, formatNumber } from '../../lib/format';
  import { navigate } from '../../lib/router.svelte';
  import { pushToast } from '../../lib/toast.svelte';
  import type { AdminStorageResponse, AuthStatusResponse, RestoreStats } from '../../lib/types';

  interface Props {
    onSourcesChanged?: () => void;
  }

  let { onSourcesChanged }: Props = $props();

  let storage = $state<AdminStorageResponse | null>(null);
  let loading = $state(true);
  let error = $state<string | null>(null);
  let downloading = $state<'full' | 'config' | null>(null);
  let reindexing = $state(false);
  let reindexResult = $state<number | null>(null);

  let selectedFile = $state<File | null>(null);
  let confirmRestore = $state(false);
  let restoring = $state(false);
  let restoreResult = $state<RestoreStats | null>(null);
  let fileInputEl = $state<HTMLInputElement | null>(null);

  async function loadStorage() {
    loading = true;
    error = null;
    try {
      storage = await apiFetch<AdminStorageResponse>('/api/v1/admin/storage');
    } catch (err) {
      error = err instanceof ApiError ? err.message : 'Failed to load storage telemetry';
    } finally {
      loading = false;
    }
  }

  async function downloadBackup(mode: 'full' | 'config') {
    downloading = mode;
    error = null;
    try {
      await apiDownloadBlob(
        `/api/v1/admin/backup?mode=${mode}`,
        `neodymium-${mode}.ndbak.gz`,
      );
      pushToast(`Downloaded ${mode} backup`, 'ok');
    } catch (err) {
      error = err instanceof ApiError ? err.message : 'Backup download failed';
    } finally {
      downloading = null;
    }
  }

  function onFileSelected(e: Event) {
    const input = e.currentTarget as HTMLInputElement;
    const file = input.files?.[0] ?? null;
    selectedFile = file;
    confirmRestore = false;
    restoreResult = null;
  }

  async function runRestore() {
    if (!selectedFile || restoring) return;
    restoring = true;
    error = null;
    restoreResult = null;
    try {
      const stats = await apiFetch<RestoreStats>('/api/v1/admin/restore', {
        method: 'POST',
        rawBody: selectedFile,
        headers: { 'Content-Type': 'application/gzip' },
      });
      restoreResult = stats;
      confirmRestore = false;
      selectedFile = null;
      if (fileInputEl) fileInputEl.value = '';
      if (stats.users > 0) {
        try {
          const status = await apiFetch<AuthStatusResponse>('/api/v1/auth/status', {
            skipAuthRedirect: true,
          });
          applyAuthStatus(status);
        } catch {
          // Keep existing auth state if status check fails.
        }
        if (authState.publicUi) {
          clearSession();
          navigate('/', { replace: true });
          onSourcesChanged?.();
          pushToast('Backup restored (including users). Sign in again for admin access.', 'ok');
        } else {
          clearSession('Backup restored (including users). Sign in again.');
          navigate(authState.initialized ? '/login' : '/setup', { replace: true });
        }
        return;
      }
      await loadStorage();
      onSourcesChanged?.();
      pushToast('Backup restored', 'ok');
    } catch (err) {
      error = err instanceof ApiError ? err.message : 'Restore failed';
    } finally {
      restoring = false;
    }
  }

  async function runReindex() {
    if (reindexing) return;
    reindexing = true;
    error = null;
    reindexResult = null;
    try {
      const res = await apiFetch<{ reindexed: number }>('/api/v1/admin/reindex', {
        method: 'POST',
      });
      reindexResult = res.reindexed;
      await loadStorage();
      pushToast(`Reindexed ${formatNumber(res.reindexed)} documents`, 'ok');
    } catch (err) {
      error = err instanceof ApiError ? err.message : 'Reindex failed';
    } finally {
      reindexing = false;
    }
  }

  onMount(() => {
    void loadStorage();
  });
</script>

<div class="tab-stack">
  {#if error}
    <div class="alert alert-error" role="alert">
      <Icon name="alert-triangle" size={16} />
      <span>{error}</span>
    </div>
  {/if}

  <section class="panel">
    <div class="section-header">
      <h2 class="section-title">
        <Icon name="hard-drive" size={16} />
        <span>Storage paths and disk usage</span>
      </h2>
      <button type="button" class="btn btn-sm" disabled={loading} onclick={loadStorage}>
        <Icon name="refresh" size={14} />
        <span>Refresh</span>
      </button>
    </div>

    {#if storage}
      <div>
      <div class="stat-grid" style="margin-bottom: var(--sp-3)">
        <div class="stat-card">
          <span class="stat-label">Total disk</span>
          <span class="stat-value">{formatBytes(storage.usage.total_bytes)}</span>
        </div>
        <div class="stat-card">
          <span class="stat-label">Non-DHT torrents</span>
          <span class="stat-value">{formatNumber(storage.counts.non_dht)}</span>
        </div>
        <div class="stat-card">
          <span class="stat-label">DHT torrents</span>
          <span class="stat-value">{formatNumber(storage.counts.dht)}</span>
        </div>
        <div class="stat-card">
          <span class="stat-label">Tantivy documents</span>
          <span class="stat-value">{formatNumber(storage.tantivy_docs)}</span>
        </div>
      </div>

      <div class="well">
        <div class="table-scroll">
          <table class="tracker-table">
            <thead>
              <tr>
                <th style="width: 140px">Directory</th>
                <th>Resolved path</th>
                <th class="right" style="width: 112px">Usage</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td class="mono">DB_DIR</td>
                <td class="mono muted path-cell">{storage.db_dir}</td>
                <td class="right mono">{formatBytes(storage.usage.db_bytes)}</td>
              </tr>
              <tr>
                <td class="mono">INDEX_DIR</td>
                <td class="mono muted path-cell">{storage.index_dir}</td>
                <td class="right mono">{formatBytes(storage.usage.index_bytes)}</td>
              </tr>
              <tr>
                <td class="mono">SITES_DIR</td>
                <td class="mono muted path-cell">{storage.sites_dir}</td>
                <td class="right mono">{formatBytes(storage.usage.sites_bytes)}</td>
              </tr>
              <tr>
                <td class="mono">BACKUP_DIR</td>
                <td class="mono muted path-cell">{storage.backup_dir}</td>
                <td class="right mono">{formatBytes(storage.usage.backup_bytes)}</td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>
      </div>
    {:else if loading}
      <div class="muted">Loading storage report</div>
    {/if}
  </section>

  <section class="panel">
    <div class="section-header">
      <h2 class="section-title">
        <Icon name="download" size={16} />
        <span>Backup and restore</span>
      </h2>
    </div>

    <div>
    <div class="backup-actions">
      <button
        type="button"
        class="btn btn-primary"
        disabled={downloading !== null}
        onclick={() => downloadBackup('full')}
      >
        <Icon name="download" size={14} />
        <span>{downloading === 'full' ? 'Preparing' : 'Download Full Backup (.ndbak.gz)'}</span>
      </button>

      <button
        type="button"
        class="btn"
        disabled={downloading !== null}
        onclick={() => downloadBackup('config')}
      >
        <Icon name="download" size={14} />
        <span>{downloading === 'config' ? 'Preparing' : 'Download Config-Only Backup'}</span>
      </button>
    </div>

    <div class="restore-section">
      <div class="field">
        <label for="restore-file">Upload &amp; Restore <code class="mono">.ndbak.gz</code></label>
        <div class="restore-row">
          <input
            bind:this={fileInputEl}
            id="restore-file"
            class="file-input"
            type="file"
            accept=".gz,.ndbak.gz,application/gzip"
            onchange={onFileSelected}
          />
          {#if selectedFile && !confirmRestore}
            <button type="button" class="btn btn-danger btn-sm" onclick={() => (confirmRestore = true)}>
              <Icon name="upload" size={14} />
              <span>Restore backup</span>
            </button>
          {/if}
        </div>
      </div>

      {#if confirmRestore && selectedFile}
        <div class="hazard-box">
          <div class="hazard-stripe"></div>
          <div class="hazard-box-body" style="justify-content: space-between; align-items: center; flex-wrap: wrap">
            <span>
              Restore <strong class="mono">{selectedFile.name}</strong> ({formatBytes(selectedFile.size)}).
              Existing matching records will be overwritten.
            </span>
            <div class="btn-row">
              <button type="button" class="btn btn-sm" disabled={restoring} onclick={() => (confirmRestore = false)}>
                Cancel
              </button>
              <button type="button" class="btn btn-sm btn-danger" disabled={restoring} onclick={runRestore}>
                {restoring ? 'Restoring' : 'Confirm restore'}
              </button>
            </div>
          </div>
        </div>
      {/if}

      {#if restoreResult}
        <div class="alert alert-ok mono" style="flex-wrap: wrap">
          <Icon name="check" size={16} />
          <span>
            Restored ({restoreResult.mode ?? 'unknown'}):
            settings {restoreResult.app_settings},
            sources {restoreResult.sources},
            users {restoreResult.users},
            keys {restoreResult.api_keys},
            dht_nodes {restoreResult.dht_nodes},
            torrents {formatNumber(restoreResult.torrents)},
            reindexed {formatNumber(restoreResult.reindexed)}
          </span>
        </div>
      {/if}
    </div>
    </div>
  </section>

  <section class="panel">
    <div class="section-header">
      <h2 class="section-title">
        <Icon name="refresh" size={16} />
        <span>Search index maintenance</span>
      </h2>
    </div>

    <div class="btn-row">
      <button type="button" class="btn" disabled={reindexing} onclick={runReindex}>
        <Icon name="refresh" size={14} />
        <span>{reindexing ? 'Rebuilding' : 'Rebuild Tantivy Index'}</span>
      </button>
      {#if reindexResult !== null}
        <span class="mono muted" style="font-size: 13px; font-weight: 600">
          Reindexed {formatNumber(reindexResult)} documents
        </span>
      {/if}
    </div>
  </section>
</div>

<style>
  .tab-stack {
    display: flex;
    flex-direction: column;
    gap: var(--sp-4);
  }

  .path-cell {
    font-size: 12px;
    word-break: break-all;
  }

  .backup-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sp-2);
    padding-bottom: var(--sp-4);
    border-bottom: 1px solid var(--border-subtle);
  }

  .restore-section {
    padding-top: var(--sp-4);
    display: flex;
    flex-direction: column;
    gap: var(--sp-3);
  }

  .restore-row {
    display: flex;
    align-items: center;
    gap: var(--sp-3);
    flex-wrap: wrap;
  }

  .file-input {
    font-size: 13px;
    color: var(--text-secondary);
  }

  .btn-row {
    display: inline-flex;
    align-items: center;
    gap: var(--sp-2);
    flex-wrap: wrap;
  }
</style>
