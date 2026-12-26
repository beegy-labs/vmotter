<script>
  import { ownerLabel } from './resource-owners.js';

  let { owners, t, value = $bindable(''), all = false, disabled = false, onchange } = $props();
</script>

<label>{t('Resource owner')}
  <select bind:value required={!all} disabled={disabled || !owners.length} {onchange}>
    <option value="">{t(all ? 'All accounts' : 'Select an account')}</option>
    {#each owners as owner (owner.id)}
      <option value={owner.id}>{ownerLabel(owner, t)}</option>
    {/each}
  </select>
</label>
