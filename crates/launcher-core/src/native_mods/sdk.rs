//! SDK index discovery, SHA-256 verification, pure-Rust `.tar.xz` slice unpacking, and tool resolution.

use super::NativeBuildCancellation;
use super::NativeTarget;
use super::package::{is_valid_commit_sha, validate_safe_relative_path};
use crate::builds::GameBuild;
use crate::engine::EngineId;
use crate::net::{fetch_safe_bytes, safe_get, sanitize_path_segment};
use crate::security::{sha256_bytes, sha256_file, verify_safe_url};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};
use xz4rust::{XzDecoder, XzReader};

pub const SDK_INDEX_NAME: &str = "sdk.json";
const SDK_BASE_CACHE_NAME: &str = "sdk-base.json";
pub const SURFACE_NAME: &str = "surface.json";
pub const BUILD_DATA_ARCHIVE: &str = "build-data.tar.xz";
pub const SUNRISE_SDK_RELEASES: &str = "https://github.com/sunrise-org/sunrise/releases/download";
pub const HORIZON_SDK_RELEASES: &str = "https://dl.playhorizon.dev";
pub const HORIZON_GITHUB_SDK_RELEASES: &str =
    "https://github.com/horizon-rust/horizon/releases/download";

const MAX_SMALL_METADATA_BYTES: usize = 2 * 1024 * 1024;
const MAX_SURFACE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_UNPACKED_SLICE_BYTES: u64 = 8 * 1024 * 1024 * 1024;

pub fn is_valid_commit(s: &str) -> bool {
    is_valid_commit_sha(s)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SdkBase {
    Https(String),
    Dir(PathBuf),
}

impl SdkBase {
    fn from_override(override_val: Option<&str>, engine: &EngineId) -> Result<Self> {
        if let Some(trimmed) = override_val.map(str::trim).filter(|s| !s.is_empty()) {
            if trimmed.starts_with("https://") {
                verify_safe_url(trimmed)?;
                return Ok(Self::Https(trimmed.trim_end_matches('/').to_string()));
            }
            return Ok(Self::Dir(PathBuf::from(trimmed)));
        }
        let default_url = if engine.as_str() == "horizon" {
            HORIZON_SDK_RELEASES
        } else {
            SUNRISE_SDK_RELEASES
        };
        Ok(Self::Https(default_url.to_string()))
    }

    fn override_var_for_engine(engine: &EngineId) -> &'static str {
        if engine.as_str() == "horizon" {
            "HORIZON_SDK_BASE"
        } else {
            "SUNRISE_SDK_BASE"
        }
    }

    pub fn for_engine(engine: &EngineId) -> Result<Self> {
        let env_val = std::env::var(Self::override_var_for_engine(engine)).ok();
        Self::from_override(env_val.as_deref(), engine)
    }

    pub fn fallback_bases_for_engine(engine: &EngineId) -> Result<Vec<Self>> {
        let env_val = std::env::var(Self::override_var_for_engine(engine)).ok();
        if env_val.as_deref().is_some_and(|s| !s.trim().is_empty()) {
            return Ok(vec![Self::from_override(env_val.as_deref(), engine)?]);
        }
        if engine.as_str() == "horizon" {
            Ok(vec![
                Self::Https(HORIZON_SDK_RELEASES.to_string()),
                Self::Https(HORIZON_GITHUB_SDK_RELEASES.to_string()),
            ])
        } else {
            Ok(vec![Self::Https(SUNRISE_SDK_RELEASES.to_string())])
        }
    }

    pub fn read_small(&self, tag: &str, name: &str, max_bytes: u64) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Dir(root) => {
                let path = root.join(tag).join(name);
                match std::fs::read(&path) {
                    Ok(bytes) => {
                        if bytes.len() as u64 > max_bytes {
                            bail!("{} exceeds max size ({max_bytes} bytes)", path.display());
                        }
                        Ok(Some(bytes))
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(e) => Err(e.into()),
                }
            }
            Self::Https(base) => {
                let url = format!("{}/{}/{}", base.trim_end_matches('/'), tag, name);
                let resp = match safe_get(&url, None, 30) {
                    Ok(r) => r,
                    Err(err) => {
                        let msg = err.to_string();
                        if msg.contains("status 404") || msg.contains("404") {
                            return Ok(None);
                        }
                        return Err(err);
                    }
                };
                let mut buf = Vec::new();
                resp.into_reader()
                    .take(max_bytes.saturating_add(1))
                    .read_to_end(&mut buf)?;
                if buf.len() as u64 > max_bytes {
                    bail!("Downloaded '{name}' from {url} exceeds max size ({max_bytes} bytes)");
                }
                Ok(Some(buf))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn download_asset_to(
        &self,
        tag: &str,
        name: &str,
        dest: &Path,
        expected_sha256: &str,
        expected_size: u64,
        cancel: &NativeBuildCancellation,
        on_progress: &dyn Fn(u64, u64),
    ) -> Result<()> {
        cancel.check()?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }

        match self {
            Self::Dir(root) => {
                let src = root.join(tag).join(name);
                if !src.is_file() {
                    bail!("Local SDK asset missing: {}", src.display());
                }
                let len = std::fs::metadata(&src)?.len();
                if len != expected_size {
                    bail!(
                        "Size mismatch for {}: expected {expected_size} bytes, got {len}",
                        src.display()
                    );
                }
                crate::security::verify_sha256(&src, expected_sha256)?;
                std::fs::copy(&src, dest)?;
                on_progress(expected_size, expected_size);
                Ok(())
            }
            Self::Https(base) => {
                let url = format!("{}/{}/{}", base.trim_end_matches('/'), tag, name);
                let part_path = dest.with_file_name(format!(
                    ".{}.part-{}",
                    sanitize_path_segment(name),
                    std::process::id()
                ));
                let resp = safe_get(&url, None, 300)?;
                let mut reader = resp.into_reader();
                let write_res = (|| -> Result<()> {
                    let mut file = std::fs::File::create(&part_path)?;
                    let mut buf = [0u8; 65_536];
                    let mut total_read: u64 = 0;
                    loop {
                        cancel.check()?;
                        let n = reader.read(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                        total_read = total_read.saturating_add(n as u64);
                        if total_read > expected_size {
                            bail!(
                                "SDK download '{}' exceeded expected size ({expected_size} bytes)",
                                name
                            );
                        }
                        file.write_all(&buf[..n])?;
                        on_progress(total_read, expected_size);
                    }
                    file.flush()?;
                    if total_read != expected_size {
                        bail!(
                            "SDK download '{}' incomplete: expected {expected_size} bytes, got {total_read}",
                            name
                        );
                    }
                    Ok(())
                })();
                if let Err(err) = write_res {
                    let _ = std::fs::remove_file(&part_path);
                    return Err(err);
                }

                if let Err(err) = crate::security::verify_sha256(&part_path, expected_sha256) {
                    let _ = std::fs::remove_file(&part_path);
                    return Err(err);
                }

                #[cfg(windows)]
                if dest.exists() {
                    let _ = std::fs::remove_file(dest);
                }
                if let Err(err) = std::fs::rename(&part_path, dest) {
                    let _ = std::fs::remove_file(&part_path);
                    return Err(err.into());
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdkBuildInfo {
    pub commit: String,
    #[serde(default)]
    pub game: String,
    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub nightly: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdkToolchainInfo {
    pub rust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdkMixinsInfo {
    pub rev: String,
    #[serde(default)]
    pub patch: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdkAsset {
    pub sha256: String,
    pub size: u64,
    pub kind: String,
    pub codec: String,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub side: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdkRouteDef {
    #[serde(default)]
    pub sdk: Vec<String>,
    #[serde(default)]
    pub program: Vec<String>,
    #[serde(default)]
    pub checkout: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdkInputs {
    #[serde(default)]
    pub routes: BTreeMap<String, SdkRouteDef>,
    #[serde(default)]
    pub members: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdkIndex {
    pub schema: u64,
    pub package_format: u64,
    pub build: SdkBuildInfo,
    pub toolchain: SdkToolchainInfo,
    pub mixins: SdkMixinsInfo,
    #[serde(default)]
    pub assets: BTreeMap<String, SdkAsset>,
    #[serde(default)]
    pub inputs: SdkInputs,
}

#[derive(Clone, Debug)]
pub struct CachedSdk {
    pub index: SdkIndex,
    pub sha256: String,
    pub dir: PathBuf,
    pub base: SdkBase,
    pub engine: EngineId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SdkPackagePaths {
    pub runtime: PathBuf,
    pub api: PathBuf,
    pub engine: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct UnpackStamp {
    index_sha256: String,
    asset: String,
    files: BTreeMap<String, u64>,
}

pub fn parse_and_validate_sdk_index(bytes: &[u8], expected_commit: Option<&str>) -> Result<SdkIndex> {
    let idx: SdkIndex = serde_json::from_slice(bytes)
        .context("Failed to parse sdk.json index")?;
    if idx.schema != 1 {
        bail!(
            "Unsupported SDK schema {}: this launcher supports schema 1 (update launcher)",
            idx.schema
        );
    }
    if !is_valid_commit(&idx.build.commit) {
        bail!("sdk.json has invalid build commit '{}'", idx.build.commit);
    }
    if let Some(want) = expected_commit
        && idx.build.commit != want
    {
        bail!(
            "sdk.json is for build {}, expected {want}",
            idx.build.commit
        );
    }
    if !is_valid_commit(&idx.mixins.rev) {
        bail!("sdk.json has invalid mixins.rev '{}'", idx.mixins.rev);
    }
    Ok(idx)
}

fn verify_against_sha256sums(sums_bytes: &[u8], filename: &str, actual_sha256: &str) -> Result<()> {
    let text = String::from_utf8_lossy(sums_bytes);
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let Some(name) = parts.next() else { continue };
        let clean_name = name.trim_start_matches("./");
        if clean_name == filename {
            if hash.eq_ignore_ascii_case(actual_sha256) {
                return Ok(());
            }
            bail!("SHA-256 mismatch for {filename} against SHA256SUMS: expected {hash}, got {actual_sha256}");
        }
    }
    Ok(())
}

fn version_commit_cache_path(data_root: &Path, engine: &EngineId, version: &str) -> PathBuf {
    data_root
        .join("native")
        .join("sdk")
        .join("versions")
        .join(sanitize_path_segment(engine.as_str()))
        .join(sanitize_path_segment(version))
}

fn extract_commit_from_local_json(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let val: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let commit = val
        .get("build")
        .and_then(|b| b.get("commit"))
        .and_then(|v| v.as_str())
        .or_else(|| val.get("commit").and_then(|v| v.as_str()))?;
    is_valid_commit(commit).then(|| commit.to_string())
}

fn short_commit_prefix_from_version(version: &str) -> Option<&str> {
    let tail = version.rsplit('-').next()?;
    if tail.len() >= 7
        && tail.len() <= 40
        && tail
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Some(tail)
    } else {
        None
    }
}

fn extract_nightly_date(version: &str) -> Option<&str> {
    let rest = version.strip_prefix("nightly-")?;
    if rest.len() >= 10 {
        let date = &rest[..10];
        if date.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        }) {
            return Some(date);
        }
    }
    None
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file"),
        std::process::id()
    ));
    std::fs::write(&tmp, bytes)?;
    #[cfg(windows)]
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

fn candidate_release_tags(version: &str) -> Vec<String> {
    let mut candidate_tags = Vec::new();
    if version == "nightly-latest" || version == "nightly" {
        candidate_tags.push("nightly".to_string());
    } else if let Some(date) = extract_nightly_date(version) {
        candidate_tags.push(version.to_string());
        let date_tag = format!("nightly-{date}");
        if date_tag != version {
            candidate_tags.push(date_tag);
        }
        candidate_tags.push("nightly".to_string());
    } else {
        candidate_tags.push(version.to_string());
    }
    candidate_tags
}

fn extract_tag_from_download_url(dl_url: &str) -> Option<&str> {
    if let Some(after) = dl_url.split("/releases/download/").nth(1) {
        return after.split('/').next().filter(|t| !t.is_empty());
    }
    if let Some(after) = dl_url.strip_prefix("https://dl.playhorizon.dev/") {
        let first = after.split('/').next()?;
        if !first.is_empty() && first != "dist" && first != "mods" {
            return Some(first);
        }
    }
    None
}

/// Resolves the 40-character engine commit SHA for `build`, checking `build.commit`, cached
/// version records, local metadata next to `binary_path`, and finally the remote SDK/release
/// metadata endpoints.
pub fn resolve_build_commit(
    data_root: &Path,
    engine: &EngineId,
    build: &GameBuild,
) -> Result<String> {
    if let Some(c) = &build.commit
        && is_valid_commit(c)
    {
        return Ok(c.clone());
    }

    let cache_path = version_commit_cache_path(data_root, engine, &build.version);
    if let Ok(cached) = std::fs::read_to_string(&cache_path) {
        let trimmed = cached.trim();
        if is_valid_commit(trimmed) {
            return Ok(trimmed.to_string());
        }
    }

    if let Some(bin) = &build.binary_path
        && let Some(dir) = bin.parent()
    {
        for candidate in [
            dir.join("sunrise-release.json"),
            dir.join("horizon-release.json"),
            dir.join("sdk.json"),
            dir.join("sunrise-prebuilt.json"),
            dir.join("horizon-prebuilt.json"),
        ] {
            if let Some(commit) = extract_commit_from_local_json(&candidate) {
                let _ = write_atomic(&cache_path, commit.as_bytes());
                return Ok(commit);
            }
        }
    }

    let bases = SdkBase::fallback_bases_for_engine(engine)?;
    let mut candidate_tags = candidate_release_tags(&build.version);
    if let Some(dl_url) = &build.download_url
        && let Some(url_tag) = extract_tag_from_download_url(dl_url)
        && !candidate_tags.iter().any(|t| t == url_tag)
    {
        candidate_tags.push(url_tag.to_string());
    }

    let expected_prefix = short_commit_prefix_from_version(&build.version);

    for base in &bases {
        for tag in &candidate_tags {
            if let Ok(Some(bytes)) = base.read_small(tag, SDK_INDEX_NAME, MAX_SMALL_METADATA_BYTES as u64)
                && let Ok(idx) = parse_and_validate_sdk_index(&bytes, None)
                && expected_prefix.is_none_or(|p| idx.build.commit.starts_with(p))
            {
                let _ = write_atomic(&cache_path, idx.build.commit.as_bytes());
                return Ok(idx.build.commit);
            }
            if engine.as_str() == "sunrise"
                && let Ok(Some(bytes)) =
                    base.read_small(tag, "sunrise-release.json", MAX_SMALL_METADATA_BYTES as u64)
                && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes)
                && let Some(commit) = val.get("commit").and_then(|v| v.as_str())
                && is_valid_commit(commit)
                && expected_prefix.is_none_or(|p| commit.starts_with(p))
            {
                let _ = write_atomic(&cache_path, commit.as_bytes());
                return Ok(commit.to_string());
            }
        }
    }

    bail!(
        "Could not resolve a 40-char engine commit for {} build '{}'. Download a live release or verify your connection.",
        engine,
        build.version
    )
}

/// Fetches (or reads from cache) and validates `sdk.json` for `commit`.
pub fn fetch_sdk_index(data_root: &Path, engine: &EngineId, commit: &str) -> Result<CachedSdk> {
    if !is_valid_commit(commit) {
        bail!("Invalid engine commit SHA '{commit}'");
    }
    let bases = SdkBase::fallback_bases_for_engine(engine)?;
    let default_base = bases
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("No SDK base URL configured for {engine}"))?;
    let dir = data_root
        .join("native")
        .join("sdk")
        .join(sanitize_path_segment(engine.as_str()))
        .join(commit);
    let kept_path = dir.join(SDK_INDEX_NAME);
    let base_cache_path = dir.join(SDK_BASE_CACHE_NAME);
    let has_env_override = std::env::var(SdkBase::override_var_for_engine(engine))
        .ok()
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());

    if let Ok(bytes) = std::fs::read(&kept_path)
        && let Ok(index) = parse_and_validate_sdk_index(&bytes, Some(commit))
    {
        let cached_base = if has_env_override {
            None
        } else {
            std::fs::read(&base_cache_path)
                .ok()
                .and_then(|raw| serde_json::from_slice::<SdkBase>(&raw).ok())
                .filter(|b| match b {
                    SdkBase::Https(url) => verify_safe_url(url).is_ok(),
                    SdkBase::Dir(_) => false,
                })
        };
        return Ok(CachedSdk {
            index,
            sha256: sha256_bytes(&bytes),
            dir,
            base: cached_base.unwrap_or(default_base),
            engine: engine.clone(),
        });
    }

    let tag = format!("sdk-{commit}");
    let mut last_err: Option<anyhow::Error> = None;
    for base in bases {
        let bytes = match base.read_small(&tag, SDK_INDEX_NAME, MAX_SMALL_METADATA_BYTES as u64) {
            Ok(Some(b)) => b,
            Ok(None) => continue,
            Err(err) => {
                last_err = Some(err);
                continue;
            }
        };
        let digest = sha256_bytes(&bytes);
        if let Ok(Some(sums)) = base.read_small(&tag, "SHA256SUMS", MAX_SMALL_METADATA_BYTES as u64) {
            verify_against_sha256sums(&sums, SDK_INDEX_NAME, &digest)?;
        }
        let index = parse_and_validate_sdk_index(&bytes, Some(commit))?;
        write_atomic(&kept_path, &bytes)?;
        if !has_env_override
            && matches!(&base, SdkBase::Https(_))
            && let Ok(base_bytes) = serde_json::to_vec(&base)
        {
            let _ = write_atomic(&base_cache_path, &base_bytes);
        }

        return Ok(CachedSdk {
            index,
            sha256: digest,
            dir,
            base,
            engine: engine.clone(),
        });
    }

    if let Some(err) = last_err {
        return Err(err.context(format!(
            "No mod SDK release ({tag}/{SDK_INDEX_NAME}) could be fetched for {} commit {commit}",
            engine
        )));
    }
    bail!(
        "No mod SDK release ({tag}/{SDK_INDEX_NAME}) published for {} commit {commit}",
        engine
    )
}

fn dir_listing(dir: &Path) -> Option<BTreeMap<String, u64>> {
    fn walk(root: &Path, cur: &Path, out: &mut BTreeMap<String, u64>) -> Option<()> {
        for entry in std::fs::read_dir(cur).ok()? {
            let entry = entry.ok()?;
            let ft = entry.file_type().ok()?;
            let path = entry.path();
            if ft.is_dir() {
                walk(root, &path, out)?;
            } else if ft.is_file() {
                let rel = path
                    .strip_prefix(root)
                    .ok()?
                    .components()
                    .map(|c| c.as_os_str().to_str())
                    .collect::<Option<Vec<_>>>()?
                    .join("/");
                out.insert(rel, entry.metadata().ok()?.len());
            } else {
                return None;
            }
        }
        Some(())
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out)?;
    Some(out)
}

fn stamp_path_for(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_owned();
    os.push(".stamp");
    PathBuf::from(os)
}

fn stamp_matches(index_sha256: &str, asset_name: &str, dest: &Path) -> bool {
    let Ok(bytes) = std::fs::read(stamp_path_for(dest)) else {
        return false;
    };
    let Ok(stamp) = serde_json::from_slice::<UnpackStamp>(&bytes) else {
        return false;
    };
    stamp.index_sha256 == index_sha256
        && stamp.asset == asset_name
        && dir_listing(dest).as_ref() == Some(&stamp.files)
}

struct CappedReader<R> {
    inner: R,
    read: u64,
    limit: u64,
    cancel: NativeBuildCancellation,
}

impl<R: Read> Read for CappedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.cancel
            .check()
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let n = self.inner.read(buf)?;
        self.read = self.read.saturating_add(n as u64);
        if self.read > self.limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("Unpacked SDK archive exceeded size limit ({} bytes)", self.limit),
            ));
        }
        Ok(n)
    }
}

/// Verifies `archive` size and SHA-256, unpacks its `.tar.xz` contents into `dest` using pure-Rust
/// `xz4rust` + `tar` while rejecting unsafe entries, and writes a `.stamp` receipt.
pub fn unpack_tar_xz_verified(
    archive: &Path,
    expected_sha256: &str,
    expected_size: u64,
    dest: &Path,
    max_unpacked: u64,
    cancel: &NativeBuildCancellation,
) -> Result<()> {
    unpack_tar_xz_verified_with_stamp(
        archive,
        expected_sha256,
        expected_size,
        dest,
        max_unpacked,
        None,
        cancel,
    )
}

fn unpack_tar_xz_verified_with_stamp(
    archive: &Path,
    expected_sha256: &str,
    expected_size: u64,
    dest: &Path,
    max_unpacked: u64,
    stamp_meta: Option<(&str, &str)>,
    cancel: &NativeBuildCancellation,
) -> Result<()> {
    cancel.check()?;
    let meta = std::fs::metadata(archive)
        .with_context(|| format!("Missing archive {}", archive.display()))?;
    if meta.len() != expected_size {
        bail!(
            "Archive {} has size {} bytes, expected {expected_size}",
            archive.display(),
            meta.len()
        );
    }
    crate::security::verify_sha256(archive, expected_sha256)?;

    let parent = dest
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Invalid unpack destination: {}", dest.display()))?;
    std::fs::create_dir_all(parent)?;

    let stamp_file = stamp_path_for(dest);
    let _ = std::fs::remove_file(&stamp_file);
    if let Ok(dest_meta) = std::fs::symlink_metadata(dest) {
        if dest_meta.is_dir() {
            std::fs::remove_dir_all(dest)?;
        } else {
            std::fs::remove_file(dest)?;
        }
    }

    let partial = parent.join(format!(
        ".{}.unpack-{}",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("slice"),
        std::process::id()
    ));
    if partial.exists() {
        std::fs::remove_dir_all(&partial)?;
    }
    std::fs::create_dir_all(&partial)?;

    let unpack_res = (|| -> Result<()> {
        let file = std::fs::File::open(archive)?;
        let decoder = XzDecoder::in_heap_with_alloc_dict_size(1 << 20, 128 << 20);
        let buf_sz = NonZeroUsize::new(1 << 16).expect("non-zero");
        let xz_reader = XzReader::new_with_buffer_size_and_decoder(file, buf_sz, decoder);
        let capped = CappedReader {
            inner: xz_reader,
            read: 0,
            limit: max_unpacked,
            cancel: cancel.clone(),
        };

        let mut tar_archive = tar::Archive::new(capped);
        let mut unpacked_files_bytes: u64 = 0;

        for entry_res in tar_archive.entries()? {
            cancel.check()?;
            let mut entry = entry_res?;
            let kind = entry.header().entry_type();
            if !kind.is_file() && !kind.is_dir() {
                let shown = String::from_utf8_lossy(&entry.path_bytes()).to_string();
                bail!(
                    "Refusing non-regular entry '{}' in SDK archive {}",
                    shown,
                    archive.display()
                );
            }
            let raw_path = entry.path_bytes();
            let path_str = std::str::from_utf8(&raw_path)
                .map_err(|_| anyhow::anyhow!("Non-UTF-8 path in SDK archive"))?;

            if path_str.trim_matches('/').is_empty() || path_str == "." || path_str == "./" {
                continue;
            }
            let clean_rel = validate_safe_relative_path(path_str)?;
            let mut target = partial.clone();
            for comp in Path::new(&clean_rel).components() {
                if let Component::Normal(seg) = comp {
                    target.push(seg);
                } else {
                    bail!("Unsafe component in '{clean_rel}'");
                }
            }
            if kind.is_dir() {
                std::fs::create_dir_all(&target)?;
                continue;
            }

            let entry_size = entry.header().size()?;
            unpacked_files_bytes = unpacked_files_bytes.saturating_add(entry_size);
            if unpacked_files_bytes > max_unpacked {
                bail!("SDK archive exceeds max unpacked bytes ({max_unpacked})");
            }

            if let Some(p) = target.parent() {
                std::fs::create_dir_all(p)?;
            }
            let mut out = std::fs::File::create(&target)?;
            std::io::copy(&mut entry, &mut out)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(mode) = entry.header().mode() {
                    let sanitized_mode = (mode & 0o755) | 0o600;
                    let _ = std::fs::set_permissions(
                        &target,
                        std::fs::Permissions::from_mode(sanitized_mode),
                    );
                }
            }
        }
        Ok(())
    })();

    if let Err(err) = unpack_res {
        let _ = std::fs::remove_dir_all(&partial);
        return Err(err);
    }

    if let Err(err) = std::fs::rename(&partial, dest) {
        let _ = std::fs::remove_dir_all(&partial);
        return Err(err.into());
    }

    if let Some((index_sha256, asset_name)) = stamp_meta {
        let files = dir_listing(dest).unwrap_or_default();
        let stamp = UnpackStamp {
            index_sha256: index_sha256.to_string(),
            asset: asset_name.to_string(),
            files,
        };
        if let Ok(json) = serde_json::to_vec(&stamp) {
            let _ = write_atomic(&stamp_file, &json);
        }
    }

    Ok(())
}

fn fetch_and_unpack_sdk_asset(
    sdk: &CachedSdk,
    asset_name: &str,
    dest: &Path,
    cancel: &NativeBuildCancellation,
    on_progress: &dyn Fn(u64, u64),
) -> Result<()> {
    cancel.check()?;
    if stamp_matches(&sdk.sha256, asset_name, dest) {
        return Ok(());
    }
    let listed = sdk
        .index
        .assets
        .get(asset_name)
        .ok_or_else(|| anyhow::anyhow!("SDK asset '{asset_name}' not listed in sdk.json"))?;
    if listed.codec != "xz" {
        bail!("Unsupported SDK asset codec '{}' for {asset_name}", listed.codec);
    }

    let archive_path = dest.with_file_name(format!(".{asset_name}"));
    let tag = format!("sdk-{}", sdk.index.build.commit);
    sdk.base.download_asset_to(
        &tag,
        asset_name,
        &archive_path,
        &listed.sha256,
        listed.size,
        cancel,
        on_progress,
    )?;

    let unpack_res = unpack_tar_xz_verified_with_stamp(
        &archive_path,
        &listed.sha256,
        listed.size,
        dest,
        MAX_UNPACKED_SLICE_BYTES,
        Some((&sdk.sha256, asset_name)),
        cancel,
    );
    let _ = std::fs::remove_file(&archive_path);
    unpack_res
}

fn find_program_on_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn try_find_tool_binary(
    data_root: &Path,
    engine: &EngineId,
    sdk: &CachedSdk,
    host_triple: &str,
    base_binary: Option<&Path>,
    cancel: &NativeBuildCancellation,
    on_progress: &dyn Fn(u64, u64),
) -> Result<Option<PathBuf>> {
    let is_horizon = engine.as_str() == "horizon";
    let env_key = if is_horizon {
        "HORIZON_NATIVE_TOOL"
    } else {
        "SUNRISE_NATIVE_TOOL"
    };
    if let Ok(override_path) = std::env::var(env_key) {
        let p = PathBuf::from(override_path.trim());
        if p.is_file() {
            return Ok(Some(p));
        }
        if !override_path.trim().is_empty() {
            bail!("{env_key} points to missing binary: {}", p.display());
        }
    }

    let bin_names: &[&str] = match (is_horizon, cfg!(windows)) {
        (true, true) => &["cargo-horizon-mod.exe", "cargo-sunrise-mod.exe"],
        (true, false) => &["cargo-horizon-mod", "cargo-sunrise-mod"],
        (false, true) => &["cargo-sunrise-mod.exe"],
        (false, false) => &["cargo-sunrise-mod"],
    };

    let tool_asset_name = format!("tool-{host_triple}.tar.xz");
    if sdk.index.assets.contains_key(&tool_asset_name) {
        let tool_dir = data_root
            .join("native")
            .join("s")
            .join(sanitize_path_segment(engine.as_str()))
            .join(format!("{}-{host_triple}-tool", sdk.index.build.commit));
        fetch_and_unpack_sdk_asset(sdk, &tool_asset_name, &tool_dir, cancel, on_progress)?;
        for name in bin_names {
            let candidate = tool_dir.join(name);
            if candidate.is_file() {
                crate::net::ensure_executable_permissions(&candidate);
                return Ok(Some(candidate));
            }
        }
        bail!(
            "Unpacked SDK tool archive {tool_asset_name} into {}, but {} was not found",
            tool_dir.display(),
            bin_names[0]
        );
    }

    // Upstream Horizon's `cargo-horizon-mod` does not implement Contract-2 `native-check`/`native-build`,
    // so only use it for Horizon when explicitly supplied via HORIZON_NATIVE_TOOL or tool-<target>.tar.xz.
    if is_horizon {
        return Ok(None);
    }

    if let Some(base_bin) = base_binary
        && let Some(parent) = base_bin.parent()
    {
        for name in bin_names {
            let sibling = parent.join(name);
            if sibling.is_file() {
                return Ok(Some(sibling));
            }
        }
    }
    for name in bin_names {
        if let Some(found) = find_program_on_path(name) {
            return Ok(Some(found));
        }
    }

    Ok(None)
}

pub fn ensure_tool_binary(
    data_root: &Path,
    engine: &EngineId,
    sdk: &CachedSdk,
    host_triple: &str,
    base_binary: Option<&Path>,
    cancel: &NativeBuildCancellation,
    on_progress: &dyn Fn(u64, u64),
) -> Result<PathBuf> {
    if let Some(found) =
        try_find_tool_binary(data_root, engine, sdk, host_triple, base_binary, cancel, on_progress)?
    {
        return Ok(found);
    }
    let tool_asset_name = format!("tool-{host_triple}.tar.xz");
    if engine.as_str() == "horizon" {
        bail!(
            "Horizon SDK release sdk-{} does not publish a prebuilt '{tool_asset_name}' archive, and HORIZON_NATIVE_TOOL is not set. Sunrise includes a built-in Horizon compiler for API, mixin/internals, and registry mods; set HORIZON_NATIVE_TOOL only if you want to override it with a custom Contract-2 build tool.",
            sdk.index.build.commit,
        )
    } else {
        bail!(
            "SDK release sdk-{} has no '{tool_asset_name}' asset for target '{host_triple}'. Set SUNRISE_NATIVE_TOOL if using a custom native build tool.",
            sdk.index.build.commit
        )
    }
}

pub fn ensure_surface_file(sdk: &CachedSdk, cancel: &NativeBuildCancellation) -> Result<PathBuf> {
    cancel.check()?;
    let listed = sdk
        .index
        .assets
        .get(SURFACE_NAME)
        .ok_or_else(|| anyhow::anyhow!("sdk.json does not list {SURFACE_NAME}"))?;
    let dest = sdk.dir.join(SURFACE_NAME);
    if dest.is_file() && sha256_file(&dest).is_ok_and(|h| h == listed.sha256) {
        return Ok(dest);
    }
    let tag = format!("sdk-{}", sdk.index.build.commit);
    let bytes = sdk
        .base
        .read_small(&tag, SURFACE_NAME, MAX_SURFACE_BYTES)?
        .ok_or_else(|| anyhow::anyhow!("Missing {SURFACE_NAME} in SDK release {tag}"))?;
    let actual_len = bytes.len() as u64;
    if actual_len != listed.size {
        bail!(
            "{SURFACE_NAME} size mismatch: expected {} bytes, got {actual_len}",
            listed.size
        );
    }
    let actual_sha = sha256_bytes(&bytes);
    if !actual_sha.eq_ignore_ascii_case(&listed.sha256) {
        bail!(
            "{SURFACE_NAME} SHA-256 mismatch: expected {}, got {actual_sha}",
            listed.sha256
        );
    }
    write_atomic(&dest, &bytes)?;
    Ok(dest)
}

pub fn ensure_build_data_dir(sdk: &CachedSdk, cancel: &NativeBuildCancellation) -> Result<PathBuf> {
    let dest = sdk.dir.join("build-data");
    fetch_and_unpack_sdk_asset(sdk, BUILD_DATA_ARCHIVE, &dest, cancel, &|_, _| {})?;
    Ok(dest)
}

#[allow(clippy::too_many_arguments)]
pub fn ensure_sdk_slices(
    data_root: &Path,
    engine: &EngineId,
    sdk: &CachedSdk,
    route_name: &str,
    host_triple: &str,
    target: NativeTarget,
    cancel: &NativeBuildCancellation,
    on_progress: &dyn Fn(u64, u64),
) -> Result<SdkPackagePaths> {
    let sdk_route = match route_name {
        "prebuilt-api" => "api",
        "prebuilt" => "engine",
        other => bail!("Unknown native build route '{other}'"),
    };

    let side_suffix = match target {
        NativeTarget::Client => String::new(),
        NativeTarget::Server => "-server".to_string(),
    };
    let unit = format!("{}-{host_triple}{side_suffix}", sdk.index.build.commit);
    let unit_dir = data_root
        .join("native")
        .join("s")
        .join(sanitize_path_segment(engine.as_str()))
        .join(&unit);

    let paths = SdkPackagePaths {
        runtime: unit_dir.join("runtime"),
        api: unit_dir.join("api"),
        engine: unit_dir.join("engine"),
    };

    let slice_kinds: Vec<String> = sdk
        .index
        .inputs
        .routes
        .get(sdk_route)
        .map(|r| r.sdk.clone())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            if sdk_route == "api" {
                vec!["runtime".into(), "api".into()]
            } else {
                vec!["runtime".into(), "api".into(), "engine".into()]
            }
        });

    let mut plan: Vec<(String, PathBuf, u64)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for kind in slice_kinds {
        let asset_name = format!("{kind}-{host_triple}{side_suffix}.tar.xz");
        let dest = match kind.as_str() {
            "runtime" => paths.runtime.clone(),
            "api" => paths.api.clone(),
            "engine" => paths.engine.clone(),
            other => bail!("Unsupported SDK slice kind '{other}' in route '{sdk_route}'"),
        };
        let size = if stamp_matches(&sdk.sha256, &asset_name, &dest) {
            0
        } else {
            let asset = sdk.index.assets.get(&asset_name).ok_or_else(|| {
                anyhow::anyhow!(
                    "SDK release sdk-{} has no slice '{}' for host '{}'",
                    sdk.index.build.commit,
                    asset_name,
                    host_triple
                )
            })?;
            asset.size
        };
        total_bytes = total_bytes.saturating_add(size);
        plan.push((asset_name, dest, size));
    }

    on_progress(0, total_bytes);
    let mut done_so_far: u64 = 0;
    for (asset_name, dest, size) in plan {
        if size == 0 {
            continue;
        }
        let base_done = done_so_far;
        fetch_and_unpack_sdk_asset(sdk, &asset_name, &dest, cancel, &|chunk_done, _| {
            on_progress(base_done.saturating_add(chunk_done), total_bytes);
        })?;
        done_so_far = done_so_far.saturating_add(size);
        on_progress(done_so_far, total_bytes);
    }

    Ok(paths)
}

/// Fetches a small raw text file from the engine repo (`<owner_repo>`) at a specific commit, used
/// only if needed when resolving build metadata.
pub fn fetch_github_file_at_commit(owner_repo: &str, commit: &str, rel_path: &str) -> Result<String> {
    let url = format!("https://raw.githubusercontent.com/{owner_repo}/{commit}/{rel_path}");
    let bytes = fetch_safe_bytes(&url, 30)?;
    Ok(String::from_utf8_lossy(&bytes).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builds::BuildChannel;

    const GOOD_TAR_XZ: &[u8] = &[
        253, 55, 122, 88, 90, 0, 0, 4, 230, 214, 180, 70, 2, 0, 33, 1, 22, 0, 0, 0, 116, 47, 229,
        163, 224, 39, 255, 0, 142, 93, 0, 52, 25, 73, 238, 141, 240, 186, 200, 255, 155, 255, 242,
        12, 105, 175, 17, 235, 99, 84, 137, 29, 247, 43, 190, 204, 120, 240, 196, 110, 239, 62, 17,
        166, 16, 93, 49, 254, 26, 83, 125, 99, 136, 74, 15, 34, 80, 143, 56, 14, 141, 124, 183, 75,
        169, 142, 208, 236, 178, 221, 255, 49, 186, 182, 3, 4, 113, 89, 2, 161, 75, 186, 74, 116,
        49, 10, 154, 86, 156, 179, 163, 163, 254, 220, 168, 152, 80, 220, 182, 253, 87, 215, 47,
        174, 59, 95, 87, 133, 127, 73, 114, 92, 1, 136, 192, 195, 45, 195, 213, 71, 170, 156, 221,
        104, 90, 101, 103, 34, 113, 149, 106, 144, 187, 240, 73, 3, 13, 99, 168, 234, 161, 210,
        129, 187, 225, 22, 232, 218, 167, 253, 62, 204, 0, 0, 0, 0, 75, 255, 204, 178, 182, 170,
        66, 165, 0, 1, 170, 1, 128, 80, 0, 0, 110, 87, 87, 199, 177, 196, 103, 251, 2, 0, 0, 0, 0,
        4, 89, 90,
    ];

    const EVIL_TAR_XZ: &[u8] = &[
        253, 55, 122, 88, 90, 0, 0, 4, 230, 214, 180, 70, 2, 0, 33, 1, 22, 0, 0, 0, 116, 47, 229,
        163, 224, 39, 255, 0, 100, 93, 0, 23, 96, 184, 202, 118, 51, 174, 192, 22, 149, 51, 126,
        81, 185, 200, 77, 149, 65, 7, 212, 71, 187, 214, 242, 61, 33, 38, 132, 94, 161, 62, 53,
        123, 202, 207, 211, 16, 55, 80, 55, 183, 158, 166, 21, 71, 35, 4, 10, 69, 190, 142, 101,
        73, 217, 200, 85, 143, 170, 204, 97, 190, 166, 243, 205, 159, 129, 139, 142, 113, 134, 79,
        216, 137, 97, 184, 232, 110, 63, 99, 32, 172, 221, 114, 24, 47, 5, 225, 51, 148, 37, 150,
        9, 66, 23, 141, 115, 225, 247, 142, 0, 0, 73, 62, 203, 252, 67, 40, 107, 18, 0, 1, 128, 1,
        128, 80, 0, 0, 62, 113, 96, 97, 177, 196, 103, 251, 2, 0, 0, 0, 0, 4, 89, 90,
    ];

    #[test]
    fn parses_sunrise_and_horizon_sdk_json_and_rejects_bad_schema_or_commit() {
        let commit = "814d486a73389a36d02a4e5b1e04e43edd13a439";
        let mixins = "e59da9094f0c2fdda6c627fe9eff22dec6a906f0";
        let sample = serde_json::json!({
            "schema": 1,
            "package_format": 6,
            "build": { "commit": commit, "game": "26.3", "date": "2026-12-02" },
            "toolchain": { "rust": "1.99.1" },
            "mixins": { "rev": mixins, "patch": "abc" },
            "assets": {
                "surface.json": { "sha256": "00".repeat(32), "size": 100, "kind": "surface", "codec": "none" }
            },
            "inputs": {
                "routes": {
                    "api": { "sdk": ["runtime", "api"] },
                    "engine": { "sdk": ["runtime", "api", "engine"] }
                }
            }
        });
        let raw = serde_json::to_vec(&sample).unwrap();
        let parsed = parse_and_validate_sdk_index(&raw, Some(commit)).unwrap();
        assert_eq!(parsed.toolchain.rust, "1.99.1");
        assert!(parsed.inputs.routes.contains_key("api"));
        assert!(parse_and_validate_sdk_index(&raw, Some(&"f".repeat(40))).is_err());

        let mut bad_schema = sample.clone();
        bad_schema["schema"] = serde_json::json!(2);
        assert!(
            parse_and_validate_sdk_index(&serde_json::to_vec(&bad_schema).unwrap(), Some(commit))
                .is_err()
        );
    }

    #[test]
    fn unpacks_verified_tar_xz_writes_stamp_and_rejects_bad_hash_or_traversal() {
        let tmp = std::env::temp_dir().join(format!("sunrise-sdk-xz-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let archive = tmp.join("good.tar.xz");
        std::fs::write(&archive, GOOD_TAR_XZ).unwrap();
        let sha = sha256_bytes(GOOD_TAR_XZ);
        let size = GOOD_TAR_XZ.len() as u64;
        let dest = tmp.join("unpacked");
        let cancel = NativeBuildCancellation::new();

        unpack_tar_xz_verified_with_stamp(
            &archive,
            &sha,
            size,
            &dest,
            10 * 1024 * 1024,
            Some(("idx123", "good.tar.xz")),
            &cancel,
        )
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(dest.join("hello.txt")).unwrap(),
            "sunrise-sdk-ok\n"
        );
        assert!(dest.join("bin/run").is_file());
        assert!(stamp_matches("idx123", "good.tar.xz", &dest));
        assert!(!stamp_matches("other-idx", "good.tar.xz", &dest));

        // Bad SHA-256 must fail
        assert!(
            unpack_tar_xz_verified(&archive, &"0".repeat(64), size, &tmp.join("bad_hash"), 1024 * 1024, &cancel)
                .is_err()
        );

        // Path traversal must fail and never write outside dest
        let evil_archive = tmp.join("evil.tar.xz");
        std::fs::write(&evil_archive, EVIL_TAR_XZ).unwrap();
        let evil_sha = sha256_bytes(EVIL_TAR_XZ);
        assert!(
            unpack_tar_xz_verified(
                &evil_archive,
                &evil_sha,
                EVIL_TAR_XZ.len() as u64,
                &tmp.join("evil_dest"),
                1024 * 1024,
                &cancel
            )
            .is_err()
        );
        assert!(!tmp.join("evil.txt").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolve_build_commit_reads_local_release_metadata_next_to_binary() {
        let tmp = std::env::temp_dir().join(format!("sunrise-resolve-{}", uuid::Uuid::new_v4()));
        let bin_dir = tmp.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let commit = "814d486a73389a36d02a4e5b1e04e43edd13a439";
        let bin = bin_dir.join("sunrise-client");
        std::fs::write(&bin, b"exe").unwrap();
        std::fs::write(
            bin_dir.join("sunrise-release.json"),
            format!(r#"{{"commit": "{commit}"}}"#),
        )
        .unwrap();

        let build = GameBuild {
            id: "sunrise:dev-2026-12-02-814d486".into(),
            engine: EngineId::new("sunrise"),
            version: "dev-2026-12-02-814d486".into(),
            channel: BuildChannel::Dev,
            installed: true,
            prepared: false,
            extras_enabled: true,
            binary_path: Some(bin),
            resources_dir: None,
            download_url: None,
            sha256: None,
            commit: None,
            published_at: None,
        };

        let resolved = resolve_build_commit(&tmp, &EngineId::new("sunrise"), &build).unwrap();
        assert_eq!(resolved, commit);
        assert_eq!(
            std::fs::read_to_string(version_commit_cache_path(
                &tmp,
                &EngineId::new("sunrise"),
                &build.version
            ))
            .unwrap(),
            commit
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sdk_base_overrides_and_candidate_release_tags_are_isolated() {
        let horizon = EngineId::new("horizon");
        let sunrise = EngineId::new("sunrise");
        assert_eq!(SdkBase::override_var_for_engine(&horizon), "HORIZON_SDK_BASE");
        assert_eq!(SdkBase::override_var_for_engine(&sunrise), "SUNRISE_SDK_BASE");

        assert_eq!(
            SdkBase::from_override(None, &horizon).unwrap(),
            SdkBase::Https(HORIZON_SDK_RELEASES.trim_end_matches('/').to_string())
        );
        assert_eq!(
            SdkBase::from_override(Some("https://dl.playhorizon.dev/"), &horizon).unwrap(),
            SdkBase::Https("https://dl.playhorizon.dev".into())
        );
        assert_eq!(
            SdkBase::from_override(Some("/tmp/local-sdk"), &sunrise).unwrap(),
            SdkBase::Dir(PathBuf::from("/tmp/local-sdk"))
        );

        let tags = candidate_release_tags("nightly-2026-12-20-c666da0");
        assert_eq!(
            tags,
            vec![
                "nightly-2026-12-20-c666da0",
                "nightly-2026-12-20",
                "nightly"
            ]
        );
        assert_eq!(candidate_release_tags("nightly"), vec!["nightly"]);
    }
    #[test]
    fn fetch_sdk_index_cache_hit_restores_recorded_base() {
        let root = std::env::temp_dir().join(format!("sunrise-sdk-base-{}", uuid::Uuid::new_v4()));
        let commit = "a".repeat(40);
        let engine = EngineId::new("horizon");
        let cache_dir = root.join("native").join("sdk").join("horizon").join(&commit);
        std::fs::create_dir_all(&cache_dir).unwrap();

        let sdk_json = format!(
            r#"{{"schema":1,"package_format":6,"build":{{"commit":"{commit}","game":"26.4.1","date":"2026-12-27"}},"toolchain":{{"rust":"1.94.0"}},"mixins":{{"rev":"{commit}","patch":""}},"assets":{{}}}}"#
        );
        std::fs::write(cache_dir.join(SDK_INDEX_NAME), sdk_json.as_bytes()).unwrap();
        let mirror = SdkBase::Https(HORIZON_GITHUB_SDK_RELEASES.to_string());
        std::fs::write(
            cache_dir.join(SDK_BASE_CACHE_NAME),
            serde_json::to_vec(&mirror).unwrap(),
        )
        .unwrap();

        let cached = fetch_sdk_index(&root, &engine, &commit).unwrap();
        assert_eq!(cached.base, mirror);

        let local_dir = SdkBase::Dir(root.join("untrusted-local-sdk"));
        std::fs::write(
            cache_dir.join(SDK_BASE_CACHE_NAME),
            serde_json::to_vec(&local_dir).unwrap(),
        )
        .unwrap();
        let cached_after_dir = fetch_sdk_index(&root, &engine, &commit).unwrap();
        assert_eq!(
            cached_after_dir.base,
            SdkBase::Https(HORIZON_SDK_RELEASES.trim_end_matches('/').to_string())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

}
