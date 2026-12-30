<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import CategorySelect from '../components/CategorySelect.svelte';
  import Icon from '../components/Icon.svelte';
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
    DhtStatsSnapshot,
    MetaResponse,
    SearchEvent,
    SourceStatus,
    TorrentSummaryDto,
    TorrentsListResponse,
  } from '../lib/types';

  interface Props {
    meta: MetaResponse | null;
    dhtStats?: DhtStatsSnapshot | null;
  }

  let { meta, dhtStats = null }: Props = $props();

  const modern = $derived(isModernTheme(themeState.current));

  type SortCol = 'relevance' | 'seeders' | 'size' | 'age';

  function readParams(search: string) {
    const p = new URLSearchParams(search);
    const sourcesRaw = p.get('sources') || '';
    const sources = sourcesRaw
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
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
      includeDht: p.get('include_dht') === 'true' || p.get('include_dht') === '1',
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

  const initSearch = router.search;
  const init = readParams(initSearch);

  let q = $state(init.q);
  let category = $state(init.category);
  let selectedSources = $state<string[]>(init.sources);
  let includeDht = $state(init.includeDht);
  let namesOnly = $state(init.namesOnly);
  let minSize = $state(init.minSize);
  let maxSize = $state(init.maxSize);
  let minSeeders = $state(init.minSeeders);
  let maxSeeders = $state(init.maxSeeders);
  let minAge = $state(init.minAge);
  let maxAge = $state(init.maxAge);
  let sort = $state<SortCol>(init.sort);
  let dir = $state<'asc' | 'desc'>(init.dir);
  let page = $state(init.page);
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

  let items = $state<TorrentSummaryDto[]>([]);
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
  let searchInputEl = $state<HTMLInputElement | null>(null);
  let mounted = false;

  const totalPages = $derived(Math.max(1, Math.ceil(total / limit)));
  const activeFilterCount = $derived(
    (category ? 1 : 0) +
      selectedSources.length +
      (includeDht ? 1 : 0) +
      (namesOnly ? 1 : 0) +
      (minSize ? 1 : 0) +
      (maxSize ? 1 : 0) +
      (minSeeders ? 1 : 0) +
      (maxSeeders ? 1 : 0) +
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

  const enabledSourceCount = $derived(
    meta ? meta.sources.filter((s) => s.enabled && s.slug !== 'dht').length : 0,
  );
  const totalSourceCount = $derived(
    meta ? meta.sources.filter((s) => s.slug !== 'dht').length : 0,
  );
  const indexedTotal = $derived(
    includeDht ? (meta?.counts.total ?? 0) : (meta?.counts.non_dht ?? 0),
  );

  function buildSearchParams(): URLSearchParams {
    const p = new URLSearchParams();
    if (q.trim()) p.set('q', q.trim());
    if (category) p.set('category', category);
    if (selectedSources.length > 0) p.set('sources', selectedSources.join(','));
    if (includeDht) p.set('include_dht', 'true');
    if (namesOnly) p.set('in', 'name');
    if (minSize.trim()) p.set('min_size', minSize.trim());
    if (maxSize.trim()) p.set('max_size', maxSize.trim());
    if (minSeeders.trim()) p.set('min_seeders', minSeeders.trim());
    if (maxSeeders.trim()) p.set('max_seeders', maxSeeders.trim());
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
    sseActive = false;
  }

  function scheduleRequery() {
    if (requeryTimer !== null) return;
    requeryTimer = window.setTimeout(() => {
      requeryTimer = null;
      void fetchTorrents(false);
    }, 260);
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

  async function fetchTorrents(allowStartSse: boolean) {
    if (fetchAbort) {
      fetchAbort.abort();
    }
    const ctrl = new AbortController();
    fetchAbort = ctrl;

    const params = buildSearchParams();
    const qs = params.toString();
    lastWrittenSearch = qs ? `?${qs}` : '';
    replaceSearch(qs);
    params.set('limit', String(limit));

    loading = true;
    error = null;

    try {
      const res = await apiFetch<TorrentsListResponse>(`/api/v1/torrents?${params.toString()}`, {
        signal: ctrl.signal,
      });
      if (ctrl.signal.aborted) return;
      items = res.items;
      total = res.total;
      if (activeIndex >= items.length) {
        activeIndex = items.length > 0 ? 0 : -1;
      }

      if (allowStartSse) {
        const trimmed = q.trim();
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
      if (ctrl.signal.aborted) return;
      error = err instanceof ApiError ? err.message : 'Failed to load torrents';
    } finally {
      if (!ctrl.signal.aborted) {
        loading = false;
      }
    }
  }

  function submitSearch(e?: SubmitEvent) {
    e?.preventDefault();
    page = 1;
    lastSseKey = '';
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
    if (selectedSources.includes(slug)) {
      selectedSources = selectedSources.filter((s) => s !== slug);
    } else {
      selectedSources = [...selectedSources, slug];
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

  function resetFilters() {
    category = '';
    selectedSources = [];
    includeDht = false;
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

    if (e.key === '/' && !isTyping && !e.metaKey && !e.ctrlKey && !e.altKey) {
      e.preventDefault();
      searchInputEl?.focus();
      searchInputEl?.select();
      return;
    }

    if (isTyping || e.metaKey || e.ctrlKey || e.altKey || items.length === 0) return;

    if (e.key === 'j') {
      e.preventDefault();
      activeIndex = activeIndex < items.length - 1 ? activeIndex + 1 : 0;
    } else if (e.key === 'k') {
      e.preventDefault();
      activeIndex = activeIndex > 0 ? activeIndex - 1 : items.length - 1;
    } else if (e.key === 'Enter' && activeIndex >= 0 && items[activeIndex]) {
      e.preventDefault();
      navigate(`/torrents/${items[activeIndex].id}`);
    } else if (e.key === 'c' && activeIndex >= 0 && items[activeIndex]) {
      e.preventDefault();
      void copyMagnet(items[activeIndex]);
    }
  }

  function ledClassForStatus(status: SourceStatus['status']): string {
    if (status === 'done') return 'ok';
    if (status === 'cached') return 'cached';
    if (status === 'fetching') return 'fetching';
    if (status === 'queued') return 'queued';
    return 'error';
  }

  function applySearchString(searchStr: string) {
    const next = readParams(searchStr);
    q = next.q;
    category = next.category;
    selectedSources = next.sources;
    includeDht = next.includeDht;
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
    if (requeryTimer !== null) window.clearTimeout(requeryTimer);
  });
</script>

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
          <input type="checkbox" bind:checked={namesOnly} onchange={applyFilterChange} />
          <span>Names only</span>
        </label>
        <label class="checkbox-row">
          <input type="checkbox" bind:checked={includeDht} onchange={applyFilterChange} />
          <span>Include DHT</span>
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
              <span>{src.name}</span>
              {#if !src.enabled}
                <span class="muted mono" style="font-size: 11px">off</span>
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
    <form class="modern-search-bar" onsubmit={submitSearch}>
      <div class="modern-search-wrap">
        <span class="search-icon"><Icon name="search" size={15} /></span>
        <input
          bind:this={searchInputEl}
          class="input modern-search-input"
          type="search"
          placeholder="Search torrents, infohashes, or tags..."
          aria-label="Search torrents"
          bind:value={q}
        />
        <span class="search-kbd hide-sm" title="Focus search"><kbd class="kbd">/</kbd></span>
      </div>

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

    <!-- Inline live-source timing strip -->
    <div class="modern-timing-strip mono" aria-live="polite">
      <div class="timing-left">
        {#if sourceStatuses.length > 0}
          {#each sourceStatuses as src (src.slug)}
            <span class="timing-item" title={src.error ? src.error : `${src.name}: ${src.status}`}>
              <span class="led {ledClassForStatus(src.status)}"></span>
              <span class="timing-slug">{src.slug}</span>
              {#if src.status === 'done' || src.status === 'cached'}
                <span class="timing-val">+{src.indexed}</span>
                <span class="muted">{src.latency_ms}ms</span>
              {:else if src.status === 'error' || src.status === 'timed_out'}
                <span class="src-err">{src.status === 'timed_out' ? 'timeout' : 'err'}</span>
              {:else}
                <span class="muted">{src.status}</span>
              {/if}
            </span>
          {/each}
        {:else if meta}
          {#each meta.sources.filter((s) => s.slug !== 'dht') as src (src.id)}
            <span class="timing-item" title={`${src.name}: ${src.count} indexed`}>
              <span class={['led', src.enabled ? 'ok' : 'off']}></span>
              <span class="timing-slug">{src.slug}</span>
              <span class="muted">{formatNumber(src.count)}</span>
            </span>
          {/each}
        {/if}
      </div>

      <div class="timing-right">
        <span class={['led', dhtStats?.running ? 'ok' : 'off']}></span>
        <span class="timing-crawler">dht crawler</span>
        <span class="muted">{formatNumber(indexedTotal)} indexed</span>
      </div>
    </div>

    {#if error}
      <div class="alert alert-error" role="alert">
        <Icon name="alert-triangle" size={16} />
        <span>{error}</span>
      </div>
    {/if}

    <!-- Modern High-Density Borderless-Vertical Table -->
    <div class="modern-table-card">
      <div class="table-scroll">
        <table class="modern-table">
          <thead>
            <tr>
              <th style="width: 72px">CAT</th>
              <th>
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
              </th>
              <th class="hide-md" style="width: 96px">SOURCE</th>
              <th class="right" style="width: 92px">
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
              </th>
              <th class="right" style="width: 112px">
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
              </th>
              <th class="right hide-sm" style="width: 66px">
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
              </th>
              <th class="right" style="width: 76px">MAGNET</th>
            </tr>
          </thead>
          <tbody>
            {#if loading && items.length === 0}
              <tr>
                <td colspan="7" class="empty-cell muted">Loading index...</td>
              </tr>
            {:else if items.length === 0}
              <tr>
                <td colspan="7" class="empty-cell">
                  <div class="empty-state">
                    <Icon name="search" size={18} />
                    <span>No indexed torrents match the current query</span>
                    {#if activeFilterCount > 0}
                      <button type="button" class="btn btn-sm" onclick={resetFilters}>Clear filters</button>
                    {/if}
                  </div>
                </td>
              </tr>
            {:else}
              {#each items as item, idx (item.id)}
                <tr
                  class={[idx === activeIndex && 'active-row']}
                  onclick={() => (activeIndex = idx)}
                >
                  <td>
                    <span class="scene-badge modern tone-{sceneBadge(item.category_id, item.category).tone}" title="{item.category} ({item.category_id})">
                      {sceneBadge(item.category_id, item.category).short}
                    </span>
                  </td>
                  <td class="modern-rel-cell">
                    <a
                      href={`/torrents/${item.id}`}
                      class="modern-rel-title"
                      onclick={(e) => {
                        e.preventDefault();
                        navigate(`/torrents/${item.id}`);
                      }}
                    >
                      {item.name}
                    </a>
                    <div class="modern-rel-sub mono">
                      <span>hash:{item.magnet_hash.slice(0, 16)}</span>
                      <span class="muted">·</span>
                      <span>{item.source_slug}</span>
                      {#if item.file_count > 1}
                        <span class="muted">·</span>
                        <span>{item.file_count} files</span>
                      {/if}
                      {#if item.is_dht}
                        <span class="muted">·</span>
                        <span class="accent-txt">dht</span>
                      {/if}
                    </div>
                  </td>
                  <td class="hide-md muted mono" style="font-size: 12px">{item.source_slug}</td>
                  <td class="right mono" style="font-size: 12px; white-space: nowrap">{formatBytes(item.size_in_bytes)}</td>
                  <td class="right">
                    <SwarmBar seeders={item.seeders} leechers={item.leechers} compact />
                  </td>
                  <td class="right mono muted hide-sm" style="font-size: 12px; white-space: nowrap">
                    {formatRelativeAge(item.published_at)}
                  </td>
                  <td class="right">
                    <div class="magnet-actions">
                      {#if sanitizeMagnetUrl(item.magnet_url)}
                        <a
                          class="icon-action"
                          href={sanitizeMagnetUrl(item.magnet_url)}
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
      <span class="mono muted" style="font-size: 11px">
        {formatNumber(total)} {total === 1 ? 'match' : 'matches'}
        {#if sseActive} · querying live sources{/if}
      </span>

      {#if totalPages > 1}
        <nav class="pager" aria-label="Pagination">
          <button type="button" class="btn btn-sm" disabled={page <= 1} onclick={() => goPage(page - 1)}>
            Previous
          </button>
          <span class="mono muted" style="font-size: 11px">Page {page} / {totalPages}</span>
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
    <!-- Full-Width Bordered MAGNET.QUERY // SEARCH & FILTER Box -->
    <section class="panel" aria-label="Search and filter">
      <div class="panel-bar">
        <h2 class="panel-bar-title">
          <span class="amber-sq" aria-hidden="true"></span>
          <span>MAGNET.QUERY // SEARCH &amp; FILTER</span>
        </h2>

        <div class="retro-live-readout mono" aria-live="polite">
          {#if sourceStatuses.length > 0}
            {#each sourceStatuses as src (src.slug)}
              <span class="r-live-item" title={src.error ? src.error : `${src.name}: ${src.status}`}>
                <span class="led {ledClassForStatus(src.status)}"></span>
                <span>{src.slug}</span>
                {#if src.status === 'done' || src.status === 'cached'}
                  <span class="r-ok">+{src.indexed}</span>
                {:else if src.status === 'error' || src.status === 'timed_out'}
                  <span class="r-err">{src.status === 'timed_out' ? 'to' : 'err'}</span>
                {:else}
                  <span class="r-dim">...</span>
                {/if}
              </span>
            {/each}
          {:else if meta}
            {#each meta.sources.filter((s) => s.slug !== 'dht').slice(0, 6) as src (src.id)}
              <span class="r-live-item" title={`${src.name}: ${src.enabled ? 'enabled' : 'disabled'}`}>
                <span class={['led', src.enabled ? 'ok' : 'off']}></span>
                <span>{src.slug}</span>
                <span class="r-dim">{formatNumber(src.count)}</span>
              </span>
            {/each}
          {:else}
            <span class="r-dim">SOURCES {enabledSourceCount}/{totalSourceCount}</span>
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
              placeholder="Query release, group, codec, or infohash ( / to focus )"
              aria-label="Search torrents"
              bind:value={q}
            />
          </div>

          <button type="submit" class="btn btn-bevel retro-search-btn" disabled={loading}>
            [ SEARCH ]
          </button>

          <label class="checkbox-row retro-check">
            <input type="checkbox" bind:checked={namesOnly} onchange={applyFilterChange} />
            <span>Names Only</span>
          </label>

          <label class="checkbox-row retro-check">
            <input type="checkbox" bind:checked={includeDht} onchange={applyFilterChange} />
            <span>+ DHT</span>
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
            <button
              type="button"
              class={['rk-chip', !category && 'active']}
              onclick={() => setCategoryFilter('')}
            >
              [ALL]
            </button>
            {#if meta}
              {#each meta.categories as cat (cat.id)}
                <button
                  type="button"
                  class={['rk-chip', selectedRootCat?.id === cat.id && 'active']}
                  onclick={() => setCategoryFilter(String(cat.id))}
                >
                  [{cat.name.toUpperCase()} {cat.count}]
                </button>
              {/each}
            {/if}
          </div>

          {#if meta && meta.sources.length > 0}
            <div class="retro-brackets retro-src-brackets" role="group" aria-label="Source filter">
              <button
                type="button"
                class={['rk-chip', selectedSources.length === 0 && 'active']}
                onclick={clearSources}
              >
                [ALL]
              </button>
              {#each meta.sources as src (src.id)}
                <button
                  type="button"
                  class={['rk-chip', selectedSources.includes(src.slug) && 'active', !src.enabled && 'disabled-src']}
                  title={`${src.name} (${formatNumber(src.count)} indexed)`}
                  onclick={() => toggleSource(src.slug)}
                >
                  [{shortSourceCode(src.slug, src.name)}]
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
              onclick={() => setCategoryFilter(String(selectedRootCat.id))}
            >
              [ALL {selectedRootCat.name.toUpperCase()}]
            </button>
            {#each selectedRootCat.children as child (child.id)}
              <button
                type="button"
                class={['rk-sub', category === String(child.id) && 'active']}
                onclick={() => setCategoryFilter(String(child.id))}
              >
                [{child.name.split('/')[1]?.toUpperCase() ?? child.name.toUpperCase()} {child.count}]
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

    {#if error}
      <div class="alert alert-error" role="alert">
        <Icon name="alert-triangle" size={16} />
        <span>{error}</span>
      </div>
    {/if}

    <!-- Full-Width 9-Column Classic Underground Scene Table -->
    <section class="scene-table-wrap">
      <div class="table-scroll">
        <table class="scene-table">
          <thead>
            <tr>
              <th class="center" style="width: 78px">TYPE</th>
              <th>
                <button
                  type="button"
                  class={['sort-btn', sort === 'relevance' && 'active']}
                  onclick={() => changeSort('relevance')}
                >
                  <span>RELEASE NAME // INFO</span>
                  {#if sort === 'relevance'}
                    <span>{dir === 'asc' ? '▲' : '▼'}</span>
                  {/if}
                </button>
              </th>
              <th class="right hide-md" style="width: 54px">FILES</th>
              <th class="center hide-sm" style="width: 62px">SRC</th>
              <th class="right hide-sm" style="width: 66px">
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
              </th>
              <th class="right" style="width: 82px">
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
              </th>
              <th class="right" style="width: 64px">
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
              </th>
              <th class="right hide-sm" style="width: 58px">LE</th>
              <th class="center" style="width: 56px">DL</th>
            </tr>
          </thead>
          <tbody>
            {#if loading && items.length === 0}
              <tr>
                <td colspan="9" class="empty-cell muted mono">QUERYING INDEX...</td>
              </tr>
            {:else if items.length === 0}
              <tr>
                <td colspan="9" class="empty-cell">
                  <div class="empty-state mono">
                    <span>[ NO MATCHING RELEASES ]</span>
                    {#if activeFilterCount > 0}
                      <button type="button" class="btn btn-sm btn-bevel" onclick={resetFilters}>[ CLEAR FILTERS ]</button>
                    {/if}
                  </div>
                </td>
              </tr>
            {:else}
              {#each items as item, idx (item.id)}
                <tr
                  class={[idx === activeIndex && 'active-row']}
                  onclick={() => (activeIndex = idx)}
                >
                  <td class="center">
                    <span class="scene-badge tone-{sceneBadge(item.category_id, item.category).tone}" title="{item.category} ({item.category_id})">
                      {sceneBadge(item.category_id, item.category).label}
                    </span>
                  </td>
                  <td class="scene-rel-cell">
                    <a
                      href={`/torrents/${item.id}`}
                      class="scene-rel-link"
                      onclick={(e) => {
                        e.preventDefault();
                        navigate(`/torrents/${item.id}`);
                      }}
                    >
                      {item.name}
                    </a>
                    {#if isFresh(item.published_at)}
                      <span class="tag-new mono">[NEW]</span>
                    {/if}
                    {#if item.is_dht}
                      <span class="tag-dht mono">[DHT]</span>
                    {/if}
                  </td>
                  <td class="right mono muted hide-md">{item.file_count || 1}</td>
                  <td class="center mono hide-sm src-code">{shortSourceCode(item.source_slug, item.source)}</td>
                  <td class="right mono muted hide-sm">{formatRelativeAge(item.published_at)}</td>
                  <td class="right mono size-val">{formatBytes(item.size_in_bytes)}</td>
                  <td class="right mono se-val">{item.seeders !== null ? formatNumber(item.seeders) : '—'}</td>
                  <td class="right mono le-val hide-sm">{item.leechers !== null ? formatNumber(item.leechers) : '—'}</td>
                  <td class="center">
                    <div class="dl-btns">
                      {#if sanitizeMagnetUrl(item.magnet_url)}
                        <a
                          class="dl-push mono"
                          href={sanitizeMagnetUrl(item.magnet_url)}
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
          {#if sseActive} · [SSE ACTIVE]{/if}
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

    <!-- Collapsible Bottom LIVE DHT / PRE WIRE Strip -->
    <section class="panel wire-panel" aria-label="Live DHT and Pre Wire">
      <button
        type="button"
        class="wire-bar"
        aria-expanded={wireOpen}
        onclick={() => (wireOpen = !wireOpen)}
      >
        <span class="wire-title">
          <span class="amber-sq" aria-hidden="true"></span>
          <span>LIVE DHT / PRE WIRE</span>
          <span class="wire-count mono">[{meta?.wire?.length ?? 0}]</span>
        </span>
        <span class="wire-toggle mono">
          <span class="wire-dot" aria-hidden="true"></span>
          <span>{wireOpen ? '[-]' : '[+]'}</span>
        </span>
      </button>

      {#if wireOpen}
        <div class="wire-body mono">
          {#if meta && meta.wire && meta.wire.length > 0}
            {#each meta.wire.slice(0, 8) as entry (entry.id)}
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
    font-size: 11px;
    color: var(--text-secondary);
  }

  .syntax-strip code {
    color: var(--accent-strong);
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
    color: var(--text-muted);
    font-size: 12px;
  }

  .src-err {
    color: var(--le-color);
  }

  .magnet-actions {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }

  /* ---------------- Retro Underground Scene Tracker ---------------- */
  .retro-index {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .retro-live-readout {
    display: inline-flex;
    align-items: center;
    gap: 10px;
    font-size: 10.5px;
    flex-wrap: wrap;
    padding: 3px 0;
  }

  .r-live-item {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    color: #dbe3ee;
  }

  .r-ok { color: #54e87e; }
  .r-err { color: #ff6e63; }
  .r-dim { color: #95a3b8; }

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
    font-size: 12.5px;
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
    font-size: 11px;
  }

  .retro-check {
    font-size: 11.5px;
    color: var(--text-secondary);
  }

  .retro-bracket-btn {
    border: 0;
    background: transparent;
    padding: 2px 4px;
    color: var(--text-secondary);
    font-size: 11px;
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
    align-items: center;
    justify-content: space-between;
    gap: 8px 14px;
    flex-wrap: wrap;
    padding-top: 2px;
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
    padding: 2px 5px;
    font-family: var(--font-mono);
    font-size: 10.5px;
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

  .rk-chip.disabled-src {
    opacity: 0.5;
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
    padding: 1px 5px;
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--text-muted);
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
    font-size: 12px;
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
    font-size: 10.5px;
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
    height: 29px;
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
    padding: 3px 7px;
    border-bottom: 1px solid var(--table-grid);
    border-right: 1px solid var(--table-grid);
    vertical-align: middle;
    white-space: nowrap;
  }

  .scene-table tbody td:last-child {
    border-right: 0;
  }

  .scene-table tbody tr:last-child td {
    border-bottom: 0;
  }

  .scene-rel-cell {
    white-space: normal !important;
    min-width: 240px;
    max-width: 720px;
  }

  .scene-rel-link {
    color: var(--text-primary);
    font-weight: 500;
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
    font-size: 10px;
    color: var(--amber-text);
    font-weight: 400;
  }

  .tag-dht {
    margin-left: 5px;
    font-size: 10px;
    color: var(--accent-strong);
    font-weight: 400;
  }

  .src-code {
    font-size: 11px;
    color: var(--text-secondary);
  }

  .size-val {
    font-size: 11.5px;
    color: var(--text-primary);
  }

  .se-val {
    font-size: 11.5px;
    color: var(--se-color);
    font-weight: 700;
  }

  .le-val {
    font-size: 11.5px;
    color: var(--le-color);
    font-weight: 700;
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
    width: 19px;
    height: 18px;
    padding: 0;
    border: 1px solid var(--bevel-btn-border);
    border-radius: 1px;
    background: var(--bevel-btn-bg);
    color: var(--bevel-btn-fg);
    font-size: 10px;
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

  .scene-table-foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 5px 10px;
    background: var(--bg-plate);
    border-top: 1px solid var(--border);
    font-size: 10.5px;
    color: var(--text-secondary);
    flex-wrap: wrap;
  }

  .scene-pager {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }

  /* Bottom LIVE DHT / PRE WIRE strip */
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
    font-size: 10.5px;
    font-weight: 700;
    letter-spacing: 0.05em;
    text-transform: uppercase;
  }

  .wire-count {
    font-size: 10px;
    color: #9bb0ca;
    font-weight: 400;
  }

  .wire-toggle {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 10px;
    color: #cbd5e1;
  }

  .wire-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--amber);
    box-shadow: 0 0 0 1px rgba(0, 0, 0, 0.5);
  }

  .wire-body {
    background: var(--bg-input);
    padding: 6px 10px !important;
    display: flex;
    flex-direction: column;
    gap: 2px;
    font-size: 11px;
    line-height: 1.45;
  }

  .wire-line {
    display: flex;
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

  .wire-ts { color: var(--text-muted); flex-shrink: 0; }
  .wire-src { color: var(--accent-strong); flex-shrink: 0; }
  .wire-src.dht { color: var(--amber-text); }
  .wire-name { color: var(--text-primary); overflow: hidden; text-overflow: ellipsis; }
  .wire-line:hover .wire-name { color: var(--amber-text); }
  .wire-sep { color: var(--text-muted); flex-shrink: 0; }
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
    font-size: 11.5px;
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

  .modern-table-card {
    background: var(--bg-well);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    overflow: hidden;
  }

  .modern-table {
    width: 100%;
    border-collapse: collapse;
    font-size: 12.5px;
  }

  .modern-table thead th {
    text-align: left;
    padding: 9px 12px;
    font-family: var(--font-mono);
    font-size: 10.5px;
    letter-spacing: 0.04em;
    color: var(--text-muted);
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
    padding: 9px 12px;
    vertical-align: middle;
  }

  .modern-rel-cell {
    min-width: 240px;
    max-width: 680px;
  }

  .modern-rel-title {
    color: var(--text-primary);
    font-weight: 500;
    font-size: 13px;
    word-break: break-word;
    display: inline-block;
  }

  .modern-rel-title:hover {
    color: var(--accent-strong);
    text-decoration: underline;
  }

  .modern-rel-sub {
    font-size: 11px;
    color: var(--text-muted);
    display: flex;
    align-items: center;
    gap: 5px;
    margin-top: 2px;
    flex-wrap: wrap;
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
</style>
