//! Play / Home page: real process launching, live GitHub Releases fetch, and SHA-256 verified downloads.

use crate::app::{LauncherApp, Route};
use gpui::{prelude::*, *};
use gpui_kit_material::prelude::*;
use launcher_core::builds::BuildChannel;
use launcher_core::native_mods::NativeModStatus;
use launcher_core::shortcut::create_desktop_shortcut;

pub fn render(app: &LauncherApp, cx: &mut Context<LauncherApp>) -> impl IntoElement {
    let instance = app.service.selected_instance().cloned();
    let profile = app.service.active_profile().cloned();
    let is_running = app.service.active_game.is_some();

    let (inst_id, inst_name, engine_id, channel, play_time, extras_on) = match &instance {
        Some(i) => (
            i.id.clone(),
            i.name.clone(),
            i.engine.clone(),
            i.channel,
            i.formatted_play_time(),
            i.launch_options.sunrise_extras,
        ),
        None => (
            String::new(),
            "No Instance Selected".into(),
            launcher_core::EngineId::new("sunrise"),
            BuildChannel::Stable,
            "Never played".into(),
            true,
        ),
    };

    let active_build = instance
        .as_ref()
        .and_then(|i| app.service.resolve_build_for_instance(i));
    let build_label = active_build
        .as_ref()
        .map(|b| format!("{} ({})", b.version, b.channel.label()))
        .unwrap_or_else(|| "No build resolved".into());
    let resources_prepared = active_build
        .as_ref()
        .is_some_and(|b| b.prepared || b.resources_dir.as_ref().is_some_and(|d| d.is_dir()));
    let mc_install_label = app
        .detected_mc_installs
        .first()
        .map(|mc| format!("MC: {}", mc.source))
        .unwrap_or_else(|| "MC: Not detected".into());

    let player_label = profile
        .as_ref()
        .map(|p| format!("{} (Offline UUID: {})", p.username, p.offline_uuid))
        .unwrap_or_else(|| "Player (Offline)".into());

    let engine_adapter = app.service.engines.get(&engine_id);
    let supports_extras = engine_adapter
        .as_ref()
        .is_some_and(|e| e.capabilities().supports_extras_toggle);
    let supports_native = engine_adapter
        .as_ref()
        .is_some_and(|e| e.capabilities().supports_native_rust_mods);
    let engine_desc = engine_adapter
        .map(|e| format!("{} — {}", e.display_name(), e.description()))
        .unwrap_or_else(|| format!("Engine: {engine_id}"));

    let (native_chip_label, native_chip_kind, native_needs_build) = match &app.cached_native_status {
        NativeModStatus::NoNativeMods => ("Native Mods: None".to_string(), StatusKind::Neutral, false),
        NativeModStatus::UpToDate { built_mod_ids, .. } => (
            format!("Native Mods: {} Ready", built_mod_ids.len()),
            StatusKind::Success,
            false,
        ),
        NativeModStatus::NeedsBuild { enabled_mods, .. } => (
            format!("Native Mods: {} Pending Build", enabled_mods.len()),
            StatusKind::Warning,
            true,
        ),
    };

    let play_label = if is_running {
        app.tr("Stop Game")
    } else {
        app.tr("Play")
    };
    let play_disabled =
        inst_id.is_empty() || (!is_running && (app.is_downloading || app.is_building_native));

    div()
        .flex()
        .flex_col()
        .gap(rem(1.25))
        .child(
            MaterialCard::new("play-hero-card", CardVariant::Elevated).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.75))
                    .p(rem(1.25))
                    .child(page_heading("home-inst-heading", inst_name))
                    .child(supporting_info("home-engine-desc", engine_desc))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(rem(0.5))
                            .child(status_fact_chip("home-chip-engine", format!("Engine: {engine_id}"), StatusKind::Tonal))
                            .child(status_fact_chip("home-chip-build", format!("Build: {build_label}"), StatusKind::Neutral))
                            .child(status_fact_chip(
                                "home-chip-resources",
                                if resources_prepared { "Resources: Prepared" } else { "Resources: Not Prepared" },
                                if resources_prepared { StatusKind::Success } else { StatusKind::Neutral },
                            ))
                            .when(supports_native, |el| {
                                el.child(status_fact_chip(
                                    "home-chip-native",
                                    native_chip_label.clone(),
                                    native_chip_kind,
                                ))
                            })
                            .child(status_fact_chip(
                                "home-chip-mc",
                                mc_install_label,
                                if app.detected_mc_installs.is_empty() { StatusKind::Neutral } else { StatusKind::Tonal },
                            ))
                            .child(status_fact_chip("home-chip-playtime", format!("Play time: {play_time}"), StatusKind::Success))
                            .child(status_fact_chip("home-chip-offline", "Offline Mode (No Microsoft Login)", StatusKind::Neutral)),
                    )
                    .child(supporting_info("home-active-profile", format!("Active Local Profile: {player_label}")))
                    .when(app.is_building_native, |el| {
                        el.child(notice_banner(
                            "home-native-progress",
                            NoticeKind::Info,
                            app.native_build_step
                                .as_deref()
                                .unwrap_or("Building native mods...")
                                .to_string(),
                        ))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(rem(0.75))
                            .pt(rem(0.5))
                            .child(
                                MaterialButton::new("hero-play-btn")
                                    .variant(ButtonVariant::Filled)
                                    .button_size(ButtonSize::Large)
                                    .disabled(play_disabled)
                                    .on_click(cx.listener({
                                        let inst_id = inst_id.clone();
                                        move |this, _, _, cx| {
                                            if this.service.active_game.is_some() {
                                                match this.service.stop_active_game() {
                                                    Ok(()) => this.set_status("Stopped running game process.", cx),
                                                    Err(err) => this.set_status(format!("Stop failed: {err}"), cx),
                                                }
                                            } else {
                                                this.start_background_download(inst_id.clone(), true, None, cx);
                                            }
                                        }
                                    }))
                                    .child(play_label),
                            )
                            .when(app.is_building_native, |el| {
                                el.child(
                                    MaterialButton::new("hero-cancel-native-btn")
                                        .variant(ButtonVariant::Outlined)
                                        .button_size(ButtonSize::Large)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.cancel_native_build(cx);
                                        }))
                                        .child("Cancel Build"),
                                )
                            })
                            .when(!app.is_building_native && supports_native && native_needs_build, |el| {
                                let inst_for_build = inst_id.clone();
                                el.child(
                                    MaterialButton::new("hero-build-native-btn")
                                        .variant(ButtonVariant::Tonal)
                                        .button_size(ButtonSize::Large)
                                        .disabled(inst_id.is_empty() || app.is_downloading)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.start_background_native_build(
                                                inst_for_build.clone(),
                                                false,
                                                None,
                                                cx,
                                            );
                                        }))
                                        .child("Build Native Mods"),
                                )
                            })
                            .child(
                                MaterialButton::new("hero-refresh-releases-btn")
                                    .variant(ButtonVariant::Tonal)
                                    .button_size(ButtonSize::Large)
                                    .on_click(cx.listener({
                                        let inst_id = inst_id.clone();
                                        move |this, _, _, cx| {
                                            this.start_background_download(inst_id.clone(), false, None, cx);
                                        }
                                    }))
                                    .disabled(inst_id.is_empty() || app.is_downloading)
                                    .child(if app.is_downloading { "Downloading..." } else { "Download Build" }),
                            )
                            .child(
                                MaterialButton::new("hero-prepare-btn")
                                    .variant(ButtonVariant::Tonal)
                                    .button_size(ButtonSize::Large)
                                    .disabled(inst_id.is_empty() || app.is_preparing)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_background_prepare(None, cx);
                                    }))
                                    .child(if app.is_preparing { "Preparing..." } else { "Prepare Resources" }),
                            )
                            .child(
                                MaterialButton::new("hero-open-folder-btn")
                                    .variant(ButtonVariant::Outlined)
                                    .button_size(ButtonSize::Large)
                                    .disabled(inst_id.is_empty())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(inst) = this.service.selected_instance().cloned() {
                                            let _ = std::fs::create_dir_all(&inst.game_dir);
                                            match launcher_core::storage::open_path_in_file_manager(&inst.game_dir) {
                                                Ok(()) => this.set_status(
                                                    format!("Opened {}", inst.game_dir.display()),
                                                    cx,
                                                ),
                                                Err(e) => this.set_status(format!("Open folder failed: {e}"), cx),
                                            }
                                        }
                                    }))
                                    .child("Open Game Folder"),
                            )
                            .child(
                                MaterialButton::new("hero-shortcut-btn")
                                    .variant(ButtonVariant::Outlined)
                                    .button_size(ButtonSize::Large)
                                    .disabled(inst_id.is_empty())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(inst) = this.service.selected_instance().cloned() {
                                            match create_desktop_shortcut(&inst) {
                                                Ok(p) => this.set_status(
                                                    format!("Desktop shortcut created at {}", p.display()),
                                                    cx,
                                                ),
                                                Err(e) => this.set_status(format!("Shortcut error: {e}"), cx),
                                            }
                                        }
                                    }))
                                    .child("Create Shortcut"),
                            ),
                    ),
            ),
        )
        .child(
            MaterialCard::new("channel-and-extras-card", CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.75))
                    .p(rem(1.0))
                    .child(section_title("home-channel-title", "Release Channel & Engine Options"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(rem(0.5))
                            .child(
                                FilterChip::new("chan-stable", "Stable")
                                    .selected(channel == BuildChannel::Stable)
                                    .on_toggle(cx.listener(|this, _, _, cx| {
                                        if let Some(i) = this.service.instances.selected_mut() {
                                            i.channel = BuildChannel::Stable;
                                            i.pinned_version = None;
                                            let _ = this.service.save_all();
                                        }
                                        this.refresh_native_status_cache();
                                        this.last_native_check = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                FilterChip::new("chan-nightly", "Nightly")
                                    .selected(channel == BuildChannel::Nightly)
                                    .on_toggle(cx.listener(|this, _, _, cx| {
                                        if let Some(i) = this.service.instances.selected_mut() {
                                            i.channel = BuildChannel::Nightly;
                                            i.pinned_version = None;
                                            let _ = this.service.save_all();
                                        }
                                        this.refresh_native_status_cache();
                                        this.last_native_check = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                FilterChip::new("chan-dev", "Dev")
                                    .selected(channel == BuildChannel::Dev)
                                    .on_toggle(cx.listener(|this, _, _, cx| {
                                        if let Some(i) = this.service.instances.selected_mut() {
                                            i.channel = BuildChannel::Dev;
                                            i.pinned_version = None;
                                            let _ = this.service.save_all();
                                        }
                                        this.refresh_native_status_cache();
                                        this.last_native_check = None;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        MaterialSwitch::new("sunrise-extras-switch", "Sunrise Extras")
                            .show_label(true)
                            .supporting_text(if supports_extras {
                                "Enable Sunrise build extras (Sunrise engine only)"
                            } else {
                                "Not applicable to the selected engine"
                            })
                            .disabled(!supports_extras)
                            .checked(supports_extras && extras_on)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                if let Some(i) = this.service.instances.selected_mut() {
                                    i.launch_options.sunrise_extras = *on;
                                    let _ = this.service.save_all();
                                }
                                cx.notify();
                            })),
                    ),
            ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .gap(rem(0.75))
                .child(
                    MaterialButton::new("quick-mods-btn")
                        .variant(ButtonVariant::Tonal)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.route = Route::Mods;
                            this.refresh_caches_for_route();
                            this.ensure_registry_loaded_for_selected(cx);
                            this.scroll_main_to_top();
                            cx.notify();
                        }))
                        .child("Browse Mods & Packs"),
                )
                .child(
                    MaterialButton::new("quick-worlds-btn")
                        .variant(ButtonVariant::Tonal)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.route = Route::Worlds;
                            this.refresh_caches_for_route();
                            cx.notify();
                        }))
                        .child("Manage Worlds"),
                )
                .child(
                    MaterialButton::new("quick-console-btn")
                        .variant(ButtonVariant::Outlined)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.route = Route::Console;
                            cx.notify();
                        }))
                        .child("Open Console"),
                ),
        )
}
