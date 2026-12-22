//! Link safety verification, SHA-256/SHA-512 hashsum checks, VirusTotal links, and safe browser opening.

use anyhow::{Result, bail};
use sha2::{Digest, Sha256, Sha512};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use url::{Host, Url};

/// Trusted HTTPS hosts allowed for launcher downloads, API queries, and external links.
pub const ALLOWED_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
    "codeload.github.com",
    "raw.githubusercontent.com",
    "sunrise-org.github.io",
    "api.modrinth.com",
    "cdn.modrinth.com",
    "modrinth.com",
    "api.mclo.gs",
    "mclo.gs",
    "www.virustotal.com",
    "virustotal.com",
    "piston-meta.mojang.com",
    "piston-data.mojang.com",
    "launchermeta.mojang.com",
    "libraries.minecraft.net",
    "gitlab.com",
    "dl.playhorizon.dev",
    "playhorizon.dev",
    "horizon-rust.github.io",
    "static.rust-lang.org",
];

/// Verifies that a URL uses HTTPS, has no embedded credentials, is not a raw IPv4/IPv6 address,
/// uses standard port 443, and belongs to [`ALLOWED_HOSTS`].
pub fn verify_safe_url(raw_url: &str) -> Result<Url> {
    let parsed = Url::parse(raw_url.trim())
        .map_err(|e| anyhow::anyhow!("Invalid URL '{raw_url}': {e}"))?;

    if parsed.scheme() != "https" {
        bail!("Blocked unsafe URL scheme '{}': only HTTPS is allowed", parsed.scheme());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("Blocked URL with embedded credentials");
    }
    if parsed.port().is_some_and(|p| p != 443) {
        bail!(
            "Blocked non-standard HTTPS port: {}",
            parsed.port().unwrap_or_default()
        );
    }

    let host = match parsed.host() {
        Some(Host::Ipv4(ip)) => bail!("Blocked direct IPv4 address URL: {ip}"),
        Some(Host::Ipv6(ip)) => bail!("Blocked direct IPv6 address URL: {ip}"),
        Some(Host::Domain(domain)) => domain.to_ascii_lowercase(),
        None => bail!("Blocked URL without host"),
    };

    if host.starts_with("xn--") || host.contains(".xn--") {
        bail!("Blocked punycode/IDN host for phishing protection: {host}");
    }

    if !ALLOWED_HOSTS.iter().any(|allowed| *allowed == host) {
        bail!("Blocked untrusted host '{host}' (not in launcher allowlist)");
    }

    Ok(parsed)
}

/// Computes the lowercase hex SHA-256 hashsum of a local file by streaming it in 64 KiB chunks.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(encode_hex_lower(&hasher.finalize()))
}

/// Computes the lowercase hex SHA-512 hashsum of a local file by streaming it in 64 KiB chunks.
pub fn sha512_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha512::new();
    let mut buf = [0u8; 65_536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(encode_hex_lower(&hasher.finalize()))
}

/// Computes the lowercase hex SHA-256 digest of raw bytes.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    encode_hex_lower(&Sha256::digest(bytes))
}

/// Verifies a local file against an expected SHA-256 hex digest.
pub fn verify_sha256(path: &Path, expected_hex: &str) -> Result<String> {
    let expected = expected_hex.trim().to_ascii_lowercase();
    let actual = sha256_file(path)?;
    if actual != expected {
        bail!(
            "SHA-256 checksum mismatch for {}: expected {expected}, got {actual}",
            path.display()
        );
    }
    Ok(actual)
}

/// Verifies a local file against an expected SHA-512 hex digest.
pub fn verify_sha512(path: &Path, expected_hex: &str) -> Result<String> {
    let expected = expected_hex.trim().to_ascii_lowercase();
    let actual = sha512_file(path)?;
    if actual != expected {
        bail!(
            "SHA-512 checksum mismatch for {}: expected {expected}, got {actual}",
            path.display()
        );
    }
    Ok(actual)
}

/// Builds a verified VirusTotal file report URL from a SHA-256 file hash.
pub fn virustotal_file_url(sha256_hex: &str) -> Result<String> {
    let clean = sha256_hex.trim().to_ascii_lowercase();
    if clean.len() != 64 || !clean.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("Invalid SHA-256 hash for VirusTotal lookup: '{sha256_hex}'");
    }
    let link = format!("https://www.virustotal.com/gui/file/{clean}");
    verify_safe_url(&link)?;
    Ok(link)
}

/// Builds a verified VirusTotal URL-report link for a remote mod/pack download URL.
/// VirusTotal identifies URLs by the SHA-256 hash of the canonical URL string.
pub fn virustotal_url_report(mod_download_url: &str) -> Result<String> {
    let safe_target = verify_safe_url(mod_download_url)?;
    let url_hash = sha256_bytes(safe_target.as_str().as_bytes());
    let link = format!("https://www.virustotal.com/gui/url/{url_hash}");
    verify_safe_url(&link)?;
    Ok(link)
}

/// Opens a verified safe HTTPS URL in the user's default system browser.
pub fn open_safe_url_in_browser(raw_url: &str) -> Result<String> {
    let safe = verify_safe_url(raw_url)?;
    let url_str = safe.as_str().to_string();

    #[cfg(target_os = "linux")]
    let status = std::process::Command::new("xdg-open").arg(&url_str).spawn();

    #[cfg(target_os = "macos")]
    let status = std::process::Command::new("open").arg(&url_str).spawn();

    #[cfg(target_os = "windows")]
    let status = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", &url_str])
        .spawn();

    status.map_err(|e| anyhow::anyhow!("Failed to open browser for {url_str}: {e}"))?;
    Ok(url_str)
}

pub fn encode_hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// Pure-Rust FIPS 180-4 SHA-1 hasher for verifying Mojang/launcher manifests, libraries, and server jars.
pub struct Sha1Hasher {
    state: [u32; 5],
    len_bits: u64,
    buffer: [u8; 64],
    buf_len: usize,
}

impl Default for Sha1Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha1Hasher {
    pub fn new() -> Self {
        Self {
            state: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0],
            len_bits: 0,
            buffer: [0u8; 64],
            buf_len: 0,
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.len_bits = self.len_bits.wrapping_add((data.len() as u64) * 8);
        let mut offset = 0;

        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            if data.len() < need {
                self.buffer[self.buf_len..self.buf_len + data.len()].copy_from_slice(data);
                self.buf_len += data.len();
                return;
            }
            self.buffer[self.buf_len..64].copy_from_slice(&data[..need]);
            let block = self.buffer;
            self.compress(&block);
            self.buf_len = 0;
            offset = need;
        }

        while offset + 64 <= data.len() {
            let block: [u8; 64] = data[offset..offset + 64].try_into().unwrap_or([0u8; 64]);
            self.compress(&block);
            offset += 64;
        }

        if offset < data.len() {
            let rem = data.len() - offset;
            self.buffer[..rem].copy_from_slice(&data[offset..]);
            self.buf_len = rem;
        }
    }

    pub fn finalize(mut self) -> [u8; 20] {
        let bit_len = self.len_bits;
        self.buffer[self.buf_len] = 0x80;
        self.buf_len += 1;

        if self.buf_len > 56 {
            for b in &mut self.buffer[self.buf_len..64] {
                *b = 0;
            }
            let block = self.buffer;
            self.compress(&block);
            self.buf_len = 0;
        }

        for b in &mut self.buffer[self.buf_len..56] {
            *b = 0;
        }
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);

        let mut out = [0u8; 20];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 80];
        let (chunks, _) = block.as_chunks::<4>();
        for (i, chunk) in chunks.iter().enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let [mut a, mut b, mut c, mut d, mut e] = self.state;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
    }
}

/// Computes the lowercase hex SHA-1 digest of raw bytes.
pub fn sha1_bytes(data: &[u8]) -> String {
    let mut hasher = Sha1Hasher::new();
    hasher.update(data);
    encode_hex_lower(&hasher.finalize())
}

/// Computes the lowercase hex SHA-1 digest of a local file by streaming in 64 KiB chunks.
pub fn sha1_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha1Hasher::new();
    let mut buf = [0u8; 65_536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(encode_hex_lower(&hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_trusted_https_links() {
        assert!(verify_safe_url("https://github.com/sunrise-org/sunrise").is_ok());
        assert!(verify_safe_url("https://api.modrinth.com/v2/search?query=shaders").is_ok());
        assert!(verify_safe_url("https://www.virustotal.com/gui/file/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef").is_ok());
        assert!(verify_safe_url("https://static.rust-lang.org/dist/channel-rust-1.99.1.toml").is_ok());
    }

    #[test]
    fn blocks_unsafe_links() {
        assert!(verify_safe_url("http://github.com/sunrise-org/sunrise").is_err());
        assert!(verify_safe_url("javascript:alert(1)").is_err());
        assert!(verify_safe_url("https://evil.example.com/mod.smod").is_err());
        assert!(verify_safe_url("https://user:pass@github.com/repo").is_err());
        assert!(verify_safe_url("https://127.0.0.1/payload").is_err());
        assert!(verify_safe_url("https://[::1]/payload").is_err());
        assert!(verify_safe_url("https://github.com:8443/sunrise-org/sunrise").is_err());
    }

    #[test]
    fn generates_valid_virustotal_links() {
        let hash = sha256_bytes(b"hello mod");
        let vt_file = virustotal_file_url(&hash).unwrap();
        assert!(vt_file.starts_with("https://www.virustotal.com/gui/file/"));

        let vt_url = virustotal_url_report("https://cdn.modrinth.com/data/test/pack.zip").unwrap();
        assert!(vt_url.starts_with("https://www.virustotal.com/gui/url/"));
    }

    #[test]
    fn sha256_and_sha512_file_verification() {
        let dir = std::env::temp_dir().join(format!("sunrise-sec-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.smod");
        std::fs::write(&file, b"sunrise-mod-payload").unwrap();

        let h256 = sha256_file(&file).unwrap();
        let h512 = sha512_file(&file).unwrap();
        assert_eq!(h256.len(), 64);
        assert_eq!(h512.len(), 128);
        assert!(verify_sha256(&file, &h256).is_ok());
        assert!(verify_sha512(&file, &h512).is_ok());
        assert!(verify_sha256(&file, "0000000000000000000000000000000000000000000000000000000000000000").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_invalid_virustotal_hashes_and_punycode() {
        assert!(virustotal_file_url("not-a-hash").is_err());
        assert!(verify_safe_url("https://xn--github-fake.com/repo").is_err());
        assert!(verify_safe_url("https://github-releases.githubusercontent.com/asset.zip").is_ok());
    }

    #[test]
    fn sha1_matches_rfc3174_vectors() {
        assert_eq!(sha1_bytes(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_bytes(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1_bytes(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }
}
