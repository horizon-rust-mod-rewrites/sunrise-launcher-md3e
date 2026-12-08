//! Real Minecraft installation discovery (Official Launcher, Prism, MultiMC, Modrinth,
//! ATLauncher, GDLauncher, Dawn Client), `sunrise-prepare` resource preparation, and
//! importing vanilla worlds/packs/settings into launcher instances.

use crate::console::{LogBuffer, LogLevel};
use crate::engine::EngineId;
use crate::instance::Instance;
use crate::net::sanitize_path_segment;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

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
            ("Dawn Client", data.join(".dawn")),
        ]
    } else if cfg!(target_os = "windows") {
        vec![
            ("Official Minecraft Launcher", data.join(".minecraft")),
            ("Prism Launcher", data.join("PrismLauncher")),
            ("Modrinth App", data.join("ModrinthApp")),
            ("ATLauncher", data.join("ATLauncher")),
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

/// Resolves the shared resource base (holding `versions/`, `libraries/`, `assets/`) for a
/// picked directory, handling Modrinth App `profiles/`, Prism/MultiMC/GDLauncher `instances/`,
/// and Dawn Client caches.
pub fn resolve_minecraft_base(dir: &Path) -> PathBuf {
    let has_mc_layout = |p: &Path| -> bool {
        (p.join("libraries").is_dir() && p.join("assets").is_dir())
            || (p.join("versions").is_dir() && p.join("libraries").is_dir())
    };

    if let Some(root) = dir
        .ancestors()
        .find(|a| {
            matches!(
                a.file_name().and_then(|n| n.to_str()),
                Some("instances" | "profiles")
            )
        })
        .and_then(Path::parent)
    {
        for sub in ["meta", "data", "datastore", "cache/minecraft"] {
            let candidate = root.join(sub);
            if has_mc_layout(&candidate) {
                return candidate;
            }
        }
        if root.join("libraries").is_dir() || root.join("assets").is_dir() {
            return root.to_path_buf();
        }
    }
    if let Some(dawn) = dir
        .ancestors()
        .find(|a| a.file_name() == Some(std::ffi::OsStr::new(".dawn")))
    {
        let cache = dawn.join("cache/minecraft");
        if cache.is_dir() {
            return cache;
        }
    }
    for sub in ["meta", "data", "datastore", "cache/minecraft"] {
        let candidate = dir.join(sub);
        if has_mc_layout(&candidate) {
            return candidate;
        }
    }
    dir.to_path_buf()
}

/// Inspects a directory for Minecraft game files (`versions/`, `assets/`, `libraries/`, client jars).
pub fn inspect_minecraft_dir(dir: &Path, source_label: &str) -> Option<DetectedMinecraftInstall> {
    if !dir.is_dir() {
        return None;
    }
    let root_dir = resolve_minecraft_base(dir);
    let has_assets = root_dir.join("assets/indexes").is_dir() && root_dir.join("assets/objects").is_dir();
    let has_libraries = root_dir.join("libraries").is_dir();

    let mut versions = Vec::new();
    let mut client_jars = Vec::new();

    if let Ok(entries) = std::fs::read_dir(root_dir.join("versions")) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let name = entry.file_name().to_string_lossy().to_string();
                let jar = p.join(format!("{name}.jar"));
                let json = p.join(format!("{name}.json"));
                if jar.is_file() || json.is_file() {
                    versions.push(name);
                    if jar.is_file() {
                        client_jars.push(jar);
                    }
                }
            }
        }
    }

    // Also inspect Prism/MultiMC `meta/net.minecraft/*.json` and Maven client jars.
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

    // Also check ATLauncher/GDLauncher Maven client jars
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
        picked_dir: dir.to_path_buf(),
        root_dir,
        versions,
        has_assets,
        has_libraries,
        has_versions,
        client_jars,
    })
}

/// Discovers real Minecraft installations on this computer (custom path, `SUNRISE_MINECRAFT_DIR`,
/// Official Launcher, Prism Launcher, MultiMC, Modrinth App, ATLauncher, GDLauncher, Dawn Client).
pub fn detect_minecraft_installations(custom_dir: Option<&Path>) -> Vec<DetectedMinecraftInstall> {
    let mut candidates: Vec<(String, PathBuf)> = Vec::new();
    if let Some(custom) = custom_dir {
        candidates.push(("Configured Minecraft Folder".into(), custom.to_path_buf()));
    }
    if let Ok(env_dir) = std::env::var("SUNRISE_MINECRAFT_DIR")
        && !env_dir.trim().is_empty()
    {
        candidates.push(("SUNRISE_MINECRAFT_DIR".into(), PathBuf::from(env_dir)));
    }
    for (label, path) in known_minecraft_folders() {
        candidates.push((label.to_string(), path));
    }

    let mut seen_canon: Vec<PathBuf> = Vec::new();
    let mut found = Vec::new();
    for (label, path) in candidates {
        if let Some(info) = inspect_minecraft_dir(&path, &label) {
            let canon = std::fs::canonicalize(&info.root_dir).unwrap_or_else(|_| info.root_dir.clone());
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

/// Locates `sunrise-prepare[.exe]` beside an installed `sunrise-client` executable.
pub fn find_preparer_binary(client_binary: &Path) -> Option<PathBuf> {
    let name = if cfg!(target_os = "windows") {
        "sunrise-prepare.exe"
    } else {
        "sunrise-prepare"
    };
    let dir = client_binary.parent()?;
    let candidate = dir.join(name);
    candidate.is_file().then_some(candidate)
}

/// Returns the prepared resources directory for a given engine and build version.
pub fn prepared_resources_dir(data_root: &Path, engine: &EngineId, build_version: &str) -> PathBuf {
    data_root
        .join("prepared")
        .join(engine.as_str())
        .join(sanitize_path_segment(build_version))
}

/// Checks whether `prepared_dir` passes `sunrise-prepare --check` (or contains `sunrise-data.bin`).
pub fn check_prepared_resources(client_binary: Option<&Path>, prepared_dir: &Path) -> bool {
    if !prepared_dir.is_dir() {
        return false;
    }
    if let Some(bin) = client_binary
        && let Some(preparer) = find_preparer_binary(bin)
        && let Some(prep_root) = preparer.parent()
    {
        let status = Command::new(&preparer)
            .current_dir(prep_root)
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
    prepared_dir.join("sunrise-data.bin").is_file()
}

/// Runs `sunrise-prepare` against a real Minecraft installation to build prepared resources
/// into `<data_root>/prepared/<engine>/<version>`, streaming progress to `log_buffer`.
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
        if let Ok(mut buf) = log_buffer.lock() {
            buf.push(
                LogLevel::Info,
                "prepare",
                format!("Prepared resources already up to date at {}", output_dir.display()),
            );
        }
        return Ok(output_dir);
    }

    let preparer = find_preparer_binary(client_binary).ok_or_else(|| {
        anyhow::anyhow!(
            "Could not find sunrise-prepare beside {}. Download or import a complete Sunrise release first.",
            client_binary.display()
        )
    })?;
    let prep_root = preparer
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Invalid preparer path"))?;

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

    std::fs::create_dir_all(&output_dir)?;
    if let Ok(mut buf) = log_buffer.lock() {
        buf.push(
            LogLevel::Info,
            "prepare",
            format!(
                "Preparing Sunrise resources from '{}' -> '{}'...",
                mc_source.display(),
                output_dir.display()
            ),
        );
    }

    let mut cmd = Command::new(&preparer);
    cmd.current_dir(prep_root).arg("--prepare");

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

    cmd.arg("--output")
        .arg(&output_dir)
        .arg("--complete")
        .arg("--progress")
        .arg("json")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(sjar) = server_jar {
        cmd.arg("--server-jar").arg(sjar);
    }
    if let Some(jhome) = java_home {
        cmd.arg("--java-home").arg(jhome);
    }

    let mut child = cmd.spawn().map_err(|e| {
        anyhow::anyhow!("Failed to launch {}: {e}", preparer.display())
    })?;

    let mut last_error: Option<String> = None;
    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&line) {
                if let Some(msg) = val["message"].as_str()
                    && let Ok(mut buf) = log_buffer.lock()
                {
                    buf.push(LogLevel::Info, "prepare", msg.to_string());
                }
                if let Some(err) = val["error"].as_str() {
                    last_error = Some(err.to_string());
                }
            } else if !line.trim().is_empty()
                && let Ok(mut buf) = log_buffer.lock()
            {
                buf.push(LogLevel::Info, "prepare", line);
            }
        }
    }

    if let Some(stderr) = child.stderr.take() {
        let reader = BufReader::new(stderr);
        for line in reader.lines().map_while(Result::ok) {
            if !line.trim().is_empty() {
                if let Ok(mut buf) = log_buffer.lock() {
                    buf.push(LogLevel::Warn, "prepare", line.clone());
                }
                last_error.get_or_insert(line);
            }
        }
    }

    let status = child.wait()?;
    if !status.success() {
        let detail = last_error.unwrap_or_else(|| format!("exit status {status}"));
        bail!("sunrise-prepare failed: {detail}");
    }

    if let Ok(mut buf) = log_buffer.lock() {
        buf.push(
            LogLevel::Info,
            "prepare",
            format!("Successfully prepared resources at {}", output_dir.display()),
        );
    }
    Ok(output_dir)
}

/// Imports saves (worlds), resourcepacks, shaderpacks, screenshots, `options.txt`, and `servers.dat`
/// from a real Minecraft / Prism / Modrinth instance folder into a launcher instance.
pub fn import_minecraft_content(mc_instance_dir: &Path, instance: &Instance) -> Result<usize> {
    if !mc_instance_dir.is_dir() {
        bail!(
            "Minecraft folder does not exist: {}",
            mc_instance_dir.display()
        );
    }
    std::fs::create_dir_all(&instance.game_dir)?;
    let mut copied = 0usize;

    for file_name in ["options.txt", "servers.dat"] {
        let src = mc_instance_dir.join(file_name);
        if src.is_file() {
            std::fs::copy(&src, instance.game_dir.join(file_name))?;
            copied += 1;
        }
    }

    for dir_name in ["saves", "resourcepacks", "shaderpacks", "screenshots"] {
        let src = mc_instance_dir.join(dir_name);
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
    // Standard Official / Modrinth `meta/` layout has `versions/<ver>/<ver>.json` — `--minecraft-dir` works directly.
    if mc_source.join("versions").is_dir() {
        return None;
    }

    let libs_dir = mc_source.join("libraries");
    let assets_dir = mc_source.join("assets");
    if !libs_dir.is_dir() || !assets_dir.is_dir() {
        return None;
    }

    // Prism Launcher / MultiMC layout: `meta/net.minecraft/<ver>.json` + `libraries/com/mojang/minecraft/<ver>/minecraft-<ver>-client.jar`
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
        candidates.sort_by(|a, b| a.0.cmp(&b.0));
        if let Some((_, json, jar)) = candidates
            .iter()
            .find(|(v, _, _)| v == "26.3")
            .or_else(|| candidates.last())
        {
            return Some((json.clone(), jar.clone(), libs_dir, assets_dir));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn resolves_modrinth_profile_to_meta_dir() {
        let dir = std::env::temp_dir().join(format!("sunrise-modrinth-test-{}", uuid::Uuid::new_v4()));
        let modrinth_root = dir.join("ModrinthApp");
        let profile_dir = modrinth_root.join("profiles/Vanilla 26.3");
        let meta_dir = modrinth_root.join("meta");
        std::fs::create_dir_all(&profile_dir).unwrap();
        std::fs::create_dir_all(meta_dir.join("assets/indexes")).unwrap();
        std::fs::create_dir_all(meta_dir.join("assets/objects")).unwrap();
        std::fs::create_dir_all(meta_dir.join("libraries")).unwrap();
        std::fs::create_dir_all(meta_dir.join("versions/26.3")).unwrap();
        std::fs::write(meta_dir.join("versions/26.3/26.3.json"), "{}").unwrap();
        std::fs::write(meta_dir.join("versions/26.3/26.3.jar"), b"jar").unwrap();

        let resolved = resolve_minecraft_base(&profile_dir);
        assert_eq!(resolved, meta_dir);

        let detected = inspect_minecraft_dir(&profile_dir, "Modrinth App").expect("should detect Modrinth");
        assert_eq!(detected.root_dir, meta_dir);
        assert!(detected.is_complete_source());
        assert!(detected.versions.contains(&"26.3".to_string()));
        assert!(resolve_explicit_prepare_paths(&detected.root_dir).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
