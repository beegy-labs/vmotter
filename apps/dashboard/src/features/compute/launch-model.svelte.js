export function createLaunchModel(api, navigate, refresh, workspace) {
  let launchKeySettings = $state(null);
  let templates = $state(null);
  let templateId = $state('');
  let selectedTemplate = $derived(templates?.find((template) => template.id === templateId));
  let publishHttp = $state(false);
  let internalOnly = $state(false);
  let publicHttpPort = $state(80);
  let name = $state('');
  let requestId = $state('');

  async function create(event) {
    event.preventDefault();
    if (workspace.busy || !selectedTemplate) return;
    workspace.busy = true;
    workspace.error = '';
    requestId ||= crypto.randomUUID();
    const publish = !internalOnly && publishHttp && workspace.domainSettings?.cloudflare_enabled && workspace.domainSettings.public_vm_https;
    try {
      await api('/api/jobs', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          request_id: requestId, name,
          template_id: selectedTemplate.id, template_revision: selectedTemplate.revision,
          internal_only: internalOnly,
          publish_http: Boolean(publish),
          public_http_port: publish ? publicHttpPort : undefined
        })
      });
      requestId = '';
      name = '';
      publishHttp = false;
      workspace.page = 'instances';
    } catch (failure) {
      workspace.error = failure.message;
    } finally {
      workspace.busy = false;
      await refresh();
    }
  }

  async function loadLaunchKeys() {
    try {
      launchKeySettings = await api('/api/account/ssh-keys');
    } catch (failure) {
      if (workspace.connected && workspace.page === 'launch') workspace.error = failure.message;
    }
  }

  async function loadTemplates() {
    try {
      templates = await api('/api/templates');
      if (!templates.some((template) => template.id === templateId)) templateId = templates[0]?.id ?? '';
    } catch (failure) {
      if (workspace.connected && workspace.page === 'launch') workspace.error = failure.message;
    }
  }

  function launch() {
    publicHttpPort = workspace.domainSettings?.http_port ?? 80;
    internalOnly = false;
    launchKeySettings = null;
    templates = null;
    navigate('launch');
    void loadTemplates();
    void loadLaunchKeys();
  }

  return {
    get launchKeySettings() { return launchKeySettings; },
    get templates() { return templates; },
    get templateId() { return templateId; },
    set templateId(value) { templateId = value; },
    get selectedTemplate() { return selectedTemplate; },
    get publishHttp() { return publishHttp; },
    set publishHttp(value) { publishHttp = value; },
    get internalOnly() { return internalOnly; },
    set internalOnly(value) { internalOnly = value; },
    get publicHttpPort() { return publicHttpPort; },
    set publicHttpPort(value) { publicHttpPort = value; },
    get name() { return name; },
    set name(value) { name = value; },
    get requestId() { return requestId; },
    set requestId(value) { requestId = value; },
    create, launch, loadLaunchKeys, loadTemplates
  };
}
