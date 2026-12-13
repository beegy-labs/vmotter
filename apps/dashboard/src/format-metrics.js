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
