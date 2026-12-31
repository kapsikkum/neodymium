<script lang="ts">
  import { onMount } from 'svelte';
  import Icon from '../../components/Icon.svelte';
  import { apiFetch, ApiError } from '../../lib/api';
  import { authState, clearSession } from '../../lib/auth.svelte';
  import { navigate } from '../../lib/router.svelte';
  import { pushToast } from '../../lib/toast.svelte';
  import type { AdminSettingsDto } from '../../lib/types';

  let publicUi = $state(false);
  let requireTorznabKey = $state(true);
  let requireJsonKey = $state(true);
  let globalProxy = $state('');
  let defaultFlaresolverr = $state('');
  let customBannedKeywords = $state('');

  let loading = $state(true);
  let loaded = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);

  let currentPassword = $state('');
  let newPassword = $state('');
  let confirmPassword = $state('');
  let changingPw = $state(false);
  let pwError = $state<string | null>(null);

  async function loadSettings() {
    loading = true;
    error = null;
    try {
      const dto = await apiFetch<AdminSettingsDto>('/api/v1/admin/settings');
      publicUi = dto.public_ui;
      authState.publicUi = dto.public_ui;
      requireTorznabKey = dto.require_torznab_api_key;
      requireJsonKey = dto.require_json_api_key;
      globalProxy = dto.global_proxy;
      defaultFlaresolverr = dto.default_flaresolverr_url;
      customBannedKeywords = dto.custom_banned_keywords;
      loaded = true;
    } catch (err) {
      error = err instanceof ApiError ? err.message : 'Failed to load settings';
    } finally {
      loading = false;
    }
  }

  async function saveSettings(e: SubmitEvent) {
    e.preventDefault();
    saving = true;
    error = null;
    try {
      const dto = await apiFetch<AdminSettingsDto>('/api/v1/admin/settings', {
        method: 'PUT',
        body: {
          public_ui: publicUi,
          require_torznab_api_key: requireTorznabKey,
          require_json_api_key: requireJsonKey,
          global_proxy: globalProxy.trim(),
          default_flaresolverr_url: defaultFlaresolverr.trim(),
          custom_banned_keywords: customBannedKeywords.trim(),
        },
      });
      publicUi = dto.public_ui;
      authState.publicUi = dto.public_ui;
      requireTorznabKey = dto.require_torznab_api_key;
      requireJsonKey = dto.require_json_api_key;
      globalProxy = dto.global_proxy;
      defaultFlaresolverr = dto.default_flaresolverr_url;
      customBannedKeywords = dto.custom_banned_keywords;
      pushToast('Settings saved', 'ok');
    } catch (err) {
      error = err instanceof ApiError ? err.message : 'Failed to save settings';
    } finally {
      saving = false;
    }
  }

  async function changePassword(e: SubmitEvent) {
    e.preventDefault();
    pwError = null;
    if (newPassword.length < 8) {
      pwError = 'New password must be at least 8 characters';
      return;
    }
    if (newPassword !== confirmPassword) {
      pwError = 'New passwords do not match';
      return;
    }
    changingPw = true;
    try {
      await apiFetch<{ ok: boolean }>('/api/v1/admin/password', {
        method: 'POST',
        body: {
          current_password: currentPassword,
          new_password: newPassword,
        },
      });
      currentPassword = '';
      newPassword = '';
      confirmPassword = '';
      clearSession('Password updated. Sign in with your new password.');
      navigate('/login', { replace: true });
    } catch (err) {
      pwError = err instanceof ApiError ? err.message : 'Password change failed';
    } finally {
      changingPw = false;
    }
  }

  onMount(() => {
    void loadSettings();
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
        <Icon name="shield" size={16} />
        <span>Access and network settings</span>
      </h2>
    </div>

    {#if loading}
      <div class="muted">Loading settings</div>
    {:else if !loaded}
      <div class="muted">
        Settings unavailable
        <button type="button" class="btn btn-sm" onclick={() => void loadSettings()}>
          Retry
        </button>
      </div>
    {:else}
      <form class="form-stack" onsubmit={saveSettings}>
        <div class="toggle-group">
          <label class="checkbox-row">
            <input type="checkbox" bind:checked={publicUi} />
            <span>Allow unauthenticated read access to Web UI (<code class="mono">public_ui</code>)</span>
          </label>
          <label class="checkbox-row">
            <input type="checkbox" bind:checked={requireTorznabKey} />
            <span>Require API key for Torznab endpoints (<code class="mono">/api</code>, <code class="mono">/api/torznab</code>)</span>
          </label>
          <label class="checkbox-row">
            <input type="checkbox" bind:checked={requireJsonKey} />
            <span>Require API key for JSON API (<code class="mono">/api/latest</code>, <code class="mono">/api/search/*</code>)</span>
          </label>
        </div>

        <div class="field-grid">
          <div class="field">
            <label for="sec-proxy">Global outbound proxy</label>
            <input
              id="sec-proxy"
              class="input mono"
              type="text"
              placeholder="http://127.0.0.1:8080 or socks5://..."
              bind:value={globalProxy}
            />
          </div>

          <div class="field">
            <label for="sec-fs">Default FlareSolverr URL</label>
            <input
              id="sec-fs"
              class="input mono"
              type="text"
              placeholder="http://127.0.0.1:8191"
              bind:value={defaultFlaresolverr}
            />
          </div>
        </div>

        <div class="field">
          <label for="sec-banned">Custom banned keywords (comma or newline separated)</label>
          <textarea
            id="sec-banned"
            class="textarea mono"
            rows="3"
            bind:value={customBannedKeywords}
          ></textarea>
        </div>

        <div>
          <button type="submit" class="btn btn-primary" disabled={saving}>
            {saving ? 'Saving' : 'Save settings'}
          </button>
        </div>
      </form>
    {/if}
  </section>

  <section class="panel">
    <div class="section-header">
      <h2 class="section-title">
        <Icon name="lock" size={16} />
        <span>Change admin password</span>
      </h2>
    </div>

    <div>
    {#if pwError}
      <div class="alert alert-error" role="alert" style="margin-bottom: var(--sp-3)">
        <Icon name="alert-triangle" size={16} />
        <span>{pwError}</span>
      </div>
    {/if}

    <form class="form-stack" onsubmit={changePassword}>
      <div class="field-grid">
        <div class="field">
          <label for="pw-current">Current password</label>
          <input
            id="pw-current"
            class="input"
            type="password"
            autocomplete="current-password"
            bind:value={currentPassword}
            required
          />
        </div>

        <div class="field">
          <label for="pw-new">New password</label>
          <input
            id="pw-new"
            class="input"
            type="password"
            autocomplete="new-password"
            minlength="8"
            bind:value={newPassword}
            required
          />
        </div>

        <div class="field">
          <label for="pw-confirm">Confirm new password</label>
          <input
            id="pw-confirm"
            class="input"
            type="password"
            autocomplete="new-password"
            minlength="8"
            bind:value={confirmPassword}
            required
          />
        </div>
      </div>

      <div class="muted" style="font-size: 13px; font-weight: 600">
        Changing the password ends the active browser session and redirects to sign in.
      </div>

      <div>
        <button type="submit" class="btn btn-primary" disabled={changingPw}>
          {changingPw ? 'Updating' : 'Update password'}
        </button>
      </div>
    </form>
    </div>
  </section>
</div>

<style>
  .tab-stack {
    display: flex;
    flex-direction: column;
    gap: var(--sp-4);
  }

  .form-stack {
    display: flex;
    flex-direction: column;
    gap: var(--sp-3);
  }

  .toggle-group {
    display: flex;
    flex-direction: column;
    gap: var(--sp-2);
  }

  .toggle-group .checkbox-row {
    align-items: flex-start;
    min-width: 0;
  }

  .toggle-group .checkbox-row input {
    flex-shrink: 0;
  }

  .toggle-group .checkbox-row span {
    min-width: 0;
    overflow-wrap: anywhere;
  }

  .toggle-group .checkbox-row code {
    white-space: normal;
    overflow-wrap: anywhere;
  }

  .field-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(240px, 1fr));
    gap: var(--sp-3);
  }
</style>
