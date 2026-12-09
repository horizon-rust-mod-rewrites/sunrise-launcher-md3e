//! Managed pinned Rust & MinGW toolchain installation, `.tar.gz`/`.zip` extraction, and build env scrubbing.

use super::{NativeBuildCancellation, NativeTarget};
use super::package::validate_safe_relative_path;
use crate::net::download_verified_file;
use crate::security::verify_safe_url;
use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

pub const PINNED_RUST_VERSION: &str = "1.99.1";
const RUST_DIST_BASE: &str = "https://static.rust-lang.org/dist/2026-10-15";
const COMPLETE_MARKER: &str = ".installed";

pub const WINDOWS_X64_TARGET: &str = "x86_64-pc-windows-gnu";
pub const WINDOWS_ARM64_TARGET: &str = "aarch64-pc-windows-gnullvm";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CToolchainKind {
    WinLibs,
    LlvmMingw,
}

#[derive(Clone, Copy, Debug)]
pub struct CToolchainSpec {
    pub label: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub bytes: u64,
    pub dir_name: &'static str,
    pub kind: CToolchainKind,
}

const WINLIBS_SPEC: CToolchainSpec = CToolchainSpec {
    label: "WinLibs GCC 16.2.0 / MinGW-w64 14.0.0",
    url: "https://github.com/brechtsanders/winlibs_mingw/releases/download/16.2.0posix-23.1.3-14.0.0-msvcrt-r3/winlibs-x86_64-posix-seh-gcc-16.2.0-mingw-w64msvcrt-14.0.0-r3.zip",
    sha256: "62af32ea58acdea1318ea5dd8eb7017eaee694dd40b269d52a59c769dcfefb82",
    bytes: 277_203_392,
    dir_name: "mingw64",
    kind: CToolchainKind::WinLibs,
};

const LLVM_MINGW_SPEC: CToolchainSpec = CToolchainSpec {
    label: "LLVM-MinGW 23.1.5 (20261104, UCRT)",
    url: "https://github.com/mstorsjo/llvm-mingw/releases/download/20261104/llvm-mingw-20261104-ucrt-aarch64.zip",
    sha256: "7d7f8387a8706639b0b47a629d6e23f8b3ef9acce67e9832b8cd4c5bb2816eab",
    bytes: 186_164_073,
    dir_name: "llvm-mingw",
    kind: CToolchainKind::LlvmMingw,
};

#[derive(Clone, Debug)]
pub struct HostSpec {
    pub target: &'static str,
    pub components: &'static [(&'static str, &'static str, u64)],
    pub c_toolchain: Option<&'static CToolchainSpec>,
}

const HOST_SPECS: &[HostSpec] = &[
    HostSpec {
        target: "aarch64-apple-darwin",
        components: &[
            ("rustc", "cc998c1dc8df006106472357aa87838b2da3f7b25446b98a94cfd58796cb0610", 85_305_190),
            ("cargo", "b5cc7634f919949c3e5e131123f813416dc47f6b809a5371d12f1f593595ae13", 13_082_476),
            ("rust-std", "c124006d63885ba1029aca49efd59e93be6b2b171c379318ff94a00ef5eba664", 48_506_029),
        ],
        c_toolchain: None,
    },
    HostSpec {
        target: "x86_64-apple-darwin",
        components: &[
            ("rustc", "dad7c1300549bc846e1f02652fa11d131b86cdbb8288d64da5f62b4504d62a8f", 104_855_037),
            ("cargo", "ed05dab7a703d1b4c6fa5cec8e99272cb1c3902a323986c80e0bc57915c85ddd", 13_439_668),
            ("rust-std", "5cc4606fdd6c9226be51f59a333942cc8a203e74f7da38d47aaaf44b986bfe3c", 48_891_033),
        ],
        c_toolchain: None,
    },
    HostSpec {
        target: "x86_64-unknown-linux-gnu",
        components: &[
            ("rustc", "85e7c0e6f21636f714e2a42966011364a6cc56b6548126d32144d6ba90904966", 141_445_153),
            ("cargo", "47babc028247e26577f8a1bf390b11f447ad9b7ab93f5c9a0dda078935fc149b", 14_520_879),
            ("rust-std", "d1290c05994a59c029e562cb75be1bddc6fb11a4c501e1b7b0f61d119c6cbb12", 50_361_623),
        ],
        c_toolchain: None,
    },
    HostSpec {
        target: WINDOWS_X64_TARGET,
        components: &[
            ("rustc", "43b17e9a9134ea72562bfbb23728a830f671ea9be1db6a72597a8d240e986b35", 161_274_138),
            ("cargo", "57e54617be4420dbb967ca8293f5ace7168104ac12efa9dc7c5c3bda112f8b36", 18_659_998),
            ("rust-std", "6546651238a3ac092b763511be524ca6eda6103e5d47342416923be1b3ce837c", 44_957_351),
            ("rust-mingw", "30263d7bb4fd0bf63a153afe36d7fc102f929a7d42781651c6b3a03a414ba428", 9_594_887),
        ],
        c_toolchain: Some(&WINLIBS_SPEC),
    },
    HostSpec {
        target: WINDOWS_ARM64_TARGET,
        components: &[
            ("rustc", "261a6bff00129905f97e07db33aaecb994d22ab40efef2b6b1e27b8cc37231a8", 140_086_017),
            ("cargo", "a678122654b6ca4240997cec6ab6e3c91fa0e79466939c06b079c8a717efc6aa", 14_008_619),
            ("rust-std", "a492480db6ba615c70a10c8c146012d04276122cd57d00aef225764e0791968f", 45_343_615),
            ("rust-mingw", "69fe700a14751b7b5a191bab92a9620e4deb4095f232873476033d1a6a5d8cd7", 870_178),
        ],
        c_toolchain: Some(&LLVM_MINGW_SPEC),
    },
];

pub fn current_host_spec() -> Option<&'static HostSpec> {
    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("windows", "x86_64") => WINDOWS_X64_TARGET,
        ("windows", "aarch64") => WINDOWS_ARM64_TARGET,
        _ => return None,
    };
    HOST_SPECS.iter().find(|s| s.target == target)
}

#[derive(Clone, Debug)]
pub struct ManagedToolchain {
    pub dir: PathBuf,
    pub rust_version: String,
    pub target: &'static str,
    pub c_toolchain: Option<&'static CToolchainSpec>,
}

fn exe_suffix(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

impl ManagedToolchain {
    pub fn rustc(&self) -> PathBuf {
        self.dir.join("bin").join(exe_suffix("rustc"))
    }

    pub fn cargo(&self) -> PathBuf {
        self.dir.join("bin").join(exe_suffix("cargo"))
    }

    pub fn target_libdir(&self) -> PathBuf {
        self.dir
            .join("lib")
            .join("rustlib")
            .join(self.target)
            .join("lib")
    }

    pub fn c_bin(&self) -> Option<PathBuf> {
        self.c_toolchain
            .map(|c| self.dir.join(c.dir_name).join("bin"))
    }

    pub fn cargo_config(&self) -> Vec<String> {
        if self.target != WINDOWS_ARM64_TARGET {
            return Vec::new();
        }
        let Some(c_bin) = self.c_bin() else {
            return Vec::new();
        };
        let dlltool = super::tool::strip_verbatim_prefix(&c_bin.join(exe_suffix("llvm-dlltool")));
        let flags = toml::Value::Array(vec![
            toml::Value::String("-C".into()),
            toml::Value::String("target-feature=+crt-static".into()),
            toml::Value::String("-C".into()),
            toml::Value::String(format!("dlltool={}", dlltool.display())),
        ]);
        vec![format!("target.{WINDOWS_ARM64_TARGET}.rustflags={flags}")]
    }

    pub fn is_complete(&self) -> bool {
        if !self.dir.join(COMPLETE_MARKER).is_file()
            || !self.rustc().is_file()
            || !self.cargo().is_file()
        {
            return false;
        }
        let Some(spec) = self.c_toolchain else {
            return true;
        };
        let Some(bin) = self.c_bin() else {
            return false;
        };
        match spec.kind {
            CToolchainKind::WinLibs => bin.join(exe_suffix("gcc")).is_file(),
            CToolchainKind::LlvmMingw => [
                "aarch64-w64-mingw32-clang",
                "aarch64-w64-mingw32-clang++",
                "llvm-ar",
                "llvm-ranlib",
                "llvm-dlltool",
                "aarch64-w64-mingw32-ar",
                "aarch64-w64-mingw32-windres",
            ]
            .iter()
            .all(|prog| bin.join(exe_suffix(prog)).is_file()),
        }
    }

    /// Configures a command to run exclusively under this managed toolchain, scrubbing user
    /// Rust/Cargo overrides and moving working directory to filesystem root so `~/.cargo/config.toml`
    /// cannot leak flags into builds.
    pub fn configure_command(&self, program: &Path, cargo_home: &Path, tmp_dir: &Path) -> Command {
        let mut cmd = Command::new(program);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
            cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
        }

        let existing_path = std::env::var_os("PATH").unwrap_or_default();
        let joined_path = std::env::join_paths(
            std::iter::once(self.dir.join("bin"))
                .chain(self.c_bin())
                .chain(std::env::split_paths(&existing_path)),
        )
        .unwrap_or(existing_path);

        if let Some(fs_root) = tmp_dir.ancestors().last().filter(|r| r.has_root()) {
            cmd.current_dir(fs_root);
        }

        let _ = std::fs::create_dir_all(cargo_home);
        let _ = std::fs::create_dir_all(tmp_dir);

        cmd.env("PATH", joined_path)
            .env("RUSTC", self.rustc())
            .env("CARGO_HOME", cargo_home)
            .env("TMPDIR", tmp_dir)
            .env("TMP", tmp_dir)
            .env("TEMP", tmp_dir);

        #[cfg(windows)]
        {
            let comspec_ok = std::env::var_os("ComSpec").is_some_and(|v| Path::new(&v).is_file());
            if !comspec_ok
                && let Some(sys_root) = std::env::var_os("SystemRoot")
            {
                let fallback = Path::new(&sys_root).join("System32").join("cmd.exe");
                if fallback.is_file() {
                    cmd.env("ComSpec", fallback);
                }
            }
        }

        for key in SCRUBBED_ENV_KEYS {
            cmd.env_remove(key);
        }
        for (k, _) in std::env::vars_os() {
            if let Some(s) = k.to_str()
                && is_scrubbed_env_var(s)
            {
                cmd.env_remove(k);
            }
        }

        if self.target == WINDOWS_ARM64_TARGET
            && let Some(bin) = self.c_bin()
        {
            let cc = bin.join(exe_suffix("aarch64-w64-mingw32-clang"));
            let cxx = bin.join(exe_suffix("aarch64-w64-mingw32-clang++"));
            let ar = bin.join(exe_suffix("llvm-ar"));
            let ranlib = bin.join(exe_suffix("llvm-ranlib"));
            let resource_ar = bin.join(exe_suffix("aarch64-w64-mingw32-ar"));
            let windres = bin.join(exe_suffix("aarch64-w64-mingw32-windres"));
            cmd.env("CC_aarch64_pc_windows_gnullvm", &cc)
                .env("CXX_aarch64_pc_windows_gnullvm", &cxx)
                .env("AR_aarch64_pc_windows_gnullvm", &ar)
                .env("RANLIB_aarch64_pc_windows_gnullvm", &ranlib)
                .env("AR", resource_ar)
                .env("WINDRES", windres)
                .env("CARGO_TARGET_AARCH64_PC_WINDOWS_GNULLVM_LINKER", cc);
        }

        cmd
    }
}

pub const SCRUBBED_ENV_KEYS: &[&str] = &[
    "RUSTUP_TOOLCHAIN",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "RUSTFLAGS",
    "CARGO_ENCODED_RUSTFLAGS",
    "RUSTDOCFLAGS",
    "CARGO_ENCODED_RUSTDOCFLAGS",
    "CARGO_INCREMENTAL",
    "CARGO_TARGET_DIR",
];

pub fn is_scrubbed_env_var(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    if upper == "CARGO_BUILD_JOBS" {
        return false;
    }
    SCRUBBED_ENV_KEYS.contains(&upper.as_str())
        || upper.starts_with("CARGO_PROFILE_")
        || upper.starts_with("CARGO_BUILD_")
        || upper.starts_with("CARGO_TARGET_")
}

/// Strips the leading `<archive_root>/<component>/` two segments from a Rust dist tarball path
/// and validates the remaining relative path. Returns `None` for root metadata and `manifest.in`.
pub fn strip_rust_component_path(raw: &Path) -> Result<Option<PathBuf>> {
    let mut parts = Vec::new();
    for comp in raw.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("Non-UTF-8 path in Rust component archive"))?;
                parts.push(s.to_string());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("Unsafe path component in Rust component archive: {}", raw.display());
            }
        }
    }
    if parts.len() <= 2 {
        return Ok(None);
    }
    let tail = &parts[2..];
    if tail == ["manifest.in"] {
        return Ok(None);
    }
    let joined = tail.join("/");
    let clean = validate_safe_relative_path(&joined)?;
    Ok(Some(PathBuf::from(clean)))
}

fn unpack_rust_tar_gz(archive: &Path, prefix: &Path, cancel: &NativeBuildCancellation) -> Result<()> {
    cancel.check()?;
    let file = std::fs::File::open(archive)?;
    let gz = GzDecoder::new(file);
    let mut tar_archive = tar::Archive::new(gz);
    for entry_res in tar_archive.entries()? {
        cancel.check()?;
        let mut entry = entry_res?;
        let kind = entry.header().entry_type();
        if !kind.is_file() && !kind.is_dir() && !kind.is_symlink() {
            continue;
        }
        let raw_path = entry.path()?.into_owned();
        let Some(rel) = strip_rust_component_path(&raw_path)? else {
            continue;
        };
        if kind.is_symlink() {
            // Rust dist archives should not need external symlinks; refuse escapes and skip symlinks.
            continue;
        }
        let dest = prefix.join(&rel);
        if kind.is_dir() {
            std::fs::create_dir_all(&dest)?;
            continue;
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(&dest)?;
        std::io::copy(&mut entry, &mut out)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(mode) = entry.header().mode() {
                let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode((mode & 0o755) | 0o600));
            }
        }
    }
    Ok(())
}

fn mingw_rel_path(path: &Path, kind: CToolchainKind) -> Option<PathBuf> {
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => parts.push(seg.to_string_lossy().to_string()),
            Component::CurDir => {}
            _ => return None,
        }
    }
    match kind {
        CToolchainKind::WinLibs => {
            if parts.len() >= 2 && parts[0] == "mingw64" && parts[1] != "share" {
                let joined = parts.join("/");
                validate_safe_relative_path(&joined).ok().map(PathBuf::from)
            } else {
                None
            }
        }
        CToolchainKind::LlvmMingw => {
            if parts.is_empty() {
                return None;
            }
            let slice = if parts[0].starts_with("llvm-mingw") {
                if parts.len() <= 1 {
                    return None;
                }
                &parts[1..]
            } else {
                &parts[..]
            };
            let joined = format!("llvm-mingw/{}", slice.join("/"));
            validate_safe_relative_path(&joined).ok().map(PathBuf::from)
        }
    }
}

fn unpack_c_toolchain_zip(
    archive: &Path,
    prefix: &Path,
    kind: CToolchainKind,
    cancel: &NativeBuildCancellation,
) -> Result<()> {
    cancel.check()?;
    let file = std::fs::File::open(archive)?;
    let mut zip = zip::ZipArchive::new(file)?;
    for i in 0..zip.len() {
        cancel.check()?;
        let mut entry = zip.by_index(i)?;
        let Some(enclosed) = entry.enclosed_name() else {
            continue;
        };
        let Some(rel) = mingw_rel_path(&enclosed, kind) else {
            continue;
        };
        let dest = prefix.join(&rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&dest)?;
            continue;
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(&dest)?;
        std::io::copy(&mut entry, &mut out)?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedComponent {
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub expected_bytes: Option<u64>,
}

/// Parses a `channel-rust-<version>.toml` manifest to resolve download URLs and SHA-256 hashes
/// for a target triple when the SDK requests a Rust version other than [`PINNED_RUST_VERSION`].
pub fn parse_channel_manifest_components(
    toml_text: &str,
    target: &str,
    include_mingw: bool,
) -> Result<Vec<ResolvedComponent>> {
    let doc: toml::Table = toml_text
        .parse()
        .context("Failed to parse channel-rust TOML manifest")?;
    let pkg_tbl = doc
        .get("pkg")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| anyhow::anyhow!("channel-rust manifest missing [pkg] table"))?;

    let mut wanted = vec!["rustc", "cargo", "rust-std"];
    if include_mingw {
        wanted.push("rust-mingw");
    }

    let mut out = Vec::new();
    for comp in wanted {
        let target_tbl = pkg_tbl
            .get(comp)
            .and_then(toml::Value::as_table)
            .and_then(|c| c.get("target"))
            .and_then(toml::Value::as_table)
            .and_then(|t| t.get(target))
            .and_then(toml::Value::as_table)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Rust channel manifest lacks component '{comp}' for target '{target}'"
                )
            })?;
        let available = target_tbl
            .get("available")
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        if !available {
            bail!("Rust component '{comp}' is not available for target '{target}'");
        }
        let url = target_tbl
            .get("url")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("Rust component '{comp}' missing url"))?;
        verify_safe_url(url)?;
        let sha256 = target_tbl
            .get("hash")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("Rust component '{comp}' missing sha256 hash"))?;
        out.push(ResolvedComponent {
            name: comp.to_string(),
            url: url.to_string(),
            sha256: sha256.to_string(),
            expected_bytes: None,
        });
    }
    Ok(out)
}

fn components_for_rust_version(rust_version: &str, spec: &HostSpec) -> Result<Vec<ResolvedComponent>> {
    if rust_version == PINNED_RUST_VERSION {
        return Ok(spec
            .components
            .iter()
            .map(|(name, sha, bytes)| ResolvedComponent {
                name: (*name).to_string(),
                url: format!("{RUST_DIST_BASE}/{name}-{rust_version}-{}.tar.gz", spec.target),
                sha256: (*sha).to_string(),
                expected_bytes: Some(*bytes),
            })
            .collect());
    }

    let manifest_url = format!("https://static.rust-lang.org/dist/channel-rust-{rust_version}.toml");
    let bytes = crate::net::fetch_safe_bytes(&manifest_url, 30)
        .with_context(|| format!("Failed to fetch Rust {rust_version} channel manifest"))?;
    let text = String::from_utf8(bytes)
        .context("Rust channel manifest was not valid UTF-8")?;
    let include_mingw = spec.c_toolchain.is_some();
    parse_channel_manifest_components(&text, spec.target, include_mingw)
}

pub fn ensure_toolchain_installed(
    data_root: &Path,
    rust_version: &str,
    cancel: &NativeBuildCancellation,
    on_progress: &dyn Fn(f32),
) -> Result<ManagedToolchain> {
    cancel.check()?;
    let spec = current_host_spec().ok_or_else(|| {
        anyhow::anyhow!(
            "Native mods need a managed Rust toolchain, and none is configured for {} {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;

    let dir = data_root
        .join("native")
        .join("r")
        .join(format!("{rust_version}-{}", spec.target));
    let existing = ManagedToolchain {
        dir: dir.clone(),
        rust_version: rust_version.to_string(),
        target: spec.target,
        c_toolchain: spec.c_toolchain,
    };
    if existing.is_complete() {
        return Ok(existing);
    }

    let components = components_for_rust_version(rust_version, spec)?;
    let r_root = data_root.join("native").join("r");
    std::fs::create_dir_all(&r_root)?;
    let scratch = r_root.join(format!(
        ".install-{rust_version}-{}-{}",
        spec.target,
        std::process::id()
    ));
    if scratch.exists() {
        let _ = std::fs::remove_dir_all(&scratch);
    }
    let unpacked = scratch.join("unpacked");
    std::fs::create_dir_all(&unpacked)?;

    let total_steps = components.len() + usize::from(spec.c_toolchain.is_some());
    on_progress(0.0);

    let install_res = (|| -> Result<()> {
        for (idx, comp) in components.iter().enumerate() {
            cancel.check()?;
            let archive_path = scratch.join(format!("{}-{rust_version}.tar.gz", comp.name));
            download_verified_file(&comp.url, &archive_path, Some(&comp.sha256), None)?;
            if let Some(expected_len) = comp.expected_bytes {
                let actual_len = std::fs::metadata(&archive_path)?.len();
                if actual_len != expected_len {
                    bail!(
                        "Rust component '{}' size mismatch: expected {expected_len}, got {actual_len}",
                        comp.name
                    );
                }
            }
            unpack_rust_tar_gz(&archive_path, &unpacked, cancel)?;
            let _ = std::fs::remove_file(&archive_path);
            on_progress(((idx + 1) as f32) / (total_steps as f32));
        }

        if let Some(c_spec) = spec.c_toolchain {
            cancel.check()?;
            let archive_path = scratch.join(format!("{}.zip", c_spec.dir_name));
            download_verified_file(c_spec.url, &archive_path, Some(c_spec.sha256), None)?;
            let actual_len = std::fs::metadata(&archive_path)?.len();
            if actual_len != c_spec.bytes {
                bail!(
                    "{} size mismatch: expected {}, got {actual_len}",
                    c_spec.label,
                    c_spec.bytes
                );
            }
            unpack_c_toolchain_zip(&archive_path, &unpacked, c_spec.kind, cancel)?;
            let _ = std::fs::remove_file(&archive_path);
            on_progress(1.0);
        }

        cancel.check()?;
        std::fs::write(unpacked.join(COMPLETE_MARKER), rust_version)?;
        if dir.exists() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        std::fs::rename(&unpacked, &dir)?;
        Ok(())
    })();

    let _ = std::fs::remove_dir_all(&scratch);
    install_res?;

    if !existing.is_complete() {
        bail!(
            "Managed Rust {rust_version} installation at {} is incomplete",
            dir.display()
        );
    }
    Ok(existing)
}

/// Checks system C linker & development headers required by native mod builds on Linux/macOS.
pub fn check_system_linker(target: NativeTarget) -> Result<()> {
    let cmd_ok = |program: &str, args: &[&str]| -> bool {
        Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };

    if cfg!(target_os = "macos") {
        if !cmd_ok("xcode-select", &["-p"]) {
            bail!(
                "Native mods need Apple's Command Line Tools to link on macOS. Run `xcode-select --install` in Terminal, then build again."
            );
        }
        return Ok(());
    }

    if cfg!(target_os = "linux") {
        let full = target == NativeTarget::Client;
        let cc_ok = cmd_ok("cc", &["--version"]);
        let libc_ok = cc_ok
            && cmd_ok(
                "cc",
                &["-fsyntax-only", "-x", "c", "-include", "stdint.h", "/dev/null"],
            );

        let mut missing = Vec::new();
        if !cc_ok {
            missing.push("a C compiler (`cc`)");
        }
        if cc_ok && !libc_ok {
            missing.push("C library headers (`stdint.h`)");
        }
        if full {
            let pkg_ok = cmd_ok("pkg-config", &["--version"]);
            if !pkg_ok {
                missing.push("`pkg-config`");
            }
            if !pkg_ok || !cmd_ok("pkg-config", &["--exists", "alsa"]) {
                missing.push("ALSA development files (`libasound2-dev` / `alsa-lib-devel`)");
            }
            if !pkg_ok || !cmd_ok("pkg-config", &["--exists", "libudev"]) {
                missing.push("libudev development files (`libudev-dev` / `systemd-devel`)");
            }
        }
        if missing.is_empty() {
            return Ok(());
        }

        let os_release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
        let field = |k: &str| -> String {
            os_release
                .lines()
                .find_map(|l| l.strip_prefix(k)?.strip_prefix('='))
                .map(|v| v.trim_matches('"').to_ascii_lowercase())
                .unwrap_or_default()
        };
        let id = field("ID");
        let like = field("ID_LIKE");
        let is_family = |names: &[&str]| {
            std::iter::once(id.as_str())
                .chain(like.split_whitespace())
                .any(|n| names.contains(&n))
        };

        let install_hint = if id == "nixos" {
            "On NixOS run inside a shell (`nix-shell` / `nix develop`) providing gcc, pkg-config, alsa-lib, and udev.".to_string()
        } else if is_family(&["debian", "ubuntu"]) {
            if full {
                "Run: sudo apt install build-essential pkg-config libasound2-dev libudev-dev".into()
            } else {
                "Run: sudo apt install build-essential".into()
            }
        } else if is_family(&["fedora", "rhel"]) {
            if full {
                "Run: sudo dnf install gcc pkgconf-pkg-config alsa-lib-devel systemd-devel".into()
            } else {
                "Run: sudo dnf install gcc glibc-devel".into()
            }
        } else if is_family(&["arch"]) {
            if full {
                "Run: sudo pacman -S --needed base-devel alsa-lib systemd-libs".into()
            } else {
                "Run: sudo pacman -S --needed base-devel".into()
            }
        } else {
            "Install gcc, libc headers, pkg-config, ALSA dev, and libudev dev via your package manager.".into()
        };

        bail!(
            "Native mods cannot link on Linux because system build dependencies are missing: {}. {}",
            missing.join(", "),
            install_hint
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_rust_component_paths_and_skips_manifest_in() {
        assert_eq!(
            strip_rust_component_path(Path::new("rustc-1.99.1-x86_64-unknown-linux-gnu/rustc/bin/rustc"))
                .unwrap(),
            Some(PathBuf::from("bin/rustc"))
        );
        assert_eq!(
            strip_rust_component_path(Path::new("rustc-1.99.1-x86_64-unknown-linux-gnu/rustc/manifest.in"))
                .unwrap(),
            None
        );
        assert_eq!(
            strip_rust_component_path(Path::new("rustc-1.99.1-x86_64-unknown-linux-gnu/rustc"))
                .unwrap(),
            None
        );
        assert!(
            strip_rust_component_path(Path::new("rustc-1.99.1/rustc/../../evil")).is_err()
        );
    }

    #[test]
    fn parses_channel_rust_toml_for_components() {
        let sample = r#"
manifest-version = "2"
date = "2026-10-15"

[pkg.rustc.target.x86_64-unknown-linux-gnu]
available = true
url = "https://static.rust-lang.org/dist/2026-10-15/rustc-1.99.1-x86_64-unknown-linux-gnu.tar.gz"
hash = "85e7c0e6f21636f714e2a42966011364a6cc56b6548126d32144d6ba90904966"

[pkg.cargo.target.x86_64-unknown-linux-gnu]
available = true
url = "https://static.rust-lang.org/dist/2026-10-15/cargo-1.99.1-x86_64-unknown-linux-gnu.tar.gz"
hash = "47babc028247e26577f8a1bf390b11f447ad9b7ab93f5c9a0dda078935fc149b"

[pkg.rust-std.target.x86_64-unknown-linux-gnu]
available = true
url = "https://static.rust-lang.org/dist/2026-10-15/rust-std-1.99.1-x86_64-unknown-linux-gnu.tar.gz"
hash = "d1290c05994a59c029e562cb75be1bddc6fb11a4c501e1b7b0f61d119c6cbb12"
"#;
        let comps = parse_channel_manifest_components(sample, "x86_64-unknown-linux-gnu", false).unwrap();
        assert_eq!(comps.len(), 3);
        assert_eq!(comps[0].name, "rustc");
        assert!(comps[0].url.contains("rustc-1.99.1"));
    }

    #[test]
    fn configure_command_sets_managed_paths_and_scrubs_vars() {
        let tmp = std::env::temp_dir().join(format!("sunrise-tc-cmd-{}", uuid::Uuid::new_v4()));
        let tc_dir = tmp.join("rust");
        let cargo_home = tmp.join("cargo");
        let scratch_tmp = tmp.join("tmp");
        std::fs::create_dir_all(tc_dir.join("bin")).unwrap();

        let tc = ManagedToolchain {
            dir: tc_dir.clone(),
            rust_version: PINNED_RUST_VERSION.into(),
            target: "x86_64-unknown-linux-gnu",
            c_toolchain: None,
        };
        let cmd = tc.configure_command(Path::new("cargo-sunrise-mod"), &cargo_home, &scratch_tmp);
        let envs: std::collections::HashMap<_, _> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_string_lossy().to_string(), v.map(|x| x.to_string_lossy().to_string())))
            .collect();

        assert_eq!(
            envs.get("RUSTC").and_then(|v| v.as_ref()),
            Some(&tc.rustc().to_string_lossy().to_string())
        );
        assert_eq!(
            envs.get("CARGO_HOME").and_then(|v| v.as_ref()),
            Some(&cargo_home.to_string_lossy().to_string())
        );
        assert_eq!(
            envs.get("TMPDIR").and_then(|v| v.as_ref()),
            Some(&scratch_tmp.to_string_lossy().to_string())
        );
        for removed in SCRUBBED_ENV_KEYS {
            assert_eq!(envs.get(*removed), Some(&None), "expected {removed} removed");
        }
        assert!(!is_scrubbed_env_var("CARGO_BUILD_JOBS"));
        assert!(is_scrubbed_env_var("CARGO_TARGET_DIR"));
        assert!(is_scrubbed_env_var("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER"));
        assert!(is_scrubbed_env_var("RUSTFLAGS"));
        assert_eq!(envs.get("CARGO_TARGET_DIR"), Some(&None));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
