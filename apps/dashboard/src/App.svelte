<script>
  import ProjectConnectivity from "./ProjectConnectivity.svelte";
  import ProjectInternet from "./ProjectInternet.svelte";
  import LoadBalancerHistory from "./LoadBalancerHistory.svelte";
  import { onMount, tick } from 'svelte';
  import { initialLocale, locales, rememberLocale, translate } from './i18n.js';
  import CloudflareDns from './CloudflareDns.svelte';
  import GuestNetwork from './GuestNetwork.svelte';
  import DeviceKeys from './DeviceKeys.svelte';
  import SshAccess from './SshAccess.svelte';
  import ClusterOverview from './ClusterOverview.svelte';
  import WorkerGroup from './WorkerGroup.svelte';
  import Monitoring from './Monitoring.svelte';
  import InstanceTemplates from './InstanceTemplates.svelte';
  import InstanceMetrics from './InstanceMetrics.svelte';
  import InstanceInternet from './InstanceInternet.svelte';
  import { formatBytes } from './format-metrics.js';
  import otter from './assets/otter.png';

  let locale = $state(initialLocale());
  let ui = $state(null);
  let computing = $derived(ui?.surface !== 'admin');
  let management = $derived(ui?.surface !== 'console');
  let t = $derived.by(() => {
    const current = locale;
    return (message, values) => translate(current, message, values);
  });
  $effect(() => {
    document.documentElement.lang = locale;
    document.title = t(ui?.surface === 'console' ? 'VMOtter Console' : 'VMOtter Admin');
    rememberLocale(locale);
  });

  let username = $state('admin');
  let password = $state('');
  let currentPassword = $state('');
  let newPassword = $state('');
  let confirmPassword = $state('');
  let notice = $state('');
  let workers = $state([]);
  let jobs = $state([]);
  let instances = $state([]);
  let instanceSearch = $state('');
  let instanceStatus = $state('');
  let networkInstanceId = $state(null);
  let standalone = $derived(instances.filter(vm => !vm.worker_release_id && !vm.worker_group_id));
  let mobileMenuOpen = $state(false);
  let selectedInstance = $state(null);
  let deleteDialog = $state(null);
  let launchKeyDialog = $state(null);
  let launchKeyDialogOpen = $state(false);
  let launchKeySettings = $state(null);
  let confirmationInput = $state(null);
  let confirmation = $state('');
  let capacities = $state([]);
  let capacityRequest = 0;
  let nodeCpuDrafts = $state({});
  let nodeCpuUpdates = $state({});
  let templates = $state(null);
  let templateId = $state('');
  let selectedTemplate = $derived(templates?.find((template) => template.id === templateId));
  let page = $state('instances');
  let edge = $state(null);
  let sshVm = $state('');
  let sshPort = $state(null);
  let selectedPool = $state('');
  let pool = $derived(loadBalancers?.find(item => item.hostname === selectedPool));
  function addSshRoute() {
    const policy = $state.snapshot(edge.policy);
    policy.tcp.push({public: edge.ssh_ingress + ':' + sshPort, vm: sshVm, port: 22});
    void writeEdge(policy);
  }

  let balancer = $state(null);
  let loadBalancers = $state(null);
  let balancerTraffic = $state(null);

  $effect(() => {
    if (page !== 'load-balancers' || !connected) return;
    const controller = new AbortController();
    let timer;
    async function refreshTraffic() {
      try {
        const result = await api('/api/load-balancers/traffic', { signal: controller.signal, cache: 'no-store' });
        if (controller.signal.aborted) return;
        balancerTraffic = result;
      } catch {
        if (controller.signal.aborted) return;
        balancerTraffic = null;
      }
      timer = setTimeout(refreshTraffic, 15000);
    }
    void refreshTraffic();
    return () => {
      controller.abort();
      clearTimeout(timer);
      balancerTraffic = null;
    };
  });

  let domainSettings = $state(null);
  let region = $state('');
  let cloudflareEnabled = $state(false);
  let publishHttp = $state(false);
  let internalOnly = $state(false);
  let publicHttpPort = $state(80);
  let sshInstance = $state(null);
  let SshTerminal = $state(null);
  let name = $state('');
  let requestId = $state('');
  let error = $state('');
  let initializing = $state(true);
  let startupError = $state('');
  let connected = $state(false);
  let busy = $state(false);
  let refreshing = $state(false);
  $effect(() => {
    if (page !== 'account') {
      currentPassword = '';
      newPassword = '';
      confirmPassword = '';
    }
  });
  const statuses = { queued: 'Queued', running: 'Provisioning', succeeded: 'Ready', failed: 'Failed' };
  const pageTitles = {
    instances: 'Instances', launch: 'Launch instance', jobs: 'Tasks', 'ssh-keys': 'SSH access', overview: 'Kubernetes',
    access: 'Access rules', 'load-balancers': 'Load balancers', nodes: 'Nodes', monitoring: 'Monitoring', templates: 'VM templates',
    domains: 'Domains', account: 'Account', 'worker-group': 'Kubernetes workers', connectivity: 'Connectivity'
  };
  let readyCount = $derived(standalone.filter((job) => job.status === 'succeeded' && !job.deletion_state).length);
  let provisioningCount = $derived(standalone.filter((job) => ['queued', 'running'].includes(job.status) && !job.deletion_state).length);
  let networkInstance = $derived(standalone.find((job) => job.id === networkInstanceId));
  let images = $derived([...new Set(workers.flatMap((worker) => worker.images))].sort());
  let instanceStatuses = $derived([...new Set([...standalone.map(instanceState), ...(instanceStatus ? [instanceStatus] : [])])]);
  let visibleInstances = $derived(standalone.filter((instance) => {
    const query = instanceSearch.trim().toLowerCase();
    return (!instanceStatus || instanceState(instance) === instanceStatus) &&
      [instance.name, instance.private_ip, instance.dns_name, instance.public_dns_name, instance.public_hostname, instance.result?.id]
        .some((value) => value?.toLowerCase().includes(query));
  }));
  let eligibleGuests = $derived(instances.filter((job) => !job.deletion_state && job.private_ip && job.result?.id));
  let balancerGuests = $derived(instances.filter((job) => !job.deletion_state && job.result?.private_mac));

  function instanceState(job) {
    if (job.deletion_state === 'deleted') return 'Deleted';
    if (job.deletion_state === 'failed') return 'Deletion failed';
    if (job.deletion_state) return 'Deleting';
    return statuses[job.status] ?? job.status;
  }

  function showDetails(job) {
    networkInstanceId = job.id;
    navigate('instance-detail');
    window.scrollTo(0, 0);
  }

  async function api(path, options = {}) {
    const response = await fetch(path, options);
    if (response.status === 401 && path !== '/api/login') {
      connected = false;
      launchKeyDialog?.close();
      networkInstanceId = null;
      sshInstance = null;
      jobs = [];
      instances = [];
    }
    if (!response.ok) {
      const message = await response.text();
      const code = response.headers.get('content-type')?.includes('application/json')
        ? parseErrorCode(message) : undefined;
      throw Object.assign(new Error(code || message || t('Request failed ({status})', { status: response.status })), { status: response.status });
    }
    return response.status === 204 || response.status === 202 ? null : response.json();
  }

  function parseErrorCode(message) {
    try { return JSON.parse(message)?.code; } catch { return undefined; }
  }

  async function connect(event) {
    event.preventDefault();
    if (busy || !ui) return;
    busy = true;
    error = '';
    notice = '';
    try {
      await api('/api/login', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ username, password })
      });
      password = '';
      await loadDashboard();
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function loadDashboard() {
    const [nextWorkers, nextJobs, nextInstances, nextDomains] = await Promise.all([
      management ? api('/api/workers') : [],
      management ? api('/api/jobs') : [],
      api(computing ? '/api/instances?include_launches=true' : '/api/network-targets'),
      api('/api/settings/domains')
    ]);
    workers = nextWorkers;
    jobs = nextJobs;
    instances = nextInstances;
    domainSettings = nextDomains;
    connected = true;
    if (management) void loadCapacity();
  }

  async function signOut() {
    if (busy) return;
    busy = true;
    try {
      await api('/api/logout', { method: 'POST' });
      connected = false;
      sshInstance = null;
      mobileMenuOpen = false;
      jobs = [];
      instances = [];
      workers = [];
      nodeCpuDrafts = {};
      nodeCpuUpdates = {};
      capacityRequest += 1;
      currentPassword = '';
      newPassword = '';
      confirmPassword = '';
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function changePassword(event) {
    event.preventDefault();
    if (busy) return;
    error = '';
    if (newPassword !== confirmPassword) {
      error = 'New passwords do not match.';
      return;
    }
    busy = true;
    try {
      await api('/api/account/password', {
        method: 'PUT', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ current_password: currentPassword, new_password: newPassword })
      });
      connected = false;
      sshInstance = null;
      page = computing ? 'instances' : 'nodes';
      notice = 'Password changed. Sign in with the new password.';
    } catch (failure) {
      error = failure.message;
    } finally {
      currentPassword = '';
      newPassword = '';
      confirmPassword = '';
      busy = false;
    }
  }

  async function refresh() {
    if (!connected || refreshing || busy) return;
    refreshing = true;
    try {
      const [nextJobs, nextInstances] = await Promise.all([
        page === 'jobs' ? api('/api/jobs') : null,
        ['instances', 'instance-detail'].includes(page) ? api('/api/instances?include_launches=true')
          : ['access', 'load-balancers', 'balancer-form','ssh-keys'].includes(page) ? api('/api/network-targets') : null
      ]);
      if (connected && nextJobs) jobs = nextJobs;
      if (connected && nextInstances) instances = nextInstances;
    } catch (failure) {
      error = failure.message;
    } finally {
      refreshing = false;
    }
  }

  async function create(event) {
    event.preventDefault();
    if (busy || !selectedTemplate) return;
    busy = true;
    error = '';
    requestId ||= crypto.randomUUID();
    const publish = !internalOnly && publishHttp && domainSettings?.cloudflare_enabled && domainSettings.public_vm_https;
    try {
      await api('/api/jobs', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          request_id: requestId, name,
          template_id: selectedTemplate.id, template_revision: selectedTemplate.revision,
          internal_only: internalOnly,
          publish_http: Boolean(publish),
          public_http_port: publish ? publicHttpPort : undefined
        })
      });
      requestId = '';
      name = '';
      publishHttp = false;
      page = 'instances';
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
      await refresh();
    }
  }

  async function retry(id) {
    if (busy) return;
    busy = true;
    error = '';
    try {
      await api(`/api/jobs/${id}/run`, { method: 'POST' });
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
      await refresh();
    }
  }

  async function loadCapacity() {
    if (!connected || !management) return;
    const request = ++capacityRequest;
    try {
      const result = await api('/api/workers/capacity', { signal: AbortSignal.timeout(15000) });
      if (request === capacityRequest && connected) capacities = result;
    } catch (failure) {
      if (request === capacityRequest && connected) {
        error = failure.name === 'TimeoutError' ? 'Could not refresh node capacity.' : failure.message;
      }
    }
  }

  function withCpuAllocation(worker, percent) {
    const capacity = worker.capacity;
    if (!capacity) return { ...worker, cpu_allocation_percent: percent };
    const budget = Math.floor(capacity.usable_logical_cpus * percent / 100);
    const available = Math.max(0, budget - capacity.allocated_vcpus);
    return {
      ...worker, cpu_allocation_percent: percent,
      capacity: {
        ...capacity, allocatable_vcpus: budget, available_vcpus: available,
        available_instance_vcpus: Math.min(available, capacity.usable_logical_cpus)
      }
    };
  }

  async function saveCpuAllocation(event, worker) {
    event.preventDefault();
    const { name } = worker;
    if (nodeCpuUpdates[name]?.saving) return;
    const percent = nodeCpuDrafts[name];
    if (!Number.isInteger(percent) || percent < 100 || percent > 200) return;
    nodeCpuUpdates[name] = { saving: true };
    try {
      const saved = await api(`/api/workers/${encodeURIComponent(name)}/cpu-allocation`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ percent }),
        signal: AbortSignal.timeout(6000)
      });
      if (!connected) return;
      capacityRequest += 1;
      capacities = capacities.map((worker) => worker.name === name ? withCpuAllocation(worker, saved.percent) : worker);
      delete nodeCpuDrafts[name];
      nodeCpuUpdates[name] = { message: 'Saved' };
      void loadCapacity();
    } catch (failure) {
      if (connected) {
        nodeCpuUpdates[name] = {
          error: failure.name === 'TimeoutError' ? 'Could not confirm the vCPU update. Refresh and try again.' : failure.message
        };
      }
    }
  }

  async function askDelete(instance) {
    selectedInstance = instance;
    confirmation = '';
    await tick();
    deleteDialog?.showModal();
    confirmationInput?.focus();
  }

  async function removeInstance(event) {
    event.preventDefault();
    if (busy || confirmation !== selectedInstance?.name) return;
    busy = true;
    error = '';
    try {
      await api(`/api/instances/${selectedInstance.id}`, { method: 'DELETE' });
      deleteDialog.close();
      if (page === 'instance-detail') navigate('instances');
    } catch (failure) {
      error = failure.message;
      deleteDialog.close();
    } finally {
      busy = false;
      await refresh();
      await loadCapacity();
    }
  }

  async function openSsh(instance) {
    try {
      SshTerminal ??= (await import('./SshTerminal.svelte')).default;
      sshInstance = instance;
    } catch (failure) {
      error = failure.message;
    }
  }

  async function loadLaunchKeys() {
    try {
      launchKeySettings = await api('/api/account/ssh-keys');
    } catch (failure) {
      if (connected && page === 'launch') error = failure.message;
    }
  }

  async function loadTemplates() {
    try {
      templates = await api('/api/templates');
      if (!templates.some((template) => template.id === templateId)) templateId = templates[0]?.id ?? '';
    } catch (failure) {
      if (connected && page === 'launch') error = failure.message;
    }
  }

  function navigate(destination, load) {
    error = '';
    mobileMenuOpen = false;
    page = destination;
    if (load) void load();
  }

  function launch() {
    publicHttpPort = domainSettings?.http_port ?? 80;
    internalOnly = false;
    launchKeySettings = null;
    templates = null;
    navigate('launch');
    void loadTemplates();
    void loadLaunchKeys();
  }

  async function openLaunchKeys() {
    launchKeyDialogOpen = true;
    await tick();
    if (connected && page === 'launch') launchKeyDialog.showModal();
  }

  function closeLaunchKeys() {
    launchKeyDialogOpen = false;
    if (connected && page === 'launch') void loadLaunchKeys();
  }

  function openDomains() {
    cloudflareEnabled = domainSettings?.cloudflare_enabled ?? false;
    region = domainSettings?.default_dns_region ?? '';
    page = 'domains';
  }

  async function saveRegion(event) {
    event.preventDefault();
    if (busy) return;
    busy = true;
    error = '';
    try {
      await api('/api/settings/domains/region', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ region: region.trim() })
      });
      domainSettings = await api('/api/settings/domains');
      region = domainSettings.default_dns_region;
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  function dnsNamespace(kind, suffix) {
    return [domainSettings?.default_dns_region, kind, suffix].filter(Boolean).join('.');
  }

  async function saveDomainSettings(event) {
    event.preventDefault();
    if (busy) return;
    busy = true;
    error = '';
    try {
      await api('/api/settings/domains', {
        method: 'PUT', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ cloudflare_enabled: cloudflareEnabled })
      });
      domainSettings = await api('/api/settings/domains');
      if (!domainSettings.cloudflare_enabled) publishHttp = false;
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function openEdge() {
    page = 'access';
    await loadEdge();
  }

  async function loadEdge() {
    error = '';
    try {
      edge = await api('/api/edge');
      if (!edge.ssh_ports?.includes(sshPort)) sshPort = edge.ssh_ports?.[0];
    } catch (failure) {
      error = failure.message;
    }
  }

  async function refreshLoadBalancers() {
    try {
      loadBalancers = await api('/api/load-balancers', { cache: 'no-store' });
    } catch (failure) {
      error = failure.message;
    }
  }

  function openLoadBalancers() {
    selectedPool = '';
    balancer = null;
    loadBalancers = null;
    void refreshLoadBalancers();
    void refresh();
  }

  function balancerName(hostname) {
    return hostname.split('.')[0].slice(3);
  }

  function editBalancer(pool) {
    balancer = pool ? {
      name: balancerName(pool.hostname), editing: true,
      public: pool.public ?? true,
      targets: pool.targets.map((target) => ({ ...target, key: crypto.randomUUID() }))
    } : { name: '', editing: false, public: Boolean(domainSettings.cloudflare_zone), targets: [] };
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
    balancer.targets.push({ key: crypto.randomUUID(), vm: '', port: domainSettings.http_port });
  }

  async function saveBalancer(event) {
    event.preventDefault();
    if (busy) return;
    busy = true;
    error = '';
    try {
      const targets = balancer.targets.map(({ vm, port }) => ({ vm, port }));
      const editing = balancer.editing;
      const result = await api(editing ? `/api/load-balancers/${encodeURIComponent(balancer.name)}` : '/api/load-balancers', {
        method: editing ? 'PUT' : 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ targets, public: balancer.public })
      });
      closeBalancerForm();
      if (result?.hostname) selectedPool = result.hostname;
      await refreshLoadBalancers();
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function deleteBalancer(hostname) {
    if (busy || !window.confirm(t('Remove the load balancer {name}?', { name: hostname }))) return;
    busy = true;
    error = '';
    try {
      await api(`/api/load-balancers/${encodeURIComponent(balancerName(hostname))}`, { method: 'DELETE' });
      selectedPool = '';
      balancer = null;
      await refreshLoadBalancers();
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function writeEdge(policy) {
    busy = true;
    error = '';
    try {
      await api('/api/edge', { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(policy) });
      await openEdge();
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  function removeRoute(kind, index) {
    const policy = structuredClone($state.snapshot(edge.policy));
    policy[kind].splice(index, 1);
    void writeEdge(policy);
  }

  async function initializeDashboard() {
    initializing = true;
    startupError = '';
    try {
      ui = await api('/ui/config');
      page = ui.surface === 'admin' ? 'overview' : 'instances';
      await loadDashboard();
    } catch (failure) {
      if (failure.status !== 401 || !ui) startupError = failure.message;
    } finally {
      initializing = false;
    }
  }

  onMount(() => {
    void initializeDashboard();
    const timer = setInterval(refresh, 2500);
    const capacityTimer = setInterval(loadCapacity, 30000);
    return () => { clearInterval(timer); clearInterval(capacityTimer); };
  });
</script>

{#snippet instanceTable(rows, manage)}
  {#if rows.length}
    <div class="table-scroll">
      <table class:instance-table={manage} role={manage ? 'table' : undefined}>
        <thead><tr role={manage ? 'row' : undefined}>
          <th role="columnheader" scope="col">{t('Virtual machine')}</th>
          <th role="columnheader" scope="col">{t('Size')}</th>
          <th role="columnheader" scope="col">{t(manage ? 'Private IP' : 'Placement')}</th>
          <th role="columnheader" scope="col">{t('Status')}</th>
          <th role="columnheader" scope="col">{t('Actions')}</th>
        </tr></thead>
        <tbody>
          {#each rows as job (job.id)}
            <tr role={manage ? 'row' : undefined}>
              <td class="instance-name" role="cell">
                {#if manage}
                  <button class="text-button" type="button" onclick={() => showDetails(job)}>{job.name}</button>
                {:else}
                  <strong>{job.name}</strong>
                {/if}
                <small>{job.image}</small>
              </td>
              <td role="cell"><strong>{job.vcpus} vCPU · {job.memory_mib / 1024} GiB</strong><small>{t('Root disk')} {job.root_disk_gib} GiB · {t('Data disk')} {job.data_disk_gib} GiB</small></td>
              <td role="cell">
                {#if manage}
                  {#if job.private_ip}<span class="mono">{job.private_ip}</span>
                  {:else}{job.can_edit_dns ? t('Waiting for DHCP') : '—'}{/if}
                {:else}
                  {job.host === 'auto' && job.automatic ? t('Assigning…') : job.host}
                  {#if job.lan}<small>{t('LAN attached')}</small>{/if}
                {/if}
              </td>
              <td class="instance-state" role="cell">
                <span class="pill status-pill" class:green={instanceState(job) === 'Ready'}
                  class:failed={['Failed', 'Deletion failed'].includes(instanceState(job))}>
                  {t(instanceState(job))}
                </span>
                {#if !manage && (job.deletion_error || job.error)}<small class="job-error">{job.deletion_error ?? job.error}</small>{/if}
              </td>
              <td class="instance-actions" role="cell">
                <div class="action-list">
                  {#if manage && !job.deletion_state && job.managed_ssh}
                    <button class="secondary" type="button" onclick={() => openSsh(job)} disabled={!job.private_ip} title={job.private_ip ? undefined : t('A private DHCP address is required')}>{t('Open browser SSH')}</button>
                  {/if}
                  {#if manage && job.result?.id && (!job.deletion_state || job.deletion_state === 'failed')}
                    <button class="quiet danger-text" type="button" onclick={() => askDelete(job)} disabled={busy}>{t(job.deletion_state === 'failed' ? 'Retry deletion' : 'Delete')}</button>
                  {/if}
                  {#if !manage && ['queued', 'failed', 'running'].includes(job.status)}<button type="button" class="secondary" onclick={() => retry(job.id)} disabled={busy}>{t('Retry')}</button>{/if}
                </div>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {:else}
    <div class="empty-list">
      <p>{t(manage ? (standalone.length ? 'No instances match this view.' : 'No instances yet.') : 'No provisioning tasks yet.')}</p>
      {#if manage && standalone.length}
        <button type="button" class="secondary" onclick={() => { instanceSearch = ''; instanceStatus = ''; }}>{t('Clear filters')}</button>
      {/if}
    </div>
  {/if}
{/snippet}

{#snippet navItem(destination, load)}
  {@const subpage = (destination === 'instances' && ['launch','instance-detail'].includes(page)) ||
    (destination === 'load-balancers' && page === 'balancer-form')}
  <button type="button" class:active={page === destination || subpage}
    onclick={() => navigate(destination, load)}
    aria-current={page === destination ? 'page' : subpage ? 'location' : undefined}>
    {t(pageTitles[destination])}
  </button>
{/snippet}

{#snippet brand()}
  <div class="brand"><span class="brand-mark" aria-hidden="true">V</span>VMOtter</div>
{/snippet}

{#snippet languagePicker()}
  <label class="language-picker">{t('Language')}
    <select bind:value={locale}>
      {#each Object.entries(locales) as [code, label] (code)}
        <option value={code} lang={code}>{label}</option>
      {/each}
    </select>
  </label>
{/snippet}

{#if initializing || startupError}
  <main class="startup">
    <div class="startup-content">
      {@render brand()}
      {#if startupError}
        <p class="error" role="alert">{t(startupError)}</p>
        <button type="button" class="secondary" onclick={initializeDashboard}>{t('Retry')}</button>
      {:else}
        <p class="muted" role="status">{t('Checking your session…')}</p>
      {/if}
    </div>
  </main>
{:else if !connected}
  <main class="auth-shell">
    <section class="auth-art" aria-label="VMOtter">
      {@render brand()}
      <img src={otter} alt={t("VMOtter's otter holding a server")} width="540" height="540" />
    </section>
    <section class="auth-form">
      <form onsubmit={connect}>
        {@render languagePicker()}
        <h1>{t(ui?.surface === 'console' ? 'Console sign-in' : 'Administrator sign-in')}</h1>
        <p class="muted">{t(ui?.surface === 'admin' ? 'Sign in to manage infrastructure.' : 'Sign in to manage virtual machines.')}</p>
        {#if error}<p class="error" role="alert">{t(error)}</p>{/if}
        {#if notice}<p class="notice" role="status">{t(notice)}</p>{/if}
        <label>{t("Username")} <input bind:value={username} autocomplete="username" required /></label>
        <label>{t("Password")} <input type="password" bind:value={password} autocomplete="current-password" required /></label>
        <button class="primary" disabled={busy || !ui}>{t(busy ? 'Signing in…' : 'Sign in')}</button>
      </form>
    </section>
  </main>
{:else}
  <div class="console">
    <aside class="sidebar" class:menu-open={mobileMenuOpen}>
      <div class="sidebar-brand">
        {@render brand()}
        <button class="menu-toggle" type="button" aria-expanded={mobileMenuOpen}
          aria-controls="workspace-navigation" onclick={() => { mobileMenuOpen = !mobileMenuOpen; }}>{t('Menu')}</button>
      </div>
      <nav id="workspace-navigation" aria-label={t('Navigation')}>
        {#if computing}
          <span class="nav-group">{t('Compute')}</span>
          {@render navItem('instances', refresh)}
          {@render navItem('worker-group')}
          {@render navItem('ssh-keys')}
          <span class="nav-group">{t('Networking')}</span>
          {@render navItem('load-balancers', openLoadBalancers)}
          {@render navItem('connectivity')}
        {/if}
        {#if management}
          <span class="nav-group">{t('Operations')}</span>
          {@render navItem('overview')}
          {@render navItem('jobs', refresh)}
          {@render navItem('templates')}
          {@render navItem('nodes', loadCapacity)}
          {@render navItem('monitoring')}
          <span class="nav-group">{t('Networking')}</span>
          {@render navItem('domains', openDomains)}
          {@render navItem('access', openEdge)}
          {#if !computing}{@render navItem('connectivity')}{/if}
          <span class="nav-group">{t('Settings')}</span>
          {@render navItem('account')}
        {/if}
      </nav>
      <div class="sidebar-footer">
        <button type="button" class="signout" onclick={signOut} disabled={busy}>{t('Sign out')}</button>
      </div>
    </aside>
    <div class="workspace-shell">
      <div class="workspace-bar">
        <span>{t(ui?.surface === 'admin' ? 'Infrastructure' : 'Console')}</span>
        {@render languagePicker()}
      </div>
      <main class="workspace">
      {#if error}<p class="error" role="alert">{t(error)}</p>{/if}
      {#if page === 'instances'}
        <header class="page-title">
          <h1>{t('Instances')}</h1>
          <button type="button" class="primary" onclick={launch}>{t("Launch instance")}</button>
        </header>
        <dl class="instance-stats">
          <div><dt>{t('All instances')}</dt><dd>{standalone.length}</dd></div>
          <div><dt>{t('Ready')}</dt><dd>{readyCount}</dd></div>
          <div><dt>{t('Provisioning')}</dt><dd>{provisioningCount}</dd></div>
        </dl>
        <section class="panel" aria-label={t('All instances')}>
          <div class="list-toolbar">
            <input class="instance-search" type="search" aria-label={t('Search instances')} placeholder={t('Search by name or address')} bind:value={instanceSearch} />
            <select aria-label={t('Filter by status')} bind:value={instanceStatus}>
              <option value="">{t('All statuses')}</option>
              {#each instanceStatuses as status (status)}<option value={status}>{t(status)}</option>{/each}
            </select>
            <button type="button" class="secondary" onclick={refresh} disabled={refreshing}>{t('Refresh')}</button>
          </div>
          {@render instanceTable(visibleInstances, true)}
        </section>
      {:else if page === 'instance-detail'}
        <header class="page-title">
          <h1>{networkInstance?.name ?? t('Instance unavailable')}</h1>
          <button class="secondary" onclick={() => navigate('instances', refresh)}>{t('Back to instances')}</button>
        </header>
        {#if networkInstance}
          <section class="panel">
            <div class="panel-heading">
              <h2>{t('Instance details')}</h2>
              <div class="action-list">
                {#if networkInstance.managed_ssh && !networkInstance.deletion_state}
                  <button class="primary" disabled={!networkInstance.private_ip} onclick={() => openSsh(networkInstance)}>{t('Open browser SSH')}</button>
                {/if}
                {#if networkInstance.result?.id && (!networkInstance.deletion_state || networkInstance.deletion_state === 'failed')}
                  <button class="secondary danger-text" disabled={busy} onclick={() => askDelete(networkInstance)}>{t('Delete')}</button>
                {/if}
              </div>
            </div>
            <dl class="detail-list vm-properties">
              <div><dt>{t('Status')}</dt><dd>{t(instanceState(networkInstance))}</dd></div>
              <div><dt>{t('Placement')}</dt><dd>{networkInstance.host}</dd></div>
              <div><dt>{t('Image')}</dt><dd>{networkInstance.image}</dd></div>
              <div><dt>{t('Size')}</dt><dd>{networkInstance.vcpus} vCPU · {networkInstance.memory_mib / 1024} GiB</dd></div>
              <div><dt>{t('Storage')}</dt><dd>{t('Root disk')} {networkInstance.root_disk_gib} GiB · {t('Data disk')} {networkInstance.data_disk_gib} GiB</dd></div>
              <div><dt>{t('Private IP')}</dt><dd class="mono">{networkInstance.private_ip ?? (networkInstance.can_edit_dns ? t('Waiting for DHCP') : '—')}</dd></div>
              {#if networkInstance.dns_name}<div><dt>{t('Private hostname')}</dt><dd class="mono">{networkInstance.dns_name}</dd></div>{/if}
              {#if networkInstance.public_dns_name}
                <div><dt>{t('Public hostname')}</dt><dd class="mono">{networkInstance.public_dns_name}</dd>
                  <small>{t(networkInstance.public_http_port && networkInstance.public_hostname === networkInstance.public_dns_name ? 'Public HTTPS' : networkInstance.public_dns_linked ? 'DNS published' : networkInstance.public_dns_wildcard ? 'Regional wildcard' : 'Reserved')}</small>
                </div>
              {/if}
              {#if networkInstance.public_http_port && networkInstance.public_hostname && networkInstance.public_hostname !== networkInstance.public_dns_name}
                <div><dt>{t('Existing HTTPS endpoint')}</dt><dd class="mono">{networkInstance.public_hostname}</dd></div>
              {/if}
              {#if networkInstance.result?.id}<div><dt>{t('Instance ID')}</dt><dd class="mono">{networkInstance.result.id}</dd></div>{/if}
            </dl>
            {#if networkInstance.result?.id && !networkInstance.deletion_state}
              {#key `${networkInstance.id}:${networkInstance.private_ip ?? ''}`}
                <InstanceInternet instance={networkInstance} {api} {t} />
              {/key}
              <InstanceMetrics id={networkInstance.id} {api} {t} />
            {/if}
          </section>
        {/if}
      {:else if page === 'launch'}
        <header class="page-title">
          <h1>{t('Launch instance')}</h1>
          <button type="button" class="secondary" onclick={() => (page = 'instances')}>{t("Back to instances")}</button>
        </header>
        <form class="launch-layout" onsubmit={create} oninput={() => (requestId = '')}>
          <section class="panel">
            <div class="panel-heading"><h2>{t('New virtual machine')}</h2></div>
            <div class="create-form launch-form">
              <label>{t('VM name')}<input bind:value={name} maxlength="41" pattern={'[a-z](([a-z0-9]|-){0,39}[a-z0-9])?'} placeholder="web-01" required /></label>
              <fieldset class="template-field">
                <legend>{t('VM template')}</legend>
                {#if templates?.length}
                  <div class="template-options">
                    {#each templates as template (template.id)}
                      <label class="template-option">
                        <input type="radio" name="template" value={template.id} bind:group={templateId} required />
                        <span><strong>{t(template.name)}</strong><small>{template.vcpus} vCPU · {template.memory_mib / 1024} GiB</small><small>{template.image}</small></span>
                      </label>
                    {/each}
                  </div>
                {:else if templates}
                  <p class="muted">{t('No templates are available. Ask your administrator to enable one.')}</p>
                {:else if !error}
                  <p class="muted" role="status">{t('Loading templates…')}</p>
                {/if}
                <button class="quiet template-refresh" type="button" onclick={loadTemplates} disabled={busy}>{t('Refresh')}</button>
              </fieldset>
              <div class="launch-ssh">
                <div>
                  <strong>{t('SSH authentication')}</strong>
                  {#if launchKeySettings?.enabled}
                    {#if launchKeySettings.keys.length}
                      <p>{t('Registered device keys: {count}', { count: launchKeySettings.keys.length })}</p>
                      <small>{t('Registered device keys are applied automatically.')}</small>
                    {:else}
                      <p>{t('No device keys registered.')}</p>
                      <small>{t('Register a public key for terminal access, or use browser SSH.')}</small>
                    {/if}
                  {:else if launchKeySettings}
                    <p>{t('Managed SSH is disabled.')}</p>
                  {:else}
                    <p role="status">{t('Checking SSH keys…')}</p>
                  {/if}
                </div>
                {#if launchKeySettings?.enabled}
                  <button class="secondary" type="button" onclick={openLaunchKeys} disabled={busy}>
                    {t(launchKeySettings.keys.length ? 'Manage SSH keys' : 'Register SSH public key')}
                  </button>
                {/if}
              </div>
              {#if domainSettings?.internal_only_available}
                <label>{t('Internet connection')}
                  <select bind:value={internalOnly} disabled={busy}>
                    <option value={false}>{t('Shared internet')}</option>
                    <option value={true}>{t('Internal only')}</option>
                  </select>
                </label>
              {/if}
              {#if !internalOnly && domainSettings?.cloudflare_enabled && domainSettings.public_vm_https}
                <details class="public-web">
                  <summary>{t('Public HTTPS')}</summary>
                  <label class="checkbox-label"><input type="checkbox" bind:checked={publishHttp} /> {t('Publish a web service on HTTPS')}</label>
                  {#if publishHttp}<label>{t('VM HTTP port')}<input type="number" bind:value={publicHttpPort} min="1" max="65535" required /></label>{/if}
                </details>
              {/if}
            </div>
          </section>
          <section class="panel launch-summary">
            <div class="panel-heading"><h2>{t('Instance configuration')}</h2></div>
            <dl class="detail-list">
              {#if selectedTemplate}
                <div><dt>{t('VM template')}</dt><dd>{t(selectedTemplate.name)}</dd></div>
                <div><dt>{t('Size')}</dt><dd>{selectedTemplate.vcpus} vCPU · {selectedTemplate.memory_mib / 1024} GiB</dd></div>
              {/if}
              <div><dt>{t('Placement')}</dt><dd>{t('Automatic placement')}</dd></div>
              <div><dt>{t('Storage')}</dt><dd>{t('Root disk')} {selectedTemplate?.root_disk_gib ?? '—'} GiB · {t('Data disk')} {selectedTemplate?.data_disk_gib ?? '—'} GiB</dd></div>
              <div><dt>{t('Internet connection')}</dt><dd>{t(internalOnly ? 'Internal only' : 'Shared internet')}</dd></div>
              {#if domainSettings?.private_suffix}
                <div><dt>{t('Private hostname')}</dt><dd>{t('private-id')}.{dnsNamespace('private', domainSettings.private_suffix)}</dd></div>
              {/if}
              {#if domainSettings?.public_zone}
                <div><dt>{t('Public hostname')}</dt><dd>{t('public-id')}.{dnsNamespace('public', domainSettings.public_zone)}</dd></div>
              {/if}
            </dl>
            <div class="summary-footer"><button class="primary" type="submit" disabled={busy || !selectedTemplate}>{t(busy ? 'Creating…' : 'Create VM')}</button></div>
          </section>
        </form>
      {:else if page === 'worker-group'}
        <WorkerGroup {api} {t} />
      {:else if page === 'monitoring' && management}
        <Monitoring {api} {t} />
      {:else if page === 'templates'}
        <InstanceTemplates {api} {t} {images} />
      {:else if page === 'overview'}
        <ClusterOverview {api} {t} />
      {:else if page === 'jobs'}
        <header class="page-title">
          <div><h1>{t("Tasks")}</h1><p class="muted">{t("Track instance creation and deletion.")}</p></div>
          <button type="button" class="secondary" onclick={refresh}>{t("Refresh")}</button>
        </header>
        <section class="panel">
          <div class="panel-heading"><h2>{t("Recent tasks")}</h2><span class="muted">{t('Recent jobs: {count}', { count: jobs.length })}</span></div>
          {@render instanceTable(jobs, false)}
        </section>
      {:else if page === 'nodes'}
        <header class="page-title">
          <div><h1>{t("Nodes")}</h1><p class="muted">{t("Set the total vCPU allocation for each worker.")}</p></div>
          <button type="button" class="secondary" onclick={loadCapacity}>{t("Refresh")}</button>
        </header>
        <section class="node-list" aria-label={t("Registered nodes")}>
          {#each capacities as worker (worker.name)}
            <section class="panel">
              <div class="panel-heading"><h2>{worker.name}</h2></div>
              <form class="create-form node-form" onsubmit={(event) => saveCpuAllocation(event, worker)}>
                {#if worker.capacity}
                  <dl class="node-stats">
                    <div><dt>{t("Logical CPUs")}</dt><dd>{worker.capacity.total_vcpus}</dd></div>
                    <div><dt>{t("VM vCPU budget")}</dt><dd>{worker.capacity.allocatable_vcpus}</dd></div>
                    <div><dt>{t("Assigned vCPUs")}</dt><dd>{worker.capacity.allocated_vcpus}</dd></div>
                    <div><dt>{t("Available vCPUs")}</dt><dd>{worker.capacity.available_vcpus}</dd></div>
                  </dl>
                {:else}
                  <p class="muted">{t("Capacity unavailable")}</p>
                {/if}
                <div class="inline-form">
                  <label>{t("vCPU allocation (%)")}
                    <input type="number" min="100" max="200" step="1" required disabled={nodeCpuUpdates[worker.name]?.saving}
                      value={Object.hasOwn(nodeCpuDrafts, worker.name) ? nodeCpuDrafts[worker.name] ?? '' : worker.cpu_allocation_percent}
                      oninput={(event) => {
                        nodeCpuDrafts[worker.name] = event.currentTarget.value ? event.currentTarget.valueAsNumber : null;
                        delete nodeCpuUpdates[worker.name];
                      }} />
                  </label>
                  <button type="submit" class="primary"
                    disabled={nodeCpuUpdates[worker.name]?.saving || !Number.isInteger(nodeCpuDrafts[worker.name]) || nodeCpuDrafts[worker.name] === worker.cpu_allocation_percent}>{t(nodeCpuUpdates[worker.name]?.saving ? 'Saving…' : 'Save')}</button>
                </div>
                {#if nodeCpuUpdates[worker.name]?.error}
                  <p class="error" role="alert">{t(nodeCpuUpdates[worker.name].error)}</p>
                {:else if nodeCpuUpdates[worker.name]?.message}
                  <p class="notice" role="status">{t(nodeCpuUpdates[worker.name].message)}</p>
                {/if}
              </form>
            </section>
          {:else}<p class="muted">{t("Reading worker capacity…")}</p>{/each}
        </section>
      {:else if page === 'connectivity'}
        <ProjectConnectivity {api} {t} />
        {#if computing}<ProjectInternet {api} {t} />{/if}
      {:else if page === 'load-balancers'}
        {#if pool}
          {@const privateHost = `lb-${balancerName(pool.hostname)}.private.${domainSettings.private_suffix}`}
          <header class="page-title"><h1>{balancerName(pool.hostname)}</h1>
            <button class="secondary" onclick={() => { selectedPool = ''; }}>{t('Back to load balancers')}</button>
          </header>
          <section class="panel">
            <div class="panel-heading"><h2>{t('Load balancer configuration')}</h2><button class="secondary" onclick={refreshLoadBalancers}>{t('Refresh')}</button></div>
              <div class="table-scroll"><table>
                <thead><tr><th>{t('Endpoint')}</th><th>{t('Targets')}</th><th>{t('HTTP traffic · last minute')}</th><th>{t('Actions')}</th></tr></thead>
                <tbody>


                    <tr>
                      <td>
                        {#if domainSettings.private_load_balancers}
                          <small>{t('Private HTTP')} <a href={`http://${privateHost}/`}>{privateHost}</a></small>
                        {/if}
                        {#if pool.public ?? true}<small>{t('Public HTTPS')} <a href={`https://${pool.hostname}/`}>{pool.hostname}</a></small>{/if}
                      </td>
                      <td>
                        {#each pool.targets as target (target.vm)}
                          {@const guest = balancerGuests.find((job) => job.result.id === target.vm)}
                          <strong>{guest?.name ?? target.vm}</strong>
                          <small>{guest?.private_ip ?? t('Waiting for DHCP')} · TCP {target.port}</small>
                        {:else}<small>{t('No targets')}</small>{/each}
                      </td>
                      <td>
                        {#each [[pool.public ?? true, pool.hostname, 'Public HTTPS'], [domainSettings.private_load_balancers, privateHost, 'Private HTTP']] as [enabled, endpoint, label] (label)}
                          {#if enabled}
                            {@const traffic = balancerTraffic?.endpoints?.[endpoint]}
                            <small>{t(label)} · {traffic ? `${traffic.requests} ${t('Requests')} · ${traffic.errors_5xx} × 5xx` : '—'}</small>
                            {#if traffic}
                              <small>RX {formatBytes(traffic.received_bytes)} · TX {formatBytes(traffic.sent_bytes)}</small>
                            {/if}
                          {/if}
                        {/each}
                        {#if balancerTraffic?.truncated}<small>{t('Partial sample')}</small>{/if}
                      </td>
                      <td>
                        <button class="secondary" type="button" disabled={busy} onclick={() => editBalancer(pool)}>{t('Edit')}</button>
                        <button class="secondary danger-text" type="button" disabled={busy} onclick={() => deleteBalancer(pool.hostname)}>{t('Remove')}</button>
                      </td>
                    </tr>
                </tbody>
              </table></div>
            {#if pool.id}<LoadBalancerHistory id={pool.id} {api} {t} />{/if}
          </section>
        {:else}
        <header class="page-title">
          <div><h1>{t('Load balancers')}</h1><p class="muted">{t('Distribute HTTPS traffic across multiple VMs.')}</p></div>
          <button class="primary" type="button" onclick={() => editBalancer()} disabled={busy || (!domainSettings?.cloudflare_zone && !domainSettings?.private_load_balancers) || !loadBalancers}>{t('Create load balancer')}</button>
        </header>
        {#if !domainSettings?.cloudflare_zone && !domainSettings?.private_load_balancers}
          <p class="muted">{t('Configure a load balancer domain in the infrastructure dashboard.')}</p>
        {/if}
        {#if (domainSettings?.cloudflare_zone || domainSettings?.private_load_balancers) && loadBalancers}
          <section class="panel">
            <div class="panel-heading">
              <h2>{t('Configured load balancers')}</h2>
              <button class="secondary" type="button" onclick={refreshLoadBalancers}>{t('Refresh status')}</button>
            </div>
            <div class="table-scroll">
              <table>
                <thead><tr>
                  <th>{t('Load balancer name')}</th><th>{t('Endpoint')}</th>
                  <th>{t('Targets')} · DHCP</th><th>{t('Actions')}</th>
                </tr></thead>
                <tbody>
                  {#each loadBalancers as item (item.hostname)}
                    {@const count = item.targets.filter(target => balancerGuests.some(job => job.result.id === target.vm && job.private_ip)).length}
                    <tr>
                      <td><button class="text-button" onclick={() => { selectedPool = item.hostname; }}>{balancerName(item.hostname)}</button></td>
                      <td>
                        {#if item.public ?? true}<small>{t('Public HTTPS')} · {item.hostname}</small>{/if}
                        {#if domainSettings.private_load_balancers}<small>{t('Private HTTP')} · lb-{balancerName(item.hostname)}.private.{domainSettings.private_suffix}</small>{/if}
                      </td>
                      <td><span class="pill status-pill" class:green={count > 0 && count === item.targets.length}>{count} / {item.targets.length}</span></td>
                      <td><div class="action-list">
                        <button class="secondary" disabled={busy} onclick={() => editBalancer(item)}>{t('Edit')}</button>
                        <button class="secondary danger-text" disabled={busy} onclick={() => deleteBalancer(item.hostname)}>{t('Remove')}</button>
                      </div></td>
                    </tr>
                  {:else}
                    <tr><td colspan="4" class="empty muted">{t('No load balancers yet.')}</td></tr>
                  {/each}
                </tbody>
              </table>
            </div>
          </section>
        {/if}
        {/if}
      {:else if page === 'balancer-form' && balancer}
        <header class="page-title">
          <h1>{t(balancer.editing ? 'Edit load balancer' : 'Create load balancer')}</h1>
          <button type="button" class="secondary" onclick={closeBalancerForm} disabled={busy}>{t('Back to load balancers')}</button>
        </header>
          <section class="panel">
            <div class="panel-heading"><h2>{t('Load balancer configuration')}</h2></div>
            <form class="create-form balancer-form" onsubmit={saveBalancer}>
              {#if balancer.editing}
                <p>{t('Load balancer name')} <strong>{balancer.name}</strong></p>
                {#if domainSettings.private_load_balancers}
                  <p>{t('Private HTTP')} <strong>lb-{balancer.name}.private.{domainSettings.private_suffix}</strong></p>
                {/if}
              {:else}
                <p class="muted">{t('VMOtter assigns an address when you create the load balancer.')}</p>
              {/if}
              {#if domainSettings.cloudflare_zone}
                {#if domainSettings.private_load_balancers}
                  <label class="checkbox-label"><input type="checkbox" bind:checked={balancer.public} disabled={busy} /> {t('Enable public HTTPS')}</label>
                {/if}
                {#if balancer.editing && balancer.public}<p>{t('Public HTTPS')} <strong>lb-{balancer.name}.{domainSettings.cloudflare_zone}</strong></p>{/if}
              {/if}
              <div class="balancer-targets">
                {#each balancer.targets as target (target.key)}
                  <div class="balancer-target">
                    <label>{t('Target VM')}
                      <select bind:value={target.vm} required disabled={busy}>
                        <option value="" disabled>{t('Select a VM')}</option>
                        {#each balancerGuests as job (job.id)}
                          <option value={job.result.id} disabled={balancer.targets.some((other) => other.key !== target.key && other.vm === job.result.id)}>
                            {job.name} · {job.host}
                          </option>
                        {/each}
                      </select>
                    </label>
                    <label>{t('VM HTTP port')}<input type="number" bind:value={target.port} min="1" max="65535" required disabled={busy} /></label>
                    <button class="secondary" type="button" disabled={busy || balancer.targets.length === 1} onclick={() => {
                      balancer.targets = balancer.targets.filter((other) => other.key !== target.key);
                    }}>{t('Remove')}</button>
                  </div>
                {/each}
              </div>
              <div class="inline-form">
                <button class="secondary" type="button" onclick={addBalancerTarget} disabled={busy || balancer.targets.length >= Math.min(16, balancerGuests.length)}>{t('Add target')}</button>
                <button class="secondary" type="button" onclick={closeBalancerForm} disabled={busy}>{t('Cancel')}</button>
                <button class="primary" type="submit" disabled={busy || !balancerGuests.length}>{t(balancer.editing ? 'Save' : 'Create load balancer')}</button>
              </div>
            </form>
          </section>
      {:else if page === 'domains'}
        <header class="page-title"><div><h1>{t("Domains")}</h1><p class="muted">{t("Default names for new instances.")}</p></div></header>
        <section class="panel">
          <div class="panel-heading"><h2>{t("Instance DNS")}</h2></div>
          <form class="create-form domain-form" onsubmit={saveDomainSettings}>
            <p>{t('Private DNS')} <strong>{domainSettings?.private_suffix ? dnsNamespace('private', domainSettings.private_suffix) : t('Unconfigured')}</strong></p>
            {#if domainSettings?.cloudflare_zone}
              <label class="checkbox-label"><input type="checkbox" bind:checked={cloudflareEnabled} disabled={busy} />
                {t('Enable Cloudflare web publishing')}</label>
              {#if !domainSettings.public_vm_https}
                <p class="muted">{t('Public hostnames are reserved. Configure TLS for the public namespace to publish HTTPS.')}</p>
              {/if}
              <button type="submit" class="primary" disabled={busy || cloudflareEnabled === domainSettings.cloudflare_enabled}>{t("Save")}</button>
            {:else}
              <p class="muted">{t("Set up a Cloudflare tunnel and its zone on the controller to enable public hostnames.")}</p>
            {/if}
          </form>
        </section>
        <section class="panel">
          <div class="panel-heading"><h2>{t('DNS region')}</h2></div>
          <form class="create-form domain-form" onsubmit={saveRegion}>
            <label>{t('Default region')}
              <input bind:value={region} placeholder="seoul" spellcheck="false" maxlength="32" required
                pattern={'[a-z0-9](?:(?:[a-z0-9]|-){0,30}[a-z0-9])?'} disabled={busy} />
            </label>
            <p class="muted">{t('Applies to new VMs and VMs without a region.')}</p>
            <button class="primary" type="submit" disabled={busy || region === domainSettings?.default_dns_region}>{t('Save region')}</button>
          </form>
        </section>
        <GuestNetwork {api} {t} />
        <CloudflareDns {api} {t} defaultRegion={domainSettings?.default_dns_region} changed={async () => { domainSettings = await api('/api/settings/domains'); }} />
      {:else if page === 'ssh-keys'}
        <SshAccess {api} {t} {instances} />
      {:else if page === 'account'}
        <header class="page-title"><div><h1>{t("Account")}</h1><p class="muted">{t("Administrator account")}</p></div></header>
        <section class="panel account-panel">
          <div class="panel-heading"><h2>{t("Change password")}</h2></div>
          <form class="create-form account-form" onsubmit={changePassword}>
            <label>{t("Username")}<input name="username" value="admin" autocomplete="username" readonly /></label>
            <label>{t("Current password")}<input type="password" bind:value={currentPassword} autocomplete="current-password" maxlength="512" required /></label>
            <label>{t("New password")}<input type="password" bind:value={newPassword} autocomplete="new-password" minlength="12" maxlength="512" required /></label>
            <label>{t("Confirm new password")}<input type="password" bind:value={confirmPassword} autocomplete="new-password" minlength="12" maxlength="512" required /></label>
            <small>{t("Use at least 12 characters. Saving signs you out of all browser sessions.")}</small>
            <button class="primary" type="submit" disabled={busy}>{t("Change password")}</button>
          </form>
        </section>
      {:else}
        <header class="page-title">
          <div><h1>{t("Access rules")}</h1><p class="muted">{t("Connect to VMs through a web hostname or a public TCP endpoint.")}</p></div>
          <button type="button" class="secondary" onclick={openEdge}>{t("Refresh status")}</button>
        </header>
        {#if edge}
          {#if edge.ssh_ingress && edge.ssh_ports?.length}
            <section class="panel">
              <div class="panel-heading"><h2>SSH · {edge.ssh_ingress}</h2></div>
              <form class="create-form launch-form" onsubmit={(event) => { event.preventDefault(); addSshRoute(); }}>
                <div class="form-grid">
                  <label>{t('Target VM')}<select required bind:value={sshVm}>
                    <option value="">{t('Select a VM')}</option>
                    {#each eligibleGuests as guest}<option value={guest.result.id}>{guest.name}</option>{/each}
                  </select></label>
                  <label>TCP<select bind:value={sshPort}>{#each edge.ssh_ports as port}<option value={port}>{port} → 22</option>{/each}</select></label>
                </div>
                <div><button class="primary" disabled={busy || !sshVm || edge.policy.tcp.some(rule => rule.public === edge.ssh_ingress + ':' + sshPort)}>{t('Add route')}</button></div>
              </form>
            </section>
          {/if}
          {#if edge.kubernetes_edge}<p class="notice">Kubernetes API · {edge.kubernetes_edge}</p>{/if}
          <section class="panel">
            <div class="panel-heading"><h2>{t("Configured access rules")}</h2><span class="muted">{t('Rules: {count}', { count: edge.policy.http.length + edge.policy.tcp.length })}</span></div>
            {#if !edge.policy.http.length && !edge.policy.tcp.length}<p class="empty muted">{t("No traffic is published through this edge.")}</p>
            {:else}
              <div class="table-scroll"><table>
                <thead><tr><th>{t("Endpoint")}</th><th>{t("Protocol")}</th><th>{t("Target")}</th><th>{t("Action")}</th></tr></thead>
                <tbody>
                  {#each edge.policy.http as route, index (route.hostname)}
                    <tr><td><strong>{route.hostname}</strong></td><td>HTTP</td><td>{eligibleGuests.find((job) => job.result.id === route.vm)?.name ?? route.vm}:{route.port}</td><td>{#if route.managed}<small>{t("Managed by instance")}</small>{:else}<button type="button" class="secondary" onclick={() => removeRoute('http', index)} disabled={busy}>{t("Remove")}</button>{/if}</td></tr>
                  {/each}
                  {#each edge.policy.tcp as route, index (route.public)}
                    <tr><td><strong>{route.public}</strong></td><td>TCP</td><td>{eligibleGuests.find((job) => job.result.id === route.vm)?.name ?? route.vm}:{route.port}</td><td><button type="button" class="secondary" onclick={() => removeRoute('tcp', index)} disabled={busy}>{t("Remove")}</button></td></tr>
                  {/each}
                </tbody>
              </table></div>
            {/if}
          </section>
        {/if}
      {/if}
      </main>
    </div>
  </div>
{/if}

{#if connected && sshInstance && SshTerminal}
  <SshTerminal instance={sshInstance} {t} close={() => { sshInstance = null; }} />
{/if}



<dialog class="launch-key-dialog" bind:this={launchKeyDialog} onclose={closeLaunchKeys} aria-labelledby="launch-key-title">
  {#if launchKeyDialogOpen && connected}
    <div class="launch-key-dialog-heading">
      <h2 id="launch-key-title">{t('SSH keys')}</h2>
      <button type="button" class="secondary" onclick={() => launchKeyDialog.close()}>{t('Close')}</button>
    </div>
    <DeviceKeys {api} {t} embedded />
  {/if}
</dialog>

<dialog bind:this={deleteDialog} aria-labelledby="delete-title" aria-describedby="delete-impact">
  {#if selectedInstance}
    {@const [confirmBefore, confirmAfter] = t('Type {name} exactly to confirm.').split('{name}')}
    <form onsubmit={removeInstance}>
      <h2 id="delete-title">{t("Delete instance")}</h2>
      <p id="delete-impact" class="muted">{t("This permanently deletes the instance, its managed disks, and its access rules.")}</p>
      <label>
        <span>{confirmBefore}<strong class="delete-name">{selectedInstance.name}</strong>{confirmAfter}</span>
        <input bind:this={confirmationInput} bind:value={confirmation} autocomplete="off" autocapitalize="none" spellcheck="false" disabled={busy} required />
      </label>
      <div class="dialog-actions">
        <button type="button" class="secondary" onclick={() => deleteDialog.close()} disabled={busy}>{t("Cancel")}</button>
        <button type="submit" class="danger" disabled={busy || confirmation !== selectedInstance.name}>{t("Delete instance")}</button>
      </div>
    </form>
  {/if}
</dialog>
