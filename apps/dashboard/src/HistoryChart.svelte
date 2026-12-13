<script>
  import { splitHistory } from './history-series.js';
  let { points, hours, end, label, format, maximumGap, t } = $props();
  let canvas = $state(null);
  let active = $state(-1);
  const date = new Intl.DateTimeFormat(undefined, {
    month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit'
  });
  let start = $derived(end - hours * 3_600_000);
  let visible = $derived(points.filter(({ time }) => time >= start && time <= end));
  let segments = $derived(splitHistory(visible, maximumGap));
  let available = $derived(segments.flat());
  let selected = $derived(active >= 0 ? available[active] : available.at(-1));
  let peak = $derived(Math.max(1, ...available.map(({ value }) => value)));

  $effect(() => {
    const element = canvas;
    const paths = segments;
    const from = start;
    const to = end;
    const max = peak;
    const mark = selected;
    if (!element || !paths.length) return;

    function draw() {
      const width = element.clientWidth;
      const height = element.clientHeight;
      if (!width || !height) return;
      const ratio = Math.min(devicePixelRatio, 2);
      element.width = width * ratio;
      element.height = height * ratio;
      const ctx = element.getContext('2d');
      if (!ctx) return;
      ctx.scale(ratio, ratio);
      const styles = getComputedStyle(element);
      const grid = styles.getPropertyValue('--line').trim() || '#d5e2d8';
      const accent = styles.getPropertyValue('--accent').trim() || '#08734c';
      const x = (time) => 4 + (time - from) / (to - from) * (width - 8);
      const y = (value) => height - 6 - value / max * (height - 12);
      ctx.strokeStyle = grid;
      ctx.lineWidth = 1;
      ctx.beginPath();
      for (const value of [0, max / 2, max]) {
        ctx.moveTo(4, y(value));
        ctx.lineTo(width - 4, y(value));
      }
      ctx.stroke();
      ctx.strokeStyle = accent;
      ctx.fillStyle = accent;
      ctx.lineWidth = 2;
      for (const path of paths) {
        if (path.length === 1) {
          ctx.beginPath();
          ctx.arc(x(path[0].time), y(path[0].value), 2, 0, Math.PI * 2);
          ctx.fill();
          continue;
        }
        ctx.beginPath();
        for (const [index, point] of path.entries()) {
          if (index === 0) ctx.moveTo(x(point.time), y(point.value));
          else ctx.lineTo(x(point.time), y(point.value));
        }
        ctx.stroke();
      }
      if (mark) {
        ctx.beginPath();
        ctx.arc(x(mark.time), y(mark.value), 3.5, 0, Math.PI * 2);
        ctx.fill();
      }
    }

    const observer = new ResizeObserver(draw);
    observer.observe(element);
    draw();
    return () => observer.disconnect();
  });
</script>

{#if available.length}
  <figure aria-label={label}>
    <div class="chart-area">
      <div class="axis" aria-hidden="true"><span>{format(peak)}</span><span>{format(peak / 2)}</span><span>{format(0)}</span></div>
      <canvas bind:this={canvas} aria-hidden="true"></canvas>
    </div>
    <div class="times muted" aria-hidden="true"><span>{date.format(start)}</span><span>{date.format(end)}</span></div>
    <figcaption>
      {#if available.length > 1}
        <input type="range" min="0" max={available.length - 1}
          value={selected ? available.indexOf(selected) : available.length - 1}
          oninput={(event) => { active = event.currentTarget.valueAsNumber; }}
          aria-label={t('Select a recorded point')}
          aria-valuetext={selected ? `${date.format(selected.time)} · ${format(selected.value)}` : undefined} />
      {/if}
      {#if selected}<output>{date.format(selected.time)} · <strong>{format(selected.value)}</strong></output>{/if}
    </figcaption>
  </figure>
{:else}
  <p class="muted" role="status">{t('No valid points for this metric.')}</p>
{/if}

<style>
  figure { margin: 1rem 0; min-width: 0; }
  .chart-area { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: .4rem; align-items: stretch; }
  .axis { display: flex; flex-direction: column; justify-content: space-between; text-align: right; font-size: .72rem; padding: .15rem 0; }
  canvas { display: block; width: 100%; height: 10rem; }
  .times { display: flex; flex-wrap: wrap; justify-content: space-between; gap: .25rem .6rem; font-size: .72rem; margin: .15rem 0 .5rem; }
  figcaption { display: flex; gap: .5rem 1rem; flex-wrap: wrap; align-items: center; font-size: .85rem; }
  input { flex: 1 1 8rem; min-width: 0; }
</style>
