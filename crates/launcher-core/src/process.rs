//! Live child-process runner for game clients and dedicated servers with stdout/stderr log streaming.

use crate::console::{LogBuffer, LogLevel};
use crate::engine::LaunchCommand;
use anyhow::Result;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

pub struct RunningProcess {
    pub label: String,
    pub instance_id: String,
    pub started_at: Instant,
    child: Child,
}

/// Splits a command line into arguments, honoring single quotes, double quotes, and backslashes.
pub fn split_command_args(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else if c == '\\' && q == '"' {
                    match chars.next() {
                        Some(n @ ('"' | '\\')) => word.push(n),
                        Some(n) => {
                            word.push('\\');
                            word.push(n);
                        }
                        None => word.push('\\'),
                    }
                } else {
                    word.push(c);
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    started = true;
                }
                '\\' => {
                    if let Some(n) = chars.next() {
                        word.push(n);
                        started = true;
                    }
                }
                c if c.is_whitespace() => {
                    if started {
                        words.push(std::mem::take(&mut word));
                        started = false;
                    }
                }
                _ => {
                    word.push(c);
                    started = true;
                }
            },
        }
    }
    if started {
        words.push(word);
    }
    words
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
                let output = run_shell_command(pre_trimmed, &cmd.working_dir, &cmd.env)?;
                if let Ok(mut buf) = log_buffer.lock() {
                    for line in String::from_utf8_lossy(&output.stdout).lines() {
                        buf.push(LogLevel::Info, &label, format!("[pre-launch] {line}"));
                    }
                    for line in String::from_utf8_lossy(&output.stderr).lines() {
                        buf.push(LogLevel::Warn, &label, format!("[pre-launch] {line}"));
                    }
                }
                if !output.status.success() {
                    anyhow::bail!("Pre-launch command failed with status: {}", output.status);
                }
            }
        }

        let wrapper_parts = cmd
            .wrapper_command
            .as_deref()
            .map(split_command_args)
            .unwrap_or_default();

        let mut command = if let Some((wrapper_bin, rest)) = wrapper_parts.split_first() {
            let mut c = Command::new(wrapper_bin);
            c.args(rest);
            c.arg(&cmd.program);
            c.args(&cmd.args);
            c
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

        Ok(Self {
            instance_id: label.clone(),
            label,
            started_at: Instant::now(),
            child,
        })
    }

    pub fn try_wait(&mut self) -> Result<Option<ExitStatus>> {
        Ok(self.child.try_wait()?)
    }

    pub fn wait(&mut self) -> Result<ExitStatus> {
        Ok(self.child.wait()?)
    }

    pub fn elapsed_secs(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn stop(&mut self) -> Result<()> {
        if self.is_running() {
            self.child.kill()?;
        }
        let _ = self.child.wait();
        Ok(())
    }
}

fn run_shell_command(
    cmd_line: &str,
    working_dir: &std::path::Path,
    env: &std::collections::HashMap<String, String>,
) -> Result<Output> {
    #[cfg(target_os = "windows")]
    let output = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("cmd")
            .args(["/C", cmd_line])
            .current_dir(working_dir)
            .envs(env)
            .creation_flags(CREATE_NO_WINDOW)
            .output()?
    };

    #[cfg(not(target_os = "windows"))]
    let output = Command::new("/bin/sh")
        .args(["-c", cmd_line])
        .current_dir(working_dir)
        .envs(env)
        .output()?;

    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_quoted_wrapper_commands() {
        assert_eq!(
            split_command_args(r#"env "FOO=bar baz" 'arg two' nice\ 5"#),
            vec!["env", "FOO=bar baz", "arg two", "nice 5"]
        );
        assert!(split_command_args("   ").is_empty());
    }
}
