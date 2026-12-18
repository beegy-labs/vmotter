import test from 'node:test';
import assert from 'node:assert/strict';
import { formatBytes, formatByteRate, formatMebibytes, formatMetricNumber, formatNullableNumber, sumMeasurements } from './format-metrics.js';

test('unavailable measurements never look like zero or a valid rate', () => {
  for (const value of [null, undefined, NaN, Infinity]) {
    for (const format of [formatBytes, formatByteRate, formatMebibytes, formatMetricNumber, formatNullableNumber]) {
      assert.equal(format(value), '—');
    }
  }
  assert.equal(formatByteRate(0), '0 B/s');
});

test('a missing measurement invalidates the aggregate without hiding real zeros', () => {
  assert.equal(sumMeasurements([], 'ready'), null);
  assert.equal(sumMeasurements([{ ready: 1 }, { ready: null }], 'ready'), null);
  assert.equal(sumMeasurements([{ ready: 0 }], 'ready'), 0);
  assert.equal(sumMeasurements([{ ready: 1 }, { ready: 2 }], 'ready'), 3);
});
