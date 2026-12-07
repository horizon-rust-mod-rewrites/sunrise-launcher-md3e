//! Dedicated Servers page: Overview, Players, Settings, and Backups for Sunrise & Horizon servers.

use crate::app::LauncherApp;
use gpui::{prelude::*, *};
use gpui_kit_material::prelude::*;
use launcher_core::engine::EngineId;

pub fn render(app: &LauncherApp, cx: &mut Context<LauncherApp>) -> impl IntoElement {
    let tabs = vec![
        TabItem::new("overview", "Overview"),
        TabItem::new("players", "Players"),
        TabItem::new("settings", "Settings"),
        TabItem::new("backups", "Backups"),
    ];

    let servers = app.service.servers.servers.clone();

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
                                        Ok(s) => this.set_status(format!("Created server '{}'", s.name), cx),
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
                                        Ok(s) => this.set_status(format!("Created server '{}'", s.name), cx),
                                        Err(e) => this.set_status(format!("Error: {e}"), cx),
                                    }
                                }))
                                .child("+ Horizon Server"),
                        ),
                ),
        )
        .child(
            MaterialTabs::new("server-tabs", "Server Sections")
                .variant(TabsVariant::Secondary)
                .items(tabs)
                .selected(app.server_tab.clone())
                .on_change(cx.listener(|this, val: &SharedString, _, cx| {
                    this.server_tab = val.to_string();
                    cx.notify();
                })),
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
        .children(servers.into_iter().map(|srv| {
            MaterialCard::new(format!("srv-card-{}", srv.id), CardVariant::Elevated).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.5))
                    .p(rem(1.0))
                    .child(section_title(format!("srv-title-{}", srv.id), format!("{} ({})", srv.name, srv.engine)))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(rem(0.5))
                            .child(status_fact_chip(format!("srv-status-{}", srv.id), srv.status.label(), StatusKind::Neutral))
                            .child(status_fact_chip(format!("srv-addr-{}", srv.id), srv.join_address(), StatusKind::Tonal))
                            .child(status_fact_chip(
                                format!("srv-perf-{}", srv.id),
                                format!("TPS: {:.1} • RAM: {} MiB", srv.tps, srv.ram_mb),
                                StatusKind::Success,
                            )),
                    )
                    .child(supporting_info(format!("srv-meta-{}", srv.id), format!(
                        "MOTD: {} • Mode: {} • online-mode: {} • Tailscale Friends Sharing ready",
                        srv.settings.motd, srv.settings.game_mode, srv.settings.online_mode
                    ))),
            )
        }))
}
