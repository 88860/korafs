<script lang="ts">
  let {
    class: className = 'h-6 w-6',
    label = 'Loading',
  }: {
    class?: string;
    label?: string;
  } = $props();

  const SPOKES = Array.from({ length: 12 }, (_, i) => i);
</script>

<svg
  viewBox="0 0 32 32"
  class="k-spinner {className}"
  role="status"
  aria-label={label}
>
  {#each SPOKES as i}
    <rect
      x="14.7"
      y="2.2"
      width="2.6"
      height="7.4"
      rx="1.3"
      fill="currentColor"
      transform="rotate({i * 30} 16 16)"
      style="animation-delay: {(-1 + i / 12).toFixed(4)}s;"
    />
  {/each}
</svg>

<style>
  .k-spinner {
    display: inline-block;
    flex-shrink: 0;
  }
  .k-spinner rect {
    opacity: 0.16;
    animation: k-spinner-fade 1s linear infinite;
  }
  @keyframes k-spinner-fade {
    0% {
      opacity: 0.96;
    }
    100% {
      opacity: 0.16;
    }
  }
</style>
