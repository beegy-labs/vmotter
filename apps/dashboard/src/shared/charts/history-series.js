export const legacyHistoryWindows = Object.freeze([1, 24]);

const MAX_VM_SAMPLE_GAP_MS = 75_000;
const EDGE_BUCKET_MS = 60_000;

const MAX_COUNTER = (1n << 64n) - 1n;

function counterInteger(value) {
  if (typeof value === 'number') {
    return Number.isSafeInteger(value) && value >= 0 ? BigInt(value) : null;
  }
  if (typeof value !== 'string' || !/^[0-9]{1,20}$/.test(value)) return null;
  const integer = BigInt(value);
  return integer <= MAX_COUNTER ? integer : null;
}

export function counterRate(value, previous, elapsed, maximumGap = Infinity) {
  if (!Number.isFinite(elapsed) || elapsed <= 0 || elapsed > maximumGap) return null;
  // Legacy responses carry JSON numbers. Preserve their existing behavior.
  if (typeof value === 'number' && typeof previous === 'number') {
    if (!Number.isFinite(value) || !Number.isFinite(previous) || value < previous) return null;
    return (value - previous) / (elapsed / 1000);
  }
  const currentCounter = counterInteger(value);
  const previousCounter = counterInteger(previous);
  if (currentCounter === null || previousCounter === null || currentCounter < previousCounter) return null;
  return Number(currentCounter - previousCounter) / (elapsed / 1000);
}

export function cpuUtilization(sample, previous, elapsed, maximumGap = Infinity) {
  if (!previous || sample.vcpus !== previous.vcpus || !(sample.vcpus > 0)) return null;
  const rate = counterRate(sample.cpu_time_ns, previous.cpu_time_ns, elapsed, maximumGap);
  return rate == null ? null : rate / (10_000_000 * sample.vcpus);
}

export function instanceHistoryPoints(rows, metric) {
  const points = [];
  let previous = null;
  for (const sample of [...rows].sort((a, b) => a.sampled_at_ms - b.sampled_at_ms)) {
    const time = sample.sampled_at_ms;
    if (!Number.isFinite(time) || (previous && time <= previous.sampled_at_ms)) continue;
    const elapsed = previous ? time - previous.sampled_at_ms : 0;
    const value = metric === 'cpu'
      ? cpuUtilization(sample, previous, elapsed, MAX_VM_SAMPLE_GAP_MS)
      : counterRate(sample[metric], previous?.[metric], elapsed, MAX_VM_SAMPLE_GAP_MS);
    points.push({ time, value });
    previous = sample;
  }
  return points;
}

export function trafficHistoryPoints(rows, hostname, metric) {
  return rows.filter((row) => row.hostname === hostname && Number.isFinite(row.window_start))
    .map((row) => ({
      time: row.window_start * 1000,
      value: metric === 'error_rate'
        ? (row.requests > 0 && Number.isFinite(row.errors_5xx) ? row.errors_5xx / row.requests * 100 : null)
        : (Number.isFinite(row[metric]) ? row[metric] : null)
    }))
    .sort((a, b) => a.time - b.time);
}

export function splitHistory(points, maximumGap) {
  const segments = [];
  let segment = [];
  for (const point of points) {
    const last = segment.at(-1);
    if (!Number.isFinite(point.value) || (last && point.time - last.time > maximumGap)) {
      if (segment.length) segments.push(segment);
      segment = [];
    }
    if (Number.isFinite(point.value)) segment.push(point);
  }
  if (segment.length) segments.push(segment);
  return segments;
}

export const instancePlotGap = MAX_VM_SAMPLE_GAP_MS;
export const trafficPlotGap = EDGE_BUCKET_MS;

export function periodResponseRate(rows) {
  let requests = 0;
  let errors = 0;
  for (const row of rows) {
    if (!Number.isFinite(row.requests) || !Number.isFinite(row.errors_5xx)) return null;
    requests += row.requests;
    errors += row.errors_5xx;
  }
  return requests > 0 ? errors / requests * 100 : null;
}

// The traffic API timestamps the start of each one-minute bucket.
export function trafficWindow(rows, end) {
  const latest = rows.reduce((time, row) => Number.isFinite(row.window_start)
    ? Math.max(time, row.window_start * 1000) : time, -Infinity);
  return Number.isFinite(latest)
    ? { latest, missing: end - latest > 2 * EDGE_BUCKET_MS }
    : null;
}
