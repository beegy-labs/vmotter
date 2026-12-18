export const observationLabels = Object.freeze({
  current: 'Current',
  collecting: 'Waiting for observation',
  stale: 'Collection delayed',
  failed: 'Collection failed',
});

export const observationRefreshMs = 30000;

export function observationOptions(signal) {
  return {
    cache: 'no-store',
    signal: AbortSignal.any([signal, AbortSignal.timeout(10000)]),
  };
}

export function previousPageOffset(page, offset) {
  // Older controllers omit the previous offset and always return 25 rows.
  return page.previous_offset ?? Math.max(offset - 25, 0);
}

// Counts represent role registrations. One server can contribute multiple roles.
export function roleCount(roles, state) {
  const counts = roles.map(role => role.states[state]);
  return counts.length && counts.every(Number.isInteger)
    ? counts.reduce((sum, count) => sum + count, 0) : null;
}
