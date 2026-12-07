//! Live child-process runner for game clients and dedicated servers with stdout/stderr log streaming.

use crate::console::{LogBuffer, LogLevel};
use crate::engine::LaunchCommand;
use anyhow::Result;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

pub struct RunningProcess {
    pub label: String,
    child: Child,
}

impl RunningProcess {
    /// Spawns a [`LaunchCommand`] (running any `pre_launch_command` first and applying any wrapper),
    /// streaming `stdout` and `stderr` into the shared `log_buffer`.
    pub fn spawn(
        label: impl Into<String>,
        cmd: &LaunchCommand,
        log_buffer: Arc<Mutex<LogBuffer>>,
    ) -> Result<Self> {
        let label = label.into();
        std::fs::create_dir_all(&cmd.working_dir)?;

        if let Some(pre) = &cmd.pre_launch_command {
            let pre_trimmed = pre.trim();
            if !pre_trimmed.is_empty() {
                if let Ok(mut buf) = log_buffer.lock() {
                    buf.push(LogLevel::Info, &label, format!("Running pre-launch: {pre_trimmed}"));
                }
                let status = run_shell_command(pre_trimmed, &cmd.working_dir)?;
                if !status.success() {
                    anyhow::bail!("Pre-launch command failed with status: {status}");
                }
            }
        }

        let mut command = if let Some(wrapper) = &cmd.wrapper_command {
            let mut parts = wrapper.split_whitespace();
            if let Some(wrapper_bin) = parts.next() {
                let mut c = Command::new(wrapper_bin);
                for arg in parts {
                    c.arg(arg);
                }
                c.arg(&cmd.program);
                c.args(&cmd.args);
                c
            } else {
                let mut c = Command::new(&cmd.program);
                c.args(&cmd.args);
                c
            }
        } else {
            let mut c = Command::new(&cmd.program);
            c.args(&cmd.args);
            c
        };

        command
            .current_dir(&cmd.working_dir)
            .envs(&cmd.env)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = command.spawn().map_err(|e| {
            anyhow::anyhow!(
                "Could not start '{}' ({e}). Install or import the engine binary first.",
                cmd.program.display()
            )
        })?;

        if let Some(stdout) = child.stdout.take() {
            let buf = Arc::clone(&log_buffer);
            let src = label.clone();
            thread::spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines().map_while(Result::ok) {
                    if let Ok(mut b) = buf.lock() {
                        b.push(LogLevel::Info, &src, line);
                    }
                }
            });
        }

        if let Some(stderr) = child.stderr.take() {
            let buf = Arc::clone(&log_buffer);
            let src = label.clone();
            thread::spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines().map_while(Result::ok) {
                    if let Ok(mut b) = buf.lock() {
                        b.push(LogLevel::Warn, &src, line);
                    }
                }
            });
        }

        if let Ok(mut buf) = log_buffer.lock() {
            buf.push(
                LogLevel::Info,
                &label,
                format!("Started process PID {} ({})", child.id(), cmd.program.display()),
            );
        }

        Ok(Self { label, child })
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn stop(&mut self) -> Result<()> {
        self.child.kill()?;
        let _ = self.child.wait();
        Ok(())
    }
}

fn run_shell_command(cmd_line: &str, working_dir: &std::path::Path) -> Result<std::process::ExitStatus> {
    #[cfg(target_os = "windows")]
    let status = Command::new("cmd")
        .args(["/C", cmd_line])
        .current_dir(working_dir)
        .status()?;

    #[cfg(not(target_os = "windows"))]
    let status = Command::new("/bin/sh")
        .args(["-c", cmd_line])
        .current_dir(working_dir)
        .status()?;

    Ok(status)
}
