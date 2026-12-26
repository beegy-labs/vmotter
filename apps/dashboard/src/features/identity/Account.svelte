<script>
  import { onMount } from 'svelte';
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  let { api, t, surface, managed, projectUser, changePassword, passwordMax, passwordMin, busy, currentPassword = $bindable(), newPassword = $bindable(), confirmPassword = $bindable() } = $props();
  let account = $state(null);
  let project = $state('');
  let error = $state('');
  let changing = $state(false);
  onMount(async () => {
    if (!managed || surface === 'admin') return;
    try {
      account = await api('/api/account');
      project = account?.project ?? '';
    } catch (failure) {
      error = failure.message;
    }
  });
  async function switchProject(event) {
    event.preventDefault();
    changing = true;
    error = '';
    try {
      await api('/api/account/project', {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ project_id: project }),
      });
      window.location.reload();
    } catch (failure) {
      error = failure.message;
    } finally {
      changing = false;
    }
  }
</script>

<PageHeader><h1>{t("Account")}</h1></PageHeader>
{#if error}<p class="error" role="alert">{t(error)}</p>{/if}
{#if account?.projects.length > 1}
  <section class="panel">
    <div class="panel-heading"><h2>{t('Shared access')}</h2></div>
    <form class="create-form" onsubmit={switchProject}>
      <label>{t('Active account')}
        <select bind:value={project}>
          {#each account.projects as id (id)}
            <option value={id}>{id === account.personal ? t('My account') : t('Shared account') + ' · ' + (id === 'default' ? 'admin' : id)}</option>
          {/each}
        </select>
      </label>
      <button class="secondary" disabled={changing || !project || project === account.project}>{t('Switch account')}</button>
    </form>
  </section>
{/if}
{#if managed || !projectUser}
<details class="panel account-panel setting">
  <summary>{t("Change password")}{#if account?.username} · {account.username}{/if}</summary>
  <form class="create-form account-form" onsubmit={changePassword}>
    <label>{t("Username")}<input name="username" value={account?.username ?? (managed ? "" : "admin")} autocomplete="username" readonly /></label>
    <label>{t("Current password")}<input type="password" bind:value={currentPassword} autocomplete="current-password" maxlength={passwordMax} required /></label>
    <label>{t("New password")}<input type="password" bind:value={newPassword} autocomplete="new-password" minlength={passwordMin} maxlength={passwordMax} required /></label>
    <label>{t("Confirm new password")}<input type="password" bind:value={confirmPassword} autocomplete="new-password" minlength={passwordMin} maxlength={passwordMax} required /></label>
    <small>{t("Use at least {min} characters. Saving signs you out of all browser sessions.", { min: passwordMin })}</small>
    <button class="primary" type="submit" disabled={busy}>{t("Change password")}</button>
  </form>
</details>
{/if}
