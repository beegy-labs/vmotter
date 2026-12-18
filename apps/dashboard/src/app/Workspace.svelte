<script>
  import { tick } from 'svelte';
  import { workspaceMenus, parentPage } from './admin-navigation.js';

  let { surface, readOnly, projectUser = false, managedAccount = false, page, titles, select, t, signOut, busy, languagePicker, children } = $props();
  let menus = $derived(workspaceMenus(surface, readOnly, projectUser, managedAccount));
  let current = $derived(parentPage[page] ?? page);
  let mode = $derived(menus.monitor.some(([, ...items]) => items.includes(current)) ? 'monitor' : 'manage');
  let groups = $derived(menus[mode] ?? []);
  let group = $derived(groups.find(([, ...items]) => items.includes(current)));
  let remembered = {};
  let main = $state();
  const labels = { manage: 'Manage', monitor: 'Monitor' };

  async function visit(target) {
    if (!target || target === page) return;
    remembered[mode] = current;
    select(target);
    await tick();
    main?.focus({ preventScroll: true });
  }

  function switchMode(next) {
    if (mode === next) return;
    const previous = remembered[next];
    visit(menus[next].some(([, ...items]) => items.includes(previous)) ? previous : menus[next][0][1]);
  }
</script>

<div class="workspace-layout">
  <a class="admin-skip" href="#workspace-content">{t('Skip to content')}</a>
  <nav class="rail" aria-label={t('Workspace')}>
    <img class="brand-mark" src="/vmotter-mark.png?v=2" alt="VMOtter" />
    {#each Object.keys(menus) as item}
      <button type="button" aria-pressed={item === mode} onclick={() => switchMode(item)}>
        <svg width="21" height="21" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" aria-hidden="true">
          {#if item === 'manage'}
            <path d="M3 7h5m4 0h9M3 17h10m4 0h4"/><circle cx="10" cy="7" r="2.2"/><circle cx="15" cy="17" r="2.2"/>
          {:else}
            <rect x="2" y="3" width="20" height="15" rx="2"/><path d="M6 12l3-3 3 4 5-6M12 18v3m-4 0h8"/>
          {/if}
        </svg>
        {t(labels[item])}
      </button>
    {/each}
  </nav>
  <nav class="destinations" aria-label={t('Navigation')}>
    <strong>VMOtter · {surface === 'console' ? 'Console' : surface === 'admin' ? 'Admin' : t(labels[mode])}</strong>
    {#each groups as entry (entry[1])}
      <button type="button" aria-current={group === entry ? 'page' : undefined} onclick={() => visit(entry[1])}>{t(entry[0])}</button>
    {/each}
    <button class="signout" type="button" onclick={signOut} disabled={busy}>{t('Sign out')}</button>
  </nav>
  <div class="workspace-shell">
    <div class="workspace-bar">
      <div class="location">{t(labels[mode])} <span>/</span> <strong>{t(group?.[0] ?? titles[page])}</strong>
        {#if readOnly}<span class="pill">{t('Read only')}</span>{/if}
      </div>
      <select class="compact" aria-label={t('Navigation')} value={group?.[1]} onchange={event => visit(event.currentTarget.value)}>
        {#each groups as entry (entry[1])}<option value={entry[1]}>{t(entry[0])}</option>{/each}
      </select>
      {@render languagePicker()}
      <button type="button" class="compact" onclick={signOut} disabled={busy}>{t('Sign out')}</button>
    </div>
    {#if group && group.length > 2}
      <nav class="tools" aria-label={t(group[0])}>
        {#each group.slice(1) as target}
          <button type="button" aria-current={current === target ? 'page' : undefined} onclick={() => visit(target)}>{t(titles[target])}</button>
        {/each}
      </nav>
    {/if}
    <main class="workspace" id="workspace-content" tabindex="-1" bind:this={main}>
      {@render children()}
    </main>
  </div>
</div>

<style>
  .workspace-layout {
    --canvas:#f6f7f9; --line:#dfe4e9; --muted:#586573; --ink:#202730; --accent:#126353;
    --radius:.55rem; --control-border:#d3dbe1; --workspace-gutter:clamp(1rem,2.3vw,2rem);
    color:var(--ink); background:var(--canvas); font-variant-numeric:tabular-nums;
    display:grid; grid-template-columns:5.5rem 14rem minmax(0,1fr); min-height:100dvh;
  }
  .rail,.destinations { position:sticky; top:0; display:flex; flex-direction:column; height:100dvh; overflow-y:auto; border-right:1px solid var(--line); }
  .rail { background:#edf1f3; align-items:center; padding:1rem .3rem; gap:.6rem; }
  .brand-mark { margin-bottom:1rem; }
  nav button { border:0; background:transparent; white-space:normal; overflow-wrap:anywhere; font-weight:550; }
  nav button:hover { background:#e9eff1; }
  nav button:focus-visible { outline-offset:-2px; }
  .rail button { display:grid; justify-items:center; gap:.35rem; font-size:.75rem; width:100%; padding:.65rem .15rem; }
  .rail button[aria-pressed=true] { background:#135c50; color:white; }
  .destinations { background:#fcfdfd; padding:.75rem; gap:.25rem; }
  .destinations strong { padding:.45rem .35rem 1rem; border-bottom:1px solid var(--line); margin-bottom:.65rem; font-size:1rem; }
  .destinations button { text-align:left; min-height:2.45rem; }
  .destinations [aria-current],.tools [aria-current] { color:#105949; background:#e1efe9; font-weight:700; }
  .signout { margin-top:auto; color:var(--muted); }
  .workspace-bar { padding:.6rem var(--workspace-gutter); min-height:3.8rem; }
  .location,.tools { display:flex; flex-wrap:wrap; gap:.5rem; align-items:center; }
  .location span { color:var(--muted); }
  .tools { padding:.65rem var(--workspace-gutter) 0; }
  .tools button { min-height:2.1rem; font-size:.8rem; }
  .compact { display:none; }
  .workspace { width:min(100%,100rem); padding:1.5rem var(--workspace-gutter) 3rem; }
  .workspace:focus { outline:none; }
  @media(max-width:960px){
    .workspace-layout { grid-template-columns:5rem minmax(0,1fr); }
    .destinations,.location { display:none; }
    .compact { display:flex; align-items:center; width:auto; max-width:100%; min-height:2.2rem; }
  }
  @media(max-width:640px){
    .workspace-layout { display:block; }
    .rail { position:static; flex-direction:row; height:auto; padding:.45rem .85rem; border-right:0; }
    .brand-mark { margin:0 auto 0 0; }
    .rail button { display:flex; align-items:center; width:auto; padding:.4rem .7rem; }
    .workspace-bar { gap:.5rem; }
    select.compact { width:100%; }
    .tools { gap:.5rem; }
  }
</style>
