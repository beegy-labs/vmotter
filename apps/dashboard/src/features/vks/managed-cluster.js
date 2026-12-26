const states = {
  unknown: 'Pending', provisioning: 'Provisioning in progress', ready: 'Ready',
  degraded: 'Needs attention', retiring: 'Deletion in progress', absent: 'Deletion recorded',
};

export function clusterStateLabel(state) {
  return states[state] ?? 'Unknown';
}

export function clusterPlacements(options) {
  // VPC identifies a network, not an extra level in the location hierarchy.
  const choices = options.map(option => ({
    ...option,
    key: [option.vpc_id, option.zone_id, option.version].join('/'),
    label: option.region + ' / ' + option.zone + ' · ' + option.version,
  }));
  const counts = new Map();
  for (const { label } of choices) counts.set(label, (counts.get(label) ?? 0) + 1);
  for (const choice of choices) {
    if (counts.get(choice.label) > 1) choice.label += ' · VPC ' + choice.vpc;
  }
  return choices;
}

export function nodeUpdates(inventory, profiles) {
  if (!inventory) return [];
  const byId = new Map(inventory.nodes.map(node => [node.id, node]));
  return inventory.updates.flatMap(update => {
    const nodes = update.node_ids.map(id => byId.get(id));
    if (!nodes.length || nodes.some(node => !node)) return [];
    const active = ['waiting', 'joining', 'draining', 'reverting'].includes(update.rollout?.state);
    const choices = !active && nodes.every(node => node.state === 'ready')
      ? profiles.filter(profile => profile.subnet_ids.includes(update.subnet_id)
        && profile.release_id !== update.release_id
        && ['vcpus', 'memory_mib', 'root_disk_gib', 'data_disk_gib'].every(key =>
          nodes.every(node => profile[key] === node[key])))
      : [];
    return { ...update, key: update.node_ids.join(','), nodes, active, choices };
  });
}
