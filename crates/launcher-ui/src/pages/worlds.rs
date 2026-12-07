//! Worlds page: single-player world list, direct play, backup, copy, delete, and data packs.

use crate::app::LauncherApp;
use gpui::{prelude::*, *};
use gpui_kit_material::prelude::*;
use launcher_core::storage::format_bytes;
use launcher_core::worlds::{backup_world, copy_world};

pub fn render(app: &LauncherApp, cx: &mut Context<LauncherApp>) -> impl IntoElement {
    let worlds = app.service.worlds_for_selected();

    div()
        .flex()
        .flex_col()
        .gap(rem(1.0))
        .child(section_title("worlds-heading", "Single-Player Worlds"))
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
        .children(worlds.into_iter().map(|w| {
            let folder_play = w.folder_name.clone();
            let folder_backup = w.folder_name.clone();
            let folder_copy = w.folder_name.clone();
            MaterialCard::new(format!("world-card-{}", w.folder_name), CardVariant::Outlined).child(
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
                            .child(section_title(format!("world-title-{}", w.folder_name), w.display_name))
                            .child(supporting_info(format!("world-meta-{}", w.folder_name), format!(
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
                                MaterialButton::new(format!("world-play-{}", w.folder_name))
                                    .variant(ButtonVariant::Filled)
                                    .button_size(ButtonSize::Small)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(inst) = this.service.selected_instance().cloned() {
                                            match this
                                                .service
                                                .prepare_launch_command(&inst.id, Some(&folder_play))
                                            {
                                                Ok(cmd) => this.set_status(
                                                    format!("Launching straight into world '{folder_play}': {}", cmd.program.display()),
                                                    cx,
                                                ),
                                                Err(e) => this.set_status(format!("Error: {e}"), cx),
                                            }
                                        }
                                    }))
                                    .child("Play"),
                            )
                            .child(
                                MaterialButton::new(format!("world-backup-{}", w.folder_name))
                                    .variant(ButtonVariant::Tonal)
                                    .button_size(ButtonSize::Small)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(inst) = this.service.selected_instance().cloned() {
                                            match backup_world(&inst.game_dir, &folder_backup) {
                                                Ok(zip) => this.set_status(
                                                    format!("Backed up world to {}", zip.display()),
                                                    cx,
                                                ),
                                                Err(e) => this.set_status(format!("Backup failed: {e}"), cx),
                                            }
                                        }
                                    }))
                                    .child("Back up"),
                            )
                            .child(
                                MaterialButton::new(format!("world-copy-{}", w.folder_name))
                                    .variant(ButtonVariant::Outlined)
                                    .button_size(ButtonSize::Small)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(inst) = this.service.selected_instance().cloned() {
                                            match copy_world(&inst.game_dir, &folder_copy) {
                                                Ok(dst) => this.set_status(
                                                    format!("Copied world to {}", dst.display()),
                                                    cx,
                                                ),
                                                Err(e) => this.set_status(format!("Copy failed: {e}"), cx),
                                            }
                                        }
                                    }))
                                    .child("Copy"),
                            ),
                    ),
            )
        }))
}
