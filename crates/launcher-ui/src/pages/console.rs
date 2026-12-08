//! Live Console page with Follow toggle and real mclo.gs privacy-scrubbed upload.

use crate::app::LauncherApp;
use gpui::{prelude::*, *};
use gpui_kit_material::prelude::*;

pub fn render(app: &LauncherApp, cx: &mut Context<LauncherApp>) -> impl IntoElement {
    let (lines, follow) = app
        .service
        .console
        .lock()
        .map(|buf| (buf.lines.clone(), buf.follow))
        .unwrap_or_default();

    let display_lines: Vec<_> = if follow {
        lines.into_iter().rev().take(200).collect()
    } else {
        lines.into_iter().rev().take(200).collect::<Vec<_>>().into_iter().rev().collect()
    };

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
                .child(section_title("console-heading", "Game & Launcher Console"))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(rem(0.75))
                        .child(
                            MaterialSwitch::new("console-follow", "Follow")
                                .show_label(true)
                                .checked(follow)
                                .on_change(cx.listener(|this, on: &bool, _, cx| {
                                    if let Ok(mut buf) = this.service.console.lock() {
                                        buf.follow = *on;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            MaterialButton::new("console-clear-btn")
                                .variant(ButtonVariant::Outlined)
                                .button_size(ButtonSize::Small)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Ok(mut buf) = this.service.console.lock() {
                                        buf.clear();
                                    }
                                    this.set_status("Cleared console buffer.", cx);
                                }))
                                .child("Clear"),
                        )
                        .child(
                            MaterialButton::new("console-share-mclogs")
                                .variant(ButtonVariant::Tonal)
                                .button_size(ButtonSize::Small)
                                .disabled(app.is_uploading_log)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.start_background_log_upload(cx);
                                }))
                                .child(if app.is_uploading_log {
                                    "Uploading..."
                                } else {
                                    "Share Scrubbed Log (mclo.gs)"
                                }),
                        ),
                ),
        )
        .child(supporting_info(
            "console-order-info",
            if follow {
                "Follow ON — showing newest lines at the top"
            } else {
                "Follow OFF — showing chronological order (last 200 lines)"
            },
        ))
        .child(
            MaterialCard::new("console-output-card", CardVariant::Filled).child(
                div().flex().flex_col().gap(rem(0.25)).p(rem(1.0)).children(
                    display_lines.into_iter().map(|line| {
                        div().text_sm().child(format!(
                            "[{}] [{:?}] [{}] {}",
                            line.timestamp.format("%H:%M:%S"),
                            line.level,
                            line.source,
                            line.message
                        ))
                    }),
                ),
            ),
        )
}
