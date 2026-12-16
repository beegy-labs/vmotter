const statuses = { queued: 'Queued', running: 'Provisioning', succeeded: 'Ready', failed: 'Failed' };
export function instanceState(job) {
  if (job.deletion_state === 'deleted') return 'Deleted';
  if (job.deletion_state === 'failed') return 'Deletion failed';
  if (job.deletion_state) return 'Deleting';
  return statuses[job.status] ?? job.status;
}
