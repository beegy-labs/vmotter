<script>
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  let { managedOnly = false, t, busy, create, vmNameMax, vmNamePattern, templates, error, loadTemplates, launchKeySettings, openLaunchKeys, domainSettings, selectedTemplate, dnsNamespace, subnets, subnetId = $bindable(), page = $bindable(), requestId = $bindable(), name = $bindable(), templateId = $bindable(), internalOnly = $bindable(), publishHttp = $bindable(), publicHttpPort = $bindable() } = $props();
</script>

<PageHeader>
  <h1>{t('Launch instance')}</h1>
  <button type="button" class="secondary" onclick={() => (page = 'instances')}>{t("Back to instances")}</button>
</PageHeader>
<form class="launch-layout" onsubmit={create} oninput={() => (requestId = '')}>
  <section class="panel">
    <div class="panel-heading"><h2>{t('New virtual machine')}</h2></div>
    <div class="create-form launch-form">
      <label>{t('VM name')}<input bind:value={name} maxlength={vmNameMax} pattern={vmNamePattern} placeholder="web-01" required /></label>
      <fieldset class="template-field">
        <legend>{t('VM template')}</legend>
        {#if templates?.length}
          <div class="template-options">
            {#each templates as template (template.id)}
              <label class="template-option">
                <input type="radio" name="template" value={template.id} bind:group={templateId} required />
                <span><strong>{t(template.name)}</strong><small>{template.vcpus} vCPU · {template.memory_mib / 1024} GiB</small><small>{template.image}</small></span>
              </label>
            {/each}
          </div>
        {:else if templates}
          <p class="muted">{t('No templates are available. Ask your administrator to enable one.')}</p>
        {:else if !error}
          <p class="muted" role="status">{t('Loading templates…')}</p>
        {/if}
        <button class="quiet template-refresh" type="button" onclick={loadTemplates} disabled={busy}>{t('Refresh')}</button>
      </fieldset>
      {#if subnets.length || managedOnly}
        <label>{t('Network')}
          <select bind:value={subnetId} required={managedOnly} disabled={busy || !subnets.length}>
            <option value="" disabled={managedOnly}>{t(managedOnly ? 'Select a subnet in this project.' : 'Default guest network')}</option>
            {#each subnets as subnet (subnet.id)}
              <option value={subnet.id}>{subnet.name} · {subnet.prefix}</option>
            {/each}
          </select>
        </label>
      {/if}
      {#if !managedOnly && !subnetId}<div class="launch-ssh">
        <div>
          <strong>{t('SSH authentication')}</strong>
          {#if launchKeySettings?.enabled}
            {#if launchKeySettings.keys.length}
              <p>{t('Registered device keys: {count}', { count: launchKeySettings.keys.length })}</p>
              <small>{t('Registered device keys are applied automatically.')}</small>
            {:else}
              <p>{t('No device keys registered.')}</p>
              <small>{t('Register a public key for terminal access, or use browser SSH.')}</small>
            {/if}
          {:else if launchKeySettings}
            <p>{t('Managed SSH is disabled.')}</p>
          {:else}
            <p role="status">{t('Checking SSH keys…')}</p>
          {/if}
        </div>
        {#if launchKeySettings?.enabled}
          <button class="secondary" type="button" onclick={openLaunchKeys} disabled={busy}>
            {t(launchKeySettings.keys.length ? 'Manage SSH keys' : 'Register SSH public key')}
          </button>
        {/if}
      </div>{/if}
      {#if !managedOnly && !subnetId && domainSettings?.internal_only_available}
        <label>{t('Internet connection')}
          <select bind:value={internalOnly} disabled={busy}>
            <option value={false}>{t('Shared internet')}</option>
            <option value={true}>{t('Internal only')}</option>
          </select>
        </label>
      {/if}
      {#if !managedOnly && !subnetId && !internalOnly && domainSettings?.cloudflare_enabled && domainSettings.public_vm_https}
        <details class="public-web">
          <summary>{t('Public HTTPS')}</summary>
          <label class="checkbox-label"><input type="checkbox" bind:checked={publishHttp} /> {t('Publish a web service on HTTPS')}</label>
          {#if publishHttp}<label>{t('VM HTTP port')}<input type="number" bind:value={publicHttpPort} min="1" max="65535" required /></label>{/if}
        </details>
      {/if}
    </div>
  </section>
  <section class="panel launch-summary">
    <div class="panel-heading"><h2>{t('Instance configuration')}</h2></div>
    <dl class="detail-list">
      <div><dt>{t('VM name')}</dt><dd>{name || '—'}</dd></div>
      {#if publishHttp && !managedOnly && !subnetId && !internalOnly && domainSettings?.cloudflare_enabled && domainSettings.public_vm_https}
        <div><dt>{t('Public HTTPS')}</dt><dd>HTTPS → TCP {publicHttpPort ?? '—'}</dd></div>
      {/if}
      {#if selectedTemplate}
        <div><dt>{t('VM template')}</dt><dd>{t(selectedTemplate.name)}</dd></div>
        <div><dt>{t('Size')}</dt><dd>{selectedTemplate.vcpus} vCPU · {selectedTemplate.memory_mib / 1024} GiB</dd></div>
      {/if}
      <div><dt>{t('Placement')}</dt><dd>{subnets.find(subnet => subnet.id === subnetId)?.name ?? t('Automatic placement')}</dd></div>
      <div><dt>{t('Storage')}</dt><dd>{t('Root disk')} {selectedTemplate?.root_disk_gib ?? '—'} GiB · {t('Data disk')} {selectedTemplate?.data_disk_gib ?? '—'} GiB</dd></div>
      <div><dt>{t('Internet connection')}</dt><dd>{t(subnetId || internalOnly ? 'Internal only' : 'Shared internet')}</dd></div>
      {#if !managedOnly && !subnetId && domainSettings?.private_suffix}
        <div><dt>{t('Private hostname')}</dt><dd>{t('private-id')}.{dnsNamespace('private', domainSettings.private_suffix)}</dd></div>
      {/if}
      {#if !managedOnly && !subnetId && domainSettings?.public_zone}
        <div><dt>{t('Public hostname')}</dt><dd>{t('public-id')}.{dnsNamespace('public', domainSettings.public_zone)}</dd></div>
      {/if}
    </dl>
    <div class="summary-footer"><button class="primary" type="submit" disabled={busy || !selectedTemplate || (managedOnly && !subnetId)}>{t(busy ? 'Creating…' : 'Create VM')}</button></div>
  </section>
</form>
