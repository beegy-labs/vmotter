import { counterRate } from './history-series.js';
import assert from 'node:assert/strict';
import test from 'node:test';
import { trafficWindow, periodResponseRate, instanceHistoryPoints, instancePlotGap, splitHistory, trafficHistoryPoints, trafficPlotGap } from './history-series.js';

test('VM history distinguishes idle, resets, duplicate timestamps, and missing samples', () => {
  const sample = (time, bytes) => ({ sampled_at_ms: time, network_rx_bytes: bytes });
  const points = instanceHistoryPoints([
    sample(90_000, 1200), sample(0, 1000), sample(30_000, 1000),
    sample(30_000, 99_000), sample(60_000, 300), sample(180_000, 1500),
    sample(210_000, null), sample(240_000, 3600)
  ], 'network_rx_bytes');
  assert.deepEqual(points.map(({ value }) => value), [null, 0, null, 30, null, null, null]);
  assert.deepEqual(splitHistory(points, instancePlotGap).map((segment) => segment.length), [1, 1]);
});

test('CPU history normalizes by VM capacity and starts again after a vCPU change', () => {
  const rows = [
    { sampled_at_ms: 0, cpu_time_ns: 10e9, vcpus: 2 },
    { sampled_at_ms: 30_000, cpu_time_ns: 40e9, vcpus: 2 },
    { sampled_at_ms: 60_000, cpu_time_ns: 70e9, vcpus: 4 },
    { sampled_at_ms: 90_000, cpu_time_ns: 100e9, vcpus: 4 }
  ];
  assert.deepEqual(instanceHistoryPoints(rows, 'cpu').map(({ value }) => value), [null, 50, null, 25]);
});

test('LB history keeps hostnames separate and skips missing minute buckets', () => {
  const rows = [
    { hostname: 'public.example.net', window_start: 60, requests: 20, errors_5xx: 1 },
    { hostname: 'private.example.net', window_start: 120, requests: 80, errors_5xx: 20 },
    { hostname: 'public.example.net', window_start: 180, requests: 0, errors_5xx: 0 },
    { hostname: 'public.example.net', window_start: 240, requests: 10, errors_5xx: 0 }
  ];
  const points = trafficHistoryPoints(rows, 'public.example.net', 'error_rate');
  assert.deepEqual(points.map(({ value }) => value), [5, null, 0]);
  assert.deepEqual(splitHistory(points, trafficPlotGap).map((segment) => segment.length), [1, 1]);
  const requests = trafficHistoryPoints(rows, 'public.example.net', 'requests');
  assert.deepEqual(splitHistory(requests, trafficPlotGap).map((segment) => segment.length), [1, 2]);
});

test('period 5xx rate weights observed minutes by request count', () => {
  const minute = (requests, errors_5xx) => ({ requests, errors_5xx });
  assert.equal(periodResponseRate([minute(1, 1), minute(99, 0)]), 1);
  assert.equal(periodResponseRate([minute(1, 0)]), 0);
  assert.equal(periodResponseRate([minute(0, 0)]), null);
  assert.equal(periodResponseRate([minute(1, null)]), null);
  assert.equal(periodResponseRate([]), null);
});

test('traffic freshness allows the current and last completed minute, regardless of order', () => {
  const rows = [{ window_start: 30 }, { window_start: 60 }, { window_start: null }];
  assert.equal(trafficWindow([], 180000), null);
  assert.deepEqual(trafficWindow(rows, 180000), { latest: 60000, missing: false });
  assert.equal(trafficWindow(rows.reverse(), 180001).missing, true);
});


test('rates preserve one-unit deltas above the JavaScript safe integer limit', () => {
  assert.equal(counterRate('18446744073709551615', '18446744073709551614', 1000), 1);
  assert.equal(counterRate('9007199254740993', '9007199254740992', 500), 2);
  assert.equal(counterRate('18446744073709551616', '1', 1000), null);
  assert.equal(counterRate('1', '2', 1000), null);
  assert.equal(counterRate(null, '2', 1000), null);
  assert.equal(counterRate(20, 10, 500), 20);
});
