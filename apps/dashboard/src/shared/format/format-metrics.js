const formatter = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });
const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'];

export function formatBytes(bytes) {
  if (!Number.isFinite(bytes)) return '—';
  let unit = 0;
  while (bytes >= 1024 && unit < units.length - 1) {
    bytes /= 1024;
    unit += 1;
  }
  return `${formatter.format(bytes)} ${units[unit]}`;
}

export function formatMetricNumber(value) {
  return Number.isFinite(value) ? formatter.format(value) : '—';
}

export function formatNullableNumber(value) {
  return !Number.isFinite(value) ? '—' : value.toLocaleString();
}

export function formatByteRate(value) {
  return !Number.isFinite(value) ? '—' : formatBytes(value) + '/s';
}

export function formatMebibytes(value) {
  return formatBytes(value == null ? null : value * 1048576);
}

export function sumMeasurements(rows, key) {
  if (!rows.length || !rows.every(row => Number.isFinite(row[key]))) return null;
  return rows.reduce((total, row) => total + row[key], 0);
}
