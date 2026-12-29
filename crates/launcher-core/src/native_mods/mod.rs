//! Clean-room native Rust mod compilation, compatibility checking, toolchain management, and publishing.

pub mod horizon_native;
pub mod horizon_patch;
pub mod horizon_surface;
pub mod package;
pub mod publish;
pub mod sdk;
pub mod toolchain;
pub mod tool;

use crate::builds::GameBuild;
use crate::console::{LogBuffer, LogLevel};
use crate::engine::EngineId;
use crate::instance::Instance;
use crate::mods::{ModKind, is_mod_explicitly_disabled_in_list};
use crate::net::sanitize_path_segment;
use crate::security::encode_hex_lower;
use anyhow::{Context, Result, bail};
use chrono::Utc;
use package::{LeftOutMod, NativeModBundle, dependency_closure_left_out, read_bundle, stage_bundle_to};
use publish::{
    BuiltModRecord, NativeBuildRecord, build_outputs_exist_on_disk,
    publish_native_build, read_build_record, verify_built_outputs,
};
use sdk::{
    CachedSdk, ensure_build_data_dir, ensure_sdk_slices, ensure_surface_file, ensure_tool_binary,
    fetch_sdk_index, resolve_build_commit, try_find_tool_binary,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use toolchain::{check_system_linker, current_host_spec, ensure_toolchain_installed};
use tool::{CheckNeed, CheckRoute, CheckVerdict, CheckedReply, run_native_build, run_native_check, run_native_lock};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NativeTarget {
    Client,
    Server,
}

impl NativeTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Client => "client",
            Self::Server => "server",
        }
    }
}

#[derive(Clone, Default)]
pub struct NativeBuildCancellation {
    stopped: Arc<AtomicBool>,
    tracked_pid: Arc<Mutex<Option<u32>>>,
}

pub struct PidGuard {
    tracked_pid: Arc<Mutex<Option<u32>>>,
    pid: u32,
}

impl Drop for PidGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.tracked_pid.lock()
            && *guard == Some(self.pid)
        {
            *guard = None;
        }
    }
}

impl NativeBuildCancellation {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    pub fn check(&self) -> Result<()> {
        if self.is_stopped() {
            bail!("Native build cancelled");
        }
        Ok(())
    }

    pub fn track_pid(&self, pid: u32) -> Result<PidGuard> {
        if self.is_stopped() {
            terminate_pid(pid);
            bail!("Native build cancelled");
        }
        if let Ok(mut guard) = self.tracked_pid.lock() {
            *guard = Some(pid);
        }
        Ok(PidGuard {
            tracked_pid: Arc::clone(&self.tracked_pid),
            pid,
        })
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        if let Ok(guard) = self.tracked_pid.lock()
            && let Some(pid) = *guard
        {
            terminate_pid(pid);
        }
    }
}

fn terminate_pid(pid: u32) {
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status();
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum NativeBuildStep {
    Starting,
    ResolvingSdk { build_label: String },
    CheckingCompatibility { count: usize },
    DownloadingTool { done: u64, total: u64 },
    DownloadingSdk { done: u64, total: u64 },
    InstallingToolchain { fraction: f32 },
    CompilingMods,
    CompilingMod { id: String, done: usize, total: usize },
    VerifyingAndPublishing,
    Done { build_key: String, secs: u64, mod_count: usize, reused: bool },
}

impl NativeBuildStep {
    pub fn display_text(&self) -> String {
        match self {
            Self::Starting => "Starting native mod build...".into(),
            Self::ResolvingSdk { build_label } => format!("Resolving SDK for {build_label}..."),
            Self::CheckingCompatibility { count } => {
                format!("Checking compatibility of {count} native mod(s)...")
            }
            Self::DownloadingTool { done, total } => {
                if *total == 0 {
                    "Preparing native build tool...".into()
                } else {
                    let pct = ((*done as f64 / *total as f64) * 100.0).min(100.0);
                    format!("Downloading native build tool ({pct:.0}%)...")
                }
            }
            Self::DownloadingSdk { done, total } => {
                if *total == 0 {
                    "Using cached SDK slices...".into()
                } else {
                    let pct = ((*done as f64 / *total as f64) * 100.0).min(100.0);
                    format!("Downloading SDK slices ({pct:.0}%)...")
                }
            }
            Self::InstallingToolchain { fraction } => {
                format!("Installing managed Rust toolchain ({:.0}%)...", (fraction * 100.0).clamp(0.0, 100.0))
            }
            Self::CompilingMods => "Compiling native Rust mods...".into(),
            Self::CompilingMod { id, done, total } => {
                format!("Compiling native mod '{id}' ({done}/{total})...")
            }
            Self::VerifyingAndPublishing => "Verifying and publishing native game build...".into(),
            Self::Done {
                build_key,
                secs,
                mod_count,
                reused,
            } => {
                if *reused {
                    format!("Reused cached native build {build_key} ({mod_count} mod(s))")
                } else {
                    format!("Built native build {build_key} with {mod_count} mod(s) in {secs}s")
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct NativeBuildOptions {
    pub skip_incompatible: bool,
    pub mixins_from_source: bool,
    pub override_mods_dir: Option<PathBuf>,
}

impl Default for NativeBuildOptions {
    fn default() -> Self {
        Self {
            skip_incompatible: true,
            mixins_from_source: false,
            override_mods_dir: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum NativeModStatus {
    #[default]
    NoNativeMods,
    UpToDate {
        base_version: String,
        build_key: String,
        binary_path: PathBuf,
        built_mod_ids: Vec<String>,
        left_out: Vec<LeftOutMod>,
    },
    NeedsBuild {
        base_version: String,
        enabled_mods: Vec<String>,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModCheckVerdict {
    MadeFor,
    Fits { made_for: String },
    Incompatible { reason: String },
    Refused { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModCheckEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    pub status: ModCheckVerdict,
}

#[derive(Clone, Debug)]
pub struct NativeCheckReport {
    pub base_version: String,
    pub commit: String,
    pub route: Option<CheckRoute>,
    pub mods: Vec<ModCheckEntry>,
}

#[derive(Clone, Debug)]
pub struct NativeBuildOutcome {
    pub build_key: String,
    pub binary_path: PathBuf,
    pub built_mods: Vec<String>,
    pub left_out: Vec<LeftOutMod>,
    pub reused: bool,
    pub elapsed_secs: u64,
}

fn push_log(console: &Arc<Mutex<LogBuffer>>, level: LogLevel, msg: impl Into<String>) {
    if let Ok(mut buf) = console.lock() {
        buf.push(level, "native", msg);
    }
}

fn scan_bundles_in_dir(
    dir: &Path,
    game_dir: &Path,
    engine: &EngineId,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<NativeModBundle>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();

    for path in paths {
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if fname.starts_with('.') {
            continue;
        }
        let is_archive = fname.ends_with(".smod")
            || fname.ends_with(".hmod")
            || fname.ends_with(".smod.disabled")
            || fname.ends_with(".hmod.disabled");
        let is_mod_dir = path.is_dir()
            && (path.join(package::SUNRISE_MANIFEST).is_file()
                || path.join(package::HORIZON_MANIFEST).is_file());
        if !is_archive && !is_mod_dir {
            continue;
        }
        let Ok(mut bundle) = read_bundle(&path) else {
            continue;
        };
        if !seen_ids.insert(bundle.manifest.id.clone()) {
            continue;
        }
        if is_mod_explicitly_disabled_in_list(game_dir, engine, &bundle.manifest.id) {
            bundle.enabled = false;
        }
        out.push(bundle);
    }
}

/// Scans `<game_dir>/<native_dir>` and legacy `<game_dir>/<mods_dir>` for valid native mod packages.
pub fn scan_native_mods(game_dir: &Path, engine: &EngineId) -> Vec<NativeModBundle> {
    let mut seen_ids = HashSet::new();
    let mut out = Vec::new();
    let primary_dir = game_dir.join(ModKind::NativeMod.folder_name(engine));
    scan_bundles_in_dir(&primary_dir, game_dir, engine, &mut seen_ids, &mut out);

    if let Some(legacy) = ModKind::NativeMod.legacy_folder_name(engine) {
        let legacy_dir = game_dir.join(legacy);
        scan_bundles_in_dir(&legacy_dir, game_dir, engine, &mut seen_ids, &mut out);
    }
    out
}

fn scan_mods_from_override_dir(dir: &Path) -> Result<Vec<NativeModBundle>> {
    if !dir.exists() {
        bail!("Native mods folder does not exist: {}", dir.display());
    }
    if dir.join(package::SUNRISE_MANIFEST).is_file()
        || dir.join(package::HORIZON_MANIFEST).is_file()
    {
        return Ok(vec![read_bundle(dir)?]);
    }
    if dir.is_file() {
        return Ok(vec![read_bundle(dir)?]);
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?
        .flatten()
        .map(|e| e.path())
        .collect();
    entries.sort();
    let mut out = Vec::new();
    for p in entries {
        if let Ok(bundle) = read_bundle(&p) {
            out.push(bundle);
        }
    }
    Ok(out)
}

pub fn enabled_native_mods_for_target(
    game_dir: &Path,
    engine: &EngineId,
    target: NativeTarget,
) -> Vec<NativeModBundle> {
    scan_native_mods(game_dir, engine)
        .into_iter()
        .filter(|b| b.enabled && b.manifest.side.matches(target))
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub fn compute_build_key(
    engine: &EngineId,
    base_version: &str,
    commit: &str,
    host_triple: &str,
    target: NativeTarget,
    rust_version: &str,
    sdk_sha256: &str,
    mixins_from_source: bool,
    mods: &[NativeModBundle],
) -> String {
    let mut hasher = Sha256::new();
    for part in [
        engine.as_str(),
        base_version,
        commit,
        host_triple,
        target.as_str(),
        rust_version,
        sdk_sha256,
        if mixins_from_source { "src" } else { "bin" },
    ] {
        hasher.update(part.as_bytes());
        hasher.update([0u8]);
    }

    let mut mod_keys: Vec<(&str, &str, &str)> = mods
        .iter()
        .map(|m| {
            (
                m.manifest.id.as_str(),
                m.manifest.version.as_str(),
                m.content_digest.as_str(),
            )
        })
        .collect();
    mod_keys.sort();
    for (id, ver, dig) in mod_keys {
        hasher.update(id.as_bytes());
        hasher.update([0u8]);
        hasher.update(ver.as_bytes());
        hasher.update([0u8]);
        hasher.update(dig.as_bytes());
        hasher.update([0u8]);
    }

    let hex = encode_hex_lower(&hasher.finalize());
    format!("native-{}", &hex[..16])
}

fn find_matching_published_build(
    data_root: &Path,
    engine: &EngineId,
    base_version: &str,
    target: NativeTarget,
    enabled_mods: &[NativeModBundle],
) -> Option<(PathBuf, NativeBuildRecord)> {
    let engine_builds_dir = data_root
        .join("builds")
        .join(sanitize_path_segment(engine.as_str()));
    let entries = std::fs::read_dir(&engine_builds_dir).ok()?;

    let mut expected_digests = BTreeMap::new();
    for b in enabled_mods {
        expected_digests.insert(b.manifest.id.clone(), b.content_digest.clone());
    }

    let mut candidates: Vec<(PathBuf, NativeBuildRecord)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let fname = entry.file_name().to_string_lossy().to_string();
        if !fname.starts_with("native-") {
            continue;
        }
        let Some(rec) = read_build_record(&p) else {
            continue;
        };
        if rec.engine != engine.as_str()
            || rec.base != base_version
            || rec.target != target.as_str()
        {
            continue;
        }
        let digests_match = if !rec.requested_digests.is_empty() {
            rec.requested_digests == expected_digests
        } else {
            let mut rec_map = BTreeMap::new();
            for m in &rec.mods {
                rec_map.insert(m.id.clone(), m.sha256.clone());
            }
            rec_map == expected_digests
        };
        if !digests_match {
            continue;
        }
        if build_outputs_exist_on_disk(&p, engine, target, &rec) {
            candidates.push((p, rec));
        }
    }

    candidates.sort_by_key(|a| std::cmp::Reverse(a.1.built_at));
    candidates.into_iter().next()
}

/// Fast, offline status check for whether an instance has enabled native mods and whether a
/// matching compiled native game binary is already published on disk.
pub fn instance_native_status(
    data_root: &Path,
    instance: &Instance,
    base_build: &GameBuild,
) -> NativeModStatus {
    let enabled = enabled_native_mods_for_target(&instance.game_dir, &instance.engine, NativeTarget::Client);
    if enabled.is_empty() {
        return NativeModStatus::NoNativeMods;
    }

    if let Some((pub_dir, rec)) = find_matching_published_build(
        data_root,
        &instance.engine,
        &base_build.version,
        NativeTarget::Client,
        &enabled,
    ) {
        let binary_path = pub_dir.join(publish::engine_exe_name(&instance.engine, NativeTarget::Client));
        return NativeModStatus::UpToDate {
            base_version: base_build.version.clone(),
            build_key: rec.build_key,
            binary_path,
            built_mod_ids: rec.mods.into_iter().map(|m| m.id).collect(),
            left_out: rec.left_out,
        };
    }

    NativeModStatus::NeedsBuild {
        base_version: base_build.version.clone(),
        enabled_mods: enabled.iter().map(|m| m.manifest.id.clone()).collect(),
        reason: format!(
            "{} enabled native mod(s) need compilation for {} {}",
            enabled.len(),
            instance.engine,
            base_build.version
        ),
    }
}

pub fn resolve_native_binary_if_ready(
    data_root: &Path,
    instance: &Instance,
    base_build: &GameBuild,
) -> Option<PathBuf> {
    match instance_native_status(data_root, instance, base_build) {
        NativeModStatus::UpToDate { binary_path, .. } if binary_path.is_file() => Some(binary_path),
        _ => None,
    }
}

fn resolve_mixins_pin_for_mod(
    data_root: &Path,
    engine: &EngineId,
    bundle: &NativeModBundle,
    build_sdk: &CachedSdk,
) -> Result<String> {
    if let Some(pin) = &bundle.manifest.native.mixins {
        return Ok(pin.clone());
    }
    if bundle.manifest.native.engine_commit == build_sdk.index.build.commit {
        return Ok(build_sdk.index.mixins.rev.clone());
    }
    let mod_sdk = fetch_sdk_index(data_root, engine, &bundle.manifest.native.engine_commit)
        .with_context(|| {
            format!(
                "Native mod '{}' pins build {}, whose SDK could not be fetched to infer its mixins revision",
                bundle.manifest.id, bundle.manifest.native.engine_commit
            )
        })?;
    Ok(mod_sdk.index.mixins.rev)
}

fn stage_mods_to_dir(
    data_root: &Path,
    engine: &EngineId,
    mods: &[NativeModBundle],
    build_sdk: &CachedSdk,
    stage_root: &Path,
    strict_mixins: bool,
    console: &Arc<Mutex<LogBuffer>>,
) -> Result<()> {
    if stage_root.exists() {
        std::fs::remove_dir_all(stage_root)?;
    }
    std::fs::create_dir_all(stage_root)?;
    for bundle in mods {
        let pin = match resolve_mixins_pin_for_mod(data_root, engine, bundle, build_sdk) {
            Ok(pin) => Some(pin),
            Err(err) if !strict_mixins => {
                push_log(
                    console,
                    LogLevel::Warn,
                    format!(
                        "Could not infer mixins pin for '{}' before compatibility check: {err}",
                        bundle.manifest.id
                    ),
                );
                None
            }
            Err(err) => return Err(err),
        };
        let dst = stage_root.join(&bundle.manifest.id);
        stage_bundle_to(bundle, &dst, pin.as_deref())?;
    }
    Ok(())
}

fn run_check_with_needs(
    program: &Path,
    staged_mods_dir: &Path,
    expected_ids: &HashSet<String>,
    sdk: &CachedSdk,
    cancel: &NativeBuildCancellation,
    console: &Arc<Mutex<LogBuffer>>,
) -> Result<CheckedReply> {
    let mut surface_path: Option<PathBuf> = None;
    let mut build_data_path: Option<PathBuf> = None;

    for _attempt in 0..4 {
        cancel.check()?;
        let reply = run_native_check(
            program,
            staged_mods_dir,
            &sdk.index.build.commit,
            surface_path.as_deref(),
            build_data_path.as_deref(),
            cancel,
            console,
        )?;
        if reply.mods.len() != expected_ids.len()
            || !reply.mods.iter().all(|m| expected_ids.contains(&m.id))
        {
            let got: Vec<&str> = reply.mods.iter().map(|m| m.id.as_str()).collect();
            bail!(
                "native-check reply mod set {got:?} does not match staged mods ({} expected)",
                expected_ids.len()
            );
        }
        let needs_surface = reply.mods.iter().any(|m| m.needs == Some(CheckNeed::Surface));
        let needs_data = reply
            .mods
            .iter()
            .any(|m| m.needs == Some(CheckNeed::BuildData));
        if !needs_surface && !needs_data {
            return Ok(reply);
        }
        if (needs_surface && surface_path.is_some()) || (needs_data && build_data_path.is_some()) {
            bail!("Native build tool requested surface or build_data again after it was already supplied");
        }
        if needs_surface {
            surface_path = Some(ensure_surface_file(sdk, cancel)?);
        }
        if needs_data {
            build_data_path = Some(ensure_build_data_dir(sdk, cancel)?);
        }
    }

    bail!("Native build tool kept requesting surface/build_data repeatedly without converging")
}

pub fn check_instance_native_mods(
    data_root: &Path,
    instance: &Instance,
    base_build: &GameBuild,
    cancel: &NativeBuildCancellation,
    console: &Arc<Mutex<LogBuffer>>,
) -> Result<NativeCheckReport> {
    let enabled = enabled_native_mods_for_target(&instance.game_dir, &instance.engine, NativeTarget::Client);
    if enabled.is_empty() {
        bail!("No enabled native mods found in '{}'", instance.name);
    }

    let spec = current_host_spec().ok_or_else(|| {
        anyhow::anyhow!(
            "Native mods are not supported on {} {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;

    let commit = resolve_build_commit(data_root, &instance.engine, base_build)?;
    let sdk = fetch_sdk_index(data_root, &instance.engine, &commit)?;

    let tmp_root = data_root.join("native").join("tmp");
    std::fs::create_dir_all(&tmp_root)?;
    let stage_dir = tmp_root.join(format!("check-{}", std::process::id()));
    let res = (|| -> Result<NativeCheckReport> {
        let tool_bin = try_find_tool_binary(
            data_root,
            &instance.engine,
            &sdk,
            spec.target,
            base_build.binary_path.as_deref(),
            cancel,
            &|_, _| {},
        )?;
        let expected_ids: HashSet<String> = enabled.iter().map(|m| m.manifest.id.clone()).collect();
        let reply = if let Some(tool_bin) = tool_bin {
            stage_mods_to_dir(
                data_root,
                &instance.engine,
                &enabled,
                &sdk,
                &stage_dir,
                false,
                console,
            )?;
            run_check_with_needs(&tool_bin, &stage_dir, &expected_ids, &sdk, cancel, console)?
        } else if instance.engine.as_str() == "horizon" {
            horizon_native::check_horizon_mods(data_root, &enabled, &sdk, cancel, console)?
        } else {
            stage_mods_to_dir(
                data_root,
                &instance.engine,
                &enabled,
                &sdk,
                &stage_dir,
                false,
                console,
            )?;
            let tool_bin = ensure_tool_binary(
                data_root,
                &instance.engine,
                &sdk,
                spec.target,
                base_build.binary_path.as_deref(),
                cancel,
                &|_, _| {},
            )?;
            run_check_with_needs(&tool_bin, &stage_dir, &expected_ids, &sdk, cancel, console)?
        };

        let mut entries = Vec::new();
        for bundle in &enabled {
            let checked = reply.mods.iter().find(|c| c.id == bundle.manifest.id);
            let status = match checked {
                Some(c) if c.refusal.is_some() => ModCheckVerdict::Refused {
                    reason: c.refusal.clone().unwrap_or_default(),
                },
                Some(c) => match &c.verdict {
                    Some(CheckVerdict::MadeFor) => ModCheckVerdict::MadeFor,
                    Some(CheckVerdict::Fits { made_for }) => ModCheckVerdict::Fits {
                        made_for: made_for.clone(),
                    },
                    Some(v) => ModCheckVerdict::Incompatible {
                        reason: v.summary(),
                    },
                    None => ModCheckVerdict::Incompatible {
                        reason: "Tool returned no verdict".into(),
                    },
                },
                None => ModCheckVerdict::Incompatible {
                    reason: "Missing from native-check reply".into(),
                },
            };
            entries.push(ModCheckEntry {
                id: bundle.manifest.id.clone(),
                name: bundle.manifest.name.clone(),
                version: bundle.manifest.version.clone(),
                status,
            });
        }

        Ok(NativeCheckReport {
            base_version: base_build.version.clone(),
            commit,
            route: reply.route,
            mods: entries,
        })
    })();

    let _ = std::fs::remove_dir_all(&stage_dir);
    res
}

const WORK_SLOT_HEX: usize = 10;
// Windows MAX_PATH (260 including NUL) minus worst-case nested Cargo/SDK artifact tail (~140 chars).
#[cfg_attr(not(windows), allow(dead_code))]
const WINDOWS_MAX_WORK_DIR_LEN: usize = 119;

fn slot_dir_key(commit: &str, host_triple: &str, target: NativeTarget, rust: &str) -> String {
    let mut h = Sha256::new();
    h.update(format!("{commit}\0{host_triple}\0{}\0{rust}", target.as_str()).as_bytes());
    encode_hex_lower(&h.finalize())[..WORK_SLOT_HEX].to_string()
}

#[cfg_attr(not(windows), allow(dead_code))]
fn work_dir_exceeds_windows_limit(work_dir: &Path) -> bool {
    work_dir.to_string_lossy().len() > WINDOWS_MAX_WORK_DIR_LEN
}

fn check_work_dir_path_depth(work_dir: &Path) -> Result<()> {
    #[cfg(windows)]
    if work_dir_exceeds_windows_limit(work_dir) {
        bail!(
            "Native build work path '{}' is too deep for Windows MAX_PATH limits. Move the launcher data folder closer to the drive root.",
            work_dir.display()
        );
    }
    #[cfg(not(windows))]
    let _ = work_dir;
    Ok(())
}

fn dir_is_non_empty(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .ok()
        .and_then(|mut it| it.next())
        .is_some()
}

#[allow(clippy::too_many_arguments)]
fn build_native_pipeline(
    data_root: &Path,
    engine: &EngineId,
    base_build: &GameBuild,
    mods: Vec<NativeModBundle>,
    target: NativeTarget,
    options: &NativeBuildOptions,
    cancel: &NativeBuildCancellation,
    on_step: &dyn Fn(NativeBuildStep),
    console: &Arc<Mutex<LogBuffer>>,
) -> Result<(NativeBuildOutcome, PathBuf)> {
    let started = Instant::now();
    on_step(NativeBuildStep::Starting);
    cancel.check()?;

    if mods.is_empty() {
        bail!("No enabled native mods to compile");
    }

    let spec = current_host_spec().ok_or_else(|| {
        anyhow::anyhow!(
            "Native mods are not supported on {} {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;

    on_step(NativeBuildStep::ResolvingSdk {
        build_label: base_build.version.clone(),
    });
    let commit = resolve_build_commit(data_root, engine, base_build)?;
    let sdk = fetch_sdk_index(data_root, engine, &commit)?;

    let build_key = compute_build_key(
        engine,
        &base_build.version,
        &commit,
        spec.target,
        target,
        &sdk.index.toolchain.rust,
        &sdk.sha256,
        options.mixins_from_source,
        &mods,
    );

    let publish_dir = data_root
        .join("builds")
        .join(sanitize_path_segment(engine.as_str()))
        .join(&build_key);

    if let Some(existing_rec) = read_build_record(&publish_dir)
        && build_outputs_exist_on_disk(&publish_dir, engine, target, &existing_rec)
    {
        let bin = publish_dir.join(publish::engine_exe_name(engine, target));
        let built_mods: Vec<String> = existing_rec.mods.into_iter().map(|m| m.id).collect();
        on_step(NativeBuildStep::Done {
            build_key: build_key.clone(),
            secs: 0,
            mod_count: built_mods.len(),
            reused: true,
        });
        return Ok((
            NativeBuildOutcome {
                build_key,
                binary_path: bin,
                built_mods,
                left_out: existing_rec.left_out,
                reused: true,
                elapsed_secs: 0,
            },
            publish_dir,
        ));
    }

    let tmp_root = data_root.join("native").join("tmp");
    std::fs::create_dir_all(&tmp_root)?;
    let attempt_dir = tmp_root.join(format!("attempt-{}-{}", std::process::id(), started.elapsed().as_nanos()));
    std::fs::create_dir_all(&attempt_dir)?;

    let res = (|| -> Result<(NativeBuildOutcome, PathBuf)> {
        on_step(NativeBuildStep::DownloadingTool { done: 0, total: 0 });
        let tool_bin = try_find_tool_binary(
            data_root,
            engine,
            &sdk,
            spec.target,
            base_build.binary_path.as_deref(),
            cancel,
            &|done, total| on_step(NativeBuildStep::DownloadingTool { done, total }),
        )?;
        let tool_bin = match tool_bin {
            Some(bin) => Some(bin),
            None if engine.as_str() == "horizon" => None,
            None => Some(ensure_tool_binary(
                data_root,
                engine,
                &sdk,
                spec.target,
                base_build.binary_path.as_deref(),
                cancel,
                &|done, total| on_step(NativeBuildStep::DownloadingTool { done, total }),
            )?),
        };

        let stage_dir = attempt_dir.join("mods");
        if tool_bin.is_some() {
            stage_mods_to_dir(data_root, engine, &mods, &sdk, &stage_dir, false, console)?;
        }

        on_step(NativeBuildStep::CheckingCompatibility { count: mods.len() });
        let initial_ids: HashSet<String> = mods.iter().map(|m| m.manifest.id.clone()).collect();
        let initial_check = if let Some(ref bin) = tool_bin {
            run_check_with_needs(bin, &stage_dir, &initial_ids, &sdk, cancel, console)?
        } else {
            horizon_native::check_horizon_mods(data_root, &mods, &sdk, cancel, console)?
        };

        let mut initial_left_out = Vec::new();
        let mut usable_ids = HashSet::new();
        for bundle in &mods {
            let id = &bundle.manifest.id;
            match initial_check.mods.iter().find(|m| m.id == *id) {
                Some(c) if c.refusal.is_some() => {
                    let why = c.refusal.clone().unwrap_or_else(|| "Refused by tool".into());
                    initial_left_out.push(LeftOutMod {
                        id: id.clone(),
                        name: bundle.manifest.name.clone(),
                        version: bundle.manifest.version.clone(),
                        reason: why,
                    });
                }
                Some(c) => match &c.verdict {
                    Some(v) if v.is_usable() => {
                        usable_ids.insert(id.clone());
                    }
                    Some(v) => {
                        initial_left_out.push(LeftOutMod {
                            id: id.clone(),
                            name: bundle.manifest.name.clone(),
                            version: bundle.manifest.version.clone(),
                            reason: v.summary(),
                        });
                    }
                    None => {
                        initial_left_out.push(LeftOutMod {
                            id: id.clone(),
                            name: bundle.manifest.name.clone(),
                            version: bundle.manifest.version.clone(),
                            reason: "No verdict returned by native-check".into(),
                        });
                    }
                },
                None => {
                    initial_left_out.push(LeftOutMod {
                        id: id.clone(),
                        name: bundle.manifest.name.clone(),
                        version: bundle.manifest.version.clone(),
                        reason: "Missing from native-check reply".into(),
                    });
                }
            }
        }

        if !initial_left_out.is_empty() && !options.skip_incompatible {
            let details: Vec<String> = initial_left_out
                .iter()
                .map(|m| format!("{}: {}", m.id, m.reason))
                .collect();
            bail!(
                "Incompatible native mod(s) for {} {}:\n{}",
                engine,
                base_build.version,
                details.join("\n")
            );
        }

        let left_out = dependency_closure_left_out(&mods, initial_left_out);
        let left_out_ids: HashSet<String> = left_out.iter().map(|m| m.id.clone()).collect();
        let active_mods: Vec<NativeModBundle> = mods
            .iter()
            .filter(|m| !left_out_ids.contains(&m.manifest.id) && usable_ids.contains(&m.manifest.id))
            .cloned()
            .collect();

        if active_mods.is_empty() {
            let reasons: Vec<String> = left_out
                .iter()
                .map(|m| format!("{} ({})", m.name, m.reason))
                .collect();
            bail!(
                "None of the enabled native mods are compatible with {} {}: {}",
                engine,
                base_build.version,
                reasons.join("; ")
            );
        }

        for skipped in &left_out {
            push_log(
                console,
                LogLevel::Warn,
                format!("Skipping incompatible native mod '{}': {}", skipped.id, skipped.reason),
            );
        }

        let route = if active_mods.len() == mods.len() {
            if tool_bin.is_some() {
                // Re-stage with strict mixins resolution so every active mod has its pin materialized.
                stage_mods_to_dir(data_root, engine, &active_mods, &sdk, &stage_dir, true, console)?;
            }
            initial_check.route.ok_or_else(|| {
                anyhow::anyhow!("native-check returned no build route for compatible mods")
            })?
        } else if let Some(ref bin) = tool_bin {
            stage_mods_to_dir(data_root, engine, &active_mods, &sdk, &stage_dir, true, console)?;
            let active_ids: HashSet<String> =
                active_mods.iter().map(|m| m.manifest.id.clone()).collect();
            let recheck = run_check_with_needs(bin, &stage_dir, &active_ids, &sdk, cancel, console)?;
            recheck.route.ok_or_else(|| {
                anyhow::anyhow!("native-check returned no build route after filtering incompatible mods")
            })?
        } else {
            let recheck = horizon_native::check_horizon_mods(data_root, &active_mods, &sdk, cancel, console)?;
            recheck.route.ok_or_else(|| {
                anyhow::anyhow!("native-check returned no build route after filtering incompatible mods")
            })?
        };

        on_step(NativeBuildStep::DownloadingSdk { done: 0, total: 0 });
        let package = ensure_sdk_slices(
            data_root,
            engine,
            &sdk,
            route.as_str(),
            spec.target,
            target,
            cancel,
            &|done, total| on_step(NativeBuildStep::DownloadingSdk { done, total }),
        )?;

        check_system_linker(target)?;
        let tc = ensure_toolchain_installed(
            data_root,
            &sdk.index.toolchain.rust,
            cancel,
            &|fraction| on_step(NativeBuildStep::InstallingToolchain { fraction }),
        )?;

        let native_root = data_root.join("native");
        let slot = slot_dir_key(&commit, spec.target, target, &sdk.index.toolchain.rust);
        let work_dir = native_root.join("w").join(&slot);
        let cargo_home = native_root.join("c");
        check_work_dir_path_depth(&work_dir)?;
        std::fs::create_dir_all(&work_dir)?;
        std::fs::create_dir_all(&cargo_home)?;

        // Generate Cargo.lock inside any staged mod directory that does not ship one yet
        // when compiling through a Contract-2 build tool. Direct rustc API builds do not use Cargo.
        if let Some(ref bin) = tool_bin {
            for bundle in &active_mods {
                let staged_mod = stage_dir.join(&bundle.manifest.id);
                if !staged_mod.join("Cargo.lock").exists() {
                    push_log(
                        console,
                        LogLevel::Info,
                        format!("Generating Cargo.lock for native mod '{}'...", bundle.manifest.id),
                    );
                    run_native_lock(
                        bin,
                        &tc,
                        &native_root,
                        &cargo_home,
                        &tmp_root,
                        &staged_mod,
                        false,
                        cancel,
                        console,
                    )
                    .with_context(|| {
                        format!(
                            "Failed to lock dependencies for native mod '{}'",
                            bundle.manifest.id
                        )
                    })?;
                }
            }
        }

        let mut was_warm = dir_is_non_empty(&work_dir);
        let mut retried_cold = false;
        let (built, verified) = loop {
            on_step(NativeBuildStep::CompilingMods);
            let build_res = if let Some(ref bin) = tool_bin {
                run_native_build(
                    bin,
                    &tc,
                    &work_dir,
                    &cargo_home,
                    &tmp_root,
                    &package,
                    &stage_dir,
                    target,
                    options.mixins_from_source,
                    cancel,
                    &|id, done, total| {
                        on_step(NativeBuildStep::CompilingMod {
                            id: id.to_string(),
                            done,
                            total,
                        });
                    },
                    console,
                )
            } else {
                horizon_native::build_horizon_mods(
                    data_root,
                    &tc,
                    &work_dir,
                    &cargo_home,
                    &tmp_root,
                    &sdk,
                    &package,
                    &active_mods,
                    target,
                    cancel,
                    &|id, done, total| {
                        on_step(NativeBuildStep::CompilingMod {
                            id: id.to_string(),
                            done,
                            total,
                        });
                    },
                    console,
                )
            };
            cancel.check()?;
            let built = match build_res {
                Ok(built) => built,
                Err(err) => {
                    if err.blame.is_none()
                        && !is_deterministic_compile_error(&err.message)
                        && was_warm
                        && !retried_cold
                    {
                        push_log(
                            console,
                            LogLevel::Warn,
                            format!(
                                "Native build failed in a warm work directory ({}); clearing slot and retrying cold once...",
                                err.message
                            ),
                        );
                        let _ = std::fs::remove_dir_all(&work_dir);
                        std::fs::create_dir_all(&work_dir)?;
                        was_warm = false;
                        retried_cold = true;
                        continue;
                    }
                    if let Some(blame) = err.blame {
                        bail!(
                            "Failed compiling native mod '{}' ({:?}): {}",
                            blame.mod_id,
                            blame.kind,
                            err.message
                        );
                    }
                    bail!("Native mod build failed: {}", err.message);
                }
            };

            on_step(NativeBuildStep::VerifyingAndPublishing);
            match verify_built_outputs(
                &built,
                route,
                &active_mods,
                &commit,
                &sdk.index.toolchain.rust,
                engine,
                &package,
                &work_dir,
                &cargo_home,
                &tc,
            ) {
                Ok(verified) => break (built, verified),
                Err(err) => {
                    if was_warm && !retried_cold {
                        push_log(
                            console,
                            LogLevel::Warn,
                            format!(
                                "Native build outputs failed verification in a warm work directory ({err}); clearing slot and retrying cold once..."
                            ),
                        );
                        let _ = std::fs::remove_dir_all(&work_dir);
                        std::fs::create_dir_all(&work_dir)?;
                        was_warm = false;
                        retried_cold = true;
                        continue;
                    }
                    return Err(err);
                }
            }
        };

        let mut mod_records = Vec::new();
        let mut compiled_bundles = Vec::new();
        for mod_id in &built.mods {
            if let Some(bundle) = active_mods.iter().find(|b| &b.manifest.id == mod_id) {
                compiled_bundles.push(bundle.clone());
                mod_records.push(BuiltModRecord {
                    id: bundle.manifest.id.clone(),
                    version: bundle.manifest.version.clone(),
                    sha256: bundle.content_digest.clone(),
                    internals: built
                        .internals
                        .get(mod_id)
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!([])),
                });
            }
        }
        let mut requested_digests = BTreeMap::new();
        for m in &mods {
            requested_digests.insert(m.manifest.id.clone(), m.content_digest.clone());
        }

        let elapsed = started.elapsed().as_secs();
        let record = NativeBuildRecord {
            build_key: build_key.clone(),
            engine: engine.as_str().to_string(),
            base: base_build.version.clone(),
            commit: commit.clone(),
            rust: sdk.index.toolchain.rust.clone(),
            rust_target: spec.target.to_string(),
            route: built.route.as_str().to_string(),
            target: target.as_str().to_string(),
            mixins: if built.mixins.is_empty() {
                sdk.index.mixins.rev.clone()
            } else {
                built.mixins.clone()
            },
            horizon: (engine.as_str() == "horizon").then(|| commit.clone()),
            libraries: built.records.clone(),
            mods: mod_records,
            left_out: left_out.clone(),
            requested_digests,
            built_at: Utc::now(),
            secs: elapsed,
        };

        let bin_path = publish_native_build(
            &publish_dir,
            base_build.binary_path.as_deref(),
            engine,
            target,
            &verified,
            &compiled_bundles,
            &record,
        )?;

        let built_ids: Vec<String> = compiled_bundles
            .iter()
            .map(|b| b.manifest.id.clone())
            .collect();
        on_step(NativeBuildStep::Done {
            build_key: build_key.clone(),
            secs: elapsed,
            mod_count: built_ids.len(),
            reused: false,
        });
        push_log(
            console,
            LogLevel::Info,
            format!(
                "Published native build {} with {} mod(s) in {elapsed}s -> {}",
                build_key,
                built_ids.len(),
                bin_path.display()
            ),
        );

        Ok((
            NativeBuildOutcome {
                build_key,
                binary_path: bin_path,
                built_mods: built_ids,
                left_out,
                reused: false,
                elapsed_secs: elapsed,
            },
            publish_dir,
        ))
    })();

    let _ = std::fs::remove_dir_all(&attempt_dir);
    res
}

pub fn build_instance_native_mods(
    data_root: &Path,
    instance: &Instance,
    base_build: &GameBuild,
    options: &NativeBuildOptions,
    cancel: &NativeBuildCancellation,
    on_step: &dyn Fn(NativeBuildStep),
    console: &Arc<Mutex<LogBuffer>>,
) -> Result<NativeBuildOutcome> {
    let mods = if let Some(override_dir) = &options.override_mods_dir {
        scan_mods_from_override_dir(override_dir)?
            .into_iter()
            .filter(|b| b.manifest.side.matches(NativeTarget::Client))
            .collect()
    } else {
        enabled_native_mods_for_target(&instance.game_dir, &instance.engine, NativeTarget::Client)
    };

    if mods.is_empty() {
        bail!(
            "No enabled client-compatible native mods found for instance '{}'",
            instance.name
        );
    }

    let (outcome, _) = build_native_pipeline(
        data_root,
        &instance.engine,
        base_build,
        mods,
        NativeTarget::Client,
        options,
        cancel,
        on_step,
        console,
    )?;
    Ok(outcome)
}

#[allow(clippy::too_many_arguments)]
pub fn build_server_native_mods(
    data_root: &Path,
    engine: &EngineId,
    base_build: &GameBuild,
    mods_dir: &Path,
    output_dir: &Path,
    options: &NativeBuildOptions,
    cancel: &NativeBuildCancellation,
    on_step: &dyn Fn(NativeBuildStep),
    console: &Arc<Mutex<LogBuffer>>,
) -> Result<PathBuf> {
    if output_dir.exists() {
        bail!(
            "Server export destination '{}' already exists; choose a new folder path",
            output_dir.display()
        );
    }
    let mods: Vec<NativeModBundle> = scan_mods_from_override_dir(mods_dir)?
        .into_iter()
        .filter(|b| b.manifest.side.matches(NativeTarget::Server))
        .collect();
    if mods.is_empty() {
        bail!(
            "No server-compatible native mods found in {}",
            mods_dir.display()
        );
    }

    let (_, published_dir) = build_native_pipeline(
        data_root,
        engine,
        base_build,
        mods,
        NativeTarget::Server,
        options,
        cancel,
        on_step,
        console,
    )?;

    let parent = output_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let staging = parent.join(format!(
        ".{}.export-{}",
        output_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("server"),
        std::process::id()
    ));
    if staging.exists() {
        let _ = std::fs::remove_dir_all(&staging);
    }

    let copy_res = (|| -> Result<()> {
        copy_dir_recursive(&published_dir, &staging)?;
        Ok(())
    })();
    if let Err(err) = copy_res {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err);
    }

    if output_dir.exists() {
        let _ = std::fs::remove_dir_all(&staging);
        bail!("Destination {} was created concurrently", output_dir.display());
    }
    std::fs::rename(&staging, output_dir)?;
    Ok(output_dir.join(publish::engine_exe_name(engine, NativeTarget::Server)))
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let p = entry.path();
        let meta = std::fs::symlink_metadata(&p)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let out = dst.join(entry.file_name());
        if meta.is_dir() {
            copy_dir_recursive(&p, &out)?;
        } else if meta.is_file() {
            std::fs::copy(&p, &out)?;
            let _ = std::fs::set_permissions(&out, meta.permissions());
        }
    }
    Ok(())
}

/// Returns `true` when `message` contains a deterministic `rustc` compilation error
/// (such as `error[E0308]` or `error: could not compile`) that wiping a warm work
/// directory and rebuilding cold from scratch cannot fix.
fn is_deterministic_compile_error(message: &str) -> bool {
    if message.contains("error: could not compile `") {
        return true;
    }
    let bytes = message.as_bytes();
    let needle = b"error[E";
    let mut i = 0;
    while i + needle.len() + 5 <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let digits = &bytes[i + needle.len()..i + needle.len() + 4];
            if digits.iter().all(|b| b.is_ascii_digit())
                && bytes[i + needle.len() + 4] == b']'
            {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builds::BuildChannel;
    use crate::mods::toggle_installed_mod_for_instance;
    use package::{ModSide, NativeModManifest, NativeSection};
    use publish::{VerifiedBuildOutputs, VerifiedLibrary};
    use std::io::Write;

    fn write_native_smod(path: &Path, id: &str, commit: &str) {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        let f = std::fs::File::create(path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("sunrise-mod.toml", opts).unwrap();
        zw.write_all(
            format!(
                "id = '{id}'\nname = 'Mod {id}'\nversion = '1.0.0'\n[native]\ngame = '26.3'\nsunrise = '{commit}'\n"
            )
            .as_bytes(),
        )
        .unwrap();
        zw.start_file("Cargo.toml", opts).unwrap();
        zw.write_all(b"[package]\nname = 'demo'\nversion = '1.0.0'\nedition = '2024'\n")
            .unwrap();
        zw.start_file("src/lib.rs", opts).unwrap();
        zw.write_all(b"pub fn init() {}\n").unwrap();
        zw.finish().unwrap();
    }

    #[test]
    fn status_and_resolve_binary_track_published_build_and_mod_toggles() {
        let root = std::env::temp_dir().join(format!("sunrise-nat-status-{}", uuid::Uuid::new_v4()));
        let inst = Instance::new("Native Test", "Default", EngineId::new("sunrise"), &root);
        let commit = "814d486a73389a36d02a4e5b1e04e43edd13a439";
        let smod_path = inst
            .game_dir
            .join(ModKind::NativeMod.folder_name(&inst.engine))
            .join("demo.smod");
        write_native_smod(&smod_path, "demo", commit);

        let base_build = GameBuild {
            id: "sunrise:dev-2026-12-02-814d486".into(),
            engine: EngineId::new("sunrise"),
            version: "dev-2026-12-02-814d486".into(),
            channel: BuildChannel::Dev,
            installed: true,
            prepared: false,
            extras_enabled: true,
            binary_path: None,
            resources_dir: None,
            download_url: None,
            sha256: None,
            commit: Some(commit.into()),
            published_at: None,
        };

        assert!(matches!(
            instance_native_status(&root, &inst, &base_build),
            NativeModStatus::NeedsBuild { .. }
        ));
        assert!(resolve_native_binary_if_ready(&root, &inst, &base_build).is_none());

        let bundles = enabled_native_mods_for_target(&inst.game_dir, &inst.engine, NativeTarget::Client);
        assert_eq!(bundles.len(), 1);
        let digest = bundles[0].content_digest.clone();

        let src_bin = root.join("src-bin");
        let src_lib = root.join("libdemo.so");
        std::fs::write(&src_bin, b"native-exe").unwrap();
        std::fs::write(&src_lib, b"so").unwrap();
        let verified = VerifiedBuildOutputs {
            binary: src_bin.clone(),
            binary_sha256: crate::security::sha256_file(&src_bin).unwrap(),
            libraries: vec![VerifiedLibrary {
                file_name: "libdemo.so".into(),
                source: src_lib.clone(),
                sha256: crate::security::sha256_file(&src_lib).unwrap(),
            }],
            packages: vec![],
        };
        let rec = NativeBuildRecord {
            build_key: "native-deadbeef12345678".into(),
            engine: "sunrise".into(),
            base: base_build.version.clone(),
            commit: commit.into(),
            rust: "1.99.1".into(),
            rust_target: "x86_64-unknown-linux-gnu".into(),
            route: "prebuilt-api".into(),
            target: "client".into(),
            mixins: "e".repeat(40),
            horizon: None,
            libraries: vec![tool::LibraryRecord {
                file: "libdemo.so".into(),
                sha256: verified.libraries[0].sha256.clone(),
                kind: tool::LibraryKind::Mod,
                mod_id: "demo".into(),
                identity: "id".into(),
            }],
            mods: vec![BuiltModRecord {
                id: "demo".into(),
                version: "1.0.0".into(),
                sha256: digest.clone(),
                internals: serde_json::json!([]),
            }],
            left_out: vec![],
            requested_digests: BTreeMap::from([("demo".into(), digest)]),
            built_at: Utc::now(),
            secs: 1,
        };
        let pub_dir = root.join("builds/sunrise/native-deadbeef12345678");
        let published_bin = publish_native_build(
            &pub_dir,
            None,
            &inst.engine,
            NativeTarget::Client,
            &verified,
            &bundles,
            &rec,
        )
        .unwrap();

        match instance_native_status(&root, &inst, &base_build) {
            NativeModStatus::UpToDate {
                binary_path,
                built_mod_ids,
                ..
            } => {
                assert_eq!(binary_path, published_bin);
                assert_eq!(built_mod_ids, vec!["demo"]);
            }
            other => panic!("expected UpToDate, got {other:?}"),
        }
        assert_eq!(
            resolve_native_binary_if_ready(&root, &inst, &base_build),
            Some(published_bin)
        );

        // Disabling the mod should immediately drop status back to NoNativeMods
        let disabled_path =
            toggle_installed_mod_for_instance(&smod_path, &inst.game_dir, &inst.engine).unwrap();
        assert_eq!(
            instance_native_status(&root, &inst, &base_build),
            NativeModStatus::NoNativeMods
        );

        // Re-enabling returns UpToDate
        let _ =
            toggle_installed_mod_for_instance(&disabled_path, &inst.game_dir, &inst.engine).unwrap();
        assert!(matches!(
            instance_native_status(&root, &inst, &base_build),
            NativeModStatus::UpToDate { .. }
        ));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn compute_build_key_changes_when_mod_digest_changes() {
        let mk_bundle = |digest: &str| NativeModBundle {
            manifest: NativeModManifest {
                id: "m".into(),
                name: "M".into(),
                version: "1.0.0".into(),
                description: String::new(),
                authors: vec![],
                side: ModSide::Both,
                dependencies: vec![],
                native: NativeSection {
                    game: "26.3".into(),
                    engine_commit: "a".repeat(40),
                    mixins: None,
                    has_mixins: false,
                    has_modules: false,
                    has_bridges: false,
                    has_loops: false,
                    has_state: false,
                    ..Default::default()
                },
                manifest_filename: "sunrise-mod.toml".into(),
                internals: Vec::new(),
                dependency_features: BTreeMap::new(),
            },
            source_path: PathBuf::from("m.smod"),
            enabled: true,
            files: BTreeMap::new(),
            content_digest: digest.into(),
        };

        let k1 = compute_build_key(
            &EngineId::new("sunrise"),
            "dev-1",
            &"a".repeat(40),
            "x86_64-unknown-linux-gnu",
            NativeTarget::Client,
            "1.99.1",
            "sdk1",
            false,
            &[mk_bundle("1111")],
        );
        let k2 = compute_build_key(
            &EngineId::new("sunrise"),
            "dev-1",
            &"a".repeat(40),
            "x86_64-unknown-linux-gnu",
            NativeTarget::Client,
            "1.99.1",
            "sdk1",
            false,
            &[mk_bundle("2222")],
        );
        assert_ne!(k1, k2);
        assert!(k1.starts_with("native-"));
    }

    #[test]
    fn slot_key_is_10_hex_chars_and_windows_depth_guard_detects_long_paths() {
        let key = slot_dir_key(
            "814d486a73389a36d02a4e5b1e04e43edd13a439",
            "x86_64-pc-windows-gnu",
            NativeTarget::Client,
            "1.99.1",
        );
        assert_eq!(key.len(), WORK_SLOT_HEX);
        assert!(!work_dir_exceeds_windows_limit(Path::new("C:/sunrise/native/w/0123456789")));
        let too_long = format!("C:/{}/native/w/0123456789", "a".repeat(120));
        assert!(work_dir_exceeds_windows_limit(Path::new(&too_long)));
    }

    #[cfg(unix)]
    #[test]
    fn run_check_with_needs_fails_fast_when_same_need_repeats() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = std::env::temp_dir().join(format!("sunrise-repeat-need-{}", uuid::Uuid::new_v4()));
        let sdk_dir = tmp.join("sdk");
        std::fs::create_dir_all(&sdk_dir).unwrap();
        let surface_bytes = b"{}";
        std::fs::write(sdk_dir.join("surface.json"), surface_bytes).unwrap();
        let surface_sha = crate::security::sha256_bytes(surface_bytes);

        let script = tmp.join("cargo-sunrise-mod");
        let calls_file = tmp.join("calls.txt");
        let script_body = format!(
            r#"#!/bin/sh
set -eu
read -r plan
echo x >> "{calls}"
printf '{{"contract":2,"route":null,"mods":[{{"id":"demo","needs":"surface"}}]}}
'
"#,
            calls = calls_file.display()
        );
        std::fs::write(&script, script_body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let commit = "814d486a73389a36d02a4e5b1e04e43edd13a439";
        let mut assets = BTreeMap::new();
        assets.insert(
            "surface.json".into(),
            sdk::SdkAsset {
                sha256: surface_sha,
                size: surface_bytes.len() as u64,
                kind: "surface".into(),
                codec: "none".into(),
                target: None,
                side: None,
            },
        );
        let cached_sdk = CachedSdk {
            index: sdk::SdkIndex {
                schema: 1,
                package_format: 6,
                build: sdk::SdkBuildInfo {
                    commit: commit.into(),
                    game: "26.3".into(),
                    date: "2026-12-02".into(),
                    nightly: None,
                },
                toolchain: sdk::SdkToolchainInfo {
                    rust: "1.99.1".into(),
                },
                mixins: sdk::SdkMixinsInfo {
                    rev: "e".repeat(40),
                    patch: String::new(),
                },
                assets,
                inputs: sdk::SdkInputs::default(),
            },
            sha256: "0".repeat(64),
            dir: sdk_dir,
            base: sdk::SdkBase::Dir(tmp.clone()),
            engine: EngineId::new("sunrise"),
        };
        let expected_ids = HashSet::from(["demo".to_string()]);
        let console = Arc::new(Mutex::new(LogBuffer::new()));
        let cancel = NativeBuildCancellation::new();

        let err = run_check_with_needs(
            &script,
            &tmp,
            &expected_ids,
            &cached_sdk,
            &cancel,
            &console,
        )
        .unwrap_err();
        assert!(err.to_string().contains("already supplied"), "got: {err}");
        // Must have stopped after 2 calls (initial + 1 retry with surface), not 4
        let call_count = std::fs::read_to_string(&calls_file).unwrap().lines().count();
        assert_eq!(call_count, 2);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn pipeline_runs_native_lock_for_lockless_mod_and_retries_cold_on_warm_slot_failure() {
        use std::os::unix::fs::PermissionsExt;

        let Some(spec) = current_host_spec() else {
            return;
        };
        if check_system_linker(NativeTarget::Server).is_err() {
            return;
        }

        let tmp = std::env::temp_dir().join(format!("sunrise-e2e-native-{}", uuid::Uuid::new_v4()));
        let engine = EngineId::new("sunrise");
        let commit = "814d486a73389a36d02a4e5b1e04e43edd13a439";
        let rust_ver = "1.99.1";

        // 1. Seed cached sdk.json so fetch_sdk_index runs offline with zero env vars
        let sdk_dir = tmp.join("native/sdk/sunrise").join(commit);
        std::fs::create_dir_all(&sdk_dir).unwrap();
        let sdk_json = serde_json::json!({
            "schema": 1,
            "package_format": 6,
            "build": { "commit": commit, "game": "26.3", "date": "2026-12-02" },
            "toolchain": { "rust": rust_ver },
            "mixins": { "rev": "e".repeat(40), "patch": "" },
            "assets": {},
            "inputs": { "routes": { "api": { "sdk": ["runtime", "api"] } } }
        });
        let sdk_bytes = serde_json::to_vec(&sdk_json).unwrap();
        let sdk_sha = crate::security::sha256_bytes(&sdk_bytes);
        std::fs::write(sdk_dir.join("sdk.json"), &sdk_bytes).unwrap();

        // 2. Seed stamped runtime + api slices for Server target
        let unit = format!("{commit}-{}-server", spec.target);
        let unit_dir = tmp.join("native/s/sunrise").join(&unit);
        let rt_dir = unit_dir.join("runtime");
        let api_dir = unit_dir.join("api");
        std::fs::create_dir_all(rt_dir.join("bin")).unwrap();
        std::fs::create_dir_all(&api_dir).unwrap();
        let slice_exe = publish::engine_exe_name(&engine, NativeTarget::Client);
        let rt_bin = rt_dir.join("bin").join(&slice_exe);
        std::fs::write(&rt_bin, b"prebuilt-server-bin").unwrap();
        std::fs::write(api_dir.join("api.txt"), b"ok").unwrap();

        let write_stamp = |slice_path: &Path, asset_name: &str, files: serde_json::Value| {
            let mut os = slice_path.as_os_str().to_owned();
            os.push(".stamp");
            let stamp = serde_json::json!({
                "index_sha256": sdk_sha,
                "asset": asset_name,
                "files": files,
            });
            std::fs::write(PathBuf::from(os), serde_json::to_vec(&stamp).unwrap()).unwrap();
        };
        write_stamp(
            &rt_dir,
            &format!("runtime-{}-server.tar.xz", spec.target),
            serde_json::json!({ format!("bin/{slice_exe}"): b"prebuilt-server-bin".len() as u64 }),
        );
        write_stamp(
            &api_dir,
            &format!("api-{}-server.tar.xz", spec.target),
            serde_json::json!({ "api.txt": 2u64 }),
        );

        // 3. Seed fake managed toolchain so ensure_toolchain_installed succeeds offline
        let tc_dir = tmp.join("native/r").join(format!("{rust_ver}-{}", spec.target));
        std::fs::create_dir_all(tc_dir.join("bin")).unwrap();
        std::fs::write(tc_dir.join("bin/rustc"), b"#!/bin/sh\n").unwrap();
        std::fs::write(tc_dir.join("bin/cargo"), b"#!/bin/sh\n").unwrap();
        std::fs::write(tc_dir.join(".installed"), rust_ver).unwrap();

        // 4. Seed warm work slot with a sentinel file to trigger warm-slot cold retry
        let slot = slot_dir_key(commit, spec.target, NativeTarget::Server, rust_ver);
        let work_dir = tmp.join("native/w").join(&slot);
        std::fs::create_dir_all(&work_dir).unwrap();
        let warm_sentinel = work_dir.join("stale-warm-marker");
        std::fs::write(&warm_sentinel, b"warm").unwrap();

        // 5. Place base binary + mock cargo-sunrise-mod right beside it
        let base_dir = tmp.join("base");
        std::fs::create_dir_all(&base_dir).unwrap();
        let base_bin = base_dir.join(&slice_exe);
        std::fs::write(&base_bin, b"base-bin").unwrap();

        let lock_log = tmp.join("lock-called.txt");
        let lib_out = work_dir.join("libdemo.so");
        let lib_bytes = b"compiled-demo-dylib";
        let lib_sha = crate::security::sha256_bytes(lib_bytes);
        let identity = format!("{commit} demo 1.0.0 {rust_ver} src123 none unwind");

        let tool_script = base_dir.join("cargo-sunrise-mod");
        let script_body = format!(
            r#"#!/bin/sh
set -eu
cmd="$1"
read -r plan
if [ "$cmd" = "native-check" ]; then
  printf '{{"contract":2,"route":"prebuilt-api","mods":[{{"id":"demo","verdict":{{"kind":"made-for"}}}}]}}
'
  exit 0
fi
if [ "$cmd" = "native-lock" ]; then
  echo locked >> "{lock_log}"
  printf '{{"contract":2,"ok":true}}
'
  exit 0
fi
if [ "$cmd" = "native-build" ]; then
  if [ -f "{warm_sentinel}" ]; then
    printf '{{"event":"failed","error":"stale warm slot cache"}}
'
    exit 1
  fi
  printf '%s' "compiled-demo-dylib" > "{lib_out}"
  printf '{{"event":"built","route":"prebuilt-api","binary":"{rt_bin}","libraries":["{lib_out}"],"mods":["demo"],"records":[{{"file":"libdemo.so","sha256":"{lib_sha}","kind":"mod","mod":"demo","identity":"{identity}"}}],"internals":{{}},"mixins":"{mixins}"}}
'
  exit 0
fi
exit 2
"#,
            lock_log = lock_log.display(),
            warm_sentinel = warm_sentinel.display(),
            lib_out = lib_out.display(),
            rt_bin = rt_bin.display(),
            lib_sha = lib_sha,
            identity = identity,
            mixins = "e".repeat(40),
        );
        std::fs::write(&tool_script, script_body).unwrap();
        std::fs::set_permissions(&tool_script, std::fs::Permissions::from_mode(0o755)).unwrap();

        // 6. Create lockless native mod directory (no Cargo.lock!)
        let mod_src = tmp.join("mods_input/demo");
        std::fs::create_dir_all(&mod_src).unwrap();
        std::fs::write(
            mod_src.join("sunrise-mod.toml"),
            format!("id = 'demo'\nname = 'Demo'\nversion = '1.0.0'\n[native]\ngame = '26.3'\nsunrise = '{commit}'\n"),
        )
        .unwrap();
        std::fs::write(
            mod_src.join("Cargo.toml"),
            "[package]\nname = 'demo'\nversion = '1.0.0'\nedition = '2024'\n",
        )
        .unwrap();

        let base_build = GameBuild {
            id: "sunrise:dev-2026-12-02-814d486".into(),
            engine: engine.clone(),
            version: "dev-2026-12-02-814d486".into(),
            channel: BuildChannel::Dev,
            installed: true,
            prepared: false,
            extras_enabled: true,
            binary_path: Some(base_bin),
            resources_dir: None,
            download_url: None,
            sha256: None,
            commit: Some(commit.into()),
            published_at: None,
        };

        let console = Arc::new(Mutex::new(LogBuffer::new()));
        let cancel = NativeBuildCancellation::new();
        let bundle = read_bundle(&mod_src).unwrap();

        let (outcome, pub_dir) = build_native_pipeline(
            &tmp,
            &engine,
            &base_build,
            vec![bundle],
            NativeTarget::Server,
            &NativeBuildOptions::default(),
            &cancel,
            &|_| {},
            &console,
        )
        .unwrap();

        assert!(!outcome.reused);
        assert_eq!(outcome.built_mods, vec!["demo"]);
        assert!(outcome.binary_path.is_file());
        assert!(pub_dir.join("libdemo.so").is_file());
        // native-lock was invoked for the lockless mod
        assert!(lock_log.is_file());
        // warm sentinel was wiped during cold retry
        assert!(!warm_sentinel.exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn deterministic_compile_error_skips_cold_retry() {
        assert!(is_deterministic_compile_error(
            "error[E0308]: mismatched types\n --> fnr\\patch-applied\\horizon_patched\\src\\lib.rs:1598:46"
        ));
        assert!(is_deterministic_compile_error(
            "error: could not compile `horizon_patched` (lib) due to 1 previous error"
        ));
        assert!(!is_deterministic_compile_error(
            "warm cache corrupted: missing artifact"
        ));
        assert!(!is_deterministic_compile_error(
            "Failed to launch cargo: permission denied"
        ));
    }
}
