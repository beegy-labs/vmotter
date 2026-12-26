import assert from 'node:assert/strict';
import test from 'node:test';
import { clusterPlacements, clusterStateLabel, nodeUpdates } from './managed-cluster.js';

test('placement adds the network only to otherwise identical choices and retains request IDs', () => {
  const a = { region: 'r', zone: 'z', zone_id: 'zone', vpc: 'service', vpc_id: 'one', version: '1.38' };
  const b = { ...a, vpc: 'internal', vpc_id: 'two' };
  const c = { ...b, version: '1.37' };
  assert.deepEqual(clusterPlacements([]), []);
  const [single] = clusterPlacements([a]);
  assert.equal(single.label, 'r / z · 1.38');
  const [first, second, third] = clusterPlacements([a, b, c]);
  assert.equal(first.label, single.label + ' · VPC service');
  assert.equal(second.label, single.label + ' · VPC internal');
  assert.equal(third.label, 'r / z · 1.37');
  assert.equal(first.key, single.key);
  assert.equal(second.vpc_id, 'two');
  assert.equal(new Set([first.key, second.key, third.key]).size, 3);
  assert.equal(a.label, undefined);
});

test('current, pending, retired and unknown clusters have distinct labels', () => {
  assert.deepEqual(['ready', 'unknown', 'absent', 'future'].map(clusterStateLabel),
    ['Ready', 'Pending', 'Deletion recorded', 'Unknown']);
});

const size = { vcpus: 2, memory_mib: 4096, root_disk_gib: 24, data_disk_gib: 100 };
const release = { ...size, subnet_ids: ['a'], release_id: 'current' };
const update = { node_ids: ['beta', 'alpha'], release_id: 'previous', subnet_id: 'a' };
const nodes = ['alpha', 'beta'].map(id => ({ ...size, id, state: 'ready' }));

test('updates identify the exact affected nodes with compatible placement and disks', () => {
  const [choice] = nodeUpdates({ nodes, updates: [update] }, [
    release, { ...release, subnet_ids: ['b'] }, { ...release, data_disk_gib: 80 },
    { ...release, release_id: 'previous' }, { ...release, vcpus: 4 },
  ]);
  assert.deepEqual(choice.choices, [release]);
  assert.deepEqual(choice.nodes.map(n => n.id), ['beta', 'alpha']);
  assert.equal(choice.active, false);
  const mixed = [{ ...nodes[0], memory_mib: 2048 }, nodes[1]];
  assert.deepEqual(nodeUpdates({ nodes: mixed, updates: [update] }, [release])[0].choices, []);
});

test('stale, missing and retiring nodes never offer a replacement', () => {
  assert.deepEqual(nodeUpdates(null, [release]), []);
  for (const state of ['not_ready', 'reclaiming', 'unknown', 'failed']) {
    const values = [nodes[0], { ...nodes[1], state }];
    assert.deepEqual(nodeUpdates({ nodes: values, updates: [update] }, [release])[0].choices, []);
  }
  assert.deepEqual(nodeUpdates({ nodes: [nodes[0]], updates: [update] }, [release]), []);
  assert.deepEqual(nodeUpdates({ nodes, updates: [{ ...update, node_ids: [] }] }, [release]), []);
});

test('joining, draining and reverting an update block subsequent changes', () => {
  for (const state of ['waiting', 'joining', 'draining', 'reverting']) {
    const [current] = nodeUpdates({ nodes, updates: [{ ...update, rollout: { state } }] }, [release]);
    assert.equal(current.active, true);
    assert.deepEqual(current.choices, []);
  }
});
