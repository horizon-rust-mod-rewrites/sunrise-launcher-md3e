//! Native mod package inspection, validation, staging, and dependency-closure resolution.

use crate::security::encode_hex_lower;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

pub const SUNRISE_MANIFEST: &str = "sunrise-mod.toml";
pub const HORIZON_MANIFEST: &str = "horizon-mod.toml";
const MAX_BUNDLE_UNPACKED_BYTES: u64 = 256 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModSide {
    Client,
    Server,
    #[default]
    Both,
}

impl ModSide {
    pub fn matches(self, target: super::NativeTarget) -> bool {
        matches!(
            (self, target),
            (Self::Both, _)
                | (Self::Client, super::NativeTarget::Client)
                | (Self::Server, super::NativeTarget::Server)
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModDependency {
    pub id: String,
    pub optional: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MixinSpec {
    pub id: String,
    pub target: String,
    pub kind: String,
    pub helper: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub options: toml::Table,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupportModuleSpec {
    pub id: String,
    pub file: String,
    pub name: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeSpec {
    pub id: String,
    pub kind: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member: Option<String>,
    #[serde(default)]
    pub fields: toml::Table,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopSpec {
    pub id: String,
    pub loop_name: String,
    pub helper: String,
    pub with: String,
    #[serde(default = "default_loop_priority")]
    pub priority: i32,
}

fn default_loop_priority() -> i32 {
    1000
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InternalDecl {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModDepFeatures {
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default = "default_dep_features")]
    pub default_features: bool,
}

fn default_dep_features() -> bool {
    true
}

impl Default for ModDepFeatures {
    fn default() -> Self {
        Self {
            features: Vec::new(),
            default_features: true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NativeSection {
    pub game: String,
    pub engine_commit: String,
    pub mixins: Option<String>,
    pub has_mixins: bool,
    pub has_modules: bool,
    #[serde(default)]
    pub has_bridges: bool,
    pub has_loops: bool,
    pub has_state: bool,
    #[serde(default)]
    pub mixin_rows: Vec<MixinSpec>,
    #[serde(default)]
    pub module_rows: Vec<SupportModuleSpec>,
    #[serde(default)]
    pub bridge_rows: Vec<BridgeSpec>,
    #[serde(default)]
    pub loop_rows: Vec<LoopSpec>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NativeModManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub authors: Vec<String>,
    pub side: ModSide,
    pub dependencies: Vec<ModDependency>,
    pub native: NativeSection,
    pub manifest_filename: String,
    #[serde(default)]
    pub internals: Vec<InternalDecl>,
    #[serde(default)]
    pub dependency_features: BTreeMap<String, ModDepFeatures>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModPackageMeta {
    pub id: String,
    pub name: String,
    pub version: String,
    pub authors: Vec<String>,
    pub description: String,
    pub is_native: bool,
    pub native_pin: Option<String>,
    pub uses_mixins: bool,
    pub side: ModSide,
}

#[derive(Clone, Debug)]
pub struct NativeModBundle {
    pub manifest: NativeModManifest,
    pub source_path: PathBuf,
    pub enabled: bool,
    pub files: BTreeMap<String, Vec<u8>>,
    pub content_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftOutMod {
    pub id: String,
    pub name: String,
    pub version: String,
    pub reason: String,
}

pub fn is_valid_commit_sha(raw: &str) -> bool {
    raw.len() == 40
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Validates a relative file path inside an archive or unpacked bundle, rejecting traversal,
/// absolute paths, Windows device names, backslashes, or control characters.
pub fn validate_safe_relative_path(raw: &str) -> Result<String> {
    if raw.is_empty() || raw.contains(['\\', ':', '\0']) {
        bail!("Unsafe relative path in mod package: '{raw}'");
    }
    if raw.starts_with('/') {
        bail!("Absolute path not allowed in mod package: '{raw}'");
    }
    let mut parts = Vec::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." || seg.ends_with(['.', ' ']) {
            bail!("Unsafe path segment '{seg}' in mod package: '{raw}'");
        }
        let stem = seg.split('.').next().unwrap_or("").to_ascii_uppercase();
        let stem_bytes = stem.as_bytes();
        let is_windows_device = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || (stem_bytes.len() == 4
            && matches!(&stem_bytes[..3], b"COM" | b"LPT")
            && matches!(stem_bytes[3], b'1'..=b'9'));
        if is_windows_device {
            bail!("Reserved Windows device name '{seg}' in mod package: '{raw}'");
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        bail!("Empty relative path in mod package");
    }
    Ok(parts.join("/"))
}

fn parse_dependencies(val: Option<&toml::Value>) -> Vec<ModDependency> {
    let mut deps = Vec::new();
    let Some(val) = val else {
        return deps;
    };
    match val {
        toml::Value::Array(arr) => {
            for item in arr {
                match item {
                    toml::Value::String(id) if !id.trim().is_empty() => {
                        deps.push(ModDependency {
                            id: id.trim().to_string(),
                            optional: false,
                        });
                    }
                    toml::Value::Table(tbl) => {
                        if let Some(id) = tbl.get("id").and_then(toml::Value::as_str)
                            && !id.trim().is_empty()
                        {
                            let optional = tbl
                                .get("optional")
                                .and_then(toml::Value::as_bool)
                                .unwrap_or(false);
                            deps.push(ModDependency {
                                id: id.trim().to_string(),
                                optional,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        toml::Value::Table(tbl) => {
            for (k, v) in tbl {
                if k.trim().is_empty() {
                    continue;
                }
                let optional = v
                    .as_table()
                    .and_then(|t| t.get("optional"))
                    .and_then(toml::Value::as_bool)
                    .unwrap_or(false);
                deps.push(ModDependency {
                    id: k.trim().to_string(),
                    optional,
                });
            }
        }
        _ => {}
    }
    deps
}

fn has_nonempty_array(tbl: &toml::map::Map<String, toml::Value>, keys: &[&str]) -> bool {
    keys.iter().any(|k| {
        tbl.get(*k)
            .and_then(toml::Value::as_array)
            .is_some_and(|a| !a.is_empty())
    })
}

fn array_tables<'a>(
    tbl: &'a toml::map::Map<String, toml::Value>,
    keys: &[&str],
) -> Vec<&'a toml::Table> {
    let mut out = Vec::new();
    for k in keys {
        if let Some(arr) = tbl.get(*k).and_then(toml::Value::as_array) {
            for item in arr {
                if let Some(t) = item.as_table() {
                    out.push(t);
                }
            }
        }
    }
    out
}

fn parse_mixin_rows(native: &toml::map::Map<String, toml::Value>) -> Vec<MixinSpec> {
    array_tables(native, &["mixin", "mixins"])
        .into_iter()
        .map(|tbl| {
            let mut options = tbl.clone();
            let take_str = |opts: &mut toml::Table, key: &str| {
                opts.remove(key)
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default()
            };
            let id = take_str(&mut options, "id");
            let target = take_str(&mut options, "target");
            let kind = take_str(&mut options, "kind");
            let helper = take_str(&mut options, "helper");
            let fingerprint = options
                .remove("fingerprint")
                .and_then(|v| v.as_str().map(str::to_string))
                .filter(|s| !s.is_empty());
            MixinSpec {
                id,
                target,
                kind,
                helper,
                fingerprint,
                options,
            }
        })
        .collect()
}

fn parse_module_rows(native: &toml::map::Map<String, toml::Value>) -> Vec<SupportModuleSpec> {
    array_tables(native, &["module", "modules"])
        .into_iter()
        .map(|tbl| {
            let get = |k: &str| {
                tbl.get(k)
                    .and_then(toml::Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            let visibility = tbl
                .get("visibility")
                .and_then(toml::Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            SupportModuleSpec {
                id: get("id"),
                file: get("file"),
                name: get("name"),
                source: get("source"),
                visibility,
            }
        })
        .collect()
}

fn parse_bridge_rows(native: &toml::map::Map<String, toml::Value>) -> Vec<BridgeSpec> {
    array_tables(native, &["bridge", "bridges"])
        .into_iter()
        .map(|tbl| {
            let get = |k: &str| {
                tbl.get(k)
                    .and_then(toml::Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            let member = tbl
                .get("member")
                .and_then(toml::Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            BridgeSpec {
                id: get("id"),
                kind: get("kind"),
                target: get("target"),
                member,
                fields: tbl.clone(),
            }
        })
        .collect()
}

fn parse_loop_rows(native: &toml::map::Map<String, toml::Value>) -> Vec<LoopSpec> {
    array_tables(native, &["loop", "loops"])
        .into_iter()
        .map(|tbl| {
            let get = |k: &str| {
                tbl.get(k)
                    .and_then(toml::Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            let priority = tbl
                .get("priority")
                .and_then(toml::Value::as_integer)
                .and_then(|v| i32::try_from(v).ok())
                .unwrap_or_else(default_loop_priority);
            LoopSpec {
                id: get("id"),
                loop_name: get("loop"),
                helper: get("helper"),
                with: get("with"),
                priority,
            }
        })
        .collect()
}

fn parse_internals(doc: &toml::Table) -> Vec<InternalDecl> {
    let Some(arr) = doc.get("internals").and_then(toml::Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(toml::Value::as_table)
        .filter_map(|tbl| {
            let path = tbl.get("path").and_then(toml::Value::as_str)?.trim();
            if path.is_empty() {
                return None;
            }
            let kind = tbl
                .get("kind")
                .and_then(toml::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let hash = tbl
                .get("hash")
                .and_then(toml::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            Some(InternalDecl {
                path: path.to_string(),
                kind,
                hash,
            })
        })
        .collect()
}

fn parse_dependency_features(val: Option<&toml::Value>) -> BTreeMap<String, ModDepFeatures> {
    let mut out = BTreeMap::new();
    let Some(val) = val else {
        return out;
    };
    if let Some(tbl) = val.as_table() {
        for (k, v) in tbl {
            let id = k.trim();
            if id.is_empty() {
                continue;
            }
            if let Some(dt) = v.as_table() {
                let features = dt
                    .get("features")
                    .and_then(toml::Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(toml::Value::as_str)
                            .map(str::to_string)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let default_features = dt
                    .get("default-features")
                    .and_then(toml::Value::as_bool)
                    .unwrap_or(true);
                if !features.is_empty() || !default_features {
                    out.insert(
                        id.to_string(),
                        ModDepFeatures {
                            features,
                            default_features,
                        },
                    );
                }
            }
        }
    }
    out
}

pub fn parse_manifest_toml(
    manifest_filename: &str,
    text: &str,
) -> Result<(ModPackageMeta, Option<NativeModManifest>)> {
    let doc: toml::Table = text
        .parse()
        .with_context(|| format!("Invalid TOML in {manifest_filename}"))?;

    let id = doc
        .get("id")
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("{manifest_filename} is missing required 'id' field"))?
        .to_string();

    let name = doc
        .get("name")
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&id)
        .to_string();

    let version = doc
        .get("version")
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("0.0.0")
        .to_string();

    let description = doc
        .get("description")
        .and_then(toml::Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    let authors = doc
        .get("authors")
        .and_then(toml::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(toml::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let side = match doc
        .get("side")
        .and_then(toml::Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("client") => ModSide::Client,
        Some("server") => ModSide::Server,
        _ => ModSide::Both,
    };

    let dependencies = parse_dependencies(doc.get("dependencies"));
    let dependency_features = parse_dependency_features(doc.get("dependencies"));
    let internals = parse_internals(&doc);

    let native_tbl = doc.get("native").and_then(toml::Value::as_table);
    let native_section = if let Some(native) = native_tbl {
        let engine_commit = native
            .get("sunrise")
            .or_else(|| native.get("horizon"))
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let default_game = if manifest_filename == HORIZON_MANIFEST {
            "26.4.1"
        } else {
            "26.3"
        };
        let game = native
            .get("game")
            .and_then(toml::Value::as_str)
            .unwrap_or(default_game)
            .trim()
            .to_string();
        let mixins = native
            .get("mixins")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let has_mixins = has_nonempty_array(native, &["mixin", "mixins"]);
        let has_modules = has_nonempty_array(native, &["module", "modules"]);
        let has_bridges = has_nonempty_array(native, &["bridge", "bridges"]);
        let has_loops = has_nonempty_array(native, &["loop", "loops"]);
        let has_state = has_nonempty_array(native, &["state"]);
        let mixin_rows = parse_mixin_rows(native);
        let module_rows = parse_module_rows(native);
        let bridge_rows = parse_bridge_rows(native);
        let loop_rows = parse_loop_rows(native);
        Some(NativeSection {
            game,
            engine_commit,
            mixins,
            has_mixins,
            has_modules,
            has_bridges,
            has_loops,
            has_state,
            mixin_rows,
            module_rows,
            bridge_rows,
            loop_rows,
        })
    } else {
        None
    };

    let meta = ModPackageMeta {
        id: id.clone(),
        name: name.clone(),
        version: version.clone(),
        authors: authors.clone(),
        description: description.clone(),
        is_native: native_section.is_some(),
        native_pin: native_section
            .as_ref()
            .map(|n| n.engine_commit.clone())
            .filter(|s| !s.is_empty()),
        uses_mixins: native_section
            .as_ref()
            .is_some_and(|n| n.has_mixins || n.has_modules || n.has_bridges || n.has_loops),
        side,
    };

    let full = native_section.map(|native| NativeModManifest {
        id,
        name,
        version,
        description,
        authors,
        side,
        dependencies,
        native,
        manifest_filename: manifest_filename.to_string(),
        internals,
        dependency_features,
    });

    Ok((meta, full))
}

/// Fast metadata reader for a local `.smod`/`.hmod`/`.disabled` file or unpacked mod directory.
pub fn inspect_mod_metadata(path: &Path) -> Option<ModPackageMeta> {
    if path.is_dir() {
        for fname in [SUNRISE_MANIFEST, HORIZON_MANIFEST] {
            let candidate = path.join(fname);
            if candidate.is_file()
                && let Ok(text) = std::fs::read_to_string(&candidate)
                && let Ok((meta, _)) = parse_manifest_toml(fname, &text)
            {
                return Some(meta);
            }
        }
        return None;
    }

    if path.is_file() {
        let file = std::fs::File::open(path).ok()?;
        let mut archive = zip::ZipArchive::new(file).ok()?;
        for fname in [SUNRISE_MANIFEST, HORIZON_MANIFEST] {
            if let Ok(entry) = archive.by_name(fname) {
                if entry.size() > MAX_MANIFEST_BYTES {
                    return None;
                }
                let mut text = String::new();
                let mut limited = entry.take(MAX_MANIFEST_BYTES + 1);
                if limited.read_to_string(&mut text).is_ok()
                    && text.len() as u64 <= MAX_MANIFEST_BYTES
                    && let Ok((meta, _)) = parse_manifest_toml(fname, &text)
                {
                    return Some(meta);
                }
            }
        }
    }

    None
}

fn read_dir_files(
    root: &Path,
    dir: &Path,
    total_bytes: &mut u64,
    files: &mut BTreeMap<String, Vec<u8>>,
) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(std::result::Result::ok)
        .collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let p = entry.path();
        let meta = std::fs::symlink_metadata(&p)?;
        if meta.file_type().is_symlink() {
            bail!("Symlinks are not permitted inside native mod folder: {}", p.display());
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".git" || (dir == root && name == "target") {
            continue;
        }
        if meta.is_dir() {
            read_dir_files(root, &p, total_bytes, files)?;
        } else if meta.is_file() {
            let rel_raw = p
                .strip_prefix(root)
                .map_err(|e| anyhow::anyhow!("{e}"))?
                .to_string_lossy()
                .replace('\\', "/");
            let rel = validate_safe_relative_path(&rel_raw)?;
            *total_bytes = total_bytes.saturating_add(meta.len());
            if *total_bytes > MAX_BUNDLE_UNPACKED_BYTES {
                bail!(
                    "Native mod folder {} exceeds maximum size ({MAX_BUNDLE_UNPACKED_BYTES} bytes)",
                    root.display()
                );
            }
            let bytes = std::fs::read(&p)?;
            files.insert(rel, bytes);
        }
    }
    Ok(())
}

fn read_zip_files(path: &Path) -> Result<BTreeMap<String, Vec<u8>>> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("Failed to open mod archive {}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .with_context(|| format!("Invalid .smod/.hmod zip archive {}", path.display()))?;
    let mut files = BTreeMap::new();
    let mut total_bytes: u64 = 0;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let raw_name = entry.name().to_string();
        let rel = validate_safe_relative_path(&raw_name)?;
        if entry.size() > MAX_BUNDLE_UNPACKED_BYTES {
            bail!("Entry '{rel}' in {} exceeds maximum size", path.display());
        }
        let mut buf = Vec::with_capacity(entry.size().min(1024 * 1024) as usize);
        let mut limited = (&mut entry).take(MAX_BUNDLE_UNPACKED_BYTES + 1);
        limited.read_to_end(&mut buf)?;
        total_bytes = total_bytes.saturating_add(buf.len() as u64);
        if total_bytes > MAX_BUNDLE_UNPACKED_BYTES {
            bail!(
                "Archive {} unpacks to more than {MAX_BUNDLE_UNPACKED_BYTES} bytes",
                path.display()
            );
        }
        if files.insert(rel.clone(), buf).is_some() {
            bail!("Duplicate archive entry '{rel}' in {}", path.display());
        }
    }

    Ok(files)
}

pub fn compute_files_digest(files: &BTreeMap<String, Vec<u8>>) -> String {
    let mut hasher = Sha256::new();
    for (name, bytes) in files {
        hasher.update(name.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    encode_hex_lower(&hasher.finalize())
}

/// Reads and validates a native mod archive (`.smod`/`.hmod`) or unpacked directory.
pub fn read_bundle(path: &Path) -> Result<NativeModBundle> {
    let mut files = BTreeMap::new();
    if path.is_dir() {
        let mut total = 0u64;
        read_dir_files(path, path, &mut total, &mut files)?;
    } else if path.is_file() {
        files = read_zip_files(path)?;
    } else {
        bail!("Native mod path does not exist: {}", path.display());
    }

    let (manifest_filename, manifest_bytes) = if let Some(b) = files.get(SUNRISE_MANIFEST) {
        (SUNRISE_MANIFEST, b)
    } else if let Some(b) = files.get(HORIZON_MANIFEST) {
        (HORIZON_MANIFEST, b)
    } else {
        bail!(
            "{} is missing {} or {}",
            path.display(),
            SUNRISE_MANIFEST,
            HORIZON_MANIFEST
        );
    };

    if !files.contains_key("Cargo.toml") {
        bail!(
            "Native mod {} is missing Cargo.toml",
            path.display()
        );
    }

    let text = std::str::from_utf8(manifest_bytes)
        .with_context(|| format!("{manifest_filename} in {} is not UTF-8", path.display()))?;
    let (_, native_manifest) = parse_manifest_toml(manifest_filename, text)?;
    let manifest = native_manifest.ok_or_else(|| {
        anyhow::anyhow!(
            "{} in {} has no [native] section (it is not a native Rust mod)",
            manifest_filename,
            path.display()
        )
    })?;

    if !is_valid_commit_sha(&manifest.native.engine_commit) {
        bail!(
            "Native mod '{}' has invalid [native] engine commit pin '{}' (expected 40 lowercase hex chars)",
            manifest.id,
            manifest.native.engine_commit
        );
    }
    if let Some(mixins_pin) = &manifest.native.mixins
        && !is_valid_commit_sha(mixins_pin)
    {
        bail!(
            "Native mod '{}' has invalid [native].mixins pin '{}' (expected 40 lowercase hex chars)",
            manifest.id,
            mixins_pin
        );
    }
    if manifest.native.has_state {
        bail!(
            "E_MIXIN_STATE_LAYOUT: native mod '{}' declares [[native.state]], which alters the prebuilt game's layout and is not permitted",
            manifest.id
        );
    }

    let enabled = !path
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|n| n.ends_with(".disabled"));
    let content_digest = compute_files_digest(&files);

    Ok(NativeModBundle {
        manifest,
        source_path: path.to_path_buf(),
        enabled,
        files,
        content_digest,
    })
}

/// Writes a validated native mod bundle into `dest_dir`, materializing `[native].mixins` on the
/// staged copy if omitted in the original manifest and `mixins_pin` is provided.
pub fn stage_bundle_to(
    bundle: &NativeModBundle,
    dest_dir: &Path,
    mixins_pin: Option<&str>,
) -> Result<()> {
    std::fs::create_dir_all(dest_dir)?;
    for (rel, bytes) in &bundle.files {
        let mut safe_path = dest_dir.to_path_buf();
        for comp in Path::new(rel).components() {
            if let Component::Normal(part) = comp {
                safe_path.push(part);
            } else {
                bail!("Unsafe staged path component in '{rel}'");
            }
        }
        if let Some(parent) = safe_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&safe_path, bytes)?;
    }

    if bundle.manifest.native.mixins.is_none()
        && let Some(pin) = mixins_pin
    {
        let manifest_path = dest_dir.join(&bundle.manifest.manifest_filename);
        let raw = std::fs::read_to_string(&manifest_path)?;
        let mut doc: toml::Table = raw.parse()?;
        if let Some(native_tbl) = doc.get_mut("native").and_then(toml::Value::as_table_mut) {
            native_tbl.insert("mixins".into(), toml::Value::String(pin.to_string()));
        }
        std::fs::write(&manifest_path, toml::to_string(&doc)?)?;
    }

    Ok(())
}

/// Transitively leaves out any mod that non-optionally depends on an already left-out mod.
pub fn dependency_closure_left_out(
    all_mods: &[NativeModBundle],
    mut left_out: Vec<LeftOutMod>,
) -> Vec<LeftOutMod> {
    let mut excluded_ids: HashSet<String> = left_out.iter().map(|m| m.id.clone()).collect();
    loop {
        let mut added_any = false;
        for bundle in all_mods {
            if excluded_ids.contains(&bundle.manifest.id) {
                continue;
            }
            if let Some(missing_dep) = bundle
                .manifest
                .dependencies
                .iter()
                .find(|d| !d.optional && excluded_ids.contains(&d.id))
            {
                excluded_ids.insert(bundle.manifest.id.clone());
                left_out.push(LeftOutMod {
                    id: bundle.manifest.id.clone(),
                    name: bundle.manifest.name.clone(),
                    version: bundle.manifest.version.clone(),
                    reason: format!("Requires '{}', which was left out", missing_dep.id),
                });
                added_any = true;
            }
        }
        if !added_any {
            break;
        }
    }
    left_out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_test_smod(path: &Path, manifest_name: &str, manifest_body: &str, extra_files: &[(&str, &[u8])]) {
        let f = std::fs::File::create(path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file(manifest_name, opts).unwrap();
        zw.write_all(manifest_body.as_bytes()).unwrap();
        zw.start_file("Cargo.toml", opts).unwrap();
        zw.write_all(b"[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
            .unwrap();
        zw.start_file("src/lib.rs", opts).unwrap();
        zw.write_all(b"pub fn init() {}\n").unwrap();
        for (name, bytes) in extra_files {
            zw.start_file(*name, opts).unwrap();
            zw.write_all(bytes).unwrap();
        }
        zw.finish().unwrap();
    }

    #[test]
    fn reads_sunrise_and_horizon_native_archives_and_distinguishes_content_mods() {
        let tmp = std::env::temp_dir().join(format!("sunrise-pkg-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let commit_a = "a".repeat(40);
        let commit_b = "b".repeat(40);

        let smod_path = tmp.join("fast_ore.smod");
        write_test_smod(
            &smod_path,
            "sunrise-mod.toml",
            &format!(
                "id = 'fast_ore'\nname = 'Fast Ore'\nversion = '1.2.0'\nauthors = ['alice']\n[native]\ngame = '26.3'\nsunrise = '{commit_a}'\n"
            ),
            &[],
        );
        let meta = inspect_mod_metadata(&smod_path).unwrap();
        assert!(meta.is_native);
        assert_eq!(meta.id, "fast_ore");
        assert_eq!(meta.native_pin.as_deref(), Some(commit_a.as_str()));
        assert!(!meta.uses_mixins);

        let bundle = read_bundle(&smod_path).unwrap();
        assert_eq!(bundle.manifest.native.engine_commit, commit_a);
        assert!(bundle.manifest.native.mixins.is_none());
        assert!(bundle.enabled);

        let hmod_path = tmp.join("skins_3d.hmod");
        write_test_smod(
            &hmod_path,
            "horizon-mod.toml",
            &format!(
                "id = 'skins_3d'\nname = '3D Skins'\nversion = '2.0.1'\nside = 'client'\n[native]\ngame = '26.3'\nhorizon = '{commit_b}'\nmixins = '{commit_a}'\n[[native.mixin]]\nid = 'm'\ntarget = 'x'\nkind = 'HEAD'\n"
            ),
            &[],
        );
        let h_meta = inspect_mod_metadata(&hmod_path).unwrap();
        assert!(h_meta.is_native);
        assert!(h_meta.uses_mixins);
        assert_eq!(h_meta.side, ModSide::Client);

        let content_path = tmp.join("copper.smod");
        write_test_smod(
            &content_path,
            "sunrise-mod.toml",
            "id = 'copper'\nname = 'Copper'\nversion = '1.0.0'\n",
            &[],
        );
        let c_meta = inspect_mod_metadata(&content_path).unwrap();
        assert!(!c_meta.is_native);
        assert!(read_bundle(&content_path).is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn rejects_path_traversal_and_native_state() {
        let tmp = std::env::temp_dir().join(format!("sunrise-pkg-sec-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let commit_a = "a".repeat(40);

        let evil = tmp.join("evil.smod");
        write_test_smod(
            &evil,
            "sunrise-mod.toml",
            &format!("id = 'evil'\nname = 'Evil'\nversion = '1.0.0'\n[native]\nsunrise = '{commit_a}'\n"),
            &[("../escape.rs", b"evil")],
        );
        assert!(read_bundle(&evil).is_err());

        let state_mod = tmp.join("state.smod");
        write_test_smod(
            &state_mod,
            "sunrise-mod.toml",
            &format!(
                "id = 'stateful'\nname = 'Stateful'\nversion = '1.0.0'\n[native]\nsunrise = '{commit_a}'\n[[native.state]]\nid = 'foo'\n"
            ),
            &[],
        );
        let err = read_bundle(&state_mod).unwrap_err().to_string();
        assert!(err.contains("E_MIXIN_STATE_LAYOUT"), "unexpected err: {err}");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn materializes_omitted_mixins_pin_only_in_staged_copy() {
        let tmp = std::env::temp_dir().join(format!("sunrise-stage-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let commit_a = "a".repeat(40);
        let mixins_b = "b".repeat(40);

        let smod_path = tmp.join("mod_a.smod");
        write_test_smod(
            &smod_path,
            "sunrise-mod.toml",
            &format!("id = 'mod_a'\nname = 'Mod A'\nversion = '1.0.0'\n[native]\nsunrise = '{commit_a}'\n"),
            &[],
        );
        let original_bytes = std::fs::read(&smod_path).unwrap();
        let bundle = read_bundle(&smod_path).unwrap();
        let staged = tmp.join("staged");
        stage_bundle_to(&bundle, &staged, Some(&mixins_b)).unwrap();

        let staged_manifest = std::fs::read_to_string(staged.join("sunrise-mod.toml")).unwrap();
        assert!(staged_manifest.contains(&mixins_b));
        assert_eq!(std::fs::read(&smod_path).unwrap(), original_bytes);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dependency_closure_excludes_dependents_transitively() {
        let commit_a = "a".repeat(40);
        let mk = |id: &str, deps: Vec<ModDependency>| NativeModBundle {
            manifest: NativeModManifest {
                id: id.into(),
                name: id.into(),
                version: "1.0.0".into(),
                description: String::new(),
                authors: Vec::new(),
                side: ModSide::Both,
                dependencies: deps,
                native: NativeSection {
                    game: "26.3".into(),
                    engine_commit: commit_a.clone(),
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
            source_path: PathBuf::from(id),
            enabled: true,
            files: BTreeMap::new(),
            content_digest: "deadbeef".into(),
        };

        let a = mk("a", vec![]);
        let b = mk("b", vec![ModDependency { id: "a".into(), optional: false }]);
        let c = mk("c", vec![ModDependency { id: "b".into(), optional: false }]);
        let d = mk("d", vec![ModDependency { id: "a".into(), optional: true }]);

        let out = dependency_closure_left_out(
            &[a, b, c, d],
            vec![LeftOutMod {
                id: "a".into(),
                name: "a".into(),
                version: "1.0.0".into(),
                reason: "Does not fit".into(),
            }],
        );
        let ids: Vec<&str> = out.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b", "c"]);
    }

    #[test]
    fn validate_safe_relative_path_handles_unicode_stems_without_panicking() {
        assert_eq!(
            validate_safe_relative_path("data/éé.json").unwrap(),
            "data/éé.json"
        );
        assert_eq!(
            validate_safe_relative_path("data/😀.json").unwrap(),
            "data/😀.json"
        );
        assert_eq!(
            validate_safe_relative_path("data/abcd.json").unwrap(),
            "data/abcd.json"
        );
        assert!(validate_safe_relative_path("COM1.txt").is_err());
        assert!(validate_safe_relative_path("LPT9").is_err());
        assert!(validate_safe_relative_path("CON.rs").is_err());
    }
}
