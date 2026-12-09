//! Contract-2 protocol client for `cargo-sunrise-mod` / `cargo-horizon-mod` (`native-check` and `native-build`).

use super::{NativeBuildCancellation, NativeTarget};
use super::sdk::SdkPackagePaths;
use super::toolchain::ManagedToolchain;
use crate::console::{LogBuffer, LogLevel};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

pub const CONTRACT: u32 = 2;
const MAX_STDERR_BYTES: usize = 16 * 1024;
const EXIT_DRAIN_GRACE: Duration = Duration::from_millis(750);
const POLL_INTERVAL: Duration = Duration::from_millis(20);

pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckRoute {
    PrebuiltApi,
    Prebuilt,
}

impl CheckRoute {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PrebuiltApi => "prebuilt-api",
            Self::Prebuilt => "prebuilt",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckNeed {
    Surface,
    BuildData,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NoListReason {
    #[serde(rename = "hook-versions", alias = "game-code")]
    OlderTool,
    NewerSchema,
    Missing,
    Unreadable,
    OtherBuild,
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MisfitChange {
    Removed,
    Changed,
    LostImpl(String),
    Fields { gained: Vec<String>, at: String },
    Version { named: u64, now: u64 },
    NotBuildable { at: String },
    Path(String),
    Route { from: String, owner: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Misfit {
    pub id: String,
    pub change: serde_json::Value,
}

impl Misfit {
    pub fn describe(&self) -> String {
        if let Ok(parsed) = serde_json::from_value::<MisfitChange>(self.change.clone()) {
            let what = match parsed {
                MisfitChange::Removed => "removed".to_string(),
                MisfitChange::Changed => "changed".to_string(),
                MisfitChange::LostImpl(t) => format!("lost impl {t}"),
                MisfitChange::Fields { gained, at } => {
                    format!("fields gained [{}] at {at}", gained.join(", "))
                }
                MisfitChange::Version { named, now } => {
                    format!("version mismatch (mod uses {named}, build has {now})")
                }
                MisfitChange::NotBuildable { at } => format!("not buildable at {at}"),
                MisfitChange::Path(p) => format!("path changed to {p}"),
                MisfitChange::Route { from, owner } => {
                    format!("route changed from {from} ({owner})")
                }
            };
            format!("{} ({what})", self.id)
        } else {
            format!("{} ({})", self.id, self.change)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum CheckVerdict {
    MadeFor,
    Fits {
        made_for: String,
    },
    Exact {
        made_for: String,
        why: String,
    },
    NoList {
        made_for: String,
        #[serde(default)]
        why: Option<NoListReason>,
    },
    DoesNotFit {
        made_for: String,
        #[serde(default)]
        misfits: Vec<Misfit>,
    },
}

impl CheckVerdict {
    pub fn is_usable(&self) -> bool {
        matches!(self, Self::MadeFor | Self::Fits { .. })
    }

    pub fn summary(&self) -> String {
        match self {
            Self::MadeFor => "Made for this build".into(),
            Self::Fits { made_for } => format!("Compatible (built for {made_for}, API fits)"),
            Self::Exact { made_for, why } => {
                format!("Requires exact build {made_for} ({why})")
            }
            Self::NoList { made_for, why } => match why {
                Some(NoListReason::OlderTool) => {
                    format!("Made for {made_for}; needs repack with a newer mod tool")
                }
                Some(NoListReason::NewerSchema) => {
                    format!("Made for {made_for}; uses a newer compatibility schema")
                }
                _ => format!("Made for {made_for}; compatibility list unavailable"),
            },
            Self::DoesNotFit { made_for, misfits } => {
                let items: Vec<String> = misfits.iter().take(4).map(Misfit::describe).collect();
                if items.is_empty() {
                    format!("Incompatible with this build (made for {made_for})")
                } else {
                    format!("Incompatible (made for {made_for}): {}", items.join("; "))
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CheckedMod {
    pub id: String,
    #[serde(default)]
    pub refusal: Option<String>,
    #[serde(default)]
    pub verdict: Option<CheckVerdict>,
    #[serde(default)]
    pub needs: Option<CheckNeed>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CheckedReply {
    pub contract: Option<u32>,
    #[serde(default)]
    pub route: Option<CheckRoute>,
    #[serde(default)]
    pub mods: Vec<CheckedMod>,
}

#[derive(Clone, Debug, Serialize)]
struct NativeCheckPlan {
    contract: u32,
    mods: PathBuf,
    build: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    surface: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    build_data: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize)]
struct PlanToolchain {
    dir: PathBuf,
    target: String,
    cargo_home: PathBuf,
    cargo_config: Vec<String>,
    c_bin: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize)]
struct PlanPackage {
    runtime: PathBuf,
    api: PathBuf,
    engine: PathBuf,
}

#[derive(Clone, Debug, Serialize)]
struct NativeLockPlan {
    contract: u32,
    work: PathBuf,
    toolchain: PlanToolchain,
    mods: PathBuf,
    update: bool,
}

#[derive(Clone, Debug, Serialize)]
struct NativeBuildPlan {
    contract: u32,
    work: PathBuf,
    toolchain: PlanToolchain,
    package: PlanPackage,
    mods: PathBuf,
    target: &'static str,
    mixins_from_source: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageFileEntry {
    pub source: PathBuf,
    pub relative: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LibraryKind {
    Mod,
    Patch,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryRecord {
    pub file: String,
    pub sha256: String,
    pub kind: LibraryKind,
    #[serde(rename = "mod")]
    pub mod_id: String,
    pub identity: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BlameKind {
    Compile,
    BuildScript,
    Features,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct BuildBlame {
    #[serde(rename = "mod")]
    pub mod_id: String,
    pub kind: BlameKind,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
enum BuildEvent {
    Mod {
        id: String,
        done: usize,
        total: usize,
    },
    Consent {
        #[serde(default)]
        added_crates: usize,
        #[serde(default)]
        build_scripts: Vec<String>,
        #[serde(default)]
        proc_macros: Vec<String>,
    },
    Built {
        route: CheckRoute,
        binary: PathBuf,
        libraries: Vec<PathBuf>,
        #[serde(default)]
        packages: Vec<PackageFileEntry>,
        #[serde(default)]
        records: Vec<LibraryRecord>,
        mods: Vec<String>,
        #[serde(default)]
        internals: BTreeMap<String, serde_json::Value>,
        #[serde(default)]
        mixins: String,
    },
    Failed {
        error: String,
        #[serde(default)]
        blame: Option<BuildBlame>,
    },
}

#[derive(Clone, Debug)]
pub struct BuiltArtifact {
    pub route: CheckRoute,
    pub binary: PathBuf,
    pub libraries: Vec<PathBuf>,
    pub packages: Vec<PackageFileEntry>,
    pub records: Vec<LibraryRecord>,
    pub mods: Vec<String>,
    pub internals: BTreeMap<String, serde_json::Value>,
    pub mixins: String,
}

#[derive(Debug)]
pub struct NativeToolError {
    pub message: String,
    pub blame: Option<BuildBlame>,
}

impl std::fmt::Display for NativeToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for NativeToolError {}

fn spawn_tail_reader<R: std::io::Read + Send + 'static>(stream: R) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut lines = VecDeque::new();
        let mut bytes = 0usize;
        let reader = BufReader::new(stream);
        for line in reader.split(b'\n').map_while(Result::ok) {
            let s = String::from_utf8_lossy(&line).trim_end().to_string();
            bytes += s.len() + 1;
            lines.push_back(s);
            while bytes > MAX_STDERR_BYTES {
                bytes -= lines.pop_front().map_or(0, |l| l.len() + 1);
            }
        }
        let _ = tx.send(Vec::from(lines).join("\n"));
    });
    rx
}

fn spawn_line_reader<R: std::io::Read + Send + 'static>(
    stream: R,
) -> mpsc::Receiver<std::io::Result<String>> {
    let (tx, rx) = mpsc::sync_channel(32);
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines() {
            let is_err = line.is_err();
            if tx.send(line).is_err() || is_err {
                break;
            }
        }
    });
    rx
}

fn read_next_line_cancellable(
    child: &mut Child,
    rx: &mpsc::Receiver<std::io::Result<String>>,
    deadline: &mut Option<Instant>,
    cancel: &NativeBuildCancellation,
) -> Result<Option<String>> {
    loop {
        if deadline.is_none() && child.try_wait()?.is_some() {
            *deadline = Some(Instant::now() + EXIT_DRAIN_GRACE);
        }
        if let Err(err) = cancel.check() {
            if deadline.is_none() {
                let _ = child.kill();
            }
            return Err(err);
        }
        if deadline.is_some_and(|at| Instant::now() >= at) {
            bail!("Native build tool exited while stdout remained open");
        }
        match rx.recv_timeout(POLL_INTERVAL) {
            Ok(Ok(line)) => return Ok(Some(line)),
            Ok(Err(e)) => return Err(e.into()),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

fn push_console(console: &Arc<Mutex<LogBuffer>>, level: LogLevel, msg: impl Into<String>) {
    if let Ok(mut buf) = console.lock() {
        buf.push(level, "native-build", msg);
    }
}

fn log_stderr_tail(console: &Arc<Mutex<LogBuffer>>, tail: &str) {
    if tail.trim().is_empty() {
        return;
    }
    for line in tail.lines() {
        push_console(console, LogLevel::Warn, line);
    }
}

fn format_exit_error(code: Option<i32>) -> String {
    match code {
        Some(3) => "This launcher is too old for the SDK's native build tool (contract mismatch). Update the launcher.".into(),
        Some(2) => "The native build tool rejected the launcher's request plan (exit code 2). Check Console output.".into(),
        Some(c) => format!("The native build tool exited unexpectedly with code {c}. Check Console output."),
        None => "The native build tool was terminated by a signal.".into(),
    }
}

pub fn run_native_check(
    program: &Path,
    mods_dir: &Path,
    commit: &str,
    surface: Option<&Path>,
    build_data: Option<&Path>,
    cancel: &NativeBuildCancellation,
    console: &Arc<Mutex<LogBuffer>>,
) -> Result<CheckedReply> {
    cancel.check()?;
    let plan = NativeCheckPlan {
        contract: CONTRACT,
        mods: strip_verbatim_prefix(mods_dir),
        build: commit.to_string(),
        surface: surface.map(strip_verbatim_prefix),
        build_data: build_data.map(strip_verbatim_prefix),
    };
    let plan_json = serde_json::to_string(&plan)?;

    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.arg("native-check")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("Failed to launch native build tool {}", program.display()))?;
    let _pid_guard = cancel.track_pid(child.id())?;

    if let Some(mut stdin) = child.stdin.take() {
        writeln!(stdin, "{plan_json}")?;
    }

    let stdout_rx = spawn_line_reader(child.stdout.take().expect("stdout piped"));
    let stderr_rx = spawn_tail_reader(child.stderr.take().expect("stderr piped"));
    let mut deadline = None;
    let mut first_line = None;
    let mut extra_lines = false;

    while let Some(line) = read_next_line_cancellable(&mut child, &stdout_rx, &mut deadline, cancel)? {
        if !line.trim().is_empty() {
            if first_line.is_some() {
                extra_lines = true;
            } else {
                first_line = Some(line);
            }
        }
    }

    let status = child.wait()?;
    drop(_pid_guard);
    let stderr_tail = stderr_rx.recv_timeout(EXIT_DRAIN_GRACE).unwrap_or_default();
    cancel.check()?;

    if extra_lines {
        log_stderr_tail(console, &stderr_tail);
        bail!("Native build tool returned multiple lines for native-check");
    }

    let Some(line) = first_line else {
        log_stderr_tail(console, &stderr_tail);
        if status.code() == Some(2) || status.code() == Some(3) {
            bail!("{}", format_exit_error(status.code()));
        }
        bail!(
            "SDK native build tool {} is too old for contract {CONTRACT} (no native-check reply)",
            program.display()
        );
    };

    let val: serde_json::Value = serde_json::from_str(&line)
        .context("Failed to parse JSON reply from native-check")?;
    if status.code() == Some(1) || val.get("error").is_some() {
        log_stderr_tail(console, &stderr_tail);
        let msg = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .unwrap_or(&line);
        bail!("native-check failed: {msg}");
    }
    if !status.success() {
        log_stderr_tail(console, &stderr_tail);
        bail!("{}", format_exit_error(status.code()));
    }

    if !val.is_object() {
        bail!("Native build tool returned a non-object native-check reply");
    }
    if val.get("route").is_none() {
        bail!(
            "SDK native build tool {} is too old for this launcher (missing 'route' field in native-check reply)",
            program.display()
        );
    }
    let reply: CheckedReply = serde_json::from_value(val)
        .context("Failed to decode native-check reply structure")?;
    if reply.contract != Some(CONTRACT) {
        bail!(
            "Native build tool spoke contract {:?}, expected {CONTRACT}",
            reply.contract
        );
    }
    validate_checked_reply(&reply)?;
    Ok(reply)
}

fn validate_checked_reply(reply: &CheckedReply) -> Result<()> {
    let mut seen_ids = std::collections::HashSet::with_capacity(reply.mods.len());
    let mut any_needs = false;
    let mut any_usable = false;
    for row in &reply.mods {
        if row.id.trim().is_empty() || !seen_ids.insert(row.id.as_str()) {
            bail!("native-check reply contained missing or duplicate mod id '{}'", row.id);
        }
        let populated = usize::from(row.refusal.is_some())
            + usize::from(row.verdict.is_some())
            + usize::from(row.needs.is_some());
        if populated != 1 {
            bail!(
                "native-check reply for mod '{}' must set exactly one of refusal, verdict, or needs (got {populated})",
                row.id
            );
        }
        if row.needs.is_some() {
            any_needs = true;
        }
        if row.verdict.as_ref().is_some_and(CheckVerdict::is_usable) {
            any_usable = true;
        }
    }
    if !any_needs && reply.route.is_some() != any_usable {
        bail!(
            "native-check reply is inconsistent: route={:?} but usable_mods={any_usable}",
            reply.route
        );
    }
    Ok(())
}

/// Generates a `Cargo.lock` inside a staged mod directory (`mod_dir`) when the mod package or
/// source directory does not carry one yet, matching the original launcher's `native-lock` step.
#[allow(clippy::too_many_arguments)]
pub fn run_native_lock(
    program: &Path,
    toolchain: &ManagedToolchain,
    work_root: &Path,
    cargo_home: &Path,
    tmp_dir: &Path,
    mod_dir: &Path,
    update: bool,
    cancel: &NativeBuildCancellation,
    console: &Arc<Mutex<LogBuffer>>,
) -> Result<()> {
    cancel.check()?;
    let plan = NativeLockPlan {
        contract: CONTRACT,
        work: strip_verbatim_prefix(work_root),
        toolchain: PlanToolchain {
            dir: strip_verbatim_prefix(&toolchain.dir),
            target: toolchain.target.to_string(),
            cargo_home: strip_verbatim_prefix(cargo_home),
            cargo_config: toolchain.cargo_config(),
            c_bin: toolchain.c_bin().map(|p| strip_verbatim_prefix(&p)),
        },
        mods: strip_verbatim_prefix(mod_dir),
        update,
    };
    let plan_json = serde_json::to_string(&plan)?;

    let _ = std::fs::create_dir_all(work_root);
    let mut cmd = toolchain.configure_command(program, cargo_home, tmp_dir);
    cmd.arg("native-lock")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("Failed to launch native build tool {}", program.display()))?;
    let _pid_guard = cancel.track_pid(child.id())?;

    if let Some(mut stdin) = child.stdin.take() {
        writeln!(stdin, "{plan_json}")?;
    }

    let stdout_rx = spawn_line_reader(child.stdout.take().expect("stdout piped"));
    let stderr_rx = spawn_tail_reader(child.stderr.take().expect("stderr piped"));
    let mut deadline = None;
    let mut first_line = None;
    let mut extra_lines = false;

    while let Some(line) = read_next_line_cancellable(&mut child, &stdout_rx, &mut deadline, cancel)? {
        if !line.trim().is_empty() {
            if first_line.is_some() {
                extra_lines = true;
            } else {
                first_line = Some(line);
            }
        }
    }

    let status = child.wait()?;
    drop(_pid_guard);
    let stderr_tail = stderr_rx.recv_timeout(EXIT_DRAIN_GRACE).unwrap_or_default();
    cancel.check()?;

    if extra_lines {
        log_stderr_tail(console, &stderr_tail);
        bail!("Native build tool returned multiple lines for native-lock");
    }

    let Some(line) = first_line else {
        log_stderr_tail(console, &stderr_tail);
        if status.code() == Some(2) || status.code() == Some(3) {
            bail!("{}", format_exit_error(status.code()));
        }
        bail!(
            "SDK native build tool {} is too old for contract {CONTRACT} (no native-lock reply)",
            program.display()
        );
    };

    let val: serde_json::Value = serde_json::from_str(&line)
        .context("Failed to parse JSON reply from native-lock")?;
    if !val.is_object() {
        log_stderr_tail(console, &stderr_tail);
        bail!("Native build tool returned a non-object native-lock reply");
    }
    if status.code() == Some(1) || val.get("error").is_some() {
        log_stderr_tail(console, &stderr_tail);
        let msg = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .unwrap_or(&line);
        bail!("native-lock failed: {msg}");
    }
    if !status.success() {
        log_stderr_tail(console, &stderr_tail);
        bail!("{}", format_exit_error(status.code()));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn run_native_build(
    program: &Path,
    toolchain: &ManagedToolchain,
    work_dir: &Path,
    cargo_home: &Path,
    tmp_dir: &Path,
    package: &SdkPackagePaths,
    mods_dir: &Path,
    target: NativeTarget,
    mixins_from_source: bool,
    cancel: &NativeBuildCancellation,
    on_mod: &dyn Fn(&str, usize, usize),
    console: &Arc<Mutex<LogBuffer>>,
) -> std::result::Result<BuiltArtifact, NativeToolError> {
    if let Err(e) = cancel.check() {
        return Err(NativeToolError {
            message: e.to_string(),
            blame: None,
        });
    }

    let plan = NativeBuildPlan {
        contract: CONTRACT,
        work: strip_verbatim_prefix(work_dir),
        toolchain: PlanToolchain {
            dir: strip_verbatim_prefix(&toolchain.dir),
            target: toolchain.target.to_string(),
            cargo_home: strip_verbatim_prefix(cargo_home),
            cargo_config: toolchain.cargo_config(),
            c_bin: toolchain.c_bin().map(|p| strip_verbatim_prefix(&p)),
        },
        package: PlanPackage {
            runtime: strip_verbatim_prefix(&package.runtime),
            api: strip_verbatim_prefix(&package.api),
            engine: strip_verbatim_prefix(&package.engine),
        },
        mods: strip_verbatim_prefix(mods_dir),
        target: target.as_str(),
        mixins_from_source,
    };
    let plan_json = serde_json::to_string(&plan).map_err(|e| NativeToolError {
        message: format!("Failed to serialize native-build plan: {e}"),
        blame: None,
    })?;

    let _ = std::fs::create_dir_all(work_dir);
    let stale_log = work_dir.join("build.log");
    if let Ok(meta) = std::fs::symlink_metadata(&stale_log)
        && meta.is_file()
        && !meta.file_type().is_symlink()
    {
        let _ = std::fs::remove_file(&stale_log);
    }
    let mut cmd = toolchain.configure_command(program, cargo_home, tmp_dir);
    cmd.arg("native-build")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| NativeToolError {
        message: format!("Failed to spawn native build tool {}: {e}", program.display()),
        blame: None,
    })?;
    let pid_guard = match cancel.track_pid(child.id()) {
        Ok(g) => g,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(NativeToolError {
                message: e.to_string(),
                blame: None,
            });
        }
    };

    let mut stdin = child.stdin.take().expect("stdin piped");
    if let Err(e) = writeln!(stdin, "{plan_json}").and_then(|_| stdin.flush()) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(NativeToolError {
            message: format!("Failed to send native-build plan to tool: {e}"),
            blame: None,
        });
    }

    let stdout_rx = spawn_line_reader(child.stdout.take().expect("stdout piped"));
    let stderr_rx = spawn_tail_reader(child.stderr.take().expect("stderr piped"));
    let mut deadline = None;
    let mut terminal: Option<std::result::Result<BuiltArtifact, NativeToolError>> = None;

    loop {
        match read_next_line_cancellable(&mut child, &stdout_rx, &mut deadline, cancel) {
            Ok(Some(line)) => {
                if line.trim().is_empty() {
                    continue;
                }
                if terminal.is_some() {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(NativeToolError {
                        message: "Native build tool emitted extra lines after completion".into(),
                        blame: None,
                    });
                }
                let Ok(ev) = serde_json::from_str::<BuildEvent>(&line) else {
                    push_console(console, LogLevel::Info, line);
                    continue;
                };
                match ev {
                    BuildEvent::Mod { id, done, total } => {
                        push_console(
                            console,
                            LogLevel::Info,
                            format!("Compiling native mod '{id}' ({done}/{total})..."),
                        );
                        on_mod(&id, done, total);
                    }
                    BuildEvent::Consent {
                        added_crates,
                        build_scripts,
                        proc_macros,
                    } => {
                        push_console(
                            console,
                            LogLevel::Info,
                            format!(
                                "Approving {added_crates} crate(s) (build scripts: {}, proc macros: {}) for native mod compilation",
                                build_scripts.len(),
                                proc_macros.len()
                            ),
                        );
                        if let Err(e) = writeln!(stdin, "true").and_then(|_| stdin.flush()) {
                            let _ = child.kill();
                            let _ = child.wait();
                            return Err(NativeToolError {
                                message: format!("Failed to send Consent confirmation: {e}"),
                                blame: None,
                            });
                        }
                    }
                    BuildEvent::Built {
                        route,
                        binary,
                        libraries,
                        packages,
                        records,
                        mods,
                        internals,
                        mixins,
                    } => {
                        terminal = Some(Ok(BuiltArtifact {
                            route,
                            binary,
                            libraries,
                            packages,
                            records,
                            mods,
                            internals,
                            mixins,
                        }));
                    }
                    BuildEvent::Failed { error, blame } => {
                        terminal = Some(Err(NativeToolError {
                            message: error,
                            blame,
                        }));
                    }
                }
            }
            Ok(None) => break,
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(NativeToolError {
                    message: err.to_string(),
                    blame: None,
                });
            }
        }
    }

    drop(stdin);
    let status = child.wait().map_err(|e| NativeToolError {
        message: e.to_string(),
        blame: None,
    })?;
    drop(pid_guard);
    let stderr_tail = stderr_rx.recv_timeout(EXIT_DRAIN_GRACE).unwrap_or_default();

    if let Err(e) = cancel.check() {
        return Err(NativeToolError {
            message: e.to_string(),
            blame: None,
        });
    }

    let build_log_path = work_dir.join("build.log");
    if let Ok(log_bytes) = std::fs::read(&build_log_path) {
        let text = String::from_utf8_lossy(&log_bytes);
        let tail: Vec<&str> = text.lines().rev().take(60).collect();
        for l in tail.into_iter().rev() {
            if !l.trim().is_empty() {
                push_console(console, LogLevel::Info, l);
            }
        }
    }

    match (terminal, status.code()) {
        (Some(Ok(built)), Some(0)) => Ok(built),
        (_, Some(3)) => {
            log_stderr_tail(console, &stderr_tail);
            Err(NativeToolError {
                message: format_exit_error(Some(3)),
                blame: None,
            })
        }
        (Some(Err(err)), Some(1)) => {
            log_stderr_tail(console, &stderr_tail);
            Err(err)
        }
        (Some(Err(err)), _) => {
            log_stderr_tail(console, &stderr_tail);
            Err(err)
        }
        _ => {
            log_stderr_tail(console, &stderr_tail);
            Err(NativeToolError {
                message: format_exit_error(status.code()),
                blame: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_contract2_plans_without_extra_fields() {
        let check = NativeCheckPlan {
            contract: CONTRACT,
            mods: PathBuf::from("/tmp/mods"),
            build: "814d486a73389a36d02a4e5b1e04e43edd13a439".into(),
            surface: None,
            build_data: None,
        };
        let check_val = serde_json::to_value(&check).unwrap();
        let obj = check_val.as_object().unwrap();
        assert_eq!(obj.len(), 3);
        assert_eq!(obj["contract"], 2);
        assert!(!obj.contains_key("surface"));
        assert!(!obj.contains_key("build_data"));

        let build = NativeBuildPlan {
            contract: CONTRACT,
            work: PathBuf::from("/tmp/work"),
            toolchain: PlanToolchain {
                dir: PathBuf::from("/tmp/rust"),
                target: "x86_64-unknown-linux-gnu".into(),
                cargo_home: PathBuf::from("/tmp/cargo"),
                cargo_config: vec![],
                c_bin: None,
            },
            package: PlanPackage {
                runtime: PathBuf::from("/tmp/s/runtime"),
                api: PathBuf::from("/tmp/s/api"),
                engine: PathBuf::from("/tmp/s/engine"),
            },
            mods: PathBuf::from("/tmp/mods"),
            target: "client",
            mixins_from_source: false,
        };
        let build_val = serde_json::to_value(&build).unwrap();
        let b_obj = build_val.as_object().unwrap();
        assert_eq!(b_obj.len(), 7);
        assert!(!b_obj.contains_key("registry"));
        assert!(b_obj["package"].get("engine").is_some());
    }

    #[test]
    fn deserializes_all_check_verdicts_and_build_events() {
        let reply_json = r#"{
            "contract": 2,
            "route": "prebuilt-api",
            "mods": [
                {"id": "a", "verdict": {"kind": "made-for"}},
                {"id": "b", "verdict": {"kind": "fits", "made_for": "Nightly"}},
                {"id": "c", "verdict": {"kind": "exact", "made_for": "Nightly", "why": "mixin"}},
                {"id": "d", "verdict": {"kind": "no-list", "made_for": "Nightly", "why": "hook-versions"}},
                {"id": "e", "verdict": {"kind": "does-not-fit", "made_for": "Nightly", "misfits": [{"id": "hook:x", "change": "removed"}]}},
                {"id": "f", "needs": "surface"},
                {"id": "g", "refusal": "E_NATIVE_FEATURES"}
            ]
        }"#;
        let reply: CheckedReply = serde_json::from_str(reply_json).unwrap();
        assert_eq!(reply.route, Some(CheckRoute::PrebuiltApi));
        assert_eq!(reply.mods.len(), 7);
        assert!(reply.mods[0].verdict.as_ref().unwrap().is_usable());
        assert!(reply.mods[1].verdict.as_ref().unwrap().is_usable());
        assert!(!reply.mods[2].verdict.as_ref().unwrap().is_usable());
        assert!(!reply.mods[3].verdict.as_ref().unwrap().is_usable());
        assert!(!reply.mods[4].verdict.as_ref().unwrap().is_usable());
        assert_eq!(reply.mods[5].needs, Some(CheckNeed::Surface));
        assert_eq!(reply.mods[6].refusal.as_deref(), Some("E_NATIVE_FEATURES"));

        let ev1: BuildEvent = serde_json::from_str(r#"{"event":"mod","id":"a","done":1,"total":2}"#).unwrap();
        assert!(matches!(ev1, BuildEvent::Mod { done: 1, total: 2, .. }));
        let ev2: BuildEvent = serde_json::from_str(r#"{"event":"consent","added_crates":3}"#).unwrap();
        assert!(matches!(ev2, BuildEvent::Consent { added_crates: 3, .. }));
        let ev3: BuildEvent = serde_json::from_str(
            r#"{"event":"failed","error":"compile err","blame":{"mod":"a","kind":"compile"}}"#,
        )
        .unwrap();
        assert!(matches!(ev3, BuildEvent::Failed { blame: Some(_), .. }));
    }

    #[cfg(unix)]
    #[test]
    fn mock_tool_exercises_check_needs_loop_and_build_consent_handshake() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = std::env::temp_dir().join(format!("sunrise-mock-tool-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let script = tmp.join("cargo-sunrise-mod");
        let surface_file = tmp.join("surface.json");
        std::fs::write(&surface_file, "{}").unwrap();

        let script_body = r#"#!/bin/sh
set -eu
cmd="$1"
read -r plan
if [ "$cmd" = "native-check" ]; then
  case "$plan" in
    *"surface"*)
      printf '{"contract":2,"route":"prebuilt-api","mods":[{"id":"demo","verdict":{"kind":"made-for"}}]}\n'
      ;;
    *)
      printf '{"contract":2,"route":null,"mods":[{"id":"demo","needs":"surface"}]}\n'
      ;;
  esac
  exit 0
fi
if [ "$cmd" = "native-build" ]; then
  printf '{"event":"mod","id":"demo","done":1,"total":1}\n'
  printf '{"event":"consent","added_crates":1,"build_scripts":[],"proc_macros":[]}\n'
  read -r answer
  if [ "$answer" != "true" ]; then
    printf '{"event":"failed","error":"consent refused"}\n'
    exit 1
  fi
  printf '{"event":"built","route":"prebuilt-api","binary":"/tmp/sunrise-client","libraries":["/tmp/libmod.so"],"mods":["demo"],"records":[],"internals":{},"mixins":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}\n'
  exit 0
fi
exit 2
"#;
        std::fs::write(&script, script_body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let console = Arc::new(Mutex::new(LogBuffer::new()));
        let cancel = NativeBuildCancellation::new();
        let commit = "814d486a73389a36d02a4e5b1e04e43edd13a439";

        let r1 = run_native_check(&script, &tmp, commit, None, None, &cancel, &console).unwrap();
        assert_eq!(r1.mods[0].needs, Some(CheckNeed::Surface));

        let r2 = run_native_check(&script, &tmp, commit, Some(&surface_file), None, &cancel, &console).unwrap();
        assert_eq!(r2.route, Some(CheckRoute::PrebuiltApi));
        assert!(r2.mods[0].verdict.as_ref().unwrap().is_usable());

        let tc = ManagedToolchain {
            dir: tmp.join("rust"),
            rust_version: "1.99.1".into(),
            target: "x86_64-unknown-linux-gnu",
            c_toolchain: None,
        };
        let pkg = SdkPackagePaths {
            runtime: tmp.join("rt"),
            api: tmp.join("api"),
            engine: tmp.join("eng"),
        };
        let saw_mod = std::sync::Mutex::new(Vec::new());
        let built = run_native_build(
            &script,
            &tc,
            &tmp.join("work"),
            &tmp.join("cargo"),
            &tmp.join("tmp"),
            &pkg,
            &tmp.join("mods"),
            NativeTarget::Client,
            false,
            &cancel,
            &|id, done, total| {
                saw_mod.lock().unwrap().push((id.to_string(), done, total));
            },
            &console,
        )
        .unwrap();

        assert_eq!(built.route, CheckRoute::PrebuiltApi);
        assert_eq!(built.mods, vec!["demo"]);
        assert_eq!(*saw_mod.lock().unwrap(), vec![("demo".to_string(), 1, 1)]);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn serializes_native_lock_plan_and_validates_checked_reply_invariants() {
        let lock_plan = NativeLockPlan {
            contract: CONTRACT,
            work: PathBuf::from("/tmp/work"),
            toolchain: PlanToolchain {
                dir: PathBuf::from("/tmp/rust"),
                target: "x86_64-unknown-linux-gnu".into(),
                cargo_home: PathBuf::from("/tmp/cargo"),
                cargo_config: vec![],
                c_bin: None,
            },
            mods: PathBuf::from("/tmp/mods/demo"),
            update: false,
        };
        let val = serde_json::to_value(&lock_plan).unwrap();
        let obj = val.as_object().unwrap();
        assert_eq!(obj.len(), 5);
        assert_eq!(obj["contract"], CONTRACT);
        assert_eq!(obj["update"], false);

        // Route present but no usable mod -> invalid
        let bad_route: CheckedReply = serde_json::from_str(
            r#"{"contract":2,"route":"prebuilt-api","mods":[{"id":"a","refusal":"E_BAD"}]}"#,
        )
        .unwrap();
        assert!(validate_checked_reply(&bad_route).is_err());

        // Usable mod but route null -> invalid
        let missing_route_for_usable: CheckedReply = serde_json::from_str(
            r#"{"contract":2,"route":null,"mods":[{"id":"a","verdict":{"kind":"made-for"}}]}"#,
        )
        .unwrap();
        assert!(validate_checked_reply(&missing_route_for_usable).is_err());

        // Mod with both verdict and refusal -> invalid
        let dual_field: CheckedReply = serde_json::from_str(
            r#"{"contract":2,"route":"prebuilt-api","mods":[{"id":"a","refusal":"E_BAD","verdict":{"kind":"made-for"}}]}"#,
        )
        .unwrap();
        assert!(validate_checked_reply(&dual_field).is_err());

        // Mod with no fields -> invalid
        let empty_row: CheckedReply = serde_json::from_str(
            r#"{"contract":2,"route":null,"mods":[{"id":"a"}]}"#,
        )
        .unwrap();
        assert!(validate_checked_reply(&empty_row).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn mock_tool_exercises_native_lock_missing_route_rejection_and_stale_log_cleanup() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = std::env::temp_dir().join(format!("sunrise-lock-tool-{}", uuid::Uuid::new_v4()));
        let work_dir = tmp.join("work");
        let mod_dir = tmp.join("mods/demo");
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(work_dir.join("build.log"), "STALE_LOG_LINE_SHOULD_BE_REMOVED
").unwrap();

        let script = tmp.join("cargo-sunrise-mod");
        let script_body = format!(
            r#"#!/bin/sh
set -eu
cmd="$1"
read -r plan
if [ "$cmd" = "native-check" ]; then
  printf '{{"contract":2,"mods":[{{"id":"demo","verdict":{{"kind":"made-for"}}}}]}}
'
  exit 0
fi
if [ "$cmd" = "native-lock" ]; then
  printf '# generated lock
' > "{lock_path}"
  printf '{{"contract":2,"ok":true}}
'
  exit 0
fi
if [ "$cmd" = "native-build" ]; then
  printf '{{"event":"built","route":"prebuilt-api","binary":"/tmp/sunrise-client","libraries":["/tmp/libmod.so"],"mods":["demo"],"records":[],"internals":{{}},"mixins":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}
'
  exit 0
fi
exit 2
"#,
            lock_path = mod_dir.join("Cargo.lock").display()
        );
        std::fs::write(&script, script_body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let console = Arc::new(Mutex::new(LogBuffer::new()));
        let cancel = NativeBuildCancellation::new();
        let tc = ManagedToolchain {
            dir: tmp.join("rust"),
            rust_version: "1.99.1".into(),
            target: "x86_64-unknown-linux-gnu",
            c_toolchain: None,
        };

        // native-check missing "route" field must be rejected as too old
        let check_err = run_native_check(
            &script,
            &tmp.join("mods"),
            &"a".repeat(40),
            None,
            None,
            &cancel,
            &console,
        )
        .unwrap_err();
        assert!(check_err.to_string().contains("missing 'route'"), "got: {check_err}");

        // native-lock must run and generate Cargo.lock
        assert!(!mod_dir.join("Cargo.lock").exists());
        run_native_lock(
            &script,
            &tc,
            &tmp.join("native"),
            &tmp.join("cargo"),
            &tmp.join("tmp"),
            &mod_dir,
            false,
            &cancel,
            &console,
        )
        .unwrap();
        assert!(mod_dir.join("Cargo.lock").is_file());

        // native-build must remove stale build.log before executing
        let pkg = SdkPackagePaths {
            runtime: tmp.join("rt"),
            api: tmp.join("api"),
            engine: tmp.join("eng"),
        };
        let _ = run_native_build(
            &script,
            &tc,
            &work_dir,
            &tmp.join("cargo"),
            &tmp.join("tmp"),
            &pkg,
            &tmp.join("mods"),
            NativeTarget::Client,
            false,
            &cancel,
            &|_, _, _| {},
            &console,
        )
        .unwrap();
        assert!(!work_dir.join("build.log").exists());
        let logged: String = console
            .lock()
            .unwrap()
            .lines
            .iter()
            .map(|e| e.message.as_str())
            .collect::<Vec<_>>()
            .join("
");
        assert!(!logged.contains("STALE_LOG_LINE_SHOULD_BE_REMOVED"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
