<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import { isAdmin } from '../lib/auth.svelte';
  import { navigate } from '../lib/router.svelte';
  import type ApiKeysTabType from './admin/ApiKeysTab.svelte';
  import type SecurityTabType from './admin/SecurityTab.svelte';
  import type SourcesTabType from './admin/SourcesTab.svelte';
  import type StorageTabType from './admin/StorageTab.svelte';

  type AdminTab = 'sources' | 'keys' | 'storage' | 'security';

  interface LazyTabs {
    sources?: typeof SourcesTabType;
    keys?: typeof ApiKeysTabType;
    storage?: typeof StorageTabType;
    security?: typeof SecurityTabType;
  }

  interface Props {
    tab: AdminTab;
    onSourcesChanged?: () => void;
  }

  let { tab, onSourcesChanged }: Props = $props();

  const loadedTabs = $state<LazyTabs>({});
  const tabErrors = $state<Partial<Record<AdminTab, string>>>({});
  const pendingTabs = new Set<AdminTab>();

  const tabLoaders: Record<AdminTab, () => Promise<{ default: LazyTabs[AdminTab] }>> = {
    sources: () => import('./admin/SourcesTab.svelte'),
    keys: () => import('./admin/ApiKeysTab.svelte'),
    storage: () => import('./admin/StorageTab.svelte'),
    security: () => import('./admin/SecurityTab.svelte'),
  };

  function ensureTab(target: AdminTab) {
    if (loadedTabs[target] || pendingTabs.has(target)) return;
    pendingTabs.add(target);
    tabErrors[target] = undefined;
    tabLoaders[target]()
      .then((mod) => {
        (loadedTabs as Record<AdminTab, unknown>)[target] = mod.default;
      })
      .catch(() => {
        tabErrors[target] = 'Failed to load admin tab';
      })
      .finally(() => {
        pendingTabs.delete(target);
      });
  }

  $effect(() => {
    if (isAdmin()) {
      ensureTab(tab);
    }
  });
</script>

<div class="admin-page">
  <div class="admin-head">
    <div>
      <h1 class="page-title">Admin Console</h1>
      <div class="secondary" style="font-size: 13px; font-weight: 500">
        Manage scraper YAML definitions, API access, backups, and network policy
      </div>
    </div>
  </div>

  {#if !isAdmin()}
    <div class="panel">
      <div class="alert alert-error">
        <Icon name="lock" size={16} />
        <span>Administrator sign-in is required to access this console.</span>
      </div>
      <div style="margin-top: var(--sp-3)">
        <button type="button" class="btn btn-primary" onclick={() => navigate('/login')}>
          Sign in
        </button>
      </div>
    </div>
  {:else if tab === 'sources'}
    {#if loadedTabs.sources}
      <loadedTabs.sources {onSourcesChanged} />
    {:else if tabErrors.sources}
      <div class="alert alert-error" role="alert">
        <Icon name="alert-triangle" size={16} />
        <span>{tabErrors.sources}</span>
        <button type="button" class="btn btn-sm" onclick={() => ensureTab('sources')}>Retry</button>
      </div>
    {:else}
      <div class="panel"><div class="panel-body muted">Loading sources...</div></div>
    {/if}
  {:else if tab === 'keys'}
    {#if loadedTabs.keys}
      <loadedTabs.keys />
    {:else if tabErrors.keys}
      <div class="alert alert-error" role="alert">
        <Icon name="alert-triangle" size={16} />
        <span>{tabErrors.keys}</span>
        <button type="button" class="btn btn-sm" onclick={() => ensureTab('keys')}>Retry</button>
      </div>
    {:else}
      <div class="panel"><div class="panel-body muted">Loading API keys...</div></div>
    {/if}
  {:else if tab === 'storage'}
    {#if loadedTabs.storage}
      <loadedTabs.storage {onSourcesChanged} />
    {:else if tabErrors.storage}
      <div class="alert alert-error" role="alert">
        <Icon name="alert-triangle" size={16} />
        <span>{tabErrors.storage}</span>
        <button type="button" class="btn btn-sm" onclick={() => ensureTab('storage')}>Retry</button>
      </div>
    {:else}
      <div class="panel"><div class="panel-body muted">Loading storage...</div></div>
    {/if}
  {:else}
    {#if loadedTabs.security}
      <loadedTabs.security />
    {:else if tabErrors.security}
      <div class="alert alert-error" role="alert">
        <Icon name="alert-triangle" size={16} />
        <span>{tabErrors.security}</span>
        <button type="button" class="btn btn-sm" onclick={() => ensureTab('security')}>Retry</button>
      </div>
    {:else}
      <div class="panel"><div class="panel-body muted">Loading security...</div></div>
    {/if}
  {/if}
</div>

<style>
  .admin-page {
    display: flex;
    flex-direction: column;
    gap: var(--sp-4);
  }

  .admin-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--sp-3);
  }
</style>
