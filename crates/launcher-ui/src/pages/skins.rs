//! Local Skins & Offline Player Profiles page (strictly zero Microsoft login).

use crate::app::LauncherApp;
use gpui::{prelude::*, *};
use gpui_kit_material::prelude::*;
use launcher_core::profile::ArmModel;

pub fn render(app: &LauncherApp, cx: &mut Context<LauncherApp>) -> impl IntoElement {
    let active_id = app.service.profiles.active_profile_id.clone();
    let profiles = app.service.profiles.profiles.clone();
    let active_arm = app
        .service
        .active_profile()
        .map(|p| p.arm_model)
        .unwrap_or_default();

    div()
        .flex()
        .flex_col()
        .gap(rem(1.0))
        .child(notice_banner(
            "skins-offline-notice",
            NoticeKind::Info,
            "Local Offline Profiles Only — Microsoft/Xbox login and online Mojang skin uploads are intentionally removed.",
        ))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(section_title("skins-profiles-title", "Local Player Profiles"))
                .child(
                    MaterialButton::new("add-offline-profile-btn")
                        .variant(ButtonVariant::Filled)
                        .on_click(cx.listener(|this, _, _, cx| {
                            let idx = this.service.profiles.profiles.len() + 1;
                            let p = this.service.profiles.add_profile(format!("Player{idx}"));
                            let _ = this.service.save_all();
                            this.set_status(format!("Added offline profile '{}'", p.username), cx);
                        }))
                        .child("+ Add Local Profile"),
                ),
        )
        .child(
            div().flex().flex_col().gap(rem(0.5)).children(
                profiles.into_iter().map(|p| {
                    let is_active = active_id.as_deref() == Some(p.id.as_str());
                    let pid = p.id.clone();
                    ListItem::new(format!("prof-{}", p.id), p.username.clone())
                        .supporting(format!(
                            "Offline UUID: {} • Model: {}",
                            p.offline_uuid,
                            p.arm_model.label()
                        ))
                        .selected(is_active)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.service.profiles.select(&pid);
                            let _ = this.service.save_all();
                            cx.notify();
                        }))
                }),
            ),
        )
        .child(
            MaterialCard::new("skin-model-card", CardVariant::Outlined).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rem(0.75))
                    .p(rem(1.0))
                    .child(section_title("skins-model-title", "Local Skin Model"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(rem(0.5))
                            .child(
                                FilterChip::new("arm-classic", "Classic (Wide)")
                                    .selected(active_arm == ArmModel::Classic)
                                    .on_toggle(cx.listener(|this, _, _, cx| {
                                        if let Some(active) = this.service.profiles.active_profile_id.clone() {
                                            if let Some(p) = this.service.profiles.profiles.iter_mut().find(|p| p.id == active) {
                                                p.arm_model = ArmModel::Classic;
                                            }
                                            let _ = this.service.save_all();
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                FilterChip::new("arm-slim", "Slim")
                                    .selected(active_arm == ArmModel::Slim)
                                    .on_toggle(cx.listener(|this, _, _, cx| {
                                        if let Some(active) = this.service.profiles.active_profile_id.clone() {
                                            if let Some(p) = this.service.profiles.profiles.iter_mut().find(|p| p.id == active) {
                                                p.arm_model = ArmModel::Slim;
                                            }
                                            let _ = this.service.save_all();
                                        }
                                        cx.notify();
                                    })),
                            ),
                    ),
            ),
        )
}
