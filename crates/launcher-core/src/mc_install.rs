//! Real Minecraft installation discovery (Official Launcher, Prism, MultiMC, Modrinth,
//! ATLauncher, GDLauncher, CurseForge, Dawn Client), `sunrise-prepare` resource preparation,
//! verified local store assembly, and importing vanilla worlds/packs/settings into instances.

use crate::console::{LogBuffer, LogLevel};
use crate::engine::EngineId;
use crate::instance::Instance;
use crate::net::{download_verified_sha1, fetch_safe_bytes, sanitize_path_segment};
use crate::security::sha1_file;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

const MOJANG_JAVA_RUNTIMES_URL: &str =
    "https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DetectedMinecraftInstall {
    pub source: String,
    pub picked_dir: PathBuf,
    pub root_dir: PathBuf,
    pub versions: Vec<String>,
    pub has_assets: bool,
    pub has_libraries: bool,
    pub has_versions: bool,
    pub client_jars: Vec<PathBuf>,
}

impl DetectedMinecraftInstall {
    pub fn is_complete_source(&self) -> bool {
        self.has_assets && self.has_libraries && !self.versions.is_empty()
    }
}

/// Sanitizes a path pasted or typed by a user: trims whitespace, strips matching surrounding
/// quotes (`"..."` or `'...'`, e.g. from Windows "Copy as path"), and expands `~` / `~/...`.
pub fn clean_user_path(raw: &str) -> PathBuf {
    let mut trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed = trimmed[1..trimmed.len() - 1].trim();
    }
    if let Some(home) = dirs::home_dir() {
        if trimmed == "~" {
            return home;
        }
        if let Some(rest) = trimmed
            .strip_prefix("~/")
            .or_else(|| trimmed.strip_prefix("~\\"))
        {
            let normalized = rest.trim_start_matches(['/', '\\']);
            return if normalized.is_empty() {
                home
            } else {
                home.join(normalized)
            };
        }
    }
    PathBuf::from(trimmed)
}

fn without_verbatim(path: PathBuf) -> PathBuf {
    if cfg!(windows)
        && let Some(s) = path.to_str()
        && let Some(rest) = s.strip_prefix(r"\\?\")
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return PathBuf::from(rest);
    }
    path
}

fn canonical_no_verbatim(path: &Path) -> PathBuf {
    without_verbatim(std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
}

fn configure_background_cmd(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Returns known default Minecraft / third-party launcher directories for the current OS.
pub fn known_minecraft_folders() -> Vec<(&'static str, PathBuf)> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let data = dirs::data_dir().unwrap_or_else(|| home.clone());
    let config = dirs::config_dir().unwrap_or_else(|| home.clone());

    let mut list: Vec<(&'static str, PathBuf)> = if cfg!(target_os = "macos") {
        vec![
            ("Official Minecraft Launcher", data.join("minecraft")),
            ("Prism Launcher", data.join("PrismLauncher")),
            ("MultiMC", data.join("MultiMC")),
            ("Modrinth App", data.join("ModrinthApp")),
            ("ATLauncher", data.join("ATLauncher")),
            ("CurseForge App", home.join("Documents/curseforge/minecraft/Install")),
            ("Dawn Client", data.join(".dawn")),
        ]
    } else if cfg!(target_os = "windows") {
        vec![
            ("Official Minecraft Launcher", data.join(".minecraft")),
            ("Prism Launcher", data.join("PrismLauncher")),
            ("Modrinth App", data.join("ModrinthApp")),
            ("ATLauncher", data.join("ATLauncher")),
            ("CurseForge App", home.join("curseforge/minecraft/Install")),
            ("Dawn Client", data.join(".dawn")),
        ]
    } else {
        let flatpak = |app: &str, rest: &str| home.join(".var/app").join(app).join(rest);
        vec![
            ("Official Minecraft Launcher", home.join(".minecraft")),
            (
                "Official Minecraft Launcher (Flatpak)",
                flatpak("com.mojang.Minecraft", ".minecraft"),
            ),
            ("Prism Launcher", data.join("PrismLauncher")),
            (
                "Prism Launcher (Flatpak)",
                flatpak("org.prismlauncher.PrismLauncher", "data/PrismLauncher"),
            ),
            ("MultiMC", data.join("multimc")),
            ("Modrinth App", data.join("ModrinthApp")),
            (
                "Modrinth App (Flatpak)",
                flatpak("com.modrinth.ModrinthApp", "data/ModrinthApp"),
            ),
            ("ATLauncher", data.join("atlauncher")),
            (
                "ATLauncher (Flatpak)",
                flatpak("com.atlauncher.ATLauncher", "data/atlauncher"),
            ),
            ("CurseForge App", home.join("Documents/curseforge/minecraft/Install")),
            ("Dawn Client", home.join(".dawn")),
        ]
    };

    list.extend([
        ("Modrinth App (Legacy)", data.join("com.modrinth.theseus")),
        ("GDLauncher", data.join("gdlauncher_carbon")),
        ("GDLauncher Next", config.join("gdlauncher_next")),
    ]);
    list
}

fn has_mc_layout(p: &Path) -> bool {
    (p.join("libraries").is_dir() && p.join("assets").is_dir())
        || (p.join("versions").is_dir() && (p.join("libraries").is_dir() || p.join("assets").is_dir()))
        || p.join("meta/net.minecraft").is_dir()
        || p.join("configs/json/minecraft").is_dir()
}

/// Resolves the shared resource base (holding `versions/`, `libraries/`, `assets/`) for a
/// picked directory, handling Modrinth App `profiles/` -> `meta/`, Prism/MultiMC/GDLauncher
/// `instances/`, ATLauncher, CurseForge `Install/`, and Dawn Client caches.
pub fn resolve_minecraft_base(dir: &Path) -> PathBuf {
    let cleaned = clean_user_path(&dir.to_string_lossy());

    if let Some(dawn) = cleaned.ancestors().find(|a| {
        a.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(".dawn"))
    }) {
        let cache = dawn.join("cache/minecraft");
        if cache.is_dir() {
            return cache;
        }
    }

    for anc in cleaned.ancestors().take(5) {
        for sub in ["meta", "data", "datastore", "cache/minecraft", "Install"] {
            let candidate = anc.join(sub);
            if has_mc_layout(&candidate) {
                return candidate;
            }
        }
        if has_mc_layout(anc) {
            return anc.to_path_buf();
        }
    }

    cleaned
}

/// Enumerates all candidate Minecraft base directories (including `meta/`, `data/`,
/// `datastore/`, `cache/minecraft/`, `Install/`), excluding `own_store` and deduplicating
/// canonical paths.
pub fn candidate_bases(chosen: Option<&Path>, own_store: &Path) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut push_with_ancestors = |raw: &Path| {
        let cleaned = clean_user_path(&raw.to_string_lossy());
        if cleaned.as_os_str().is_empty() {
            return;
        }
        for anc in cleaned.ancestors().take(5) {
            roots.push(anc.to_path_buf());
        }
        if let Some(parent) = cleaned
            .ancestors()
            .find(|a| {
                a.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                    n.eq_ignore_ascii_case("instances") || n.eq_ignore_ascii_case("profiles")
                })
            })
            .and_then(Path::parent)
        {
            roots.push(parent.to_path_buf());
        }
        if let Some(dawn) = cleaned.ancestors().find(|a| {
            a.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(".dawn"))
        }) {
            roots.push(dawn.to_path_buf());
        }
    };

    if let Some(dir) = chosen {
        push_with_ancestors(dir);
    }
    for var in ["SUNRISE_MINECRAFT_DIR", "HORIZON_MINECRAFT_DIR"] {
        if let Ok(env_dir) = std::env::var(var)
            && !env_dir.trim().is_empty()
        {
            push_with_ancestors(Path::new(&env_dir));
        }
    }
    for (_, path) in known_minecraft_folders() {
        roots.push(path);
    }

    let own_canon = canonical_no_verbatim(own_store);
    let mut seen_canon: Vec<PathBuf> = Vec::new();
    let mut bases: Vec<PathBuf> = Vec::new();

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let subdirs: [PathBuf; 5] = [
            root.join("meta"),
            root.join("data"),
            root.join("datastore"),
            root.join("cache/minecraft"),
            root.join("Install"),
        ];
        for base in std::iter::once(root).chain(subdirs) {
            if !base.is_dir() {
                continue;
            }
            let canon = canonical_no_verbatim(&base);
            if canon == own_canon || seen_canon.contains(&canon) {
                continue;
            }
            seen_canon.push(canon);
            bases.push(without_verbatim(base));
        }
    }

    bases
}

/// Inspects a directory for Minecraft game files (`versions/`, `assets/`, `libraries/`, client jars).
pub fn inspect_minecraft_dir(dir: &Path, source_label: &str) -> Option<DetectedMinecraftInstall> {
    let cleaned = clean_user_path(&dir.to_string_lossy());
    if !cleaned.is_dir() {
        return None;
    }
    let root_dir = resolve_minecraft_base(&cleaned);
    let has_assets =
        root_dir.join("assets/indexes").is_dir() && root_dir.join("assets/objects").is_dir();
    let has_libraries = root_dir.join("libraries").is_dir();

    let mut versions = Vec::new();
    let mut client_jars = Vec::new();

    // Standard Official & Modrinth `versions/<ver>` and loader-suffixed `versions/<ver>-<loader>`
    if let Ok(entries) = std::fs::read_dir(root_dir.join("versions")) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let name = entry.file_name().to_string_lossy().to_string();
                let jar = p.join(format!("{name}.jar"));
                let json = p.join(format!("{name}.json"));
                if jar.is_file() || json.is_file() {
                    let base_ver = name
                        .split_once('-')
                        .map(|(v, _)| v.to_string())
                        .unwrap_or_else(|| name.clone());
                    if !versions.iter().any(|v| v == &name) {
                        versions.push(name);
                    }
                    if !versions.iter().any(|v| v == &base_ver) {
                        versions.push(base_ver);
                    }
                    if jar.is_file() {
                        client_jars.push(jar);
                    }
                }
            }
        }
    }

    // Prism/MultiMC `meta/net.minecraft/*.json` and Maven client jars
    if let Ok(entries) = std::fs::read_dir(root_dir.join("meta/net.minecraft")) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("json")
                && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                && !versions.iter().any(|v| v == stem)
            {
                versions.push(stem.to_string());
                let prism_jar = root_dir.join(format!(
                    "libraries/com/mojang/minecraft/{stem}/minecraft-{stem}-client.jar"
                ));
                if prism_jar.is_file() {
                    client_jars.push(prism_jar);
                }
            }
        }
    }

    // ATLauncher `configs/json/minecraft/*.json`
    if let Ok(entries) = std::fs::read_dir(root_dir.join("configs/json/minecraft")) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("json")
                && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                && !versions.iter().any(|v| v == stem)
            {
                versions.push(stem.to_string());
            }
        }
    }

    // ATLauncher/GDLauncher Maven client jars
    if let Ok(entries) = std::fs::read_dir(root_dir.join("libraries/net/minecraft/client")) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                let ver = entry.file_name().to_string_lossy().to_string();
                let jar = entry.path().join(format!("client-{ver}.jar"));
                if jar.is_file() {
                    if !versions.iter().any(|v| v == &ver) {
                        versions.push(ver);
                    }
                    client_jars.push(jar);
                }
            }
        }
    }

    versions.sort();
    versions.dedup();
    let has_versions = !versions.is_empty();

    if !has_assets && !has_libraries && !has_versions {
        return None;
    }

    Some(DetectedMinecraftInstall {
        source: source_label.to_string(),
        picked_dir: cleaned,
        root_dir,
        versions,
        has_assets,
        has_libraries,
        has_versions,
        client_jars,
    })
}

/// Discovers real Minecraft installations on this computer (custom path, `SUNRISE_MINECRAFT_DIR`,
/// Official Launcher, Prism Launcher, MultiMC, Modrinth App, ATLauncher, GDLauncher, CurseForge,
/// Dawn Client).
pub fn detect_minecraft_installations(custom_dir: Option<&Path>) -> Vec<DetectedMinecraftInstall> {
    let mut candidates: Vec<(String, PathBuf)> = Vec::new();
    if let Some(custom) = custom_dir {
        candidates.push((
            "Configured Minecraft Folder".into(),
            clean_user_path(&custom.to_string_lossy()),
        ));
    }
    for var in ["SUNRISE_MINECRAFT_DIR", "HORIZON_MINECRAFT_DIR"] {
        if let Ok(env_dir) = std::env::var(var)
            && !env_dir.trim().is_empty()
        {
            candidates.push((var.into(), clean_user_path(&env_dir)));
        }
    }
    for (label, path) in known_minecraft_folders() {
        candidates.push((label.to_string(), path));
    }

    let mut seen_canon: Vec<PathBuf> = Vec::new();
    let mut found = Vec::new();
    for (label, path) in candidates {
        if let Some(info) = inspect_minecraft_dir(&path, &label) {
            let canon = canonical_no_verbatim(&info.root_dir);
            if !seen_canon.contains(&canon) {
                seen_canon.push(canon);
                found.push(info);
            }
        }
    }
    found
}

/// Discovers Java installations (`JAVA_HOME` and common launcher runtime directories).
pub fn detect_java_homes() -> Vec<(String, PathBuf)> {
    let mut homes = Vec::new();
    if let Ok(jh) = std::env::var("JAVA_HOME")
        && !jh.trim().is_empty()
    {
        let p = PathBuf::from(jh);
        if p.is_dir() {
            homes.push(("JAVA_HOME".into(), p));
        }
    }
    if let Some(home) = dirs::home_dir() {
        let jvm_dir = Path::new("/usr/lib/jvm");
        if let Ok(entries) = std::fs::read_dir(jvm_dir) {
            for e in entries.flatten() {
                if e.path().is_dir() {
                    homes.push((
                        format!("System JVM ({})", e.file_name().to_string_lossy()),
                        e.path(),
                    ));
                }
            }
        }
        let mc_runtimes = home.join(".minecraft/runtime");
        if let Ok(entries) = std::fs::read_dir(mc_runtimes) {
            for e in entries.flatten() {
                if e.path().is_dir() {
                    homes.push((
                        format!("Minecraft Runtime ({})", e.file_name().to_string_lossy()),
                        e.path(),
                    ));
                }
            }
        }
    }
    homes
}

/// Locates `horizon-prepare[.exe]` or `sunrise-prepare[.exe]` beside an installed engine client executable.
pub fn find_preparer_binary(client_binary: &Path) -> Option<PathBuf> {
    let fname = client_binary
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let names: &[&str] = match (fname.starts_with("horizon"), cfg!(target_os = "windows")) {
        (true, true) => &["horizon-prepare.exe", "sunrise-prepare.exe"],
        (true, false) => &["horizon-prepare", "sunrise-prepare"],
        (false, true) => &["sunrise-prepare.exe", "horizon-prepare.exe"],
        (false, false) => &["sunrise-prepare", "horizon-prepare"],
    };
    let dir = client_binary.parent()?;
    names.iter().map(|n| dir.join(n)).find(|c| c.is_file())
}

/// Locates the engine-matching `horizon-prepare[.exe]` or `sunrise-prepare[.exe]` beside `client_binary`.
pub fn find_preparer_binary_for_engine(client_binary: &Path, engine: &EngineId) -> Option<PathBuf> {
    let preferred = match (engine.as_str(), cfg!(target_os = "windows")) {
        ("horizon", true) => "horizon-prepare.exe",
        ("horizon", false) => "horizon-prepare",
        (_, true) => "sunrise-prepare.exe",
        (_, false) => "sunrise-prepare",
    };
    if let Some(dir) = client_binary.parent() {
        let candidate = dir.join(preferred);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    find_preparer_binary(client_binary)
}

/// Returns the prepared resources directory for a given engine and build version.
pub fn prepared_resources_dir(data_root: &Path, engine: &EngineId, build_version: &str) -> PathBuf {
    data_root
        .join("prepared")
        .join(engine.as_str())
        .join(sanitize_path_segment(build_version))
}

/// Checks whether `prepared_dir` passes `{horizon,sunrise}-prepare --check` (or contains prepared markers).
pub fn check_prepared_resources(client_binary: Option<&Path>, prepared_dir: &Path) -> bool {
    if !prepared_dir.is_dir() {
        return false;
    }
    if let Some(bin) = client_binary
        && let Some(preparer) = find_preparer_binary(bin)
        && let Some(prep_root) = preparer.parent()
    {
        let mut cmd = Command::new(&preparer);
        configure_background_cmd(&mut cmd);
        let status = cmd
            .current_dir(prep_root)
            .arg("--root")
            .arg(prep_root)
            .arg("--check")
            .arg("--output")
            .arg(prepared_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Ok(st) = status {
            return st.success();
        }
    }
    [
        "horizon-resources.json",
        "horizon-data.bin",
        "sunrise-resources.json",
        "sunrise-data.bin",
    ]
    .iter()
    .any(|marker| prepared_dir.join(marker).is_file())
}

/// Resolves Horizon's local prepared resources directory under `<parent>/.local/horizon-client/<version>`,
/// preferring the Minecraft version pinned by `research-lock.json` beside the binary and falling back
/// to scanning `.local/horizon-client/` for the newest prepared directory.
pub fn find_horizon_local_resources(parent: &Path) -> Option<PathBuf> {
    let base = parent.join(".local").join("horizon-client");
    if let Some(pins) = LockPins::read(parent) {
        let pinned = base.join(&pins.version);
        if pinned.is_dir() {
            return Some(pinned);
        }
    }
    if let Ok(entries) = std::fs::read_dir(&base) {
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        if let Some(marked) = dirs.iter().rev().find(|d| {
            d.join("horizon-resources.json").is_file() || d.join("horizon-data.bin").is_file()
        }) {
            return Some(marked.clone());
        }
        if let Some(last) = dirs.into_iter().last() {
            return Some(last);
        }
    }
    None
}

#[derive(Debug, Clone)]
struct LockPins {
    version: String,
    manifest_sha1: String,
    accepted_manifests: Vec<String>,
    client_sha1: String,
    server_sha1: String,
    java_major: u32,
}

impl LockPins {
    fn read(prep_root: &Path) -> Option<Self> {
        let raw = std::fs::read_to_string(prep_root.join("research-lock.json")).ok()?;
        let lock: Value = serde_json::from_str(&raw).ok()?;
        let mc = lock.get("minecraft")?;
        let version = mc.get("version")?.as_str()?.to_string();
        if version.is_empty()
            || !version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            || version == "."
            || version == ".."
        {
            return None;
        }
        let manifest_sha1 = mc.get("manifest_sha1")?.as_str()?.to_ascii_lowercase();
        let mut accepted_manifests = vec![manifest_sha1.clone()];
        if let Some(list) = mc.get("accepted_manifest_sha1").and_then(Value::as_array) {
            for v in list.iter().filter_map(Value::as_str) {
                let s = v.to_ascii_lowercase();
                if !accepted_manifests.contains(&s) {
                    accepted_manifests.push(s);
                }
            }
        }
        let client_sha1 = mc.get("client_sha1")?.as_str()?.to_ascii_lowercase();
        let server_sha1 = mc.get("server_sha1")?.as_str()?.to_ascii_lowercase();
        let java_major = mc
            .get("java_major")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(25);

        Some(Self {
            version,
            manifest_sha1,
            accepted_manifests,
            client_sha1,
            server_sha1,
            java_major,
        })
    }
}

fn push_log(log_buffer: &Arc<Mutex<LogBuffer>>, level: LogLevel, msg: impl Into<String>) {
    if let Ok(mut buf) = log_buffer.lock() {
        buf.push(level, "prepare", msg);
    }
}

fn safe_relative_path(rel: &str) -> Option<PathBuf> {
    if rel.trim().is_empty() {
        return None;
    }
    let normalized = rel.replace('\\', "/");
    let p = Path::new(&normalized);
    if p.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => out.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn copy_checked_sha1(
    src: &Path,
    dst: &Path,
    expected_sha1: &str,
    expected_size: Option<u64>,
) -> Result<bool> {
    let Ok(meta) = std::fs::metadata(src) else {
        return Ok(false);
    };
    if !meta.is_file() || expected_size.is_some_and(|want| meta.len() != want) {
        return Ok(false);
    }
    let want = expected_sha1.trim().to_ascii_lowercase();
    let Ok(actual) = sha1_file(src) else {
        return Ok(false);
    };
    if !actual.eq_ignore_ascii_case(&want) {
        return Ok(false);
    }

    if dst.is_file()
        && sha1_file(dst).is_ok_and(|existing| existing.eq_ignore_ascii_case(&want))
    {
        return Ok(true);
    }

    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".into());
    let tmp = dst.with_file_name(format!(".{name}.copy-{}", std::process::id()));
    std::fs::copy(src, &tmp)?;
    #[cfg(windows)]
    if dst.exists() {
        let _ = std::fs::remove_file(dst);
    }
    if let Err(e) = std::fs::rename(&tmp, dst) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(true)
}

fn maven_path(name: &str) -> Option<String> {
    let (name, extension) = name.split_once('@').unwrap_or((name, "jar"));
    let parts: Vec<&str> = name.split(':').collect();
    let (group, artifact, version) = match parts[..] {
        [group, artifact, version] | [group, artifact, version, _] => (group, artifact, version),
        _ => return None,
    };
    let classifier = parts.get(3).map(|c| format!("-{c}")).unwrap_or_default();
    let unsafe_part = |p: &str| p.is_empty() || p.contains(['/', '\\']) || p.contains("..");
    if parts.iter().any(|p| unsafe_part(p)) || unsafe_part(extension) {
        return None;
    }
    Some(format!(
        "{}/{artifact}/{version}/{artifact}-{version}{classifier}.{extension}",
        group.replace('.', "/")
    ))
}

fn prism_native_path(rel: &str) -> Option<String> {
    let norm = rel.replace('\\', "/");
    let (dir, file) = norm.rsplit_once('/')?;
    let (artifact_dir, version) = dir.rsplit_once('/')?;
    let (group, artifact) = artifact_dir.rsplit_once('/')?;
    let prefix = format!("{artifact}-{version}-natives-");
    let os = file.strip_prefix(&prefix)?.strip_suffix(".jar")?;
    if os.is_empty() {
        return None;
    }
    Some(format!(
        "{group}/{artifact}-natives-{os}/{version}/{artifact}-natives-{os}-{version}.jar"
    ))
}

fn meta_client_jar(base: &Path, version: &str) -> Option<String> {
    let meta = std::fs::read_to_string(base.join(format!("meta/net.minecraft/{version}.json"))).ok()?;
    let val: Value = serde_json::from_str(&meta).ok()?;
    maven_path(val["mainJar"]["name"].as_str()?).map(|p| format!("libraries/{p}"))
}

fn candidate_client_jars(base: &Path, version: &str) -> Vec<PathBuf> {
    let mut jars = Vec::new();
    if let Some(prism_main) = meta_client_jar(base, version) {
        jars.push(base.join(prism_main));
    }
    jars.push(base.join(format!("versions/{version}/{version}.jar")));
    jars.push(base.join(format!(
        "libraries/com/mojang/minecraft/{version}/minecraft-{version}-client.jar"
    )));
    jars.push(base.join(format!(
        "libraries/net/minecraft/client/{version}/client-{version}.jar"
    )));

    let prefix = format!("{version}-");
    if let Ok(entries) = std::fs::read_dir(base.join("versions")) {
        let mut loader_jars = Vec::new();
        for entry in entries.flatten() {
            if entry.path().is_dir()
                && let Some(name) = entry.file_name().to_str()
                && name.starts_with(&prefix)
            {
                let jar = entry.path().join(format!("{name}.jar"));
                if jar.is_file() {
                    loader_jars.push(jar);
                }
            }
        }
        loader_jars.sort();
        jars.extend(loader_jars);
    }

    jars
}

fn mojang_os_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "osx"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}

fn mojang_arch_matches(rule_arch: &str) -> bool {
    match std::env::consts::ARCH {
        "x86_64" => matches!(rule_arch, "x86_64" | "amd64" | "x64"),
        "aarch64" => matches!(rule_arch, "arm64" | "aarch64"),
        "x86" => matches!(rule_arch, "x86" | "i686"),
        other => rule_arch == other,
    }
}

fn library_allowed_for_current_os(lib: &Value) -> bool {
    let Some(rules) = lib.get("rules").and_then(Value::as_array) else {
        return true;
    };
    if rules.is_empty() {
        return true;
    }
    let current_os = mojang_os_name();
    let mut allowed = false;
    for rule in rules {
        let action = rule.get("action").and_then(Value::as_str);
        let os_obj = rule.get("os");
        let os_matches = match os_obj {
            None => true,
            Some(os) => {
                let name_ok = os
                    .get("name")
                    .and_then(Value::as_str)
                    .is_none_or(|n| n == current_os);
                let arch_ok = os
                    .get("arch")
                    .and_then(Value::as_str)
                    .is_none_or(mojang_arch_matches);
                name_ok && arch_ok
            }
        };
        if os_matches {
            allowed = action == Some("allow");
        }
    }
    allowed
}

fn java_executable_name() -> &'static str {
    if cfg!(windows) {
        "java.exe"
    } else {
        "java"
    }
}

fn probe_java_major(java_exe: &Path) -> Option<u32> {
    if !java_exe.is_file() {
        return None;
    }
    let mut cmd = Command::new(java_exe);
    configure_background_cmd(&mut cmd);
    for var in ["JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS"] {
        cmd.env_remove(var);
    }
    let output = cmd
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if combined.contains("Unable to locate a Java Runtime") {
        return None;
    }
    let token = combined
        .split_whitespace()
        .skip_while(|w| *w != "version")
        .nth(1)?;
    let mut parts = token.trim_matches('"').split(['.', '-', '+', '_']);
    let first: u32 = parts.next()?.parse().ok()?;
    if first == 1 {
        parts.next().and_then(|p| p.parse().ok())
    } else {
        Some(first)
    }
}

fn scan_java_homes_recursive(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if !dir.is_dir() {
        return;
    }
    let exe = java_executable_name();
    if dir.join("bin").join(exe).is_file() {
        out.push(without_verbatim(dir.to_path_buf()));
        return;
    }
    let bundle_home = dir.join("Contents/Home");
    if bundle_home.join("bin").join(exe).is_file() {
        out.push(without_verbatim(bundle_home));
        return;
    }
    if depth == 0 {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut children: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        children.sort();
        for child in children {
            scan_java_homes_recursive(&child, depth - 1, out);
        }
    }
}

fn find_compatible_java(
    required_major: u32,
    explicit: Option<&Path>,
    candidates: &[PathBuf],
    own_store: &Path,
) -> Option<PathBuf> {
    let mut potential_homes: Vec<PathBuf> = Vec::new();

    if let Some(exp) = explicit {
        potential_homes.push(without_verbatim(exp.to_path_buf()));
    }
    if let Some(jh) = std::env::var_os("JAVA_HOME").filter(|v| !v.is_empty()) {
        potential_homes.push(PathBuf::from(jh));
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        let exe = java_executable_name();
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(exe);
            if candidate.is_file() {
                let real = canonical_no_verbatim(&candidate);
                if let Some(bin) = real.parent()
                    && bin.file_name().and_then(|n| n.to_str()) == Some("bin")
                    && !(cfg!(target_os = "macos") && bin == Path::new("/usr/bin"))
                    && let Some(home) = bin.parent()
                {
                    potential_homes.push(home.to_path_buf());
                }
            }
        }
    }

    let mut scan_roots: Vec<PathBuf> = Vec::new();
    for runtime_sub in ["runtime", "java_versions", "java", "runtimes/minecraft", "runtimes"] {
        scan_roots.push(own_store.join(runtime_sub));
    }
    for base in candidates {
        for runtime_sub in ["runtime", "java_versions", "java", "runtimes/minecraft", "runtimes"] {
            scan_roots.push(base.join(runtime_sub));
        }
    }
    if let Some(home) = dirs::home_dir() {
        if cfg!(windows) {
            scan_roots.push(
                home.join(
                    "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime",
                ),
            );
            for var in ["ProgramFiles", "ProgramW6432"] {
                if let Some(base) = std::env::var_os(var).filter(|v| !v.is_empty()) {
                    for vendor in [
                        "Eclipse Adoptium",
                        "Java",
                        "Microsoft",
                        "Zulu",
                        "BellSoft",
                        "Amazon Corretto",
                        "Semeru",
                        "OpenJDK",
                    ] {
                        scan_roots.push(PathBuf::from(&base).join(vendor));
                    }
                }
            }
        } else if cfg!(target_os = "macos") {
            scan_roots.push(PathBuf::from("/Library/Java/JavaVirtualMachines"));
            scan_roots.push(home.join("Library/Java/JavaVirtualMachines"));
        } else {
            for sys in ["/usr/lib/jvm", "/usr/java", "/usr/local/lib/jvm"] {
                scan_roots.push(PathBuf::from(sys));
            }
        }
        scan_roots.push(home.join(".jdks"));
        scan_roots.push(home.join(".sdkman/candidates/java"));
    }

    for root in scan_roots {
        scan_java_homes_recursive(&root, 4, &mut potential_homes);
    }

    let mut seen_canon = Vec::new();
    let exe = java_executable_name();
    for home in potential_homes {
        let canon = canonical_no_verbatim(&home);
        if seen_canon.contains(&canon) {
            continue;
        }
        seen_canon.push(canon.clone());
        let java_exe = canon.join("bin").join(exe);
        if let Some(major) = probe_java_major(&java_exe)
            && major >= required_major
        {
            return Some(canon);
        }
    }
    None
}

fn mojang_java_platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("mac-os-arm64"),
        ("macos", "x86_64") => Some("mac-os"),
        ("linux", "x86_64") => Some("linux"),
        ("linux", "x86") => Some("linux-i386"),
        ("windows", "x86_64") => Some("windows-x64"),
        ("windows", "aarch64") => Some("windows-arm64"),
        ("windows", "x86") => Some("windows-x86"),
        _ => None,
    }
}

#[cfg(unix)]
fn link_stays_inside(link_rel: &Path, target: &str) -> bool {
    let mut depth = link_rel.components().count().saturating_sub(1);
    for c in Path::new(target).components() {
        match c {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir if depth > 0 => depth -= 1,
            _ => return false,
        }
    }
    true
}

fn download_mojang_java_runtime(
    component: &str,
    runtime_root: &Path,
    log_buffer: &Arc<Mutex<LogBuffer>>,
) -> Result<PathBuf> {
    let platform = mojang_java_platform()
        .ok_or_else(|| anyhow::anyhow!("Mojang provides no prebuilt Java runtime for this OS/arch"))?;
    let index_bytes = fetch_safe_bytes(MOJANG_JAVA_RUNTIMES_URL, 60)?;
    let index: Value = serde_json::from_slice(&index_bytes)?;
    let entry = &index[platform][component][0];
    if entry.is_null() {
        bail!("Mojang has no Java component '{component}' for {platform}");
    }
    let manifest_info = &entry["manifest"];
    let manifest_url = manifest_info["url"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Missing manifest URL for Java component {component}"))?;
    let manifest_sha1 = manifest_info["sha1"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Missing manifest SHA-1 for Java component {component}"))?;

    let component_manifest_path = runtime_root
        .join(sanitize_path_segment(component))
        .join(platform)
        .join("manifest.json");
    download_verified_sha1(manifest_url, &component_manifest_path, manifest_sha1, 60)?;

    let manifest_raw = std::fs::read(&component_manifest_path)?;
    let manifest: Value = serde_json::from_slice(&manifest_raw)?;
    let files = manifest["files"]
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("Java component manifest lists no files"))?;

    let home = runtime_root
        .join(sanitize_path_segment(component))
        .join(platform)
        .join(sanitize_path_segment(component));

    push_log(
        log_buffer,
        LogLevel::Info,
        format!(
            "Downloading Mojang Java runtime '{component}' ({} entries)...",
            files.len()
        ),
    );

    let mut executables: Vec<PathBuf> = Vec::new();
    let mut links: Vec<(PathBuf, PathBuf, String)> = Vec::new();

    for (rel_str, file_info) in files {
        let Some(rel_path) = safe_relative_path(rel_str) else {
            bail!("Unsafe path in Java manifest: '{rel_str}'");
        };
        let dest = home.join(&rel_path);
        match file_info["type"].as_str() {
            Some("directory") => {
                std::fs::create_dir_all(&dest)?;
            }
            Some("file") => {
                let raw = &file_info["downloads"]["raw"];
                let url = raw["url"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("Missing download URL for {rel_str}"))?;
                let sha1 = raw["sha1"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("Missing SHA-1 for {rel_str}"))?;
                download_verified_sha1(url, &dest, sha1, 120)?;
                if file_info["executable"] == Value::Bool(true) {
                    executables.push(dest);
                }
            }
            Some("link") => {
                if let Some(target) = file_info["target"].as_str() {
                    links.push((rel_path, dest, target.to_string()));
                }
            }
            _ => {}
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in executables {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        }
        for (rel_path, path, target) in links {
            if !link_stays_inside(&rel_path, &target) {
                bail!("Unsafe symlink target '{target}' in Java manifest");
            }
            let _ = std::fs::remove_file(&path);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::os::unix::fs::symlink(&target, &path)?;
        }
    }
    #[cfg(not(unix))]
    let _ = (executables, links);

    let mac_home = home.join("jre.bundle/Contents/Home");
    if mac_home.join("bin").join(java_executable_name()).is_file() {
        Ok(mac_home)
    } else {
        Ok(home)
    }
}

struct AssembledStore {
    minecraft_dir: PathBuf,
    assets_dir: Option<PathBuf>,
    server_jar: PathBuf,
    java_home: Option<PathBuf>,
}

fn assemble_local_store(
    pins: &LockPins,
    chosen: Option<&Path>,
    explicit_server_jar: Option<&Path>,
    explicit_java_home: Option<&Path>,
    data_root: &Path,
    log_buffer: &Arc<Mutex<LogBuffer>>,
) -> Result<AssembledStore> {
    let own_store = without_verbatim(data_root.join("minecraft"));
    let candidates = candidate_bases(chosen, &own_store);
    let v = &pins.version;

    // 1. Version manifest (`versions/<v>/<v>.json`)
    let manifest_dst = own_store.join("versions").join(v).join(format!("{v}.json"));
    let has_primary = manifest_dst.is_file()
        && sha1_file(&manifest_dst).is_ok_and(|h| h.eq_ignore_ascii_case(&pins.manifest_sha1));
    if !has_primary {
        let mut copied = false;
        'outer_manifest: for want_sha1 in &pins.accepted_manifests {
            for base in &candidates {
                for rel in [
                    format!("versions/{v}/{v}.json"),
                    format!("configs/json/minecraft/{v}.json"),
                ] {
                    if copy_checked_sha1(&base.join(&rel), &manifest_dst, want_sha1, None)? {
                        copied = true;
                        break 'outer_manifest;
                    }
                }
            }
        }
        if !copied {
            push_log(
                log_buffer,
                LogLevel::Info,
                format!("Downloading pinned {v} version manifest from Mojang..."),
            );
            let url = format!(
                "https://piston-meta.mojang.com/v1/packages/{}/{v}.json",
                pins.manifest_sha1
            );
            download_verified_sha1(&url, &manifest_dst, &pins.manifest_sha1, 60)?;
        }
    }

    let manifest_raw = std::fs::read_to_string(&manifest_dst)?;
    let manifest: Value = serde_json::from_str(&manifest_raw)?;

    // 2. Client JAR (`versions/<v>/<v>.jar`) — MUST come from user's own local Minecraft install
    let client_dst = own_store.join("versions").join(v).join(format!("{v}.jar"));
    let client_size = manifest["downloads"]["client"]["size"].as_u64();
    let client_ready = client_dst.is_file()
        && sha1_file(&client_dst).is_ok_and(|h| h.eq_ignore_ascii_case(&pins.client_sha1));
    if !client_ready {
        let mut found_client = false;
        'client_search: for base in &candidates {
            for candidate_jar in candidate_client_jars(base, v) {
                if copy_checked_sha1(&candidate_jar, &client_dst, &pins.client_sha1, client_size)?
                {
                    found_client = true;
                    break 'client_search;
                }
            }
        }
        if !found_client {
            let searched = if candidates.is_empty() {
                "  (none found)".to_string()
            } else {
                candidates
                    .iter()
                    .map(|p| format!("  - {}", p.display()))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            bail!(
                "Could not find a verified local Minecraft {v} client.jar (SHA-1 {}).\n\
                 Launch Minecraft {v} once in your Minecraft launcher (Modrinth App, Prism Launcher, MultiMC, Official Launcher, ATLauncher, GDLauncher, CurseForge, or Dawn Client) so it downloads the game files, then click Prepare Resources again.\n\
                 Searched folders:\n{searched}",
                pins.client_sha1
            );
        }
    }

    // 3. Client libraries (`libraries/<rel>`)
    let current_os = mojang_os_name();
    let arch_bits = if cfg!(target_pointer_width = "32") {
        "32"
    } else {
        "64"
    };
    if let Some(libs) = manifest.get("libraries").and_then(Value::as_array) {
        let mut download_count = 0usize;
        for lib in libs.iter().filter(|l| library_allowed_for_current_os(l)) {
            let mut artifacts: Vec<&Value> = Vec::new();
            if let Some(art) = lib.get("downloads").and_then(|d| d.get("artifact"))
                && !art.is_null()
            {
                artifacts.push(art);
            }
            if let Some(native_tpl) = lib
                .get("natives")
                .and_then(|n| n.get(current_os))
                .and_then(Value::as_str)
            {
                let native_key = native_tpl.replace("${arch}", arch_bits);
                if let Some(native_art) = lib
                    .get("downloads")
                    .and_then(|d| d.get("classifiers"))
                    .and_then(|c| c.get(&native_key))
                    && !native_art.is_null()
                {
                    artifacts.push(native_art);
                }
            }

            for art in artifacts {
                let Some(rel_str) = art.get("path").and_then(Value::as_str) else {
                    continue;
                };
                let Some(sha1) = art.get("sha1").and_then(Value::as_str) else {
                    continue;
                };
                let Some(rel_path) = safe_relative_path(rel_str) else {
                    bail!("Unsafe library path in manifest: '{rel_str}'");
                };
                let lib_dst = own_store.join("libraries").join(&rel_path);
                if lib_dst.is_file()
                    && sha1_file(&lib_dst).is_ok_and(|h| h.eq_ignore_ascii_case(sha1))
                {
                    continue;
                }
                let size = art.get("size").and_then(Value::as_u64);
                let mut copied = false;
                let prism_alt = prism_native_path(rel_str).and_then(|s| safe_relative_path(&s));
                for base in &candidates {
                    if copy_checked_sha1(&base.join("libraries").join(&rel_path), &lib_dst, sha1, size)?
                    {
                        copied = true;
                        break;
                    }
                    if let Some(alt_rel) = &prism_alt
                        && copy_checked_sha1(
                            &base.join("libraries").join(alt_rel),
                            &lib_dst,
                            sha1,
                            size,
                        )?
                    {
                        copied = true;
                        break;
                    }
                }
                if !copied
                    && let Some(url) = art.get("url").and_then(Value::as_str)
                    && !url.trim().is_empty()
                {
                    if download_count == 0 {
                        push_log(
                            log_buffer,
                            LogLevel::Info,
                            "Downloading missing/pinned Java libraries from Mojang...",
                        );
                    }
                    download_verified_sha1(url, &lib_dst, sha1, 60)?;
                    download_count += 1;
                }
            }
        }
    }

    // 4. Assets dir (`assets/indexes/<id>.json` + `assets/objects/`)
    let index_id = manifest["assetIndex"]["id"]
        .as_str()
        .map(sanitize_path_segment)
        .filter(|s| !s.is_empty());
    let assets_dir = candidates
        .iter()
        .find(|base| {
            let objects_ok = base.join("assets/objects").is_dir();
            let index_ok = index_id
                .as_deref()
                .map(|id| base.join(format!("assets/indexes/{id}.json")).is_file())
                .unwrap_or_else(|| base.join("assets/indexes").is_dir());
            objects_ok && index_ok
        })
        .or_else(|| {
            candidates
                .iter()
                .find(|base| base.join("assets/indexes").is_dir() && base.join("assets/objects").is_dir())
        })
        .map(|base| base.join("assets"));

    // 5. Server JAR (`data_root/server-jars/<v>.jar`)
    let server_jar = if let Some(explicit) = explicit_server_jar {
        without_verbatim(explicit.to_path_buf())
    } else {
        let server_dst = without_verbatim(data_root.join("server-jars").join(format!("{v}.jar")));
        let server_ready = server_dst.is_file()
            && sha1_file(&server_dst).is_ok_and(|h| h.eq_ignore_ascii_case(&pins.server_sha1));
        if !server_ready {
            let server_url = manifest["downloads"]["server"]["url"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Manifest for {v} has no server download URL"))?;
            push_log(
                log_buffer,
                LogLevel::Info,
                format!("Downloading pinned Minecraft {v} server.jar from Mojang..."),
            );
            download_verified_sha1(server_url, &server_dst, &pins.server_sha1, 180)?;
        }
        server_dst
    };

    // 6. Compatible Java runtime (>= pins.java_major)
    let java_home = match find_compatible_java(pins.java_major, explicit_java_home, &candidates, &own_store)
    {
        Some(found) => Some(found),
        None => {
            if let Some(component) = manifest["javaVersion"]["component"].as_str() {
                Some(download_mojang_java_runtime(
                    component,
                    &own_store.join("runtime"),
                    log_buffer,
                )?)
            } else {
                None
            }
        }
    };

    Ok(AssembledStore {
        minecraft_dir: own_store,
        assets_dir,
        server_jar,
        java_home,
    })
}

/// Runs `horizon-prepare` or `sunrise-prepare` against a real Minecraft installation to build prepared
/// resources into `<data_root>/prepared/<engine>/<version>`, streaming progress to `log_buffer`.
#[allow(clippy::too_many_arguments)]
pub fn prepare_engine_resources(
    client_binary: &Path,
    engine: &EngineId,
    build_version: &str,
    minecraft_dir: Option<&Path>,
    server_jar: Option<&Path>,
    java_home: Option<&Path>,
    data_root: &Path,
    log_buffer: Arc<Mutex<LogBuffer>>,
) -> Result<PathBuf> {
    let output_dir = prepared_resources_dir(data_root, engine, build_version);
    if check_prepared_resources(Some(client_binary), &output_dir) {
        push_log(
            &log_buffer,
            LogLevel::Info,
            format!("Prepared resources already up to date at {}", output_dir.display()),
        );
        return Ok(output_dir);
    }

    let engine_label = if engine.as_str() == "horizon" {
        "Horizon"
    } else {
        "Sunrise"
    };
    let expected_preparer = if engine.as_str() == "horizon" {
        "horizon-prepare"
    } else {
        "sunrise-prepare"
    };

    let preparer = find_preparer_binary_for_engine(client_binary, engine).ok_or_else(|| {
        anyhow::anyhow!(
            "Could not find {expected_preparer} beside {}. Download or import a complete {engine_label} release first.",
            client_binary.display()
        )
    })?;
    let prep_root = preparer
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Invalid preparer path"))?;

    std::fs::create_dir_all(&output_dir)?;

    let mut cmd = Command::new(&preparer);
    configure_background_cmd(&mut cmd);
    cmd.current_dir(prep_root)
        .arg("--root")
        .arg(prep_root)
        .arg("--prepare");

    if let Some(pins) = LockPins::read(prep_root) {
        push_log(
            &log_buffer,
            LogLevel::Info,
            format!(
                "Assembling verified Minecraft {} files from local installation...",
                pins.version
            ),
        );
        let assembled = assemble_local_store(
            &pins,
            minecraft_dir,
            server_jar,
            java_home,
            data_root,
            &log_buffer,
        )?;
        cmd.arg("--minecraft-dir")
            .arg(&assembled.minecraft_dir)
            .arg("--server-jar")
            .arg(&assembled.server_jar);
        if let Some(assets) = &assembled.assets_dir {
            cmd.arg("--assets-dir").arg(assets);
        }
        if let Some(jhome) = &assembled.java_home {
            cmd.arg("--java-home").arg(jhome);
            cmd.env("JAVA_HOME", jhome);
            let mut path_entries = vec![jhome.join("bin")];
            if let Some(existing) = std::env::var_os("PATH") {
                path_entries.extend(std::env::split_paths(&existing));
            }
            if let Ok(joined) = std::env::join_paths(path_entries) {
                cmd.env("PATH", joined);
            }
        }
        push_log(
            &log_buffer,
            LogLevel::Info,
            format!(
                "Running {expected_preparer} from '{}' -> '{}'...",
                assembled.minecraft_dir.display(),
                output_dir.display()
            ),
        );
    } else {
        let mc_source = if let Some(dir) = minecraft_dir {
            resolve_minecraft_base(dir)
        } else {
            detect_minecraft_installations(None)
                .into_iter()
                .find(|d| d.is_complete_source())
                .or_else(|| detect_minecraft_installations(None).into_iter().next())
                .map(|d| d.root_dir)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "No real Minecraft installation found. Install Minecraft: Java Edition or select your .minecraft / Prism / Modrinth folder in Settings."
                    )
                })?
        };

        push_log(
            &log_buffer,
            LogLevel::Info,
            format!(
                "Preparing {engine_label} resources from '{}' -> '{}'...",
                mc_source.display(),
                output_dir.display()
            ),
        );

        if let Some((v_json, c_jar, libs_dir, assets_dir)) = resolve_explicit_prepare_paths(&mc_source) {
            cmd.arg("--version-json")
                .arg(&v_json)
                .arg("--client-jar")
                .arg(&c_jar)
                .arg("--libraries-dir")
                .arg(&libs_dir)
                .arg("--assets-dir")
                .arg(&assets_dir);
        } else {
            cmd.arg("--minecraft-dir").arg(&mc_source);
        }

        if let Some(sjar) = server_jar {
            cmd.arg("--server-jar").arg(sjar);
        }
        if let Some(jhome) = java_home {
            cmd.arg("--java-home").arg(jhome);
        }
    }

    cmd.arg("--output")
        .arg(&output_dir)
        .arg("--complete")
        .arg("--progress")
        .arg("json")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| anyhow::anyhow!("Failed to launch {}: {e}", preparer.display()))?;

    let stderr_handle = child.stderr.take().map(|stderr| {
        let log_err = Arc::clone(&log_buffer);
        std::thread::spawn(move || -> Option<String> {
            let mut last_err = None;
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    push_log(&log_err, LogLevel::Warn, line.clone());
                    last_err = Some(line);
                }
            }
            last_err
        })
    });

    let mut last_error: Option<String> = None;
    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if let Ok(val) = serde_json::from_str::<Value>(&line) {
                if let Some(msg) = val["message"].as_str() {
                    push_log(&log_buffer, LogLevel::Info, msg.to_string());
                }
                if let Some(err) = val["error"].as_str() {
                    last_error = Some(err.to_string());
                } else if let Some(err_msg) = val["error"]["message"].as_str() {
                    last_error = Some(err_msg.to_string());
                }
            } else if !line.trim().is_empty() {
                push_log(&log_buffer, LogLevel::Info, line);
            }
        }
    }

    let stderr_last = stderr_handle
        .and_then(|h| h.join().ok())
        .flatten();
    if last_error.is_none() {
        last_error = stderr_last;
    }

    let status = child.wait()?;
    if !status.success() {
        let detail = last_error.unwrap_or_else(|| format!("exit status {status}"));
        bail!("{expected_preparer} failed: {detail}");
    }

    push_log(
        &log_buffer,
        LogLevel::Info,
        format!("Successfully prepared resources at {}", output_dir.display()),
    );
    Ok(output_dir)
}

/// Imports saves (worlds), resourcepacks, shaderpacks, screenshots, `options.txt`, and `servers.dat`
/// from a real Minecraft / Prism / Modrinth instance folder into a launcher instance.
pub fn import_minecraft_content(mc_instance_dir: &Path, instance: &Instance) -> Result<usize> {
    let cleaned = clean_user_path(&mc_instance_dir.to_string_lossy());
    if !cleaned.is_dir() {
        bail!(
            "Minecraft folder does not exist: {}",
            cleaned.display()
        );
    }
    std::fs::create_dir_all(&instance.game_dir)?;
    let mut copied = 0usize;

    for file_name in ["options.txt", "servers.dat"] {
        let src = cleaned.join(file_name);
        if src.is_file() {
            std::fs::copy(&src, instance.game_dir.join(file_name))?;
            copied += 1;
        }
    }

    for dir_name in ["saves", "resourcepacks", "shaderpacks", "screenshots"] {
        let src = cleaned.join(dir_name);
        if src.is_dir() {
            copied += copy_dir_skip_symlinks(&src, &instance.game_dir.join(dir_name))?;
        }
    }

    Ok(copied)
}

fn copy_dir_skip_symlinks(src: &Path, dst: &Path) -> Result<usize> {
    std::fs::create_dir_all(dst)?;
    let mut count = 0usize;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let target = dst.join(entry.file_name());
        if ft.is_dir() {
            count += copy_dir_skip_symlinks(&entry.path(), &target)?;
        } else if ft.is_file() {
            std::fs::copy(entry.path(), target)?;
            count += 1;
        }
    }
    Ok(count)
}

fn resolve_explicit_prepare_paths(mc_source: &Path) -> Option<(PathBuf, PathBuf, PathBuf, PathBuf)> {
    if mc_source.join("versions").is_dir() {
        return None;
    }

    let libs_dir = mc_source.join("libraries");
    let assets_dir = mc_source.join("assets");
    if !libs_dir.is_dir() || !assets_dir.is_dir() {
        return None;
    }

    let meta_mc = mc_source.join("meta/net.minecraft");
    if let Ok(entries) = std::fs::read_dir(&meta_mc) {
        let mut candidates: Vec<(String, PathBuf, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("json")
                && let Some(ver) = p.file_stem().and_then(|s| s.to_str())
            {
                let jar = libs_dir.join(format!(
                    "com/mojang/minecraft/{ver}/minecraft-{ver}-client.jar"
                ));
                if jar.is_file() {
                    candidates.push((ver.to_string(), p, jar));
                }
            }
        }
        candidates.sort_by(|a, b| {
            let key = |v: &str| {
                v.split('.')
                    .map(|s| s.parse::<u32>().unwrap_or(0))
                    .collect::<Vec<_>>()
            };
            key(&a.0).cmp(&key(&b.0)).then_with(|| a.0.cmp(&b.0))
        });
        if let Some((_, json, jar)) = candidates.last() {
            return Some((json.clone(), jar.clone(), libs_dir, assets_dir));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::sha1_bytes;

    #[test]
    fn clean_user_path_strips_quotes_and_whitespace() {
        assert_eq!(
            clean_user_path("  \"C:\\Users\\Maks\\AppData\\Roaming\\ModrinthApp\\profiles\\Vanilla 26.3\"  "),
            PathBuf::from("C:\\Users\\Maks\\AppData\\Roaming\\ModrinthApp\\profiles\\Vanilla 26.3")
        );
        assert_eq!(
            clean_user_path("'/tmp/test'"),
            PathBuf::from("/tmp/test")
        );
        if let Some(home) = dirs::home_dir() {
            assert_eq!(clean_user_path("~//skins/a.png"), home.join("skins/a.png"));
            assert_eq!(clean_user_path("~///"), home);
        }
    }

    #[test]
    fn inspects_and_resolves_minecraft_and_prism_layouts() {
        let dir = std::env::temp_dir().join(format!("sunrise-mc-test-{}", uuid::Uuid::new_v4()));
        let prism_root = dir.join("PrismLauncher");
        let prism_inst = prism_root.join("instances/MyPack/.minecraft");
        std::fs::create_dir_all(prism_inst.join("saves/World1")).unwrap();
        std::fs::create_dir_all(prism_root.join("assets/indexes")).unwrap();
        std::fs::create_dir_all(prism_root.join("assets/objects")).unwrap();
        std::fs::create_dir_all(prism_root.join("libraries/com/mojang/minecraft/26.3")).unwrap();
        std::fs::create_dir_all(prism_root.join("meta/net.minecraft")).unwrap();
        std::fs::write(prism_root.join("meta/net.minecraft/26.3.json"), "{}").unwrap();
        std::fs::write(
            prism_root.join("libraries/com/mojang/minecraft/26.3/minecraft-26.3-client.jar"),
            b"jar",
        )
        .unwrap();

        let detected = inspect_minecraft_dir(&prism_inst, "Prism").expect("should detect Prism");
        assert_eq!(detected.root_dir, prism_root);
        assert!(detected.has_assets);
        assert!(detected.has_libraries);
        assert!(detected.versions.contains(&"26.3".to_string()));
        assert_eq!(detected.client_jars.len(), 1);
        assert!(resolve_explicit_prepare_paths(&detected.root_dir).is_some());
        assert_eq!(
            prism_native_path("com/mojang/jtracy/1.14.38/jtracy-1.14.38-natives-windows.jar")
                .as_deref(),
            Some("com/mojang/jtracy-natives-windows/1.14.38/jtracy-natives-windows-1.14.38.jar")
        );

        let inst = Instance::new("Target", "Default", EngineId::new("sunrise"), &dir);
        std::fs::write(prism_inst.join("options.txt"), "fov:90").unwrap();
        std::fs::write(prism_inst.join("saves/World1/level.dat"), b"world").unwrap();
        let copied = import_minecraft_content(&prism_inst, &inst).unwrap();
        assert_eq!(copied, 2);
        assert!(inst.game_dir.join("options.txt").exists());
        assert!(inst.game_dir.join("saves/World1/level.dat").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_modrinth_profile_to_meta_dir_including_case_and_loaders() {
        let dir =
            std::env::temp_dir().join(format!("sunrise-modrinth-test-{}", uuid::Uuid::new_v4()));
        let modrinth_root = dir.join("ModrinthApp");
        let profile_dir = modrinth_root.join("Profiles/Vanilla 26.3");
        let meta_dir = modrinth_root.join("meta");
        std::fs::create_dir_all(&profile_dir).unwrap();
        std::fs::create_dir_all(meta_dir.join("assets/indexes")).unwrap();
        std::fs::create_dir_all(meta_dir.join("assets/objects")).unwrap();
        std::fs::create_dir_all(meta_dir.join("libraries")).unwrap();
        std::fs::create_dir_all(meta_dir.join("versions/26.3-0.16.10")).unwrap();
        std::fs::write(
            meta_dir.join("versions/26.3-0.16.10/26.3-0.16.10.jar"),
            b"loader-client-jar",
        )
        .unwrap();

        let quoted_profile = PathBuf::from(format!("\"{}\"", profile_dir.display()));
        let resolved = resolve_minecraft_base(&quoted_profile);
        assert_eq!(resolved, meta_dir);

        let detected =
            inspect_minecraft_dir(&profile_dir, "Modrinth App").expect("should detect Modrinth");
        assert_eq!(detected.root_dir, meta_dir);
        assert!(detected.versions.contains(&"26.3".to_string()));
        assert!(candidate_client_jars(&meta_dir, "26.3")
            .iter()
            .any(|p| p.ends_with("26.3-0.16.10.jar")));

        let own = dir.join("own_store");
        let bases = candidate_bases(Some(&profile_dir), &own);
        assert!(bases.iter().any(|b| canonical_no_verbatim(b) == canonical_no_verbatim(&meta_dir)));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn assembles_local_store_from_modrinth_without_network() {
        let dir =
            std::env::temp_dir().join(format!("sunrise-assemble-test-{}", uuid::Uuid::new_v4()));
        let data_root = dir.join("launcher_data");
        let own_store = data_root.join("minecraft");
        let modrinth_meta = dir.join("ModrinthApp/meta");
        let modrinth_profile = dir.join("ModrinthApp/profiles/Vanilla 26.3");
        std::fs::create_dir_all(&modrinth_profile).unwrap();
        std::fs::create_dir_all(modrinth_meta.join("assets/objects")).unwrap();
        std::fs::create_dir_all(modrinth_meta.join("assets/indexes")).unwrap();
        std::fs::write(modrinth_meta.join("assets/indexes/34.json"), b"{}").unwrap();

        let client_bytes = b"verified vanilla 26.3 client jar payload";
        let server_bytes = b"verified vanilla 26.3 server jar payload";
        let lib_bytes = b"verified library payload";
        let client_sha1 = sha1_bytes(client_bytes);
        let server_sha1 = sha1_bytes(server_bytes);
        let lib_sha1 = sha1_bytes(lib_bytes);

        std::fs::create_dir_all(modrinth_meta.join("versions/26.3")).unwrap();
        std::fs::write(modrinth_meta.join("versions/26.3/26.3.jar"), client_bytes).unwrap();
        std::fs::create_dir_all(modrinth_meta.join("libraries/com/example/lib/1.0")).unwrap();
        std::fs::write(
            modrinth_meta.join("libraries/com/example/lib/1.0/lib-1.0.jar"),
            lib_bytes,
        )
        .unwrap();

        let manifest_json = serde_json::json!({
            "id": "26.3",
            "assetIndex": { "id": "34" },
            "downloads": {
                "client": { "sha1": client_sha1, "size": client_bytes.len() },
                "server": { "sha1": server_sha1, "url": "https://piston-data.mojang.com/server.jar" }
            },
            "libraries": [
                {
                    "name": "com.example:lib:1.0",
                    "downloads": {
                        "artifact": {
                            "path": "com/example/lib/1.0/lib-1.0.jar",
                            "sha1": lib_sha1,
                            "size": lib_bytes.len(),
                            "url": "https://libraries.minecraft.net/com/example/lib/1.0/lib-1.0.jar"
                        }
                    }
                }
            ]
        });
        let manifest_str = serde_json::to_string_pretty(&manifest_json).unwrap();
        let manifest_sha1 = sha1_bytes(manifest_str.as_bytes());
        std::fs::create_dir_all(modrinth_meta.join("versions/26.3")).unwrap();
        std::fs::write(
            modrinth_meta.join("versions/26.3/26.3.json"),
            manifest_str.as_bytes(),
        )
        .unwrap();

        let explicit_server = dir.join("cached-server.jar");
        std::fs::write(&explicit_server, server_bytes).unwrap();

        let pins = LockPins {
            version: "26.3".into(),
            manifest_sha1: manifest_sha1.clone(),
            accepted_manifests: vec![manifest_sha1],
            client_sha1: client_sha1.clone(),
            server_sha1,
            java_major: 1,
        };

        let log_buf = Arc::new(Mutex::new(LogBuffer::default()));
        let assembled = assemble_local_store(
            &pins,
            Some(&modrinth_profile),
            Some(&explicit_server),
            None,
            &data_root,
            &log_buf,
        )
        .expect("should assemble local store cleanly offline");

        assert_eq!(
            canonical_no_verbatim(&assembled.minecraft_dir),
            canonical_no_verbatim(&own_store)
        );
        assert!(own_store.join("versions/26.3/26.3.json").is_file());
        assert_eq!(
            sha1_file(&own_store.join("versions/26.3/26.3.jar")).unwrap(),
            client_sha1
        );
        assert_eq!(
            sha1_file(&own_store.join("libraries/com/example/lib/1.0/lib-1.0.jar")).unwrap(),
            lib_sha1
        );
        assert_eq!(
            assembled.assets_dir.map(|p| canonical_no_verbatim(&p)),
            Some(canonical_no_verbatim(&modrinth_meta.join("assets")))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_horizon_and_sunrise_preparer_binaries_and_markers() {
        let dir = std::env::temp_dir().join(format!("sunrise-prep-bin-{}", uuid::Uuid::new_v4()));
        let h_dir = dir.join("horizon");
        let s_dir = dir.join("sunrise");
        std::fs::create_dir_all(&h_dir).unwrap();
        std::fs::create_dir_all(&s_dir).unwrap();

        let (h_client, h_prep, s_client, s_prep) = if cfg!(target_os = "windows") {
            (
                h_dir.join("horizon-client.exe"),
                h_dir.join("horizon-prepare.exe"),
                s_dir.join("sunrise-client.exe"),
                s_dir.join("sunrise-prepare.exe"),
            )
        } else {
            (
                h_dir.join("horizon-client"),
                h_dir.join("horizon-prepare"),
                s_dir.join("sunrise-client"),
                s_dir.join("sunrise-prepare"),
            )
        };
        for p in [&h_client, &h_prep, &s_client, &s_prep] {
            std::fs::write(p, b"bin").unwrap();
        }

        assert_eq!(find_preparer_binary(&h_client), Some(h_prep.clone()));
        assert_eq!(
            find_preparer_binary_for_engine(&h_client, &EngineId::new("horizon")),
            Some(h_prep)
        );
        assert_eq!(find_preparer_binary(&s_client), Some(s_prep.clone()));
        assert_eq!(
            find_preparer_binary_for_engine(&s_client, &EngineId::new("sunrise")),
            Some(s_prep)
        );

        let prep_empty = dir.join("prep-empty");
        std::fs::create_dir_all(&prep_empty).unwrap();
        assert!(!check_prepared_resources(None, &prep_empty));

        let prep_h_json = dir.join("prep-h-json");
        std::fs::create_dir_all(&prep_h_json).unwrap();
        std::fs::write(prep_h_json.join("horizon-resources.json"), b"{}").unwrap();
        assert!(check_prepared_resources(None, &prep_h_json));

        let prep_h_bin = dir.join("prep-h-bin");
        std::fs::create_dir_all(&prep_h_bin).unwrap();
        std::fs::write(prep_h_bin.join("horizon-data.bin"), b"data").unwrap();
        assert!(check_prepared_resources(None, &prep_h_bin));

        let prep_s_bin = dir.join("prep-s-bin");
        std::fs::create_dir_all(&prep_s_bin).unwrap();
        std::fs::write(prep_s_bin.join("sunrise-data.bin"), b"data").unwrap();
        assert!(check_prepared_resources(None, &prep_s_bin));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
