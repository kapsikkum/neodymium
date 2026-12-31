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
    <SourcesTab {onSourcesChanged} />
  {:else if tab === 'keys'}
    <ApiKeysTab />
  {:else if tab === 'storage'}
    <StorageTab {onSourcesChanged} />
  {:else}
    <SecurityTab />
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
