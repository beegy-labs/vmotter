<script>
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  import { onMount } from 'svelte';
  import { normalizePublicKey, publicKeyFromText } from './ssh-key-file.js';

  let { api, t, embedded = false, instances = [] } = $props();
  let settings = $state(null);
  let name = $state('');
  let publicKey = $state('');
  let selecting = $state(false);
  let busy = $state(false);
  let error = $state('');
  let notice = $state('');
  let instanceId = $state('');
  let keyId = $state('');
  let credentials = $state(null);
  const instance = $derived(instances.find(vm => vm.id === instanceId));

  async function refresh() {
    try {
      settings = await api('/api/account/ssh-keys');
    } catch (failure) {
      error = failure.message;
    }
  }

  onMount(() => {
    void refresh();
    const timer = setInterval(() => {
      if (!busy && settings?.pending_instances) void refresh();
    }, 5000);
    return () => clearInterval(timer);
  });

  async function chooseKeyFile(event) {
    const { currentTarget } = event;
    const file = currentTarget.files?.[0];
    currentTarget.value = '';
    if (!file) return;
    selecting = true;
    error = notice = '';
    try {
      if (file.size > 65536) throw new Error('SSH key file is too large');
      publicKey = await publicKeyFromText(await file.text());
      if (!name.trim()) name = file.name.replace(/\.(pem|pub|key)$/i, '').slice(0, 64);
    } catch {
      publicKey = '';
      error = 'Could not read this key file. Select an Ed25519 or RSA PEM or public key.';
    } finally {
      selecting = false;
    }
  }

  async function register(event) {
    event.preventDefault();
    error = notice = '';
    let key;
    try {
      key = normalizePublicKey(publicKey);
    } catch {
      error = 'Use an Ed25519 or RSA public key (2048 to 8192 bits).';
      return;
    }
    busy = true;
    try {
      await api('/api/account/ssh-keys', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ name: name.trim(), public_key: key })
      });
      name = '';
      publicKey = '';
      notice = 'SSH key registered.';
      await refresh();
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function remove(id) {
    busy = true;
    error = notice = '';
    try {
      await api(`/api/account/ssh-keys/${id}`, { method: 'DELETE' });
      if (keyId === id) {
        keyId = '';
        credentials = null;
      }
      notice = 'SSH key removed.';
      await refresh();
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function issueCertificate(event) {
    event.preventDefault();
    busy = true;
    error = notice = '';
    credentials = null;
    try {
      credentials = await api(`/api/instances/${encodeURIComponent(instanceId)}/ssh/device-certificate`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ key_id: keyId })
      });
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  function download(filename, contents) {
    const url = URL.createObjectURL(new Blob([contents], { type: 'text/plain' }));
    const link = document.createElement('a');
    link.href = url;
    link.download = filename;
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }
</script>

{#if !embedded}
  <PageHeader><h1>{t('SSH keys')}</h1></PageHeader>
{/if}
{#if settings?.enabled && settings.keys.length && instances.length}
  <details class="panel">
    <summary>{t('VM SSH certificate')}</summary>
    <form onsubmit={issueCertificate}>
      <label>{t('Target VM')}
        <select required bind:value={instanceId} onchange={() => (credentials = null)} disabled={busy}>
          <option value="">{t('Select a VM')}</option>
          {#each instances as vm (vm.id)}<option value={vm.id}>{vm.name}</option>{/each}
        </select>
      </label>
      <label>{t('Registered devices')}
        <select required bind:value={keyId} onchange={() => (credentials = null)} disabled={busy}>
          <option value="">{t('Select a device key')}</option>
          {#each settings.keys as key (key.id)}<option value={key.id}>{key.name} · {key.fingerprint}</option>{/each}
        </select>
      </label>
      <p>{t('The certificate allows new connections for five minutes.')}
        {#if !instance?.ssh_tls_enabled}{t('Connect from a network allowed by the VM security group.')}{/if}
      </p>
      <button class="primary" disabled={busy || !instanceId || !keyId}>{t('Issue SSH certificate')}</button>
    </form>
    {#if credentials}
      <div class="inline-form">
        <button class="secondary" type="button" onclick={() => download('vmotter-cert.pub', credentials.certificate)}>{t('Download certificate')}</button>
        <button class="secondary" type="button" onclick={() => download('vmotter-known-hosts', `${credentials.vm_id} ${credentials.host_key}\n`)}>{t('Download SSH host key')}</button>
      </div>
      <p>{t('Replace device-key with your private key path.')}</p>
      {#if instance?.ssh_version_addendum && instance.ssh_tls_hostname && instance.ssh_tls_state === 'applied' && (instance.public_dns_linked || instance.public_dns_wildcard)}
        <p>{t('Requires OpenSSH 10.0 or later on your computer.')}</p>
        <code>ssh -o VersionAddendum=%h -i ./device-key -o CertificateFile=vmotter-cert.pub -o UserKnownHostsFile=vmotter-known-hosts -o HostKeyAlias={credentials.vm_id} -o StrictHostKeyChecking=yes ubuntu@{instance.ssh_tls_hostname}</code>
      {:else if instance?.ssh_tls_enabled && instance.ssh_tls_hostname && instance.ssh_tls_port}
        <p>{t('Add this entry to your OpenSSH configuration.')}</p>
        <pre>{`Host ${instance.ssh_tls_hostname}\n  User ubuntu\n  IdentityFile ~/device-key\n  CertificateFile ~/vmotter-cert.pub\n  UserKnownHostsFile ~/vmotter-known-hosts\n  HostKeyAlias ${credentials.vm_id}\n  StrictHostKeyChecking yes\n  ProxyCommand openssl s_client -quiet -verify_return_error -verify_hostname %h -servername %h -connect %h:${instance.ssh_tls_port}`}</pre>
        <code>ssh ubuntu@{instance.ssh_tls_hostname}</code>
      {:else}
        <code>ssh -i ./device-key -o CertificateFile=vmotter-cert.pub -o UserKnownHostsFile=vmotter-known-hosts -o HostKeyAlias={credentials.vm_id} -o StrictHostKeyChecking=yes ubuntu@{credentials.private_ip}</code>
      {/if}
    {/if}
  </details>
{/if}
{#if settings?.pending_instances}
  <p role="status">{t('Waiting to update {count} VMs', { count: settings.pending_instances })}</p>
{/if}
{#if error}<p class="warning" role="alert">{t(error)}</p>{/if}
{#if notice}<p role="status">{t(notice)}</p>{/if}
{#if settings?.enabled}
  <details class="panel" open={embedded || !settings.keys.length}>
    <summary>{t('Register device SSH key')}</summary>
    <form onsubmit={register}>
      <label>{t('Device name')}
        <input bind:value={name} placeholder={t('Work laptop')} required maxlength="64" disabled={busy} />
      </label>
      <label class="key-file">{t('Choose a PEM or public key file')}
        <input type="file" accept=".pem,.pub,.key" onchange={chooseKeyFile} disabled={busy || selecting} />
      </label>
      <label>{t('SSH public key')}
        <textarea bind:value={publicKey} placeholder="ssh-ed25519 …" required maxlength="2048"
          spellcheck="false" rows="3" aria-describedby="public-key-help" disabled={busy || selecting}></textarea>
      </label>
      <p id="public-key-help">{t('VMOtter extracts the public key in your browser. Your private key stays on this device.')}</p>
      <button class="primary" type="submit" disabled={busy || selecting || !name.trim() || !publicKey.trim()}>{t('Register key')}</button>
    </form>
  </details>
{:else if settings}
  <p>{t('Managed SSH is disabled.')}</p>
{/if}

{#if settings?.keys.length}
  <section class="panel">
    <h2>{t('Registered devices')}</h2>
    <ul>
      {#each settings.keys as key (key.id)}
        <li>
          <div><strong>{key.name}</strong><code>{key.fingerprint}</code></div>
          <button type="button" disabled={busy} onclick={() => remove(key.id)}>{t('Remove key')}</button>
        </li>
      {/each}
    </ul>
  </section>
{/if}

<style>
  h1 { font-size: clamp(1.65rem, 4vw, 2.4rem); letter-spacing: -.035em; }
  summary { font-size: 1.12rem; font-weight: 650; cursor: pointer; }
  h1, h2, p, ul { margin: 0; }
  p { color: #53695e; }
  .warning { color: #963b34; }
  .panel { max-width: 52rem; background: #fff; border: 1px solid #d8e4da; border-radius: .85rem; margin: 1rem 0; padding: 1.2rem; }
  form { display: grid; gap: .8rem; margin-top: .85rem; }
  textarea { resize: vertical; font-family: ui-monospace, monospace; }
  button { min-height: 2.55rem; cursor: pointer; }
  button:disabled { opacity: .55; cursor: default; }
  .primary { justify-self: start; background: #20513c; border-color: #20513c; color: #fff; }
  ul { padding: 0; list-style: none; }
  li { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: .75rem; padding: .8rem 0; border-top: 1px solid #e5ece5; }
  li:first-child { margin-top: .7rem; }
  li div { min-width: 0; }
  code { display: block; color: #53695e; overflow-wrap: anywhere; }
</style>
