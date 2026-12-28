//! Clean-room Horizon Rust native mod compatibility checker and direct `rustc` API-route compiler.
//!
//! Upstream Horizon does not publish a Contract-2 `tool-<target>.tar.xz` archive in `sdk-<commit>`;
//! instead, API-only native mods compile directly with the pinned managed `rustc` against the
//! unpacked `runtime/` and `api/` SDK slices and load via `native-mods.json` with a 4-token
//! identity (`"<commit> <id> <version> <rust>"`).

use super::package::{ModSide, NativeModBundle, stage_bundle_to, validate_safe_relative_path};
use super::sdk::{CachedSdk, SdkPackagePaths, ensure_surface_file};
use super::tool::{
    BlameKind, BuildBlame, BuiltArtifact, CONTRACT, CheckRoute, CheckVerdict, CheckedMod,
    CheckedReply, LibraryKind, LibraryRecord, Misfit, NativeToolError,
};
use super::toolchain::{ManagedToolchain, WINDOWS_X64_TARGET};
use super::{NativeBuildCancellation, NativeTarget};
use crate::console::{LogBuffer, LogLevel};
use crate::security::sha256_file;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

const ENTRY_TEMPLATE: &str = "native_mod_entry.rs.template";
const PREBUILT_IDENTITY: &str = "horizon-prebuilt.json";
const SDK_API_PACKAGE: &str = "horizon-mod-api";
const SDK_POINTS_PACKAGE: &str = "horizon-mod-points";
const SDK_INTERNALS_PACKAGE: &str = "horizon-mod-internals";
const ALLOWED_WORKSPACE_KEYS: &[&str] = &["exclude", "resolver"];
const FORBIDDEN_SECTIONS: &[&str] = &["patch", "replace", "workspace"];

#[derive(Debug, Deserialize)]
struct HorizonPrebuiltIdentity {
    commit: String,
    rustc: String,
    target: String,
    side: String,
    #[serde(default)]
    slices: Option<HorizonSlices>,
}

#[derive(Debug, Deserialize)]
struct HorizonSlices {
    #[serde(default)]
    runtime: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct UsesFile {
    #[serde(default)]
    made_for: Option<String>,
    #[serde(default)]
    entries: Vec<UsesEntry>,
}

#[derive(Debug, Deserialize)]
struct UsesEntry {
    id: String,
    hash: String,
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
    edition: String,
    lib_rel: String,
    sdk_deps: Vec<SdkDepUse>,
    mod_deps: Vec<ModDepUse>,
}

fn push_log(console: &Arc<Mutex<LogBuffer>>, level: LogLevel, msg: impl Into<String>) {
    if let Ok(mut buf) = console.lock() {
        buf.push(level, "horizon-native", msg);
    }
}

fn parse_mod_cargo(bundle: &NativeModBundle) -> Result<toml::Table> {
    let bytes = bundle
        .files
        .get("Cargo.toml")
        .ok_or_else(|| anyhow::anyhow!("Native mod '{}' is missing Cargo.toml", bundle.manifest.id))?;
    let text = std::str::from_utf8(bytes)
        .with_context(|| format!("Cargo.toml in '{}' is not valid UTF-8", bundle.manifest.id))?;
    text.parse::<toml::Table>()
        .with_context(|| format!("Invalid TOML in Cargo.toml of '{}'", bundle.manifest.id))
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

fn has_build_script(bundle: &NativeModBundle, cargo: &toml::Table) -> bool {
    let build_field = cargo.get("package").and_then(|p| p.get("build"));
    if build_field.is_some_and(|v| v.as_bool() != Some(false)) {
        return true;
    }
    if build_field.and_then(toml::Value::as_bool) != Some(false)
        && bundle.files.contains_key("build.rs")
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
            if !matches!(pkg, SDK_API_PACKAGE | SDK_POINTS_PACKAGE | SDK_INTERNALS_PACKAGE) {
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

fn parse_project<'a>(bundle: &'a NativeModBundle) -> Result<ParsedProject<'a>> {
    let cargo = parse_mod_cargo(bundle)?;
    let lib_tbl = cargo.get("lib").and_then(toml::Value::as_table);
    let pkg_tbl = cargo.get("package").and_then(toml::Value::as_table);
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

    let mut sdk_deps = Vec::new();
    let mut mod_deps = Vec::new();
    for deps in dependency_tables(&cargo) {
        for (key, val) in deps {
            let pkg = dep_package_name(key, val);
            let alias = key.replace('-', "_");
            if let Some(library) = sdk_library_name(pkg) {
                sdk_deps.push(SdkDepUse { alias, library });
            } else {
                mod_deps.push(ModDepUse {
                    alias,
                    package: pkg.to_string(),
                });
            }
        }
    }

    Ok(ParsedProject {
        bundle,
        cargo,
        crate_name,
        edition,
        lib_rel,
        sdk_deps,
        mod_deps,
    })
}

fn mod_refusal_reason(bundle: &NativeModBundle, all_mod_ids: &HashSet<String>) -> Option<String> {
    let id = &bundle.manifest.id;
    let project = match parse_project(bundle) {
        Ok(p) => p,
        Err(err) => return Some(format!("Invalid Cargo.toml: {err}")),
    };

    if let Some(section) = has_forbidden_section(&project.cargo) {
        return Some(format!(
            "{id}: [{section}] is not allowed in a native mod"
        ));
    }
    if has_build_script(bundle, &project.cargo) {
        return Some(format!(
            "E_NATIVE_BUILD_SCRIPT: {id} has a build script; remove it and ship generated source in the mod"
        ));
    }
    if has_sdk_feature_override(&project.cargo) {
        return Some(format!(
            "E_NATIVE_FEATURES: {id} requests Cargo features from the mod SDK; use the pinned SDK feature set"
        ));
    }

    let root_bytes = bundle.files.get(&project.lib_rel);
    if let Some(bytes) = root_bytes
        && let Ok(source) = std::str::from_utf8(bytes)
        && source_forbids_unsafe(source)
    {
        return Some(format!(
            "{id}: its crate root forbids unsafe code, which the generated library entry needs; use #![deny(unsafe_code)] instead"
        ));
    }

    let uses_internals_dep = dependency_tables(&project.cargo).into_iter().any(|deps| {
        deps.iter()
            .any(|(k, v)| dep_package_name(k, v) == SDK_INTERNALS_PACKAGE)
    });
    if bundle.manifest.native.has_mixins
        || bundle.manifest.native.has_modules
        || bundle.manifest.native.has_bridges
        || bundle.manifest.native.has_loops
        || uses_internals_dep
    {
        return Some(
            "Requires Horizon mixins/internals route (not supported by built-in API compiler; install a Contract-2 build tool and set HORIZON_NATIVE_TOOL)"
                .to_string(),
        );
    }

    if project
        .cargo
        .get("features")
        .and_then(toml::Value::as_table)
        .is_some_and(|t| !t.is_empty())
    {
        return Some(
            "Requires Cargo feature resolution (not supported by built-in API compiler; set HORIZON_NATIVE_TOOL)"
                .to_string(),
        );
    }

    let mod_crates: HashSet<String> = all_mod_ids.iter().map(|m| m.replace('-', "_")).collect();
    let mut external_crates = BTreeSet::new();
    for deps in dependency_tables(&project.cargo) {
        for (key, val) in deps {
            let pkg = dep_package_name(key, val);
            if sdk_library_name(pkg).is_some() {
                continue;
            }
            let normalized = pkg.replace('-', "_");
            if all_mod_ids.contains(pkg)
                || all_mod_ids.contains(key)
                || mod_crates.contains(&normalized)
            {
                continue;
            }
            external_crates.insert(pkg.to_string());
        }
    }
    if !external_crates.is_empty() {
        let list: Vec<String> = external_crates.into_iter().collect();
        return Some(format!(
            "Requires external Cargo crates [{}] (not supported by built-in API compiler; set HORIZON_NATIVE_TOOL)",
            list.join(", ")
        ));
    }

    None
}

fn parse_surface_hashes(bytes: &[u8]) -> Result<HashMap<String, String>> {
    const SECTIONS: &[&str] = &[
        "hooks",
        "traits",
        "handles",
        "functions",
        "macros",
        "types",
        "parts",
        "capabilities",
        "behaviours",
    ];
    let val: serde_json::Value =
        serde_json::from_slice(bytes).context("Failed to parse Horizon surface.json")?;
    let mut map = HashMap::new();
    for section in SECTIONS {
        if let Some(items) = val.get(*section).and_then(serde_json::Value::as_array) {
            for item in items {
                if let (Some(id), Some(hash)) = (
                    item.get("id").and_then(serde_json::Value::as_str),
                    item.get("hash").and_then(serde_json::Value::as_str),
                ) {
                    map.insert(id.to_string(), hash.to_string());
                }
            }
        }
    }
    Ok(map)
}

fn evaluate_uses_verdict(
    bundle: &NativeModBundle,
    surface: &HashMap<String, String>,
) -> CheckVerdict {
    let made_for_fallback = bundle.manifest.native.engine_commit.clone();
    let Some(bytes) = bundle.files.get("uses.json") else {
        return CheckVerdict::Fits {
            made_for: made_for_fallback
                .chars()
                .take(7)
                .collect::<String>(),
        };
    };
    let uses: UsesFile = match serde_json::from_slice(bytes) {
        Ok(u) => u,
        Err(_) => {
            return CheckVerdict::Fits {
                made_for: made_for_fallback.chars().take(7).collect(),
            };
        }
    };
    let made_for = uses
        .made_for
        .filter(|s| !s.is_empty())
        .unwrap_or(made_for_fallback);
    let mut misfits = Vec::new();
    for entry in uses.entries {
        match surface.get(&entry.id) {
            None => misfits.push(Misfit {
                id: entry.id,
                change: serde_json::json!("removed"),
            }),
            Some(now) if now != &entry.hash => misfits.push(Misfit {
                id: entry.id,
                change: serde_json::json!("changed"),
            }),
            Some(_) => {}
        }
    }
    if misfits.is_empty() {
        CheckVerdict::Fits { made_for }
    } else {
        CheckVerdict::DoesNotFit { made_for, misfits }
    }
}

/// Checks Horizon native mods using static manifest/Cargo inspection and `surface.json` hashes
/// without requiring an external Contract-2 `cargo-horizon-mod` binary.
pub fn check_horizon_mods(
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

    let need_surface = mods.iter().zip(refusals.iter()).any(|(m, refusal)| {
        refusal.is_none()
            && m.manifest.native.engine_commit != sdk.index.build.commit
            && m.files.contains_key("uses.json")
    });

    let surface_map = if need_surface {
        push_log(
            console,
            LogLevel::Info,
            format!("Loading Horizon surface.json for {}...", sdk.index.build.commit),
        );
        let path = ensure_surface_file(sdk, cancel)?;
        let bytes = std::fs::read(&path)?;
        Some(parse_surface_hashes(&bytes)?)
    } else {
        None
    };

    let mut rows = Vec::with_capacity(mods.len());
    let mut any_usable = false;
    for (bundle, refusal) in mods.iter().zip(refusals) {
        if let Some(reason) = refusal {
            rows.push(CheckedMod {
                id: bundle.manifest.id.clone(),
                refusal: Some(reason),
                verdict: None,
                needs: None,
            });
            continue;
        }
        let verdict = if bundle.manifest.native.engine_commit == sdk.index.build.commit {
            CheckVerdict::MadeFor
        } else if let Some(map) = &surface_map {
            evaluate_uses_verdict(bundle, map)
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
            any_usable = true;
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
        route: any_usable.then_some(CheckRoute::PrebuiltApi),
        mods: rows,
    })
}

fn dylib_name(crate_name: &str) -> String {
    format!(
        "{}{crate_name}{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    )
}

fn find_sdk_library(deps_dir: &Path, krate: &str) -> Result<PathBuf> {
    for ext in ["so", "dll", "dylib"] {
        for name in [format!("lib{krate}.{ext}"), format!("{krate}.{ext}")] {
            let p = deps_dir.join(name);
            if p.is_file() {
                return Ok(p);
            }
        }
    }
    let prefix = format!("lib{krate}-");
    let exact_rmeta = format!("lib{krate}.rmeta");
    let candidates: Vec<PathBuf> = std::fs::read_dir(deps_dir)
        .with_context(|| format!("Missing SDK deps directory {}", deps_dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let fname = p.file_name().unwrap_or_default().to_string_lossy();
            (fname.starts_with(&prefix) && fname.ends_with(".rmeta")) || fname == exact_rmeta
        })
        .collect();
    match candidates.as_slice() {
        [only] => Ok(only.clone()),
        [] => bail!("Horizon SDK has no library metadata for '{krate}' in {}", deps_dir.display()),
        _ => bail!("Horizon SDK has ambiguous metadata files for '{krate}' in {}", deps_dir.display()),
    }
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
    let mut projects = Vec::with_capacity(active_mods.len());
    for bundle in active_mods {
        let project = parse_project(bundle)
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
                },
                manifest_filename: "horizon-mod.toml".into(),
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
            "functions": [{ "id": "fn:round", "hash": "f2" }]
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
                br#"{"made_for":"old","entries":[{"id":"hook:tick","hash":"h1"}]}"#,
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

        let all = vec![made_for, no_uses, fits_uses, bad_uses, build_rs, patched, forbid, mixin, crates_io];
        let console = Arc::new(Mutex::new(LogBuffer::new()));
        let reply = check_horizon_mods(&all, &sdk, &NativeBuildCancellation::new(), &console).unwrap();
        assert_eq!(reply.contract, Some(CONTRACT));
        assert_eq!(reply.route, Some(CheckRoute::PrebuiltApi));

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
        assert!(by_id("mixin").refusal.as_deref().unwrap().contains("mixins/internals"));
        assert!(by_id("extdep").refusal.as_deref().unwrap().contains("serde"));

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

}
