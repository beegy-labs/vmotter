<script>
  let { instance, api, t } = $props();
  let result = $state('unverified');
  let busy = $state(false);
  let checkedAt = $state(null);

  const labels = {
    unverified: 'Internet connection unverified',
    connected: 'DNS and HTTPS verified',
    dns_failed: 'DNS lookup failed in the VM',
    https_failed: 'DNS works. HTTPS connection failed',
  };

  async function checkInternet() {
    busy = true;
    checkedAt = null;
    result = 'unverified';
    try {
      const check = await api(`/api/instances/${instance.id}/internet-check`, { method: 'POST' });
      result = check.status;
      checkedAt = new Date();
    } catch {
      result = 'unverified';
    } finally {
      busy = false;
    }
  }
</script>

<div class="instance-internet">
  <div>
    <strong>{t('Internet connection')}</strong>
    <p aria-live="polite">
      {t(instance.internal_only ? 'Internal only' : instance.can_edit_dns && !instance.private_ip ? 'Waiting for DHCP' : (labels[result] ?? labels.unverified))}
      {#if checkedAt}<time datetime={checkedAt.toISOString()}>{checkedAt.toLocaleTimeString()}</time>{/if}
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
