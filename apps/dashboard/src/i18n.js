import ko from './locales/ko.json';
import ja from './locales/ja.json';
import zh from './locales/zh-CN.json';

export const locales = {
  ko: '한국어',
  'zh-CN': '简体中文',
  ja: '日本語',
  en: 'English'
};

const messages = {
  ko,
  'zh-CN': zh,
  ja,
  en: {
    invalid_vks_node_spec: 'Check the node profile and the number of nodes to add.',
    vks_node_conflict: 'The nodes have changed. Refresh and try again.',
    vks_node_limit: 'The cluster would exceed the node limit. Add fewer nodes.',
    vks_node_not_found: 'Node not found in this cluster.',
    vks_phase_preflight: 'Preflight',
    vks_phase_bootstrap: 'Bootstrap',
    vks_phase_verify: 'Verification',
    vks_phase_complete: 'Complete',
    vks_operation_create: 'Create',
    vks_operation_update: 'Update',
    vks_operation_delete: 'Delete',
    vks_operation_recover: 'Recover',
    vks_state_queued: 'Queued',
    vks_state_running: 'Running',
    vks_state_failed: 'Failed',
    vks_state_succeeded: 'Succeeded',
    vks_host_registered: 'Verification required',
    vks_host_eligible: 'Eligible',
    vks_host_quarantined: 'Quarantined',
    vks_credential_issued: 'Active',
    vks_credential_revoked: 'Revoked',
    vks_credential_expired: 'Expired',
    vks_credential_failed: 'Failed',
    vks_patch_backing_up: 'Verifying backup',
    vks_patch_cancelled: 'Cancelled',
    vks_rollout_reverting: 'Reclaiming failed replacement',
    vks_rollout_failed: 'Node update failed',
    vks_rollout_replacement_failed: 'Replacement provisioning failed',
    vks_rollout_waiting: 'Waiting to replace nodes',
    vks_rollout_joining: 'Preparing replacement',
    vks_rollout_draining: 'Reclaiming previous node',
    vks_rollout_succeeded: 'Rollout complete',
    vks_rollout_cancelled: 'Cancelled',
    vks_rollout_replacement_not_confirmed: 'Waiting for current replacement readiness',
    vks_rollout_release_changed: 'Release or template requires review',
    vks_rollout_workers_not_confirmed: 'Waiting for current node readiness',
    vks_rollout_surge_budget_unavailable: 'Waiting for surge quota',
    vks_rollout_surge_address_unavailable: 'Waiting for a surge address',
    vks_patch_stage_drain: 'Draining the control plane',
    vks_patch_stage_upgrade: 'Updating the control plane',
    vks_patch_stage_restore: 'Restoring control plane scheduling',
    vks_patch_stage_workers: 'Replacing nodes',
    vks_patch_queued: 'Scheduled',
    vks_patch_prepared: 'Backup verified',
    vks_patch_inspecting: 'Applying or checking patch',
    vks_patch_succeeded: 'Patch verified',
    account_unavailable: 'Account settings are temporarily unavailable. Try again shortly.',
    invalid_origin: 'Invalid request origin.',
    sign_in_required: 'Sign in to VMOtter.',
    invalid_password_length: 'Use at least {min} characters and at most {max} bytes.',
    password_unchanged: 'Choose a password different from your current password.',
    password_rate_limited: 'Wait a moment before trying again.',
    incorrect_current_password: 'The current password is incorrect.'
  }
};

const preferenceKey = 'vmotter.locale';

export function initialLocale() {
  try {
    const saved = localStorage.getItem(preferenceKey);
    if (Object.hasOwn(locales, saved)) return saved;
  } catch {}
  for (const language of navigator.languages) {
    const primary = language.toLowerCase().split('-')[0];
    if (primary === 'zh') return 'zh-CN';
    if (Object.hasOwn(locales, primary)) return primary;
  }
  return 'en';
}

export function rememberLocale(locale) {
  try {
    localStorage.setItem(preferenceKey, locale);
  } catch {}
}

export function translate(locale, message, values = {}) {
  const catalog = messages[locale];
  const text = Object.hasOwn(catalog, message) ? catalog[message]
    : Object.hasOwn(messages.en, message) ? messages.en[message] : message;
  return text.replace(/\{(\w+)\}/g, (placeholder, key) => values[key] ?? placeholder);
}
