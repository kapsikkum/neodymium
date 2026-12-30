<script lang="ts">
  import { onMount } from 'svelte';
  import BrandMark from './components/BrandMark.svelte';
  import Icon from './components/Icon.svelte';
  import MagneticBanner from './components/MagneticBanner.svelte';
  import ToastHost from './components/ToastHost.svelte';
  import { apiFetch } from './lib/api';
  import {
    applyAuthStatus,
    authState,
    canReadUi,
    clearSession,
    isAdmin,
  } from './lib/auth.svelte';
  import { formatCompactCount } from './lib/format';
  import { initRouter, navigate, router } from './lib/router.svelte';
  import { isModernTheme, setTheme, THEME_OPTIONS, themeState } from './lib/theme.svelte';
  import { pushToast } from './lib/toast.svelte';
  import type {
    AuthStatusResponse,
    DhtStatsSnapshot,
    DhtStatusResponse,
    MetaResponse,
    ThemeId,
  } from './lib/types';
  import AdminView from './views/AdminView.svelte';
  import DhtView from './views/DhtView.svelte';
  import IndexView from './views/IndexView.svelte';
  import LoginView from './views/LoginView.svelte';
  import SetupView from './views/SetupView.svelte';
  import TorrentDetailView from './views/TorrentDetailView.svelte';

  let meta = $state<MetaResponse | null>(null);
  let dhtStats = $state<DhtStatsSnapshot | null>(null);
  let bootError = $state<string | null>(null);

  const modern = $derived(isModernTheme(themeState.current));
  const enabledSources = $derived(
    meta ? meta.sources.filter((s) => s.enabled && s.slug !== 'dht').length : 0,
  );
  const totalSources = $derived(
    meta ? meta.sources.filter((s) => s.slug !== 'dht').length : 0,
  );
  const isAuthPage = $derived(router.route.name === 'login' || router.route.name === 'setup');
  const showChrome = $derived(!isAuthPage && authState.loaded);

  const currentSearchParams = $derived(new URLSearchParams(router.search));
  const isFreshActive = $derived(
    router.route.name === 'index' && currentSearchParams.get('sort') === 'age',
  );
  const activeCategoryParam = $derived(
    router.route.name === 'index' ? (currentSearchParams.get('category') || '') : '',
  );

  function categoryIcon(id: number): 'film' | 'tv' | 'music' | 'cpu' | 'book' | 'gamepad' | 'layers' {
    if (id === 2000) return 'film';
    if (id === 5000) return 'tv';
    if (id === 3000) return 'music';
    if (id === 4000) return 'cpu';
    if (id === 7000) return 'book';
    if (id === 1000) return 'gamepad';
    return 'layers';
  }

  async function loadMetaAndDht() {
    if (!canReadUi()) return;
    try {
      const [m, d] = await Promise.all([
        apiFetch<MetaResponse>('/api/v1/meta', { skipAuthRedirect: true }),
        apiFetch<DhtStatusResponse>('/api/v1/dht/status', { skipAuthRedirect: true }),
      ]);
      meta = m;
      dhtStats = d.stats;
    } catch {
      // Non-fatal: individual views report errors directly.
    }
  }

  async function refreshMeta() {
    if (!canReadUi()) return;
    try {
      meta = await apiFetch<MetaResponse>('/api/v1/meta', { skipAuthRedirect: true });
    } catch {
      // Keep last known meta snapshot.
    }
  }

  async function bootstrap() {
    bootError = null;
    try {
      const status = await apiFetch<AuthStatusResponse>('/api/v1/auth/status', {
        skipAuthRedirect: true,
      });
      applyAuthStatus(status);

      if (!status.initialized) {
        if (router.route.name !== 'setup') {
          navigate('/setup', { replace: true });
        }
        return;
      }

      if (router.route.name === 'setup') {
        navigate(status.authenticated || status.public_ui ? '/' : '/login', {
          replace: true,
        });
        return;
      }

      if (!status.authenticated && !status.public_ui && router.route.name !== 'login') {
        navigate('/login', { replace: true });
        return;
      }

      if (status.authenticated || status.public_ui) {
        await loadMetaAndDht();
      }
    } catch {
      bootError = 'Unable to reach Neodymium API';
      authState.loaded = true;
    }
  }

  async function handleLogout() {
    try {
      await apiFetch<{ ok: boolean }>('/api/v1/auth/logout', { method: 'POST' });
    } catch {
      // Proceed to clear client state.
    }
    clearSession('Signed out.');
    meta = null;
    navigate(authState.publicUi ? '/' : '/login', { replace: true });
    pushToast('Signed out', 'info');
  }

  function onThemeChange(e: Event) {
    const val = (e.currentTarget as HTMLSelectElement).value as ThemeId;
    setTheme(val);
  }

  function goNav(e: MouseEvent, path: string) {
    e.preventDefault();
    navigate(path);
  }

  onMount(() => {
    const unbind = initRouter();
    void bootstrap();
    return unbind;
  });
</script>

{#snippet mainView()}
  {#if !authState.loaded}
    <div class="panel"><div class="panel-body muted">Initializing console</div></div>
  {:else if bootError}
    <div class="alert alert-error" role="alert">
      <Icon name="alert-triangle" size={16} />
      <span>{bootError}</span>
      <button type="button" class="btn btn-sm" onclick={bootstrap}>Retry</button>
    </div>
  {:else if router.route.name === 'setup'}
    <SetupView onInitialized={() => void loadMetaAndDht()} />
  {:else if router.route.name === 'login'}
    <LoginView onAuthenticated={() => void loadMetaAndDht()} />
  {:else if router.route.name === 'index'}
    <IndexView {meta} {dhtStats} />
  {:else if router.route.name === 'torrent'}
    <TorrentDetailView id={router.route.id} {meta} />
  {:else if router.route.name === 'dht'}
    <DhtView onStats={(s) => (dhtStats = s)} />
  {:else if router.route.name === 'admin'}
    <AdminView tab={router.route.tab} onSourcesChanged={() => void refreshMeta()} />
  {/if}
{/snippet}

{#if isAuthPage}
  <div class="auth-wrap">
    <div class="auth-theme-corner">
      <label class="sr-only" for="auth-theme-select">Theme</label>
      <select
        id="auth-theme-select"
        class={modern ? 'ms-theme-select' : 'retro-theme-select'}
        value={themeState.current}
        onchange={onThemeChange}
        aria-label="Select theme"
      >
        {#each THEME_OPTIONS as opt (opt.id)}
          <option value={opt.id}>{opt.label}</option>
        {/each}
      </select>
    </div>
    {@render mainView()}
  </div>
{:else if modern}
  <!-- Modern High-Density Sidebar Shell (modern-dark + modern-light) -->
  <div class="modern-shell">
    <aside class="modern-sidebar" aria-label="Workspace sidebar">
      <a href="/" class="ms-brand" onclick={(e) => goNav(e, '/')}>
        <BrandMark size={24} />
        <span class="ms-brand-name">Neodymium</span>
        <span class="ms-version">v0.1.0</span>
      </a>

      {#if showChrome}
        <a
          href="/"
          class={['ms-index-btn', (router.route.name === 'index' && !activeCategoryParam) || router.route.name === 'torrent' ? 'active' : '']}
          onclick={(e) => goNav(e, '/')}
        >
          <Icon name="search" size={14} />
          <span>Index</span>
        </a>

        <nav class="ms-section ms-cats-desktop" aria-label="Categories">
          <div class="ms-section-label">Categories</div>
          <a
            href="/"
            class={['ms-item', router.route.name === 'index' && !activeCategoryParam && 'active']}
            onclick={(e) => goNav(e, '/')}
          >
            <Icon name="grid" size={14} />
            <span>All</span>
            <span class="ms-count">{formatCompactCount(meta?.counts.non_dht ?? 0)}</span>
          </a>

          {#if meta}
            {#each meta.categories as cat (cat.id)}
              <a
                href={`/?category=${cat.id}`}
                class={['ms-item', router.route.name === 'index' && activeCategoryParam === String(cat.id) && 'active']}
                onclick={(e) => goNav(e, `/?category=${cat.id}`)}
              >
                <Icon name={categoryIcon(cat.id)} size={14} />
                <span>{cat.name}</span>
                <span class="ms-count">{formatCompactCount(cat.count)}</span>
              </a>
            {/each}
          {/if}
        </nav>

        <div class="ms-divider"></div>

        <nav class="ms-section" aria-label="System">
          <a
            href="/dht"
            class={['ms-item', router.route.name === 'dht' && 'active']}
            onclick={(e) => goNav(e, '/dht')}
          >
            <span
              class={[
                'led',
                dhtStats?.running && !dhtStats.sampling_paused_backpressure && 'ok',
                dhtStats?.running && dhtStats.sampling_paused_backpressure && 'warn',
                !dhtStats?.running && 'off',
              ]}
            ></span>
            <span>DHT Crawler</span>
            <span class={['ms-live-pill', dhtStats?.running ? 'on' : 'off']}>
              {dhtStats?.running ? 'LIVE' : 'OFF'}
            </span>
          </a>

          {#if isAdmin()}
            <div class="ms-divider" style="margin: 6px 4px"></div>
            <div class="ms-section-label">Admin</div>
            <a
              href="/admin/sources"
              class={['ms-item', router.route.name === 'admin' && router.route.tab === 'sources' && 'active']}
              onclick={(e) => goNav(e, '/admin/sources')}
            >
              <Icon name="server" size={14} />
              <span>Sources</span>
            </a>
            <a
              href="/admin/keys"
              class={['ms-item', router.route.name === 'admin' && router.route.tab === 'keys' && 'active']}
              onclick={(e) => goNav(e, '/admin/keys')}
            >
              <Icon name="key" size={14} />
              <span>API Keys</span>
            </a>
            <a
              href="/admin/storage"
              class={['ms-item', router.route.name === 'admin' && router.route.tab === 'storage' && 'active']}
              onclick={(e) => goNav(e, '/admin/storage')}
            >
              <Icon name="hard-drive" size={14} />
              <span>Storage &amp; Backup</span>
            </a>
            <a
              href="/admin/security"
              class={['ms-item', router.route.name === 'admin' && router.route.tab === 'security' && 'active']}
              onclick={(e) => goNav(e, '/admin/security')}
            >
              <Icon name="settings" size={14} />
              <span>Security</span>
            </a>
          {:else}
            <a
              href="/admin/sources"
              class={['ms-item', router.route.name === 'admin' && 'active']}
              onclick={(e) => goNav(e, '/admin/sources')}
            >
              <Icon name="shield" size={14} />
              <span>Admin</span>
            </a>
          {/if}
        </nav>
      {/if}

      <div class="ms-footer">
        <label class="sr-only" for="modern-theme-select">Theme</label>
        <select
          id="modern-theme-select"
          class="ms-theme-select"
          value={themeState.current}
          onchange={onThemeChange}
          aria-label="Select theme"
        >
          {#each THEME_OPTIONS as opt (opt.id)}
            <option value={opt.id}>{opt.label}</option>
          {/each}
        </select>

        {#if showChrome}
          {#if authState.authenticated && authState.user}
            <div class="ms-user-row">
              <span class="ms-user-name">{authState.user.username}</span>
              <button
                type="button"
                class="btn btn-ghost btn-sm"
                title="Sign out"
                onclick={handleLogout}
              >
                <Icon name="logout" size={13} />
                <span>Sign out</span>
              </button>
            </div>
          {:else}
            <button type="button" class="btn btn-sm" onclick={() => navigate('/login')}>
              <Icon name="lock" size={13} />
              <span>Sign in</span>
            </button>
          {/if}
        {/if}
      </div>
    </aside>

    <main class="modern-main">
      {@render mainView()}
    </main>
  </div>
{:else}
  <!-- Retro Underground Scene Tracker Shell (metalheart + aluminum) -->
  <div class="retro-shell">
    <div class="retro-frame">
      <MagneticBanner
        nonDhtCount={meta?.counts.non_dht ?? 0}
        dhtCount={meta?.counts.dht ?? 0}
        knownNodes={dhtStats?.known_nodes ?? 0}
        conntrack={dhtStats?.conntrack_estimate_2m ?? 0}
        {enabledSources}
        {totalSources}
        authenticated={authState.authenticated}
        username={authState.user?.username ?? null}
        onLogout={handleLogout}
      />

      {#if showChrome}
        <nav class="retro-nav" aria-label="Primary navigation">
          <div class="retro-nav-tabs">
            <a
              href="/"
              class={['retro-tab', ((router.route.name === 'index' && !isFreshActive) || router.route.name === 'torrent') && 'active']}
              onclick={(e) => goNav(e, '/')}
            >
              <span class="retro-tab-chev">&raquo;</span>
              <span>BROWSE</span>
            </a>

            <a
              href="/?sort=age&dir=desc"
              class={['retro-tab', isFreshActive && 'active']}
              onclick={(e) => goNav(e, '/?sort=age&dir=desc')}
            >
              <span class="retro-tab-chev">&raquo;</span>
              <span>FRESH</span>
            </a>

            <a
              href="/dht"
              class={['retro-tab', router.route.name === 'dht' && 'active']}
              onclick={(e) => goNav(e, '/dht')}
            >
              <span class="retro-tab-chev">&raquo;</span>
              <span>DHT LIVE</span>
            </a>

            <a
              href="/admin/sources"
              class={['retro-tab', router.route.name === 'admin' && router.route.tab === 'sources' && 'active']}
              onclick={(e) => goNav(e, '/admin/sources')}
            >
              <span class="retro-tab-chev">&raquo;</span>
              <span>SOURCES</span>
            </a>

            <a
              href="/admin/keys"
              class={['retro-tab', router.route.name === 'admin' && router.route.tab === 'keys' && 'active']}
              onclick={(e) => goNav(e, '/admin/keys')}
            >
              <span class="retro-tab-chev">&raquo;</span>
              <span>TORZNAB API</span>
            </a>

            <a
              href="/admin/storage"
              class={['retro-tab', router.route.name === 'admin' && router.route.tab === 'storage' && 'active']}
              onclick={(e) => goNav(e, '/admin/storage')}
            >
              <span class="retro-tab-chev">&raquo;</span>
              <span>BACKUP</span>
            </a>

            <a
              href="/admin/security"
              class={['retro-tab', router.route.name === 'admin' && router.route.tab === 'security' && 'active']}
              onclick={(e) => goNav(e, '/admin/security')}
            >
              <span class="retro-tab-chev">&raquo;</span>
              <span>ADMIN</span>
            </a>
          </div>

          <div class="retro-theme-wrap">
            <label class="sr-only" for="retro-theme-select">Theme</label>
            <select
              id="retro-theme-select"
              class="retro-theme-select"
              value={themeState.current}
              onchange={onThemeChange}
              aria-label="Select theme"
            >
              {#each THEME_OPTIONS as opt (opt.id)}
                <option value={opt.id}>THEME: {opt.label.toUpperCase()}</option>
              {/each}
            </select>
          </div>
        </nav>
      {/if}

      <main class="retro-main">
        {@render mainView()}
      </main>
    </div>
  </div>
{/if}

<ToastHost />
