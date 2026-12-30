<script lang="ts">
  import BrandMark from '../components/BrandMark.svelte';
  import Icon from '../components/Icon.svelte';
  import { apiFetch, ApiError } from '../lib/api';
  import { applySession } from '../lib/auth.svelte';
  import { copyText } from '../lib/format';
  import { navigate } from '../lib/router.svelte';
  import { pushToast } from '../lib/toast.svelte';
  import type { SetupResponse } from '../lib/types';

  interface Props {
    onInitialized?: () => void;
  }

  let { onInitialized }: Props = $props();

  let username = $state('admin');
  let password = $state('');
  let confirmPassword = $state('');
  let submitting = $state(false);
  let error = $state<string | null>(null);
  let initialApiKey = $state<string | null>(null);
  let copiedKey = $state(false);
  let copiedUrl = $state(false);

  const originUrl = $derived(typeof window !== 'undefined' ? window.location.origin : '');

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    error = null;

    const userTrim = username.trim();
    if (!userTrim) {
      error = 'Username is required';
      return;
    }
    if (password.length < 8) {
      error = 'Password must be at least 8 characters';
      return;
    }
    if (password !== confirmPassword) {
      error = 'Passwords do not match';
      return;
    }

    submitting = true;
    try {
      const resp = await apiFetch<SetupResponse>('/api/v1/auth/setup', {
        method: 'POST',
        body: { username: userTrim, password },
        skipAuthRedirect: true,
      });
      applySession(resp.user, resp.csrf_token);
      initialApiKey = resp.initial_api_key;
      password = '';
      confirmPassword = '';
      onInitialized?.();
    } catch (err) {
      if (err instanceof ApiError) {
        error = err.message;
      } else {
        error = 'Setup request failed';
      }
    } finally {
      submitting = false;
    }
  }

  async function copyApiKey() {
    if (!initialApiKey) return;
    const ok = await copyText(initialApiKey);
    if (ok) {
      copiedKey = true;
      pushToast('API key copied', 'ok');
      window.setTimeout(() => (copiedKey = false), 1800);
    }
  }

  async function copyOrigin() {
    const ok = await copyText(originUrl);
    if (ok) {
      copiedUrl = true;
      pushToast('Instance URL copied', 'ok');
      window.setTimeout(() => (copiedUrl = false), 1800);
    }
  }
</script>

<div class="auth-wrap">
  <div class="auth-card panel-chamfer">
    <div class="auth-card-head">
      <BrandMark size={48} />
      <div>
        <div class="display" style="font-size: 17px; font-weight: 700; letter-spacing: 0.03em">INITIAL SETUP</div>
        <div style="font-size: 12px; opacity: 0.8">Create the first administrator account</div>
      </div>
    </div>

    <div class="auth-card-body">
      {#if initialApiKey}
        <div class="alert alert-ok">
          <Icon name="check" size={16} />
          <span>Administrator account created. Save the Prowlarr API key below now; it is only shown once.</span>
        </div>

        <div class="field">
          <span class="field-label">Initial Prowlarr API key</span>
          <div class="key-box">
            <code class="mono key-text">{initialApiKey}</code>
            <button type="button" class="btn btn-sm" onclick={copyApiKey}>
              <Icon name={copiedKey ? 'check' : 'copy'} size={14} />
              <span>{copiedKey ? 'Copied' : 'Copy'}</span>
            </button>
          </div>
        </div>

        <div class="prowlarr-box">
          <div class="prowlarr-title">Prowlarr Generic Torznab configuration</div>
          <dl class="kv-list mono">
            <div>
              <dt>URL</dt>
              <dd class="url-row">
                <span>{originUrl}</span>
                <button type="button" class="btn btn-ghost btn-sm btn-icon" title="Copy URL" onclick={copyOrigin}>
                  <Icon name={copiedUrl ? 'check' : 'copy'} size={14} />
                </button>
              </dd>
            </div>
            <div>
              <dt>API Path</dt>
              <dd>/api</dd>
            </div>
            <div>
              <dt>API Key</dt>
              <dd class="muted">Use key shown above</dd>
            </div>
          </dl>
        </div>

        <button type="button" class="btn btn-primary" onclick={() => navigate('/')}>
          <span>Continue to Index</span>
          <Icon name="chevron-right" size={14} />
        </button>
      {:else}
        {#if error}
          <div class="alert alert-error" role="alert">
            <Icon name="alert-triangle" size={16} />
            <span>{error}</span>
          </div>
        {/if}

        <form class="auth-form" onsubmit={submit}>
          <div class="field">
            <label for="setup-username">Username</label>
            <input
              id="setup-username"
              class="input"
              type="text"
              autocomplete="username"
              bind:value={username}
              required
            />
          </div>

          <div class="field">
            <label for="setup-password">Password</label>
            <input
              id="setup-password"
              class="input"
              type="password"
              autocomplete="new-password"
              bind:value={password}
              minlength="8"
              required
            />
          </div>

          <div class="field">
            <label for="setup-confirm">Confirm password</label>
            <input
              id="setup-confirm"
              class="input"
              type="password"
              autocomplete="new-password"
              bind:value={confirmPassword}
              minlength="8"
              required
            />
          </div>

          <button type="submit" class="btn btn-primary" disabled={submitting}>
            <Icon name="shield" size={14} />
            <span>{submitting ? 'Creating account' : 'Create administrator'}</span>
          </button>
        </form>
      {/if}
    </div>
  </div>
</div>

<style>
  .auth-form {
    display: flex;
    flex-direction: column;
    gap: var(--sp-3);
  }

  .key-box {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    padding: var(--sp-2) var(--sp-3);
    background: var(--bg-input);
    border: 1px solid var(--accent-border);
    border-radius: var(--radius-sm);
  }

  .key-text {
    flex: 1;
    min-width: 0;
    word-break: break-all;
    font-size: 12px;
    color: var(--text-primary);
  }

  .prowlarr-box {
    background: var(--bg-well);
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    padding: var(--sp-3);
    display: flex;
    flex-direction: column;
    gap: var(--sp-2);
  }

  .prowlarr-title {
    font-size: 12px;
    font-weight: 500;
    color: var(--text-secondary);
  }

  .kv-list {
    margin: 0;
    display: flex;
    flex-direction: column;
    gap: var(--sp-1);
    font-size: 12px;
  }

  .kv-list > div {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sp-2);
  }

  .kv-list dt {
    color: var(--text-muted);
  }

  .kv-list dd {
    margin: 0;
    color: var(--text-primary);
    word-break: break-all;
  }

  .url-row {
    display: inline-flex;
    align-items: center;
    gap: var(--sp-1);
  }
</style>
