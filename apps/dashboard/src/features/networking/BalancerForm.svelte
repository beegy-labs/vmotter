<script>
  let { t, busy, domainSettings, closeBalancerForm, saveBalancer, addBalancerTarget, balancerGuests, maxBalancerTargets, balancer = $bindable() } = $props();
</script>

<header class="page-title">
  <h1>{t(balancer.editing ? 'Edit load balancer' : 'Create load balancer')}</h1>
  <button type="button" class="secondary" onclick={closeBalancerForm} disabled={busy}>{t('Back to load balancers')}</button>
</header>
  <section class="panel">
    <div class="panel-heading"><h2>{t('Load balancer configuration')}</h2></div>
    <form class="create-form balancer-form" onsubmit={saveBalancer}>
      {#if balancer.editing}
        <p>{t('Load balancer name')} <strong>{balancer.name}</strong></p>
        {#if balancer.privateHostname}
          <p>{t('Private HTTP')} <strong>{balancer.privateHostname}</strong></p>
        {/if}
      {:else}
        <p class="muted">{t('VMOtter assigns an address when you create the load balancer.')}</p>
      {/if}
      {#if domainSettings.cloudflare_zone}
        {#if domainSettings.private_load_balancers}
          <label class="checkbox-label"><input type="checkbox" bind:checked={balancer.public} disabled={busy} /> {t('Enable public HTTPS')}</label>
        {/if}
        {#if balancer.editing && balancer.public}<p>{t('Public HTTPS')} <strong>{balancer.hostname}</strong></p>{/if}
      {/if}
      <div class="balancer-targets">
        {#each balancer.targets as target (target.key)}
          <div class="balancer-target">
            <label>{t('Target VM')}
              <select bind:value={target.vm} required disabled={busy}>
                <option value="" disabled>{t('Select a VM')}</option>
                {#each balancerGuests as job (job.id)}
                  <option value={job.result.id} disabled={balancer.targets.some((other) => other.key !== target.key && other.vm === job.result.id)}>
                    {job.name} · {job.host}
                  </option>
                {/each}
              </select>
            </label>
            <label>{t('VM HTTP port')}<input type="number" bind:value={target.port} min="1" max="65535" required disabled={busy} /></label>
            <button class="secondary" type="button" disabled={busy || balancer.targets.length === 1} onclick={() => {
              balancer.targets = balancer.targets.filter((other) => other.key !== target.key);
            }}>{t('Remove')}</button>
          </div>
        {/each}
      </div>
      <div class="inline-form">
        <button class="secondary" type="button" onclick={addBalancerTarget} disabled={busy || balancer.targets.length >= Math.min(maxBalancerTargets, balancerGuests.length)}>{t('Add target')}</button>
        <button class="secondary" type="button" onclick={closeBalancerForm} disabled={busy}>{t('Cancel')}</button>
        <button class="primary" type="submit" disabled={busy || !balancerGuests.length}>{t(balancer.editing ? 'Save' : 'Create load balancer')}</button>
      </div>
    </form>
  </section>
