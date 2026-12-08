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
                                    .disabled(selected_instance.is_none())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(src) = this.service.selected_instance().cloned() {
                                            let dup = Instance::new(
                                                format!("{} (Copy)", src.name),
                                                src.group.clone(),
                                                src.engine.clone(),
                                                &this.service.data_root(),
                                            );
                                            let _ = std::fs::create_dir_all(&dup.game_dir);
                                            this.service.instances.selected_instance_id = Some(dup.id.clone());
                                            this.service.instances.instances.push(dup);
                                            let _ = this.service.save_all();
                                            this.mods_page = 0;
                                            this.live_modrinth_results.clear();
                                            this.last_native_check = None;
                                            this.refresh_worlds_cache();
                                            this.refresh_installed_mods_cache();
                                            this.set_status("Duplicated selected instance.", cx);
                                        }
                                    }))
                                    .child("Duplicate"),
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
                                    .disabled(selected_instance.is_none())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let custom = this.mc_dir_input.read(cx).value().trim().to_string();
                                        let source = if !custom.is_empty() {
                                            Some(std::path::PathBuf::from(custom))
                                        } else {
                                            this.service.settings.minecraft_install_dir.clone().or_else(|| {
                                                this.detected_mc_installs.first().map(|m| m.root_dir.clone())
                                            })
                                        };
                                        match source {
                                            Some(dir) => match this.service.import_minecraft_into_selected(&dir) {
                                                Ok(n) => {
                                                    this.last_native_check = None;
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
                            .child(
                                MaterialButton::new("inst-delete-btn")
                                    .variant(ButtonVariant::Outlined)
                                    .disabled(selected_instance.is_none() || app.service.instances.instances.len() <= 1)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(id) = this.service.instances.selected_instance_id.clone() {
                                            match this.service.instance_delete(&id) {
                                                Ok(()) => {
                                                    this.mods_page = 0;
                                                    this.live_modrinth_results.clear();
                                                    this.last_native_check = None;
                                                    this.refresh_worlds_cache();
                                                    this.refresh_installed_mods_cache();
                                                    this.set_status("Deleted instance.", cx);
                                                }
                                                Err(e) => this.set_status(format!("Delete failed: {e}"), cx),
                                            }
                                        }
                                    }))
                                    .child("Delete"),
                            ),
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
                                            let path_str = this.build_path_input.read(cx).value().trim().to_string();
                                            if path_str.is_empty() {
                                                this.set_status("Enter a build archive or binary path first.", cx);
                                                return;
                                            }
                                            match this.service.import_local_build(std::path::Path::new(&path_str), &eng) {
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
                                    .on_click(cx.listener({
                                        let eng = selected_engine.clone();
                                        move |this, _, _, cx| {
                                            match this.service.refresh_engine_releases(&eng) {
                                                Ok(n) => this.set_status(format!("Refreshed {n} release(s) for {eng}."), cx),
                                                Err(e) => this.set_status(format!("Refresh failed: {e}"), cx),
                                            }
                                        }
                                    }))
                                    .child("Refresh Releases"),
                            ),
                    )
                    .child(
                        div().flex().flex_col().gap(rem(0.35)).children(
                            engine_builds.into_iter().take(6).map(|b| {
                                let ver = b.version.clone();
                                let is_pinned = selected_pinned.as_deref() == Some(ver.as_str());
                                ListItem::new(format!("build-row-{}", b.version), format!("{} ({})", b.version, b.channel.label()))
                                    .supporting(if b.installed {
                                        if b.prepared { "Installed & Prepared" } else { "Installed (resources not prepared)" }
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
                    ),
            ),
        )
}
