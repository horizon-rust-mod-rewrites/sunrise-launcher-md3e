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

    let selected_linux_tools = app
        .service
        .selected_instance()
        .map(|i| i.launch_options.linux_tools.clone())
        .unwrap_or_default();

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
                        .gap(rem(0.5))
                        .child(
                            MaterialButton::new("new-sunrise-inst")
                                .variant(ButtonVariant::Filled)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let count = this.service.instances.instances.len() + 1;
                                    let inst = Instance::new(
                                        format!("Sunrise Instance {count}"),
                                        "Default",
                                        EngineId::new("sunrise"),
                                        &this.service.data_root(),
                                    );
                                    let _ = std::fs::create_dir_all(&inst.game_dir);
                                    this.service.instances.selected_instance_id = Some(inst.id.clone());
                                    this.service.instances.instances.push(inst);
                                    let _ = this.service.save_all();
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
                                    let inst = Instance::new(
                                        format!("Horizon Rust {count}"),
                                        "Horizon",
                                        EngineId::new("horizon"),
                                        &this.service.data_root(),
                                    );
                                    let _ = std::fs::create_dir_all(&inst.game_dir);
                                    this.service.instances.selected_instance_id = Some(inst.id.clone());
                                    this.service.instances.instances.push(inst);
                                    let _ = this.service.save_all();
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
                            this.refresh_worlds_cache();
                            this.refresh_installed_mods_cache();
                            cx.notify();
                        }))
                }),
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
