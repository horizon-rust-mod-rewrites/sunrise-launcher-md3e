//! Settings page: Material 3 Expressive appearance, contrast, language, and storage cleanup.

use crate::app::LauncherApp;
use crate::theme_bridge;
use gpui::{prelude::*, *};
use gpui_kit_material::prelude::*;
use launcher_core::i18n::SUPPORTED_LANGUAGES;
use launcher_core::settings::{AppearanceMode, ContrastLevel};
use launcher_core::storage::{StorageReport, format_bytes};

pub fn render(app: &LauncherApp, cx: &mut Context<LauncherApp>) -> impl IntoElement {
    let theme_cfg = app.service.settings.theme.clone();
    let current_lang = app.service.settings.language.clone();
    let global_env_vars = app.service.settings.env_vars.clone();
    let report = &app.cached_storage_report;

    div()
        .flex()
        .flex_col()
        .gap(rem(1.25))
        .child(
            MaterialCard::new("appearance-card", CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.75))
                    .p(rem(1.0))
                    .child(section_title("set-appearance-title", "Material 3 Expressive Appearance"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(rem(0.5))
                            .child(
                                FilterChip::new("mode-light", "Light")
                                    .selected(theme_cfg.mode == AppearanceMode::Light)
                                    .on_toggle(cx.listener(|this, _, window, cx| {
                                        this.service.settings.theme.mode = AppearanceMode::Light;
                                        let _ = this.service.save_all();
                                        this.apply_current_theme(window, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                FilterChip::new("mode-dark", "Dark")
                                    .selected(theme_cfg.mode == AppearanceMode::Dark)
                                    .on_toggle(cx.listener(|this, _, window, cx| {
                                        this.service.settings.theme.mode = AppearanceMode::Dark;
                                        let _ = this.service.save_all();
                                        this.apply_current_theme(window, cx);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(rem(0.5))
                            .children(theme_bridge::PRESET_OPTIONS.iter().map(|(key, label)| {
                                let preset_key = (*key).to_string();
                                let is_selected = theme_cfg.preset.eq_ignore_ascii_case(key);
                                FilterChip::new(format!("preset-{key}"), *label)
                                    .selected(is_selected)
                                    .on_toggle(cx.listener(move |this, _, window, cx| {
                                        this.service.settings.theme.preset = preset_key.clone();
                                        let _ = this.service.save_all();
                                        this.apply_current_theme(window, cx);
                                        cx.notify();
                                    }))
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(rem(0.5))
                            .child(
                                FilterChip::new("contrast-std", "Standard Contrast")
                                    .selected(theme_cfg.contrast == ContrastLevel::Standard)
                                    .on_toggle(cx.listener(|this, _, window, cx| {
                                        this.service.settings.theme.contrast = ContrastLevel::Standard;
                                        let _ = this.service.save_all();
                                        this.apply_current_theme(window, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                FilterChip::new("contrast-med", "Medium Contrast")
                                    .selected(theme_cfg.contrast == ContrastLevel::Medium)
                                    .on_toggle(cx.listener(|this, _, window, cx| {
                                        this.service.settings.theme.contrast = ContrastLevel::Medium;
                                        let _ = this.service.save_all();
                                        this.apply_current_theme(window, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                FilterChip::new("contrast-high", "High Contrast")
                                    .selected(theme_cfg.contrast == ContrastLevel::High)
                                    .on_toggle(cx.listener(|this, _, window, cx| {
                                        this.service.settings.theme.contrast = ContrastLevel::High;
                                        let _ = this.service.save_all();
                                        this.apply_current_theme(window, cx);
                                        cx.notify();
                                    })),
                            ),
                    ),
            ),
        )
        .child(
            MaterialCard::new("language-card", CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.75))
                    .p(rem(1.0))
                    .child(section_title("set-lang-title", "Language"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(rem(0.5))
                            .children(SUPPORTED_LANGUAGES.iter().map(|(code, label)| {
                                let code_str = (*code).to_string();
                                FilterChip::new(format!("lang-{code}"), *label)
                                    .selected(current_lang == *code)
                                    .on_toggle(cx.listener(move |this, _, _, cx| {
                                        this.service.settings.language = code_str.clone();
                                        let _ = this.service.save_all();
                                        cx.notify();
                                    }))
                            })),
                    ),
            ),
        )
        .child(
            MaterialCard::new("storage-card", CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.75))
                    .p(rem(1.0))
                    .child(section_title("set-storage-title", "Storage & Data Folder"))
                    .child(supporting_info("set-data-root", format!(
                        "Data Root: {}",
                        app.service.data_root().display()
                    )))
                    .child(supporting_info("set-storage-summary", format!(
                        "Total: {} (Builds: {}, Instances: {}, Servers: {}, Native: {}, Caches: {})",
                        format_bytes(report.total_bytes()),
                        format_bytes(report.builds_bytes),
                        format_bytes(report.instances_bytes),
                        format_bytes(report.servers_bytes),
                        format_bytes(report.native_bytes),
                        format_bytes(report.caches_bytes),
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(rem(0.5))
                            .child(
                                MaterialButton::new("clear-cache-btn")
                                    .variant(ButtonVariant::Tonal)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        match StorageReport::clear_caches(&this.service.data_root()) {
                                            Ok(freed) => {
                                                this.refresh_storage_cache();
                                                this.set_status(
                                                    format!("Cleared cache: freed {}", format_bytes(freed)),
                                                    cx,
                                                );
                                            }
                                            Err(e) => this.set_status(format!("Cache clear failed: {e}"), cx),
                                        }
                                    }))
                                    .child("Clear Cached Downloads"),
                            )
                            .child(
                                MaterialButton::new("clear-native-cache-btn")
                                    .variant(ButtonVariant::Outlined)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        match StorageReport::clear_native_caches(&this.service.data_root()) {
                                            Ok(freed) => {
                                                this.refresh_storage_cache();
                                                this.refresh_native_status_cache();
                                                this.set_status(
                                                    format!("Cleared native build cache: freed {}", format_bytes(freed)),
                                                    cx,
                                                );
                                            }
                                            Err(e) => this.set_status(format!("Native cache clear failed: {e}"), cx),
                                        }
                                    }))
                                    .child("Clear Native Build Cache"),
                            )
                            .child(
                                MaterialButton::new("open-data-dir-btn")
                                    .variant(ButtonVariant::Outlined)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let root = this.service.data_root();
                                        let _ = std::fs::create_dir_all(&root);
                                        match launcher_core::storage::open_path_in_file_manager(&root) {
                                            Ok(()) => this.set_status(format!("Opened {}", root.display()), cx),
                                            Err(e) => this.set_status(format!("Open folder failed: {e}"), cx),
                                        }
                                    }))
                                    .child("Open Data Folder"),
                            )
                            .child(
                                MaterialButton::new("refresh-storage-btn")
                                    .variant(ButtonVariant::Outlined)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_storage_cache();
                                        cx.notify();
                                    }))
                                    .child("Refresh"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(rem(0.5))
                            .pt(rem(0.35))
                            .child(
                                div().w(px(280.0)).child(
                                    TextField::new("relocate-data-field", &app.relocate_input)
                                        .variant(TextFieldVariant::Outlined)
                                        .placeholder("New empty data folder path..."),
                                ),
                            )
                            .child(
                                MaterialButton::new("relocate-data-btn")
                                    .variant(ButtonVariant::Outlined)
                                    .disabled(
                                        app.service.has_running_processes()
                                            || app.is_duplicating_instance
                                            || app.is_downloading
                                            || app.is_building_native
                                            || app.is_preparing
                                            || app.is_installing_mod
                                            || app.is_importing_local_mods,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let raw = this.relocate_input.read(cx).value().to_string();
                                        let cleaned = launcher_core::mc_install::clean_user_path(&raw);
                                        if cleaned.as_os_str().is_empty() {
                                            this.set_status("Enter a destination folder path first.", cx);
                                            return;
                                        }
                                        match this.service.relocate_data_folder(&cleaned) {
                                            Ok(()) => {
                                                this.refresh_storage_cache();
                                                this.refresh_worlds_cache();
                                                this.refresh_installed_mods_cache();
                                                this.refresh_native_status_cache();
                                                this.set_status(
                                                    format!("Relocated data folder to {}", cleaned.display()),
                                                    cx,
                                                );
                                            }
                                            Err(e) => this.set_status(format!("Relocate failed: {e}"), cx),
                                        }
                                    }))
                                    .child("Relocate Data Folder"),
                            ),
                    ),
            ),
        )
        .child(
            MaterialCard::new("mc-install-settings-card", CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.75))
                    .p(rem(1.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(section_title("mc-install-title", "Minecraft Installation (.minecraft / Prism / Modrinth)"))
                            .child(
                                MaterialButton::new("mc-rescan-btn")
                                    .variant(ButtonVariant::Tonal)
                                    .button_size(ButtonSize::Small)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_mc_installs_cache();
                                        let n = this.detected_mc_installs.len();
                                        this.set_status(format!("Detected {n} Minecraft installation(s)."), cx);
                                    }))
                                    .child("Re-scan"),
                            ),
                    )
                    .child(supporting_info(
                        "mc-install-current",
                        format!(
                            "Configured path: {}",
                            app.service
                                .settings
                                .minecraft_install_dir
                                .as_ref()
                                .map(|p| p.display().to_string())
                                .unwrap_or_else(|| "Auto-detect".into())
                        ),
                    ))
                    .when_some(
                        app.service.settings.minecraft_install_dir.clone(),
                        |el, configured_dir| {
                            let resolved = launcher_core::mc_install::resolve_minecraft_base(&configured_dir);
                            el.child(supporting_info(
                                "mc-install-resolved",
                                format!("Resolved game files: {}", resolved.display()),
                            ))
                        },
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(rem(0.5))
                            .child(
                                div().w(px(300.0)).child(
                                    TextField::new("mc-dir-custom-field", &app.mc_dir_input)
                                        .variant(TextFieldVariant::Outlined)
                                        .placeholder("Custom .minecraft or instance path..."),
                                ),
                            )
                            .child(
                                MaterialButton::new("mc-dir-save-btn")
                                    .variant(ButtonVariant::Filled)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let raw = this.mc_dir_input.read(cx).value().to_string();
                                        let cleaned = launcher_core::mc_install::clean_user_path(&raw);
                                        this.service.settings.minecraft_install_dir =
                                            if cleaned.as_os_str().is_empty() {
                                                None
                                            } else {
                                                Some(cleaned)
                                            };
                                        let _ = this.service.save_all();
                                        this.refresh_mc_installs_cache();
                                        this.set_status("Updated Minecraft installation path.", cx);
                                    }))
                                    .child("Save Path"),
                            ),
                    )
                    .children(app.detected_mc_installs.iter().enumerate().map(|(idx, mc)| {
                        let root = mc.root_dir.clone();
                        let source_label = mc.source.clone();
                        let is_selected = app
                            .service
                            .settings
                            .minecraft_install_dir
                            .as_ref()
                            .is_some_and(|p| p == &mc.root_dir);
                        ListItem::new(format!("mc-detected-{idx}"), mc.source.clone())
                            .supporting(format!(
                                "{} • Versions: {}",
                                mc.root_dir.display(),
                                if mc.versions.is_empty() {
                                    "unknown".to_string()
                                } else {
                                    mc.versions.join(", ")
                                }
                            ))
                            .selected(is_selected)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.service.settings.minecraft_install_dir = Some(root.clone());
                                let _ = this.service.save_all();
                                this.set_status(format!("Selected {source_label}: {}", root.display()), cx);
                            }))
                    })),
            ),
        )
        .child(
            MaterialCard::new("env-vars-card", CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.75))
                    .p(rem(1.0))
                    .child(section_title("set-env-title", "Launch Environment Variables"))
                    .child(supporting_info(
                        "set-env-desc",
                        "Applied to all launched game clients and dedicated servers. Accepts KEY=VALUE, RUST_LOG = \"debug\", or Nushell $env.RUST_BACKTRACE = \"1\".",
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(rem(0.5))
                            .child(
                                FilterChip::new("env-preset-rust-log-debug", "RUST_LOG=debug")
                                    .selected(
                                        global_env_vars.get("RUST_LOG").map(String::as_str)
                                            == Some("debug"),
                                    )
                                    .on_toggle(cx.listener(|this, _, _, cx| {
                                        if this
                                            .service
                                            .settings
                                            .env_vars
                                            .get("RUST_LOG")
                                            .map(String::as_str)
                                            == Some("debug")
                                        {
                                            this.service.settings.env_vars.remove("RUST_LOG");
                                            this.set_status("Removed RUST_LOG.", cx);
                                        } else {
                                            this.service
                                                .settings
                                                .env_vars
                                                .insert("RUST_LOG".into(), "debug".into());
                                            this.set_status("Set RUST_LOG=debug.", cx);
                                        }
                                        let _ = this.service.save_all();
                                    })),
                            )
                            .child(
                                FilterChip::new("env-preset-rust-log-trace", "RUST_LOG=trace")
                                    .selected(
                                        global_env_vars.get("RUST_LOG").map(String::as_str)
                                            == Some("trace"),
                                    )
                                    .on_toggle(cx.listener(|this, _, _, cx| {
                                        if this
                                            .service
                                            .settings
                                            .env_vars
                                            .get("RUST_LOG")
                                            .map(String::as_str)
                                            == Some("trace")
                                        {
                                            this.service.settings.env_vars.remove("RUST_LOG");
                                            this.set_status("Removed RUST_LOG.", cx);
                                        } else {
                                            this.service
                                                .settings
                                                .env_vars
                                                .insert("RUST_LOG".into(), "trace".into());
                                            this.set_status("Set RUST_LOG=trace.", cx);
                                        }
                                        let _ = this.service.save_all();
                                    })),
                            )
                            .child(
                                FilterChip::new("env-preset-backtrace-1", "RUST_BACKTRACE=1")
                                    .selected(
                                        global_env_vars.get("RUST_BACKTRACE").map(String::as_str)
                                            == Some("1"),
                                    )
                                    .on_toggle(cx.listener(|this, _, _, cx| {
                                        if this
                                            .service
                                            .settings
                                            .env_vars
                                            .get("RUST_BACKTRACE")
                                            .map(String::as_str)
                                            == Some("1")
                                        {
                                            this.service.settings.env_vars.remove("RUST_BACKTRACE");
                                            this.set_status("Removed RUST_BACKTRACE.", cx);
                                        } else {
                                            this.service
                                                .settings
                                                .env_vars
                                                .insert("RUST_BACKTRACE".into(), "1".into());
                                            this.set_status("Set RUST_BACKTRACE=1.", cx);
                                        }
                                        let _ = this.service.save_all();
                                    })),
                            )
                            .child(
                                FilterChip::new("env-preset-backtrace-full", "RUST_BACKTRACE=full")
                                    .selected(
                                        global_env_vars.get("RUST_BACKTRACE").map(String::as_str)
                                            == Some("full"),
                                    )
                                    .on_toggle(cx.listener(|this, _, _, cx| {
                                        if this
                                            .service
                                            .settings
                                            .env_vars
                                            .get("RUST_BACKTRACE")
                                            .map(String::as_str)
                                            == Some("full")
                                        {
                                            this.service.settings.env_vars.remove("RUST_BACKTRACE");
                                            this.set_status("Removed RUST_BACKTRACE.", cx);
                                        } else {
                                            this.service
                                                .settings
                                                .env_vars
                                                .insert("RUST_BACKTRACE".into(), "full".into());
                                            this.set_status("Set RUST_BACKTRACE=full.", cx);
                                        }
                                        let _ = this.service.save_all();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(rem(0.5))
                            .child(
                                div().w(px(340.0)).child(
                                    TextField::new("global-env-field", &app.global_env_input)
                                        .variant(TextFieldVariant::Outlined)
                                        .placeholder("RUST_LOG = \"debug\" or $env.RUST_BACKTRACE = \"1\"..."),
                                ),
                            )
                            .child(
                                MaterialButton::new("global-env-add-btn")
                                    .variant(ButtonVariant::Filled)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let raw = this.global_env_input.read(cx).value().to_string();
                                        match launcher_core::settings::parse_env_assignments(&raw) {
                                            Ok(entries) => {
                                                let count = entries.len();
                                                for (k, v) in entries {
                                                    this.service.settings.env_vars.insert(k, v);
                                                }
                                                let _ = this.service.save_all();
                                                this.set_status(
                                                    format!("Saved {count} environment variable(s)."),
                                                    cx,
                                                );
                                            }
                                            Err(e) => this.set_status(format!("{e}"), cx),
                                        }
                                    }))
                                    .child("Add / Set"),
                            )
                            .when(!global_env_vars.is_empty(), |el| {
                                el.child(
                                    MaterialButton::new("global-env-clear-btn")
                                        .variant(ButtonVariant::Outlined)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.service.settings.env_vars.clear();
                                            let _ = this.service.save_all();
                                            this.set_status("Cleared all global environment variables.", cx);
                                        }))
                                        .child("Clear All"),
                                )
                            }),
                    )
                    .when(global_env_vars.is_empty(), |el| {
                        el.child(supporting_info(
                            "set-env-empty",
                            "No global environment variables configured.",
                        ))
                    })
                    .children(global_env_vars.iter().enumerate().map(|(idx, (k, v))| {
                        let key_to_remove = k.clone();
                        ListItem::new(format!("global-env-row-{idx}"), format!("{k}={v}"))
                            .supporting("Click to remove")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.service.settings.env_vars.remove(&key_to_remove);
                                let _ = this.service.save_all();
                                this.set_status(
                                    format!("Removed environment variable {key_to_remove}."),
                                    cx,
                                );
                            }))
                    })),
            ),
        )
        .child(
            MaterialCard::new("launcher-behavior-card", CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.5))
                    .p(rem(1.0))
                    .child(section_title("launcher-behavior-title", "Launcher Behavior"))
                    .child(
                        MaterialSwitch::new("opt-close-on-launch", "Close Launcher on Play")
                            .show_label(true)
                            .checked(app.service.settings.close_launcher_on_play)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                this.service.settings.close_launcher_on_play = *on;
                                let _ = this.service.save_all();
                                cx.notify();
                            })),
                    ),
            ),
        )
        .child(
            MaterialCard::new("launcher-self-update-card", CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.75))
                    .p(rem(1.0))
                    .child(section_title("launcher-update-title", "Launcher Updates"))
                    .child(supporting_info(
                        "launcher-update-desc",
                        app.launcher_update_status.as_deref().unwrap_or(
                            "Check GitHub Releases for a newer build, then update and restart when ready.",
                        ),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(rem(0.5))
                            .child(
                                div().w(px(300.0)).child(
                                    TextField::new("github-token-field", &app.github_token_input)
                                        .variant(TextFieldVariant::Outlined)
                                        .placeholder("Optional GitHub token (for private repo)..."),
                                ),
                            )
                            .child(
                                MaterialButton::new("github-token-save-btn")
                                    .variant(ButtonVariant::Outlined)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let raw = this
                                            .github_token_input
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_string();
                                        this.service.settings.github_token = if raw.is_empty() {
                                            None
                                        } else {
                                            Some(raw)
                                        };
                                        let _ = this.service.save_all();
                                        this.set_status("Saved GitHub update token.", cx);
                                    }))
                                    .child("Save Token"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(rem(0.5))
                            .child(
                                MaterialButton::new("launcher-check-update-btn")
                                    .variant(ButtonVariant::Outlined)
                                    .disabled(
                                        app.is_checking_launcher_update || app.is_updating_launcher,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_background_check_launcher_update(cx);
                                    }))
                                    .child(if app.is_checking_launcher_update {
                                        "Checking..."
                                    } else {
                                        "Check for Updates"
                                    }),
                            )
                            .child(
                                MaterialButton::new("launcher-self-update-btn")
                                    .variant(ButtonVariant::Filled)
                                    .disabled(
                                        app.available_launcher_update.is_none()
                                            || app.is_checking_launcher_update
                                            || app.is_updating_launcher,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_background_install_launcher_update(cx);
                                    }))
                                    .child(if app.is_updating_launcher {
                                        "Updating Launcher..."
                                    } else {
                                        "Update & Restart Launcher"
                                    }),
                            ),
                    ),
            ),
        )
}
