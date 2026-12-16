<script>
  import { observationLabels } from "../../shared/observability/observation.js";
  import { formatMebibytes } from '../../shared/format/format-metrics.js';
  let { observation, t } = $props();
  let cap = $derived(observation?.state === 'current' ? observation.capacity : null);
</script>
<div class="capacity">
  <div class="line">
    <strong>{t('Node collection status')} · {t(observationLabels[observation?.state] ?? 'Unverified')}</strong>
    <small>{t('Last successful observation')} · {observation?.observed_at ? new Date(observation.observed_at * 1000).toLocaleString() : '—'}</small>
  </div>
  {#if cap}
    <div class="resources">
      <div>
        <span>{t('Assigned vCPUs')} / {t('VM vCPU budget')}</span>
        <strong>{cap.allocated_vcpus} / {cap.allocatable_vcpus}</strong>
        {#if cap.allocatable_vcpus > 0}
          <progress aria-label={t('Assigned vCPUs')} value={cap.allocated_vcpus} max={cap.allocatable_vcpus}></progress>
        {/if}
        <small>{t('Logical CPUs')} {cap.total_vcpus} · {t('Available vCPUs')} {cap.available_vcpus}</small>
      </div>
      <div>
        <span>{t('Memory available for placement')}</span>
        <strong>{formatMebibytes(cap.available_memory_mib)}</strong>
        {#if cap.total_memory_mib > 0}
          <progress aria-label={t('Memory available for placement')} value={cap.available_memory_mib} max={cap.total_memory_mib}></progress>
        {/if}
        <small>{t('Physical memory')} {formatMebibytes(cap.total_memory_mib)} · {t('Host reservations included')}</small>
      </div>
    </div>
  {/if}
  <small>{t('Host CPU and memory utilization are not collected.')}</small>
</div>
<style>
  .capacity { display:grid; gap:.75rem; overflow-wrap:anywhere }
  .line { display:flex; flex-wrap:wrap; justify-content:space-between; gap:.5rem }
  .resources { display:grid; grid-template-columns:repeat(auto-fit,minmax(min(13rem,100%),1fr)); gap:1rem }
  .resources div { display:grid; min-width:0; gap:.42rem; background:#f6f8fa; padding:.85rem; border-radius:.5rem }
  .resources strong { font-size:1.25rem }
  small,span { color:#526271; word-break:keep-all }
  progress { width:100%; height:.5rem; accent-color:#166754 }
</style>
