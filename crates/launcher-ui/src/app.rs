//! Root Material 3 Expressive shell (`NavigationRail` + `TopAppBar` + routed feature pages).

use crate::pages;
use crate::theme_bridge;
use gpui::{prelude::*, *};
use gpui_kit_material::icons::Symbol;
use gpui_kit_material::{prelude::*, theme};
use launcher_core::console::LogLevel;
use launcher_core::engine::EngineId;
use launcher_core::mods::{ModEntry, ModKind};
use launcher_core::settings::AppearanceMode;
use launcher_core::LauncherService;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Home,
    Instances,
    Mods,
    Worlds,
    Servers,
    Skins,
    Console,
    Settings,
}

impl Route {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Instances => "instances",
            Self::Mods => "mods",
            Self::Worlds => "worlds",
            Self::Servers => "servers",
            Self::Skins => "skins",
            Self::Console => "console",
            Self::Settings => "settings",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "instances" => Self::Instances,
            "mods" => Self::Mods,
            "worlds" => Self::Worlds,
            "servers" => Self::Servers,
            "skins" => Self::Skins,
            "console" => Self::Console,
            "settings" => Self::Settings,
            _ => Self::Home,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Home => "Play",
            Self::Instances => "Instances",
            Self::Mods => "Mods & Packs",
            Self::Worlds => "Worlds",
            Self::Servers => "Dedicated Servers",
            Self::Skins => "Local Skins",
            Self::Console => "Console & Logs",
            Self::Settings => "Settings",
        }
    }
}

pub struct LauncherApp {
    pub service: LauncherService,
    pub route: Route,
    pub rail_expanded: bool,
    pub engine_filter: Option<EngineId>,
    pub mods_tab: String,
    pub mods_kind: ModKind,
    pub live_modrinth_results: Vec<ModEntry>,
    pub server_tab: String,
    pub selected_server_idx: usize,
    pub status_banner: Option<String>,
}

impl LauncherApp {
    pub fn new(service: LauncherService) -> Self {
        Self {
            service,
            route: Route::Home,
            rail_expanded: true,
            engine_filter: None,
            mods_tab: "discover".into(),
            mods_kind: ModKind::NativeMod,
            live_modrinth_results: Vec::new(),
            server_tab: "overview".into(),
            selected_server_idx: 0,
            status_banner: None,
        }
    }

    pub fn set_status(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        let msg = msg.into();
        self.service.log(LogLevel::Info, "ui", msg.clone());
        self.status_banner = Some(msg);
        cx.notify();
    }

    pub fn apply_current_theme(&self, window: &mut Window, cx: &mut App) {
        let scheme = theme_bridge::scheme_from_settings(&self.service.settings.theme);
        theme::apply_scheme(scheme, window, cx);
    }

    fn nav_icon(name: &str) -> NavIcon {
        let sym = Symbol::named(name)
            .or_else(|| Symbol::named("apps"))
            .expect("fallback symbol exists");
        NavIcon::symbol(sym)
    }

    fn render_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let items = vec![
            NavItem::new("home", "Play", Self::nav_icon("play_arrow")),
            NavItem::new("instances", "Instances", Self::nav_icon("folder_open")),
            NavItem::new("mods", "Mods", Self::nav_icon("extension")),
            NavItem::new("worlds", "Worlds", Self::nav_icon("public")),
            NavItem::new("servers", "Servers", Self::nav_icon("dns")),
            NavItem::new("skins", "Skins", Self::nav_icon("checkroom")),
            NavItem::new("console", "Console", Self::nav_icon("terminal")),
            NavItem::new("settings", "Settings", Self::nav_icon("settings")),
        ];

        NavigationRail::new("launcher-rail", "Primary Navigation")
            .container(ColorRole::SURFACE_CONTAINER)
            .items(items)
            .selected(self.route.as_str())
            .expanded(self.rail_expanded)
            .on_change(cx.listener(|this, val: &SharedString, _, cx| {
                this.route = Route::from_str(val.as_ref());
                cx.notify();
            }))
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_profile = self
            .service
            .active_profile()
            .map(|p| format!("Offline: {}", p.username))
            .unwrap_or_else(|| "Offline: Player".into());

        let is_dark = self.service.settings.theme.mode == AppearanceMode::Dark;
        let mode_label = if is_dark { "Light" } else { "Dark" };

        let engine_subtitle = self
            .service
            .selected_instance()
            .map(|inst| format!("{} • Engine: {}", inst.name, inst.engine))
            .unwrap_or_else(|| "Sunrise & Horizon Rust Multi-Engine".into());

        TopAppBar::new("launcher-top-bar", TopAppBarVariant::Small)
            .title(self.route.title())
            .subtitle(engine_subtitle)
            .action(
                AssistChip::new("offline-profile-chip", active_profile).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.route = Route::Skins;
                        cx.notify();
                    },
                )),
            )
            .action(
                MaterialButton::new("toggle-theme-btn")
                    .variant(ButtonVariant::Tonal)
                    .button_size(ButtonSize::Small)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.service.settings.theme.mode = match this.service.settings.theme.mode {
                            AppearanceMode::Dark => AppearanceMode::Light,
                            AppearanceMode::Light => AppearanceMode::Dark,
                        };
                        let _ = this.service.save_all();
                        this.apply_current_theme(window, cx);
                        cx.notify();
                    }))
                    .child(mode_label),
            )
    }
}

impl Render for LauncherApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page_content: AnyElement = match self.route {
            Route::Home => pages::home::render(self, cx).into_any_element(),
            Route::Instances => pages::instances::render(self, cx).into_any_element(),
            Route::Mods => pages::mods::render(self, cx).into_any_element(),
            Route::Worlds => pages::worlds::render(self, cx).into_any_element(),
            Route::Servers => pages::servers::render(self, cx).into_any_element(),
            Route::Skins => pages::skins::render(self, cx).into_any_element(),
            Route::Console => pages::console::render(self, cx).into_any_element(),
            Route::Settings => pages::settings::render(self, cx).into_any_element(),
        };

        div()
            .flex()
            .flex_row()
            .size_full()
            .bg(color(ColorRole::SURFACE))
            .text_color(color(ColorRole::ON_SURFACE))
            .child(self.render_rail(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .h_full()
                    .overflow_hidden()
                    .child(self.render_top_bar(cx))
                    .when_some(self.status_banner.clone(), |el, msg| {
                        el.child(
                            div()
                                .px(rem(1.5))
                                .pt(rem(0.75))
                                .child(notice_banner("status-banner", NoticeKind::Info, msg)),
                        )
                    })
                    .child(
                        div()
                            .id("main-scroll-pane")
                            .flex_1()
                            .p(rem(1.5))
                            .overflow_y_scroll()
                            .child(page_content),
                    ),
            )
    }
}
