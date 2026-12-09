<script>
  import { onMount } from 'svelte';
  import { normalizePublicKey, publicKeyFromText } from './ssh-key-file.js';

  let { api, t, embedded = false } = $props();
  let settings = $state(null);
  let name = $state('');
  let publicKey = $state('');
  let selecting = $state(false);
  let busy = $state(false);
  let error = $state('');
  let notice = $state('');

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
      notice = 'SSH key removed.';
      await refresh();
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }
</script>

{#if !embedded}
  <header class="page-title"><h1>{t('SSH keys')}</h1></header>
{/if}
{#if settings?.pending_instances}
  <p role="status">{t('Waiting to update {count} VMs', { count: settings.pending_instances })}</p>
{/if}
{#if error}<p class="warning" role="alert">{t(error)}</p>{/if}
{#if notice}<p role="status">{t(notice)}</p>{/if}
{#if settings?.enabled}
  <section class="panel">
    <h2>{t('Register device SSH key')}</h2>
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
  </section>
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
  .page-title { margin-bottom: 1rem; }
  h1 { font-size: clamp(1.65rem, 4vw, 2.4rem); letter-spacing: -.035em; }
  h1, h2, p, ul { margin: 0; }
  p { color: #53695e; }
  .warning { color: #963b34; }
  .panel { max-width: 52rem; background: #fff; border: 1px solid #d8e4da; border-radius: .85rem; margin: 1rem 0; padding: 1.2rem; }
  form { display: grid; gap: .8rem; margin-top: .85rem; }
  label { display: grid; gap: .35rem; font-size: .9rem; font-weight: 650; }
  input, textarea, button { color: inherit; font: inherit; border: 1px solid #ccdacf; border-radius: .45rem; background: #fff; padding: .5rem .7rem; }
  textarea { resize: vertical; font-family: ui-monospace, monospace; }
  :is(input, textarea, button):focus-visible { outline: 2px solid #398467; outline-offset: 2px; }
  button { min-height: 2.55rem; cursor: pointer; }
  button:disabled { opacity: .55; cursor: default; }
  .primary { justify-self: start; background: #20513c; border-color: #20513c; color: #fff; }
  ul { padding: 0; list-style: none; }
  li { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: .75rem; padding: .8rem 0; border-top: 1px solid #e5ece5; }
  li:first-child { margin-top: .7rem; }
  li div { min-width: 0; }
  code { display: block; color: #53695e; overflow-wrap: anywhere; }
</style>
