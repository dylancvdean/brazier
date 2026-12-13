use std::{process::Stdio, time::Duration};

use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    time::timeout,
};

#[tokio::test]
async fn closing_the_desktop_pipe_exits_the_daemon_gracefully() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_brazierd"))
        .args(["--desktop", "--shutdown-on-stdin-close", "--data-dir"])
        .arg(directory.path())
        .env_remove("BRAZIER_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
    timeout(Duration::from_secs(30), async {
        while let Some(line) = stdout.next_line().await? {
            if line.starts_with("BRAZIER_READY ") {
                return Ok(());
            }
        }
        anyhow::bail!("daemon exited before announcing readiness")
    })
    .await??;

    drop(child.stdin.take());
    let status = timeout(Duration::from_secs(10), child.wait()).await??;
    assert!(status.success(), "daemon exited with {status}");
    Ok(())
}
