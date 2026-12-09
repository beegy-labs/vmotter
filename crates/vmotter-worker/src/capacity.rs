use crate::inventory::virsh;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::fs;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct VmSize {
    pub vcpus: u32,
    pub memory_mib: u32,
}

impl Default for VmSize {
    fn default() -> Self {
        Self {
            vcpus: 2,
            memory_mib: 4096,
        }
    }
}

impl VmSize {
    pub fn validate(self) -> Result<()> {
        ensure!(
            self.vcpus > 0
                && self.vcpus <= i32::MAX as u32
                && self.memory_mib >= 1024
                && self.memory_mib <= i32::MAX as u32,
            "request at least 1 vCPU and 1 GiB of memory"
        );
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Capacity {
    pub total_vcpus: u32,
    pub total_memory_mib: u32,
    pub available_vcpus: u32,
    pub available_memory_mib: u32,
}

impl Capacity {
    pub fn fits(&self, size: VmSize) -> bool {
        size.vcpus <= self.available_vcpus && size.memory_mib <= self.available_memory_mib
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
    let cpu = virsh(&["nodeinfo"])?;
    let total_vcpus = u32::try_from(field(&cpu, "CPU(s)")?)?;
    let memory = fs::read_to_string("/proc/meminfo")?;
    let total_memory_mib = u32::try_from(field(&memory, "MemTotal")? / 1024)?;
    let available_memory_mib = u32::try_from(field(&memory, "MemAvailable")? / 1024)?;
    let mut reserved_vcpus: u32 = u32::from(total_vcpus > 2);
    let mut reserved_memory_mib: u32 = 2048;
    for domain in virsh(&["list", "--uuid"])?.split_whitespace() {
        let info = virsh(&["dominfo", domain])?;
        reserved_vcpus = reserved_vcpus.saturating_add(u32::try_from(field(&info, "CPU(s)")?)?);
        // Round up so guest allocations never release fractional MiB.
        let maximum_memory = field(&info, "Max memory")?.div_ceil(1024);
        reserved_memory_mib = reserved_memory_mib.saturating_add(u32::try_from(maximum_memory)?);
    }
    Ok(Capacity {
        total_vcpus,
        total_memory_mib,
        available_vcpus: total_vcpus.saturating_sub(reserved_vcpus),
        available_memory_mib: total_memory_mib
            .saturating_sub(reserved_memory_mib)
            .min(available_memory_mib.saturating_sub(2048)),
    })
}
