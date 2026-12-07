# Sunrise Launcher MD3E

A decoupled, multi-engine Material 3 Expressive desktop launcher built with **GPUI** and [**gpui-kit-material**](https://github.com/mizorewww/gpui-kit-material), reimplementing [sunrise-org/sunrise-launcher](https://github.com/sunrise-org/sunrise-launcher) with:

- **Decoupled Engine Architecture** — Engine-specific logic lives behind the `EngineAdapter` trait (`crates/launcher-core`), with first-class adapters for **Sunrise** (`crates/engine-sunrise`) and **Horizon Rust** (`crates/engine-horizon`).
- **Material 3 Expressive UI** — Built on `gpui-kit` + `gpui-kit-material` (`NavigationRail`, `TopAppBar`, `MaterialCard`, `MaterialButton`, `MaterialTabs`, `ListItem`, `MaterialSwitch`, `FilterChip`, dynamic light/dark/contrast themes, and Material Symbols).
- **Zero Microsoft Login** — Completely offline-first local player profiles (`LocalProfile` with deterministic offline UUIDs and local skin library). No Microsoft OAuth, Azure MSA client IDs, Xbox Live, or Mojang auth flows.
- **Built-In Link Safety, Hashsum Checks & VirusTotal Scans** —
  - Every external URL and HTTP redirect is verified by `launcher_core::security::verify_safe_url` (HTTPS-only, no credentials/IP literals/punycode, strict allowlist of trusted hosts: GitHub, Modrinth, mclo.gs, VirusTotal).
  - Automatic **SHA-256** and **SHA-512** checksum verification on downloaded builds/mods (mismatched files are deleted immediately), plus a **Verify Hashsum** button on every mod card and `sunrise-launcher-cli verify-hash`.
  - One-click **Scan on VirusTotal** button on every mod/pack card (opens `https://www.virustotal.com/gui/file/<sha256>` for local/hashed files or `https://www.virustotal.com/gui/url/<sha256_of_url>` for remote entries) and `sunrise-launcher-cli virustotal <file> --open`.
- **Live HTTP Clients & Process Runner** —
  - Live GitHub Releases fetching, Modrinth resource/shader/data pack search, and privacy-scrubbed `mclo.gs` log uploads.
  - Real child-process launching for `sunrise-client` / `horizon-client` (with pre-launch commands and Linux `gamemoderun`/`mangohud`/dGPU wrappers) streaming `stdout`/`stderr` directly into the Console page.

## Workspace Layout

```text
sunrise-launcher-md3e/
├── Cargo.toml                  # Rust workspace manifest
├── crates/
│   ├── launcher-core/          # Decoupled domain, security (URL allowlist, SHA-256/512, VirusTotal), live HTTP, process runner
│   ├── engine-sunrise/         # Sunrise engine adapter (sunrise-org/sunrise, .smod, sunrise-prepare, sunrise-server)
│   ├── engine-horizon/         # Horizon Rust engine adapter (horizon-client, horizon-server, native Rust mods)
│   ├── launcher-cli/           # Headless CLI sharing launcher-core
│   └── launcher-ui/            # GPUI + gpui-kit-material desktop application
└── .github/workflows/ci.yml    # Workspace build & test workflow
```

## Building & Testing

```bash
# Run unit tests (including URL safety, VirusTotal links, offline UUIDs, and log scrubbing)
cargo test -p launcher-core -p engine-sunrise -p engine-horizon -p sunrise-launcher-cli

# Run the Material 3 Expressive GPUI launcher
cargo run -p sunrise-launcher-ui

# Run the headless CLI
cargo run -p sunrise-launcher-cli -- --help
```

## License

MIT / Apache-2.0 dual-licensed.
