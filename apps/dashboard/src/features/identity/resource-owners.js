export const loadOwners = api => api('/api/settings/resource-owners');

export function ownerLabel(owner, t) {
  if (!owner) return '—';
  return owner.personal || owner.id === 'default' ? owner.name : `${t('Shared account')} · ${owner.name}`;
}

export const ownerName = (owners, id, t) => ownerLabel(owners.find(item => item.id === id), t);
