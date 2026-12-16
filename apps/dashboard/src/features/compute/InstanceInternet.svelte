<script>
  let { instance, api, t } = $props();
  let lastCheck = $state(null);
  let check = $derived(lastCheck?.address === instance.private_ip ? lastCheck : null);
  let busy = $state(false);

  const labels = {
    unverified: 'Internet connection unverified',
    connected: 'DNS and HTTPS verified',
    dns_failed: 'DNS lookup failed in the VM',
    https_failed: 'DNS works. HTTPS connection failed',
  };

  async function checkInternet() {
    const address = instance.private_ip;
    busy = true;
    try {
      const result = await api(`/api/instances/${instance.id}/internet-check`, { method: 'POST' });
      lastCheck = { address, status: result.status, time: new Date() };
    } catch {
      lastCheck = { address, status: 'unverified', time: null };
    } finally {
      busy = false;
    }
  }
</script>

<div class="instance-internet">
  <div>
    <strong>{t('Internet connection')}</strong>
    <p aria-live="polite">
      {t(instance.internal_only ? 'Internal only' : instance.can_edit_dns && !instance.private_ip ? 'Waiting for DHCP' : (labels[check?.status] ?? labels.unverified))}
      {#if check?.time}<time datetime={check.time.toISOString()}>{check.time.toLocaleTimeString()}</time>{/if}
    </p>
  </div>
  {#if instance.managed_ssh && !instance.internal_only}
    <button type="button" class="secondary" onclick={checkInternet} disabled={busy || !instance.private_ip}>
      {t(busy ? 'Checking internet…' : 'Check internet from VM')}
    </button>
  {/if}
</div>

<style>
  .instance-internet { display: flex; align-items: center; justify-content: space-between; gap: 1rem; flex-wrap: wrap; padding: 1rem 1.25rem; }
  p { margin: .25rem 0 0; }
  time { margin-inline-start: .5rem; font-variant-numeric: tabular-nums; }
</style>
