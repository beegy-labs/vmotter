import test from 'node:test';
import assert from 'node:assert/strict';
import { canOpenAdminPage, consoleArea, managementPage, parentPage, workspaceMenus } from './admin-navigation.js';

const pages = groups => groups.flatMap(([, ...items]) => items);

test('each workspace has one destination per page and mode', () => {
  for (const surface of ['admin', 'console', 'combined']) {
    const menu = workspaceMenus(surface, false);
    assert.deepEqual(Object.keys(menu), ['manage', 'monitor']);
    const destinations = pages([...menu.manage, ...menu.monitor]);
    assert.equal(new Set(destinations).size, destinations.length);
  }
});

test('admin viewers cannot navigate to management pages', () => {
  const full = workspaceMenus('admin', false);
  assert.deepEqual(workspaceMenus('admin', true), { monitor: full.monitor });
  for (const page of pages(full.manage)) {
    assert.equal(canOpenAdminPage(page, false), false);
    assert.equal(canOpenAdminPage(page, true), true);
  }
  for (const page of pages(full.monitor)) assert.equal(canOpenAdminPage(page, false), true);
});

test('console monitoring and management resolve independently of admin URLs', () => {
  for (const [mode, groups] of Object.entries(workspaceMenus('console', false))) {
    for (const page of pages(groups)) {
      assert.equal(consoleArea(page), mode);
      if (page !== 'connectivity') assert.equal(canOpenAdminPage(page, true), false);
    }
  }
  for (const page of ['fleet', 'account', 'network-settings', 'nodes', 'unknown', null]) {
    assert.equal(consoleArea(page), undefined);
  }
  assert.equal(consoleArea(parentPage['instance-detail']), 'manage');
  assert.equal(consoleArea(parentPage['balancer-form']), 'manage');
});

test('scoped admin routes restore the filters encoded by navigation', async () => {
  const { writeMonitorRoute, monitorRoute, managementPage, managementView } = await import('./admin-navigation.js');
  const filters = { cluster: 'production', region: 'seoul', host: 'node-1', status: 'stale' };
  const params = new URLSearchParams();
  writeMonitorRoute(params, 'fleet-networks', filters);
  assert.deepEqual(monitorRoute(params), { page: 'fleet-networks', ...filters });
  assert.equal(monitorRoute(new URLSearchParams('area=monitor&view=pods')).page, 'fleet-diagnostics');
  assert.equal(managementPage(managementView('network-settings')), 'network-settings');
  assert.equal(managementPage('vks'), null);
  assert.equal(monitorRoute(new URLSearchParams('area=monitor&tab=ingress')).page, 'communication-paths');
  assert.equal(monitorRoute(new URLSearchParams('area=monitor&site=unassigned')).page, 'installation-topology');
  for (const page of ['resource-history', 'installation-topology', 'edge-history', 'communication-paths', 'service-observations']) {
    writeMonitorRoute(params, page);
    assert.equal(monitorRoute(params).page, page);
    assert.equal(canOpenAdminPage(page, false), true);
  }
});

test('project account navigation exposes scoped VM, VKS, SSH and load balancer pages', () => {
  const menu = workspaceMenus('console', false, true);
  assert.deepEqual(menu.manage.map(group => group[1]), ['instances', 'vks-access', 'ssh-keys', 'load-balancers']);
  assert.deepEqual(menu.monitor.map(group => group[1]), ['instance-metrics', 'balancer-traffic']);
  const viewer = workspaceMenus('console', true, true, true);
  assert.deepEqual(viewer.manage.map(group => group[1]), ['vks-access', 'profile']);
  assert.equal(consoleArea('vks-access'), 'manage');
});

test('resource labels can repeat across modes without sharing routes', () => {
  const admin = workspaceMenus('admin', false);
  const client = workspaceMenus('console', false);
  assert.equal(admin.manage.length + admin.monitor.length, 15);
  assert.deepEqual(admin.manage.find(([, destination]) => destination === 'vks-admin'), ['Managed VKS administration', 'vks-admin', 'vks-hosts', 'vks-quotas', 'vks-cleanup']);
  assert.deepEqual(client.manage.find(([label]) => label === 'VKS'), ['VKS', 'vks-access']);
  assert.equal(consoleArea('worker-group'), undefined);
  assert.equal(managementPage('worker-group'), 'vks-admin');
  assert.equal(client.manage.length + client.monitor.length, 7);
  assert.deepEqual(client.monitor.map(([label]) => label), ['Instances', 'Load balancers']);
  assert.equal(consoleArea('connectivity'), 'manage');
  assert.equal(consoleArea('balancer-traffic'), 'monitor');
});
