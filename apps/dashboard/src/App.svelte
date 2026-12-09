<script>
  import { onMount, tick } from 'svelte';
  import { initialLocale, locales, rememberLocale, translate } from './i18n.js';
  import CloudflareDns from './CloudflareDns.svelte';
  import DeviceKeys from './DeviceKeys.svelte';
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
  let vcpus = $state(2);
  let memory = $state(4);
  let page = $state('instances');
  let edge = $state(null);
  let balancer = $state(null);
  let domainSettings = $state(null);
  let region = $state('');
  let cloudflareEnabled = $state(false);
  let publishHttp = $state(false);
  let publicHttpPort = $state(80);
  let sshInstance = $state(null);
  let SshTerminal = $state(null);
  let image = $state('');
  let name = $state('');
  let requestId = $state('');
  let error = $state('');
  let connected = $state(false);
  let busy = $state(false);
  let refreshing = false;
  $effect(() => {
    if (page !== 'account') {
      currentPassword = '';
      newPassword = '';
      confirmPassword = '';
    }
  });
  const statuses = { queued: 'Queued', running: 'Provisioning', succeeded: 'Ready', failed: 'Failed' };
  let images = $derived([...new Set(workers.flatMap((worker) => worker.images))].sort());
  let candidates = $derived(capacities.filter(({ name: workerName, capacity }) =>
    capacity && workers.some((worker) => worker.name === workerName && worker.images.includes(image))
  ));
  let cpuMax = $derived(Math.max(0, ...candidates.filter(({ capacity }) => capacity.available_memory_mib >= (memory ?? 1) * 1024)
    .map(({ capacity }) => capacity.available_instance_vcpus)));
  let ramMax = $derived(Math.max(0, ...candidates.filter(({ capacity }) => capacity.available_instance_vcpus >= (vcpus ?? 1))
    .map(({ capacity }) => Math.floor(capacity.available_memory_mib / 1024))));
  let fits = $derived(candidates.some(({ capacity }) => capacity.available_instance_vcpus >= vcpus && capacity.available_memory_mib >= memory * 1024));
  let visibleInstances = $derived(instances.filter((instance) => instance.name.toLowerCase().includes(instanceSearch.trim().toLowerCase())));
  let eligibleGuests = $derived(instances.filter((job) => !job.deletion_state && job.private_ip && job.result?.id));
  let balancerGuests = $derived(instances.filter((job) => !job.deletion_state && job.result?.private_mac));
  let cpuMaximumAny = $derived(Math.max(0, ...candidates.map(({ capacity }) => capacity.available_instance_vcpus)));
  let ramMaximumAny = $derived(Math.max(0, ...candidates.map(({ capacity }) => Math.floor(capacity.available_memory_mib / 1024))));

  async function api(path, options = {}) {
    const response = await fetch(path, options);
    if (response.status === 401 && path !== '/api/login') {
      connected = false;
      launchKeyDialog?.close();
      sshInstance = null;
      jobs = [];
      instances = [];
    }
    if (!response.ok) {
      const message = await response.text();
      const code = response.headers.get('content-type')?.includes('application/json')
        ? parseErrorCode(message) : undefined;
      throw new Error(code || message || t('Request failed ({status})', { status: response.status }));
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
      computing ? api('/api/workers') : [],
      computing ? api('/api/jobs') : [],
      computing ? api('/api/instances') : [],
      api('/api/settings/domains')
    ]);
    workers = nextWorkers;
    jobs = nextJobs;
    instances = nextInstances;
    domainSettings = nextDomains;
    image = [...new Set(nextWorkers.flatMap((worker) => worker.images))].sort()[0] ?? '';
    connected = true;
    await loadCapacity();
  }

  async function signOut() {
    if (busy) return;
    busy = true;
    try {
      await api('/api/logout', { method: 'POST' });
      connected = false;
      sshInstance = null;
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
    if (!computing || !connected || refreshing || busy) return;
    refreshing = true;
    try {
      [jobs, instances] = await Promise.all([api('/api/jobs'), api('/api/instances')]);
    } catch (failure) {
      error = failure.message;
    } finally {
      refreshing = false;
    }
  }

  async function create(event) {
    event.preventDefault();
    if (busy) return;
    busy = true;
    error = '';
    requestId ||= crypto.randomUUID();
    const publish = publishHttp && domainSettings?.cloudflare_enabled && domainSettings.public_vm_https;
    try {
      await api('/api/jobs', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          request_id: requestId, image, name, vcpus, memory_mib: memory * 1024,
          publish_http: Boolean(publish),
          public_http_port: publish ? publicHttpPort : undefined
        })
      });
      requestId = '';
      name = '';
      publishHttp = false;
      page = 'jobs';
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
      await refresh();
      await loadCapacity();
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
    if (!connected) return;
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

  function launch() {
    publicHttpPort = domainSettings?.http_port ?? 80;
    launchKeySettings = null;
    page = 'launch';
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
    } catch (failure) {
      error = failure.message;
    }
  }

  function openLoadBalancers() {
    page = 'load-balancers';
    balancer = null;
    void loadEdge();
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
      await api(`/api/load-balancers/${encodeURIComponent(balancer.name)}`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ targets, create_only: !balancer.editing, public: balancer.public })
      });
      balancer = null;
      await loadEdge();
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
      balancer = null;
      await loadEdge();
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

  onMount(() => {
    api('/ui/config').then((config) => {
      ui = config;
      page = config.surface === 'admin' ? 'nodes' : 'instances';
      return loadDashboard().catch(() => {});
    }).catch((failure) => { error = failure.message; });
    const timer = setInterval(refresh, 2500);
    const capacityTimer = setInterval(loadCapacity, 30000);
    return () => { clearInterval(timer); clearInterval(capacityTimer); };
  });
</script>

{#snippet instanceTable(rows, manage)}
          {#if rows.length}
            <div class="table-scroll">
              <table>
                <thead><tr><th>{t("Virtual machine")}</th><th>{t("Size")}</th><th>{t("Placement")}</th><th>{t("Status")}</th><th>{t("Network")}</th><th>{t("Actions")}</th></tr></thead>
                <tbody>
                  {#each rows as job (job.id)}
                    <tr>
                      <td><strong>{job.name}</strong><small>{job.image}</small></td>
                      <td><strong>{job.vcpus} vCPU · {job.memory_mib / 1024} GiB</strong><small>{t("24 + 100 GiB disks")}</small></td>
                      <td>{job.host === 'auto' && job.automatic ? t('Assigning…') : job.host}{#if job.lan}<small>{t("LAN attached")}</small>{/if}</td>
                      <td>
                        <span class="pill" class:green={job.status === 'succeeded' && !job.deletion_state} class:failed={job.status === 'failed' || job.deletion_state === 'failed'}>
                          {t(job.deletion_state === 'deleted' ? 'Deleted' : job.deletion_state === 'failed' ? 'Deletion failed'
                            : job.deletion_state ? 'Deleting' : statuses[job.status] ?? job.status)}
                        </span>
                        {#if job.deletion_error || job.error}<small class="job-error">{job.deletion_error ?? job.error}</small>{/if}
                      </td>
                      <td>
                        {#if job.private_ip}<strong class="mono">{job.private_ip}</strong>
                        {:else}{job.can_edit_dns ? t('Waiting for DHCP') : '—'}{/if}
                        {#if job.dns_name}<small class="dns-name">{job.dns_name}</small>{/if}
                        {#if job.public_dns_name}
                          <small class="dns-name">{job.public_dns_name} · {t(job.public_http_port && job.public_hostname === job.public_dns_name ? 'Public HTTPS' : job.public_dns_linked ? 'DNS published' : job.public_dns_wildcard ? 'Regional wildcard' : 'Reserved')}</small>
                        {/if}
                        {#if job.public_http_port && job.public_hostname && job.public_hostname !== job.public_dns_name}
                          <small class="dns-name">{job.public_hostname} · {t('Existing HTTPS endpoint')}</small>
                        {/if}
                        {#if job.result?.id}<small class="mono">{job.result.id}</small>{/if}
                      </td>
                      <td>
                        {#if manage && !job.deletion_state}
                          {#if job.managed_ssh}
                            <button class="secondary" type="button" onclick={() => openSsh(job)} disabled={!job.private_ip} title={job.private_ip ? undefined : t('A private DHCP address is required')}>{t('Open browser SSH')}</button>
                          {:else}
                            <small>{t('Managed SSH was not configured for this VM.')}</small>
                          {/if}
                        {/if}
                        {#if manage && (!job.deletion_state || job.deletion_state === 'failed')}
                          <button class="secondary danger-text" type="button" onclick={() => askDelete(job)} disabled={busy}>{t(job.deletion_state === 'failed' ? 'Retry deletion' : 'Delete')}</button>
                        {/if}
                        {#if !manage && ['queued', 'failed', 'running'].includes(job.status)}<button type="button" class="secondary" onclick={() => retry(job.id)} disabled={busy}>{t("Retry")}</button>{/if}
                      </td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
          {:else}<p class="empty muted">{t(manage ? 'No instances match this view.' : 'No provisioning tasks yet.')}</p>{/if}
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

{#if !connected}
  <main class="auth-shell">
    <section class="auth-art" aria-label="VMOtter">
      {@render brand()}
      <img src={otter} alt={t("VMOtter's otter holding a server")} width="540" height="540" />
      <p>{t("Virtual machines on your own hardware.")}</p>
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
    <aside class="sidebar">
      {@render brand()}
      <nav aria-label={t("Management")}>
        {#if computing}
        <span class="nav-group">{t("Compute")}</span>
        <button type="button" class:active={page === 'instances' || page === 'launch'} onclick={() => (page = 'instances')} aria-current={page === 'instances' ? 'page' : page === 'launch' ? 'location' : undefined}>{t("Instances")}</button>
        <button type="button" class:active={page === 'jobs'} onclick={() => (page = 'jobs')} aria-current={page === 'jobs' ? 'page' : undefined}>{t("Tasks")}</button>
          <button type="button" class:active={page === 'ssh-keys'} onclick={() => { error = ''; page = 'ssh-keys'; }} aria-current={page === 'ssh-keys' ? 'page' : undefined}>{t('SSH keys')}</button>
        <span class="nav-group">{t("Networking")}</span>
        <button type="button" class:active={page === 'access'} onclick={openEdge} aria-current={page === 'access' ? 'page' : undefined}>{t("Access rules")}</button>
        <button type="button" class:active={page === 'load-balancers'} onclick={openLoadBalancers} aria-current={page === 'load-balancers' ? 'page' : undefined}>{t('Load balancers')}</button>
        {/if}
        {#if management}
          <span class="nav-group">{t('Infrastructure')}</span>
          <button type="button" class:active={page === 'nodes'} onclick={() => { page = 'nodes'; void loadCapacity(); }} aria-current={page === 'nodes' ? 'page' : undefined}>{t("Nodes")}</button>
          <button type="button" class:active={page === 'domains'} onclick={openDomains} aria-current={page === 'domains' ? 'page' : undefined}>{t("Domains")}</button>
          <button type="button" class:active={page === 'account'} onclick={() => { error = ''; page = 'account'; }} aria-current={page === 'account' ? 'page' : undefined}>{t("Account")}</button>
        {/if}
      </nav>
      <div class="sidebar-footer">
        {@render languagePicker()}
        <button type="button" class="signout" onclick={signOut} disabled={busy}>{t("Sign out")}</button>
      </div>
    </aside>
    <main class="workspace">
      {#if error}<p class="error" role="alert">{t(error)}</p>{/if}
      {#if page === 'instances'}
        <header class="page-title">
          <div><h1>{t("Instances")}</h1><p class="muted">{t("Manage virtual machines and their access.")}</p></div>
          <button type="button" class="primary" onclick={launch}>{t("Launch instance")}</button>
        </header>
        <section class="panel">
          <div class="panel-heading">
            <h2>{t("All instances")} <span class="muted">({instances.length})</span></h2>
            <input class="instance-search" type="search" aria-label={t("Search instances")} placeholder={t("Search by name")} bind:value={instanceSearch} />
          </div>
          {@render instanceTable(visibleInstances, true)}
        </section>
      {:else if page === 'launch'}
        <header class="page-title">
          <div><h1>{t("Launch instance")}</h1><p class="muted">{t("Choose an image and size. VMOtter selects a worker with available capacity.")}</p></div>
          <button type="button" class="secondary" onclick={() => (page = 'instances')}>{t("Back to instances")}</button>
        </header>
        <section class="panel" id="create">
          <div class="panel-heading"><h2>{t("New virtual machine")}</h2><span class="pill green">{t("Automatic placement")}</span></div>
          <form class="create-form" onsubmit={create} oninput={() => (requestId = '')}>
            <div class="form-grid">
              <label>{t("VM name")}<input bind:value={name} maxlength="41" pattern={'[a-z](([a-z0-9]|-){0,39}[a-z0-9])?'} placeholder="web-01" required /></label>
              <label>{t("Image")}<select bind:value={image} required>
                {#each images as option}<option value={option}>{option}</option>{/each}
              </select></label>
              <label>vCPU<input type="number" bind:value={vcpus} min="1" max={cpuMaximumAny || undefined} step="1" required />
                <small>{t('Up to {count} with the selected memory', { count: cpuMax })}</small>
              </label>
              <label>{t("Memory (GiB)")}<input type="number" bind:value={memory} min="1" max={ramMaximumAny || undefined} step="1" required />
                <small>{t('Up to {count} GiB with the selected vCPU', { count: ramMax })}</small>
              </label>
            </div>
            <div class="instance-details">
              <div><strong>{t("Private network")}</strong><p class="muted">VXLAN · DHCP</p></div>
              <div><strong>{t("Storage")}</strong><p class="muted">{t("24 GiB root disk · 100 GiB thin data disk")}</p></div>
              {#if domainSettings?.private_suffix}
                <div><strong>{t("Private hostname")}</strong><p class="muted dns-name">{t('private-id')}.{dnsNamespace('private', domainSettings.private_suffix)}</p></div>
              {/if}
              {#if domainSettings?.public_zone}
                <div><strong>{t("Public hostname")}</strong><p class="muted dns-name">{t('public-id')}.{dnsNamespace('public', domainSettings.public_zone)}</p></div>
              {/if}
            </div>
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
            {#if domainSettings?.cloudflare_enabled && domainSettings.public_vm_https}
              <div class="public-web">
                <label class="checkbox-label"><input type="checkbox" bind:checked={publishHttp} /> {t("Publish a web service on HTTPS")}</label>
                {#if publishHttp}<label>{t("VM HTTP port")}<input type="number" bind:value={publicHttpPort} min="1" max="65535" required /></label>{/if}
              </div>
            {/if}
            <div class="form-footer">
              <p class="muted" aria-live="polite">{t(fits ? 'A worker has capacity for this size.' : 'No worker currently fits this size.')}</p>
              <button class="primary" disabled={busy || !image || !fits}>{t("Create VM")}</button>
            </div>
          </form>
        </section>
        <section class="panel">
          <div class="panel-heading"><h2>{t("Worker capacity")}</h2><button class="secondary" type="button" onclick={loadCapacity}>{t("Refresh")}</button></div>
          <div class="capacity-list">
            {#each capacities as worker (worker.name)}
              <div><strong>{worker.name}</strong>
                {#if worker.capacity}
                  <small>{t('{available} / {total} vCPU available · {percent}% allocation', {
                    available: worker.capacity.available_vcpus,
                    total: worker.capacity.allocatable_vcpus,
                    percent: worker.cpu_allocation_percent
                  })}</small>
                  <small>{t('{available} / {total} GiB available', {
                    available: Math.floor(worker.capacity.available_memory_mib / 1024),
                    total: Math.round(worker.capacity.total_memory_mib / 1024)
                  })}</small>
                {:else}<small>{t("Capacity unavailable")}</small>{/if}
              </div>
            {:else}<p class="muted">{t("Reading worker capacity…")}</p>{/each}
          </div>
        </section>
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
      {:else if page === 'load-balancers'}
        <header class="page-title">
          <div><h1>{t('Load balancers')}</h1><p class="muted">{t('Distribute HTTPS traffic across multiple VMs.')}</p></div>
          <button class="primary" type="button" onclick={() => editBalancer()} disabled={busy || (!domainSettings?.cloudflare_zone && !domainSettings?.private_load_balancers) || !edge}>{t('Create load balancer')}</button>
        </header>
        {#if !domainSettings?.cloudflare_zone && !domainSettings?.private_load_balancers}
          <p class="muted">{t('Configure a load balancer domain in the infrastructure dashboard.')}</p>
        {:else if balancer}
          <section class="panel">
            <div class="panel-heading"><h2>{t(balancer.editing ? 'Edit load balancer' : 'New load balancer')}</h2></div>
            <form class="create-form balancer-form" onsubmit={saveBalancer}>
              <label>{t('Load balancer name')}
                <input bind:value={balancer.name} maxlength="41" pattern={'[a-z0-9](([a-z0-9]|-){0,39}[a-z0-9])?'}
                  placeholder="web" required readonly={balancer.editing} disabled={busy} />
              </label>
              {#if domainSettings.private_load_balancers}
                <p>{t('Private HTTP')} <strong>lb-{balancer.name || 'web'}.private.{domainSettings.private_suffix}</strong></p>
              {/if}
              {#if domainSettings.cloudflare_zone}
                {#if domainSettings.private_load_balancers}
                  <label class="checkbox-label"><input type="checkbox" bind:checked={balancer.public} disabled={busy} /> {t('Enable public HTTPS')}</label>
                {/if}
                {#if balancer.public}<p>{t('Public HTTPS')} <strong>lb-{balancer.name || 'web'}.{domainSettings.cloudflare_zone}</strong></p>{/if}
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
                <button class="secondary" type="button" onclick={() => { balancer = null; }} disabled={busy}>{t('Cancel')}</button>
                <button class="primary" type="submit" disabled={busy || !balancerGuests.length}>{t('Save')}</button>
              </div>
            </form>
          </section>
        {/if}
        {#if (domainSettings?.cloudflare_zone || domainSettings?.private_load_balancers) && edge}
          <section class="panel">
            <div class="panel-heading">
              <h2>{t('Configured load balancers')}</h2>
              <button class="secondary" type="button" onclick={loadEdge}>{t('Refresh status')}</button>
            </div>
            {#if edge.policy.load_balancers?.length}
              <div class="table-scroll"><table>
                <thead><tr><th>{t('Endpoint')}</th><th>{t('Targets')}</th><th>{t('Actions')}</th></tr></thead>
                <tbody>
                  {#each edge.policy.load_balancers as pool (pool.hostname)}
                    <tr>
                      <td>
                        {#if domainSettings.private_load_balancers}
                          {@const privateHost = `lb-${balancerName(pool.hostname)}.private.${domainSettings.private_suffix}`}
                          <small>{t('Private HTTP')} <a href={`http://${privateHost}/`}>{privateHost}</a></small>
                        {/if}
                        {#if pool.public ?? true}<small>{t('Public HTTPS')} <a href={`https://${pool.hostname}/`}>{pool.hostname}</a></small>{/if}
                      </td>
                      <td>
                        {#each pool.targets as target (target.vm)}
                          {@const guest = balancerGuests.find((job) => job.result.id === target.vm)}
                          <small>{guest?.name ?? target.vm}:{target.port}{#if !guest?.private_ip} · {t('Waiting for DHCP')}{/if}</small>
                        {:else}<small>{t('No targets')}</small>{/each}
                      </td>
                      <td>
                        <button class="secondary" type="button" disabled={busy} onclick={() => editBalancer(pool)}>{t('Edit')}</button>
                        <button class="secondary danger-text" type="button" disabled={busy} onclick={() => deleteBalancer(pool.hostname)}>{t('Remove')}</button>
                      </td>
                    </tr>
                  {/each}
                </tbody>
              </table></div>
            {:else}<p class="empty muted">{t('No load balancers yet.')}</p>{/if}
          </section>
        {/if}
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
        <CloudflareDns {api} {t} defaultRegion={domainSettings?.default_dns_region} changed={async () => { domainSettings = await api('/api/settings/domains'); }} />
      {:else if page === 'ssh-keys'}
        <DeviceKeys {api} {t} />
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

<style>
  :global(*) { box-sizing: border-box; }
  :global(body) { margin: 0; background: #f3f6f2; color: #142820; font: 15px/1.5 system-ui, sans-serif; }
  :global(a:focus-visible), button:focus-visible, input:focus-visible, select:focus-visible { outline: 2px solid #398467; outline-offset: 2px; }
  h1, h2, p { margin: 0; }
  h1 { font-size: clamp(1.9rem, 4vw, 2.8rem); letter-spacing: -.065em; line-height: 1.07; }
  h2 { font-size: 1.13rem; letter-spacing: -.025em; }
  small { color: #586e63; font-size: .77rem; font-weight: 450; }
  .muted { color: #576c62; font-size: .88rem; }
  .brand { display: flex; align-items: center; gap: .7rem; font-size: 1.35rem; font-weight: 760; letter-spacing: -.045em; }
  .brand-mark { display: grid; place-items: center; width: 2.15rem; height: 2.15rem; border-radius: .55rem; background: #cceab2; color: #173a2c; font-family: ui-monospace, monospace; }
  .auth-shell { display: grid; grid-template-columns: 1fr 1fr; min-height: 100svh; }
  .auth-art { display: grid; position: relative; align-content: space-between; min-height: 38rem; overflow: hidden; padding: clamp(1.4rem, 4vw, 3.5rem); background: radial-gradient(ellipse at 50% 55%, #28594a, #122c24 65%); color: #ecf6ea; }
  .auth-art::after { position: absolute; inset: 18% 12% 15%; border: 1px solid #c7e7b32b; border-radius: 50%; content: ''; pointer-events: none; }
  .auth-art img { position: relative; z-index: 1; width: min(100%, 34rem); height: auto; place-self: center; }
  .auth-art p { align-self: end; color: #c4dbcb; font-size: clamp(.9rem, 2vw, 1.07rem); }
  .auth-form { display: grid; place-items: center; padding: 2rem; }
  .auth-form form { display: grid; gap: 1.15rem; width: min(100%, 23rem); }
  .auth-form h1 { font-size: clamp(1.8rem, 4vw, 2.45rem); }
  .console { display: grid; grid-template-columns: 13.5rem minmax(0, 1fr); min-height: 100svh; }
  .sidebar { display: flex; flex-direction: column; position: sticky; top: 0; align-self: start; gap: 2.35rem; height: 100svh; padding: 1.55rem 1rem; background: #152e25; color: #eaf7ec; }
  .sidebar .brand { padding: 0 .25rem; }
  nav { display: grid; gap: .4rem; }
  .nav-group { color: #a9c4b4; padding: .3rem .7rem 0; font-size: .7rem; font-weight: 700; text-transform: uppercase; letter-spacing: .07em; }
  .nav-group:not(:first-child) { margin-top: .8rem; }
  .instance-search { width: min(15rem, 50%); }
  .danger-text { color: #852d25; }
  .danger { color: #fff; background: #922e24; border-color: #922e24; }
  .danger:hover { background: #74241d; }
  dialog { width: min(28rem, calc(100% - 2rem)); padding: 1.5rem; border: 1px solid #d8e4da; border-radius: .85rem; color: inherit; box-shadow: 0 1rem 5rem #10281f38; }
  dialog::backdrop { background: #0e221ca6; }
  .launch-key-dialog { width: min(44rem, calc(100% - 2rem)); max-height: calc(100dvh - 2rem); }
  .launch-key-dialog-heading { display: flex; align-items: center; justify-content: space-between; gap: .75rem; }
  .launch-ssh { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: .65rem 1rem; padding: .85rem 0; }
  .launch-ssh strong, .launch-ssh small { display: block; }
  .launch-ssh button { margin-left: auto; }

  dialog form { display: grid; gap: 1rem; }
  .delete-name { padding: .15em .45em; border-radius: .3rem; background: #fff0eb; color: #852d25; font-family: ui-monospace, monospace; font-size: 1.12em; overflow-wrap: anywhere; }
  .dialog-actions { display: flex; justify-content: end; gap: .6rem; }
  .sidebar button { width: 100%; border: 0; background: transparent; color: #c0d5c8; text-align: left; }
  .sidebar button:hover, .sidebar button.active { background: #29493b; color: #edf8ed; }
  .sidebar-footer { display: grid; gap: .55rem; margin-top: auto; }
  .language-picker { font-size: .78rem; }
  .auth-form .language-picker { justify-self: end; min-width: 8rem; }
  .sidebar .language-picker select { color: #eaf7ec; background: #29493b; border-color: #547263; }
  .workspace { width: min(100%, 88rem); margin-inline: auto; padding: clamp(1.2rem, 3vw, 3rem); }
  .page-title, .panel-heading, .form-footer { display: flex; justify-content: space-between; align-items: center; gap: 1rem; }
  .page-title { margin-bottom: 1.7rem; }
  .page-title p { margin-top: .52rem; }
  .panel { overflow: hidden; border: 1px solid #d8e4da; border-radius: .85rem; background: white; }
  .panel { margin-bottom: 1rem; scroll-margin: 1rem; }
  .panel-heading { padding: .95rem 1.2rem; border-bottom: 1px solid #e5ece5; }
  .create-form { padding: 1.15rem 1.2rem; }
  .form-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: .85rem 1rem; }
  label { display: grid; gap: .4rem; font-size: .86rem; font-weight: 650; }
  input, select, button { min-height: 2.55rem; border: 1px solid #ccdacf; border-radius: .45rem; padding: .45rem .7rem; background: #fff; color: inherit; font: inherit; }
  input, select { width: 100%; min-width: 0; }
  button { cursor: pointer; font-size: .85rem; font-weight: 680; white-space: nowrap; }
  .primary { border-color: #20513c; background: #20513c; color: #f3fbf4; }
  .primary:hover { background: #153b2d; }
  .secondary:hover { background: #eff6ef; }
  button:disabled { opacity: .55; cursor: default; }
  .instance-details { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: .85rem 1rem; margin-top: 1rem; padding: .7rem .85rem; border-radius: .5rem; background: #f1f7ef; }
  .public-web, .domain-form { display: grid; justify-items: start; gap: .75rem; }
  .public-web { margin-top: 1rem; }
  .public-web input[type=number] { max-width: 9rem; }
  .checkbox-label { display: flex; align-items: baseline; flex-wrap: wrap; }
  .checkbox-label input { width: 1rem; min-height: auto; accent-color: #286245; }
  .form-footer { margin-top: 1rem; }
  .capacity-list { display: grid; grid-template-columns: repeat(auto-fit, minmax(12rem, 1fr)); gap: .7rem; padding: .85rem 1.2rem; }
  .capacity-list div { display: grid; gap: .2rem; padding: .65rem .8rem; background: #f3f7f1; border-radius: .45rem; }
  .node-list { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 24rem), 1fr)); gap: 1rem; }
  .node-form { display: grid; gap: 1rem; }
  .node-stats { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: .65rem; margin: 0; }
  .node-stats div { border-radius: .45rem; background: #f3f7f1; padding: .55rem .7rem; }
  .node-stats dt { color: #576c62; font-size: .77rem; }
  .node-stats dd { font-size: 1.05rem; font-weight: 700; margin: 0; }
  .node-form input { max-width: 10rem; }
  .pill { display: inline-block; padding: .2rem .52rem; border-radius: 1rem; background: #eef2f0; color: #465a51; font-size: .75rem; font-weight: 650; white-space: nowrap; }
  .pill.green { background: #e6f4df; color: #24523b; }
  .pill.failed { background: #feece9; color: #853526; }
  .table-scroll { overflow-x: auto; }
  table { width: 100%; border-collapse: collapse; text-align: left; font-size: .84rem; }
  th, td { padding: .75rem 1rem; vertical-align: top; }
  th { background: #f5f8f4; color: #53675d; font-size: .73rem; white-space: nowrap; }
  td { border-bottom: 1px solid #edf2ec; }
  td small { display: block; margin-top: .15rem; }
  td .secondary { min-height: 1.95rem; padding: .2rem .5rem; }
  .mono { font-family: ui-monospace, monospace; font-size: .72rem; overflow-wrap: anywhere; }
  .dns-name, .job-error { min-width: 8rem; max-width: 19rem; overflow-wrap: anywhere; }
  .inline-form { display: flex; align-items: end; gap: .6rem; }
  .error { margin-bottom: .7rem; padding: .7rem .85rem; border: 1px solid #f1c9c1; border-radius: .5rem; background: #fff2ee; color: #832f20; }
  .notice { padding: .7rem .85rem; border-radius: .5rem; background: #e6f4df; color: #24523b; }
  .account-panel { max-width: 35rem; }
  .account-form { display: grid; gap: .85rem; }
  .account-form button { justify-self: start; }
  .balancer-form, .balancer-targets { display: grid; gap: .85rem; }
  .balancer-form > label { max-width: 22rem; }
  .balancer-target { display: grid; grid-template-columns: minmax(8rem, 2fr) minmax(6rem, 1fr) auto; align-items: end; gap: .6rem; }
  .empty { padding: 1.3rem; }
  @media (max-width: 740px) {
    .auth-shell, .console { grid-template-columns: minmax(0, 1fr); }
    .auth-art { min-height: 11rem; grid-template-columns: 1fr 7rem; gap: .55rem; padding: 1.2rem; }
    .auth-art img { grid-column: 2; grid-row: 1 / 3; width: 100%; }
    .auth-art p { align-self: start; }
    .auth-art::after { display: none; }
    .auth-form { align-items: start; padding-top: 2.2rem; }
    .sidebar { position: static; height: auto; flex-flow: row wrap; align-items: center; gap: .65rem; padding: .85rem; }
    nav { order: 3; grid-template-columns: 1fr 1fr; width: 100%; }
    .nav-group { grid-column: 1 / -1; }
    .sidebar-footer { display: flex; align-items: end; gap: .65rem; margin: 0 0 0 auto; }
    .sidebar .signout { width: auto; }
  }
  @media (max-width: 420px) {
    .balancer-target { grid-template-columns: 1fr; }
    .form-grid { grid-template-columns: 1fr; }
    .instance-details { grid-template-columns: 1fr; }
    .page-title { align-items: start; }
  }
</style>
