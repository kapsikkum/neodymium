<script lang="ts">
  type IconName =
    | 'magnet'
    | 'search'
    | 'copy'
    | 'check'
    | 'refresh'
    | 'bolt'
    | 'shield'
    | 'server'
    | 'key'
    | 'hard-drive'
    | 'edit'
    | 'trash'
    | 'plus'
    | 'chevron-right'
    | 'chevrons-right'
    | 'slider'
    | 'sun'
    | 'moon'
    | 'layers'
    | 'alert-triangle'
    | 'file'
    | 'folder'
    | 'lock'
    | 'logout'
    | 'external'
    | 'download'
    | 'upload'
    | 'x'
    | 'arrow-left'
    | 'chevron-down'
    | 'chevron-up'
    | 'grid'
    | 'film'
    | 'tv'
    | 'music'
    | 'book'
    | 'cpu'
    | 'gamepad'
    | 'settings';

  interface Props {
    name: IconName;
    size?: number;
    class?: string;
  }

  let { name, size = 16, class: className = '' }: Props = $props();
</script>

<svg
  width={size}
  height={size}
  viewBox="0 0 16 16"
  fill="none"
  stroke="currentColor"
  stroke-width="1.5"
  stroke-linecap="round"
  stroke-linejoin="round"
  class={className}
  aria-hidden="true"
>
  {#if name === 'magnet'}
    <path d="M3.5 3.5V9a4.5 4.5 0 0 0 9 0V3.5" />
    <path d="M3.5 6h3M9.5 6h3M3.5 3.5h3v5.5a1.5 1.5 0 0 0 3 0V3.5h3" />
  {:else if name === 'search'}
    <circle cx="7" cy="7" r="4.5" />
    <path d="M10.4 10.4 13.5 13.5" />
  {:else if name === 'copy'}
    <rect x="5.5" y="5.5" width="7.5" height="7.5" rx="1" />
    <path d="M3 10.5V4a1 1 0 0 1 1-1h6.5" />
  {:else if name === 'check'}
    <path d="M3 8.5 6.5 12 13 4.5" />
  {:else if name === 'refresh'}
    <path d="M13 8a5 5 0 1 1-1.5-3.6L13 6" />
    <path d="M13 2.5V6H9.5" />
  {:else if name === 'bolt'}
    <path d="M9 1.5 3.5 9H8l-1 5.5L12.5 7H8l1-5.5Z" />
  {:else if name === 'shield'}
    <path d="M8 1.8 13 3.8V8c0 3.2-2.2 5.2-5 6.2-2.8-1-5-3-5-6.2V3.8L8 1.8Z" />
  {:else if name === 'server'}
    <rect x="2.2" y="2.5" width="11.6" height="4.5" rx="1" />
    <rect x="2.2" y="9" width="11.6" height="4.5" rx="1" />
    <path d="M4.8 4.75h.01M4.8 11.25h.01M8 4.75h3.5M8 11.25h3.5" />
  {:else if name === 'key'}
    <circle cx="5.5" cy="9.5" r="3" />
    <path d="M7.7 7.3 13 2M10.5 4.5l2 2M12 3l1.5 1.5" />
  {:else if name === 'hard-drive'}
    <path d="M2.5 9.5 4 3.5h8l1.5 6" />
    <rect x="2.5" y="9.5" width="11" height="4" rx="1" />
    <path d="M10.5 11.5h.01" />
  {:else if name === 'edit'}
    <path d="M11 2.5 13.5 5 6 12.5H3.5V10L11 2.5Z" />
  {:else if name === 'trash'}
    <path d="M2.5 4.5h11M6 4.5V3a1 1 0 0 1 1-1h2a1 1 0 0 1 1 1v1.5" />
    <path d="M4 4.5l.6 8.5a1 1 0 0 0 1 .9h4.8a1 1 0 0 0 1-.9l.6-8.5" />
  {:else if name === 'plus'}
    <path d="M8 3v10M3 8h10" />
  {:else if name === 'chevron-right'}
    <path d="M6 3.5 10.5 8 6 12.5" />
  {:else if name === 'chevrons-right'}
    <path d="M3.5 4 7.5 8l-4 4M8.5 4l4 4-4 4" />
  {:else if name === 'chevron-down'}
    <path d="M3.5 6 8 10.5 12.5 6" />
  {:else if name === 'chevron-up'}
    <path d="M3.5 10 8 5.5 12.5 10" />
  {:else if name === 'slider'}
    <path d="M2 4.5h7M12 4.5h2M2 8h2M7 8h7M2 11.5h9M13.5 11.5h.5" />
    <circle cx="10.5" cy="4.5" r="1.5" />
    <circle cx="5.5" cy="8" r="1.5" />
    <circle cx="12.2" cy="11.5" r="1.5" />
  {:else if name === 'sun'}
    <circle cx="8" cy="8" r="3" />
    <path d="M8 1.5v1.6M8 12.9v1.6M1.5 8h1.6M12.9 8h1.6M3.4 3.4l1.1 1.1M11.5 11.5l1.1 1.1M12.6 3.4l-1.1 1.1M4.5 11.5l-1.1 1.1" />
  {:else if name === 'moon'}
    <path d="M12.8 10.1A5.2 5.2 0 0 1 5.9 3.2 5.4 5.4 0 1 0 12.8 10.1Z" />
  {:else if name === 'layers'}
    <path d="M8 2 14 5.5 8 9 2 5.5 8 2Z" />
    <path d="M2 8.5 8 12l6-3.5M2 11.5 8 15l6-3.5" />
  {:else if name === 'alert-triangle'}
    <path d="M8 2.2 14.2 13H1.8L8 2.2Z" />
    <path d="M8 6.5v3.2M8 11.4h.01" />
  {:else if name === 'file'}
    <path d="M4 2h5.2L12.5 5.3V13a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1Z" />
    <path d="M9 2v3.5h3.5" />
  {:else if name === 'folder'}
    <path d="M2 4a1 1 0 0 1 1-1h3.2l1.4 1.6H13a1 1 0 0 1 1 1V12a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1V4Z" />
  {:else if name === 'lock'}
    <rect x="3.2" y="7" width="9.6" height="6.8" rx="1" />
    <path d="M5.2 7V5.2a2.8 2.8 0 0 1 5.6 0V7" />
  {:else if name === 'logout'}
    <path d="M6 2.5H3.5a1 1 0 0 0-1 1v9a1 1 0 0 0 1 1H6" />
    <path d="M10.5 11 13.5 8l-3-3M13.5 8H6" />
  {:else if name === 'external'}
    <path d="M9.5 2.5h4v4M13.5 2.5 7 9" />
    <path d="M12.5 8.5v4a1 1 0 0 1-1 1h-8a1 1 0 0 1-1-1v-8a1 1 0 0 1 1-1h4" />
  {:else if name === 'download'}
    <path d="M8 2.5v7.5M5 7l3 3 3-3M2.5 12.5h11" />
  {:else if name === 'upload'}
    <path d="M8 10V2.5M5 5.5l3-3 3 3M2.5 12.5h11" />
  {:else if name === 'x'}
    <path d="M3.5 3.5l9 9M12.5 3.5l-9 9" />
  {:else if name === 'arrow-left'}
    <path d="M13 8H3M7 4 3 8l4 4" />
  {:else if name === 'grid'}
    <rect x="2.2" y="2.2" width="4.8" height="4.8" rx="0.8" />
    <rect x="9" y="2.2" width="4.8" height="4.8" rx="0.8" />
    <rect x="2.2" y="9" width="4.8" height="4.8" rx="0.8" />
    <rect x="9" y="9" width="4.8" height="4.8" rx="0.8" />
  {:else if name === 'film'}
    <rect x="2" y="3" width="12" height="10" rx="1" />
    <path d="M5 3v10M11 3v10M2 6.3h3M2 9.7h3M11 6.3h3M11 9.7h3" />
  {:else if name === 'tv'}
    <rect x="2" y="4" width="12" height="8.5" rx="1" />
    <path d="M5.5 2 8 4l2.5-2M5.5 14h5" />
  {:else if name === 'music'}
    <path d="M6.2 12V4.5l6.8-1.8v7.6" />
    <circle cx="4.5" cy="12" r="1.7" />
    <circle cx="11.3" cy="10.3" r="1.7" />
  {:else if name === 'book'}
    <path d="M3 3h4a2 2 0 0 1 2 2v8.5A1.5 1.5 0 0 0 7.5 12H3V3Z" />
    <path d="M13 3H9a2 2 0 0 0-2 2v8.5A1.5 1.5 0 0 1 8.5 12H13V3Z" />
  {:else if name === 'cpu'}
    <rect x="4" y="4" width="8" height="8" rx="1" />
    <path d="M6.5 1.5V4M9.5 1.5V4M6.5 12v2.5M9.5 12v2.5M1.5 6.5H4M1.5 9.5H4M12 6.5h2.5M12 9.5h2.5" />
  {:else if name === 'gamepad'}
    <rect x="1.8" y="4.5" width="12.4" height="7" rx="3" />
    <path d="M4.8 8h2.4M6 6.8v2.4M10.2 7.2h.01M11.6 8.8h.01" />
  {:else if name === 'settings'}
    <circle cx="8" cy="8" r="2.2" />
    <path d="M8 2v1.6M8 12.4V14M2 8h1.6M12.4 8H14M3.7 3.7l1.1 1.1M11.2 11.2l1.1 1.1M12.3 3.7l-1.1 1.1M4.8 11.2l-1.1 1.1" />
  {/if}
</svg>
