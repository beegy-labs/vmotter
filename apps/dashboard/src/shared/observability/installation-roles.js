export const installationRoles = Object.freeze({
  controller: 'Master',
  edge: 'Edge',
  compute: 'Node'
});

export const installationTitle = 'Infrastructure overview';

export function installationRole(role, t) {
  return t(installationRoles[role] ?? role);
}
