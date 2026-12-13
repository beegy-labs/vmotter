#[cfg(feature = "ssh-client")]
mod ssh;

use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand};
use sha2::{Digest, Sha256};
use std::{net::SocketAddr, path::PathBuf};
use uuid::Uuid;
use vmotter_worker::{DEFAULT_CPU_ALLOCATION_PERCENT, PowerAction, VmSize};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct InstanceTarget {
    name: String,
    #[arg(long)]
    storage: PathBuf,
}

#[derive(Subcommand)]
enum Command {
    /// Connect to a managed VM from a local OpenSSH client
    #[cfg(feature = "ssh-client")]
    Ssh {
        instance: String,
        #[arg(long)]
        console: String,
    },
    #[cfg(feature = "ssh-client")]
    #[command(hide = true)]
    SshProxy,
    /// Serve the management API and Svelte admin dashboard
    Serve {
        #[arg(long, default_value = "127.0.0.1:8088")]
        bind: SocketAddr,
        #[arg(long)]
        config: PathBuf,
        #[arg(long, default_value = "apps/dashboard/dist")]
        dashboard: PathBuf,
    },
    /// Read local libvirt inventory without a database
    Instances,
    /// Read network and disk counters for a local libvirt guest
    InstanceMetrics { uuid: Uuid },
    /// Report local capacity for new virtual machines
    Capacity {
        #[arg(long, default_value_t = DEFAULT_CPU_ALLOCATION_PERCENT)]
        cpu_allocation_percent: u16,
    },
    /// Report available bytes on the VM storage filesystem
    StorageFree {
        #[arg(long)]
        storage: PathBuf,
    },
    /// Reconcile Nginx and nftables rules from the VMOtter controller
    Edge {
        #[arg(long)]
        config: PathBuf,
        #[arg(long, conflicts_with = "initialize")]
        token_file: Option<PathBuf>,
        #[arg(long, required_unless_present = "token_file")]
        initialize: bool,
    },
    /// Provision a VM on this KVM host
    Create {
        name: String,
        #[arg(long)]
        image: PathBuf,
        #[arg(long)]
        image_sha256: Option<String>,
        #[arg(long)]
        storage: PathBuf,
        #[arg(long, default_value = "generic")]
        os_profile: String,
        /// Attach the VM to an active libvirt network
        #[arg(long)]
        network: Option<String>,
        /// Optionally attach the guest to the physical LAN DHCP network
        #[arg(long)]
        lan_network: Option<String>,
        /// Restrict guest traffic to the private network and this DHCP server
        #[arg(long, conflicts_with = "lan_network")]
        internal_only_gateway: Option<std::net::Ipv4Addr>,
        #[arg(long)]
        ssh_user_ca: Option<String>,
        #[arg(long, default_value_t = 0)]
        ssh_key_generation: i64,
        #[arg(long = "ssh-device-key")]
        ssh_device_keys: Vec<String>,
        #[arg(long, default_value_t = VmSize::default().vcpus)]
        vcpus: u32,
        #[arg(long, default_value_t = VmSize::default().memory_mib)]
        memory_mib: u32,
        #[arg(long, default_value_t = VmSize::default().root_disk_gib)]
        root_disk_gib: u32,
        #[arg(long, default_value_t = VmSize::default().data_disk_gib)]
        data_disk_gib: u32,
        #[arg(long, default_value_t = DEFAULT_CPU_ALLOCATION_PERCENT)]
        cpu_allocation_percent: u16,
    },
    /// Delete a locally managed VM and its disks after checking its UUID
    Delete {
        #[command(flatten)]
        target: InstanceTarget,
        #[arg(long)]
        uuid: Uuid,
    },
    /// Start a locally managed VM
    Start(InstanceTarget),
    /// Request a graceful shutdown and wait for the VM to stop
    Stop(InstanceTarget),
    /// Request a graceful guest reboot
    Reboot(InstanceTarget),
    /// Initialize the PostgreSQL job store
    InitDb,
    /// List recent PostgreSQL jobs
    Jobs,
    /// Record a create request without running it
    QueueCreate {
        #[arg(long)]
        request_id: Uuid,
        #[arg(long)]
        host: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        image: String,
    },
}

fn main() -> Result<()> {
    let output = match Cli::parse().command {
        #[cfg(feature = "ssh-client")]
        Command::Ssh { instance, console } => return ssh::connect(&console, &instance),
        #[cfg(feature = "ssh-client")]
        Command::SshProxy => return ssh::proxy(),
        Command::Serve {
            bind,
            config,
            dashboard,
        } => {
            return vmotter_control::serve(bind, &config, &dashboard);
        }
        Command::Instances => serde_json::to_value(vmotter_worker::instances()?)?,
        Command::InstanceMetrics { uuid } => {
            serde_json::to_value(vmotter_worker::instance_metrics(uuid)?)?
        }
        Command::Capacity {
            cpu_allocation_percent,
        } => serde_json::to_value(vmotter_worker::capacity_with_cpu_allocation(
            cpu_allocation_percent,
        )?)?,
        Command::StorageFree { storage } => {
            let output = std::process::Command::new("df")
                .args(["-Pk", "--"])
                .arg(storage.canonicalize()?)
                .output()?;
            anyhow::ensure!(output.status.success(), "df could not read the VM storage");
            let stdout = String::from_utf8(output.stdout)?;
            let available_kib: u64 = stdout.lines().last()
                .and_then(|line| line.split_whitespace().nth(3))
                .ok_or_else(|| anyhow::anyhow!("df did not report available space"))?
                .parse()?;
            serde_json::json!(available_kib.saturating_mul(1024))
        }
        Command::Edge {
            config,
            token_file,
            initialize,
        } => {
            if initialize {
                return vmotter_edge::initialize(&config);
            }
            return vmotter_edge::reconcile(&config, &token_file.expect("token file required"));
        }
        Command::Create {
            name,
            image,
            image_sha256,
            storage,
            os_profile,
            network,
            lan_network,
            internal_only_gateway,
            ssh_user_ca,
            ssh_key_generation,
            ssh_device_keys,
            vcpus,
            memory_mib,
            root_disk_gib,
            data_disk_gib,
            cpu_allocation_percent,
        } => {
            if let Some(expected) = image_sha256 {
                let mut file = std::fs::File::open(&image).context("open pinned worker image")?;
                let mut hash = Sha256::new();
                std::io::copy(&mut file, &mut hash).context("read pinned worker image")?;
                ensure!(
                    format!("{:x}", hash.finalize()) == expected,
                    "Worker image SHA-256 does not match the published release."
                );
            }
            serde_json::to_value(vmotter_worker::create_with_network_policy(
                &name,
                &image,
                &storage,
                &os_profile,
                network.as_deref(),
                VmSize {
                    vcpus,
                    memory_mib,
                    root_disk_gib,
                    data_disk_gib,
                },
                lan_network.as_deref(),
                cpu_allocation_percent,
                ssh_user_ca.as_deref(),
                ssh_key_generation,
                &ssh_device_keys,
                internal_only_gateway,
            )?)?
        }
        Command::Delete { target, uuid } => {
            vmotter_worker::delete(&target.name, &target.storage, uuid)?;
            return Ok(());
        }
        Command::Start(target) => run_power(target, PowerAction::Start)?,
        Command::Stop(target) => run_power(target, PowerAction::Stop)?,
        Command::Reboot(target) => run_power(target, PowerAction::Reboot)?,
        Command::InitDb => {
            vmotter_control::initialize()?;
            return Ok(());
        }
        Command::Jobs => serde_json::to_value(vmotter_control::list()?)?,
        Command::QueueCreate {
            request_id,
            host,
            name,
            image,
        } => serde_json::to_value(vmotter_control::queue_create(
            request_id, &host, &name, &image,
        )?)?,
    };
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

fn run_power(target: InstanceTarget, action: PowerAction) -> Result<serde_json::Value> {
    Ok(serde_json::to_value(vmotter_worker::power(
        &target.name,
        &target.storage,
        action,
    )?)?)
}
