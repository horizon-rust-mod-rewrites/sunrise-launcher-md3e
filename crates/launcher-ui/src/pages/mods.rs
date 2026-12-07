//! Mods & Packs page with SHA-256 hashsum verification, VirusTotal scan button, and live Modrinth pack search.

use crate::app::LauncherApp;
use gpui::{prelude::*, *};
use gpui_kit_material::prelude::*;
use launcher_core::engine::EngineId;
use launcher_core::mods::ModKind;

pub fn render(app: &LauncherApp, cx: &mut Context<LauncherApp>) -> impl IntoElement {
    let active_engine = app
        .service
        .selected_instance()
        .map(|i| i.engine.clone())
        .unwrap_or_else(|| EngineId::new("sunrise"));

    let tabs = vec![
        TabItem::new("discover", "Discover"),
        TabItem::new("installed", "Installed"),
        TabItem::new("resourcepacks", "Resource Packs"),
        TabItem::new("shaderpacks", "Shader Packs"),
        TabItem::new("datapacks", "Data Packs"),
    ];

    let is_modrinth_tab = matches!(
        app.mods_tab.as_str(),
        "resourcepacks" | "shaderpacks" | "datapacks"
    );
    let modrinth_kind = match app.mods_tab.as_str() {
        "resourcepacks" => ModKind::ResourcePack,
        "shaderpacks" => ModKind::ShaderPack,
        _ => ModKind::DataPack,
    };

    let entries = if !app.live_modrinth_results.is_empty() && is_modrinth_tab {
        app.live_modrinth_results.clone()
    } else {
        match app.mods_tab.as_str() {
            "installed" => app
                .service
                .selected_instance()
                .map(|inst| app.service.installed_mods(inst, ModKind::NativeMod))
                .unwrap_or_default(),
            "resourcepacks" => app
                .service
                .discover_mods("", ModKind::ResourcePack, &active_engine),
            "shaderpacks" => app
                .service
                .discover_mods("", ModKind::ShaderPack, &active_engine),
            "datapacks" => app
                .service
                .discover_mods("", ModKind::DataPack, &active_engine),
            _ => {
                let mut list = app.service.discover_mods("", ModKind::NativeMod, &active_engine);
                list.extend(app.service.discover_mods("", ModKind::ContentMod, &active_engine));
                list
            }
        }
    };

    let engine_for_modrinth = active_engine.clone();

    div()
        .flex()
        .flex_col()
        .gap(rem(1.0))
        .child(
            MaterialTabs::new("mods-tabs", "Mods & Packs Sections")
                .variant(TabsVariant::Primary)
                .items(tabs)
                .selected(app.mods_tab.clone())
                .on_change(cx.listener(|this, val: &SharedString, _, cx| {
                    this.mods_tab = val.to_string();
                    this.live_modrinth_results.clear();
                    cx.notify();
                })),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(rem(0.75))
                .child(supporting_info("mods-sec-info", format!(
                    "Engine '{}' • All links verified against HTTPS allowlist • SHA-256 hashsum & VirusTotal scan enabled",
                    active_engine
                )))
                .when(is_modrinth_tab, |el| {
                    el.child(
                        MaterialButton::new("fetch-modrinth-live-btn")
                            .variant(ButtonVariant::Tonal)
                            .button_size(ButtonSize::Small)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                match this.service.search_live_modrinth("", modrinth_kind, &engine_for_modrinth) {
                                    Ok(results) => {
                                        let n = results.len();
                                        this.live_modrinth_results = results;
                                        this.set_status(
                                            format!("Loaded {n} live pack(s) from Modrinth over verified HTTPS."),
                                            cx,
                                        );
                                    }
                                    Err(err) => this.set_status(format!("Modrinth search failed: {err}"), cx),
                                }
                            }))
                            .child("Fetch Live Modrinth"),
                    )
                }),
        )
        .child(
            div().flex().flex_col().gap(rem(0.75)).children(
                entries.into_iter().map(|m| {
                    let mod_for_hash = m.clone();
                    let mod_for_vt = m.clone();
                    let sha_badge = m
                        .sha256
                        .as_deref()
                        .map(|h| format!("SHA-256: {}…", &h[..12.min(h.len())]))
                        .unwrap_or_else(|| "Hash: On demand".into());

                    MaterialCard::new(format!("mod-card-{}", m.id), CardVariant::Outlined).child(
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
                                    .gap(rem(0.5))
                                    .child(section_title(format!("mod-title-{}", m.id), format!("{} (v{})", m.name, m.version)))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap(rem(0.35))
                                            .child(status_fact_chip(format!("mod-kind-{}", m.id), m.kind.label(), StatusKind::Tonal))
                                            .child(status_fact_chip(format!("mod-src-{}", m.id), m.source.clone(), StatusKind::Neutral))
                                            .child(status_fact_chip(format!("mod-sha-{}", m.id), sha_badge, StatusKind::Success)),
                                    ),
                            )
                            .child(supporting_info(format!("mod-desc-{}", m.id), format!("by {} — {}", m.author, m.summary)))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap(rem(0.5))
                                    .pt(rem(0.25))
                                    .child(
                                        MaterialButton::new(format!("verify-hash-{}", m.id))
                                            .variant(ButtonVariant::Tonal)
                                            .button_size(ButtonSize::Small)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                match this.service.verify_mod_hash(&mod_for_hash) {
                                                    Ok(hash) => this.set_status(
                                                        format!("Verified SHA-256 for '{}': {hash}", mod_for_hash.name),
                                                        cx,
                                                    ),
                                                    Err(err) => this.set_status(format!("Hash check: {err}"), cx),
                                                }
                                            }))
                                            .child("Verify Hashsum"),
                                    )
                                    .child(
                                        MaterialButton::new(format!("vt-scan-{}", m.id))
                                            .variant(ButtonVariant::Outlined)
                                            .button_size(ButtonSize::Small)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                match this.service.open_mod_in_virustotal(&mod_for_vt) {
                                                    Ok(url) => this.set_status(
                                                        format!("Opened VirusTotal scan link: {url}"),
                                                        cx,
                                                    ),
                                                    Err(err) => this.set_status(format!("VirusTotal error: {err}"), cx),
                                                }
                                            }))
                                            .child("Scan on VirusTotal"),
                                    ),
                            ),
                    )
                }),
            ),
        )
}
