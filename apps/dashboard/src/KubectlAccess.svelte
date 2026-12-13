<script>
  let { api, t, endpoint, projectAccess } = $props();
  let busy = $state(false);
  let error = $state('');
  async function download(project = false) {
    busy = true;
    error = '';
    try {
      const config = await api(project ? '/api/kubernetes/project/kubeconfig' : '/api/kubernetes/kubeconfig', {method:'POST', cache:'no-store'});
      const link = document.createElement('a');
      link.href = URL.createObjectURL(new Blob([JSON.stringify(config, null, 2)], {type:'application/json'}));
      link.download = project ? 'vmotter-project.kubeconfig' : 'vmotter.kubeconfig';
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
    {#if error}<p class="error" role="alert">{t(error)}</p>{/if}

  </div>
</section>
<style>code { background: var(--canvas); padding: .7rem; border-radius: .45rem; overflow-wrap: anywhere; }</style>
