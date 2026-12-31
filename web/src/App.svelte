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
    MetaResponse,
    ThemeId,
  } from './lib/types';
  import type AdminViewType from './views/AdminView.svelte';
  import type DhtViewType from './views/DhtView.svelte';
  import IndexView from './views/IndexView.svelte';
  import type LoginViewType from './views/LoginView.svelte';
  import type SetupViewType from './views/SetupView.svelte';
  import type TorrentDetailViewType from './views/TorrentDetailView.svelte';

  type LazyRouteKey = 'setup' | 'login' | 'torrent' | 'dht' | 'admin';

  interface LazyViews {
    setup?: typeof SetupViewType;
    login?: typeof LoginViewType;
    torrent?: typeof TorrentDetailViewType;
    dht?: typeof DhtViewType;
    admin?: typeof AdminViewType;
  }

  type DhtBannerStats = Pick<DhtStatsSnapshot, 'known_nodes' | 'conntrack_estimate_2m' | 'running'> & {
    enabled?: boolean;
  };

  let meta = $state<MetaResponse | null>(null);
  let dhtStats = $state<DhtBannerStats | null>(null);
  let bootError = $state<string | null>(null);
  let indexView = $state<ReturnType<typeof IndexView>>();
  let metaRequest: { controller: AbortController; background: boolean } | null = null;
  let lastMetaRead = 0;
  const refreshInterval = 60_000;
  const minRefreshGap = 10_000;

  const loadedViews = $state<LazyViews>({});
  const viewErrors = $state<Partial<Record<LazyRouteKey, string>>>({});
  const pendingViews = new Set<LazyRouteKey>();

  const viewLoaders: Record<LazyRouteKey, () => Promise<{ default: LazyViews[LazyRouteKey] }>> = {
    setup: () => import('./views/SetupView.svelte'),
    login: () => import('./views/LoginView.svelte'),
    torrent: () => import('./views/TorrentDetailView.svelte'),
    dht: () => import('./views/DhtView.svelte'),
    admin: () => import('./views/AdminView.svelte'),
  };

  function ensureView(key: LazyRouteKey) {
    if (loadedViews[key] || pendingViews.has(key)) return;
    pendingViews.add(key);
    viewErrors[key] = undefined;
    viewLoaders[key]()
      .then((mod) => {
        (loadedViews as Record<LazyRouteKey, unknown>)[key] = mod.default;
      })
      .catch(() => {
        viewErrors[key] = 'Failed to load view';
      })
      .finally(() => {
        pendingViews.delete(key);
      });
  }

  $effect(() => {
    const name = router.route.name;
    if (name === 'setup' || name === 'login' || name === 'torrent' || name === 'dht' || name === 'admin') {
      ensureView(name);
    }
  });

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
    router.route.name === 'fresh' ||
      (router.route.name === 'torrent' && window.history.state?.returnTo?.startsWith('/fresh')),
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
    await refreshMeta();
  }

  function cancelMetaRefresh() {
    metaRequest?.controller.abort();
    metaRequest = null;
  }

  async function refreshMeta(background = false) {
    if (!canReadUi() || (background && metaRequest)) return;
    cancelMetaRefresh();
    const controller = new AbortController();
    metaRequest = { controller, background };
    lastMetaRead = Date.now();
    try {
      const next = await apiFetch<MetaResponse>('/api/v1/meta?include_dht=true', {
        signal: controller.signal,
        skipAuthRedirect: true,
      });
      if (!controller.signal.aborted && (!background || !document.hidden)) {
        meta = next;
        if (next.dht) {
          dhtStats = {
            ...dhtStats,
            enabled: next.dht.enabled,
            running: next.dht.running,
            known_nodes: next.dht.known_nodes,
            conntrack_estimate_2m: next.dht.conntrack_estimate_2m,
          };
        }
      }
    } catch {
      // Keep last known meta snapshot.
    } finally {
      if (metaRequest?.controller === controller) metaRequest = null;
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
      await apiFetch<{ ok: boolean }>('/api/v1/auth/logout', {
        method: 'POST',
        skipAuthRedirect: true,
      });
    } catch {
      // Proceed to clear client state.
    }
    const isPublic = authState.publicUi;
    clearSession(isPublic ? undefined : 'Signed out.');
    cancelMetaRefresh();
    if (isPublic) {
      navigate('/', { replace: true });
      await loadMetaAndDht();
    } else {
      meta = null;
      navigate('/login', { replace: true });
    }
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
    let timer: number | undefined;

    function refreshVisible() {
      if (document.hidden || !indexView || !canReadUi()) return;
      indexView.refreshLocal(minRefreshGap);
      if (Date.now() - lastMetaRead >= minRefreshGap) void refreshMeta(true);
    }

    function pauseRefresh() {
      if (timer !== undefined) window.clearInterval(timer);
      timer = undefined;
      if (metaRequest?.background) cancelMetaRefresh();
      indexView?.cancelLocalRefresh();
    }

    function onVisibilityChange() {
      if (document.hidden) {
        pauseRefresh();
      } else if (timer === undefined) {
        refreshVisible();
        timer = window.setInterval(refreshVisible, refreshInterval);
      }
    }

    document.addEventListener('visibilitychange', onVisibilityChange);
    onVisibilityChange();
    void bootstrap();
    return () => {
      document.removeEventListener('visibilitychange', onVisibilityChange);
      pauseRefresh();
      cancelMetaRefresh();
      unbind();
    };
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
    {#if loadedViews.setup}
      <loadedViews.setup onInitialized={() => void loadMetaAndDht()} />
    {:else if viewErrors.setup}
      <div class="alert alert-error" role="alert">
        <Icon name="alert-triangle" size={16} />
        <span>{viewErrors.setup}</span>
        <button type="button" class="btn btn-sm" onclick={() => ensureView('setup')}>Retry</button>
      </div>
    {:else}
      <div class="panel"><div class="panel-body muted">Loading view...</div></div>
    {/if}
  {:else if router.route.name === 'login'}
    {#if loadedViews.login}
      <loadedViews.login onAuthenticated={() => void loadMetaAndDht()} />
    {:else if viewErrors.login}
      <div class="alert alert-error" role="alert">
        <Icon name="alert-triangle" size={16} />
        <span>{viewErrors.login}</span>
        <button type="button" class="btn btn-sm" onclick={() => ensureView('login')}>Retry</button>
      </div>
    {:else}
      <div class="panel"><div class="panel-body muted">Loading view...</div></div>
    {/if}
  {:else if router.route.name === 'index' || router.route.name === 'fresh'}
    {#key router.route.name}
      <IndexView bind:this={indexView} {meta} mode={router.route.name === 'fresh' ? 'fresh' : 'browse'} />
    {/key}
  {:else if router.route.name === 'torrent'}
    {#if loadedViews.torrent}
      <loadedViews.torrent id={router.route.id} {meta} />
    {:else if viewErrors.torrent}
      <div class="alert alert-error" role="alert">
        <Icon name="alert-triangle" size={16} />
        <span>{viewErrors.torrent}</span>
        <button type="button" class="btn btn-sm" onclick={() => ensureView('torrent')}>Retry</button>
      </div>
    {:else}
      <div class="panel"><div class="panel-body muted">Loading torrent dossier...</div></div>
    {/if}
  {:else if router.route.name === 'dht'}
    {#if loadedViews.dht}
      <loadedViews.dht onStats={(s) => (dhtStats = s)} />
    {:else if viewErrors.dht}
      <div class="alert alert-error" role="alert">
        <Icon name="alert-triangle" size={16} />
        <span>{viewErrors.dht}</span>
        <button type="button" class="btn btn-sm" onclick={() => ensureView('dht')}>Retry</button>
      </div>
    {:else}
      <div class="panel"><div class="panel-body muted">Loading DHT telemetry...</div></div>
    {/if}
  {:else if router.route.name === 'admin'}
    {#if loadedViews.admin}
      <loadedViews.admin tab={router.route.tab} onSourcesChanged={() => void refreshMeta()} />
    {:else if viewErrors.admin}
      <div class="alert alert-error" role="alert">
        <Icon name="alert-triangle" size={16} />
        <span>{viewErrors.admin}</span>
        <button type="button" class="btn btn-sm" onclick={() => ensureView('admin')}>Retry</button>
      </div>
    {:else}
      <div class="panel"><div class="panel-body muted">Loading admin console...</div></div>
    {/if}
  {/if}
{/snippet}

<!-- Keep the filter in the render tree even when switching pages or themes. -->
<svg class="retro-text-filter" width="0" height="0" aria-hidden="true">
  <defs>
    <filter id="retro-crisp-text" color-interpolation-filters="sRGB">
      <feComponentTransfer>
        <feFuncA type="discrete" tableValues="0 0 1 1 1" />
      </feComponentTransfer>
    </filter>
  </defs>
</svg>

{#if isAuthPage}
  <div class="auth-theme-corner">
    <select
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
          class={['ms-index-btn', !isFreshActive && ((router.route.name === 'index' && !activeCategoryParam) || router.route.name === 'torrent') && 'active']}
          onclick={(e) => goNav(e, '/')}
        >
          <Icon name="search" size={14} />
          <span>Browse</span>
          <span class="ms-count">{formatCompactCount(meta?.counts.total ?? 0)}</span>
        </a>

        <a
          href="/fresh"
          class={['ms-index-btn', isFreshActive && 'active']}
          onclick={(e) => goNav(e, '/fresh')}
        >
          <Icon name="bolt" size={14} />
          <span>Fresh</span>
        </a>

        {#if !isFreshActive}
        <nav class="ms-section" aria-label="Categories">
          <div class="ms-section-label">Categories</div>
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
        {/if}

        <div class="ms-divider"></div>

        <nav class="ms-section ms-system" aria-label="System">
          <a
            href="/dht"
            class={['ms-item', router.route.name === 'dht' && 'active']}
            onclick={(e) => goNav(e, '/dht')}
          >
            <span>DHT Crawler</span>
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
              class={['retro-tab', !isFreshActive && (router.route.name === 'index' || router.route.name === 'torrent') && 'active']}
              onclick={(e) => goNav(e, '/')}
            >
              <span class="retro-tab-chev">&raquo;</span>
              <span>BROWSE</span>
            </a>

            <a
              href="/fresh"
              class={['retro-tab', isFreshActive && 'active']}
              onclick={(e) => goNav(e, '/fresh')}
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
              <span>DHT</span>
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
                <option value={opt.id}>{opt.label}</option>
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
