export const installationRoles = Object.freeze({
  controller: 'Master',
  edge: 'Edge',
  compute: 'Node'
});

export const installationTitle = 'Installation overview';

export function installationRole(role, t) {
  return t(installationRoles[role] ?? role);
}
