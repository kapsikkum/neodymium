<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import CategorySelect from '../components/CategorySelect.svelte';
  import Icon from '../components/Icon.svelte';
  import PixelSkull from '../components/PixelSkull.svelte';
  import SwarmBar from '../components/SwarmBar.svelte';
  import { apiFetch, ApiError } from '../lib/api';
  import {
    copyText,
    formatBytes,
    formatClockTime,
    formatNumber,
    formatRelativeAge,
    isFresh,
    sanitizeMagnetUrl,
    sceneBadge,
    shortSourceCode,
  } from '../lib/format';
  import { navigate, replaceSearch, router } from '../lib/router.svelte';
  import { isModernTheme, themeState } from '../lib/theme.svelte';
  import { pushToast } from '../lib/toast.svelte';
  import type {
    CategoryNodeDto,
    FreshCounts,
    FreshWindow,
    MetaResponse,
    SearchEvent,
    SourceStatus,
    TorrentSummaryDto,
    TorrentsListResponse,
  } from '../lib/types';

  interface Props {
    meta: MetaResponse | null;
    mode?: 'browse' | 'fresh';
  }

  let { meta, mode = 'browse' }: Props = $props();
  const isFreshMode = $derived(mode === 'fresh');

  const modern = $derived(isModernTheme(themeState.current));

  type SortCol = 'relevance' | 'seeders' | 'size' | 'age';

  function readParams(search: string) {
    const p = new URLSearchParams(search);
    const sourcesRaw = p.get('sources') || '';
    const sources = [
      ...new Set(
        sourcesRaw
          .split(',')
          .map((s) => s.trim().toLowerCase())
          .filter(Boolean),
      ),
    ];
    const sortRaw = p.get('sort') || 'relevance';
    const sort: SortCol =
      sortRaw === 'seeders' || sortRaw === 'size' || sortRaw === 'age' || sortRaw === 'relevance'
        ? sortRaw
        : 'relevance';
    const dir: 'asc' | 'desc' = p.get('dir') === 'asc' ? 'asc' : 'desc';
    const pageNum = Math.max(1, Number.parseInt(p.get('page') || '1', 10) || 1);
    return {
      q: p.get('q') || '',
      category: p.get('category') || '',
      sources,
      namesOnly: p.get('in') === 'name',
      minSize: p.get('min_size') || '',
      maxSize: p.get('max_size') || '',
      minSeeders: p.get('min_seeders') || '',
      maxSeeders: p.get('max_seeders') || '',
      minAge: p.get('min_age') || '',
      maxAge: p.get('max_age') || '',
      sort,
      dir,
      page: pageNum,
    };
  }

  const FRESH_WINDOWS: FreshWindow[] = ['1h', '6h', '24h', '7d'];
  const FRESH_WINDOW_LABELS: Record<FreshWindow, string> = {
    '1h': 'last hour',
    '6h': 'last 6 hours',
    '24h': 'last 24 hours',
    '7d': 'last 7 days',
  };

  function readFreshParams(search: string) {
    const p = new URLSearchParams(search);
    const raw = p.get('fresh') || '24h';
    const fresh: FreshWindow = (FRESH_WINDOWS as string[]).includes(raw)
      ? (raw as FreshWindow)
      : '24h';
    return {
      fresh,
      category: p.get('category') || '',
      page: Math.max(1, Number.parseInt(p.get('page') || '1', 10) || 1),
    };
  }

  const initSearch = router.search;
  const init = readParams(initSearch);
  const initFresh = readFreshParams(initSearch);
  // svelte-ignore state_referenced_locally -- App keys IndexView by route, so mode is fixed per mount.
  const freshInit = mode === 'fresh';

  let q = $state(init.q);
  let category = $state(freshInit ? initFresh.category : init.category);
  let selectedSources = $state<string[]>(init.sources);
  let freshWindow = $state<FreshWindow>(initFresh.fresh);
  let freshCounts = $state<FreshCounts | null>(null);
  let namesOnly = $state(init.namesOnly);
  let minSize = $state(init.minSize);
  let maxSize = $state(init.maxSize);
  let minSeeders = $state<string | number | null>(init.minSeeders);
  let maxSeeders = $state<string | number | null>(init.maxSeeders);
  let minAge = $state(init.minAge);
  let maxAge = $state(init.maxAge);
  let sort = $state<SortCol>(init.sort);
  let dir = $state<'asc' | 'desc'>(init.dir);
  let page = $state(freshInit ? initFresh.page : init.page);
  const limit = 50;

  let refineOpen = $state(
    Boolean(
      init.minSize ||
        init.maxSize ||
        init.minSeeders ||
        init.maxSeeders ||
        init.minAge ||
        init.maxAge,
    ),
  );
  let syntaxOpen = $state(false);
  let wireOpen = $state(true);

  let items = $state.raw<TorrentSummaryDto[]>([]);
  const displayRows = $derived(
    items.map((item) => ({
      item,
      badge: sceneBadge(item.category_id, item.category),
      safeMag: sanitizeMagnetUrl(item.magnet_url),
    })),
  );
  const nowSecs = $derived.by(() => {
    void items;
    return Math.floor(Date.now() / 1000);
  });
  let total = $state(0);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let activeIndex = $state(-1);
  let copiedId = $state<number | null>(null);

  let sourceStatuses = $state<SourceStatus[]>([]);
  let sseActive = $state(false);
  let lastSseKey = '';
  let lastWrittenSearch = initSearch;
  let eventSource: EventSource | null = null;
  let requeryTimer: number | null = null;
  let fetchAbort: AbortController | null = null;
  // Keep background reads on the last submitted request, not the form's live bindings.
  let submittedParams: URLSearchParams | null = null;
  let lastTorrentsRead = 0;
  let streamRequeryPending = false;
  let searchInputEl = $state<HTMLInputElement | null>(null);
  let mounted = false;

  const totalPages = $derived(Math.max(1, Math.ceil(total / limit)));
  const activeFilterCount = $derived(
    (category ? 1 : 0) +
      selectedSources.length +
      (namesOnly ? 1 : 0) +
      (minSize ? 1 : 0) +
      (maxSize ? 1 : 0) +
      (String(minSeeders ?? '').trim() ? 1 : 0) +
      (String(maxSeeders ?? '').trim() ? 1 : 0) +
      (minAge ? 1 : 0) +
      (maxAge ? 1 : 0),
  );

  const selectedRootCat = $derived.by((): CategoryNodeDto | null => {
    if (!meta || !category) return null;
    const catId = Number(category);
    for (const node of meta.categories) {
      if (node.id === catId || node.children.some((c) => c.id === catId)) {
        return node;
      }
    }
    return null;
  });

  const indexedTotal = $derived(meta?.counts.total ?? 0);

  // The crawler power setting never disables searches of previously indexed records.
  function siteDisabled(source: MetaResponse['sources'][number]) {
    return source.slug !== 'dht' && !source.enabled;
  }

  function freshCountFor(id: number): number {
    return freshCounts?.categories[String(id)] ?? 0;
  }

  const freshTotal = $derived(freshCounts?.total ?? (category ? 0 : total));

  const rankedFreshRoots = $derived.by(() => {
    if (!meta) return [];
    return meta.categories
      .map((cat) => ({ cat, count: freshCountFor(cat.id) }))
      .filter(
        ({ cat, count }) =>
          count > 0 || category === String(cat.id) || selectedRootCat?.id === cat.id,
      )
      .sort((a, b) => b.count - a.count || a.cat.name.localeCompare(b.cat.name));
  });

  const rankedFreshChildren = $derived.by(() => {
    if (!selectedRootCat) return [];
    return selectedRootCat.children
      .map((child) => ({ child, count: freshCountFor(child.id) }))
      .filter(({ child, count }) => count > 0 || category === String(child.id))
      .sort((a, b) => b.count - a.count || a.child.name.localeCompare(b.child.name));
  });

  const largerFreshWindow = $derived.by((): FreshWindow | null => {
    const idx = FRESH_WINDOWS.indexOf(freshWindow);
    return idx >= 0 && idx < FRESH_WINDOWS.length - 1 ? FRESH_WINDOWS[idx + 1] : null;
  });

  const freshSelectedLabel = $derived.by((): string | null => {
    if (!category || !meta) return null;
    const catId = Number(category);
    for (const node of meta.categories) {
      if (node.id === catId) return node.name;
      const child = node.children.find((c) => c.id === catId);
      if (child) return child.name.split('/')[1]?.trim() || child.name;
    }
    return null;
  });

  function buildSearchParams(): URLSearchParams {
    const p = new URLSearchParams();
    if (mode === 'fresh') {
      if (freshWindow !== '24h') p.set('fresh', freshWindow);
      if (category) p.set('category', category);
      if (page > 1) p.set('page', String(page));
      return p;
    }
    if (q.trim()) p.set('q', q.trim());
    if (category) p.set('category', category);
    if (selectedSources.length > 0) p.set('sources', selectedSources.join(','));
    if (namesOnly) p.set('in', 'name');
    if (minSize.trim()) p.set('min_size', minSize.trim());
    if (maxSize.trim()) p.set('max_size', maxSize.trim());
    const minSeedersStr = String(minSeeders ?? '').trim();
    const maxSeedersStr = String(maxSeeders ?? '').trim();
    if (minSeedersStr) p.set('min_seeders', minSeedersStr);
    if (maxSeedersStr) p.set('max_seeders', maxSeedersStr);
    if (minAge.trim()) p.set('min_age', minAge.trim());
    if (maxAge.trim()) p.set('max_age', maxAge.trim());
    if (sort !== 'relevance') p.set('sort', sort);
    if (dir !== 'desc') p.set('dir', dir);
    if (page > 1) p.set('page', String(page));
    return p;
  }

  function closeSse() {
    if (eventSource) {
      eventSource.close();
      eventSource = null;
    }
    if (requeryTimer !== null) {
      window.clearTimeout(requeryTimer);
      requeryTimer = null;
    }
    streamRequeryPending = false;
    sseActive = false;
  }

  function scheduleRequery() {
    if (requeryTimer !== null || document.hidden) return;
    requeryTimer = window.setTimeout(() => {
      requeryTimer = null;
      streamRequeryPending = true;
      requerySearchResults();
    }, 260);
  }

  function requerySearchResults() {
    if (!streamRequeryPending || fetchAbort) return;
    streamRequeryPending = false;
    void fetchTorrents(false, true);
  }

  export function refreshLocal(minGap: number) {
    if (!sseActive && requeryTimer === null && Date.now() - lastTorrentsRead >= minGap) {
      void fetchTorrents(false, true);
    }
  }

  export function cancelLocalRefresh() {
    if (requeryTimer !== null) window.clearTimeout(requeryTimer);
    requeryTimer = null;
    streamRequeryPending = false;
    if (!loading && fetchAbort) {
      fetchAbort.abort();
      fetchAbort = null;
    }
  }

  function startSearchStream(queryStr: string) {
    closeSse();
    const trimmed = queryStr.trim();
    if (!trimmed) {
      sourceStatuses = [];
      lastSseKey = '';
      return;
    }
    lastSseKey = trimmed;
    sseActive = true;

    const url = `/api/v1/events/search?q=${encodeURIComponent(trimmed)}`;
    const es = new EventSource(url, { withCredentials: true });
    eventSource = es;

    es.addEventListener('snapshot', (ev) => {
      try {
        const list = JSON.parse((ev as MessageEvent<string>).data) as SourceStatus[];
        sourceStatuses = list;
      } catch {
        // Ignore malformed snapshot frame.
      }
    });

    es.addEventListener('update', (ev) => {
      try {
        const data = JSON.parse((ev as MessageEvent<string>).data) as SearchEvent;
        if (data.type === 'source_queued') {
          upsertSourceStatus(data.slug, data.name, { status: 'queued' });
        } else if (data.type === 'source_fetching') {
          upsertSourceStatus(data.slug, data.name, { status: 'fetching' });
        } else if (data.type === 'source_done') {
          upsertSourceStatus(data.slug, data.name, {
            status: 'done',
            indexed: data.indexed,
            latency_ms: data.latency_ms,
            error: null,
          });
          if (data.indexed > 0) {
            scheduleRequery();
          }
        } else if (data.type === 'source_error') {
          upsertSourceStatus(data.slug, data.name, {
            status: 'error',
            error: data.error,
          });
        } else if (data.type === 'search_complete') {
          sourceStatuses = data.statuses;
          closeSse();
          scheduleRequery();
        }
      } catch {
        // Ignore malformed SSE event payload.
      }
    });

    es.onerror = () => {
      closeSse();
    };
  }

  function upsertSourceStatus(slug: string, name: string, patch: Partial<SourceStatus>) {
    const idx = sourceStatuses.findIndex((s) => s.slug === slug);
    if (idx === -1) {
      sourceStatuses = [
        ...sourceStatuses,
        {
          slug,
          name,
          status: patch.status ?? 'queued',
          indexed: patch.indexed ?? 0,
          raw_count: patch.raw_count ?? 0,
          latency_ms: patch.latency_ms ?? 0,
          error: patch.error ?? null,
          cached: patch.cached ?? false,
        },
      ];
    } else {
      const next = [...sourceStatuses];
      next[idx] = { ...next[idx], ...patch };
      sourceStatuses = next;
    }
  }

  async function fetchTorrents(allowStartSse: boolean, background = false) {
    let params: URLSearchParams;
    if (background) {
      if (document.hidden || fetchAbort || !submittedParams || router.search !== lastWrittenSearch) {
        return;
      }
      params = new URLSearchParams(submittedParams);
    } else {
      fetchAbort?.abort();
      if (allowStartSse) {
        closeSse();
      }
      params = buildSearchParams();
    }
    const ctrl = new AbortController();
    fetchAbort = ctrl;

    if (!background) {
      const qs = params.toString();
      lastWrittenSearch = qs ? `?${qs}` : '';
      replaceSearch(qs);
      if (mode === 'fresh') params.set('fresh', freshWindow);
      params.set('include_dht', 'true');
      loading = true;
      error = null;
    }
    params.set('limit', String(limit));
    if (!background) submittedParams = params;
    lastTorrentsRead = Date.now();

    try {
      const res = await apiFetch<TorrentsListResponse>(`/api/v1/torrents?${params.toString()}`, {
        signal: ctrl.signal,
        skipAuthRedirect: background,
      });
      if (ctrl.signal.aborted || (background && (document.hidden || router.search !== lastWrittenSearch))) {
        return;
      }
      const activeId = background ? items[activeIndex]?.id : undefined;
      items = res.items;
      total = res.total;
      if (mode === 'fresh') freshCounts = res.fresh_counts ?? null;
      if (background) {
        activeIndex = activeId === undefined ? -1 : items.findIndex((item) => item.id === activeId);
        error = null;
      } else if (activeIndex >= items.length) {
        activeIndex = items.length > 0 ? 0 : -1;
      }

      if (background) return;
      if (mode === 'fresh') {
        closeSse();
        sourceStatuses = [];
        lastSseKey = '';
      } else if (allowStartSse) {
        const trimmed = params.get('q') ?? '';
        if (res.remote_terms.length > 0 && trimmed) {
          if (trimmed !== lastSseKey || !sseActive) {
            startSearchStream(trimmed);
          }
        } else {
          closeSse();
          sourceStatuses = [];
          lastSseKey = '';
        }
      }
    } catch (err) {
      if (ctrl.signal.aborted || background) return;
      error = err instanceof ApiError ? err.message : 'Failed to load torrents';
    } finally {
      if (fetchAbort === ctrl) {
        fetchAbort = null;
        if (!background) loading = false;
        requerySearchResults();
      }
    }
  }

  function submitSearch(e?: SubmitEvent) {
    e?.preventDefault();
    page = 1;
    lastSseKey = '';
    closeSse();
    void fetchTorrents(true);
  }

  function setCategoryFilter(nextCat: string) {
    if (category === nextCat && nextCat !== '') {
      category = '';
    } else {
      category = nextCat;
    }
    page = 1;
    void fetchTorrents(false);
  }

  function toggleSource(slug: string) {
    const normalized = slug.toLowerCase();
    if (selectedSources.includes(normalized)) {
      selectedSources = selectedSources.filter((s) => s !== normalized);
    } else {
      selectedSources = [...selectedSources, normalized];
    }
    page = 1;
    void fetchTorrents(false);
  }

  function clearSources() {
    if (selectedSources.length === 0) return;
    selectedSources = [];
    page = 1;
    void fetchTorrents(false);
  }

  function applyFilterChange() {
    page = 1;
    void fetchTorrents(false);
  }

  function setNamesOnly(next: boolean) {
    namesOnly = next;
    page = 1;
    void fetchTorrents(false);
  }

  function selectCategoryExact(nextCat: string) {
    category = nextCat;
    page = 1;
    void fetchTorrents(false);
  }

  function clearQuery() {
    q = '';
    page = 1;
    activeIndex = -1;
    closeSse();
    sourceStatuses = [];
    lastSseKey = '';
    void fetchTorrents(false);
    searchInputEl?.focus();
  }

  function resetFilters() {
    category = '';
    selectedSources = [];
    namesOnly = false;
    minSize = '';
    maxSize = '';
    minSeeders = '';
    maxSeeders = '';
    minAge = '';
    maxAge = '';
    page = 1;
    void fetchTorrents(false);
  }

  function setFreshWindow(next: FreshWindow) {
    if (next === freshWindow) return;
    freshWindow = next;
    page = 1;
    activeIndex = -1;
    void fetchTorrents(false);
  }

  function setFreshCategory(nextCat: string) {
    category = nextCat;
    page = 1;
    activeIndex = -1;
    void fetchTorrents(false);
  }

  function toggleFreshRoot(catId: number) {
    const idStr = String(catId);
    setFreshCategory(category === idStr ? '' : idStr);
  }

  function selectFreshChild(childId: number, rootId: number) {
    setFreshCategory(category === String(childId) ? String(rootId) : String(childId));
  }

  function refreshFresh() {
    void fetchTorrents(false);
  }

  function expandFreshWindow() {
    if (largerFreshWindow) setFreshWindow(largerFreshWindow);
  }

  function openTorrent(id: number) {
    navigate(`/torrents/${id}`, {
      state: { returnTo: window.location.pathname + window.location.search },
    });
  }

  function changeSort(col: SortCol) {
    if (sort === col) {
      dir = dir === 'desc' ? 'asc' : 'desc';
    } else {
      sort = col;
      dir = 'desc';
    }
    page = 1;
    void fetchTorrents(false);
  }

  function goPage(nextPage: number) {
    const clamped = Math.max(1, Math.min(totalPages, nextPage));
    if (clamped === page) return;
    page = clamped;
    activeIndex = -1;
    void fetchTorrents(false);
  }

  async function copyMagnet(item: TorrentSummaryDto, ev?: Event) {
    ev?.stopPropagation();
    ev?.preventDefault();
    const ok = await copyText(item.magnet_url);
    if (ok) {
      copiedId = item.id;
      pushToast(`Copied magnet for ${item.name.slice(0, 48)}`, 'ok');
      window.setTimeout(() => {
        if (copiedId === item.id) copiedId = null;
      }, 1600);
    } else {
      pushToast('Clipboard unavailable', 'error');
    }
  }

  function onGlobalKeydown(e: KeyboardEvent) {
    const target = e.target as HTMLElement | null;
    const tag = target?.tagName?.toLowerCase();
    const isTyping =
      tag === 'input' || tag === 'textarea' || tag === 'select' || target?.isContentEditable;

    if (e.key === '/' && searchInputEl && !isTyping && !e.metaKey && !e.ctrlKey && !e.altKey) {
      e.preventDefault();
      searchInputEl?.focus();
      searchInputEl?.select();
      return;
    }

    if (e.key === 'Escape' && target === searchInputEl) {
      e.preventDefault();
      clearQuery();
      return;
    }

    if (isTyping || e.metaKey || e.ctrlKey || e.altKey || items.length === 0) return;
    if (e.key === 'Enter' && target?.closest('button, a')) return;

    if (e.key === 'j') {
      e.preventDefault();
      activeIndex = activeIndex < items.length - 1 ? activeIndex + 1 : 0;
    } else if (e.key === 'k') {
      e.preventDefault();
      activeIndex = activeIndex > 0 ? activeIndex - 1 : items.length - 1;
    } else if (e.key === 'Enter' && activeIndex >= 0 && items[activeIndex]) {
      e.preventDefault();
      openTorrent(items[activeIndex].id);
    } else if (e.key === 'c' && activeIndex >= 0 && items[activeIndex]) {
      e.preventDefault();
      void copyMagnet(items[activeIndex]);
    }
  }

  function applySearchString(searchStr: string) {
    if (mode === 'fresh') {
      const nextFresh = readFreshParams(searchStr);
      freshWindow = nextFresh.fresh;
      category = nextFresh.category;
      page = nextFresh.page;
      activeIndex = -1;
      lastWrittenSearch = searchStr;
      void fetchTorrents(false);
      return;
    }
    const next = readParams(searchStr);
    q = next.q;
    category = next.category;
    selectedSources = next.sources;
    namesOnly = next.namesOnly;
    minSize = next.minSize;
    maxSize = next.maxSize;
    minSeeders = next.minSeeders;
    maxSeeders = next.maxSeeders;
    minAge = next.minAge;
    maxAge = next.maxAge;
    sort = next.sort;
    dir = next.dir;
    page = next.page;
    lastWrittenSearch = searchStr;
    void fetchTorrents(true);
  }

  // React to top-nav / sidebar navigation updating router.search while IndexView stays mounted.
  $effect(() => {
    const s = router.search;
    if (mounted && s !== lastWrittenSearch) {
      applySearchString(s);
    }
  });

  onMount(() => {
    mounted = true;
    void fetchTorrents(true);
    window.addEventListener('keydown', onGlobalKeydown);
    return () => {
      mounted = false;
      window.removeEventListener('keydown', onGlobalKeydown);
    };
  });

  onDestroy(() => {
    closeSse();
    if (fetchAbort) fetchAbort.abort();
    fetchAbort = null;
    if (requeryTimer !== null) window.clearTimeout(requeryTimer);
  });
</script>

{#snippet freshPanelModern()}
  <section class="fresh-panel-modern" aria-label="Fresh releases">
    <div class="fresh-modern-head">
      <h2 class="fresh-title">Fresh releases</h2>
      <div class="fresh-windows" role="group" aria-label="Time window">
        {#each FRESH_WINDOWS as w (w)}
          <button
            type="button"
            class={['fresh-win-btn', freshWindow === w && 'active']}
            aria-pressed={freshWindow === w}
            onclick={() => setFreshWindow(w)}
          >
            {w}
          </button>
        {/each}
      </div>
      <button type="button" class="btn btn-sm" disabled={loading} onclick={refreshFresh}>
        <Icon name="refresh" size={13} />
        <span>Refresh</span>
      </button>
    </div>

    <div class="fresh-cats" role="group" aria-label="Categories">
      <button
        type="button"
        class={['fresh-chip', !category && 'active']}
        aria-pressed={!category}
        onclick={() => setFreshCategory('')}
      >
        <span>All</span>
        <span class="fresh-count mono">{formatNumber(freshTotal)}</span>
      </button>
      {#each rankedFreshRoots as entry (entry.cat.id)}
        <button
          type="button"
          class={['fresh-chip', selectedRootCat?.id === entry.cat.id && 'active']}
          aria-pressed={selectedRootCat?.id === entry.cat.id}
          onclick={() => toggleFreshRoot(entry.cat.id)}
        >
          <span>{entry.cat.name}</span>
          <span class="fresh-count mono">{formatNumber(entry.count)}</span>
        </button>
      {/each}
    </div>

    {#if selectedRootCat && rankedFreshChildren.length > 0}
      <div class="fresh-subcats" role="group" aria-label="Subcategories">
        <span class="fresh-sub-label">{selectedRootCat.name}</span>
        <button
          type="button"
          class={['fresh-chip', category === String(selectedRootCat.id) && 'active']}
          aria-pressed={category === String(selectedRootCat.id)}
          onclick={() => setFreshCategory(String(selectedRootCat.id))}
        >
          <span>All</span>
          <span class="fresh-count mono">{formatNumber(freshCountFor(selectedRootCat.id))}</span>
        </button>
        {#each rankedFreshChildren as entry (entry.child.id)}
          <button
            type="button"
            class={['fresh-chip', category === String(entry.child.id) && 'active']}
            aria-pressed={category === String(entry.child.id)}
            onclick={() => selectFreshChild(entry.child.id, selectedRootCat.id)}
          >
            <span>{entry.child.name.split('/')[1]?.trim() || entry.child.name}</span>
            <span class="fresh-count mono">{formatNumber(entry.count)}</span>
          </button>
        {/each}
      </div>
    {/if}
  </section>
{/snippet}

{#snippet freshPanelRetro()}
  <section class="panel" aria-label="Fresh releases">
    <div class="panel-bar">
      <h2 class="panel-bar-title">
        <span class="amber-sq" aria-hidden="true"></span>
        <span>Fresh releases</span>
      </h2>
    </div>
    <div class="retro-query-body fresh-retro-body">
      <div class="fresh-retro-row mono">
        <span class="field-label">Window</span>
        {#each FRESH_WINDOWS as w (w)}
          <button
            type="button"
            class={['rk-chip', freshWindow === w && 'active']}
            aria-pressed={freshWindow === w}
            onclick={() => setFreshWindow(w)}
          >
            <span>[{w.toUpperCase()}]</span>
          </button>
        {/each}
        <button
          type="button"
          class="retro-bracket-btn mono"
          disabled={loading}
          onclick={refreshFresh}
        >
          [ REFRESH ]
        </button>
      </div>

      <div class="retro-brackets mono" role="group" aria-label="Categories">
        <span class="field-label">Categories</span>
        <button
          type="button"
          class={['rk-chip', !category && 'active']}
          aria-pressed={!category}
          onclick={() => setFreshCategory('')}
        >
          <span>[ALL {formatNumber(freshTotal)}]</span>
        </button>
        {#each rankedFreshRoots as entry (entry.cat.id)}
          <button
            type="button"
            class={['rk-chip', selectedRootCat?.id === entry.cat.id && 'active']}
            aria-pressed={selectedRootCat?.id === entry.cat.id}
            onclick={() => toggleFreshRoot(entry.cat.id)}
          >
            <span>[{entry.cat.name.toUpperCase()} {formatNumber(entry.count)}]</span>
          </button>
        {/each}
      </div>

      {#if selectedRootCat && rankedFreshChildren.length > 0}
        <div class="retro-subcats mono" role="group" aria-label="Subcategories">
          <button
            type="button"
            class={['rk-sub', category === String(selectedRootCat.id) && 'active']}
            aria-pressed={category === String(selectedRootCat.id)}
            onclick={() => setFreshCategory(String(selectedRootCat.id))}
          >
            <span>[ALL {selectedRootCat.name.toUpperCase()} {formatNumber(freshCountFor(selectedRootCat.id))}]</span>
          </button>
          {#each rankedFreshChildren as entry (entry.child.id)}
            <button
              type="button"
              class={['rk-sub', category === String(entry.child.id) && 'active']}
              aria-pressed={category === String(entry.child.id)}
              onclick={() => selectFreshChild(entry.child.id, selectedRootCat.id)}
            >
              <span>[{(entry.child.name.split('/')[1]?.trim() || entry.child.name).toUpperCase()} {formatNumber(entry.count)}]</span>
            </button>
          {/each}
        </div>
      {/if}
    </div>
  </section>
{/snippet}

{#snippet refineFields()}
  <div class="refine-panel">
    <div class="refine-grid">
      {#if modern}
        <div class="field">
          <label for="filter-cat">Category</label>
          <CategorySelect
            id="filter-cat"
            categories={meta?.categories ?? []}
            bind:value={category}
            compact
            onchange={applyFilterChange}
          />
        </div>
      {/if}

      <div class="field">
        <label for="filter-min-size">Min size</label>
        <input
          id="filter-min-size"
          class="input input-sm mono"
          type="text"
          placeholder="500MB"
          bind:value={minSize}
          onchange={applyFilterChange}
        />
      </div>

      <div class="field">
        <label for="filter-max-size">Max size</label>
        <input
          id="filter-max-size"
          class="input input-sm mono"
          type="text"
          placeholder="20GB"
          bind:value={maxSize}
          onchange={applyFilterChange}
        />
      </div>

      <div class="field">
        <label for="filter-min-seed">Min seeders</label>
        <input
          id="filter-min-seed"
          class="input input-sm mono"
          type="number"
          min="0"
          placeholder="0"
          bind:value={minSeeders}
          onchange={applyFilterChange}
        />
      </div>

      <div class="field">
        <label for="filter-max-seed">Max seeders</label>
        <input
          id="filter-max-seed"
          class="input input-sm mono"
          type="number"
          min="0"
          placeholder="any"
          bind:value={maxSeeders}
          onchange={applyFilterChange}
        />
      </div>

      <div class="field">
        <label for="filter-min-age">Min age</label>
        <input
          id="filter-min-age"
          class="input input-sm mono"
          type="text"
          placeholder="1h"
          bind:value={minAge}
          onchange={applyFilterChange}
        />
      </div>

      <div class="field">
        <label for="filter-max-age">Max age</label>
        <input
          id="filter-max-age"
          class="input input-sm mono"
          type="text"
          placeholder="30d"
          bind:value={maxAge}
          onchange={applyFilterChange}
        />
      </div>
    </div>

    <div class="refine-toggles">
      {#if modern}
        <label class="checkbox-row">
          <input
            type="checkbox"
            checked={namesOnly}
            onchange={(e) => setNamesOnly((e.currentTarget as HTMLInputElement).checked)}
          />
          <span>Names only</span>
        </label>
      {/if}
      <button type="button" class="btn btn-sm btn-ghost" onclick={resetFilters}>
        Reset filters
      </button>
    </div>

    {#if modern && meta && meta.sources.length > 0}
      <div class="source-filter">
        <span class="field-label">Sources</span>
        <div class="source-checks">
          {#each meta.sources as src (src.id)}
            <label class="checkbox-row source-check">
              <input
                type="checkbox"
                checked={selectedSources.includes(src.slug)}
                onchange={() => toggleSource(src.slug)}
              />
              <span>{src.slug === 'dht' ? 'DHT' : src.name}</span>
              {#if siteDisabled(src)}
                <span class="muted mono" style="font-size: 12px">off</span>
              {/if}
            </label>
          {/each}
        </div>
      </div>
    {/if}
  </div>
{/snippet}

{#if modern}
  <!-- ================= MODERN HIGH-DENSITY TRACKER VIEW ================= -->
  <div class="modern-index">
    {#if isFreshMode}
      {@render freshPanelModern()}
    {:else}
    <form class="modern-search-bar" onsubmit={submitSearch}>
      <div class="modern-search-wrap">
        <span class="search-icon"><Icon name="search" size={15} /></span>
        <input
          bind:this={searchInputEl}
          class="input modern-search-input"
          type="search"
          placeholder="Search torrents"
          aria-label="Search torrents"
          bind:value={q}
        />
        <span class="search-kbd hide-sm" title="Focus search"><kbd class="kbd">/</kbd></span>
      </div>

      {#if q.trim()}
        <button type="button" class="btn btn-ghost" onclick={clearQuery}>Clear</button>
      {/if}

      <button type="submit" class="btn btn-primary" disabled={loading}>Search</button>

      <button
        type="button"
        class="btn"
        aria-expanded={refineOpen}
        onclick={() => (refineOpen = !refineOpen)}
      >
        <span>Refine{#if activeFilterCount > 0} ({activeFilterCount}){/if}</span>
        <Icon name={refineOpen ? 'chevron-up' : 'chevron-down'} size={12} />
      </button>

      <button
        type="button"
        class="btn hide-sm"
        aria-expanded={syntaxOpen}
        onclick={() => (syntaxOpen = !syntaxOpen)}
      >
        <span>Syntax</span>
        <Icon name={syntaxOpen ? 'chevron-up' : 'chevron-down'} size={12} />
      </button>
    </form>

    {#if syntaxOpen}
      <div class="syntax-strip mono">
        <span><code>"exact phrase"</code> exact match</span>
        <span><code>-word</code> exclude word</span>
        <span><code>-*sub</code> exclude substring</span>
        <span><code>a|b</code> match either</span>
        <span><code>s01e*</code> prefix wildcard</span>
      </div>
    {/if}

    {#if refineOpen}
      <div class="modern-refine-card">
        {@render refineFields()}
      </div>
    {/if}

    <!-- Inline source timing strip -->
    <div class="modern-timing-strip mono" aria-live="polite">
      <div class="timing-left">
        {#if sourceStatuses.length > 0}
          {#each sourceStatuses as src (src.slug)}
            <span
              class="timing-item"
              title={src.error ? src.error : `${src.name} (${src.slug}): ${src.status}`}
            >
              {#if src.status === 'done' || src.status === 'cached'}
                <span>[{shortSourceCode(src.slug, src.name)} +{src.indexed}{src.status === 'cached' ? ' cached' : ''}]</span>
                <span class="muted">{src.latency_ms}ms</span>
              {:else if src.status === 'error' || src.status === 'timed_out'}
                <span class="src-err">[{shortSourceCode(src.slug, src.name)} {src.status === 'timed_out' ? 'timeout' : 'err'}]</span>
              {:else}
                <span class="muted">[{shortSourceCode(src.slug, src.name)} {src.status}]</span>
              {/if}
            </span>
          {/each}
        {:else if meta}
          {#each meta.sources as src (src.id)}
            <span
              class="timing-item"
              title={`${src.name} (${src.slug}): ${src.count} indexed${siteDisabled(src) ? ' (disabled)' : ''}`}
            >
              <span class="timing-slug">{shortSourceCode(src.slug, src.name)}</span>
              <span class="muted">{formatNumber(src.count)}{#if siteDisabled(src)} · off{/if}</span>
            </span>
          {/each}
        {/if}
      </div>

      <div class="timing-right">
        <span class="timing-crawler">All sources</span>
        <span class="muted">{formatNumber(indexedTotal)} indexed</span>
      </div>
    </div>
    {/if}

    {#if error}
      <div class="alert alert-error" role="alert">
        <Icon name="alert-triangle" size={16} />
        <span>{error}</span>
      </div>
    {/if}

    <!-- Modern High-Density Borderless-Vertical Table -->
    <div class="modern-table-card">
      {#if totalPages > 1}
        <div class="modern-table-top">
          <span class="mono muted" style="font-size: 13px">Page {page} / {totalPages}</span>
          <nav class="pager" aria-label="Pagination top">
            <button type="button" class="btn btn-sm" disabled={page <= 1} onclick={() => goPage(page - 1)}>
              Previous
            </button>
            <button type="button" class="btn btn-sm" disabled={page >= totalPages} onclick={() => goPage(page + 1)}>
              Next
            </button>
          </nav>
        </div>
      {/if}
      <div class="table-scroll">
        <table class="modern-table">
          <thead>
            <tr>
              <th style="width: 72px">CAT</th>
              <th>
                {#if isFreshMode}
                  <span>RELEASE</span>
                {:else}
                  <button
                    type="button"
                    class={['sort-btn', sort === 'relevance' && 'active']}
                    onclick={() => changeSort('relevance')}
                  >
                    <span>RELEASE</span>
                    {#if sort === 'relevance'}
                      <Icon name={dir === 'asc' ? 'chevron-up' : 'chevron-down'} size={11} />
                    {/if}
                  </button>
                {/if}
              </th>
              <th class="hide-md" style="width: 96px">SOURCE</th>
              <th class="right" style="width: 92px">
                {#if isFreshMode}
                  <span>SIZE</span>
                {:else}
                  <button
                    type="button"
                    class={['sort-btn', sort === 'size' && 'active']}
                    onclick={() => changeSort('size')}
                  >
                    <span>SIZE</span>
                    {#if sort === 'size'}
                      <Icon name={dir === 'asc' ? 'chevron-up' : 'chevron-down'} size={11} />
                    {/if}
                  </button>
                {/if}
              </th>
              <th class="right" style="width: 112px">
                {#if isFreshMode}
                  <span>SEED / LEECH</span>
                {:else}
                  <button
                    type="button"
                    class={['sort-btn', sort === 'seeders' && 'active']}
                    onclick={() => changeSort('seeders')}
                  >
                    <span>SEED / LEECH</span>
                    {#if sort === 'seeders'}
                      <Icon name={dir === 'asc' ? 'chevron-up' : 'chevron-down'} size={11} />
                    {/if}
                  </button>
                {/if}
              </th>
              <th class="right" style="width: 66px">
                {#if isFreshMode}
                  <span>AGE</span>
                {:else}
                  <button
                    type="button"
                    class={['sort-btn', sort === 'age' && 'active']}
                    onclick={() => changeSort('age')}
                  >
                    <span>AGE</span>
                    {#if sort === 'age'}
                      <Icon name={dir === 'asc' ? 'chevron-up' : 'chevron-down'} size={11} />
                    {/if}
                  </button>
                {/if}
              </th>
              <th class="right" style="width: 76px">MAGNET</th>
            </tr>
          </thead>
          <tbody>
            {#if loading && items.length === 0}
              <tr>
                <td colspan="7" class="empty-cell muted">{isFreshMode ? 'Loading releases...' : 'Loading index...'}</td>
              </tr>
            {:else if items.length === 0}
              <tr>
                <td colspan="7" class="empty-cell">
                  <div class="empty-state">
                    {#if isFreshMode}
                      <span>No releases {FRESH_WINDOW_LABELS[freshWindow]}{#if freshSelectedLabel} in {freshSelectedLabel}{/if}</span>
                      {#if category}
                        <button type="button" class="btn btn-sm" onclick={() => setFreshCategory('')}>Clear category</button>
                      {:else if largerFreshWindow}
                        <button type="button" class="btn btn-sm" onclick={expandFreshWindow}>Show {FRESH_WINDOW_LABELS[largerFreshWindow]}</button>
                      {/if}
                    {:else}
                      <Icon name="search" size={18} />
                      <span>No indexed torrents match the current query</span>
                      {#if activeFilterCount > 0}
                        <button type="button" class="btn btn-sm" onclick={resetFilters}>Clear filters</button>
                      {/if}
                    {/if}
                  </div>
                </td>
              </tr>
            {:else}
              {#each displayRows as { item, badge, safeMag }, idx (item.id)}
                <tr
                  class={[idx === activeIndex && 'active-row']}
                  onclick={() => (activeIndex = idx)}
                >
                  <td>
                    <span class="scene-badge modern tone-{badge.tone}" title="{item.category} ({item.category_id})">
                      {badge.short}
                    </span>
                  </td>
                  <td class="modern-rel-cell">
                    <a
                      href={`/torrents/${item.id}`}
                      class="modern-rel-title"
                      onclick={(e) => {
                        e.preventDefault();
                        openTorrent(item.id);
                      }}
                    >
                      {item.name}
                    </a>
                    {#if item.risk}
                      <span class="virus-flag" title="Potential virus" role="img" aria-label="Potential virus">
                        <PixelSkull size={16} />
                      </span>
                    {/if}
                    <div class="modern-rel-sub mono">
                      <span>hash:{item.magnet_hash.slice(0, 16)}</span>
                      <span class="modern-src-sub">
                        <span class="muted">·</span>
                        <span>{item.source_slug}</span>
                      </span>
                      {#if item.file_count > 1}
                        <span class="muted">·</span>
                        <span>{item.file_count} files</span>
                      {/if}
                      {#if item.is_dht && item.source_slug !== 'dht'}
                        <span class="muted">·</span>
                        <span class="accent-txt">dht</span>
                      {/if}
                    </div>
                  </td>
                  <td class="hide-md muted mono" style="font-size: 13px">{item.source_slug}</td>
                  <td class="right mono" style="font-size: 13px; white-space: nowrap">{formatBytes(item.size_in_bytes)}</td>
                  <td class="right">
                    <SwarmBar seeders={item.seeders} leechers={item.leechers} compact />
                  </td>
                  <td class="right mono muted" style="font-size: 13px; white-space: nowrap">
                    {formatRelativeAge(item.published_at, nowSecs)}
                  </td>
                  <td class="right">
                    <div class="magnet-actions">
                      {#if safeMag}
                        <a
                          class="icon-action"
                          href={safeMag}
                          title="Open magnet link"
                          aria-label="Open magnet link"
                          onclick={(e) => e.stopPropagation()}
                        >
                          <Icon name="magnet" size={14} />
                        </a>
                      {/if}
                      <button
                        type="button"
                        class={['icon-action', copiedId === item.id && 'copied']}
                        title="Copy magnet URI"
                        aria-label="Copy magnet URI"
                        onclick={(e) => copyMagnet(item, e)}
                      >
                        <Icon name={copiedId === item.id ? 'check' : 'copy'} size={14} />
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

    <div class="results-footer">
      <span class="mono muted" style="font-size: 13px">
        {formatNumber(total)} {total === 1 ? 'match' : 'matches'}
        {#if sseActive} · querying sources{/if}
      </span>

      {#if totalPages > 1}
        <nav class="pager" aria-label="Pagination">
          <button type="button" class="btn btn-sm" disabled={page <= 1} onclick={() => goPage(page - 1)}>
            Previous
          </button>
          <span class="mono muted" style="font-size: 13px">Page {page} / {totalPages}</span>
          <button type="button" class="btn btn-sm" disabled={page >= totalPages} onclick={() => goPage(page + 1)}>
            Next
          </button>
        </nav>
      {/if}
    </div>
  </div>
{:else}
  <!-- ================= RETRO UNDERGROUND SCENE TRACKER VIEW ================= -->
  <div class="retro-index">
    {#if isFreshMode}
      {@render freshPanelRetro()}
    {:else}
    <!-- Full-Width Bordered MAGNET.QUERY // SEARCH & FILTER Box -->
    <section class="panel" aria-label="Search and filter">
      <div class="panel-bar">
        <h2 class="panel-bar-title">
          <span class="amber-sq" aria-hidden="true"></span>
          <span>MAGNET.QUERY // SEARCH &amp; FILTER</span>
        </h2>

        <div class="retro-source-readout mono" aria-live="polite">
          {#if sourceStatuses.length > 0}
            {#each sourceStatuses as src (src.slug)}
              <span
                class="r-src-item"
                title={src.error ? src.error : `${src.name} (${src.slug}): ${src.status}`}
              >
                {#if src.status === 'done' || src.status === 'cached'}
                  <span class="r-ok">[{shortSourceCode(src.slug, src.name)} +{src.indexed}{src.status === 'cached' ? ' cached' : ''}]</span>
                {:else if src.status === 'error' || src.status === 'timed_out'}
                  <span class="r-err">[{shortSourceCode(src.slug, src.name)} {src.status === 'timed_out' ? 'timeout' : 'err'}]</span>
                {:else}
                  <span class="r-dim">[{shortSourceCode(src.slug, src.name)} {src.status}]</span>
                {/if}
              </span>
            {/each}
          {/if}
        </div>
      </div>

      <div class="retro-query-body">
        <form class="retro-search-row" onsubmit={submitSearch}>
          <div class="retro-input-wrap">
            <input
              bind:this={searchInputEl}
              class="input retro-search-input mono"
              type="search"
              placeholder="Release or infohash ( / )"
              aria-label="Search torrents"
              bind:value={q}
            />
          </div>

          <button type="submit" class="btn btn-bevel retro-search-btn" disabled={loading}>
            [ SEARCH ]
          </button>

          {#if q.trim()}
            <button type="button" class="retro-bracket-btn mono" onclick={clearQuery}>
              [ CLR ]
            </button>
          {/if}

          <label class="checkbox-row retro-check">
            <input
              type="checkbox"
              checked={namesOnly}
              onchange={(e) => setNamesOnly((e.currentTarget as HTMLInputElement).checked)}
            />
            <span>Names Only</span>
          </label>

          <button
            type="button"
            class="retro-bracket-btn mono"
            aria-expanded={refineOpen}
            onclick={() => (refineOpen = !refineOpen)}
          >
            [ Refine {refineOpen ? '▲' : '▼'}{#if activeFilterCount > 0} {activeFilterCount}{/if} ]
          </button>

          <button
            type="button"
            class="retro-bracket-btn mono hide-sm"
            aria-expanded={syntaxOpen}
            onclick={() => (syntaxOpen = !syntaxOpen)}
          >
            [ ? Syntax ]
          </button>
        </form>

        <!-- Bracketed Category Row + Right-Aligned Source Toggle Brackets -->
        <div class="retro-filter-strip mono">
          <div class="retro-brackets" role="group" aria-label="Category filter">
            <span class="field-label">Categories</span>
            <button
              type="button"
              class={['rk-chip', !category && 'active']}
              aria-pressed={!category}
              onclick={() => setCategoryFilter('')}
            >
              <span>[ALL]</span>
            </button>
            {#if meta}
              {#each meta.categories as cat (cat.id)}
                <button
                  type="button"
                  class={['rk-chip', selectedRootCat?.id === cat.id && 'active']}
                  aria-pressed={selectedRootCat?.id === cat.id}
                  onclick={() => setCategoryFilter(String(cat.id))}
                >
                  <span>[{cat.name.toUpperCase()} {formatNumber(cat.count)}]</span>
                </button>
              {/each}
            {/if}
          </div>

          {#if meta && meta.sources.length > 0}
            <div class="retro-brackets retro-src-brackets" role="group" aria-label="Source filter">
              <span class="field-label">Sources</span>
              <button
                type="button"
                class={['rk-chip', selectedSources.length === 0 && 'active']}
                aria-pressed={selectedSources.length === 0}
                onclick={clearSources}
              >
                <span>[ALL]</span>
              </button>
              {#each meta.sources as src (src.id)}
                <button
                  type="button"
                  class={['rk-chip', selectedSources.includes(src.slug) && 'active', siteDisabled(src) && 'disabled-src']}
                  aria-pressed={selectedSources.includes(src.slug)}
                  title={`${src.name}: ${formatNumber(src.count)} indexed${siteDisabled(src) ? ' (disabled)' : ''}`}
                  onclick={() => toggleSource(src.slug)}
                >
                  <span>[{shortSourceCode(src.slug, src.name)} {formatNumber(src.count)}]</span>
                </button>
              {/each}
            </div>
          {/if}
        </div>

        <!-- Compact Subcategory Bracket Row when parent category is active -->
        {#if selectedRootCat && selectedRootCat.children.length > 0}
          <div class="retro-subcats mono" role="group" aria-label="Subcategory filter">
            <button
              type="button"
              class={['rk-sub', category === String(selectedRootCat.id) && 'active']}
              aria-pressed={category === String(selectedRootCat.id)}
              onclick={() => selectCategoryExact(String(selectedRootCat.id))}
            >
              <span>[ALL {selectedRootCat.name.toUpperCase()}]</span>
            </button>
            {#each selectedRootCat.children as child (child.id)}
              <button
                type="button"
                class={['rk-sub', category === String(child.id) && 'active']}
                aria-pressed={category === String(child.id)}
                onclick={() => setCategoryFilter(String(child.id))}
              >
                <span>[{child.name.split('/')[1]?.toUpperCase() ?? child.name.toUpperCase()} {formatNumber(child.count)}]</span>
              </button>
            {/each}
          </div>
        {/if}

        {#if syntaxOpen}
          <div class="syntax-strip mono">
            <span><code>"exact phrase"</code> exact match</span>
            <span><code>-word</code> exclude word</span>
            <span><code>-*sub</code> exclude substring</span>
            <span><code>a|b</code> match either</span>
            <span><code>s01e*</code> prefix wildcard</span>
          </div>
        {/if}

        {#if refineOpen}
          {@render refineFields()}
        {/if}
      </div>
    </section>
    {/if}

    {#if error}
      <div class="alert alert-error" role="alert">
        <Icon name="alert-triangle" size={16} />
        <span>{error}</span>
      </div>
    {/if}

    <!-- Full-Width 9-Column Classic Underground Scene Table -->
    <section class="scene-table-wrap">
      {#if totalPages > 1}
        <div class="scene-table-top mono">
          <span>PAGE {page}/{totalPages}</span>
          <div class="scene-pager">
            <button type="button" class="retro-bracket-btn" disabled={page <= 1} onclick={() => goPage(page - 1)}>
              [&lt; PREV]
            </button>
            <button type="button" class="retro-bracket-btn" disabled={page >= totalPages} onclick={() => goPage(page + 1)}>
              [NEXT &gt;]
            </button>
          </div>
        </div>
      {/if}
      <div class="table-scroll">
        <table class="scene-table">
          <thead>
            <tr>
              <th class="center" style="width: 78px">TYPE</th>
              <th>
                {#if isFreshMode}
                  <span>RELEASE<span class="hide-sm">&nbsp;NAME // INFO</span></span>
                {:else}
                  <button
                    type="button"
                    class={['sort-btn', sort === 'relevance' && 'active']}
                    onclick={() => changeSort('relevance')}
                  >
                    <span>RELEASE<span class="hide-sm">&nbsp;NAME // INFO</span></span>
                    {#if sort === 'relevance'}
                      <span>{dir === 'asc' ? '▲' : '▼'}</span>
                    {/if}
                  </button>
                {/if}
              </th>
              <th class="right hide-md" style="width: 54px">FILES</th>
              <th class="center hide-sm" style="width: 62px">SRC</th>
              <th class="right" style="width: 66px">
                {#if isFreshMode}
                  <span>AGE</span>
                {:else}
                  <button
                    type="button"
                    class={['sort-btn', sort === 'age' && 'active']}
                    onclick={() => changeSort('age')}
                  >
                    <span>AGE</span>
                    {#if sort === 'age'}
                      <span>{dir === 'asc' ? '▲' : '▼'}</span>
                    {/if}
                  </button>
                {/if}
              </th>
              <th class="right" style="width: 82px">
                {#if isFreshMode}
                  <span>SIZE</span>
                {:else}
                  <button
                    type="button"
                    class={['sort-btn', sort === 'size' && 'active']}
                    onclick={() => changeSort('size')}
                  >
                    <span>SIZE</span>
                    {#if sort === 'size'}
                      <span>{dir === 'asc' ? '▲' : '▼'}</span>
                    {/if}
                  </button>
                {/if}
              </th>
              <th class="right" style="width: 64px">
                {#if isFreshMode}
                  <span>SE</span>
                {:else}
                  <button
                    type="button"
                    class={['sort-btn', sort === 'seeders' && 'active']}
                    onclick={() => changeSort('seeders')}
                  >
                    <span>SE</span>
                    {#if sort === 'seeders'}
                      <span>{dir === 'asc' ? '▲' : '▼'}</span>
                    {/if}
                  </button>
                {/if}
              </th>
              <th class="right" style="width: 58px">LE</th>
              <th class="center" style="width: 56px">DL</th>
            </tr>
          </thead>
          <tbody>
            {#if loading && items.length === 0}
              <tr>
                <td colspan="9" class="empty-cell muted mono">{isFreshMode ? 'LOADING RELEASES...' : 'QUERYING INDEX...'}</td>
              </tr>
            {:else if items.length === 0}
              <tr>
                <td colspan="9" class="empty-cell">
                  <div class="empty-state mono">
                    {#if isFreshMode}
                      <span>[ NO RELEASES {FRESH_WINDOW_LABELS[freshWindow].toUpperCase()}{#if freshSelectedLabel} IN {freshSelectedLabel.toUpperCase()}{/if} ]</span>
                      {#if category}
                        <button type="button" class="btn btn-sm btn-bevel" onclick={() => setFreshCategory('')}>[ CLEAR CATEGORY ]</button>
                      {:else if largerFreshWindow}
                        <button type="button" class="btn btn-sm btn-bevel" onclick={expandFreshWindow}>[ SHOW {largerFreshWindow.toUpperCase()} ]</button>
                      {/if}
                    {:else}
                      <span>[ NO MATCHING RELEASES ]</span>
                      {#if activeFilterCount > 0}
                        <button type="button" class="btn btn-sm btn-bevel" onclick={resetFilters}>[ CLEAR FILTERS ]</button>
                      {/if}
                    {/if}
                  </div>
                </td>
              </tr>
            {:else}
              {#each displayRows as { item, badge, safeMag }, idx (item.id)}
                <tr
                  class={[idx === activeIndex && 'active-row']}
                  onclick={() => (activeIndex = idx)}
                >
                  <td class="center">
                    <span class="scene-badge tone-{badge.tone}" title="{item.category} ({item.category_id})">
                      {badge.label}
                    </span>
                  </td>
                  <td class="scene-rel-cell">
                    <a
                      href={`/torrents/${item.id}`}
                      class="scene-rel-link"
                      onclick={(e) => {
                        e.preventDefault();
                        openTorrent(item.id);
                      }}
                    >
                      {item.name}
                    </a>
                    {#if item.risk}
                      <span class="virus-flag" title="Potential virus" role="img" aria-label="Potential virus">
                        <PixelSkull size={16} />
                      </span>
                    {/if}
                    {#if isFresh(item.published_at, 86400, nowSecs) && !isFreshMode}
                      <span class="tag-new mono hide-sm">[NEW]</span>
                    {/if}
                    {#if item.is_dht}
                      <span class={['tag-dht mono', item.source_slug === 'dht' && 'mobile-only']}>[DHT]</span>
                    {/if}
                  </td>
                  <td class="right mono muted hide-md"><span class="retro-crisp-text">{item.file_count || 1}</span></td>
                  <td class="center mono hide-sm src-code">{shortSourceCode(item.source_slug, item.source)}</td>
                  <td class="right mono muted"><span class="retro-crisp-text">{formatRelativeAge(item.published_at, nowSecs)}</span></td>
                  <td class="right mono size-val"><span class="retro-crisp-text">{formatBytes(item.size_in_bytes)}</span></td>
                  <td class="right se-val" title="Seeders"><span class="retro-crisp-text">{item.seeders !== null ? formatNumber(item.seeders) : '—'}</span></td>
                  <td class="right le-val" title="Leechers"><span class="retro-crisp-text">{item.leechers !== null ? formatNumber(item.leechers) : '—'}</span></td>
                  <td class="center">
                    <div class="dl-btns">
                      {#if safeMag}
                        <a
                          class="dl-push mono"
                          href={safeMag}
                          title="Open magnet URI"
                          aria-label="Open magnet URI"
                          onclick={(e) => e.stopPropagation()}
                        >
                          M
                        </a>
                      {/if}
                      <button
                        type="button"
                        class={['dl-push mono', copiedId === item.id && 'copied']}
                        title="Copy magnet URI"
                        aria-label="Copy magnet URI"
                        onclick={(e) => copyMagnet(item, e)}
                      >
                        {copiedId === item.id ? '✓' : 'C'}
                      </button>
                    </div>
                  </td>
                </tr>
              {/each}
            {/if}
          </tbody>
        </table>
      </div>

      <div class="scene-table-foot mono">
        <span>
          MATCHES: <strong>{formatNumber(total)}</strong>
          {#if sseActive} · [QUERYING]{/if}
          <span class="hide-md muted"> · [j/k] MOVE · [ENTER] DOSSIER · [c] COPY</span>
        </span>

        {#if totalPages > 1}
          <div class="scene-pager">
            <button type="button" class="retro-bracket-btn" disabled={page <= 1} onclick={() => goPage(page - 1)}>
              [&lt; PREV]
            </button>
            <span>PAGE {page}/{totalPages}</span>
            <button type="button" class="retro-bracket-btn" disabled={page >= totalPages} onclick={() => goPage(page + 1)}>
              [NEXT &gt;]
            </button>
          </div>
        {/if}
      </div>
    </section>

    {#if !isFreshMode}
    <section class="panel wire-panel" aria-label="DHT and Pre Wire">
      <button
        type="button"
        class="wire-bar"
        aria-expanded={wireOpen}
        onclick={() => (wireOpen = !wireOpen)}
      >
        <span class="wire-title">
          <span class="amber-sq" aria-hidden="true"></span>
          <span>DHT / PRE WIRE</span>
          <span class="wire-count mono">[{meta?.wire?.length ?? 0}]</span>
        </span>
        <span class="wire-toggle mono">
          <span>{wireOpen ? '[-]' : '[+]'}</span>
        </span>
      </button>

      {#if wireOpen}
        <div class="wire-body mono">
          {#if meta && meta.wire && meta.wire.length > 0}
            {#each meta.wire as entry (entry.id)}
              <a
                href={`/torrents/${entry.id}`}
                class="wire-line"
                onclick={(e) => {
                  e.preventDefault();
                  navigate(`/torrents/${entry.id}`);
                }}
              >
                <span class="wire-ts">[{formatClockTime(entry.published_at)}]</span>
                <span class={['wire-src', entry.is_dht && 'dht']}>[{shortSourceCode(entry.source_slug, entry.source)}]</span>
                <span class="wire-name">{entry.name}</span>
                <span class="wire-sep">—</span>
                <span class="wire-meta">{formatBytes(entry.size_in_bytes)}</span>
                <span class="wire-sep">—</span>
                <span class="wire-se">{entry.seeders !== null ? `${formatNumber(entry.seeders)} SE` : '— SE'}</span>
                <span class="wire-sep">/</span>
                <span class="wire-le">{entry.leechers !== null ? `${formatNumber(entry.leechers)} LE` : '— LE'}</span>
                <span class="wire-sep hide-md">—</span>
                <span class="wire-note hide-md">{entry.is_dht ? 'DHT announce ok' : 'scraper sync'}</span>
              </a>
            {/each}
          {:else}
            <div class="wire-empty">[{formatClockTime(Date.now() / 1000)}] [SYS] awaiting pre/dht wire events...</div>
          {/if}
        </div>
      {/if}
    </section>
    {/if}
  </div>
{/if}

<style>
  /* ---------------- Shared Helpers ---------------- */
  .syntax-strip {
    display: flex;
    flex-wrap: wrap;
    gap: 6px 16px;
    padding: 7px 10px;
    background: var(--bg-well);
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius-sm);
    font-size: 13px;
    color: var(--text-secondary);
  }

  .syntax-strip code {
    color: var(--accent-strong);
    font-weight: 700;
    margin-right: 4px;
  }

  .refine-panel {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding-top: 8px;
    border-top: 1px solid var(--border-subtle);
  }

  .refine-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(125px, 1fr));
    gap: 8px;
  }

  .refine-toggles {
    display: flex;
    align-items: center;
    gap: 14px;
    flex-wrap: wrap;
  }

  .source-filter {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .source-checks {
    display: flex;
    flex-wrap: wrap;
    gap: 6px 14px;
  }

  .empty-cell {
    padding: 28px 16px !important;
    text-align: center;
  }

  .empty-state {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 8px;
    color: var(--text-secondary);
    font-size: 13px;
    font-weight: 500;
  }

  .src-err {
    color: var(--le-color);
  }

  .magnet-actions {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }

  /* ---------------- Fresh releases panel ---------------- */
  .fresh-panel-modern {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 12px;
    background: var(--bg-plate);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
  }

  .fresh-modern-head {
    display: flex;
    align-items: center;
    gap: 8px 12px;
    flex-wrap: wrap;
  }

  .fresh-title {
    margin: 0;
    font-size: 14px;
    font-weight: 600;
    color: var(--text-primary);
  }

  .fresh-windows {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    padding: 2px;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--bg-well);
  }

  .fresh-win-btn {
    border: 0;
    background: transparent;
    padding: 4px 10px;
    border-radius: var(--radius-sm);
    color: var(--text-secondary);
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
    white-space: nowrap;
  }

  .fresh-win-btn:hover {
    color: var(--text-primary);
    background: var(--bg-plate-raised);
  }

  .fresh-win-btn.active {
    background: var(--accent-dim);
    color: var(--accent-strong);
    box-shadow: inset 0 0 0 1px var(--accent-border);
  }

  .fresh-cats,
  .fresh-subcats {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
  }

  .fresh-subcats {
    padding-top: 10px;
    border-top: 1px solid var(--border-subtle);
  }

  .fresh-sub-label {
    font-size: 13px;
    font-weight: 600;
    color: var(--text-muted);
    margin-right: 2px;
  }

  .fresh-chip {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    padding: 4px 10px;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-secondary);
    font-size: 13px;
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .fresh-chip:hover {
    color: var(--text-primary);
    background: var(--bg-plate-raised);
  }

  .fresh-chip.active {
    background: var(--accent-dim);
    border-color: var(--accent-border);
    color: var(--text-primary);
    font-weight: 600;
  }

  .fresh-count {
    font-size: 13px;
    font-weight: 600;
    color: var(--text-muted);
    font-variant-numeric: tabular-nums;
  }

  .fresh-chip.active .fresh-count {
    color: var(--text-secondary);
  }

  .fresh-retro-body {
    gap: 6px;
  }

  .fresh-retro-row {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 3px 8px;
    font-size: 13px;
    font-weight: 600;
  }

  /* ---------------- Retro Underground Scene Tracker ---------------- */
  .retro-index {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .retro-source-readout {
    display: inline-flex;
    align-items: center;
    gap: 10px;
    font-size: 13px;
    font-weight: 600;
    flex-wrap: wrap;
    padding: 3px 0;
  }

  .r-src-item {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    color: #dbe3ee;
  }

  .r-ok { color: #54e87e; }
  .r-err { color: #ff6e63; }
  .r-dim { color: #b6c3d9; }

  .retro-query-body {
    padding: 9px 10px;
    display: flex;
    flex-direction: column;
    gap: 8px;
    background: var(--bg-plate);
  }

  .retro-search-row {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }

  .retro-input-wrap {
    flex: 1;
    min-width: 220px;
  }

  .retro-search-input {
    height: 28px;
    font-size: 13px;
    padding: 0 10px;
    border-color: var(--border-strong);
  }

  .retro-search-input:focus {
    border-color: var(--accent);
    box-shadow: 0 0 0 1px var(--accent), inset 0 1px 3px rgba(0, 0, 0, 0.72);
  }

  .retro-search-btn {
    height: 28px;
    padding: 0 12px;
    font-size: 13px;
  }

  .retro-check {
    font-size: 13px;
    font-weight: 500;
    color: var(--text-secondary);
  }

  .retro-bracket-btn {
    border: 0;
    background: transparent;
    padding: 2px 4px;
    color: var(--text-secondary);
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
    white-space: nowrap;
  }

  .retro-bracket-btn:hover:not(:disabled) {
    color: var(--accent-strong);
  }

  .retro-bracket-btn:disabled {
    opacity: 0.4;
    cursor: not-allowed;
  }

  .retro-filter-strip {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding-top: 2px;
  }

  .retro-brackets .field-label,
  .fresh-retro-row .field-label {
    min-width: 76px;
    font-family: var(--font-sans);
    font-weight: 600;
  }

  .retro-brackets {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 3px;
  }

  .rk-chip {
    border: 1px solid transparent;
    background: transparent;
    padding: 3px 6px;
    font-family: var(--font-sans);
    font-variant-numeric: tabular-nums;
    font-size: 13px;
    font-weight: 600;
    color: var(--text-secondary);
    border-radius: 1px;
    cursor: pointer;
    white-space: nowrap;
  }

  .rk-chip:hover {
    color: var(--text-primary);
    background: var(--bg-plate-raised);
    border-color: var(--border);
  }

  .rk-chip.active {
    background: var(--accent-dim);
    border-color: var(--accent-border);
    color: var(--text-primary);
  }

  .rk-chip.disabled-src:not(.active) {
    color: var(--text-muted);
  }

  .retro-subcats {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 3px;
    padding: 4px 6px;
    background: var(--bg-well);
    border: 1px solid var(--border);
    border-radius: 1px;
  }

  .rk-sub {
    border: 0;
    background: transparent;
    padding: 2px 6px;
    font-family: var(--font-sans);
    font-variant-numeric: tabular-nums;
    font-size: 13px;
    font-weight: 600;
    color: var(--text-secondary);
    cursor: pointer;
  }

  .rk-sub:hover {
    color: var(--text-primary);
  }

  .rk-sub.active {
    color: var(--amber-text);
  }

  /* 9-column underground scene table */
  .scene-table-wrap {
    border: 1px solid var(--border-strong);
    border-radius: 2px;
    background: var(--bg-well);
    overflow: hidden;
  }

  .scene-table {
    width: 100%;
    border-collapse: collapse;
    font-size: 13px;
  }

  .scene-table thead th {
    height: 26px;
    padding: 0 7px;
    background: var(--chrome-bar-bg);
    color: var(--chrome-bar-fg);
    border-top: 1px solid var(--chrome-bar-hi);
    border-bottom: 1px solid var(--chrome-bar-seam);
    border-right: 1px solid var(--chrome-bar-seam);
    font-family: var(--font-display);
    font-size: 13px;
    font-weight: 700;
    letter-spacing: 0.04em;
    text-transform: uppercase;
    text-align: left;
    white-space: nowrap;
    user-select: none;
  }

  .scene-table thead th:last-child {
    border-right: 0;
  }

  .scene-table thead th.right,
  .scene-table tbody td.right {
    text-align: right;
  }

  .scene-table thead th.center,
  .scene-table tbody td.center {
    text-align: center;
  }

  .scene-table thead .sort-btn:hover,
  .scene-table thead .sort-btn.active {
    color: #092044;
  }

  .scene-table tbody tr {
    height: 32px;
    background: var(--bg-well);
  }

  .scene-table tbody tr:nth-child(even) {
    background: var(--bg-well-alt);
  }

  .scene-table tbody tr:hover {
    background: var(--bg-well-hover);
  }

  .scene-table tbody tr.active-row {
    background: var(--bg-well-active);
    box-shadow: inset 3px 0 0 var(--accent);
  }

  .scene-table tbody td {
    padding: 4px 7px;
    border-bottom: 1px solid var(--table-grid);
    border-right: 1px solid var(--table-grid);
    vertical-align: middle;
    white-space: nowrap;
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-weight: 500;
    font-variant-numeric: tabular-nums;
  }

  .scene-table tbody td:last-child {
    border-right: 0;
  }

  .scene-table tbody tr:last-child td {
    border-bottom: 0;
  }

  .scene-table tbody .scene-rel-cell {
    white-space: normal;
    min-width: 240px;
    max-width: 720px;
  }

  .scene-rel-link {
    color: var(--text-primary);
    font-weight: 600;
    font-size: 14px;
    line-height: 1.35;
    word-break: break-word;
  }

  .scene-rel-link:hover {
    color: var(--amber-text);
    text-decoration: none;
  }

  .scene-table tbody tr.active-row .scene-rel-link {
    color: var(--amber-text);
  }

  .tag-new {
    margin-left: 6px;
    font-size: 12px;
    color: var(--amber-text);
    font-weight: 700;
  }

  @media (min-width: 761px) {
    .tag-dht.mobile-only { display: none; }
  }

  .tag-dht {
    margin-left: 5px;
    font-size: 12px;
    color: var(--accent-strong);
    font-weight: 700;
  }

  .scene-table tbody td:is(.src-code, .size-val, .se-val, .le-val) {
    font-weight: 600;
    color: var(--text-primary);
  }

  .scene-table tbody td.se-val {
    color: var(--se-color);
  }

  .scene-table tbody td.le-val {
    color: var(--le-color);
  }

  .dl-btns {
    display: inline-flex;
    align-items: center;
    gap: 3px;
  }

  .dl-push {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 20px;
    padding: 0;
    border: 1px solid var(--bevel-btn-border);
    border-radius: 1px;
    background: var(--bevel-btn-bg);
    color: var(--bevel-btn-fg);
    font-size: 12px;
    font-weight: 700;
    line-height: 1;
    cursor: pointer;
    text-decoration: none;
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.85), inset 0 -1px 0 rgba(0, 0, 0, 0.35);
  }

  .dl-push:hover {
    background: var(--bevel-btn-hover);
    color: #091322;
    text-decoration: none;
  }

  .dl-push:active {
    transform: translateY(1px);
  }

  .dl-push.copied {
    background: var(--se-color);
    border-color: #167a34;
    color: #081c0d;
  }

  .scene-table-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 4px 10px;
    background: var(--bg-plate);
    border-bottom: 1px solid var(--border);
    color: var(--text-secondary);
    font-size: 13px;
    flex-wrap: wrap;
  }

  .scene-table-foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 5px 10px;
    background: var(--bg-plate);
    border-top: 1px solid var(--border);
    font-size: 13px;
    color: var(--text-secondary);
    flex-wrap: wrap;
  }

  .scene-pager {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }

  /* Bottom DHT / PRE WIRE strip */
  .wire-panel {
    padding: 0 !important;
  }

  .wire-bar {
    width: 100%;
    height: 24px;
    padding: 0 10px;
    border: 0;
    border-bottom: 1px solid #0e131b;
    background: var(--panel-bar-bg);
    color: var(--panel-bar-fg);
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.2);
    display: flex;
    align-items: center;
    justify-content: space-between;
    cursor: pointer;
  }

  .wire-title {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    font-family: var(--font-display);
    font-size: 13px;
    font-weight: 700;
    letter-spacing: 0.05em;
    text-transform: uppercase;
  }

  .wire-count {
    font-size: 12px;
    color: #9bb0ca;
    font-weight: 400;
  }

  .wire-toggle {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 12px;
    color: #cbd5e1;
  }

  .wire-body {
    background: var(--bg-input);
    padding: 0 10px;
    display: flex;
    flex-direction: column;
    font-size: 13px;
    font-weight: 600;
    line-height: 24px;
    max-height: 72px;
    overflow-y: auto;
    scroll-snap-type: y proximity;
  }

  .wire-line {
    display: flex;
    flex-shrink: 0;
    scroll-snap-align: start;
    align-items: baseline;
    gap: 5px;
    color: var(--text-secondary);
    text-decoration: none;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }

  .wire-line:hover {
    color: var(--amber-text);
    text-decoration: none;
    background: var(--bg-well-hover);
  }

  .wire-ts { color: var(--text-secondary); flex-shrink: 0; }
  .wire-src { color: var(--accent-strong); flex-shrink: 0; }
  .wire-src.dht { color: var(--amber-text); }
  .wire-name { color: var(--text-primary); font-weight: 600; overflow: hidden; text-overflow: ellipsis; }
  .wire-line:hover .wire-name { color: var(--amber-text); }
  .wire-sep { color: var(--text-secondary); flex-shrink: 0; }
  .wire-meta { color: var(--text-secondary); flex-shrink: 0; }
  .wire-se { color: var(--se-color); flex-shrink: 0; }
  .wire-le { color: var(--le-color); flex-shrink: 0; }
  .wire-note { color: var(--text-muted); flex-shrink: 0; }
  .wire-empty { color: var(--text-muted); }

  /* ---------------- Modern High-Density Tracker ---------------- */
  .modern-index {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .modern-search-bar {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }

  .modern-search-wrap {
    position: relative;
    flex: 1;
    min-width: 240px;
    display: flex;
    align-items: center;
  }

  .search-icon {
    position: absolute;
    left: 11px;
    color: var(--text-muted);
    display: inline-flex;
    pointer-events: none;
  }

  .modern-search-input {
    height: 36px;
    font-size: 14px;
    padding-left: 34px;
    padding-right: 36px;
    border-radius: var(--radius-md);
    background: var(--bg-plate);
  }

  .search-kbd {
    position: absolute;
    right: 8px;
    pointer-events: none;
  }

  .modern-refine-card {
    padding: 12px;
    background: var(--bg-plate);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
  }

  .modern-timing-strip {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px 18px;
    flex-wrap: wrap;
    padding: 8px 12px;
    background: var(--bg-plate);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    font-size: 13px;
  }

  .timing-left,
  .timing-right {
    display: inline-flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px 14px;
  }

  .timing-item {
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }

  .timing-slug,
  .timing-crawler {
    color: var(--text-primary);
  }

  .timing-val {
    color: var(--text-secondary);
  }

  .modern-timing-strip .muted {
    color: var(--text-secondary);
  }

  .timing-slug {
    font-weight: 600;
  }

  .modern-table-card {
    background: var(--bg-well);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    overflow: hidden;
  }

  .modern-table-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 7px 12px;
    background: var(--bg-plate);
    border-bottom: 1px solid var(--border);
    flex-wrap: wrap;
  }

  .modern-table {
    width: 100%;
    border-collapse: collapse;
    font-size: 13px;
  }

  .modern-table thead th {
    text-align: left;
    padding: 9px 12px;
    font-family: var(--font-mono);
    font-size: 13px;
    font-weight: 700;
    letter-spacing: 0.04em;
    color: var(--text-secondary);
    background: var(--bg-plate);
    border-bottom: 1px solid var(--border);
    white-space: nowrap;
    user-select: none;
  }

  .modern-table thead th.right,
  .modern-table tbody td.right {
    text-align: right;
  }

  .modern-table tbody tr {
    border-bottom: 1px solid var(--border-subtle);
    transition: background-color var(--dur-fast) var(--ease);
  }

  .modern-table tbody tr:last-child {
    border-bottom: 0;
  }

  .modern-table tbody tr:hover {
    background: var(--bg-well-hover);
  }

  .modern-table tbody tr.active-row {
    background: var(--bg-well-active);
    box-shadow: inset 2px 0 0 var(--accent);
  }

  .modern-table tbody td {
    padding: 7px 12px;
    vertical-align: middle;
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-weight: 500;
    font-variant-numeric: tabular-nums;
  }

  .modern-rel-cell {
    min-width: 240px;
    max-width: 680px;
  }

  .modern-rel-title {
    color: var(--text-primary);
    font-weight: 600;
    font-size: 14px;
    line-height: 1.35;
    word-break: break-word;
    display: inline-block;
  }

  .modern-rel-title:hover {
    color: var(--accent-strong);
    text-decoration: underline;
  }

  .virus-flag {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    vertical-align: middle;
    margin-left: 6px;
    color: #e53935;
    cursor: help;
    line-height: 0;
  }

  .virus-flag :global(svg) {
    width: 16px;
    height: 16px;
  }

  .modern-rel-sub {
    font-family: var(--font-sans);
    font-size: 13px;
    font-weight: 500;
    font-variant-numeric: tabular-nums;
    color: var(--text-secondary);
    display: flex;
    align-items: center;
    gap: 5px;
    margin-top: 2px;
    flex-wrap: wrap;
  }

  /* Source slug in subline only when SOURCE column is hidden (<=1080px, global .hide-md). */
  @media (min-width: 1081px) {
    .modern-src-sub {
      display: none;
    }
  }

  .accent-txt {
    color: var(--accent-strong);
  }

  .icon-action {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 26px;
    height: 26px;
    border-radius: var(--radius-sm);
    border: 0;
    background: transparent;
    color: var(--text-muted);
    cursor: pointer;
    text-decoration: none;
    transition: color var(--dur-fast) var(--ease), background-color var(--dur-fast) var(--ease);
  }

  .icon-action:hover {
    color: var(--text-primary);
    background: var(--bg-plate-raised);
    text-decoration: none;
  }

  .icon-action.copied {
    color: var(--se-color);
  }

  .results-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 0 2px;
    flex-wrap: wrap;
  }

  .pager {
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }

  @media (max-width: 760px) {
    .fresh-retro-row {
      gap: 4px;
    }

    .fresh-retro-row .field-label {
      min-width: 0;
    }

    /* Keep all sort controls, release names and magnet actions within reach. */
    table, thead, tbody {
      display: block;
    }

    thead tr, tbody tr {
      display: flex;
      flex-wrap: wrap;
      align-items: center;
    }

    thead th:not(:has(button)) {
      display: none;
    }

    :is(.scene-table, .modern-table) thead tr th:has(button) {
      display: flex;
      flex: 1 0 max-content;
      justify-content: center;
      align-items: center;
      min-height: 32px;
      padding: 4px;
    }

    :is(.scene-table, .modern-table) tbody tr {
      height: auto;
      gap: 6px 10px;
      padding: 8px;
      border-bottom: 1px solid var(--border);
    }

    :is(.scene-table, .modern-table) tbody tr td {
      border: 0;
      padding: 0;
    }

    .scene-table tbody .scene-rel-cell,
    .modern-rel-cell {
      min-width: 0;
      flex: 1 1 calc(100% - 90px);
    }

    tbody td:last-child {
      margin-left: auto;
    }

    tbody td.empty-cell {
      width: 100%;
    }

    .se-val::before { content: 'SE '; }
    .le-val::before { content: 'LE '; }

    .wire-line .wire-sep, .wire-meta, .wire-se, .wire-le {
      display: none;
    }

    .retro-input-wrap, .modern-search-wrap {
      min-width: 0;
      flex-basis: 55%;
    }

    .dl-push {
      width: 26px;
      height: 24px;
      font-size: 13px;
    }
  }
</style>
