<script>
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  let { allowSsh = true, api, t, ui, networkInstance, networkInstanceId, navigate, refresh, openSsh, askDelete, busy, sshAccessInstanceId = $bindable() } = $props();
  import InstanceInternet from './InstanceInternet.svelte';
  import InstanceMetrics from '../../shared/observability/InstanceMetrics.svelte';
  import { instanceState } from './instance-state.js';
  import { routeStates } from '../../shared/observability/route-state.js';
  let changingSsh = $state(false);
  let sshError = $state('');

  async function changeSshTls() {
    changingSsh = true;
    sshError = '';
    try {
      await api(`/api/instances/${encodeURIComponent(networkInstance.id)}/ssh-over-tls`, {
        method: 'PUT', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ enabled: !networkInstance.ssh_tls_enabled })
      });
      await refresh();
    } catch (failure) {
      sshError = failure.message;
    } finally {
      changingSsh = false;
    }
  }
</script>

<PageHeader>
  <h1>{networkInstance?.name ?? t('Instance unavailable')}</h1>
  <button class="secondary" onclick={() => navigate('instances', refresh)}>{t('Back to instances')}</button>
</PageHeader>
{#if networkInstance}
  <section class="panel instance-detail">
    <div class="panel-heading">
      <h2>{t('Instance details')}</h2>
      <div class="action-list">
        {#if allowSsh && networkInstance.managed_ssh && !networkInstance.deletion_state}
          <button class="primary" disabled={!networkInstance.private_ip} onclick={() => openSsh(networkInstance)}>{t('Open browser SSH')}</button>
          <button class="secondary" disabled={!networkInstance.private_ip} onclick={() => {
            sshAccessInstanceId = networkInstance.id;
            navigate('ssh-keys', refresh);
          }}>{t('SSH authentication')}</button>
        {/if}
        {#if networkInstance.result?.id && (!networkInstance.deletion_state || networkInstance.deletion_state === 'failed')}
          <button class="secondary danger-text" disabled={busy} onclick={() => askDelete(networkInstance)}>{t('Delete')}</button>
        {/if}
      </div>
    </div>
    <dl class="detail-list vm-properties">
      <div><dt>{t('Status')}</dt><dd>{t(instanceState(networkInstance))}</dd></div>
      <div><dt>{t('Placement')}</dt><dd>{networkInstance.host}</dd></div>
      <div><dt>{t('Image')}</dt><dd>{networkInstance.image}</dd></div>
      <div><dt>{t('Size')}</dt><dd>{networkInstance.vcpus} vCPU · {networkInstance.memory_mib / 1024} GiB</dd></div>
      <div><dt>{t('Storage')}</dt><dd>{t('Root disk')} {networkInstance.root_disk_gib} GiB · {t('Data disk')} {networkInstance.data_disk_gib} GiB</dd></div>
      <div><dt>{t('Private IP')}</dt><dd class="mono">{networkInstance.private_ip ?? (networkInstance.can_edit_dns ? t('Waiting for DHCP') : '—')}</dd></div>
      {#if networkInstance.dns_name}<div><dt>{t('Private hostname')}</dt><dd class="mono">{networkInstance.dns_name}</dd></div>{/if}
      {#if networkInstance.public_dns_name}
        <div><dt>{t('Public hostname')}</dt><dd class="mono">{networkInstance.public_dns_name}</dd>
          <small>{t(networkInstance.public_http_port && networkInstance.public_hostname === networkInstance.public_dns_name ? 'Public HTTPS' : networkInstance.public_dns_linked ? 'DNS published' : networkInstance.public_dns_wildcard ? 'Regional wildcard' : 'Reserved')}</small>
        </div>
      {/if}
      {#if networkInstance.public_http_port && networkInstance.public_hostname && networkInstance.public_hostname !== networkInstance.public_dns_name}
        <div><dt>{t('Existing HTTPS endpoint')}</dt><dd class="mono">{networkInstance.public_hostname}</dd></div>
      {/if}
      {#if networkInstance.result?.id && !networkInstance.internal_only}
        <div><dt>{t('Direct SSH forwarding')}</dt>
          {#each networkInstance.direct_ssh ?? [] as path}
            <dd>TCP {path.port} · {t(routeStates[path.state] ?? routeStates.unconfirmed)}</dd>
          {:else}
            <dd>{t(networkInstance.direct_ssh ? 'No forwarding rule' : routeStates.unconfirmed)}</dd>
          {/each}
          {#if networkInstance.direct_ssh?.length}<small>{t('External connection not tested')}</small>{/if}
        </div>
      {/if}
      {#if networkInstance.result?.id}<div><dt>{t('Instance ID')}</dt><dd class="mono">{networkInstance.result.id}</dd></div>{/if}
    </dl>
    {#if (allowSsh || networkInstance.device_certificate_ssh) && (networkInstance.ssh_tls_port || networkInstance.ssh_tls_enabled)}
      <div class="panel-body">
        <div class="inline-form">
          <strong>{t('Public SSH over TLS')}</strong>
          <button class="secondary" type="button" disabled={changingSsh || busy} onclick={changeSshTls}>
            {t(networkInstance.ssh_tls_enabled ? 'Disable public SSH' : 'Enable public SSH')}
          </button>
        </div>
        {#if sshError}<p class="error" role="alert">{t(sshError)}</p>{/if}
        {#if networkInstance.ssh_tls_enabled && networkInstance.ssh_tls_hostname}
          <p class="muted">{networkInstance.ssh_tls_hostname}</p>
          <button class="secondary" type="button" onclick={() => navigate('ssh-keys', refresh)}>{t('Issue SSH certificate')}</button>
        {:else if networkInstance.ssh_tls_enabled && networkInstance.ssh_tls_port && networkInstance.public_hostname}
          <p class="muted">{t('Add this entry to your OpenSSH configuration.')}</p>
          <pre class="ssh-command">{`Host ${networkInstance.public_hostname}\n  User ubuntu\n  ProxyCommand openssl s_client -quiet -verify_return_error -verify_hostname %h -servername %h -connect %h:${networkInstance.ssh_tls_port}`}</pre>
          <code>ssh ubuntu@{networkInstance.public_hostname}</code>
        {/if}
      </div>
    {/if}
    {#if networkInstance.result?.id && !networkInstance.deletion_state}
      {#key networkInstanceId}
        {#if allowSsh}<InstanceInternet instance={networkInstance} {api} {t} />{/if}
        <InstanceMetrics monitorCapabilities={ui?.monitor_capabilities} windows={ui?.history_windows_hours} id={networkInstanceId} {api} {t} />
      {/key}
    {/if}
  </section>
{/if}

<style>
  .ssh-command {
    padding: 0.75rem;
    max-width: 100%;
    overflow-x: auto;
    white-space: pre;
  }
</style>
