<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import { isAdmin } from '../lib/auth.svelte';
  import { navigate } from '../lib/router.svelte';
  import ApiKeysTab from './admin/ApiKeysTab.svelte';
  import SecurityTab from './admin/SecurityTab.svelte';
  import SourcesTab from './admin/SourcesTab.svelte';
  import StorageTab from './admin/StorageTab.svelte';

  type AdminTab = 'sources' | 'keys' | 'storage' | 'security';

  interface Props {
    tab: AdminTab;
    onSourcesChanged?: () => void;
  }

  let { tab, onSourcesChanged }: Props = $props();

  const tabs: { id: AdminTab; label: string; icon: 'server' | 'key' | 'hard-drive' | 'shield' }[] = [
    { id: 'sources', label: 'Sources', icon: 'server' },
    { id: 'keys', label: 'API Keys & Prowlarr', icon: 'key' },
    { id: 'storage', label: 'Storage & Backup', icon: 'hard-drive' },
    { id: 'security', label: 'Security & Network', icon: 'shield' },
  ];
</script>

<div class="admin-page">
  <div class="admin-head">
    <div>
      <h1 class="page-title">Admin Console</h1>
      <div class="muted" style="font-size: 12px">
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
  {:else}
    <div class="tab-bar" role="tablist" aria-label="Admin sections">
      {#each tabs as t (t.id)}
        <button
          type="button"
          role="tab"
          aria-selected={tab === t.id}
          class={['tab-btn', tab === t.id && 'active']}
          onclick={() => navigate(`/admin/${t.id}`)}
        >
          <Icon name={t.icon} size={14} />
          <span>{t.label}</span>
        </button>
      {/each}
    </div>

    {#if tab === 'sources'}
      <SourcesTab {onSourcesChanged} />
    {:else if tab === 'keys'}
      <ApiKeysTab />
    {:else if tab === 'storage'}
      <StorageTab {onSourcesChanged} />
    {:else}
      <SecurityTab />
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

  .tab-bar {
    display: flex;
    flex-wrap: wrap;
    gap: 2px;
    padding: 3px;
    background: var(--bg-well);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
  }

  :global(:root[data-theme='metalheart']) .tab-bar,
  :global(:root[data-theme='aluminum']) .tab-bar {
    padding: 0;
    gap: 0;
    background: var(--chrome-bar-bg);
    border-color: var(--border-strong);
    border-radius: 2px;
    overflow: hidden;
  }

  .tab-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 30px;
    padding: 0 12px;
    border: 1px solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-secondary);
    font-size: 12px;
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
    transition: background-color var(--dur-fast) var(--ease),
      color var(--dur-fast) var(--ease),
      border-color var(--dur-fast) var(--ease);
  }

  .tab-btn:hover {
    color: var(--text-primary);
    background: var(--bg-well-hover);
  }

  .tab-btn.active {
    background: var(--bg-plate-raised);
    color: var(--text-primary);
    border-color: var(--accent-border);
  }

  :global(:root[data-theme='metalheart']) .tab-btn,
  :global(:root[data-theme='aluminum']) .tab-btn {
    height: 28px;
    border: 0;
    border-right: 1px solid var(--chrome-bar-seam);
    border-radius: 0;
    color: var(--chrome-bar-fg);
    font-family: var(--font-display);
    font-size: 11px;
    font-weight: 700;
    letter-spacing: 0.04em;
    text-transform: uppercase;
  }

  :global(:root[data-theme='metalheart']) .tab-btn:hover,
  :global(:root[data-theme='aluminum']) .tab-btn:hover {
    background: rgba(255, 255, 255, 0.25);
    color: #0b0f14;
  }

  :global(:root[data-theme='metalheart']) .tab-btn.active,
  :global(:root[data-theme='aluminum']) .tab-btn.active {
    background: linear-gradient(180deg, #1b2f4d 0%, #132238 100%);
    color: #f4f8ff;
    box-shadow: inset 0 -2px 0 var(--accent);
  }
</style>
