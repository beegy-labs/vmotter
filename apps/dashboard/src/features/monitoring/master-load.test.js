import test from 'node:test';
import assert from 'node:assert/strict';
import { masterSample } from './master-load.js';

const now = Date.now();
const node = { uid:'a', cpu:4, usedCpu:500000000, memory:100, usedMemory:20,
  rx:300, tx:600, sampled:new Date(now).toISOString() };
const first = masterSample(node, null, now);
test('capacity percentages and rates use independent units', () => {
  assert.equal(first.cpu,12.5);
  assert.equal(first.memory,20);
  assert.equal(first.rxRate,null);
  const next = masterSample(node, {...first,time:now-30000,rx:0,tx:300},now);
  assert.equal(next.rxRate,10);
  assert.equal(next.txRate,10);
});
test('missing, stale, reset and replaced samples cannot fake idle traffic', () => {
  assert.equal(masterSample(node,null,now+91000),null);
  assert.equal(masterSample({...node,usedCpu:null},null,now).cpu,null);
  for (const previous of [first,{...first,time:now-30000,rx:400},{...first,time:now-30000,uid:'b'}]) {
    assert.equal(masterSample(node,previous,now).rxRate,null);
  }
});
