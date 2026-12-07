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
use std::path::Path;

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

/// Fetches releases from a GitHub repository (`owner/repo`) over verified HTTPS.
pub fn fetch_github_releases(owner_repo: &str, engine: &EngineId) -> Result<Vec<GameBuild>> {
    let url = format!("https://api.github.com/repos/{owner_repo}/releases?per_page=10");
    verify_safe_url(&url)?;

    let resp = ureq::get(&url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/vnd.github+json")
        .call()?;

    let releases: Vec<GhRelease> = resp.into_json()?;
    let mut builds = Vec::new();

    for rel in releases {
        if rel.draft {
            continue;
        }
        let channel = if rel.tag_name.contains("nightly") {
            BuildChannel::Nightly
        } else if rel.prerelease || rel.tag_name.contains("dev") {
            BuildChannel::Dev
        } else {
            BuildChannel::Stable
        };

        let first_asset = rel.assets.first();
        let download_url = first_asset
            .map(|a| a.browser_download_url.clone())
            .filter(|u| verify_safe_url(u).is_ok());
        let sha256 = first_asset
            .and_then(|a| a.digest.as_deref())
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
            download_url,
            sha256,
            published_at: None,
        });
    }

    Ok(builds)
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
