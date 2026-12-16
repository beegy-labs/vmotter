use crate::inventory::virsh;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::fs;

pub const MIN_CPU_ALLOCATION_PERCENT: u16 = 100;
pub const MAX_CPU_ALLOCATION_PERCENT: u16 = 200;
pub const DEFAULT_CPU_ALLOCATION_PERCENT: u16 = MIN_CPU_ALLOCATION_PERCENT;

pub fn validate_cpu_allocation_percent(percent: u16) -> Result<()> {
    ensure!(
        (MIN_CPU_ALLOCATION_PERCENT..=MAX_CPU_ALLOCATION_PERCENT).contains(&percent),
        "use a CPU allocation between {MIN_CPU_ALLOCATION_PERCENT} and {MAX_CPU_ALLOCATION_PERCENT} percent"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct VmSize {
    pub vcpus: u32,
    pub memory_mib: u32,
    pub root_disk_gib: u32,
    pub data_disk_gib: u32,
}

impl Default for VmSize {
    fn default() -> Self {
        Self {
            vcpus: 2,
            memory_mib: 4096,
            root_disk_gib: 24,
            data_disk_gib: 100,
        }
    }
}

impl VmSize {
    pub const MAX_VCPUS: u32 = i32::MAX as u32;
    pub const MIN_MEMORY_MIB: u32 = 1024;
    pub const MAX_MEMORY_MIB: u32 = i32::MAX as u32;
    pub const MIN_ROOT_DISK_GIB: u32 = 24;
    pub const MIN_DATA_DISK_GIB: u32 = 1;
    pub const MAX_DISK_GIB: u32 = 65536;

    pub fn validate(self) -> Result<()> {
        ensure!(
            self.vcpus > 0
                && self.vcpus <= Self::MAX_VCPUS
                && self.memory_mib >= Self::MIN_MEMORY_MIB
                && self.memory_mib <= Self::MAX_MEMORY_MIB,
            "request at least 1 vCPU and 1 GiB of memory"
        );
        ensure!(
            (Self::MIN_ROOT_DISK_GIB..=Self::MAX_DISK_GIB).contains(&self.root_disk_gib)
                && (Self::MIN_DATA_DISK_GIB..=Self::MAX_DISK_GIB).contains(&self.data_disk_gib),
            "use {}–{} GiB for the root disk and {}–{} GiB for the data disk",
            Self::MIN_ROOT_DISK_GIB,
            Self::MAX_DISK_GIB,
            Self::MIN_DATA_DISK_GIB,
            Self::MAX_DISK_GIB
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Capacity {
    pub total_vcpus: u32,
    pub usable_logical_cpus: u32,
    pub allocatable_vcpus: u32,
    pub allocated_vcpus: u32,
    pub available_instance_vcpus: u32,
    pub total_memory_mib: u32,
    pub available_vcpus: u32,
    pub available_memory_mib: u32,
}

impl Capacity {
    pub fn with_cpu_allocation_percent(&self, percent: u16) -> Result<Self> {
        let allocatable_vcpus = allocatable_cpu_budget(self.usable_logical_cpus, percent)?;
        let available_vcpus = allocatable_vcpus.saturating_sub(self.allocated_vcpus);
        Ok(Self {
            allocatable_vcpus,
            available_vcpus,
            available_instance_vcpus: available_vcpus.min(self.usable_logical_cpus),
            ..self.clone()
        })
    }

    pub fn fits(&self, size: VmSize) -> bool {
        size.vcpus <= self.available_instance_vcpus && size.memory_mib <= self.available_memory_mib
    }
}

fn field(source: &str, key: &str) -> Result<u64> {
    source
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find_map(|(name, value)| (name.trim() == key).then_some(value))
        .and_then(|value| value.split_whitespace().next())
        .and_then(|value| value.parse().ok())
        .with_context(|| format!("cannot read host capacity field {key}"))
}

pub fn capacity() -> Result<Capacity> {
    capacity_with_cpu_allocation(DEFAULT_CPU_ALLOCATION_PERCENT)
}

fn cpu_budget(total_vcpus: u32, percent: u16) -> Result<(u32, u32)> {
    let host_usable = total_vcpus.saturating_sub(u32::from(total_vcpus > 2));
    Ok((host_usable, allocatable_cpu_budget(host_usable, percent)?))
}

fn allocatable_cpu_budget(usable: u32, percent: u16) -> Result<u32> {
    validate_cpu_allocation_percent(percent)?;
    Ok(u32::try_from(u64::from(usable) * u64::from(percent) / 100)?)
}

pub fn capacity_with_cpu_allocation(cpu_allocation_percent: u16) -> Result<Capacity> {
    let cpu = virsh(&["nodeinfo"])?;
    let total_vcpus = u32::try_from(field(&cpu, "CPU(s)")?)?;
    let (host_usable_vcpus, allocatable_vcpus) = cpu_budget(total_vcpus, cpu_allocation_percent)?;
    let memory = fs::read_to_string("/proc/meminfo")?;
    let total_memory_mib = u32::try_from(field(&memory, "MemTotal")? / 1024)?;
    let available_memory_mib = u32::try_from(field(&memory, "MemAvailable")? / 1024)?;
    let mut allocated_vcpus: u32 = 0;
    let mut reserved_memory_mib: u32 = 2048;
    let active = virsh(&["list", "--uuid"])?;
    let active: std::collections::HashSet<_> = active.split_whitespace().collect();
    for domain in virsh(&["list", "--all", "--uuid"])?.split_whitespace() {
        let info = virsh(&["dominfo", domain])?;
        allocated_vcpus = allocated_vcpus.saturating_add(u32::try_from(field(&info, "CPU(s)")?)?);
        if active.contains(domain) {
            // Round up so guest allocations never release fractional MiB.
            let maximum_memory = field(&info, "Max memory")?.div_ceil(1024);
            reserved_memory_mib =
                reserved_memory_mib.saturating_add(u32::try_from(maximum_memory)?);
        }
    }
    let available_vcpus = allocatable_vcpus.saturating_sub(allocated_vcpus);
    Ok(Capacity {
        total_vcpus,
        usable_logical_cpus: host_usable_vcpus,
        allocatable_vcpus,
        allocated_vcpus,
        available_instance_vcpus: available_vcpus.min(host_usable_vcpus),
        total_memory_mib,
        available_vcpus,
        available_memory_mib: total_memory_mib
            .saturating_sub(reserved_memory_mib)
            .min(available_memory_mib.saturating_sub(2048)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_cpu_allocation_after_the_host_reserve() {
        assert_eq!(cpu_budget(16, 100).unwrap(), (15, 15));
        assert_eq!(cpu_budget(16, 150).unwrap(), (15, 22));
        assert_eq!(cpu_budget(16, 200).unwrap(), (15, 30));
        assert_eq!(cpu_budget(2, 150).unwrap(), (2, 3));
        assert!(cpu_budget(16, 201).is_err());
    }
}
