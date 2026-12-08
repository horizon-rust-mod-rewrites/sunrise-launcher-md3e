//! Settings page: Material 3 Expressive appearance, contrast, language, and storage cleanup.

use crate::app::LauncherApp;
use crate::theme_bridge;
use gpui::{prelude::*, *};
use gpui_kit_material::prelude::*;
use launcher_core::i18n::SUPPORTED_LANGUAGES;
use launcher_core::settings::{AppearanceMode, ContrastLevel};
use launcher_core::storage::{StorageReport, format_bytes};

pub fn render(app: &LauncherApp, cx: &mut Context<LauncherApp>) -> impl IntoElement {
    let theme_cfg = app.service.settings.theme.clone();
    let current_lang = app.service.settings.language.clone();
    let report = &app.cached_storage_report;

    div()
        .flex()
        .flex_col()
        .gap(rem(1.25))
        .child(
            MaterialCard::new("appearance-card", CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.75))
                    .p(rem(1.0))
                    .child(section_title("set-appearance-title", "Material 3 Expressive Appearance"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(rem(0.5))
                            .child(
                                FilterChip::new("mode-light", "Light")
                                    .selected(theme_cfg.mode == AppearanceMode::Light)
                                    .on_toggle(cx.listener(|this, _, window, cx| {
                                        this.service.settings.theme.mode = AppearanceMode::Light;
                                        let _ = this.service.save_all();
                                        this.apply_current_theme(window, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                FilterChip::new("mode-dark", "Dark")
                                    .selected(theme_cfg.mode == AppearanceMode::Dark)
                                    .on_toggle(cx.listener(|this, _, window, cx| {
                                        this.service.settings.theme.mode = AppearanceMode::Dark;
                                        let _ = this.service.save_all();
                                        this.apply_current_theme(window, cx);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(rem(0.5))
                            .children(theme_bridge::PRESET_OPTIONS.iter().map(|(key, label)| {
                                let preset_key = (*key).to_string();
                                let is_selected = theme_cfg.preset.eq_ignore_ascii_case(key);
                                FilterChip::new(format!("preset-{key}"), *label)
                                    .selected(is_selected)
                                    .on_toggle(cx.listener(move |this, _, window, cx| {
                                        this.service.settings.theme.preset = preset_key.clone();
                                        let _ = this.service.save_all();
                                        this.apply_current_theme(window, cx);
                                        cx.notify();
                                    }))
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(rem(0.5))
                            .child(
                                FilterChip::new("contrast-std", "Standard Contrast")
                                    .selected(theme_cfg.contrast == ContrastLevel::Standard)
                                    .on_toggle(cx.listener(|this, _, window, cx| {
                                        this.service.settings.theme.contrast = ContrastLevel::Standard;
                                        let _ = this.service.save_all();
                                        this.apply_current_theme(window, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                FilterChip::new("contrast-med", "Medium Contrast")
                                    .selected(theme_cfg.contrast == ContrastLevel::Medium)
                                    .on_toggle(cx.listener(|this, _, window, cx| {
                                        this.service.settings.theme.contrast = ContrastLevel::Medium;
                                        let _ = this.service.save_all();
                                        this.apply_current_theme(window, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                FilterChip::new("contrast-high", "High Contrast")
                                    .selected(theme_cfg.contrast == ContrastLevel::High)
                                    .on_toggle(cx.listener(|this, _, window, cx| {
                                        this.service.settings.theme.contrast = ContrastLevel::High;
                                        let _ = this.service.save_all();
                                        this.apply_current_theme(window, cx);
                                        cx.notify();
                                    })),
                            ),
                    ),
            ),
        )
        .child(
            MaterialCard::new("language-card", CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.75))
                    .p(rem(1.0))
                    .child(section_title("set-lang-title", "Language"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(rem(0.5))
                            .children(SUPPORTED_LANGUAGES.iter().map(|(code, label)| {
                                let code_str = (*code).to_string();
                                FilterChip::new(format!("lang-{code}"), *label)
                                    .selected(current_lang == *code)
                                    .on_toggle(cx.listener(move |this, _, _, cx| {
                                        this.service.settings.language = code_str.clone();
                                        let _ = this.service.save_all();
                                        cx.notify();
                                    }))
                            })),
                    ),
            ),
        )
        .child(
            MaterialCard::new("storage-card", CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.75))
                    .p(rem(1.0))
                    .child(section_title("set-storage-title", "Storage & Data Folder"))
                    .child(supporting_info("set-data-root", format!(
                        "Data Root: {}",
                        app.service.data_root().display()
                    )))
                    .child(supporting_info("set-storage-summary", format!(
                        "Total: {} (Builds: {}, Instances: {}, Servers: {}, Caches: {})",
                        format_bytes(report.total_bytes()),
                        format_bytes(report.builds_bytes),
                        format_bytes(report.instances_bytes),
                        format_bytes(report.servers_bytes),
                        format_bytes(report.caches_bytes),
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(rem(0.5))
                            .child(
                                MaterialButton::new("clear-cache-btn")
                                    .variant(ButtonVariant::Tonal)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        match StorageReport::clear_caches(&this.service.data_root()) {
                                            Ok(freed) => {
                                                this.refresh_storage_cache();
                                                this.set_status(
                                                    format!("Cleared cache: freed {}", format_bytes(freed)),
                                                    cx,
                                                );
                                            }
                                            Err(e) => this.set_status(format!("Cache clear failed: {e}"), cx),
                                        }
                                    }))
                                    .child("Clear Cached Downloads"),
                            )
                            .child(
                                MaterialButton::new("refresh-storage-btn")
                                    .variant(ButtonVariant::Outlined)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_storage_cache();
                                        cx.notify();
                                    }))
                                    .child("Refresh"),
                            ),
                    ),
            ),
        )
}
