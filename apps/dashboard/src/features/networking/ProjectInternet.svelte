<script>
  import { onMount } from 'svelte';

  let { api, t, vpc = null } = $props();
  let current = $state(null);
  let selected = $state('shared');
  let enabled = $state(true);
  let pending = $state(true);
  let error = $state('');
  let saved = $state(false);
  const path = $derived(vpc ? `/api/kubernetes/project/vpcs/${encodeURIComponent(vpc)}/internet` : '/api/kubernetes/project/internet');

  async function load() {
    pending = true;
    error = '';
    saved = false;
    try {
      ({ mode: current } = await api(path, { cache: 'no-store' }));
      selected = current;
    } catch (failure) {
      if (failure.status === 404) enabled = false;
      else error = failure.message;
    } finally {
      pending = false;
    }
  }

  async function save(event) {
    event.preventDefault();
    pending = true;
    error = '';
    saved = false;
    try {
      ({ mode: current } = await api(path, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ mode: selected }),
      }));
      selected = current;
      saved = true;
    } catch (failure) {
      error = failure.message;
    } finally {
      pending = false;
    }
  }

  onMount(() => { void load(); });
</script>

{#if enabled && (!pending || current)}
  <section class="panel" aria-label={t('Pod internet')}>
    <div class="panel-heading">
      <h2>{t('Pod internet')}</h2>
      <button type="button" class="secondary" onclick={load} disabled={pending}>{t('Refresh')}</button>
    </div>
    <form class="create-form domain-form" onsubmit={save}>
      {#if current}
        <label>{t('Internet connection')}
          <select bind:value={selected} disabled={pending} onchange={() => (saved = false)}>
            <option value="shared">{t('Shared internet')}</option>
            <option value="internal">{t('Internal only')}</option>
          </select>
        </label>
        <p class="muted">{t(vpc ? 'Applies to Pods in this VPC namespace.' : 'Applies to Pods in this namespace. Internal DNS, local traffic, and public Gateway access stay available.')}</p>
        <button class="primary" type="submit" disabled={pending || selected === current}>{t('Save')}</button>
      {/if}
      {#if error}<p class="error" role="alert">{t(error)}</p>{/if}
      {#if saved}<p class="notice" role="status">{t('Pod internet policy saved.')}</p>{/if}
    </form>
  </section>
{/if}
