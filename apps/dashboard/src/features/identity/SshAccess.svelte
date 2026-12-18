<script>
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  import { pageTitles } from '../../app/admin-navigation.js';
  import DeviceKeys from './DeviceKeys.svelte';
  let { api, t, instances, managedOnly = false, id = $bindable('') } = $props();
  let guests = $derived(instances.filter(vm => vm.managed_ssh && vm.private_ip && !vm.deletion_state));
  let guest = $derived(guests.find(vm => vm.id === id));
  let mode = $state('key');
  let credential = $state(null);
  let busy = $state(false);
  let error = $state('');
  let saved = $state(false);
  function reset() {
    credential = null;
    error = '';
    saved = false;
  }
  async function save(event) {
    event.preventDefault();
    if (busy || !guest) return;
    busy = true;
    reset();
    try {
      const path = `/api/instances/${id}/ssh`;
      if (mode === 'one-time') {
        credential = await api(`${path}/one-time-password`, { method: 'POST', cache: 'no-store' });
      } else {
        await api(`${path}/authentication`, {
          method: 'PUT', headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ method: 'key' })
        });
        saved = true;
      }
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }
</script>
<PageHeader><h1>{t(pageTitles['ssh-keys'])}</h1></PageHeader>
{#if !managedOnly}
<section class="panel">
  <div class="panel-heading"><h2>{t(mode === 'key' ? 'SSH keys' : 'One-time password')}</h2></div>
  <form class="create-form launch-form" onsubmit={save}>
    <label>{t('Target VM')}
      <select required bind:value={id} onchange={reset} disabled={busy}>
        <option value="">{t('Select a VM')}</option>
        {#each guests as vm}<option value={vm.id}>{vm.name} · {vm.private_ip}</option>{/each}
      </select>
    </label>
    <div class="template-options">
      {#each ['key', 'one-time'] as method}
        <label class="template-option">
          <input type="radio" value={method} bind:group={mode} onchange={reset} disabled={busy} />
          {t(method === 'key' ? 'SSH keys' : 'One-time password')}
        </label>
      {/each}
    </div>
    {#if mode === 'one-time'}
      <p class="muted">{t('VMOtter creates a separate SSH user. You must change its password on the first login.')}</p>
    {:else}
      <p class="muted">{t('Use registered keys for ubuntu and disable password access managed by VMOtter.')}</p>
      {#if guest}<code>ssh ubuntu@{guest.private_ip}</code>{/if}
    {/if}
    {#if error}<p class="error" role="alert">{t(error)}</p>{/if}
    {#if saved}<p class="notice" role="status">{t('SSH authentication updated.')}</p>{/if}
    <div><button class="primary" disabled={busy || !guest}>{t(mode === 'key' ? 'Apply to VM' : 'Generate one-time password')}</button></div>
    {#if credential}
      <div class="credential">
        <p>{t('This password is shown only here. Reissuing it replaces the previous password.')}</p>
        <code>ssh -t {credential.username}@{credential.host}</code>
        <label>{t('One-time password')}
          <input readonly value={credential.password} autocomplete="off" spellcheck="false" />
        </label>
        <button type="button" class="secondary" onclick={() => (credential = null)}>{t('Hide password')}</button>
      </div>
    {/if}
  </form>
</section>
{/if}
{#if managedOnly || mode === 'key'}
  <DeviceKeys {api} {t} embedded instances={instances.filter(vm => vm.device_certificate_ssh)} />
{/if}
<style>
  .panel { max-width: 52rem; }
  .credential { display: grid; gap: .65rem; padding: 1rem; border: 1px solid var(--line); border-radius: .45rem; }
  .credential button { justify-self: start; }
  .credential input, code { font-family: ui-monospace, monospace; }
</style>
