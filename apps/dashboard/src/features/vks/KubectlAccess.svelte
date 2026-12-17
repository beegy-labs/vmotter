<script>
  import { onMount } from 'svelte';
  let { api, t, endpoint, projectAccess, vpcAccess = false } = $props();
  let busy = $state(false);
  let error = $state('');
  let access = $state(null);
  let vpc = $state('');
  const selection = $derived(access?.vpcs.find(item => item.id === vpc));
  onMount(() => {
    if (!vpcAccess) return;
    void api('/api/kubernetes/project/vpcs').then(result => {
      access = result;
      if (result.vpcs.length === 1) vpc = result.vpcs[0].id;
    }).catch(failure => { error = failure.message; });
  });
  async function download(project = false) {
    busy = true;
    error = '';
    try {
      const path = vpcAccess ? `/api/kubernetes/project/vpcs/${encodeURIComponent(vpc)}/kubeconfig`
        : project ? '/api/kubernetes/project/kubeconfig' : '/api/kubernetes/kubeconfig';
      const config = await api(path, {method:'POST', cache:'no-store'});
      const link = document.createElement('a');
      link.href = URL.createObjectURL(new Blob([JSON.stringify(config, null, 2)], {type:'application/json'}));
      link.download = project || vpcAccess ? 'vmotter-project.kubeconfig' : 'vmotter.kubeconfig';
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 10000);
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }
</script>
<section class="panel">
  <div class="panel-heading"><h2>kubectl</h2></div>
  <div class="create-form launch-form">
    {#if vpcAccess}
      {#if access?.vpcs.length}
        <div>{t('Endpoint')} <code>https://{access.endpoint}</code></div>
        <label>{t('VPC')}
          <select bind:value={vpc} disabled={busy} onchange={() => (error = '')}>
            <option value="">{t('Select')}</option>
            {#each access.vpcs as item (item.id)}<option value={item.id}>{item.name}</option>{/each}
          </select>
        </label>
        {#if selection}<div>{t('Namespace')} <code>{selection.namespace}</code></div>{/if}
        <p>{t('This credential grants deployment access in the project namespace for 15 minutes.')}</p>
        <div><button class="primary" disabled={busy || !selection} onclick={() => download(true)}>{t('Download project kubeconfig')}</button></div>
        <code>kubectl --kubeconfig ./vmotter-project.kubeconfig get deployments</code>
      {:else if access}
        <p class="muted">{t('No VPC is configured for VKS access.')}</p>
      {/if}
    {:else}
    {#if endpoint}<div>{t('Endpoint')} <code>https://{endpoint}</code></div>{/if}
    <p>{t('Read-only cluster access for one hour. Keep the downloaded file private.')}</p>
    <div><button class="primary" disabled={busy || !endpoint} onclick={() => download()}>{t('Download kubeconfig')}</button></div>
    <code>kubectl --kubeconfig ./vmotter.kubeconfig get nodes</code>
    <code>kubectl --kubeconfig ./vmotter.kubeconfig get pods -A</code>
    {#if projectAccess}
      <h3>{t('Project deployment access')}</h3>
      <p>{t('This credential grants deployment access in the project namespace for 15 minutes.')}</p>
      <div><button class="primary" disabled={busy || !endpoint} onclick={() => download(true)}>{t('Download project kubeconfig')}</button></div>
      <code>kubectl --kubeconfig ./vmotter-project.kubeconfig get deployments</code>
    {/if}
    {/if}
    {#if error}<p class="error" role="alert">{t(error)}</p>{/if}

  </div>
</section>
<style>code { background: var(--canvas); padding: .7rem; border-radius: .45rem; overflow-wrap: anywhere; }</style>
