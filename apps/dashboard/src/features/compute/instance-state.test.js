import test from 'node:test';
import assert from 'node:assert/strict';
import { instanceState, launchProgress } from './instance-state.js';

test('a successful install waits for the address, Edge and DNS', () => {
  const vm = { status: 'succeeded', can_edit_dns: true, ssh_tls_state: 'waiting_for_address' };
  assert.equal(launchProgress(vm), 'Waiting for DHCP');
  vm.private_ip = '192.0.2.1';
  for (const state of ['unconfirmed', 'waiting_for_application']) {
    vm.ssh_tls_state = state;
    assert.equal(launchProgress(vm), 'Waiting for Edge application');
    assert.equal(instanceState(vm), 'Provisioning');
  }
  vm.ssh_tls_state = 'applied';
  assert.equal(launchProgress(vm), 'Waiting for public DNS');
  for (const dns of ['public_dns_linked', 'public_dns_wildcard']) {
    const ready = { ...vm, [dns]: true };
    assert.equal(launchProgress(ready), null);
    assert.equal(instanceState(ready), 'Ready');
  }
});

test('private instances do not wait for public access and terminal errors stop progress', () => {
  const vm = { status: 'succeeded' };
  assert.equal(instanceState(vm), 'Ready');
  for (const ssh_tls_state of ['failed', 'not_configured']) {
    const error = { ...vm, ssh_tls_state };
    assert.equal(launchProgress(error), null);
    assert.notEqual(instanceState(error), 'Ready');
  }
  assert.equal(instanceState({ ...vm, deletion_state: 'pending', ssh_tls_state: 'unconfirmed' }), 'Deleting');
  assert.equal(instanceState({ status: 'failed' }), 'Failed');
});
