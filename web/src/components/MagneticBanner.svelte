<script lang="ts">
  import { formatNumber } from '../lib/format';
  import { navigate } from '../lib/router.svelte';
  import BrandMark from './BrandMark.svelte';

  interface Props {
    nonDhtCount: number;
    dhtCount: number;
    knownNodes: number;
    conntrack: number;
    enabledSources: number;
    totalSources: number;
    authenticated: boolean;
    username: string | null;
    onLogout: () => void;
  }

  let {
    nonDhtCount,
    dhtCount,
    knownNodes,
    conntrack,
    enabledSources,
    totalSources,
    authenticated,
    username,
    onLogout,
  }: Props = $props();
</script>

<header class="retro-hero" aria-label="Neodymium tracker banner">
  <!-- Left cobalt bay with dipole magnetic-flux wireframe -->
  <div class="hero-left">
    <svg
      class="hero-flux-svg"
      viewBox="0 0 880 68"
      preserveAspectRatio="xMaxYMid slice"
      aria-hidden="true"
    >
      <defs>
        <pattern id="nd-hero-grid" width="24" height="24" patternUnits="userSpaceOnUse">
          <path d="M24 0H0V24" fill="none" stroke="var(--hero-flux)" stroke-width="0.45" opacity="0.22" />
        </pattern>
        <radialGradient id="nd-grid-mask-grad" cx="635" cy="34" r="240" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stop-color="#ffffff" stop-opacity="0.7" />
          <stop offset="65%" stop-color="#ffffff" stop-opacity="0.22" />
          <stop offset="100%" stop-color="#ffffff" stop-opacity="0" />
        </radialGradient>
        <mask id="nd-grid-mask">
          <rect width="880" height="68" fill="url(#nd-grid-mask-grad)" />
        </mask>
        <radialGradient id="nd-dipole-sheen" cx="635" cy="34" r="150" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stop-color="#69b6ff" stop-opacity="0.26" />
          <stop offset="50%" stop-color="#2c7be5" stop-opacity="0.09" />
          <stop offset="100%" stop-color="#0a2554" stop-opacity="0" />
        </radialGradient>
        <linearGradient id="nd-flux-stroke" x1="360" y1="34" x2="865" y2="34" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stop-color="#7ec0ff" stop-opacity="0" />
          <stop offset="22%" stop-color="#7ec0ff" stop-opacity="0.38" />
          <stop offset="55%" stop-color="#b8deff" stop-opacity="0.82" />
          <stop offset="82%" stop-color="#7ec0ff" stop-opacity="0.45" />
          <stop offset="100%" stop-color="#7ec0ff" stop-opacity="0.08" />
        </linearGradient>
        <linearGradient id="nd-core-bar" x1="613" y1="34" x2="657" y2="34" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stop-color="#7ec4ff" stop-opacity="0.52" />
          <stop offset="48%" stop-color="#d2e8ff" stop-opacity="0.16" />
          <stop offset="52%" stop-color="#9dc9f5" stop-opacity="0.12" />
          <stop offset="100%" stop-color="#f09a4e" stop-opacity="0.48" />
        </linearGradient>
      </defs>

      <!-- Soft radial cobalt blueprint glow & masked precision grid -->
      <rect width="880" height="68" fill="url(#nd-dipole-sheen)" />
      <rect width="880" height="68" fill="url(#nd-hero-grid)" mask="url(#nd-grid-mask)" />

      <!-- Physically accurate smooth bar-magnet dipole field lines centered at (635, 34), poles at 613 & 657 -->
      <g fill="none" stroke="url(#nd-flux-stroke)" stroke-linecap="round">
        <!-- Fine equatorial axis -->
        <line x1="370" y1="34" x2="865" y2="34" stroke-width="0.55" opacity="0.35" />

        <!-- Upper closed dipole flux lobes (innermost to outermost, strictly non-intersecting) -->
        <path d="M 613 32.5 C 594 25, 611 19, 635 19 C 659 19, 676 25, 657 32.5" stroke-width="0.95" opacity="0.88" />
        <path d="M 613 32 C 578 21, 598 11, 635 11 C 672 11, 692 21, 657 32" stroke-width="0.85" opacity="0.72" />
        <path d="M 613 31.6 C 556 18, 582 4, 635 4 C 688 4, 714 18, 657 31.6" stroke-width="0.75" opacity="0.56" />
        <path d="M 613 31.3 C 526 16, 560 -5, 635 -5 C 710 -5, 744 16, 657 31.3" stroke-width="0.65" opacity="0.42" />
        <path d="M 613 31 C 488 14, 530 -16, 635 -16 C 740 -16, 782 14, 657 31" stroke-width="0.55" opacity="0.3" />

        <!-- Lower closed dipole flux lobes (exact mirror across y = 34) -->
        <path d="M 613 35.5 C 594 43, 611 49, 635 49 C 659 49, 676 43, 657 35.5" stroke-width="0.95" opacity="0.88" />
        <path d="M 613 36 C 578 47, 598 57, 635 57 C 672 57, 692 47, 657 36" stroke-width="0.85" opacity="0.72" />
        <path d="M 613 36.4 C 556 50, 582 64, 635 64 C 688 64, 714 50, 657 36.4" stroke-width="0.75" opacity="0.56" />
        <path d="M 613 36.7 C 526 52, 560 73, 635 73 C 710 73, 744 52, 657 36.7" stroke-width="0.65" opacity="0.42" />
        <path d="M 613 37 C 488 54, 530 84, 635 84 C 740 84, 782 54, 657 37" stroke-width="0.55" opacity="0.3" />

        <!-- Smooth open polar flux streams fanning gracefully from North (left) & South (right) tips -->
        <path d="M 613 33.2 C 562 29, 495 16, 412 -4" stroke-width="0.6" opacity="0.34" />
        <path d="M 613 34.8 C 562 39, 495 52, 412 72" stroke-width="0.6" opacity="0.34" />
        <path d="M 613 33.6 C 548 32, 472 26, 376 14" stroke-width="0.55" opacity="0.24" />
        <path d="M 613 34.4 C 548 36, 472 42, 376 54" stroke-width="0.55" opacity="0.24" />

        <path d="M 657 33.2 C 708 29, 775 16, 858 -4" stroke-width="0.6" opacity="0.34" />
        <path d="M 657 34.8 C 708 39, 775 52, 858 72" stroke-width="0.6" opacity="0.34" />
        <path d="M 657 33.6 C 722 32, 798 26, 880 15" stroke-width="0.55" opacity="0.24" />
        <path d="M 657 34.4 C 722 36, 798 42, 880 53" stroke-width="0.55" opacity="0.24" />
      </g>

      <!-- Subtle schematic neodymium dipole bar at field focus (N = cobalt, S = oxidized rust-amber) -->
      <g>
        <rect
          x="613"
          y="30.5"
          width="44"
          height="7"
          rx="1"
          fill="url(#nd-core-bar)"
          stroke="#9ecbff"
          stroke-opacity="0.55"
          stroke-width="0.7"
        />
        <line x1="635" y1="30.5" x2="635" y2="37.5" stroke="#cde4ff" stroke-opacity="0.45" stroke-width="0.6" />
        <circle cx="613" cy="34" r="1.4" fill="#a8d8ff" opacity="0.9" />
        <circle cx="657" cy="34" r="1.4" fill="#f0a850" opacity="0.9" />
      </g>

      <!-- Subtle calibrated top/bottom blueprint ticks -->
      <path
        d="M440 0v3M505 0v4M570 0v3M635 0v6M700 0v3M765 0v4M830 0v3M505 68v-4M635 68v-6M765 68v-4"
        fill="none"
        stroke="#8bc4ff"
        stroke-width="0.65"
        opacity="0.36"
      />
    </svg>

    <a
      href="/"
      class="hero-brand"
      onclick={(e) => {
        e.preventDefault();
        navigate('/');
      }}
    >
      <div class="hero-mark-wrap">
        <BrandMark size={38} />
      </div>
      <div class="hero-wordblock">
        <div class="hero-wordmark">NEODYMIUM</div>
        <div class="hero-sub mono">[ ND-FE-B // P2P DHT &amp; MULTI-SITE INDEXER // TORZNAB ]</div>
      </div>
    </a>
  </div>

  <!-- Right brushed-silver bay with sharp diagonal machined chrome slash -->
  <div class="hero-right">
    <div class="hero-stats-well mono" aria-label="Indexer telemetry summary">
      <span class="stat-seg">
        <span class="stat-k">NON-DHT:</span>
        <span class="stat-v">{formatNumber(nonDhtCount)}</span>
      </span>
      <span class="stat-pipe">|</span>
      <span class="stat-seg">
        <span class="stat-k">DHT:</span>
        <span class="stat-v">{formatNumber(dhtCount)}</span>
      </span>
      <span class="stat-pipe hide-md">|</span>
      <span class="stat-seg hide-md">
        <span class="stat-k">NODES:</span>
        <span class="stat-v">{formatNumber(knownNodes)}</span>
      </span>
      <span class="stat-pipe hide-md">|</span>
      <span class="stat-seg hide-md">
        <span class="stat-k">CT2M:</span>
        <span class="stat-v">{formatNumber(conntrack)}</span>
      </span>
      <span class="stat-pipe">|</span>
      <span class="stat-seg">
        <span class="stat-k">SITES:</span>
        <span class="stat-v">{enabledSources}/{totalSources}</span>
      </span>
      <span class="stat-pipe">|</span>
      {#if authenticated && username}
        <span class="stat-user">
          <span class="stat-v">{username}</span>
          <button type="button" class="hero-auth-link" onclick={onLogout}>[LOGOUT]</button>
        </span>
      {:else}
        <button type="button" class="hero-auth-link" onclick={() => navigate('/login')}>[LOGIN]</button>
      {/if}
    </div>
  </div>
</header>

<style>
  .retro-hero {
    position: relative;
    height: 68px;
    display: flex;
    align-items: stretch;
    background: linear-gradient(110deg, var(--hero-cobalt-a) 0%, var(--hero-cobalt-b) 56%, var(--hero-cobalt-a) 100%);
    border-bottom: 1px solid #0b1322;
    overflow: hidden;
  }

  .hero-left {
    position: relative;
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    padding: 0 28px 0 14px;
    overflow: hidden;
  }

  .hero-flux-svg {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    pointer-events: none;
  }

  .hero-brand {
    position: relative;
    z-index: 1;
    display: inline-flex;
    align-items: center;
    gap: 10px;
    text-decoration: none;
    min-width: 0;
  }

  .hero-brand:hover {
    text-decoration: none;
  }

  .hero-mark-wrap {
    filter: drop-shadow(0 2px 3px rgba(0, 0, 0, 0.65));
  }

  .hero-wordblock {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }

  .hero-wordmark {
    font-family: var(--font-display);
    font-size: 31px;
    font-weight: 700;
    font-style: italic;
    line-height: 0.96;
    letter-spacing: 0.045em;
    color: #eef3f9;
    background: linear-gradient(180deg, #ffffff 0%, #edf2f8 36%, #9eabc0 64%, #e2e9f2 100%);
    -webkit-background-clip: text;
    background-clip: text;
    -webkit-text-fill-color: transparent;
    filter: drop-shadow(0 2px 1px rgba(2, 8, 22, 0.88));
    user-select: none;
    padding-right: 4px;
  }

  .hero-sub {
    font-size: 12.5px;
    font-weight: 700;
    letter-spacing: 0.08em;
    color: #cfe4fb;
    line-height: 1.25;
    margin-top: 2px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    text-shadow: 0 1px 1px rgba(0, 0, 0, 0.72);
  }

  .hero-right {
    position: relative;
    z-index: 2;
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    justify-content: flex-end;
    padding: 0 14px 0 44px;
    margin-left: -26px;
    background: linear-gradient(180deg, var(--hero-silver-a) 0%, var(--hero-silver-b) 48%, var(--hero-silver-c) 100%);
    clip-path: polygon(32px 0, 100% 0, 100% 100%, 0 100%);
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.78);
  }

  /* Bright machined diagonal chrome slash bevel along left edge of right bay */
  .hero-right::before {
    content: '';
    position: absolute;
    left: 0;
    top: 0;
    bottom: 0;
    width: 36px;
    background: linear-gradient(
      115deg,
      rgba(0, 0, 0, 0.45) 0%,
      rgba(255, 255, 255, 0.92) 45%,
      rgba(255, 255, 255, 0.2) 55%,
      transparent 100%
    );
    pointer-events: none;
  }

  .hero-stats-well {
    position: relative;
    display: inline-flex;
    align-items: center;
    gap: 9px;
    padding: 7px 12px;
    background: var(--hero-stats-bg);
    border: 1px solid var(--hero-stats-border);
    border-radius: 1px;
    box-shadow:
      inset 0 1px 3px rgba(0, 0, 0, 0.72),
      0 1px 0 rgba(255, 255, 255, 0.45);
    color: #dfe6f0;
    font-size: 12.5px;
    font-weight: 700;
    letter-spacing: 0.03em;
    white-space: nowrap;
  }

  .stat-seg {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }

  .stat-k {
    color: #a3b2c5;
  }

  .stat-v {
    color: #f0f5fc;
    font-variant-numeric: tabular-nums;
  }

  .stat-pipe {
    color: #8999ae;
  }

  .stat-user {
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }

  .hero-auth-link {
    border: 0;
    background: transparent;
    padding: 2px;
    color: #7db8ff;
    font-family: var(--font-mono);
    font-size: 12.5px;
    font-weight: 700;
    letter-spacing: 0.03em;
    white-space: nowrap;
    cursor: pointer;
  }

  .hero-auth-link:focus-visible {
    outline-offset: -2px;
  }

  .hero-auth-link:hover {
    color: #b0d6ff;
    text-decoration: underline;
  }

  @media (max-width: 960px) {
    .retro-hero {
      height: auto;
      flex-direction: column;
    }

    .hero-left {
      padding: 8px 12px;
    }

    .hero-wordmark {
      font-size: 24px;
    }

    .hero-right {
      margin-left: 0;
      padding: 6px 10px;
      clip-path: none;
      justify-content: flex-start;
      overflow: visible;
    }

    .hero-right::before {
      display: none;
    }

    .hero-stats-well {
      flex-wrap: wrap;
      white-space: normal;
      row-gap: 5px;
      max-width: 100%;
    }

    .hero-sub {
      white-space: normal;
      overflow: visible;
      text-overflow: clip;
      font-size: 12.5px;
    }
  }
</style>
