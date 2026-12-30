<script lang="ts">
  import type { CategoryNodeDto } from '../lib/types';

  interface Props {
    categories: CategoryNodeDto[];
    value: string;
    id?: string;
    includeAll?: boolean;
    compact?: boolean;
    onchange?: (value: string) => void;
  }

  let {
    categories,
    value = $bindable(''),
    id = 'category-select',
    includeAll = true,
    compact = false,
    onchange,
  }: Props = $props();
</script>

<select
  {id}
  class={['select', compact && 'select-sm']}
  bind:value
  onchange={() => onchange?.(value)}
>
  {#if includeAll}
    <option value="">All categories</option>
  {/if}
  {#each categories as group (group.id)}
    <option value={String(group.id)}>{group.name} ({group.id})</option>
    {#each group.children as child (child.id)}
      <option value={String(child.id)}>  {child.name} ({child.id})</option>
    {/each}
  {/each}
</select>
