import { installationTitle } from '../shared/observability/installation-roles.js';

const admin = {
  manage: [
    ['Node settings', 'fleet-registration', 'nodes'],
    ['VM templates', 'templates'],
    ['VPC · DHCP', 'network-settings', 'port-verification'],
    ['DNS · Edge', 'domains', 'access', 'connectivity'],
    ['Log policy', 'monitoring'],
    ['Tasks', 'jobs'],
    ['Patch notes', 'patch-notes'],
    ['Account', 'account']
  ],
  monitor: [
    [installationTitle, 'fleet'],
    ['Physical servers', 'metal', 'fleet-hosts'],
    ['Networking', 'fleet-networks'],
    ['VKS', 'vks'],
    ['Events', 'fleet-events'],
    ['Log storage status', 'log-storage-status']
  ]
};

const client = {
  manage: [
    ['Instances', 'instances'],
    ['VKS', 'worker-group', 'vks-access'],
    ['SSH access', 'ssh-keys'],
    ['Load balancers', 'load-balancers'],
    ['Connectivity', 'connectivity']
  ],
  monitor: [
    ['Instance metrics', 'instance-metrics'],
    ['Load balancer traffic', 'balancer-traffic']
  ]
};

export const parentPage = {
  launch: 'instances', 'instance-detail': 'instances', 'balancer-form': 'load-balancers',
  overview: 'vks', 'fleet-diagnostics': 'vks'
};

export function workspaceMenus(surface, readOnly, projectUser = false) {
  if (projectUser) return {
    manage: [['Instances', 'instances'], ['VKS', 'vks-access'], ['SSH access', 'ssh-keys'], ['Load balancers', 'load-balancers']],
    monitor: [['Instance metrics', 'instance-metrics'], ['Load balancer traffic', 'balancer-traffic']]
  };
  if (readOnly) return { monitor: admin.monitor };
  if (surface === 'admin') return admin;
  if (surface === 'console') return client;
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
  return Object.keys(client).find(mode => client[mode].some(([, ...pages]) => pages.includes(page)));
}

const monitorRoutes = {
  fleet: { view: '' },
  metal: { view: 'metal' },
  vks: { view: 'vks' },
  'log-storage-status': { view: 'log-storage-status' },
  'fleet-diagnostics': { view: '', aliases: ['clusters', 'nodes', 'pods'] },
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
