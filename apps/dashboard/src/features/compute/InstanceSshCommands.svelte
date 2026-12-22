<script>
  import { routeStates } from '../../shared/observability/route-state.js';
  let { instance, method, t } = $props();
  let copied = $state('');
  let copyError = $state('');

  const prefix = $derived(method === 'key' ? 'ssh -i /path/to/key' : 'ssh');
  const directPublic = $derived(instance.public_dns_linked && instance.public_dns_name
    && instance.direct_ssh?.some(route => route.port === 22 && route.state === 'applied'));
  let protocol = $state('ssh');
  const tlsApplied = $derived(instance.ssh_tls_state === 'applied');
  const sharedReady = $derived(tlsApplied && (instance.public_dns_linked || instance.public_dns_wildcard)
    && (instance.ssh_tls_port || instance.ssh_version_addendum)
    && instance.public_hostname && !instance.ssh_tls_hostname);
  const publicCertificate = $derived(instance.ssh_tls_enabled && instance.ssh_tls_hostname);
  const publicHost = $derived(directPublic ? instance.public_dns_name
    : sharedReady ? instance.public_hostname
    : publicCertificate || instance.public_dns_name || instance.public_hostname);
  const publicStatus = $derived(publicCertificate && tlsApplied ? 'Public SSH requires an SSH certificate.'
    : instance.ssh_tls_state === 'not_configured' ? 'Public SSH listener is not configured on the Edge.'
    : tlsApplied ? 'Waiting for public DNS'
    : routeStates[instance.ssh_tls_state] ?? 'No public SSH route is configured for this hostname.');
  const privateCommand = $derived(instance.dns_name ? `${prefix} ubuntu@${instance.dns_name}` : '');
  const versionRoute = $derived(sharedReady && instance.ssh_version_addendum && !directPublic);
  const publicTls = $derived(sharedReady && !instance.ssh_version_addendum);
  const versionCommand = $derived.by(() => {
    const key = method === 'key' ? ' -i /path/to/key' : '';
    const options = key + ' -o VersionAddendum=%h';
    const target = 'ubuntu@' + publicHost;
    if (protocol === 'upload') return `scp${options} ./file.txt ${target}:~/`;
    if (protocol === 'download') return `scp${options} ${target}:~/file.txt ./`;
    return `${protocol}${options} ${target}`;
  });
  const publicCommand = $derived(directPublic ? `${prefix} ubuntu@${publicHost}`
    : versionRoute ? versionCommand
    : publicTls ? `${prefix} -o 'ProxyCommand=openssl s_client -quiet -verify_return_error -verify_hostname %h -servername %h -connect %h:${instance.ssh_tls_port}' ubuntu@${publicHost}` : '');

  async function copy(side, value) {
    copied = copyError = '';
    try {
      await navigator.clipboard.writeText(value);
      copied = side;
    } catch {
      copyError = side;
    }
  }
</script>

<div class="ssh-paths">
  <div class="ssh-card">
    <div class="ssh-card-heading">
      <h3>{t('Private SSH')}</h3>
      {#if privateCommand}
        <button class="quiet" type="button" onclick={() => copy('private', privateCommand)}>
          {t(copied === 'private' ? 'Copied' : 'Copy command')}
        </button>
      {/if}
    </div>
    {#if privateCommand}
      <code>{privateCommand}</code>
      <p class="muted">{t(instance.private_ip ? 'Run this from a network that uses the private DNS resolver and can reach the VM.' : 'Waiting for DHCP')}</p>
    {:else}
      <p class="muted">{t('No private SSH hostname is available.')}</p>
    {/if}
    {#if copyError === 'private'}<p class="muted" role="status">{t('Select and copy the text manually.')}</p>{/if}
  </div>

  <div class="ssh-card">
    <div class="ssh-card-heading">
      <h3>{t(publicTls && !directPublic ? 'Public SSH over TLS' : 'Public SSH')}</h3>
      {#if publicHost}
        <button class="quiet" type="button" onclick={() => copy('public', publicCommand || publicHost)}>
          {t(copied === 'public' ? 'Copied' : publicCommand ? 'Copy command' : 'Copy hostname')}
        </button>
      {/if}
    </div>
    {#if versionRoute}
      <select bind:value={protocol} aria-label={t('Connection command')} onchange={() => copied = copyError = ''}>
        <option value="ssh">SSH</option>
        <option value="upload">{t('SCP upload')}</option>
        <option value="download">{t('SCP download')}</option>
        <option value="sftp">SFTP</option>
      </select>
      <p class="muted">{t('Requires OpenSSH 10.0 or later on your computer.')}</p>
    {/if}
    {#if publicHost}
      <code>{publicCommand || publicHost}</code>
      {#if !publicCommand}
        <p class="muted">{t(publicStatus)}</p>
      {/if}
    {:else}
      <p class="muted">{t('No public hostname is assigned.')}</p>
    {/if}
    {#if copyError === 'public'}<p class="muted" role="status">{t('Select and copy the text manually.')}</p>{/if}
  </div>
</div>

<style>
  .ssh-paths {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 23rem), 1fr));
    gap: .8rem;
  }
  .ssh-card {
    display: grid;
    align-content: start;
    gap: .6rem;
    min-width: 0;
    padding: .8rem;
    border: 1px solid var(--line);
    border-radius: .55rem;
  }
  .ssh-card-heading {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: .35rem .6rem;
  }
  h3, p { margin: 0; }
  h3 { font-size: 1rem; }
  code {
    display: block;
    max-width: 100%;
    padding: .5rem .65rem;
    border: 1px solid var(--line);
    border-radius: .35rem;
    overflow-wrap: anywhere;
    user-select: all;
  }
</style>
