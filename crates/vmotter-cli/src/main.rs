use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use std::{net::SocketAddr, path::PathBuf};
use uuid::Uuid;
use vmotter_worker::PowerAction;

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
    /// Provision a VM on this KVM host
    Create {
        name: String,
        #[arg(long)]
        image: PathBuf,
        #[arg(long)]
        storage: PathBuf,
        #[arg(long, default_value = "generic")]
        os_profile: String,
        /// Attach the VM to an active libvirt network
        #[arg(long)]
        network: Option<String>,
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
        Command::Serve {
            bind,
            config,
            dashboard,
        } => {
            return vmotter_control::serve(bind, &config, &dashboard);
        }
        Command::Instances => serde_json::to_value(vmotter_worker::instances()?)?,
        Command::Create {
            name,
            image,
            storage,
            os_profile,
            network,
        } => serde_json::to_value(vmotter_worker::create(
            &name,
            &image,
            &storage,
            &os_profile,
            network.as_deref(),
        )?)?,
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
