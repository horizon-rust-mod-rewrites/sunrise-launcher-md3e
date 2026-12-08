//! Worlds page: single-player world list, direct play, backup, copy, delete, and data packs.

use crate::app::LauncherApp;
use gpui::{prelude::*, *};
use gpui_kit_material::prelude::*;
use launcher_core::storage::format_bytes;
use launcher_core::worlds::{backup_world, copy_world, delete_world};

pub fn render(app: &LauncherApp, cx: &mut Context<LauncherApp>) -> impl IntoElement {
    let worlds = app.cached_worlds.clone();
    let screenshots = app.cached_screenshots.clone();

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
                .child(section_title("worlds-heading", "Single-Player Worlds"))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(rem(0.5))
                        .child(
                            MaterialButton::new("worlds-open-saves-btn")
                                .variant(ButtonVariant::Outlined)
                                .button_size(ButtonSize::Small)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(inst) = this.service.selected_instance().cloned() {
                                        let saves = inst.game_dir.join("saves");
                                        let _ = std::fs::create_dir_all(&saves);
                                        match launcher_core::storage::open_path_in_file_manager(&saves) {
                                            Ok(()) => this.set_status(format!("Opened {}", saves.display()), cx),
                                            Err(e) => this.set_status(format!("Open folder failed: {e}"), cx),
                                        }
                                    }
                                }))
                                .child("Open Saves Folder"),
                        )
                        .child(
                            MaterialButton::new("worlds-refresh-btn")
                                .variant(ButtonVariant::Tonal)
                                .button_size(ButtonSize::Small)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.refresh_worlds_cache();
                                    this.set_status("Refreshed worlds & screenshots.", cx);
                                }))
                                .child("Refresh"),
                        ),
                ),
        )
        .when(worlds.is_empty(), |el| {
            el.child(
                MaterialCard::new("empty-worlds-card", CardVariant::Outlined).child(
                    div()
                        .p(rem(1.25))
                        .child(supporting_info(
                            "worlds-empty-info",
                            "No worlds found in the selected instance's saves/ directory yet.",
                        )),
                ),
            )
        })
        .children(worlds.into_iter().enumerate().map(|(idx, w)| {
            let folder_play = w.folder_name.clone();
            let folder_backup = w.folder_name.clone();
            let folder_copy = w.folder_name.clone();
            let folder_delete = w.folder_name.clone();
            let id_suffix = format!("{idx}-{}", w.folder_name);

            MaterialCard::new(format!("world-card-{id_suffix}"), CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .p(rem(1.0))
                    .gap(rem(1.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(rem(0.25))
                            .child(section_title(format!("world-title-{id_suffix}"), w.display_name))
                            .child(supporting_info(format!("world-meta-{id_suffix}"), format!(
                                "{} • {} • {} data pack(s)",
                                w.game_mode,
                                format_bytes(w.size_bytes),
                                w.datapacks.len()
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(rem(0.5))
                            .child(
                                MaterialButton::new(format!("world-play-{id_suffix}"))
                                    .variant(ButtonVariant::Filled)
                                    .button_size(ButtonSize::Small)
                                    .disabled(app.is_downloading)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(inst) = this.service.selected_instance().cloned() {
                                            this.start_background_download(
                                                inst.id,
                                                true,
                                                Some(folder_play.clone()),
                                                cx,
                                            );
                                        }
                                    }))
                                    .child("Play"),
                            )
                            .child(
                                MaterialButton::new(format!("world-backup-{id_suffix}"))
                                    .variant(ButtonVariant::Tonal)
                                    .button_size(ButtonSize::Small)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(inst) = this.service.selected_instance().cloned() {
                                            match backup_world(&inst.game_dir, &folder_backup) {
                                                Ok(zip) => {
                                                    this.refresh_storage_cache();
                                                    this.set_status(
                                                        format!("Backed up world to {}", zip.display()),
                                                        cx,
                                                    );
                                                }
                                                Err(e) => this.set_status(format!("Backup failed: {e}"), cx),
                                            }
                                        }
                                    }))
                                    .child("Back up"),
                            )
                            .child(
                                MaterialButton::new(format!("world-copy-{id_suffix}"))
                                    .variant(ButtonVariant::Outlined)
                                    .button_size(ButtonSize::Small)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(inst) = this.service.selected_instance().cloned() {
                                            match copy_world(&inst.game_dir, &folder_copy) {
                                                Ok(dst) => {
                                                    this.refresh_worlds_cache();
                                                    this.refresh_storage_cache();
                                                    this.set_status(
                                                        format!("Copied world to {}", dst.display()),
                                                        cx,
                                                    );
                                                }
                                                Err(e) => this.set_status(format!("Copy failed: {e}"), cx),
                                            }
                                        }
                                    }))
                                    .child("Copy"),
                            )
                            .child(
                                MaterialButton::new(format!("world-delete-{id_suffix}"))
                                    .variant(ButtonVariant::Outlined)
                                    .button_size(ButtonSize::Small)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(inst) = this.service.selected_instance().cloned() {
                                            match delete_world(&inst.game_dir, &folder_delete) {
                                                Ok(()) => {
                                                    this.refresh_worlds_cache();
                                                    this.refresh_storage_cache();
                                                    this.set_status(
                                                        format!("Deleted world '{folder_delete}'."),
                                                        cx,
                                                    );
                                                }
                                                Err(e) => this.set_status(format!("Delete failed: {e}"), cx),
                                            }
                                        }
                                    }))
                                    .child("Delete"),
                            ),
                    ),
            )
        }))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .pt(rem(0.75))
                .child(section_title("screenshots-heading", format!("Screenshots ({})", screenshots.len())))
                .child(
                    MaterialButton::new("open-screenshots-dir-btn")
                        .variant(ButtonVariant::Outlined)
                        .button_size(ButtonSize::Small)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(inst) = this.service.selected_instance().cloned() {
                                let dir = inst.game_dir.join("screenshots");
                                let _ = std::fs::create_dir_all(&dir);
                                match launcher_core::storage::open_path_in_file_manager(&dir) {
                                    Ok(()) => this.set_status(format!("Opened {}", dir.display()), cx),
                                    Err(e) => this.set_status(format!("Open folder failed: {e}"), cx),
                                }
                            }
                        }))
                        .child("Open Screenshots Folder"),
                ),
        )
        .when(screenshots.is_empty(), |el| {
            el.child(
                MaterialCard::new("empty-screenshots-card", CardVariant::Outlined).child(
                    div().p(rem(1.0)).child(supporting_info(
                        "screenshots-empty-info",
                        "No screenshots found in the selected instance's screenshots/ directory.",
                    )),
                ),
            )
        })
        .children(screenshots.into_iter().enumerate().map(|(idx, s)| {
            let s_path = s.path.clone();
            let s_name = s.name.clone();
            MaterialCard::new(format!("screenshot-card-{idx}-{}", s.name), CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .p(rem(0.85))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(rem(0.15))
                            .child(section_title(format!("ss-title-{idx}"), s.name))
                            .child(supporting_info(
                                format!("ss-meta-{idx}"),
                                format!(
                                    "{} • {}",
                                    format_bytes(s.size_bytes),
                                    s.taken_at
                                        .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
                                        .unwrap_or_else(|| "Unknown time".into())
                                ),
                            )),
                    )
                    .child(
                        MaterialButton::new(format!("ss-del-{idx}"))
                            .variant(ButtonVariant::Outlined)
                            .button_size(ButtonSize::Small)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                match launcher_core::screenshots::delete_screenshot(&s_path) {
                                    Ok(()) => {
                                        this.refresh_worlds_cache();
                                        this.refresh_storage_cache();
                                        this.set_status(format!("Deleted screenshot '{s_name}'."), cx);
                                    }
                                    Err(e) => this.set_status(format!("Delete failed: {e}"), cx),
                                }
                            }))
                            .child("Delete"),
                    ),
            )
        }))
}
