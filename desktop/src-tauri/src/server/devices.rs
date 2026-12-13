use super::GpuDevice;
use eyre::{bail, Context, Result};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const GPU_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

pub fn list_gpu_devices(binary_path: &Path) -> Result<Vec<GpuDevice>> {
    let mut cmd = Command::new(binary_path);
    cmd.args(["devices"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }

    let mut child = cmd.spawn().context("failed to run server devices")?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let stdout_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + GPU_PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait().context("failed to poll server devices")? {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                bail!(
                    "vibe-server devices timed out after {}s",
                    GPU_PROBE_TIMEOUT.as_secs()
                );
            }
            None => thread::sleep(Duration::from_millis(25)),
        }
    };

    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        bail!("vibe-server devices failed: {}", stderr.trim());
    }

    serde_json::from_slice(&stdout).context("failed to parse server devices output")
}
