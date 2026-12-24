import test from 'node:test';
import assert from 'node:assert/strict';
import { combinedPoints, storedSeries } from './stored-series.js';

test('VKS aggregate weights utilization by capacity and preserves missing buckets', () => {
  const sample = (uid, cpu, used_cpu, memory, used_memory) => ({
    time_ms: 60_000, sampled_at_ms: 61_250,
    payload: JSON.stringify({ uid, host: uid, role: 'worker', cpu, used_cpu, memory, used_memory })
  });
  const rows = [sample('one', 1, 1e9, 100, 80), sample('two', 3, 0, 300, 0)];
  const nodes = storedSeries(rows, 'vks', 60_000);
  assert.equal(combinedPoints(nodes, 'cpu')[0].value, 25);
  assert.equal(combinedPoints(nodes, 'memory')[0].value, 20);
  assert.deepEqual(combinedPoints(nodes, 'rx'), []);
  rows.push({ ...sample('one', 1, 0, 100, 0), time_ms: 120_000, sampled_at_ms: 121_250,
    payload: JSON.stringify({ uid: 'one', role: 'worker', rx: 120 }) });
  rows[0].payload = JSON.stringify({ ...JSON.parse(rows[0].payload), rx: 0 });
  assert.deepEqual(combinedPoints(storedSeries(rows, 'vks', 60_000), 'rx'),
    [{ time: 120_000, value: 2, count: 1, sampled: 121_250 }]);
});

test('host utilization uses stored timestamps and avoids counter resets', () => {
  const rows = [
    {host:'host',time_ms:60_000,sampled_at_ms:61_000,cpu_time_ns:'1000000000',vcpus:2,memory:'8',available:'4',rx:'20'},
    {host:'host',time_ms:120_000,sampled_at_ms:121_000,cpu_time_ns:'61000000000',vcpus:2,memory:'8',available:'3',rx:'10'}
  ];
  const series = storedSeries(rows,'physical',60_000);
  assert.deepEqual(combinedPoints(series,'cpu'),[{time:120_000,value:50,count:1,sampled:121_000}]);
  assert.deepEqual(combinedPoints(series,'rx'),[]);
});

test('zero Edge bytes are observed data and missing sources do not create zeroes', () => {
  const row = {time_ms:60_000,payload:JSON.stringify({host:'edge',seconds:30,rx:0})};
  const series = storedSeries([row],'edge',60_000);
  assert.deepEqual(combinedPoints(series,'rx'),[{time:60_000,value:0,count:1,sampled:60_000}]);
  assert.deepEqual(combinedPoints(series,'tx'),[]);
});

test('identical node identities in separate clusters are counted independently', () => {
  const rows = ['blue', 'green'].map(cluster => ({
    time_ms: 60_000, payload: JSON.stringify({ cluster, uid: 'node', host: 'node', cpu: 1, used_cpu: 1e9 }),
  }));
  const points = combinedPoints(storedSeries(rows, 'vks', 60_000), 'cpu');
  assert.equal(points[0].count, 2);
});

test('Edge traffic uses the change since the previous saved counter, with a fresh meter window after reset', () => {
  const rows = [
    [60_000, 600, 40_000],
    [120_000, 660, 41_200],
    [180_000, 30, 300],
  ].map(([time_ms, seconds, rx]) => ({
    time_ms, payload: JSON.stringify({ host: 'edge', seconds, rx }),
  }));
  assert.deepEqual(combinedPoints(storedSeries(rows, 'edge', 60_000), 'rx').map(point => point.value),
    [20, 10]);
});
