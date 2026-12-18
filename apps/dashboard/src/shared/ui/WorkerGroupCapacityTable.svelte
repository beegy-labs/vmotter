<script>
  import { formatMebibytes, formatNullableNumber } from '../format/format-metrics.js';
  let { groups, total = groups?.length, t } = $props();

  function groupLabel(group) {
    const name = group.name ?? group.id;
    return name === 'default' ? t('Legacy worker group') : name;
  }
</script>

{#if total == null}
  <p class="muted">{t('Collection failed')}</p>
{:else if total === 0}
  <p class="muted">{t('No node groups registered.')}</p>
{:else}
  <div class="table-scroll">
    <table class="admin-table" role={'table'}>
      <thead role={'rowgroup'}><tr role={'row'}>
        {#each ['Project / group','Target workers','Provisioned VMs','Ready workers','Allocated resources'] as label}
          <th scope="col" role={'columnheader'}>{t(label)}</th>
        {/each}
      </tr></thead>
      <tbody role={'rowgroup'}>
        {#each groups as group (JSON.stringify([group.project, group.id]))}
          <tr role={'row'}>
            <th role={'rowheader'} scope="row">{group.project === 'default' ? t('Default project') : group.project} / {groupLabel(group)}</th>
            <td role={'cell'} data-label={t('Target workers')}>{formatNullableNumber(group.desired)}</td>
            <td role={'cell'} data-label={t('Provisioned VMs')}>{formatNullableNumber(group.provisioned)}</td>
            <td role={'cell'} data-label={t('Ready workers')}>{formatNullableNumber(group.ready)}
              {#if group.ready != null && group.ready < group.desired}<small>{t('Ready workers below target')}</small>{/if}
            </td>
            <td role={'cell'} data-label={t('Allocated resources')}>{formatNullableNumber(group.vcpus)} vCPU · {formatMebibytes(group.memory_mib)} RAM<small>{formatNullableNumber(group.disk_gib)} GiB · {t('Storage')}</small></td>
          </tr>
        {:else}
          <tr><td class="empty" colspan="5">{t('No matching resources')}</td></tr>
        {/each}
      </tbody>
    </table>
  </div>
{/if}

<style>
  td small { display: block; }
</style>
