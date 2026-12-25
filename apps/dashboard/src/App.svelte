<script>
  import MetricStrip from './shared/ui/MetricStrip.svelte';
  import PageHeader from './shared/ui/PageHeader.svelte';
  import InstanceDetails from './features/compute/InstanceDetails.svelte';
  import { instanceState, launchProgress } from './features/compute/instance-state.js';
  import InstanceTable from './features/compute/InstanceTable.svelte';
  import BalancerForm from './features/networking/BalancerForm.svelte';
  import BalancerTraffic from './features/networking/BalancerTraffic.svelte';
  import LoadBalancers from './features/networking/LoadBalancers.svelte';
  import { createBalancerModel } from './features/networking/balancer-model.svelte.js';
  import { createLaunchModel } from './features/compute/launch-model.svelte.js';
  import LaunchInstance from './features/compute/LaunchInstance.svelte';
  import InstanceSshCommands from './features/compute/InstanceSshCommands.svelte';
  import InstallationObservation from './features/monitoring/InstallationObservation.svelte';
  import ObservationPolicies from './features/monitoring/ObservationPolicies.svelte';
  import ManagedUsers from './features/identity/ManagedUsers.svelte';
  import Account from './features/identity/Account.svelte';
  import CpuAllocation from './features/fleet/CpuAllocation.svelte';
  import { request } from './shared/api/client.js';
  import ProjectConnectivity from "./features/networking/ProjectConnectivity.svelte";
  import ProjectInternet from "./features/networking/ProjectInternet.svelte";
  import { onMount, tick } from 'svelte';
  import { initialLocale, locales, rememberLocale, translate } from './i18n.js';
  import CloudflareDns from './features/networking/CloudflareDns.svelte';
  import GuestNetwork from './features/networking/GuestNetwork.svelte';
  import NetworkEvidence from './features/networking/NetworkEvidence.svelte';
  import InternalNetwork from './features/networking/InternalNetwork.svelte';
  import DeviceKeys from './features/identity/DeviceKeys.svelte';
  import Workspace from './app/Workspace.svelte';
  import { canOpenAdminPage, consoleArea, hasMonitorRoute, managementPage, managementView, monitorRoute, writeMonitorRoute } from './app/admin-navigation.js';
  import { pageTitles } from './app/admin-navigation.js';
  import AdminFleet from './features/monitoring/AdminFleet.svelte';
  import FleetRegistry from './features/monitoring/FleetRegistry.svelte';
  import DedicatedComputeHosts from './features/vks/DedicatedComputeHosts.svelte';
  import ClusterQuotas from './features/vks/ClusterQuotas.svelte';
  import CleanupReport from './features/vks/CleanupReport.svelte';
  import ManagedClusters from './features/vks/ManagedClusters.svelte';
  import ManagedVksInventory from './features/vks/ManagedVksInventory.svelte';
  import WorkerGroup from './features/vks/WorkerGroup.svelte';
  import LogStorageStatus from './features/monitoring/LogStorageStatus.svelte';
  import BackupStatus from './features/monitoring/BackupStatus.svelte';
  import Monitoring from './features/monitoring/Monitoring.svelte';
  import InstanceTemplates from './features/compute/InstanceTemplates.svelte';
  import InstanceMetrics from './shared/observability/InstanceMetrics.svelte';
  import otter from './assets/otter.png';

  let locale = $state(initialLocale());
  let ui = $state(null);
  // Older controllers omit the password policy in their dashboard configuration.
  let passwordMin = $derived(ui?.password_min_characters ?? 12);
  let passwordMax = $derived(ui?.password_max_bytes ?? 512);
  let vmNameMax = $derived(ui?.vm_name_max_length ?? 41);
  let vmNamePattern = $derived(`[a-z](([a-z0-9]|-){0,${vmNameMax - 2}}[a-z0-9])?`);
  let maxBalancerTargets = $derived(ui?.max_balancer_targets ?? 16);
  const passwordEncoder = new TextEncoder();
  let role = $state(null);
  let accountReadOnly = $state(false);
  let managedAccount = $state(false);
  let readOnly = $derived(role === 'viewer' || accountReadOnly);
  let projectUser = $derived(role === 'project');
  let observing = $derived(ui?.surface !== 'console');
  let computing = $derived((!readOnly || projectUser) && ui?.surface !== 'admin');
  let management = $derived(!readOnly && observing);
  let adminSurface = $derived(ui?.surface === 'admin');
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
  let networkTargets = $state([]);
  let balancerGuests = $state([]);
  let instanceSearch = $state('');
  let instanceStatus = $state('');
  let networkInstanceId = $state(null);
  let standalone = $derived(instances.filter(vm => vm.status !== 'failed' && !vm.worker_release_id && !vm.worker_group_id));
  let taskSearch = $state('');
  let taskStatus = $state('');
  let selectedInstance = $state(null);
  let deleteDialog = $state(null);
  let launchKeyDialog = $state(null);
  let launchKeyDialogOpen = $state(false);
  let confirmationInput = $state(null);
  let confirmation = $state('');
  let page = $state('instances');
  let registryHost = $state('');
  let overviewCluster = $state('');
  let overviewRegion = $state('');
  let eventRegion = $state('');
  let selectedEvent = $state('');
  let hostRegion = $state('');
  let hostStatus = $state('');
  let observedHost = $state('');
  let networkRegion = $state('');
  let networkHost = $state('');
  let networkCluster = $state('');
  let managedVpc = $state('');
  let networkListStatus = $state('');
  let edge = $state(null);
  let sshVm = $state('');
  let sshPort = $state(null);
  function addSshRoute() {
    const policy = $state.snapshot(edge.policy);
    policy.tcp.push({public: edge.ssh_ingress + ':' + sshPort, vm: sshVm, port: 22});
    void writeEdge(policy);
  }

  let domainSettings = $state(null);
  let region = $state('');
  let cloudflareEnabled = $state(false);
  let sshInstance = $state(null);
  let SshTerminal = $state(null);
  let error = $state('');
  let initializing = $state(true);
  let startupError = $state('');
  let connected = $state(false);
  let busy = $state(false);
  let refreshing = $state(false);
  let refreshInFlight = false;
  $effect(() => {
    if (page !== 'account' && page !== 'profile') {
      currentPassword = '';
      newPassword = '';
      confirmPassword = '';
    }
  });
  let metricId = $state('');
  let metricVMs = $derived(standalone.filter(vm => vm.result?.id && !vm.deletion_state));
  let chosenMetricVM = $derived(metricVMs.find(vm => vm.id === metricId) ?? metricVMs[0]);
  let taskStatuses = $derived([...new Set(jobs.map(instanceState))].sort());
  let filteredTasks = $derived(jobs.filter(job => {
    const query = taskSearch.trim().toLowerCase();
    return (!taskStatus || instanceState(job) === taskStatus)
      && [job.name, job.host, job.image].some(value => value?.toLowerCase().includes(query));
  }));
  let readyCount = $derived(standalone.filter((job) => instanceState(job) === 'Ready').length);
  let provisioningCount = $derived(standalone.filter((job) => ['Queued', 'Provisioning'].includes(instanceState(job))).length);
  let networkInstance = $derived(standalone.find((job) => job.id === networkInstanceId));
  let images = $derived([...new Set(workers.flatMap((worker) => worker.images))].sort());
  let instanceStatuses = $derived([...new Set([...standalone.map(instanceState), ...(instanceStatus ? [instanceStatus] : [])])]);
  let visibleInstances = $derived(standalone.filter((instance) => {
    const query = instanceSearch.trim().toLowerCase();
    return (!instanceStatus || instanceState(instance) === instanceStatus) &&
      [instance.name, instance.private_ip, instance.dns_name, instance.public_dns_name, instance.public_hostname, instance.result?.id]
        .some((value) => value?.toLowerCase().includes(query));
  }));
  let eligibleGuests = $derived(networkTargets.filter((job) => !job.deletion_state && job.private_ip && job.result?.id));

  function showDetails(job) {
    networkInstanceId = job.id;
    navigate('instance-detail');
    window.scrollTo(0, 0);
  }

  function api(path, options = {}) {
    return request(path, options, t, () => {
      connected = false;
      role = null;
      launch.dismissReceipt();
      launch.resetRequest();
      launchKeyDialog?.close();
      deleteDialog?.close();
      selectedInstance = null;
      confirmation = '';
      networkInstanceId = null;
      sshInstance = null;
      jobs = [];
      instances = [];
      networkTargets = [];
      balancerGuests = [];
    });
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
    const session = await api('/api/session');
    role = session.role;
    accountReadOnly = !!session.read_only;
    managedAccount = !!session.managed;
    if (projectUser) {
      page = consolePageFromUrl() ?? (readOnly ? 'instance-metrics' : 'instances');
      [instances, domainSettings] = await Promise.all([api('/api/instances'), api('/api/load-balancers/options')]);
      connected = true;
      loadPage(page);
      return;
    }
    if (role === 'viewer') {
      if (!canOpenAdminPage(page, false)) page = 'fleet';
      connected = true;
      return;
    }
    if (ui?.surface === 'admin' && ['fleet', 'metal', 'vks', 'fleet-diagnostics', 'fleet-hosts', 'fleet-networks', 'fleet-events', 'overview', 'fleet-registration'].includes(page)) {
      workers = await api('/api/workers');
      connected = true;
      return;
    }
    const [nextWorkers, nextJobs, nextGuests, nextDomains] = await Promise.all([
      management ? api('/api/workers') : [],
      management ? api('/api/jobs') : [],
      api(computing ? '/api/instances?include_launches=true' : '/api/network-targets'),
      api('/api/settings/domains')
    ]);
    workers = nextWorkers;
    jobs = nextJobs;
    if (computing) instances = nextGuests;
    else networkTargets = nextGuests;
    domainSettings = nextDomains;
    connected = true;
    if (page !== 'instance-metrics') loadPage(page);
  }

  async function signOut() {
    if (busy) return;
    busy = true;
    try {
      await api('/api/logout', { method: 'POST' });
      launch.dismissReceipt();
      launch.resetRequest();
      connected = false;
      role = null;
      sshInstance = null;
      jobs = [];
      instances = [];
      networkTargets = [];
      balancerGuests = [];
      workers = [];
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
    if (Array.from(newPassword).length < passwordMin ||
        passwordEncoder.encode(newPassword).length > passwordMax ||
        passwordEncoder.encode(currentPassword).length > passwordMax) {
      error = 'invalid_password_length';
      return;
    }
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
      page = computing ? 'instances' : 'fleet';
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

  async function refresh(manual = false) {
    if (!connected || refreshInFlight || busy) return;
    const view = page;
    const trackingLaunch = view === 'launch' && !!launch.receipt;
    const isInstances = trackingLaunch || ['instances', 'instance-detail', 'instance-metrics'].includes(view);
    const isBalancer = ['load-balancers', 'balancer-form', 'balancer-traffic'].includes(view);
    const isNetwork = ['access', 'ssh-keys'].includes(view);
    const path = isInstances ? '/api/instances?include_launches=true'
      : isBalancer ? '/api/load-balancers/targets'
      : isNetwork ? '/api/network-targets'
      : view === 'jobs' ? '/api/jobs' : null;
    if (!path) return;

    refreshInFlight = true;
    if (manual) {
      refreshing = true;
      error = '';
    }
    try {
      const rows = await api(path, { signal: AbortSignal.timeout(15000), cache: 'no-store' });
      if (!connected) return;
      if (isInstances) {
        instances = rows;
        if (trackingLaunch || view === 'instances') await launch.checkReceipt(rows);
      } else if (isBalancer) balancerGuests = rows;
      else if (isNetwork) networkTargets = rows;
      else jobs = rows;
    } catch (failure) {
      if (manual && connected && page === view) error = failure.message;
    } finally {
      refreshInFlight = false;
      if (manual) refreshing = false;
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
    }
  }

  async function openSsh(instance) {
    try {
      SshTerminal ??= (await import('./features/identity/SshTerminal.svelte')).default;
      if (connected && page === 'instance-detail' && networkInstanceId === instance.id && !projectUser && !readOnly) sshInstance = instance;
    } catch (failure) {
      error = failure.message;
    }
  }

  function monitorPageFromUrl() {
    const params = new URLSearchParams(window.location.search);
    const route = monitorRoute(params);
    if (route.page === 'overview') {
      overviewCluster = route.cluster;
      overviewRegion = route.region;
    } else if (route.page === 'fleet-events') {
      eventRegion = route.region;
      selectedEvent = route.event;
    } else if (route.page === 'fleet-hosts') {
      hostRegion = route.region;
      observedHost = route.host;
      hostStatus = route.status;
    } else if (route.page === 'fleet-networks') {
      networkRegion = route.region;
      networkHost = route.host;
      networkCluster = route.cluster;
      networkListStatus = route.status;
    }
    return route.page;
  }

  function managementPageFromUrl() {
    const params = new URLSearchParams(window.location.search);
    if (params.get('area') !== 'manage') return null;
    const destination = managementPage(params.get('view'));
    if (destination === 'fleet-registration') registryHost = params.get('host') ?? '';
    if (destination === 'network-settings') managedVpc = params.get('vpc') ?? '';
    return destination;
  }

  function consolePageFromUrl() {
    const params = new URLSearchParams(window.location.search);
    const requested = params.get('view');
    const view = requested === 'worker-group' && (projectUser || ui?.surface === 'console') ? 'vks-access' : requested;
    if (view === 'profile' && !managedAccount) return null;
    if (projectUser) {
      const allowed = readOnly ? ['instance-metrics', 'balancer-traffic', 'profile', ...(managedAccount ? ['vks-access'] : [])]
        : ['instances', 'instance-detail', 'instance-metrics', 'ssh-keys', 'load-balancers', 'balancer-traffic', 'vks-access', 'profile'];
      if (!allowed.includes(view)) return null;
    }
    if (view === 'instance-detail' && params.get('area') === 'manage') {
      networkInstanceId = params.get('instance');
      return networkInstanceId ? view : 'instances';
    }
    return consoleArea(view) === params.get('area') ? view : null;
  }

  function restoreMonitorPage() {
    if (!connected) return;
    sshInstance = null;
    const area = new URLSearchParams(window.location.search).get('area');
    if (computing && (!observing || !area || consolePageFromUrl())) {
      page = consolePageFromUrl() ?? (readOnly ? 'instance-metrics' : 'instances');
      loadPage(page);
      return;
    }
    const destination = area === 'monitor' ? monitorPageFromUrl()
      : area === 'manage' && management ? managementPageFromUrl() : null;
    if (destination && canOpenAdminPage(destination, management)) {
      page = destination;
      loadPage(page);
    } else if (adminSurface) {
      page = 'fleet';
    }
  }

  function loadPage(destination) {
    if (computing) {
      if (['load-balancers', 'balancer-traffic'].includes(destination)) balancers.openLoadBalancers();
      if (['instances', 'instance-metrics', 'ssh-keys'].includes(destination)) void refresh();
    }
    if (!management) return;
    if (destination === 'domains') void loadDomains();
    if (destination === 'access') void openEdge();
    if (destination === 'jobs') void refresh();
  }

  function selectWorkspacePage(destination) {
    if (destination === 'fleet-hosts') {
      hostRegion = '';
      hostStatus = '';
      observedHost = '';
    } else if (destination === 'fleet-events') {
      eventRegion = '';
      selectedEvent = '';
    } else if (destination === 'fleet-networks') {
      networkRegion = '';
      networkHost = '';
      networkCluster = '';
      networkListStatus = '';
    } else if (destination === 'network-settings') {
      managedVpc = '';
    }
    navigate(destination, () => loadPage(destination));
  }

  function navigate(destination, load) {
    error = '';
    const url = new URL(window.location.href);
    const scopeKeys = ['view', 'status', 'q', 'cluster', 'region', 'workload', 'node', 'nodeCluster', 'network', 'vpc', 'subnet', 'port', 'host', 'event', 'layout', 'worker', 'zone', 'site', 'role', 'state', 'offset', 'limit', 'pod', 'tab', 'instance'];
    const area = consoleArea(destination === 'instance-detail' || destination === 'launch' ? 'instances' : destination);
    if ((computing || projectUser) && area) {
      for (const key of scopeKeys) url.searchParams.delete(key);
      url.searchParams.set('area', area);
      url.searchParams.set('view', destination);
      if (destination === 'instance-detail') url.searchParams.set('instance', networkInstanceId);
      if (page === 'launch' || (page === 'instance-detail' && destination === 'instances')) history.replaceState(history.state, '', url);
      else if (url.href !== window.location.href) history.pushState(history.state, '', url);
    } else if (hasMonitorRoute(destination)) {
      for (const key of scopeKeys) url.searchParams.delete(key);
      const scopes = {
        overview: { cluster: overviewCluster, region: overviewRegion },
        'fleet-hosts': { region: hostRegion, host: observedHost, status: hostStatus },
        'fleet-events': { region: eventRegion, event: selectedEvent },
        'fleet-networks': { region: networkRegion, host: networkHost, cluster: networkCluster, status: networkListStatus },
      };
      writeMonitorRoute(url.searchParams, destination, scopes[destination]);
      if (url.href !== window.location.href) history.pushState(history.state, '', url);
    } else if (destination === 'fleet-registration' || (observing && canOpenAdminPage(destination, management))) {
      for (const key of scopeKeys) url.searchParams.delete(key);
      url.searchParams.set('area', 'manage');
      url.searchParams.set('view', managementView(destination));
      if (destination === 'fleet-registration' && registryHost) url.searchParams.set('host', registryHost);
      if (destination === 'network-settings' && managedVpc) url.searchParams.set('vpc', managedVpc);
      if (url.href !== window.location.href) history.pushState(history.state, '', url);
    } else if (observing && url.searchParams.has('area') && !hasMonitorRoute(destination)) {
      url.searchParams.delete('area');
      for (const key of scopeKeys) url.searchParams.delete(key);
      history.replaceState(history.state, '', url);
    }
    if (destination !== page) window.scrollTo({ top: 0, behavior: 'instant' });
    page = destination;
    if (load) void load();
  }

  async function openLaunchKeys() {
    launchKeyDialogOpen = true;
    await tick();
    if (connected && page === 'launch') launchKeyDialog.showModal();
  }

  function closeLaunchKeys() {
    launchKeyDialogOpen = false;
    if (connected && page === 'launch') void launch.loadLaunchKeys();
  }

  async function loadDomains() {
    try {
      domainSettings = await api('/api/settings/domains');
    } catch (failure) {
      error = failure.message;
    }
    cloudflareEnabled = domainSettings?.cloudflare_enabled ?? false;
    region = domainSettings?.default_dns_region ?? '';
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
    void refresh();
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
      page = (computing && consolePageFromUrl()) ||
        (adminSurface || (observing && new URLSearchParams(location.search).has('area'))
          ? managementPageFromUrl() ?? monitorPageFromUrl() : 'instances');
      await loadDashboard();
    } catch (failure) {
      if (failure.status !== 401 || !ui) startupError = failure.message;
    } finally {
      initializing = false;
    }
  }

  const workspace = {
    get page() { return page; },
    get projectUser() { return projectUser; },
    set page(value) { page = value; },
    get connected() { return connected; },
    get domainSettings() { return domainSettings; },
    get busy() { return busy; },
    set busy(value) { busy = value; },
    set error(value) { error = value; },
    get t() { return t; }
  };
  const balancers = createBalancerModel(api, navigate, refresh, workspace);
  const launch = createLaunchModel(api, navigate, refresh, workspace);
  const launchedVm = $derived(standalone.find(vm => vm.id === launch.receipt?.id));
  $effect(() => {
    if (page !== 'instances' && page !== 'launch') launch.dismissReceipt();
    if (page !== 'launch') launch.resetRequest();
  });

  onMount(() => {
    void initializeDashboard();
    window.addEventListener('popstate', restoreMonitorPage);
    function clearLaunchSecrets() {
      launch.resetRequest();
      launch.dismissReceipt();
    }
    window.addEventListener('pagehide', clearLaunchSecrets);
    const timer = setInterval(refresh, 2500);
    return () => {
      clearInterval(timer);
      window.removeEventListener('popstate', restoreMonitorPage);
      window.removeEventListener('pagehide', clearLaunchSecrets);
    };
  });
</script>


{#snippet deferredView(load, props)}
  {#await load()}
    <p class="muted" role="status">{t('Loading…')}</p>
  {:then { default: View }}
    <View {...props} />
  {:catch failure}
    <p class="error" role="alert">{t(failure.message)}</p>
  {/await}
{/snippet}

{#snippet brand()}
  <div class="brand"><img class="brand-mark" src="/vmotter-mark.png?v=2" alt="" />VMOtter</div>
{/snippet}

{#snippet languagePicker()}
  <label class="language-picker"><span>{t('Language')}</span>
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
        <h1>{t(ui?.surface === 'console' ? 'Console sign-in' : 'Infrastructure sign-in')}</h1>
        <p class="muted">{t(ui?.surface === 'admin' ? 'Sign in to manage infrastructure.' : 'Sign in to manage virtual machines.')}</p>
        {#if error}<p class="error" role="alert">{t(error, { min: passwordMin, max: passwordMax })}</p>{/if}
        {#if notice}<p class="notice" role="status">{t(notice)}</p>{/if}
        <label>{t("Username")} <input bind:value={username} autocomplete="username" required /></label>
        <label>{t("Password")} <input type="password" bind:value={password} autocomplete="current-password" required /></label>
        <button class="primary" disabled={busy || !ui}>{t(busy ? 'Signing in…' : 'Sign in')}</button>
      </form>
    </section>
  </main>
{:else}
  <Workspace surface={ui.surface} {readOnly} {projectUser} {managedAccount} {page} titles={pageTitles} select={selectWorkspacePage} {t} {signOut} {busy} {languagePicker}>
      {#if error}<p class="error" role="alert">{t(error, { min: passwordMin, max: passwordMax })}</p>{/if}
      {#if page === 'instances' || (page === 'launch' && launch.receipt)}
        <PageHeader>
          {#if page === 'launch'}
            <h1>{t('Provisioning')} · {launch.receipt.name}</h1>
            <button type="button" class="secondary" onclick={() => navigate('instances')}>{t('Back to instances')}</button>
          {:else}
            <h1>{t('Instances')}</h1>
            <button type="button" class="primary" disabled={busy} onclick={launch.launch}>{t("Launch instance")}</button>
          {/if}
        </PageHeader>
        {#if launch.receipt}
          {@const progress = launchProgress(launchedVm)}
          <section class="panel initial-login" aria-labelledby="initial-login-title">
            <div class="panel-heading">
              <h2 id="initial-login-title">{t('Initial SSH login')} · {launch.receipt.name}</h2>
              {#if page === 'instances'}
                <button type="button" class="secondary" onclick={launch.dismissReceipt}>{t('Close')}</button>
              {/if}
            </div>
            <div aria-live="polite">
              {#if launch.receipt.status === 'failed'}
                <p class="error">{t('VM creation failed.')}</p>
              {:else if progress}
                <div role="status">
                  <progress aria-label={t('Provisioning')}></progress>
                  <p>{t(progress)}</p>
                  <p class="muted">{t('Creation continues on the server if you leave this page.')}</p>
                </div>
              {:else if launchedVm}
                <InstanceSshCommands instance={launchedVm} method={launch.receipt.method} {t} />
              {/if}
              {#if launch.receipt.password}
                <label>{t('Initial SSH password')}
                  <input readonly autocomplete="off" spellcheck="false" value={launch.receipt.password} />
                </label>
                <p>{t('Save this password before leaving this screen. It will not be shown again.')}</p>
              {/if}
            </div>
          </section>
        {/if}
        {#if page === 'instances'}
          <MetricStrip>
            <div><dt>{t('All instances')}</dt><dd>{standalone.length}</dd></div>
            <div><dt>{t('Ready')}</dt><dd>{readyCount}</dd></div>
            <div><dt>{t('Provisioning')}</dt><dd>{provisioningCount}</dd></div>
          </MetricStrip>
          <section class="panel" aria-label={t('All instances')}>
            <div class="list-toolbar">
              <input class="instance-search" type="search" aria-label={t('Search instances')} placeholder={t('Search by name or address')} bind:value={instanceSearch} />
              <select aria-label={t('Filter by status')} bind:value={instanceStatus}>
                <option value="">{t('All statuses')}</option>
                {#each instanceStatuses as status (status)}<option value={status}>{t(status)}</option>{/each}
              </select>
              <button type="button" class="secondary" onclick={() => refresh(true)} disabled={refreshing}>{t('Refresh')}</button>
            </div>
            <InstanceTable rows={visibleInstances} manage {t} {adminSurface} {showDetails} {askDelete} {retry} {busy} {standalone} bind:instanceSearch bind:instanceStatus />
          </section>
        {/if}
      {:else if page === 'instance-metrics' && computing}
        <PageHeader>
          <div><h1>{t(pageTitles['instance-metrics'])}</h1>
            {#if chosenMetricVM}<p class="muted">{chosenMetricVM.name}</p>{/if}
          </div>
          {#if chosenMetricVM}
            <label>{t('Virtual machine')}
              <select value={chosenMetricVM.id} onchange={e => metricId = e.currentTarget.value}>
                {#each metricVMs as vm (vm.id)}<option value={vm.id}>{vm.name}</option>{/each}
              </select>
            </label>
          {/if}
        </PageHeader>
        {#if chosenMetricVM}
          {#key chosenMetricVM.id}<InstanceMetrics monitorCapabilities={ui?.monitor_capabilities} windows={ui?.history_windows_hours} id={chosenMetricVM.id} {api} {t} standalone />{/key}
        {:else}<p class="empty muted">{t('No instances yet.')}</p>{/if}
      {:else if page === 'instance-detail'}
        <InstanceDetails allowSsh={!projectUser} {api} {t} {ui} {networkInstance} {networkInstanceId} {navigate} {refresh} {openSsh} {askDelete} {busy} />
      {:else if page === 'launch'}
        <LaunchInstance managedOnly={projectUser} {t} {busy} create={launch.create} {vmNameMax} {vmNamePattern} templates={launch.templates} {error} loadTemplates={launch.loadTemplates} launchKeySettings={launch.launchKeySettings} {openLaunchKeys} {domainSettings} selectedTemplate={launch.selectedTemplate} subnets={launch.subnets} bind:subnetId={launch.subnetId} {dnsNamespace} back={() => navigate('instances')} canSubmit={launch.canSubmit} resetRequest={launch.resetRequest} bind:method={launch.method} bind:keyId={launch.keyId} bind:name={launch.name} bind:templateId={launch.templateId} bind:internalOnly={launch.internalOnly} bind:publishHttp={launch.publishHttp} bind:publicHttpPort={launch.publicHttpPort} />
      {:else if page === 'worker-group'}
        <WorkerGroup monitorCapabilities={ui?.monitor_capabilities} {api} {t} historyWindows={ui?.history_windows_hours} maxDesired={ui?.max_desired_workers} />
      {:else if management && ['vks-admin', 'vks-hosts', 'vks-quotas', 'vks-cleanup'].includes(page)}
        <PageHeader><h1>{t('Managed VKS administration')}</h1></PageHeader>
        {#if page === 'vks-admin'}
          <ManagedVksInventory {api} {t} />
        {:else if page === 'vks-hosts'}
          <DedicatedComputeHosts {api} {t} />
        {:else if page === 'vks-quotas'}
          <ClusterQuotas {api} {t} />
        {:else}
          <CleanupReport {api} {t} />
        {/if}
      {:else if page === 'vks-access'}
        <PageHeader><h1>{t(pageTitles[page])}</h1></PageHeader>
        <ManagedClusters {api} {t} {readOnly} />
      {:else if page === 'log-storage-status' && observing}
        <PageHeader><h1>{t(pageTitles[page])}</h1></PageHeader>
        <LogStorageStatus {api} {t} />
        <BackupStatus {api} {t} />
      {:else if page === 'service-observations' && observing}
        <PageHeader><h1>{t(pageTitles[page])}</h1></PageHeader>
        <InstallationObservation {api} {t} />
      {:else if page === 'monitoring' && management}
        <Monitoring {api} {t} />
        {#if ui?.monitor_enabled}
          <ObservationPolicies {api} {jobs} {t} />
        {/if}
      {:else if page === 'templates'}
        <InstanceTemplates {api} {t} {images} limits={ui?.vm_size_limits} />
      {:else if observing && ['installation-topology', 'communication-paths'].includes(page)}
        {#key page}
          {@render deferredView(() => import('./features/monitoring/InstallationOverview.svelte'), {
            api, t, section: page, open: selectWorkspacePage,
            openNode: (id, region) => { observedHost = id; hostRegion = region ?? ''; hostStatus = ''; navigate('fleet-hosts'); }
          })}
        {/key}
      {:else if observing && ['fleet', 'resource-history', 'edge-history', 'metal', 'vks'].includes(page)}
        {#key page}
          {@render deferredView(() => import('./features/monitoring/Infrastructure.svelte'), {
            api, t, section: page, open: selectWorkspacePage
          })}
        {/key}
      {:else if page === 'fleet-diagnostics' && observing}
        <AdminFleet {api} {t} openCluster={(id, region) => { overviewCluster = id; overviewRegion = region; navigate('overview'); }}
          openEvents={(region, id) => { eventRegion = region; selectedEvent = id ? String(id) : ''; navigate('fleet-events'); }}
          openHosts={(region, status = '', id = '') => { observedHost = id; hostRegion = region; hostStatus = status; navigate('fleet-hosts'); }}
          openNetwork={(id, region, status = 'connected') => { networkCluster = id; networkRegion = region; networkHost = ''; networkListStatus = status; navigate('fleet-networks'); }} />
      {:else if (observing && ['fleet-hosts', 'fleet-events'].includes(page)) || (management && page === 'fleet-registration')}
        {#key page + '/' + (page === 'fleet-hosts' ? hostRegion + '/' + observedHost + '/' + hostStatus : page === 'fleet-events' ? eventRegion : registryHost)}
          <FleetRegistry {api} {t} mode={page === 'fleet-registration' ? 'manage' : page === 'fleet-events' ? 'events' : 'hosts'}
            hostId={page === 'fleet-registration' ? registryHost : page === 'fleet-hosts' ? observedHost : ''}
            region={page === 'fleet-hosts' ? hostRegion : page === 'fleet-events' ? eventRegion : ''}
            eventId={page === 'fleet-events' ? selectedEvent : ''}
            statusFilter={page === 'fleet-hosts' ? hostStatus : ''}
            selectHost={(id, status) => { observedHost = id; hostStatus = status; navigate('fleet-hosts'); }}
            openPorts={(id) => { networkHost = id; networkRegion = ''; networkCluster = ''; networkListStatus = ''; navigate('fleet-networks'); }}
            openManagement={management ? (id) => { registryHost = id; navigate('fleet-registration'); } : undefined}
            selectManagedHost={(id) => { registryHost = id; navigate('fleet-registration'); }} />
        {/key}
      {:else if page === 'fleet-networks' && observing}
        {#key [networkCluster, networkRegion, networkHost, networkListStatus].join('/')}
          <NetworkEvidence {api} {t} cluster={networkCluster} region={networkRegion} hostId={networkHost} initialStatus={networkListStatus}
            openHost={(id) => { observedHost = id; hostRegion = networkRegion; hostStatus = ''; navigate('fleet-hosts'); }}
            openManagement={management ? (id) => { managedVpc = id; navigate('network-settings'); } : undefined} />
        {/key}
      {:else if page === 'overview'}
        {#key JSON.stringify([overviewCluster, overviewRegion])}
          {@render deferredView(() => import('./features/vks/ClusterOverview.svelte'), {
            api, t, cluster: overviewCluster, region: overviewRegion,
            openHistory: observing ? () => selectWorkspacePage('vks') : undefined
          })}
        {/key}
      {:else if page === 'jobs'}
        <PageHeader>
          <div><h1>{t(pageTitles.jobs)}</h1><p class="muted">{t("Track instance creation and deletion.")}</p></div>
          <button type="button" class="secondary" onclick={() => refresh(true)} disabled={refreshing}>{t("Refresh")}</button>
        </PageHeader>
        <section class="panel">
          <div class="list-toolbar">
            <label>{t('Search tasks')}<input type="search" bind:value={taskSearch} /></label>
            <label>{t('Status')}<select bind:value={taskStatus}>
              <option value="">{t('All')}</option>
              {#each taskStatuses as status (status)}<option value={status}>{t(status)} · {jobs.filter(job => instanceState(job) === status).length}</option>{/each}
            </select></label>
            <small>{filteredTasks.length} / {jobs.length}</small>
          </div>
          {#if jobs.length && !filteredTasks.length}
            <p class="empty muted">{t('No matching resources')}</p>
          {:else}
            <InstanceTable rows={filteredTasks} manage={false} {t} {adminSurface} {showDetails} {askDelete} {retry} {busy} {standalone} bind:instanceSearch bind:instanceStatus />
          {/if}
        </section>
      {:else if page === 'nodes'}
        <CpuAllocation {t} {api} {ui} {management} bind:error />
      {:else if page === 'connectivity'}
        <ProjectConnectivity {api} {t} />
        {#if computing}<ProjectInternet {api} {t} />{/if}
      {:else if page === 'balancer-traffic' && computing}
        <BalancerTraffic
          settings={hostname => { navigate('load-balancers'); balancers.selectedPool = hostname; }} {t} {api} {ui} pool={balancers.pool} loadBalancers={balancers.loadBalancers} bind:selectedPool={balancers.selectedPool} />
      {:else if page === 'load-balancers'}
        <LoadBalancers {t} {api} {ui} pool={balancers.pool} loadBalancers={balancers.loadBalancers} balancerPrivateHostname={balancers.balancerPrivateHostname} {busy} {domainSettings} editBalancer={balancers.editBalancer} deleteBalancer={balancers.deleteBalancer} refreshLoadBalancers={balancers.refreshLoadBalancers} {balancerGuests} bind:selectedPool={balancers.selectedPool} />
      {:else if page === 'balancer-form' && balancers.balancer}
        <BalancerForm {t} {busy} {domainSettings} closeBalancerForm={balancers.closeBalancerForm} saveBalancer={balancers.saveBalancer} addBalancerTarget={balancers.addBalancerTarget} {balancerGuests} {maxBalancerTargets} bind:balancer={balancers.balancer} />
      {:else if page === 'domains'}
        <PageHeader><div><h1>{t("Domains")}</h1><p class="muted">{t("Default names for new instances.")}</p></div></PageHeader>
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
        <details class="panel setting">
          <summary>{t('DNS region')} · {domainSettings?.default_dns_region || t('Unconfigured')}</summary>
          <form class="create-form domain-form" onsubmit={saveRegion}>
            <label>{t('Default region')}
              <input bind:value={region} placeholder="seoul" spellcheck="false" maxlength="32" required
                pattern={'[a-z0-9](?:(?:[a-z0-9]|-){0,30}[a-z0-9])?'} disabled={busy} />
            </label>
            <p class="muted">{t('Applies to new VMs and VMs without a region.')}</p>
            <button class="primary" type="submit" disabled={busy || region === domainSettings?.default_dns_region}>{t('Save region')}</button>
          </form>
        </details>
        <CloudflareDns {api} {t} defaultRegion={domainSettings?.default_dns_region} changed={async () => { domainSettings = await api('/api/settings/domains'); }} />
      {:else if page === 'network-settings' && management}
        <PageHeader><h1>{t('Network settings')}</h1></PageHeader>
        {#if !managedVpc}<GuestNetwork {api} {t} />{/if}
        {#key managedVpc}<InternalNetwork {api} {t} initialVpc={managedVpc} />{/key}
      {:else if page === 'port-verification' && management}
        <PageHeader><h1>{t('Port verification')}</h1></PageHeader>
        <NetworkEvidence {api} {t} manage />
      {:else if page === 'ssh-keys'}
        <DeviceKeys {api} {t} instances={networkTargets.filter(vm => vm.device_certificate_ssh)} />
      {:else if page === 'patch-notes' && management}
        {@render deferredView(() => import('./features/patch-notes/PatchNotes.svelte'), { api, t })}
      {:else if page === 'account' || page === 'profile'}
        <Account {api} {t} managed={managedAccount} surface={ui.surface} {projectUser} {changePassword} {passwordMax} {passwordMin} {busy} bind:currentPassword bind:newPassword bind:confirmPassword />
        {#if page === 'account' && management && !projectUser && ui.managed_accounts}<ManagedUsers {api} {t} {passwordMin} {passwordMax} />{/if}
      {:else}
        <PageHeader>
          <div><h1>{t("Access rules")}</h1><p class="muted">{t("Connect to VMs through a web hostname or a public TCP endpoint.")}</p></div>
          <button type="button" class="secondary" onclick={openEdge}>{t("Refresh status")}</button>
        </PageHeader>
        {#if edge}
          {#if edge.ssh_ingress && edge.ssh_ports?.length}
            <details class="panel setting">
              <summary>{t('Add route')} · SSH · {edge.ssh_ingress}</summary>
              <form class="create-form launch-form" onsubmit={(event) => { event.preventDefault(); addSshRoute(); }}>
                <div class="form-grid">
                  <label>{t('Target VM')}<select required bind:value={sshVm}>
                    <option value="">{t('Select a VM')}</option>
                    {#each eligibleGuests as guest}<option value={guest.result.id}>{guest.name}</option>{/each}
                  </select></label>
                  <label>TCP<select bind:value={sshPort}>{#each edge.ssh_ports as port}<option value={port}>{port} → 22</option>{/each}</select></label>
                </div>
                {#if sshVm}
                  <p class="muted">{edge.ssh_ingress}:{sshPort} → {eligibleGuests.find(guest => guest.result.id === sshVm)?.name ?? sshVm}:22</p>
                {/if}
                <div><button class="primary" disabled={busy || !sshVm || edge.policy.tcp.some(rule => rule.public === edge.ssh_ingress + ':' + sshPort)}>{t('Add route')}</button></div>
              </form>
            </details>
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
  </Workspace>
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
      <p class="mono">{selectedInstance.private_ip ?? selectedInstance.result?.id}</p>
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
