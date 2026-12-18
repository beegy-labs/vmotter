<script>
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  import { pageTitles } from '../../app/admin-navigation.js';
  import { onMount } from 'svelte';
  let { api, t } = $props();

  const endpoint = '/api/settings/patch-notes';
  const sections = [['added', 'Added'], ['changed', 'Changed'], ['fixed', 'Fixed']];
  let notes = $state([]);
  let offset = $state(0);
  let previousOffset = $state(null);
  let nextOffset = $state(null);
  let editing = $state(null);
  let busy = $state(false);
  let error = $state('');
  let notice = $state('');

  onMount(() => { void load(0); });

  async function load(start) {
    if (busy) return;
    busy = true;
    error = '';
    try {
      const page = await api(`${endpoint}?offset=${start}`);
      notes = page.notes;
      previousOffset = page.previous_offset;
      nextOffset = page.next_offset;
      offset = start;
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  function startDraft() {
    const now = new Date();
    const date = new Date(now.valueOf() - now.getTimezoneOffset() * 60000).toISOString().slice(0, 10);
    editing = { release_date: date, title: '', added: '', changed: '', fixed: '', is_published: false };
    notice = error = '';
  }

  function edit(note) {
    editing = { ...note };
    notice = error = '';
  }

  async function save(event) {
    event.preventDefault();
    if (busy || !editing) return;
    busy = true;
    notice = error = '';
    let saved;
    try {
      const { id, ...input } = editing;
      saved = await api(id ? `${endpoint}/${id}` : endpoint, {
        method: id ? 'PUT' : 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(input)
      });
      editing = { ...saved };
      notice = saved.is_published ? 'Patch note published.' : 'Patch note draft saved.';
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
    if (saved) await load(0);
  }
</script>

<PageHeader>
  <h1>{t(pageTitles['patch-notes'])}</h1>
  <button class="primary" type="button" disabled={busy || editing !== null} onclick={startDraft}>{t('New patch note')}</button>
</PageHeader>

{#if error}<p class="error" role="alert">{t(error)}</p>{/if}
{#if notice}<p class="notice" role="status">{t(notice)}</p>{/if}

{#if editing}
  <section class="panel">
    <div class="panel-heading"><h2>{t(editing.id ? 'Edit patch note' : 'New patch note')}</h2></div>
    <form class="create-form" onsubmit={save}>
      <label>{t('Title')}<input maxlength="120" bind:value={editing.title} required disabled={busy} /></label>
      <label>{t('Date')}<input type="date" bind:value={editing.release_date} required disabled={busy} /></label>
      {#each sections as [key, label] (key)}
        <label>{t(label)}<textarea maxlength="6000" rows="4" bind:value={editing[key]} disabled={busy}></textarea></label>
      {/each}
      <label class="checkbox-label"><input type="checkbox" bind:checked={editing.is_published} disabled={busy} /> {t('Publish on the homepage')}</label>
      <div class="inline-form">
        <button class="primary" type="submit" disabled={busy}>{t('Save')}</button>
        <button class="secondary" type="button" disabled={busy} onclick={() => { editing = null; }}>{t('Close')}</button>
      </div>
    </form>
  </section>
{/if}

<section class="panel">
  <div class="panel-heading">
    <h2>{t('Patch note history')}</h2>
    <button class="secondary" type="button" disabled={busy} onclick={() => load(offset)}>{t('Refresh')}</button>
  </div>
  <div class="table-scroll">
    <table>
      <thead><tr><th>{t('Date')}</th><th>{t('Title')}</th><th>{t('Status')}</th><th>{t('Actions')}</th></tr></thead>
      <tbody>
        {#each notes as note (note.id)}
          <tr><td>{note.release_date}</td><td>{note.title}</td><td><span class="pill" class:green={note.is_published}>{t(note.is_published ? 'Published' : 'Draft')}</span></td>
            <td><button class="secondary" type="button" disabled={busy || editing !== null} onclick={() => edit(note)}>{t('Edit')}</button></td></tr>
        {:else}
          <tr><td colspan="4">{t(busy ? 'Loading…' : 'No patch notes.')}</td></tr>
        {/each}
      </tbody>
    </table>
  </div>
  {#if previousOffset !== null || nextOffset !== null}
    <div class="panel-heading">
      <button class="secondary" type="button" disabled={busy || previousOffset === null} onclick={() => load(previousOffset)}>{t('Previous')}</button>
      <button class="secondary" type="button" disabled={busy || nextOffset === null} onclick={() => load(nextOffset)}>{t('Next')}</button>
    </div>
  {/if}
</section>
