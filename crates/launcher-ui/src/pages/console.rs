//! Live Console page with Follow toggle and privacy-scrubbed log export.

use crate::app::LauncherApp;
use gpui::{prelude::*, *};
use gpui_kit_material::prelude::*;

pub fn render(app: &LauncherApp, cx: &mut Context<LauncherApp>) -> impl IntoElement {
    let lines = app.service.console.lines.clone();
    let follow = app.service.console.follow;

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
                .child(section_title("Game & Launcher Console"))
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
                                    this.service.console.follow = *on;
                                    cx.notify();
                                })),
                        )
                        .child(
                            MaterialButton::new("console-scrub-export")
                                .variant(ButtonVariant::Tonal)
                                .button_size(ButtonSize::Small)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let names: Vec<String> = this
                                        .service
                                        .profiles
                                        .profiles
                                        .iter()
                                        .map(|p| p.username.clone())
                                        .collect();
                                    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
                                    let scrubbed = this.service.console.export_scrubbed(&refs);
                                    this.set_status(
                                        format!("Prepared scrubbed log ({} bytes, home/user/player names removed).", scrubbed.len()),
                                        cx,
                                    );
                                }))
                                .child("Prepare Scrubbed Log"),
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
