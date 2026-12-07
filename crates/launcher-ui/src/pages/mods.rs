//! Mods & Packs page: Discover, Installed, Resource Packs, Shader Packs, and Data Packs.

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

    let entries = match app.mods_tab.as_str() {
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
    };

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
                    cx.notify();
                })),
        )
        .child(supporting_info(format!(
            "Showing compatible entries for engine '{}' via decoupled ModProvider registry (no Java mod loaders).",
            active_engine
        )))
        .child(
            div().flex().flex_col().gap(rem(0.5)).children(
                entries.into_iter().map(|m| {
                    let mod_name = m.name.clone();
                    ListItem::new(format!("mod-{}", m.id), m.name)
                        .overline(format!("{} • {}", m.kind.label(), m.source))
                        .supporting(format!("v{} by {} — {}", m.version, m.author, m.summary))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_status(format!("Selected mod/pack '{mod_name}' for installation."), cx);
                        }))
                }),
            ),
        )
}
