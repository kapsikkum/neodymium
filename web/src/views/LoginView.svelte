<script lang="ts">
  import BrandMark from '../components/BrandMark.svelte';
  import Icon from '../components/Icon.svelte';
  import { apiFetch, ApiError } from '../lib/api';
  import { applySession, consumeNotice } from '../lib/auth.svelte';
  import { navigate } from '../lib/router.svelte';
  import type { LoginResponse } from '../lib/types';

  interface Props {
    onAuthenticated?: () => void;
  }

  let { onAuthenticated }: Props = $props();

  let username = $state('');
  let password = $state('');
  let submitting = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(consumeNotice());
  let retrySeconds = $state(0);

  $effect(() => {
    if (retrySeconds <= 0) return;
    const timer = window.setInterval(() => {
      retrySeconds = Math.max(0, retrySeconds - 1);
    }, 1000);
    return () => window.clearInterval(timer);
  });

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (retrySeconds > 0) return;
    error = null;
    notice = null;
    submitting = true;
    try {
      const resp = await apiFetch<LoginResponse>('/api/v1/auth/login', {
        method: 'POST',
        body: { username: username.trim(), password },
        skipAuthRedirect: true,
      });
      applySession(resp.user, resp.csrf_token);
      password = '';
      onAuthenticated?.();
      navigate('/', { replace: true });
    } catch (err) {
      if (err instanceof ApiError) {
        if (err.status === 429 && err.retryAfter && err.retryAfter > 0) {
          retrySeconds = err.retryAfter;
        }
        error = err.message;
      } else {
        error = 'Sign-in request failed';
      }
    } finally {
      submitting = false;
    }
  }
</script>

<div class="auth-wrap">
  <div class="auth-card panel-chamfer">
    <div class="auth-card-head">
      <BrandMark size={48} />
      <div>
        <div class="display" style="font-size: 17px; font-weight: 700; letter-spacing: 0.03em">NEODYMIUM</div>
        <div style="font-size: 12px; opacity: 0.8">Sign in to indexer console</div>
      </div>
    </div>

    <div class="auth-card-body">
      {#if notice}
        <div class="alert alert-ok" role="status">
          <Icon name="check" size={16} />
          <span>{notice}</span>
        </div>
      {/if}

      {#if error}
        <div class="alert alert-error" role="alert">
          <Icon name="alert-triangle" size={16} />
          <span>
            {error}
            {#if retrySeconds > 0}
              <strong class="mono"> ({retrySeconds}s)</strong>
            {/if}
          </span>
        </div>
      {/if}

      <form class="auth-form" onsubmit={submit}>
        <div class="field">
          <label for="login-username">Username</label>
          <input
            id="login-username"
            class="input"
            type="text"
            autocomplete="username"
            bind:value={username}
            required
          />
        </div>

        <div class="field">
          <label for="login-password">Password</label>
          <input
            id="login-password"
            class="input"
            type="password"
            autocomplete="current-password"
            bind:value={password}
            required
          />
        </div>

        <button type="submit" class="btn btn-primary" disabled={submitting || retrySeconds > 0}>
          <Icon name="lock" size={14} />
          <span>
            {#if retrySeconds > 0}
              Locked ({retrySeconds}s)
            {:else if submitting}
              Signing in
            {:else}
              Sign in
            {/if}
          </span>
        </button>
      </form>
    </div>
  </div>
</div>

<style>
  .auth-form {
    display: flex;
    flex-direction: column;
    gap: var(--sp-3);
  }
</style>
