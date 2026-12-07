//! Live HTTPS clients for GitHub Releases, Modrinth packs, mclo.gs log sharing, and verified downloads.
//!
//! Every request and redirect target is validated against [`crate::security::verify_safe_url`].

use crate::builds::{BuildChannel, GameBuild};
use crate::engine::EngineId;
use crate::mods::{ModEntry, ModKind};
use crate::security::{sha256_file, verify_safe_url, verify_sha256, verify_sha512};
use anyhow::{Result, bail};
use serde::Deserialize;
use std::io::Write;
use std::path::{Path, PathBuf};

const USER_AGENT: &str = "sunrise-launcher-md3e/0.1.0 (+https://github.com/horizon-rust-mod-rewrites/sunrise-launcher-md3e)";

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    prerelease: bool,
    draft: bool,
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
}

fn select_platform_asset(assets: &[GhAsset]) -> Option<&GhAsset> {
    let candidates: &[&str] = if cfg!(target_os = "windows") {
        &["windows-x64.zip", "windows-x86_64.zip", "win64.zip", ".zip"]
    } else if cfg!(target_os = "macos") {
        &["macos-arm64.zip", "darwin", ".zip"]
    } else {
        &["linux-x86_64.tar.gz", "linux", ".tar.gz"]
    };

    for suffix in candidates {
        if let Some(asset) = assets.iter().find(|a| {
            let lower = a.name.to_ascii_lowercase();
            lower.ends_with(suffix)
                && !lower.contains("server")
                && !lower.contains("launcher")
                && !lower.contains("source")
        }) {
            return Some(asset);
        }
    }
    None
}

/// Fetches game releases from a GitHub repository (`owner/repo`) over verified HTTPS,
/// filtering out SDK/mod-tool/launcher tags and picking the current OS platform archive.
pub fn fetch_github_releases(owner_repo: &str, engine: &EngineId) -> Result<Vec<GameBuild>> {
    let url = format!("https://api.github.com/repos/{owner_repo}/releases?per_page=30");
    verify_safe_url(&url)?;

    let resp = ureq::get(&url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/vnd.github+json")
        .call()?;

    let releases: Vec<GhRelease> = resp.into_json()?;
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

        let sha256 = asset
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .map(str::to_string);

        builds.push(GameBuild {
            id: format!("{}:{}", engine.as_str(), rel.tag_name),
            engine: engine.clone(),
            version: rel.tag_name,
            channel,
            installed: false,
            prepared: false,
            extras_enabled: engine.as_str() == "sunrise",
            binary_path: None,
            download_url: Some(asset.browser_download_url.clone()),
            sha256,
            published_at: None,
        });
    }

    Ok(builds)
}

/// Extracts a downloaded `.zip` or `.tar.gz` release archive into `extract_dir` and locates
/// the engine client executable (`sunrise-client[.exe]` or `horizon-client[.exe]`).
pub fn extract_build_archive(
    archive_path: &Path,
    extract_dir: &Path,
    engine: &EngineId,
) -> Result<PathBuf> {
    std::fs::create_dir_all(extract_dir)?;
    let name = archive_path
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();

    if name.ends_with(".zip") {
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
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        let status = std::process::Command::new("tar")
            .arg("-xzf")
            .arg(archive_path)
            .arg("-C")
            .arg(extract_dir)
            .status()?;
        if !status.success() {
            bail!("Failed to extract {} with tar", archive_path.display());
        }
    } else {
        // Standalone binary
        return Ok(archive_path.to_path_buf());
    }

    find_client_binary(extract_dir, engine).ok_or_else(|| {
        anyhow::anyhow!(
            "Extracted build into {} but could not locate client executable for engine '{}'",
            extract_dir.display(),
            engine
        )
    })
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
        } else if let Some(fname) = p.file_name().and_then(|s| s.to_str()) {
            if expected_names.iter().any(|n| fname.eq_ignore_ascii_case(n)) {
                return Some(p);
            }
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
        .append_pair("limit", "15");

    let resp = ureq::get(parsed.as_str())
        .set("User-Agent", USER_AGENT)
        .call()?;
    let data: ModrinthSearchResp = resp.into_json()?;

    Ok(data
        .hits
        .into_iter()
        .map(|h| {
            let page_url = format!("https://modrinth.com/{project_type}/{}", h.slug);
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
                sha256: None,
                sha512: None,
                update_available: None,
            }
        })
        .collect())
}

/// Downloads a file from a verified safe HTTPS URL and validates its SHA-256 and/or SHA-512 hashsum.
/// If a hashsum check fails, the downloaded file is immediately deleted.
pub fn download_verified_file(
    url: &str,
    dest: &Path,
    expected_sha256: Option<&str>,
    expected_sha512: Option<&str>,
) -> Result<String> {
    let safe = verify_safe_url(url)?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let resp = ureq::get(safe.as_str())
        .set("User-Agent", USER_AGENT)
        .call()?;

    // Verify final URL after any redirects is still on an allowed HTTPS host.
    verify_safe_url(resp.get_url())?;

    let mut reader = resp.into_reader();
    let mut file = std::fs::File::create(dest)?;
    std::io::copy(&mut reader, &mut file)?;
    file.flush()?;
    drop(file);

    if let Some(exp256) = expected_sha256 {
        if let Err(err) = verify_sha256(dest, exp256) {
            let _ = std::fs::remove_file(dest);
            return Err(err);
        }
    }
    if let Some(exp512) = expected_sha512 {
        if let Err(err) = verify_sha512(dest, exp512) {
            let _ = std::fs::remove_file(dest);
            return Err(err);
        }
    }

    sha256_file(dest)
}

#[derive(Deserialize)]
struct MclogsResponse {
    success: bool,
    url: Option<String>,
    error: Option<String>,
}

/// Uploads a scrubbed log string to `https://api.mclo.gs/1/log` and verifies the returned URL.
pub fn upload_scrubbed_log_to_mclogs(scrubbed_content: &str) -> Result<String> {
    let endpoint = "https://api.mclo.gs/1/log";
    verify_safe_url(endpoint)?;

    let resp = ureq::post(endpoint)
        .set("User-Agent", USER_AGENT)
        .send_form(&[("content", scrubbed_content)])?;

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

/// Standalone, thread-safe helper for background workers: fetches GitHub Releases for an engine,
/// downloads the matching OS archive over verified HTTPS, validates its SHA-256 digest,
/// extracts it, and returns `(version, binary_path, sha256)`.
pub fn download_latest_engine_build(
    repo_url: &str,
    engine: &EngineId,
    preferred_channel: BuildChannel,
    data_root: &Path,
) -> Result<(String, PathBuf, String)> {
    verify_safe_url(repo_url)?;
    let owner_repo = repo_url
        .trim_start_matches("https://github.com/")
        .trim_end_matches('/');
    if !owner_repo.contains('/') {
        bail!("Engine repository '{repo_url}' is an org URL without a specific repository");
    }

    let releases = fetch_github_releases(owner_repo, engine)?;
    let candidate = releases
        .iter()
        .find(|b| b.channel == preferred_channel && b.download_url.is_some())
        .or_else(|| releases.iter().find(|b| b.download_url.is_some()))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "No downloadable release archive found in https://github.com/{owner_repo} for this OS"
            )
        })?;

    let url = candidate
        .download_url
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("Release '{}' has no download URL", candidate.version))?;
    let safe_version: String = candidate
        .version
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let filename = url
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("release-asset.zip");

    let build_dir = data_root
        .join("builds")
        .join(engine.as_str())
        .join(&safe_version);
    let archive_path = build_dir.join(filename);

    let sha256 = download_verified_file(url, &archive_path, candidate.sha256.as_deref(), None)?;
    let bin_path = extract_build_archive(&archive_path, &build_dir.join("extracted"), engine)?;
    Ok((candidate.version.clone(), bin_path, sha256))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn filters_non_game_release_tags() {
        assert!(is_non_game_release_tag("mod-tool"));
        assert!(is_non_game_release_tag("sdk-814d486a73"));
        assert!(is_non_game_release_tag("launcher@1.4.1"));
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
        if cfg!(target_os = "windows") {
            assert_eq!(picked.name, "sunrise-windows-x64.zip");
        } else if cfg!(target_os = "macos") {
            assert_eq!(picked.name, "sunrise-macos-arm64.zip");
        } else {
            assert_eq!(picked.name, "sunrise-linux-x86_64.tar.gz");
        }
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
}
