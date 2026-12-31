<script lang="ts">
  // Skull pixels by Alvaro Cabrera from the Noun Project (icon 1174137), recolored red.
  interface Props {
    size?: number;
    class?: string;
  }

  let { size = 16, class: className = '' }: Props = $props();
</script>

<svg
  width={size}
  height={size}
  viewBox="0 0 13 12"
  fill="currentColor"
  shape-rendering="crispEdges"
  class={className}
  aria-hidden="true"
  style="display: block; flex-shrink: 0;"
>
  <path d="M1 0h1v1h-1zM11 0h1v1h-1zM0 1h2v1h-2zM11 1h2v1h-2zM2 2h1v1h-1zM4 2h5v1h-5zM10 2h1v1h-1zM3 3h7v1h-7zM3 4h7v1h-7zM3 5h1v1h-1zM6 5h1v1h-1zM9 5h1v1h-1zM3 6h1v1h-1zM5 6h3v1h-3zM9 6h1v1h-1zM4 7h2v1h-2zM7 7h2v1h-2zM3 8h1v1h-1zM5 8h3v1h-3zM9 8h1v1h-1zM2 9h1v1h-1zM10 9h1v1h-1zM0 10h2v1h-2zM11 10h2v1h-2zM1 11h1v1h-1zM11 11h1v1h-1z" />
</svg>
