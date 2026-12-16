export function isWorker(node) {
  return node.worker ?? !node.master;
}

export function nodeRoles(node, t) {
  const roles = [];
  if (node.master) roles.push(t('Control plane'));
  if (isWorker(node)) roles.push(t('Kubernetes worker'));
  return roles.join(' · ') || '—';
}
