<script>
  let { t, windows, hours = $bindable() } = $props();
</script>

<label>
  {t('History period')}
  <select bind:value={hours}>
    {#each windows as windowHours (windowHours)}
      <option value={windowHours}>
        {t(windowHours === 1 ? 'Last hour' : windowHours === 24 ? 'Last 24 hours' : 'Last {hours} hours', { hours: windowHours })}
      </option>
    {/each}
  </select>
</label>
