<script lang="ts">
  import { onMount } from 'svelte';
  import Icon from '../../components/Icon.svelte';
  import { apiFetch, ApiError } from '../../lib/api';
  import { formatBytes } from '../../lib/format';
  import { pushToast } from '../../lib/toast.svelte';
  import type { AdminSiteDto, TestSiteResponse } from '../../lib/types';

  interface Props {
    onSourcesChanged?: () => void;
  }

  let { onSourcesChanged }: Props = $props();

  const NEW_SITE_TEMPLATE = `slug: example-source
name: Example Source
enabled: true
base_url: https://example.org
request:
  method: GET
  url: "{{base_url}}/api?q={{query_encoded}}"
response:
  format: json
  items_path: results
fields:
  name:
    path: title
  info_hash:
    path: hash
  size:
    path: size
    transforms:
      - parse_size
  seeders:
    path: seeders
    transforms:
      - parse_int
  leechers:
    path: leechers
    transforms:
      - parse_int
`;

  let sites = $state<AdminSiteDto[]>([]);
  let loading = $state(true);
  let error = $state<string | null>(null);
  let reloading = $state(false);

  let editorOpen = $state(false);
  let editingSlug = $state<string | null>(null);
  let editingBuiltin = $state(false);
  let yamlText = $state('');
  let editorEnabled = $state(true);
  let saving = $state(false);
  let togglingSlug = $state<string | null>(null);
  let deleting = $state(false);
  let deleteConfirmSlug = $state<string | null>(null);

  let testQuery = $state('ubuntu');
  let testing = $state(false);
  let testResult = $state<TestSiteResponse | null>(null);

  async function loadSites() {
    loading = true;
    error = null;
    try {
      sites = await apiFetch<AdminSiteDto[]>('/api/v1/admin/sites');
    } catch (err) {
      error = err instanceof ApiError ? err.message : 'Failed to load site definitions';
    } finally {
      loading = false;
    }
  }

  function openNew() {
    if (saving) return;
    editingSlug = null;
    editingBuiltin = false;
    yamlText = NEW_SITE_TEMPLATE;
    editorEnabled = true;
    testResult = null;
    deleteConfirmSlug = null;
    editorOpen = true;
  }

  function openEdit(site: AdminSiteDto) {
    if (saving) return;
    editingSlug = site.slug;
    editingBuiltin = site.is_builtin;
    yamlText = site.yaml;
    editorEnabled = site.enabled;
    testResult = null;
    deleteConfirmSlug = null;
    editorOpen = true;
  }

  async function toggleEnabled(site: AdminSiteDto) {
    if (togglingSlug !== null || deleting) return;
    togglingSlug = site.slug;
    try {
      const updated = await apiFetch<AdminSiteDto>(
        `/api/v1/admin/sites/${encodeURIComponent(site.slug)}/enabled`,
        {
          method: 'PATCH',
          body: { enabled: !site.enabled },
        },
      );
      sites = sites.map((s) => (s.slug === updated.slug ? updated : s));
      if (editingSlug === updated.slug) {
        editorEnabled = updated.enabled;
      }
      onSourcesChanged?.();
      pushToast(`${updated.name} ${updated.enabled ? 'enabled' : 'disabled'}`, 'ok');
    } catch (err) {
      pushToast(err instanceof ApiError ? err.message : 'Failed to toggle source', 'error');
    } finally {
      togglingSlug = null;
    }
  }

  async function saveSite() {
    saving = true;
    error = null;
    try {
      let saved: AdminSiteDto;
      if (editingSlug) {
        saved = await apiFetch<AdminSiteDto>(
          `/api/v1/admin/sites/${encodeURIComponent(editingSlug)}`,
          {
            method: 'PUT',
            body: { yaml: yamlText, enabled: editorEnabled },
          },
        );
      } else {
        saved = await apiFetch<AdminSiteDto>('/api/v1/admin/sites', {
          method: 'POST',
          body: { yaml: yamlText, enabled: editorEnabled },
        });
      }
      editingSlug = saved.slug;
      editingBuiltin = saved.is_builtin;
      yamlText = saved.yaml;
      await loadSites();
      onSourcesChanged?.();
      pushToast(`Saved ${saved.slug}`, 'ok');
    } catch (err) {
      const msg = err instanceof ApiError ? err.message : 'Save failed';
      error = msg;
      pushToast(msg, 'error');
    } finally {
      saving = false;
    }
  }

  async function runDryTest() {
    testing = true;
    testResult = null;
    error = null;
    try {
      testResult = await apiFetch<TestSiteResponse>('/api/v1/admin/sites/test', {
        method: 'POST',
        body: { yaml: yamlText, query: testQuery.trim() || 'ubuntu' },
      });
    } catch (err) {
      error = err instanceof ApiError ? err.message : 'Dry-run test failed';
    } finally {
      testing = false;
    }
  }

  async function reloadFromDisk() {
    reloading = true;
    try {
      const res = await apiFetch<{ count: number }>('/api/v1/admin/sites/reload', {
        method: 'POST',
      });
      await loadSites();
      onSourcesChanged?.();
      pushToast(`Reloaded ${res.count} site definitions`, 'ok');
    } catch (err) {
      pushToast(err instanceof ApiError ? err.message : 'Reload failed', 'error');
    } finally {
      reloading = false;
    }
  }

  async function deleteSite(slug: string) {
    if (deleting) return;
    deleting = true;
    try {
      await apiFetch<{ ok: boolean }>(`/api/v1/admin/sites/${encodeURIComponent(slug)}`, {
        method: 'DELETE',
      });
      deleteConfirmSlug = null;
      if (editingSlug === slug) {
        editorOpen = false;
        editingSlug = null;
      }
      await loadSites();
      onSourcesChanged?.();
      pushToast(`Removed ${slug}`, 'ok');
    } catch (err) {
      pushToast(err instanceof ApiError ? err.message : 'Delete failed', 'error');
    } finally {
      deleting = false;
    }
  }

  onMount(() => {
    void loadSites();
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
        <Icon name="server" size={16} />
        <span>Site definitions ({sites.length})</span>
      </h2>

      <div class="btn-row">
        <button type="button" class="btn btn-sm" disabled={reloading} onclick={reloadFromDisk}>
          <Icon name="refresh" size={14} />
          <span>{reloading ? 'Reloading' : 'Reload from Disk'}</span>
        </button>
        <button type="button" class="btn btn-primary btn-sm" disabled={saving} onclick={openNew}>
          <Icon name="plus" size={14} />
          <span>New Site</span>
        </button>
      </div>
    </div>

    <div>
    <div class="well">
      <div class="table-scroll">
        <table class="tracker-table">
          <thead>
            <tr>
              <th style="width: 72px">State</th>
              <th>Site</th>
              <th class="hide-sm" style="width: 76px">Format</th>
              <th class="hide-md" style="width: 140px">Origin</th>
              <th class="hide-sm" style="width: 160px">Routing</th>
              <th class="right" style="width: 112px">Actions</th>
            </tr>
          </thead>
          <tbody>
            {#if loading}
              <tr>
                <td colspan="6" class="muted" style="padding: var(--sp-4); text-align: center">
                  Loading sources
                </td>
              </tr>
            {:else if sites.length === 0}
              <tr>
                <td colspan="6" class="muted" style="padding: var(--sp-4); text-align: center">
                  No site definitions configured
                </td>
              </tr>
            {:else}
              {#each sites as site (site.slug)}
                <tr class={[editingSlug === site.slug && editorOpen && 'active-row']}>
                  <td>
                    <button
                      type="button"
                      class={['toggle-chip mono', site.enabled && 'on']}
                      aria-pressed={site.enabled}
                      aria-label={`${site.name}: ${site.enabled ? 'enabled' : 'disabled'}`}
                      disabled={togglingSlug !== null || deleting}
                      onclick={() => toggleEnabled(site)}
                    >
                      <span>{site.enabled ? 'on' : 'off'}</span>
                    </button>
                  </td>
                  <td>
                    <button
                      type="button"
                      class="site-link"
                      aria-label={`Edit ${site.name} YAML`}
                      disabled={saving}
                      onclick={() => openEdit(site)}
                    >
                      <Icon name="edit" size={14} />
                      <span>{site.name}</span>
                    </button>
                    <span class="mono muted" style="font-size: 12px; font-weight: 600; margin-left: 6px">{site.slug}</span>
                  </td>
                  <td class="hide-sm">
                    <span class="tag mono">{site.definition.format}</span>
                  </td>
                  <td class="hide-md">
                    <span class={['tag', !site.is_builtin && 'tag-accent']}>
                      {site.is_builtin ? 'Built-in' : 'Custom'}
                    </span>
                  </td>
                  <td class="hide-sm">
                    <div class="routing-tags">
                      {#if site.definition.network.proxy}
                        <span class="tag mono">proxy</span>
                      {/if}
                      {#if site.definition.network.flaresolverr?.enabled}
                        <span class="tag tag-warn mono">flaresolverr</span>
                      {/if}
                      {#if !site.definition.network.proxy && !site.definition.network.flaresolverr?.enabled}
                        <span class="muted mono" style="font-size: 12px">direct</span>
                      {/if}
                    </div>
                  </td>
                  <td class="right">
                    <div class="btn-row" style="justify-content: flex-end">
                      <button
                        type="button"
                        class="btn btn-sm btn-icon btn-danger"
                        title={site.is_builtin ? 'Reset built-in' : 'Delete site'}
                        disabled={deleting}
                        onclick={() => (deleteConfirmSlug = site.slug)}
                      >
                        <Icon name="trash" size={14} />
                      </button>
                    </div>
                  </td>
                </tr>
              {/each}
            {/if}
          </tbody>
        </table>
      </div>
    </div>

    {#if deleteConfirmSlug}
      <div class="hazard-box" style="margin-top: var(--sp-3)">
        <div class="hazard-stripe"></div>
        <div class="hazard-box-body" style="justify-content: space-between; align-items: center; flex-wrap: wrap">
          <span>
            Confirm removal or reset of <strong class="mono">{deleteConfirmSlug}</strong>.
          </span>
          <div class="btn-row">
            <button type="button" class="btn btn-sm" disabled={deleting} onclick={() => (deleteConfirmSlug = null)}>Cancel</button>
            <button type="button" class="btn btn-sm btn-danger" disabled={deleting} onclick={() => deleteSite(deleteConfirmSlug!)}>
              {sites.find((s) => s.slug === deleteConfirmSlug)?.is_builtin ? 'Reset built-in' : 'Delete site'}
            </button>
          </div>
        </div>
      </div>
    {/if}
    </div>
  </section>

  {#if editorOpen}
    <section class="panel">
      <div class="section-header">
        <h2 class="section-title">
          <Icon name="edit" size={16} />
          <span>
            {editingSlug ? `Edit ${editingSlug}` : 'New site definition'}
            {#if editingBuiltin}
              <span class="tag" style="margin-left: 6px">Built-in</span>
            {/if}
          </span>
        </h2>

        <button type="button" class="btn btn-ghost btn-sm" onclick={() => (editorOpen = false)}>
          <Icon name="x" size={14} />
          <span>Close</span>
        </button>
      </div>

      <div class="editor-grid">
        <div class="field">
          <label for="yaml-editor">YAML definition</label>
          <textarea
            id="yaml-editor"
            class="textarea mono yaml-box"
            spellcheck="false"
            bind:value={yamlText}
          ></textarea>
        </div>

        <div class="editor-footer">
          <label class="checkbox-row">
            <input type="checkbox" bind:checked={editorEnabled} />
            <span>Enabled</span>
          </label>

          <div class="btn-row">
            <button type="button" class="btn btn-primary" disabled={saving} onclick={saveSite}>
              {saving ? 'Saving' : 'Save definition'}
            </button>
          </div>
        </div>

        <div class="test-runner">
          <form
            class="test-bar"
            onsubmit={(e) => {
              e.preventDefault();
              void runDryTest();
            }}
          >
            <input
              class="input input-sm mono"
              style="max-width: 260px"
              type="text"
              placeholder="Dry-run test query"
              aria-label="Dry-run test query"
              bind:value={testQuery}
            />
            <button type="submit" class="btn btn-sm" disabled={testing}>
              <Icon name="bolt" size={14} />
              <span>{testing ? 'Testing' : 'Run Test Query'}</span>
            </button>
          </form>

          {#if testResult}
            <div class="test-output">
              <div class="test-summary mono">
                <span class={testResult.ok ? 'test-ok' : 'test-err'}>{testResult.ok ? 'ok' : 'failed'}</span>
                <span class="muted">·</span>
                <span>{testResult.latency_ms}ms</span>
                <span class="muted">·</span>
                <span>raw {testResult.raw_count}</span>
                <span class="muted">·</span>
                <span>parsed {testResult.parsed_count}</span>
              </div>

              {#if testResult.error}
                <div class="alert alert-error">{testResult.error}</div>
              {/if}

              {#if testResult.warnings.length > 0}
                <div class="warnings mono">
                  {#each testResult.warnings as w, i (i)}
                    <div>Warning: {w}</div>
                  {/each}
                </div>
              {/if}

              {#if testResult.sample.length > 0}
                <div class="well">
                  <div class="table-scroll">
                    <table class="tracker-table">
                      <thead>
                        <tr>
                          <th>Name</th>
                          <th style="width: 100px">Category</th>
                          <th class="right" style="width: 92px">Size</th>
                          <th class="right" style="width: 72px">S / L</th>
                        </tr>
                      </thead>
                      <tbody>
                        {#each testResult.sample as row, i (`${row.magnet_hash}:${row.name}:${i}`)}
                          <tr>
                            <td style="font-size: 13px">{row.name}</td>
                            <td><span class="tag">{row.category}</span></td>
                            <td class="right mono" style="font-size: 13px">{formatBytes(row.size_in_bytes)}</td>
                            <td class="right mono" style="font-size: 13px">
                              {row.seeders ?? '—'}/{row.leechers ?? '—'}
                            </td>
                          </tr>
                        {/each}
                      </tbody>
                    </table>
                  </div>
                </div>
              {/if}
            </div>
          {/if}
        </div>
      </div>
    </section>
  {/if}
</div>

<style>
  .tab-stack {
    display: flex;
    flex-direction: column;
    gap: var(--sp-4);
  }

  .btn-row {
    display: inline-flex;
    align-items: center;
    gap: var(--sp-2);
    flex-wrap: wrap;
  }

  .toggle-chip {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 24px;
    padding: 0 8px;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
    color: var(--text-muted);
  }

  .toggle-chip.on {
    color: var(--text-primary);
    border-color: rgba(84, 168, 117, 0.45);
  }

  .site-link {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    border: 0;
    background: transparent;
    padding: 0;
    color: var(--text-primary);
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
  }

  .site-link:hover {
    color: var(--accent-strong);
    text-decoration: underline;
  }

  .routing-tags {
    display: inline-flex;
    gap: var(--sp-1);
    flex-wrap: wrap;
  }

  .editor-grid {
    display: flex;
    flex-direction: column;
    gap: var(--sp-3);
  }

  .yaml-box {
    min-height: 280px;
    font-size: 13px;
    tab-size: 2;
  }

  .editor-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sp-3);
    flex-wrap: wrap;
  }

  .test-runner {
    display: flex;
    flex-direction: column;
    gap: var(--sp-3);
    padding-top: var(--sp-3);
    border-top: 1px solid var(--border-subtle);
  }

  .test-bar {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    flex-wrap: wrap;
  }

  .test-output {
    display: flex;
    flex-direction: column;
    gap: var(--sp-2);
  }

  .test-summary {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    font-size: 13px;
    font-weight: 600;
    flex-wrap: wrap;
  }

  .test-ok {
    color: var(--ok);
  }

  .test-err {
    color: var(--oxide-strong);
  }

  .warnings {
    padding: var(--sp-2) var(--sp-3);
    border: 1px solid rgba(212, 160, 36, 0.45);
    background: var(--warn-dim);
    border-radius: var(--radius-sm);
    font-size: 12px;
    color: var(--warn);
  }
</style>
