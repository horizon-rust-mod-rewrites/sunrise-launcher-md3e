//! Mods & Packs page with pagination, cached favicons, SHA-256 hashsum verification, VirusTotal scan button, and live Modrinth pack search.

use crate::app::LauncherApp;
use gpui::{ObjectFit, prelude::*, *};
use gpui_kit_material::icons::{Icon, Symbol};
use gpui_kit_material::prelude::*;
use launcher_core::engine::EngineId;
use launcher_core::mods::{
    ModEntry, ModKind, toggle_installed_mod, toggle_installed_mod_for_instance,
};
use launcher_core::native_mods::{ModCheckVerdict, NativeModStatus};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

pub const MODS_PAGE_SIZE: usize = 12;

fn mod_monogram(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let mut chars = String::new();
    if words.len() >= 2 {
        if let Some(c1) = words[0].chars().next() {
            chars.push(c1);
        }
        if let Some(c2) = words[1].chars().next() {
            chars.push(c2);
        }
    } else if let Some(w) = words.first() {
        for c in w.chars().take(2) {
            chars.push(c);
        }
    } else {
        chars.push_str("MD");
    }
    chars.to_uppercase()
}

fn favicon_fallback_badge(name: &str, kind: ModKind) -> Div {
    let (bg_role, fg_role) = match kind {
        ModKind::NativeMod => (ColorRole::PRIMARY_CONTAINER, ColorRole::ON_PRIMARY_CONTAINER),
        ModKind::ContentMod => (
            ColorRole::SECONDARY_CONTAINER,
            ColorRole::ON_SECONDARY_CONTAINER,
        ),
        ModKind::ResourcePack | ModKind::ShaderPack | ModKind::DataPack => (
            ColorRole::TERTIARY_CONTAINER,
            ColorRole::ON_TERTIARY_CONTAINER,
        ),
    };
    let bg_color = color(bg_role);
    let fg_color = color(fg_role);
    let label = mod_monogram(name);

    div()
        .w(px(44.0))
        .h(px(44.0))
        .rounded(px(10.0))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .bg(bg_color)
        .text_color(fg_color)
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(label)
}

fn render_mod_favicon(entry: &ModEntry, icon_path: Option<&PathBuf>) -> AnyElement {
    if let Some(path) = icon_path {
        let fallback_name = entry.name.clone();
        let fallback_kind = entry.kind;
        gpui::img(path.clone())
            .w(px(44.0))
            .h(px(44.0))
            .rounded(px(10.0))
            .object_fit(ObjectFit::Cover)
            .flex_shrink_0()
            .with_fallback(move || {
                favicon_fallback_badge(&fallback_name, fallback_kind).into_any_element()
            })
            .into_any_element()
    } else {
        favicon_fallback_badge(&entry.name, entry.kind).into_any_element()
    }
}

fn pagination_indices(current_page: usize, total_pages: usize) -> Vec<usize> {
    if total_pages <= 1 {
        return vec![0];
    }
    let mut set = HashSet::new();
    set.insert(0);
    set.insert(total_pages - 1);
    let win_start = current_page.saturating_sub(2);
    let win_end = (current_page + 2).min(total_pages - 1);
    for p in win_start..=win_end {
        set.insert(p);
    }
    let mut pages: Vec<usize> = set.into_iter().collect();
    pages.sort_unstable();
    pages
}

pub fn render(app: &mut LauncherApp, cx: &mut Context<LauncherApp>) -> impl IntoElement {
    let selected_instance = app.service.selected_instance();
    let selected_inst_id = selected_instance
        .map(|i| i.id.clone())
        .unwrap_or_default();
    let active_engine = selected_instance
        .map(|i| i.engine.clone())
        .unwrap_or_else(|| EngineId::new("sunrise"));
    let supports_native = app
        .service
        .engines
        .get(&active_engine)
        .is_some_and(|e| e.capabilities().supports_native_rust_mods);
    let mod_busy = app.is_mod_mutation_busy();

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

    let registry_for_engine = app.cached_registry_by_engine.get(active_engine.as_str());

    let raw_entries: Vec<ModEntry> = if is_installed_tab {
        app.cached_installed_mods
            .iter()
            .cloned()
            .map(|mut m| {
                if m.icon_url.is_none()
                    && let Some(reg) = registry_for_engine
                {
                    let id_lower = m.id.to_ascii_lowercase();
                    let name_lower = m.name.to_ascii_lowercase();
                    if let Some(found) = reg.iter().find(|r| {
                        r.id.eq_ignore_ascii_case(&id_lower)
                            || r.name.eq_ignore_ascii_case(&name_lower)
                    }) {
                        m.icon_url = found.icon_url.clone();
                    }
                }
                m
            })
            .collect()
    } else if app.mods_tab == "discover" {
        if let Some(reg) = registry_for_engine {
            let mut mods: Vec<ModEntry> = reg
                .iter()
                .filter(|m| matches!(m.kind, ModKind::NativeMod | ModKind::ContentMod))
                .cloned()
                .collect();
            if mods.is_empty() {
                mods = app
                    .service
                    .curated_mods("", ModKind::NativeMod, &active_engine);
                mods.extend(
                    app.service
                        .curated_mods("", ModKind::ContentMod, &active_engine),
                );
            }
            mods
        } else {
            let mut mods = app
                .service
                .curated_mods("", ModKind::NativeMod, &active_engine);
            mods.extend(
                app.service
                    .curated_mods("", ModKind::ContentMod, &active_engine),
            );
            mods
        }
    } else if !app.live_modrinth_results.is_empty() {
        app.live_modrinth_results.clone()
    } else {
        let mut combined = Vec::new();
        let mut seen = HashSet::new();
        if let Some(reg) = registry_for_engine {
            for item in reg.iter().filter(|m| m.kind == modrinth_kind) {
                if seen.insert(item.id.clone()) {
                    combined.push(item.clone());
                }
            }
        }
        for item in app.service.curated_mods("", modrinth_kind, &active_engine) {
            if seen.insert(item.id.clone()) {
                combined.push(item);
            }
        }
        combined
    };

    let entries: Vec<ModEntry> = if q_lower.is_empty() {
        raw_entries
    } else {
        raw_entries
            .into_iter()
            .filter(|m| {
                m.name.to_ascii_lowercase().contains(&q_lower)
                    || m.summary.to_ascii_lowercase().contains(&q_lower)
                    || m.id.to_ascii_lowercase().contains(&q_lower)
                    || m.author.to_ascii_lowercase().contains(&q_lower)
            })
            .collect()
    };

    let total_items = entries.len();
    let total_pages = total_items.div_ceil(MODS_PAGE_SIZE).max(1);
    let current_page = app.mods_page.min(total_pages - 1);
    let start = current_page * MODS_PAGE_SIZE;
    let end = (start + MODS_PAGE_SIZE).min(total_items);
    let page_entries: Vec<ModEntry> = if total_items == 0 {
        Vec::new()
    } else {
        entries[start..end].to_vec()
    };

    let pending_icons: Vec<String> = page_entries
        .iter()
        .filter_map(|m| m.icon_url.as_ref())
        .filter(|u| !app.mod_icon_paths.contains_key(*u) && !app.mod_icons_in_flight.contains(*u))
        .cloned()
        .collect();
    if !pending_icons.is_empty() {
        app.request_mod_icons(pending_icons, cx);
    }

    let is_loading_registry_banner = app.mods_tab == "discover"
        && app.is_fetching_registry
        && !app
            .cached_registry_by_engine
            .contains_key(active_engine.as_str());

    let page_icons: Vec<Option<PathBuf>> = page_entries
        .iter()
        .map(|m| {
            m.icon_url
                .as_ref()
                .and_then(|u| app.mod_icon_paths.get(u))
                .and_then(|opt| opt.clone())
        })
        .collect();

    let engine_for_modrinth = active_engine.clone();
    let engine_for_registry = active_engine.clone();
    let page_buttons = pagination_indices(current_page, total_pages);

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
                    this.mods_page = 0;
                    this.live_modrinth_results.clear();
                    if this.mods_tab == "installed" {
                        this.refresh_installed_mods_cache();
                    }
                    this.scroll_main_to_top();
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
                                    .disabled(app.is_fetching_registry)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.start_background_sunrise_registry(
                                            engine_for_registry.clone(),
                                            true,
                                            cx,
                                        );
                                    }))
                                    .child(if app.is_fetching_registry {
                                        "Refreshing..."
                                    } else {
                                        "Refresh Registry"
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
        .child({
            let inst_missing = selected_inst_id.is_empty();
            let drop_title = if app.is_importing_local_mods {
                "Importing local mods & packs..."
            } else {
                "Drag & drop mods or packs here"
            };
            let drop_hint = match app.mods_tab.as_str() {
                "resourcepacks" => {
                    "Supports .smod, .hmod, .hshader, pack .zip, and unpacked folders • Unmarked .zip files install as Resource Packs"
                }
                "shaderpacks" => {
                    "Supports .smod, .hmod, .hshader, pack .zip, and unpacked folders • Unmarked .zip files install as Shader Packs"
                }
                "datapacks" => {
                    "Supports .smod, .hmod, .hshader, pack .zip, and unpacked folders • Unmarked .zip files install as Data Packs"
                }
                _ => {
                    "Supports .smod, .hmod, .hshader, pack .zip, and unpacked mod/pack folders • Auto-detects destination folder"
                }
            };
            let upload_sym = Symbol::named("upload_file")
                .or_else(|| Symbol::named("apps"))
                .expect("fallback symbol exists");

            drop_target("mods-drop-zone", "Drop mods or packs to install", false)
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .px(px(16.0))
                .py(px(12.0))
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .flex_1()
                        .min_w_0()
                        .child(
                            Icon::from(upload_sym)
                                .size(px(28.0))
                                .color(color(ColorRole::PRIMARY)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .min_w_0()
                                .flex_1()
                                .child(
                                    accessible_text("mods-drop-zone-title", drop_title)
                                        .text_size(TEXT_BODY)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(color(ColorRole::ON_SURFACE)),
                                )
                                .child(
                                    accessible_text("mods-drop-zone-hint", drop_hint)
                                        .whitespace_normal()
                                        .text_size(TEXT_AUX)
                                        .text_color(color(ColorRole::ON_SURFACE_VARIANT)),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            MaterialButton::new("mods-browse-files-btn")
                                .variant(ButtonVariant::Tonal)
                                .button_size(ButtonSize::Small)
                                .disabled(inst_missing || mod_busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_mod_file_picker(false, cx);
                                }))
                                .child("Browse Files"),
                        )
                        .child(
                            MaterialButton::new("mods-browse-folder-btn")
                                .variant(ButtonVariant::Outlined)
                                .button_size(ButtonSize::Small)
                                .disabled(inst_missing || mod_busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_mod_file_picker(true, cx);
                                }))
                                .child("Browse Folder"),
                        ),
                )
        })
        .when(supports_native, |el| {
            let (native_chip_label, native_chip_kind, native_desc, native_none) =
                match &app.cached_native_status {
                    NativeModStatus::NoNativeMods => (
                        "No Enabled Native Mods".to_string(),
                        StatusKind::Neutral,
                        "Install or enable a native Rust mod (.smod / .hmod), or import a local package below.".to_string(),
                        true,
                    ),
                    NativeModStatus::UpToDate {
                        base_version,
                        build_key,
                        built_mod_ids,
                        left_out,
                        ..
                    } => {
                        let (status_kind, extra) = if left_out.is_empty() {
                            (StatusKind::Success, String::new())
                        } else {
                            let details: Vec<String> = left_out
                                .iter()
                                .map(|m| format!("{} ({})", m.id, m.reason))
                                .collect();
                            (
                                StatusKind::Warning,
                                format!(" • Skipped ({}): {}", left_out.len(), details.join("; ")),
                            )
                        };
                        (
                            format!("Ready ({})", built_mod_ids.len()),
                            status_kind,
                            format!(
                                "Compiled {build_key} for {base_version} with: {}.{extra}",
                                built_mod_ids.join(", ")
                            ),
                            false,
                        )
                    }
                    NativeModStatus::NeedsBuild { reason, .. } => (
                        "Build Required".to_string(),
                        StatusKind::Warning,
                        reason.clone(),
                        false,
                    ),
                };
            let inst_for_build = selected_inst_id.clone();
            let inst_for_check = selected_inst_id.clone();
            let inst_missing = selected_inst_id.is_empty();
            let step_text = app
                .native_build_step
                .as_deref()
                .unwrap_or("Building native mods...")
                .to_string();

            el.child(
                MaterialCard::new("native-mods-compiler-card", CardVariant::Outlined).child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(rem(0.75))
                        .p(rem(1.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(rem(0.5))
                                .child(section_title(
                                    "mods-native-title",
                                    "Native Rust Mods Compiler & Import",
                                ))
                                .child(status_fact_chip(
                                    "mods-native-status-chip",
                                    native_chip_label,
                                    native_chip_kind,
                                )),
                        )
                        .child(supporting_info("mods-native-desc", native_desc))
                        .when(app.is_building_native, |el| {
                            el.child(notice_banner(
                                "mods-native-step-banner",
                                NoticeKind::Info,
                                step_text,
                            ))
                        })
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(rem(0.5))
                                .child(
                                    MaterialButton::new("mods-build-native-btn")
                                        .variant(ButtonVariant::Filled)
                                        .button_size(ButtonSize::Small)
                                        .disabled(
                                            inst_missing
                                                || app.is_building_native
                                                || app.is_downloading
                                                || app.is_importing_local_mods
                                                || native_none,
                                        )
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
                                .when(app.is_building_native, |el| {
                                    el.child(
                                        MaterialButton::new("mods-cancel-native-btn")
                                            .variant(ButtonVariant::Outlined)
                                            .button_size(ButtonSize::Small)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.cancel_native_build(cx);
                                            }))
                                            .child("Cancel Build"),
                                    )
                                })
                                .child(
                                    MaterialButton::new("mods-check-native-btn")
                                        .variant(ButtonVariant::Tonal)
                                        .button_size(ButtonSize::Small)
                                        .disabled(
                                            inst_missing
                                                || app.is_checking_native
                                                || app.is_building_native
                                                || app.is_importing_local_mods
                                                || native_none,
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.start_background_native_check(
                                                inst_for_check.clone(),
                                                cx,
                                            );
                                        }))
                                        .child(if app.is_checking_native {
                                            "Checking..."
                                        } else {
                                            "Check Compatibility"
                                        }),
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
                                    div().w(px(300.0)).child(
                                        TextField::new(
                                            "local-native-mod-field",
                                            &app.local_mod_path_input,
                                        )
                                        .variant(TextFieldVariant::Outlined)
                                        .placeholder(
                                            "Path to local .smod / .hmod or unpacked mod folder...",
                                        ),
                                    ),
                                )
                                .child(
                                    MaterialButton::new("import-local-native-mod-btn")
                                        .variant(ButtonVariant::Tonal)
                                        .button_size(ButtonSize::Small)
                                        .disabled(inst_missing || mod_busy)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if this.is_mod_mutation_busy() {
                                                this.set_status(
                                                    "Wait for active mod/native operations to finish first.",
                                                    cx,
                                                );
                                                return;
                                            }
                                            let raw = this
                                                .local_mod_path_input
                                                .read(cx)
                                                .value()
                                                .to_string();
                                            let cleaned =
                                                launcher_core::mc_install::clean_user_path(&raw);
                                            if cleaned.as_os_str().is_empty() {
                                                this.set_status(
                                                    "Enter a path to a .smod, .hmod, or mod project folder first.",
                                                    cx,
                                                );
                                                return;
                                            }
                                            match this
                                                .service
                                                .import_local_native_mod_into_selected(&cleaned)
                                            {
                                                Ok(entry) => {
                                                    this.bump_mod_mutation_generation();
                                                    this.refresh_installed_mods_cache();
                                                    this.refresh_storage_cache();
                                                    this.set_status(
                                                        format!(
                                                            "Imported native mod '{}' ({})!",
                                                            entry.name, entry.id
                                                        ),
                                                        cx,
                                                    );
                                                }
                                                Err(err) => this.set_status(
                                                    format!("Import failed: {err}"),
                                                    cx,
                                                ),
                                            }
                                        }))
                                        .child("Import Local Native Mod"),
                                ),
                        ),
                ),
            )
        })
        .when(is_loading_registry_banner, |el| {
            let label = if active_engine.as_str() == "horizon" {
                "Horizon"
            } else {
                "Sunrise"
            };
            el.child(
                MaterialCard::new("loading-registry-card", CardVariant::Outlined).child(
                    div().p(rem(1.0)).child(supporting_info(
                        "mods-loading-registry-info",
                        format!("Fetching live {label} Registry in the background... Showing curated mods in the meantime."),
                    )),
                ),
            )
        })
        .when(is_installed_tab && total_items == 0, |el| {
            el.child(
                MaterialCard::new("empty-installed-mods-card", CardVariant::Outlined).child(
                    div().p(rem(1.25)).child(supporting_info(
                        "mods-empty-installed-info",
                        "No local mods, resource packs, shader packs, or data packs installed for this instance yet.",
                    )),
                ),
            )
        })
        .child({
            let mut installed_by_key: HashMap<(ModKind, String), Vec<&ModEntry>> = HashMap::new();
            for inst_mod in &app.cached_installed_mods {
                installed_by_key
                    .entry((inst_mod.kind, inst_mod.id.to_ascii_lowercase()))
                    .or_default()
                    .push(inst_mod);
            }
            div().flex().flex_col().gap(rem(0.75)).children(
                page_entries.into_iter().zip(page_icons).enumerate().map(
                    |(idx, (m, icon_path))| {
                        let favicon = render_mod_favicon(&m, icon_path.as_ref());
                        let mod_for_install = m.clone();
                        let mod_for_hash = m.clone();
                        let mod_for_vt = m.clone();
                        let installed_path_opt = m.installed_path.clone();
                        let matched_installed = if installed_path_opt.is_none() {
                            installed_by_key.get(&(m.kind, m.id.to_ascii_lowercase()))
                        } else {
                            None
                        };
                        let same_release_installed = matched_installed.is_some_and(|entries| {
                            entries.iter().any(|inst| {
                                if let (Some(a), Some(b)) =
                                    (inst.sha256.as_deref(), m.sha256.as_deref())
                                {
                                    return a.eq_ignore_ascii_case(b);
                                }
                                let inst_ver = inst.version.trim();
                                let reg_ver = m.version.trim();
                                let inst_known = !inst_ver.is_empty()
                                    && !inst_ver.eq_ignore_ascii_case("local")
                                    && !inst_ver.eq_ignore_ascii_case("unknown");
                                let reg_known = !reg_ver.is_empty()
                                    && !reg_ver.eq_ignore_ascii_case("local")
                                    && !reg_ver.eq_ignore_ascii_case("unknown");
                                if inst_known && reg_known {
                                    inst_ver.eq_ignore_ascii_case(reg_ver)
                                } else {
                                    true
                                }
                            })
                        });
                        let already_installed = same_release_installed;
                        let update_installed =
                            matched_installed.is_some() && !same_release_installed;
                        let is_installable = m.download_url.as_deref().is_some_and(|u| {
                            (m.source == "Modrinth" && u.starts_with("https://modrinth.com/"))
                                || launcher_core::net::filename_from_url(u).contains('.')
                        });
                        let is_enabled = m.enabled;
                        let mod_name_toggle = m.name.clone();
                        let mod_name_remove = m.name.clone();
                        let sha_badge = m
                            .sha256
                            .as_deref()
                            .map(|h| format!("SHA-256: {}…", &h[..12.min(h.len())]))
                            .unwrap_or_else(|| "Hash: On demand".into());
                        let pin_chip = m
                            .native_pin
                            .as_deref()
                            .map(|pin| format!("Pin: {}", &pin[..8.min(pin.len())]));
                        let check_chip: Option<(String, StatusKind)> = app
                            .last_native_check
                            .as_ref()
                            .and_then(|rep| rep.mods.iter().find(|e| e.id == m.id))
                            .map(|e| match &e.status {
                                ModCheckVerdict::MadeFor => {
                                    ("Compatible".to_string(), StatusKind::Success)
                                }
                                ModCheckVerdict::Fits { .. } => {
                                    ("Fits Build".to_string(), StatusKind::Success)
                                }
                                ModCheckVerdict::Incompatible { .. } => {
                                    ("Incompatible".to_string(), StatusKind::Danger)
                                }
                                ModCheckVerdict::Refused { .. } => {
                                    ("Refused".to_string(), StatusKind::Danger)
                                }
                            });

                        MaterialCard::new(
                            format!("mod-card-{current_page}-{idx}-{}", m.id),
                            CardVariant::Outlined,
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_start()
                                .gap(rem(0.85))
                                .p(rem(1.0))
                                .child(favicon)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(rem(0.45))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .flex_wrap()
                                                .items_center()
                                                .justify_between()
                                                .gap(rem(0.5))
                                                .child(section_title(
                                                    format!("mod-title-{current_page}-{idx}-{}", m.id),
                                                    format!("{} (v{})", m.name, m.version),
                                                ))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .flex_row()
                                                        .flex_wrap()
                                                        .gap(rem(0.35))
                                                        .when(installed_path_opt.is_some(), |el| {
                                                            el.child(status_fact_chip(
                                                                format!(
                                                                    "mod-state-{current_page}-{idx}-{}",
                                                                    m.id
                                                                ),
                                                                if is_enabled {
                                                                    "Enabled"
                                                                } else {
                                                                    "Disabled"
                                                                },
                                                                if is_enabled {
                                                                    StatusKind::Success
                                                                } else {
                                                                    StatusKind::Neutral
                                                                },
                                                            ))
                                                        })
                                                        .child(status_fact_chip(
                                                            format!("mod-kind-{current_page}-{idx}-{}", m.id),
                                                            m.kind.label(),
                                                            StatusKind::Tonal,
                                                        ))
                                                        .when(m.uses_mixins, |el| {
                                                            el.child(status_fact_chip(
                                                                format!("mod-mixins-{current_page}-{idx}-{}", m.id),
                                                                "Mixins",
                                                                StatusKind::Warning,
                                                            ))
                                                        })
                                                        .when_some(pin_chip, |el, label| {
                                                            el.child(status_fact_chip(
                                                                format!("mod-pin-{current_page}-{idx}-{}", m.id),
                                                                label,
                                                                StatusKind::Neutral,
                                                            ))
                                                        })
                                                        .when_some(check_chip, |el, (label, kind)| {
                                                            el.child(status_fact_chip(
                                                                format!("mod-check-{current_page}-{idx}-{}", m.id),
                                                                label,
                                                                kind,
                                                            ))
                                                        })
                                                        .child(status_fact_chip(
                                                            format!("mod-src-{current_page}-{idx}-{}", m.id),
                                                            m.source.clone(),
                                                            StatusKind::Neutral,
                                                        ))
                                                        .child(status_fact_chip(
                                                            format!("mod-sha-{current_page}-{idx}-{}", m.id),
                                                            sha_badge,
                                                            StatusKind::Success,
                                                        )),
                                                ),
                                        )
                                        .child(supporting_info(
                                            format!("mod-desc-{current_page}-{idx}-{}", m.id),
                                            format!("by {} — {}", m.author, m.summary),
                                        ))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .flex_wrap()
                                                .gap(rem(0.5))
                                                .pt(rem(0.25))
                                                .when(already_installed, |el| {
                                                    el.child(status_fact_chip(
                                                        format!(
                                                            "mod-installed-badge-{current_page}-{idx}-{}",
                                                            m.id
                                                        ),
                                                        "Installed",
                                                        StatusKind::Success,
                                                    ))
                                                })
                                                .when(
                                                    installed_path_opt.is_none()
                                                        && !already_installed
                                                        && is_installable,
                                                    |el| {
                                                        el.child(
                                                            MaterialButton::new(format!(
                                                                "install-mod-{current_page}-{idx}-{}",
                                                                m.id
                                                            ))
                                                            .variant(ButtonVariant::Filled)
                                                            .button_size(ButtonSize::Small)
                                                            .disabled(mod_busy)
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.start_background_mod_install(
                                                                        mod_for_install.clone(),
                                                                        cx,
                                                                    );
                                                                },
                                                            ))
                                                            .child(if app.is_installing_mod {
                                                                "Installing..."
                                                            } else if update_installed {
                                                                "Update"
                                                            } else {
                                                                "Install"
                                                            }),
                                                        )
                                                    },
                                                )
                                                .when_some(
                                                    installed_path_opt,
                                                    |el, path_for_toggle| {
                                                        let path_for_remove =
                                                            path_for_toggle.clone();
                                                        el.child(
                                                            MaterialButton::new(format!(
                                                                "toggle-mod-{current_page}-{idx}-{}",
                                                                m.id
                                                            ))
                                                            .variant(ButtonVariant::Filled)
                                                            .button_size(ButtonSize::Small)
                                                            .disabled(mod_busy)
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if this.is_mod_mutation_busy() {
                                                                        this.set_status(
                                                                            "Wait for active mod/native operations to finish first.",
                                                                            cx,
                                                                        );
                                                                        return;
                                                                    }
                                                                    let res = if let Some(inst) =
                                                                        this.service
                                                                            .selected_instance()
                                                                            .cloned()
                                                                    {
                                                                        toggle_installed_mod_for_instance(
                                                                            &path_for_toggle,
                                                                            &inst.game_dir,
                                                                            &inst.engine,
                                                                        )
                                                                    } else {
                                                                        toggle_installed_mod(
                                                                            &path_for_toggle,
                                                                        )
                                                                    };
                                                                    match res {
                                                                        Ok(_) => {
                                                                            this.bump_mod_mutation_generation();
                                                                            this.refresh_installed_mods_cache();
                                                                            let action =
                                                                                if is_enabled {
                                                                                    "Disabled"
                                                                                } else {
                                                                                    "Enabled"
                                                                                };
                                                                            this.set_status(
                                                                                format!("{action} '{mod_name_toggle}'."),
                                                                                cx,
                                                                            );
                                                                        }
                                                                        Err(err) => this.set_status(
                                                                            format!(
                                                                                "Toggle failed: {err}"
                                                                            ),
                                                                            cx,
                                                                        ),
                                                                    }
                                                                },
                                                            ))
                                                            .child(if is_enabled {
                                                                "Disable"
                                                            } else {
                                                                "Enable"
                                                            }),
                                                        )
                                                        .child(
                                                            MaterialButton::new(format!(
                                                                "remove-mod-{current_page}-{idx}-{}",
                                                                m.id
                                                            ))
                                                            .variant(ButtonVariant::Outlined)
                                                            .button_size(ButtonSize::Small)
                                                            .disabled(mod_busy)
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if this.is_mod_mutation_busy() {
                                                                        this.set_status(
                                                                            "Wait for active mod/native operations to finish first.",
                                                                            cx,
                                                                        );
                                                                        return;
                                                                    }
                                                                    match launcher_core::mods::remove_installed_mod(
                                                                        &path_for_remove,
                                                                    ) {
                                                                        Ok(()) => {
                                                                            this.bump_mod_mutation_generation();
                                                                            this.refresh_installed_mods_cache();
                                                                            this.refresh_storage_cache();
                                                                            this.set_status(
                                                                                format!("Removed '{mod_name_remove}'."),
                                                                                cx,
                                                                            );
                                                                        }
                                                                        Err(err) => this.set_status(
                                                                            format!(
                                                                                "Remove failed: {err}"
                                                                            ),
                                                                            cx,
                                                                        ),
                                                                    }
                                                                },
                                                            ))
                                                            .child("Remove"),
                                                        )
                                                    },
                                                )
                                                .child(
                                                    MaterialButton::new(format!(
                                                        "verify-hash-{current_page}-{idx}-{}",
                                                        m.id
                                                    ))
                                                    .variant(ButtonVariant::Tonal)
                                                    .button_size(ButtonSize::Small)
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            match this
                                                                .service
                                                                .verify_mod_hash(&mod_for_hash)
                                                            {
                                                                Ok(hash) => this.set_status(
                                                                    format!(
                                                                        "Verified SHA-256 for '{}': {hash}",
                                                                        mod_for_hash.name
                                                                    ),
                                                                    cx,
                                                                ),
                                                                Err(err) => this.set_status(
                                                                    format!("Hash check: {err}"),
                                                                    cx,
                                                                ),
                                                            }
                                                        },
                                                    ))
                                                    .child("Verify Hashsum"),
                                                )
                                                .child(
                                                    MaterialButton::new(format!(
                                                        "vt-scan-{current_page}-{idx}-{}",
                                                        m.id
                                                    ))
                                                    .variant(ButtonVariant::Outlined)
                                                    .button_size(ButtonSize::Small)
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            match this
                                                                .service
                                                                .open_mod_in_virustotal(&mod_for_vt)
                                                            {
                                                                Ok(url) => this.set_status(
                                                                    format!(
                                                                        "Opened VirusTotal scan link: {url}"
                                                                    ),
                                                                    cx,
                                                                ),
                                                                Err(err) => this.set_status(
                                                                    format!(
                                                                        "VirusTotal error: {err}"
                                                                    ),
                                                                    cx,
                                                                ),
                                                            }
                                                        },
                                                    ))
                                                    .child("Scan on VirusTotal"),
                                                ),
                                        ),
                                ),
                        )
                    },
                ),
            )
        })
        .when(total_items > 0, |el| {
            el.child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(rem(0.75))
                    .pt(rem(0.5))
                    .child(supporting_info(
                        "mods-pagination-summary",
                        format!(
                            "Showing {}-{} of {} • Page {} of {}",
                            start + 1,
                            end,
                            total_items,
                            current_page + 1,
                            total_pages
                        ),
                    ))
                    .when(total_pages > 1, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(rem(0.35))
                                .child(
                                    MaterialButton::new("mods-page-prev")
                                        .variant(ButtonVariant::Outlined)
                                        .button_size(ButtonSize::Small)
                                        .disabled(current_page == 0)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.mods_page = current_page.saturating_sub(1);
                                            this.scroll_main_to_top();
                                            cx.notify();
                                        }))
                                        .child("Previous"),
                                )
                                .children(page_buttons.into_iter().map(|p| {
                                    let is_cur = p == current_page;
                                    MaterialButton::new(format!("mods-page-btn-{p}"))
                                        .variant(if is_cur {
                                            ButtonVariant::Filled
                                        } else {
                                            ButtonVariant::Outlined
                                        })
                                        .button_size(ButtonSize::Small)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.mods_page = p;
                                            this.scroll_main_to_top();
                                            cx.notify();
                                        }))
                                        .child(format!("{}", p + 1))
                                }))
                                .child(
                                    MaterialButton::new("mods-page-next")
                                        .variant(ButtonVariant::Outlined)
                                        .button_size(ButtonSize::Small)
                                        .disabled(current_page + 1 >= total_pages)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.mods_page =
                                                (current_page + 1).min(total_pages - 1);
                                            this.scroll_main_to_top();
                                            cx.notify();
                                        }))
                                        .child("Next"),
                                ),
                        )
                    }),
            )
        })
}
