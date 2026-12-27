//! Self-updater for `sunrise-launcher-md3e` (checks GitHub Releases, verifies SHA-256,
//! extracts the platform archive, replaces the running executable in place, and restarts).

use crate::net::{
    download_verified_file_with_auth, ensure_executable_permissions, fetch_safe_bytes_with_auth,
    filename_from_url, safe_get_with_auth, sanitize_path_segment, validate_tar_entries,
};
use crate::security::verify_safe_url;
use anyhow::{Result, bail};
use serde::Deserialize;
use std::path::{Path, PathBuf};

const REPO_RELEASES_API: &str =
    "https://api.github.com/repos/horizon-rust-mod-rewrites/sunrise-launcher-md3e/releases?per_page=15";

#[derive(Clone, Debug)]
pub struct LauncherUpdateInfo {
    pub tag: String,
    pub name: String,
    pub published_at: Option<String>,
    pub download_url: String,
    pub asset_name: String,
    pub sha256: Option<String>,
    pub requires_auth: bool,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    name: Option<String>,
    draft: bool,
    published_at: Option<String>,
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    url: String,
    browser_download_url: String,
    digest: Option<String>,
    updated_at: Option<String>,
}

/// Resolves an optional GitHub token from an explicit setting, `GITHUB_TOKEN` / `GH_TOKEN`,
/// or `gh auth token` if the GitHub CLI is installed and signed in.
pub fn resolve_github_token(explicit_token: Option<&str>) -> Option<String> {
    if let Some(tok) = explicit_token.map(str::trim).filter(|t| !t.is_empty()) {
        return Some(tok.to_string());
    }
    for var in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    let output = std::process::Command::new("gh")
        .args(["auth", "token"])
        .output()
        .ok()?;
    if output.status.success() {
        let tok = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !tok.is_empty() {
            return Some(tok);
        }
    }
    None
}

fn platform_archive_names() -> &'static [&'static str] {
    if cfg!(target_os = "windows") {
        &[
            "sunrise-launcher-md3e-windows-x86_64.zip",
            "sunrise-launcher-md3e-windows-x64.zip",
        ]
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            &[
                "sunrise-launcher-md3e-macos-arm64.tar.gz",
                "sunrise-launcher-md3e-macos-arm64.zip",
                "sunrise-launcher-md3e-macos-x86_64.tar.gz",
                "sunrise-launcher-md3e-macos-x64.tar.gz",
                "sunrise-launcher-md3e-macos-x64.zip",
            ]
        } else {
            &[
                "sunrise-launcher-md3e-macos-x86_64.tar.gz",
                "sunrise-launcher-md3e-macos-x64.tar.gz",
                "sunrise-launcher-md3e-macos-x64.zip",
                "sunrise-launcher-md3e-macos-arm64.tar.gz",
                "sunrise-launcher-md3e-macos-arm64.zip",
            ]
        }
    } else if cfg!(target_arch = "aarch64") {
        &[
            "sunrise-launcher-md3e-linux-aarch64.tar.gz",
            "sunrise-launcher-md3e-linux-arm64.tar.gz",
            "sunrise-launcher-md3e-linux-x86_64.tar.gz",
        ]
    } else {
        &["sunrise-launcher-md3e-linux-x86_64.tar.gz"]
    }
}

fn ui_binary_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "sunrise-launcher-md3e.exe"
    } else {
        "sunrise-launcher-md3e"
    }
}

fn cli_binary_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "sunrise-launcher-cli.exe"
    } else {
        "sunrise-launcher-cli"
    }
}

fn lookup_sha256_in_sums(
    sums_url: &str,
    asset_name: &str,
    accept: Option<&str>,
    token: Option<&str>,
) -> Option<String> {
    let bytes = fetch_safe_bytes_with_auth(sums_url, accept, token, 15).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(hash), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        let clean = name.trim_start_matches("./");
        if clean == asset_name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Checks GitHub Releases for the latest downloadable `sunrise-launcher-md3e` build
/// for the current operating system.
pub fn check_launcher_update() -> Result<LauncherUpdateInfo> {
    check_launcher_update_with_token(None)
}

/// Checks GitHub Releases for the latest downloadable `sunrise-launcher-md3e` build.
/// When an explicit token is supplied, uses it first and falls back to public unauthenticated
/// access if needed. Without an explicit token, tries public unauthenticated GitHub API first
/// (immune to stale local tokens) and falls back to `GITHUB_TOKEN`/`GH_TOKEN`/`gh auth token`.
pub fn check_launcher_update_with_token(explicit_token: Option<&str>) -> Result<LauncherUpdateInfo> {
    let cleaned_explicit = explicit_token
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string);

    let (resp, used_token): (ureq::Response, Option<String>) = if let Some(tok) = cleaned_explicit {
        match safe_get_with_auth(
            REPO_RELEASES_API,
            Some("application/vnd.github+json"),
            Some(&tok),
            30,
        ) {
            Ok(resp) => (resp, Some(tok)),
            Err(auth_err) => {
                match safe_get_with_auth(
                    REPO_RELEASES_API,
                    Some("application/vnd.github+json"),
                    None,
                    30,
                ) {
                    Ok(resp) => (resp, None),
                    Err(_) => return Err(auth_err),
                }
            }
        }
    } else {
        match safe_get_with_auth(
            REPO_RELEASES_API,
            Some("application/vnd.github+json"),
            None,
            30,
        ) {
            Ok(resp) => (resp, None),
            Err(unauth_err) => {
                if let Some(tok) = resolve_github_token(None) {
                    match safe_get_with_auth(
                        REPO_RELEASES_API,
                        Some("application/vnd.github+json"),
                        Some(&tok),
                        30,
                    ) {
                        Ok(resp) => (resp, Some(tok)),
                        Err(auth_err) => {
                            let msg = auth_err.to_string();
                            if msg.contains("404") {
                                bail!(
                                    "GitHub returned 404 for releases even with a token. Ensure your token has read access to horizon-rust-mod-rewrites/sunrise-launcher-md3e."
                                );
                            }
                            return Err(auth_err);
                        }
                    }
                } else {
                    let msg = unauth_err.to_string();
                    if msg.contains("404") {
                        bail!(
                            "GitHub returned 404 for horizon-rust-mod-rewrites/sunrise-launcher-md3e/releases. The repository is private — sign in with `gh auth login`, set GITHUB_TOKEN, or paste a GitHub token in Settings -> Launcher Updates."
                        );
                    }
                    return Err(unauth_err);
                }
            }
        }
    };

    let releases: Vec<GhRelease> = resp.into_json()?;
    if releases.is_empty() {
        bail!(
            "No GitHub Releases have been published yet for horizon-rust-mod-rewrites/sunrise-launcher-md3e. Wait for the 'Publish GitHub Release' workflow job to finish."
        );
    }

    let targets = platform_archive_names();
    let use_api_asset = used_token.is_some();
    let mut found_tags = Vec::new();

    for rel in releases {
        if rel.draft {
            continue;
        }
        found_tags.push(rel.tag_name.clone());
        let Some(asset) = targets
            .iter()
            .find_map(|wanted| rel.assets.iter().find(|a| a.name == *wanted))
        else {
            continue;
        };
        let download_url = if use_api_asset {
            &asset.url
        } else {
            &asset.browser_download_url
        };
        if verify_safe_url(download_url).is_err() {
            continue;
        }

        let mut sha256 = asset
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .map(str::to_string);

        if sha256.is_none()
            && let Some(sums) = rel
                .assets
                .iter()
                .find(|a| a.name == "SHA256SUMS.txt" || a.name == format!("{}.sha256", asset.name))
        {
            let sums_url = if use_api_asset {
                &sums.url
            } else {
                &sums.browser_download_url
            };
            if verify_safe_url(sums_url).is_ok() {
                let accept = use_api_asset.then_some("application/octet-stream");
                sha256 = lookup_sha256_in_sums(sums_url, &asset.name, accept, used_token.as_deref());
            }
        }

        return Ok(LauncherUpdateInfo {
            tag: rel.tag_name.clone(),
            name: rel.name.unwrap_or_else(|| rel.tag_name.clone()),
            published_at: asset.updated_at.clone().or(rel.published_at),
            download_url: download_url.clone(),
            asset_name: asset.name.clone(),
            sha256,
            requires_auth: use_api_asset,
        });
    }

    bail!(
        "No release asset matching {} found in releases [{}]. Wait for your platform's build job and 'Publish GitHub Release' to finish.",
        targets.join(" / "),
        if found_tags.is_empty() {
            "none".to_string()
        } else {
            found_tags.join(", ")
        }
    )
}

fn find_file_recursive(dir: &Path, filename: &str) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_file_recursive(&p, filename) {
                return Some(found);
            }
        } else if p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(filename))
        {
            return Some(p);
        }
    }
    None
}

fn extract_archive(archive_path: &Path, extract_dir: &Path) -> Result<()> {
    let lower = archive_path
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();

    if extract_dir.exists() {
        std::fs::remove_dir_all(extract_dir)?;
    }
    std::fs::create_dir_all(extract_dir)?;

    if lower.ends_with(".zip") {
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
                        let _ = std::fs::set_permissions(
                            &out_path,
                            std::fs::Permissions::from_mode(mode),
                        );
                    }
                }
            }
        }
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        validate_tar_entries(archive_path)?;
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
        bail!("Unsupported launcher update archive: {}", archive_path.display());
    }
    Ok(())
}

/// Replaces `target_exe` in place with `new_exe` (safe on both Windows and Unix while running).
pub fn replace_executable_in_place(new_exe: &Path, target_exe: &Path) -> Result<()> {
    if !new_exe.is_file() {
        bail!("New executable not found: {}", new_exe.display());
    }
    ensure_executable_permissions(new_exe);

    #[cfg(windows)]
    {
        let old_exe = target_exe.with_file_name(format!(
            "{}.old",
            target_exe
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "launcher.exe".into())
        ));
        if old_exe.exists() {
            let _ = std::fs::remove_file(&old_exe);
        }
        if target_exe.exists() {
            std::fs::rename(target_exe, &old_exe)?;
        }
        if let Err(e) = std::fs::copy(new_exe, target_exe) {
            // Roll back if copying the new binary failed
            let _ = std::fs::rename(&old_exe, target_exe);
            return Err(e.into());
        }
    }

    #[cfg(not(windows))]
    {
        let staged = target_exe.with_file_name(format!(
            ".{}.new",
            target_exe
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "launcher".into())
        ));
        std::fs::copy(new_exe, &staged)?;
        ensure_executable_permissions(&staged);
        std::fs::rename(&staged, target_exe)?;
    }

    Ok(())
}

/// Downloads, SHA-256 verifies, extracts, and installs the launcher update over the current
/// executable (and sibling CLI executable if present). Returns the updated executable path.
pub fn download_and_install_update(
    info: &LauncherUpdateInfo,
    data_root: &Path,
) -> Result<PathBuf> {
    download_and_install_update_with_token(info, data_root, None)
}

pub fn download_and_install_update_with_token(
    info: &LauncherUpdateInfo,
    data_root: &Path,
    explicit_token: Option<&str>,
) -> Result<PathBuf> {
    let current_exe = std::env::current_exe()?;
    let safe_tag = sanitize_path_segment(&info.tag);
    let update_dir = data_root.join("self-update").join(safe_tag);
    let archive_name = if info.asset_name.trim().is_empty() {
        filename_from_url(&info.download_url)
    } else {
        sanitize_path_segment(&info.asset_name)
    };
    let archive_path = update_dir.join(archive_name);

    let token = if info.requires_auth {
        resolve_github_token(explicit_token)
    } else {
        None
    };
    let accept = info.requires_auth.then_some("application/octet-stream");

    download_verified_file_with_auth(
        &info.download_url,
        &archive_path,
        info.sha256.as_deref(),
        None,
        accept,
        token.as_deref(),
    )?;

    let extract_dir = update_dir.join("extracted");
    extract_archive(&archive_path, &extract_dir)?;

    apply_extracted_update(&extract_dir, &current_exe)?;

    Ok(current_exe)
}

/// Applies extracted launcher binaries over `current_exe` (and its sibling UI/CLI executable if
/// present), matching CLI-to-CLI and UI-to-UI so CLI updates never overwrite the CLI with the GUI.
pub fn apply_extracted_update(extract_dir: &Path, current_exe: &Path) -> Result<()> {
    let cur_name = current_exe
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let is_cli = if cfg!(windows) {
        cur_name.eq_ignore_ascii_case(cli_binary_name())
    } else {
        cur_name == cli_binary_name()
    };

    let (primary_name, sibling_name) = if is_cli {
        (cli_binary_name(), ui_binary_name())
    } else {
        (ui_binary_name(), cli_binary_name())
    };

    let new_primary = find_file_recursive(extract_dir, primary_name).ok_or_else(|| {
        anyhow::anyhow!("Update archive did not contain {primary_name}")
    })?;
    replace_executable_in_place(&new_primary, current_exe)?;

    if let Some(parent) = current_exe.parent() {
        let sibling_target = parent.join(sibling_name);
        if sibling_target.is_file()
            && let Some(new_sibling) = find_file_recursive(extract_dir, sibling_name)
        {
            let _ = replace_executable_in_place(&new_sibling, &sibling_target);
        }
    }

    Ok(())
}

/// Removes leftover `*.old` executable files beside `current_exe()` after a Windows self-update.
pub fn cleanup_old_update_files() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    for name in [ui_binary_name(), cli_binary_name()] {
        let old = dir.join(format!("{name}.old"));
        if old.is_file() {
            let _ = std::fs::remove_file(old);
        }
    }
}

/// Spawns the updated executable and exits the current process cleanly.
pub fn restart_into_updated_exe(exe: &Path) -> Result<()> {
    std::process::Command::new(exe).spawn()?;
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_executable_in_place_and_cleans_up() {
        let dir = std::env::temp_dir().join(format!("sunrise-selfup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("sunrise-launcher-md3e.exe");
        let new_bin = dir.join("new-bin.exe");
        std::fs::write(&target, b"old-exe-bytes").unwrap();
        std::fs::write(&new_bin, b"new-exe-bytes").unwrap();

        replace_executable_in_place(&new_bin, &target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new-exe-bytes");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_extracted_update_matches_cli_and_ui_binaries_correctly() {
        let dir = std::env::temp_dir().join(format!("sunrise-selfup-cli-{}", uuid::Uuid::new_v4()));
        let install = dir.join("install");
        let extract = dir.join("extract");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::create_dir_all(&extract).unwrap();

        let cur_cli = install.join(cli_binary_name());
        let cur_ui = install.join(ui_binary_name());
        std::fs::write(&cur_cli, b"old-cli").unwrap();
        std::fs::write(&cur_ui, b"old-ui").unwrap();

        std::fs::write(extract.join(cli_binary_name()), b"new-cli").unwrap();
        std::fs::write(extract.join(ui_binary_name()), b"new-ui").unwrap();

        apply_extracted_update(&extract, &cur_cli).unwrap();
        assert_eq!(std::fs::read(&cur_cli).unwrap(), b"new-cli");
        assert_eq!(std::fs::read(&cur_ui).unwrap(), b"new-ui");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
