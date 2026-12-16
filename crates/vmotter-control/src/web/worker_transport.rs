use super::*;

pub(super) async fn worker_command(
    config: &Config,
    worker: &Worker,
    args: &[&str],
    seconds: u64,
) -> Result<Vec<u8>> {
    let binary = worker
        .binary
        .to_str()
        .context("invalid worker binary path")?;
    let mut argv = if worker.sudo {
        vec!["sudo", "-n", "--", binary]
    } else {
        vec![binary]
    };
    argv.extend_from_slice(args);
    let command = argv
        .into_iter()
        .map(|value| format!("'{}'", value.replace('\'', "'\"'\"'")))
        .collect::<Vec<_>>()
        .join(" ");
    let mut ssh = Command::new("ssh");
    if let Some(path) = &config.ssh_config {
        ssh.arg("-F").arg(path);
    }
    let output = timeout(
        Duration::from_secs(seconds),
        ssh.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ConnectTimeout=8",
            "--",
            &worker.ssh_target,
            &command,
        ])
        .kill_on_drop(true)
        .output(),
    )
    .await
    .context("worker command timed out")??;
    ensure!(
        output.status.success(),
        "worker returned {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}
