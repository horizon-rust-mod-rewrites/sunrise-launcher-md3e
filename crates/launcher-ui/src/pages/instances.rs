//! Instances page: multi-engine filtering (Sunrise / Horizon Rust), creation, Linux launch tools.

use crate::app::LauncherApp;
use gpui::{prelude::*, *};
use gpui_kit_material::prelude::*;
use launcher_core::engine::EngineId;
use launcher_core::instance::Instance;

pub fn render(app: &LauncherApp, cx: &mut Context<LauncherApp>) -> impl IntoElement {
    let selected_id = app.service.instances.selected_instance_id.clone();
    let filter = app.engine_filter.clone();

    let visible_instances: Vec<Instance> = app
        .service
        .instances
        .instances
        .iter()
        .filter(|i| filter.as_ref().is_none_or(|f| &i.engine == f))
        .cloned()
        .collect();

    let selected_instance = app.service.selected_instance().cloned();
    let selected_linux_tools = selected_instance
        .as_ref()
        .map(|i| i.launch_options.linux_tools.clone())
        .unwrap_or_default();
    let mut selected_env_vars: Vec<(String, String)> = selected_instance
        .as_ref()
        .map(|i| {
            i.launch_options
                .env_vars
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default();
    selected_env_vars.sort_by(|a, b| a.0.cmp(&b.0));
    let selected_engine = selected_instance
        .as_ref()
        .map(|i| i.engine.clone())
        .unwrap_or_else(|| EngineId::new("sunrise"));
    let selected_pinned = selected_instance
        .as_ref()
        .and_then(|i| i.pinned_version.clone());
    let engine_builds: Vec<_> = app
        .service
        .builds
        .builds
        .iter()
        .filter(|b| b.engine == selected_engine)
        .cloned()
        .collect();

    div()
        .flex()
        .flex_col()
        .gap(rem(1.0))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(rem(0.75))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(rem(0.5))
                        .child(
                            FilterChip::new("filter-all", "All Engines")
                                .selected(filter.is_none())
                                .on_toggle(cx.listener(|this, _, _, cx| {
                                    this.engine_filter = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            FilterChip::new("filter-sunrise", "Sunrise")
                                .selected(filter.as_ref().is_some_and(|e| e.as_str() == "sunrise"))
                                .on_toggle(cx.listener(|this, _, _, cx| {
                                    this.engine_filter = Some(EngineId::new("sunrise"));
                                    cx.notify();
                                })),
                        )
                        .child(
                            FilterChip::new("filter-horizon", "Horizon Rust")
                                .selected(filter.as_ref().is_some_and(|e| e.as_str() == "horizon"))
                                .on_toggle(cx.listener(|this, _, _, cx| {
                                    this.engine_filter = Some(EngineId::new("horizon"));
                                    cx.notify();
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
                            div().w(px(210.0)).child(
                                TextField::new("inst-name-field", &app.instance_name_input)
                                    .variant(TextFieldVariant::Outlined)
                                    .placeholder("Custom instance name..."),
                            ),
                        )
                        .child(
                            MaterialButton::new("new-sunrise-inst")
                                .variant(ButtonVariant::Filled)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let count = this.service.instances.instances.len() + 1;
                                    let custom = this.instance_name_input.read(cx).value().trim().to_string();
                                    let name = if custom.is_empty() {
                                        format!("Sunrise Instance {count}")
                                    } else {
                                        custom
                                    };
                                    let inst = Instance::new(
                                        name,
                                        "Default",
                                        EngineId::new("sunrise"),
                                        &this.service.data_root(),
                                    );
                                    let _ = std::fs::create_dir_all(&inst.game_dir);
                                    this.service.instances.selected_instance_id = Some(inst.id.clone());
                                    this.service.instances.instances.push(inst);
                                    let _ = this.service.save_all();
                                    this.mods_page = 0;
                                    this.live_modrinth_results.clear();
                                    this.last_native_check = None;
                                    this.refresh_worlds_cache();
                                    this.refresh_installed_mods_cache();
                                    this.set_status("Created new Sunrise instance.", cx);
                                }))
                                .child("+ Sunrise Instance"),
                        )
                        .child(
                            MaterialButton::new("new-horizon-inst")
                                .variant(ButtonVariant::Tonal)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let count = this.service.instances.instances.len() + 1;
                                    let custom = this.instance_name_input.read(cx).value().trim().to_string();
                                    let name = if custom.is_empty() {
                                        format!("Horizon Rust {count}")
                                    } else {
                                        custom
                                    };
                                    let inst = Instance::new(
                                        name,
                                        "Horizon",
                                        EngineId::new("horizon"),
                                        &this.service.data_root(),
                                    );
                                    let _ = std::fs::create_dir_all(&inst.game_dir);
                                    this.service.instances.selected_instance_id = Some(inst.id.clone());
                                    this.service.instances.instances.push(inst);
                                    let _ = this.service.save_all();
                                    this.mods_page = 0;
                                    this.live_modrinth_results.clear();
                                    this.last_native_check = None;
                                    this.refresh_worlds_cache();
                                    this.refresh_installed_mods_cache();
                                    this.set_status("Created new Horizon Rust instance.", cx);
                                }))
                                .child("+ Horizon Rust Instance"),
                        ),
                ),
        )
        .child(
            div().flex().flex_col().gap(rem(0.5)).children(
                visible_instances.into_iter().map(|inst| {
                    let is_selected = selected_id.as_deref() == Some(inst.id.as_str());
                    let id_for_click = inst.id.clone();
                    ListItem::new(format!("inst-row-{}", inst.id), inst.name.clone())
                        .overline(format!("{} • {}", inst.engine.as_str().to_uppercase(), inst.group))
                        .supporting(format!(
                            "Channel: {} • Play time: {} • {}",
                            inst.channel.label(),
                            inst.formatted_play_time(),
                            inst.game_dir.display()
                        ))
                        .selected(is_selected)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.service.instances.selected_instance_id = Some(id_for_click.clone());
                            let _ = this.service.save_all();
                            this.mods_page = 0;
                            this.live_modrinth_results.clear();
                            this.last_native_check = None;
                            this.refresh_worlds_cache();
                            this.refresh_installed_mods_cache();
                            cx.notify();
                        }))
                }),
            ),
        )
        .child(
            MaterialCard::new("inst-actions-card", CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.75))
                    .p(rem(1.0))
                    .child(section_title("inst-actions-title", "Selected Instance Actions & Import"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(rem(0.5))
                            .child(
                                MaterialButton::new("inst-rename-btn")
                                    .variant(ButtonVariant::Tonal)
                                    .disabled(selected_instance.is_none())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let new_name = this.instance_name_input.read(cx).value().trim().to_string();
                                        if let Some(id) = this.service.instances.selected_instance_id.clone() {
                                            match this.service.instance_rename(&id, &new_name) {
                                                Ok(()) => this.set_status(format!("Renamed instance to '{new_name}'"), cx),
                                                Err(e) => this.set_status(format!("Rename failed: {e}"), cx),
                                            }
                                        }
                                    }))
                                    .child("Rename"),
                            )
                            .child(
                                MaterialButton::new("inst-dup-btn")
                                    .variant(ButtonVariant::Outlined)
                                    .disabled(
                                        selected_instance.is_none() || app.is_duplicating_instance,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(src) = this.service.selected_instance().cloned() {
                                            this.start_background_instance_duplicate(src.id, cx);
                                        }
                                    }))
                                    .child(if app.is_duplicating_instance {
                                        "Duplicating..."
                                    } else {
                                        "Duplicate"
                                    }),
                            )
                            .child(
                                MaterialButton::new("inst-export-btn")
                                    .variant(ButtonVariant::Outlined)
                                    .disabled(selected_instance.is_none())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(inst) = this.service.selected_instance().cloned() {
                                            let out = this.service.data_root().join(format!("{}.zip", inst.id));
                                            match this.service.instances.export_instance(&inst.id, &out) {
                                                Ok(n) => this.set_status(format!("Exported {n} file(s) to {}", out.display()), cx),
                                                Err(e) => this.set_status(format!("Export failed: {e}"), cx),
                                            }
                                        }
                                    }))
                                    .child("Export .zip"),
                            )
                            .child(
                                MaterialButton::new("inst-open-dir-btn")
                                    .variant(ButtonVariant::Outlined)
                                    .disabled(selected_instance.is_none())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(inst) = this.service.selected_instance().cloned() {
                                            let _ = std::fs::create_dir_all(&inst.game_dir);
                                            match launcher_core::storage::open_path_in_file_manager(&inst.game_dir) {
                                                Ok(()) => this.set_status(format!("Opened {}", inst.game_dir.display()), cx),
                                                Err(e) => this.set_status(format!("Open folder failed: {e}"), cx),
                                            }
                                        }
                                    }))
                                    .child("Open Folder"),
                            )
                            .child(
                                MaterialButton::new("inst-import-mc-btn")
                                    .variant(ButtonVariant::Tonal)
                                    .disabled(
                                        selected_instance.is_none() || app.is_mod_mutation_busy(),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.is_mod_mutation_busy() {
                                            this.set_status(
                                                "Wait for active mod/native operations to finish first.",
                                                cx,
                                            );
                                            return;
                                        }
                                        let raw = this.mc_dir_input.read(cx).value().to_string();
                                        let cleaned = launcher_core::mc_install::clean_user_path(&raw);
                                        let source = if !cleaned.as_os_str().is_empty() {
                                            Some(cleaned)
                                        } else {
                                            this.service.settings.minecraft_install_dir.clone().or_else(|| {
                                                this.detected_mc_installs.first().map(|m| m.root_dir.clone())
                                            })
                                        };
                                        match source {
                                            Some(dir) => match this.service.import_minecraft_into_selected(&dir) {
                                                Ok(n) => {
                                                    this.bump_mod_mutation_generation();
                                                    this.refresh_worlds_cache();
                                                    this.refresh_installed_mods_cache();
                                                    this.set_status(format!("Imported {n} file(s) from {}", dir.display()), cx);
                                                }
                                                Err(e) => this.set_status(format!("Import failed: {e}"), cx),
                                            },
                                            None => this.set_status("No Minecraft folder detected or configured.", cx),
                                        }
                                    }))
                                    .child("Import from .minecraft"),
                            )
                            .child({
                                let delete_blocked = selected_instance
                                    .as_ref()
                                    .is_none_or(|inst| app.is_instance_busy_for_delete(&inst.id));
                                MaterialButton::new("inst-delete-btn")
                                    .variant(ButtonVariant::Outlined)
                                    .disabled(
                                        delete_blocked
                                            || app.service.instances.instances.len() <= 1,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(id) =
                                            this.service.instances.selected_instance_id.clone()
                                        {
                                            if this.is_instance_busy_for_delete(&id) {
                                                this.set_status(
                                                    "Cannot delete an instance while a mod import or background task is running.",
                                                    cx,
                                                );
                                                return;
                                            }
                                            match this.service.instance_delete(&id) {
                                                Ok(()) => {
                                                    this.mods_page = 0;
                                                    this.live_modrinth_results.clear();
                                                    this.bump_mod_mutation_generation();
                                                    this.refresh_worlds_cache();
                                                    this.refresh_installed_mods_cache();
                                                    this.set_status("Deleted instance.", cx);
                                                }
                                                Err(e) => {
                                                    this.set_status(format!("Delete failed: {e}"), cx)
                                                }
                                            }
                                        }
                                    }))
                                    .child("Delete")
                            }),
                    ),
            ),
        )
        .child(
            MaterialCard::new("inst-builds-card", CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.75))
                    .p(rem(1.0))
                    .child(section_title("inst-builds-title", format!("Engine Builds ({selected_engine})")))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(rem(0.5))
                            .child(
                                div().w(px(280.0)).child(
                                    TextField::new("inst-build-path-field", &app.build_path_input)
                                        .variant(TextFieldVariant::Outlined)
                                        .placeholder("Path to local .zip / .tar.gz / binary..."),
                                ),
                            )
                            .child(
                                MaterialButton::new("inst-import-build-btn")
                                    .variant(ButtonVariant::Tonal)
                                    .on_click(cx.listener({
                                        let eng = selected_engine.clone();
                                        move |this, _, _, cx| {
                                            let raw = this.build_path_input.read(cx).value().to_string();
                                            let cleaned = launcher_core::mc_install::clean_user_path(&raw);
                                            if cleaned.as_os_str().is_empty() {
                                                this.set_status("Enter a build archive or binary path first.", cx);
                                                return;
                                            }
                                            match this.service.import_local_build(&cleaned, &eng) {
                                                Ok(b) => {
                                                    this.last_native_check = None;
                                                    this.refresh_native_status_cache();
                                                    this.set_status(format!("Imported local build {}", b.version), cx);
                                                }
                                                Err(e) => this.set_status(format!("Import build failed: {e}"), cx),
                                            }
                                        }
                                    }))
                                    .child("Import Local Build"),
                            )
                            .child(
                                MaterialButton::new("inst-refresh-releases-btn")
                                    .variant(ButtonVariant::Outlined)
                                    .disabled(app.is_refreshing_releases)
                                    .on_click(cx.listener({
                                        let eng = selected_engine.clone();
                                        move |this, _, _, cx| {
                                            this.start_background_refresh_releases(eng.clone(), cx);
                                        }
                                    }))
                                    .child(if app.is_refreshing_releases {
                                        "Refreshing..."
                                    } else {
                                        "Refresh Releases"
                                    }),
                            ),
                    )
                    .child(
                        div().flex().flex_col().gap(rem(0.35)).children(
                            engine_builds.into_iter().take(6).map(|b| {
                                let ver = b.version.clone();
                                let is_pinned = selected_pinned.as_deref() == Some(ver.as_str());
                                let is_prepared = app.service.has_prepared_resources(&b);
                                ListItem::new(format!("build-row-{}", b.version), format!("{} ({})", b.version, b.channel.label()))
                                    .supporting(if b.installed {
                                        if is_prepared { "Installed & Prepared" } else { "Installed (resources not prepared)" }
                                    } else {
                                        "Available for download"
                                    })
                                    .selected(is_pinned)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(inst) = this.service.instances.selected_mut() {
                                            inst.pinned_version = Some(ver.clone());
                                            let _ = this.service.save_all();
                                            this.last_native_check = None;
                                            this.refresh_native_status_cache();
                                            this.set_status(format!("Pinned version {ver}"), cx);
                                        }
                                    }))
                            }),
                        ),
                    ),
            ),
        )
        .child(
            MaterialCard::new("linux-launch-tools-card", CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.5))
                    .p(rem(1.0))
                    .child(section_title("inst-launch-opts-title", "Selected Instance Launch Options"))
                    .child(
                        MaterialSwitch::new("opt-gamemode", "GameMode (gamemoderun)")
                            .show_label(true)
                            .checked(selected_linux_tools.gamemode)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                if let Some(i) = this.service.instances.selected_mut() {
                                    i.launch_options.linux_tools.gamemode = *on;
                                    let _ = this.service.save_all();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        MaterialSwitch::new("opt-mangohud", "MangoHud Overlay (mangohud)")
                            .show_label(true)
                            .checked(selected_linux_tools.mangohud)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                if let Some(i) = this.service.instances.selected_mut() {
                                    i.launch_options.linux_tools.mangohud = *on;
                                    let _ = this.service.save_all();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        MaterialSwitch::new("opt-dgpu", "Dedicated Graphics Card (DRI_PRIME / NVIDIA Offload)")
                            .show_label(true)
                            .checked(selected_linux_tools.dedicated_gpu)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                if let Some(i) = this.service.instances.selected_mut() {
                                    i.launch_options.linux_tools.dedicated_gpu = *on;
                                    let _ = this.service.save_all();
                                }
                                cx.notify();
                            })),
                    )
                    .child(section_title(
                        "inst-env-title",
                        "Instance Environment Overrides",
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(rem(0.5))
                            .child(
                                FilterChip::new("inst-env-rust-log-debug", "RUST_LOG=debug")
                                    .selected(
                                        selected_env_vars
                                            .iter()
                                            .any(|(k, v)| k == "RUST_LOG" && v == "debug"),
                                    )
                                    .on_toggle(cx.listener(|this, _, _, cx| {
                                        if let Some(i) = this.service.instances.selected_mut() {
                                            if i.launch_options
                                                .env_vars
                                                .get("RUST_LOG")
                                                .map(String::as_str)
                                                == Some("debug")
                                            {
                                                i.launch_options.env_vars.remove("RUST_LOG");
                                            } else {
                                                i.launch_options
                                                    .env_vars
                                                    .insert("RUST_LOG".into(), "debug".into());
                                            }
                                            let _ = this.service.save_all();
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                FilterChip::new("inst-env-backtrace-1", "RUST_BACKTRACE=1")
                                    .selected(
                                        selected_env_vars
                                            .iter()
                                            .any(|(k, v)| k == "RUST_BACKTRACE" && v == "1"),
                                    )
                                    .on_toggle(cx.listener(|this, _, _, cx| {
                                        if let Some(i) = this.service.instances.selected_mut() {
                                            if i.launch_options
                                                .env_vars
                                                .get("RUST_BACKTRACE")
                                                .map(String::as_str)
                                                == Some("1")
                                            {
                                                i.launch_options.env_vars.remove("RUST_BACKTRACE");
                                            } else {
                                                i.launch_options
                                                    .env_vars
                                                    .insert("RUST_BACKTRACE".into(), "1".into());
                                            }
                                            let _ = this.service.save_all();
                                        }
                                        cx.notify();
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
                                div().w(px(320.0)).child(
                                    TextField::new("inst-env-field", &app.instance_env_input)
                                        .variant(TextFieldVariant::Outlined)
                                        .placeholder("RUST_LOG = \"debug\" or $env.RUST_BACKTRACE = \"1\"..."),
                                ),
                            )
                            .child(
                                MaterialButton::new("inst-env-add-btn")
                                    .variant(ButtonVariant::Tonal)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let raw = this.instance_env_input.read(cx).value().to_string();
                                        match launcher_core::settings::parse_env_assignments(&raw) {
                                            Ok(entries) => {
                                                let count = entries.len();
                                                if let Some(i) = this.service.instances.selected_mut() {
                                                    for (k, v) in entries {
                                                        i.launch_options.env_vars.insert(k, v);
                                                    }
                                                    let _ = this.service.save_all();
                                                    this.set_status(
                                                        format!("Saved {count} instance env override(s)."),
                                                        cx,
                                                    );
                                                } else {
                                                    this.set_status("No instance selected.", cx);
                                                }
                                            }
                                            Err(e) => this.set_status(format!("{e}"), cx),
                                        }
                                    }))
                                    .child("Add / Set"),
                            ),
                    )
                    .children(selected_env_vars.into_iter().enumerate().map(|(idx, (k, v))| {
                        let key_to_remove = k.clone();
                        ListItem::new(format!("inst-env-row-{idx}"), format!("{k}={v}"))
                            .supporting("Instance override • Click to remove")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(i) = this.service.instances.selected_mut() {
                                    i.launch_options.env_vars.remove(&key_to_remove);
                                    let _ = this.service.save_all();
                                    this.set_status(
                                        format!("Removed instance env override {key_to_remove}."),
                                        cx,
                                    );
                                }
                            }))
                    })),
            ),
        )
}
