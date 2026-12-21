import test from 'node:test';
import assert from 'node:assert/strict';
import { pollObservation, roleCount } from './observation.js';

test('role totals preserve zero and reject incomplete snapshots', () => {
  const roles = [1, 2, 0].map(failed => ({ states: { failed, stale: 0 } }));
  assert.equal(roleCount(roles, 'failed'), 3);
  assert.equal(roleCount(roles, 'stale'), 0);
  assert.equal(roleCount([...roles, { states: {} }], 'failed'), null);
});

test('observation polling keeps the last report after a transient error and clears it on denial', async () => {
  const report = { configured: true };
  const state = {};
  let requests = 0;
  const { refresh } = pollObservation(state, async () => {
    requests++;
    if (requests === 1) return report;
    throw Object.assign(new Error('Unavailable'), { status: requests === 2 ? 503 : 403 });
  });

  await refresh();
  assert.equal(state.report, report);
  await refresh();
  assert.equal(state.error.status, 503);
  assert.equal(state.report, report);
  await refresh();
  assert.equal(state.denied, true);
  assert.equal(state.report, null);
  await refresh();
  assert.equal(requests, 3);
});

test('observation polling coalesces requests and ignores a response after unmount', async () => {
  const state = { report: null };
  let signal;
  let finish;
  let requests = 0;
  const { start, refresh } = pollObservation(state, options => {
    requests++;
    signal = options.signal;
    return new Promise(resolve => { finish = resolve; });
  });

  const stop = start();
  try {
    await refresh();
    assert.equal(requests, 1);
    stop();
    assert.equal(signal.aborted, true);
    finish({ obsolete: true });
    await Promise.resolve();
    assert.equal(state.report, null);
  } finally {
    stop();
  }
});
