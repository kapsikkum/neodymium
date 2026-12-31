<script lang="ts">
  import { formatInt } from '../lib/format';

  interface Props {
    seeders: number | null | undefined;
    leechers: number | null | undefined;
    compact?: boolean;
  }

  let { seeders, leechers, compact = false }: Props = $props();

  const s = $derived(typeof seeders === 'number' && seeders >= 0 ? seeders : null);
  const l = $derived(typeof leechers === 'number' && leechers >= 0 ? leechers : null);
  const total = $derived((s ?? 0) + (l ?? 0));
  const seedPct = $derived(total > 0 ? Math.max(4, Math.min(96, Math.round(((s ?? 0) / total) * 100))) : 0);
</script>

<div class={['swarm', compact && 'compact']}>
  <div class="swarm-nums mono">
    <span class="seed" title="Seeders">{s === null ? '—' : formatInt(s)}</span>
    <span class="sep">/</span>
    <span class="leech" title="Leechers">{l === null ? '—' : formatInt(l)}</span>
  </div>
  <div class="swarm-track" aria-hidden="true">
    {#if total > 0}
      <div class="swarm-seed" style="width: {seedPct}%"></div>
      <div class="swarm-leech" style="width: {100 - seedPct}%"></div>
    {/if}
  </div>
</div>

<style>
  .swarm {
    display: inline-flex;
    flex-direction: column;
    align-items: flex-end;
    gap: 3px;
    min-width: 78px;
  }

  .swarm.compact {
    min-width: 72px;
  }

  .swarm-nums {
    font-size: 13px;
    font-weight: 700;
    line-height: 1;
    font-variant-numeric: tabular-nums;
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
  }

  .seed {
    color: var(--se-color);
  }

  .sep {
    color: var(--text-muted);
  }

  .leech {
    color: var(--le-color);
  }

  .swarm-track {
    width: 100%;
    height: 2px;
    background: var(--border-subtle);
    border-radius: 1px;
    overflow: hidden;
    display: flex;
  }

  .swarm-seed {
    height: 100%;
    background: var(--se-color);
  }

  .swarm-leech {
    height: 100%;
    background: var(--le-color);
  }
</style>
