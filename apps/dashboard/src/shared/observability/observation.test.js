import test from 'node:test';
import assert from 'node:assert/strict';
import { roleCount } from './observation.js';

test('role totals preserve zero and reject incomplete snapshots', () => {
  const roles = [1, 2, 0].map(failed => ({ states: { failed, stale: 0 } }));
  assert.equal(roleCount(roles, 'failed'), 3);
  assert.equal(roleCount(roles, 'stale'), 0);
  assert.equal(roleCount([...roles, { states: {} }], 'failed'), null);
});
