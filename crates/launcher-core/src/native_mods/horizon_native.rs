//! Clean-room Horizon Rust native mod compatibility checker and built-in `Api`, `Engine`, and
//! `Registry` route compiler.
//!
//! Upstream Horizon does not publish a Contract-2 `tool-<target>.tar.xz` archive in `sdk-<commit>`;
//! instead, native mods compile directly with the pinned managed Rust toolchain against the
//! unpacked `runtime/`, `api/`, and (for mixins/internals/registry mods) `engine/` SDK slices,
//! loading via `native-mods.json` with a 4-token identity (`"<commit> <id> <version> <rust>"`).

use super::horizon_patch::{self, prepare_patched_crates};
use super::horizon_surface::{
    HorizonSurface, evaluate_game_code_verdict, evaluate_uses_verdict, load_build_data,
    parse_surface,
};
use super::package::{ModSide, NativeModBundle, stage_bundle_to, validate_safe_relative_path};
use super::sdk::{CachedSdk, SdkPackagePaths, ensure_build_data_dir, ensure_surface_file};
use super::tool::{
    BlameKind, BuildBlame, BuiltArtifact, CONTRACT, CheckRoute, CheckVerdict, CheckedMod,
    CheckedReply, LibraryKind, LibraryRecord, NativeToolError,
};
use super::toolchain::{ManagedToolchain, WINDOWS_X64_TARGET};
use super::{NativeBuildCancellation, NativeTarget};
use crate::console::{LogBuffer, LogLevel};
use crate::net::ensure_executable_permissions;
use crate::security::sha256_file;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const ENTRY_TEMPLATE: &str = "native_mod_entry.rs.template";
const PREBUILT_IDENTITY: &str = "horizon-prebuilt.json";
const SDK_API_PACKAGE: &str = "horizon-mod-api";
const SDK_POINTS_PACKAGE: &str = "horizon-mod-points";
const SDK_INTERNALS_PACKAGE: &str = "horizon-internals";
const SDK_LEGACY_INTERNALS_PACKAGE: &str = "horizon-mod-internals";
const BUILD_DATA_ASSET: &str = "build-data.tar.xz";
const HORIZON_RUSTC_PLAN_ENV: &str = "HORIZON_NATIVE_RUSTC_PLAN";
const HORIZON_RUSTC_ADAPTER_ENV: &str = "HORIZON_RUSTC_ADAPTER";
const ALLOWED_WORKSPACE_KEYS: &[&str] = &["exclude", "resolver"];
const FORBIDDEN_SECTIONS: &[&str] = &["patch", "replace", "workspace"];
const FORBIDDEN_DEP_KEYS: &[&str] = &["git", "rev", "tag", "branch", "registry", "registry-index"];

static ADAPTER_REGISTERED: AtomicBool = AtomicBool::new(false);

/// Internal Horizon build route selected for a checked mod set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum HorizonRoute {
    Api,
    Engine,
    Registry,
}

impl HorizonRoute {
    pub fn check_route(self) -> CheckRoute {
        match self {
            Self::Api => CheckRoute::PrebuiltApi,
            Self::Engine | Self::Registry => CheckRoute::Prebuilt,
        }
    }
}

#[derive(Debug, Deserialize)]
struct HorizonPrebuiltIdentity {
    commit: String,
    rustc: String,
    target: String,
    side: String,
    #[serde(default)]
    facade_crates: BTreeSet<String>,
    #[serde(default)]
    game_features: Vec<String>,
    #[serde(default)]
    registry_patches: Option<toml::Table>,
    #[serde(default)]
    #[allow(dead_code)]
    registry_lock: Option<String>,
    #[serde(default, rename = "native_links")]
    _native_links: Option<serde_json::Value>,
    #[serde(default)]
    slices: Option<HorizonSlices>,
}

#[derive(Debug, Deserialize)]
struct HorizonSlices {
    #[serde(default)]
    runtime: Vec<String>,
}

#[derive(Clone, Debug)]
struct SdkDepUse {
    alias: String,
    library: &'static str,
}

#[derive(Clone, Debug)]
struct ModDepUse {
    alias: String,
    package: String,
}

#[derive(Clone, Debug)]
struct ParsedProject<'a> {
    bundle: &'a NativeModBundle,
    cargo: toml::Table,
    crate_name: String,
    package_name: String,
    edition: String,
    lib_rel: String,
    sdk_deps: Vec<SdkDepUse>,
    mod_deps: Vec<ModDepUse>,
    uses_internals_dep: bool,
    has_features: bool,
    local_subcrates: Vec<String>,
    external_crates: BTreeSet<String>,
}

fn push_log(console: &Arc<Mutex<LogBuffer>>, level: LogLevel, msg: impl Into<String>) {
    if let Ok(mut buf) = console.lock() {
        buf.push(level, "horizon-native", msg);
    }
}

fn parse_toml_from_bundle(bundle: &NativeModBundle, rel: &str) -> Result<toml::Table> {
    let bytes = bundle
        .files
        .get(rel)
        .ok_or_else(|| anyhow::anyhow!("Native mod '{}' is missing {rel}", bundle.manifest.id))?;
    let text = std::str::from_utf8(bytes)
        .with_context(|| format!("{rel} in '{}' is not valid UTF-8", bundle.manifest.id))?;
    text.parse::<toml::Table>()
        .with_context(|| format!("Invalid TOML in {rel} of '{}'", bundle.manifest.id))
}

fn parse_mod_cargo(bundle: &NativeModBundle) -> Result<toml::Table> {
    parse_toml_from_bundle(bundle, "Cargo.toml")
}

fn dependency_tables(cargo: &toml::Table) -> Vec<&toml::Table> {
    let mut out = Vec::new();
    if let Some(deps) = cargo.get("dependencies").and_then(toml::Value::as_table) {
        out.push(deps);
    }
    if let Some(targets) = cargo.get("target").and_then(toml::Value::as_table) {
        for table in targets.values().filter_map(toml::Value::as_table) {
            if let Some(deps) = table.get("dependencies").and_then(toml::Value::as_table) {
                out.push(deps);
            }
        }
    }
    out
}

fn dep_package_name<'a>(key: &'a str, val: &'a toml::Value) -> &'a str {
    val.as_table()
        .and_then(|t| t.get("package"))
        .and_then(toml::Value::as_str)
        .unwrap_or(key)
}

fn sdk_library_name(pkg: &str) -> Option<&'static str> {
    match pkg {
        SDK_API_PACKAGE => Some("mod_api"),
        SDK_POINTS_PACKAGE => Some("mod_points"),
        _ => None,
    }
}

fn is_internals_package(pkg: &str) -> bool {
    matches!(pkg, SDK_INTERNALS_PACKAGE | SDK_LEGACY_INTERNALS_PACKAGE)
}

fn is_sdk_package(pkg: &str) -> bool {
    sdk_library_name(pkg).is_some() || is_internals_package(pkg)
}

fn is_direct_game_package(pkg: &str) -> bool {
    matches!(pkg, "horizon-client" | "horizon_client")
}

fn has_forbidden_section(cargo: &toml::Table) -> Option<&'static str> {
    for section in FORBIDDEN_SECTIONS {
        match cargo.get(*section) {
            None => continue,
            Some(toml::Value::Table(tbl)) if *section == "workspace" => {
                if tbl.keys().any(|k| !ALLOWED_WORKSPACE_KEYS.contains(&k.as_str())) {
                    return Some(section);
                }
            }
            Some(_) => return Some(section),
        }
    }
    None
}

fn has_build_script_at(bundle: &NativeModBundle, prefix: &str, cargo: &toml::Table) -> bool {
    let build_field = cargo.get("package").and_then(|p| p.get("build"));
    if build_field.is_some_and(|v| v.as_bool() != Some(false)) {
        return true;
    }
    let build_rs = if prefix.is_empty() {
        "build.rs".to_string()
    } else {
        format!("{prefix}/build.rs")
    };
    if build_field.and_then(toml::Value::as_bool) != Some(false)
        && bundle.files.contains_key(&build_rs)
    {
        return true;
    }
    cargo
        .get("build-dependencies")
        .and_then(toml::Value::as_table)
        .is_some_and(|t| !t.is_empty())
}

fn has_sdk_feature_override(cargo: &toml::Table) -> bool {
    let feature_entries: Vec<&str> = cargo
        .get("features")
        .and_then(toml::Value::as_table)
        .map(|tbl| {
            tbl.values()
                .filter_map(toml::Value::as_array)
                .flat_map(|arr| arr.iter().filter_map(toml::Value::as_str))
                .collect()
        })
        .unwrap_or_default();

    for deps in dependency_tables(cargo) {
        for (key, val) in deps {
            let pkg = dep_package_name(key, val);
            if !is_sdk_package(pkg) {
                continue;
            }
            if let Some(tbl) = val.as_table() {
                let has_features = tbl
                    .get("features")
                    .and_then(toml::Value::as_array)
                    .is_some_and(|a| !a.is_empty());
                let disabled_defaults =
                    tbl.get("default-features").and_then(toml::Value::as_bool) == Some(false);
                if has_features || disabled_defaults {
                    return true;
                }
            }
            let mentions_sdk = feature_entries.iter().any(|entry| {
                entry.strip_prefix("dep:") == Some(key.as_str())
                    || entry
                        .split_once('/')
                        .is_some_and(|(alias, _)| alias.trim_end_matches('?') == key.as_str())
                    || (*entry == key.as_str()
                        && val
                            .as_table()
                            .and_then(|t| t.get("optional"))
                            .and_then(toml::Value::as_bool)
                            == Some(true))
            });
            if mentions_sdk {
                return true;
            }
        }
    }
    false
}

fn is_ident_tail_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// Advances `i` past a Rust comment, string literal, raw string literal, or char literal if
/// one starts at `source.as_bytes()[i]`. Returns `true` if a token was consumed.
fn skip_rust_non_code(source: &str, i: &mut usize) -> bool {
    let bytes = source.as_bytes();
    let n = bytes.len();
    if *i >= n {
        return false;
    }
    let b = bytes[*i];
    let next = bytes.get(*i + 1).copied();

    // Line comment: // ...
    if b == b'/' && next == Some(b'/') {
        *i += 2;
        while *i < n && bytes[*i] != b'\n' {
            *i += 1;
        }
        return true;
    }
    // Nested block comment: /* ... */
    if b == b'/' && next == Some(b'*') {
        *i += 2;
        let mut depth = 1usize;
        while *i < n && depth > 0 {
            if bytes[*i] == b'/' && bytes.get(*i + 1) == Some(&b'*') {
                depth += 1;
                *i += 2;
            } else if bytes[*i] == b'*' && bytes.get(*i + 1) == Some(&b'/') {
                depth -= 1;
                *i += 2;
            } else {
                *i += 1;
            }
        }
        return true;
    }
    // Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
    let raw_r_pos = if b == b'r' {
        Some(*i)
    } else if matches!(b, b'b' | b'c') && next == Some(b'r') {
        Some(*i + 1)
    } else {
        None
    };
    if let Some(r_pos) = raw_r_pos {
        let prev_is_ident = *i > 0 && is_ident_tail_byte(bytes[*i - 1]);
        if !prev_is_ident {
            let mut j = r_pos + 1;
            let mut hashes = 0usize;
            while j < n && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < n && bytes[j] == b'"' {
                j += 1;
                while j < n {
                    if bytes[j] == b'"' {
                        let mut matched = 0usize;
                        while matched < hashes && j + 1 + matched < n && bytes[j + 1 + matched] == b'#' {
                            matched += 1;
                        }
                        if matched == hashes {
                            *i = j + 1 + hashes;
                            return true;
                        }
                    }
                    j += 1;
                }
                *i = n;
                return true;
            }
        }
    }
    // Normal / byte / c-string literal: "...", b"...", c"..."
    let str_quote_pos = if b == b'"' {
        Some(*i)
    } else if matches!(b, b'b' | b'c') && next == Some(b'"') {
        let prev_is_ident = *i > 0 && is_ident_tail_byte(bytes[*i - 1]);
        if prev_is_ident { None } else { Some(*i + 1) }
    } else {
        None
    };
    if let Some(q_pos) = str_quote_pos {
        let mut j = q_pos + 1;
        while j < n {
            if bytes[j] == b'\\' {
                j = (j + 2).min(n);
                continue;
            }
            if bytes[j] == b'"' {
                *i = j + 1;
                return true;
            }
            j += 1;
        }
        *i = n;
        return true;
    }
    // Char or byte-char literal: 'a', '\'', b'x' (avoiding lifetimes like 'a)
    let char_quote_pos = if b == b'\'' {
        Some(*i)
    } else if b == b'b' && next == Some(b'\'') {
        let prev_is_ident = *i > 0 && is_ident_tail_byte(bytes[*i - 1]);
        if prev_is_ident { None } else { Some(*i + 1) }
    } else {
        None
    };
    if let Some(q_pos) = char_quote_pos {
        if q_pos + 1 < n && bytes[q_pos + 1] == b'\\' {
            // Escaped char literal such as '\'', '\n', '\x7f', '\u{...}'
            let mut j = q_pos + 2;
            while j < n && bytes[j] != b'\'' && bytes[j] != b'\n' && j - q_pos <= 12 {
                j += 1;
            }
            if j < n && bytes[j] == b'\'' {
                *i = j + 1;
                return true;
            }
        } else if q_pos + 2 < n && bytes[q_pos + 1] != b'\'' && bytes[q_pos + 1] != b'\n' {
            // Single UTF-8 scalar followed immediately by closing quote (O(1) decode on valid &str)
            if let Some(tail) = source.get(q_pos + 1..)
                && let Some(ch) = tail.chars().next()
            {
                let close_pos = q_pos + 1 + ch.len_utf8();
                if close_pos < n && bytes[close_pos] == b'\'' {
                    *i = close_pos + 1;
                    return true;
                }
            }
        }
    }
    false
}

/// Checks whether a whitespace-stripped inner attribute body actually passes `unsafe_code`
/// (or `*::unsafe_code`) inside a `forbid(...)` list, avoiding false positives such as
/// `cfg_attr(..., allow(unsafe_code), forbid(missing_docs))` or `forbid(my_unsafe_code)`.
fn attribute_forbids_unsafe(compact: &str) -> bool {
    let bytes = compact.as_bytes();
    let needle = "forbid(";
    let mut search_from = 0usize;
    while let Some(rel) = compact[search_from..].find(needle) {
        let start = search_from + rel;
        let preceded_by_ident = start > 0 && is_ident_tail_byte(bytes[start - 1]);
        let args_start = start + needle.len();
        search_from = args_start;
        if preceded_by_ident {
            continue;
        }
        let mut depth = 1usize;
        let mut end = None;
        for (off, ch) in compact[args_start..].char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(args_start + off);
                        break;
                    }
                }
                _ => {}
            }
        }
        if let Some(args_end) = end {
            for item in compact[args_start..args_end].split(',') {
                if item == "unsafe_code" || item.ends_with("::unsafe_code") {
                    return true;
                }
            }
        }
    }
    false
}

/// Checks in a single O(n) pass whether the crate root contains an actual inner crate attribute
/// `#![forbid(... unsafe_code ...)]` (including `cfg_attr`), ignoring comments and string literals.
pub fn source_forbids_unsafe(source: &str) -> bool {
    let bytes = source.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    while i < n {
        if skip_rust_non_code(source, &mut i) {
            continue;
        }
        if bytes[i] == b'#' && bytes.get(i + 1) == Some(&b'!') {
            i += 2;
            // Skip whitespace and comments between `#!` and `[`.
            while i < n {
                if bytes[i].is_ascii_whitespace() {
                    i += 1;
                } else if (bytes[i] == b'/' && matches!(bytes.get(i + 1), Some(b'/' | b'*')))
                    && skip_rust_non_code(source, &mut i)
                {
                    continue;
                } else {
                    break;
                }
            }
            if i < n && bytes[i] == b'[' {
                i += 1;
                let mut depth = 1usize;
                let mut compact = String::new();
                while i < n && depth > 0 {
                    if skip_rust_non_code(source, &mut i) {
                        continue;
                    }
                    let ch_byte = bytes[i];
                    if ch_byte == b'[' {
                        depth += 1;
                        compact.push('[');
                        i += 1;
                    } else if ch_byte == b']' {
                        depth -= 1;
                        if depth > 0 {
                            compact.push(']');
                        }
                        i += 1;
                    } else if ch_byte.is_ascii_whitespace() {
                        i += 1;
                    } else if ch_byte.is_ascii() {
                        compact.push(ch_byte as char);
                        i += 1;
                    } else {
                        i += 1;
                    }
                }
                if depth == 0 && attribute_forbids_unsafe(&compact) {
                    return true;
                }
                continue;
            }
            continue;
        }
        i += 1;
    }
    false
}

fn normalize_and_validate_lib_rel(raw: &str, bundle: &NativeModBundle) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!(
            "Invalid [lib].path '{}' in '{}': path cannot be empty",
            raw,
            bundle.manifest.id
        );
    }
    let normalized = trimmed
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_string();
    let key = validate_safe_relative_path(&normalized).with_context(|| {
        format!(
            "Invalid [lib].path '{}' in '{}': must stay inside the mod bundle",
            raw, bundle.manifest.id
        )
    })?;
    if !bundle.files.contains_key(&key) {
        bail!(
            "Missing crate root '{}' in mod bundle '{}'",
            key,
            bundle.manifest.id
        );
    }
    Ok(key)
}

fn apply_cargo_pkg_env(
    cmd: &mut std::process::Command,
    project: &ParsedProject<'_>,
    staged_dir: &Path,
) {
    // Scrub any inherited Cargo package metadata from the launcher process.
    for (k, _) in std::env::vars_os() {
        if let Some(s) = k.to_str()
            && (s.starts_with("CARGO_PKG_")
                || matches!(
                    s,
                    "CARGO_CRATE_NAME"
                        | "CARGO_BIN_NAME"
                        | "CARGO_MANIFEST_DIR"
                        | "CARGO_MANIFEST_PATH"
                        | "CARGO_PRIMARY_PACKAGE"
                        | "CARGO_TARGET_TMPDIR"
                ))
        {
            cmd.env_remove(s);
        }
    }

    let pkg = project.cargo.get("package").and_then(toml::Value::as_table);
    let pkg_name = pkg
        .and_then(|p| p.get("name"))
        .and_then(toml::Value::as_str)
        .unwrap_or(&project.bundle.manifest.id);
    let pkg_version = pkg
        .and_then(|p| p.get("version"))
        .and_then(toml::Value::as_str)
        .unwrap_or(&project.bundle.manifest.version);
    let no_build = pkg_version.split('+').next().unwrap_or(pkg_version);
    let (core_ver, pre) = match no_build.split_once('-') {
        Some((c, p)) => (c, p),
        None => (no_build, ""),
    };
    let mut parts = core_ver.split('.');
    let major = parts.next().unwrap_or("");
    let minor = parts.next().unwrap_or("");
    let patch = parts.next().unwrap_or("");

    let authors = pkg
        .and_then(|p| p.get("authors"))
        .and_then(toml::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(toml::Value::as_str)
                .collect::<Vec<_>>()
                .join(":")
        })
        .unwrap_or_default();
    let str_field = |k: &str| {
        pkg.and_then(|p| p.get(k))
            .and_then(toml::Value::as_str)
            .unwrap_or("")
    };

    cmd.env("CARGO_PKG_NAME", pkg_name)
        .env("CARGO_PKG_VERSION", pkg_version)
        .env("CARGO_PKG_VERSION_MAJOR", major)
        .env("CARGO_PKG_VERSION_MINOR", minor)
        .env("CARGO_PKG_VERSION_PATCH", patch)
        .env("CARGO_PKG_VERSION_PRE", pre)
        .env("CARGO_PKG_AUTHORS", authors)
        .env("CARGO_PKG_DESCRIPTION", str_field("description"))
        .env("CARGO_PKG_HOMEPAGE", str_field("homepage"))
        .env("CARGO_PKG_REPOSITORY", str_field("repository"))
        .env("CARGO_PKG_LICENSE", str_field("license"))
        .env("CARGO_PKG_LICENSE_FILE", str_field("license-file"))
        .env("CARGO_PKG_RUST_VERSION", str_field("rust-version"))
        .env("CARGO_CRATE_NAME", &project.crate_name)
        .env("CARGO_MANIFEST_DIR", staged_dir)
        .env("CARGO_MANIFEST_PATH", staged_dir.join("Cargo.toml"));
}

fn normalize_subcrate_dir(base_dir: &str, raw_path: &str) -> Option<String> {
    if raw_path.is_empty()
        || raw_path.contains('\0')
        || raw_path.starts_with('/')
        || raw_path.starts_with('\\')
        || raw_path.as_bytes().get(1) == Some(&b':')
        || Path::new(raw_path).is_absolute()
        || Path::new(raw_path)
            .components()
            .any(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
    {
        return None;
    }
    let mut parts: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').filter(|s| !s.is_empty()).collect()
    };
    let normalized = raw_path.replace('\\', "/");
    for seg in normalized.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn is_mod_id_match(pkg: &str, key: &str, all_mod_ids: &HashSet<String>, mod_crates: &HashSet<String>) -> bool {
    let norm = pkg.replace('-', "_");
    all_mod_ids.contains(pkg) || all_mod_ids.contains(key) || mod_crates.contains(&norm)
}

fn check_forbidden_dep_source(
    mod_id: &str,
    crate_label: &str,
    key: &str,
    val: &toml::Value,
    is_local_subcrate: bool,
) -> Option<String> {
    let tbl = val.as_table()?;
    if tbl.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
        return Some(format!(
            "{mod_id}: dependency '{key}' in {crate_label} uses workspace inheritance, which is not allowed"
        ));
    }
    for bad_key in FORBIDDEN_DEP_KEYS {
        if tbl.contains_key(*bad_key) {
            return Some(format!(
                "{mod_id}: dependency '{key}' in {crate_label} uses unsupported source '{bad_key}' (only crates.io versions and bundled path crates are allowed)"
            ));
        }
    }
    if tbl.contains_key("path") && !is_local_subcrate {
        return Some(format!(
            "{mod_id}: dependency '{key}' in {crate_label} uses a path outside the mod bundle"
        ));
    }
    None
}

fn parse_project<'a>(
    bundle: &'a NativeModBundle,
    all_mod_ids: &HashSet<String>,
) -> Result<ParsedProject<'a>> {
    let cargo = parse_mod_cargo(bundle)?;
    let lib_tbl = cargo.get("lib").and_then(toml::Value::as_table);
    let pkg_tbl = cargo.get("package").and_then(toml::Value::as_table);
    let package_name = pkg_tbl
        .and_then(|p| p.get("name"))
        .and_then(toml::Value::as_str)
        .unwrap_or(&bundle.manifest.id)
        .to_string();
    let raw_name = lib_tbl
        .and_then(|l| l.get("name"))
        .or_else(|| pkg_tbl.and_then(|p| p.get("name")))
        .and_then(toml::Value::as_str)
        .unwrap_or(&bundle.manifest.id);
    let crate_name = raw_name.replace('-', "_");
    let edition = pkg_tbl
        .and_then(|p| p.get("edition"))
        .and_then(toml::Value::as_str)
        .unwrap_or("2015")
        .to_string();
    let raw_lib_rel = lib_tbl
        .and_then(|l| l.get("path"))
        .and_then(toml::Value::as_str)
        .unwrap_or("src/lib.rs");
    let lib_rel = normalize_and_validate_lib_rel(raw_lib_rel, bundle)?;

    let mod_crates: HashSet<String> = all_mod_ids.iter().map(|m| m.replace('-', "_")).collect();
    let mut sdk_deps = Vec::new();
    let mut mod_deps = Vec::new();
    let mut uses_internals_dep = false;
    let mut external_crates = BTreeSet::new();
    let mut local_subcrates = Vec::new();
    let mut seen_subcrates = BTreeSet::new();

    // Recursively walk root and any local path subcrates (e.g., `src/cloth`).
    let mut queue = vec![(String::new(), cargo.clone())];
    while let Some((dir_prefix, tbl)) = queue.pop() {
        for deps in dependency_tables(&tbl) {
            for (key, val) in deps {
                let pkg = dep_package_name(key, val);
                if let Some(library) = sdk_library_name(pkg) {
                    if dir_prefix.is_empty() {
                        let alias = if key == pkg {
                            library.to_string()
                        } else {
                            key.replace('-', "_")
                        };
                        sdk_deps.push(SdkDepUse { alias, library });
                    }
                    continue;
                }
                let alias = key.replace('-', "_");
                if is_internals_package(pkg) {
                    uses_internals_dep = true;
                    continue;
                }
                if is_direct_game_package(pkg) {
                    continue;
                }
                if is_mod_id_match(pkg, key, all_mod_ids, &mod_crates) {
                    if dir_prefix.is_empty() {
                        mod_deps.push(ModDepUse {
                            alias,
                            package: pkg.to_string(),
                        });
                    }
                    continue;
                }
                if let Some(raw_path) = val
                    .as_table()
                    .and_then(|t| t.get("path"))
                    .and_then(toml::Value::as_str)
                    && let Some(sub_dir) = normalize_subcrate_dir(&dir_prefix, raw_path)
                    && bundle.files.contains_key(&format!("{sub_dir}/Cargo.toml"))
                {
                    if seen_subcrates.insert(sub_dir.clone()) {
                        let sub_cargo =
                            parse_toml_from_bundle(bundle, &format!("{sub_dir}/Cargo.toml"))?;
                        local_subcrates.push(sub_dir.clone());
                        queue.push((sub_dir, sub_cargo));
                    }
                    continue;
                }
                external_crates.insert(pkg.to_string());
            }
        }
    }

    let has_features = cargo
        .get("features")
        .and_then(toml::Value::as_table)
        .is_some_and(|t| !t.is_empty());

    Ok(ParsedProject {
        bundle,
        cargo,
        crate_name,
        package_name,
        edition,
        lib_rel,
        sdk_deps,
        mod_deps,
        uses_internals_dep,
        has_features,
        local_subcrates,
        external_crates,
    })
}

fn mod_uses_game_code(bundle: &NativeModBundle, uses_internals_dep: bool) -> bool {
    let n = &bundle.manifest.native;
    n.has_mixins
        || n.has_modules
        || n.has_bridges
        || n.has_loops
        || !n.mixin_rows.is_empty()
        || !n.module_rows.is_empty()
        || !n.bridge_rows.is_empty()
        || !n.loop_rows.is_empty()
        || !bundle.manifest.internals.is_empty()
        || uses_internals_dep
}

fn mod_route(project: &ParsedProject<'_>) -> HorizonRoute {
    if !project.external_crates.is_empty()
        || !project.local_subcrates.is_empty()
        || project.has_features
        || !project.bundle.manifest.dependency_features.is_empty()
    {
        HorizonRoute::Registry
    } else if mod_uses_game_code(project.bundle, project.uses_internals_dep) {
        HorizonRoute::Engine
    } else {
        HorizonRoute::Api
    }
}

fn validate_crate_manifest(
    bundle: &NativeModBundle,
    dir_prefix: &str,
    cargo: &toml::Table,
    all_mod_ids: &HashSet<String>,
    mod_crates: &HashSet<String>,
    is_root: bool,
) -> Option<String> {
    let id = &bundle.manifest.id;
    let label = if dir_prefix.is_empty() {
        "Cargo.toml".to_string()
    } else {
        format!("{dir_prefix}/Cargo.toml")
    };

    if is_root
        && let Some(section) = has_forbidden_section(cargo)
    {
        return Some(format!(
            "{id}: [{section}] is not allowed in a native mod"
        ));
    }
    if !is_root {
        for section in ["patch", "replace"] {
            if cargo.contains_key(section) {
                return Some(format!(
                    "{id}: [{section}] in {label} is not allowed in a native mod"
                ));
            }
        }
    }
    if has_build_script_at(bundle, dir_prefix, cargo) {
        return Some(format!(
            "E_NATIVE_BUILD_SCRIPT: {id} ({label}) has a build script; remove it and ship generated source in the mod"
        ));
    }
    if has_sdk_feature_override(cargo) {
        return Some(format!(
            "E_NATIVE_FEATURES: {id} ({label}) requests Cargo features from the mod SDK; use the pinned SDK feature set"
        ));
    }

    for deps in dependency_tables(cargo) {
        for (key, val) in deps {
            let pkg = dep_package_name(key, val);
            if is_direct_game_package(pkg) {
                return Some(format!(
                    "E_GAME_DEPENDENCY: {id} ({label}) depends directly on '{pkg}'; use horizon-mod-api or horizon-internals instead"
                ));
            }
            if is_sdk_package(pkg) || is_mod_id_match(pkg, key, all_mod_ids, mod_crates) {
                continue;
            }
            let is_local_subcrate = val
                .as_table()
                .and_then(|t| t.get("path"))
                .and_then(toml::Value::as_str)
                .and_then(|raw| normalize_subcrate_dir(dir_prefix, raw))
                .is_some_and(|sub| bundle.files.contains_key(&format!("{sub}/Cargo.toml")));
            if let Some(err) = check_forbidden_dep_source(id, &label, key, val, is_local_subcrate) {
                return Some(err);
            }
        }
    }
    None
}

fn validate_helper_path(bundle: &NativeModBundle, kind: &str, raw: &str) -> Option<String> {
    let id = &bundle.manifest.id;
    let key = match validate_safe_relative_path(raw) {
        Ok(k) => k,
        Err(err) => return Some(format!("{id}: invalid {kind} path '{raw}': {err}")),
    };
    if !key.starts_with("src/") {
        return Some(format!(
            "{id}: {kind} path '{raw}' must live under src/ inside the mod bundle"
        ));
    }
    if !bundle.files.contains_key(&key) {
        return Some(format!(
            "{id}: missing {kind} file '{key}' in mod bundle"
        ));
    }
    None
}

fn mod_refusal_reason(bundle: &NativeModBundle, all_mod_ids: &HashSet<String>) -> Option<String> {
    let id = &bundle.manifest.id;
    let project = match parse_project(bundle, all_mod_ids) {
        Ok(p) => p,
        Err(err) => return Some(format!("Invalid Cargo.toml: {err}")),
    };

    for rel in bundle.files.keys() {
        if rel == ".cargo/config"
            || rel == ".cargo/config.toml"
            || rel.ends_with("/.cargo/config")
            || rel.ends_with("/.cargo/config.toml")
        {
            return Some(format!(
                "{id}: bundled Cargo configuration '{rel}' is not allowed in a native mod"
            ));
        }
    }

    let mod_crates: HashSet<String> = all_mod_ids.iter().map(|m| m.replace('-', "_")).collect();
    if let Some(err) =
        validate_crate_manifest(bundle, "", &project.cargo, all_mod_ids, &mod_crates, true)
    {
        return Some(err);
    }
    for sub in &project.local_subcrates {
        let sub_cargo = match parse_toml_from_bundle(bundle, &format!("{sub}/Cargo.toml")) {
            Ok(c) => c,
            Err(err) => return Some(format!("Invalid {sub}/Cargo.toml: {err}")),
        };
        if let Some(err) =
            validate_crate_manifest(bundle, sub, &sub_cargo, all_mod_ids, &mod_crates, false)
        {
            return Some(err);
        }
    }

    if let Some(bytes) = bundle.files.get(&project.lib_rel)
        && let Ok(source) = std::str::from_utf8(bytes)
        && source_forbids_unsafe(source)
    {
        return Some(format!(
            "{id}: its crate root forbids unsafe code, which the generated library entry needs; use #![deny(unsafe_code)] instead"
        ));
    }

    for m in &bundle.manifest.native.mixin_rows {
        if let Some(err) = validate_helper_path(bundle, "mixin helper", &m.helper) {
            return Some(err);
        }
    }
    for m in &bundle.manifest.native.module_rows {
        if let Some(err) = validate_helper_path(bundle, "support module", &m.source) {
            return Some(err);
        }
    }
    for l in &bundle.manifest.native.loop_rows {
        if let Some(err) = validate_helper_path(bundle, "loop helper", &l.helper) {
            return Some(err);
        }
    }
    for b in &bundle.manifest.native.bridge_rows {
        if !matches!(b.kind.as_str(), "GET" | "GET_MUT" | "SET" | "INVOKE") {
            return Some(format!(
                "{id}: unsupported bridge kind '{}' for '{}'",
                b.kind, b.id
            ));
        }
    }

    None
}

fn uses_json_mentions_game(bundle: &NativeModBundle) -> bool {
    bundle
        .files
        .get("uses.json")
        .is_some_and(|bytes| super::horizon_surface::uses_json_mentions_game(bytes))
}

/// Checks Horizon native mods using static manifest/Cargo inspection, nested `surface.json`
/// records, and `build-data.tar.xz` fingerprints without requiring an external Contract-2 tool.
pub fn check_horizon_mods(
    data_root: &Path,
    mods: &[NativeModBundle],
    sdk: &CachedSdk,
    cancel: &NativeBuildCancellation,
    console: &Arc<Mutex<LogBuffer>>,
) -> Result<CheckedReply> {
    cancel.check()?;
    let all_mod_ids: HashSet<String> = mods.iter().map(|m| m.manifest.id.clone()).collect();
    let refusals: Vec<Option<String>> = mods
        .iter()
        .map(|m| mod_refusal_reason(m, &all_mod_ids))
        .collect();

    let projects: Vec<Option<ParsedProject<'_>>> = mods
        .iter()
        .zip(refusals.iter())
        .map(|(m, r)| {
            if r.is_none() {
                parse_project(m, &all_mod_ids).ok()
            } else {
                None
            }
        })
        .collect();

    let need_surface = mods.iter().zip(refusals.iter()).any(|(m, refusal)| {
        refusal.is_none()
            && m.manifest.native.engine_commit != sdk.index.build.commit
            && m.files.contains_key("uses.json")
    });
    let need_build_data = mods
        .iter()
        .zip(projects.iter())
        .any(|(m, proj)| {
            let Some(p) = proj else { return false };
            m.manifest.native.engine_commit != sdk.index.build.commit
                && (mod_uses_game_code(m, p.uses_internals_dep) || uses_json_mentions_game(m))
        });

    let surface: Option<HorizonSurface> = if need_surface {
        push_log(
            console,
            LogLevel::Info,
            format!("Loading Horizon surface.json for {}...", sdk.index.build.commit),
        );
        let path = ensure_surface_file(sdk, cancel)?;
        let bytes = std::fs::read(&path)?;
        Some(parse_surface(&bytes)?)
    } else {
        None
    };

    let build_data = if need_build_data && sdk.index.assets.contains_key(BUILD_DATA_ASSET) {
        push_log(
            console,
            LogLevel::Info,
            format!("Loading Horizon build-data for {}...", sdk.index.build.commit),
        );
        let dir = ensure_build_data_dir(sdk, cancel)?;
        Some(load_build_data(&dir, Some(&sdk.index.build.commit))?)
    } else {
        None
    };
    let empty_fps = HashMap::new();
    let game_fps = build_data
        .as_ref()
        .map(|d| &d.game_fingerprints)
        .unwrap_or(&empty_fps);

    let mut rows = Vec::with_capacity(mods.len());
    let mut selected_route: Option<HorizonRoute> = None;
    for ((bundle, refusal), proj_opt) in mods.iter().zip(refusals).zip(projects) {
        if let Some(reason) = refusal {
            rows.push(CheckedMod {
                id: bundle.manifest.id.clone(),
                refusal: Some(reason),
                verdict: None,
                needs: None,
            });
            continue;
        }
        let proj = proj_opt.expect("non-refused mod parsed cleanly");
        let game_code = mod_uses_game_code(bundle, proj.uses_internals_dep);
        let verdict = if bundle.manifest.native.engine_commit == sdk.index.build.commit {
            CheckVerdict::MadeFor
        } else if game_code {
            let uses_raw_internals = proj.uses_internals_dep && bundle.manifest.internals.is_empty();
            if let Some(bd) = &build_data {
                evaluate_game_code_verdict(
                    data_root,
                    bundle,
                    uses_raw_internals,
                    sdk,
                    bd,
                    surface.as_ref(),
                    cancel,
                )
            } else {
                CheckVerdict::Exact {
                    made_for: bundle.manifest.native.engine_commit.clone(),
                    why: format!("target SDK is missing {BUILD_DATA_ASSET}"),
                }
            }
        } else if let Some(surf) = &surface {
            evaluate_uses_verdict(bundle, surf, game_fps)
        } else {
            CheckVerdict::Fits {
                made_for: bundle
                    .manifest
                    .native
                    .engine_commit
                    .chars()
                    .take(7)
                    .collect(),
            }
        };
        if verdict.is_usable() {
            let r = mod_route(&proj);
            selected_route = Some(selected_route.map_or(r, |cur| cur.max(r)));
        }
        rows.push(CheckedMod {
            id: bundle.manifest.id.clone(),
            refusal: None,
            verdict: Some(verdict),
            needs: None,
        });
    }

    Ok(CheckedReply {
        contract: Some(CONTRACT),
        route: selected_route.map(HorizonRoute::check_route),
        mods: rows,
    })
}

/// Computes the internal [`HorizonRoute`] required to compile `active_mods`.
pub fn select_horizon_route(active_mods: &[NativeModBundle]) -> Result<HorizonRoute> {
    let all_mod_ids: HashSet<String> = active_mods.iter().map(|m| m.manifest.id.clone()).collect();
    let mut route = HorizonRoute::Api;
    for bundle in active_mods {
        let project = parse_project(bundle, &all_mod_ids)?;
        route = route.max(mod_route(&project));
    }
    Ok(route)
}

fn dylib_name(crate_name: &str) -> String {
    format!(
        "{}{crate_name}{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    )
}

fn find_sdk_library(deps_dir: &Path, krate: &str) -> Result<PathBuf> {
    for ext in ["so", "dll", "dylib", "rlib"] {
        for name in [format!("lib{krate}.{ext}"), format!("{krate}.{ext}")] {
            let p = deps_dir.join(name);
            if p.is_file() {
                return Ok(p);
            }
        }
    }
    let prefix = format!("lib{krate}-");
    let exact_rmeta = format!("lib{krate}.rmeta");
    let entries: Vec<PathBuf> = std::fs::read_dir(deps_dir)
        .with_context(|| format!("Missing SDK deps directory {}", deps_dir.display()))?
        .flatten()
        .map(|e| e.path())
        .collect();
    for ext in [".so", ".dll", ".dylib", ".rmeta", ".rlib"] {
        let candidates: Vec<&PathBuf> = entries
            .iter()
            .filter(|p| {
                let fname = p.file_name().unwrap_or_default().to_string_lossy();
                (fname.starts_with(&prefix) && fname.ends_with(ext))
                    || (ext == ".rmeta" && fname == exact_rmeta)
            })
            .collect();
        match candidates.as_slice() {
            [only] => return Ok((*only).clone()),
            [] => continue,
            _ => bail!(
                "Horizon SDK has ambiguous '{ext}' files for '{krate}' in {}",
                deps_dir.display()
            ),
        }
    }
    bail!(
        "Horizon SDK has no library or metadata for '{krate}' in {}",
        deps_dir.display()
    )
}

fn find_sdk_library_in_dirs(dirs: &[PathBuf], krate: &str) -> Result<PathBuf> {
    let mut last_err = None;
    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        match find_sdk_library(dir, krate) {
            Ok(p) => return Ok(p),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        anyhow::anyhow!("Horizon SDK has no library or metadata for '{krate}'")
    }))
}

fn find_dynamic_std_library(toolchain: &ManagedToolchain) -> Result<PathBuf> {
    let dir = toolchain.target_libdir();
    std::fs::read_dir(&dir)
        .with_context(|| format!("Missing managed Rust target libdir {}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            (name.starts_with("libstd-") || name.starts_with("std-"))
                && [".so", ".dll", ".dylib"].iter().any(|ext| name.ends_with(ext))
        })
        .ok_or_else(|| anyhow::anyhow!("No dynamic Rust std library found in {}", dir.display()))
}

fn collect_runtime_libraries(
    toolchain: &ManagedToolchain,
    identity: &HorizonPrebuiltIdentity,
    runtime_dir: &Path,
) -> Result<Vec<PathBuf>> {
    let mut libs: Vec<PathBuf> = identity
        .slices
        .as_ref()
        .map(|s| s.runtime.as_slice())
        .unwrap_or(&[])
        .iter()
        .filter(|name| {
            name.starts_with("deps/")
                && [".so", ".dll", ".dylib"]
                    .iter()
                    .any(|suffix| name.ends_with(suffix))
        })
        .map(|name| runtime_dir.join(name))
        .collect();

    if libs.is_empty() {
        bail!("Horizon prebuilt identity lists no runtime shared libraries");
    }
    libs.push(find_dynamic_std_library(toolchain)?);
    if toolchain.target == WINDOWS_X64_TARGET
        && let Some(mingw) = toolchain.c_bin()
    {
        for name in ["libgcc_s_seh-1.dll", "libwinpthread-1.dll"] {
            let p = mingw.join(name);
            if !p.is_file() {
                bail!("Managed toolchain runtime library {} is missing", p.display());
            }
            libs.push(p);
        }
    }
    Ok(libs)
}

fn validate_entry_template(raw: &str) -> Result<()> {
    for marker in [
        "/* MOD_ENTRIES */",
        "/* MOD_SLOTS */",
        "/* BUILT_MODS */",
        "/* NATIVE_BUILD */",
        "/* MOD_REDIRECTS */",
    ] {
        if raw.matches(marker).count() != 1 {
            bail!("Horizon SDK {ENTRY_TEMPLATE} is missing expected marker {marker}");
        }
    }
    Ok(())
}

/// Renders the per-mod `__horizon_entry.rs` source exporting `horizon_native_build` and
/// `horizon_native_mod_v1` with Horizon's exact 4-token identity string.
pub fn render_horizon_entry(
    template: &str,
    commit: &str,
    mod_id: &str,
    version: &str,
    side: ModSide,
    rust_version: &str,
) -> Result<String> {
    validate_entry_template(template)?;
    let side_variant = match side {
        ModSide::Client => "Client",
        ModSide::Server => "Server",
        ModSide::Both => "Both",
    };
    let entry = format!("        {mod_id:?} => crate::hooks,\n");
    let built = format!(
        "    mod_api::__private::native::BuiltMod {{ id: {mod_id:?}, version: {version:?}, side: mod_api::Side::{side_variant} }},\n"
    );
    let identity = format!("{commit} {mod_id} {version} {rust_version}");
    Ok(template
        .replace("/* MOD_SLOTS */", "")
        .replace("/* MOD_ENTRIES */", &entry)
        .replace("/* BUILT_MODS */", &built)
        .replace("/* MOD_REDIRECTS */", "")
        .replace("/* NATIVE_BUILD */", &identity))
}

/// Topologically orders `mods` so every non-optional (and present optional) mod dependency
/// compiles before its dependents, returning errors on missing required deps or cycles.
pub fn topological_order_mods(mods: &[NativeModBundle]) -> Result<Vec<usize>> {
    let index_by_id: HashMap<&str, usize> = mods
        .iter()
        .enumerate()
        .map(|(i, m)| (m.manifest.id.as_str(), i))
        .collect();

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum State {
        Unvisited,
        Visiting,
        Visited,
    }

    fn visit(
        idx: usize,
        mods: &[NativeModBundle],
        index_by_id: &HashMap<&str, usize>,
        state: &mut [State],
        order: &mut Vec<usize>,
    ) -> Result<()> {
        match state[idx] {
            State::Visited => return Ok(()),
            State::Visiting => {
                bail!("Cyclic dependency detected involving native mod '{}'", mods[idx].manifest.id);
            }
            State::Unvisited => {}
        }
        state[idx] = State::Visiting;
        for dep in &mods[idx].manifest.dependencies {
            if let Some(&dep_idx) = index_by_id.get(dep.id.as_str()) {
                visit(dep_idx, mods, index_by_id, state, order)?;
            } else if !dep.optional {
                bail!(
                    "Native mod '{}' requires missing dependency '{}'",
                    mods[idx].manifest.id,
                    dep.id
                );
            }
        }
        state[idx] = State::Visited;
        order.push(idx);
        Ok(())
    }

    let mut state = vec![State::Unvisited; mods.len()];
    let mut order = Vec::with_capacity(mods.len());
    for i in 0..mods.len() {
        visit(i, mods, &index_by_id, &mut state, &mut order)?;
    }
    Ok(order)
}

fn verify_prebuilt_identity(
    runtime_dir: &Path,
    commit: &str,
    toolchain: &ManagedToolchain,
    target: NativeTarget,
) -> Result<HorizonPrebuiltIdentity> {
    let path = runtime_dir.join(PREBUILT_IDENTITY);
    let raw = std::fs::read_to_string(&path)
        .with_context(|| format!("Missing Horizon SDK identity file {}", path.display()))?;
    let id: HorizonPrebuiltIdentity =
        serde_json::from_str(&raw).with_context(|| format!("Invalid JSON in {}", path.display()))?;
    let expected_release = format!("release: {}", toolchain.rust_version);
    if id.commit != commit
        || id.target != toolchain.target
        || id.side != target.as_str()
        || !id.rustc.lines().any(|l| l.trim() == expected_release)
    {
        bail!(
            "Horizon prebuilt SDK mismatch: expected ({commit}, {}, {}, rust {}), got ({}, {}, {}, {})",
            toolchain.target,
            target.as_str(),
            toolchain.rust_version,
            id.commit,
            id.target,
            id.side,
            id.rustc.lines().next().unwrap_or_default()
        );
    }
    Ok(id)
}

fn tool_err(message: impl Into<String>, mod_id: Option<&str>) -> NativeToolError {
    NativeToolError {
        message: message.into(),
        blame: mod_id.map(|id| BuildBlame {
            mod_id: id.to_string(),
            kind: BlameKind::Compile,
        }),
    }
}

/// Attempts to attribute a `rustc` / `cargo` compilation failure in the Horizon Engine or
/// Registry route back to the owning native mod, including diagnostics inside synthesized
/// `patch-applied/horizon_patched*` crates where `horizon-mixins apply` inlined mod code.
fn attribute_horizon_compile_blame(
    stderr_msg: &str,
    workspace_root: &Path,
    projects: &[ParsedProject<'_>],
    patch_dir: Option<&Path>,
) -> Option<String> {
    if projects.is_empty() {
        return None;
    }

    // 1. Direct mod crate / local subcrate diagnostic path (`--> native-api/<mod_id>/...`).
    let locations = extract_rustc_diagnostic_locations(stderr_msg);
    for (raw_path, _) in &locations {
        let norm = raw_path.replace('\\', "/");
        if let Some(after) = norm
            .strip_prefix("native-api/")
            .or_else(|| norm.split_once("/native-api/").map(|(_, rest)| rest))
            && let Some(seg) = after.split('/').next()
            && let Some(proj) = projects.iter().find(|p| p.bundle.manifest.id == seg)
        {
            return Some(proj.bundle.manifest.id.clone());
        }
    }

    // 2. Direct `error: could not compile `<pkg>`` matching a mod package/crate/subcrate.
    for compiled_name in extract_failed_crate_names(stderr_msg) {
        let norm = compiled_name.replace('-', "_");
        if let Some(proj) = projects.iter().find(|p| {
            p.package_name == compiled_name
                || p.crate_name == compiled_name
                || p.crate_name == norm
                || p.bundle.manifest.id == compiled_name
                || p.local_subcrates.iter().any(|s| s == compiled_name || s.replace('-', "_") == norm)
        }) {
            return Some(proj.bundle.manifest.id.clone());
        }
    }

    // 3. Synthesized patch crate diagnostic (`patch-applied/<patch_crate>/...` or `horizon_patched*`).
    let mut is_patch_error = extract_failed_crate_names(stderr_msg)
        .iter()
        .any(|c| c.starts_with(horizon_patch::PATCH_CRATE_BASE));
    let mut matched_mods: BTreeSet<String> = BTreeSet::new();

    for (raw_path, line_opt) in &locations {
        let norm = raw_path.replace('\\', "/");
        let looks_patched = norm.contains("patch-applied/")
            || norm.contains(horizon_patch::PATCH_CRATE_BASE);
        if !looks_patched {
            continue;
        }
        is_patch_error = true;

        let resolved = resolve_diagnostic_path(raw_path, workspace_root, patch_dir);
        if let (Some(file_path), Some(line_no)) = (resolved, *line_opt)
            && let Ok(src) = std::fs::read_to_string(&file_path)
            && let Some(blamed) = attribute_patched_source_line(&src, line_no, projects)
        {
            matched_mods.insert(blamed);
        }
    }

    if matched_mods.len() == 1 {
        return matched_mods.into_iter().next();
    }

    // 4. Fallback when a patch crate failed and exactly one active mod injects game patches.
    if is_patch_error {
        let patch_mods: Vec<&ParsedProject<'_>> = projects
            .iter()
            .filter(|p| {
                let n = &p.bundle.manifest.native;
                !n.mixin_rows.is_empty()
                    || !n.module_rows.is_empty()
                    || !n.bridge_rows.is_empty()
                    || !n.loop_rows.is_empty()
            })
            .collect();
        if patch_mods.len() == 1 {
            return Some(patch_mods[0].bundle.manifest.id.clone());
        }
    }

    None
}

fn extract_rustc_diagnostic_locations(stderr_msg: &str) -> Vec<(String, Option<usize>)> {
    let mut out = Vec::new();
    for line in stderr_msg.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("-->") else {
            continue;
        };
        let loc = rest.trim();
        if loc.is_empty() {
            continue;
        }
        // Parse trailing `:line:col` safely even on Windows drive paths (`C:\...`).
        let mut parts = loc.rsplitn(3, ':');
        let col = parts.next().and_then(|s| s.parse::<usize>().ok());
        let line_no = parts.next().and_then(|s| s.parse::<usize>().ok());
        let file_part = parts.next();
        if let (Some(_), Some(ln), Some(fp)) = (col, line_no, file_part) {
            out.push((fp.to_string(), Some(ln)));
        } else {
            out.push((loc.to_string(), None));
        }
    }
    out
}

fn extract_failed_crate_names(stderr_msg: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let needle = "error: could not compile `";
    for line in stderr_msg.lines() {
        if let Some((_, after)) = line.split_once(needle)
            && let Some((name, _)) = after.split_once('`')
            && !name.is_empty()
        {
            out.push(name);
        }
    }
    out
}

fn resolve_diagnostic_path(
    raw_path: &str,
    workspace_root: &Path,
    patch_dir: Option<&Path>,
) -> Option<PathBuf> {
    let direct = PathBuf::from(raw_path);
    if direct.is_file() {
        return Some(direct);
    }
    let norm = raw_path.replace('\\', "/");
    let joined_ws = workspace_root.join(&norm);
    if joined_ws.is_file() {
        return Some(joined_ws);
    }
    if let Some(pdir) = patch_dir {
        if let Some((_, tail)) = norm.split_once("patch-applied/") {
            let candidate = pdir.join(tail);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        let candidate = pdir.join(&norm);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn attribute_patched_source_line(
    src: &str,
    line_no: usize,
    projects: &[ParsedProject<'_>],
) -> Option<String> {
    let lines: Vec<&str> = src.lines().collect();
    if line_no == 0 || lines.is_empty() {
        return None;
    }
    let idx = (line_no - 1).min(lines.len() - 1);

    // Walk backward to locate the enclosing `fn <name>` declaration.
    let mut fn_start = idx.saturating_sub(120);
    let mut enclosing_fn_name: Option<String> = None;
    for i in (0..=idx).rev() {
        if let Some(name) = parse_fn_decl_name(lines[i]) {
            fn_start = i;
            enclosing_fn_name = Some(name);
            break;
        }
    }
    let fn_end = (idx + 80).min(lines.len());
    let window = lines[fn_start..fn_end].join("\n");

    // First preference: unique mod crate reference inside the enclosing function body
    // (e.g. `mod_betterf3_port::...`).
    let mut by_crate_ref: Vec<&str> = Vec::new();
    for proj in projects {
        let needle = format!("{}::", proj.crate_name);
        if window.contains(&needle) {
            by_crate_ref.push(proj.bundle.manifest.id.as_str());
        }
    }
    if by_crate_ref.len() == 1 {
        return Some(by_crate_ref[0].to_string());
    }

    // Second preference: unique mod declaring a mixin/bridge/loop targeting this function.
    if let Some(fn_name) = enclosing_fn_name {
        let suffix = format!("::{fn_name}");
        let mut by_target: Vec<&str> = Vec::new();
        for proj in projects {
            let native = &proj.bundle.manifest.native;
            let hits = native
                .mixin_rows
                .iter()
                .any(|m| m.target == fn_name || m.target.ends_with(&suffix))
                || native
                    .bridge_rows
                    .iter()
                    .any(|b| b.target == fn_name || b.target.ends_with(&suffix))
                || native
                    .loop_rows
                    .iter()
                    .any(|l| l.loop_name == fn_name);
            if hits {
                by_target.push(proj.bundle.manifest.id.as_str());
            }
        }
        if by_target.len() == 1 {
            return Some(by_target[0].to_string());
        }
    }

    None
}

fn parse_fn_decl_name(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    // Skip comments and attributes.
    if trimmed.starts_with("//") || trimmed.starts_with('#') {
        return None;
    }
    let after_fn = trimmed
        .strip_prefix("fn ")
        .or_else(|| trimmed.split_once(" fn ").map(|(_, r)| r))?;
    let name: String = after_fn
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}


fn resolve_mod_dep_aliases(mod_deps: &[ModDepUse], dep_id: &str) -> BTreeSet<String> {
    let dep_norm = dep_id.replace('-', "_");
    let mut aliases: BTreeSet<String> = mod_deps
        .iter()
        .filter(|md| md.package == dep_id || md.package.replace('-', "_") == dep_norm)
        .map(|md| md.alias.clone())
        .collect();
    if aliases.is_empty() {
        aliases.insert(dep_norm);
    }
    aliases
}

/// Compiles API-only Horizon native mods directly with the managed pinned `rustc` against the
/// unpacked SDK `runtime/` and `api/` slices.
#[allow(clippy::too_many_arguments)]
pub fn build_horizon_api_mods(
    toolchain: &ManagedToolchain,
    work_dir: &Path,
    cargo_home: &Path,
    tmp_dir: &Path,
    package: &SdkPackagePaths,
    active_mods: &[NativeModBundle],
    commit: &str,
    mixins_rev: &str,
    target: NativeTarget,
    cancel: &NativeBuildCancellation,
    on_mod: &dyn Fn(&str, usize, usize),
    console: &Arc<Mutex<LogBuffer>>,
) -> std::result::Result<BuiltArtifact, NativeToolError> {
    if let Err(e) = cancel.check() {
        return Err(tool_err(e.to_string(), None));
    }

    let identity = verify_prebuilt_identity(&package.runtime, commit, toolchain, target)
        .map_err(|e| tool_err(e.to_string(), None))?;
    let template_path = package.api.join(ENTRY_TEMPLATE);
    let template = std::fs::read_to_string(&template_path)
        .with_context(|| format!("Missing Horizon SDK entry template {}", template_path.display()))
        .map_err(|e| tool_err(e.to_string(), None))?;
    validate_entry_template(&template).map_err(|e| tool_err(e.to_string(), None))?;

    let order = topological_order_mods(active_mods).map_err(|e| tool_err(e.to_string(), None))?;
    let all_mod_ids: HashSet<String> = active_mods.iter().map(|m| m.manifest.id.clone()).collect();
    let mut projects = Vec::with_capacity(active_mods.len());
    for bundle in active_mods {
        let project = parse_project(bundle, &all_mod_ids)
            .map_err(|e| tool_err(e.to_string(), Some(&bundle.manifest.id)))?;
        projects.push(project);
    }

    let runtime_deps = package.runtime.join("deps");
    let api_deps = package.api.join("deps");
    let api_host = package.api.join("host");
    let mod_api_lib = find_sdk_library(&runtime_deps, "mod_api")
        .or_else(|_| find_sdk_library(&api_deps, "mod_api"))
        .map_err(|e| tool_err(e.to_string(), None))?;
    let mod_vocab_lib = find_sdk_library(&runtime_deps, "mod_vocab")
        .map_err(|e| tool_err(e.to_string(), None))?;
    let needs_points = projects
        .iter()
        .any(|p| p.sdk_deps.iter().any(|d| d.library == "mod_points"));
    let mod_points_lib = if needs_points {
        Some(
            find_sdk_library(&runtime_deps, "mod_points")
                .or_else(|_| find_sdk_library(&api_deps, "mod_points"))
                .map_err(|e| tool_err(e.to_string(), None))?,
        )
    } else {
        None
    };

    // Guard against dylib filename collisions with runtime deps or other active mods.
    let mut used_names = HashSet::new();
    used_names.insert(dylib_name("horizon_patch").to_ascii_lowercase());
    if let Ok(entries) = std::fs::read_dir(&runtime_deps) {
        for entry in entries.flatten() {
            used_names.insert(entry.file_name().to_string_lossy().to_ascii_lowercase());
        }
    }
    for project in &projects {
        let fname = dylib_name(&project.crate_name);
        if !used_names.insert(fname.to_ascii_lowercase()) {
            return Err(tool_err(
                format!(
                    "Native mod '{}' produces reserved or duplicate library filename '{fname}'",
                    project.bundle.manifest.id
                ),
                Some(&project.bundle.manifest.id),
            ));
        }
    }

    let out = work_dir.join("horizon-api");
    let staged_root = out.join("staged");
    if staged_root.exists() {
        let _ = std::fs::remove_dir_all(&staged_root);
    }
    std::fs::create_dir_all(&out).map_err(|e| tool_err(e.to_string(), None))?;

    let mut compiled_dylibs: HashMap<&str, PathBuf> = HashMap::new();
    let mut records = Vec::with_capacity(order.len());
    let mut ordered_ids = Vec::with_capacity(order.len());
    let mut mod_paths = Vec::with_capacity(order.len());

    for (pos, &idx) in order.iter().enumerate() {
        if let Err(e) = cancel.check() {
            return Err(tool_err(e.to_string(), None));
        }
        let project = &projects[idx];
        let id = project.bundle.manifest.id.as_str();
        let version = project.bundle.manifest.version.as_str();
        on_mod(id, pos + 1, order.len());
        push_log(
            console,
            LogLevel::Info,
            format!("Compiling Horizon native mod '{id}' v{version} ({}/{})...", pos + 1, order.len()),
        );

        let staged_dir = staged_root.join(id);
        stage_bundle_to(project.bundle, &staged_dir, None)
            .map_err(|e| tool_err(e.to_string(), Some(id)))?;

        let safe_lib_rel = normalize_and_validate_lib_rel(&project.lib_rel, project.bundle)
            .map_err(|e| tool_err(e.to_string(), Some(id)))?;
        let source_path = staged_dir.join(&safe_lib_rel);
        if !source_path.starts_with(&staged_dir) {
            return Err(tool_err(
                format!("{id}: crate root '{}' escapes staging directory", safe_lib_rel),
                Some(id),
            ));
        }
        let mut root_src = std::fs::read_to_string(&source_path)
            .with_context(|| format!("Missing crate root '{}' for mod '{id}'", safe_lib_rel))
            .map_err(|e| tool_err(e.to_string(), Some(id)))?;
        if source_forbids_unsafe(&root_src) {
            return Err(tool_err(
                format!("{id}: crate root forbids unsafe code; use #![deny(unsafe_code)] instead"),
                Some(id),
            ));
        }

        let entry_src = render_horizon_entry(
            &template,
            commit,
            id,
            version,
            project.bundle.manifest.side,
            &toolchain.rust_version,
        )
        .map_err(|e| tool_err(e.to_string(), Some(id)))?;
        std::fs::write(source_path.with_file_name("__horizon_entry.rs"), entry_src)
            .map_err(|e| tool_err(e.to_string(), Some(id)))?;
        root_src.push_str(
            "\n#[allow(unsafe_code)]\n#[path = \"__horizon_entry.rs\"] mod __horizon_entry;\n",
        );
        std::fs::write(&source_path, root_src)
            .map_err(|e| tool_err(e.to_string(), Some(id)))?;

        let mut cmd = toolchain.configure_command(&toolchain.rustc(), cargo_home, tmp_dir);
        apply_cargo_pkg_env(&mut cmd, project, &staged_dir);
        cmd.args([
            "--edition",
            &project.edition,
            "-C",
            "prefer-dynamic",
            "-C",
            "opt-level=3",
        ]);
        if cfg!(target_os = "linux") {
            cmd.arg("-C").arg("link-arg=-Wl,-rpath,$ORIGIN");
        } else if cfg!(target_os = "macos") {
            cmd.arg("-C").arg("link-arg=-Wl,-rpath,@loader_path");
        }
        for search_dir in [&api_deps, &api_host, &runtime_deps, &out] {
            cmd.arg("-L")
                .arg(format!("dependency={}", search_dir.display()));
        }
        cmd.args(["--crate-type", "dylib", "--crate-name", &project.crate_name])
            .arg("-C")
            .arg(format!("metadata={id}"))
            .arg("--extern")
            .arg(format!("mod_api={}", mod_api_lib.display()))
            .arg("--extern")
            .arg(format!("mod_vocab={}", mod_vocab_lib.display()));

        for dep in &project.sdk_deps {
            let lib_path = match dep.library {
                "mod_api" => &mod_api_lib,
                "mod_points" => match &mod_points_lib {
                    Some(p) => p,
                    None => continue,
                },
                _ => continue,
            };
            if dep.alias != "mod_api" && dep.alias != "mod_vocab" {
                cmd.arg("--extern")
                    .arg(format!("{}={}", dep.alias, lib_path.display()));
            }
        }

        for dep in &project.bundle.manifest.dependencies {
            if let Some(dep_path) = compiled_dylibs.get(dep.id.as_str()) {
                for alias in resolve_mod_dep_aliases(&project.mod_deps, &dep.id) {
                    cmd.arg("--extern")
                        .arg(format!("{alias}={}", dep_path.display()));
                }
                if dep.optional {
                    cmd.arg("--cfg")
                        .arg(format!("feature=\"{}\"", dep.id));
                }
            }
        }

        cmd.arg("--out-dir")
            .arg(&out)
            .arg(&source_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| tool_err(format!("Failed to launch rustc for '{id}': {e}"), Some(id)))?;
        let _pid_guard = cancel
            .track_pid(child.id())
            .map_err(|e| tool_err(e.to_string(), Some(id)))?;

        let stderr_handle = child.stderr.take().map(|stderr| {
            let log_ref = Arc::clone(console);
            std::thread::spawn(move || -> Vec<String> {
                let mut tail = Vec::new();
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if !line.trim().is_empty() {
                        push_log(&log_ref, LogLevel::Warn, line.clone());
                        tail.push(line);
                        if tail.len() > 20 {
                            tail.remove(0);
                        }
                    }
                }
                tail
            })
        });
        let status = child
            .wait()
            .map_err(|e| tool_err(format!("Failed waiting for rustc on '{id}': {e}"), Some(id)))?;
        let stderr_tail = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        if !status.success() {
            let snippet = if stderr_tail.is_empty() {
                format!("rustc exited with status {status}")
            } else {
                stderr_tail.join("\n")
            };
            return Err(tool_err(
                format!("Failed compiling '{id}' with rustc:\n{snippet}"),
                Some(id),
            ));
        }

        let file_name = dylib_name(&project.crate_name);
        let dylib_path = out.join(&file_name);
        if !dylib_path.is_file() {
            return Err(tool_err(
                format!("rustc succeeded for '{id}', but output '{}' was not created", dylib_path.display()),
                Some(id),
            ));
        }
        let sha256 = sha256_file(&dylib_path).map_err(|e| tool_err(e.to_string(), Some(id)))?;
        records.push(LibraryRecord {
            file: file_name,
            sha256,
            kind: LibraryKind::Mod,
            mod_id: id.to_string(),
            identity: format!("{commit} {id} {version} {}", toolchain.rust_version),
        });
        compiled_dylibs.insert(id, dylib_path.clone());
        ordered_ids.push(id.to_string());
        mod_paths.push(dylib_path);
    }

    let mut libraries = collect_runtime_libraries(toolchain, &identity, &package.runtime)
        .map_err(|e| tool_err(e.to_string(), None))?;
    libraries.extend(mod_paths);

    let bin_dir = package.runtime.join("bin");
    let client_name = if cfg!(target_os = "windows") {
        "horizon-client.exe"
    } else {
        "horizon-client"
    };
    let server_name = if cfg!(target_os = "windows") {
        "horizon-server.exe"
    } else {
        "horizon-server"
    };
    let binary = match target {
        NativeTarget::Server if bin_dir.join(server_name).is_file() => bin_dir.join(server_name),
        _ => bin_dir.join(client_name),
    };
    if !binary.is_file() {
        return Err(tool_err(
            format!("Horizon prebuilt binary not found at {}", binary.display()),
            None,
        ));
    }

    Ok(BuiltArtifact {
        route: CheckRoute::PrebuiltApi,
        binary,
        libraries,
        packages: Vec::new(),
        records,
        mods: ordered_ids,
        internals: BTreeMap::new(),
        mixins: mixins_rev.to_string(),
    })
}

// ================================================================================================
// SDK joining, patch entry rendering, Engine route, Registry route & RUSTC_WRAPPER
// ================================================================================================

fn find_prebuilt_binary(base_dir: &Path, target: NativeTarget) -> Result<PathBuf> {
    let bin_dir = base_dir.join("bin");
    let client_name = if cfg!(target_os = "windows") {
        "horizon-client.exe"
    } else {
        "horizon-client"
    };
    let server_name = if cfg!(target_os = "windows") {
        "horizon-server.exe"
    } else {
        "horizon-server"
    };
    let binary = match target {
        NativeTarget::Server if bin_dir.join(server_name).is_file() => bin_dir.join(server_name),
        _ => bin_dir.join(client_name),
    };
    if !binary.is_file() {
        bail!("Horizon prebuilt binary not found at {}", binary.display());
    }
    Ok(binary)
}

fn find_entry_template(package: &SdkPackagePaths, joined: &Path) -> Result<String> {
    let candidates = [package.api.join(ENTRY_TEMPLATE), joined.join(ENTRY_TEMPLATE)];
    for p in &candidates {
        if p.is_file() {
            let tpl = std::fs::read_to_string(p)
                .with_context(|| format!("Failed reading Horizon SDK template {}", p.display()))?;
            validate_entry_template(&tpl)?;
            return Ok(tpl);
        }
    }
    bail!(
        "Missing Horizon SDK entry template {ENTRY_TEMPLATE} under {}",
        package.api.display()
    )
}

/// Renders `horizon_patch`'s `lib.rs` from `native_mod_entry.rs.template` using Horizon's
/// 4-token identity string (`"<commit> horizon_patch 0 <rust_version>"`).
pub fn render_horizon_patch_entry(
    template: &str,
    commit: &str,
    rust_version: &str,
    patch_crate_names: &[String],
    installs: &[String],
) -> Result<String> {
    validate_entry_template(template)?;
    let redirects: String = installs
        .iter()
        .map(|call| format!("        {call},\n"))
        .collect();
    let identity = format!("{commit} horizon_patch 0 {rust_version}");
    let mut out = template
        .replace("/* MOD_SLOTS */", "")
        .replace("/* MOD_ENTRIES */", "")
        .replace("/* BUILT_MODS */", "")
        .replace("/* MOD_REDIRECTS */", &redirects)
        .replace("/* NATIVE_BUILD */", &identity);
    out.push_str("\nextern crate horizon_mod_host as _;\n");
    for name in patch_crate_names {
        out.push_str(&format!("extern crate {name} as _;\n"));
    }
    Ok(out)
}

fn copy_or_link_file(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if dst.exists() {
        let src_meta = std::fs::metadata(src)?;
        let dst_meta = std::fs::metadata(dst)?;
        if src_meta.len() != dst_meta.len() || sha256_file(src)? != sha256_file(dst)? {
            bail!(
                "Conflicting SDK slice file at {} (differs from {})",
                dst.display(),
                src.display()
            );
        }
        return Ok(());
    }
    if std::fs::hard_link(src, dst).is_err() {
        std::fs::copy(src, dst)?;
    }
    Ok(())
}

fn merge_dir_recursive(src_root: &Path, cur: &Path, dst_root: &Path) -> Result<()> {
    for entry in std::fs::read_dir(cur)
        .with_context(|| format!("Failed reading SDK slice directory {}", cur.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            bail!("Refusing symlink inside Horizon SDK slice: {}", path.display());
        }
        let rel = path.strip_prefix(src_root)?;
        let dst = dst_root.join(rel);
        if meta.is_dir() {
            std::fs::create_dir_all(&dst)?;
            merge_dir_recursive(src_root, &path, dst_root)?;
        } else if meta.is_file() {
            copy_or_link_file(&path, &dst)?;
        }
    }
    Ok(())
}

/// Joins `runtime/`, `api/`, and `engine/` SDK slices into `work_dir/prebuilt-package/` using
/// hard-links (falling back to copies), failing if two slices disagree on a file.
pub fn join_sdk_package(package: &SdkPackagePaths, work_dir: &Path) -> Result<PathBuf> {
    let dest = work_dir.join("prebuilt-package");
    let stamp_path = dest.join(".join-stamp");
    let mut hasher = Sha256::new();
    for slice in [&package.runtime, &package.api, &package.engine] {
        hasher.update(slice.to_string_lossy().as_bytes());
        hasher.update(b"\n");
        let id_file = slice.join(PREBUILT_IDENTITY);
        if id_file.is_file() {
            hasher.update(sha256_file(&id_file)?.as_bytes());
        }
        hasher.update(b"\0");
    }
    let stamp = crate::security::encode_hex_lower(&hasher.finalize());
    if dest.is_dir() && std::fs::read_to_string(&stamp_path).ok().as_deref() == Some(stamp.as_str())
    {
        return Ok(dest);
    }
    if dest.exists() {
        std::fs::remove_dir_all(&dest)?;
    }
    std::fs::create_dir_all(&dest)?;
    for slice in [&package.runtime, &package.api, &package.engine] {
        if slice.is_dir() {
            merge_dir_recursive(slice, slice, &dest)?;
        }
    }
    std::fs::write(&stamp_path, stamp)?;
    Ok(dest)
}

fn sdk_search_dirs(package: &SdkPackagePaths, joined: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for cand in [
        joined.join("deps"),
        joined.join("host"),
        package.engine.join("deps"),
        package.engine.join("host"),
        package.api.join("deps"),
        package.api.join("host"),
        package.runtime.join("deps"),
    ] {
        if cand.is_dir() && !dirs.contains(&cand) {
            dirs.push(cand);
        }
    }
    dirs
}

fn check_dylib_collisions(runtime_deps: &Path, projects: &[ParsedProject<'_>]) -> Result<()> {
    let mut used_names = HashSet::new();
    used_names.insert(dylib_name("horizon_patch").to_ascii_lowercase());
    if let Ok(entries) = std::fs::read_dir(runtime_deps) {
        for entry in entries.flatten() {
            used_names.insert(entry.file_name().to_string_lossy().to_ascii_lowercase());
        }
    }
    for project in projects {
        let fname = dylib_name(&project.crate_name);
        if !used_names.insert(fname.to_ascii_lowercase()) {
            bail!(
                "Native mod '{}' produces reserved or duplicate library filename '{fname}'",
                project.bundle.manifest.id
            );
        }
    }
    Ok(())
}

fn add_rpath_flag(args: &mut Vec<String>) {
    if cfg!(target_os = "linux") {
        args.push("-C".into());
        args.push("link-arg=-Wl,--disable-new-dtags".into());
        args.push("-C".into());
        args.push("link-arg=-Wl,-rpath,$ORIGIN".into());
    } else if cfg!(target_os = "macos") {
        args.push("-C".into());
        args.push("link-arg=-Wl,-rpath,@loader_path".into());
    }
}

fn run_command_streaming(
    mut cmd: std::process::Command,
    label: &str,
    mod_id: Option<&str>,
    cancel: &NativeBuildCancellation,
    console: &Arc<Mutex<LogBuffer>>,
) -> std::result::Result<(), NativeToolError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| tool_err(format!("Failed to launch {label}: {e}"), mod_id))?;
    let _pid_guard = cancel
        .track_pid(child.id())
        .map_err(|e| tool_err(e.to_string(), mod_id))?;

    let stderr_handle = child.stderr.take().map(|stderr| {
        let log_ref = Arc::clone(console);
        std::thread::spawn(move || -> Vec<String> {
            let mut tail = Vec::new();
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    push_log(&log_ref, LogLevel::Warn, line.clone());
                    tail.push(line);
                    if tail.len() > 30 {
                        tail.remove(0);
                    }
                }
            }
            tail
        })
    });
    let stdout_handle = child.stdout.take().map(|stdout| {
        let log_ref = Arc::clone(console);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    push_log(&log_ref, LogLevel::Info, line);
                }
            }
        })
    });
    let status = child
        .wait()
        .map_err(|e| tool_err(format!("Failed waiting for {label}: {e}"), mod_id))?;
    let _ = stdout_handle.and_then(|h| h.join().ok());
    let tail = stderr_handle.and_then(|h| h.join().ok()).unwrap_or_default();
    if !status.success() {
        let snippet = if tail.is_empty() {
            format!("{label} exited with status {status}")
        } else {
            tail.join("\n")
        };
        return Err(tool_err(format!("{label} failed:\n{snippet}"), mod_id));
    }
    Ok(())
}

fn write_argfile(path: &Path, args: &[String]) -> Result<()> {
    let mut out = String::new();
    for arg in args {
        if arg.contains(['\n', '\r']) {
            bail!("Argument file entry cannot contain newline characters");
        }
        out.push_str(arg);
        out.push('\n');
    }
    std::fs::write(path, out)?;
    Ok(())
}

fn load_sdk_build_data(
    sdk: &CachedSdk,
    cancel: &NativeBuildCancellation,
    console: &Arc<Mutex<LogBuffer>>,
) -> Result<super::horizon_surface::BuildData> {
    push_log(
        console,
        LogLevel::Info,
        format!("Loading Horizon build-data for {}...", sdk.index.build.commit),
    );
    let dir = ensure_build_data_dir(sdk, cancel)?;
    load_build_data(&dir, Some(&sdk.index.build.commit))
}

fn collect_sdk_facade_externs(
    search_dirs: &[PathBuf],
    identity: &HorizonPrebuiltIdentity,
    console: &Arc<Mutex<LogBuffer>>,
) -> Result<BTreeMap<String, PathBuf>> {
    let mut externs = BTreeMap::new();
    for core in ["mod_api", "mod_vocab", "horizon_client", "mod_points", "horizon_mod_host"] {
        if let Ok(p) = find_sdk_library_in_dirs(search_dirs, core) {
            externs.insert(core.to_string(), p);
        }
    }
    for krate in &identity.facade_crates {
        let norm = krate.replace('-', "_");
        if externs.contains_key(&norm) {
            continue;
        }
        match find_sdk_library_in_dirs(search_dirs, &norm) {
            Ok(p) => {
                externs.insert(norm, p);
            }
            Err(err) => {
                push_log(
                    console,
                    LogLevel::Warn,
                    format!("SDK facade crate '{krate}' could not be resolved: {err}"),
                );
            }
        }
    }
    Ok(externs)
}

/// Compiles Horizon native mods that use mixins/modules/bridges/loops/internals without external
/// crates.io deps or local subcrates directly with the managed `rustc` and `horizon-mixins`.
#[allow(clippy::too_many_arguments)]
pub fn build_horizon_engine_mods(
    data_root: &Path,
    toolchain: &ManagedToolchain,
    work_dir: &Path,
    cargo_home: &Path,
    tmp_dir: &Path,
    sdk: &CachedSdk,
    package: &SdkPackagePaths,
    active_mods: &[NativeModBundle],
    target: NativeTarget,
    cancel: &NativeBuildCancellation,
    on_mod: &dyn Fn(&str, usize, usize),
    console: &Arc<Mutex<LogBuffer>>,
) -> std::result::Result<BuiltArtifact, NativeToolError> {
    if let Err(e) = cancel.check() {
        return Err(tool_err(e.to_string(), None));
    }
    let commit = sdk.index.build.commit.as_str();
    let mixins_rev = sdk.index.mixins.rev.as_str();
    let identity = verify_prebuilt_identity(&package.runtime, commit, toolchain, target)
        .map_err(|e| tool_err(e.to_string(), None))?;
    let joined = join_sdk_package(package, work_dir).map_err(|e| tool_err(e.to_string(), None))?;
    let template =
        find_entry_template(package, &joined).map_err(|e| tool_err(e.to_string(), None))?;
    let order = topological_order_mods(active_mods).map_err(|e| tool_err(e.to_string(), None))?;
    let all_mod_ids: HashSet<String> = active_mods.iter().map(|m| m.manifest.id.clone()).collect();
    let mut projects = Vec::with_capacity(active_mods.len());
    for bundle in active_mods {
        let project = parse_project(bundle, &all_mod_ids)
            .map_err(|e| tool_err(e.to_string(), Some(&bundle.manifest.id)))?;
        projects.push(project);
    }
    let search_dirs = sdk_search_dirs(package, &joined);
    let runtime_deps = package.runtime.join("deps");
    check_dylib_collisions(&runtime_deps, &projects).map_err(|e| tool_err(e.to_string(), None))?;

    let sdk_externs =
        collect_sdk_facade_externs(&search_dirs, &identity, console).map_err(|e| tool_err(e.to_string(), None))?;
    let mod_api_lib = sdk_externs
        .get("mod_api")
        .cloned()
        .ok_or_else(|| tool_err("Horizon SDK is missing mod_api library", None))?;
    let mod_vocab_lib = sdk_externs
        .get("mod_vocab")
        .cloned()
        .ok_or_else(|| tool_err("Horizon SDK is missing mod_vocab library", None))?;
    let mod_points_lib = sdk_externs.get("mod_points").cloned();

    let need_build_data = projects.iter().any(|p| mod_uses_game_code(p.bundle, p.uses_internals_dep));
    let build_data = if need_build_data {
        Some(load_sdk_build_data(sdk, cancel, console).map_err(|e| tool_err(e.to_string(), None))?)
    } else {
        None
    };

    let out = work_dir.join("horizon-engine");
    let staged_root = out.join("staged");
    if out.exists() {
        let _ = std::fs::remove_dir_all(&out);
    }
    std::fs::create_dir_all(&staged_root).map_err(|e| tool_err(e.to_string(), None))?;

    // Build per-mod `internals` rlibs where `[[internals]]` are declared.
    let mut internals_rlibs: HashMap<String, PathBuf> = HashMap::new();
    for project in &projects {
        let id = &project.bundle.manifest.id;
        if project.bundle.manifest.internals.is_empty() && !project.uses_internals_dep {
            continue;
        }
        let bd = build_data
            .as_ref()
            .ok_or_else(|| tool_err(format!("{id} requires build-data.tar.xz for internals"), Some(id)))?;
        let facade = horizon_patch::generate_internals_facade(
            &bd.internals,
            id,
            &project.bundle.manifest.internals,
        )
        .map_err(|e| tool_err(e.to_string(), Some(id)))?;
        let int_dir = staged_root.join(format!("__internals_{id}"));
        std::fs::create_dir_all(&int_dir).map_err(|e| tool_err(e.to_string(), Some(id)))?;
        let int_rs = int_dir.join("lib.rs");
        std::fs::write(&int_rs, &facade.source).map_err(|e| tool_err(e.to_string(), Some(id)))?;
        let rlib_path = out.join(format!("libhorizon_internals_{id}.rlib"));
        let mut cmd = toolchain.configure_command(&toolchain.rustc(), cargo_home, tmp_dir);
        let mut args = vec![
            "--edition".into(),
            "2024".into(),
            "-C".into(),
            "prefer-dynamic".into(),
            "-C".into(),
            "opt-level=3".into(),
            "--crate-type".into(),
            "rlib".into(),
            "--crate-name".into(),
            "internals".into(),
            "-C".into(),
            format!("metadata=internals_{id}"),
            "-o".into(),
            rlib_path.to_string_lossy().to_string(),
        ];
        for dir in &search_dirs {
            args.push("-L".into());
            args.push(format!("dependency={}", dir.display()));
        }
        for krate in &facade.crates {
            let norm = krate.replace('-', "_");
            let lib = sdk_externs
                .get(&norm)
                .cloned()
                .or_else(|| find_sdk_library_in_dirs(&search_dirs, &norm).ok())
                .ok_or_else(|| {
                    tool_err(format!("{id}: internals crate '{norm}' not found in SDK"), Some(id))
                })?;
            args.push("--extern".into());
            args.push(format!("{norm}={}", lib.display()));
        }
        args.push(int_rs.to_string_lossy().to_string());
        cmd.args(&args);
        run_command_streaming(cmd, &format!("rustc internals for '{id}'"), Some(id), cancel, console)?;
        internals_rlibs.insert(id.clone(), rlib_path);
    }

    let mut compiled_dylibs: HashMap<&str, PathBuf> = HashMap::new();
    let mut records = Vec::new();
    let mut ordered_ids = Vec::new();
    let mut mod_paths = Vec::new();

    for (pos, &idx) in order.iter().enumerate() {
        if let Err(e) = cancel.check() {
            return Err(tool_err(e.to_string(), None));
        }
        let project = &projects[idx];
        let id = project.bundle.manifest.id.as_str();
        let version = project.bundle.manifest.version.as_str();
        on_mod(id, pos + 1, order.len());
        push_log(
            console,
            LogLevel::Info,
            format!("Compiling Horizon mod '{id}' v{version} ({}/{})...", pos + 1, order.len()),
        );

        let staged_dir = staged_root.join(id);
        stage_bundle_to(project.bundle, &staged_dir, None)
            .map_err(|e| tool_err(e.to_string(), Some(id)))?;
        let source_path = staged_dir.join(&project.lib_rel);
        let mut root_src = std::fs::read_to_string(&source_path)
            .map_err(|e| tool_err(format!("Missing '{}' for '{id}': {e}", project.lib_rel), Some(id)))?;
        let entry_src = render_horizon_entry(
            &template,
            commit,
            id,
            version,
            project.bundle.manifest.side,
            &toolchain.rust_version,
        )
        .map_err(|e| tool_err(e.to_string(), Some(id)))?;
        std::fs::write(source_path.with_file_name("__horizon_entry.rs"), entry_src)
            .map_err(|e| tool_err(e.to_string(), Some(id)))?;
        root_src.push_str(
            "\n#[allow(unsafe_code)]\n#[path = \"__horizon_entry.rs\"] mod __horizon_entry;\n",
        );
        std::fs::write(&source_path, root_src).map_err(|e| tool_err(e.to_string(), Some(id)))?;

        let mut cmd = toolchain.configure_command(&toolchain.rustc(), cargo_home, tmp_dir);
        apply_cargo_pkg_env(&mut cmd, project, &staged_dir);
        let mut args = vec![
            "--edition".into(),
            project.edition.clone(),
            "-C".into(),
            "prefer-dynamic".into(),
            "-C".into(),
            "opt-level=3".into(),
        ];
        add_rpath_flag(&mut args);
        for dir in &search_dirs {
            args.push("-L".into());
            args.push(format!("dependency={}", dir.display()));
        }
        args.push("-L".into());
        args.push(format!("dependency={}", out.display()));
        let native_dir = joined.join("native");
        if native_dir.is_dir() {
            args.push("-L".into());
            args.push(format!("native={}", native_dir.display()));
        }
        args.extend([
            "--crate-type".into(),
            "dylib".into(),
            "--crate-name".into(),
            project.crate_name.clone(),
            "-C".into(),
            format!("metadata={id}"),
            "--extern".into(),
            format!("mod_api={}", mod_api_lib.display()),
            "--extern".into(),
            format!("mod_vocab={}", mod_vocab_lib.display()),
        ]);
        for dep in &project.sdk_deps {
            let lib = match dep.library {
                "mod_api" => &mod_api_lib,
                "mod_points" => match &mod_points_lib {
                    Some(p) => p,
                    None => continue,
                },
                _ => continue,
            };
            if dep.alias != "mod_api" && dep.alias != "mod_vocab" {
                args.push("--extern".into());
                args.push(format!("{}={}", dep.alias, lib.display()));
            }
        }
        if let Some(int_rlib) = internals_rlibs.get(id) {
            let mut int_aliases = BTreeSet::new();
            for deps in dependency_tables(&project.cargo) {
                for (k, v) in deps {
                    if is_internals_package(dep_package_name(k, v)) {
                        int_aliases.insert(k.replace('-', "_"));
                    }
                }
            }
            if int_aliases.is_empty() {
                int_aliases.insert("internals".into());
            }
            for alias in int_aliases {
                args.push("--extern".into());
                args.push(format!("{alias}={}", int_rlib.display()));
            }
        }
        for dep in &project.bundle.manifest.dependencies {
            if let Some(dep_path) = compiled_dylibs.get(dep.id.as_str()) {
                for alias in resolve_mod_dep_aliases(&project.mod_deps, &dep.id) {
                    args.push("--extern".into());
                    args.push(format!("{alias}={}", dep_path.display()));
                }
                if dep.optional {
                    args.push("--cfg".into());
                    args.push(format!("feature=\"{}\"", dep.id));
                }
            }
        }
        args.extend([
            "--out-dir".into(),
            out.to_string_lossy().to_string(),
            source_path.to_string_lossy().to_string(),
        ]);
        cmd.args(&args);
        run_command_streaming(cmd, &format!("rustc '{id}'"), Some(id), cancel, console)?;

        let file_name = dylib_name(&project.crate_name);
        let dylib_path = out.join(&file_name);
        if !dylib_path.is_file() {
            return Err(tool_err(
                format!("rustc succeeded for '{id}', but '{}' was missing", dylib_path.display()),
                Some(id),
            ));
        }
        let sha256 = sha256_file(&dylib_path).map_err(|e| tool_err(e.to_string(), Some(id)))?;
        records.push(LibraryRecord {
            file: file_name,
            sha256,
            kind: LibraryKind::Mod,
            mod_id: id.to_string(),
            identity: format!("{commit} {id} {version} {}", toolchain.rust_version),
        });
        compiled_dylibs.insert(id, dylib_path.clone());
        ordered_ids.push(id.to_string());
        mod_paths.push(dylib_path);
    }

    // Prepare and compile generated patch crates + `libhorizon_patch`.
    let patch_opt = if let Some(bd) = &build_data {
        prepare_patched_crates(
            data_root,
            toolchain,
            cargo_home,
            tmp_dir,
            commit,
            mixins_rev,
            &bd.functions,
            &bd.loops,
            active_mods,
            &out.join("fnr"),
            cancel,
            console,
        )
        .map_err(|e| tool_err(e.to_string(), None))?
    } else {
        None
    };

    if let Some(patch) = patch_opt {
        let mut patch_rlibs: Vec<(String, PathBuf)> = Vec::new();
        let mut extern_args = Vec::new();
        for (name, path) in &sdk_externs {
            extern_args.push("--extern".into());
            extern_args.push(format!("{name}={}", path.display()));
        }
        for project in &projects {
            if let Some(path) = compiled_dylibs.get(project.bundle.manifest.id.as_str()) {
                extern_args.push("--extern".into());
                extern_args.push(format!("{}={}", project.crate_name, path.display()));
            }
        }
        let externs_file = out.join("patch-externs.args");
        write_argfile(&externs_file, &extern_args).map_err(|e| tool_err(e.to_string(), None))?;

        for crate_name in &patch.crate_names {
            let src = patch.dir.join(crate_name).join("src/lib.rs");
            let rlib_path = out.join(format!("lib{crate_name}.rlib"));
            let mut cmd = toolchain.configure_command(&toolchain.rustc(), cargo_home, tmp_dir);
            let mut args = vec![
                "--edition".into(),
                "2024".into(),
                "-C".into(),
                "prefer-dynamic".into(),
                "-C".into(),
                "opt-level=3".into(),
                "--crate-type".into(),
                "rlib".into(),
                "--crate-name".into(),
                crate_name.clone(),
                "-o".into(),
                rlib_path.to_string_lossy().to_string(),
            ];
            for feat in &identity.game_features {
                args.push("--cfg".into());
                args.push(format!("feature=\"{feat}\""));
            }
            for dir in &search_dirs {
                args.push("-L".into());
                args.push(format!("dependency={}", dir.display()));
            }
            args.push("-L".into());
            args.push(format!("dependency={}", out.display()));
            args.push(format!("@{}", externs_file.display()));
            args.push(src.to_string_lossy().to_string());
            cmd.args(&args);
            if let Err(mut err) = run_command_streaming(
                cmd,
                &format!("rustc patch crate '{crate_name}'"),
                None,
                cancel,
                console,
            ) {
                if err.blame.is_none()
                    && let Some(blamed) = attribute_horizon_compile_blame(
                        &err.message,
                        &patch.dir,
                        &projects,
                        Some(&patch.dir),
                    )
                {
                    err.blame = Some(BuildBlame {
                        mod_id: blamed,
                        kind: BlameKind::Compile,
                    });
                }
                return Err(err);
            }
            patch_rlibs.push((crate_name.clone(), rlib_path));
        }

        let patch_entry = render_horizon_patch_entry(
            &template,
            commit,
            &toolchain.rust_version,
            &patch.crate_names,
            &patch.installs,
        )
        .map_err(|e| tool_err(e.to_string(), None))?;
        let patch_rs = out.join("horizon_patch.rs");
        std::fs::write(&patch_rs, patch_entry).map_err(|e| tool_err(e.to_string(), None))?;
        let mut cmd = toolchain.configure_command(&toolchain.rustc(), cargo_home, tmp_dir);
        let mut args = vec![
            "--edition".into(),
            "2024".into(),
            "-C".into(),
            "prefer-dynamic".into(),
            "-C".into(),
            "opt-level=3".into(),
            "--crate-type".into(),
            "dylib".into(),
            "--crate-name".into(),
            "horizon_patch".into(),
        ];
        add_rpath_flag(&mut args);
        for dir in &search_dirs {
            args.push("-L".into());
            args.push(format!("dependency={}", dir.display()));
        }
        args.push("-L".into());
        args.push(format!("dependency={}", out.display()));
        let native_dir = joined.join("native");
        if native_dir.is_dir() {
            args.push("-L".into());
            args.push(format!("native={}", native_dir.display()));
        }
        args.push(format!("@{}", externs_file.display()));
        for (name, rlib) in &patch_rlibs {
            args.push("--extern".into());
            args.push(format!("{name}={}", rlib.display()));
        }
        args.extend([
            "--out-dir".into(),
            out.to_string_lossy().to_string(),
            patch_rs.to_string_lossy().to_string(),
        ]);
        cmd.args(&args);
        run_command_streaming(cmd, "rustc horizon_patch", None, cancel, console)?;

        let patch_file = dylib_name("horizon_patch");
        let patch_path = out.join(&patch_file);
        if !patch_path.is_file() {
            return Err(tool_err(
                format!("rustc succeeded for horizon_patch, but '{}' was missing", patch_path.display()),
                None,
            ));
        }
        let sha256 = sha256_file(&patch_path).map_err(|e| tool_err(e.to_string(), None))?;
        records.push(LibraryRecord {
            file: patch_file,
            sha256,
            kind: LibraryKind::Patch,
            mod_id: "horizon_patch".into(),
            identity: format!("{commit} horizon_patch 0 {}", toolchain.rust_version),
        });
        mod_paths.push(patch_path);
    }

    let mut libraries = collect_runtime_libraries(toolchain, &identity, &package.runtime)
        .map_err(|e| tool_err(e.to_string(), None))?;
    libraries.extend(mod_paths);
    let binary = find_prebuilt_binary(&joined, target).map_err(|e| tool_err(e.to_string(), None))?;

    Ok(BuiltArtifact {
        route: CheckRoute::Prebuilt,
        binary,
        libraries,
        packages: Vec::new(),
        records,
        mods: ordered_ids,
        internals: BTreeMap::new(),
        mixins: mixins_rev.to_string(),
    })
}

// ================================================================================================
// Escaped-TSV RUSTC_WRAPPER plan (shared by in-process wrapper & fallback std-only adapter binary)
// ================================================================================================

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RustcPlan {
    rustc: PathBuf,
    target: String,
    search_dirs: Vec<PathBuf>,
    native_dirs: Vec<PathBuf>,
    crates: BTreeMap<String, Vec<(String, PathBuf)>>,
}

fn esc_tsv(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn unesc_tsv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

impl RustcPlan {
    fn to_tsv(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("R\t{}\n", esc_tsv(&self.rustc.to_string_lossy())));
        out.push_str(&format!("T\t{}\n", esc_tsv(&self.target)));
        for d in &self.search_dirs {
            out.push_str(&format!("L\t{}\n", esc_tsv(&d.to_string_lossy())));
        }
        for d in &self.native_dirs {
            out.push_str(&format!("N\t{}\n", esc_tsv(&d.to_string_lossy())));
        }
        for (dir, externs) in &self.crates {
            out.push_str(&format!("D\t{}\n", esc_tsv(dir)));
            for (alias, path) in externs {
                out.push_str(&format!(
                    "C\t{}\t{}\t{}\n",
                    esc_tsv(dir),
                    esc_tsv(alias),
                    esc_tsv(&path.to_string_lossy())
                ));
            }
        }
        out
    }

    fn from_tsv(text: &str) -> Result<Self> {
        let mut plan = Self::default();
        for line in text.lines() {
            if line.is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split('\t').collect();
            match parts.as_slice() {
                ["R", p] => plan.rustc = PathBuf::from(unesc_tsv(p)),
                ["T", t] => plan.target = unesc_tsv(t),
                ["L", d] => plan.search_dirs.push(PathBuf::from(unesc_tsv(d))),
                ["N", d] => plan.native_dirs.push(PathBuf::from(unesc_tsv(d))),
                ["D", dir] => {
                    plan.crates.entry(unesc_tsv(dir)).or_default();
                }
                ["C", dir, alias, path] => {
                    plan.crates
                        .entry(unesc_tsv(dir))
                        .or_default()
                        .push((unesc_tsv(alias), PathBuf::from(unesc_tsv(path))));
                }
                _ => bail!("Malformed line in rustc plan: {line}"),
            }
        }
        Ok(plan)
    }

    fn register_crate(&mut self, dir: &Path, externs: Vec<(String, PathBuf)>) -> Result<()> {
        let canon = std::fs::canonicalize(dir)
            .with_context(|| format!("Failed to canonicalize {}", dir.display()))?;
        let key = canon.to_string_lossy().to_string();
        let entry = self.crates.entry(key).or_default();
        for (alias, path) in externs {
            if !entry.iter().any(|(a, _)| a == &alias) {
                entry.push((alias, path));
            }
        }
        Ok(())
    }

    fn expand_args(raw: &[String]) -> Vec<String> {
        let mut out = Vec::with_capacity(raw.len());
        for arg in raw {
            if let Some(file) = arg.strip_prefix('@')
                && let Ok(text) = std::fs::read_to_string(file)
            {
                for line in text.lines() {
                    if !line.is_empty() {
                        out.push(line.to_string());
                    }
                }
            } else {
                out.push(arg.clone());
            }
        }
        out
    }

    fn rewrite_args(
        &self,
        manifest_dir: Option<&Path>,
        raw_args: &[String],
    ) -> Option<(Vec<String>, Option<PathBuf>)> {
        let dir = manifest_dir?;
        let canon = std::fs::canonicalize(dir).ok()?;
        let externs = self.crates.get(&canon.to_string_lossy().to_string())?;

        let expanded = Self::expand_args(raw_args);
        let mut target_arg: Option<&str> = None;
        let mut crate_name: Option<&str> = None;
        let mut is_proc_macro = false;
        let mut existing_externs = HashSet::new();

        let mut i = 0;
        while i < expanded.len() {
            match expanded[i].as_str() {
                "--target" => {
                    target_arg = expanded.get(i + 1).map(String::as_str);
                    i += 2;
                }
                s if s.starts_with("--target=") => {
                    target_arg = s.strip_prefix("--target=");
                    i += 1;
                }
                "--crate-type" => {
                    if let Some(val) = expanded.get(i + 1)
                        && val.split(',').any(|t| t == "proc-macro")
                    {
                        is_proc_macro = true;
                    }
                    i += 2;
                }
                s if s.starts_with("--crate-type=") => {
                    if s["--crate-type=".len()..]
                        .split(',')
                        .any(|t| t == "proc-macro")
                    {
                        is_proc_macro = true;
                    }
                    i += 1;
                }
                "--crate-name" => {
                    crate_name = expanded.get(i + 1).map(String::as_str);
                    i += 2;
                }
                s if s.starts_with("--crate-name=") => {
                    crate_name = s.strip_prefix("--crate-name=");
                    i += 1;
                }
                "--extern" => {
                    if let Some(val) = expanded.get(i + 1) {
                        let name = val.split_once('=').map_or(val.as_str(), |(n, _)| n);
                        existing_externs.insert(name.to_string());
                    }
                    i += 2;
                }
                s if s.starts_with("--extern=") => {
                    let val = &s["--extern=".len()..];
                    let name = val.split_once('=').map_or(val, |(n, _)| n);
                    existing_externs.insert(name.to_string());
                    i += 1;
                }
                _ => i += 1,
            }
        }

        if is_proc_macro {
            return None;
        }
        if crate_name.is_some_and(|n| n.starts_with("build_script_")) {
            return None;
        }
        if target_arg != Some(self.target.as_str()) {
            return None;
        }

        let mut extra = Vec::new();
        for d in &self.search_dirs {
            extra.push("-L".into());
            extra.push(format!("dependency={}", d.display()));
        }
        for d in &self.native_dirs {
            extra.push("-L".into());
            extra.push(format!("native={}", d.display()));
        }
        extra.push("-C".into());
        extra.push("prefer-dynamic".into());
        add_rpath_flag(&mut extra);
        for (alias, path) in externs {
            if !existing_externs.contains(alias) {
                extra.push("--extern".into());
                extra.push(format!("{alias}={}", path.display()));
            }
        }

        let mut hasher = Sha256::new();
        hasher.update(canon.to_string_lossy().as_bytes());
        hasher.update(crate_name.unwrap_or("").as_bytes());
        let tag = &crate::security::encode_hex_lower(&hasher.finalize())[..12];
        let argfile = std::env::temp_dir().join(format!("hrw-{}-{tag}.args", std::process::id()));
        if write_argfile(&argfile, &extra).is_err() {
            return None;
        }
        let mut final_args = raw_args.to_vec();
        final_args.push(format!("@{}", argfile.display()));
        Some((final_args, Some(argfile)))
    }
}

/// Entry hook invoked at the start of `launcher-cli` and `launcher-ui` `main()`.
/// When spawned by Cargo as `RUSTC_WRAPPER` with `HORIZON_NATIVE_RUSTC_PLAN` set, injects SDK
/// search paths, `-C prefer-dynamic`, rpath, and `--extern` bindings and returns the exit code.
pub fn maybe_run_rustc_wrapper() -> Option<i32> {
    ADAPTER_REGISTERED.store(true, Ordering::Release);
    let plan_path = std::env::var_os(HORIZON_RUSTC_PLAN_ENV)?;
    let raw_args: Vec<String> = std::env::args().skip(2).collect();
    let code = (|| -> Result<i32> {
        let plan_text = std::fs::read_to_string(&plan_path)
            .with_context(|| format!("Failed reading rustc plan {}", Path::new(&plan_path).display()))?;
        let plan = RustcPlan::from_tsv(&plan_text)?;
        let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
        let (final_args, temp_argfile) = match plan.rewrite_args(manifest_dir.as_deref(), &raw_args) {
            Some(pair) => pair,
            None => (raw_args.clone(), None),
        };
        let status = std::process::Command::new(&plan.rustc)
            .args(&final_args)
            .env_remove(HORIZON_RUSTC_PLAN_ENV)
            .status()
            .with_context(|| format!("Failed executing rustc at {}", plan.rustc.display()))?;
        if let Some(file) = temp_argfile {
            let _ = std::fs::remove_file(file);
        }
        Ok(status.code().unwrap_or(1))
    })();
    match code {
        Ok(c) => Some(c),
        Err(err) => {
            eprintln!("horizon-rustc-wrapper error: {err:#}");
            Some(1)
        }
    }
}

const FALLBACK_ADAPTER_SRC: &str = r#"
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

fn unesc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('\\') => out.push('\\'),
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some(o) => { out.push('\\'); out.push(o); }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn expand(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for a in raw {
        if let Some(f) = a.strip_prefix('@') {
            if let Ok(txt) = std::fs::read_to_string(f) {
                for l in txt.lines() {
                    if !l.is_empty() { out.push(l.to_string()); }
                }
                continue;
            }
        }
        out.push(a.clone());
    }
    out
}

fn main() {
    let plan_path = match std::env::var_os("HORIZON_NATIVE_RUSTC_PLAN") {
        Some(p) => p,
        None => std::process::exit(1),
    };
    let text = std::fs::read_to_string(&plan_path).expect("read plan");
    let mut rustc = PathBuf::new();
    let mut target = String::new();
    let mut search = Vec::new();
    let mut native = Vec::new();
    let mut crates: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for line in text.lines() {
        let p: Vec<&str> = line.split('\t').collect();
        match p.as_slice() {
            ["R", v] => rustc = PathBuf::from(unesc(v)),
            ["T", v] => target = unesc(v),
            ["L", v] => search.push(unesc(v)),
            ["N", v] => native.push(unesc(v)),
            ["D", d] => { crates.entry(unesc(d)).or_default(); }
            ["C", d, a, v] => crates.entry(unesc(d)).or_default().push((unesc(a), unesc(v))),
            _ => {}
        }
    }
    let raw: Vec<String> = std::env::args().skip(2).collect();
    let mut extra_file: Option<PathBuf> = None;
    let mut final_args = raw.clone();
    if let Some(dir) = std::env::var_os("CARGO_MANIFEST_DIR") {
        if let Ok(canon) = std::fs::canonicalize(Path::new(&dir)) {
            if let Some(exts) = crates.get(&canon.to_string_lossy().to_string()) {
                let exp = expand(&raw);
                let mut tgt: Option<&str> = None;
                let mut cname: Option<&str> = None;
                let mut pm = false;
                let mut seen = HashSet::new();
                let mut i = 0;
                while i < exp.len() {
                    let s = exp[i].as_str();
                    if s == "--target" { tgt = exp.get(i+1).map(String::as_str); i += 2; }
                    else if let Some(v) = s.strip_prefix("--target=") { tgt = Some(v); i += 1; }
                    else if s == "--crate-type" {
                        if exp.get(i+1).is_some_and(|v| v.split(',').any(|t| t == "proc-macro")) { pm = true; }
                        i += 2;
                    } else if let Some(v) = s.strip_prefix("--crate-type=") {
                        if v.split(',').any(|t| t == "proc-macro") { pm = true; }
                        i += 1;
                    } else if s == "--crate-name" { cname = exp.get(i+1).map(String::as_str); i += 2; }
                    else if let Some(v) = s.strip_prefix("--crate-name=") { cname = Some(v); i += 1; }
                    else if s == "--extern" {
                        if let Some(v) = exp.get(i+1) { seen.insert(v.split_once('=').map_or(v.as_str(), |(n,_)| n).to_string()); }
                        i += 2;
                    } else if let Some(v) = s.strip_prefix("--extern=") {
                        seen.insert(v.split_once('=').map_or(v, |(n,_)| n).to_string()); i += 1;
                    } else { i += 1; }
                }
                if !pm && !cname.is_some_and(|n| n.starts_with("build_script_")) && tgt == Some(target.as_str()) {
                    let mut lines = Vec::new();
                    for d in &search { lines.push("-L".into()); lines.push(format!("dependency={d}")); }
                    for d in &native { lines.push("-L".into()); lines.push(format!("native={d}")); }
                    lines.push("-C".into());
                    lines.push("prefer-dynamic".into());
                    if cfg!(target_os = "linux") {
                        lines.push("-C".into());
                        lines.push("link-arg=-Wl,--disable-new-dtags".into());
                        lines.push("-C".into());
                        lines.push("link-arg=-Wl,-rpath,$ORIGIN".into());
                    } else if cfg!(target_os = "macos") {
                        lines.push("-C".into());
                        lines.push("link-arg=-Wl,-rpath,@loader_path".into());
                    }
                    for (a, p) in exts {
                        if !seen.contains(a) { lines.push("--extern".into()); lines.push(format!("{a}={p}")); }
                    }
                    let mut body = String::new();
                    for l in &lines {
                        body.push_str(l);
                        body.push('\n');
                    }
                    let af = std::env::temp_dir().join(format!("hrw-fb-{}.args", std::process::id()));
                    let _ = std::fs::write(&af, body);
                    final_args.push(format!("@{}", af.display()));
                    extra_file = Some(af);
                }
            }
        }
    }
    let st = Command::new(&rustc).args(&final_args).env_remove("HORIZON_NATIVE_RUSTC_PLAN").status().expect("run rustc");
    if let Some(af) = extra_file { let _ = std::fs::remove_file(af); }
    std::process::exit(st.code().unwrap_or(1));
}
"#;

fn ensure_rustc_wrapper_binary(
    toolchain: &ManagedToolchain,
    work_dir: &Path,
    cargo_home: &Path,
    tmp_dir: &Path,
    cancel: &NativeBuildCancellation,
    console: &Arc<Mutex<LogBuffer>>,
) -> Result<PathBuf> {
    if ADAPTER_REGISTERED.load(Ordering::Acquire) {
        return std::env::current_exe().context("Failed resolving current executable path");
    }
    if let Some(env_bin) = std::env::var_os(HORIZON_RUSTC_ADAPTER_ENV) {
        let p = PathBuf::from(env_bin);
        if p.is_file() {
            return Ok(p);
        }
    }
    let exe_name = if cfg!(target_os = "windows") {
        "horizon-rustc-adapter.exe"
    } else {
        "horizon-rustc-adapter"
    };
    let bin = work_dir.join(exe_name);
    let stamp = work_dir.join(".horizon-rustc-adapter.stamp");
    let expected = format!(
        "{}-{}",
        toolchain.rust_version,
        crate::security::sha256_bytes(FALLBACK_ADAPTER_SRC.as_bytes())
    );
    if bin.is_file() && std::fs::read_to_string(&stamp).ok().as_deref() == Some(expected.as_str()) {
        return Ok(bin);
    }
    let src = work_dir.join("horizon-rustc-adapter.rs");
    std::fs::write(&src, FALLBACK_ADAPTER_SRC)?;
    let mut cmd = toolchain.configure_command(&toolchain.rustc(), cargo_home, tmp_dir);
    cmd.args(["--edition", "2021", "-O", "-o"])
        .arg(&bin)
        .arg(&src);
    run_command_streaming(cmd, "compile horizon-rustc-adapter", None, cancel, console)
        .map_err(|e| anyhow::anyhow!("{}", e.message))?;
    ensure_executable_permissions(&bin);
    std::fs::write(&stamp, expected)?;
    let _ = std::fs::remove_file(&src);
    Ok(bin)
}

fn rel_path_unix(from_dir: &Path, to_path: &Path) -> String {
    let from_clean = super::tool::strip_verbatim_prefix(from_dir);
    let to_clean = super::tool::strip_verbatim_prefix(to_path);
    let from_parts: Vec<Component<'_>> = from_clean.components().collect();
    let to_parts: Vec<Component<'_>> = to_clean.components().collect();
    let mut common = 0;
    while common < from_parts.len()
        && common < to_parts.len()
        && from_parts[common] == to_parts[common]
    {
        common += 1;
    }
    let mut rel = PathBuf::new();
    for _ in common..from_parts.len() {
        rel.push("..");
    }
    for part in &to_parts[common..] {
        rel.push(part.as_os_str());
    }
    let s = rel.to_string_lossy().replace('\\', "/");
    if s.is_empty() { ".".into() } else { s }
}

fn resolve_registry_patch_paths(val: &mut toml::Value, joined: &Path) {
    match val {
        toml::Value::Table(tbl) => {
            if let Some(toml::Value::String(p)) = tbl.get_mut("path") {
                let candidate = Path::new(p.as_str());
                if candidate.is_relative() {
                    let resolved = super::tool::strip_verbatim_prefix(&joined.join(candidate));
                    *p = resolved.to_string_lossy().replace('\\', "/");
                }
            }
            for (_, v) in tbl.iter_mut() {
                resolve_registry_patch_paths(v, joined);
            }
        }
        toml::Value::Array(arr) => {
            for v in arr {
                resolve_registry_patch_paths(v, joined);
            }
        }
        _ => {}
    }
}

fn enable_active_optional_mod_features(
    doc: &mut toml::Table,
    active_opt_mod_deps: &[(String, String)],
    manifest_opt_active_ids: &[String],
) {
    let has_manifest_feat = doc
        .get("features")
        .and_then(toml::Value::as_table)
        .is_some_and(|ft| manifest_opt_active_ids.iter().any(|id| ft.contains_key(id)));
    if active_opt_mod_deps.is_empty() && !has_manifest_feat {
        return;
    }
    let features_val = doc
        .entry("features")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let Some(features_tbl) = features_val.as_table_mut() else {
        return;
    };
    let mut to_enable: BTreeSet<String> = BTreeSet::new();
    for (dep_id, key) in active_opt_mod_deps {
        let dep_syntax = format!("dep:{key}");
        let weak_prefix = format!("{key}?/");
        let uses_dep_syntax = features_tbl.iter().any(|(_, v)| {
            v.as_array().is_some_and(|arr| {
                arr.iter()
                    .filter_map(toml::Value::as_str)
                    .any(|s| s == dep_syntax || s.starts_with(&weak_prefix))
            })
        });
        if features_tbl.contains_key(dep_id) {
            to_enable.insert(dep_id.clone());
            if dep_id != key && !uses_dep_syntax {
                let already_refs = features_tbl
                    .get(dep_id)
                    .and_then(toml::Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter()
                            .filter_map(toml::Value::as_str)
                            .any(|s| s == key || s == dep_syntax)
                    });
                if !already_refs {
                    to_enable.insert(key.clone());
                }
            }
        } else if key == dep_id {
            if !uses_dep_syntax {
                to_enable.insert(key.clone());
            } else {
                features_tbl.insert(
                    dep_id.clone(),
                    toml::Value::Array(vec![toml::Value::String(dep_syntax)]),
                );
                to_enable.insert(dep_id.clone());
            }
        } else if features_tbl.contains_key(key) || !uses_dep_syntax {
            features_tbl.insert(
                dep_id.clone(),
                toml::Value::Array(vec![toml::Value::String(key.clone())]),
            );
            to_enable.insert(dep_id.clone());
        } else {
            features_tbl.insert(
                dep_id.clone(),
                toml::Value::Array(vec![toml::Value::String(dep_syntax)]),
            );
            to_enable.insert(dep_id.clone());
        }
    }
    for dep_id in manifest_opt_active_ids {
        if features_tbl.contains_key(dep_id) {
            to_enable.insert(dep_id.clone());
        }
    }
    if to_enable.is_empty() {
        return;
    }
    let default_val = features_tbl
        .entry("default")
        .or_insert_with(|| toml::Value::Array(Vec::new()));
    if let Some(default_arr) = default_val.as_array_mut() {
        for feat in to_enable {
            if !default_arr.iter().any(|v| v.as_str() == Some(feat.as_str())) {
                default_arr.push(toml::Value::String(feat));
            }
        }
    }
}

/// Rewrites a staged crate's `Cargo.toml` in place for the shared Cargo workspace, stripping
/// SDK deps (recording them for `RUSTC_WRAPPER`) and rewriting inter-mod/internals deps.
#[allow(clippy::too_many_arguments)]
fn rewrite_staged_cargo_toml(
    crate_dir: &Path,
    mod_stage_root: &Path,
    rel_prefix: &str,
    bundle: &NativeModBundle,
    is_root: bool,
    all_mod_ids: &HashSet<String>,
    mod_pkg_by_id: &HashMap<String, (String, String, PathBuf)>,
    internals_dir_by_mod: &HashMap<String, (String, PathBuf)>,
    sdk_externs: &BTreeMap<String, PathBuf>,
    plan: &mut RustcPlan,
    visited_dirs: &mut HashSet<PathBuf>,
) -> Result<()> {
    let canon_dir = std::fs::canonicalize(crate_dir)
        .with_context(|| format!("Failed canonicalizing {}", crate_dir.display()))?;
    if !canon_dir.starts_with(mod_stage_root) {
        bail!(
            "Refusing to rewrite manifest outside mod staging directory: {}",
            canon_dir.display()
        );
    }
    let cargo_path = canon_dir.join("Cargo.toml");
    if !visited_dirs.insert(canon_dir.clone()) {
        return Ok(());
    }
    let raw = std::fs::read_to_string(&cargo_path)?;
    let mut doc: toml::Table = raw
        .parse()
        .with_context(|| format!("Invalid TOML in {}", cargo_path.display()))?;
    for section in ["workspace", "profile", "dev-dependencies", "dev_dependencies", "build-dependencies"] {
        doc.remove(section);
    }

    let mod_crates: HashSet<String> = all_mod_ids.iter().map(|m| m.replace('-', "_")).collect();
    let mut recorded_externs: Vec<(String, PathBuf)> = Vec::new();
    if is_root {
        for core in ["mod_api", "mod_vocab"] {
            if let Some(p) = sdk_externs.get(core) {
                recorded_externs.push((core.to_string(), p.clone()));
            }
        }
    }

    let mut subcrate_dirs: Vec<(PathBuf, String)> = Vec::new();
    let mut active_opt_mod_deps: Vec<(String, String)> = Vec::new();
    let mut rewrite_dep_table = |deps: &mut toml::Table| -> Result<()> {
        let keys: Vec<String> = deps.keys().cloned().collect();
        for key in keys {
            let Some(val) = deps.get(&key).cloned() else {
                continue;
            };
            let pkg = dep_package_name(&key, &val).to_string();
            if let Some(lib_name) = sdk_library_name(&pkg) {
                let alias = if key == pkg {
                    lib_name.to_string()
                } else {
                    key.replace('-', "_")
                };
                if let Some(path) = sdk_externs.get(lib_name) {
                    recorded_externs.push((alias, path.clone()));
                }
                deps.remove(&key);
                continue;
            }
            if is_internals_package(&pkg) {
                if let Some((int_pkg, int_dir)) = internals_dir_by_mod.get(&bundle.manifest.id) {
                    let mut tbl = toml::Table::new();
                    tbl.insert("path".into(), toml::Value::String(rel_path_unix(&canon_dir, int_dir)));
                    tbl.insert("package".into(), toml::Value::String(int_pkg.clone()));
                    deps.insert(key, toml::Value::Table(tbl));
                } else {
                    deps.remove(&key);
                }
                continue;
            }
            if is_mod_id_match(&pkg, &key, all_mod_ids, &mod_crates) {
                let target_entry = mod_pkg_by_id
                    .get_key_value(&pkg)
                    .or_else(|| mod_pkg_by_id.get_key_value(&key))
                    .or_else(|| {
                        let norm = pkg.replace('-', "_");
                        mod_pkg_by_id
                            .iter()
                            .find(|(id, _)| id.replace('-', "_") == norm)
                    });
                if let Some((dep_id, (dep_pkg_name, _, dep_dir))) = target_entry {
                    let mut tbl = toml::Table::new();
                    tbl.insert("path".into(), toml::Value::String(rel_path_unix(&canon_dir, dep_dir)));
                    tbl.insert("package".into(), toml::Value::String(dep_pkg_name.clone()));
                    let mut merged_features: BTreeSet<String> = BTreeSet::new();
                    if let Some(old_tbl) = val.as_table() {
                        if let Some(opt) = old_tbl.get("optional") {
                            if opt.as_bool() == Some(true) {
                                active_opt_mod_deps.push((dep_id.clone(), key.clone()));
                            }
                            tbl.insert("optional".into(), opt.clone());
                        }
                        if let Some(df) = old_tbl.get("default-features") {
                            tbl.insert("default-features".into(), df.clone());
                        }
                        if let Some(arr) = old_tbl.get("features").and_then(toml::Value::as_array) {
                            for item in arr.iter().filter_map(toml::Value::as_str) {
                                merged_features.insert(item.to_string());
                            }
                        }
                    }
                    if let Some(mf) = bundle.manifest.dependency_features.get(dep_id) {
                        if !mf.default_features {
                            tbl.insert("default-features".into(), toml::Value::Boolean(false));
                        }
                        for f in &mf.features {
                            merged_features.insert(f.clone());
                        }
                    }
                    if !merged_features.is_empty() {
                        tbl.insert(
                            "features".into(),
                            toml::Value::Array(
                                merged_features
                                    .into_iter()
                                    .map(toml::Value::String)
                                    .collect(),
                            ),
                        );
                    }
                    deps.insert(key, toml::Value::Table(tbl));
                }
                continue;
            }
            if let Some(raw_sub) = val
                .as_table()
                .and_then(|t| t.get("path"))
                .and_then(toml::Value::as_str)
                && let Some(sub_rel) = normalize_subcrate_dir(rel_prefix, raw_sub)
                && bundle.files.contains_key(&format!("{sub_rel}/Cargo.toml"))
            {
                let sub_abs = mod_stage_root.join(&sub_rel);
                let canon_sub = std::fs::canonicalize(&sub_abs).with_context(|| {
                    format!(
                        "Failed canonicalizing local subcrate '{}' for '{}'",
                        sub_rel, bundle.manifest.id
                    )
                })?;
                if !canon_sub.starts_with(mod_stage_root) {
                    bail!(
                        "Local subcrate '{}' escapes staging directory for '{}'",
                        raw_sub,
                        bundle.manifest.id
                    );
                }
                if let Some(tbl) = deps.get_mut(&key).and_then(toml::Value::as_table_mut) {
                    tbl.insert(
                        "path".into(),
                        toml::Value::String(rel_path_unix(&canon_dir, &canon_sub)),
                    );
                }
                subcrate_dirs.push((canon_sub, sub_rel));
            }
        }
        Ok(())
    };

    if let Some(deps) = doc.get_mut("dependencies").and_then(toml::Value::as_table_mut) {
        rewrite_dep_table(deps)?;
    }
    if let Some(targets) = doc.get_mut("target").and_then(toml::Value::as_table_mut) {
        for (_, table) in targets.iter_mut() {
            if let Some(deps) = table
                .as_table_mut()
                .and_then(|t| t.get_mut("dependencies"))
                .and_then(toml::Value::as_table_mut)
            {
                rewrite_dep_table(deps)?;
            }
        }
    }

    let manifest_opt_active_ids: Vec<String> = if is_root {
        bundle
            .manifest
            .dependencies
            .iter()
            .filter(|d| d.optional && mod_pkg_by_id.contains_key(&d.id))
            .map(|d| d.id.clone())
            .collect()
    } else {
        Vec::new()
    };
    enable_active_optional_mod_features(&mut doc, &active_opt_mod_deps, &manifest_opt_active_ids);

    if is_root {
        let lib_entry = doc
            .entry("lib")
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        if let Some(lib_tbl) = lib_entry.as_table_mut() {
            lib_tbl.insert(
                "crate-type".into(),
                toml::Value::Array(vec![toml::Value::String("dylib".into())]),
            );
        }
    }

    std::fs::write(&cargo_path, toml::to_string(&doc)?)?;
    plan.register_crate(&canon_dir, recorded_externs)?;

    for (sub_abs, sub_rel) in subcrate_dirs {
        rewrite_staged_cargo_toml(
            &sub_abs,
            mod_stage_root,
            &sub_rel,
            bundle,
            false,
            all_mod_ids,
            mod_pkg_by_id,
            internals_dir_by_mod,
            sdk_externs,
            plan,
            visited_dirs,
        )?;
    }
    Ok(())
}

/// Compiles Horizon native mods requiring external crates.io dependencies, local path subcrates,
/// or Cargo features inside a single staged workspace using Cargo + `RUSTC_WRAPPER`.
#[allow(clippy::too_many_arguments)]
pub fn build_horizon_registry_mods(
    data_root: &Path,
    toolchain: &ManagedToolchain,
    work_dir: &Path,
    cargo_home: &Path,
    tmp_dir: &Path,
    sdk: &CachedSdk,
    package: &SdkPackagePaths,
    active_mods: &[NativeModBundle],
    target: NativeTarget,
    cancel: &NativeBuildCancellation,
    on_mod: &dyn Fn(&str, usize, usize),
    console: &Arc<Mutex<LogBuffer>>,
) -> std::result::Result<BuiltArtifact, NativeToolError> {
    if let Err(e) = cancel.check() {
        return Err(tool_err(e.to_string(), None));
    }
    let commit = sdk.index.build.commit.as_str();
    let mixins_rev = sdk.index.mixins.rev.as_str();
    let identity = verify_prebuilt_identity(&package.runtime, commit, toolchain, target)
        .map_err(|e| tool_err(e.to_string(), None))?;
    let joined = join_sdk_package(package, work_dir).map_err(|e| tool_err(e.to_string(), None))?;
    let canon_joined = super::tool::strip_verbatim_prefix(
        &joined.canonicalize().unwrap_or_else(|_| joined.clone()),
    );
    let template =
        find_entry_template(package, &joined).map_err(|e| tool_err(e.to_string(), None))?;
    let order = topological_order_mods(active_mods).map_err(|e| tool_err(e.to_string(), None))?;
    let all_mod_ids: HashSet<String> = active_mods.iter().map(|m| m.manifest.id.clone()).collect();
    let mut projects = Vec::with_capacity(active_mods.len());
    for bundle in active_mods {
        let project = parse_project(bundle, &all_mod_ids)
            .map_err(|e| tool_err(e.to_string(), Some(&bundle.manifest.id)))?;
        projects.push(project);
    }
    let search_dirs = sdk_search_dirs(package, &joined);
    let runtime_deps = package.runtime.join("deps");
    check_dylib_collisions(&runtime_deps, &projects).map_err(|e| tool_err(e.to_string(), None))?;

    let sdk_externs = collect_sdk_facade_externs(&search_dirs, &identity, console)
        .map_err(|e| tool_err(e.to_string(), None))?;
    let need_build_data = projects.iter().any(|p| mod_uses_game_code(p.bundle, p.uses_internals_dep));
    let build_data = if need_build_data {
        Some(load_sdk_build_data(sdk, cancel, console).map_err(|e| tool_err(e.to_string(), None))?)
    } else {
        None
    };

    let reg_root = work_dir.join("horizon-registry");
    let stage = reg_root.join("stage");
    let target_dir = reg_root.join("target");
    if stage.exists() {
        let _ = std::fs::remove_dir_all(&stage);
    }
    std::fs::create_dir_all(stage.join("native-api")).map_err(|e| tool_err(e.to_string(), None))?;
    std::fs::create_dir_all(&target_dir).map_err(|e| tool_err(e.to_string(), None))?;

    let mut native_dirs = Vec::new();
    let joined_native = joined.join("native");
    if joined_native.is_dir() {
        native_dirs.push(joined_native);
    }
    let mut plan = RustcPlan {
        rustc: toolchain.rustc(),
        target: toolchain.target.to_string(),
        search_dirs: search_dirs.clone(),
        native_dirs,
        crates: BTreeMap::new(),
    };

    let mut members: Vec<String> = Vec::new();
    let mut mod_pkg_by_id: HashMap<String, (String, String, PathBuf)> = HashMap::new();
    for project in &projects {
        let id = &project.bundle.manifest.id;
        let mod_dir = stage.join("native-api").join(id);
        mod_pkg_by_id.insert(
            id.clone(),
            (project.package_name.clone(), project.crate_name.clone(), mod_dir),
        );
    }

    // Generate `stage/internals/<id>` crates where needed.
    let mut internals_dir_by_mod: HashMap<String, (String, PathBuf)> = HashMap::new();
    for project in &projects {
        let id = &project.bundle.manifest.id;
        if project.bundle.manifest.internals.is_empty() && !project.uses_internals_dep {
            continue;
        }
        let bd = build_data
            .as_ref()
            .ok_or_else(|| tool_err(format!("{id} requires build-data.tar.xz for internals"), Some(id)))?;
        let facade = horizon_patch::generate_internals_facade(
            &bd.internals,
            id,
            &project.bundle.manifest.internals,
        )
        .map_err(|e| tool_err(e.to_string(), Some(id)))?;
        let pkg_name = format!("horizon_internals_{}", id.replace('-', "_"));
        let int_dir = stage.join("internals").join(id);
        std::fs::create_dir_all(int_dir.join("src")).map_err(|e| tool_err(e.to_string(), Some(id)))?;
        std::fs::write(int_dir.join("src/lib.rs"), &facade.source)
            .map_err(|e| tool_err(e.to_string(), Some(id)))?;
        let cargo_toml = format!(
            "[package]\nname = \"{pkg_name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[lib]\nname = \"{pkg_name}\"\npath = \"src/lib.rs\"\ncrate-type = [\"rlib\"]\n"
        );
        std::fs::write(int_dir.join("Cargo.toml"), cargo_toml)
            .map_err(|e| tool_err(e.to_string(), Some(id)))?;
        let mut exts = Vec::new();
        for krate in &facade.crates {
            let norm = krate.replace('-', "_");
            let lib = sdk_externs
                .get(&norm)
                .cloned()
                .or_else(|| find_sdk_library_in_dirs(&search_dirs, &norm).ok())
                .ok_or_else(|| {
                    tool_err(format!("{id}: internals crate '{norm}' not found in SDK"), Some(id))
                })?;
            exts.push((norm, lib));
        }
        plan.register_crate(&int_dir, exts).map_err(|e| tool_err(e.to_string(), Some(id)))?;
        members.push(format!("internals/{id}"));
        internals_dir_by_mod.insert(id.clone(), (pkg_name, int_dir));
    }

    // Stage and rewrite every active mod (and its local path subcrates).
    let mut visited_dirs = HashSet::new();
    for project in &projects {
        let id = &project.bundle.manifest.id;
        let version = &project.bundle.manifest.version;
        let mod_dir = stage.join("native-api").join(id);
        stage_bundle_to(project.bundle, &mod_dir, None)
            .map_err(|e| tool_err(e.to_string(), Some(id)))?;
        let source_path = mod_dir.join(&project.lib_rel);
        let mut root_src = std::fs::read_to_string(&source_path)
            .map_err(|e| tool_err(format!("Missing '{}' for '{id}': {e}", project.lib_rel), Some(id)))?;
        let entry_src = render_horizon_entry(
            &template,
            commit,
            id,
            version,
            project.bundle.manifest.side,
            &toolchain.rust_version,
        )
        .map_err(|e| tool_err(e.to_string(), Some(id)))?;
        std::fs::write(source_path.with_file_name("__horizon_entry.rs"), entry_src)
            .map_err(|e| tool_err(e.to_string(), Some(id)))?;
        root_src.push_str(
            "\n#[allow(unsafe_code)]\n#[path = \"__horizon_entry.rs\"] mod __horizon_entry;\n",
        );
        std::fs::write(&source_path, root_src).map_err(|e| tool_err(e.to_string(), Some(id)))?;
        let mod_stage_root = std::fs::canonicalize(&mod_dir)
            .map_err(|e| tool_err(format!("Failed canonicalizing '{}': {e}", mod_dir.display()), Some(id)))?;
        rewrite_staged_cargo_toml(
            &mod_stage_root,
            &mod_stage_root,
            "",
            project.bundle,
            true,
            &all_mod_ids,
            &mod_pkg_by_id,
            &internals_dir_by_mod,
            &sdk_externs,
            &mut plan,
            &mut visited_dirs,
        )
        .map_err(|e| tool_err(e.to_string(), Some(id)))?;
        members.push(format!("native-api/{id}"));
    }

    // Prepare patched crates into `stage/fnr/` when any mod modifies game code.
    let patch_opt = if let Some(bd) = &build_data {
        prepare_patched_crates(
            data_root,
            toolchain,
            cargo_home,
            tmp_dir,
            commit,
            mixins_rev,
            &bd.functions,
            &bd.loops,
            active_mods,
            &stage.join("fnr"),
            cancel,
            console,
        )
        .map_err(|e| tool_err(e.to_string(), None))?
    } else {
        None
    };

    let mut root_deps = toml::Table::new();
    let mut patch_crate_names = Vec::new();
    let mut patch_installs = Vec::new();
    if let Some(patch) = &patch_opt {
        // Remove nested workspace manifests so Cargo treats `stage/` as the single workspace root.
        let _ = std::fs::remove_file(patch.dir.join("Cargo.toml"));
        let _ = std::fs::remove_file(patch.dir.join("Cargo.lock"));
        let patch_exts: Vec<(String, PathBuf)> = sdk_externs
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for patch_name in &patch.crate_names {
            let pdir = patch.dir.join(patch_name);
            let mut pdoc = toml::Table::new();
            let mut pkg_tbl = toml::Table::new();
            pkg_tbl.insert("name".into(), toml::Value::String(patch_name.clone()));
            pkg_tbl.insert("version".into(), toml::Value::String("0.0.0".into()));
            pkg_tbl.insert("edition".into(), toml::Value::String("2024".into()));
            pdoc.insert("package".into(), toml::Value::Table(pkg_tbl));
            let mut lib_tbl = toml::Table::new();
            lib_tbl.insert("path".into(), toml::Value::String("src/lib.rs".into()));
            lib_tbl.insert(
                "crate-type".into(),
                toml::Value::Array(vec![toml::Value::String("rlib".into())]),
            );
            pdoc.insert("lib".into(), toml::Value::Table(lib_tbl));
            if !identity.game_features.is_empty() {
                let mut feats = toml::Table::new();
                feats.insert(
                    "default".into(),
                    toml::Value::Array(
                        identity
                            .game_features
                            .iter()
                            .map(|f| toml::Value::String(f.clone()))
                            .collect(),
                    ),
                );
                for f in &identity.game_features {
                    feats.insert(f.clone(), toml::Value::Array(Vec::new()));
                }
                pdoc.insert("features".into(), toml::Value::Table(feats));
            }
            let mut pdeps = toml::Table::new();
            for mixin_id in &patch.mixin_mod_ids {
                if let Some((pkg_name, crate_name, mod_dir)) = mod_pkg_by_id.get(mixin_id) {
                    let mut dt = toml::Table::new();
                    dt.insert("path".into(), toml::Value::String(rel_path_unix(&pdir, mod_dir)));
                    dt.insert("package".into(), toml::Value::String(pkg_name.clone()));
                    pdeps.insert(crate_name.clone(), toml::Value::Table(dt));
                }
            }
            pdoc.insert("dependencies".into(), toml::Value::Table(pdeps));
            std::fs::write(pdir.join("Cargo.toml"), toml::to_string(&pdoc).map_err(|e| tool_err(e.to_string(), None))?)
                .map_err(|e| tool_err(e.to_string(), None))?;
            plan.register_crate(&pdir, patch_exts.clone())
                .map_err(|e| tool_err(e.to_string(), None))?;
            let rel = rel_path_unix(&stage, &pdir);
            members.push(rel.clone());
            let mut rdt = toml::Table::new();
            rdt.insert("path".into(), toml::Value::String(rel));
            root_deps.insert(patch_name.clone(), toml::Value::Table(rdt));
        }
        patch_crate_names = patch.crate_names.clone();
        patch_installs = patch.installs.clone();
    }

    // Write root `stage/Cargo.toml`: real `horizon_patch` package when patches exist, virtual
    // workspace otherwise so pure registry mods do not emit an unused `libhorizon_patch`.
    let mut root_cargo = toml::Table::new();
    let mut ws_tbl = toml::Table::new();
    ws_tbl.insert("resolver".into(), toml::Value::String("2".into()));
    ws_tbl.insert(
        "members".into(),
        toml::Value::Array(members.into_iter().map(toml::Value::String).collect()),
    );
    root_cargo.insert("workspace".into(), toml::Value::Table(ws_tbl));
    if let Some(patches) = &identity.registry_patches {
        let mut val = toml::Value::Table(patches.clone());
        resolve_registry_patch_paths(&mut val, &canon_joined);
        root_cargo.insert("patch".into(), val);
    }
    if patch_opt.is_some() {
        std::fs::create_dir_all(stage.join("src")).map_err(|e| tool_err(e.to_string(), None))?;
        let mut root_pkg = toml::Table::new();
        root_pkg.insert("name".into(), toml::Value::String("horizon_patch".into()));
        root_pkg.insert("version".into(), toml::Value::String("0.0.0".into()));
        root_pkg.insert("edition".into(), toml::Value::String("2024".into()));
        root_cargo.insert("package".into(), toml::Value::Table(root_pkg));
        let mut root_lib = toml::Table::new();
        root_lib.insert("path".into(), toml::Value::String("src/lib.rs".into()));
        root_lib.insert(
            "crate-type".into(),
            toml::Value::Array(vec![toml::Value::String("dylib".into())]),
        );
        root_cargo.insert("lib".into(), toml::Value::Table(root_lib));
        if !root_deps.is_empty() {
            root_cargo.insert("dependencies".into(), toml::Value::Table(root_deps));
        }
        let root_src = render_horizon_patch_entry(
            &template,
            commit,
            &toolchain.rust_version,
            &patch_crate_names,
            &patch_installs,
        )
        .map_err(|e| tool_err(e.to_string(), None))?;
        std::fs::write(stage.join("src/lib.rs"), root_src)
            .map_err(|e| tool_err(e.to_string(), None))?;
        plan.register_crate(
            &stage,
            sdk_externs.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        )
        .map_err(|e| tool_err(e.to_string(), None))?;
    }
    std::fs::write(
        stage.join("Cargo.toml"),
        toml::to_string(&root_cargo).map_err(|e| tool_err(e.to_string(), None))?,
    )
    .map_err(|e| tool_err(e.to_string(), None))?;

    let plan_path = stage.join("rustc-plan.tsv");
    std::fs::write(&plan_path, plan.to_tsv()).map_err(|e| tool_err(e.to_string(), None))?;
    let wrapper_bin =
        ensure_rustc_wrapper_binary(toolchain, work_dir, cargo_home, tmp_dir, cancel, console)
            .map_err(|e| tool_err(e.to_string(), None))?;

    on_mod("workspace", 1, projects.len().max(1));
    push_log(
        console,
        LogLevel::Info,
        format!("Building {} Horizon mod(s) with managed Cargo workspace...", projects.len()),
    );
    let mut cmd = toolchain.configure_command(&toolchain.cargo(), cargo_home, tmp_dir);
    cmd.env("RUSTC_WRAPPER", &wrapper_bin)
        .env(HORIZON_RUSTC_PLAN_ENV, &plan_path)
        .env("CARGO_TARGET_DIR", &target_dir)
        .args(["build", "--workspace", "--lib", "--release", "--target"])
        .arg(&toolchain.target)
        .arg("--manifest-path")
        .arg(stage.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir);
    if let Err(mut err) =
        run_command_streaming(cmd, "cargo build (horizon registry)", None, cancel, console)
    {
        if err.blame.is_none()
            && let Some(blamed) = attribute_horizon_compile_blame(
                &err.message,
                &stage,
                &projects,
                patch_opt.as_ref().map(|p| p.dir.as_path()),
            )
        {
            err.blame = Some(BuildBlame {
                mod_id: blamed,
                kind: BlameKind::Compile,
            });
        }
        return Err(err);
    }

    let release_dir = target_dir.join(&toolchain.target).join("release");
    let mut records = Vec::new();
    let mut ordered_ids = Vec::new();
    let mut mod_paths = Vec::new();
    for (pos, &idx) in order.iter().enumerate() {
        let project = &projects[idx];
        let id = project.bundle.manifest.id.as_str();
        let version = project.bundle.manifest.version.as_str();
        on_mod(id, pos + 1, order.len());
        let file_name = dylib_name(&project.crate_name);
        let dylib_path = release_dir.join(&file_name);
        if !dylib_path.is_file() {
            return Err(tool_err(
                format!("Cargo build finished, but mod library '{}' was not found", dylib_path.display()),
                Some(id),
            ));
        }
        let sha256 = sha256_file(&dylib_path).map_err(|e| tool_err(e.to_string(), Some(id)))?;
        records.push(LibraryRecord {
            file: file_name,
            sha256,
            kind: LibraryKind::Mod,
            mod_id: id.to_string(),
            identity: format!("{commit} {id} {version} {}", toolchain.rust_version),
        });
        ordered_ids.push(id.to_string());
        mod_paths.push(dylib_path);
    }

    if patch_opt.is_some() {
        let patch_file = dylib_name("horizon_patch");
        let patch_path = release_dir.join(&patch_file);
        if !patch_path.is_file() {
            return Err(tool_err(
                format!("Cargo build finished, but '{}' was not found", patch_path.display()),
                None,
            ));
        }
        let sha256 = sha256_file(&patch_path).map_err(|e| tool_err(e.to_string(), None))?;
        records.push(LibraryRecord {
            file: patch_file,
            sha256,
            kind: LibraryKind::Patch,
            mod_id: "horizon_patch".into(),
            identity: format!("{commit} horizon_patch 0 {}", toolchain.rust_version),
        });
        mod_paths.push(patch_path);
    }

    let mut libraries = collect_runtime_libraries(toolchain, &identity, &package.runtime)
        .map_err(|e| tool_err(e.to_string(), None))?;
    libraries.extend(mod_paths);
    let binary = find_prebuilt_binary(&joined, target).map_err(|e| tool_err(e.to_string(), None))?;

    Ok(BuiltArtifact {
        route: CheckRoute::Prebuilt,
        binary,
        libraries,
        packages: Vec::new(),
        records,
        mods: ordered_ids,
        internals: BTreeMap::new(),
        mixins: mixins_rev.to_string(),
    })
}

/// Dispatches Horizon native mod compilation to the `Api`, `Engine`, or `Registry` builder
/// based on the active mod set.
#[allow(clippy::too_many_arguments)]
pub fn build_horizon_mods(
    data_root: &Path,
    toolchain: &ManagedToolchain,
    work_dir: &Path,
    cargo_home: &Path,
    tmp_dir: &Path,
    sdk: &CachedSdk,
    package: &SdkPackagePaths,
    active_mods: &[NativeModBundle],
    target: NativeTarget,
    cancel: &NativeBuildCancellation,
    on_mod: &dyn Fn(&str, usize, usize),
    console: &Arc<Mutex<LogBuffer>>,
) -> std::result::Result<BuiltArtifact, NativeToolError> {
    let route = select_horizon_route(active_mods).map_err(|e| tool_err(e.to_string(), None))?;
    push_log(
        console,
        LogLevel::Info,
        format!("Selected built-in Horizon route: {route:?}"),
    );
    match route {
        HorizonRoute::Api => build_horizon_api_mods(
            toolchain,
            work_dir,
            cargo_home,
            tmp_dir,
            package,
            active_mods,
            &sdk.index.build.commit,
            &sdk.index.mixins.rev,
            target,
            cancel,
            on_mod,
            console,
        ),
        HorizonRoute::Engine => build_horizon_engine_mods(
            data_root,
            toolchain,
            work_dir,
            cargo_home,
            tmp_dir,
            sdk,
            package,
            active_mods,
            target,
            cancel,
            on_mod,
            console,
        ),
        HorizonRoute::Registry => build_horizon_registry_mods(
            data_root,
            toolchain,
            work_dir,
            cargo_home,
            tmp_dir,
            sdk,
            package,
            active_mods,
            target,
            cancel,
            on_mod,
            console,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineId;
    use crate::native_mods::package::{ModDependency, NativeModManifest, NativeSection};
    use crate::native_mods::sdk::{SdkAsset, SdkBuildInfo, SdkIndex, SdkInputs, SdkMixinsInfo, SdkToolchainInfo};

    fn mk_bundle(
        id: &str,
        commit: &str,
        cargo_toml: &str,
        lib_rs: &str,
        extra: &[(&str, &[u8])],
        deps: Vec<ModDependency>,
        has_mixins: bool,
    ) -> NativeModBundle {
        let mut files = BTreeMap::new();
        files.insert("horizon-mod.toml".into(), format!("id = '{id}'\n").into_bytes());
        files.insert("Cargo.toml".into(), cargo_toml.as_bytes().to_vec());
        files.insert("src/lib.rs".into(), lib_rs.as_bytes().to_vec());
        for (k, v) in extra {
            files.insert((*k).to_string(), (*v).to_vec());
        }
        NativeModBundle {
            manifest: NativeModManifest {
                id: id.into(),
                name: format!("Mod {id}"),
                version: "1.0.0".into(),
                description: String::new(),
                authors: vec![],
                side: ModSide::Client,
                dependencies: deps,
                native: NativeSection {
                    game: "26.4.1".into(),
                    engine_commit: commit.into(),
                    mixins: None,
                    has_mixins,
                    has_modules: false,
                    has_bridges: false,
                    has_loops: false,
                    has_state: false,
                    ..Default::default()
                },
                manifest_filename: "horizon-mod.toml".into(),
                internals: vec![],
                dependency_features: BTreeMap::new(),
            },
            source_path: PathBuf::from(id),
            enabled: true,
            files,
            content_digest: "deadbeef".into(),
        }
    }

    fn mk_sdk(dir: &Path, commit: &str, surface_bytes: &[u8]) -> CachedSdk {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("surface.json"), surface_bytes).unwrap();
        let sha = crate::security::sha256_bytes(surface_bytes);
        let mut assets = BTreeMap::new();
        assets.insert(
            "surface.json".into(),
            SdkAsset {
                sha256: sha,
                size: surface_bytes.len() as u64,
                kind: "surface".into(),
                codec: "none".into(),
                target: None,
                side: None,
            },
        );
        CachedSdk {
            index: SdkIndex {
                schema: 1,
                package_format: 6,
                build: SdkBuildInfo {
                    commit: commit.into(),
                    game: "26.4.1".into(),
                    date: "2026-12-27".into(),
                    nightly: None,
                },
                toolchain: SdkToolchainInfo {
                    rust: "1.99.1".into(),
                },
                mixins: SdkMixinsInfo {
                    rev: "e".repeat(40),
                    patch: String::new(),
                },
                assets,
                inputs: SdkInputs::default(),
            },
            sha256: "0".repeat(64),
            dir: dir.to_path_buf(),
            base: crate::native_mods::sdk::SdkBase::Dir(dir.to_path_buf()),
            engine: EngineId::new("horizon"),
        }
    }

    #[test]
    fn check_horizon_mods_handles_made_for_surface_uses_and_refusals() {
        let tmp = std::env::temp_dir().join(format!("horizon-chk-{}", uuid::Uuid::new_v4()));
        let cur_commit = "a".repeat(40);
        let old_commit = "b".repeat(40);
        let surface = serde_json::json!({
            "schema": 2,
            "hooks": [{ "id": "hook:tick", "hash": "h1" }],
            "functions": [{ "id": "fn:round", "hash": "f2" }],
            "traits": [{ "id": "trait:Hooks", "hash": "t1", "methods": [{ "id": "method:Hooks::register", "hash": "m1" }] }]
        });
        let sdk = mk_sdk(&tmp, &cur_commit, &serde_json::to_vec(&surface).unwrap());
        let api_cargo = "[package]\nname='m'\nversion='1.0.0'\nedition='2024'\n[dependencies]\nhorizon-mod-api={path='.horizon/sdk/api/crates/horizon-mod-api'}\n";

        let made_for = mk_bundle("exact", &cur_commit, api_cargo, "pub fn hooks() {}", &[], vec![], false);
        let no_uses = mk_bundle("nouses", &old_commit, api_cargo, "pub fn hooks() {}", &[], vec![], false);
        let fits_uses = mk_bundle(
            "fitsmod",
            &old_commit,
            api_cargo,
            "pub fn hooks() {}",
            &[(
                "uses.json",
                br#"{"made_for":"old","entries":[{"id":"hook:tick","hash":"h1"},{"id":"method:Hooks::register","hash":"m1"}]}"#,
            )],
            vec![],
            false,
        );
        let bad_uses = mk_bundle(
            "baduses",
            &old_commit,
            api_cargo,
            "pub fn hooks() {}",
            &[(
                "uses.json",
                br#"{"made_for":"old","entries":[{"id":"fn:round","hash":"old"},{"id":"hook:gone","hash":"x"}]}"#,
            )],
            vec![],
            false,
        );
        let build_rs = mk_bundle(
            "buildrs",
            &cur_commit,
            api_cargo,
            "pub fn hooks() {}",
            &[("build.rs", b"fn main() {}")],
            vec![],
            false,
        );
        let patched = mk_bundle(
            "patched",
            &cur_commit,
            &format!("{api_cargo}\n[patch.crates-io]\nfoo='1'\n"),
            "pub fn hooks() {}",
            &[],
            vec![],
            false,
        );
        let forbid = mk_bundle(
            "forbid",
            &cur_commit,
            api_cargo,
            "// comment\n#![forbid(unsafe_code)]\npub fn hooks() {}",
            &[],
            vec![],
            false,
        );
        let mixin = mk_bundle("mixin", &cur_commit, api_cargo, "pub fn hooks() {}", &[], vec![], true);
        let crates_io = mk_bundle(
            "extdep",
            &cur_commit,
            &format!("{api_cargo}\nserde='1'\nlog='0.4'\n"),
            "pub fn hooks() {}",
            &[],
            vec![],
            false,
        );
        let git_dep = mk_bundle(
            "gitdep",
            &cur_commit,
            &format!("{api_cargo}\nfoo={{git='https://example.com/foo'}}\n"),
            "pub fn hooks() {}",
            &[],
            vec![],
            false,
        );
        let int_feat = mk_bundle(
            "intfeat",
            &cur_commit,
            "[package]\nname='m'\nversion='1.0.0'\nedition='2024'\n[dependencies]\nhorizon-internals={path='x',features=['bad']}\n",
            "pub fn hooks() {}",
            &[],
            vec![],
            false,
        );
        let game_dep = mk_bundle(
            "gamedep",
            &cur_commit,
            &format!("{api_cargo}\nhorizon-client='0.1'\n"),
            "pub fn hooks() {}",
            &[],
            vec![],
            false,
        );
        let cargo_cfg = mk_bundle(
            "cargocfg",
            &cur_commit,
            api_cargo,
            "pub fn hooks() {}",
            &[(".cargo/config.toml", b"[build]\n")],
            vec![],
            false,
        );
        let sub_build = mk_bundle(
            "subbuild",
            &cur_commit,
            &format!("{api_cargo}\nsub={{path='src/sub'}}\n"),
            "pub fn hooks() {}",
            &[
                ("src/sub/Cargo.toml", b"[package]\nname='sub'\nversion='0.1.0'\nedition='2024'\n"),
                ("src/sub/src/lib.rs", b""),
                ("src/sub/build.rs", b"fn main() {}"),
            ],
            vec![],
            false,
        );

        let all = vec![
            made_for.clone(), no_uses, fits_uses, bad_uses, build_rs, patched, forbid,
            mixin.clone(), crates_io.clone(), git_dep, int_feat, game_dep, cargo_cfg, sub_build,
        ];
        let console = Arc::new(Mutex::new(LogBuffer::new()));
        let reply = check_horizon_mods(&tmp, &all, &sdk, &NativeBuildCancellation::new(), &console).unwrap();
        assert_eq!(reply.contract, Some(CONTRACT));
        assert_eq!(reply.route, Some(CheckRoute::Prebuilt));

        let by_id = |id: &str| reply.mods.iter().find(|m| m.id == id).unwrap();
        assert_eq!(by_id("exact").verdict, Some(CheckVerdict::MadeFor));
        assert!(matches!(by_id("nouses").verdict, Some(CheckVerdict::Fits { .. })));
        assert!(matches!(by_id("fitsmod").verdict, Some(CheckVerdict::Fits { .. })));
        assert!(matches!(
            &by_id("baduses").verdict,
            Some(CheckVerdict::DoesNotFit { misfits, .. }) if misfits.len() == 2
        ));
        assert!(by_id("buildrs").refusal.as_deref().unwrap().contains("E_NATIVE_BUILD_SCRIPT"));
        assert!(by_id("patched").refusal.as_deref().unwrap().contains("[patch]"));
        assert!(by_id("forbid").refusal.as_deref().unwrap().contains("forbids unsafe"));
        assert!(by_id("mixin").refusal.is_none());
        assert_eq!(by_id("mixin").verdict, Some(CheckVerdict::MadeFor));
        assert!(by_id("extdep").refusal.is_none());
        assert_eq!(by_id("extdep").verdict, Some(CheckVerdict::MadeFor));
        assert!(by_id("gitdep").refusal.as_deref().unwrap().contains("git"));
        assert!(by_id("intfeat").refusal.as_deref().unwrap().contains("E_NATIVE_FEATURES"));
        assert!(by_id("gamedep").refusal.as_deref().unwrap().contains("E_GAME_DEPENDENCY"));
        assert!(by_id("cargocfg").refusal.as_deref().unwrap().contains("Cargo configuration"));
        assert!(by_id("subbuild").refusal.as_deref().unwrap().contains("E_NATIVE_BUILD_SCRIPT"));

        // Verify per-set route selection.
        assert_eq!(select_horizon_route(&[made_for]).unwrap(), HorizonRoute::Api);
        assert_eq!(select_horizon_route(&[mixin]).unwrap(), HorizonRoute::Engine);
        assert_eq!(select_horizon_route(&[crates_io]).unwrap(), HorizonRoute::Registry);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn render_horizon_patch_entry_sets_redirects_and_identity() {
        let tpl = "/* MOD_SLOTS */\n/* MOD_ENTRIES */\n/* BUILT_MODS */\n/* MOD_REDIRECTS */\n/* NATIVE_BUILD */";
        let rendered = render_horizon_patch_entry(
            tpl,
            "a397caeaceaf33013856fcc42e439022effa5edb",
            "1.99.1",
            &["horizon_patched".into()],
            &[r#"("horizon_client::a", &["m"], horizon_patched::a::install())"#.into()],
        )
        .unwrap();
        assert!(rendered.contains("a397caeaceaf33013856fcc42e439022effa5edb horizon_patch 0 1.99.1"));
        assert!(rendered.contains("extern crate horizon_mod_host as _;"));
        assert!(rendered.contains("extern crate horizon_patched as _;"));
        assert!(rendered.contains("horizon_patched::a::install()"));
    }

    #[test]
    fn rustc_plan_tsv_roundtrip_and_rewrite_filters_target_and_proc_macros() {
        let tmp = std::env::temp_dir().join(format!("hrw-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut plan = RustcPlan {
            rustc: PathBuf::from("/opt/rust/bin/rustc"),
            target: "x86_64-unknown-linux-gnu".into(),
            search_dirs: vec![PathBuf::from("/sdk/deps")],
            native_dirs: vec![PathBuf::from("/sdk/native")],
            crates: BTreeMap::new(),
        };
        plan.register_crate(&tmp, vec![("mod_api".into(), PathBuf::from("/sdk/libmod_api.so"))])
            .unwrap();
        let parsed = RustcPlan::from_tsv(&plan.to_tsv()).unwrap();
        assert_eq!(parsed, plan);

        let pm_args = vec![
            "--crate-name".into(), "derive".into(),
            "--crate-type".into(), "proc-macro".into(),
            "--target".into(), "x86_64-unknown-linux-gnu".into(),
        ];
        assert!(parsed.rewrite_args(Some(&tmp), &pm_args).is_none());

        let host_args = vec!["--crate-name".into(), "build_script_build".into()];
        assert!(parsed.rewrite_args(Some(&tmp), &host_args).is_none());

        let ok_args = vec![
            "--crate-name".into(), "my_mod".into(),
            "--crate-type".into(), "dylib".into(),
            "--target".into(), "x86_64-unknown-linux-gnu".into(),
        ];
        let (rewritten, af) = parsed.rewrite_args(Some(&tmp), &ok_args).unwrap();
        let af_path = af.unwrap();
        let body = std::fs::read_to_string(&af_path).unwrap();
        assert!(rewritten.last().unwrap().starts_with('@'));
        assert!(body.contains("-C\nprefer-dynamic\n"));
        assert!(body.contains("--extern\nmod_api=/sdk/libmod_api.so\n"));
        let _ = std::fs::remove_file(&af_path);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn topological_order_sorts_dependencies_and_detects_cycles() {
        let c = "a".repeat(40);
        let cargo = "[package]\nname='x'\nversion='1.0.0'\n";
        let a = mk_bundle("a", &c, cargo, "", &[], vec![ModDependency { id: "b".into(), optional: false }], false);
        let b = mk_bundle("b", &c, cargo, "", &[], vec![], false);
        let order = topological_order_mods(&[a, b]).unwrap();
        assert_eq!(order, vec![1, 0]);

        let cyc_a = mk_bundle("a", &c, cargo, "", &[], vec![ModDependency { id: "b".into(), optional: false }], false);
        let cyc_b = mk_bundle("b", &c, cargo, "", &[], vec![ModDependency { id: "a".into(), optional: false }], false);
        assert!(topological_order_mods(&[cyc_a, cyc_b]).is_err());
    }

    #[test]
    fn render_horizon_entry_emits_four_token_identity() {
        let tpl = "/* MOD_SLOTS */\n/* MOD_ENTRIES */\n/* BUILT_MODS */\n/* MOD_REDIRECTS */\n/* NATIVE_BUILD */";
        let rendered = render_horizon_entry(
            tpl,
            "050b30414bdb49c022cc73e0bcdee6af25f6ea6a",
            "old_animations",
            "0.1.0",
            ModSide::Client,
            "1.99.1",
        )
        .unwrap();
        assert!(rendered.contains("050b30414bdb49c022cc73e0bcdee6af25f6ea6a old_animations 0.1.0 1.99.1"));
        assert!(rendered.contains("\"old_animations\" => crate::hooks,"));
        assert!(rendered.contains("mod_api::Side::Client"));
    }

    #[test]
    fn source_forbids_unsafe_ignores_comments() {
        assert!(!source_forbids_unsafe("// #![forbid(unsafe_code)]\n/* #![forbid(unsafe_code)] */\npub fn x() {}"));
        assert!(source_forbids_unsafe("#![forbid(unsafe_code)]\npub fn x() {}"));
        assert!(source_forbids_unsafe("#![cfg_attr(not(test), forbid(unsafe_code))]\npub fn x() {}"));
    }
    #[test]
    fn source_forbids_unsafe_ignores_strings_and_stays_linear() {
        assert!(!source_forbids_unsafe(
            "pub const DOC: &str = \"#![forbid(unsafe_code)]\";"
        ));
        assert!(!source_forbids_unsafe(
            "pub const RAW: &str = r##\"#![forbid(unsafe_code)]\"##;"
        ));
        assert!(source_forbids_unsafe("#![forbid(unsafe_code)]\npub fn x() {}"));
        let repeated = "#![".repeat(16_000);
        let payload = format!("pub const S: &str = \"{repeated}\";");
        assert!(!source_forbids_unsafe(&payload));
        assert!(!source_forbids_unsafe(&repeated));
    }

    #[test]
    fn normalize_and_validate_lib_rel_rejects_traversal_and_missing_files() {
        let commit = "a".repeat(40);
        let cargo = "[package]\nname='demo'\nversion='0.1.0'\nedition='2024'\n";
        let bundle = mk_bundle("demo", &commit, cargo, "pub fn ok() {}", &[], vec![], false);
        assert_eq!(
            normalize_and_validate_lib_rel("./src/lib.rs", &bundle).unwrap(),
            "src/lib.rs"
        );
        assert!(normalize_and_validate_lib_rel("/etc/passwd", &bundle).is_err());
        assert!(normalize_and_validate_lib_rel("../outside.rs", &bundle).is_err());
        assert!(normalize_and_validate_lib_rel("src/missing.rs", &bundle).is_err());
    }

    #[test]
    fn source_forbids_unsafe_parses_forbid_arguments_and_handles_lifetimes() {
        assert!(!source_forbids_unsafe(
            "#![cfg_attr(not(test), allow(unsafe_code), forbid(missing_docs))]\npub fn ok() {}"
        ));
        assert!(!source_forbids_unsafe(
            "#![forbid(my_unsafe_code_lint)]\npub fn ok() {}"
        ));
        assert!(source_forbids_unsafe(
            "#![forbid(unsafe_code)]\npub fn no() {}"
        ));
        assert!(source_forbids_unsafe(
            "#![cfg_attr(not(test), forbid(clippy::all, unsafe_code))]\npub fn no() {}"
        ));
        assert!(source_forbids_unsafe(
            "#![forbid(rust::unsafe_code)]\npub fn no() {}"
        ));
        let many_lifetimes = "fn f<'a, 'b>(x: &'a str, y: &'b str) {}\n".repeat(4_000);
        assert!(!source_forbids_unsafe(&many_lifetimes));
    }

    #[test]
    fn resolve_mod_dep_aliases_avoids_alias_collisions() {
        let deps = vec![
            ModDepUse {
                alias: "bar_alias".into(),
                package: "bar-mod".into(),
            },
            ModDepUse {
                alias: "bar_mod".into(),
                package: "other-mod".into(),
            },
        ];
        assert_eq!(
            resolve_mod_dep_aliases(&deps, "bar-mod"),
            BTreeSet::from(["bar_alias".to_string()])
        );
        assert_eq!(
            resolve_mod_dep_aliases(&deps, "other-mod"),
            BTreeSet::from(["bar_mod".to_string()])
        );
        assert_eq!(
            resolve_mod_dep_aliases(&deps, "unaliased-mod"),
            BTreeSet::from(["unaliased_mod".to_string()])
        );
    }

    #[test]
    fn normalize_subcrate_dir_rejects_absolute_paths_and_prefixes() {
        assert_eq!(normalize_subcrate_dir("", "src/cloth"), Some("src/cloth".into()));
        assert_eq!(normalize_subcrate_dir("src/sub", "../cloth"), Some("src/cloth".into()));
        for bad in [
            "",
            "/tmp/dep",
            "\\tmp\\dep",
            "C:\\dep",
            "C:/dep",
            "C:dep",
            "../escape",
            "src/\0bad",
        ] {
            assert_eq!(normalize_subcrate_dir("", bad), None, "expected None for {bad:?}");
        }

        let commit = "a".repeat(40);
        let cargo = "[package]\nname='demo'\nversion='0.1.0'\nedition='2024'\n[dependencies]\ndep = { path = '/tmp/dep' }\n";
        let mut bundle = mk_bundle("demo", &commit, cargo, "pub fn ok() {}", &[], vec![], false);
        bundle.files.insert(
            "tmp/dep/Cargo.toml".into(),
            b"[package]\nname='dep'\nversion='0.1.0'\nedition='2024'\n".to_vec(),
        );
        let all_ids = HashSet::from(["demo".to_string()]);
        let refusal = mod_refusal_reason(&bundle, &all_ids)
            .expect("absolute path dependency must be refused even if stripped path exists in bundle");
        assert!(refusal.contains("outside the mod bundle"), "{refusal}");
    }

    #[test]
    fn write_argfile_and_rewrite_args_keep_raw_unquoted_paths_with_spaces() {
        let tmp = std::env::temp_dir().join(format!("hrw-space test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let sdk_dir = tmp.join("my sdk/deps");
        let lib_path = sdk_dir.join("libmod_api.so");
        let af = tmp.join("direct.args");

        write_argfile(
            &af,
            &["--extern".into(), format!("mod_api={}", lib_path.display())],
        )
        .unwrap();
        let raw = std::fs::read_to_string(&af).unwrap();
        assert_eq!(raw, format!("--extern\nmod_api={}\n", lib_path.display()));
        assert!(!raw.contains('"'), "argfile must not add shell quotes: {raw}");
        assert!(write_argfile(&af, &["bad\narg".into()]).is_err());
        assert!(write_argfile(&af, &["bad\rarg".into()]).is_err());

        let mut plan = RustcPlan {
            rustc: PathBuf::from("/opt/rust/bin/rustc"),
            target: "x86_64-unknown-linux-gnu".into(),
            search_dirs: vec![sdk_dir],
            native_dirs: vec![],
            crates: BTreeMap::new(),
        };
        plan.register_crate(&tmp, vec![("mod_api".into(), lib_path.clone())])
            .unwrap();
        let ok_args = vec![
            "--crate-name".into(), "my_mod".into(),
            "--crate-type".into(), "dylib".into(),
            "--target".into(), "x86_64-unknown-linux-gnu".into(),
        ];
        let (_rewritten, out_af) = plan.rewrite_args(Some(&tmp), &ok_args).unwrap();
        let out_af = out_af.unwrap();
        let body = std::fs::read_to_string(&out_af).unwrap();
        assert!(body.contains(&format!("--extern\nmod_api={}\n", lib_path.display())), "{body}");
        assert!(!body.contains('"'), "wrapper argfile must not add shell quotes: {body}");
        let _ = std::fs::remove_file(&out_af);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn rewrite_staged_cargo_toml_enables_active_optional_mod_features_only() {
        let tmp = std::env::temp_dir().join(format!("hrw-opt-{}", uuid::Uuid::new_v4()));
        let mod_a_dir = tmp.join("native-api/mod_a");
        let mod_b_dir = tmp.join("native-api/mod_b");
        let mod_c_dir = tmp.join("native-api/mod_c");
        let mod_d_dir = tmp.join("native-api/mod_d");
        std::fs::create_dir_all(&mod_a_dir).unwrap();

        let cargo_a = r#"
[package]
name = "mod_a"
version = "0.1.0"
edition = "2024"

[features]
default = []
extra_feat = []
use_c = ["dep:mod_c"]

[dependencies]
mod_b = { version = "0.1", optional = true }
mod_c = { version = "0.1", optional = true }
d_alias = { package = "mod_d", version = "0.1", optional = true }
inactive_mod = { version = "0.1", optional = true }
"#;
        std::fs::write(mod_a_dir.join("Cargo.toml"), cargo_a).unwrap();

        let commit = "a".repeat(40);
        let bundle = mk_bundle(
            "mod_a",
            &commit,
            cargo_a,
            "pub fn ok() {}",
            &[],
            vec![
                ModDependency { id: "mod_b".into(), optional: true },
                ModDependency { id: "mod_c".into(), optional: true },
                ModDependency { id: "mod_d".into(), optional: true },
                ModDependency { id: "inactive_mod".into(), optional: true },
            ],
            false,
        );
        let all_mod_ids = HashSet::from([
            "mod_a".into(),
            "mod_b".into(),
            "mod_c".into(),
            "mod_d".into(),
            "inactive_mod".into(),
        ]);
        let mod_pkg_by_id = HashMap::from([
            ("mod_b".into(), ("mod_b".into(), "mod_b".into(), mod_b_dir)),
            ("mod_c".into(), ("mod_c".into(), "mod_c".into(), mod_c_dir)),
            ("mod_d".into(), ("mod_d".into(), "mod_d".into(), mod_d_dir)),
        ]);
        let internals_dir_by_mod = HashMap::new();
        let sdk_externs = BTreeMap::new();
        let mut plan = RustcPlan::default();
        let mut visited = HashSet::new();
        let stage_root = std::fs::canonicalize(&mod_a_dir).unwrap();

        rewrite_staged_cargo_toml(
            &stage_root,
            &stage_root,
            "",
            &bundle,
            true,
            &all_mod_ids,
            &mod_pkg_by_id,
            &internals_dir_by_mod,
            &sdk_externs,
            &mut plan,
            &mut visited,
        )
        .unwrap();

        let rewritten: toml::Table = std::fs::read_to_string(mod_a_dir.join("Cargo.toml"))
            .unwrap()
            .parse()
            .unwrap();
        let feats = rewritten["features"].as_table().unwrap();
        let default_feats: BTreeSet<&str> = feats["default"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(toml::Value::as_str)
            .collect();
        assert!(default_feats.contains("mod_b"), "{feats:?}");
        assert!(default_feats.contains("mod_c"), "{feats:?}");
        assert!(default_feats.contains("mod_d"), "{feats:?}");
        assert!(!default_feats.contains("use_c"), "unrelated feature must stay off: {feats:?}");
        assert!(!default_feats.contains("extra_feat"), "{feats:?}");
        assert!(!default_feats.contains("inactive_mod"), "{feats:?}");
        assert_eq!(feats["mod_c"].as_array().unwrap()[0].as_str(), Some("dep:mod_c"));
        assert_eq!(feats["mod_d"].as_array().unwrap()[0].as_str(), Some("d_alias"));

        let outside = tmp.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        assert!(
            rewrite_staged_cargo_toml(
                &outside,
                &stage_root,
                "",
                &bundle,
                false,
                &all_mod_ids,
                &mod_pkg_by_id,
                &internals_dir_by_mod,
                &sdk_externs,
                &mut plan,
                &mut visited,
            )
            .is_err()
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolve_registry_patch_paths_rewrites_relative_paths() {
        let mut val: toml::Value = toml::from_str(
            r#"
[crates-io]
libmimalloc-sys = { path = "patches/libmimalloc-sys" }
"#,
        )
        .unwrap();
        let joined = Path::new("/work/prebuilt-package");
        resolve_registry_patch_paths(&mut val, joined);
        let p = val["crates-io"]["libmimalloc-sys"]["path"].as_str().unwrap();
        assert_eq!(p, "/work/prebuilt-package/patches/libmimalloc-sys");
    }

    #[test]
    fn rel_path_unix_computes_sibling_and_nested_paths() {
        let from = Path::new("/work/stage/native-api/mod_a");
        let to = Path::new("/work/stage/native-api/mod_b");
        assert_eq!(rel_path_unix(from, to), "../mod_b");
        let to_int = Path::new("/work/stage/internals/mod_a");
        assert_eq!(rel_path_unix(from, to_int), "../../internals/mod_a");
    }

    #[cfg(windows)]
    #[test]
    fn windows_verbatim_paths_stripped_in_registry_patches_and_rel_paths() {
        let mut val: toml::Value = toml::from_str(
            r#"
[crates-io]
libmimalloc-sys = { path = "patches/libmimalloc-sys" }
"#,
        )
        .unwrap();
        let verbatim_joined = Path::new(r"\\?\C:\work\prebuilt-package");
        resolve_registry_patch_paths(&mut val, verbatim_joined);
        let p = val["crates-io"]["libmimalloc-sys"]["path"].as_str().unwrap();
        assert_eq!(p, "C:/work/prebuilt-package/patches/libmimalloc-sys");
        assert!(!p.starts_with("//?/"), "verbatim prefix leaked into TOML path: {p}");

        let from = Path::new(r"\\?\C:\work\stage\native-api\mod_a");
        let to = Path::new(r"C:\work\stage\native-api\mod_b");
        assert_eq!(rel_path_unix(from, to), "../mod_b");
    }


    #[test]
    fn attribute_horizon_compile_blame_identifies_patched_mixin_mod() {
        use crate::native_mods::package::MixinSpec;

        let tmp = std::env::temp_dir().join(format!(
            "sunrise-blame-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let patch_applied = tmp
            .join("fnr")
            .join("patch-applied")
            .join("horizon_patched")
            .join("src");
        std::fs::create_dir_all(&patch_applied).unwrap();
        let patched_rs = patch_applied.join("lib.rs");
        std::fs::write(
            &patched_rs,
            "pub fn other_fn() {}\n\npub fn debug_entry_lines(&self, framebuffer: [i32; 2]) {\n    use mod_betterf3_port::data::GameData;\n    let _g = GameData {\n        gpu_utilization: game.gpu_utilization,\n    };\n}\n",
        )
        .unwrap();

        let mut chat = mk_bundle(
            "chatanimation",
            "0ee5716",
            "[package]\nname = \"mod-chatanimation\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[lib]\nname = \"mod_chatanimation\"\n",
            "pub fn init() {}",
            &[],
            vec![],
            true,
        );
        chat.manifest.native.mixin_rows.push(MixinSpec {
            id: "chat_render".into(),
            target: "horizon_client::chat::render_chat".into(),
            kind: "HEAD".into(),
            helper: String::new(),
            fingerprint: None,
            options: toml::Table::new(),
        });

        let mut bf3 = mk_bundle(
            "betterf3_port",
            "0342a42",
            "[package]\nname = \"mod-betterf3-port\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[lib]\nname = \"mod_betterf3_port\"\n",
            "pub fn init() {}",
            &[],
            vec![],
            true,
        );
        bf3.manifest.native.mixin_rows.push(MixinSpec {
            id: "debug_lines".into(),
            target: "horizon_client::game::debug_lines::Game<'_>::debug_entry_lines".into(),
            kind: "HEAD".into(),
            helper: String::new(),
            fingerprint: None,
            options: toml::Table::new(),
        });

        let all_ids = HashSet::from(["chatanimation".into(), "betterf3_port".into()]);
        let projects = vec![
            parse_project(&chat, &all_ids).unwrap(),
            parse_project(&bf3, &all_ids).unwrap(),
        ];

        // Windows-style relative path in cargo stderr pointing inside horizon_patched/src/lib.rs.
        let stderr = "error[E0308]: mismatched types\n    --> fnr\\patch-applied\\horizon_patched\\src\\lib.rs:6:26\n     |\n6    |         gpu_utilization: game.gpu_utilization,\n     |                          ^^^^^^^^^^^^^^^^^^^^ expected `f64`, found `GpuUtilization`\nerror: could not compile `horizon_patched` (lib) due to 1 previous error";

        let blamed = attribute_horizon_compile_blame(
            stderr,
            &tmp,
            &projects,
            Some(&tmp.join("fnr").join("patch-applied")),
        );
        assert_eq!(blamed.as_deref(), Some("betterf3_port"));

        // Direct mod crate compile failure in Registry workspace.
        let direct_stderr = "error[E0425]: cannot find value `x`\n --> native-api/chatanimation/src/lib.rs:12:5\nerror: could not compile `mod-chatanimation` (lib)";
        let direct_blamed = attribute_horizon_compile_blame(direct_stderr, &tmp, &projects, None);
        assert_eq!(direct_blamed.as_deref(), Some("chatanimation"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
