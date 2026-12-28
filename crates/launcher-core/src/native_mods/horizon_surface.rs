//! Clean-room Horizon `surface.json`, `build-data.tar.xz` (`functions.json`, `internals.json`,
//! `loops.json`), `uses.json` compatibility verifier, and cross-nightly mixin/internals fit check.

use super::NativeBuildCancellation;
use super::package::{InternalDecl, NativeModBundle};
use super::sdk::{CachedSdk, ensure_build_data_dir, fetch_sdk_index};
use super::tool::{CheckVerdict, Misfit, NoListReason};
use crate::security::encode_hex_lower;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;

pub const SURFACE_SECTIONS: &[&str] = &[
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

#[derive(Clone, Debug, Default)]
pub struct SurfaceTypeInfo {
    pub impls: HashSet<String>,
    pub constructible: bool,
    pub fields_hash: Option<String>,
    pub field_names: Vec<String>,
}

/// Parsed Horizon `surface.json` containing both top-level records and nested member records
/// (`hooks[*].fields`, `traits[*].methods`, `traits[*].associated`, `types[*].fields`,
/// `types[*].variants`), along with metadata needed for full `uses.json` fit checks.
#[derive(Clone, Debug, Default)]
pub struct HorizonSurface {
    pub hashes: HashMap<String, String>,
    pub hook_versions: HashMap<String, u64>,
    pub public_paths: HashMap<String, HashSet<String>>,
    pub types: HashMap<String, SurfaceTypeInfo>,
    pub refs: HashMap<String, Vec<String>>,
}

fn leaf_id(id: &str) -> &str {
    let Some((kind, rest)) = id.split_once(':') else {
        return id;
    };
    match kind {
        "capability" | "part" | "behaviour" => rest,
        "hook" => rest.rsplit_once('.').map_or(rest, |(_, m)| m),
        "type" => match rest.rsplit_once('.') {
            Some((_, m)) => m,
            None => rest.rsplit("::").next().unwrap_or(rest),
        },
        _ => rest.rsplit("::").next().unwrap_or(rest),
    }
}

fn read_string_vec(val: &serde_json::Value, key: &str) -> Vec<String> {
    val.get(key)
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn insert_entry_hash_and_refs(surface: &mut HorizonSurface, item: &serde_json::Value) -> Option<String> {
    let id = item.get("id").and_then(serde_json::Value::as_str)?;
    let hash = item.get("hash").and_then(serde_json::Value::as_str)?;
    surface.hashes.insert(id.to_string(), hash.to_string());
    let refs = read_string_vec(item, "refs");
    if !refs.is_empty() {
        surface.refs.insert(id.to_string(), refs);
    }
    Some(id.to_string())
}

/// Parses a Horizon `surface.json` document into [`HorizonSurface`], descending into nested
/// member arrays (`fields`, `methods`, `associated`, `variants`) as well as top-level items.
pub fn parse_surface(bytes: &[u8]) -> Result<HorizonSurface> {
    let val: serde_json::Value =
        serde_json::from_slice(bytes).context("Failed to parse Horizon surface.json")?;
    let mut surface = HorizonSurface::default();

    for section in SURFACE_SECTIONS {
        let Some(items) = val.get(*section).and_then(serde_json::Value::as_array) else {
            continue;
        };
        for item in items {
            let Some(id) = insert_entry_hash_and_refs(&mut surface, item) else {
                continue;
            };

            match *section {
                "hooks" => {
                    if let Some(version) = item.get("version").and_then(serde_json::Value::as_u64) {
                        surface.hook_versions.insert(id.clone(), version);
                    }
                    if let Some(fields) = item.get("fields").and_then(serde_json::Value::as_array) {
                        for field in fields {
                            insert_entry_hash_and_refs(&mut surface, field);
                        }
                    }
                }
                "traits" => {
                    let paths = read_string_vec(item, "paths");
                    if !paths.is_empty() {
                        surface
                            .public_paths
                            .insert(id.clone(), paths.into_iter().collect());
                    }
                    if let Some(methods) = item.get("methods").and_then(serde_json::Value::as_array)
                    {
                        for method in methods {
                            insert_entry_hash_and_refs(&mut surface, method);
                        }
                    }
                    if let Some(associated) =
                        item.get("associated").and_then(serde_json::Value::as_array)
                    {
                        for assoc in associated {
                            insert_entry_hash_and_refs(&mut surface, assoc);
                        }
                    }
                }
                "functions" | "macros" => {
                    let paths = read_string_vec(item, "paths");
                    if !paths.is_empty() {
                        surface
                            .public_paths
                            .insert(id.clone(), paths.into_iter().collect());
                    }
                }
                "types" => {
                    let paths = read_string_vec(item, "paths");
                    if !paths.is_empty() {
                        surface
                            .public_paths
                            .insert(id.clone(), paths.into_iter().collect());
                    }
                    let mut all_refs = read_string_vec(item, "refs");
                    let mut field_names = Vec::new();
                    if let Some(fields) = item.get("fields").and_then(serde_json::Value::as_array) {
                        for field in fields {
                            if let Some(fid) = insert_entry_hash_and_refs(&mut surface, field) {
                                field_names.push(leaf_id(&fid).to_string());
                            }
                            all_refs.extend(read_string_vec(field, "refs"));
                        }
                    }
                    if let Some(variants) =
                        item.get("variants").and_then(serde_json::Value::as_array)
                    {
                        for variant in variants {
                            insert_entry_hash_and_refs(&mut surface, variant);
                            all_refs.extend(read_string_vec(variant, "refs"));
                        }
                    }
                    if !all_refs.is_empty() {
                        surface.refs.insert(id.clone(), all_refs);
                    }
                    let impls = read_string_vec(item, "impls").into_iter().collect();
                    let constructible = item
                        .get("constructible")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false);
                    let fields_hash = item
                        .get("fields_hash")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string);
                    surface.types.insert(
                        id,
                        SurfaceTypeInfo {
                            impls,
                            constructible,
                            fields_hash,
                            field_names,
                        },
                    );
                }
                _ => {}
            }
        }
    }

    Ok(surface)
}

#[derive(Clone, Debug, Default, Deserialize)]
struct UsesFile {
    #[serde(default)]
    schema: Option<u32>,
    #[serde(default)]
    made_for: Option<String>,
    #[serde(default)]
    entries: Vec<UsesEntry>,
}

#[derive(Clone, Debug, Deserialize)]
struct UsesEntry {
    id: String,
    hash: String,
    #[serde(default)]
    impls: Vec<String>,
    #[serde(default)]
    built: Option<String>,
    #[serde(default)]
    fields_hash: Option<String>,
    #[serde(default)]
    fields: Vec<String>,
    #[serde(default)]
    built_at: Option<String>,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    reached_from: Vec<String>,
    #[serde(default)]
    version: Option<u64>,
}

fn member_owner(id: &str, hashes: &HashMap<String, String>) -> Option<String> {
    let (kind, rest) = id.split_once(':')?;
    let owner_path = |r: &str| r.rsplit_once("::").map(|(o, _)| o.to_string());
    match kind {
        "method" | "assoc" => owner_path(rest).map(|p| format!("trait:{p}")),
        "handle" => owner_path(rest).map(|p| {
            let as_type = format!("type:{p}");
            if hashes.contains_key(&as_type) {
                as_type
            } else {
                format!("trait:{p}")
            }
        }),
        "type" | "hook" => rest.rsplit_once('.').map(|(o, _)| format!("{kind}:{o}")),
        _ => None,
    }
}

fn reachable_ids(refs: &HashMap<String, Vec<String>>, start: &str) -> HashSet<String> {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(start.to_string());
    queue.push_back(start);
    while let Some(cur) = queue.pop_front() {
        if let Some(nexts) = refs.get(cur) {
            for nxt in nexts {
                if visited.insert(nxt.clone()) {
                    queue.push_back(nxt.as_str());
                }
            }
        }
    }
    visited
}

/// Evaluates a mod's `uses.json` against a parsed [`HorizonSurface`] and optional `game:*`
/// fingerprint map loaded from `build-data.tar.xz`.
pub fn evaluate_uses_verdict(
    bundle: &NativeModBundle,
    surface: &HorizonSurface,
    game_fingerprints: &HashMap<String, String>,
) -> CheckVerdict {
    let made_for_fallback = bundle.manifest.native.engine_commit.clone();
    let short_fallback: String = made_for_fallback.chars().take(7).collect();
    let Some(bytes) = bundle.files.get("uses.json") else {
        return CheckVerdict::Fits {
            made_for: short_fallback,
        };
    };
    let uses: UsesFile = match serde_json::from_slice(bytes) {
        Ok(u) => u,
        Err(_) => {
            return CheckVerdict::NoList {
                made_for: short_fallback,
                why: Some(NoListReason::Unreadable),
            };
        }
    };
    let made_for = uses
        .made_for
        .filter(|s| !s.is_empty())
        .unwrap_or(made_for_fallback);
    if let Some(schema) = uses.schema
        && schema != 1
    {
        let why = if schema > 1 {
            NoListReason::NewerSchema
        } else {
            NoListReason::OlderTool
        };
        return CheckVerdict::NoList {
            made_for,
            why: Some(why),
        };
    }

    let mut reach_cache: HashMap<String, HashSet<String>> = HashMap::new();
    let mut misfits = Vec::new();
    for entry in uses.entries {
        if entry.id.starts_with("game:") {
            match game_fingerprints.get(&entry.id) {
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
            continue;
        }

        let Some(now_hash) = surface.hashes.get(&entry.id) else {
            misfits.push(Misfit {
                id: entry.id,
                change: serde_json::json!("removed"),
            });
            continue;
        };
        if now_hash != &entry.hash {
            misfits.push(Misfit {
                id: entry.id.clone(),
                change: serde_json::json!("changed"),
            });
        }
        for path in &entry.paths {
            if !surface
                .public_paths
                .get(&entry.id)
                .is_some_and(|paths| paths.contains(path))
            {
                misfits.push(Misfit {
                    id: entry.id.clone(),
                    change: serde_json::json!({ "path": path }),
                });
            }
        }
        if let Some(ty_info) = surface.types.get(&entry.id) {
            for imp in &entry.impls {
                if !ty_info.impls.contains(imp) {
                    misfits.push(Misfit {
                        id: entry.id.clone(),
                        change: serde_json::json!({ "lost-impl": imp }),
                    });
                }
            }
            if matches!(entry.built.as_deref(), Some("full" | "base")) && !ty_info.constructible {
                misfits.push(Misfit {
                    id: entry.id.clone(),
                    change: serde_json::json!({
                        "not-buildable": {
                            "at": entry.built_at.clone().unwrap_or_default()
                        }
                    }),
                });
            }
            if entry.built.as_deref() == Some("full") && entry.fields_hash != ty_info.fields_hash {
                let known: HashSet<&str> = entry.fields.iter().map(String::as_str).collect();
                let gained: Vec<String> = ty_info
                    .field_names
                    .iter()
                    .filter(|f| !known.contains(f.as_str()))
                    .cloned()
                    .collect();
                misfits.push(Misfit {
                    id: entry.id.clone(),
                    change: serde_json::json!({
                        "fields": {
                            "gained": gained,
                            "at": entry.built_at.clone().unwrap_or_default()
                        }
                    }),
                });
            }
        }
        if let Some(owner) = member_owner(&entry.id, &surface.hashes) {
            for from in &entry.reached_from {
                let leads_there = if surface.hashes.contains_key(from) {
                    reach_cache
                        .entry(from.clone())
                        .or_insert_with(|| reachable_ids(&surface.refs, from))
                        .contains(&owner)
                } else {
                    *from == owner
                };
                if !leads_there {
                    misfits.push(Misfit {
                        id: entry.id.clone(),
                        change: serde_json::json!({
                            "route": {
                                "from": from,
                                "owner": owner
                            }
                        }),
                    });
                }
            }
        }
        if let (Some(named), Some(&now)) = (entry.version, surface.hook_versions.get(&entry.id))
            && named != now
        {
            misfits.push(Misfit {
                id: entry.id,
                change: serde_json::json!({
                    "version": { "named": named, "now": now }
                }),
            });
        }
    }

    if misfits.is_empty() {
        CheckVerdict::Fits { made_for }
    } else {
        CheckVerdict::DoesNotFit { made_for, misfits }
    }
}

/// Returns `true` when `uses.json` parses cleanly and contains any `game:*` entry ID
/// (including JSON-escaped spellings such as `game\u003afn:...`).
pub fn uses_json_mentions_game(bytes: &[u8]) -> bool {
    serde_json::from_slice::<UsesFile>(bytes)
        .map(|u| u.entries.iter().any(|e| e.id.starts_with("game:")))
        .unwrap_or(false)
}

// ================================================================================================
// Build-data schemas (`functions.json`, `internals.json`, `loops.json`)
// ================================================================================================

#[derive(Clone, Debug, Deserialize)]
struct BuildDataHeader {
    schema: u32,
    build: BuildDataBuild,
}

#[derive(Clone, Debug, Deserialize)]
struct BuildDataBuild {
    commit: String,
}

fn read_build_data_doc<T: for<'de> Deserialize<'de>>(
    path: &Path,
    file_name: &str,
    expected_commit: Option<&str>,
) -> Result<(String, T)> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("Failed to read build-data file {}", path.display()))?;
    let header: BuildDataHeader = serde_json::from_slice(&bytes)
        .with_context(|| format!("Invalid JSON header in {file_name} ({})", path.display()))?;
    if header.schema != 1 {
        bail!(
            "{file_name} has unsupported build-data schema {} (expected 1)",
            header.schema
        );
    }
    if let Some(want) = expected_commit
        && header.build.commit != want
    {
        bail!(
            "{file_name} describes build {}, expected {want}",
            header.build.commit
        );
    }
    let body: T = serde_json::from_slice(&bytes)
        .with_context(|| format!("Invalid JSON body in {file_name} ({})", path.display()))?;
    Ok((header.build.commit, body))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionIndex {
    #[serde(default)]
    pub crates: BTreeMap<String, CrateModules>,
    #[serde(default)]
    pub functions: BTreeMap<String, IndexedFunction>,
    #[serde(default)]
    pub refused: BTreeMap<String, RefusedFunction>,
    #[serde(default)]
    pub staged_exports: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrateModules {
    pub library: String,
    #[serde(default)]
    pub modules: BTreeMap<String, Vec<ModuleFile>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleFile {
    pub path: String,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexedFunction {
    pub module: String,
    pub file: String,
    pub span: [usize; 2],
    #[serde(default)]
    pub signature_hash: String,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusedFunction {
    pub code: String,
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexedInternal {
    pub path: String,
    pub kind: String,
    #[serde(default)]
    pub cfg: String,
    pub signature: String,
    pub hash: String,
    #[serde(default)]
    pub shape_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedLoop {
    pub name: String,
    pub entry: String,
    pub generic: String,
    pub slot: String,
    pub side: String,
}

impl PublishedLoop {
    pub fn generic_target(&self) -> String {
        let (owner, _) = self.entry.rsplit_once("::").unwrap_or(("", &self.entry));
        if owner.is_empty() {
            self.generic.clone()
        } else {
            format!("{owner}::{}", self.generic)
        }
    }
}

#[derive(Deserialize)]
struct InternalsDoc {
    #[serde(default)]
    internals: Vec<IndexedInternal>,
}

#[derive(Deserialize)]
struct LoopsDoc {
    #[serde(default)]
    loops: Vec<PublishedLoop>,
}

#[derive(Clone, Debug, Default)]
pub struct BuildData {
    pub commit: String,
    pub functions: FunctionIndex,
    pub internals: Vec<IndexedInternal>,
    pub loops: Vec<PublishedLoop>,
    pub game_fingerprints: HashMap<String, String>,
}

/// Strips generic parameter lists (`<...>`) and ASCII whitespace from a Rust path.
pub fn plain_path(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut depth = 0usize;
    for ch in raw.chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            c if depth == 0 && !c.is_whitespace() => out.push(c),
            _ => {}
        }
    }
    out
}

/// Splits a target string into `(module_or_owner_front, qualified_opt, fn_name)`.
pub fn split_target_path(target: &str) -> Option<(String, Option<(String, String, String)>, String)> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Some((front, name)) = split_last_double_colon(trimmed) else {
        return None;
    };
    let fn_name = plain_path(name);
    if fn_name.is_empty() {
        return None;
    }
    // Check for `<Type as Trait>` in the last segment of `front`.
    if let Some((module, qseg)) = split_last_double_colon(front)
        && qseg.trim().starts_with('<')
        && qseg.trim().ends_with('>')
        && let Some(inner) = qseg.trim().strip_prefix('<').and_then(|s| s.strip_suffix('>'))
        && let Some((ty, tr)) = split_top_level_as(inner)
    {
        let mod_plain = plain_path(module);
        let ty_plain = plain_path(ty);
        let tr_plain = plain_path(tr);
        let tr_leaf = tr_plain.rsplit("::").next().unwrap_or(&tr_plain).to_string();
        return Some((
            format!("{mod_plain}::<{ty_plain} as {tr_leaf}>"),
            Some((mod_plain, ty_plain, tr_leaf)),
            fn_name,
        ));
    }
    // Also handle bare `<Type as Trait>::name` without module prefix.
    let front_trim = front.trim();
    if front_trim.starts_with('<')
        && front_trim.ends_with('>')
        && let Some(inner) = front_trim.strip_prefix('<').and_then(|s| s.strip_suffix('>'))
        && let Some((ty, tr)) = split_top_level_as(inner)
    {
        let ty_plain = plain_path(ty);
        let tr_plain = plain_path(tr);
        let tr_leaf = tr_plain.rsplit("::").next().unwrap_or(&tr_plain).to_string();
        return Some((
            format!("<{ty_plain} as {tr_leaf}>"),
            Some((String::new(), ty_plain, tr_leaf)),
            fn_name,
        ));
    }
    Some((plain_path(front), None, fn_name))
}

fn split_last_double_colon(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut i = bytes.len();
    while i >= 2 {
        i -= 1;
        match bytes[i] {
            b'>' => depth += 1,
            b'<' => depth = depth.saturating_sub(1),
            b':' if depth == 0 && bytes[i - 1] == b':' => {
                return Some((&s[..i - 1], &s[i + 1..]));
            }
            _ => {}
        }
    }
    None
}

fn split_top_level_as(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i + 4 <= bytes.len() {
        match bytes[i] {
            b'<' => depth += 1,
            b'>' => depth = depth.saturating_sub(1),
            _ if depth == 0 && &bytes[i..i + 4] == b" as " => {
                return Some((&s[..i], &s[i + 4..]));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Canonicalizes a mixin/bridge/loop function target into its `functions.json` lookup key.
pub fn function_key(target: &str) -> String {
    match split_target_path(target) {
        Some((front, _, name)) => format!("{front}::{name}"),
        None => plain_path(target),
    }
}

pub fn load_build_data(dir: &Path, expected_commit: Option<&str>) -> Result<BuildData> {
    let functions_path = dir.join("functions.json");
    let (commit, functions) = if functions_path.is_file() {
        read_build_data_doc::<FunctionIndex>(&functions_path, "functions.json", expected_commit)?
    } else {
        (expected_commit.unwrap_or("").to_string(), FunctionIndex::default())
    };
    let internals_path = dir.join("internals.json");
    let internals = if internals_path.is_file() {
        read_build_data_doc::<InternalsDoc>(&internals_path, "internals.json", expected_commit)?
            .1
            .internals
    } else {
        Vec::new()
    };
    let loops_path = dir.join("loops.json");
    let loops = if loops_path.is_file() {
        read_build_data_doc::<LoopsDoc>(&loops_path, "loops.json", expected_commit)?
            .1
            .loops
    } else {
        Vec::new()
    };
    let game_fingerprints = compute_game_fingerprints(&functions, &internals, &loops);
    Ok(BuildData {
        commit,
        functions,
        internals,
        loops,
        game_fingerprints,
    })
}

pub fn compute_game_fingerprints(
    functions: &FunctionIndex,
    internals: &[IndexedInternal],
    loops: &[PublishedLoop],
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (path, entry) in &functions.functions {
        out.insert(format!("game:fn:{path}"), entry.sha256.clone());
    }
    for item in loops {
        let generic_target = item.generic_target();
        let mut hasher = Sha256::new();
        for part in [
            item.entry.as_str(),
            item.generic.as_str(),
            item.slot.as_str(),
            item.side.as_str(),
            functions
                .functions
                .get(&item.entry)
                .map(|f| f.sha256.as_str())
                .unwrap_or(""),
            functions
                .functions
                .get(&generic_target)
                .map(|f| f.sha256.as_str())
                .unwrap_or(""),
        ] {
            hasher.update((part.len() as u64).to_le_bytes());
            hasher.update(part.as_bytes());
        }
        out.insert(
            format!("game:loop:{}", item.name),
            encode_hex_lower(&hasher.finalize()),
        );
    }
    let mut by_path: HashMap<&str, (HashSet<&str>, &str)> = HashMap::new();
    for item in internals {
        if item.shape_only || !item.cfg.is_empty() {
            continue;
        }
        out.insert(
            format!("game:internal:{}:{}", item.kind, item.path),
            item.hash.clone(),
        );
        let slot = by_path
            .entry(item.path.as_str())
            .or_insert_with(|| (HashSet::new(), item.hash.as_str()));
        slot.0.insert(item.kind.as_str());
    }
    for (path, (kinds, hash)) in by_path {
        if kinds.len() == 1 {
            out.insert(format!("game:internal:any:{path}"), hash.to_string());
        }
    }
    out
}

pub fn load_game_fingerprints(build_data_dir: &Path) -> Result<HashMap<String, String>> {
    Ok(load_build_data(build_data_dir, None)?.game_fingerprints)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InternalLookupError {
    Missing { mod_id: String, path: String },
    Changed { mod_id: String, path: String, signature: String },
    Gated { mod_id: String, path: String },
    Ambiguous { mod_id: String, path: String, kinds: Vec<String> },
    InvalidPath { path: String },
}

impl std::fmt::Display for InternalLookupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing { mod_id, path } => write!(
                f,
                "E_INTERNAL_MISSING: {mod_id} uses {path}, which is not exposed by this Horizon build"
            ),
            Self::Changed { mod_id, path, signature } => write!(
                f,
                "E_INTERNAL_CHANGED: {mod_id} uses {path}, whose signature is now {signature}"
            ),
            Self::Gated { mod_id, path } => write!(
                f,
                "E_INTERNAL_GATED: {mod_id} uses {path}, which only exists under a cfg predicate"
            ),
            Self::Ambiguous { mod_id, path, kinds } => write!(
                f,
                "E_INTERNAL_AMBIGUOUS: {mod_id} uses {path}, which has multiple kinds [{}]",
                kinds.join(", ")
            ),
            Self::InvalidPath { path } => write!(
                f,
                "E_INTERNAL_PATH: {path} cannot be re-exported as a declared internal"
            ),
        }
    }
}

impl std::error::Error for InternalLookupError {}

pub fn resolve_internal<'a>(
    entries: &'a [IndexedInternal],
    mod_id: &str,
    path: &str,
    kind: Option<&str>,
) -> std::result::Result<&'a IndexedInternal, InternalLookupError> {
    let candidates: Vec<&IndexedInternal> = entries
        .iter()
        .filter(|e| e.path == path && !e.shape_only)
        .collect();
    if kind.is_none() {
        let kinds: BTreeSet<String> = candidates.iter().map(|e| e.kind.clone()).collect();
        if kinds.len() > 1 {
            return Err(InternalLookupError::Ambiguous {
                mod_id: mod_id.to_string(),
                path: path.to_string(),
                kinds: kinds.into_iter().collect(),
            });
        }
    }
    let mut gated = false;
    for entry in candidates
        .into_iter()
        .filter(|e| kind.is_none_or(|k| e.kind == k))
    {
        if entry.cfg.is_empty() {
            return Ok(entry);
        }
        gated = true;
    }
    if gated {
        Err(InternalLookupError::Gated {
            mod_id: mod_id.to_string(),
            path: path.to_string(),
        })
    } else {
        Err(InternalLookupError::Missing {
            mod_id: mod_id.to_string(),
            path: path.to_string(),
        })
    }
}

pub fn check_internal_decl(
    entries: &[IndexedInternal],
    mod_id: &str,
    decl: &InternalDecl,
) -> std::result::Result<(), InternalLookupError> {
    let entry = resolve_internal(entries, mod_id, &decl.path, decl.kind.as_deref())?;
    if decl.hash.as_deref().is_some_and(|h| h != entry.hash) {
        return Err(InternalLookupError::Changed {
            mod_id: mod_id.to_string(),
            path: decl.path.clone(),
            signature: entry.signature.clone(),
        });
    }
    Ok(())
}

/// Evaluates cross-nightly compatibility for a Horizon mod using mixins, modules, bridges, loops,
/// or declared `[[internals]]` against the target SDK's `build-data` (and optionally the mod's
/// pinned SDK `build-data` for signature comparison).
#[allow(clippy::too_many_arguments)]
pub fn evaluate_game_code_verdict(
    data_root: &Path,
    bundle: &NativeModBundle,
    uses_raw_internals: bool,
    target_sdk: &CachedSdk,
    target_data: &BuildData,
    surface: Option<&HorizonSurface>,
    cancel: &NativeBuildCancellation,
) -> CheckVerdict {
    let made_for = bundle.manifest.native.engine_commit.clone();
    if bundle.manifest.native.game != target_sdk.index.build.game {
        return CheckVerdict::Exact {
            made_for,
            why: format!(
                "game version {} != {}",
                bundle.manifest.native.game, target_sdk.index.build.game
            ),
        };
    }
    if uses_raw_internals {
        return CheckVerdict::Exact {
            made_for,
            why: "raw horizon-internals dependency without [[internals]] declarations".into(),
        };
    }

    let needs_old_data = !bundle.manifest.native.loop_rows.is_empty()
        || !bundle.manifest.native.module_rows.is_empty()
        || bundle
            .manifest
            .native
            .bridge_rows
            .iter()
            .any(|b| b.kind == "INVOKE")
        || bundle
            .manifest
            .native
            .mixin_rows
            .iter()
            .any(|m| m.kind != "OVERWRITE");

    let old_data_loaded: Option<Result<BuildData>> = if needs_old_data {
        Some(fetch_sdk_index(data_root, &target_sdk.engine, &made_for).and_then(|old_sdk| {
            let dir = ensure_build_data_dir(&old_sdk, cancel)?;
            load_build_data(&dir, Some(&made_for))
        }))
    } else {
        None
    };
    let old_data_res: Option<Result<&BuildData, String>> = old_data_loaded
        .as_ref()
        .map(|r| r.as_ref().map_err(|e| format!("{e:#}")));

    evaluate_game_code_verdict_inner(
        bundle,
        uses_raw_internals,
        &target_sdk.index.build.game,
        target_data,
        surface,
        old_data_res,
    )
}

fn evaluate_game_code_verdict_inner(
    bundle: &NativeModBundle,
    uses_raw_internals: bool,
    target_game: &str,
    target_data: &BuildData,
    surface: Option<&HorizonSurface>,
    old_data_res: Option<Result<&BuildData, String>>,
) -> CheckVerdict {
    let made_for = bundle.manifest.native.engine_commit.clone();
    if bundle.manifest.native.game != target_game {
        return CheckVerdict::Exact {
            made_for,
            why: format!("game version {} != {}", bundle.manifest.native.game, target_game),
        };
    }
    if uses_raw_internals {
        return CheckVerdict::Exact {
            made_for,
            why: "raw horizon-internals dependency without [[internals]] declarations".into(),
        };
    }

    let old_data = old_data_res.as_ref().and_then(|r| r.as_ref().ok().copied());
    let mut misfits = Vec::new();
    let mod_id = &bundle.manifest.id;

    for decl in &bundle.manifest.internals {
        if let Err(err) = check_internal_decl(&target_data.internals, mod_id, decl) {
            let change = match err {
                InternalLookupError::Missing { .. } => serde_json::json!("removed"),
                _ => serde_json::json!("changed"),
            };
            let kind = decl.kind.as_deref().unwrap_or("any");
            misfits.push(Misfit {
                id: format!("game:internal:{kind}:{}", decl.path),
                change,
            });
        }
    }

    for loop_row in &bundle.manifest.native.loop_rows {
        let Some(target_loop) = target_data
            .loops
            .iter()
            .find(|l| l.name == loop_row.loop_name)
        else {
            misfits.push(Misfit {
                id: format!("game:loop:{}", loop_row.loop_name),
                change: serde_json::json!("removed"),
            });
            continue;
        };
        if let Some(old) = &old_data
            && let Some(old_loop) = old.loops.iter().find(|l| l.name == loop_row.loop_name)
            && (old_loop.entry != target_loop.entry
                || old_loop.generic != target_loop.generic
                || old_loop.slot != target_loop.slot
                || old_loop.side != target_loop.side)
        {
            misfits.push(Misfit {
                id: format!("game:loop:{}", loop_row.loop_name),
                change: serde_json::json!("changed"),
            });
        }
    }

    for module in &bundle.manifest.native.module_rows {
        let find_parent = |idx: &FunctionIndex| -> Option<String> {
            let modules = &idx.crates.get("horizon_client")?.modules;
            let mut owners = modules
                .iter()
                .filter(|(_, files)| files.iter().any(|f| f.path == module.file));
            let (path, _) = owners.next()?;
            (owners.next().is_none()
                && !modules.contains_key(&format!("{path}::{}", module.name)))
            .then(|| path.clone())
        };
        let Some(target_parent) = find_parent(&target_data.functions) else {
            misfits.push(Misfit {
                id: format!("module:{}", module.file),
                change: serde_json::json!("removed"),
            });
            continue;
        };
        if let Some(old) = &old_data
            && find_parent(&old.functions).as_deref() != Some(target_parent.as_str())
        {
            misfits.push(Misfit {
                id: format!("module:{}", module.file),
                change: serde_json::json!("changed"),
            });
        }
    }

    for bridge in &bundle.manifest.native.bridge_rows {
        if bridge.kind == "INVOKE" {
            let key = function_key(&bridge.target);
            let Some(target_fn) = target_data.functions.functions.get(&key) else {
                misfits.push(Misfit {
                    id: format!("game:fn:{key}"),
                    change: serde_json::json!("removed"),
                });
                continue;
            };
            if let Some(old) = &old_data
                && let Some(old_fn) = old.functions.functions.get(&key)
                && old_fn.sha256 != target_fn.sha256
            {
                misfits.push(Misfit {
                    id: format!("game:fn:{key}"),
                    change: serde_json::json!("changed"),
                });
            }
        } else {
            let krate = bridge.target.split("::").next().unwrap_or("");
            if !target_data.functions.crates.contains_key(krate) {
                misfits.push(Misfit {
                    id: format!("bridge:{}", bridge.target),
                    change: serde_json::json!("removed"),
                });
            }
        }
    }

    for mixin in &bundle.manifest.native.mixin_rows {
        let key = function_key(&mixin.target);
        if target_data.functions.refused.contains_key(&key) {
            let reason = target_data.functions.refused[&key].why.clone();
            misfits.push(Misfit {
                id: format!("game:fn:{key}"),
                change: serde_json::json!({ "not-buildable": { "at": reason } }),
            });
            continue;
        }
        let Some(target_fn) = target_data.functions.functions.get(&key) else {
            misfits.push(Misfit {
                id: format!("game:fn:{key}"),
                change: serde_json::json!("removed"),
            });
            continue;
        };
        if mixin.kind == "OVERWRITE"
            && mixin.fingerprint.as_deref() != Some(target_fn.sha256.as_str())
        {
            misfits.push(Misfit {
                id: format!("game:fn:{key}"),
                change: serde_json::json!("changed"),
            });
            continue;
        }
        if let Some(old) = &old_data
            && let Some(old_fn) = old.functions.functions.get(&key)
            && !old_fn.signature_hash.is_empty()
            && !target_fn.signature_hash.is_empty()
            && old_fn.signature_hash != target_fn.signature_hash
        {
            misfits.push(Misfit {
                id: format!("game:fn:{key}"),
                change: serde_json::json!("changed"),
            });
        }
    }

    let mut uses_no_list: Option<CheckVerdict> = None;
    if let Some(surf) = surface
        && bundle.files.contains_key("uses.json")
    {
        match evaluate_uses_verdict(bundle, surf, &target_data.game_fingerprints) {
            CheckVerdict::DoesNotFit {
                misfits: uses_misfits,
                ..
            } => misfits.extend(uses_misfits),
            v @ CheckVerdict::NoList { .. } => {
                uses_no_list = Some(v);
            }
            _ => {}
        }
    }

    if !misfits.is_empty() {
        CheckVerdict::DoesNotFit { made_for, misfits }
    } else if let Some(no_list) = uses_no_list {
        no_list
    } else if let Some(Err(err_msg)) = old_data_res {
        CheckVerdict::Exact {
            made_for,
            why: format!("could not load pinned build-data for signature comparison: {err_msg}"),
        }
    } else {
        CheckVerdict::Fits { made_for }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineId;
    use crate::native_mods::package::{
        BridgeSpec, MixinSpec, ModSide, NativeModManifest, NativeSection, SupportModuleSpec,
    };
    use crate::native_mods::sdk::{SdkBuildInfo, SdkIndex, SdkInputs, SdkMixinsInfo, SdkToolchainInfo};
    use std::path::PathBuf;

    fn mk_bundle(
        id: &str,
        commit: &str,
        game: &str,
        native: NativeSection,
        uses_json: Option<&[u8]>,
    ) -> NativeModBundle {
        let mut files = BTreeMap::new();
        files.insert("horizon-mod.toml".into(), b"id='x'\n".to_vec());
        files.insert("Cargo.toml".into(), b"[package]\nname='x'\nversion='1.0.0'\n".to_vec());
        files.insert("src/lib.rs".into(), b"pub fn hooks() {}\n".to_vec());
        if let Some(u) = uses_json {
            files.insert("uses.json".into(), u.to_vec());
        }
        NativeModBundle {
            manifest: NativeModManifest {
                id: id.into(),
                name: id.into(),
                version: "1.0.0".into(),
                description: String::new(),
                authors: vec![],
                side: ModSide::Client,
                dependencies: vec![],
                native: NativeSection {
                    game: game.into(),
                    engine_commit: commit.into(),
                    ..native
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

    #[test]
    fn parses_nested_surface_records_and_avoids_false_positive_removed() {
        let surface_json = serde_json::json!({
            "schema": 2,
            "hooks": [{
                "id": "hook:tick",
                "hash": "ht1",
                "version": 3,
                "fields": [{ "id": "hook:tick.ctx", "hash": "hf1", "refs": ["trait:Hooks"] }]
            }],
            "traits": [{
                "id": "trait:Hooks",
                "hash": "tr1",
                "paths": ["prelude::Hooks"],
                "refs": ["trait:wire::Wire"],
                "methods": [{ "id": "method:Hooks::register", "hash": "m1", "refs": [] }],
                "associated": [{ "id": "assoc:Hooks::Item", "hash": "a1", "refs": [] }]
            }, {
                "id": "trait:wire::Wire",
                "hash": "tr2",
                "methods": [{ "id": "method:wire::Wire::take", "hash": "m2", "refs": [] }]
            }],
            "types": [{
                "id": "type:ArmPose",
                "hash": "ty1",
                "paths": ["render::ArmPose"],
                "impls": ["Clone", "Debug"],
                "constructible": true,
                "fields_hash": "fh1",
                "fields": [{ "id": "type:ArmPose.strength", "hash": "tf1" }],
                "variants": [
                    { "id": "type:ArmPose.Bow", "hash": "tv1" },
                    { "id": "type:ArmPose.Item", "hash": "tv2" }
                ]
            }]
        });
        let surface = parse_surface(&serde_json::to_vec(&surface_json).unwrap()).unwrap();
        assert_eq!(surface.hashes.get("hook:tick.ctx").map(String::as_str), Some("hf1"));
        assert_eq!(surface.hashes.get("method:Hooks::register").map(String::as_str), Some("m1"));
        assert_eq!(surface.hashes.get("assoc:Hooks::Item").map(String::as_str), Some("a1"));
        assert_eq!(surface.hashes.get("method:wire::Wire::take").map(String::as_str), Some("m2"));
        assert_eq!(surface.hashes.get("type:ArmPose.strength").map(String::as_str), Some("tf1"));
        assert_eq!(surface.hashes.get("type:ArmPose.Bow").map(String::as_str), Some("tv1"));
        assert_eq!(surface.hashes.get("type:ArmPose.Item").map(String::as_str), Some("tv2"));

        let uses = serde_json::json!({
            "schema": 1,
            "made_for": "050b30414bdb49c022cc73e0bcdee6af25f6ea6a",
            "entries": [
                { "id": "hook:tick", "hash": "ht1", "version": 3 },
                { "id": "hook:tick.ctx", "hash": "hf1" },
                { "id": "method:Hooks::register", "hash": "m1", "reached_from": ["trait:Hooks"] },
                { "id": "method:wire::Wire::take", "hash": "m2", "reached_from": ["trait:Hooks"] },
                { "id": "assoc:Hooks::Item", "hash": "a1" },
                { "id": "type:ArmPose", "hash": "ty1", "paths": ["render::ArmPose"], "impls": ["Clone"], "built": "full", "fields_hash": "fh1", "fields": ["strength"] },
                { "id": "type:ArmPose.Bow", "hash": "tv1" },
                { "id": "type:ArmPose.Item", "hash": "tv2" }
            ]
        });
        let b = mk_bundle("force_join", &"0".repeat(40), "26.4.1", NativeSection::default(), Some(&serde_json::to_vec(&uses).unwrap()));
        let verdict = evaluate_uses_verdict(&b, &surface, &HashMap::new());
        assert!(matches!(verdict, CheckVerdict::Fits { .. }), "got {verdict:?}");
    }

    #[test]
    fn evaluate_uses_checks_paths_impls_fields_routes_versions_schema_and_game_entries() {
        let surface_json = serde_json::json!({
            "schema": 2,
            "hooks": [{ "id": "hook:tick", "hash": "ht1", "version": 2 }],
            "traits": [
                { "id": "trait:Host", "hash": "h1", "paths": ["api::Host"], "refs": [] },
                { "id": "trait:Sub", "hash": "s1", "methods": [{ "id": "method:Sub::go", "hash": "mg1" }] }
            ],
            "types": [{
                "id": "type:Cfg",
                "hash": "t1",
                "paths": ["cfg::Cfg"],
                "impls": ["Clone"],
                "constructible": false,
                "fields_hash": "new_fh",
                "fields": [
                    { "id": "type:Cfg.a", "hash": "fa" },
                    { "id": "type:Cfg.b", "hash": "fb" }
                ]
            }]
        });
        let surface = parse_surface(&serde_json::to_vec(&surface_json).unwrap()).unwrap();
        let game = HashMap::from([("game:fn:horizon_client::foo".into(), "abc".into())]);

        let uses = serde_json::json!({
            "schema": 1,
            "made_for": "old",
            "entries": [
                { "id": "hook:tick", "hash": "ht1", "version": 1 },
                { "id": "type:Cfg", "hash": "t1", "paths": ["old::Cfg"], "impls": ["Copy"], "built": "full", "fields_hash": "old_fh", "fields": ["a"], "built_at": "src/lib.rs:5" },
                { "id": "method:Sub::go", "hash": "mg1", "reached_from": ["trait:Host"] },
                { "id": "game:fn:horizon_client::foo", "hash": "zzz" }
            ]
        });
        let b = mk_bundle("m", &"a".repeat(40), "26.4.1", NativeSection::default(), Some(&serde_json::to_vec(&uses).unwrap()));
        let verdict = evaluate_uses_verdict(&b, &surface, &game);
        match verdict {
            CheckVerdict::DoesNotFit { misfits, .. } => {
                let text = misfits.iter().map(Misfit::describe).collect::<Vec<_>>().join(" | ");
                assert!(text.contains("version mismatch"), "{text}");
                assert!(text.contains("path changed"), "{text}");
                assert!(text.contains("lost impl Copy"), "{text}");
                assert!(text.contains("not buildable"), "{text}");
                assert!(text.contains("fields gained [b]"), "{text}");
                assert!(text.contains("route changed from trait:Host"), "{text}");
                assert!(text.contains("game:fn:horizon_client::foo (changed)"), "{text}");
            }
            other => panic!("expected DoesNotFit, got {other:?}"),
        }

        let future = mk_bundle("f", &"a".repeat(40), "26.4.1", NativeSection::default(), Some(br#"{"schema":2,"made_for":"x","entries":[]}"#));
        assert!(matches!(
            evaluate_uses_verdict(&future, &surface, &game),
            CheckVerdict::NoList { why: Some(NoListReason::NewerSchema), .. }
        ));
    }

    #[test]
    fn function_key_strips_generics_spaces_and_trait_module_prefix() {
        assert_eq!(
            function_key("horizon_client::game::debug_lines::Game<'_>::debug_entry_lines"),
            "horizon_client::game::debug_lines::Game::debug_entry_lines"
        );
        assert_eq!(
            function_key("horizon_client::game::<BuildingObstruction as foo::bar::EntityObstructionWorld>::obstruction_candidates"),
            "horizon_client::game::<BuildingObstruction as EntityObstructionWorld>::obstruction_candidates"
        );
        assert_eq!(
            function_key("horizon_client_render::chat::Chat::push_message"),
            "horizon_client_render::chat::Chat::push_message"
        );
    }

    #[test]
    fn evaluate_game_code_verdict_checks_functions_modules_bridges_and_game_version() {
        let tmp = std::env::temp_dir().join(format!("hs-gc-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let target_commit = "b".repeat(40);
        let mod_commit = "a".repeat(40);
        let old_sdk_dir = tmp.join("native/sdk/horizon").join(&mod_commit);
        std::fs::create_dir_all(&old_sdk_dir).unwrap();
        let old_sdk_json = serde_json::json!({
            "schema": 1,
            "package_format": 6,
            "build": { "commit": mod_commit, "game": "26.4.1", "date": "2026-12-27" },
            "toolchain": { "rust": "1.99.1" },
            "mixins": { "rev": "e".repeat(40), "patch": "" },
            "assets": {}
        });
        std::fs::write(
            old_sdk_dir.join("sdk.json"),
            serde_json::to_vec(&old_sdk_json).unwrap(),
        )
        .unwrap();

        let sdk = CachedSdk {
            index: SdkIndex {
                schema: 1,
                package_format: 6,
                build: SdkBuildInfo {
                    commit: target_commit.clone(),
                    game: "26.4.1".into(),
                    date: "2026-12-28".into(),
                    nightly: None,
                },
                toolchain: SdkToolchainInfo { rust: "1.99.1".into() },
                mixins: SdkMixinsInfo { rev: "e".repeat(40), patch: String::new() },
                assets: BTreeMap::new(),
                inputs: SdkInputs::default(),
            },
            sha256: "0".repeat(64),
            dir: tmp.clone(),
            base: crate::native_mods::sdk::SdkBase::Dir(tmp.clone()),
            engine: EngineId::new("horizon"),
        };
        let mut crates = BTreeMap::new();
        crates.insert(
            "horizon_client".into(),
            CrateModules {
                library: "horizon_client".into(),
                modules: BTreeMap::from([(
                    "horizon_client::game".into(),
                    vec![ModuleFile {
                        path: "crates/horizon-client/src/game.rs".into(),
                        sha256: "0".repeat(64),
                    }],
                )]),
            },
        );
        let mut functions = BTreeMap::new();
        functions.insert(
            "horizon_client::game::Game::tick".into(),
            IndexedFunction {
                module: "horizon_client::game".into(),
                file: "crates/horizon-client/src/game.rs".into(),
                span: [0, 10],
                signature_hash: "sig1".into(),
                sha256: "f".repeat(64),
            },
        );
        let data = BuildData {
            commit: target_commit.clone(),
            functions: FunctionIndex {
                crates,
                functions,
                refused: BTreeMap::new(),
                staged_exports: BTreeSet::new(),
            },
            internals: vec![],
            loops: vec![],
            game_fingerprints: HashMap::new(),
        };

        let ok_mod = mk_bundle(
            "betterf3",
            &mod_commit,
            "26.4.1",
            NativeSection {
                has_mixins: true,
                has_modules: true,
                has_bridges: true,
                mixin_rows: vec![MixinSpec {
                    id: "tick".into(),
                    target: "horizon_client::game::Game<'_>::tick".into(),
                    kind: "HEAD".into(),
                    helper: "src/m.rs".into(),
                    fingerprint: None,
                    options: toml::Table::new(),
                }],
                module_rows: vec![SupportModuleSpec {
                    id: "m".into(),
                    file: "crates/horizon-client/src/game.rs".into(),
                    name: "helper".into(),
                    source: "src/h.rs".into(),
                    visibility: None,
                }],
                bridge_rows: vec![BridgeSpec {
                    id: "b".into(),
                    kind: "INVOKE".into(),
                    target: "horizon_client::game::Game::tick".into(),
                    member: None,
                    fields: toml::Table::new(),
                }],
                ..Default::default()
            },
            None,
        );
        let cancel = NativeBuildCancellation::new();
        let v_missing_old =
            evaluate_game_code_verdict(&tmp, &ok_mod, false, &sdk, &data, None, &cancel);
        assert!(
            matches!(&v_missing_old, CheckVerdict::Exact { why, .. } if why.contains("pinned build-data") && why.contains("build-data.tar.xz")),
            "expected Exact when pinned build-data is unavailable, got {v_missing_old:?}"
        );

        let v_with_old = evaluate_game_code_verdict_inner(
            &ok_mod,
            false,
            "26.4.1",
            &data,
            None,
            Some(Ok(&data)),
        );
        assert!(matches!(v_with_old, CheckVerdict::Fits { .. }), "got {v_with_old:?}");

        let mut drifted_old = data.clone();
        drifted_old
            .functions
            .functions
            .get_mut("horizon_client::game::Game::tick")
            .unwrap()
            .signature_hash = "sig_old".into();
        let v_drifted = evaluate_game_code_verdict_inner(
            &ok_mod,
            false,
            "26.4.1",
            &data,
            None,
            Some(Ok(&drifted_old)),
        );
        assert!(matches!(v_drifted, CheckVerdict::DoesNotFit { .. }), "got {v_drifted:?}");

        let overwrite_only = mk_bundle(
            "ow",
            &mod_commit,
            "26.4.1",
            NativeSection {
                has_mixins: true,
                mixin_rows: vec![MixinSpec {
                    id: "tick".into(),
                    target: "horizon_client::game::Game::tick".into(),
                    kind: "OVERWRITE".into(),
                    helper: "src/m.rs".into(),
                    fingerprint: Some("f".repeat(64)),
                    options: toml::Table::new(),
                }],
                ..Default::default()
            },
            None,
        );
        let v_ow =
            evaluate_game_code_verdict(&tmp, &overwrite_only, false, &sdk, &data, None, &cancel);
        assert!(matches!(v_ow, CheckVerdict::Fits { .. }), "got {v_ow:?}");

        let wrong_game = mk_bundle("wg", &mod_commit, "26.3", NativeSection { has_mixins: true, ..Default::default() }, None);
        assert!(matches!(
            evaluate_game_code_verdict(&tmp, &wrong_game, false, &sdk, &data, None, &cancel),
            CheckVerdict::Exact { .. }
        ));

        let missing_fn = mk_bundle(
            "mf",
            &mod_commit,
            "26.4.1",
            NativeSection {
                has_mixins: true,
                mixin_rows: vec![MixinSpec {
                    id: "gone".into(),
                    target: "horizon_client::game::Game::missing".into(),
                    kind: "HEAD".into(),
                    helper: "src/m.rs".into(),
                    fingerprint: None,
                    options: toml::Table::new(),
                }],
                ..Default::default()
            },
            None,
        );
        assert!(matches!(
            evaluate_game_code_verdict(&tmp, &missing_fn, false, &sdk, &data, None, &cancel),
            CheckVerdict::DoesNotFit { .. }
        ));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn evaluate_game_code_verdict_propagates_unusable_uses_json() {
        let mod_commit = "a".repeat(40);
        let data = BuildData {
            commit: "b".repeat(40),
            functions: FunctionIndex::default(),
            internals: vec![],
            loops: vec![],
            game_fingerprints: HashMap::new(),
        };
        let surf = HorizonSurface::default();

        let malformed = mk_bundle(
            "bad",
            &mod_commit,
            "26.4.1",
            NativeSection::default(),
            Some(b"{not valid json"),
        );
        assert!(matches!(
            evaluate_game_code_verdict_inner(&malformed, false, "26.4.1", &data, Some(&surf), None),
            CheckVerdict::NoList { why: Some(NoListReason::Unreadable), .. }
        ));

        let newer = mk_bundle(
            "new",
            &mod_commit,
            "26.4.1",
            NativeSection::default(),
            Some(br#"{"schema":2,"entries":[]}"#),
        );
        assert!(matches!(
            evaluate_game_code_verdict_inner(&newer, false, "26.4.1", &data, Some(&surf), None),
            CheckVerdict::NoList { why: Some(NoListReason::NewerSchema), .. }
        ));
    }

    #[test]
    fn uses_json_mentions_game_decodes_json_escapes() {
        assert!(uses_json_mentions_game(
            br#"{"schema":1,"entries":[{"id":"game\u003afn:horizon_client::foo","hash":"h"}]}"#
        ));
        assert!(!uses_json_mentions_game(
            br#"{"schema":1,"entries":[{"id":"fn:mod_api::bar","hash":"h"}]}"#
        ));
        assert!(!uses_json_mentions_game(b"{invalid"));
    }
}
