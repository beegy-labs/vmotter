import { counterRate } from '../../shared/charts/history-series.js';

function numeric(value) {
  if (value == null || value === '') return null;
  const parsed = Number(value);
  return Number.isFinite(parsed) && parsed >= 0 ? parsed : null;
}

function utilization(used, total) {
  const value = numeric(used);
  const weight = numeric(total);
  return value != null && weight > 0 ? { value: 100 * value / weight, weight } : null;
}

export function storedSeries(rows, kind, step) {
  const sources = new Map();
  for (const row of [...rows].sort((a, b) => a.time_ms - b.time_ms)) {
    const item = row.payload ? JSON.parse(row.payload) : row;
    const uid = item.uid ?? item.host ?? 'edge';
    const id = item.cluster ? item.cluster + '/' + uid : uid;
    const source = sources.get(id) ?? { id, name: item.host ?? 'Edge', cluster: item.cluster, role: item.role, samples: [] };
    const before = source.previous;
    const time = row.sampled_at_ms ?? row.time_ms;
    const elapsed = time - before?.time;
    const gap = step * 1.5;
    let cpu = null;
    let memory = null;
    let rx = null;
    let tx = null;
    if (kind === 'edge') {
      const seconds = numeric(item.seconds);
      const previousSeconds = numeric(before?.item.seconds);
      const interval = 1000 * (seconds - previousSeconds);
      if (previousSeconds != null && interval > 0 && Math.abs(interval - elapsed) <= 5_000) {
        rx = counterRate(item.rx, before.item.rx, interval, gap);
        tx = counterRate(item.tx, before.item.tx, interval, gap);
      } else if (seconds > 0 && seconds * 1000 <= gap) {
        rx = numeric(item.rx) == null ? null : Number(item.rx) / seconds;
        tx = numeric(item.tx) == null ? null : Number(item.tx) / seconds;
      }
    } else {
      rx = counterRate(item.rx, before?.item.rx, elapsed, gap);
      tx = counterRate(item.tx, before?.item.tx, elapsed, gap);
      if (kind === 'physical') {
        const active = counterRate(item.cpu_time_ns, before?.item.cpu_time_ns, elapsed, gap);
        const capacity = numeric(item.memory);
        const free = numeric(item.available);
        if (before?.item.vcpus === item.vcpus) cpu = utilization(active, item.vcpus * 1e9);
        if (capacity != null && free != null && free <= capacity) memory = utilization(capacity - free, capacity);
      } else {
        cpu = utilization(item.used_cpu, item.cpu * 1e9);
        memory = utilization(item.used_memory, item.memory);
      }
    }
    if (!before || before.time !== time) {
      source.samples.push({ time: row.time_ms, sampled: time, cpu, memory, rx, tx });
      source.previous = { time, item };
    }
    sources.set(id, source);
  }
  return [...sources.values()];
}

export function combinedPoints(sources, metric) {
  const buckets = new Map();
  for (const source of sources) {
    for (const sample of source.samples) {
      const value = sample[metric];
      if (value == null) continue;
      const bucket = buckets.get(sample.time) ?? { total: 0, weight: 0, count: 0, sampled: 0 };
      bucket.total += typeof value === 'number' ? value : value.value * value.weight;
      bucket.weight += typeof value === 'number' ? 0 : value.weight;
      bucket.count++;
      bucket.sampled = Math.max(bucket.sampled, sample.sampled);
      buckets.set(sample.time, bucket);
    }
  }
  return [...buckets].sort(([a], [b]) => a - b)
    .map(([time, { total, weight, count, sampled }]) => ({ time, value: weight ? total / weight : total, count, sampled }));
}
