<script>
  import DeviceKeys from './DeviceKeys.svelte';
  let { api, t, instances } = $props();
  let guests = $derived(instances.filter(vm => vm.managed_ssh && vm.private_ip && !vm.deletion_state));
  let id = $state('');
  let mode = $state('key');
  let password = $state('');
  let repeat = $state('');
  let busy = $state(false);
  let error = $state('');
  let saved = $state(false);
  function reset() {
    password = repeat = error = '';
    saved = false;
  }
  async function save(event) {
    event.preventDefault();
    if (busy || !id) return;
    busy = true;
    saved = false;
    error = '';
    try {
      await api('/api/instances/' + id + '/ssh/authentication', {
        method: 'PUT', headers: {'Content-Type':'application/json'},
        body: JSON.stringify({method: mode, password: mode === 'password' ? password : undefined})
      });
      reset();
      saved = true;
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }
</script>
<header class="page-title"><h1>{t('SSH access')}</h1></header>
<section class="panel">
  <div class="panel-heading"><h2>{t('SSH authentication')}</h2></div>
  <form class="create-form launch-form" onsubmit={save}>
    <label>{t('Target VM')}
      <select required bind:value={id} onchange={reset} disabled={busy}>
        <option value="">{t('Select a VM')}</option>
        {#each guests as vm}<option value={vm.id}>{vm.name} · {vm.private_ip}</option>{/each}
      </select>
    </label>
    <div class="template-options">
      {#each ['key','password'] as method}
        <label class="template-option">
          <input type="radio" value={method} bind:group={mode} onchange={reset} disabled={busy} />
          {t(method === 'key' ? 'SSH keys' : 'Password')}
        </label>
      {/each}
    </div>
    {#if mode === 'password'}
      <p class="muted">{t('Password login replaces device keys for ubuntu on this VM. Browser SSH stays available.')}</p>
      <label>{t('New password')}<input type="password" bind:value={password} oninput={() => saved = false} minlength="12" maxlength="128" autocomplete="new-password" required disabled={busy} /></label>
      <label>{t('Confirm new password')}<input type="password" bind:value={repeat} minlength="12" maxlength="128" autocomplete="new-password" required disabled={busy} /></label>
      <small>{t('Use 12–128 characters without colons or control characters.')}</small>
      {#if repeat && repeat !== password}<p role="alert">{t('New passwords do not match.')}</p>{/if}
    {:else}
      <p class="muted">{t('Use registered device keys and turn off SSH password login for this VM.')}</p>
    {/if}
    {#if error}<p class="error" role="alert">{t(error)}</p>{/if}
    {#if saved}<p class="notice" role="status">{t('SSH authentication updated.')}</p>{/if}
    <div><button class="primary" disabled={busy || !guests.some(vm => vm.id === id) || (mode === 'password' && (password.length < 12 || repeat !== password))}>{t('Apply to VM')}</button></div>
  </form>
</section>
{#if mode === 'key'}<DeviceKeys {api} {t} embedded />{/if}
<style>.panel { max-width: 52rem; }</style>
