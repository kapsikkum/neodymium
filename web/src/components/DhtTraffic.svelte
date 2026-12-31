<script lang="ts">
  import { formatClockTime, formatRate } from '../lib/format';
  import type { DhtStatsSnapshot, DhtTrafficSample } from '../lib/types';

  interface Props {
    history: DhtTrafficSample[];
    stats: DhtStatsSnapshot | null;
  }

  let { history, stats }: Props = $props();
  let mode = $state<'bandwidth' | 'packets'>('bandwidth');

  const WINDOW_SECONDS = 120;
  const timeTicks = [0, 30, 60, 90, 120];
  const relativeTicks = ['−2m', '−90s', '−1m', '−30s', 'Latest'];
  const rateTicks = [0, 25, 50, 75, 100];
  const gridX = Array.from({ length: 25 }, (_, i) => i * 5);
  const gridY = Array.from({ length: 17 }, (_, i) => i * 6.25);
  const rateUnits = ['B/s', 'KiB/s', 'MiB/s', 'GiB/s', 'TiB/s'];
  const tickFormat = new Intl.NumberFormat('en-US', { maximumSignificantDigits: 3 });
  const bandwidth = $derived(mode === 'bandwidth');
  const end = $derived(history.at(-1)?.sampled_at);
  const peak = $derived(history.reduce((max, sample) => Math.max(max, bandwidth
    ? Math.max(sample.bytes_in_per_sec, sample.bytes_out_per_sec)
    : sample.packets_per_sec), 0));
  // Round in the displayed units so ticks land on 20 KiB/s, not 19.5 KiB/s.
  const unit = $derived(bandwidth ? Math.min(rateUnits.length - 1, Math.floor(Math.log2(Math.max(1, peak)) / 10)) : 0);
  const step = $derived(axisStep(peak / 1024 ** unit, bandwidth ? 250 : 5));
  const ceiling = $derived(step * 4 * 1024 ** unit);
  const rateLabels = $derived(rateTicks.map((y) => tickFormat.format(((100 - y) / 25) * step)));
  const widestRateLabel = $derived(rateLabels.reduce((max, label) => label.length > max.length ? label : max, ''));
  const inbound = $derived(trace(history, 'bytes_in_per_sec', end, ceiling));
  const outbound = $derived(trace(history, 'bytes_out_per_sec', end, ceiling));
  const packets = $derived(trace(history, 'packets_per_sec', end, ceiling));
  const hasTrace = $derived(bandwidth ? Boolean(inbound.line) : Boolean(packets.line));
  const plotNote = $derived(!history.length
    ? 'No traffic history yet'
    : !hasTrace ? 'Waiting for consecutive samples'
    : peak === 0 ? 'No traffic in this window' : null);

  function axisStep(max: number, fallback: number): number {
    if (max === 0) return fallback;
    const target = Math.max(0.1, max / 4);
    const base = 10 ** Math.floor(Math.log10(target));
    return ([1, 2, 2.5, 5, 10].find((n) => n * base >= target) ?? 10) * base;
  }

  type RateKey = Exclude<keyof DhtTrafficSample, 'sampled_at'>;

  function trace(samples: DhtTrafficSample[], key: RateKey, right: number | undefined, top: number) {
    let line = '';
    let fill = '';
    if (right === undefined) return { line, fill };

    let segment: DhtTrafficSample[] = [];
    const x = (sample: DhtTrafficSample) => sample.sampled_at - (right - WINDOW_SECONDS);
    const flush = () => {
      if (segment.length < 2) return;
      const path = segment.map((sample, i) => `${i === 0 ? 'M' : 'L'}${x(sample)},${100 - (sample[key] / top) * 100}`).join('');
      line += path;
      fill += `${path}L${x(segment[segment.length - 1])},100H${x(segment[0])}Z`;
    };

    for (const sample of samples) {
      const previous = segment.at(-1);
      // Break the line when an update is missing, rather than implying continuous data.
      if (previous && sample.sampled_at - previous.sampled_at > 2) {
        flush();
        segment = [];
      }
      segment.push(sample);
    }
    flush();
    return { line, fill };
  }
</script>

<div class="scope">
  <div class="scope-toolbar">
    <div class="mode-switch" role="group" aria-label="Traffic metric">
      <button type="button" aria-pressed={bandwidth} onclick={() => (mode = 'bandwidth')}>Bandwidth</button>
      <button type="button" aria-pressed={!bandwidth} onclick={() => (mode = 'packets')}>Packets/s</button>
    </div>
    <span class="scope-window mono">2-minute window</span>
  </div>

  <figure class="display-well" aria-label={bandwidth ? 'Inbound and outbound bandwidth over two minutes' : 'Packets sent per second over two minutes'}>
    <div class="axis-head mono" aria-hidden="true">
      <span>{bandwidth ? rateUnits[unit] : 'Packets/s'}</span>
      {#if end !== undefined}<span>Local time</span>{/if}
    </div>
    <div class="chart mono" aria-hidden="true">
      <div class="rate-axis" data-width-label={widestRateLabel}>
        {#each rateTicks as y, i (y)}
          <span style:top={`${((y + 2) / 104) * 100}%`}>{rateLabels[i]}</span>
        {/each}
      </div>
      <div class="plot">
        <svg viewBox="0 -2 120 104" preserveAspectRatio="none">
          {#each gridX as x (x)}
            <line class={['rule', x % 30 === 0 && 'major']} x1={x} x2={x} y1="0" y2="100" />
          {/each}
          {#each gridY as y (y)}
            <line class={['rule', y % 25 === 0 && 'major']} x1="0" x2="120" y1={y} y2={y} />
          {/each}
          {#if bandwidth}
            <path class="fill" d={inbound.fill} />
            <path class="trace" d={inbound.line} />
            <path class="trace outbound" d={outbound.line} />
          {:else}
            <path class="fill" d={packets.fill} />
            <path class="trace" d={packets.line} />
          {/if}
        </svg>
        {#if plotNote}
          <span class="plot-note">{plotNote}</span>
        {/if}
      </div>
      <div class="time-axis">
        {#each timeTicks as x, i (x)}
          <span class={i % 2 === 1 ? 'intermediate' : undefined} style:left={`${(x / WINDOW_SECONDS) * 100}%`}>
            {end === undefined ? relativeTicks[i] : formatClockTime(end - WINDOW_SECONDS + x)}
          </span>
        {/each}
      </div>
    </div>
    <figcaption class="scope-footer">
      <dl class="legend">
        {#if bandwidth}
          <div class="readout">
            <dt><span class="swatch" aria-hidden="true"></span>Inbound</dt>
            <dd class="mono">{stats ? formatRate(stats.bytes_in_per_sec) : '—'}</dd>
          </div>
          <div class="readout outbound">
            <dt><span class="swatch" aria-hidden="true"></span>Outbound</dt>
            <dd class="mono">{stats ? formatRate(stats.bytes_out_per_sec) : '—'}</dd>
          </div>
        {:else}
          <div class="readout">
            <dt><span class="swatch" aria-hidden="true"></span>Packets sent</dt>
            <dd class="mono">{stats ? `${stats.packets_per_sec.toFixed(1)} packets/s` : '—'}</dd>
          </div>
        {/if}
      </dl>
      {#if plotNote}<span class="sr-only">{plotNote}.</span>{/if}
    </figcaption>
  </figure>
</div>

<style>
  .scope {
    --signal: #67ecff;
    --transmit: #ffc164;
    container-type: inline-size;
    min-width: 0;
  }

  .scope-toolbar,
  .scope-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: 6px 14px;
    font-size: 13px;
    font-weight: 600;
  }

  .scope-toolbar {
    margin-bottom: 8px;
  }

  .scope-window {
    color: var(--text-muted);
  }

  .mode-switch {
    display: inline-flex;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-well);
  }

  .mode-switch button {
    min-height: 28px;
    padding: 0 10px;
    border: 0;
    color: var(--text-secondary);
    background: transparent;
    cursor: pointer;
  }

  .mode-switch button + button {
    border-left: 1px solid var(--border-strong);
  }

  .mode-switch button:hover {
    background: var(--bg-well-hover);
  }

  .mode-switch button:focus-visible {
    position: relative;
  }

  .mode-switch button[aria-pressed='true'] {
    color: var(--accent-strong);
    background: var(--bg-well-active);
    box-shadow: inset 0 -2px var(--accent);
  }

  :global(:is([data-theme='metalheart'], [data-theme='aluminum'])) .mode-switch button:not([aria-pressed='true']) {
    color: var(--chrome-bar-fg);
    background: var(--chrome-bar-bg);
  }

  .display-well {
    color: #bad5df;
    font-weight: 600;
    background: #071321;
    margin: 0;
    border: 1px solid #305162;
    border-radius: var(--radius-sm);
  }

  :global(:is([data-theme='metalheart'], [data-theme='aluminum'])) .display-well {
    box-shadow: inset 0 2px 5px #0008, 0 1px var(--bevel-top);
  }

  .axis-head {
    display: flex;
    justify-content: space-between;
    padding: 6px 10px 2px;
    color: #c8e8ec;
    font-size: 13px;
  }

  .chart {
    display: grid;
    grid-template-columns: minmax(24px, max-content) minmax(0, 1fr);
    column-gap: 7px;
    margin-inline: 9px;
    font-size: 13px;
  }

  .rate-axis {
    position: relative;
  }

  .rate-axis::before {
    content: attr(data-width-label);
    visibility: hidden;
  }

  .rate-axis span {
    position: absolute;
    right: 0;
    transform: translateY(-50%);
  }

  .plot {
    display: grid;
    place-items: center;
    position: relative;
    min-width: 0;
    height: clamp(152px, 22cqw, 214px);
  }

  .plot svg {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
  }

  .rule {
    vector-effect: non-scaling-stroke;
    stroke: #123040;
    stroke-width: 1;
  }

  .rule.major {
    stroke: #295563;
  }

  .trace {
    vector-effect: non-scaling-stroke;
    stroke: var(--signal);
    stroke-width: 1.5;
    stroke-linejoin: round;
    fill: none;
  }

  .trace.outbound {
    stroke: var(--transmit);
    stroke-dasharray: 5 3;
  }

  .fill {
    fill: #45cfee26;
  }

  .plot-note {
    position: relative;
    color: #d6eaef;
    background: #0a1d2b;
    box-shadow: 0 0 0 1px #254957;
    padding: 4px 9px;
    font-size: 13px;
    text-align: center;
  }

  .time-axis {
    position: relative;
    grid-column: 2;
    height: 23px;
  }

  .time-axis span {
    position: absolute;
    transform: translateX(-50%);
    white-space: nowrap;
  }

  .time-axis span:first-child { transform: none; }
  .time-axis span:last-child { transform: translateX(-100%); }

  .scope-footer {
    padding: 7px 9px;
    border-top: 1px solid #264454;
  }

  .legend,
  .readout,
  .readout dt {
    display: flex;
    align-items: center;
  }

  .legend { flex-wrap: wrap; gap: 4px 18px; margin: 0; }
  .readout, .readout dt { gap: 6px; }
  .readout dd { color: var(--signal); white-space: nowrap; margin: 0; }
  .readout.outbound dd { color: var(--transmit); }

  .swatch {
    width: 16px;
    border-top: 2px solid var(--signal);
  }

  .outbound .swatch {
    border-top: 2px dashed var(--transmit);
  }

  @container (max-width: 410px) {
    .time-axis .intermediate { display: none; }
  }

  @container (max-width: 246px) {
    .time-axis span:nth-child(3) { display: none; }
  }
</style>
