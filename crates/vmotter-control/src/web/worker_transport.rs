use super::*;

pub(super) async fn worker_command(
    config: &Config,
    worker: &Worker,
    args: &[&str],
    seconds: u64,
) -> Result<Vec<u8>> {
    worker_command_with_input(config, worker, args, seconds, None).await
}

pub(super) async fn worker_command_with_input(
    config: &Config,
    worker: &Worker,
    args: &[&str],
    seconds: u64,
    input: Option<&[u8]>,
) -> Result<Vec<u8>> {
    use std::process::Stdio;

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
    .kill_on_drop(true);
    let output = timeout(Duration::from_secs(seconds), async {
        if let Some(input) = input {
            let child = ssh
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            output_with_input(child, input).await
        } else {
            Ok(ssh.output().await?)
        }
    })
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

async fn output_with_input(
    mut child: tokio::process::Child,
    input: &[u8],
) -> Result<std::process::Output> {
    use tokio::io::AsyncWriteExt;

    let mut stdin = child.stdin.take().context("open worker standard input")?;
    let (output, sent) = tokio::join!(child.wait_with_output(), async move {
        let sent = stdin.write_all(input).await;
        // Worker policy commands read to EOF before applying the policy.
        drop(stdin);
        sent
    });
    let output = output?;
    if output.status.success() {
        sent?;
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    #[tokio::test]
    async fn closes_worker_input_before_waiting_for_policy_application() -> Result<()> {
        let child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let expected = b"managed bridge policy";
        let output = timeout(Duration::from_secs(2), output_with_input(child, expected)).await??;
        assert!(output.status.success());
        assert_eq!(output.stdout, expected);
        Ok(())
    }
}
