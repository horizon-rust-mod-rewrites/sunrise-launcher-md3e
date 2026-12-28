//! Output verification and atomic publication of compiled native game builds.

use super::NativeTarget;
use super::package::{LeftOutMod, NativeModBundle, stage_bundle_to, validate_safe_relative_path};
use super::sdk::SdkPackagePaths;
use super::toolchain::ManagedToolchain;
use super::tool::{BuiltArtifact, CheckRoute, LibraryKind, LibraryRecord, strip_verbatim_prefix};
use crate::engine::EngineId;
use crate::mods::ModKind;
use crate::net::ensure_executable_permissions;
use crate::security::{sha256_bytes, sha256_file};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};

pub const NATIVE_RECORD_FILE: &str = "native-mods.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuiltModRecord {
    pub id: String,
    pub version: String,
    pub sha256: String,
    #[serde(default)]
    pub internals: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeBuildRecord {
    pub build_key: String,
    pub engine: String,
    pub base: String,
    pub commit: String,
    pub rust: String,
    pub rust_target: String,
    pub route: String,
    pub target: String,
    pub mixins: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub horizon: Option<String>,
    #[serde(default)]
    pub libraries: Vec<LibraryRecord>,
    #[serde(default)]
    pub mods: Vec<BuiltModRecord>,
    #[serde(default)]
    pub left_out: Vec<LeftOutMod>,
    #[serde(default)]
    pub requested_digests: BTreeMap<String, String>,
    pub built_at: DateTime<Utc>,
    pub secs: u64,
}

#[derive(Clone, Debug)]
pub struct VerifiedLibrary {
    pub file_name: String,
    pub source: PathBuf,
    pub sha256: String,
}

#[derive(Clone, Debug)]
pub struct VerifiedPackageFile {
    pub relative: PathBuf,
    pub source: PathBuf,
    pub sha256: String,
}

#[derive(Clone, Debug)]
pub struct VerifiedBuildOutputs {
    pub binary: PathBuf,
    pub binary_sha256: String,
    pub libraries: Vec<VerifiedLibrary>,
    pub packages: Vec<VerifiedPackageFile>,
}

fn is_dynamic_library_name(name: &str) -> bool {
    if name.ends_with(".so") || name.ends_with(".dll") || name.ends_with(".dylib") {
        return true;
    }
    if let Some((base, ver)) = name.rsplit_once(".so.") {
        return !base.is_empty() && !ver.is_empty();
    }
    false
}

/// Checks that every path component from `root` down to `file` exists and is not a symlink.
pub fn ensure_regular_under_no_symlinks(root: &Path, file: &Path) -> Result<()> {
    let tail = file.strip_prefix(root).with_context(|| {
        format!(
            "Path {} is outside allowed root {}",
            file.display(),
            root.display()
        )
    })?;
    let root_meta = std::fs::symlink_metadata(root)?;
    if !root_meta.is_dir() || root_meta.file_type().is_symlink() {
        bail!("Root {} is not a regular directory", root.display());
    }
    let mut cur = root.to_path_buf();
    let mut comps = tail.components().peekable();
    if comps.peek().is_none() {
        bail!("Path {} equals root {}", file.display(), root.display());
    }
    while let Some(comp) = comps.next() {
        let Component::Normal(part) = comp else {
            bail!("Invalid component in {}", file.display());
        };
        cur.push(part);
        let meta = std::fs::symlink_metadata(&cur)?;
        if meta.file_type().is_symlink() {
            bail!("Refusing symlink in build output path: {}", cur.display());
        }
        if comps.peek().is_none() {
            if !meta.is_file() {
                bail!("Expected regular file at {}", cur.display());
            }
            return Ok(());
        }
        if !meta.is_dir() {
            bail!("Expected regular directory at {}", cur.display());
        }
    }
    bail!("Unresolved path {}", file.display())
}

fn resolve_library_source(allowed_roots: &[PathBuf], raw_path: &Path) -> Result<PathBuf> {
    let plain = strip_verbatim_prefix(raw_path);
    let containing_root = allowed_roots
        .iter()
        .find(|r| plain.starts_with(r))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Native build library {} is outside allowed SDK/toolchain roots",
                plain.display()
            )
        })?;

    let meta = std::fs::symlink_metadata(&plain)
        .with_context(|| format!("Missing native build library {}", plain.display()))?;
    if meta.file_type().is_symlink() {
        // Ensure parent directory chain is symlink-free, then check canonical target stays in allowed roots.
        let parent = plain
            .parent()
            .ok_or_else(|| anyhow::anyhow!("Invalid library path {}", plain.display()))?;
        if parent != containing_root {
            let tail = parent.strip_prefix(containing_root)?;
            let mut cur = containing_root.clone();
            for comp in tail.components() {
                let Component::Normal(p) = comp else {
                    bail!("Unsafe library parent path {}", plain.display());
                };
                cur.push(p);
                let pm = std::fs::symlink_metadata(&cur)?;
                if pm.file_type().is_symlink() || !pm.is_dir() {
                    bail!("Symlinked directory in library path {}", cur.display());
                }
            }
        }
        let target = strip_verbatim_prefix(&std::fs::canonicalize(&plain)?);
        let target_root = allowed_roots
            .iter()
            .find(|r| target.starts_with(r))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Symlink library {} resolves outside allowed roots -> {}",
                    plain.display(),
                    target.display()
                )
            })?;
        ensure_regular_under_no_symlinks(target_root, &target)?;
        Ok(target)
    } else {
        ensure_regular_under_no_symlinks(containing_root, &plain)?;
        Ok(plain)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LibraryIdentity<'a> {
    build: &'a str,
    id: &'a str,
    version: &'a str,
    rust: &'a str,
    source: &'a str,
    dependencies: &'a str,
    panic: &'a str,
}

impl<'a> LibraryIdentity<'a> {
    fn parse(identity: &'a str) -> Option<Self> {
        let mut fields = identity.split(' ');
        let mut next = || fields.next().filter(|field| !field.is_empty());
        let parsed = Self {
            build: next()?,
            id: next()?,
            version: next()?,
            rust: next()?,
            source: next()?,
            dependencies: next()?,
            panic: next()?,
        };
        fields.next().is_none().then_some(parsed)
    }

    fn dependencies(&self) -> Option<Vec<(&'a str, &'a str)>> {
        if self.dependencies == "none" {
            return Some(Vec::new());
        }
        self.dependencies
            .split(',')
            .map(|dep| {
                dep.split_once('=').filter(|(id, digest)| {
                    !id.is_empty()
                        && digest.len() == 64
                        && digest
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
            })
            .collect()
    }
}

#[allow(clippy::too_many_arguments)]
pub fn verify_built_outputs(
    built: &BuiltArtifact,
    expected_route: CheckRoute,
    expected_mods: &[NativeModBundle],
    commit: &str,
    rust_version: &str,
    engine: &EngineId,
    package: &SdkPackagePaths,
    work_dir: &Path,
    cargo_home: &Path,
    toolchain: &ManagedToolchain,
) -> Result<VerifiedBuildOutputs> {
    if built.route != expected_route {
        bail!(
            "Built route '{}' does not match expected route '{}'",
            built.route.as_str(),
            expected_route.as_str()
        );
    }

    let binary = strip_verbatim_prefix(&built.binary);
    let work_plain = strip_verbatim_prefix(work_dir);
    let prebuilt_pkg = work_plain.join("prebuilt-package");
    let runtime_plain = strip_verbatim_prefix(&package.runtime);

    // Both client and server SDK runtime slices typically ship the client binary filename under `bin/`,
    // though some builds may ship the server filename directly; `publish_native_build` renames as needed.
    let client_exe_name = engine_exe_name(engine, NativeTarget::Client);
    let server_exe_name = engine_exe_name(engine, NativeTarget::Server);
    let runtime_binary = (binary == runtime_plain.join("bin").join(&client_exe_name)
        || binary == runtime_plain.join("bin").join(&server_exe_name))
        && ensure_regular_under_no_symlinks(&runtime_plain, &binary).is_ok();
    let joined_binary = (binary == prebuilt_pkg.join("bin").join(&client_exe_name)
        || binary == prebuilt_pkg.join("bin").join(&server_exe_name))
        && ensure_regular_under_no_symlinks(&work_plain, &binary).is_ok();
    match built.route {
        CheckRoute::PrebuiltApi if !runtime_binary => {
            bail!(
                "Built binary {} must be {}/bin/{client_exe_name} on prebuilt-api route",
                binary.display(),
                runtime_plain.display()
            );
        }
        CheckRoute::Prebuilt if !runtime_binary && !joined_binary => {
            bail!(
                "Built binary {} must live under runtime/bin or prebuilt-package/bin",
                binary.display()
            );
        }
        _ => {}
    }
    let binary_sha256 = sha256_file(&binary)?;

    let wanted_mods: BTreeMap<&str, &str> = expected_mods
        .iter()
        .map(|m| (m.manifest.id.as_str(), m.manifest.version.as_str()))
        .collect();
    let used_mods: BTreeSet<&str> = built.mods.iter().map(String::as_str).collect();
    if used_mods.len() != built.mods.len()
        || !used_mods.iter().copied().eq(wanted_mods.keys().copied())
    {
        bail!(
            "Built mod list {:?} does not match expected active mods {:?}",
            built.mods,
            wanted_mods.keys().collect::<Vec<_>>()
        );
    }
    if built.libraries.is_empty() {
        bail!("Native build tool produced no dynamic libraries");
    }

    let mut allowed_roots = vec![
        runtime_plain.clone(),
        work_plain.clone(),
        strip_verbatim_prefix(cargo_home),
        strip_verbatim_prefix(&toolchain.target_libdir()),
    ];
    if let Some(c_bin) = toolchain.c_bin() {
        allowed_roots.push(strip_verbatim_prefix(&c_bin));
    }

    let joined_deps = prebuilt_pkg.join("deps");
    let stamped_names: BTreeSet<&str> = built.records.iter().map(|r| r.file.as_str()).collect();

    let mut by_lower_name: BTreeMap<String, VerifiedLibrary> = BTreeMap::new();
    for raw_lib in &built.libraries {
        let plain = strip_verbatim_prefix(raw_lib);
        let fname = plain
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| anyhow::anyhow!("Invalid library filename: {}", raw_lib.display()))?;
        let clean_name = validate_safe_relative_path(fname)?;
        if clean_name.contains('/') || !is_dynamic_library_name(&clean_name) {
            bail!("Invalid dynamic library name from tool: '{clean_name}'");
        }
        let stamped = stamped_names.contains(clean_name.as_str());
        let source = if stamped {
            ensure_regular_under_no_symlinks(&work_plain, &plain)?;
            plain.clone()
        } else if runtime_binary
            && let Ok(rel) = plain.strip_prefix(&joined_deps)
            && matches!(rel.components().collect::<Vec<_>>().as_slice(), [Component::Normal(_)])
        {
            // Verify prebuilt-package/deps/<lib> matches runtime/deps/<lib> byte-for-byte
            // and install from the verified runtime slice.
            let slice_copy = runtime_plain.join("deps").join(&clean_name);
            ensure_regular_under_no_symlinks(&runtime_plain, &slice_copy)?;
            ensure_regular_under_no_symlinks(&work_plain, &plain)?;
            if sha256_file(&plain)? != sha256_file(&slice_copy)? {
                bail!(
                    "Joined runtime library '{}' differs from SDK runtime slice",
                    clean_name
                );
            }
            slice_copy
        } else {
            resolve_library_source(&allowed_roots, raw_lib)?
        };
        let sha256 = sha256_file(&source)?;
        let key = clean_name.to_ascii_lowercase();
        if by_lower_name
            .insert(
                key,
                VerifiedLibrary {
                    file_name: clean_name.clone(),
                    source,
                    sha256,
                },
            )
            .is_some()
        {
            bail!("Duplicate dynamic library '{clean_name}' in native build output");
        }
    }

    // Verify stamped LibraryRecords against copied library digests, active mods, and identities.
    let expected_patch_id = if engine.as_str() == "horizon" {
        "horizon_patch"
    } else {
        "sunrise_patch"
    };
    let mut seen_record_files: BTreeSet<&str> = BTreeSet::new();
    let mut recorded_mods: BTreeSet<&str> = BTreeSet::new();
    let mut saw_patch = false;
    let mut saw_registry_deps = false;
    let mut mod_identities: BTreeMap<&str, &str> = BTreeMap::new();
    let mut linked_deps: Vec<Vec<(&str, &str)>> = Vec::new();

    for row in &built.records {
        let Some(lib) = by_lower_name
            .get(&row.file.to_ascii_lowercase())
            .filter(|l| l.file_name == row.file)
        else {
            bail!(
                "Library record '{}' does not match any verified output library",
                row.file
            );
        };
        if !seen_record_files.insert(row.file.as_str()) {
            bail!("Duplicate library record for '{}'", row.file);
        }
        if lib.sha256 != row.sha256 {
            bail!(
                "SHA-256 mismatch for stamped library '{}': record says {}, file has {}",
                row.file,
                row.sha256,
                lib.sha256
            );
        }
        let id = row.mod_id.as_str();
        let expected_version = match row.kind {
            LibraryKind::Mod => {
                if !recorded_mods.insert(id) {
                    bail!("Duplicate mod library record for '{id}'");
                }
                *wanted_mods
                    .get(id)
                    .ok_or_else(|| anyhow::anyhow!("Unexpected mod library record for '{id}'"))?
            }
            LibraryKind::Patch => {
                if built.route != CheckRoute::Prebuilt {
                    bail!(
                        "Unexpected patch library record '{id}' on route '{}'",
                        built.route.as_str()
                    );
                }
                if engine.as_str() == "horizon" && id == "horizon_registry_deps" {
                    if saw_registry_deps {
                        bail!("Duplicate patch library record '{id}'");
                    }
                    saw_registry_deps = true;
                } else if !saw_patch && (id == expected_patch_id || id == "sunrise_patch") {
                    saw_patch = true;
                } else {
                    bail!(
                        "Unexpected patch library record '{id}' on route '{}'",
                        built.route.as_str()
                    );
                }
                "0"
            }
        };

        let identity_ok = match LibraryIdentity::parse(&row.identity) {
            Some(parsed) => {
                let deps = parsed.dependencies().ok_or_else(|| {
                    anyhow::anyhow!("Malformed dependency list in identity for '{id}'")
                })?;
                linked_deps.push(deps);
                parsed.build == commit
                    && parsed.id == id
                    && parsed.version == expected_version
                    && parsed.rust == rust_version
                    && parsed.panic == "unwind"
            }
            None => {
                row.identity == format!("{commit} {id} {expected_version} {rust_version} unwind")
                    || (engine.as_str() == "horizon"
                        && row.identity == format!("{commit} {id} {expected_version} {rust_version}"))
            }
        };
        if !identity_ok {
            bail!(
                "Stamped library identity mismatch for '{id}' (got '{}')",
                row.identity
            );
        }
        if matches!(row.kind, LibraryKind::Mod) {
            mod_identities.insert(id, row.identity.as_str());
        }
    }

    if recorded_mods != used_mods {
        bail!(
            "Library records {:?} do not cover all built mods {:?}",
            recorded_mods,
            used_mods
        );
    }
    for (dep_id, dep_digest) in linked_deps.into_iter().flatten() {
        let Some(target_identity) = mod_identities.get(dep_id) else {
            bail!("Library links native mod '{dep_id}', which is not part of this build");
        };
        if sha256_bytes(target_identity.as_bytes()) != dep_digest {
            bail!("Linked dependency digest mismatch for native mod '{dep_id}'");
        }
    }

    let libraries: Vec<VerifiedLibrary> = by_lower_name.into_values().collect();

    let mut packages = Vec::with_capacity(built.packages.len());
    let mut seen_pkg_rel = HashSet::new();
    for pkg in &built.packages {
        let rel_str = pkg.relative.to_string_lossy().replace('\\', "/");
        let clean_rel = validate_safe_relative_path(&rel_str)?;
        if !(clean_rel.starts_with("sunrise-native-mods/")
            || clean_rel.starts_with("horizon-native-mods/"))
        {
            bail!("Package file '{clean_rel}' must live under sunrise-native-mods/ or horizon-native-mods/");
        }
        if !seen_pkg_rel.insert(clean_rel.to_ascii_lowercase()) {
            bail!("Duplicate package file path '{clean_rel}'");
        }
        let src = strip_verbatim_prefix(&pkg.source);
        let root = if src.starts_with(&work_plain) {
            &work_plain
        } else if src.starts_with(&runtime_plain) {
            &runtime_plain
        } else {
            bail!(
                "Package source {} is outside work dir and runtime slice",
                src.display()
            );
        };
        ensure_regular_under_no_symlinks(root, &src)?;
        let sha256 = sha256_file(&src)?;
        packages.push(VerifiedPackageFile {
            relative: PathBuf::from(clean_rel),
            source: src,
            sha256,
        });
    }

    Ok(VerifiedBuildOutputs {
        binary,
        binary_sha256,
        libraries,
        packages,
    })
}

pub fn engine_exe_name(engine: &EngineId, target: NativeTarget) -> String {
    let base = match (engine.as_str(), target) {
        ("horizon", NativeTarget::Client) => "horizon-client",
        ("horizon", NativeTarget::Server) => "horizon-server",
        (_, NativeTarget::Client) => "sunrise-client",
        (_, NativeTarget::Server) => "sunrise-server",
    };
    if cfg!(target_os = "windows") {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

fn should_skip_base_entry(name: &str) -> bool {
    matches!(
        name,
        "sunrise-client"
            | "sunrise-client.exe"
            | "sunrise-server"
            | "sunrise-server.exe"
            | "sunrise-engine"
            | "sunrise-engine.exe"
            | "horizon-client"
            | "horizon-client.exe"
            | "horizon-server"
            | "horizon-server.exe"
            | "horizon-engine"
            | "horizon-engine.exe"
            | "Sunrise.app"
            | "native-mods.json"
            | "native-data"
            | "sunrise-native-mods"
            | "horizon-native-mods"
            | "horizon-prebuilt.json"
            | "sunrise-prebuilt.json"
            | ".installed"
    )
}

fn copy_dir_skip_symlinks(src: &Path, dst: &Path) -> Result<()> {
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
            copy_dir_skip_symlinks(&p, &out)?;
        } else if meta.is_file() {
            std::fs::copy(&p, &out)?;
            let _ = std::fs::set_permissions(&out, meta.permissions());
        }
    }
    Ok(())
}

fn copy_base_companions(base_dir: &Path, stage_dir: &Path) -> Result<()> {
    if !base_dir.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(base_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if should_skip_base_entry(&name) {
            continue;
        }
        let p = entry.path();
        let meta = std::fs::symlink_metadata(&p)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let out = stage_dir.join(&name);
        if meta.is_dir() {
            copy_dir_skip_symlinks(&p, &out)?;
        } else if meta.is_file() {
            std::fs::copy(&p, &out)?;
            let _ = std::fs::set_permissions(&out, meta.permissions());
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn publish_native_build(
    publish_dir: &Path,
    base_binary: Option<&Path>,
    engine: &EngineId,
    target: NativeTarget,
    verified: &VerifiedBuildOutputs,
    compiled_mods: &[NativeModBundle],
    record: &NativeBuildRecord,
) -> Result<PathBuf> {
    let parent = publish_dir
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Invalid publish directory {}", publish_dir.display()))?;
    std::fs::create_dir_all(parent)?;

    let stage_name = format!(
        ".{}.staging-{}",
        publish_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("native-build"),
        std::process::id()
    );
    let stage_dir = parent.join(stage_name);
    if stage_dir.exists() {
        let _ = std::fs::remove_dir_all(&stage_dir);
    }
    std::fs::create_dir_all(&stage_dir)?;

    let publish_res = (|| -> Result<()> {
        if let Some(base_dir) = base_binary.and_then(|p| p.parent()) {
            copy_base_companions(base_dir, &stage_dir)?;
        }

        let exe_name = engine_exe_name(engine, target);
        let staged_exe = stage_dir.join(&exe_name);
        std::fs::copy(&verified.binary, &staged_exe)?;
        if sha256_file(&staged_exe)? != verified.binary_sha256 {
            bail!("SHA-256 verification failed after copying built binary");
        }
        ensure_executable_permissions(&staged_exe);

        for lib in &verified.libraries {
            let dst = stage_dir.join(&lib.file_name);
            std::fs::copy(&lib.source, &dst)?;
            if sha256_file(&dst)? != lib.sha256 {
                bail!("SHA-256 verification failed after copying library {}", lib.file_name);
            }
        }

        for pkg in &verified.packages {
            let dst = stage_dir.join(&pkg.relative);
            if let Some(p) = dst.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::fs::copy(&pkg.source, &dst)?;
            if sha256_file(&dst)? != pkg.sha256 {
                bail!(
                    "SHA-256 verification failed after copying package file {}",
                    pkg.relative.display()
                );
            }
        }

        let native_subdir = ModKind::NativeMod.folder_name(engine);
        for bundle in compiled_mods {
            let mod_dest = stage_dir.join(native_subdir).join(&bundle.manifest.id);
            stage_bundle_to(bundle, &mod_dest, None)?;
        }

        let record_json = serde_json::to_string_pretty(record)?;
        std::fs::write(stage_dir.join(NATIVE_RECORD_FILE), record_json)?;
        Ok(())
    })();

    if let Err(err) = publish_res {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(err);
    }

    if publish_dir.exists() {
        std::fs::remove_dir_all(publish_dir)?;
    }
    if let Err(err) = std::fs::rename(&stage_dir, publish_dir) {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(err.into());
    }

    Ok(publish_dir.join(engine_exe_name(engine, target)))
}

pub fn read_build_record(publish_dir: &Path) -> Option<NativeBuildRecord> {
    let raw = std::fs::read_to_string(publish_dir.join(NATIVE_RECORD_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn build_outputs_exist_on_disk(
    publish_dir: &Path,
    engine: &EngineId,
    target: NativeTarget,
    record: &NativeBuildRecord,
) -> bool {
    let exe = publish_dir.join(engine_exe_name(engine, target));
    if !exe.is_file() {
        return false;
    }
    for lib in &record.libraries {
        if !publish_dir.join(&lib.file).is_file() {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::package::{ModSide, NativeModManifest, NativeSection};
    use super::super::tool::{CheckRoute, LibraryKind, PackageFileEntry};

    fn sample_bundle(id: &str, version: &str, commit: &str, tmp: &Path) -> NativeModBundle {
        let mut files = BTreeMap::new();
        files.insert("sunrise-mod.toml".into(), format!("id='{id}'\n").into_bytes());
        NativeModBundle {
            manifest: NativeModManifest {
                id: id.into(),
                name: format!("Mod {id}"),
                version: version.into(),
                description: String::new(),
                authors: vec![],
                side: ModSide::Both,
                dependencies: vec![],
                native: NativeSection {
                    game: "26.3".into(),
                    engine_commit: commit.into(),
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
            source_path: tmp.join(format!("{id}.smod")),
            enabled: true,
            files,
            content_digest: "deadbeef".into(),
        }
    }

    #[test]
    fn verifies_valid_outputs_and_rejects_symlinks_records_routes_and_disallowed_roots() {
        let tmp = std::env::temp_dir().join(format!("sunrise-pub-ver-{}", uuid::Uuid::new_v4()));
        let pkg_rt = tmp.join("sdk/runtime");
        let work = tmp.join("work");
        let cargo_home = tmp.join("cargo");
        let tc_dir = tmp.join("rust");
        let tc_lib = tc_dir.join("lib/rustlib/x86_64-unknown-linux-gnu/lib");
        let evil_outside = tmp.join("outside");
        for d in [
            &pkg_rt.join("bin"),
            &pkg_rt.join("deps"),
            &work.join("prebuilt-package/deps"),
            &cargo_home,
            &tc_lib,
            &evil_outside,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }

        let engine = EngineId::new("sunrise");
        let commit = "814d486a73389a36d02a4e5b1e04e43edd13a439";
        let rust_ver = "1.99.1";
        let exe_name = engine_exe_name(&engine, NativeTarget::Client);
        let bin_path = pkg_rt.join("bin").join(&exe_name);
        std::fs::write(&bin_path, b"client-bin").unwrap();
        let lib_path = work.join("libmod_a.so");
        std::fs::write(&lib_path, b"so-bytes").unwrap();
        let lib_sha = sha256_file(&lib_path).unwrap();

        let rt_dep = pkg_rt.join("deps/libengine_rt.so");
        let joined_dep = work.join("prebuilt-package/deps/libengine_rt.so");
        std::fs::write(&rt_dep, b"rt-dep-bytes").unwrap();
        std::fs::write(&joined_dep, b"rt-dep-bytes").unwrap();

        let pkg_file_src = work.join("assets_src/en_us.json");
        std::fs::create_dir_all(pkg_file_src.parent().unwrap()).unwrap();
        std::fs::write(&pkg_file_src, b"{}").unwrap();

        let pkg = SdkPackagePaths {
            runtime: pkg_rt.clone(),
            api: tmp.join("sdk/api"),
            engine: tmp.join("sdk/engine"),
        };
        let tc = ManagedToolchain {
            dir: tc_dir,
            rust_version: rust_ver.into(),
            target: "x86_64-unknown-linux-gnu",
            c_toolchain: None,
        };
        let mods = vec![sample_bundle("mod_a", "1.2.3", commit, &tmp)];
        let identity = format!("{commit} mod_a 1.2.3 {rust_ver} abc123 none unwind");

        let artifact = BuiltArtifact {
            route: CheckRoute::PrebuiltApi,
            binary: bin_path,
            libraries: vec![lib_path, joined_dep.clone()],
            packages: vec![PackageFileEntry {
                source: pkg_file_src,
                relative: PathBuf::from("sunrise-native-mods/mod_a/assets/en_us.json"),
            }],
            records: vec![LibraryRecord {
                file: "libmod_a.so".into(),
                sha256: lib_sha,
                kind: LibraryKind::Mod,
                mod_id: "mod_a".into(),
                identity,
            }],
            mods: vec!["mod_a".into()],
            internals: BTreeMap::new(),
            mixins: "a".repeat(40),
        };

        let verified = verify_built_outputs(
            &artifact,
            CheckRoute::PrebuiltApi,
            &mods,
            commit,
            rust_ver,
            &engine,
            &pkg,
            &work,
            &cargo_home,
            &tc,
        )
        .unwrap();
        assert_eq!(verified.libraries.len(), 2);
        assert_eq!(verified.packages.len(), 1);
        assert!(verified.libraries.iter().any(|l| l.source == rt_dep));

        // Route mismatch must be rejected
        assert!(
            verify_built_outputs(
                &artifact,
                CheckRoute::Prebuilt,
                &mods,
                commit,
                rust_ver,
                &engine,
                &pkg,
                &work,
                &cargo_home,
                &tc,
            )
            .is_err()
        );

        // Missing records must be rejected
        let mut no_rec = artifact.clone();
        no_rec.records.clear();
        assert!(
            verify_built_outputs(
                &no_rec,
                CheckRoute::PrebuiltApi,
                &mods,
                commit,
                rust_ver,
                &engine,
                &pkg,
                &work,
                &cargo_home,
                &tc,
            )
            .is_err()
        );

        // Bad record SHA-256 must be rejected
        let mut bad_sha = artifact.clone();
        bad_sha.records[0].sha256 = "0".repeat(64);
        assert!(
            verify_built_outputs(
                &bad_sha,
                CheckRoute::PrebuiltApi,
                &mods,
                commit,
                rust_ver,
                &engine,
                &pkg,
                &work,
                &cargo_home,
                &tc,
            )
            .is_err()
        );

        // Tampered prebuilt-package/deps file must be rejected
        std::fs::write(&joined_dep, b"tampered-bytes").unwrap();
        assert!(
            verify_built_outputs(
                &artifact,
                CheckRoute::PrebuiltApi,
                &mods,
                commit,
                rust_ver,
                &engine,
                &pkg,
                &work,
                &cargo_home,
                &tc,
            )
            .is_err()
        );
        std::fs::write(&joined_dep, b"rt-dep-bytes").unwrap();

        // Outside library must be rejected
        let bad_lib = evil_outside.join("libevil.so");
        std::fs::write(&bad_lib, b"bad").unwrap();
        let mut bad_art = artifact.clone();
        bad_art.libraries.push(bad_lib.clone());
        assert!(
            verify_built_outputs(
                &bad_art,
                CheckRoute::PrebuiltApi,
                &mods,
                commit,
                rust_ver,
                &engine,
                &pkg,
                &work,
                &cargo_home,
                &tc,
            )
            .is_err()
        );

        // Path traversal in package relative path must be rejected
        let mut trav_art = artifact.clone();
        trav_art.packages[0].relative = PathBuf::from("sunrise-native-mods/../../escape.txt");
        assert!(
            verify_built_outputs(
                &trav_art,
                CheckRoute::PrebuiltApi,
                &mods,
                commit,
                rust_ver,
                &engine,
                &pkg,
                &work,
                &cargo_home,
                &tc,
            )
            .is_err()
        );

        // Binary outside bin/ must be rejected
        let flat_bin = pkg_rt.join(&exe_name);
        std::fs::write(&flat_bin, b"flat").unwrap();
        let mut flat_art = artifact.clone();
        flat_art.binary = flat_bin;
        assert!(
            verify_built_outputs(
                &flat_art,
                CheckRoute::PrebuiltApi,
                &mods,
                commit,
                rust_ver,
                &engine,
                &pkg,
                &work,
                &cargo_home,
                &tc,
            )
            .is_err()
        );

        // Symlinked binary must be rejected on Unix
        #[cfg(unix)]
        {
            let link_bin = pkg_rt.join("bin/sunrise-link");
            std::os::unix::fs::symlink(&bad_lib, &link_bin).unwrap();
            let mut sym_art = artifact;
            sym_art.binary = link_bin;
            assert!(
                verify_built_outputs(
                    &sym_art,
                    CheckRoute::PrebuiltApi,
                    &mods,
                    commit,
                    rust_ver,
                    &engine,
                    &pkg,
                    &work,
                    &cargo_home,
                    &tc,
                )
                .is_err()
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn publishes_native_build_atomically_with_companions_and_record() {
        let tmp = std::env::temp_dir().join(format!("sunrise-pub-atom-{}", uuid::Uuid::new_v4()));
        let base_dir = tmp.join("base");
        std::fs::create_dir_all(&base_dir).unwrap();
        let base_bin = base_dir.join(engine_exe_name(&EngineId::new("sunrise"), NativeTarget::Client));
        std::fs::write(&base_bin, b"base-bin").unwrap();
        std::fs::write(base_dir.join("sunrise-prepare"), b"prep-tool").unwrap();

        let src_bin = tmp.join("built-bin");
        let src_lib = tmp.join("libdemo.so");
        let src_pkg = tmp.join("mod_icon.png");
        std::fs::write(&src_bin, b"native-bin").unwrap();
        std::fs::write(&src_lib, b"dylib").unwrap();
        std::fs::write(&src_pkg, b"png").unwrap();

        let verified = VerifiedBuildOutputs {
            binary: src_bin.clone(),
            binary_sha256: sha256_file(&src_bin).unwrap(),
            libraries: vec![VerifiedLibrary {
                file_name: "libdemo.so".into(),
                source: src_lib.clone(),
                sha256: sha256_file(&src_lib).unwrap(),
            }],
            packages: vec![VerifiedPackageFile {
                relative: PathBuf::from("sunrise-native-mods/demo/icon.png"),
                source: src_pkg.clone(),
                sha256: sha256_file(&src_pkg).unwrap(),
            }],
        };

        let mut files = BTreeMap::new();
        files.insert("sunrise-mod.toml".into(), b"id='demo'\n".to_vec());
        let bundle = NativeModBundle {
            manifest: NativeModManifest {
                id: "demo".into(),
                name: "Demo".into(),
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
            source_path: tmp.join("demo.smod"),
            enabled: true,
            files,
            content_digest: "deadbeef".into(),
        };

        let record = NativeBuildRecord {
            build_key: "native-1234567890abcdef".into(),
            engine: "sunrise".into(),
            base: "dev-2026-12-02-814d486".into(),
            commit: "814d486a73389a36d02a4e5b1e04e43edd13a439".into(),
            rust: "1.99.1".into(),
            rust_target: "x86_64-unknown-linux-gnu".into(),
            route: "prebuilt-api".into(),
            target: "client".into(),
            mixins: "e".repeat(40),
            horizon: None,
            libraries: vec![LibraryRecord {
                file: "libdemo.so".into(),
                sha256: verified.libraries[0].sha256.clone(),
                kind: LibraryKind::Mod,
                mod_id: "demo".into(),
                identity: "id".into(),
            }],
            mods: vec![BuiltModRecord {
                id: "demo".into(),
                version: "1.0.0".into(),
                sha256: "deadbeef".into(),
                internals: serde_json::json!([]),
            }],
            left_out: vec![],
            requested_digests: BTreeMap::from([("demo".into(), "deadbeef".into())]),
            built_at: Utc::now(),
            secs: 2,
        };

        let publish_dir = tmp.join("builds/sunrise/native-1234567890abcdef");
        let exe_out = publish_native_build(
            &publish_dir,
            Some(&base_bin),
            &EngineId::new("sunrise"),
            NativeTarget::Client,
            &verified,
            &[bundle],
            &record,
        )
        .unwrap();

        assert_eq!(std::fs::read(&exe_out).unwrap(), b"native-bin");
        assert!(publish_dir.join("sunrise-prepare").is_file());
        assert!(publish_dir.join("libdemo.so").is_file());
        assert!(publish_dir.join("sunrise-native-mods/demo/icon.png").is_file());
        assert!(publish_dir.join(NATIVE_RECORD_FILE).is_file());
        assert!(build_outputs_exist_on_disk(
            &publish_dir,
            &EngineId::new("sunrise"),
            NativeTarget::Client,
            &record
        ));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn verifies_four_token_identity_only_for_horizon() {
        let tmp = std::env::temp_dir().join(format!("horizon-id-test-{}", uuid::Uuid::new_v4()));
        let pkg_rt = tmp.join("sdk/runtime");
        let pkg_api = tmp.join("sdk/api");
        let pkg_eng = tmp.join("sdk/engine");
        let work = tmp.join("work");
        let cargo_home = tmp.join("cargo");
        let tc_root = tmp.join("tc");
        std::fs::create_dir_all(pkg_rt.join("bin")).unwrap();
        std::fs::create_dir_all(pkg_rt.join("deps")).unwrap();
        std::fs::create_dir_all(&pkg_api).unwrap();
        std::fs::create_dir_all(&pkg_eng).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&cargo_home).unwrap();
        std::fs::create_dir_all(&tc_root).unwrap();

        let commit = "050b30414bdb49c022cc73e0bcdee6af25f6ea6a";
        let rust_ver = "1.99.1";
        let horizon = EngineId::new("horizon");
        let exe_name = engine_exe_name(&horizon, NativeTarget::Client);
        let bin = pkg_rt.join("bin").join(&exe_name);
        std::fs::write(&bin, b"horizon-exe").unwrap();
        let mod_lib = work.join("libdemo.so");
        std::fs::write(&mod_lib, b"demo-dylib").unwrap();

        let pkg = SdkPackagePaths {
            runtime: pkg_rt.clone(),
            api: pkg_api,
            engine: pkg_eng,
        };
        let tc = ManagedToolchain {
            dir: tc_root,
            rust_version: rust_ver.into(),
            target: "x86_64-unknown-linux-gnu",
            c_toolchain: None,
        };
        let bundle = sample_bundle("demo", "1.0.0", commit, &tmp);
        let artifact = BuiltArtifact {
            route: CheckRoute::PrebuiltApi,
            binary: bin,
            libraries: vec![mod_lib.clone()],
            packages: vec![],
            records: vec![LibraryRecord {
                file: "libdemo.so".into(),
                sha256: sha256_file(&mod_lib).unwrap(),
                kind: LibraryKind::Mod,
                mod_id: "demo".into(),
                identity: format!("{commit} demo 1.0.0 {rust_ver}"),
            }],
            mods: vec!["demo".into()],
            internals: BTreeMap::new(),
            mixins: String::new(),
        };

        verify_built_outputs(
            &artifact,
            CheckRoute::PrebuiltApi,
            std::slice::from_ref(&bundle),
            commit,
            rust_ver,
            &horizon,
            &pkg,
            &work,
            &cargo_home,
            &tc,
        )
        .unwrap();

        let sunrise = EngineId::new("sunrise");
        let sr_exe = pkg_rt.join("bin").join(engine_exe_name(&sunrise, NativeTarget::Client));
        std::fs::write(&sr_exe, b"sunrise-exe").unwrap();
        let mut sr_artifact = artifact;
        sr_artifact.binary = sr_exe;
        assert!(
            verify_built_outputs(
                &sr_artifact,
                CheckRoute::PrebuiltApi,
                &[bundle],
                commit,
                rust_ver,
                &sunrise,
                &pkg,
                &work,
                &cargo_home,
                &tc,
            )
            .is_err()
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn verifies_horizon_prebuilt_patch_and_registry_deps_records() {
        let tmp = std::env::temp_dir().join(format!("sunrise-pub-hz-pre-{}", uuid::Uuid::new_v4()));
        let pkg_rt = tmp.join("runtime");
        let pkg_api = tmp.join("api");
        let pkg_eng = tmp.join("engine");
        let work = tmp.join("work");
        let cargo_home = tmp.join("cargo");
        let tc_root = tmp.join("tc");
        let joined_bin = work.join("prebuilt-package/bin");
        for d in [&pkg_rt, &pkg_api, &pkg_eng, &joined_bin, &cargo_home, &tc_root] {
            std::fs::create_dir_all(d).unwrap();
        }
        let commit = "1111111111111111111111111111111111111111";
        let rust_ver = "1.99.1";
        let horizon = EngineId::new("horizon");
        let bin = joined_bin.join(engine_exe_name(&horizon, NativeTarget::Client));
        std::fs::write(&bin, b"horizon-exe").unwrap();
        let mod_lib = work.join("libdemo.so");
        let patch_lib = work.join("libhorizon_patch.so");
        let reg_lib = work.join("libhorizon_registry_deps.so");
        std::fs::write(&mod_lib, b"demo-dylib").unwrap();
        std::fs::write(&patch_lib, b"patch-dylib").unwrap();
        std::fs::write(&reg_lib, b"reg-dylib").unwrap();

        let pkg = SdkPackagePaths {
            runtime: pkg_rt,
            api: pkg_api,
            engine: pkg_eng,
        };
        let tc = ManagedToolchain {
            dir: tc_root,
            rust_version: rust_ver.into(),
            target: "x86_64-unknown-linux-gnu",
            c_toolchain: None,
        };
        let bundle = sample_bundle("demo", "1.0.0", commit, &tmp);
        let artifact = BuiltArtifact {
            route: CheckRoute::Prebuilt,
            binary: bin,
            libraries: vec![mod_lib.clone(), patch_lib.clone(), reg_lib.clone()],
            packages: vec![],
            records: vec![
                LibraryRecord {
                    file: "libdemo.so".into(),
                    sha256: sha256_file(&mod_lib).unwrap(),
                    kind: LibraryKind::Mod,
                    mod_id: "demo".into(),
                    identity: format!("{commit} demo 1.0.0 {rust_ver}"),
                },
                LibraryRecord {
                    file: "libhorizon_patch.so".into(),
                    sha256: sha256_file(&patch_lib).unwrap(),
                    kind: LibraryKind::Patch,
                    mod_id: "horizon_patch".into(),
                    identity: format!("{commit} horizon_patch 0 {rust_ver}"),
                },
                LibraryRecord {
                    file: "libhorizon_registry_deps.so".into(),
                    sha256: sha256_file(&reg_lib).unwrap(),
                    kind: LibraryKind::Patch,
                    mod_id: "horizon_registry_deps".into(),
                    identity: format!("{commit} horizon_registry_deps 0 {rust_ver}"),
                },
            ],
            mods: vec!["demo".into()],
            internals: BTreeMap::new(),
            mixins: "e".repeat(40),
        };

        verify_built_outputs(
            &artifact,
            CheckRoute::Prebuilt,
            std::slice::from_ref(&bundle),
            commit,
            rust_ver,
            &horizon,
            &pkg,
            &work,
            &cargo_home,
            &tc,
        )
        .unwrap();

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
