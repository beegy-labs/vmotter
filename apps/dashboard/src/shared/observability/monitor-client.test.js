import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createFleetEventReader, createMonitorClient } from './monitor-client.js';

const grant = access_token => ({ access_token, expires_at: Date.now() / 1000 + 120, monitor_url: '/monitor/v1' });
const policy = (revision, metrics = 'monitor', history = 'monitor') => ({
  revision, project_id: 'vm-project', features: { metrics, history },
});
const options = { signal: new AbortController().signal };
const response = (status, payload) => new Response(JSON.stringify(payload), { status });

test('monitor shares one token across simultaneous requests and sends no session cookie', async () => {
  const calls = [];
  const client = createMonitorClient(async (url, init) => {
    calls.push(url);
    if (url.startsWith('/api/monitor-capabilities')) return policy('1');
    assert.deepEqual(JSON.parse(init.body), { project_id: 'vm-project', scopes: ['metrics:read', 'history:read'] });
    return grant('test');
  }, 'job', true, () => {}, options.signal, async (url, init) => {
    assert.equal(init.credentials, 'omit');
    assert.equal(init.headers.Authorization, 'Bearer test');
    calls.push(url);
    return response(200, { result: url });
  });
  await Promise.all([client.read('metrics', undefined, options), client.read('history', 24, options)]);
  assert.equal(calls.filter(url => url === '/api/monitor-token').length, 1);
  assert.ok(calls.includes('/monitor/v1/instances/job/history?hours=24'));
});

test('policy changes abort in-flight results and disabled mode does not send a query', async () => {
  let current = policy('1');
  let release;
  let started;
  let invalidated = 0;
  const inFlight = new Promise(resolve => { started = resolve; });
  const client = createMonitorClient(async url => url === '/api/monitor-token' ? grant('test') : current,
    'job', true, () => { invalidated++; }, options.signal, () => {
      started();
      return new Promise(resolve => { release = resolve; });
    });
  const data = client.read('metrics', undefined, options);
  await inFlight;
  current = policy('2', 'disabled');
  await client.capabilities(true);
  release(response(200, { cpu_time_ns: '123' }));
  await assert.rejects(data, { name: 'AbortError' });
  assert.deepEqual(await client.read('metrics', undefined, options), { mode: 'disabled', data: null });
  assert.equal(invalidated, 1);
});

test('monitor retries an unauthorized token once, then purges authorization', async () => {
  let minted = 0;
  let reads = 0;
  let invalidated = 0;
  const client = createMonitorClient(async url => url === '/api/monitor-token' ? grant(String(++minted)) : policy('1'),
    'job', true, () => { invalidated++; }, options.signal, async () => {
      reads++;
      return response(401, { error: 'invalid_identity' });
    });
  await assert.rejects(client.read('metrics', undefined, options), { status: 401 });
  assert.equal(minted, 2);
  assert.equal(reads, 2);
  assert.equal(invalidated, 1);
});

test('VM metrics and history never fall back to request-time collection', async () => {
  for (const [enabled, mode] of [[false, 'legacy'], [true, 'legacy'], [true, 'shadow']]) {
    const client = createMonitorClient(async url => {
      assert.match(url, /^\/api\/monitor-capabilities\?/);
      return policy('1', mode, mode);
    }, 'job', enabled, () => {}, options.signal, () => assert.fail('Unexpected Monitor request'));
    assert.deepEqual(await client.read('metrics', undefined, options), { mode: 'disabled', data: null });
    assert.deepEqual(await client.read('history', 1, options), { mode: 'disabled', data: null });
  }
});

test('load balancer traffic does not query the compatibility API', async () => {
  const client = createMonitorClient(async url => {
    assert.match(url, /^\/api\/monitor-capabilities\?/);
    const p = policy('1');
    p.features.traffic = 'shadow';
    return p;
  }, 'lb', true, () => {}, options.signal, () => assert.fail('Unexpected Monitor request'), 'load_balancer');
  assert.deepEqual(await client.read('traffic', 1, options), { mode: 'disabled', data: null });
});

test('fleet history uses installation event access without forwarding the session cookie', async () => {
  let issued = 0;
  const read = createFleetEventReader(async (url, init) => {
    assert.equal(url, '/api/monitor-token');
    assert.deepEqual(JSON.parse(init.body), { scope_type: 'installation', scopes: ['events:read'] });
    issued++;
    return grant('fleet');
  }, async (url, init) => {
    assert.match(url, /^\/monitor\/v1\/fleet\/events\?/);
    assert.equal(init.credentials, 'omit');
    assert.equal(init.headers.Authorization, 'Bearer fleet');
    return response(200, { rows: [] });
  });
  await read('recent=true', options);
  assert.deepEqual(await read('offset=25', options), { rows: [] });
  assert.equal(issued, 1);
});

test('fleet history retries token and policy synchronization before reporting a failure', async () => {
  let attempts = 0;
  let reads = 0;
  const read = createFleetEventReader(async () => {
    if (++attempts === 1) throw Object.assign(new Error('Monitor policy is synchronizing.'), { status: 503 });
    return grant('fleet');
  }, async () => ++reads === 1
    ? response(401, { error: 'invalid_identity' })
    : response(200, { rows: [{ id: 1 }] }));
  assert.deepEqual(await read('recent=true', options), { rows: [{ id: 1 }] });
  assert.equal(attempts, 3);
  assert.equal(reads, 2);
});

test('fleet history does not immediately retry an unavailable ClickHouse', async () => {
  let reads = 0;
  const read = createFleetEventReader(async () => grant('fleet'), async () => {
    reads++;
    return response(503, { error: 'storage_unavailable' });
  });
  await assert.rejects(read('recent=true', options), { status: 503 });
  assert.equal(reads, 1);
});

test('missing monitor credentials stop the history request before it is sent', async () => {
  const read = createFleetEventReader(async () => null, () => assert.fail('no grant'));
  await assert.rejects(read('', { signal: new AbortController().signal }), { status: 503 });
});
