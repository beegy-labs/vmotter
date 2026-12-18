import { installationTitle } from '../shared/observability/installation-roles.js';

export const pageTitles = {
  'instance-metrics': 'Instance metrics',
  'balancer-traffic': 'Load balancer metrics',
  instances: 'Instances',
  launch: 'Launch instance',
  jobs: 'Instance operations',
  'ssh-keys': 'SSH authentication',
  overview: 'Kubernetes diagnostics',
  fleet: installationTitle,
  metal: 'Physical servers',
  vks: 'VKS operations',
  'fleet-hosts': 'Nodes',
  'fleet-events': 'Host changes',
  'fleet-networks': 'VPCs and network ports',
  'log-storage-status': 'Log storage status',
  'fleet-registration': 'Host registration',
  'network-settings': 'Network settings',
  'port-verification': 'Port verification',
  access: 'Access rules',
  'load-balancers': 'Load balancers',
  nodes: 'vCPU allocation',
  monitoring: 'Log storage & gateways',
  templates: 'Instance templates',
  domains: 'Domains',
  'patch-notes': 'Release notes',
  account: 'Account',
  profile: 'My account',
  'worker-group': 'VKS worker groups',
  'vks-access': 'Project deployment access',
  connectivity: 'Network connectivity'
};

const admin = {
  manage: [
    ['Compute hosts', 'fleet-registration', 'nodes'],
    [pageTitles.templates, 'templates'],
    ['Virtual networks', 'network-settings', 'port-verification'],
    ['Domains and access rules', 'domains', 'access', 'connectivity'],
    ['Log management', 'monitoring'],
    [pageTitles.jobs, 'jobs'],
    [pageTitles['patch-notes'], 'patch-notes'],
    [pageTitles.account, 'account']
  ],
  monitor: [
    [installationTitle, 'fleet'],
    [pageTitles.metal, 'metal', 'fleet-hosts'],
    ['Networking', 'fleet-networks'],
    ['VKS', 'vks'],
    [pageTitles['fleet-events'], 'fleet-events'],
    ['Log storage', 'log-storage-status']
  ]
};

const client = {
  manage: [
    [pageTitles.instances, 'instances'],
    ['VKS', 'worker-group', 'vks-access'],
    [pageTitles['ssh-keys'], 'ssh-keys'],
    [pageTitles['load-balancers'], 'load-balancers'],
    [pageTitles.connectivity, 'connectivity']
  ],
  monitor: [
    [pageTitles.instances, 'instance-metrics'],
    [pageTitles['load-balancers'], 'balancer-traffic']
  ]
};

export const parentPage = {
  launch: 'instances', 'instance-detail': 'instances', 'balancer-form': 'load-balancers',
  overview: 'vks', 'fleet-diagnostics': 'vks'
};

export function workspaceMenus(surface, readOnly, projectUser = false, managedAccount = false) {
  const profile = managedAccount ? [[pageTitles.profile, 'profile']] : [];
  if (projectUser) return {
    manage: [
      ...(readOnly ? [] : client.manage.filter(([, page]) => page !== 'connectivity')
        .map(group => group[1] === 'worker-group' ? [group[0], 'vks-access'] : group)),
      ...profile
    ],
    monitor: client.monitor
  };
  if (readOnly) return { monitor: admin.monitor };
  if (surface === 'admin') return admin;
  if (surface === 'console') return { ...client, manage: [...client.manage, ...profile] };
  return {
    manage: [...client.manage, ...admin.manage.map(group => group.filter(item => item !== 'connectivity'))],
    monitor: [...admin.monitor, ...client.monitor]
  };
}

export function canOpenAdminPage(page, canManage) {
  return admin.monitor.some(([, ...pages]) => pages.includes(parentPage[page] ?? page))
    || (canManage && admin.manage.some(([, ...pages]) => pages.includes(page)));
}

export function consoleArea(page) {
  if (page === 'profile') return 'manage';
  return Object.keys(client).find(mode => client[mode].some(([, ...pages]) => pages.includes(page)));
}

const monitorRoutes = {
  fleet: { view: '' },
  metal: { view: 'metal' },
  vks: { view: 'vks' },
  'log-storage-status': { view: 'log-storage-status' },
  'fleet-diagnostics': { view: 'clusters', aliases: ['summary', 'nodes', 'pods'] },
  overview: { view: 'kubernetes', scope: ['cluster', 'region'] },
  'fleet-hosts': { view: 'hosts', scope: ['region', 'host', 'status'] },
  'fleet-events': { view: 'events', scope: ['region', 'event'] },
  'fleet-networks': { view: 'networks', scope: ['region', 'host', 'cluster', 'status'] },
};

const managementViews = { 'fleet-registration': 'hosts', 'network-settings': 'network' };

export function monitorRoute(params) {
  if (params.get('area') !== 'monitor') return { page: 'fleet' };
  const view = params.get('view');
  const route = Object.entries(monitorRoutes).find(([, route]) => route.view === view || route.aliases?.includes(view));
  if (!route) return { page: 'fleet' };
  const [page, { scope = [] }] = route;
  return { page, ...Object.fromEntries(scope.map(key => [key, params.get(key) ?? ''])) };
}

export function managementPage(view) {
  if (!view) return null;
  return admin.manage.flatMap(([, ...pages]) => pages).find(page => managementView(page) === view) ?? null;
}

export function managementView(page) {
  return managementViews[page] ?? page;
}

export function hasMonitorRoute(page) {
  return Object.hasOwn(monitorRoutes, page);
}

export function writeMonitorRoute(params, page, scope = {}) {
  const route = monitorRoutes[page];
  params.set('area', 'monitor');
  params.delete('view');
  if (route.view) params.set('view', route.view);
  for (const key of route.scope ?? []) {
    if (scope[key]) params.set(key, scope[key]);
    else params.delete(key);
  }
}
