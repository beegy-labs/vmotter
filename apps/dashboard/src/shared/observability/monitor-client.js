const scopeFor = { metrics: 'metrics:read', history: 'history:read', logs: 'logs:read', raw_logs: 'logs:raw', events: 'events:read', traffic: 'traffic:read' };
const knownModes = new Set(['legacy', 'shadow', 'monitor', 'disabled']);
const bucketField = {
  cpu: 'cpu_percent',
  network_rx_bytes: 'network_rx_bytes_per_s',
  network_tx_bytes: 'network_tx_bytes_per_s',
  disk_read_bytes: 'disk_read_bytes_per_s',
  disk_write_bytes: 'disk_write_bytes_per_s',
  disk_read_requests: 'disk_read_iops',
  disk_write_requests: 'disk_write_iops',
};

export function monitorHistoryValue(row, metric) {
  return row[bucketField[metric]] ?? null;
}

export function monitorHistoryPoints(rows, metric) {
  return rows.map(row => ({ time: row.time_ms, value: monitorHistoryValue(row, metric) }));
}

function failure(status, message) {
  return Object.assign(new Error(message), { status });
}

export function createMonitorClient(api, id, capabilitiesEnabled, onChange, signal, fetchMonitor = fetch, resourceType = "instance") {
  const resource = encodeURIComponent(id);
  const collection = resourceType === 'load_balancer' ? 'load-balancers' : 'instances';
  let policy;
  let policyRequest;
  let lastPolicy;
  let token;
  let tokenRequest;
  let generation = new AbortController();

  function invalidate(reload = false) {
    generation.abort();
    generation = new AbortController();
    token = undefined;
    tokenRequest = undefined;
    policy = undefined;
    onChange(reload);
  }

  async function capabilities(force = false) {
    if (!capabilitiesEnabled) {
      return { features: { metrics: 'legacy', history: 'legacy', logs: 'disabled', raw_logs: 'disabled', events: 'disabled', traffic: 'legacy' } };
    }
    if (!force && policy && performance.now() - policy.checked < 4_000) return policy;
    if (policyRequest) return policyRequest;
    policyRequest = (async () => {
      try {
        const next = await api('/api/monitor-capabilities?resource_id=' + resource + '&resource_type=' + resourceType, {
          signal: AbortSignal.any([signal, AbortSignal.timeout(5_000)]), cache: 'no-store',
        });
        signal.throwIfAborted();
        next.features = { logs: 'disabled', raw_logs: 'disabled', events: 'disabled', traffic: 'disabled', ...next.features };
        if (typeof next.project_id !== 'string' || typeof next.revision !== 'string'
          || !Object.keys(scopeFor).every(kind => knownModes.has(next.features?.[kind]))) {
          throw failure(503, 'Monitor policy unavailable.');
        }
        if (lastPolicy && (lastPolicy.project_id !== next.project_id || lastPolicy.revision !== next.revision)) invalidate(true);
        lastPolicy = next;
        policy = { ...next, checked: performance.now() };
        return policy;
      } catch (error) {
        if (!signal.aborted) invalidate();
        throw error;
      }
    })().finally(() => { policyRequest = undefined; });
    return policyRequest;
  }

  async function getToken(current) {
    if (token && token.expires_at * 1000 - Date.now() > 20_000) return token;
    if (tokenRequest) return tokenRequest;
    const tokenSignal = AbortSignal.any([signal, generation.signal, AbortSignal.timeout(5_000)]);
    const requested = (async () => {
      const response = await api('/api/monitor-token', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          project_id: current.project_id,
          scopes: Object.keys(scopeFor).filter(kind => current.features[kind] === 'monitor')
            .map(kind => scopeFor[kind]),
        }),
        signal: tokenSignal,
        cache: 'no-store',
      });
      tokenSignal.throwIfAborted();
      if (response.monitor_url !== '/monitor/v1' || typeof response.access_token !== 'string'
        || !Number.isFinite(response.expires_at)) {
        throw failure(503, 'Monitor authorization unavailable.');
      }
      token = response;
      return response;
    })();
    tokenRequest = requested;
    try {
      return await requested;
    } finally {
      if (tokenRequest === requested) tokenRequest = undefined;
    }
  }

  async function read(kind, hours, options) {
    const current = await capabilities();
    const requestSignal = AbortSignal.any([options.signal, signal, generation.signal]);
    const mode = current.features[kind];
    if (mode !== 'monitor') return { mode: 'disabled', data: null };
    try {
      // Let Monitor choose its own clock when the requested history ends now.
      let route = kind;
      let parameters = '';
      if ((kind === 'history' || kind === 'traffic') && hours !== 1) parameters = '?hours=' + encodeURIComponent(hours);
      if (kind === 'raw_logs') {
        route = 'logs';
        const to = Date.now() - 5000;
        parameters = '?' + new URLSearchParams({
          raw: 'true', export: String(!!options.export),
          from_ms: String(to - 3600000), to_ms: String(to), request_id: crypto.randomUUID(),
        }).toString();
      }
      const url = '/monitor/v1/' + collection + '/' + resource + '/' + route + parameters;
      let retriedUnauthorized = false;
      for (const delay of [0, 500, 1_000, 2_000, 2_000, 2_000]) {
        if (delay) await waitForPolicy(delay, requestSignal);
        let grant;
        try { grant = await getToken(current); } catch (error) {
          if (error.status === 503 && /synchronizing/i.test(error.message)) continue;
          throw error;
        }
        requestSignal.throwIfAborted();
        const response = await fetchMonitor(url, {
          ...options, signal: requestSignal, credentials: 'omit',
          headers: { Authorization: 'Bearer ' + grant.access_token },
        });
        requestSignal.throwIfAborted();
        if (response.ok) {
          const data = await response.json();
          requestSignal.throwIfAborted();
          return { mode, data };
        }
        const reason = await response.json().catch(() => ({}));
        requestSignal.throwIfAborted();
        if (response.status === 401 && !retriedUnauthorized) {
          retriedUnauthorized = true;
          if (token === grant) token = undefined;
          await capabilities(true);
          requestSignal.throwIfAborted();
          continue;
        }
        if (response.status === 503 && reason.error === 'policy_stale') continue;
        throw failure(response.status, reason.error || 'Monitor query unavailable.');
      }
      throw failure(503, 'Monitor query unavailable.');
    } catch (error) {
      if (!requestSignal.aborted && ([401, 403, 404].includes(error.status)
        || error.message === 'policy_stale')) {
        invalidate();
      }
      throw error;
    }
  }

  return { capabilities, read };
}

// A newly authenticated session can reach Master before Monitor receives its policy.
export function createInstallationReader(api, scopes, fetchMonitor = fetch) {
  let grant;
  return async (path, { signal }) => {
    let lastFailure;
    for (const delay of [0, 500, 1_000, 2_000, 2_000, 2_000]) {
      if (delay) await waitForPolicy(delay, signal);
      if (!grant || grant.expires_at * 1000 - Date.now() < 20_000) {
        let token;
        try {
          token = await api('/api/monitor-token', {
            method: 'POST', signal, cache: 'no-store', headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ scope_type: 'installation', scopes }),
          });
        } catch (error) {
          if (error.status !== 503 || !/synchronizing/i.test(error.message)) throw error;
          lastFailure = error;
          continue;
        }
        signal.throwIfAborted();
        if (token?.monitor_url !== '/monitor/v1' || typeof token.access_token !== 'string'
          || !Number.isFinite(token.expires_at)) throw failure(503, 'Monitor authorization unavailable.');
        grant = token;
      }
      signal.throwIfAborted();
      const token = grant;
      const response = await fetchMonitor('/monitor/v1/' + path, {
        signal, cache: 'no-store', credentials: 'omit',
        headers: { Authorization: 'Bearer ' + token.access_token },
      });
      signal.throwIfAborted();
      if (response.ok) return response.json();
      const reason = await response.json().catch(() => ({}));
      const error = failure(response.status, 'Monitor query unavailable.');
      if (response.status === 401 && grant === token) grant = undefined;
      if (response.status !== 401 && (response.status !== 503 || reason.error !== 'policy_stale')) throw error;
      lastFailure = error;
    }
    throw lastFailure;
  };
}

function waitForPolicy(ms, signal) {
  signal.throwIfAborted();
  return new Promise((resolve, reject) => {
    const abort = () => {
      clearTimeout(timer);
      reject(signal.reason);
    };
    const timer = setTimeout(() => {
      signal.removeEventListener('abort', abort);
      resolve();
    }, ms);
    signal.addEventListener('abort', abort, { once: true });
  });
}

export function createFleetEventReader(api, fetchMonitor = fetch) {
  const read = createInstallationReader(api, ['events:read'], fetchMonitor);
  return (params, options) => read('fleet/events?' + params, options);
}
