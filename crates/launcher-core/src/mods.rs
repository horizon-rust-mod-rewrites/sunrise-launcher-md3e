//! Decoupled mod, resource pack, shader pack, and data pack management with hashsum & VirusTotal support.

use crate::engine::EngineId;
use crate::security::{sha256_file, virustotal_file_url, virustotal_url_report};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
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

/// Updates or inserts `mod.<mod_id>:<true|false>` in `sunrise-mods.txt` / `horizon-mods.txt`
/// while preserving unrelated settings such as `key.*` bindings.
pub fn set_mod_enabled_in_list(
    game_dir: &Path,
    engine: &EngineId,
    mod_id: &str,
    enabled: bool,
) -> Result<()> {
    std::fs::create_dir_all(game_dir)?;
    let list_path = game_dir.join(mod_list_filename(engine));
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
    std::fs::write(&list_path, out)?;
    Ok(())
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
}
