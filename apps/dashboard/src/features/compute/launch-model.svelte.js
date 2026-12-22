import { launchProgress } from './instance-state.js';

export function createLaunchModel(api, navigate, refresh, workspace) {
  let launchKeySettings = $state(null);
  let templates = $state(null);
  let templateId = $state('');
  let subnets = $state([]);
  let subnetId = $state('');
  let selectedTemplate = $derived(templates?.find((template) => template.id === templateId));
  let publishHttp = $state(false);
  let internalOnly = $state(false);
  let publicHttpPort = $state(80);
  let name = $state('');
  let requestId = '';
  let method = $state('key');
  let keyId = $state('');
  let password = '';
  let receipt = $state(null);
  const canSubmit = $derived(method === 'password' || launchKeySettings?.keys.some(key => key.id === keyId));

  function resetRequest() {
    requestId = '';
    password = '';
  }

  function dismissReceipt() {
    receipt = null;
  }

  async function create(event) {
    event.preventDefault();
    if (receipt || workspace.busy || !selectedTemplate || (workspace.projectUser && !subnetId) || !canSubmit) return;
    workspace.busy = true;
    workspace.error = '';
    const publish = !subnetId && !internalOnly && publishHttp && workspace.domainSettings?.cloudflare_enabled && workspace.domainSettings.public_vm_https;
    try {
      requestId ||= crypto.randomUUID();
      if (method === 'password' && !password) {
        password = Array.from(crypto.getRandomValues(new Uint8Array(24)), byte => byte.toString(16).padStart(2, '0')).join('');
      }
      const submittedMethod = method;
      const submittedPassword = password;
      const job = await api('/api/jobs', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          request_id: requestId, name,
          template_id: selectedTemplate.id, template_revision: selectedTemplate.revision,
          subnet_id: subnetId || undefined,
          initial_ssh: submittedMethod === 'key'
            ? { method: submittedMethod, key_id: keyId }
            : { method: submittedMethod, password: submittedPassword },
          internal_only: internalOnly,
          publish_http: Boolean(publish),
          public_http_port: publish ? publicHttpPort : undefined
        })
      });
      if (!workspace.connected || !['launch', 'instances'].includes(workspace.page)) return;
      receipt = {
        id: job.id, name: job.name, method: submittedMethod, status: job.status,
        password: job.status === 'failed' || submittedMethod === 'key' ? '' : job.initial_password ?? submittedPassword
      };
      resetRequest();
      name = '';
      publishHttp = false;
      if (job.status === 'failed' && workspace.page === 'launch') navigate('instances');
    } catch (failure) {
      workspace.error = failure.message;
    } finally {
      workspace.busy = false;
      await refresh();
    }
  }

  async function checkReceipt(rows) {
    const id = receipt?.id;
    if (!id || receipt.status === 'failed') return;
    if (workspace.page === 'instances' && receipt.status === 'succeeded') return;
    const instance = rows.find(row => row.id === id);
    const job = instance ??
      await api(`/api/instance-launches/${id}`, { signal: AbortSignal.timeout(5000), cache: 'no-store' });
    if (receipt?.id !== id) return;
    receipt.status = job.status;
    if (job.status === 'failed' || job.deletion_state) {
      receipt.password = '';
      if (job.deletion_state) dismissReceipt();
      if (workspace.page === 'launch') navigate('instances');
    } else if (workspace.page === 'launch' && instance && !launchProgress(instance)) {
      navigate('instances');
    }
  }

  async function loadLaunchKeys() {
    try {
      const settings = await api('/api/account/ssh-keys');
      if (!workspace.connected || workspace.page !== 'launch') return;
      launchKeySettings = settings;
      if (!settings.keys.some(key => key.id === keyId)) {
        keyId = settings.keys[0]?.id ?? '';
        if (method === 'key') resetRequest();
      }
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
    if (workspace.busy) return;
    publicHttpPort = workspace.domainSettings?.http_port ?? 80;
    internalOnly = false;
    dismissReceipt();
    resetRequest();
    method = 'key';
    keyId = '';
    launchKeySettings = null;
    templates = null;
    subnets = [];
    subnetId = '';
    navigate('launch');
    void loadTemplates();
    void loadLaunchKeys();
    void api('/api/instance-subnets').then(rows => {
      if (workspace.connected && workspace.page === 'launch') subnets = rows;
    }).catch(() => {});
  }

  return {
    get launchKeySettings() { return launchKeySettings; },
    get templates() { return templates; },
    get templateId() { return templateId; },
    set templateId(value) { templateId = value; },
    get selectedTemplate() { return selectedTemplate; },
    get subnets() { return subnets; },
    get subnetId() { return subnetId; },
    set subnetId(value) { subnetId = value; },
    get publishHttp() { return publishHttp; },
    set publishHttp(value) { publishHttp = value; },
    get internalOnly() { return internalOnly; },
    set internalOnly(value) { internalOnly = value; },
    get publicHttpPort() { return publicHttpPort; },
    set publicHttpPort(value) { publicHttpPort = value; },
    get name() { return name; },
    set name(value) { name = value; },
    get method() { return method; },
    set method(value) { method = value; },
    get keyId() { return keyId; },
    set keyId(value) { keyId = value; },
    get canSubmit() { return canSubmit; },
    get receipt() { return receipt; },
    create, launch, loadLaunchKeys, loadTemplates, resetRequest, dismissReceipt, checkReceipt
  };
}
