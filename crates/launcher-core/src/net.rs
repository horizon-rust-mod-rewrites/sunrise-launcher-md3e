//! Live HTTPS clients for GitHub Releases, Modrinth packs, mclo.gs log sharing, and verified downloads.
//!
//! Every request and redirect target is validated against [`crate::security::verify_safe_url`].

use crate::builds::{BuildChannel, GameBuild};
use crate::engine::EngineId;
use crate::mods::{ModEntry, ModKind};
use crate::security::{sha256_bytes, sha256_file, verify_safe_url, verify_sha256, verify_sha512};
use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use url::Url;

const USER_AGENT: &str = "sunrise-launcher-md3e/0.1.0 (+https://github.com/horizon-rust-mod-rewrites/sunrise-launcher-md3e)";
const MAX_REDIRECT_HOPS: usize = 5;
const REGISTRY_CACHE_TTL: Duration = Duration::from_secs(300);

type RegistryCacheMap = HashMap<String, (Instant, Vec<ModEntry>)>;
static REGISTRY_CACHE: OnceLock<Mutex<RegistryCacheMap>> = OnceLock::new();

fn registry_cache() -> &'static Mutex<RegistryCacheMap> {
    REGISTRY_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Clone, Debug)]
pub struct DownloadedBuild {
    pub version: String,
    pub channel: BuildChannel,
    pub binary_path: PathBuf,
    pub sha256: String,
    pub download_url: String,
    pub commit: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
}

fn safe_http_agent(read_timeout_secs: u64) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(read_timeout_secs))
        .build()
}

pub(crate) fn safe_get(url: &str, accept: Option<&str>, read_timeout_secs: u64) -> Result<ureq::Response> {
    safe_get_with_auth(url, accept, None, read_timeout_secs)
}

pub(crate) fn safe_get_with_auth(
    url: &str,
    accept: Option<&str>,
    bearer_token: Option<&str>,
    read_timeout_secs: u64,
) -> Result<ureq::Response> {
    let agent = safe_http_agent(read_timeout_secs);
    let mut current = verify_safe_url(url)?;

    for hop in 0..=MAX_REDIRECT_HOPS {
        let mut req = agent.get(current.as_str()).set("User-Agent", USER_AGENT);
        if let Some(acc) = accept {
            req = req.set("Accept", acc);
        }
        if hop == 0
            && let Some(tok) = bearer_token.map(str::trim).filter(|t| !t.is_empty())
        {
            req = req.set("Authorization", &format!("Bearer {tok}"));
        }
        let resp = req.call()?;
        let status = resp.status();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location = resp
                .header("location")
                .ok_or_else(|| anyhow::anyhow!("Redirect {status} from {current} missing Location header"))?;
            let next = current
                .join(location)
                .map_err(|e| anyhow::anyhow!("Invalid redirect '{location}' from {current}: {e}"))?;
            current = verify_safe_url(next.as_str())?;
            continue;
        }
        if status >= 300 {
            bail!("Unexpected HTTP status {status} from {current}");
        }
        return Ok(resp);
    }

    bail!("Exceeded maximum safe redirect hops ({MAX_REDIRECT_HOPS}) starting from {url}");
}

pub(crate) fn fetch_safe_bytes(url: &str, read_timeout_secs: u64) -> Result<Vec<u8>> {
    fetch_safe_bytes_with_auth(url, None, None, read_timeout_secs)
}

pub(crate) fn fetch_safe_bytes_with_auth(
    url: &str,
    accept: Option<&str>,
    bearer_token: Option<&str>,
    read_timeout_secs: u64,
) -> Result<Vec<u8>> {
    use std::io::Read;
    let resp = safe_get_with_auth(url, accept, bearer_token, read_timeout_secs)?;
    let mut bytes = Vec::new();
    resp.into_reader().read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub(crate) fn download_verified_sha1(
    url: &str,
    dest: &Path,
    expected_sha1: &str,
    read_timeout_secs: u64,
) -> Result<()> {
    let want = expected_sha1.trim().to_ascii_lowercase();
    if dest.is_file()
        && crate::security::sha1_file(dest)
            .is_ok_and(|actual| actual.eq_ignore_ascii_case(&want))
    {
        return Ok(());
    }

    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let file_name = dest
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "download".into());
    let pid = std::process::id();
    let tmp = dest.with_file_name(format!(".{file_name}.part-{pid}"));

    let resp = safe_get(url, None, read_timeout_secs)?;
    let write_res = (|| -> Result<()> {
        let mut reader = resp.into_reader();
        let mut file = std::fs::File::create(&tmp)?;
        std::io::copy(&mut reader, &mut file)?;
        file.flush()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }

    let actual = match crate::security::sha1_file(&tmp) {
        Ok(h) => h,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    };
    if !actual.eq_ignore_ascii_case(&want) {
        let _ = std::fs::remove_file(&tmp);
        bail!(
            "SHA-1 mismatch for downloaded {}: expected {want}, got {actual}",
            dest.display()
        );
    }

    #[cfg(windows)]
    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    if let Err(e) = std::fs::rename(&tmp, dest) {
        #[cfg(windows)]
        {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                std::thread::sleep(Duration::from_millis(25));
                let _ = std::fs::remove_file(dest);
                if std::fs::rename(&tmp, dest).is_ok() {
                    return Ok(());
                }
            }
        }
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }

    Ok(())
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    prerelease: bool,
    draft: bool,
    published_at: Option<DateTime<Utc>>,
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
}

fn is_non_game_release_tag(tag: &str) -> bool {
    tag.starts_with("launcher@")
        || tag.starts_with("sdk-")
        || tag == "mod-tool"
        || tag.starts_with("mod-tool-")
        || tag.starts_with("verifier@")
        || tag.starts_with("mixins-tool")
}

fn is_excluded_asset_name(lower: &str) -> bool {
    const EXCLUDED_SUBSTRINGS: &[&str] = &[
        "server",
        "launcher",
        "source",
        "mixins",
        "verify",
        "verifier",
        "tool",
        "sdk",
        "api-",
        "runtime-",
        "engine-",
        "sha256",
    ];
    EXCLUDED_SUBSTRINGS.iter().any(|s| lower.contains(s))
}

fn select_platform_asset(assets: &[GhAsset]) -> Option<&GhAsset> {
    let candidates: &[&str] = if cfg!(target_os = "windows") {
        if cfg!(target_arch = "aarch64") {
            &["windows-arm64.zip", "windows-x64.zip", "windows-x86_64.zip", "win64.zip"]
        } else {
            &["windows-x64.zip", "windows-x86_64.zip", "win64.zip"]
        }
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            &["macos-arm64.zip", "darwin-arm64.zip", "macos-x64.zip", "macos-x86_64.zip"]
        } else {
            &["macos-x64.zip", "macos-x86_64.zip", "darwin-x64.zip", "macos-arm64.zip"]
        }
    } else if cfg!(target_arch = "aarch64") {
        &["linux-aarch64.tar.gz", "linux-arm64.tar.gz", "linux-x86_64.tar.gz"]
    } else {
        &[
            "-linux-x86_64.tar.gz",
            "linux-x86_64.tar.gz",
            "linux-musl-x86_64.tar.gz",
            "linux-x64.tar.gz",
        ]
    };

    for suffix in candidates {
        if let Some(asset) = assets.iter().find(|a| {
            let lower = a.name.to_ascii_lowercase();
            lower.ends_with(suffix) && !is_excluded_asset_name(&lower)
        }) {
            return Some(asset);
        }
    }
    None
}

/// Sanitizes a single path segment (e.g. a release tag or filename) so it cannot traverse directories.
pub fn sanitize_path_segment(raw: &str) -> String {
    let mut cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    while cleaned.contains("..") {
        cleaned = cleaned.replace("..", "_");
    }
    let trimmed = cleaned.trim_matches(['.', '_']);
    if trimmed.is_empty() {
        "item".into()
    } else {
        trimmed.into()
    }
}

/// Extracts and sanitizes the filename from a URL path, stripping query parameters and fragments.
pub fn filename_from_url(raw_url: &str) -> String {
    if let Ok(parsed) = Url::parse(raw_url)
        && let Some(mut segments) = parsed.path_segments()
        && let Some(last) = segments.next_back().filter(|s| !s.is_empty())
    {
        return sanitize_path_segment(last);
    }
    "release-asset.zip".into()
}

fn lookup_sha256_in_sums(sums_url: &str, asset_name: &str) -> Option<String> {
    let bytes = fetch_safe_bytes(sums_url, 15).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        let clean_name = name.trim_start_matches("./");
        if clean_name == asset_name
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn parse_gh_releases(
    releases: Vec<GhRelease>,
    engine: &EngineId,
    fetch_sha256sums: bool,
) -> Vec<GameBuild> {
    let mut builds = Vec::new();

    for rel in releases {
        if rel.draft || is_non_game_release_tag(&rel.tag_name) {
            continue;
        }
        let Some(asset) = select_platform_asset(&rel.assets) else {
            continue;
        };
        if verify_safe_url(&asset.browser_download_url).is_err() {
            continue;
        }

        let lower_tag = rel.tag_name.to_ascii_lowercase();
        let channel = if lower_tag.contains("nightly") {
            BuildChannel::Nightly
        } else if rel.prerelease || lower_tag.starts_with("dev") || lower_tag.contains("-dev") {
            BuildChannel::Dev
        } else {
            BuildChannel::Stable
        };

        let mut sha256 = asset
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .map(str::to_string);

        if sha256.is_none()
            && fetch_sha256sums
            && let Some(sums_asset) = rel.assets.iter().find(|a| a.name == "SHA256SUMS")
            && verify_safe_url(&sums_asset.browser_download_url).is_ok()
        {
            sha256 = lookup_sha256_in_sums(&sums_asset.browser_download_url, &asset.name);
        }

        builds.push(GameBuild {
            id: format!("{}:{}", engine.as_str(), rel.tag_name),
            engine: engine.clone(),
            version: rel.tag_name,
            channel,
            installed: false,
            prepared: false,
            extras_enabled: engine.as_str() == "sunrise",
            binary_path: None,
            resources_dir: None,
            download_url: Some(asset.browser_download_url.clone()),
            sha256,
            commit: None,
            published_at: rel.published_at,
        });
    }

    builds
}

/// Fetches game releases from a GitHub repository (`owner/repo`) over verified HTTPS,
/// filtering out SDK/mod-tool/launcher tags and picking the current OS platform archive.
pub fn fetch_github_releases(owner_repo: &str, engine: &EngineId) -> Result<Vec<GameBuild>> {
    let url = format!("https://api.github.com/repos/{owner_repo}/releases?per_page=100");
    let resp = safe_get(&url, Some("application/vnd.github+json"), 30)?;
    let releases: Vec<GhRelease> = resp.into_json()?;
    Ok(parse_gh_releases(releases, engine, false))
}

/// Minimal standard Base64 decoder (RFC 4648, ignores ASCII whitespace) for Horizon signed envelopes.
fn decode_base64(input: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => bail!("Invalid base64 byte in signed Horizon envelope"),
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

#[derive(Deserialize)]
struct HorizonSignedEnvelope {
    payload: String,
}

#[derive(Deserialize)]
struct HorizonDistReleases {
    #[serde(default)]
    bases: Vec<String>,
    #[serde(default)]
    tags: Vec<HorizonDistTag>,
}

#[derive(Deserialize)]
struct HorizonDistTag {
    tag: String,
    #[serde(default)]
    files: Vec<HorizonDistFile>,
}

#[derive(Deserialize)]
struct HorizonDistFile {
    name: String,
    #[serde(default)]
    sha256: Option<String>,
}

#[derive(Deserialize)]
struct HorizonDistRegistry {
    #[serde(default)]
    bases: Vec<String>,
    index: HorizonDistIndexRef,
}

#[derive(Deserialize)]
struct HorizonDistIndexRef {
    sha256: String,
}

fn expand_horizon_dist_url(base_template: &str, tag: &str, file: &str) -> String {
    if base_template.contains("{tag}") || base_template.contains("{file}") {
        base_template
            .replace("{tag}", tag)
            .replace("{file}", file)
    } else {
        format!("{}/{}/{}", base_template.trim_end_matches('/'), tag, file)
    }
}

fn extract_tag_date(tag: &str) -> Option<DateTime<Utc>> {
    // Parse YYYY-MM-DD from tags like `nightly-2026-12-20-c666da0`
    let bytes = tag.as_bytes();
    for i in 0..bytes.len().saturating_sub(9) {
        let slice = &tag[i..i + 10];
        if let Ok(date) = chrono::NaiveDate::parse_from_str(slice, "%Y-%m-%d") {
            return date
                .and_hms_opt(0, 0, 0)
                .map(|dt| DateTime::<Utc>::from_naive_utc_and_offset(dt, Utc));
        }
    }
    None
}

fn extract_tag_short_commit(tag: &str) -> Option<String> {
    let last = tag.rsplit('-').next()?;
    if (7..=40).contains(&last.len()) && last.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(last.to_ascii_lowercase())
    } else {
        None
    }
}

fn parse_horizon_dist_releases(envelope_bytes: &[u8], engine: &EngineId) -> Result<Vec<GameBuild>> {
    let envelope: HorizonSignedEnvelope = serde_json::from_slice(envelope_bytes)?;
    let payload_bytes = decode_base64(&envelope.payload)?;
    let dist: HorizonDistReleases = serde_json::from_slice(&payload_bytes)?;
    let base = dist
        .bases
        .first()
        .map(String::as_str)
        .unwrap_or("https://dl.playhorizon.dev/{tag}/{file}");

    let sdk_commits: Vec<String> = dist
        .tags
        .iter()
        .filter_map(|t| t.tag.strip_prefix("sdk-"))
        .filter(|c| c.len() == 40 && c.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|c| c.to_ascii_lowercase())
        .collect();

    let mut builds = Vec::new();
    for entry in dist.tags {
        if is_non_game_release_tag(&entry.tag) {
            continue;
        }
        let assets: Vec<GhAsset> = entry
            .files
            .into_iter()
            .map(|f| {
                let url = expand_horizon_dist_url(base, &entry.tag, &f.name);
                let digest = f
                    .sha256
                    .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
                    .map(|h| format!("sha256:{}", h.to_ascii_lowercase()));
                GhAsset {
                    name: f.name,
                    browser_download_url: url,
                    digest,
                }
            })
            .collect();

        let Some(asset) = select_platform_asset(&assets) else {
            continue;
        };
        if verify_safe_url(&asset.browser_download_url).is_err() {
            continue;
        }

        let lower_tag = entry.tag.to_ascii_lowercase();
        let channel = if lower_tag.contains("nightly") {
            BuildChannel::Nightly
        } else if lower_tag.starts_with("dev") || lower_tag.contains("-dev") {
            BuildChannel::Dev
        } else {
            BuildChannel::Stable
        };

        let sha256 = asset
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .map(str::to_string);

        let full_commit = extract_tag_short_commit(&entry.tag).and_then(|short| {
            if short.len() == 40 {
                return Some(short);
            }
            let mut matches = sdk_commits.iter().filter(|c| c.starts_with(&short));
            let first = matches.next()?.clone();
            if matches.next().is_some() {
                None
            } else {
                Some(first)
            }
        });

        builds.push(GameBuild {
            id: format!("{}:{}", engine.as_str(), entry.tag),
            engine: engine.clone(),
            version: entry.tag.clone(),
            channel,
            installed: false,
            prepared: false,
            extras_enabled: false,
            binary_path: None,
            resources_dir: None,
            download_url: Some(asset.browser_download_url.clone()),
            sha256,
            commit: full_commit,
            published_at: extract_tag_date(&entry.tag),
        });
    }

    Ok(builds)
}

/// Fetches official Horizon Rust releases from `https://dl.playhorizon.dev/dist/releases.json`
/// (signed distribution manifest with embedded SHA-256 digests), falling back to GitHub Releases
/// at `https://github.com/horizon-rust/horizon` if the distribution endpoint is unavailable.
pub fn fetch_horizon_releases(engine: &EngineId) -> Result<Vec<GameBuild>> {
    let dist_url = "https://dl.playhorizon.dev/dist/releases.json";
    if let Ok(bytes) = fetch_safe_bytes(dist_url, 30)
        && let Ok(builds) = parse_horizon_dist_releases(&bytes, engine)
        && !builds.is_empty()
    {
        return Ok(builds);
    }
    fetch_github_releases("horizon-rust/horizon", engine)
}

/// Fetches releases for an engine from its configured repository URL (GitHub or Horizon's
/// official `dl.playhorizon.dev/dist/releases.json` distribution).
pub fn fetch_engine_releases(repo_url: &str, engine: &EngineId) -> Result<Vec<GameBuild>> {
    verify_safe_url(repo_url)?;
    let trimmed = repo_url.trim_end_matches('/');
    if trimmed == "https://github.com/horizon-rust/horizon"
        || trimmed == "https://gitlab.com/horizon-rust/horizon"
        || trimmed.starts_with("https://dl.playhorizon.dev")
    {
        return fetch_horizon_releases(engine);
    }
    if let Some(owner_repo) = trimmed.strip_prefix("https://github.com/") {
        if !owner_repo.contains('/') {
            bail!("Engine repository '{repo_url}' is an org URL without a specific repository");
        }
        return fetch_github_releases(owner_repo, engine);
    }
    bail!("Unsupported engine repository URL: {repo_url}");
}

/// Validates tar archive member paths before extracting so traversal or absolute paths are refused.
pub(crate) fn validate_tar_entries(archive_path: &Path) -> Result<()> {
    let output = std::process::Command::new("tar")
        .arg("-tzf")
        .arg(archive_path)
        .output()?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        bail!(
            "Failed to inspect archive {}: {}",
            archive_path.display(),
            err.trim()
        );
    }
    let listing = String::from_utf8_lossy(&output.stdout);
    for line in listing.lines() {
        let entry = line.trim();
        if entry.is_empty() {
            continue;
        }
        if entry.starts_with('/') || entry.starts_with('\\') {
            bail!("Refusing tar entry with absolute path: '{entry}'");
        }
        for comp in Path::new(entry).components() {
            if matches!(
                comp,
                Component::RootDir | Component::Prefix(_) | Component::ParentDir
            ) {
                bail!("Refusing unsafe tar entry path: '{entry}'");
            }
        }
    }
    Ok(())
}

/// Ensures executable permission bits are set on Unix for extracted/standalone client binaries.
pub fn ensure_executable_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)
            .map(|m| m.permissions().mode() | 0o111)
            .unwrap_or(0o755);
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

/// Extracts a downloaded `.zip` or `.tar.gz` release archive into `extract_dir` and locates
/// the engine client executable (`sunrise-client[.exe]` or `horizon-client[.exe]`).
pub fn extract_build_archive(
    archive_path: &Path,
    extract_dir: &Path,
    engine: &EngineId,
) -> Result<PathBuf> {
    let name = archive_path
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();

    let is_zip = name.ends_with(".zip");
    let is_tar_gz = name.ends_with(".tar.gz") || name.ends_with(".tgz");
    if !is_zip && !is_tar_gz {
        ensure_executable_permissions(archive_path);
        return Ok(archive_path.to_path_buf());
    }

    if is_tar_gz {
        validate_tar_entries(archive_path)?;
    }

    if extract_dir.exists() {
        std::fs::remove_dir_all(extract_dir)?;
    }
    std::fs::create_dir_all(extract_dir)?;

    if is_zip {
        let file = std::fs::File::open(archive_path)?;
        let mut archive = zip::ZipArchive::new(file)?;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            let Some(rel_path) = entry.enclosed_name() else {
                continue;
            };
            let out_path = extract_dir.join(rel_path);
            if entry.is_dir() {
                std::fs::create_dir_all(&out_path)?;
            } else {
                if let Some(parent) = out_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut out_file = std::fs::File::create(&out_path)?;
                std::io::copy(&mut entry, &mut out_file)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if let Some(mode) = entry.unix_mode() {
                        let _ = std::fs::set_permissions(&out_path, std::fs::Permissions::from_mode(mode));
                    }
                }
            }
        }
    } else {
        let status = std::process::Command::new("tar")
            .arg("-xzf")
            .arg(archive_path)
            .arg("-C")
            .arg(extract_dir)
            .status()?;
        if !status.success() {
            bail!("Failed to extract {} with tar", archive_path.display());
        }
    }

    let client = find_client_binary(extract_dir, engine).ok_or_else(|| {
        anyhow::anyhow!(
            "Extracted build into {} but could not locate client executable for engine '{}'",
            extract_dir.display(),
            engine
        )
    })?;
    ensure_executable_permissions(&client);
    if let Some(parent) = client.parent() {
        for name in [
            "horizon-prepare",
            "horizon-server",
            "horizon-ctl",
            "sunrise-prepare",
            "sunrise-server",
            "cargo-horizon-mod",
            "cargo-sunrise-mod",
        ] {
            let sibling = parent.join(name);
            if sibling.is_file() {
                ensure_executable_permissions(&sibling);
            }
        }
    }
    Ok(client)
}

fn find_client_binary(dir: &Path, engine: &EngineId) -> Option<PathBuf> {
    let expected_names: &[&str] = match (engine.as_str(), cfg!(target_os = "windows")) {
        ("horizon", true) => &["horizon-client.exe", "horizon.exe"],
        ("horizon", false) => &["horizon-client", "horizon"],
        (_, true) => &["sunrise-client.exe", "sunrise.exe"],
        (_, false) => &["sunrise-client", "sunrise"],
    };

    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_client_binary(&p, engine) {
                return Some(found);
            }
        } else if let Some(fname) = p.file_name().and_then(|s| s.to_str())
            && expected_names.iter().any(|n| fname.eq_ignore_ascii_case(n))
        {
            return Some(p);
        }
    }
    None
}

#[derive(Deserialize)]
struct ModrinthSearchResp {
    hits: Vec<ModrinthHit>,
}

#[derive(Deserialize)]
struct ModrinthHit {
    project_id: String,
    slug: String,
    title: String,
    description: String,
    author: String,
    latest_version: Option<String>,
    icon_url: Option<String>,
}

/// Searches Modrinth over HTTPS strictly for resource packs, shader packs, or data packs (no Java mods).
pub fn search_modrinth_packs(query: &str, kind: ModKind, engine: &EngineId) -> Result<Vec<ModEntry>> {
    let project_type = match kind {
        ModKind::ResourcePack => "resourcepack",
        ModKind::ShaderPack => "shader",
        ModKind::DataPack => "datapack",
        _ => return Ok(Vec::new()),
    };

    let facets = format!(r#"[["project_type:{project_type}"]]"#);
    let mut parsed = verify_safe_url("https://api.modrinth.com/v2/search")?;
    parsed
        .query_pairs_mut()
        .append_pair("query", query)
        .append_pair("facets", &facets)
        .append_pair("limit", "48");

    let resp = safe_get(parsed.as_str(), None, 30)?;
    let data: ModrinthSearchResp = resp.into_json()?;

    Ok(data
        .hits
        .into_iter()
        .map(|h| {
            let page_url = format!("https://modrinth.com/{project_type}/{}", h.slug);
            let icon_url = h
                .icon_url
                .filter(|u| !u.trim().is_empty() && verify_safe_url(u).is_ok());
            ModEntry {
                id: h.project_id,
                name: h.title,
                summary: h.description,
                version: h.latest_version.unwrap_or_else(|| "latest".into()),
                author: h.author,
                kind,
                source: "Modrinth".into(),
                compatible_engines: vec![engine.clone()],
                enabled: false,
                installed_path: None,
                download_url: Some(page_url),
                icon_url,
                sha256: None,
                sha512: None,
                update_available: None,
                native_pin: None,
                uses_mixins: false,
                compatible_builds: Vec::new(),
            }
        })
        .collect())
}

#[derive(Deserialize)]
struct ModrinthVersion {
    version_number: String,
    files: Vec<ModrinthVersionFile>,
}

#[derive(Deserialize)]
struct ModrinthVersionFile {
    url: String,
    filename: String,
    primary: bool,
    hashes: ModrinthHashes,
}

#[derive(Deserialize)]
struct ModrinthHashes {
    sha256: Option<String>,
    sha512: Option<String>,
}

/// Resolves the direct downloadable file URL and SHA-256/SHA-512 hashes for a Modrinth project.
#[allow(clippy::type_complexity)]
pub fn resolve_modrinth_download(project_id: &str) -> Result<(String, String, Option<String>, Option<String>, String)> {
    let clean_id = sanitize_path_segment(project_id);
    let url = format!("https://api.modrinth.com/v2/project/{clean_id}/version");
    let resp = safe_get(&url, None, 30)?;
    let versions: Vec<ModrinthVersion> = resp.into_json()?;
    let ver = versions
        .into_iter()
        .find(|v| !v.files.is_empty())
        .ok_or_else(|| anyhow::anyhow!("No downloadable files found on Modrinth for '{project_id}'"))?;
    let file = ver
        .files
        .iter()
        .find(|f| f.primary)
        .or_else(|| ver.files.first())
        .ok_or_else(|| anyhow::anyhow!("No files in Modrinth version '{}'", ver.version_number))?;
    Ok((
        file.url.clone(),
        sanitize_path_segment(&file.filename),
        file.hashes.sha256.clone(),
        file.hashes.sha512.clone(),
        ver.version_number,
    ))
}

fn parse_mod_kind(kind_str: &str) -> Option<ModKind> {
    match kind_str.to_ascii_lowercase().as_str() {
        "modpack" | "mod_pack" | "mod-pack" => None,
        "native" | "native_mod" | "native-mod" => Some(ModKind::NativeMod),
        "resourcepack" | "resource_pack" | "resource-pack" => Some(ModKind::ResourcePack),
        "shader" | "shaderpack" | "shader_pack" | "shader-pack" => Some(ModKind::ShaderPack),
        "datapack" | "data_pack" | "data-pack" => Some(ModKind::DataPack),
        _ => Some(ModKind::ContentMod),
    }
}

fn get_cached_registry(key: &str, engine: &EngineId) -> Option<Vec<ModEntry>> {
    let guard = registry_cache().lock().ok()?;
    let (fetched_at, entries) = guard.get(key)?;
    if fetched_at.elapsed() >= REGISTRY_CACHE_TTL {
        return None;
    }
    let mut cloned = entries.clone();
    for entry in &mut cloned {
        entry.compatible_engines = vec![engine.clone()];
    }
    Some(cloned)
}

fn store_cached_registry(key: &str, entries: &[ModEntry]) {
    if let Ok(mut guard) = registry_cache().lock() {
        guard.insert(key.to_string(), (Instant::now(), entries.to_vec()));
    }
}

fn extract_horizon_native_pin(api: &str) -> Option<String> {
    // Horizon native mod API strings have the form `native-1/<horizon_commit>/<mixins_commit>`
    let mut parts = api.split('/');
    let prefix = parts.next()?;
    if !prefix.starts_with("native-") {
        return None;
    }
    let commit = parts.next()?;
    if commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(commit.to_ascii_lowercase())
    } else {
        None
    }
}

fn parse_horizon_mod_index(val: &serde_json::Value, engine: &EngineId) -> Vec<ModEntry> {
    let mut revoked_projects = std::collections::HashSet::new();
    let mut revoked_hashes = std::collections::HashSet::new();
    if let Some(revoked) = val.get("revoked").and_then(|v| v.as_array()) {
        for entry in revoked {
            let id = entry["id"].as_str().unwrap_or("");
            if let Some(hash) = entry["sha256"].as_str().filter(|h| !h.is_empty()) {
                revoked_hashes.insert(hash.to_ascii_lowercase());
            } else if !id.is_empty() {
                revoked_projects.insert(id.to_string());
            }
        }
    }

    let items = val
        .get("projects")
        .or_else(|| val.get("mods"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut out = Vec::new();
    for item in items {
        let id = item["id"].as_str().unwrap_or("").to_string();
        let name = item["name"].as_str().unwrap_or(&id).to_string();
        if (id.is_empty() && name.is_empty()) || revoked_projects.contains(&id) {
            continue;
        }
        let Some(kind) = parse_mod_kind(item["kind"].as_str().unwrap_or("native-mod")) else {
            continue;
        };

        // Horizon's `versions` array is ordered newest-first; pick the first non-revoked version.
        let latest_ver = item["versions"].as_array().and_then(|versions| {
            versions.iter().find(|v| {
                if v["revoked"].as_bool() == Some(true) {
                    return false;
                }
                let hash = v["file"]["sha256"]
                    .as_str()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                hash.is_empty() || !revoked_hashes.contains(&hash)
            })
        });

        let download_url = latest_ver
            .and_then(|v| v["file"]["url"].as_str())
            .or_else(|| item["download_url"].as_str())
            .or_else(|| item["url"].as_str())
            .filter(|u| verify_safe_url(u).is_ok())
            .map(str::to_string);
        if download_url.is_none() {
            continue;
        }

        let sha256 = latest_ver
            .and_then(|v| v["file"]["sha256"].as_str())
            .or_else(|| item["sha256"].as_str())
            .map(|s| s.to_ascii_lowercase());

        let version = latest_ver
            .and_then(|v| v["version"].as_str())
            .or_else(|| item["version"].as_str())
            .unwrap_or("latest")
            .to_string();

        let icon_url = item["icon"]
            .as_str()
            .or_else(|| item["icon_url"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                if s.starts_with("https://") {
                    s.to_string()
                } else {
                    format!(
                        "https://horizon-rust.github.io/horizon-mods/{}",
                        s.trim_start_matches('/')
                    )
                }
            })
            .filter(|u| verify_safe_url(u).is_ok());

        let author = item["authors"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|v| v.as_str())
            .or_else(|| item["author"].as_str())
            .unwrap_or("horizon-community")
            .to_string();

        let native_pin = latest_ver
            .and_then(|v| v["api"].as_str())
            .and_then(extract_horizon_native_pin);

        let uses_mixins = item["uses_mixins"].as_bool().unwrap_or(false)
            || latest_ver
                .and_then(|v| v["capabilities"].as_array())
                .is_some_and(|caps| {
                    caps.iter().any(|c| {
                        c.as_str()
                            .is_some_and(|s| s.to_ascii_lowercase().contains("mixin"))
                    })
                });

        out.push(ModEntry {
            id: if id.is_empty() {
                sanitize_path_segment(&name)
            } else {
                id
            },
            name,
            summary: item["summary"]
                .as_str()
                .or_else(|| item["description"].as_str())
                .unwrap_or("Horizon mod registry entry")
                .to_string(),
            version,
            author,
            kind,
            source: "Horizon Registry".into(),
            compatible_engines: vec![engine.clone()],
            enabled: false,
            installed_path: None,
            download_url,
            icon_url,
            sha256,
            sha512: item["sha512"].as_str().map(str::to_string),
            update_available: None,
            native_pin,
            uses_mixins,
            compatible_builds: Vec::new(),
        });
    }
    out
}

/// Fetches the live Horizon Mod Registry via `https://dl.playhorizon.dev/dist/registry.json`
/// -> content-addressed `objects/<sha256>` index with SHA-256 verification (cached for 5 minutes).
pub fn fetch_horizon_mod_registry(engine: &EngineId) -> Result<Vec<ModEntry>> {
    if let Some(cached) = get_cached_registry("horizon", engine) {
        return Ok(cached);
    }
    let pointer_url = "https://dl.playhorizon.dev/dist/registry.json";
    let pointer_bytes = fetch_safe_bytes(pointer_url, 20)?;
    let envelope: HorizonSignedEnvelope = serde_json::from_slice(&pointer_bytes)?;
    let payload_bytes = decode_base64(&envelope.payload)?;
    let pointer: HorizonDistRegistry = serde_json::from_slice(&payload_bytes)?;

    let expected_sha = pointer.index.sha256.trim().to_ascii_lowercase();
    if expected_sha.len() != 64 || !expected_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("Horizon registry pointer returned invalid index SHA-256");
    }

    let base = pointer
        .bases
        .first()
        .map(String::as_str)
        .unwrap_or("https://dl.playhorizon.dev/mods/{tag}/{file}");
    let index_url = expand_horizon_dist_url(base, "objects", &expected_sha);
    let index_bytes = fetch_safe_bytes(&index_url, 45)?;
    let actual_sha = sha256_bytes(&index_bytes);
    if actual_sha != expected_sha {
        bail!(
            "Horizon mod registry SHA-256 mismatch: expected {expected_sha}, got {actual_sha}"
        );
    }

    let val: serde_json::Value = serde_json::from_slice(&index_bytes)?;
    let out = parse_horizon_mod_index(&val, engine);
    store_cached_registry("horizon", &out);
    Ok(out)
}

/// Fetches the live Sunrise Mod Registry from `https://sunrise-org.github.io/sunrise-mods/v2/index.signed`
/// (or Horizon's registry when `engine` is `"horizon"`), cached in memory for 5 minutes.
pub fn fetch_sunrise_mod_registry(engine: &EngineId) -> Result<Vec<ModEntry>> {
    if engine.as_str() == "horizon" {
        return fetch_horizon_mod_registry(engine);
    }
    if let Some(cached) = get_cached_registry("sunrise", engine) {
        return Ok(cached);
    }
    let url = "https://sunrise-org.github.io/sunrise-mods/v2/index.signed";
    let raw_bytes = fetch_safe_bytes(url, 20)?;
    let raw_text = String::from_utf8_lossy(&raw_bytes);
    let json_start = raw_text
        .find('{')
        .ok_or_else(|| anyhow::anyhow!("Sunrise registry response did not contain JSON"))?;
    let val: serde_json::Value = serde_json::from_str(&raw_text[json_start..])?;
    let items = val
        .get("projects")
        .or_else(|| val.get("mods"))
        .or_else(|| val.get("entries"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut out = Vec::new();
    for item in items {
        let id = item["slug"]
            .as_str()
            .or_else(|| item["id"].as_str())
            .unwrap_or("")
            .to_string();
        let name = item["name"]
            .as_str()
            .or_else(|| item["title"].as_str())
            .unwrap_or(&id)
            .to_string();
        if id.is_empty() && name.is_empty() {
            continue;
        }
        let Some(kind) = parse_mod_kind(
            item["kind"]
                .as_str()
                .or_else(|| item["type"].as_str())
                .unwrap_or("native-mod"),
        ) else {
            continue;
        };
        let latest_release = item["releases"]
            .as_array()
            .and_then(|arr| arr.last());
        let download_url = latest_release
            .and_then(|r| r["file"]["url"].as_str())
            .or_else(|| item["download_url"].as_str())
            .or_else(|| item["url"].as_str())
            .filter(|u| verify_safe_url(u).is_ok())
            .map(str::to_string);
        let icon_url = item["icon"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                if s.starts_with("https://") {
                    s.to_string()
                } else {
                    format!(
                        "https://sunrise-org.github.io/sunrise-mods/v2/{}",
                        s.trim_start_matches('/')
                    )
                }
            })
            .filter(|u| verify_safe_url(u).is_ok());
        let version = latest_release
            .and_then(|r| r["version"].as_str())
            .or_else(|| item["version"].as_str())
            .unwrap_or("latest")
            .to_string();
        let sha256 = latest_release
            .and_then(|r| r["file"]["sha256"].as_str())
            .or_else(|| item["sha256"].as_str())
            .map(str::to_string);
        let author = item["authors"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|v| v.as_str())
            .or_else(|| item["author"].as_str())
            .unwrap_or("sunrise-community")
            .to_string();

        let native_pin = latest_release
            .and_then(|r| r["sunrise"].as_str())
            .map(str::to_string);
        let compatible_builds = latest_release
            .and_then(|r| r["fits"].as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let uses_mixins = item["uses_mixins"].as_bool().unwrap_or(false);

        out.push(ModEntry {
            id: if id.is_empty() { sanitize_path_segment(&name) } else { id },
            name,
            summary: item["summary"]
                .as_str()
                .or_else(|| item["description"].as_str())
                .unwrap_or("Sunrise mod registry entry")
                .to_string(),
            version,
            author,
            kind,
            source: "Sunrise Registry".into(),
            compatible_engines: vec![engine.clone()],
            enabled: false,
            installed_path: None,
            download_url,
            icon_url,
            sha256,
            sha512: item["sha512"].as_str().map(str::to_string),
            update_available: None,
            native_pin,
            uses_mixins,
            compatible_builds,
        });
    }
    store_cached_registry("sunrise", &out);
    Ok(out)
}

/// Dispatches to the live mod registry for the given engine (`horizon` or `sunrise`).
pub fn fetch_engine_mod_registry(engine: &EngineId) -> Result<Vec<ModEntry>> {
    if engine.as_str() == "horizon" {
        fetch_horizon_mod_registry(engine)
    } else {
        fetch_sunrise_mod_registry(engine)
    }
}

/// Clears the cached registry entry for `engine` and fetches fresh live data.
pub fn fetch_engine_mod_registry_fresh(engine: &EngineId) -> Result<Vec<ModEntry>> {
    let key = if engine.as_str() == "horizon" {
        "horizon"
    } else {
        "sunrise"
    };
    if let Ok(mut guard) = registry_cache().lock() {
        guard.remove(key);
    }
    fetch_engine_mod_registry(engine)
}

pub(crate) fn is_valid_image_bytes(bytes: &[u8]) -> bool {
    const MAX_ICON_BYTES: usize = 4 * 1024 * 1024;
    if bytes.is_empty() || bytes.len() > MAX_ICON_BYTES {
        return false;
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(b"\xFF\xD8\xFF")
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
        || bytes.starts_with(b"\x00\x00\x01\x00")
        || bytes.starts_with(b"BM")
    {
        return true;
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return true;
    }
    if let Ok(text) = std::str::from_utf8(&bytes[..bytes.len().min(512)]) {
        let trimmed = text.trim_start();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("<svg") || (lower.starts_with("<?xml") && lower.contains("<svg")) {
            return true;
        }
    }
    false
}

fn icon_cache_extension(url: &Url) -> &'static str {
    let lower = url.path().to_ascii_lowercase();
    if lower.ends_with(".webp") {
        "webp"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "jpg"
    } else if lower.ends_with(".gif") {
        "gif"
    } else if lower.ends_with(".ico") {
        "ico"
    } else if lower.ends_with(".svg") {
        "svg"
    } else if lower.ends_with(".bmp") {
        "bmp"
    } else {
        "png"
    }
}

/// Fetches a verified mod/pack favicon over HTTPS and caches it under `<data_root>/cache/mod-icons/`.
pub fn fetch_cached_mod_icon(icon_url: &str, data_root: &Path) -> Result<PathBuf> {
    let safe = verify_safe_url(icon_url)?;
    let key = sha256_bytes(safe.as_str().as_bytes());
    let ext = icon_cache_extension(&safe);
    let cache_dir = data_root.join("cache").join("mod-icons");
    let dest = cache_dir.join(format!("{key}.{ext}"));

    if dest.is_file() && dest.metadata().map(|m| m.len() > 0).unwrap_or(false) {
        return Ok(dest);
    }

    let bytes = fetch_safe_bytes(safe.as_str(), 15)?;
    if !is_valid_image_bytes(&bytes) {
        bail!("Downloaded content from {} is not a valid image", safe);
    }

    std::fs::create_dir_all(&cache_dir)?;
    let pid = std::process::id();
    let part = cache_dir.join(format!(".{key}.{ext}.part-{pid}"));
    std::fs::write(&part, &bytes)?;
    if std::fs::rename(&part, &dest).is_err() {
        if dest.is_file() && dest.metadata().map(|m| m.len() > 0).unwrap_or(false) {
            let _ = std::fs::remove_file(&part);
            return Ok(dest);
        }
        let _ = std::fs::remove_file(&dest);
        if let Err(err) = std::fs::rename(&part, &dest) {
            let _ = std::fs::remove_file(&part);
            if dest.is_file() {
                return Ok(dest);
            }
            return Err(err.into());
        }
    }
    Ok(dest)
}

/// Downloads and installs a [`ModEntry`] into `<instance_game_dir>/<kind_folder>/`,
/// verifying SHA-256 / SHA-512 checksums when available.
pub fn install_mod_entry(
    entry: &ModEntry,
    instance_game_dir: &Path,
    engine: &EngineId,
) -> Result<ModEntry> {
    if !entry.compatible_engines.is_empty() && !entry.compatible_engines.contains(engine) {
        let supported: Vec<&str> = entry
            .compatible_engines
            .iter()
            .map(EngineId::as_str)
            .collect();
        bail!(
            "Mod/pack '{}' targets [{}], which is incompatible with engine '{}'",
            entry.name,
            supported.join(", "),
            engine
        );
    }
    let dest_dir = instance_game_dir.join(entry.kind.folder_name(engine));
    std::fs::create_dir_all(&dest_dir)?;

    let (dl_url, filename, exp256, exp512, resolved_ver) = if entry.source == "Modrinth"
        && entry
            .download_url
            .as_deref()
            .is_some_and(|u| u.starts_with("https://modrinth.com/"))
    {
        resolve_modrinth_download(&entry.id)?
    } else {
        let url = entry.download_url.as_deref().ok_or_else(|| {
            anyhow::anyhow!("Mod '{}' has no downloadable URL", entry.name)
        })?;
        let fname = filename_from_url(url);
        if !fname.contains('.') {
            bail!(
                "Entry '{}' points to a project page ({url}) rather than a direct mod archive",
                entry.name
            );
        }
        (
            url.to_string(),
            fname,
            entry.sha256.clone(),
            entry.sha512.clone(),
            entry.version.clone(),
        )
    };

    let dest_path = dest_dir.join(&filename);
    let sha256 = download_verified_file(
        &dl_url,
        &dest_path,
        exp256.as_deref(),
        exp512.as_deref(),
    )?;

    let mut final_path = dest_path;
    let mut final_kind = entry.kind;
    let mut installed = entry.clone();
    installed.version = resolved_ver;

    if matches!(entry.kind, ModKind::NativeMod | ModKind::ContentMod)
        && let Some(meta) = crate::native_mods::package::inspect_mod_metadata(&final_path)
    {
        if meta.is_native && final_kind == ModKind::ContentMod {
            let native_dir = instance_game_dir.join(ModKind::NativeMod.folder_name(engine));
            std::fs::create_dir_all(&native_dir)?;
            let target_path = native_dir.join(&filename);
            if target_path != final_path {
                if std::fs::rename(&final_path, &target_path).is_err() {
                    std::fs::copy(&final_path, &target_path)?;
                    let _ = std::fs::remove_file(&final_path);
                }
                final_path = target_path;
            }
            final_kind = ModKind::NativeMod;
        }
        installed.id = meta.id.clone();
        if !meta.name.is_empty() {
            installed.name = meta.name;
        }
        if !meta.version.is_empty() {
            installed.version = meta.version;
        }
        installed.native_pin = meta.native_pin;
        installed.uses_mixins = meta.uses_mixins;
        crate::mods::set_mod_enabled_in_list(instance_game_dir, engine, &meta.id, true)?;
    }

    installed.kind = final_kind;
    installed.enabled = true;
    installed.installed_path = Some(final_path);
    installed.sha256 = Some(sha256);
    installed.sha512 = exp512;
    Ok(installed)
}

/// Validates and imports a local `.smod`/`.hmod` archive or unpacked native mod project folder
/// into `<instance_game_dir>/<native_mods_dir>/`, enabling it in `sunrise-mods.txt`/`horizon-mods.txt`.
pub fn import_local_native_mod(
    source_path: &Path,
    instance_game_dir: &Path,
    engine: &EngineId,
) -> Result<ModEntry> {
    let bundle = crate::native_mods::package::read_bundle(source_path)?;
    let dest_dir = instance_game_dir.join(ModKind::NativeMod.folder_name(engine));
    std::fs::create_dir_all(&dest_dir)?;

    let (dest_path, sha256) = if source_path.is_file() {
        let raw_name = source_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("mod.smod");
        let clean_name = crate::mods::strip_disabled_suffix(raw_name);
        let default_ext = if engine.as_str() == "horizon" {
            "hmod"
        } else {
            "smod"
        };
        let target_name = if let Some((stem, ext)) = clean_name.rsplit_once('.')
            && (ext.eq_ignore_ascii_case("smod") || ext.eq_ignore_ascii_case("hmod"))
        {
            let ext_lower = ext.to_ascii_lowercase();
            let candidate = sanitize_path_segment(&format!("{stem}.{ext_lower}"));
            if candidate.ends_with(&format!(".{ext_lower}")) {
                candidate
            } else {
                format!("{}.{default_ext}", sanitize_path_segment(&bundle.manifest.id))
            }
        } else {
            format!("{}.{default_ext}", sanitize_path_segment(&bundle.manifest.id))
        };
        let dst = dest_dir.join(target_name);
        let mod_id = bundle.manifest.id.clone();
        let digest = crate::mods::copy_file_safely_with_hash_and_commit(source_path, &dst, || {
            crate::mods::set_mod_enabled_in_list(instance_game_dir, engine, &mod_id, true)
        })?;
        (dst, Some(digest))
    } else {
        let dst = dest_dir.join(sanitize_path_segment(&bundle.manifest.id));
        let mod_id = bundle.manifest.id.clone();
        crate::mods::copy_dir_safely_filtered_with_commit(source_path, &dst, true, || {
            crate::mods::set_mod_enabled_in_list(instance_game_dir, engine, &mod_id, true)
        })?;
        (dst, Some(bundle.content_digest.clone()))
    };

    let author = if bundle.manifest.authors.is_empty() {
        "Local".to_string()
    } else {
        bundle.manifest.authors.join(", ")
    };
    let summary = if bundle.manifest.description.trim().is_empty() {
        "Imported local native Rust mod".to_string()
    } else {
        bundle.manifest.description.clone()
    };

    Ok(ModEntry {
        id: bundle.manifest.id,
        name: bundle.manifest.name,
        summary,
        version: bundle.manifest.version,
        author,
        kind: ModKind::NativeMod,
        source: "Local Import".into(),
        compatible_engines: vec![engine.clone()],
        enabled: true,
        installed_path: Some(dest_path),
        download_url: None,
        icon_url: None,
        sha256,
        sha512: None,
        update_available: None,
        native_pin: Some(bundle.manifest.native.engine_commit),
        uses_mixins: bundle.manifest.native.has_mixins
            || bundle.manifest.native.has_modules
            || bundle.manifest.native.has_bridges
            || bundle.manifest.native.has_loops,
        compatible_builds: Vec::new(),
    })
}

/// Downloads a file from a verified safe HTTPS URL into a temporary `.part` file, validates
/// every redirect hop and its SHA-256 and/or SHA-512 hashsum, and atomically moves it to `dest`.
/// If any check fails, the partial download is immediately deleted.
pub fn download_verified_file(
    url: &str,
    dest: &Path,
    expected_sha256: Option<&str>,
    expected_sha512: Option<&str>,
) -> Result<String> {
    download_verified_file_with_auth(url, dest, expected_sha256, expected_sha512, None, None)
}

pub fn download_verified_file_with_auth(
    url: &str,
    dest: &Path,
    expected_sha256: Option<&str>,
    expected_sha512: Option<&str>,
    accept: Option<&str>,
    bearer_token: Option<&str>,
) -> Result<String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let part_name = format!(
        "{}.part",
        dest.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("download")
    );
    let part_path = dest.with_file_name(part_name);

    let resp = safe_get_with_auth(url, accept, bearer_token, 120)?;
    let mut reader = resp.into_reader();
    let mut file = std::fs::File::create(&part_path)?;
    if let Err(err) = std::io::copy(&mut reader, &mut file).and_then(|_| file.flush()) {
        drop(file);
        let _ = std::fs::remove_file(&part_path);
        return Err(err.into());
    }
    drop(file);

    if let Some(exp256) = expected_sha256
        && let Err(err) = verify_sha256(&part_path, exp256)
    {
        let _ = std::fs::remove_file(&part_path);
        return Err(err);
    }
    if let Some(exp512) = expected_sha512
        && let Err(err) = verify_sha512(&part_path, exp512)
    {
        let _ = std::fs::remove_file(&part_path);
        return Err(err);
    }

    let digest = sha256_file(&part_path)?;
    if std::fs::rename(&part_path, dest).is_err() {
        if dest.exists() {
            let _ = std::fs::remove_file(dest);
        }
        std::fs::rename(&part_path, dest)?;
    }
    Ok(digest)
}

#[derive(Deserialize)]
struct MclogsResponse {
    success: bool,
    url: Option<String>,
    error: Option<String>,
}

/// Uploads a scrubbed log string to `https://api.mclo.gs/1/log` and verifies the returned URL.
pub fn upload_scrubbed_log_to_mclogs(scrubbed_content: &str) -> Result<String> {
    if scrubbed_content.trim().is_empty() {
        bail!("Cannot upload an empty console log");
    }
    let endpoint = "https://api.mclo.gs/1/log";
    verify_safe_url(endpoint)?;

    let agent = safe_http_agent(30);
    let resp = agent
        .post(endpoint)
        .set("User-Agent", USER_AGENT)
        .send_form(&[("content", scrubbed_content)])?;

    if resp.status() >= 300 {
        bail!("Unexpected redirect/status {} from mclo.gs", resp.status());
    }

    let body: MclogsResponse = resp.into_json()?;
    if !body.success {
        bail!(
            "mclo.gs upload failed: {}",
            body.error.unwrap_or_else(|| "unknown error".into())
        );
    }
    let url = body
        .url
        .ok_or_else(|| anyhow::anyhow!("mclo.gs returned no URL"))?;
    verify_safe_url(&url)?;
    Ok(url)
}

/// Looks up the SHA-256 digest of a GitHub release asset from the sibling `SHA256SUMS` file
/// when the release metadata omitted an inline `digest`.
pub fn resolve_github_release_sha256(download_url: &str) -> Option<String> {
    let (prefix, rest) = download_url.split_once("/releases/download/")?;
    let tag = rest.split('/').next().filter(|t| !t.is_empty())?;
    let sums_url = format!("{prefix}/releases/download/{tag}/SHA256SUMS");
    verify_safe_url(&sums_url).ok()?;
    let asset_name = filename_from_url(download_url);
    lookup_sha256_in_sums(&sums_url, &asset_name)
}

/// Standalone, thread-safe helper for background workers: fetches releases for an engine,
/// selects the pinned version (if requested and available) or the preferred channel's latest build,
/// downloads the matching OS archive over verified HTTPS, validates its SHA-256 digest,
/// extracts it, and returns [`DownloadedBuild`].
pub fn download_engine_build(
    repo_url: &str,
    engine: &EngineId,
    preferred_channel: BuildChannel,
    pinned_version: Option<&str>,
    data_root: &Path,
) -> Result<DownloadedBuild> {
    let releases = fetch_engine_releases(repo_url, engine)?;
    let candidate = pinned_version
        .and_then(|pin| {
            releases
                .iter()
                .find(|b| b.version == pin && b.download_url.is_some())
        })
        .or_else(|| {
            releases
                .iter()
                .find(|b| b.channel == preferred_channel && b.download_url.is_some())
        })
        .or_else(|| releases.iter().find(|b| b.download_url.is_some()))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "No downloadable release archive found in {repo_url} for this OS"
            )
        })?;

    let url = candidate
        .download_url
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("Release '{}' has no download URL", candidate.version))?;
    let safe_version = sanitize_path_segment(&candidate.version);
    let filename = filename_from_url(url);

    let build_dir = data_root
        .join("builds")
        .join(engine.as_str())
        .join(&safe_version);
    let archive_path = build_dir.join(filename);

    let expected_sha = candidate
        .sha256
        .clone()
        .or_else(|| resolve_github_release_sha256(url));
    let sha256 = download_verified_file(url, &archive_path, expected_sha.as_deref(), None)?;
    let bin_path = extract_build_archive(&archive_path, &build_dir.join("extracted"), engine)?;
    Ok(DownloadedBuild {
        version: candidate.version.clone(),
        channel: candidate.channel,
        binary_path: bin_path,
        sha256,
        download_url: url.to_string(),
        commit: candidate.commit.clone(),
        published_at: candidate.published_at,
    })
}

/// Standalone, thread-safe helper for background workers: fetches releases for an engine,
/// downloads the matching OS archive over verified HTTPS, validates its SHA-256 digest,
/// extracts it, and returns [`DownloadedBuild`].
pub fn download_latest_engine_build(
    repo_url: &str,
    engine: &EngineId,
    preferred_channel: BuildChannel,
    data_root: &Path,
) -> Result<DownloadedBuild> {
    download_engine_build(repo_url, engine, preferred_channel, None, data_root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_non_game_release_tags() {
        assert!(is_non_game_release_tag("mod-tool"));
        assert!(is_non_game_release_tag("mod-tool-v2"));
        assert!(is_non_game_release_tag("sdk-814d486a73"));
        assert!(is_non_game_release_tag("launcher@1.4.1"));
        assert!(is_non_game_release_tag("verifier@1.0.0"));
        assert!(is_non_game_release_tag("mixins-tool-e59da9094f0c-c4a46bf9564e"));
        assert!(!is_non_game_release_tag("v1.4.1"));
        assert!(!is_non_game_release_tag("dev-2026-12-02-814d486"));
        assert!(!is_non_game_release_tag("nightly-2026-12-07"));
    }

    #[test]
    fn selects_correct_platform_client_asset() {
        let assets = vec![
            GhAsset {
                name: "sunrise-server-linux-x86_64.tar.gz".into(),
                browser_download_url: "https://github.com/sunrise-org/sunrise/releases/download/v1/sunrise-server-linux-x86_64.tar.gz".into(),
                digest: None,
            },
            GhAsset {
                name: "sunrise-source.tar.gz".into(),
                browser_download_url: "https://github.com/sunrise-org/sunrise/releases/download/v1/sunrise-source.tar.gz".into(),
                digest: None,
            },
            GhAsset {
                name: "horizon-mixins-x86_64-unknown-linux-gnu.tar.gz".into(),
                browser_download_url: "https://github.com/sunrise-org/sunrise/releases/download/v1/horizon-mixins.tar.gz".into(),
                digest: None,
            },
            GhAsset {
                name: "sunrise-verify-linux-x86_64".into(),
                browser_download_url: "https://github.com/sunrise-org/sunrise/releases/download/v1/sunrise-verify-linux-x86_64".into(),
                digest: None,
            },
            GhAsset {
                name: "sunrise-windows-x64.zip".into(),
                browser_download_url: "https://github.com/sunrise-org/sunrise/releases/download/v1/sunrise-windows-x64.zip".into(),
                digest: None,
            },
            GhAsset {
                name: "sunrise-linux-x86_64.tar.gz".into(),
                browser_download_url: "https://github.com/sunrise-org/sunrise/releases/download/v1/sunrise-linux-x86_64.tar.gz".into(),
                digest: None,
            },
            GhAsset {
                name: "sunrise-macos-arm64.zip".into(),
                browser_download_url: "https://github.com/sunrise-org/sunrise/releases/download/v1/sunrise-macos-arm64.zip".into(),
                digest: None,
            },
        ];

        let picked = select_platform_asset(&assets).expect("should select platform asset");
        assert!(!picked.name.contains("server"));
        assert!(!picked.name.contains("source"));
        assert!(!picked.name.contains("mixins"));
        assert!(!picked.name.contains("verify"));
        if cfg!(target_os = "windows") {
            assert_eq!(picked.name, "sunrise-windows-x64.zip");
        } else if cfg!(target_os = "macos") {
            assert_eq!(picked.name, "sunrise-macos-arm64.zip");
        } else {
            assert_eq!(picked.name, "sunrise-linux-x86_64.tar.gz");
        }
    }

    #[test]
    fn sanitizes_filename_from_url_and_strips_query() {
        assert_eq!(
            filename_from_url("https://github.com/sunrise-org/sunrise/releases/download/nightly/sunrise-linux-x86_64.tar.gz?sig=abc&foo=bar"),
            "sunrise-linux-x86_64.tar.gz"
        );
        let sanitized = sanitize_path_segment("../../evil/tag");
        assert_eq!(sanitized, "evil_tag");
        assert!(!sanitized.contains(".."));
        assert_eq!(sanitize_path_segment("..."), "item");
    }

    #[test]
    fn extracts_zip_archive_and_finds_client_binary() {
        let dir = std::env::temp_dir().join(format!("sunrise-zip-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("sunrise-test.zip");

        let bin_name = if cfg!(target_os = "windows") {
            "bin/sunrise-client.exe"
        } else {
            "bin/sunrise-client"
        };

        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file(bin_name, opts).unwrap();
            zw.write_all(b"fake-binary-bytes").unwrap();
            // Include a path-traversal entry to verify enclosed_name() safely skips it
            zw.start_file("../../escape.txt", opts).unwrap();
            zw.write_all(b"should-be-skipped").unwrap();
            zw.finish().unwrap();
        }

        let extract_dir = dir.join("extracted");
        let found = extract_build_archive(&zip_path, &extract_dir, &EngineId::new("sunrise")).unwrap();
        assert!(found.exists());
        assert!(!dir.join("escape.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validates_image_magic_bytes_and_extensions() {
        assert!(is_valid_image_bytes(b"\x89PNG\r\n\x1a\nfake-png-body"));
        assert!(is_valid_image_bytes(b"RIFF\x00\x00\x00\x00WEBPvp8 "));
        assert!(is_valid_image_bytes(b"\xFF\xD8\xFF\xE0jpeg"));
        assert!(is_valid_image_bytes(b"  <svg viewBox='0 0 16 16'></svg>"));
        assert!(is_valid_image_bytes(b"<?xml version='1.0'?><svg></svg>"));
        assert!(!is_valid_image_bytes(b"<!DOCTYPE html><html>404</html>"));
        assert!(!is_valid_image_bytes(b""));

        let webp_url = Url::parse("https://cdn.modrinth.com/data/test/icon_96.webp").unwrap();
        assert_eq!(icon_cache_extension(&webp_url), "webp");
        let png_url = Url::parse("https://dl.playhorizon.dev/mods/pages/icons/skins_3d.png").unwrap();
        assert_eq!(icon_cache_extension(&png_url), "png");
    }

    #[test]
    fn imports_local_native_smod_and_rejects_non_native() {
        let dir = std::env::temp_dir().join(format!("sunrise-import-nativemod-{}", uuid::Uuid::new_v4()));
        let game_dir = dir.join("instance");
        std::fs::create_dir_all(&game_dir).unwrap();

        let valid_smod = dir.join("demo_native.smod.disabled");
        {
            let file = std::fs::File::create(&valid_smod).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("sunrise-mod.toml", opts).unwrap();
            zw.write_all(
                b"id = 'demo_native'\nname = 'Demo Native'\nversion = '1.2.3'\n[native]\ngame = '26.3'\nsunrise = '814d486a73389a36d02a4e5b1e04e43edd13a439'\n",
            )
            .unwrap();
            zw.start_file("Cargo.toml", opts).unwrap();
            zw.write_all(b"[package]\nname = 'demo_native'\nversion = '1.2.3'\n")
                .unwrap();
            zw.finish().unwrap();
        }

        let engine = EngineId::new("sunrise");
        let entry = import_local_native_mod(&valid_smod, &game_dir, &engine).unwrap();
        assert_eq!(entry.id, "demo_native");
        assert_eq!(entry.kind, ModKind::NativeMod);
        assert!(entry.enabled);
        let dest = entry.installed_path.unwrap();
        assert!(dest.ends_with("sunrise-native-mods/demo_native.smod"));
        assert!(dest.is_file());
        let mod_list = std::fs::read_to_string(game_dir.join("sunrise-mods.txt")).unwrap();
        assert!(mod_list.contains("mod.demo_native:true"));

        let content_only = dir.join("content_only.smod");
        {
            let file = std::fs::File::create(&content_only).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("sunrise-mod.toml", opts).unwrap();
            zw.write_all(b"id = 'content_only'\nname = 'Content'\nversion = '0.1.0'\n")
                .unwrap();
            zw.start_file("Cargo.toml", opts).unwrap();
            zw.write_all(b"[package]\nname = 'content_only'\nversion = '0.1.0'\n")
                .unwrap();
            zw.finish().unwrap();
        }
        let err = import_local_native_mod(&content_only, &game_dir, &engine).unwrap_err();
        assert!(err.to_string().contains("[native]"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn imports_local_native_normalizes_case_and_preserves_reimport_in_place() {
        let dir = std::env::temp_dir().join(format!("sunrise-import-native-case-{}", uuid::Uuid::new_v4()));
        let game_dir = dir.join("instance");
        std::fs::create_dir_all(&game_dir).unwrap();

        let upper = dir.join("UpperCase.SMOD.DISABLED");
        {
            let file = std::fs::File::create(&upper).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("sunrise-mod.toml", opts).unwrap();
            zw.write_all(
                b"id = 'upper_case'\nname = 'Upper Case'\nversion = '1.0.0'\n[native]\ngame = '26.3'\nsunrise = '814d486a73389a36d02a4e5b1e04e43edd13a439'\n",
            )
            .unwrap();
            zw.start_file("Cargo.toml", opts).unwrap();
            zw.write_all(b"[package]\nname = 'upper_case'\nversion = '1.0.0'\n")
                .unwrap();
            zw.finish().unwrap();
        }

        let engine = EngineId::new("sunrise");
        let entry = import_local_native_mod(&upper, &game_dir, &engine).unwrap();
        let dest = entry.installed_path.unwrap();
        assert!(dest.ends_with("sunrise-native-mods/UpperCase.smod"));
        let original_bytes = std::fs::read(&dest).unwrap();

        let reimported = import_local_native_mod(&dest, &game_dir, &engine).unwrap();
        assert_eq!(reimported.installed_path.unwrap(), dest);
        assert_eq!(std::fs::read(&dest).unwrap(), original_bytes);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_horizon_signed_dist_releases_envelope() {
        let full_commit = "c666da0123456789abcdef0123456789abcdef01";
        let payload = serde_json::json!({
            "format": 2,
            "role": "releases",
            "bases": ["https://dl.playhorizon.dev/{tag}/{file}"],
            "tags": [
                {
                    "tag": "launcher@0.2.112",
                    "files": [
                        { "name": "horizon-launcher-windows-x64.zip", "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }
                    ]
                },
                {
                    "tag": format!("sdk-{full_commit}"),
                    "files": [
                        { "name": "sdk.json", "sha256": "5555555555555555555555555555555555555555555555555555555555555555" }
                    ]
                },
                {
                    "tag": "nightly-2026-12-20-c666da0",
                    "minecraft": "26.3",
                    "files": [
                        { "name": "horizon-linux-x86_64.tar.gz", "sha256": "1111111111111111111111111111111111111111111111111111111111111111" },
                        { "name": "horizon-windows-x64.zip", "sha256": "2222222222222222222222222222222222222222222222222222222222222222" },
                        { "name": "horizon-macos-arm64.zip", "sha256": "3333333333333333333333333333333333333333333333333333333333333333" },
                        { "name": "horizon-server-linux-x86_64.tar.gz", "sha256": "4444444444444444444444444444444444444444444444444444444444444444" }
                    ]
                },
                {
                    "tag": "nightly-2026-12-19-deadbee",
                    "minecraft": "26.3",
                    "files": [
                        { "name": "horizon-linux-x86_64.tar.gz", "sha256": "6666666666666666666666666666666666666666666666666666666666666666" },
                        { "name": "horizon-windows-x64.zip", "sha256": "7777777777777777777777777777777777777777777777777777777777777777" },
                        { "name": "horizon-macos-arm64.zip", "sha256": "8888888888888888888888888888888888888888888888888888888888888888" }
                    ]
                }
            ]
        });
        // Base64 encode payload using a small helper
        fn b64(bytes: &[u8]) -> String {
            const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::new();
            for chunk in bytes.chunks(3) {
                let n = (u32::from(chunk[0]) << 16)
                    | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
                    | u32::from(*chunk.get(2).unwrap_or(&0));
                out.push(TABLE[((n >> 18) & 63) as usize] as char);
                out.push(TABLE[((n >> 12) & 63) as usize] as char);
                out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
                out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
            }
            out
        }
        let envelope = serde_json::json!({
            "payload": b64(&serde_json::to_vec(&payload).unwrap()),
            "signatures": []
        });
        let builds = parse_horizon_dist_releases(
            &serde_json::to_vec(&envelope).unwrap(),
            &EngineId::new("horizon"),
        )
        .unwrap();
        assert_eq!(builds.len(), 2);
        let b = &builds[0];
        assert_eq!(b.version, "nightly-2026-12-20-c666da0");
        assert_eq!(b.channel, BuildChannel::Nightly);
        assert_eq!(b.commit.as_deref(), Some(full_commit));
        assert!(b.download_url.as_deref().unwrap().starts_with("https://dl.playhorizon.dev/nightly-2026-12-20-c666da0/horizon-"));
        assert!(b.sha256.is_some());
        assert_eq!(builds[1].version, "nightly-2026-12-19-deadbee");
        assert_eq!(builds[1].commit, None);
    }

    #[test]
    fn parses_horizon_mod_index_projects_and_respects_revocations() {
        let index = serde_json::json!({
            "schema": 1,
            "projects": [
                {
                    "id": "3dskinlayers",
                    "kind": "native-mod",
                    "name": "3dskinlayers",
                    "summary": "3D skin layers",
                    "authors": ["horizon-rust", "sparticle"],
                    "icon": "https://horizon-rust.github.io/horizon-mods/icons/3dskinlayers.png?v=123",
                    "versions": [
                        {
                            "version": "1.0.1",
                            "api": "native-1/f00125f61f794aaa3d4e950d301f353b35b6ee3d/e59da9094f0c2fdda6c627fe9eff22dec6a906f0",
                            "file": {
                                "name": "3dskinlayers-1.0.1.hmod",
                                "url": "https://github.com/horizon-rust/horizon-mods/releases/download/3dskinlayers-1.0.1/3dskinlayers-1.0.1.hmod",
                                "sha256": "badbadbadbadbadbadbadbadbadbadbadbadbadbadbadbadbadbadbadbadbadb"
                            }
                        },
                        {
                            "version": "1.0.0",
                            "api": "native-1/f00125f61f794aaa3d4e950d301f353b35b6ee3d/e59da9094f0c2fdda6c627fe9eff22dec6a906f0",
                            "file": {
                                "name": "3dskinlayers-1.0.0.hmod",
                                "url": "https://github.com/horizon-rust/horizon-mods/releases/download/3dskinlayers-1.0.0/3dskinlayers-1.0.0.hmod",
                                "sha256": "d2c8566077a50b0708bf7b66f24a819f767d5ddd7877a78ef8fde82a7b825c28"
                            }
                        }
                    ]
                },
                {
                    "id": "taken_down",
                    "kind": "native-mod",
                    "name": "Taken Down",
                    "versions": []
                }
            ],
            "revoked": [
                {
                    "id": "3dskinlayers",
                    "sha256": "badbadbadbadbadbadbadbadbadbadbadbadbadbadbadbadbadbadbadbadbadb"
                },
                {
                    "id": "taken_down"
                }
            ]
        });
        let mods = parse_horizon_mod_index(&index, &EngineId::new("horizon"));
        assert_eq!(mods.len(), 1);
        let m = &mods[0];
        assert_eq!(m.id, "3dskinlayers");
        assert_eq!(m.version, "1.0.0");
        assert_eq!(
            m.native_pin.as_deref(),
            Some("f00125f61f794aaa3d4e950d301f353b35b6ee3d")
        );
        assert_eq!(
            m.icon_url.as_deref(),
            Some("https://horizon-rust.github.io/horizon-mods/icons/3dskinlayers.png?v=123")
        );
        assert_eq!(
            m.download_url.as_deref(),
            Some("https://github.com/horizon-rust/horizon-mods/releases/download/3dskinlayers-1.0.0/3dskinlayers-1.0.0.hmod")
        );
    }

    #[test]
    fn horizon_mod_index_skips_modpacks_revoked_versions_and_missing_urls() {
        let index = serde_json::json!({
            "schema": 1,
            "projects": [
                {
                    "id": "some_pack",
                    "kind": "modpack",
                    "name": "Pack",
                    "versions": [{
                        "version": "1.0.0",
                        "file": {
                            "name": "pack-1.0.0.hmod",
                            "url": "https://github.com/horizon-rust/horizon-mods/releases/download/p/pack.hmod",
                            "sha256": "1111111111111111111111111111111111111111111111111111111111111111"
                        }
                    }]
                },
                {
                    "id": "revoked_flag_mod",
                    "kind": "native-mod",
                    "name": "Revoked Flag Mod",
                    "versions": [{
                        "version": "2.0.0",
                        "revoked": true,
                        "file": {
                            "name": "bad.hmod",
                            "url": "https://github.com/horizon-rust/horizon-mods/releases/download/b/bad.hmod",
                            "sha256": "2222222222222222222222222222222222222222222222222222222222222222"
                        }
                    }]
                },
                {
                    "id": "no_url_mod",
                    "kind": "native-mod",
                    "name": "No URL Mod",
                    "versions": [{
                        "version": "1.0.0",
                        "file": {
                            "name": "missing.hmod"
                        }
                    }]
                },
                {
                    "id": "good_mod",
                    "kind": "native-mod",
                    "name": "Good Mod",
                    "versions": [{
                        "version": "1.0.0",
                        "file": {
                            "name": "good.hmod",
                            "url": "https://github.com/horizon-rust/horizon-mods/releases/download/g/good.hmod",
                            "sha256": "3333333333333333333333333333333333333333333333333333333333333333"
                        }
                    }]
                }
            ]
        });
        let mods = parse_horizon_mod_index(&index, &EngineId::new("horizon"));
        assert_eq!(mods.len(), 1);
        assert_eq!(mods[0].id, "good_mod");
    }

    #[test]
    fn install_mod_entry_rejects_mismatched_engine_before_touching_disk_or_network() {
        let dir = std::env::temp_dir().join(format!("sunrise-engine-mismatch-{}", uuid::Uuid::new_v4()));
        let entry = ModEntry {
            id: "horizon_only".into(),
            name: "Horizon Only".into(),
            version: "1.0.0".into(),
            kind: ModKind::NativeMod,
            source: "Horizon Registry".into(),
            author: "dev".into(),
            summary: String::new(),
            compatible_engines: vec![EngineId::new("horizon")],
            download_url: Some(
                "https://github.com/horizon-rust/horizon-mods/releases/download/x/x.hmod".into(),
            ),
            icon_url: None,
            sha256: None,
            sha512: None,
            update_available: None,
            installed_path: None,
            enabled: true,
            native_pin: None,
            uses_mixins: false,
            compatible_builds: vec![],
        };
        let err = install_mod_entry(&entry, &dir, &EngineId::new("sunrise")).unwrap_err();
        assert!(err.to_string().contains("incompatible with engine 'sunrise'"));
        assert!(!dir.exists());
    }
}
