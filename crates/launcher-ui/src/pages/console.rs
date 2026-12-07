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
                            MaterialButton::new("console-share-mclogs")
                                .variant(ButtonVariant::Tonal)
                                .button_size(ButtonSize::Small)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    match this.service.share_scrubbed_log() {
                                        Ok(url) => this.set_status(
                                            format!("Uploaded scrubbed log to verified link: {url}"),
                                            cx,
                                        ),
                                        Err(err) => this.set_status(format!("Upload failed: {err}"), cx),
                                    }
                                }))
                                .child("Share Scrubbed Log (mclo.gs)"),
                        ),
                ),
        )
        .child(
            MaterialCard::new("console-output-card", CardVariant::Filled).child(
                div().flex().flex_col().gap(rem(0.25)).p(rem(1.0)).children(
                    lines.into_iter().rev().take(200).rev().map(|line| {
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
