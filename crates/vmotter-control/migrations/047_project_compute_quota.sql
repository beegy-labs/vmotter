CREATE TABLE IF NOT EXISTS vmotter.project_compute_quotas (
    project_id text PRIMARY KEY REFERENCES vmotter.projects(id),
    vm_limit bigint CHECK (vm_limit >= 0),
    vcpu_limit bigint CHECK (vcpu_limit >= 0),
    memory_mib_limit bigint CHECK (memory_mib_limit >= 0),
    storage_gib_limit bigint CHECK (storage_gib_limit >= 0)
);
