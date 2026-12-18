import { balancerName } from './balancer.js';

export function createBalancerModel(api, navigate, refresh, workspace) {
  let selectedPool = $state('');
  let pool = $derived(loadBalancers?.find(item => item.hostname === selectedPool));
  let balancer = $state(null);
  let loadBalancers = $state(null);
  let balancerTraffic = $state(null);
  let trafficFailed = $state(false);
  let refreshedAt = $state(null);

  $effect(() => {
    if (!['load-balancers', 'balancer-traffic'].includes(workspace.page) || !workspace.connected) return;
    const controller = new AbortController();
    let timer;
    async function refreshTraffic() {
      try {
        const result = await api('/api/load-balancers/traffic', { signal: AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]), cache: 'no-store' });
        if (controller.signal.aborted) return;
        trafficFailed = !result;
        refreshedAt = new Date();
        balancerTraffic = result;
      } catch {
        if (controller.signal.aborted) return;
        trafficFailed = true;
        balancerTraffic = null;
      }
      timer = setTimeout(refreshTraffic, 15000);
    }
    void refreshTraffic();
    return () => {
      controller.abort();
      clearTimeout(timer);
      trafficFailed = false;
      refreshedAt = null;
      balancerTraffic = null;
    };
  });

  let listRequest;
  async function refreshLoadBalancers() {
    listRequest?.abort();
    const request = new AbortController();
    listRequest = request;
    try {
      const result = await api('/api/load-balancers', { cache: 'no-store', signal: request.signal });
      if (!request.signal.aborted) loadBalancers = result;
    } catch (failure) {
      if (!request.signal.aborted) workspace.error = failure.message;
    }
  }

  function openLoadBalancers() {
    selectedPool = '';
    balancer = null;
    loadBalancers = null;
    void refreshLoadBalancers();
    void refresh();
  }

  function balancerPrivateHostname(pool) {
    if (pool.private_hostname !== undefined) return pool.private_hostname;
    // Older controllers omit private_hostname from the list response.
    return workspace.domainSettings?.private_load_balancers
      ? `${pool.hostname.split('.')[0]}.private.${workspace.domainSettings.private_suffix}`
      : null;
  }

  function editBalancer(pool) {
    balancer = pool ? {
      name: balancerName(pool.hostname), editing: true,
      hostname: pool.hostname, privateHostname: balancerPrivateHostname(pool),
      public: pool.public ?? true,
      unavailableTargets: pool.unavailable_targets ?? 0,
      replaceUnavailable: false,
      targets: pool.targets.map((target) => ({ ...target, key: crypto.randomUUID() }))
    } : { name: '', editing: false, public: Boolean(workspace.domainSettings.cloudflare_zone), targets: [] };
    if (!balancer.targets.length) addBalancerTarget();
    navigate('balancer-form');
    void refresh();
  }

  function closeBalancerForm() {
    selectedPool = '';
    balancer = null;
    navigate('load-balancers');
  }

  function addBalancerTarget() {
    balancer.targets.push({ key: crypto.randomUUID(), vm: '', port: workspace.domainSettings.http_port });
  }

  async function saveBalancer(event) {
    event.preventDefault();
    if (workspace.busy) return;
    workspace.busy = true;
    workspace.error = '';
    try {
      const targets = balancer.targets.map(({ vm, port }) => ({ vm, port }));
      const editing = balancer.editing;
      const result = await api(editing ? `/api/load-balancers/${encodeURIComponent(balancer.name)}` : '/api/load-balancers', {
        method: editing ? 'PUT' : 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          targets, public: balancer.public,
          ...(balancer.replaceUnavailable ? { replace_unavailable_targets: true } : {})
        })
      });
      closeBalancerForm();
      if (result?.hostname) selectedPool = result.hostname;
      await refreshLoadBalancers();
    } catch (failure) {
      workspace.error = failure.message;
    } finally {
      workspace.busy = false;
    }
  }

  async function deleteBalancer(hostname) {
    if (workspace.busy || !window.confirm(workspace.t('Remove the load balancer {name}?', { name: hostname }))) return;
    workspace.busy = true;
    workspace.error = '';
    try {
      await api(`/api/load-balancers/${encodeURIComponent(balancerName(hostname))}`, { method: 'DELETE' });
      selectedPool = '';
      balancer = null;
      await refreshLoadBalancers();
    } catch (failure) {
      workspace.error = failure.message;
    } finally {
      workspace.busy = false;
    }
  }

  return {
    get pool() { return pool; },
    get loadBalancers() { return loadBalancers; },
    get trafficFailed() { return trafficFailed; },
    get refreshedAt() { return refreshedAt; },
    get balancerTraffic() { return balancerTraffic; },
    get selectedPool() { return selectedPool; },
    set selectedPool(value) { selectedPool = value; },
    get balancer() { return balancer; },
    set balancer(value) { balancer = value; },
    openLoadBalancers, refreshLoadBalancers, balancerPrivateHostname,
    editBalancer, closeBalancerForm, addBalancerTarget, saveBalancer, deleteBalancer
  };
}
