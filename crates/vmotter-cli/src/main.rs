#[cfg(feature = "ssh-client")]
mod monitor;
#[cfg(feature = "ssh-client")]
mod ssh;
#[cfg(feature = "ssh-client")]
mod vks;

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
    /// Manage VKS clusters with a Console account
    #[cfg(feature = "ssh-client")]
    Vks(vks::ManagedVks),
    /// Plan or provision an independent Kubernetes cluster on dedicated inventory hosts
    VksCreate {
        #[arg(long)]
        inventory: PathBuf,
        #[arg(long)]
        state_dir: PathBuf,
        /// Resource owner UUID in the dedicated inventory
        #[arg(long, alias = "project")]
        owner: Uuid,
        #[arg(long)]
        cluster: Uuid,
        #[arg(long, default_value_t = 1)]
        workers: usize,
        #[arg(long, requires = "playbook")]
        apply: bool,
        #[arg(long, requires = "apply")]
        playbook: Option<PathBuf>,
    },
    /// Preview physical inventory and an existing guest subnet. Use --apply to register
    RegisterSite {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        inventory: PathBuf,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        role_bindings: Option<PathBuf>,
        #[arg(long, requires = "role_bindings")]
        dedicated_edge: Option<uuid::Uuid>,
        #[arg(long, requires = "role_bindings")]
        rotate_binding: Vec<uuid::Uuid>,
    },
    /// Check controller prerequisites and worker connectivity without provisioning
    Doctor {
        #[arg(long)]
        config: PathBuf,
        #[arg(long, default_value = "apps/dashboard/dist")]
        dashboard: PathBuf,
    },
    /// Serve the management API and Svelte admin dashboard
    Serve {
        #[arg(long, default_value = "127.0.0.1:8088")]
        bind: SocketAddr,
        #[arg(long)]
        config: PathBuf,
        #[arg(long, default_value = "apps/dashboard/dist")]
        dashboard: PathBuf,
    },
    /// Apply IPv4 port policy to a dedicated single-host bridge
    BridgePolicy {
        #[arg(long)]
        policy: PathBuf,
        #[arg(long)]
        check: bool,
        #[arg(long, conflicts_with = "check")]
        print_rules: bool,
        #[arg(long, conflicts_with_all = ["check", "print_rules"])]
        print_dhcp: bool,
    },
    /// Update an installed isolated bridge from a controller policy on standard input
    SyncIsolatedBridge { bridge: String },
    /// Apply an Edge-owned VXLAN bridge port policy supplied by the controller
    SyncOverlayBridge { bridge: String },
    /// Read the active DHCP lease for a reserved MAC on an isolated subnet
    IsolatedBridgeLease { bridge: String, mac: String },
    /// Verify or configure a private single-site VXLAN and report effective MTUs
    VxlanOverlay {
        #[arg(long)]
        profile: PathBuf,
        #[arg(long)]
        check: bool,
    },
    /// Read local libvirt inventory without a database
    Instances,
    /// Read network and disk counters for a local libvirt guest
    InstanceMetrics { uuid: Uuid },
    /// Query Monitor with a short-lived access token read from standard input
    #[cfg(feature = "ssh-client")]
    MonitorMetrics {
        job: Uuid,
        #[arg(long)]
        origin: String,
        #[arg(long)]
        history_hours: Option<u8>,
        /// Trust a PEM CA certificate for a private Monitor endpoint
        #[arg(long)]
        ca_certificate: Option<PathBuf>,
    },
    /// Compare legacy raw VM samples with a Monitor history response for the same window
    #[cfg(feature = "ssh-client")]
    MonitorCompare {
        #[arg(long)]
        legacy: PathBuf,
        #[arg(long)]
        monitor: PathBuf,
        #[arg(long)]
        from_ms: u64,
        #[arg(long)]
        to_ms: u64,
        #[arg(long, default_value_t = 5.0)]
        tolerance_percent: f64,
    },
    /// Check explicitly registered guest NICs on this host
    PortInventory {
        #[arg(long)]
        checks: String,
    },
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
    /// Route OpenSSH identification strings to approved guests
    EdgeSsh {
        #[arg(long)]
        config: PathBuf,
    },
    /// Route customer HTTPS names to verified VKS Gateways
    EdgeWebAlias {
        #[arg(long)]
        config: PathBuf,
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
        /// Attach one reserved port on a dedicated managed bridge
        #[arg(long, requires = "bridge_port", conflicts_with_all = ["network", "lan_network", "internal_only_gateway"])]
        bridge_policy: Option<PathBuf>,
        #[arg(long, requires = "bridge_policy")]
        bridge_port: Option<String>,
        /// Attach a separate libvirt management network alongside the managed bridge
        #[arg(long, requires = "bridge_policy", conflicts_with_all = ["network", "lan_network", "internal_only_gateway"])]
        management_network: Option<String>,
        /// Route one destination CIDR through a private management gateway
        #[arg(long, requires = "management_network")]
        management_route: Vec<vmotter_worker::ManagementRoute>,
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
        /// Read initial guest login settings as JSON from standard input.
        #[arg(long, conflicts_with_all = ["ssh_device_keys", "ssh_key_generation"])]
        initial_ssh_stdin: bool,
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
    /// Inspect a failed VKS worker against the original managed port reservation
    InspectFailedVksWorker {
        #[command(flatten)]
        target: InstanceTarget,
        #[arg(long)]
        bridge: String,
        #[arg(long)]
        tap: String,
        #[arg(long)]
        mac: String,
    },
    /// Start a locally managed VM
    Start(InstanceTarget),
    /// Restore and enable automatic startup for an identified Kubernetes worker VM
    EnsureWorkerRunning {
        #[command(flatten)]
        target: InstanceTarget,
        #[arg(long)]
        uuid: Uuid,
    },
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
        #[cfg(feature = "ssh-client")]
        Command::Vks(options) => options.run()?,
        Command::VksCreate { inventory, state_dir, owner, cluster, workers, playbook, .. } =>
            vmotter_control::provision_cluster(
                &inventory, &state_dir, owner, cluster, workers, playbook.as_deref(),
            )?,
        Command::RegisterSite {
            config,
            inventory,
            apply,
            role_bindings,
            dedicated_edge,
            rotate_binding,
        } => vmotter_control::register_site_with_bindings(
            &config, &inventory, apply, role_bindings.as_deref(), dedicated_edge, &rotate_binding,
        )?,
        Command::Doctor { config, dashboard } => {
            return vmotter_control::doctor(&config, &dashboard);
        }
        Command::Serve {
            bind,
            config,
            dashboard,
        } => {
            return vmotter_control::serve(bind, &config, &dashboard);
        }
        Command::BridgePolicy {
            policy,
            check,
            print_rules,
            print_dhcp,
        } => {
            if print_dhcp {
                print!("{}", vmotter_worker::render_bridge_dhcp(&policy)?);
                return Ok(());
            }
            if print_rules {
                print!("{}", vmotter_worker::render_bridge_policy(&policy)?);
                return Ok(());
            }
            return vmotter_worker::apply_bridge_policy(&policy, check);
        }
        Command::SyncIsolatedBridge { bridge } => {
            return vmotter_worker::sync_isolated_bridge(&bridge, std::io::stdin().lock());
        }
        Command::SyncOverlayBridge { bridge } => {
            return vmotter_worker::sync_overlay_bridge(&bridge, std::io::stdin().lock());
        }
        Command::IsolatedBridgeLease { bridge, mac } => {
            serde_json::to_value(vmotter_worker::isolated_bridge_lease(&bridge, &mac)?)?
        }
        Command::VxlanOverlay { profile, check } => {
            serde_json::to_value(vmotter_worker::configure_overlay(&profile, check)?)?
        }
        Command::Instances => serde_json::to_value(vmotter_worker::instances()?)?,
        Command::InstanceMetrics { uuid } => {
            serde_json::to_value(vmotter_worker::instance_metrics(uuid)?)?
        }
        #[cfg(feature = "ssh-client")]
        Command::MonitorMetrics {
            job,
            origin,
            history_hours,
            ca_certificate,
        } => {
            monitor::metrics(&origin, job, history_hours, ca_certificate.as_deref())?
        }
        #[cfg(feature = "ssh-client")]
        Command::MonitorCompare { legacy, monitor, from_ms, to_ms, tolerance_percent } =>
            return monitor::compare(&legacy, &monitor, from_ms, to_ms, tolerance_percent),
        Command::PortInventory { checks } => {
            let checks: Vec<vmotter_worker::PortCheck> = serde_json::from_str(&checks)?;
            serde_json::to_value(vmotter_worker::port_inventory(&checks)?)?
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
            let available_kib: u64 = stdout
                .lines()
                .last()
                .and_then(|line| line.split_whitespace().nth(3))
                .ok_or_else(|| anyhow::anyhow!("df did not report available space"))?
                .parse()?;
            serde_json::json!(available_kib.saturating_mul(1024))
        }
        Command::EdgeSsh { config } => return vmotter_edge::serve_ssh(&config),
        Command::EdgeWebAlias { config } => return vmotter_edge::serve_web_alias(&config),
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
            bridge_policy,
            bridge_port,
            management_network,
            management_route,
            storage,
            os_profile,
            network,
            lan_network,
            internal_only_gateway,
            ssh_user_ca,
            ssh_key_generation,
            ssh_device_keys,
            initial_ssh_stdin,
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
            let size = VmSize {
                vcpus,
                memory_mib,
                root_disk_gib,
                data_disk_gib,
            };
            let initial_ssh = if initial_ssh_stdin {
                use std::io::Read;
                let mut input = Vec::new();
                std::io::stdin().take(4097).read_to_end(&mut input)?;
                ensure!(input.len() <= 4096, "initial guest login settings are too large");
                Some(serde_json::from_slice(&input).ok().context("invalid initial guest login settings")?)
            } else {
                None
            };
            let bridge = bridge_policy.as_deref().zip(bridge_port.as_deref());
            serde_json::to_value(vmotter_worker::create_with_guest_login(
                &name,
                &image,
                &storage,
                &os_profile,
                management_network.as_deref().or(network.as_deref()),
                size,
                lan_network.as_deref(),
                cpu_allocation_percent,
                ssh_user_ca.as_deref(),
                ssh_key_generation,
                &ssh_device_keys,
                internal_only_gateway,
                bridge,
                management_network.as_ref().map(|_| management_route.as_slice()),
                initial_ssh,
            )?)?
        }
        Command::Delete { target, uuid } => {
            vmotter_worker::delete(&target.name, &target.storage, uuid)?;
            return Ok(());
        }
        Command::InspectFailedVksWorker { target, bridge, tap, mac } => serde_json::to_value(
            vmotter_worker::inspect_failed_vks_worker(&target.name, &target.storage, &bridge, &tap, &mac)?,
        )?,
        Command::Start(target) => run_power(target, PowerAction::Start)?,
        Command::EnsureWorkerRunning { target, uuid } => serde_json::to_value(
            vmotter_worker::ensure_worker_running(&target.name, &target.storage, uuid)?,
        )?,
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

#[test]
fn dedicated_inventory_preserves_the_previous_owner_argument() {
    let owner_id = Uuid::new_v4();
    let cluster_id = Uuid::new_v4();
    for option in ["--owner", "--project"] {
        let command = Cli::try_parse_from([
            "vmotter", "vks-create", "--inventory", "inventory", "--state-dir", "state",
            option, &owner_id.to_string(), "--cluster", &cluster_id.to_string(),
        ]).unwrap().command;
        assert!(matches!(command, Command::VksCreate { owner, cluster, .. }
            if owner == owner_id && cluster == cluster_id));
    }
    let help = Cli::try_parse_from(["vmotter", "vks-create", "--help"]).err().unwrap().to_string();
    assert!(help.contains("--owner") && !help.contains("--project"));
}
