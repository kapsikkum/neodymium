<script lang="ts">
  interface Props {
    size?: number;
    class?: string;
  }

  let { size = 34, class: className = '' }: Props = $props();

  // Unique gradient/clip IDs per mounted instance so multiple marks never collide.
  const uid = `nd-bar-${Math.random().toString(36).slice(2, 9)}`;
  const gTop = `${uid}-top`;
  const gFront = `${uid}-front`;
  const gSide = `${uid}-side`;
  const gRust = `${uid}-rust`;
  const gRustRim = `${uid}-rust-rim`;
  const gCore = `${uid}-core`;
  const cTop = `${uid}-clip-top`;
</script>

<svg
  width={size}
  height={size}
  viewBox="0 0 64 64"
  fill="none"
  class={className}
  aria-hidden="true"
  style="flex-shrink: 0; display: block;"
>
  <defs>
    <linearGradient id={gTop} x1="8" y1="16" x2="54" y2="38" gradientUnits="userSpaceOnUse">
      <stop offset="0" stop-color="#f2f5f9" />
      <stop offset="0.34" stop-color="#d4dce5" />
      <stop offset="0.72" stop-color="#aeb7c4" />
      <stop offset="1" stop-color="#87919e" />
    </linearGradient>
    <linearGradient id={gFront} x1="4" y1="26" x2="40" y2="56" gradientUnits="userSpaceOnUse">
      <stop offset="0" stop-color="#c4cdd7" />
      <stop offset="0.28" stop-color="#a2acb8" />
      <stop offset="0.75" stop-color="#7d8794" />
      <stop offset="1" stop-color="#616a76" />
    </linearGradient>
    <linearGradient id={gSide} x1="39" y1="26" x2="60" y2="48" gradientUnits="userSpaceOnUse">
      <stop offset="0" stop-color="#7c8592" />
      <stop offset="0.52" stop-color="#555e6a" />
      <stop offset="1" stop-color="#353c45" />
    </linearGradient>
    <linearGradient id={gRust} x1="27" y1="34" x2="48" y2="55" gradientUnits="userSpaceOnUse">
      <stop offset="0" stop-color="#e07224" />
      <stop offset="0.45" stop-color="#b34513" />
      <stop offset="1" stop-color="#6b2308" />
    </linearGradient>
    <radialGradient id={gRustRim} cx="0.4" cy="0.35" r="0.75">
      <stop offset="0" stop-color="#f28c3a" />
      <stop offset="0.6" stop-color="#c24d17" />
      <stop offset="1" stop-color="#6b2308" />
    </radialGradient>
    <linearGradient id={gCore} x1="34" y1="38" x2="44" y2="52" gradientUnits="userSpaceOnUse">
      <stop offset="0" stop-color="#3e424b" />
      <stop offset="0.52" stop-color="#24262b" />
      <stop offset="1" stop-color="#131519" />
    </linearGradient>
    <clipPath id={cTop}>
      <polygon points="5,26.5 24,11.5 59,25.5 40,40.5" />
    </clipPath>
  </defs>

  <!-- Ground contact shadow -->
  <polygon points="5,42 40,58.5 60,42.5 25,29" fill="#000000" opacity="0.32" />

  <!-- Top brushed nickel face -->
  <polygon points="5,26.5 24,11.5 59,25.5 40,40.5" fill="url(#{gTop})" stroke="#dfe5ed" stroke-width="0.6" stroke-linejoin="round" />

  <!-- Brushed nickel micro-grain sheen lines on top face -->
  <g clip-path="url(#{cTop})" stroke-linecap="round">
    <line x1="8" y1="22" x2="44" y2="36" stroke="#ffffff" stroke-opacity="0.38" stroke-width="0.9" />
    <line x1="12" y1="19" x2="48" y2="33" stroke="#5e6875" stroke-opacity="0.18" stroke-width="0.7" />
    <line x1="15" y1="16" x2="52" y2="31" stroke="#ffffff" stroke-opacity="0.28" stroke-width="0.8" />
    <line x1="19" y1="13" x2="56" y2="28" stroke="#505966" stroke-opacity="0.16" stroke-width="0.65" />
    <line x1="4" y1="25" x2="36" y2="38" stroke="#ffffff" stroke-opacity="0.3" stroke-width="0.7" />
    <line x1="18" y1="22" x2="42" y2="31.5" stroke="#ffffff" stroke-opacity="0.22" stroke-width="0.55" />
    <line x1="25" y1="16" x2="54" y2="27.5" stroke="#47505c" stroke-opacity="0.14" stroke-width="0.55" />
    <polygon points="5,26.5 24,11.5 34,15.5 14,30" fill="#ffffff" opacity="0.22" />
  </g>

  <!-- Front-left long beveled nickel face -->
  <polygon points="5,26.5 40,40.5 40,55.5 5,40.5" fill="url(#{gFront})" stroke="#4f5865" stroke-width="0.65" stroke-linejoin="round" />
  <!-- Vertical left edge metallic specular reflection -->
  <line x1="6.4" y1="27.6" x2="6.4" y2="40" stroke="#f0f4f9" stroke-width="1.2" stroke-opacity="0.65" stroke-linecap="round" />
  <!-- Bottom-left face subtle brushed band -->
  <line x1="9" y1="36.5" x2="33" y2="46.8" stroke="#444d59" stroke-width="0.6" stroke-opacity="0.25" />
  <line x1="9" y1="32.2" x2="31" y2="41.4" stroke="#ffffff" stroke-width="0.65" stroke-opacity="0.28" />

  <!-- Right short shadow nickel face -->
  <polygon points="40,40.5 59,25.5 59,40.5 40,55.5" fill="url(#{gSide})" stroke="#262c34" stroke-width="0.65" stroke-linejoin="round" />
  <line x1="57.4" y1="27.5" x2="57.4" y2="39.8" stroke="#9aa4b2" stroke-width="0.8" stroke-opacity="0.4" />

  <!-- Crisp beveled top ridges -->
  <polyline points="5,26.5 40,40.5 59,25.5" fill="none" stroke="#f7f9fc" stroke-width="1.3" stroke-linejoin="round" stroke-opacity="0.92" />
  <line x1="5" y1="26.5" x2="24" y2="11.5" stroke="#ffffff" stroke-width="0.9" stroke-opacity="0.72" />
  <line x1="24" y1="11.5" x2="59" y2="25.5" stroke="#c8d1dc" stroke-width="0.7" stroke-opacity="0.6" />

  <!-- Chipped front-bottom-right corner: outer iron-oxide rust bed -->
  <path
    d="M27.8,35.6 L32.2,34.1 L35.5,34.6 L38.6,32.7 L42.4,32.6 L47.2,31.4 L49.6,33.4 L47.4,36.6 L49.2,38.8 L46.2,41.6 L45.6,45.6 L43.4,48.6 L42.2,52.2 L40,55.5 L36.6,53.2 L34.8,48.8 L32.4,45.2 L31.2,41.2 L29.2,38.4 Z"
    fill="url(#{gRust})"
    stroke="#6b2308"
    stroke-width="0.7"
    stroke-linejoin="round"
  />

  <!-- Layered burnt rust crust along plating peel -->
  <path
    d="M29.4,35.8 L33.4,34.4 L37.2,34.8 L40.5,33.2 L45.6,32.4 L47.6,34.1 L44.4,35.8 L39.2,35.6 L33.8,36.6 Z"
    fill="url(#{gRustRim})"
    opacity="0.9"
  />
  <path
    d="M32.4,39.8 L34.8,45.2 L37.6,50.8 L39.6,53.8 L42.4,49.4 L44.6,43.2 L46.6,39.2 L44.2,38.6 L40.4,40.4 L35.2,39.6 Z"
    fill="#8f300a"
    opacity="0.88"
  />

  <!-- Bright burnt orange fracture highlight lip -->
  <polyline
    points="29.4,35.5 33,34.3 36.2,34.8 39.2,33.1 43.2,33 46.8,32.1"
    fill="none"
    stroke="#f08f3c"
    stroke-width="0.95"
    stroke-linecap="round"
    opacity="0.88"
  />
  <polyline
    points="31.5,41.2 33.4,44.8 35.8,49.4 37.8,52.8"
    fill="none"
    stroke="#e07224"
    stroke-width="0.9"
    stroke-linecap="round"
    opacity="0.82"
  />

  <!-- Exposed dark charcoal sintered neodymium-iron core -->
  <path
    d="M33.2,38.6 L37.6,36.5 L42.8,37.2 L44.8,39.4 L43.4,44.2 L41.2,49.2 L39.4,51.6 L36.8,48.6 L34.8,44.2 Z"
    fill="url(#{gCore})"
    stroke="#591c06"
    stroke-width="0.65"
    stroke-linejoin="round"
  />

  <!-- Sintered core fractured bevel planes -->
  <polygon points="34.8,39.4 38.6,37.6 42.6,38.6 39.6,42.2" fill="#464b54" opacity="0.92" />
  <polygon points="39.6,42.2 42.6,38.6 43.8,40.2 41.6,46.2 39.6,50.2" fill="#17191d" opacity="0.95" />
  <polygon points="34.8,39.4 39.6,42.2 39.6,50.2 36.8,47.4 35.2,43.8" fill="#2c2f36" opacity="0.92" />
  <!-- Granular fracture specular glints on core -->
  <line x1="36.2" y1="39.2" x2="40.4" y2="38.2" stroke="#7d8490" stroke-width="0.7" stroke-linecap="round" opacity="0.6" />
  <circle cx="38.4" cy="40.2" r="0.65" fill="#6b717c" opacity="0.7" />

  <!-- Scattered iron-oxide corrosion specks near chip -->
  <circle cx="26.5" cy="36.6" r="0.9" fill="#e07224" opacity="0.9" />
  <circle cx="28.2" cy="39.4" r="0.7" fill="#b34513" opacity="0.85" />
  <circle cx="50.4" cy="32.2" r="0.8" fill="#b34513" opacity="0.85" />
  <circle cx="48.8" cy="36.2" r="0.65" fill="#e07224" opacity="0.8" />
  <circle cx="33.4" cy="49.8" r="0.75" fill="#b34513" opacity="0.8" />
  <circle cx="44.8" cy="48.4" r="0.65" fill="#e07224" opacity="0.75" />
</svg>
