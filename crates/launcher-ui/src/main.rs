//! Entrypoint for Sunrise Launcher MD3E built on GPUI + `gpui-kit-material`.

extern crate gpui_kit as gpui;

mod app;
mod pages;
mod theme_bridge;

use app::LauncherApp;
use engine_horizon::{HorizonEngine, HorizonModProvider};
use engine_sunrise::{SunriseEngine, SunriseModProvider};
use gpui::{WindowOptions, prelude::*};
use gpui_kit_material::icons::Assets;
use gpui_kit_material::theme;
use launcher_core::engine::EngineRegistry;
use launcher_core::mods::ModProvider;
use launcher_core::LauncherService;
use std::sync::Arc;

fn create_launcher_service() -> anyhow::Result<LauncherService> {
    let mut engines = EngineRegistry::new();
    engines.register(Arc::new(SunriseEngine::new()));
    engines.register(Arc::new(HorizonEngine::new()));

    let providers: Vec<Arc<dyn ModProvider>> = vec![
        Arc::new(SunriseModProvider),
        Arc::new(HorizonModProvider),
    ];

    LauncherService::open(engines, providers)
}

fn main() {
    let service = create_launcher_service().expect("failed to initialize decoupled launcher core");
    let crash_log_path = service.data_root().join("crash.log");
    std::panic::set_hook(Box::new(move |info| {
        let msg = format!("Sunrise Launcher MD3E panic: {info}\n");
        let _ = std::fs::write(&crash_log_path, msg);
    }));
    let initial_scheme = theme_bridge::scheme_from_settings(&service.settings.theme);

    gpui_kit::application()
        .with_assets(Assets::new())
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_kit_material::init(cx);
            theme::init_component_theme(initial_scheme, 1.0, cx);

            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|_| LauncherApp::new(service))
            })
            .detach_and_log_err(cx);
        });
}
