//! Play / Home page: real process launching, live GitHub Releases fetch, and SHA-256 verified downloads.

use crate::app::{LauncherApp, Route};
use gpui::{prelude::*, *};
use gpui_kit_material::prelude::*;
use launcher_core::builds::BuildChannel;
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

    let build_label = instance
        .as_ref()
        .and_then(|i| app.service.resolve_build_for_instance(i))
        .map(|b| format!("{} ({})", b.version, b.channel.label()))
        .unwrap_or_else(|| "No build resolved".into());

    let player_label = profile
        .as_ref()
        .map(|p| format!("{} (Offline UUID: {})", p.username, p.offline_uuid))
        .unwrap_or_else(|| "Player (Offline)".into());

    let engine_desc = app
        .service
        .engines
        .get(&engine_id)
        .map(|e| format!("{} — {}", e.display_name(), e.description()))
        .unwrap_or_else(|| format!("Engine: {engine_id}"));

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
                            .child(status_fact_chip("home-chip-playtime", format!("Play time: {play_time}"), StatusKind::Success))
                            .child(status_fact_chip("home-chip-offline", "Offline Mode (No Microsoft Login)", StatusKind::Neutral)),
                    )
                    .child(supporting_info("home-active-profile", format!("Active Local Profile: {player_label}")))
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
                                    .on_click(cx.listener({
                                        let inst_id = inst_id.clone();
                                        move |this, _, _, cx| {
                                            if this.service.active_game.is_some() {
                                                match this.service.stop_active_game() {
                                                    Ok(()) => this.set_status("Stopped running game process.", cx),
                                                    Err(err) => this.set_status(format!("Stop failed: {err}"), cx),
                                                }
                                            } else {
                                                match this.service.launch_instance(&inst_id, None) {
                                                    Ok(()) => this.set_status(
                                                        "Game process started! Live output is streaming to Console.",
                                                        cx,
                                                    ),
                                                    Err(err) => this.set_status(format!("{err}"), cx),
                                                }
                                            }
                                        }
                                    }))
                                    .child(if is_running { "Stop Game" } else { "Play" }),
                            )
                            .child(
                                MaterialButton::new("hero-refresh-releases-btn")
                                    .variant(ButtonVariant::Tonal)
                                    .button_size(ButtonSize::Large)
                                    .on_click(cx.listener({
                                        let inst_id = inst_id.clone();
                                        move |this, _, _, cx| {
                                            match this.service.ensure_instance_build_installed(&inst_id) {
                                                Ok(bid) => this.set_status(
                                                    format!("Installed & SHA-256 verified build '{bid}'. Ready to Play!"),
                                                    cx,
                                                ),
                                                Err(err) => this.set_status(format!("Download failed: {err}"), cx),
                                            }
                                        }
                                    }))
                                    .child("Download Build"),
                            )
                            .child(
                                MaterialButton::new("hero-shortcut-btn")
                                    .variant(ButtonVariant::Outlined)
                                    .button_size(ButtonSize::Large)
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
                                            let _ = this.service.save_all();
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                FilterChip::new("chan-nightly", "Nightly")
                                    .selected(channel == BuildChannel::Nightly)
                                    .on_toggle(cx.listener(|this, _, _, cx| {
                                        if let Some(i) = this.service.instances.selected_mut() {
                                            i.channel = BuildChannel::Nightly;
                                            let _ = this.service.save_all();
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                FilterChip::new("chan-dev", "Dev")
                                    .selected(channel == BuildChannel::Dev)
                                    .on_toggle(cx.listener(|this, _, _, cx| {
                                        if let Some(i) = this.service.instances.selected_mut() {
                                            i.channel = BuildChannel::Dev;
                                            let _ = this.service.save_all();
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        MaterialSwitch::new("sunrise-extras-switch", "Sunrise Extras")
                            .show_label(true)
                            .supporting_text("Enable Sunrise build extras (ignored on vanilla-exact or Horizon builds)")
                            .checked(extras_on)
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
                            cx.notify();
                        }))
                        .child("Browse Mods & Packs"),
                )
                .child(
                    MaterialButton::new("quick-worlds-btn")
                        .variant(ButtonVariant::Tonal)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.route = Route::Worlds;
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
