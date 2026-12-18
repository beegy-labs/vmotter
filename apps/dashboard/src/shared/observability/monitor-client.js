const scopeFor = { metrics: 'metrics:read', history: 'history:read' };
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

export function monitorHistoryPoints(rows, metric) {
  return rows.map(row => ({ time: row.time_ms, value: row[bucketField[metric]] ?? null }));
}

function failure(status, message) {
  return Object.assign(new Error(message), { status });
}

export function createMonitorClient(api, id, capabilitiesEnabled, onChange, signal, fetchMonitor = fetch) {
  const resource = encodeURIComponent(id);
  const legacy = '/api/instances/' + resource;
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
      return { features: { metrics: 'legacy', history: 'legacy' } };
    }
    if (!force && policy && performance.now() - policy.checked < 4_000) return policy;
    if (policyRequest) return policyRequest;
    policyRequest = (async () => {
      try {
        const next = await api('/api/monitor-capabilities?resource_id=' + resource, {
          signal: AbortSignal.any([signal, AbortSignal.timeout(5_000)]), cache: 'no-store',
        });
        signal.throwIfAborted();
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
    if (mode === 'disabled') return { mode, data: null };
    try {
      if (mode !== 'monitor') {
        const data = await api(legacy + '/' + kind + (kind === 'history' ? '?hours=' + hours : ''),
          { ...options, signal: requestSignal });
        requestSignal.throwIfAborted();
        return { mode, data };
      }
      // Let Monitor choose its own clock when the requested history ends now.
      const parameters = kind === 'history' && hours !== 1
        ? '?hours=' + encodeURIComponent(hours) : '';
      const url = '/monitor/v1/instances/' + resource + '/' + kind + parameters;
      for (let attempt = 0; attempt < 2; attempt++) {
        const grant = await getToken(current);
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
        if (response.status === 401 && attempt === 0) {
          if (token === grant) token = undefined;
          await capabilities(true);
          requestSignal.throwIfAborted();
          continue;
        }
        const reason = await response.json().catch(() => ({}));
        requestSignal.throwIfAborted();
        throw failure(response.status, reason.error || 'Monitor query unavailable.');
      }
    } catch (error) {
      if (!requestSignal.aborted && ([401, 403, 404].includes(error.status)
        || error.message === 'policy_stale')) {
        // A legacy history 404 has historically meant there is no history.
        if (mode === 'monitor' || kind !== 'history' || error.status !== 404) invalidate();
      }
      throw error;
    }
  }

  return { capabilities, read };
}
