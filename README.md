# Sunrise Launcher MD3E

A decoupled, multi-engine Material 3 Expressive desktop launcher built with **GPUI** and [**gpui-kit-material**](https://github.com/mizorewww/gpui-kit-material), reimplementing the full feature set of [sunrise-org/sunrise-launcher](https://github.com/sunrise-org/sunrise-launcher) with:

- **Decoupled Engine Architecture** — Engine-specific logic lives behind the `EngineAdapter` trait (`crates/launcher-core`), with first-class adapters for **Sunrise** (`crates/engine-sunrise`) and **Horizon Rust** (`crates/engine-horizon`).
- **Material 3 Expressive UI** — Built on `gpui-kit` + `gpui-kit-material` (`NavigationRail`, `TopAppBar`, `MaterialCard`, `MaterialButton`, `MaterialTabs`, `ListItem`, `MaterialSwitch`, `FilterChip`, `TextField`, `LinearProgress`, dynamic `ThemeId` / `ThemeMode` / `Contrast`, and Material Symbols).
- **Zero Microsoft Login** — Completely offline-first local player profiles (`LocalProfile` with deterministic offline UUIDs and local skin library). No Microsoft OAuth, Azure MSA client IDs, Xbox Live, or Mojang auth flows.

## Workspace Layout

```text
sunrise-launcher-md3e/
├── Cargo.toml                  # Rust workspace manifest
├── crates/
│   ├── launcher-core/          # Decoupled domain types, traits, instances, mods, worlds, servers, settings, logs, CLI services
│   ├── engine-sunrise/         # Sunrise engine adapter (sunrise-org/sunrise, .smod, sunrise-prepare, sunrise-server)
│   ├── engine-horizon/         # Horizon Rust engine adapter (horizon-client, horizon-server, native Rust mods)
│   ├── launcher-cli/           # Headless CLI sharing launcher-core
│   └── launcher-ui/            # GPUI + gpui-kit-material desktop application
└── .github/workflows/ci.yml    # Workspace build & test workflow
```

## Features

- **Multi-Engine Channels & Builds**: Stable, Nightly, and Dev channels per engine, local build import (`imported-<date>-<sha>`), version pinning or auto-update per instance.
- **Instances**: Isolated game directories, groups, icons, play-time tracking, create/copy/rename/delete, `.zip` export (scrubbing logs, caches, and playerdata) & import.
- **Launch Options**: Pre-launch shell commands, wrapper commands, environment variables, Linux toggles (GameMode, MangoHud, dedicated GPU), and desktop shortcut creation/removal.
- **Mods & Packs**: Discover, Installed, Resource Packs, Shader Packs, and Data Packs via pluggable `ModProvider` traits (Sunrise registry, Modrinth packs, local `.smod` / GitHub sources).
- **Worlds**: Per-instance world list, direct launch into world, backup (`.zip`), copy, delete, and per-world data pack management.
- **Dedicated Servers**: Create, Start, Stop, Restart, live console, Overview (TPS/MSPT/RAM + Tailscale friends sharing), Players (Op/Kick/Ban/Whitelist), Settings, and Backups.
- **Local Skins**: Offline skin library (`saved-skins/<profile>/`), Classic/Slim arm model, local PNG import, and cape selection without online account services.
- **Console & Log Sharing**: Live log buffer, search, Follow tail, copy, and `mclo.gs` sharing with automatic scrubbing of home paths and player names.
- **Appearance, i18n & Relocation**: Full Material 3 Expressive theme/contrast/mode controls, 8 languages (`en`, `uk`, `fr`, `de`, `es`, `pl`, `ru`, `zh-CN`), storage cleanup, and safe data-folder relocation.

## Building

Requires Rust 1.98+ (see `gpui-kit-material` MSRV) and platform graphics dependencies (Vulkan/OpenGL on Linux, Metal on macOS, DirectX on Windows).

```bash
# Run the Material 3 Expressive GPUI launcher
cargo run -p sunrise-launcher-ui

# Run the headless CLI
cargo run -p sunrise-launcher-cli -- --help

# Run workspace unit tests
cargo test --workspace
```

## License

MIT / Apache-2.0 dual-licensed.
