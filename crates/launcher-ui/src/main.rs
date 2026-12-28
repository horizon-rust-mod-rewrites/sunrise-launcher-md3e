//! Entrypoint for Sunrise Launcher MD3E built on GPUI + `gpui-kit-material`.

extern crate gpui_kit as gpui;

mod app;
mod pages;
mod theme_bridge;

use app::LauncherApp;
use engine_horizon::{HorizonEngine, HorizonModProvider};
use engine_sunrise::{SunriseEngine, SunriseModProvider};
use gpui::{TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_kit_material::icons::Assets;
use gpui_kit_material::theme;
use launcher_core::engine::EngineRegistry;
use launcher_core::mods::ModProvider;
use launcher_core::LauncherService;
use std::io::Write;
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
    if let Some(code) = launcher_core::native_mods::horizon_native::maybe_run_rustc_wrapper() {
        std::process::exit(code);
    }
    let service = create_launcher_service().expect("failed to initialize decoupled launcher core");
    let crash_log_path = service.data_root().join("crash.log");
    std::panic::set_hook(Box::new(move |info| {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let msg = format!("[{secs}] Sunrise Launcher MD3E panic: {info}\n");
        eprintln!("{msg}");
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&crash_log_path)
        {
            let _ = file.write_all(msg.as_bytes());
        }
    }));
    let initial_scheme = theme_bridge::scheme_from_settings(&service.settings.theme);
    launcher_core::self_update::cleanup_old_update_files();

    gpui_kit::application()
        .with_assets(Assets::new())
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_kit_material::init(cx);
            theme::init_component_theme(initial_scheme, 1.0, cx);

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(
                    None,
                    size(px(1160.0), px(760.0)),
                    cx,
                )),
                titlebar: Some(TitlebarOptions {
                    title: Some("Sunrise Launcher MD3E".into()),
                    appears_transparent: false,
                    traffic_light_position: None,
                }),
                ..Default::default()
            };

            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| LauncherApp::new(service, window, cx))
            })
            .detach_and_log_err(cx);
        });
}
