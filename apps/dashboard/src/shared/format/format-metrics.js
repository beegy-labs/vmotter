const formatter = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });
const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'];

export function formatBytes(bytes) {
  if (bytes == null) return '—';
  let unit = 0;
  while (bytes >= 1024 && unit < units.length - 1) {
    bytes /= 1024;
    unit += 1;
  }
  return `${formatter.format(bytes)} ${units[unit]}`;
}

export function formatMetricNumber(value) {
  return formatter.format(value);
}

export function formatNullableNumber(value) {
  return value == null ? '—' : value.toLocaleString();
}

export function formatByteRate(value) {
  return value == null ? '—' : formatBytes(value) + '/s';
}

export function formatMebibytes(value) {
  return formatBytes(value == null ? null : value * 1048576);
}
