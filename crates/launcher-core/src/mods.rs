//! Decoupled mod, resource pack, shader pack, and data pack management with hashsum & VirusTotal support.

use crate::engine::EngineId;
use crate::security::{sha256_file, virustotal_file_url, virustotal_url_report};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ModKind {
    NativeMod,
    ContentMod,
    ResourcePack,
    ShaderPack,
    DataPack,
}

impl ModKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::NativeMod => "Native Rust Mod",
            Self::ContentMod => "Content Mod",
            Self::ResourcePack => "Resource Pack",
            Self::ShaderPack => "Shader Pack",
            Self::DataPack => "Data Pack",
        }
    }

    pub fn folder_name(self, engine: &EngineId) -> &'static str {
        match self {
            Self::NativeMod => match engine.as_str() {
                "horizon" => "horizon-native-mods",
                _ => "sunrise-native-mods",
            },
            Self::ContentMod => match engine.as_str() {
                "horizon" => "horizon-mods",
                _ => "sunrise-mods",
            },
            Self::ResourcePack => "resourcepacks",
            Self::ShaderPack => "shaderpacks",
            Self::DataPack => "datapacks",
        }
    }

    pub fn legacy_folder_name(self, engine: &EngineId) -> Option<&'static str> {
        match self {
            Self::NativeMod => match engine.as_str() {
                "horizon" => Some("horizon-mods"),
                _ => Some("sunrise-mods"),
            },
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModEntry {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub version: String,
    pub author: String,
    pub kind: ModKind,
    pub source: String,
    pub compatible_engines: Vec<EngineId>,
    pub enabled: bool,
    pub installed_path: Option<PathBuf>,
    pub download_url: Option<String>,
    #[serde(default)]
    pub icon_url: Option<String>,
    pub sha256: Option<String>,
    pub sha512: Option<String>,
    pub update_available: Option<String>,
    #[serde(default)]
    pub native_pin: Option<String>,
    #[serde(default)]
    pub uses_mixins: bool,
    #[serde(default)]
    pub compatible_builds: Vec<String>,
}

impl ModEntry {
    /// Computes or returns the verified SHA-256 hashsum of this mod if installed locally.
    pub fn compute_local_sha256(&self) -> Result<Option<String>> {
        if let Some(hash) = &self.sha256 {
            return Ok(Some(hash.clone()));
        }
        if let Some(path) = &self.installed_path
            && path.is_file()
        {
            return Ok(Some(sha256_file(path)?));
        }
        Ok(None)
    }

    /// Generates a safe, verified VirusTotal scan/report URL for this mod:
    /// prefers the local/known SHA-256 file hash (`gui/file/<sha256>`), or falls back
    /// to a VirusTotal URL report (`gui/url/<sha256_of_url>`) for remote entries.
    pub fn virustotal_scan_url(&self) -> Result<String> {
        if let Some(hash) = self.compute_local_sha256()? {
            return virustotal_file_url(&hash);
        }
        if let Some(url) = &self.download_url {
            return virustotal_url_report(url);
        }
        anyhow::bail!(
            "Cannot build VirusTotal link for '{}': no local file hash or download URL available",
            self.name
        )
    }
}

/// Pluggable registry/search provider (e.g., Sunrise Registry, Horizon Registry, Modrinth Packs).
pub trait ModProvider: Send + Sync {
    fn provider_id(&self) -> &str;
    fn display_name(&self) -> &str;
    fn supported_kinds(&self) -> Vec<ModKind>;
    /// Returns strictly offline curated entries without performing any network requests.
    fn curated_catalog(&self) -> Vec<ModEntry> {
        Vec::new()
    }
    fn search(&self, query: &str, kind: ModKind, engine: &EngineId) -> Result<Vec<ModEntry>>;
}

pub fn mod_list_filename(engine: &EngineId) -> &'static str {
    if engine.as_str() == "horizon" {
        "horizon-mods.txt"
    } else {
        "sunrise-mods.txt"
    }
}

static MOD_LIST_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();

/// Updates or inserts `mod.<mod_id>:<true|false>` in `sunrise-mods.txt` / `horizon-mods.txt`
/// while preserving unrelated settings such as `key.*` bindings.
pub fn set_mod_enabled_in_list(
    game_dir: &Path,
    engine: &EngineId,
    mod_id: &str,
    enabled: bool,
) -> Result<()> {
    let _guard = MOD_LIST_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    std::fs::create_dir_all(game_dir)?;
    let list_path = game_dir.join(mod_list_filename(engine));
    if std::fs::symlink_metadata(&list_path).is_ok_and(|m| m.is_dir()) {
        bail!("Mod list path '{}' is a directory", list_path.display());
    }
    let target_key = format!("mod.{mod_id}");
    let desired_line = format!("{target_key}:{}", if enabled { "true" } else { "false" });

    let existing = std::fs::read_to_string(&list_path).unwrap_or_default();
    let mut lines = Vec::new();
    let mut replaced = false;
    for line in existing.lines() {
        if let Some((k, _)) = line.split_once(':')
            && k.trim() == target_key
        {
            if !replaced {
                lines.push(desired_line.clone());
                replaced = true;
            }
            continue;
        }
        lines.push(line.to_string());
    }
    if !replaced {
        lines.push(desired_line);
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    let part = game_dir.join(format!(".modlist-{}.part", uuid::Uuid::new_v4()));
    if let Err(err) = std::fs::write(&part, out) {
        let _ = std::fs::remove_file(&part);
        return Err(err).with_context(|| format!("Failed to write '{}'", list_path.display()));
    }
    replace_path_safely(&part, &list_path)
}

/// Returns `true` when `sunrise-mods.txt` / `horizon-mods.txt` explicitly contains `mod.<mod_id>:false`.
pub fn is_mod_explicitly_disabled_in_list(
    game_dir: &Path,
    engine: &EngineId,
    mod_id: &str,
) -> bool {
    let list_path = game_dir.join(mod_list_filename(engine));
    let Ok(raw) = std::fs::read_to_string(list_path) else {
        return false;
    };
    let target_key = format!("mod.{mod_id}");
    raw.lines().any(|line| {
        line.split_once(':')
            .is_some_and(|(k, v)| k.trim() == target_key && v.trim() == "false")
    })
}

/// Enables or disables a locally installed mod or pack by toggling a `.disabled` suffix.
pub fn toggle_installed_mod(path: &Path) -> Result<PathBuf> {
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow::anyhow!("Invalid mod path: {}", path.display()))?;
    let next_name = if let Some(stripped) = fname.strip_suffix(".disabled") {
        stripped.to_string()
    } else {
        format!("{fname}.disabled")
    };
    let next_path = path.with_file_name(next_name);
    std::fs::rename(path, &next_path)?;
    Ok(next_path)
}

/// Toggles an installed mod file (`.disabled` suffix) and synchronizes its `mod.<id>` line in
/// `sunrise-mods.txt` / `horizon-mods.txt`. Handles mods disabled only in the list file without
/// erroneously renaming them to `.disabled`.
pub fn toggle_installed_mod_for_instance(
    path: &Path,
    game_dir: &Path,
    engine: &EngineId,
) -> Result<PathBuf> {
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow::anyhow!("Invalid mod path: {}", path.display()))?;
    let meta = crate::native_mods::package::inspect_mod_metadata(path);
    let file_enabled = !fname.ends_with(".disabled");
    let list_disabled = meta
        .as_ref()
        .is_some_and(|m| is_mod_explicitly_disabled_in_list(game_dir, engine, &m.id));
    let currently_enabled = file_enabled && !list_disabled;
    let desired_enabled = !currently_enabled;

    let next_name = if desired_enabled {
        fname.strip_suffix(".disabled").unwrap_or(fname).to_string()
    } else if fname.ends_with(".disabled") {
        fname.to_string()
    } else {
        format!("{fname}.disabled")
    };
    let next_path = path.with_file_name(next_name);
    if next_path != path {
        std::fs::rename(path, &next_path)?;
    }

    if let Some(m) = meta {
        set_mod_enabled_in_list(game_dir, engine, &m.id, desired_enabled)?;
    }
    Ok(next_path)
}

/// Removes an installed mod or pack from disk.
pub fn remove_installed_mod(path: &Path) -> Result<()> {
    if path.is_dir() {
        std::fs::remove_dir_all(path)?;
    } else if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// Scans an instance directory for installed mods or packs of a given [`ModKind`],
/// computing SHA-256 checksums for files so hash checks and VirusTotal links work immediately.
pub fn scan_installed(instance_dir: &Path, engine: &EngineId, kind: ModKind) -> Vec<ModEntry> {
    scan_installed_with_hashes(instance_dir, engine, kind, true)
}

/// Scans installed mods/packs without eagerly SHA-256 hashing every file (hashes remain on demand).
pub fn scan_installed_metadata(instance_dir: &Path, engine: &EngineId, kind: ModKind) -> Vec<ModEntry> {
    scan_installed_with_hashes(instance_dir, engine, kind, false)
}

fn scan_installed_with_hashes(
    instance_dir: &Path,
    engine: &EngineId,
    kind: ModKind,
    compute_hashes: bool,
) -> Vec<ModEntry> {
    let mut dirs = vec![(instance_dir.join(kind.folder_name(engine)), false)];
    if let Some(legacy) = kind.legacy_folder_name(engine) {
        dirs.push((instance_dir.join(legacy), true));
    }

    let mut mods = Vec::new();
    let mut seen_ids = HashSet::new();

    for (folder, is_legacy) in dirs {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        let mut sorted: Vec<_> = entries.flatten().collect();
        sorted.sort_by_key(|e| e.file_name());

        for entry in sorted {
            let path = entry.path();
            let file_name = entry.file_name().to_string_lossy().to_string();
            if file_name.starts_with('.') {
                continue;
            }
            let file_enabled = !file_name.ends_with(".disabled");
            let clean_name = file_name
                .trim_end_matches(".disabled")
                .trim_end_matches(".smod")
                .trim_end_matches(".hmod")
                .trim_end_matches(".hshader")
                .trim_end_matches(".zip")
                .to_string();

            let pkg_meta = if matches!(kind, ModKind::NativeMod | ModKind::ContentMod) {
                crate::native_mods::package::inspect_mod_metadata(&path)
            } else {
                None
            };

            if kind == ModKind::NativeMod && is_legacy {
                if !pkg_meta.as_ref().is_some_and(|m| m.is_native) {
                    continue;
                }
            } else if kind == ModKind::ContentMod
                && pkg_meta.as_ref().is_some_and(|m| m.is_native)
            {
                continue;
            }

            let id = pkg_meta
                .as_ref()
                .map(|m| m.id.clone())
                .unwrap_or_else(|| clean_name.to_lowercase().replace(' ', "-"));
            if !seen_ids.insert(id.clone()) {
                continue;
            }

            let list_disabled = matches!(kind, ModKind::NativeMod | ModKind::ContentMod)
                && is_mod_explicitly_disabled_in_list(instance_dir, engine, &id);
            let enabled = file_enabled && !list_disabled;

            let name = pkg_meta
                .as_ref()
                .map(|m| m.name.clone())
                .unwrap_or(clean_name);
            let version = pkg_meta
                .as_ref()
                .map(|m| m.version.clone())
                .unwrap_or_else(|| "local".into());
            let author = pkg_meta
                .as_ref()
                .and_then(|m| (!m.authors.is_empty()).then(|| m.authors.join(", ")))
                .unwrap_or_else(|| "Local".into());
            let summary = pkg_meta
                .as_ref()
                .and_then(|m| (!m.description.is_empty()).then(|| m.description.clone()))
                .unwrap_or_else(|| format!("Installed in {}", folder.display()));
            let native_pin = pkg_meta.as_ref().and_then(|m| m.native_pin.clone());
            let uses_mixins = pkg_meta.as_ref().is_some_and(|m| m.uses_mixins);

            let sha256 = if compute_hashes && path.is_file() {
                sha256_file(&path).ok()
            } else {
                None
            };

            mods.push(ModEntry {
                id,
                name,
                summary,
                version,
                author,
                kind,
                source: "Local".into(),
                compatible_engines: vec![engine.clone()],
                enabled,
                installed_path: Some(path),
                download_url: None,
                icon_url: None,
                sha256,
                sha512: None,
                update_available: None,
                native_pin,
                uses_mixins,
                compatible_builds: Vec::new(),
            });
        }
    }
    mods
}

fn paths_refer_to_same_target(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

pub(crate) fn strip_disabled_suffix(name: &str) -> &str {
    const SUFFIX: &str = ".disabled";
    if name.len() >= SUFFIX.len() {
        let split = name.len() - SUFFIX.len();
        if name.is_char_boundary(split) && name[split..].eq_ignore_ascii_case(SUFFIX) {
            return &name[..split];
        }
    }
    name
}

fn remove_staged_path(path: &Path) {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_dir() {
            let _ = std::fs::remove_dir_all(path);
        } else {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn replace_path_with_commit<F: FnOnce() -> Result<()>>(
    staged: &Path,
    dst: &Path,
    post_commit: F,
) -> Result<()> {
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    let backup = if std::fs::symlink_metadata(dst).is_ok() {
        let backup_path = parent.join(format!(".backup-{}.old", uuid::Uuid::new_v4()));
        if let Err(backup_err) = std::fs::rename(dst, &backup_path) {
            remove_staged_path(staged);
            return Err(backup_err).with_context(|| {
                format!(
                    "Failed to move existing target '{}' aside before replacing",
                    dst.display()
                )
            });
        }
        Some(backup_path)
    } else {
        None
    };

    if let Err(swap_err) = std::fs::rename(staged, dst) {
        if let Some(backup_path) = &backup {
            let _ = std::fs::rename(backup_path, dst);
        }
        remove_staged_path(staged);
        return Err(swap_err).with_context(|| {
            format!("Failed to replace '{}' with imported item", dst.display())
        });
    }

    match post_commit() {
        Ok(()) => {
            if let Some(backup_path) = &backup {
                remove_staged_path(backup_path);
            }
            Ok(())
        }
        Err(post_err) => {
            remove_staged_path(dst);
            if let Some(backup_path) = &backup {
                let _ = std::fs::rename(backup_path, dst);
            }
            Err(post_err)
        }
    }
}

fn replace_path_safely(staged: &Path, dst: &Path) -> Result<()> {
    replace_path_with_commit(staged, dst, || Ok(()))
}

pub(crate) fn copy_file_safely_with_hash_and_commit<F: FnOnce() -> Result<()>>(
    src: &Path,
    dst: &Path,
    post_commit: F,
) -> Result<String> {
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| anyhow::anyhow!("Invalid destination path: {}", dst.display()))?;
    std::fs::create_dir_all(parent)?;
    if std::fs::symlink_metadata(dst).is_ok() && paths_refer_to_same_target(src, dst) {
        let sha256 = sha256_file(dst)?;
        post_commit()?;
        return Ok(sha256);
    }
    let part = parent.join(format!(".import-{}.part", uuid::Uuid::new_v4()));
    if let Err(err) = std::fs::copy(src, &part) {
        let _ = std::fs::remove_file(&part);
        return Err(err).with_context(|| format!("Failed to copy '{}'", src.display()));
    }
    let sha256 = match sha256_file(&part) {
        Ok(digest) => digest,
        Err(err) => {
            let _ = std::fs::remove_file(&part);
            return Err(err);
        }
    };
    replace_path_with_commit(&part, dst, post_commit)?;
    Ok(sha256)
}

fn validate_dir_no_symlinks(src_root: &Path, dir: &Path, skip_rust_target: bool) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let p = entry.path();
        let meta = std::fs::symlink_metadata(&p)?;
        if meta.file_type().is_symlink() {
            bail!(
                "Symlinks are not permitted inside imported folder: {}",
                p.display()
            );
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".git" || (skip_rust_target && dir == src_root && name == "target") {
            continue;
        }
        if meta.is_dir() {
            validate_dir_no_symlinks(src_root, &p, skip_rust_target)?;
        }
    }
    Ok(())
}

fn copy_dir_filtered_inner(
    src_root: &Path,
    src: &Path,
    dst: &Path,
    skip_rust_target: bool,
) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let p = entry.path();
        let meta = std::fs::symlink_metadata(&p)?;
        if meta.file_type().is_symlink() {
            bail!(
                "Symlinks are not permitted inside imported folder: {}",
                p.display()
            );
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".git" || (skip_rust_target && src == src_root && name == "target") {
            continue;
        }
        let out = dst.join(entry.file_name());
        if meta.is_dir() {
            copy_dir_filtered_inner(src_root, &p, &out, skip_rust_target)?;
        } else if meta.is_file() {
            std::fs::copy(&p, &out)?;
        }
    }
    Ok(())
}

pub(crate) fn copy_dir_safely_filtered_with_commit<F: FnOnce() -> Result<()>>(
    src: &Path,
    dst: &Path,
    skip_rust_target: bool,
    post_commit: F,
) -> Result<()> {
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| anyhow::anyhow!("Invalid destination path: {}", dst.display()))?;
    std::fs::create_dir_all(parent)?;
    let canonical_src = std::fs::canonicalize(src)
        .with_context(|| format!("Failed to resolve source folder '{}'", src.display()))?;
    let canonical_dst_parent = std::fs::canonicalize(parent)
        .with_context(|| format!("Failed to resolve destination folder '{}'", parent.display()))?;
    let canonical_dst = std::fs::symlink_metadata(dst)
        .ok()
        .and_then(|_| std::fs::canonicalize(dst).ok());
    if canonical_dst.as_ref().is_some_and(|cdst| cdst == &canonical_src) {
        validate_dir_no_symlinks(src, src, skip_rust_target)?;
        post_commit()?;
        return Ok(());
    }
    if canonical_dst
        .as_ref()
        .is_some_and(|cdst| canonical_src.starts_with(cdst))
    {
        bail!(
            "Cannot replace destination folder '{}' because it contains the source folder '{}'",
            dst.display(),
            src.display()
        );
    }
    if canonical_dst_parent.starts_with(&canonical_src)
        || canonical_dst
            .as_ref()
            .is_some_and(|cdst| cdst.starts_with(&canonical_src))
    {
        bail!("Cannot import a folder into itself or a subdirectory of itself");
    }
    let staging = parent.join(format!(".import-{}", uuid::Uuid::new_v4()));
    if let Err(err) = copy_dir_filtered_inner(src, src, &staging, skip_rust_target) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err);
    }
    replace_path_with_commit(&staging, dst, post_commit)
}

#[derive(Clone, Debug, Default)]
pub struct BatchModImportReport {
    pub imported: Vec<ModEntry>,
    pub failed: Vec<(PathBuf, String)>,
}

impl BatchModImportReport {
    pub fn summary_message(&self) -> String {
        let short_name = |p: &Path| {
            p.file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| p.display().to_string())
        };
        match (self.imported.len(), self.failed.len()) {
            (0, 0) => "No files or folders were provided to import.".into(),
            (1, 0) => format!(
                "Imported '{}' ({})!",
                self.imported[0].name,
                self.imported[0].kind.label()
            ),
            (n, 0) => {
                let preview: Vec<&str> = self
                    .imported
                    .iter()
                    .take(4)
                    .map(|m| m.name.as_str())
                    .collect();
                let extra = n.saturating_sub(preview.len());
                if extra > 0 {
                    format!("Imported {n} items: {}, and {extra} more", preview.join(", "))
                } else {
                    format!("Imported {n} items: {}", preview.join(", "))
                }
            }
            (0, 1) => format!("Import failed: {}", self.failed[0].1),
            (0, k) => {
                let first_file = short_name(&self.failed[0].0);
                let first_err = &self.failed[0].1;
                format!(
                    "Failed to import {k} items: {first_file}: {first_err} (and {} more)",
                    k - 1
                )
            }
            (n, k) => {
                let first_file = short_name(&self.failed[0].0);
                let first_err = &self.failed[0].1;
                format!("Imported {n} item(s), {k} failed ({first_file}: {first_err})")
            }
        }
    }
}

fn preferred_pack_kind(preferred_kind: Option<ModKind>) -> Option<ModKind> {
    preferred_kind.filter(|k| {
        matches!(
            k,
            ModKind::ResourcePack | ModKind::ShaderPack | ModKind::DataPack
        )
    })
}

fn inspect_mod_manifest_strict(
    path: &Path,
) -> Result<Option<crate::native_mods::package::ModPackageMeta>> {
    use crate::native_mods::package::{HORIZON_MANIFEST, SUNRISE_MANIFEST, parse_manifest_toml};
    const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

    if path.is_dir() {
        for fname in [SUNRISE_MANIFEST, HORIZON_MANIFEST] {
            let candidate = path.join(fname);
            let Ok(meta) = std::fs::symlink_metadata(&candidate) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                bail!(
                    "Symlinks are not permitted for manifest '{fname}' in {}",
                    path.display()
                );
            }
            if meta.is_file() {
                if meta.len() > MAX_MANIFEST_BYTES {
                    bail!(
                        "Manifest '{fname}' in {} exceeds maximum allowed size",
                        path.display()
                    );
                }
                let text = std::fs::read_to_string(&candidate)
                    .with_context(|| format!("Failed to read {fname} in {}", path.display()))?;
                let (pkg_meta, _) = parse_manifest_toml(fname, &text)?;
                return Ok(Some(pkg_meta));
            }
        }
        return Ok(None);
    }

    if path.is_file() {
        let file = std::fs::File::open(path)
            .with_context(|| format!("Failed to open archive '{}'", path.display()))?;
        let mut archive = zip::ZipArchive::new(file)
            .with_context(|| format!("Invalid zip archive '{}'", path.display()))?;
        for fname in [SUNRISE_MANIFEST, HORIZON_MANIFEST] {
            match archive.by_name(fname) {
                Ok(entry) => {
                    if entry.size() > MAX_MANIFEST_BYTES {
                        bail!(
                            "Manifest '{fname}' in {} exceeds maximum allowed size",
                            path.display()
                        );
                    }
                    let mut text = String::new();
                    let mut limited = entry.take(MAX_MANIFEST_BYTES + 1);
                    limited.read_to_string(&mut text).with_context(|| {
                        format!("{fname} in {} is not valid UTF-8", path.display())
                    })?;
                    if text.len() as u64 > MAX_MANIFEST_BYTES {
                        bail!(
                            "Manifest '{fname}' in {} exceeds maximum allowed size",
                            path.display()
                        );
                    }
                    let (pkg_meta, _) = parse_manifest_toml(fname, &text)?;
                    return Ok(Some(pkg_meta));
                }
                Err(zip::result::ZipError::FileNotFound) => continue,
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("Failed to read {fname} in {}", path.display()));
                }
            }
        }
    }

    Ok(None)
}

const MAX_CONTENT_ARCHIVE_UNPACKED_BYTES: u64 = 256 * 1024 * 1024;
const MAX_PACK_ARCHIVE_UNPACKED_BYTES: u64 = 1024 * 1024 * 1024;

fn validate_zip_archive(path: &Path, max_unpacked_bytes: u64) -> Result<()> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("Failed to open archive '{}'", path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .with_context(|| format!("Invalid zip archive '{}'", path.display()))?;
    let mut total_bytes: u64 = 0;
    let mut buf = vec![0u8; 64 * 1024];

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .with_context(|| format!("Corrupt zip entry #{i} in '{}'", path.display()))?;
        let raw_name = entry.name().to_string();
        if entry.is_dir() {
            let trimmed = raw_name.trim_end_matches('/');
            if !trimmed.is_empty() && trimmed != "." {
                crate::native_mods::package::validate_safe_relative_path(trimmed)?;
            }
            continue;
        }
        let rel = crate::native_mods::package::validate_safe_relative_path(&raw_name)?;
        if entry.size() > max_unpacked_bytes {
            bail!(
                "Entry '{rel}' in '{}' exceeds maximum allowed unpacked size ({max_unpacked_bytes} bytes)",
                path.display()
            );
        }
        loop {
            let read = entry.read(&mut buf).with_context(|| {
                format!(
                    "Corrupt or unreadable entry '{rel}' in '{}'",
                    path.display()
                )
            })?;
            if read == 0 {
                break;
            }
            total_bytes = total_bytes.saturating_add(read as u64);
            if total_bytes > max_unpacked_bytes {
                bail!(
                    "Archive '{}' unpacks to more than {max_unpacked_bytes} bytes",
                    path.display()
                );
            }
        }
    }
    Ok(())
}

fn classify_normalized_pack_paths(
    paths: &[&str],
    preferred_kind: Option<ModKind>,
) -> Option<ModKind> {
    let has_shaders = paths
        .iter()
        .any(|p| *p == "shaders" || p.starts_with("shaders/"));
    let has_pack_mcmeta = paths.contains(&"pack.mcmeta");
    let has_assets = paths
        .iter()
        .any(|p| *p == "assets" || p.starts_with("assets/"));
    let has_data = paths
        .iter()
        .any(|p| *p == "data" || p.starts_with("data/"));

    if has_shaders {
        return Some(ModKind::ShaderPack);
    }
    if has_pack_mcmeta {
        if has_data && !has_assets {
            return Some(ModKind::DataPack);
        }
        if has_assets && !has_data {
            return Some(ModKind::ResourcePack);
        }
        return Some(preferred_pack_kind(preferred_kind).unwrap_or(ModKind::ResourcePack));
    }
    None
}

fn classify_pack_paths<'a>(
    entries: impl Iterator<Item = &'a str>,
    preferred_kind: Option<ModKind>,
) -> Option<ModKind> {
    let mut normalized = Vec::new();
    for raw in entries {
        let replaced = raw.replace('\\', "/");
        let mut s = replaced.as_str();
        while let Some(rest) = s.strip_prefix("./").or_else(|| s.strip_prefix('/')) {
            s = rest;
        }
        let s = s.trim_end_matches('/');
        if s.is_empty() || s == "__MACOSX" || s.starts_with("__MACOSX/") {
            continue;
        }
        normalized.push(s.to_string());
    }

    let refs: Vec<&str> = normalized.iter().map(String::as_str).collect();
    if let Some(kind) = classify_normalized_pack_paths(&refs, preferred_kind) {
        return Some(kind);
    }

    // Re-evaluate one level down when all entries live inside a single top-level wrapper folder.
    let mut wrapper: Option<&str> = None;
    for path in &refs {
        let top = path.split_once('/').map(|(t, _)| t).unwrap_or(path);
        match wrapper {
            None => wrapper = Some(top),
            Some(prev) if prev == top => {}
            Some(_) => return None,
        }
    }
    let wrapper = wrapper?;
    let unwrapped: Vec<&str> = refs
        .iter()
        .filter_map(|p| p.strip_prefix(wrapper)?.strip_prefix('/'))
        .filter(|p| !p.is_empty())
        .collect();
    if unwrapped.is_empty() {
        return None;
    }
    classify_normalized_pack_paths(&unwrapped, preferred_kind)
}

fn normalized_file_target_name(clean_name: &str, expected_ext: &str, fallback_stem: &str) -> String {
    let ext_lower = expected_ext.to_ascii_lowercase();
    let stem = clean_name
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(clean_name);
    let candidate = crate::net::sanitize_path_segment(&format!("{stem}.{ext_lower}"));
    let suffix = format!(".{ext_lower}");
    if candidate.ends_with(&suffix) && candidate.len() > suffix.len() {
        candidate
    } else {
        format!(
            "{}.{ext_lower}",
            crate::net::sanitize_path_segment(fallback_stem)
        )
    }
}

fn build_content_mod_entry(
    meta: crate::native_mods::package::ModPackageMeta,
    engine: &EngineId,
    dest_path: PathBuf,
    sha256: Option<String>,
) -> ModEntry {
    let author = if meta.authors.is_empty() {
        "Local".into()
    } else {
        meta.authors.join(", ")
    };
    let summary = if meta.description.trim().is_empty() {
        "Imported local content mod".into()
    } else {
        meta.description
    };
    ModEntry {
        id: meta.id,
        name: meta.name,
        summary,
        version: meta.version,
        author,
        kind: ModKind::ContentMod,
        source: "Local Import".into(),
        compatible_engines: vec![engine.clone()],
        enabled: true,
        installed_path: Some(dest_path),
        download_url: None,
        icon_url: None,
        sha256,
        sha512: None,
        update_available: None,
        native_pin: None,
        uses_mixins: false,
        compatible_builds: Vec::new(),
    }
}

fn build_pack_mod_entry(
    display_name: &str,
    kind: ModKind,
    engine: &EngineId,
    dest_path: PathBuf,
    sha256: Option<String>,
) -> ModEntry {
    let id = display_name.to_lowercase().replace(' ', "-");
    ModEntry {
        id,
        name: display_name.to_string(),
        summary: format!("Imported local {}", kind.label().to_ascii_lowercase()),
        version: "local".into(),
        author: "Local".into(),
        kind,
        source: "Local Import".into(),
        compatible_engines: vec![engine.clone()],
        enabled: true,
        installed_path: Some(dest_path),
        download_url: None,
        icon_url: None,
        sha256,
        sha512: None,
        update_available: None,
        native_pin: None,
        uses_mixins: false,
        compatible_builds: Vec::new(),
    }
}

/// Validates, auto-classifies, and imports a local mod or pack file/folder into the given instance.
pub fn import_local_mod(
    source_path: &Path,
    instance_game_dir: &Path,
    engine: &EngineId,
    preferred_kind: Option<ModKind>,
) -> Result<ModEntry> {
    if !source_path.exists() {
        bail!("Path does not exist: {}", source_path.display());
    }

    if source_path.is_dir() {
        let dir_name = source_path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| anyhow::anyhow!("Invalid folder path: {}", source_path.display()))?;

        if let Some(meta) = inspect_mod_manifest_strict(source_path)? {
            if meta.is_native {
                return crate::net::import_local_native_mod(source_path, instance_game_dir, engine);
            }
            let dest_dir = instance_game_dir.join(ModKind::ContentMod.folder_name(engine));
            let dst = dest_dir.join(crate::net::sanitize_path_segment(&meta.id));
            let mod_id = meta.id.clone();
            copy_dir_safely_filtered_with_commit(source_path, &dst, true, || {
                set_mod_enabled_in_list(instance_game_dir, engine, &mod_id, true)
            })?;
            return Ok(build_content_mod_entry(meta, engine, dst, None));
        }

        let has_shaders = source_path.join("shaders").is_dir();
        let has_pack_mcmeta = source_path.join("pack.mcmeta").is_file();
        let has_assets = source_path.join("assets").is_dir();
        let has_data = source_path.join("data").is_dir();

        let kind = if has_shaders {
            ModKind::ShaderPack
        } else if has_pack_mcmeta {
            if has_data && !has_assets {
                ModKind::DataPack
            } else if has_assets && !has_data {
                ModKind::ResourcePack
            } else {
                preferred_pack_kind(preferred_kind).unwrap_or(ModKind::ResourcePack)
            }
        } else {
            bail!(
                "Folder '{}' is not a recognized mod or pack (expected sunrise-mod.toml, horizon-mod.toml, shaders/, or pack.mcmeta)",
                dir_name
            );
        };

        let clean_dir = strip_disabled_suffix(dir_name);
        let dest_dir = instance_game_dir.join(kind.folder_name(engine));
        let dst = dest_dir.join(crate::net::sanitize_path_segment(clean_dir));
        copy_dir_safely_filtered_with_commit(source_path, &dst, false, || Ok(()))?;
        return Ok(build_pack_mod_entry(clean_dir, kind, engine, dst, None));
    }

    let file_name = source_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow::anyhow!("Invalid file path: {}", source_path.display()))?;
    let clean_name = strip_disabled_suffix(file_name);
    let ext = clean_name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "jar" {
        bail!(
            "Java .jar mod '{}' is not supported by Sunrise/Horizon Rust (expected .smod, .hmod, .hshader, pack .zip, or unpacked mod/pack folder)",
            file_name
        );
    }

    if ext == "hshader" {
        let dest_dir = instance_game_dir.join(ModKind::ShaderPack.folder_name(engine));
        let target_name = normalized_file_target_name(clean_name, "hshader", "shader");
        let dst = dest_dir.join(&target_name);
        let sha256 = copy_file_safely_with_hash_and_commit(source_path, &dst, || Ok(()))?;
        let display_name = target_name
            .strip_suffix(".hshader")
            .unwrap_or(&target_name);
        return Ok(build_pack_mod_entry(
            display_name,
            ModKind::ShaderPack,
            engine,
            dst,
            Some(sha256),
        ));
    }

    if ext == "smod" || ext == "hmod" {
        let Some(meta) = inspect_mod_manifest_strict(source_path)? else {
            bail!("'{}' is missing sunrise-mod.toml or horizon-mod.toml", file_name);
        };
        if meta.is_native {
            return crate::net::import_local_native_mod(source_path, instance_game_dir, engine);
        }
        validate_zip_archive(source_path, MAX_CONTENT_ARCHIVE_UNPACKED_BYTES)?;
        let dest_dir = instance_game_dir.join(ModKind::ContentMod.folder_name(engine));
        let target_name = normalized_file_target_name(clean_name, &ext, &meta.id);
        let dst = dest_dir.join(target_name);
        let mod_id = meta.id.clone();
        let sha256 = copy_file_safely_with_hash_and_commit(source_path, &dst, || {
            set_mod_enabled_in_list(instance_game_dir, engine, &mod_id, true)
        })?;
        return Ok(build_content_mod_entry(meta, engine, dst, Some(sha256)));
    }

    if ext == "zip" {
        if let Some(meta) = inspect_mod_manifest_strict(source_path)? {
            if meta.is_native {
                return crate::net::import_local_native_mod(source_path, instance_game_dir, engine);
            }
            validate_zip_archive(source_path, MAX_CONTENT_ARCHIVE_UNPACKED_BYTES)?;
            let default_ext = if engine.as_str() == "horizon" {
                "hmod"
            } else {
                "smod"
            };
            let dest_dir = instance_game_dir.join(ModKind::ContentMod.folder_name(engine));
            let dst = dest_dir.join(format!(
                "{}.{default_ext}",
                crate::net::sanitize_path_segment(&meta.id)
            ));
            let mod_id = meta.id.clone();
            let sha256 = copy_file_safely_with_hash_and_commit(source_path, &dst, || {
                set_mod_enabled_in_list(instance_game_dir, engine, &mod_id, true)
            })?;
            return Ok(build_content_mod_entry(meta, engine, dst, Some(sha256)));
        }

        let file = std::fs::File::open(source_path)
            .with_context(|| format!("Failed to open archive '{}'", source_path.display()))?;
        let archive = zip::ZipArchive::new(file)
            .with_context(|| format!("Invalid zip archive '{}'", source_path.display()))?;
        let detected = classify_pack_paths(archive.file_names(), preferred_kind);
        drop(archive);

        let kind = detected
            .or_else(|| preferred_pack_kind(preferred_kind))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Could not identify '{}' as a mod or pack (no sunrise-mod.toml, horizon-mod.toml, shaders/, or pack.mcmeta found). Switch to the Resource Packs, Shader Packs, or Data Packs tab to import generic .zip packs.",
                    file_name
                )
            })?;

        validate_zip_archive(source_path, MAX_PACK_ARCHIVE_UNPACKED_BYTES)?;
        let dest_dir = instance_game_dir.join(kind.folder_name(engine));
        let target_name = normalized_file_target_name(clean_name, "zip", "pack");
        let dst = dest_dir.join(&target_name);
        let sha256 = copy_file_safely_with_hash_and_commit(source_path, &dst, || Ok(()))?;
        let display_name = target_name.strip_suffix(".zip").unwrap_or(&target_name);
        return Ok(build_pack_mod_entry(
            display_name,
            kind,
            engine,
            dst,
            Some(sha256),
        ));
    }

    bail!(
        "Unsupported file '{}' (supported: .smod, .hmod, .hshader, pack .zip, or unpacked mod/pack folders)",
        file_name
    );
}

/// Imports a batch of local mod/pack paths, deduplicating exact duplicates and collecting
/// per-item failures without aborting the rest of the batch.
pub fn import_local_mods(
    sources: &[PathBuf],
    instance_game_dir: &Path,
    engine: &EngineId,
    preferred_kind: Option<ModKind>,
) -> BatchModImportReport {
    let mut report = BatchModImportReport::default();
    let mut seen = HashSet::new();
    for src in sources {
        if !seen.insert(src.clone()) {
            continue;
        }
        match import_local_mod(src, instance_game_dir, engine, preferred_kind) {
            Ok(entry) => report.imported.push(entry),
            Err(err) => report.failed.push((src.clone(), err.to_string())),
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_archive(path: &Path, manifest: &str) {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        let f = std::fs::File::create(path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("sunrise-mod.toml", opts).unwrap();
        zw.write_all(manifest.as_bytes()).unwrap();
        zw.finish().unwrap();
    }

    #[test]
    fn native_mod_folders_and_legacy_detection_work_without_duplication() {
        let sunrise = EngineId::new("sunrise");
        let horizon = EngineId::new("horizon");
        assert_eq!(ModKind::NativeMod.folder_name(&sunrise), "sunrise-native-mods");
        assert_eq!(ModKind::NativeMod.folder_name(&horizon), "horizon-native-mods");
        assert_eq!(ModKind::ContentMod.folder_name(&sunrise), "sunrise-mods");
        assert_eq!(ModKind::ContentMod.folder_name(&horizon), "horizon-mods");

        let root = std::env::temp_dir().join(format!("sunrise-mods-scan-{}", uuid::Uuid::new_v4()));
        let commit = "a".repeat(40);
        write_archive(
            &root.join("sunrise-native-mods/new_mod.smod"),
            &format!("id = 'new_mod'\nname = 'New Mod'\nversion = '1.0.0'\n[native]\nsunrise = '{commit}'\n"),
        );
        write_archive(
            &root.join("sunrise-mods/legacy_native.smod"),
            &format!("id = 'legacy_native'\nname = 'Legacy Native'\nversion = '0.9.0'\n[native]\nsunrise = '{commit}'\n"),
        );
        write_archive(
            &root.join("sunrise-mods/pure_content.smod"),
            "id = 'pure_content'\nname = 'Pure Content'\nversion = '1.0.0'\n",
        );

        let native = scan_installed_metadata(&root, &sunrise, ModKind::NativeMod);
        let native_ids: Vec<&str> = native.iter().map(|m| m.id.as_str()).collect();
        assert!(native_ids.contains(&"new_mod"));
        assert!(native_ids.contains(&"legacy_native"));
        assert!(!native_ids.contains(&"pure_content"));

        let content = scan_installed_metadata(&root, &sunrise, ModKind::ContentMod);
        let content_ids: Vec<&str> = content.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(content_ids, vec!["pure_content"]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn toggle_preserves_key_bindings_in_sunrise_mods_txt() {
        let root = std::env::temp_dir().join(format!("sunrise-mod-list-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let sunrise = EngineId::new("sunrise");
        let list_path = root.join("sunrise-mods.txt");
        std::fs::write(
            &list_path,
            "mod.demo:true\nkey.demo.open:key.keyboard.m\n",
        )
        .unwrap();

        let smod = root.join("sunrise-native-mods/demo.smod");
        let commit = "a".repeat(40);
        write_archive(
            &smod,
            &format!("id = 'demo'\nname = 'Demo'\nversion = '1.0.0'\n[native]\nsunrise = '{commit}'\n"),
        );

        let disabled = toggle_installed_mod_for_instance(&smod, &root, &sunrise).unwrap();
        assert!(disabled.to_string_lossy().ends_with(".disabled"));
        let txt = std::fs::read_to_string(&list_path).unwrap();
        assert!(txt.contains("mod.demo:false"));
        assert!(txt.contains("key.demo.open:key.keyboard.m"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn toggle_reenables_mod_disabled_only_in_list_without_renaming() {
        let root = std::env::temp_dir().join(format!("horizon-mod-list-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let horizon = EngineId::new("horizon");
        let list_path = root.join("horizon-mods.txt");
        std::fs::write(&list_path, "mod.foo:false\n").unwrap();

        let hmod = root.join("horizon-native-mods/foo.hmod");
        let commit = "b".repeat(40);
        let parent = hmod.parent().unwrap();
        std::fs::create_dir_all(parent).unwrap();
        let f = std::fs::File::create(&hmod).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        use std::io::Write;
        zw.start_file("horizon-mod.toml", opts).unwrap();
        zw.write_all(
            format!("id = 'foo'\nname = 'Foo'\nversion = '1.0.0'\n[native]\nhorizon = '{commit}'\n")
                .as_bytes(),
        )
        .unwrap();
        zw.finish().unwrap();

        let next = toggle_installed_mod_for_instance(&hmod, &root, &horizon).unwrap();
        assert_eq!(next, hmod);
        assert!(hmod.is_file());
        assert!(!hmod.with_file_name("foo.hmod.disabled").exists());
        let txt = std::fs::read_to_string(&list_path).unwrap();
        assert!(txt.contains("mod.foo:true"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scan_installed_metadata_strips_hshader_suffix() {
        let root = std::env::temp_dir().join(format!("horizon-shader-scan-{}", uuid::Uuid::new_v4()));
        let horizon = EngineId::new("horizon");
        let shader_dir = root.join(ModKind::ShaderPack.folder_name(&horizon));
        std::fs::create_dir_all(&shader_dir).unwrap();
        std::fs::write(shader_dir.join("sunrise-glow.hshader"), b"shader").unwrap();

        let items = scan_installed_metadata(&root, &horizon, ModKind::ShaderPack);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "sunrise-glow");
        assert_eq!(items[0].name, "sunrise-glow");

        let _ = std::fs::remove_dir_all(&root);
    }

    fn write_zip_entries(path: &Path, entries: &[(&str, &[u8])]) {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        let f = std::fs::File::create(path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        for (name, bytes) in entries {
            zw.start_file(*name, opts).unwrap();
            zw.write_all(bytes).unwrap();
        }
        zw.finish().unwrap();
    }

    #[test]
    fn import_local_mod_classifies_native_content_shaders_and_packs() {
        let root = std::env::temp_dir().join(format!("sunrise-local-import-{}", uuid::Uuid::new_v4()));
        let src = root.join("src");
        let sunrise_game = root.join("sunrise-inst");
        let horizon_game = root.join("horizon-inst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&sunrise_game).unwrap();
        std::fs::create_dir_all(&horizon_game).unwrap();

        let commit = "a".repeat(40);
        let native_smod = src.join("FastOre.SMOD");
        write_zip_entries(
            &native_smod,
            &[
                (
                    "sunrise-mod.toml",
                    format!(
                        "id = 'fast_ore'\nname = 'Fast Ore'\nversion = '1.0.0'\n[native]\nsunrise = '{commit}'\n"
                    )
                    .as_bytes(),
                ),
                ("Cargo.toml", b"[package]\nname = 'fast_ore'\nversion = '1.0.0'\n"),
            ],
        );
        let imported = import_local_mod(&native_smod, &sunrise_game, &EngineId::new("sunrise"), None).unwrap();
        assert_eq!(imported.kind, ModKind::NativeMod);
        assert!(
            imported
                .installed_path
                .as_ref()
                .unwrap()
                .ends_with("sunrise-native-mods/FastOre.smod")
        );
        assert!(
            std::fs::read_to_string(sunrise_game.join("sunrise-mods.txt"))
                .unwrap()
                .contains("mod.fast_ore:true")
        );

        let native_hmod = src.join("Skins3D.HMOD.DISABLED");
        write_zip_entries(
            &native_hmod,
            &[
                (
                    "horizon-mod.toml",
                    format!(
                        "id = 'skins_3d'\nname = '3D Skins'\nversion = '2.0.0'\n[native]\nhorizon = '{commit}'\n"
                    )
                    .as_bytes(),
                ),
                ("Cargo.toml", b"[package]\nname = 'skins_3d'\nversion = '2.0.0'\n"),
            ],
        );
        let imported_h = import_local_mod(&native_hmod, &horizon_game, &EngineId::new("horizon"), None).unwrap();
        assert_eq!(imported_h.kind, ModKind::NativeMod);
        assert!(
            imported_h
                .installed_path
                .as_ref()
                .unwrap()
                .ends_with("horizon-native-mods/Skins3D.hmod")
        );
        assert!(
            std::fs::read_to_string(horizon_game.join("horizon-mods.txt"))
                .unwrap()
                .contains("mod.skins_3d:true")
        );

        let content_smod = src.join("copper_tools.smod");
        write_zip_entries(
            &content_smod,
            &[(
                "sunrise-mod.toml",
                b"id = 'copper_tools'\nname = 'Copper Tools'\nversion = '0.2.0'\n",
            )],
        );
        let imported_c = import_local_mod(&content_smod, &sunrise_game, &EngineId::new("sunrise"), None).unwrap();
        assert_eq!(imported_c.kind, ModKind::ContentMod);
        assert!(
            imported_c
                .installed_path
                .as_ref()
                .unwrap()
                .ends_with("sunrise-mods/copper_tools.smod")
        );
        assert!(
            std::fs::read_to_string(sunrise_game.join("sunrise-mods.txt"))
                .unwrap()
                .contains("mod.copper_tools:true")
        );

        let content_dir = src.join("unpacked_content");
        std::fs::create_dir_all(content_dir.join("target/debug")).unwrap();
        std::fs::write(
            content_dir.join("horizon-mod.toml"),
            b"id = 'unpacked_c'\nname = 'Unpacked Content'\nversion = '0.1.0'\n",
        )
        .unwrap();
        std::fs::write(content_dir.join("target/debug/skip.me"), b"skip").unwrap();
        let imported_cd = import_local_mod(&content_dir, &horizon_game, &EngineId::new("horizon"), None).unwrap();
        assert_eq!(imported_cd.kind, ModKind::ContentMod);
        let cd_dst = imported_cd.installed_path.unwrap();
        assert!(cd_dst.ends_with("horizon-mods/unpacked_c"));
        assert!(cd_dst.join("horizon-mod.toml").is_file());
        assert!(!cd_dst.join("target").exists());

        let hshader = src.join("glow.HSHADER");
        std::fs::write(&hshader, b"shader-bytes").unwrap();
        let imported_hs = import_local_mod(&hshader, &horizon_game, &EngineId::new("horizon"), None).unwrap();
        assert_eq!(imported_hs.kind, ModKind::ShaderPack);
        assert!(
            imported_hs
                .installed_path
                .as_ref()
                .unwrap()
                .ends_with("shaderpacks/glow.hshader")
        );

        let root_shader_zip = src.join("root-shader.zip");
        write_zip_entries(&root_shader_zip, &[("shaders/gbuffers_terrain.vsh", b"void main(){}")]);
        let imported_rs = import_local_mod(&root_shader_zip, &sunrise_game, &EngineId::new("sunrise"), None).unwrap();
        assert_eq!(imported_rs.kind, ModKind::ShaderPack);
        assert!(
            imported_rs
                .installed_path
                .as_ref()
                .unwrap()
                .ends_with("shaderpacks/root-shader.zip")
        );

        let wrapped_shader_zip = src.join("wrapped-shader.zip");
        write_zip_entries(
            &wrapped_shader_zip,
            &[
                ("MyShader/", b""),
                ("MyShader/shaders/final.fsh", b"void main(){}"),
            ],
        );
        let imported_ws =
            import_local_mod(&wrapped_shader_zip, &sunrise_game, &EngineId::new("sunrise"), None).unwrap();
        assert_eq!(imported_ws.kind, ModKind::ShaderPack);

        let rp_zip = src.join("clean-textures.zip");
        write_zip_entries(
            &rp_zip,
            &[
                ("pack.mcmeta", b"{\"pack\":{\"pack_format\":15}}"),
                ("assets/minecraft/textures/block/stone.png", b"png"),
            ],
        );
        let imported_rp = import_local_mod(&rp_zip, &sunrise_game, &EngineId::new("sunrise"), None).unwrap();
        assert_eq!(imported_rp.kind, ModKind::ResourcePack);
        assert!(
            imported_rp
                .installed_path
                .as_ref()
                .unwrap()
                .ends_with("resourcepacks/clean-textures.zip")
        );

        let rp_dir = src.join("unpacked-rp");
        std::fs::create_dir_all(rp_dir.join("assets/minecraft")).unwrap();
        std::fs::write(rp_dir.join("pack.mcmeta"), b"{}").unwrap();
        let imported_rpd = import_local_mod(&rp_dir, &sunrise_game, &EngineId::new("sunrise"), None).unwrap();
        assert_eq!(imported_rpd.kind, ModKind::ResourcePack);
        assert!(
            imported_rpd
                .installed_path
                .as_ref()
                .unwrap()
                .ends_with("resourcepacks/unpacked-rp")
        );

        let dp_zip = src.join("loot-tweaks.zip");
        write_zip_entries(
            &dp_zip,
            &[
                ("pack.mcmeta", b"{\"pack\":{\"pack_format\":15}}"),
                ("data/custom/loot_tables/chest.json", b"{}"),
            ],
        );
        let imported_dp = import_local_mod(&dp_zip, &sunrise_game, &EngineId::new("sunrise"), None).unwrap();
        assert_eq!(imported_dp.kind, ModKind::DataPack);
        assert!(
            imported_dp
                .installed_path
                .as_ref()
                .unwrap()
                .ends_with("datapacks/loot-tweaks.zip")
        );

        let dp_dir = src.join("unpacked-dp");
        std::fs::create_dir_all(dp_dir.join("data/custom")).unwrap();
        std::fs::write(dp_dir.join("pack.mcmeta"), b"{}").unwrap();
        let imported_dpd = import_local_mod(&dp_dir, &sunrise_game, &EngineId::new("sunrise"), None).unwrap();
        assert_eq!(imported_dpd.kind, ModKind::DataPack);
        assert!(
            imported_dpd
                .installed_path
                .as_ref()
                .unwrap()
                .ends_with("datapacks/unpacked-dp")
        );

        let generic_zip = src.join("generic-pack.zip");
        write_zip_entries(&generic_zip, &[("README.txt", b"hello")]);
        assert!(import_local_mod(&generic_zip, &sunrise_game, &EngineId::new("sunrise"), None).is_err());
        let imported_gen = import_local_mod(
            &generic_zip,
            &sunrise_game,
            &EngineId::new("sunrise"),
            Some(ModKind::DataPack),
        )
        .unwrap();
        assert_eq!(imported_gen.kind, ModKind::DataPack);
        assert!(
            imported_gen
                .installed_path
                .as_ref()
                .unwrap()
                .ends_with("datapacks/generic-pack.zip")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn import_local_mod_rejects_invalid_and_unsafe_inputs() {
        let root = std::env::temp_dir().join(format!("sunrise-local-reject-{}", uuid::Uuid::new_v4()));
        let src = root.join("src");
        let game = root.join("inst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        let sunrise = EngineId::new("sunrise");

        let jar = src.join("fabric-mod.jar");
        std::fs::write(&jar, b"PK").unwrap();
        let jar_err = import_local_mod(&jar, &game, &sunrise, None).unwrap_err().to_string();
        assert!(jar_err.contains(".jar"), "unexpected err: {jar_err}");

        let txt = src.join("notes.txt");
        std::fs::write(&txt, b"hello").unwrap();
        assert!(import_local_mod(&txt, &game, &sunrise, None).is_err());

        let bad_zip = src.join("broken.zip");
        std::fs::write(&bad_zip, b"not a zip").unwrap();
        assert!(import_local_mod(&bad_zip, &game, &sunrise, Some(ModKind::ResourcePack)).is_err());

        let bad_smod = src.join("broken.smod");
        std::fs::write(&bad_smod, b"not a zip").unwrap();
        assert!(import_local_mod(&bad_smod, &game, &sunrise, None).is_err());

        let bad_toml = src.join("bad_toml.smod");
        write_zip_entries(&bad_toml, &[("sunrise-mod.toml", b"id = [unclosed")]);
        let toml_err = import_local_mod(&bad_toml, &game, &sunrise, None)
            .unwrap_err()
            .to_string();
        assert!(toml_err.contains("Invalid TOML"), "unexpected err: {toml_err}");

        let evil_content = src.join("evil_content.smod");
        write_zip_entries(
            &evil_content,
            &[
                ("sunrise-mod.toml", b"id = 'evil'\nname = 'Evil'\nversion = '1.0.0'\n"),
                ("../escape.txt", b"boom"),
            ],
        );
        assert!(import_local_mod(&evil_content, &game, &sunrise, None).is_err());

        let random_dir = src.join("random_folder");
        std::fs::create_dir_all(&random_dir).unwrap();
        std::fs::write(random_dir.join("hello.txt"), b"hi").unwrap();
        assert!(import_local_mod(&random_dir, &game, &sunrise, None).is_err());

        // Importing a parent directory containing the destination must fail safely.
        let parent_dir = root.join("parent");
        let nested_game = parent_dir.join("instance");
        std::fs::create_dir_all(&nested_game).unwrap();
        std::fs::write(
            parent_dir.join("sunrise-mod.toml"),
            b"id = 'nested'\nname = 'Nested'\nversion = '1.0.0'\n",
        )
        .unwrap();
        let nested_err = import_local_mod(&parent_dir, &nested_game, &sunrise, None)
            .unwrap_err()
            .to_string();
        assert!(
            nested_err.contains("subdirectory of itself"),
            "unexpected err: {nested_err}"
        );

        #[cfg(unix)]
        {
            let sym_dir = src.join("symlink_rp");
            std::fs::create_dir_all(sym_dir.join("assets")).unwrap();
            std::fs::write(sym_dir.join("pack.mcmeta"), b"{}").unwrap();
            std::os::unix::fs::symlink("/etc/hosts", sym_dir.join("assets/link")).unwrap();
            let sym_err = import_local_mod(&sym_dir, &game, &sunrise, None)
                .unwrap_err()
                .to_string();
            assert!(sym_err.contains("Symlinks"), "unexpected err: {sym_err}");
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn import_local_mod_reimport_in_place_preserves_file_and_folder() {
        let root = std::env::temp_dir().join(format!("sunrise-local-same-{}", uuid::Uuid::new_v4()));
        let sunrise = EngineId::new("sunrise");

        let shader_file = root.join("shaderpacks/demo.zip");
        write_zip_entries(&shader_file, &[("shaders/main.fsh", b"shader-content")]);
        let before = std::fs::read(&shader_file).unwrap();
        let imported = import_local_mod(&shader_file, &root, &sunrise, None).unwrap();
        assert_eq!(imported.installed_path.unwrap(), shader_file);
        assert_eq!(std::fs::read(&shader_file).unwrap(), before);

        let mod_dir = root.join("sunrise-mods/self_mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(
            mod_dir.join("sunrise-mod.toml"),
            b"id = 'self_mod'\nname = 'Self Mod'\nversion = '1.0.0'\n",
        )
        .unwrap();
        std::fs::write(mod_dir.join("data.txt"), b"keep-me").unwrap();
        let imported_dir = import_local_mod(&mod_dir, &root, &sunrise, None).unwrap();
        assert_eq!(imported_dir.installed_path.unwrap(), mod_dir);
        assert_eq!(
            std::fs::read_to_string(mod_dir.join("data.txt")).unwrap(),
            "keep-me"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn import_local_mods_deduplicates_and_reports_mixed_batch() {
        let root = std::env::temp_dir().join(format!("sunrise-batch-import-{}", uuid::Uuid::new_v4()));
        let src = root.join("src");
        let game = root.join("inst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        let sunrise = EngineId::new("sunrise");

        let valid_mod = src.join("ok.smod");
        write_zip_entries(
            &valid_mod,
            &[(
                "sunrise-mod.toml",
                b"id = 'ok_mod'\nname = 'OK Mod'\nversion = '1.0.0'\n",
            )],
        );
        let bad_jar = src.join("bad.jar");
        std::fs::write(&bad_jar, b"PK").unwrap();

        let report = import_local_mods(
            &[valid_mod.clone(), valid_mod, bad_jar],
            &game,
            &sunrise,
            None,
        );
        assert_eq!(report.imported.len(), 1);
        assert_eq!(report.failed.len(), 1);
        let summary = report.summary_message();
        assert!(summary.contains("Imported 1 item(s), 1 failed"), "unexpected: {summary}");
        assert!(summary.contains("bad.jar"), "unexpected: {summary}");

        assert_eq!(
            BatchModImportReport::default().summary_message(),
            "No files or folders were provided to import."
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    fn write_stored_zip_entries(path: &Path, entries: &[(&str, &[u8])]) {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        let f = std::fs::File::create(path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, bytes) in entries {
            zw.start_file(*name, opts).unwrap();
            zw.write_all(bytes).unwrap();
        }
        zw.finish().unwrap();
    }

    fn corrupt_marker_byte(path: &Path, marker: &[u8]) {
        let mut raw = std::fs::read(path).unwrap();
        let pos = raw
            .windows(marker.len())
            .position(|w| w == marker)
            .expect("marker byte sequence present in stored zip");
        raw[pos] ^= 0xFF;
        std::fs::write(path, raw).unwrap();
    }

    #[test]
    fn import_local_mod_rejects_destination_containing_source_without_deleting_files() {
        let root = std::env::temp_dir().join(format!("sunrise-dst-parent-{}", uuid::Uuid::new_v4()));
        let demo_dir = root.join("sunrise-mods/demo");
        let project_dir = demo_dir.join("project");
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(demo_dir.join("keep.txt"), b"do-not-delete").unwrap();
        std::fs::write(
            project_dir.join("sunrise-mod.toml"),
            b"id = 'demo'\nname = 'Demo'\nversion = '1.0.0'\n",
        )
        .unwrap();

        let err = import_local_mod(&project_dir, &root, &EngineId::new("sunrise"), None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("contains the source folder"), "unexpected err: {err}");
        assert!(project_dir.join("sunrise-mod.toml").is_file());
        assert_eq!(
            std::fs::read_to_string(demo_dir.join("keep.txt")).unwrap(),
            "do-not-delete"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn import_local_mod_reimport_in_place_rejects_symlinked_folder() {
        let root = std::env::temp_dir().join(format!("sunrise-self-sym-{}", uuid::Uuid::new_v4()));
        let mod_dir = root.join("sunrise-mods/sym_self");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(
            mod_dir.join("sunrise-mod.toml"),
            b"id = 'sym_self'\nname = 'Sym Self'\nversion = '1.0.0'\n",
        )
        .unwrap();
        std::os::unix::fs::symlink("/etc/hosts", mod_dir.join("link.txt")).unwrap();

        let err = import_local_mod(&mod_dir, &root, &EngineId::new("sunrise"), None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Symlinks"), "unexpected err: {err}");
        assert!(!root.join("sunrise-mods.txt").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn import_local_mod_rejects_corrupt_content_and_pack_archives_preserving_existing() {
        let root = std::env::temp_dir().join(format!("sunrise-corrupt-zip-{}", uuid::Uuid::new_v4()));
        let src = root.join("src");
        let game = root.join("inst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        let sunrise = EngineId::new("sunrise");

        // Content mod archive: valid initial install, then corrupt payload byte in replacement.
        let good_content = src.join("demo.smod");
        write_stored_zip_entries(
            &good_content,
            &[
                (
                    "sunrise-mod.toml",
                    b"id = 'demo'\nname = 'Demo'\nversion = '1.0.0'\n",
                ),
                ("data/payload.bin", b"GOOD_CONTENT_PAYLOAD_DATA"),
            ],
        );
        let installed = import_local_mod(&good_content, &game, &sunrise, None).unwrap();
        let dst = installed.installed_path.unwrap();
        let original = std::fs::read(&dst).unwrap();

        let bad_content = src.join("demo.smod");
        write_stored_zip_entries(
            &bad_content,
            &[
                (
                    "sunrise-mod.toml",
                    b"id = 'demo'\nname = 'Demo'\nversion = '2.0.0'\n",
                ),
                ("data/payload.bin", b"CORRUPT_CONTENT_MARKER_XYZ"),
            ],
        );
        corrupt_marker_byte(&bad_content, b"CORRUPT_CONTENT_MARKER_XYZ");
        let err = import_local_mod(&bad_content, &game, &sunrise, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Corrupt"), "unexpected err: {err}");
        assert_eq!(std::fs::read(&dst).unwrap(), original);

        // Resource pack archive: valid initial install, then corrupt payload byte in replacement.
        let good_rp = src.join("pack.zip");
        write_stored_zip_entries(
            &good_rp,
            &[
                ("pack.mcmeta", b"{\"pack\":{\"pack_format\":15}}"),
                ("assets/minecraft/textures/a.png", b"GOOD_PACK_BYTES_DATA"),
            ],
        );
        let installed_rp = import_local_mod(&good_rp, &game, &sunrise, None).unwrap();
        let rp_dst = installed_rp.installed_path.unwrap();
        let original_rp = std::fs::read(&rp_dst).unwrap();

        let bad_rp = src.join("pack.zip");
        write_stored_zip_entries(
            &bad_rp,
            &[
                ("pack.mcmeta", b"{\"pack\":{\"pack_format\":15}}"),
                ("assets/minecraft/textures/a.png", b"CORRUPT_PACK_MARKER_XYZ"),
            ],
        );
        corrupt_marker_byte(&bad_rp, b"CORRUPT_PACK_MARKER_XYZ");
        let rp_err = import_local_mod(&bad_rp, &game, &sunrise, None)
            .unwrap_err()
            .to_string();
        assert!(rp_err.contains("Corrupt"), "unexpected err: {rp_err}");
        assert_eq!(std::fs::read(&rp_dst).unwrap(), original_rp);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn import_local_mod_rejects_pack_zip_with_path_traversal() {
        let root = std::env::temp_dir().join(format!("sunrise-pack-trav-{}", uuid::Uuid::new_v4()));
        let src = root.join("src");
        let game = root.join("inst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        let sunrise = EngineId::new("sunrise");

        let auto_pack = src.join("evil-rp.zip");
        write_zip_entries(
            &auto_pack,
            &[
                ("pack.mcmeta", b"{\"pack\":{\"pack_format\":15}}"),
                ("assets/example/file.txt", b"ok"),
                ("../escape.txt", b"evil"),
            ],
        );
        assert!(import_local_mod(&auto_pack, &game, &sunrise, None).is_err());

        let fallback_pack = src.join("evil-fallback.zip");
        write_zip_entries(
            &fallback_pack,
            &[("README.txt", b"hi"), ("../escape.txt", b"evil")],
        );
        assert!(
            import_local_mod(&fallback_pack, &game, &sunrise, Some(ModKind::ResourcePack)).is_err()
        );

        let bad_dir_pack = src.join("evil-dir.zip");
        write_zip_entries(
            &bad_dir_pack,
            &[
                ("pack.mcmeta", b"{}"),
                ("assets/ok.png", b"png"),
                ("../evil_dir/", b""),
            ],
        );
        assert!(import_local_mod(&bad_dir_pack, &game, &sunrise, None).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn import_local_mod_accepts_unicode_entries_in_content_archive() {
        let root = std::env::temp_dir().join(format!("sunrise-unicode-mod-{}", uuid::Uuid::new_v4()));
        let src = root.join("src");
        let game = root.join("inst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&game).unwrap();

        let unicode_mod = src.join("unicode.smod");
        write_zip_entries(
            &unicode_mod,
            &[
                (
                    "sunrise-mod.toml",
                    b"id = 'unicode_mod'\nname = 'Unicode Mod'\nversion = '1.0.0'\n",
                ),
                ("data/éé.json", b"{}"),
                ("data/😀.json", b"{}"),
            ],
        );
        let imported = import_local_mod(&unicode_mod, &game, &EngineId::new("sunrise"), None).unwrap();
        assert_eq!(imported.id, "unicode_mod");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn import_local_mod_rolls_back_replacement_if_mod_list_update_fails() {
        let root = std::env::temp_dir().join(format!("sunrise-rollback-{}", uuid::Uuid::new_v4()));
        let src = root.join("src");
        let game = root.join("inst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        let sunrise = EngineId::new("sunrise");

        let v1 = src.join("demo.smod");
        write_zip_entries(
            &v1,
            &[(
                "sunrise-mod.toml",
                b"id = 'demo'\nname = 'Demo'\nversion = '1.0.0'\n",
            )],
        );
        let installed = import_local_mod(&v1, &game, &sunrise, None).unwrap();
        let dst = installed.installed_path.unwrap();
        let v1_bytes = std::fs::read(&dst).unwrap();

        // Force set_mod_enabled_in_list to fail by replacing sunrise-mods.txt with a directory.
        let list_path = game.join("sunrise-mods.txt");
        let _ = std::fs::remove_file(&list_path);
        std::fs::create_dir_all(&list_path).unwrap();

        let v2 = src.join("demo.smod");
        write_zip_entries(
            &v2,
            &[(
                "sunrise-mod.toml",
                b"id = 'demo'\nname = 'Demo'\nversion = '2.0.0'\n",
            )],
        );
        assert!(import_local_mod(&v2, &game, &sunrise, None).is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), v1_bytes);

        let leftovers: Vec<_> = std::fs::read_dir(dst.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with(".backup-") || n.starts_with(".import-"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn set_mod_enabled_in_list_serializes_concurrent_updates() {
        let root = std::env::temp_dir().join(format!("sunrise-modlist-race-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let sunrise = EngineId::new("sunrise");
        let list_path = root.join("sunrise-mods.txt");

        for _ in 0..20 {
            std::fs::write(&list_path, "mod.A:true\nmod.B:false\n").unwrap();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let b1 = std::sync::Arc::clone(&barrier);
            let b2 = std::sync::Arc::clone(&barrier);
            let r1 = root.clone();
            let r2 = root.clone();
            let e1 = sunrise.clone();
            let e2 = sunrise.clone();

            let t1 = std::thread::spawn(move || {
                b1.wait();
                set_mod_enabled_in_list(&r1, &e1, "A", false).unwrap();
            });
            let t2 = std::thread::spawn(move || {
                b2.wait();
                set_mod_enabled_in_list(&r2, &e2, "B", true).unwrap();
            });
            t1.join().unwrap();
            t2.join().unwrap();

            let content = std::fs::read_to_string(&list_path).unwrap();
            assert!(content.contains("mod.A:false"), "lost update to A: {content}");
            assert!(content.contains("mod.B:true"), "lost update to B: {content}");
        }

        let _ = std::fs::remove_dir_all(&root);
    }
}
