<script>
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  let { t, changePassword, passwordMax, passwordMin, busy, currentPassword = $bindable(), newPassword = $bindable(), confirmPassword = $bindable() } = $props();
</script>

<PageHeader><div><h1>{t("Account")}</h1><p class="muted">{t("Administrator account")}</p></div></PageHeader>
<section class="panel account-panel">
  <div class="panel-heading"><h2>{t("Change password")}</h2></div>
  <form class="create-form account-form" onsubmit={changePassword}>
    <label>{t("Username")}<input name="username" value="admin" autocomplete="username" readonly /></label>
    <label>{t("Current password")}<input type="password" bind:value={currentPassword} autocomplete="current-password" maxlength={passwordMax} required /></label>
    <label>{t("New password")}<input type="password" bind:value={newPassword} autocomplete="new-password" minlength={passwordMin} maxlength={passwordMax} required /></label>
    <label>{t("Confirm new password")}<input type="password" bind:value={confirmPassword} autocomplete="new-password" minlength={passwordMin} maxlength={passwordMax} required /></label>
    <small>{t("Use at least {min} characters. Saving signs you out of all browser sessions.", { min: passwordMin })}</small>
    <button class="primary" type="submit" disabled={busy}>{t("Change password")}</button>
  </form>
</section>
