<script lang="ts">
  import { dismissToast, toastState } from '../lib/toast.svelte';
  import Icon from './Icon.svelte';
</script>

{#if toastState.items.length > 0}
  <div class="toast-stack" aria-live="polite">
    {#each toastState.items as item (item.id)}
      <div class="toast toast-{item.tone}" role="status">
        <span
          class={[
            'led',
            item.tone === 'ok' && 'ok',
            item.tone === 'error' && 'error',
            item.tone === 'info' && 'active',
          ]}
        ></span>
        <span class="toast-text">{item.text}</span>
        <button
          type="button"
          class="toast-close"
          aria-label="Dismiss notification"
          onclick={() => dismissToast(item.id)}
        >
          <Icon name="x" size={14} />
        </button>
      </div>
    {/each}
  </div>
{/if}

<style>
  .toast-stack {
    position: fixed;
    right: var(--sp-4);
    bottom: var(--sp-4);
    z-index: 60;
    display: flex;
    flex-direction: column;
    gap: var(--sp-2);
    max-width: min(360px, calc(100vw - 32px));
  }

  .toast {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    padding: var(--sp-2) var(--sp-3);
    background: var(--bg-plate-raised);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-sm);
    box-shadow: var(--inset-shadow);
    color: var(--text-primary);
    font-size: 12px;
  }

  .toast-error {
    border-color: rgba(214, 99, 72, 0.55);
  }

  .toast-ok {
    border-color: rgba(84, 168, 117, 0.55);
  }

  .toast-text {
    flex: 1;
    min-width: 0;
  }

  .toast-close {
    border: 0;
    background: transparent;
    color: var(--text-muted);
    padding: 0;
    display: inline-flex;
    cursor: pointer;
  }

  .toast-close:hover {
    color: var(--text-primary);
  }
</style>
