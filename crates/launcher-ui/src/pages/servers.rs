//! Dedicated Servers page: Overview, Players, Settings, and Backups for Sunrise & Horizon servers.

use crate::app::LauncherApp;
use gpui::{prelude::*, *};
use gpui_kit_material::prelude::*;
use launcher_core::engine::EngineId;
use launcher_core::servers::ServerStatus;
use launcher_core::storage::format_bytes;

pub fn render(app: &LauncherApp, cx: &mut Context<LauncherApp>) -> impl IntoElement {
    let tabs = vec![
        TabItem::new("overview", "Overview"),
        TabItem::new("players", "Players"),
        TabItem::new("settings", "Settings"),
        TabItem::new("backups", "Backups"),
    ];

    let servers = app.service.servers.servers.clone();
    let selected_idx = if servers.is_empty() {
        0
    } else {
        app.selected_server_idx.min(servers.len() - 1)
    };
    let selected_srv = servers.get(selected_idx).cloned();

    div()
        .flex()
        .flex_col()
        .gap(rem(1.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(section_title("srv-heading", "Dedicated Servers (Offline-First)"))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(rem(0.5))
                        .child(
                            MaterialButton::new("create-sunrise-srv")
                                .variant(ButtonVariant::Filled)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let idx = this.service.servers.servers.len() + 1;
                                    match this
                                        .service
                                        .create_server(format!("Sunrise Server {idx}"), EngineId::new("sunrise"))
                                    {
                                        Ok(s) => {
                                            this.selected_server_idx =
                                                this.service.servers.servers.len().saturating_sub(1);
                                            this.refresh_storage_cache();
                                            this.set_status(format!("Created server '{}'", s.name), cx);
                                        }
                                        Err(e) => this.set_status(format!("Error: {e}"), cx),
                                    }
                                }))
                                .child("+ Sunrise Server"),
                        )
                        .child(
                            MaterialButton::new("create-horizon-srv")
                                .variant(ButtonVariant::Tonal)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let idx = this.service.servers.servers.len() + 1;
                                    match this
                                        .service
                                        .create_server(format!("Horizon Server {idx}"), EngineId::new("horizon"))
                                    {
                                        Ok(s) => {
                                            this.selected_server_idx =
                                                this.service.servers.servers.len().saturating_sub(1);
                                            this.refresh_storage_cache();
                                            this.set_status(format!("Created server '{}'", s.name), cx);
                                        }
                                        Err(e) => this.set_status(format!("Error: {e}"), cx),
                                    }
                                }))
                                .child("+ Horizon Server"),
                        ),
                ),
        )
        .when(servers.is_empty(), |el| {
            el.child(
                MaterialCard::new("empty-servers-card", CardVariant::Outlined).child(
                    div().p(rem(1.25)).child(supporting_info(
                        "srv-empty-info",
                        "No dedicated servers configured yet. Create a Sunrise or Horizon Rust server above.",
                    )),
                ),
            )
        })
        .when(!servers.is_empty(), |el| {
            el.child(
                div().flex().flex_col().gap(rem(0.5)).children(
                    servers.iter().enumerate().map(|(idx, srv)| {
                        let is_selected = idx == selected_idx;
                        ListItem::new(format!("srv-select-{idx}-{}", srv.id), srv.name.clone())
                            .overline(format!("{} • {}", srv.engine.as_str().to_uppercase(), srv.status.label()))
                            .supporting(format!(
                                "Address: {} • online-mode: {} • {}",
                                srv.join_address(),
                                srv.settings.online_mode,
                                srv.server_dir.display()
                            ))
                            .selected(is_selected)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected_server_idx = idx;
                                cx.notify();
                            }))
                    }),
                ),
            )
        })
        .when_some(selected_srv, |el, srv| {
            let is_running = srv.status == ServerStatus::Running;
            let srv_id_action = srv.id.clone();

            el.child(
                MaterialTabs::new("server-tabs", "Server Sections")
                    .variant(TabsVariant::Secondary)
                    .items(tabs)
                    .selected(app.server_tab.clone())
                    .on_change(cx.listener(|this, val: &SharedString, _, cx| {
                        this.server_tab = val.to_string();
                        cx.notify();
                    })),
            )
            .child(match app.server_tab.as_str() {
                "players" => MaterialCard::new(format!("srv-players-{}", srv.id), CardVariant::Outlined)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(rem(0.5))
                            .p(rem(1.0))
                            .child(section_title("srv-players-title", format!("Players — {}", srv.name)))
                            .child(supporting_info(
                                "srv-online-list",
                                format!(
                                    "Online ({}): {}",
                                    srv.online_players.len(),
                                    if srv.online_players.is_empty() {
                                        "None".into()
                                    } else {
                                        srv.online_players.join(", ")
                                    }
                                ),
                            ))
                            .child(supporting_info(
                                "srv-ops-list",
                                format!(
                                    "Operators ({}): {}",
                                    srv.operators.len(),
                                    if srv.operators.is_empty() {
                                        "None".into()
                                    } else {
                                        srv.operators.join(", ")
                                    }
                                ),
                            ))
                            .child(supporting_info(
                                "srv-wl-list",
                                format!(
                                    "Whitelist ({}): {}",
                                    srv.whitelist.len(),
                                    if srv.whitelist.is_empty() {
                                        "Disabled / empty".into()
                                    } else {
                                        srv.whitelist.join(", ")
                                    }
                                ),
                            ))
                            .child(supporting_info(
                                "srv-ban-list",
                                format!(
                                    "Banned ({}): {}",
                                    srv.banned.len(),
                                    if srv.banned.is_empty() {
                                        "None".into()
                                    } else {
                                        srv.banned.join(", ")
                                    }
                                ),
                            )),
                    )
                    .into_any_element(),
                "settings" => MaterialCard::new(format!("srv-settings-{}", srv.id), CardVariant::Outlined)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(rem(0.6))
                            .p(rem(1.0))
                            .child(section_title("srv-settings-title", format!("Settings — {}", srv.name)))
                            .child(supporting_info(
                                "srv-settings-meta",
                                format!(
                                    "MOTD: {} • Mode: {} • Difficulty: {} • Port: {} • Max Players: {} • View/Sim Distance: {}/{}",
                                    srv.settings.motd,
                                    srv.settings.game_mode,
                                    srv.settings.difficulty,
                                    srv.settings.port,
                                    srv.settings.max_players,
                                    srv.settings.view_distance,
                                    srv.settings.simulation_distance,
                                ),
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(rem(0.5))
                                    .child(
                                        div().w(px(240.0)).child(
                                            TextField::new("srv-motd-field", &app.server_motd_input)
                                                .variant(TextFieldVariant::Outlined)
                                                .placeholder(format!("MOTD ({})", srv.settings.motd)),
                                        ),
                                    )
                                    .child(
                                        div().w(px(120.0)).child(
                                            TextField::new("srv-port-field", &app.server_port_input)
                                                .variant(TextFieldVariant::Outlined)
                                                .placeholder(format!("Port ({})", srv.settings.port)),
                                        ),
                                    )
                                    .child(
                                        MaterialButton::new("srv-save-settings-btn")
                                            .variant(ButtonVariant::Tonal)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let motd_val = this.server_motd_input.read(cx).value().trim().to_string();
                                                let port_val = this.server_port_input.read(cx).value().trim().to_string();
                                                if let Some(s) = this.service.servers.servers.get_mut(selected_idx) {
                                                    if !motd_val.is_empty() {
                                                        s.settings.motd = motd_val;
                                                    }
                                                    if !port_val.is_empty() {
                                                        match port_val.parse::<u16>() {
                                                            Ok(p) if p > 0 => s.settings.port = p,
                                                            _ => {
                                                                this.set_status("Invalid port number.", cx);
                                                                return;
                                                            }
                                                        }
                                                    }
                                                    let _ = s.write_config_files();
                                                    let _ = this.service.save_all();
                                                    this.set_status("Saved server settings & server.toml.", cx);
                                                }
                                            }))
                                            .child("Save Settings"),
                                    ),
                            )
                            .child(
                                MaterialSwitch::new("srv-opt-online-mode", "Online Mode (Microsoft Account Check)")
                                    .show_label(true)
                                    .checked(srv.settings.online_mode)
                                    .on_change(cx.listener(move |this, on: &bool, _, cx| {
                                        if let Some(s) = this.service.servers.servers.get_mut(selected_idx) {
                                            s.settings.online_mode = *on;
                                            let _ = this.service.save_all();
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                MaterialSwitch::new("srv-opt-pvp", "PvP Enabled")
                                    .show_label(true)
                                    .checked(srv.settings.pvp)
                                    .on_change(cx.listener(move |this, on: &bool, _, cx| {
                                        if let Some(s) = this.service.servers.servers.get_mut(selected_idx) {
                                            s.settings.pvp = *on;
                                            let _ = this.service.save_all();
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                MaterialSwitch::new("srv-opt-friends", "Tailscale / Friends Only")
                                    .show_label(true)
                                    .checked(srv.settings.friends_only)
                                    .on_change(cx.listener(move |this, on: &bool, _, cx| {
                                        if let Some(s) = this.service.servers.servers.get_mut(selected_idx) {
                                            s.settings.friends_only = *on;
                                            let _ = this.service.save_all();
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                MaterialSwitch::new("srv-opt-autobackup", "Auto Backups")
                                    .show_label(true)
                                    .checked(srv.settings.auto_backup)
                                    .on_change(cx.listener(move |this, on: &bool, _, cx| {
                                        if let Some(s) = this.service.servers.servers.get_mut(selected_idx) {
                                            s.settings.auto_backup = *on;
                                            let _ = this.service.save_all();
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .into_any_element(),
                "backups" => {
                    let srv_id_backup = srv.id.clone();
                    MaterialCard::new(format!("srv-backups-{}", srv.id), CardVariant::Outlined)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(rem(0.5))
                                .p(rem(1.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .child(section_title("srv-backups-title", format!("Backups — {}", srv.name)))
                                        .child(
                                            MaterialButton::new(format!("srv-create-backup-{}", srv.id))
                                                .variant(ButtonVariant::Tonal)
                                                .button_size(ButtonSize::Small)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    match this.service.backup_server(&srv_id_backup) {
                                                        Ok(b) => {
                                                            this.refresh_storage_cache();
                                                            this.set_status(format!("Created backup {}", b.filename), cx);
                                                        }
                                                        Err(e) => this.set_status(format!("Backup failed: {e}"), cx),
                                                    }
                                                }))
                                                .child("Create Backup"),
                                        ),
                                )
                                .when(srv.backups.is_empty(), |el| {
                                    el.child(supporting_info(
                                        "srv-backups-empty",
                                        format!(
                                            "No server backups recorded yet (retention: keep {} backup(s)).",
                                            srv.settings.backups_to_keep
                                        ),
                                    ))
                                })
                                .children(srv.backups.iter().enumerate().map(|(bidx, b)| {
                                    ListItem::new(format!("srv-bkp-{bidx}-{}", b.filename), b.filename.clone())
                                        .supporting(format!(
                                            "{} • {}",
                                            format_bytes(b.size_bytes),
                                            b.created_at.format("%Y-%m-%d %H:%M UTC")
                                        ))
                                })),
                        )
                        .into_any_element()
                }
                _ => MaterialCard::new(format!("srv-card-{}", srv.id), CardVariant::Elevated)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(rem(0.65))
                            .p(rem(1.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(section_title(
                                        format!("srv-title-{}", srv.id),
                                        format!("{} ({})", srv.name, srv.engine),
                                    ))
                                    .child(
                                        MaterialButton::new(format!("srv-toggle-btn-{}", srv.id))
                                            .variant(if is_running {
                                                ButtonVariant::Outlined
                                            } else {
                                                ButtonVariant::Filled
                                            })
                                            .button_size(ButtonSize::Small)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if is_running {
                                                    match this.service.stop_server(&srv_id_action) {
                                                        Ok(()) => this.set_status("Stopped dedicated server.", cx),
                                                        Err(e) => this.set_status(format!("Stop failed: {e}"), cx),
                                                    }
                                                } else {
                                                    match this.service.start_server(&srv_id_action) {
                                                        Ok(()) => {
                                                            this.start_game_monitor(cx);
                                                            this.set_status(
                                                                "Dedicated server started! Streaming output to Console.",
                                                                cx,
                                                            );
                                                        }
                                                        Err(e) => this.set_status(format!("Start failed: {e}"), cx),
                                                    }
                                                }
                                            }))
                                            .child(if is_running { "Stop Server" } else { "Start Server" }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap(rem(0.5))
                                    .child(status_fact_chip(
                                        format!("srv-status-{}", srv.id),
                                        srv.status.label(),
                                        if is_running { StatusKind::Success } else { StatusKind::Neutral },
                                    ))
                                    .child(status_fact_chip(
                                        format!("srv-addr-{}", srv.id),
                                        srv.join_address(),
                                        StatusKind::Tonal,
                                    ))
                                    .child(status_fact_chip(
                                        format!("srv-perf-{}", srv.id),
                                        format!("TPS: {:.1} • MSPT: {:.1} • RAM: {} MiB", srv.tps, srv.mspt, srv.ram_mb),
                                        StatusKind::Success,
                                    )),
                            )
                            .child(supporting_info(
                                format!("srv-meta-{}", srv.id),
                                format!(
                                    "MOTD: {} • Mode: {} • online-mode: {} • Directory: {}",
                                    srv.settings.motd,
                                    srv.settings.game_mode,
                                    srv.settings.online_mode,
                                    srv.server_dir.display()
                                ),
                            )),
                    )
                    .into_any_element(),
            })
        })
}
