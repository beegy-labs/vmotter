<script>
  import { onMount } from 'svelte';
  import ProjectInternet from '../networking/ProjectInternet.svelte';
  let { api, t, endpoint, projectAccess, vpcAccess = false } = $props();
  let busy = $state(false);
  let error = $state('');
  let access = $state(null);
  let loadError = $state('');
  let denied = $state(false);
  let vpc = $state('');
  const selection = $derived(access?.vpcs.find(item => item.id === vpc));
  onMount(() => {
    if (!vpcAccess) return;
    let active = true;
    let loading = false;
    async function refresh() {
      if (loading || denied) return;
      loading = true;
      try {
        const result = await api('/api/kubernetes/project/vpcs');
        if (!active) return;
        access = result;
        loadError = '';
        if (vpc && !result.vpcs.some(item => item.id === vpc)) vpc = '';
        if (result.vpcs.length === 1) vpc = result.vpcs[0].id;
      } catch (failure) {
        if (!active) return;
        denied = failure.status === 403;
        loadError = denied ? 'You do not have permission to view this resource.' : failure.message;
        if (denied) {
          error = '';
          access = null;
          vpc = '';
        }
      } finally {
        loading = false;
      }
    }
    void refresh();
    const timer = setInterval(refresh, 15000);
    return () => { active = false; clearInterval(timer); };
  });
  async function download(project = false) {
    if (busy || (vpcAccess && (!selection || loadError))) return;
    busy = true;
    error = '';
    try {
      const path = vpcAccess ? `/api/kubernetes/project/vpcs/${encodeURIComponent(vpc)}/kubeconfig`
        : project ? '/api/kubernetes/project/kubeconfig' : '/api/kubernetes/kubeconfig';
      const config = await api(path, {method:'POST', cache:'no-store'});
      downloadJson(config, project || vpcAccess ? 'vmotter-project.kubeconfig' : 'vmotter.kubeconfig');
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }
  function downloadJson(resource, name) {
    const link = document.createElement('a');
    link.href = URL.createObjectURL(new Blob([JSON.stringify(resource, null, 2)], {type:'application/json'}));
    link.download = name;
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 10000);
  }

  function downloadRoute() {
    const { gateway, namespace } = selection;
    downloadJson({
      apiVersion: 'gateway.networking.k8s.io/v1',
      kind: 'HTTPRoute',
      metadata: { namespace, name: 'web' },
      spec: {
        hostnames: [new URL(gateway.url).hostname],
        parentRefs: [{ namespace: gateway.namespace, name: gateway.name, sectionName: gateway.listener }],
        rules: [{ backendRefs: [{ name: 'web', port: 80 }] }],
      },
    }, 'vmotter-httproute.json');
  }
</script>
<section class="panel">
  <div class="panel-heading"><h2>kubectl</h2></div>
  <div class="create-form launch-form">
    {#if vpcAccess}
      {#if loadError}
        <p class="error" role="alert">{t(loadError)}</p>
      {:else if !access}
        <p role="status">{t('Loading…')}</p>
      {/if}
      {#if access?.vpcs.length}
        <div>{t('Endpoint')} <code>https://{access.endpoint}</code></div>
        <label>{t('VPC')}
          <select bind:value={vpc} disabled={busy} onchange={() => (error = '')}>
            <option value="">{t('Select')}</option>
            {#each access.vpcs as item (item.id)}<option value={item.id}>{item.name}</option>{/each}
          </select>
        </label>
        {#if selection}<div>{t('Namespace')} <code>{selection.namespace}</code></div>{/if}
        {#if selection?.gateway}
          <div>{t('Assigned public URL')}
            {#if selection.gateway.edge_ready && selection.gateway.dns_published !== false}
              <a href={selection.gateway.url} target="_blank" rel="noopener noreferrer">{selection.gateway.url}</a>
            {:else}
              <code>{selection.gateway.url}</code>
            {/if}
          </div>
          <span class="muted">{t(selection.gateway.edge_ready ? 'Route active on Edge' : 'Waiting for an active Edge route')}</span>
          {#if selection.gateway.dns_published != null}
            <span class="muted">{t(selection.gateway.dns_published ? 'DNS published' : 'Pending DNS sync')}</span>
          {/if}
          <p class="muted">{t('Apply an HTTPRoute to a Service in this namespace to publish the URL.')}</p>
          <div><button onclick={downloadRoute}>{t('Download HTTPRoute example')}</button></div>
        {/if}
        <p>{t('This credential grants deployment access in the project namespace for 15 minutes.')}</p>
        <div><button class="primary" disabled={busy || !selection || !!loadError} onclick={() => download(true)}>{t('Download project kubeconfig')}</button></div>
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
{#if selection?.pod_internet}
  {#key selection.id}
    <ProjectInternet {api} {t} vpc={selection.id} />
  {/key}
{/if}
<style>code { background: var(--canvas); padding: .7rem; border-radius: .45rem; overflow-wrap: anywhere; }</style>
