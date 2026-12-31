<script lang="ts">
  import { onMount } from 'svelte';
  import Icon from '../../components/Icon.svelte';
  import { apiFetch, ApiError } from '../../lib/api';
  import { copyText, formatRelativeAge } from '../../lib/format';
  import { pushToast } from '../../lib/toast.svelte';
  import type { ApiKeyDto, CreateApiKeyResponse } from '../../lib/types';

  let keys = $state<ApiKeyDto[]>([]);
  let loading = $state(true);
  let error = $state<string | null>(null);

  let newName = $state('');
  let scopeTorznab = $state(true);
  let scopeJson = $state(true);
  let scopeAdmin = $state(false);
  let creating = $state(false);

  let revealedKey = $state<string | null>(null);
  let revealedName = $state<string | null>(null);
  let revealedId = $state<number | null>(null);
  let revealedScopes = $state<string[]>([]);
  let copiedField = $state<string | null>(null);
  let revokeConfirmId = $state<number | null>(null);
  let revoking = $state(false);

  const originUrl = $derived(typeof window !== 'undefined' ? window.location.origin : '');
  const revokeTarget = $derived(keys.find((k) => k.id === revokeConfirmId) ?? null);

  async function loadKeys() {
    loading = true;
    error = null;
    try {
      keys = await apiFetch<ApiKeyDto[]>('/api/v1/admin/api-keys');
    } catch (err) {
      error = err instanceof ApiError ? err.message : 'Failed to load API keys';
    } finally {
      loading = false;
    }
  }

  async function createKey(e: SubmitEvent) {
    e.preventDefault();
    const scopes: string[] = [];
    if (scopeTorznab) scopes.push('torznab');
    if (scopeJson) scopes.push('json_read');
    if (scopeAdmin) scopes.push('admin');
    if (scopes.length === 0) {
      error = 'Select at least one scope';
      return;
    }
    const name = newName.trim() || 'API Key';
    creating = true;
    error = null;
    try {
      const res = await apiFetch<CreateApiKeyResponse>('/api/v1/admin/api-keys', {
        method: 'POST',
        body: { name, scopes },
      });
      revealedKey = res.raw_key;
      revealedName = res.record.name;
      revealedId = res.record.id;
      revealedScopes = res.record.scopes;
      newName = '';
      keys = [res.record, ...keys];
      pushToast(`Created API key ${res.record.name}`, 'ok');
    } catch (err) {
      error = err instanceof ApiError ? err.message : 'Failed to create API key';
    } finally {
      creating = false;
    }
  }

  async function revokeKey(id: number) {
    if (revoking) return;
    revoking = true;
    try {
      await apiFetch<{ revoked: boolean }>(`/api/v1/admin/api-keys/${id}`, {
        method: 'DELETE',
      });
      revokeConfirmId = null;
      if (id === revealedId) {
        revealedKey = null;
        revealedName = null;
        revealedId = null;
        revealedScopes = [];
      }
      await loadKeys();
      pushToast('API key revoked', 'ok');
    } catch (err) {
      pushToast(err instanceof ApiError ? err.message : 'Revoke failed', 'error');
    } finally {
      revoking = false;
    }
  }

  async function copy(label: string, val: string) {
    const ok = await copyText(val);
    if (ok) {
      copiedField = label;
      pushToast(`${label} copied`, 'ok');
      window.setTimeout(() => {
        if (copiedField === label) copiedField = null;
      }, 1600);
    }
  }

  onMount(() => {
    void loadKeys();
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
        <span>Prowlarr Generic Torznab</span>
      </h2>
    </div>

    <div class="prowlarr-grid mono">
      <div class="kv-box">
        <span class="kv-label">URL</span>
        <div class="kv-val-row">
          <span class="kv-val">{originUrl}</span>
          <button type="button" class="btn btn-sm btn-icon" onclick={() => copy('URL', originUrl)} title="Copy URL">
            <Icon name={copiedField === 'URL' ? 'check' : 'copy'} size={14} />
          </button>
        </div>
      </div>

      <div class="kv-box">
        <span class="kv-label">API Path</span>
        <div class="kv-val-row">
          <span class="kv-val">/api</span>
          <button type="button" class="btn btn-sm btn-icon" onclick={() => copy('API Path', '/api')} title="Copy API path">
            <Icon name={copiedField === 'API Path' ? 'check' : 'copy'} size={14} />
          </button>
        </div>
      </div>

      <div class="kv-box">
        <span class="kv-label">API Key</span>
        <div class="kv-val-row">
          <span class="kv-val muted">{revealedKey ? (revealedScopes.includes('torznab') ? 'See created key below' : 'Created key lacks torznab scope') : 'Create or use saved torznab key'}</span>
        </div>
      </div>
    </div>
  </section>

  <section class="panel">
    <div class="section-header">
      <h2 class="section-title">
        <Icon name="key" size={16} />
        <span>Create API key</span>
      </h2>
    </div>

    <div>
    <form class="create-form" onsubmit={createKey}>
      <div class="field" style="max-width: 280px">
        <label for="key-name">Label</label>
        <input id="key-name" class="input" type="text" placeholder="e.g. Prowlarr" bind:value={newName} required />
      </div>

      <div class="scope-row">
        <span class="field-label">Scopes</span>
        <label class="checkbox-row">
          <input type="checkbox" bind:checked={scopeTorznab} />
          <span class="mono">torznab</span>
        </label>
        <label class="checkbox-row">
          <input type="checkbox" bind:checked={scopeJson} />
          <span class="mono">json_read</span>
        </label>
        <label class="checkbox-row">
          <input type="checkbox" bind:checked={scopeAdmin} />
          <span class="mono">admin</span>
        </label>
      </div>

      <div>
        <button type="submit" class="btn btn-primary" disabled={creating}>
          <Icon name="plus" size={14} />
          <span>{creating ? 'Creating' : 'Create key'}</span>
        </button>
      </div>
    </form>

    {#if revealedKey}
      <div class="reveal-box">
        <div class="reveal-head">
          <Icon name="check" size={14} />
          <span>Key <strong>{revealedName}</strong> created. Copy it now; it cannot be displayed again.{#if !revealedScopes.includes('torznab')} It has no torznab scope and cannot be used with Prowlarr.{/if}</span>
        </div>
        <div class="reveal-row">
          <code class="mono reveal-code">{revealedKey}</code>
          <button type="button" class="btn btn-sm" onclick={() => copy('API Key', revealedKey!)}>
            <Icon name={copiedField === 'API Key' ? 'check' : 'copy'} size={14} />
            <span>{copiedField === 'API Key' ? 'Copied' : 'Copy'}</span>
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
        <span>Issued keys ({keys.length})</span>
      </h2>
    </div>

    <div>
    <div class="well">
      <div class="table-scroll">
        <table class="tracker-table">
          <thead>
            <tr>
              <th>Label</th>
              <th style="width: 140px">Prefix</th>
              <th>Scopes</th>
              <th class="hide-sm" style="width: 100px">Last used</th>
              <th class="hide-sm" style="width: 100px">Status</th>
              <th class="right" style="width: 90px">Action</th>
            </tr>
          </thead>
          <tbody>
            {#if loading}
              <tr>
                <td colspan="6" class="muted" style="padding: var(--sp-4); text-align: center">
                  Loading keys
                </td>
              </tr>
            {:else if keys.length === 0}
              <tr>
                <td colspan="6" class="muted" style="padding: var(--sp-4); text-align: center">
                  No API keys issued
                </td>
              </tr>
            {:else}
              {#each keys as k (k.id)}
                <tr>
                  <td style="font-weight: 500">{k.name}</td>
                  <td class="mono muted">{k.key_prefix}</td>
                  <td>
                    <div class="scopes-list">
                      {#each k.scopes as sc (sc)}
                        <span class="tag mono">{sc}</span>
                      {/each}
                    </div>
                  </td>
                  <td class="hide-sm mono muted">{formatRelativeAge(k.last_used_at)}</td>
                  <td class="hide-sm">
                    {#if k.revoked_at}
                      <span class="tag tag-oxide">Revoked</span>
                    {:else}
                      <span class="tag tag-ok">Active</span>
                    {/if}
                  </td>
                  <td class="right">
                    {#if !k.revoked_at}
                      <button
                        type="button"
                        class="btn btn-sm btn-danger"
                        disabled={revoking}
                        onclick={() => (revokeConfirmId = k.id)}
                      >
                        Revoke
                      </button>
                    {/if}
                  </td>
                </tr>
              {/each}
            {/if}
          </tbody>
        </table>
      </div>
    </div>

    {#if revokeConfirmId !== null}
      <div class="hazard-box" style="margin-top: var(--sp-3)">
        <div class="hazard-stripe"></div>
        <div class="hazard-box-body" style="justify-content: space-between; align-items: center; flex-wrap: wrap">
          <span>{revokeTarget ? `Revoke API key ${revokeTarget.name} (${revokeTarget.key_prefix})?` : `Revoke API key #${revokeConfirmId}?`} Connected clients using it will receive 401 immediately.</span>
          <div class="btn-row">
            <button type="button" class="btn btn-sm" disabled={revoking} onclick={() => (revokeConfirmId = null)}>Cancel</button>
            <button type="button" class="btn btn-sm btn-danger" disabled={revoking} onclick={() => revokeKey(revokeConfirmId!)}>
              {revoking ? 'Revoking' : 'Confirm revoke'}
            </button>
          </div>
        </div>
      </div>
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

  .prowlarr-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
    gap: var(--sp-3);
  }

  .kv-box {
    background: var(--bg-well);
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    padding: var(--sp-2) var(--sp-3);
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .kv-label {
    font-size: 12px;
    font-weight: 600;
    color: var(--text-muted);
  }

  .kv-val-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sp-2);
  }

  .kv-val {
    font-size: 13px;
    color: var(--text-primary);
    word-break: break-all;
  }

  .create-form {
    display: flex;
    flex-direction: column;
    gap: var(--sp-3);
  }

  .scope-row {
    display: flex;
    align-items: center;
    gap: var(--sp-4);
    flex-wrap: wrap;
  }

  .reveal-box {
    margin-top: var(--sp-3);
    padding: var(--sp-3);
    background: var(--bg-well);
    border: 1px solid var(--accent-border);
    border-radius: var(--radius-sm);
    display: flex;
    flex-direction: column;
    gap: var(--sp-2);
  }

  .reveal-head {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    font-size: 13px;
    font-weight: 600;
    color: var(--ok);
  }

  .reveal-row {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
  }

  .reveal-code {
    flex: 1;
    min-width: 0;
    word-break: break-all;
    font-size: 12px;
  }

  .scopes-list {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }

  .btn-row {
    display: inline-flex;
    align-items: center;
    gap: var(--sp-2);
  }
</style>
