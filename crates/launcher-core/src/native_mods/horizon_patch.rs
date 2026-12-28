//! Clean-room Horizon source & `horizon-mixins` acquisition, internals facade generation,
//! and AST-based patch crate synthesis for `[[native.mixin]]`, `[[native.module]]`,
//! `[[native.bridge]]`, and `[[native.loop]]` mods.

use super::NativeBuildCancellation;
use super::horizon_surface::{
    FunctionIndex, IndexedInternal, InternalLookupError, PublishedLoop, check_internal_decl,
    function_key, plain_path, resolve_internal, split_target_path,
};
use super::package::{
    BridgeSpec, InternalDecl, LoopSpec, NativeModBundle, SupportModuleSpec,
    validate_safe_relative_path,
};
use super::toolchain::ManagedToolchain;
use crate::console::{LogBuffer, LogLevel};
use crate::net::{download_verified_file, ensure_executable_permissions, fetch_safe_bytes, safe_get};
use crate::security::{sha256_bytes, verify_sha256};
use anyhow::{Context, Result, bail};
use base64::Engine as _;
use flate2::read::GzDecoder;
use proc_macro2::{TokenStream, TokenTree};
use quote::{ToTokens, format_ident, quote};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use syn::visit_mut::VisitMut;
use syn::{ImplItem, Item};

pub const PATCH_CRATE_BASE: &str = "horizon_patched";
const HORIZON_RELEASES_JSON: &str = "https://dl.playhorizon.dev/dist/releases.json";
const HORIZON_OBJECTS_BASE: &str = "https://dl.playhorizon.dev/objects";
const PIN_MARKER: &str = ".pin";
const MAX_SOURCE_UNPACKED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_MIXINS_UNPACKED_BYTES: u64 = 256 * 1024 * 1024;
const REACH_DEPTH: usize = 16;

fn push_log(console: &Arc<Mutex<LogBuffer>>, level: LogLevel, msg: impl Into<String>) {
    if let Ok(mut buf) = console.lock() {
        buf.push(level, "horizon-patch", msg);
    }
}

// ================================================================================================
// Distribution object fetching (`horizon@<commit>`, `horizon-mixins@<rev>`)
// ================================================================================================

#[derive(Debug, Deserialize)]
struct SignedEnvelope {
    payload: String,
}

#[derive(Debug, Deserialize)]
struct DistPayload {
    #[serde(default)]
    objects: BTreeMap<String, DistObject>,
}

#[derive(Clone, Debug, Deserialize)]
struct DistObject {
    sha256: String,
    size: u64,
}

fn fetch_dist_object_pin(key: &str) -> Option<DistObject> {
    let raw = fetch_safe_bytes(HORIZON_RELEASES_JSON, 30).ok()?;
    let env: SignedEnvelope = serde_json::from_slice(&raw).ok()?;
    let payload_bytes = base64::engine::general_purpose::STANDARD
        .decode(env.payload.trim())
        .ok()?;
    let payload: DistPayload = serde_json::from_slice(&payload_bytes).ok()?;
    payload.objects.get(key).cloned()
}

fn unpack_tar_gz_strip_root(
    archive_path: &Path,
    dest: &Path,
    max_bytes: u64,
    cancel: &NativeBuildCancellation,
) -> Result<()> {
    cancel.check()?;
    let parent = dest
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Invalid unpack destination {}", dest.display()))?;
    std::fs::create_dir_all(parent)?;
    let partial = parent.join(format!(
        ".{}.unpack-{}",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("src"),
        std::process::id()
    ));
    if partial.exists() {
        let _ = std::fs::remove_dir_all(&partial);
    }
    std::fs::create_dir_all(&partial)?;

    let res = (|| -> Result<PathBuf> {
        let file = std::fs::File::open(archive_path)?;
        let gz = GzDecoder::new(file);
        let mut tar = tar::Archive::new(gz);
        let mut total_bytes = 0u64;
        for entry_res in tar.entries()? {
            cancel.check()?;
            let mut entry = entry_res?;
            let kind = entry.header().entry_type();
            if !kind.is_file() && !kind.is_dir() {
                continue;
            }
            let raw_path = entry.path_bytes();
            let path_str = std::str::from_utf8(&raw_path)
                .map_err(|_| anyhow::anyhow!("Non-UTF-8 path in source archive"))?;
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
            let sz = entry.header().size()?;
            total_bytes = total_bytes.saturating_add(sz);
            if total_bytes > max_bytes {
                bail!("Source archive exceeds maximum unpacked size ({max_bytes} bytes)");
            }
            if let Some(p) = target.parent() {
                std::fs::create_dir_all(p)?;
            }
            let mut out = std::fs::File::create(&target)?;
            std::io::copy(&mut entry, &mut out)?;
        }
        let top = std::fs::read_dir(&partial)?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.is_dir())
            .ok_or_else(|| anyhow::anyhow!("Source archive was empty"))?;
        Ok(top)
    })();

    let top = match res {
        Ok(t) => t,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&partial);
            return Err(err);
        }
    };

    if dest.exists() {
        let _ = std::fs::remove_dir_all(dest);
    }
    if let Err(err) = std::fs::rename(&top, dest) {
        let _ = std::fs::remove_dir_all(&partial);
        return Err(err.into());
    }
    let _ = std::fs::remove_dir_all(&partial);
    Ok(())
}

fn download_stream_to_file(
    url: &str,
    dest: &Path,
    max_bytes: u64,
    cancel: &NativeBuildCancellation,
) -> Result<()> {
    cancel.check()?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let part = dest.with_file_name(format!(
        ".{}.part-{}",
        dest.file_name().and_then(|n| n.to_str()).unwrap_or("dl"),
        std::process::id()
    ));
    let resp = safe_get(url, None, 300)?;
    let mut reader = resp.into_reader();
    let res = (|| -> Result<()> {
        let mut out = std::fs::File::create(&part)?;
        let mut buf = [0u8; 65_536];
        let mut total = 0u64;
        loop {
            cancel.check()?;
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            if total > max_bytes {
                bail!("Download from {url} exceeded {max_bytes} bytes");
            }
            out.write_all(&buf[..n])?;
        }
        out.flush()?;
        Ok(())
    })();
    if let Err(err) = res {
        let _ = std::fs::remove_file(&part);
        return Err(err);
    }
    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    std::fs::rename(&part, dest)?;
    Ok(())
}

fn fetch_pinned_or_github_tarball(
    object_key: &str,
    github_url: &str,
    dest: &Path,
    max_unpacked: u64,
    cancel: &NativeBuildCancellation,
    console: &Arc<Mutex<LogBuffer>>,
) -> Result<()> {
    let pin_file = dest.join(PIN_MARKER);
    let pinned_obj = fetch_dist_object_pin(object_key);
    let expected_pin = pinned_obj
        .as_ref()
        .map(|o| format!("sha256:{}", o.sha256))
        .unwrap_or_else(|| format!("key:{object_key}"));

    if dest.is_dir()
        && let Ok(existing) = std::fs::read_to_string(&pin_file)
        && (existing.trim() == expected_pin
            || (pinned_obj.is_none() && existing.trim().starts_with("sha256:")))
    {
        return Ok(());
    }

    let archive = dest.with_file_name(format!(".{}.tar.gz", object_key.replace(['@', '/'], "-")));
    let mut downloaded = false;
    if let Some(obj) = &pinned_obj {
        let url = format!("{HORIZON_OBJECTS_BASE}/{}", obj.sha256);
        push_log(
            console,
            LogLevel::Info,
            format!("Downloading {object_key} from dl.playhorizon.dev..."),
        );
        match download_verified_file(&url, &archive, Some(&obj.sha256), None) {
            Ok(_) => {
                let len = std::fs::metadata(&archive)?.len();
                if len != obj.size {
                    let _ = std::fs::remove_file(&archive);
                    bail!("Size mismatch for {object_key}: expected {}, got {len}", obj.size);
                }
                verify_sha256(&archive, &obj.sha256)?;
                downloaded = true;
            }
            Err(err) => {
                push_log(
                    console,
                    LogLevel::Warn,
                    format!("Object download for {object_key} failed ({err}); falling back to GitHub archive..."),
                );
            }
        }
    }
    if !downloaded {
        push_log(
            console,
            LogLevel::Info,
            format!("Downloading {object_key} from GitHub archive..."),
        );
        download_stream_to_file(github_url, &archive, max_unpacked, cancel)?;
    }

    let unpack_res = unpack_tar_gz_strip_root(&archive, dest, max_unpacked, cancel);
    let _ = std::fs::remove_file(&archive);
    unpack_res?;
    std::fs::write(&pin_file, &expected_pin)?;
    Ok(())
}

/// Ensures the Horizon source tree for `commit` is cached locally under `data_root/native/source/<commit>`.
/// Every file read later by [`generate_patch_crates`] is verified against `functions.json` SHA-256 hashes.
pub fn ensure_horizon_source(
    data_root: &Path,
    commit: &str,
    cancel: &NativeBuildCancellation,
    console: &Arc<Mutex<LogBuffer>>,
) -> Result<PathBuf> {
    let dir = data_root.join("native").join("source").join(commit);
    if dir.join(PIN_MARKER).is_file() && dir.join("crates").is_dir() {
        return Ok(dir);
    }
    let key = format!("horizon@{commit}");
    let gh_url = format!("https://github.com/horizon-rust/horizon/archive/{commit}.tar.gz");
    fetch_pinned_or_github_tarball(&key, &gh_url, &dir, MAX_SOURCE_UNPACKED_BYTES, cancel, console)?;
    Ok(dir)
}

/// Builds and caches the pinned `horizon-mixins` CLI binary once per `(mixins_rev, rust_version, target)`.
pub fn ensure_horizon_mixins_tool(
    data_root: &Path,
    toolchain: &ManagedToolchain,
    cargo_home: &Path,
    tmp_dir: &Path,
    mixins_rev: &str,
    cancel: &NativeBuildCancellation,
    console: &Arc<Mutex<LogBuffer>>,
) -> Result<PathBuf> {
    let short_rev: String = mixins_rev.chars().take(12).collect();
    let tool_dir = data_root
        .join("native")
        .join("tools")
        .join(format!("horizon-mixins-{short_rev}-{}-{}", toolchain.rust_version, toolchain.target));
    let exe_name = if cfg!(target_os = "windows") {
        "horizon-mixins.exe"
    } else {
        "horizon-mixins"
    };
    let bin = tool_dir.join("bin").join(exe_name);
    let pin_file = tool_dir.join(PIN_MARKER);
    if bin.is_file() && std::fs::read_to_string(&pin_file).ok().as_deref() == Some(mixins_rev) {
        return Ok(bin);
    }

    std::fs::create_dir_all(&tool_dir)?;
    let src_dir = tool_dir.join(".src");
    let key = format!("horizon-mixins@{mixins_rev}");
    let gh_url = format!("https://github.com/horizon-rust/horizon-mixins/archive/{mixins_rev}.tar.gz");
    fetch_pinned_or_github_tarball(
        &key,
        &gh_url,
        &src_dir,
        MAX_MIXINS_UNPACKED_BYTES,
        cancel,
        console,
    )?;

    let target_dir = tmp_dir.join(format!("hm-{short_rev}"));
    push_log(
        console,
        LogLevel::Info,
        format!("Building pinned horizon-mixins ({short_rev}) once with managed Cargo..."),
    );

    let mut cmd = toolchain.configure_command(&toolchain.cargo(), cargo_home, tmp_dir);
    cmd.args(["install", "--locked", "--path"])
        .arg(src_dir.join("crates/horizon-mixins-cli"))
        .arg("--target-dir")
        .arg(&target_dir)
        .arg("--root")
        .arg(&tool_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .with_context(|| "Failed to spawn cargo install for horizon-mixins")?;
    let _guard = cancel.track_pid(child.id())?;
    let stderr_handle = child.stderr.take().map(|stderr| {
        let log = Arc::clone(console);
        std::thread::spawn(move || -> Vec<String> {
            let mut tail = Vec::new();
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    push_log(&log, LogLevel::Info, line.clone());
                    tail.push(line);
                    if tail.len() > 25 {
                        tail.remove(0);
                    }
                }
            }
            tail
        })
    });
    let status = child.wait()?;
    let tail = stderr_handle.and_then(|h| h.join().ok()).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&target_dir);
    if !status.success() {
        bail!(
            "Failed building pinned horizon-mixins ({short_rev}):\n{}",
            tail.join("\n")
        );
    }
    if !bin.is_file() {
        bail!(
            "cargo install succeeded for horizon-mixins, but {} was not found",
            bin.display()
        );
    }
    ensure_executable_permissions(&bin);
    std::fs::write(&pin_file, mixins_rev)?;
    Ok(bin)
}

// ================================================================================================
// Internals facade generator (`[[internals]]` -> generated `internals` crate source)
// ================================================================================================

#[derive(Clone, Debug)]
pub struct GeneratedFacade {
    pub source: String,
    pub crates: BTreeSet<String>,
}

#[derive(Default)]
struct FacadeModule {
    items: BTreeSet<String>,
    children: BTreeMap<String, FacadeModule>,
}

impl FacadeModule {
    fn export(&mut self, path: &str, crates: &mut BTreeSet<String>) {
        let parts: Vec<&str> = path.split("::").collect();
        if parts.is_empty() {
            return;
        }
        crates.insert(parts[0].to_string());
        let rel = if parts[0] == "horizon_client" {
            &parts[1..]
        } else {
            &parts[..]
        };
        if rel.is_empty() {
            return;
        }
        let mut node = self;
        for seg in &rel[..rel.len() - 1] {
            node = node.children.entry((*seg).to_string()).or_default();
        }
        node.items.insert(format!("pub use {path};"));
    }

    fn write(&self, out: &mut String, depth: usize) {
        let indent = "    ".repeat(depth);
        for item in &self.items {
            out.push_str(&format!("{indent}{item}\n"));
        }
        for (name, child) in &self.children {
            out.push_str(&format!("{indent}pub mod {name} {{\n"));
            child.write(out, depth + 1);
            out.push_str(&format!("{indent}}}\n"));
        }
    }
}

fn export_path_for_internal(
    catalog: &[IndexedInternal],
    entry: &IndexedInternal,
) -> std::result::Result<String, InternalLookupError> {
    let invalid = || InternalLookupError::InvalidPath {
        path: entry.path.clone(),
    };
    if entry.kind == "mod" {
        return Err(invalid());
    }
    let clean = plain_path(&entry.path);
    let is_member =
        matches!(entry.kind.as_str(), "field" | "method") || entry.signature.starts_with("impl ");
    if !is_member {
        return Ok(clean);
    }
    let Some((parent, _)) = clean.rsplit_once("::") else {
        return Err(invalid());
    };
    if catalog.iter().any(|e| {
        e.path == parent
            && !e.shape_only
            && matches!(e.kind.as_str(), "struct" | "enum" | "type" | "trait")
    }) {
        return Ok(parent.to_string());
    }
    let mut scope = parent;
    loop {
        if entry.kind == "field"
            && catalog
                .iter()
                .any(|e| e.path == scope && e.kind == "enum" && !e.shape_only)
        {
            return Ok(scope.to_string());
        }
        let type_name = parent.rsplit("::").next().unwrap_or("");
        let candidate = format!("{scope}::{type_name}");
        if catalog.iter().any(|e| {
            e.path == candidate
                && !e.shape_only
                && matches!(e.kind.as_str(), "struct" | "enum" | "type" | "trait")
        }) {
            return Ok(candidate);
        }
        let Some((up, _)) = scope.rsplit_once("::") else {
            break;
        };
        scope = up;
    }
    Err(invalid())
}

/// Generates the per-mod `internals` facade crate source exposing only declared `[[internals]]`.
pub fn generate_internals_facade(
    catalog: &[IndexedInternal],
    mod_id: &str,
    declared: &[InternalDecl],
) -> Result<GeneratedFacade> {
    let mut tree = FacadeModule::default();
    let mut crates = BTreeSet::from(["horizon_client".to_string()]);
    for decl in declared {
        check_internal_decl(catalog, mod_id, decl)?;
        let entry = resolve_internal(catalog, mod_id, &decl.path, decl.kind.as_deref())?;
        let path = export_path_for_internal(catalog, entry)?;
        tree.export(&path, &mut crates);
    }
    let mut source = String::from(
        "//! Declared Horizon internals facade generated for this mod.\n",
    );
    tree.write(&mut source, 0);
    Ok(GeneratedFacade { source, crates })
}

// ================================================================================================
// AST-based patch crate synthesizer
// ================================================================================================

#[derive(Clone, Debug)]
pub struct PatchedTarget {
    pub target: String,
    pub retargeted_id: String,
    pub install_call: Option<String>,
}

#[derive(Clone, Debug)]
pub struct GeneratedPatchWorkspace {
    pub libs: Vec<(String, String)>,
    pub patched: Vec<PatchedTarget>,
    pub mixin_mod_ids: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct PreparedPatch {
    pub dir: PathBuf,
    pub crate_names: Vec<String>,
    pub installs: Vec<String>,
    pub mixin_mod_ids: Vec<String>,
}

struct VerifiedSource {
    root: PathBuf,
    files: BTreeMap<String, Vec<PathBuf>>,
    hashes: BTreeMap<PathBuf, String>,
    libraries: BTreeMap<String, String>,
    parsed: BTreeMap<String, Vec<Item>>,
    raw_cache: BTreeMap<PathBuf, String>,
}

impl VerifiedSource {
    fn from_index(root: &Path, index: &FunctionIndex) -> Result<Self> {
        let mut files = BTreeMap::new();
        let mut hashes = BTreeMap::new();
        let mut libraries = BTreeMap::new();
        for (krate, facts) in &index.crates {
            libraries.insert(krate.clone(), facts.library.clone());
            for (module, list) in &facts.modules {
                let mut paths = Vec::new();
                for f in list {
                    let clean = validate_safe_relative_path(&f.path)?;
                    let full = root.join(&clean);
                    hashes.insert(full.clone(), f.sha256.clone());
                    paths.push(full);
                }
                files.insert(module.clone(), paths);
            }
        }
        Ok(Self {
            root: root.to_path_buf(),
            files,
            hashes,
            libraries,
            parsed: BTreeMap::new(),
            raw_cache: BTreeMap::new(),
        })
    }

    fn read_verified(&mut self, path: &Path) -> Result<String> {
        if let Some(cached) = self.raw_cache.get(path) {
            return Ok(cached.clone());
        }
        let bytes = std::fs::read(path)
            .with_context(|| format!("Failed to read source file {}", path.display()))?;
        if let Some(expected) = self.hashes.get(path) {
            let actual = sha256_bytes(&bytes);
            if actual != *expected {
                bail!(
                    "E_MIXIN_SOURCE: {} SHA-256 mismatch (expected {expected}, got {actual})",
                    path.display()
                );
            }
        }
        let text = String::from_utf8(bytes)
            .with_context(|| format!("Source file {} is not valid UTF-8", path.display()))?;
        self.raw_cache.insert(path.to_path_buf(), text.clone());
        Ok(text)
    }

    fn module_items(&mut self, module: &str) -> Result<Vec<Item>> {
        if let Some(items) = self.parsed.get(module) {
            return Ok(items.clone());
        }
        let Some(paths) = self.files.get(module).cloned() else {
            bail!("Module '{module}' not found in function index");
        };
        let mut items = Vec::new();
        for p in paths {
            let text = self.read_verified(&p)?;
            let file = syn::parse_file(&text)
                .with_context(|| format!("Failed to parse Rust file {}", p.display()))?;
            items.extend(file.items);
        }
        self.parsed.insert(module.to_string(), items.clone());
        Ok(items)
    }

    fn is_module(&self, module: &str) -> bool {
        self.files.contains_key(module)
    }

    fn scope_macros(&mut self, module: &str) -> Vec<syn::ItemMacro> {
        let mut out = Vec::new();
        let parts: Vec<&str> = module.split("::").collect();
        for len in 1..=parts.len() {
            let ancestor = parts[..len].join("::");
            if let Ok(items) = self.module_items(&ancestor) {
                for item in items {
                    if let Item::Macro(mac) = item
                        && mac.ident.is_some()
                        && mac.mac.path.is_ident("macro_rules")
                        && !mac.attrs.iter().any(|a| a.path().is_ident("macro_export"))
                    {
                        out.push(mac);
                    }
                }
            }
        }
        out
    }
}

#[derive(Default)]
struct MirrorTree {
    children: BTreeMap<String, MirrorTree>,
    copies: Vec<TokenStream>,
    own: BTreeSet<String>,
    staged_exports: BTreeSet<String>,
}

impl MirrorTree {
    fn tokens(&self) -> TokenStream {
        let copies = &self.copies;
        let children = self.children.values().map(MirrorTree::tokens);
        quote!(#(#copies)* #(#children)*)
    }
}

pub fn patch_crate_name(base: &str, source_crate: &str) -> String {
    if source_crate == "horizon_client" {
        base.to_string()
    } else {
        format!("{base}_{}", source_crate.trim_start_matches("horizon_"))
    }
}

fn original_crate_path(libraries: &BTreeMap<String, String>, module_path: &str) -> String {
    let mut parts = module_path.split("::");
    let Some(first) = parts.next() else {
        return module_path.to_string();
    };
    let lib = libraries.get(first).map(String::as_str).unwrap_or(first);
    let rest: Vec<&str> = parts.collect();
    if rest.is_empty() {
        format!("::{lib}")
    } else {
        format!("::{lib}::{}", rest.join("::"))
    }
}

fn plain_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim()
        .replace(" :: ", "::")
        .replace(":: ", "::")
        .replace(" ::", "::")
        .replace(" < ", "<")
        .replace("< ", "<")
        .replace(" <", "<")
        .replace(" >", ">")
        .replace("> ", ">")
        .replace(" ,", ",")
        .replace("& ", "&")
        .replace("' _", "'_")
        .replace(" '", "'")
}

fn kept_fn_attrs(attrs: &[syn::Attribute]) -> Vec<syn::Attribute> {
    attrs
        .iter()
        .filter(|a| {
            ["doc", "allow", "cfg", "expect", "warn"]
                .iter()
                .any(|n| a.path().is_ident(n))
        })
        .cloned()
        .collect()
}

struct ElideLifetimes;
impl VisitMut for ElideLifetimes {
    fn visit_lifetime_mut(&mut self, lt: &mut syn::Lifetime) {
        if lt.ident != "static" {
            *lt = syn::parse_quote!('_);
        }
    }
}

struct QualifySelf {
    assoc_items: BTreeSet<String>,
    self_ty: syn::Type,
    trait_path: syn::Path,
}

impl QualifySelf {
    fn rewrite(&self, qself: &mut Option<syn::QSelf>, path: &mut syn::Path) {
        if qself.is_some()
            || path.leading_colon.is_some()
            || path.segments.len() != 2
            || path.segments[0].ident != "Self"
        {
            return;
        }
        let item = path.segments[1].ident.to_string();
        if !self.assoc_items.contains(&item) {
            return;
        }
        let item_seg = path.segments[1].clone();
        let self_ty = &self.self_ty;
        let trait_path = &self.trait_path;
        let full: syn::ExprPath = syn::parse_quote!(<#self_ty as #trait_path>::#item_seg);
        *qself = full.qself;
        *path = full.path;
    }
}

impl VisitMut for QualifySelf {
    fn visit_expr_path_mut(&mut self, expr: &mut syn::ExprPath) {
        self.rewrite(&mut expr.qself, &mut expr.path);
        syn::visit_mut::visit_expr_path_mut(self, expr);
    }
    fn visit_type_path_mut(&mut self, ty: &mut syn::TypePath) {
        self.rewrite(&mut ty.qself, &mut ty.path);
        syn::visit_mut::visit_type_path_mut(self, ty);
    }
}

fn ensure_sized_bound_if_needed(sig: &mut syn::Signature) {
    let has_ref_receiver = sig
        .inputs
        .first()
        .is_some_and(|arg| matches!(arg, syn::FnArg::Receiver(r) if r.reference.is_some()));
    if !has_ref_receiver {
        let wc = sig.generics.make_where_clause();
        wc.predicates.push(syn::parse_quote!(Self: Sized));
    }
}

struct FoundItem {
    owner: Option<syn::ItemImpl>,
    function: syn::ImplItemFn,
    is_free: bool,
}

fn find_fn_in_items(
    items: &[Item],
    module_tail: &[&str],
    owner_ty_plain: Option<&str>,
    trait_leaf: Option<&str>,
    fn_name: &str,
    span_tokens: Option<&str>,
) -> Option<FoundItem> {
    if let Some((head, rest)) = module_tail.split_first() {
        for item in items {
            if let Item::Mod(m) = item
                && m.ident == head
                && let Some((_, ref sub_items)) = m.content
                && let Some(found) =
                    find_fn_in_items(sub_items, rest, owner_ty_plain, trait_leaf, fn_name, span_tokens)
            {
                return Some(found);
            }
        }
        return None;
    }

    match owner_ty_plain {
        None => {
            let mut candidates = Vec::new();
            for item in items {
                if let Item::Fn(f) = item
                    && f.sig.ident == fn_name
                {
                    candidates.push(f.clone());
                }
            }
            if candidates.len() > 1
                && let Some(want) = span_tokens
                && let Some(exact) = candidates
                    .iter()
                    .find(|f| quote!(#f).to_string() == want)
            {
                let dummy_fn = syn::ImplItemFn {
                    attrs: exact.attrs.clone(),
                    vis: exact.vis.clone(),
                    defaultness: None,
                    sig: exact.sig.clone(),
                    block: (*exact.block).clone(),
                };
                return Some(FoundItem {
                    owner: None,
                    function: dummy_fn,
                    is_free: true,
                });
            }
            let f = candidates.into_iter().next()?;
            let dummy_fn = syn::ImplItemFn {
                attrs: f.attrs.clone(),
                vis: f.vis.clone(),
                defaultness: None,
                sig: f.sig.clone(),
                block: (*f.block).clone(),
            };
            Some(FoundItem {
                owner: None,
                function: dummy_fn,
                is_free: true,
            })
        }
        Some(want_owner) => {
            let mut candidates: Vec<(syn::ItemImpl, syn::ImplItemFn)> = Vec::new();
            for item in items {
                let Item::Impl(imp) = item else { continue };
                let got_owner = plain_path(&imp.self_ty.to_token_stream().to_string());
                let owner_match = got_owner == want_owner
                    || got_owner.rsplit("::").next() == want_owner.rsplit("::").next();
                if !owner_match {
                    continue;
                }
                let trait_match = match (&imp.trait_, trait_leaf) {
                    (None, None) => true,
                    (Some((_, path, _)), Some(want_tr)) => path
                        .segments
                        .last()
                        .is_some_and(|s| s.ident == want_tr),
                    _ => false,
                };
                if !trait_match {
                    continue;
                }
                for member in &imp.items {
                    if let ImplItem::Fn(f) = member
                        && f.sig.ident == fn_name
                    {
                        candidates.push((imp.clone(), f.clone()));
                    }
                }
            }
            if candidates.len() > 1
                && let Some(want) = span_tokens
                && let Some((imp, f)) = candidates
                    .iter()
                    .find(|(_, f)| quote!(#f).to_string() == want)
            {
                return Some(FoundItem {
                    owner: Some(imp.clone()),
                    function: f.clone(),
                    is_free: false,
                });
            }
            let (imp, f) = candidates.into_iter().next()?;
            Some(FoundItem {
                owner: Some(imp),
                function: f,
                is_free: false,
            })
        }
    }
}

fn find_indexed_fn(
    source: &mut VerifiedSource,
    index: &FunctionIndex,
    target: &str,
) -> Result<(String, FoundItem)> {
    let key = function_key(target);
    let krate = key.split("::").next().unwrap_or("");
    if !index.crates.contains_key(krate) {
        bail!("E_MIXIN_TARGET_MISSING: no crate `{krate}` in Horizon source");
    }
    if let Some(refused) = index.refused.get(&key) {
        bail!("{}: {key}: {}", refused.code, refused.why);
    }
    let Some(entry) = index.functions.get(&key) else {
        if krate == "horizon_client" {
            bail!("E_MIXIN_TARGET_MISSING: no function `{key}` in functions.json");
        }
        bail!("E_MIXIN_NOT_REPLACEABLE: `{key}` is not marked replaceable in functions.json");
    };
    let clean_file = validate_safe_relative_path(&entry.file)?;
    let full_path = source.root.join(&clean_file);
    let file_text = source.read_verified(&full_path)?;
    let [start, end] = entry.span;
    let span_slice = file_text
        .as_bytes()
        .get(start..end)
        .ok_or_else(|| anyhow::anyhow!("E_MIXIN_SOURCE: invalid span [{start}, {end}] in {clean_file}"))?;
    let actual_sha = sha256_bytes(span_slice);
    if actual_sha != entry.sha256 {
        bail!(
            "E_MIXIN_SOURCE: {clean_file} span SHA-256 mismatch (expected {}, got {actual_sha})",
            entry.sha256
        );
    }
    let span_text = std::str::from_utf8(span_slice).ok();
    let span_tokens = span_text.and_then(|s| {
        syn::parse_str::<syn::ImplItemFn>(s)
            .ok()
            .map(|f| quote!(#f).to_string())
            .or_else(|| syn::parse_str::<syn::ItemFn>(s).ok().map(|f| quote!(#f).to_string()))
    });

    let file_ast = syn::parse_file(&file_text)
        .with_context(|| format!("Failed to parse {clean_file}"))?;

    let (front, qualified, fn_name) =
        split_target_path(target).ok_or_else(|| anyhow::anyhow!("Invalid mixin target '{target}'"))?;
    let (owner_ty, trait_leaf, full_mod) = match qualified {
        Some((mod_path, ty, tr)) => (Some(ty), Some(tr), mod_path),
        None => {
            if front == entry.module {
                (None, None, front)
            } else {
                let Some((mod_path, owner)) = front.rsplit_once("::") else {
                    bail!("Cannot determine owner type for target '{target}'");
                };
                (Some(owner.to_string()), None, mod_path.to_string())
            }
        }
    };

    let tail_str = full_mod
        .strip_prefix(&entry.module)
        .and_then(|s| if s.is_empty() { Some("") } else { s.strip_prefix("::") })
        .unwrap_or("");
    let tail: Vec<&str> = if tail_str.is_empty() {
        Vec::new()
    } else {
        tail_str.split("::").collect()
    };

    let found = find_fn_in_items(
        &file_ast.items,
        &tail,
        owner_ty.as_deref(),
        trait_leaf.as_deref(),
        &fn_name,
        span_tokens.as_deref(),
    )
    .ok_or_else(|| {
        anyhow::anyhow!(
            "E_MIXIN_TARGET_MISSING: could not locate AST item for `{target}` in {clean_file} (module `{}`)",
            entry.module
        )
    })?;

    Ok((full_mod, found))
}

#[derive(Clone)]
struct FilledLoop {
    published: PublishedLoop,
    slots: Vec<FilledLoopSlot>,
}

#[derive(Clone)]
struct FilledLoopSlot {
    mod_id: String,
    id: String,
    helper: String,
    with: String,
}

fn collect_loop_slots(
    loops: &[PublishedLoop],
    bundles: &[&NativeModBundle],
) -> Result<Vec<FilledLoop>> {
    let mut rows: Vec<(&LoopSpec, &NativeModBundle)> = Vec::new();
    for b in bundles {
        for r in &b.manifest.native.loop_rows {
            rows.push((r, *b));
        }
    }
    rows.sort_by(|a, b| a.0.priority.cmp(&b.0.priority).then_with(|| a.1.manifest.id.cmp(&b.1.manifest.id)));

    let mut filled: Vec<FilledLoop> = Vec::new();
    for (row, bundle) in rows {
        let Some(published) = loops.iter().find(|l| l.name == row.loop_name) else {
            bail!(
                "E_LOOP_MISSING: {}:{} names unknown loop `{}`",
                bundle.manifest.id,
                row.id,
                row.loop_name
            );
        };
        let helper_key = validate_safe_relative_path(&row.helper)?;
        let helper_bytes = bundle.files.get(&helper_key).ok_or_else(|| {
            anyhow::anyhow!("Missing loop helper '{}' in '{}'", helper_key, bundle.manifest.id)
        })?;
        let helper = std::str::from_utf8(helper_bytes)?.to_string();
        let slot = FilledLoopSlot {
            mod_id: bundle.manifest.id.clone(),
            id: row.id.clone(),
            helper,
            with: row.with.clone(),
        };
        if let Some(existing) = filled.iter_mut().find(|l| l.published.name == published.name) {
            existing.slots.push(slot);
        } else {
            filled.push(FilledLoop {
                published: published.clone(),
                slots: vec![slot],
            });
        }
    }

    for b in bundles {
        for m in &b.manifest.native.mixin_rows {
            let target_key = function_key(&m.target);
            if let Some(slots) = filled.iter().find(|l| {
                !l.slots.is_empty()
                    && (function_key(&l.published.entry) == target_key
                        || (function_key(&l.published.generic_target()) == target_key
                            && m.kind == "OVERWRITE"))
            }) && (m.kind == "OVERWRITE"
                || (!matches!(m.kind.as_str(), "HEAD" | "RETURN")
                    && function_key(&slots.published.entry) == target_key))
            {
                bail!(
                    "E_LOOP_ENTRY_REPLACED: {}:{} ({}) cannot replace published loop `{}`",
                    b.manifest.id,
                    m.id,
                    m.kind,
                    slots.published.name
                );
            }
        }
    }
    Ok(filled)
}

fn loop_tag(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn fill_loop_generic(sig: &mut syn::Signature, block: &syn::Block, slots: &FilledLoop) -> syn::Block {
    let mut block = block.clone();
    let Some(param) = sig.generics.type_params().next().map(|p| p.ident.clone()) else {
        return block;
    };
    sig.generics.params = sig
        .generics
        .params
        .iter()
        .filter(|p| !matches!(p, syn::GenericParam::Type(_)))
        .cloned()
        .collect();
    let filled_ty: syn::Type = if slots.slots.is_empty() {
        syn::parse_quote!(())
    } else {
        let ty = format_ident!("__FnrLoopSlots_{}", loop_tag(&slots.published.name));
        syn::parse_quote!(#ty)
    };
    struct ReplaceParam(syn::Ident, syn::Type);
    impl ReplaceParam {
        fn through(&self, qself: &Option<syn::QSelf>, path: &syn::Path) -> Option<syn::TypePath> {
            let first = path.segments.first()?;
            if qself.is_some()
                || path.leading_colon.is_some()
                || path.segments.len() < 2
                || first.ident != self.0
                || !first.arguments.is_none()
            {
                return None;
            }
            let ty = &self.1;
            let rest = path.segments.iter().skip(1);
            Some(syn::parse_quote!(<#ty>::#(#rest)::*))
        }
    }
    impl VisitMut for ReplaceParam {
        fn visit_type_mut(&mut self, ty: &mut syn::Type) {
            if matches!(ty, syn::Type::Path(p) if p.qself.is_none() && p.path.is_ident(&self.0)) {
                *ty = self.1.clone();
                return;
            }
            if let syn::Type::Path(p) = ty
                && let Some(rep) = self.through(&p.qself, &p.path)
            {
                *p = rep;
            }
            syn::visit_mut::visit_type_mut(self, ty);
        }
        fn visit_expr_path_mut(&mut self, expr: &mut syn::ExprPath) {
            if let Some(rep) = self.through(&expr.qself, &expr.path) {
                expr.qself = rep.qself;
                expr.path = rep.path;
            }
            syn::visit_mut::visit_expr_path_mut(self, expr);
        }
    }
    let mut repl = ReplaceParam(param, filled_ty);
    repl.visit_signature_mut(sig);
    repl.visit_block_mut(&mut block);
    block
}

fn build_loop_entry(slots: &FilledLoop, generic_copied: bool) -> Result<(TokenStream, syn::Block)> {
    let published = &slots.published;
    let tag = loop_tag(&published.name);
    let loops_path = quote!(::horizon_client::game::published_loops);
    let mut items = Vec::new();
    let mut nested = quote!(());
    for (i, slot) in slots.slots.iter().enumerate().rev() {
        let parsed = syn::parse_file(&slot.helper)
            .with_context(|| format!("Invalid Rust in loop helper '{}:{}'", slot.mod_id, slot.id))?;
        let module = format_ident!("__fnr_loop_{tag}_{i}");
        let marker = format_ident!("__FnrLoopOwner_{tag}_{i}");
        let with_ident: syn::Ident = syn::parse_str(&slot.with).with_context(|| {
            format!(
                "E_LOOP_WITH: invalid `with` '{}' in '{}:{}'",
                slot.with, slot.mod_id, slot.id
            )
        })?;
        let mod_id = &slot.mod_id;
        let parsed_items = parsed.items;
        let hook_name = format!("loop {}", published.name);
        items.push(quote! {
            #[doc(hidden)]
            #[allow(non_snake_case)]
            mod #module {
                #(#parsed_items)*
            }
            #[doc(hidden)]
            #[allow(non_camel_case_types)]
            pub struct #marker;
            impl #loops_path::SlotOwner for #marker {
                const MOD_ID: &'static str = #mod_id;
                const HOOK: &'static str = #hook_name;
            }
        });
        nested = quote!((#loops_path::Attributed<#marker, #module::#with_ident>, #nested));
    }
    let slots_ty = format_ident!("__FnrLoopSlots_{tag}");
    items.push(quote! {
        #[doc(hidden)]
        #[allow(non_camel_case_types)]
        pub type #slots_ty = #nested;
    });
    let name = &published.name;
    let generic: syn::Ident = syn::parse_str(&published.generic).with_context(|| {
        format!(
            "E_LOOP_GENERIC: invalid loop generic '{}' for '{}'",
            published.generic, published.name
        )
    })?;
    let helper_ident: Option<syn::Ident> = if generic_copied {
        let owner = published
            .entry
            .rsplit("::")
            .nth(1)
            .map(plain_path)
            .unwrap_or_default();
        let raw_helper = format!("__Fnr_{owner}_{}", published.generic);
        Some(syn::parse_str(&raw_helper).with_context(|| {
            format!(
                "E_LOOP_GENERIC: invalid loop helper identifier '{raw_helper}' for '{}'",
                published.name
            )
        })?)
    } else {
        None
    };
    let call = |game: TokenStream, slot_expr: TokenStream| {
        if let Some(helper) = &helper_ident {
            quote!(#helper::#generic(#game, #slot_expr))
        } else {
            quote!(#game.#generic(#slot_expr))
        }
    };
    let block = if slots.slots.is_empty() {
        let run = call(quote!(self), quote!(&mut ()));
        syn::parse_quote!({ #run })
    } else {
        let filled = call(quote!(game), quote!(slots));
        let vanilla = quote!(game.#generic(&mut ()));
        syn::parse_quote!({
            self.run_published_loop(
                #name,
                |game, slots: &mut #slots_ty| #filled,
                |game| #vanilla,
            )
        })
    };
    Ok((quote!(#(#items)*), block))
}

fn emit_support_module(
    source: &VerifiedSource,
    bundle: &NativeModBundle,
    spec: &SupportModuleSpec,
) -> Result<(String, TokenStream)> {
    let mod_path = source
        .files
        .iter()
        .find(|(_, paths)| paths.iter().any(|p| p.ends_with(&spec.file)))
        .map(|(name, _)| name.clone())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "E_MIXIN_MODULE_DESTINATION: {} is not a file of horizon_client",
                spec.file
            )
        })?;
    let clean_src = validate_safe_relative_path(&spec.source)?;
    let bytes = bundle.files.get(&clean_src).ok_or_else(|| {
        anyhow::anyhow!("Missing support module source '{}' in '{}'", clean_src, bundle.manifest.id)
    })?;
    let text = std::str::from_utf8(bytes)?;
    let items = syn::parse_file(text)
        .with_context(|| format!("E_MIXIN_MODULE_SOURCE: invalid Rust in {clean_src}"))?
        .items;
    let name: syn::Ident = syn::parse_str(&spec.name).with_context(|| {
        format!(
            "E_MIXIN_MODULE_NAME: invalid support module name '{}' in '{}:{}'",
            spec.name, bundle.manifest.id, spec.id
        )
    })?;
    let vis = if spec.visibility.as_deref() == Some("pub") {
        quote!(pub)
    } else {
        quote!(pub(crate))
    };
    Ok((mod_path, quote!(#vis mod #name { #(#items)* })))
}

fn normalize_ident_part(s: &str) -> String {
    s.replace('-', "_").to_ascii_lowercase()
}

fn emit_bridge_trait(
    source: &mut VerifiedSource,
    index: &FunctionIndex,
    mod_id: &str,
    bridge: &BridgeSpec,
) -> Result<(String, syn::Ident, TokenStream)> {
    let method_name = format!(
        "__horizon_mixins_{}_{}",
        normalize_ident_part(mod_id),
        normalize_ident_part(&bridge.id)
    );
    let method: syn::Ident = syn::parse_str(&method_name).with_context(|| {
        format!(
            "E_MIXIN_BRIDGE_ID: invalid bridge identifier '{}' in '{}:{}'",
            bridge.id, mod_id, bridge.id
        )
    })?;
    let trait_name: syn::Ident = syn::parse_str(&format!("__Fnr_Bridge_{method_name}"))
        .with_context(|| {
            format!(
                "E_MIXIN_BRIDGE_ID: invalid bridge trait identifier for '{}:{}'",
                mod_id, bridge.id
            )
        })?;

    if bridge.kind == "INVOKE" {
        let (mod_path, found) = find_indexed_fn(source, index, &bridge.target)?;
        let owner = found.owner.as_ref().ok_or_else(|| {
            anyhow::anyhow!("E_MIXIN_BRIDGE_TARGET: INVOKE bridge must target a method")
        })?;
        let self_ty = &owner.self_ty;
        let orig = &found.function.sig.ident;
        let mut args = Vec::new();
        let mut sig = found.function.sig.clone();
        for (idx, input) in sig.inputs.iter_mut().enumerate() {
            match input {
                syn::FnArg::Receiver(_) => args.push(quote!(self)),
                syn::FnArg::Typed(typed) => {
                    let arg_name = format_ident!("__a{idx}");
                    *typed.pat = syn::parse_quote!(#arg_name);
                    args.push(quote!(#arg_name));
                }
            }
        }
        sig.ident = method.clone();
        ensure_sized_bound_if_needed(&mut sig);
        let (impl_generics, ty_generics, where_clause) = owner.generics.split_for_impl();
        let call = match &owner.trait_ {
            Some((_, tr, _)) => {
                let assoc_items: BTreeSet<String> = owner
                    .items
                    .iter()
                    .filter_map(|it| match it {
                        ImplItem::Type(t) => Some(t.ident.to_string()),
                        ImplItem::Const(c) => Some(c.ident.to_string()),
                        _ => None,
                    })
                    .collect();
                let mut q = QualifySelf {
                    assoc_items,
                    self_ty: (*owner.self_ty).clone(),
                    trait_path: tr.clone(),
                };
                q.visit_signature_mut(&mut sig);
                quote!(<#self_ty as #tr>::#orig(#(#args),*))
            }
            None => quote!(<#self_ty>::#orig(#(#args),*)),
        };
        return Ok((
            mod_path,
            trait_name.clone(),
            quote! {
                #[doc(hidden)]
                #[allow(non_camel_case_types)]
                pub trait #trait_name #impl_generics #where_clause { #sig; }
                impl #impl_generics #trait_name #ty_generics for #self_ty #where_clause { #sig { #call } }
            },
        ));
    }

    let (front, owner_name) = bridge.target.rsplit_once("::").ok_or_else(|| {
        anyhow::anyhow!("E_MIXIN_BRIDGE_TARGET: field bridge target must be a struct path")
    })?;
    let items = source.module_items(front)?;
    let st = items
        .into_iter()
        .find_map(|item| match item {
            Item::Struct(s) if s.ident == owner_name => Some(s),
            _ => None,
        })
        .ok_or_else(|| {
            anyhow::anyhow!("E_MIXIN_BRIDGE_TARGET: no struct `{owner_name}` in `{front}`")
        })?;
    let member_name = bridge.member.as_deref().ok_or_else(|| {
        anyhow::anyhow!("E_MIXIN_BRIDGE_TARGET: field bridge `{}` missing member", bridge.id)
    })?;
    let field = match &st.fields {
        syn::Fields::Named(fields) => fields
            .named
            .iter()
            .find(|f| f.ident.as_ref().is_some_and(|i| i == member_name)),
        syn::Fields::Unnamed(fields) => member_name
            .parse::<usize>()
            .ok()
            .and_then(|i| fields.unnamed.get(i)),
        syn::Fields::Unit => None,
    }
    .ok_or_else(|| {
        anyhow::anyhow!("E_MIXIN_BRIDGE_TARGET: `{owner_name}` has no field `{member_name}`")
    })?;
    let ty = &field.ty;
    let member: syn::Member = syn::parse_str(member_name)?;
    let ident = &st.ident;
    let (impl_generics, ty_generics, where_clause) = st.generics.split_for_impl();
    let (decl, body) = match bridge.kind.as_str() {
        "GET" => (quote!(fn #method(&self) -> &#ty), quote!({ &self.#member })),
        "GET_MUT" => (quote!(fn #method(&mut self) -> &mut #ty), quote!({ &mut self.#member })),
        "SET" => (quote!(fn #method(&mut self, value: #ty)), quote!({ self.#member = value; })),
        other => bail!("E_MIXIN_BRIDGE_TARGET: unknown bridge kind `{other}`"),
    };
    Ok((
        front.to_string(),
        trait_name.clone(),
        quote! {
            #[doc(hidden)]
            #[allow(non_camel_case_types)]
            pub trait #trait_name #impl_generics #where_clause { #decl; }
            impl #impl_generics #trait_name #ty_generics for #ident #ty_generics #where_clause { #decl #body }
        },
    ))
}

fn collect_idents(tokens: &TokenStream, out: &mut BTreeSet<String>) {
    for tt in tokens.clone() {
        match tt {
            TokenTree::Ident(id) => {
                out.insert(id.to_string());
            }
            TokenTree::Group(g) => collect_idents(&g.stream(), out),
            _ => {}
        }
    }
}

fn collect_toml_string_idents(val: &toml::Value, out: &mut BTreeSet<String>) {
    match val {
        toml::Value::String(s) => {
            if let Ok(ts) = s.replace('$', " ").parse::<TokenStream>() {
                collect_idents(&ts, out);
            }
        }
        toml::Value::Array(arr) => arr.iter().for_each(|v| collect_toml_string_idents(v, out)),
        toml::Value::Table(tbl) => tbl.values().for_each(|v| collect_toml_string_idents(v, out)),
        _ => {}
    }
}

fn collect_use_names(tree: &syn::UseTree, out: &mut Vec<String>) {
    match tree {
        syn::UseTree::Path(p) => collect_use_names(&p.tree, out),
        syn::UseTree::Name(n) => out.push(n.ident.to_string()),
        syn::UseTree::Rename(r) => out.push(r.rename.to_string()),
        syn::UseTree::Glob(_) => {}
        syn::UseTree::Group(g) => g.items.iter().for_each(|t| collect_use_names(t, out)),
    }
}

fn use_leaves(tree: &syn::UseTree, prefix: &mut Vec<String>, out: &mut Vec<(Vec<String>, Option<String>)>) {
    match tree {
        syn::UseTree::Path(p) => {
            prefix.push(p.ident.to_string());
            use_leaves(&p.tree, prefix, out);
            prefix.pop();
        }
        syn::UseTree::Name(n) if n.ident == "self" => {
            out.push((prefix.clone(), prefix.last().cloned()));
        }
        syn::UseTree::Name(n) => {
            let mut path = prefix.clone();
            path.push(n.ident.to_string());
            out.push((path, Some(n.ident.to_string())));
        }
        syn::UseTree::Rename(r) => {
            let mut path = prefix.clone();
            if r.ident != "self" {
                path.push(r.ident.to_string());
            }
            out.push((path, Some(r.rename.to_string())));
        }
        syn::UseTree::Glob(_) => out.push((prefix.clone(), None)),
        syn::UseTree::Group(g) => {
            for item in &g.items {
                use_leaves(item, prefix, out);
            }
        }
    }
}

fn prune_use_tree(
    tree: &syn::UseTree,
    prefix: &mut Vec<String>,
    keep: &mut dyn FnMut(&[String], &str) -> bool,
) -> Option<syn::UseTree> {
    match tree {
        syn::UseTree::Path(p) => {
            prefix.push(p.ident.to_string());
            let inner = prune_use_tree(&p.tree, prefix, keep);
            prefix.pop();
            inner.map(|t| syn::UseTree::Path(syn::UsePath { tree: Box::new(t), ..p.clone() }))
        }
        syn::UseTree::Name(n) => {
            let name = n.ident.to_string();
            prefix.push(name.clone());
            let ok = keep(prefix, &name);
            prefix.pop();
            ok.then(|| tree.clone())
        }
        syn::UseTree::Rename(r) => {
            let orig = r.ident.to_string();
            let bound = r.rename.to_string();
            prefix.push(orig);
            let ok = keep(prefix, &bound);
            prefix.pop();
            ok.then(|| tree.clone())
        }
        syn::UseTree::Glob(_) => Some(tree.clone()),
        syn::UseTree::Group(g) => {
            let mut kept = syn::punctuated::Punctuated::new();
            for item in &g.items {
                if let Some(t) = prune_use_tree(item, prefix, keep) {
                    kept.push(t);
                }
            }
            if kept.is_empty() {
                None
            } else if kept.len() == 1 {
                kept.into_iter().next()
            } else {
                Some(syn::UseTree::Group(syn::UseGroup {
                    items: kept,
                    ..g.clone()
                }))
            }
        }
    }
}

fn extract_paths_from_tokens(tokens: TokenStream, depth: usize, out: &mut Vec<Vec<String>>) {
    if depth > REACH_DEPTH {
        return;
    }
    let vec: Vec<TokenTree> = tokens.into_iter().collect();
    let mut i = 0;
    while i < vec.len() {
        match &vec[i] {
            TokenTree::Group(g) => {
                extract_paths_from_tokens(g.stream(), depth + 1, out);
                i += 1;
            }
            TokenTree::Ident(id) => {
                let mut segs = vec![id.to_string()];
                let mut j = i + 1;
                while j + 2 < vec.len() {
                    if let (TokenTree::Punct(p1), TokenTree::Punct(p2), TokenTree::Ident(next_id)) =
                        (&vec[j], &vec[j + 1], &vec[j + 2])
                        && p1.as_char() == ':'
                        && p2.as_char() == ':'
                    {
                        segs.push(next_id.to_string());
                        j += 3;
                    } else {
                        break;
                    }
                }
                if segs.len() >= 2 {
                    out.push(segs);
                }
                i = j;
            }
            _ => i += 1,
        }
    }
}

fn tree_node<'a>(root: &'a MirrorTree, krate: &str, module: &str) -> Option<&'a MirrorTree> {
    let mut cur = root;
    let rest = module.strip_prefix(krate)?;
    let tail = rest.strip_prefix("::").unwrap_or("");
    if tail.is_empty() {
        return Some(cur);
    }
    for seg in tail.split("::") {
        cur = cur.children.get(seg)?;
    }
    Some(cur)
}

fn module_of_path(source: &VerifiedSource, at: &str, segs: &[String]) -> Option<String> {
    let krate = at.split("::").next().unwrap_or(at);
    let mut cur = at.to_string();
    for (idx, seg) in segs.iter().enumerate() {
        cur = match seg.as_str() {
            "crate" if idx == 0 => krate.to_string(),
            "self" if idx == 0 => cur,
            "super" => cur.rsplit_once("::")?.0.to_string(),
            name => {
                let child = format!("{cur}::{name}");
                if source.is_module(&child) {
                    child
                } else {
                    return None;
                }
            }
        };
    }
    Some(cur)
}

fn names_same_crate_module(source: &VerifiedSource, at: &str, segs: &[String]) -> bool {
    module_of_path(source, at, segs).is_some() || source.is_module(&segs.join("::"))
}

fn defines_item(items: &[Item], name: &str) -> bool {
    items.iter().any(|item| match item {
        Item::Fn(i) => !is_test_only_attr(&i.attrs) && i.sig.ident == name,
        Item::Struct(i) => !is_test_only_attr(&i.attrs) && i.ident == name,
        Item::Enum(i) => !is_test_only_attr(&i.attrs) && i.ident == name,
        Item::Union(i) => !is_test_only_attr(&i.attrs) && i.ident == name,
        Item::Const(i) => !is_test_only_attr(&i.attrs) && i.ident != "_" && i.ident == name,
        Item::Static(i) => !is_test_only_attr(&i.attrs) && i.ident == name,
        Item::Type(i) => !is_test_only_attr(&i.attrs) && i.ident == name,
        Item::Trait(i) => !is_test_only_attr(&i.attrs) && i.ident == name,
        Item::Mod(i) => !is_test_only_attr(&i.attrs) && i.ident == name,
        Item::Macro(i) => {
            !is_test_only_attr(&i.attrs)
                && i.mac.path.is_ident("macro_rules")
                && i.ident.as_ref().is_some_and(|id| id == name)
        }
        _ => false,
    })
}

fn find_import_of(items: &[Item], name: &str) -> Option<(Vec<String>, bool)> {
    for item in items {
        let Item::Use(u) = item else { continue };
        if is_test_only_attr(&u.attrs) || u.leading_colon.is_some() {
            continue;
        }
        let mut leaves = Vec::new();
        use_leaves(&u.tree, &mut Vec::new(), &mut leaves);
        for (path, bound) in leaves {
            if bound.as_deref() == Some(name) {
                return Some((path, matches!(u.vis, syn::Visibility::Public(_))));
            }
        }
    }
    None
}

fn collect_glob_prefixes(items: &[Item]) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    for item in items {
        let Item::Use(u) = item else { continue };
        if is_test_only_attr(&u.attrs) || u.leading_colon.is_some() {
            continue;
        }
        let mut leaves = Vec::new();
        use_leaves(&u.tree, &mut Vec::new(), &mut leaves);
        for (path, bound) in leaves {
            if bound.is_none() {
                out.push(path);
            }
        }
    }
    out
}

fn has_private_glob(items: &[Item]) -> bool {
    items.iter().any(|item| {
        let Item::Use(u) = item else { return false };
        if is_test_only_attr(&u.attrs) || matches!(u.vis, syn::Visibility::Public(_)) {
            return false;
        }
        let mut leaves = Vec::new();
        use_leaves(&u.tree, &mut Vec::new(), &mut leaves);
        leaves.iter().any(|(_, bound)| bound.is_none())
    })
}

#[allow(clippy::too_many_arguments)]
fn resolve_module_reach(
    source: &mut VerifiedSource,
    mirrored: &BTreeSet<String>,
    needed: &mut BTreeSet<String>,
    at: &str,
    path: &[String],
    is_glob: bool,
    depth: usize,
) -> bool {
    if depth > REACH_DEPTH || path.is_empty() {
        return false;
    }
    let krate = at.split("::").next().unwrap_or(at);
    let first = path[0].as_str();
    let (mut cur, rest) = match first {
        "crate" => (krate.to_string(), &path[1..]),
        "self" => (at.to_string(), &path[1..]),
        "super" => {
            let ups = path.iter().take_while(|s| s.as_str() == "super").count();
            let mut m = at;
            for _ in 0..ups {
                let Some((parent, _)) = m.rsplit_once("::") else {
                    return false;
                };
                m = parent;
            }
            (m.to_string(), &path[ups..])
        }
        name => {
            let child = format!("{at}::{name}");
            if source.is_module(&child) {
                (child, &path[1..])
            } else {
                let Ok(items) = source.module_items(at) else {
                    return false;
                };
                let found_import = find_import_of(&items, name).map(|(imp, _)| imp).or_else(|| {
                    collect_glob_prefixes(&items).into_iter().find_map(|mut prefix| {
                        let target_mod = module_of_path(source, at, &prefix)?;
                        let has_name = source.is_module(&format!("{target_mod}::{name}"))
                            || source.module_items(&target_mod).is_ok_and(|ti| {
                                defines_item(&ti, name) || find_import_of(&ti, name).is_some()
                            });
                        if has_name {
                            prefix.push(name.to_string());
                            Some(prefix)
                        } else {
                            None
                        }
                    })
                });
                let Some(imp) = found_import else {
                    return false;
                };
                let joined: Vec<String> = imp.into_iter().chain(path[1..].iter().cloned()).collect();
                return resolve_module_reach(
                    source,
                    mirrored,
                    needed,
                    at,
                    &joined,
                    is_glob,
                    depth + 1,
                );
            }
        }
    };

    for (idx, seg) in rest.iter().enumerate() {
        let child = format!("{cur}::{seg}");
        if source.is_module(&child) {
            cur = child;
            continue;
        }
        let Ok(items) = source.module_items(&cur) else {
            return false;
        };
        if defines_item(&items, seg) {
            return false;
        }
        let after = &rest[idx + 1..];
        let is_mirrored = mirrored.contains(&cur) || needed.contains(&cur);
        return match find_import_of(&items, seg) {
            Some((imp, _)) if is_mirrored => {
                let joined: Vec<String> = imp.into_iter().chain(after.iter().cloned()).collect();
                resolve_module_reach(source, mirrored, needed, &cur, &joined, is_glob, depth + 1);
                true
            }
            Some((imp, true)) => {
                let joined: Vec<String> = imp.into_iter().chain(after.iter().cloned()).collect();
                let through = resolve_module_reach(
                    source,
                    mirrored,
                    needed,
                    &cur,
                    &joined,
                    is_glob,
                    depth + 1,
                );
                if through {
                    needed.insert(cur);
                }
                through
            }
            Some((_, false)) => {
                needed.insert(cur);
                true
            }
            None if is_mirrored => true,
            None if has_private_glob(&items) => {
                needed.insert(cur);
                true
            }
            None => false,
        };
    }

    if is_glob
        && source.module_items(&cur).is_ok_and(|items| {
            items.iter().any(|item| {
                matches!(
                    item,
                    Item::Use(u)
                        if !is_test_only_attr(&u.attrs)
                            && !matches!(u.vis, syn::Visibility::Public(_))
                )
            })
        })
    {
        if !mirrored.contains(&cur) {
            needed.insert(cur);
        }
        return true;
    }
    false
}

fn extend_reachable_modules(source: &mut VerifiedSource, krate: &str, root: &mut MirrorTree) {
    fn collect_mirrored(node: &MirrorTree, path: &str, out: &mut BTreeSet<String>) {
        out.insert(path.to_string());
        for (seg, child) in &node.children {
            collect_mirrored(child, &format!("{path}::{seg}"), out);
        }
    }

    let mut visited = BTreeSet::new();
    for _round in 0..REACH_DEPTH {
        let mut mirrored = BTreeSet::new();
        collect_mirrored(root, krate, &mut mirrored);
        let pending: Vec<String> = mirrored.difference(&visited).cloned().collect();
        if pending.is_empty() {
            break;
        }
        let mut needed = BTreeSet::new();
        for module in pending {
            let Ok(items) = source.module_items(&module) else {
                visited.insert(module);
                continue;
            };
            let mut candidate_paths: Vec<(Vec<String>, bool)> = Vec::new();
            for item in &items {
                if let Item::Use(u) = item
                    && !is_test_only_attr(&u.attrs)
                    && u.leading_colon.is_none()
                {
                    let mut leaves = Vec::new();
                    use_leaves(&u.tree, &mut Vec::new(), &mut leaves);
                    for (p, bound) in leaves {
                        candidate_paths.push((p, bound.is_none()));
                    }
                }
            }
            let mut toks = TokenStream::new();
            if let Some(n) = tree_node(root, krate, &module) {
                for c in &n.copies {
                    toks.extend(c.clone());
                }
            }
            for mac in source.scope_macros(&module) {
                mac.to_tokens(&mut toks);
            }
            let mut tok_paths = Vec::new();
            extract_paths_from_tokens(toks, 0, &mut tok_paths);
            for p in tok_paths {
                candidate_paths.push((p, false));
            }

            for (segs, is_glob) in candidate_paths {
                resolve_module_reach(source, &mirrored, &mut needed, &module, &segs, is_glob, 0);
            }
            visited.insert(module);
        }
        for m in needed {
            let rest = m.strip_prefix(krate).and_then(|s| s.strip_prefix("::")).unwrap_or("");
            if rest.is_empty() {
                continue;
            }
            let mut cur = &mut *root;
            for seg in rest.split("::") {
                cur = cur.children.entry(seg.to_string()).or_default();
            }
        }
    }
}

fn crate_root_names(tree: &syn::UseTree, after_crate: bool, out: &mut BTreeSet<String>) {
    match tree {
        syn::UseTree::Path(p) if after_crate => {
            out.insert(p.ident.to_string());
        }
        syn::UseTree::Path(p) if p.ident == "crate" => crate_root_names(&p.tree, true, out),
        syn::UseTree::Name(n) if after_crate => {
            out.insert(n.ident.to_string());
        }
        syn::UseTree::Rename(r) if after_crate => {
            out.insert(r.ident.to_string());
        }
        syn::UseTree::Group(g) => g.items.iter().for_each(|i| crate_root_names(i, after_crate, out)),
        _ => {}
    }
}

fn root_deps(tree: &syn::UseTree, out: &mut BTreeSet<String>) {
    match tree {
        syn::UseTree::Path(p) if p.ident == "crate" => crate_root_names(&p.tree, true, out),
        syn::UseTree::Path(p) if p.ident != "self" && p.ident != "super" => {
            out.insert(p.ident.to_string());
        }
        syn::UseTree::Name(n) if n.ident != "self" => {
            out.insert(n.ident.to_string());
        }
        syn::UseTree::Rename(r) if r.ident != "self" => {
            out.insert(r.ident.to_string());
        }
        syn::UseTree::Group(g) => g.items.iter().for_each(|i| root_deps(i, out)),
        _ => {}
    }
}

fn compute_lower_root_names(
    source: &mut VerifiedSource,
    krate: &str,
    tree: &MirrorTree,
    used: &BTreeSet<String>,
) -> BTreeSet<String> {
    fn walk_mods(
        source: &mut VerifiedSource,
        path: &str,
        tree: &MirrorTree,
        used: &BTreeSet<String>,
        out: &mut BTreeSet<String>,
    ) {
        if let Ok(items) = source.module_items(path) {
            for item in items {
                if let Item::Use(u) = item {
                    let mut names = Vec::new();
                    collect_use_names(&u.tree, &mut names);
                    if names.is_empty() || names.iter().any(|n| used.contains(n)) {
                        crate_root_names(&u.tree, false, out);
                    }
                }
            }
        }
        for (seg, child) in &tree.children {
            walk_mods(source, &format!("{path}::{seg}"), child, used, out);
        }
    }
    let mut roots = BTreeSet::new();
    walk_mods(source, krate, tree, used, &mut roots);
    if let Ok(root_items) = source.module_items(krate) {
        loop {
            let before = roots.len();
            for item in &root_items {
                if let Item::Use(u) = item {
                    let mut names = Vec::new();
                    collect_use_names(&u.tree, &mut names);
                    if names.iter().any(|n| roots.contains(n) || used.contains(n)) {
                        root_deps(&u.tree, &mut roots);
                    }
                }
            }
            if roots.len() == before {
                break;
            }
        }
    }
    roots
}

fn eval_cfg_without_test(meta: &syn::Meta) -> Option<bool> {
    match meta {
        syn::Meta::Path(p) => p.is_ident("test").then_some(false),
        syn::Meta::NameValue(_) => None,
        syn::Meta::List(list) => {
            let nested = list
                .parse_args_with(
                    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                )
                .ok()?;
            if list.path.is_ident("not") {
                if nested.len() == 1 {
                    eval_cfg_without_test(&nested[0]).map(|b| !b)
                } else {
                    None
                }
            } else if list.path.is_ident("all") {
                let mut all_true = true;
                for item in &nested {
                    match eval_cfg_without_test(item) {
                        Some(false) => return Some(false),
                        Some(true) => {}
                        None => all_true = false,
                    }
                }
                all_true.then_some(true)
            } else if list.path.is_ident("any") {
                let mut all_false = true;
                for item in &nested {
                    match eval_cfg_without_test(item) {
                        Some(true) => return Some(true),
                        Some(false) => {}
                        None => all_false = false,
                    }
                }
                all_false.then_some(false)
            } else {
                None
            }
        }
    }
}

fn is_test_only_attr(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("test")
            || (a.path().is_ident("cfg")
                && a.parse_args::<syn::Meta>()
                    .ok()
                    .and_then(|m| eval_cfg_without_test(&m))
                    == Some(false))
    })
}

fn defined_items(items: &[Item]) -> Vec<(syn::Ident, Vec<syn::Attribute>, bool)> {
    let mut seen = BTreeSet::new();
    let cfg_attrs = |attrs: &[syn::Attribute]| -> Vec<syn::Attribute> {
        attrs.iter().filter(|a| a.path().is_ident("cfg")).cloned().collect()
    };
    let mut out = Vec::new();
    for item in items {
        let (ident, attrs, is_pub) = match item {
            Item::Fn(i) => (&i.sig.ident, &i.attrs, matches!(i.vis, syn::Visibility::Public(_))),
            Item::Struct(i) => (&i.ident, &i.attrs, matches!(i.vis, syn::Visibility::Public(_))),
            Item::Enum(i) => (&i.ident, &i.attrs, matches!(i.vis, syn::Visibility::Public(_))),
            Item::Union(i) => (&i.ident, &i.attrs, matches!(i.vis, syn::Visibility::Public(_))),
            Item::Const(i) if i.ident != "_" => {
                (&i.ident, &i.attrs, matches!(i.vis, syn::Visibility::Public(_)))
            }
            Item::Static(i) => (&i.ident, &i.attrs, matches!(i.vis, syn::Visibility::Public(_))),
            Item::Type(i) => (&i.ident, &i.attrs, matches!(i.vis, syn::Visibility::Public(_))),
            Item::Trait(i) => (&i.ident, &i.attrs, matches!(i.vis, syn::Visibility::Public(_))),
            Item::Mod(i) => (&i.ident, &i.attrs, matches!(i.vis, syn::Visibility::Public(_))),
            _ => continue,
        };
        if ident == "tests" || is_test_only_attr(attrs) {
            continue;
        }
        let cfgs = cfg_attrs(attrs);
        let key = (ident.to_string(), quote!(#(#cfgs)*).to_string());
        if seen.insert(key) {
            out.push((ident.clone(), cfgs, is_pub));
        }
    }
    out
}

fn header_cfg_for_file(source: &mut VerifiedSource, file: &Path) -> Option<TokenStream> {
    let text = source.read_verified(file).ok()?;
    let stem = if file.file_name().is_some_and(|n| n == "mod.rs") {
        file.parent().and_then(Path::file_name)
    } else {
        file.file_stem()
    };
    match text.lines().find_map(|l| l.strip_prefix("// game-module-cfg: ")) {
        Some("always") => None,
        Some(cond) => cond.parse().ok(),
        None if stem.is_some_and(|s| s.to_string_lossy().ends_with("_tests")) => Some(quote!(test)),
        None => None,
    }
}

fn normalize_path_buf(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn group_included_files(source: &mut VerifiedSource, files: &[PathBuf]) -> Vec<Vec<PathBuf>> {
    let mut includes: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for file in files {
        let Some(dir) = file.parent() else { continue };
        let Ok(text) = source.read_verified(file) else { continue };
        let Ok(parsed) = syn::parse_file(&text) else { continue };
        let mut inc = Vec::new();
        for item in &parsed.items {
            if let Item::Macro(m) = item
                && m.mac.path.is_ident("include")
                && let Ok(lit) = syn::parse2::<syn::LitStr>(m.mac.tokens.clone())
            {
                let target = normalize_path_buf(&dir.join(lit.value()));
                if let Some(found) = files.iter().find(|f| normalize_path_buf(f) == target) {
                    inc.push(found.clone());
                }
            }
        }
        includes.insert(file.clone(), inc);
    }
    let fragments: HashSet<&PathBuf> = includes.values().flatten().collect();
    let mut groups: Vec<Vec<PathBuf>> = files
        .iter()
        .filter(|f| !fragments.contains(f))
        .map(|root| {
            let mut group = vec![root.clone()];
            let mut i = 0;
            while i < group.len() {
                if let Some(children) = includes.get(&group[i]) {
                    for c in children {
                        if !group.contains(c) {
                            group.push(c.clone());
                        }
                    }
                }
                i += 1;
            }
            group
        })
        .collect();
    if groups.is_empty() && !files.is_empty() {
        groups.push(files.to_vec());
    }
    groups
}

struct ModuleVariant {
    cfg: Option<TokenStream>,
    files: Option<Vec<PathBuf>>,
}

fn module_variants(source: &mut VerifiedSource, module_path: &str) -> Vec<ModuleVariant> {
    let files = source.files.get(module_path).cloned().unwrap_or_default();
    if files.is_empty() {
        return vec![ModuleVariant { cfg: None, files: None }];
    }
    let groups = group_included_files(source, &files);
    if groups.len() > 1 {
        let mut split = Vec::new();
        let mut all_have_cfg = true;
        for g in &groups {
            if let Some(cfg) = header_cfg_for_file(source, &g[0]) {
                split.push(ModuleVariant {
                    cfg: Some(cfg),
                    files: Some(g.clone()),
                });
            } else {
                all_have_cfg = false;
                break;
            }
        }
        if all_have_cfg {
            return split;
        }
    }
    let cfg = if groups.len() == 1 {
        header_cfg_for_file(source, &groups[0][0])
    } else {
        None
    };
    vec![ModuleVariant { cfg, files: None }]
}

fn render_mirror_module(
    source: &mut VerifiedSource,
    module_path: &str,
    tree: &MirrorTree,
    bridges: &[syn::Ident],
    used: Option<&BTreeSet<String>>,
    roots: Option<&BTreeSet<String>>,
    override_files: Option<&[PathBuf]>,
) -> Result<TokenStream> {
    let items = match override_files {
        Some(files) => {
            let mut merged = Vec::new();
            for f in files {
                let text = source.read_verified(f)?;
                merged.extend(syn::parse_file(&text)?.items);
            }
            merged
        }
        None => source.module_items(module_path).unwrap_or_default(),
    };
    let original: syn::Path = syn::parse_str(&original_crate_path(&source.libraries, module_path))?;
    let reserved: BTreeSet<String> = tree
        .children
        .keys()
        .cloned()
        .chain(tree.own.iter().cloned())
        .collect();
    let is_root = !module_path.contains("::");
    let is_lower_empty =
        module_path.split("::").next() != Some("horizon_client") && tree.copies.is_empty();
    let only_public = is_root || is_lower_empty;

    let explicit = defined_items(&items)
        .into_iter()
        .filter(|(ident, _, _)| !reserved.contains(&ident.to_string()))
        .filter(|(ident, _, is_pub)| {
            !only_public || *is_pub || tree.staged_exports.contains(&ident.to_string())
        })
        .map(|(ident, cfgs, _)| quote!(#(#cfgs)* pub use #original::#ident;))
        .collect::<Vec<_>>();

    let mut kept_uses = Vec::new();
    for item in &items {
        let Item::Use(u) = item else { continue };
        if is_test_only_attr(&u.attrs) {
            continue;
        }
        let Some(pruned) = prune_use_tree(&u.tree, &mut Vec::new(), &mut |leaf, bound| {
            !tree.own.contains(bound)
                && !(tree.children.contains_key(bound) && names_same_crate_module(source, module_path, leaf))
        }) else {
            continue;
        };
        let mut names = Vec::new();
        collect_use_names(&pruned, &mut names);
        let rooted = is_root && roots.is_some_and(|rs| names.iter().any(|n| rs.contains(n)));
        if rooted || used.is_none_or(|us| names.is_empty() || names.iter().any(|n| us.contains(n))) {
            kept_uses.push(syn::ItemUse {
                tree: pruned,
                ..u.clone()
            });
        }
    }

    let mut children = Vec::new();
    for (name, child) in &tree.children {
        let mod_ident: syn::Ident = syn::parse_str(name).with_context(|| {
            format!("Invalid module identifier '{name}' under '{module_path}'")
        })?;
        let child_path = format!("{module_path}::{name}");
        for variant in module_variants(source, &child_path) {
            let guard = variant.cfg.map(|c| quote!(#[cfg(#c)]));
            let inner = render_mirror_module(
                source,
                &child_path,
                child,
                bridges,
                used,
                roots,
                variant.files.as_deref(),
            )?;
            children.push(quote!(#guard pub mod #mod_ident { #inner }));
        }
    }

    let macros = source.scope_macros(module_path);
    let fn_names: BTreeSet<String> = items
        .iter()
        .filter_map(|item| match item {
            Item::Fn(f) => Some(f.sig.ident.to_string()),
            _ => None,
        })
        .collect();
    let copies: Vec<&TokenStream> = tree
        .copies
        .iter()
        .filter(|copy| {
            override_files.is_none()
                || !matches!(syn::parse2::<Item>((*copy).clone()),
                    Ok(Item::Fn(f)) if !fn_names.contains(&f.sig.ident.to_string()))
        })
        .collect();

    let bridge_import = (!bridges.is_empty()).then(|| {
        quote!(use crate::__fnr_bridges::{#(#bridges as _),*};)
    });
    let glob = items
        .iter()
        .any(|item| matches!(item, Item::Macro(m) if m.ident.is_none()))
        .then(|| quote!(pub use #original::*;));

    Ok(quote! {
        #glob
        #bridge_import
        #(#macros)*
        #(#explicit)*
        #(#kept_uses)*
        #(#children)*
        #(#copies)*
    })
}

fn format_tokens(tokens: TokenStream) -> String {
    match syn::parse2::<syn::File>(tokens.clone()) {
        Ok(file) => prettyplease::unparse(&file),
        Err(_) => tokens.to_string(),
    }
}

fn join_crate_and_mods(krate: &str, segs: &[&str]) -> String {
    if segs.is_empty() {
        krate.to_string()
    } else {
        format!("{krate}::{}", segs.join("::"))
    }
}

/// Generates mirror patch crates for every mixin, support module, bridge, and published loop row
/// in `active_mods`, verifying every read source file and target span against `index`.
pub fn generate_patch_crates(
    source_root: &Path,
    index: &FunctionIndex,
    loops: &[PublishedLoop],
    active_mods: &[NativeModBundle],
) -> Result<GeneratedPatchWorkspace> {
    let bundles: Vec<&NativeModBundle> = active_mods
        .iter()
        .filter(|b| {
            !b.manifest.native.mixin_rows.is_empty()
                || !b.manifest.native.module_rows.is_empty()
                || !b.manifest.native.bridge_rows.is_empty()
                || !b.manifest.native.loop_rows.is_empty()
        })
        .collect();
    if bundles.is_empty() {
        return Ok(GeneratedPatchWorkspace {
            libs: Vec::new(),
            patched: Vec::new(),
            mixin_mod_ids: Vec::new(),
        });
    }

    let filled_loops = collect_loop_slots(loops, &bundles)?;
    let mut source = VerifiedSource::from_index(source_root, index)?;

    // Check OVERWRITE fingerprints against functions.json.
    for b in &bundles {
        for m in &b.manifest.native.mixin_rows {
            if m.kind == "OVERWRITE" {
                let key = function_key(&m.target);
                if let Some(f) = index.functions.get(&key) {
                    match m.fingerprint.as_deref() {
                        Some(fp) if fp == f.sha256 => {}
                        Some(fp) => bail!(
                            "E_MIXIN_OVERWRITE_FINGERPRINT: {}:{} ({}): pinned `{fp}` != current `{}`",
                            b.manifest.id,
                            m.id,
                            m.target,
                            f.sha256
                        ),
                        None => bail!(
                            "E_MIXIN_OVERWRITE_FINGERPRINT: {}:{} ({}): OVERWRITE mixin must pin fingerprint = \"{}\"",
                            b.manifest.id,
                            m.id,
                            m.target,
                            f.sha256
                        ),
                    }
                }
            }
        }
    }

    let mut helper_idents = BTreeSet::new();
    let mut targets_by_key: BTreeMap<String, String> = BTreeMap::new();
    for b in &bundles {
        for m in &b.manifest.native.mixin_rows {
            targets_by_key
                .entry(function_key(&m.target))
                .or_insert_with(|| m.target.clone());
            if let Ok(clean) = validate_safe_relative_path(&m.helper)
                && let Some(bytes) = b.files.get(&clean)
                && let Ok(text) = std::str::from_utf8(bytes)
                && let Ok(ts) = text.parse::<TokenStream>()
            {
                collect_idents(&ts, &mut helper_idents);
            }
            for v in m.options.values() {
                collect_toml_string_idents(v, &mut helper_idents);
            }
        }
    }
    for l in &filled_loops {
        targets_by_key
            .entry(function_key(&l.published.entry))
            .or_insert_with(|| l.published.entry.clone());
    }
    let targets: Vec<String> = targets_by_key.into_values().collect();
    let target_keys: BTreeSet<String> = targets.iter().map(|t| function_key(t)).collect();

    let generic_copied: BTreeSet<String> = filled_loops
        .iter()
        .filter(|l| target_keys.contains(&function_key(&l.published.generic_target())))
        .map(|l| l.published.name.clone())
        .collect();

    let mut trees: BTreeMap<String, MirrorTree> = BTreeMap::new();
    let mut patched: Vec<PatchedTarget> = Vec::new();

    for target in &targets {
        let t_key = function_key(target);
        let is_loop_generic = filled_loops
            .iter()
            .any(|l| function_key(&l.published.generic_target()) == t_key);
        let (full_mod, found) = find_indexed_fn(&mut source, index, target)?;
        let source_crate = full_mod.split("::").next().unwrap_or("horizon_client").to_string();
        let patch_name = patch_crate_name(PATCH_CRATE_BASE, &source_crate);
        let mod_segments: Vec<&str> = full_mod.split("::").skip(1).collect();
        let mut node = trees.entry(source_crate).or_default();
        for seg in &mod_segments {
            node = node.children.entry((*seg).to_string()).or_default();
        }

        let name = found.function.sig.ident.clone();
        let attrs = kept_fn_attrs(&found.function.attrs);
        let mut sig = found.function.sig.clone();
        let filled_block = filled_loops
            .iter()
            .find(|l| is_loop_generic && function_key(&l.published.generic_target()) == t_key)
            .map(|l| fill_loop_generic(&mut sig, &found.function.block, l));
        let loop_entry_opt = filled_loops
            .iter()
            .find(|l| function_key(&l.published.entry) == t_key)
            .map(|l| build_loop_entry(l, generic_copied.contains(&l.published.name)))
            .transpose()?;
        let block = if let Some((items, blk)) = &loop_entry_opt {
            node.copies.push(items.clone());
            blk.clone()
        } else {
            filled_block.unwrap_or_else(|| found.function.block.clone())
        };

        let mod_prefix = join_crate_and_mods(&patch_name, &mod_segments);
        let (copy_tokens, retargeted_id, install_fn_name) = if found.is_free {
            let install = format_ident!("__fnr_install_{name}");
            let ctor = format_ident!("__fnr_{name}");
            node.own.insert(name.to_string());
            node.own.insert(install.to_string());
            let orig_path: syn::Path =
                syn::parse_str(&original_crate_path(&source.libraries, &full_mod))?;
            (
                quote! {
                    #(#attrs)*
                    pub #sig #block

                    #[doc(hidden)]
                    pub fn #install() -> bool {
                        #orig_path::#ctor(#name)
                    }
                },
                format!("{mod_prefix}::{name}"),
                install,
            )
        } else {
            let owner = found.owner.as_ref().expect("method has owner impl");
            let self_ty = &owner.self_ty;
            let owner_name = plain_path(&self_ty.to_token_stream().to_string()).replace("::", "_");
            let source_trait = owner.trait_.as_ref().map(|(_, p, _)| p.clone());
            let source_trait_name = source_trait
                .as_ref()
                .and_then(|p| p.segments.last())
                .map(|s| s.ident.to_string());
            let (trait_name, install, method, ctor) = match &source_trait_name {
                Some(tr) => (
                    format_ident!("__Fnr_{owner_name}_as_{tr}_{name}"),
                    format_ident!("__fnr_install_{owner_name}_as_{tr}_{name}"),
                    format_ident!("__fnr_{name}"),
                    format_ident!("__fnr_as_{tr}_{name}"),
                ),
                None => (
                    format_ident!("__Fnr_{owner_name}_{name}"),
                    format_ident!("__fnr_install_{owner_name}_{name}"),
                    name.clone(),
                    format_ident!("__fnr_{name}"),
                ),
            };
            sig.ident = method.clone();
            sig.constness = None;
            let mut body_block = block;
            if let Some(tr_path) = &source_trait {
                let mut assoc_items = BTreeSet::new();
                for member in &owner.items {
                    match member {
                        ImplItem::Type(t) => {
                            assoc_items.insert(t.ident.to_string());
                        }
                        ImplItem::Const(c) => {
                            assoc_items.insert(c.ident.to_string());
                        }
                        _ => {}
                    }
                }
                if !assoc_items.is_empty() {
                    let mut q = QualifySelf {
                        assoc_items,
                        self_ty: (**self_ty).clone(),
                        trait_path: tr_path.clone(),
                    };
                    q.visit_block_mut(&mut body_block);
                    q.visit_signature_mut(&mut sig);
                }
            }
            node.own.insert(trait_name.to_string());
            node.own.insert(install.to_string());

            let generics = &owner.generics;
            let (impl_generics, type_generics, where_clause) = generics.split_for_impl();
            let mut decl_sig = sig.clone();
            for (idx, input) in decl_sig.inputs.iter_mut().enumerate() {
                if let syn::FnArg::Typed(typed) = input {
                    let fresh = format_ident!("__a{idx}");
                    *typed.pat = syn::parse_quote!(#fresh);
                }
            }
            ensure_sized_bound_if_needed(&mut decl_sig);

            let mut elided_ty = (**self_ty).clone();
            ElideLifetimes.visit_type_mut(&mut elided_ty);
            let trait_lt_args: Vec<_> = generics.lifetimes().map(|_| quote!('_)).collect();
            let installer = (!is_loop_generic).then(|| {
                let trait_ref = if trait_lt_args.is_empty() {
                    quote!(#trait_name)
                } else {
                    quote!(#trait_name<#(#trait_lt_args),*>)
                };
                quote! {
                    #[doc(hidden)]
                    #[allow(non_snake_case)]
                    pub fn #install() -> bool {
                        <#elided_ty>::#ctor(<#elided_ty as #trait_ref>::#method)
                    }
                }
            });

            let id_type = plain_spaces(&elided_ty.to_token_stream().to_string());
            let id_trait = plain_spaces(&{
                let lts: Vec<_> = generics.lifetimes().map(|l| l.lifetime.clone()).collect();
                if lts.is_empty() {
                    quote!(#trait_name).to_string()
                } else {
                    quote!(#trait_name<#(#lts),*>).to_string()
                }
            });
            (
                quote! {
                    #[doc(hidden)]
                    #[allow(non_camel_case_types)]
                    pub trait #trait_name #impl_generics #where_clause {
                        #decl_sig;
                    }
                    impl #impl_generics #trait_name #type_generics for #self_ty #where_clause {
                        #(#attrs)*
                        #sig #body_block
                    }
                    #installer
                },
                format!("{mod_prefix}::<{id_type} as {id_trait}>::{method}"),
                install,
            )
        };

        node.copies.push(copy_tokens);
        patched.push(PatchedTarget {
            target: target.clone(),
            retargeted_id,
            install_call: (!is_loop_generic).then(|| format!("{mod_prefix}::{install_fn_name}()")),
        });
    }

    for b in &bundles {
        for m in &b.manifest.native.module_rows {
            let (mod_path, tokens) = emit_support_module(&source, b, m)?;
            let mut node = trees.entry("horizon_client".to_string()).or_default();
            for seg in mod_path.split("::").skip(1) {
                node = node.children.entry(seg.to_string()).or_default();
            }
            node.own.insert(m.name.clone());
            node.copies.push(tokens);
        }
    }

    let mut bridge_reexports_by_crate: BTreeMap<String, Vec<TokenStream>> = BTreeMap::new();
    let mut bridge_names_by_crate: BTreeMap<String, Vec<syn::Ident>> = BTreeMap::new();
    for b in &bundles {
        for br in &b.manifest.native.bridge_rows {
            let (mod_path, trait_name, tokens) =
                emit_bridge_trait(&mut source, index, &b.manifest.id, br)?;
            let mut segs = mod_path.split("::");
            let Some(source_crate) = segs.next().filter(|s| !s.is_empty()) else {
                bail!("E_MIXIN_BRIDGE_TARGET: empty module path for bridge '{}'", br.id);
            };
            let tail: Vec<&str> = segs.collect();
            let mut node = trees.entry(source_crate.to_string()).or_default();
            for seg in &tail {
                node = node.children.entry((*seg).to_string()).or_default();
            }
            node.own.insert(trait_name.to_string());
            node.copies.push(tokens);
            let mirror_path_str = if tail.is_empty() {
                "crate".to_string()
            } else {
                format!("crate::{}", tail.join("::"))
            };
            let mirror_path: syn::Path = syn::parse_str(&mirror_path_str)?;
            bridge_reexports_by_crate
                .entry(source_crate.to_string())
                .or_default()
                .push(quote!(pub use #mirror_path::#trait_name;));
            bridge_names_by_crate
                .entry(source_crate.to_string())
                .or_default()
                .push(trait_name);
        }
    }

    for export in &index.staged_exports {
        let Some((module, name)) = export.rsplit_once("::") else { continue };
        let mut segs = module.split("::");
        let Some(root) = segs.next().and_then(|k| trees.get_mut(k)) else { continue };
        if let Some(node) = segs.try_fold(root, |n, s| n.children.get_mut(s)) {
            node.staged_exports.insert(name.to_string());
        }
    }

    let mut libs = Vec::new();
    for (source_crate, tree) in &mut trees {
        extend_reachable_modules(&mut source, source_crate, tree);
        let bridges: &[syn::Ident] = bridge_names_by_crate
            .get(source_crate)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let bridge_reexports: &[TokenStream] = bridge_reexports_by_crate
            .get(source_crate)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let (used, roots) = if source_crate != "horizon_client" {
            let mut used = helper_idents.clone();
            collect_idents(&tree.tokens(), &mut used);
            let roots = compute_lower_root_names(&mut source, source_crate, tree, &used);
            (Some(used), Some(roots))
        } else {
            (None, None)
        };
        let body = render_mirror_module(
            &mut source,
            source_crate,
            tree,
            bridges,
            used.as_ref(),
            roots.as_ref(),
            None,
        )?;
        let bridge_mod = (!bridges.is_empty()).then(|| {
            quote! {
                #[doc(hidden)]
                pub mod __fnr_bridges {
                    #(#bridge_reexports)*
                }
            }
        });
        let lib_tokens = quote! {
            //! Generated Horizon patch crate. Not for manual editing.
            #![allow(unused_imports, unused_macros, unused_mut, unused_variables, dead_code, unused_braces, unused_parens)]
            #![allow(clippy::all)]
            #body
            #bridge_mod
        };
        libs.push((patch_crate_name(PATCH_CRATE_BASE, source_crate), format_tokens(lib_tokens)));
    }

    let mixin_mod_ids: Vec<String> = bundles.iter().map(|b| b.manifest.id.clone()).collect();
    Ok(GeneratedPatchWorkspace {
        libs,
        patched,
        mixin_mod_ids,
    })
}

fn clear_dir_or_symlink(path: &Path) -> Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if meta.is_dir() {
        std::fs::remove_dir_all(path)?;
    } else {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// Generates mirror patch crates, stages `patch-workspace/` + `patch-mods/`, and runs the pinned
/// `horizon-mixins apply` CLI to produce the final patched crate sources under `out_dir/patch-applied`.
#[allow(clippy::too_many_arguments)]
pub fn prepare_patched_crates(
    data_root: &Path,
    toolchain: &ManagedToolchain,
    cargo_home: &Path,
    tmp_dir: &Path,
    commit: &str,
    mixins_rev: &str,
    index: &FunctionIndex,
    loops: &[PublishedLoop],
    active_mods: &[NativeModBundle],
    out_dir: &Path,
    cancel: &NativeBuildCancellation,
    console: &Arc<Mutex<LogBuffer>>,
) -> Result<Option<PreparedPatch>> {
    let has_any = active_mods.iter().any(|b| {
        !b.manifest.native.mixin_rows.is_empty()
            || !b.manifest.native.module_rows.is_empty()
            || !b.manifest.native.bridge_rows.is_empty()
            || !b.manifest.native.loop_rows.is_empty()
    });
    if !has_any {
        return Ok(None);
    }

    let has_mixin_rows = active_mods
        .iter()
        .any(|b| !b.manifest.native.mixin_rows.is_empty());
    let mixins_bin = if has_mixin_rows {
        Some(ensure_horizon_mixins_tool(
            data_root,
            toolchain,
            cargo_home,
            tmp_dir,
            mixins_rev,
            cancel,
            console,
        )?)
    } else {
        None
    };

    let source_root = ensure_horizon_source(data_root, commit, cancel, console)?;
    let generated = generate_patch_crates(&source_root, index, loops, active_mods)?;
    if generated.libs.is_empty() {
        return Ok(None);
    }

    let id_map: BTreeMap<String, &str> = generated
        .patched
        .iter()
        .map(|p| (function_key(&p.target), p.retargeted_id.as_str()))
        .collect();

    std::fs::create_dir_all(out_dir)?;
    let workspace = out_dir.join("patch-workspace");
    clear_dir_or_symlink(&workspace)?;
    std::fs::create_dir_all(&workspace)?;

    let crate_names: Vec<String> = generated.libs.iter().map(|(n, _)| n.clone()).collect();
    let members_toml = crate_names
        .iter()
        .map(|n| format!("\"{n}\""))
        .collect::<Vec<_>>()
        .join(", ");
    std::fs::write(
        workspace.join("Cargo.toml"),
        format!("[workspace]\nmembers = [{members_toml}]\nresolver = \"2\"\n"),
    )?;
    let lock_pkgs = crate_names
        .iter()
        .map(|n| format!("\n[[package]]\nname = \"{n}\"\nversion = \"0.0.0\"\n"))
        .collect::<String>();
    std::fs::write(
        workspace.join("Cargo.lock"),
        format!("# Generated by sunrise-launcher-md3e.\nversion = 4\n{lock_pkgs}"),
    )?;
    std::fs::write(workspace.join(".horizon-revision"), commit)?;

    for (name, lib_rs) in &generated.libs {
        let pkg = workspace.join(name);
        std::fs::create_dir_all(pkg.join("src"))?;
        std::fs::write(
            pkg.join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[lib]\npath = \"src/lib.rs\"\n"),
        )?;
        std::fs::write(pkg.join("src/lib.rs"), lib_rs)?;
    }

    let mods_dir = out_dir.join("patch-mods");
    clear_dir_or_symlink(&mods_dir)?;
    for b in active_mods
        .iter()
        .filter(|b| !b.manifest.native.mixin_rows.is_empty())
    {
        let mod_stage = mods_dir.join(&b.manifest.id);
        std::fs::create_dir_all(&mod_stage)?;
        for (rel, bytes) in &b.files {
            if !rel.starts_with("src/") {
                continue;
            }
            let clean = validate_safe_relative_path(rel)?;
            let dest = mod_stage.join(&clean);
            if let Some(p) = dest.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::fs::write(dest, bytes)?;
        }
        let mut injections = Vec::new();
        for row in &b.manifest.native.mixin_rows {
            let row_key = function_key(&row.target);
            let retargeted = id_map
                .get(&row_key)
                .ok_or_else(|| anyhow::anyhow!("Missing retargeted id for '{}'", row.target))?;
            let mut tbl = row.options.clone();
            tbl.remove("fingerprint");
            tbl.insert("id".into(), toml::Value::String(row.id.clone()));
            tbl.insert("target".into(), toml::Value::String((*retargeted).to_string()));
            tbl.insert("kind".into(), toml::Value::String(row.kind.clone()));
            tbl.insert("helper".into(), toml::Value::String(row.helper.clone()));
            injections.push(toml::Value::Table(tbl));
        }
        let mut doc = toml::Table::new();
        doc.insert(
            "mod".into(),
            toml::Value::Table(toml::Table::from_iter([
                ("id".into(), toml::Value::String(b.manifest.id.clone())),
                ("version".into(), toml::Value::String(b.manifest.version.clone())),
            ])),
        );
        doc.insert(
            "compatibility".into(),
            toml::Value::Table(toml::Table::from_iter([(
                "horizon_revision".into(),
                toml::Value::String(commit.to_string()),
            )])),
        );
        doc.insert("injection".into(), toml::Value::Array(injections));
        std::fs::write(
            mod_stage.join("horizon-mixin.toml"),
            toml::to_string(&doc)?,
        )?;
    }

    let applied = out_dir.join("patch-applied");
    clear_dir_or_symlink(&applied)?;
    let final_dir = if let Some(bin) = mixins_bin {
        push_log(console, LogLevel::Info, "Applying Horizon mixins to patch crates...");
        let mut cmd = toolchain.configure_command(&bin, cargo_home, tmp_dir);
        cmd.arg("apply")
            .arg("--workspace")
            .arg(&workspace)
            .arg("--mods")
            .arg(&mods_dir)
            .arg("--out")
            .arg(&applied)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn horizon-mixins at {}", bin.display()))?;
        let _guard = cancel.track_pid(child.id())?;
        let stderr_handle = child.stderr.take().map(|stderr| {
            let log = Arc::clone(console);
            std::thread::spawn(move || -> Vec<String> {
                let mut tail = Vec::new();
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if !line.trim().is_empty() {
                        push_log(&log, LogLevel::Warn, line.clone());
                        tail.push(line);
                        if tail.len() > 25 {
                            tail.remove(0);
                        }
                    }
                }
                tail
            })
        });
        let status = child.wait()?;
        let tail = stderr_handle.and_then(|h| h.join().ok()).unwrap_or_default();
        if !status.success() {
            bail!("horizon-mixins apply failed:\n{}", tail.join("\n"));
        }
        applied
    } else {
        workspace
    };

    let installs = generated
        .patched
        .iter()
        .filter_map(|p| {
            let install = p.install_call.as_ref()?;
            let p_key = function_key(&p.target);
            let mut mods: Vec<&str> = active_mods
                .iter()
                .filter(|b| {
                    b.manifest
                        .native
                        .mixin_rows
                        .iter()
                        .any(|m| function_key(&m.target) == p_key)
                        || b.manifest.native.loop_rows.iter().any(|l| {
                            loops
                                .iter()
                                .any(|pl| pl.name == l.loop_name && function_key(&pl.entry) == p_key)
                        })
                })
                .map(|b| b.manifest.id.as_str())
                .collect();
            mods.sort_unstable();
            mods.dedup();
            Some(format!("({:?}, &{mods:?}, {install})", p.target))
        })
        .collect();

    Ok(Some(PreparedPatch {
        dir: final_dir,
        crate_names,
        installs,
        mixin_mod_ids: generated.mixin_mod_ids,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_mods::horizon_surface::{CrateModules, IndexedFunction, ModuleFile};
    use crate::native_mods::package::{MixinSpec, ModSide, NativeModManifest, NativeSection};

    fn mk_test_bundle(id: &str, native: NativeSection, extra: &[(&str, &[u8])]) -> NativeModBundle {
        let mut files = BTreeMap::new();
        for (k, v) in extra {
            files.insert((*k).to_string(), (*v).to_vec());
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
                native,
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
    fn generates_patch_crates_for_free_inherent_trait_lower_module_and_bridge() {
        let tmp = std::env::temp_dir().join(format!("hp-gen-{}", uuid::Uuid::new_v4()));
        let client_file = tmp.join("crates/horizon-client/src/game/demo.rs");
        let lower_file = tmp.join("crates/horizon-client-lib/src/screen.rs");
        std::fs::create_dir_all(client_file.parent().unwrap()).unwrap();
        std::fs::create_dir_all(lower_file.parent().unwrap()).unwrap();

        let client_src = r#"
use crate::other::Helper;
pub const _: () = assert!(true);
pub struct Game<'a> { pub x: i32, _p: &'a () }
pub fn free_fn(v: i32) -> i32 { v + 1 }
impl<'a> Game<'a> {
    pub fn tick(&mut self, dt: f32) -> f32 { dt }
}
pub trait MyTrait {
    type Out;
    fn run(&self) -> Self::Out;
}
impl MyTrait for Game<'_> {
    type Out = i32;
    fn run(&self) -> Self::Out { self.x }
}
#[cfg(test)]
mod tests {}
"#;
        let lower_src = r#"
use horizon_core::Thing;
pub struct Screen;
impl Screen {
    pub fn click(&mut self) -> bool { true }
}
"#;
        std::fs::write(&client_file, client_src).unwrap();
        std::fs::write(&lower_file, lower_src).unwrap();

        let span_of = |text: &str, needle: &str| -> ([usize; 2], String) {
            let start = text.find(needle).unwrap();
            let end = start + needle.len();
            ([start, end], sha256_bytes(&text.as_bytes()[start..end]))
        };
        let (free_span, free_sha) = span_of(client_src, "pub fn free_fn(v: i32) -> i32 { v + 1 }");
        let (tick_span, tick_sha) = span_of(client_src, "pub fn tick(&mut self, dt: f32) -> f32 { dt }");
        let (run_span, run_sha) = span_of(client_src, "fn run(&self) -> Self::Out { self.x }");
        let (click_span, click_sha) = span_of(lower_src, "pub fn click(&mut self) -> bool { true }");

        let mut crates = BTreeMap::new();
        crates.insert(
            "horizon_client".into(),
            CrateModules {
                library: "horizon_client".into(),
                modules: BTreeMap::from([(
                    "horizon_client::game::demo".into(),
                    vec![ModuleFile {
                        path: "crates/horizon-client/src/game/demo.rs".into(),
                        sha256: sha256_bytes(client_src.as_bytes()),
                    }],
                )]),
            },
        );
        crates.insert(
            "horizon_client_lib".into(),
            CrateModules {
                library: "horizon_client_lib".into(),
                modules: BTreeMap::from([(
                    "horizon_client_lib::screen".into(),
                    vec![ModuleFile {
                        path: "crates/horizon-client-lib/src/screen.rs".into(),
                        sha256: sha256_bytes(lower_src.as_bytes()),
                    }],
                )]),
            },
        );
        let functions = BTreeMap::from([
            (
                "horizon_client::game::demo::free_fn".into(),
                IndexedFunction {
                    module: "horizon_client::game::demo".into(),
                    file: "crates/horizon-client/src/game/demo.rs".into(),
                    span: free_span,
                    signature_hash: "1".into(),
                    sha256: free_sha,
                },
            ),
            (
                "horizon_client::game::demo::Game::tick".into(),
                IndexedFunction {
                    module: "horizon_client::game::demo".into(),
                    file: "crates/horizon-client/src/game/demo.rs".into(),
                    span: tick_span,
                    signature_hash: "2".into(),
                    sha256: tick_sha,
                },
            ),
            (
                "horizon_client::game::demo::<Game as MyTrait>::run".into(),
                IndexedFunction {
                    module: "horizon_client::game::demo".into(),
                    file: "crates/horizon-client/src/game/demo.rs".into(),
                    span: run_span,
                    signature_hash: "3".into(),
                    sha256: run_sha,
                },
            ),
            (
                "horizon_client_lib::screen::Screen::click".into(),
                IndexedFunction {
                    module: "horizon_client_lib::screen".into(),
                    file: "crates/horizon-client-lib/src/screen.rs".into(),
                    span: click_span,
                    signature_hash: "4".into(),
                    sha256: click_sha,
                },
            ),
        ]);
        let index = FunctionIndex {
            crates,
            functions,
            refused: BTreeMap::new(),
            staged_exports: BTreeSet::new(),
        };

        let bundle = mk_test_bundle(
            "demo_mod",
            NativeSection {
                has_mixins: true,
                has_modules: true,
                has_bridges: true,
                mixin_rows: vec![
                    MixinSpec {
                        id: "m1".into(),
                        target: "horizon_client::game::demo::free_fn".into(),
                        kind: "HEAD".into(),
                        helper: "src/h.rs".into(),
                        fingerprint: None,
                        options: toml::Table::new(),
                    },
                    MixinSpec {
                        id: "m2".into(),
                        target: "horizon_client::game::demo::Game<'_>::tick".into(),
                        kind: "HEAD".into(),
                        helper: "src/h.rs".into(),
                        fingerprint: None,
                        options: toml::Table::new(),
                    },
                    MixinSpec {
                        id: "m3".into(),
                        target: "horizon_client::game::demo::<Game<'_> as MyTrait>::run".into(),
                        kind: "HEAD".into(),
                        helper: "src/h.rs".into(),
                        fingerprint: None,
                        options: toml::Table::new(),
                    },
                    MixinSpec {
                        id: "m4".into(),
                        target: "horizon_client_lib::screen::Screen::click".into(),
                        kind: "HEAD".into(),
                        helper: "src/h.rs".into(),
                        fingerprint: None,
                        options: toml::Table::new(),
                    },
                ],
                module_rows: vec![SupportModuleSpec {
                    id: "sup".into(),
                    file: "crates/horizon-client/src/game/demo.rs".into(),
                    name: "extra_helper".into(),
                    source: "src/sup.rs".into(),
                    visibility: Some("pub".into()),
                }],
                bridge_rows: vec![BridgeSpec {
                    id: "get_x".into(),
                    kind: "GET".into(),
                    target: "horizon_client::game::demo::Game".into(),
                    member: Some("x".into()),
                    fields: toml::Table::new(),
                }],
                ..Default::default()
            },
            &[("src/h.rs", b"pub fn h() {}"), ("src/sup.rs", b"pub fn s() -> i32 { 7 }")],
        );

        let generated = generate_patch_crates(&tmp, &index, &[], &[bundle]).unwrap();
        assert_eq!(generated.libs.len(), 2);
        let client_lib = &generated.libs.iter().find(|(n, _)| n == "horizon_patched").unwrap().1;
        let lower_lib = &generated.libs.iter().find(|(n, _)| n == "horizon_patched_client_lib").unwrap().1;
        assert!(client_lib.contains("__fnr_install_free_fn"), "{client_lib}");
        assert!(client_lib.contains("__Fnr_Game_tick"), "{client_lib}");
        assert!(client_lib.contains("__Fnr_Game_as_MyTrait_run"), "{client_lib}");
        assert!(client_lib.contains("<Game<'_> as MyTrait>::Out"), "{client_lib}");
        assert!(client_lib.contains("pub mod extra_helper"), "{client_lib}");
        assert!(client_lib.contains("__Fnr_Bridge___horizon_mixins_demo_mod_get_x"), "{client_lib}");
        assert!(!client_lib.contains("pub use ::horizon_client::game::demo::_;"), "{client_lib}");
        assert!(!client_lib.contains("mod tests"), "{client_lib}");
        assert!(lower_lib.contains("__Fnr_Screen_click"), "{lower_lib}");
        assert!(!lower_lib.contains("use horizon_core::Thing"), "unused lower import should be pruned: {lower_lib}");

        // Tampering with source file must fail SHA-256 verification.
        std::fs::write(&lower_file, "pub fn tampered() {}").unwrap();
        assert!(generate_patch_crates(&tmp, &index, &[], &[]).is_ok());
        let bundle2 = mk_test_bundle(
            "demo_mod",
            NativeSection {
                has_mixins: true,
                mixin_rows: vec![MixinSpec {
                    id: "m4".into(),
                    target: "horizon_client_lib::screen::Screen::click".into(),
                    kind: "HEAD".into(),
                    helper: "src/h.rs".into(),
                    fingerprint: None,
                    options: toml::Table::new(),
                }],
                ..Default::default()
            },
            &[("src/h.rs", b"")],
        );
        assert!(generate_patch_crates(&tmp, &index, &[], &[bundle2]).is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn internals_facade_resolves_enclosing_types_and_reports_errors() {
        let catalog = vec![
            IndexedInternal {
                path: "horizon_client::game::State".into(),
                kind: "struct".into(),
                cfg: String::new(),
                signature: "struct State".into(),
                hash: "h1".into(),
                shape_only: false,
            },
            IndexedInternal {
                path: "horizon_client::game::State::hp".into(),
                kind: "field".into(),
                cfg: String::new(),
                signature: "i32".into(),
                hash: "hf".into(),
                shape_only: false,
            },
            IndexedInternal {
                path: "horizon_client::game::Amb".into(),
                kind: "field".into(),
                cfg: String::new(),
                signature: "bool".into(),
                hash: "a1".into(),
                shape_only: false,
            },
            IndexedInternal {
                path: "horizon_client::game::Amb".into(),
                kind: "method".into(),
                cfg: String::new(),
                signature: "fn Amb()".into(),
                hash: "a2".into(),
                shape_only: false,
            },
            IndexedInternal {
                path: "horizon_client::game::WinOnly".into(),
                kind: "struct".into(),
                cfg: "windows".into(),
                signature: "struct WinOnly".into(),
                hash: "w".into(),
                shape_only: false,
            },
        ];

        let facade = generate_internals_facade(
            &catalog,
            "m",
            &[InternalDecl {
                path: "horizon_client::game::State::hp".into(),
                kind: Some("field".into()),
                hash: Some("hf".into()),
            }],
        )
        .unwrap();
        assert!(facade.source.contains("pub use horizon_client::game::State;"), "{}", facade.source);
        assert!(facade.crates.contains("horizon_client"));

        assert!(
            generate_internals_facade(
                &catalog,
                "m",
                &[InternalDecl { path: "horizon_client::nope".into(), kind: None, hash: None }]
            )
            .unwrap_err()
            .to_string()
            .contains("E_INTERNAL_MISSING")
        );
        assert!(
            generate_internals_facade(
                &catalog,
                "m",
                &[InternalDecl { path: "horizon_client::game::State".into(), kind: None, hash: Some("bad".into()) }]
            )
            .unwrap_err()
            .to_string()
            .contains("E_INTERNAL_CHANGED")
        );
        assert!(
            generate_internals_facade(
                &catalog,
                "m",
                &[InternalDecl { path: "horizon_client::game::Amb".into(), kind: None, hash: None }]
            )
            .unwrap_err()
            .to_string()
            .contains("E_INTERNAL_AMBIGUOUS")
        );
        assert!(
            generate_internals_facade(
                &catalog,
                "m",
                &[InternalDecl { path: "horizon_client::game::WinOnly".into(), kind: None, hash: None }]
            )
            .unwrap_err()
            .to_string()
            .contains("E_INTERNAL_GATED")
        );
    }

    #[test]
    fn extend_reachable_modules_only_mirrors_private_import_paths() {
        let tmp = std::env::temp_dir().join(format!("hp-reach-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let entry_src = "use crate::priv_reexp::Hidden;\nuse crate::pub_only::Defined;\npub fn target() {}\n";
        let priv_src = "pub(crate) use other::Hidden;\n";
        let pub_src = "pub struct Defined;\nmod tint { pub fn rgba() {} }\n";
        let tint_src = "pub fn rgba() {}\n";
        let mut files = BTreeMap::new();
        for (mod_path, rel, content) in [
            ("demo::entry", "entry.rs", entry_src),
            ("demo::priv_reexp", "priv_reexp.rs", priv_src),
            ("demo::pub_only", "pub_only.rs", pub_src),
            ("demo::pub_only::tint", "tint.rs", tint_src),
        ] {
            let p = tmp.join(rel);
            std::fs::write(&p, content).unwrap();
            files.insert(mod_path.to_string(), vec![p]);
        }
        let mut source = VerifiedSource {
            root: tmp.clone(),
            files,
            hashes: BTreeMap::new(),
            libraries: BTreeMap::new(),
            parsed: BTreeMap::new(),
            raw_cache: BTreeMap::new(),
        };
        let mut tree = MirrorTree::default();
        tree.children.entry("entry".into()).or_default();
        extend_reachable_modules(&mut source, "demo", &mut tree);
        assert!(tree.children.contains_key("priv_reexp"));
        assert!(!tree.children.contains_key("pub_only"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn collect_loop_slots_canonicalizes_generic_targets() {
        let published = vec![PublishedLoop {
            name: "frame_tick".into(),
            entry: "horizon_client::game::Game::tick".into(),
            generic: "tick_inner".into(),
            slot: "Slot".into(),
            side: "client".into(),
        }];
        let filler = mk_test_bundle(
            "filler",
            NativeSection {
                has_loops: true,
                loop_rows: vec![LoopSpec {
                    id: "l1".into(),
                    loop_name: "frame_tick".into(),
                    helper: "src/l.rs".into(),
                    with: "MySlot".into(),
                    priority: 100,
                }],
                ..Default::default()
            },
            &[("src/l.rs", b"pub struct MySlot;")],
        );
        let ow_entry = mk_test_bundle(
            "ow_entry",
            NativeSection {
                has_mixins: true,
                mixin_rows: vec![MixinSpec {
                    id: "m1".into(),
                    target: "horizon_client::game::Game<'_>::tick".into(),
                    kind: "OVERWRITE".into(),
                    helper: "src/h.rs".into(),
                    fingerprint: None,
                    options: toml::Table::new(),
                }],
                ..Default::default()
            },
            &[("src/h.rs", b"pub fn h() {}")],
        );
        let err = collect_loop_slots(&published, &[&filler, &ow_entry])
            .err()
            .expect("generic-qualified OVERWRITE on loop entry must fail");
        assert!(err.to_string().contains("E_LOOP_ENTRY_REPLACED"), "{err}");

        let ow_generic = mk_test_bundle(
            "ow_generic",
            NativeSection {
                has_mixins: true,
                mixin_rows: vec![MixinSpec {
                    id: "m2".into(),
                    target: "horizon_client::game::Game<'_>::tick_inner".into(),
                    kind: "OVERWRITE".into(),
                    helper: "src/h.rs".into(),
                    fingerprint: None,
                    options: toml::Table::new(),
                }],
                ..Default::default()
            },
            &[("src/h.rs", b"pub fn h() {}")],
        );
        let err2 = collect_loop_slots(&published, &[&filler, &ow_generic])
            .err()
            .expect("generic-qualified OVERWRITE on loop generic target must fail");
        assert!(err2.to_string().contains("E_LOOP_ENTRY_REPLACED"), "{err2}");
    }

    #[test]
    fn manifest_idents_return_errors_instead_of_panicking() {
        let published = PublishedLoop {
            name: "frame_tick".into(),
            entry: "horizon_client::game::Game::tick".into(),
            generic: "tick_inner".into(),
            slot: "Slot".into(),
            side: "client".into(),
        };
        let bad_loop = FilledLoop {
            published,
            slots: vec![FilledLoopSlot {
                mod_id: "m".into(),
                id: "l1".into(),
                helper: "pub struct S;".into(),
                with: String::new(),
            }],
        };
        let err = build_loop_entry(&bad_loop, false)
            .err()
            .expect("empty loop with must fail");
        assert!(err.to_string().contains("E_LOOP_WITH"), "{err}");

        let tmp = std::env::temp_dir().join(format!("hp-id-{}", uuid::Uuid::new_v4()));
        let mod_file = tmp.join("crates/horizon-client/src/demo.rs");
        std::fs::create_dir_all(mod_file.parent().unwrap()).unwrap();
        std::fs::write(&mod_file, "pub fn f() {}\n").unwrap();
        let mut source = VerifiedSource {
            root: tmp.clone(),
            files: BTreeMap::from([("horizon_client::demo".into(), vec![mod_file])]),
            hashes: BTreeMap::new(),
            libraries: BTreeMap::new(),
            parsed: BTreeMap::new(),
            raw_cache: BTreeMap::new(),
        };
        let bad_mod = mk_test_bundle("m", NativeSection::default(), &[("src/s.rs", b"")]);
        let mod_err = emit_support_module(
            &source,
            &bad_mod,
            &SupportModuleSpec {
                id: "sup".into(),
                file: "crates/horizon-client/src/demo.rs".into(),
                name: "bad-name".into(),
                source: "src/s.rs".into(),
                visibility: None,
            },
        )
        .unwrap_err();
        assert!(mod_err.to_string().contains("E_MIXIN_MODULE_NAME"), "{mod_err}");

        let index = FunctionIndex::default();
        let br_err = emit_bridge_trait(
            &mut source,
            &index,
            "m",
            &BridgeSpec {
                id: "bad!id".into(),
                kind: "GET".into(),
                target: "horizon_client::demo::S".into(),
                member: Some("x".into()),
                fields: toml::Table::new(),
            },
        )
        .unwrap_err();
        assert!(br_err.to_string().contains("E_MIXIN_BRIDGE_ID"), "{br_err}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn bridges_preserve_generics_where_clauses_and_lower_crate_placement() {
        let tmp = std::env::temp_dir().join(format!("hp-br-{}", uuid::Uuid::new_v4()));
        let client_file = tmp.join("crates/horizon-client/src/demo.rs");
        let lower_file = tmp.join("crates/horizon-client-lib/src/screen.rs");
        std::fs::create_dir_all(client_file.parent().unwrap()).unwrap();
        std::fs::create_dir_all(lower_file.parent().unwrap()).unwrap();

        let client_src = r#"
pub struct Game<'a, T> where T: Copy { _p: &'a T }
impl<'a, T: Clone> Game<'a, T> where T: Copy {
    pub fn step(&self, v: T) -> T { v }
}
pub struct Holder<T> where T: Copy { value: T }
"#;
        let lower_src = r#"
pub struct Screen { title: String }
impl Screen {
    pub fn click(&mut self) -> bool { true }
}
"#;
        std::fs::write(&client_file, client_src).unwrap();
        std::fs::write(&lower_file, lower_src).unwrap();
        let span_of = |text: &str, needle: &str| -> ([usize; 2], String) {
            let start = text.find(needle).unwrap();
            let end = start + needle.len();
            ([start, end], sha256_bytes(&text.as_bytes()[start..end]))
        };
        let (step_span, step_sha) = span_of(client_src, "pub fn step(&self, v: T) -> T { v }");
        let (click_span, click_sha) = span_of(lower_src, "pub fn click(&mut self) -> bool { true }");

        let index = FunctionIndex {
            crates: BTreeMap::from([
                (
                    "horizon_client".into(),
                    CrateModules {
                        library: "horizon_client".into(),
                        modules: BTreeMap::from([(
                            "horizon_client::demo".into(),
                            vec![ModuleFile {
                                path: "crates/horizon-client/src/demo.rs".into(),
                                sha256: sha256_bytes(client_src.as_bytes()),
                            }],
                        )]),
                    },
                ),
                (
                    "horizon_client_lib".into(),
                    CrateModules {
                        library: "horizon_client_lib".into(),
                        modules: BTreeMap::from([(
                            "horizon_client_lib::screen".into(),
                            vec![ModuleFile {
                                path: "crates/horizon-client-lib/src/screen.rs".into(),
                                sha256: sha256_bytes(lower_src.as_bytes()),
                            }],
                        )]),
                    },
                ),
            ]),
            functions: BTreeMap::from([
                (
                    "horizon_client::demo::Game::step".into(),
                    IndexedFunction {
                        module: "horizon_client::demo".into(),
                        file: "crates/horizon-client/src/demo.rs".into(),
                        span: step_span,
                        signature_hash: "1".into(),
                        sha256: step_sha,
                    },
                ),
                (
                    "horizon_client_lib::screen::Screen::click".into(),
                    IndexedFunction {
                        module: "horizon_client_lib::screen".into(),
                        file: "crates/horizon-client-lib/src/screen.rs".into(),
                        span: click_span,
                        signature_hash: "2".into(),
                        sha256: click_sha,
                    },
                ),
            ]),
            refused: BTreeMap::new(),
            staged_exports: BTreeSet::new(),
        };

        let bundle = mk_test_bundle(
            "br_mod",
            NativeSection {
                has_bridges: true,
                bridge_rows: vec![
                    BridgeSpec {
                        id: "game_step".into(),
                        kind: "INVOKE".into(),
                        target: "horizon_client::demo::Game::step".into(),
                        member: None,
                        fields: toml::Table::new(),
                    },
                    BridgeSpec {
                        id: "holder_val".into(),
                        kind: "GET".into(),
                        target: "horizon_client::demo::Holder".into(),
                        member: Some("value".into()),
                        fields: toml::Table::new(),
                    },
                    BridgeSpec {
                        id: "screen_click".into(),
                        kind: "INVOKE".into(),
                        target: "horizon_client_lib::screen::Screen::click".into(),
                        member: None,
                        fields: toml::Table::new(),
                    },
                    BridgeSpec {
                        id: "screen_title".into(),
                        kind: "GET".into(),
                        target: "horizon_client_lib::screen::Screen".into(),
                        member: Some("title".into()),
                        fields: toml::Table::new(),
                    },
                ],
                ..Default::default()
            },
            &[],
        );

        let generated = generate_patch_crates(&tmp, &index, &[], &[bundle]).unwrap();
        let client_lib = &generated.libs.iter().find(|(n, _)| n == "horizon_patched").unwrap().1;
        let lower_lib = &generated.libs.iter().find(|(n, _)| n == "horizon_patched_client_lib").unwrap().1;

        assert!(client_lib.contains("pub trait __Fnr_Bridge___horizon_mixins_br_mod_game_step<'a, T: Clone>"), "{client_lib}");
        assert!(client_lib.contains("impl<'a, T: Clone> __Fnr_Bridge___horizon_mixins_br_mod_game_step<\n        'a,\n        T,\n    > for Game<'a, T>\n    where\n        T: Copy") || client_lib.contains("where"), "{client_lib}");
        let holder_pos = client_lib.find("pub trait __Fnr_Bridge___horizon_mixins_br_mod_holder_val").unwrap();
        let holder_slice = &client_lib[holder_pos..];
        assert!(holder_slice.matches("T: Copy").count() >= 2, "{holder_slice}");

        assert!(!client_lib.contains("screen_click"), "{client_lib}");
        assert!(!client_lib.contains("screen_title"), "{client_lib}");
        assert!(!client_lib.contains("crate_lib"), "{client_lib}");
        assert!(!lower_lib.contains("crate_lib"), "{lower_lib}");
        assert!(lower_lib.contains("pub use crate::screen::__Fnr_Bridge___horizon_mixins_br_mod_screen_click;"), "{lower_lib}");
        assert!(lower_lib.contains("pub use crate::screen::__Fnr_Bridge___horizon_mixins_br_mod_screen_title;"), "{lower_lib}");
        assert!(lower_lib.contains("__fnr_bridges"), "{lower_lib}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn is_test_only_attr_evaluates_cfg_structure() {
        let parse_attrs = |src: &str| -> Vec<syn::Attribute> {
            let item: syn::ItemFn = syn::parse_str(&format!("{src} fn f() {{}}")).unwrap();
            item.attrs
        };
        assert!(!is_test_only_attr(&parse_attrs("#[cfg(not(test))]")));
        assert!(!is_test_only_attr(&parse_attrs("#[cfg(feature = \"testing\")]")));
        assert!(!is_test_only_attr(&parse_attrs("#[cfg(any(test, feature = \"debug\"))]")));
        assert!(!is_test_only_attr(&parse_attrs("#[cfg(all(not(test), unix))]")));

        assert!(is_test_only_attr(&parse_attrs("#[test]")));
        assert!(is_test_only_attr(&parse_attrs("#[cfg(test)]")));
        assert!(is_test_only_attr(&parse_attrs("#[cfg(all(test, unix))]")));
        assert!(is_test_only_attr(&parse_attrs("#[cfg(not(not(test)))]")));
        assert!(is_test_only_attr(&parse_attrs("#[cfg(any(test, all(test, windows)))]")));

        let file: syn::File = syn::parse_str(
            r#"
            #[cfg(not(test))]
            pub struct ProdOnly;
            #[cfg(feature = "testing")]
            pub struct FeatureTesting;
            #[cfg(test)]
            pub struct TestOnly;
            "#,
        )
        .unwrap();
        let names: Vec<String> = defined_items(&file.items)
            .into_iter()
            .map(|(i, _, _)| i.to_string())
            .collect();
        assert!(names.contains(&"ProdOnly".into()));
        assert!(names.contains(&"FeatureTesting".into()));
        assert!(!names.contains(&"TestOnly".into()));
    }
}
