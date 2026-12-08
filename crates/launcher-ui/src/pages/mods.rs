//! Mods & Packs page with SHA-256 hashsum verification, VirusTotal scan button, and live Modrinth pack search.

use crate::app::LauncherApp;
use gpui::{prelude::*, *};
use gpui_kit_material::prelude::*;
use launcher_core::engine::EngineId;
use launcher_core::mods::{ModKind, toggle_installed_mod};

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

    let is_installed_tab = app.mods_tab == "installed";
    let is_modrinth_tab = matches!(
        app.mods_tab.as_str(),
        "resourcepacks" | "shaderpacks" | "datapacks"
    );
    let modrinth_kind = match app.mods_tab.as_str() {
        "resourcepacks" => ModKind::ResourcePack,
        "shaderpacks" => ModKind::ShaderPack,
        _ => ModKind::DataPack,
    };

    let query = app.mods_search_input.read(cx).value().to_string();
    let q_lower = query.trim().to_ascii_lowercase();

    let entries: Vec<_> = if !app.live_modrinth_results.is_empty() && is_modrinth_tab {
        app.live_modrinth_results.clone()
    } else if app.mods_tab == "discover"
        && app
            .live_registry_results
            .iter()
            .any(|m| m.compatible_engines.contains(&active_engine))
    {
        app.live_registry_results
            .iter()
            .filter(|m| m.compatible_engines.contains(&active_engine))
            .filter(|m| {
                q_lower.is_empty()
                    || m.name.to_ascii_lowercase().contains(&q_lower)
                    || m.summary.to_ascii_lowercase().contains(&q_lower)
                    || m.id.to_ascii_lowercase().contains(&q_lower)
            })
            .cloned()
            .collect()
    } else {
        let base = match app.mods_tab.as_str() {
            "installed" => app.cached_installed_mods.clone(),
            "resourcepacks" => app
                .service
                .discover_mods(&query, ModKind::ResourcePack, &active_engine),
            "shaderpacks" => app
                .service
                .discover_mods(&query, ModKind::ShaderPack, &active_engine),
            "datapacks" => app
                .service
                .discover_mods(&query, ModKind::DataPack, &active_engine),
            _ => {
                let mut list = app
                    .service
                    .discover_mods(&query, ModKind::NativeMod, &active_engine);
                list.extend(
                    app.service
                        .discover_mods(&query, ModKind::ContentMod, &active_engine),
                );
                list
            }
        };
        if q_lower.is_empty() {
            base
        } else {
            base.into_iter()
                .filter(|m| {
                    m.name.to_ascii_lowercase().contains(&q_lower)
                        || m.summary.to_ascii_lowercase().contains(&q_lower)
                        || m.id.to_ascii_lowercase().contains(&q_lower)
                })
                .collect()
        }
    };

    let engine_for_modrinth = active_engine.clone();
    let engine_for_registry = active_engine.clone();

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
                    if this.mods_tab == "installed" {
                        this.refresh_installed_mods_cache();
                    }
                    cx.notify();
                })),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(rem(0.75))
                .child(supporting_info("mods-sec-info", format!(
                    "Engine '{}' • All links verified against HTTPS allowlist • SHA-256 hashsum & VirusTotal scan enabled",
                    active_engine
                )))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(rem(0.5))
                        .child(
                            div().w(px(230.0)).child(
                                TextField::new("mods-search-field", &app.mods_search_input)
                                    .variant(TextFieldVariant::Outlined)
                                    .placeholder("Search mods or packs..."),
                            ),
                        )
                        .when(app.mods_tab == "discover", |el| {
                            el.child(
                                MaterialButton::new("fetch-sunrise-registry-btn")
                                    .variant(ButtonVariant::Tonal)
                                    .button_size(ButtonSize::Small)
                                    .disabled(app.is_searching_modrinth)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.start_background_sunrise_registry(
                                            engine_for_registry.clone(),
                                            cx,
                                        );
                                    }))
                                    .child(if app.is_searching_modrinth {
                                        "Fetching..."
                                    } else {
                                        "Fetch Live Registry"
                                    }),
                            )
                        })
                        .when(is_installed_tab, |el| {
                            el.child(
                                MaterialButton::new("refresh-installed-mods-btn")
                                    .variant(ButtonVariant::Tonal)
                                    .button_size(ButtonSize::Small)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_installed_mods_cache();
                                        this.set_status("Refreshed installed mods & packs.", cx);
                                    }))
                                    .child("Refresh"),
                            )
                        })
                        .when(is_modrinth_tab, |el| {
                            el.child(
                                MaterialButton::new("fetch-modrinth-live-btn")
                                    .variant(ButtonVariant::Tonal)
                                    .button_size(ButtonSize::Small)
                                    .disabled(app.is_searching_modrinth)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.start_background_modrinth_search(
                                            modrinth_kind,
                                            engine_for_modrinth.clone(),
                                            cx,
                                        );
                                    }))
                                    .child(if app.is_searching_modrinth {
                                        "Searching..."
                                    } else {
                                        "Search Modrinth"
                                    }),
                            )
                        }),
                ),
        )
        .when(is_installed_tab && entries.is_empty(), |el| {
            el.child(
                MaterialCard::new("empty-installed-mods-card", CardVariant::Outlined).child(
                    div().p(rem(1.25)).child(supporting_info(
                        "mods-empty-installed-info",
                        "No local mods, resource packs, shader packs, or data packs installed for this instance yet.",
                    )),
                ),
            )
        })
        .child(
            div().flex().flex_col().gap(rem(0.75)).children(
                entries.into_iter().enumerate().map(|(idx, m)| {
                    let mod_for_install = m.clone();
                    let mod_for_hash = m.clone();
                    let mod_for_vt = m.clone();
                    let installed_path_opt = m.installed_path.clone();
                    let is_enabled = m.enabled;
                    let mod_name_toggle = m.name.clone();
                    let mod_name_remove = m.name.clone();
                    let sha_badge = m
                        .sha256
                        .as_deref()
                        .map(|h| format!("SHA-256: {}…", &h[..12.min(h.len())]))
                        .unwrap_or_else(|| "Hash: On demand".into());

                    MaterialCard::new(format!("mod-card-{idx}-{}", m.id), CardVariant::Outlined).child(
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
                                    .child(section_title(format!("mod-title-{idx}-{}", m.id), format!("{} (v{})", m.name, m.version)))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap(rem(0.35))
                                            .when(installed_path_opt.is_some(), |el| {
                                                el.child(status_fact_chip(
                                                    format!("mod-state-{idx}-{}", m.id),
                                                    if is_enabled { "Enabled" } else { "Disabled" },
                                                    if is_enabled { StatusKind::Success } else { StatusKind::Neutral },
                                                ))
                                            })
                                            .child(status_fact_chip(format!("mod-kind-{idx}-{}", m.id), m.kind.label(), StatusKind::Tonal))
                                            .child(status_fact_chip(format!("mod-src-{idx}-{}", m.id), m.source.clone(), StatusKind::Neutral))
                                            .child(status_fact_chip(format!("mod-sha-{idx}-{}", m.id), sha_badge, StatusKind::Success)),
                                    ),
                            )
                            .child(supporting_info(format!("mod-desc-{idx}-{}", m.id), format!("by {} — {}", m.author, m.summary)))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap(rem(0.5))
                                    .pt(rem(0.25))
                                    .when(installed_path_opt.is_none() && m.download_url.is_some(), |el| {
                                        el.child(
                                            MaterialButton::new(format!("install-mod-{idx}-{}", m.id))
                                                .variant(ButtonVariant::Filled)
                                                .button_size(ButtonSize::Small)
                                                .disabled(app.is_installing_mod)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.start_background_mod_install(mod_for_install.clone(), cx);
                                                }))
                                                .child(if app.is_installing_mod { "Installing..." } else { "Install" }),
                                        )
                                    })
                                    .when_some(installed_path_opt, |el, path_for_toggle| {
                                        let path_for_remove = path_for_toggle.clone();
                                        el.child(
                                            MaterialButton::new(format!("toggle-mod-{idx}-{}", m.id))
                                                .variant(ButtonVariant::Filled)
                                                .button_size(ButtonSize::Small)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    match toggle_installed_mod(&path_for_toggle) {
                                                        Ok(_) => {
                                                            this.refresh_installed_mods_cache();
                                                            let action = if is_enabled { "Disabled" } else { "Enabled" };
                                                            this.set_status(
                                                                format!("{action} '{mod_name_toggle}'."),
                                                                cx,
                                                            );
                                                        }
                                                        Err(err) => this.set_status(format!("Toggle failed: {err}"), cx),
                                                    }
                                                }))
                                                .child(if is_enabled { "Disable" } else { "Enable" }),
                                        )
                                        .child(
                                            MaterialButton::new(format!("remove-mod-{idx}-{}", m.id))
                                                .variant(ButtonVariant::Outlined)
                                                .button_size(ButtonSize::Small)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    match launcher_core::mods::remove_installed_mod(&path_for_remove) {
                                                        Ok(()) => {
                                                            this.refresh_installed_mods_cache();
                                                            this.refresh_storage_cache();
                                                            this.set_status(
                                                                format!("Removed '{mod_name_remove}'."),
                                                                cx,
                                                            );
                                                        }
                                                        Err(err) => this.set_status(format!("Remove failed: {err}"), cx),
                                                    }
                                                }))
                                                .child("Remove"),
                                        )
                                    })
                                    .child(
                                        MaterialButton::new(format!("verify-hash-{idx}-{}", m.id))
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
                                        MaterialButton::new(format!("vt-scan-{idx}-{}", m.id))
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
