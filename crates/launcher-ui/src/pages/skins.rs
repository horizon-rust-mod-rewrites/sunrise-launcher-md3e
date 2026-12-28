//! Local Skins & Offline Player Profiles page (strictly zero Microsoft login).

use crate::app::LauncherApp;
use gpui::{prelude::*, *};
use gpui_kit_material::prelude::*;
use launcher_core::profile::ArmModel;

pub fn render(app: &LauncherApp, cx: &mut Context<LauncherApp>) -> impl IntoElement {
    let active_id = app.service.profiles.active_profile_id.clone();
    let profiles = app.service.profiles.profiles.clone();
    let active_profile = app.service.active_profile().cloned();
    let active_arm = active_profile
        .as_ref()
        .map(|p| p.arm_model)
        .unwrap_or_default();
    let saved_skins = active_profile
        .as_ref()
        .map(|p| launcher_core::skins::list_saved_skins(&app.service.data_root(), &p.id))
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
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(rem(0.75))
                .child(section_title("skins-profiles-title", "Local Player Profiles"))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(rem(0.5))
                        .child(
                            div().w(px(200.0)).child(
                                TextField::new("profile-name-field", &app.profile_name_input)
                                    .variant(TextFieldVariant::Outlined)
                                    .placeholder("Username..."),
                            ),
                        )
                        .child(
                            MaterialButton::new("add-offline-profile-btn")
                                .variant(ButtonVariant::Filled)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let idx = this.service.profiles.profiles.len() + 1;
                                    let custom = this.profile_name_input.read(cx).value().trim().to_string();
                                    let username = if custom.is_empty() {
                                        format!("Player{idx}")
                                    } else {
                                        custom
                                    };
                                    let p = this.service.profiles.add_profile(username);
                                    let _ = this.service.save_all();
                                    this.set_status(format!("Added offline profile '{}'", p.username), cx);
                                }))
                                .child("+ Create"),
                        )
                        .child(
                            MaterialButton::new("rename-offline-profile-btn")
                                .variant(ButtonVariant::Tonal)
                                .disabled(active_profile.is_none())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let new_name = this.profile_name_input.read(cx).value().trim().to_string();
                                    if let Some(id) = this.service.profiles.active_profile_id.clone() {
                                        match this.service.profiles.rename_profile(&id, &new_name) {
                                            Ok(p) => {
                                                let _ = this.service.save_all();
                                                this.set_status(format!("Renamed profile to '{}'", p.username), cx);
                                            }
                                            Err(e) => this.set_status(format!("Rename failed: {e}"), cx),
                                        }
                                    }
                                }))
                                .child("Rename"),
                        )
                        .child(
                            MaterialButton::new("delete-offline-profile-btn")
                                .variant(ButtonVariant::Outlined)
                                .disabled(active_profile.is_none() || profiles.len() <= 1)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(id) = this.service.profiles.active_profile_id.clone() {
                                        match this.service.profiles.delete_profile(&id) {
                                            Ok(()) => {
                                                let _ = this.service.save_all();
                                                this.set_status("Deleted local profile.", cx);
                                            }
                                            Err(e) => this.set_status(format!("Delete failed: {e}"), cx),
                                        }
                                    }
                                }))
                                .child("Delete"),
                        ),
                ),
        )
        .child(
            div().flex().flex_col().gap(rem(0.5)).children(
                profiles.into_iter().map(|p| {
                    let is_active = active_id.as_deref() == Some(p.id.as_str());
                    let pid = p.id.clone();
                    ListItem::new(format!("prof-{}", p.id), p.username.clone())
                        .supporting(format!(
                            "Offline UUID: {} • Model: {}{}",
                            p.offline_uuid,
                            p.arm_model.label(),
                            p.active_skin
                                .as_ref()
                                .map(|s| format!(" • Skin: {}", s.display()))
                                .unwrap_or_default()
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
                    .child(section_title("skins-model-title", "Local Skin Model & PNG Library"))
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
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(rem(0.5))
                            .child(
                                div().w(px(280.0)).child(
                                    TextField::new("skin-png-path-field", &app.skin_path_input)
                                        .variant(TextFieldVariant::Outlined)
                                        .placeholder("Path to local .png skin file..."),
                                ),
                            )
                            .child(
                                MaterialButton::new("import-skin-png-btn")
                                    .variant(ButtonVariant::Tonal)
                                    .disabled(active_profile.is_none())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let raw = this.skin_path_input.read(cx).value().to_string();
                                        let cleaned = launcher_core::mc_install::clean_user_path(&raw);
                                        if cleaned.as_os_str().is_empty() {
                                            this.set_status("Enter a .png skin file path first.", cx);
                                            return;
                                        }
                                        if let Some(active_id) = this.service.profiles.active_profile_id.clone() {
                                            let arm = this
                                                .service
                                                .active_profile()
                                                .map(|p| p.arm_model)
                                                .unwrap_or_default();
                                            match launcher_core::skins::import_skin_png(
                                                &this.service.data_root(),
                                                &active_id,
                                                &cleaned,
                                                arm,
                                            ) {
                                                Ok(saved) => {
                                                    if let Some(p) = this.service.profiles.profiles.iter_mut().find(|p| p.id == active_id) {
                                                        p.active_skin = Some(saved.path.clone());
                                                    }
                                                    let _ = this.service.save_all();
                                                    this.set_status(format!("Imported & applied skin '{}'", saved.name), cx);
                                                }
                                                Err(e) => this.set_status(format!("Skin import failed: {e}"), cx),
                                            }
                                        }
                                    }))
                                    .child("Import Skin PNG"),
                            ),
                    )
                    .when(!saved_skins.is_empty(), |el| {
                        el.child(
                            div().flex().flex_col().gap(rem(0.35)).children(
                                saved_skins.into_iter().enumerate().map(|(idx, s)| {
                                    let skin_path = s.path.clone();
                                    let skin_name = s.name.clone();
                                    ListItem::new(format!("saved-skin-{idx}"), s.name)
                                        .supporting(s.path.display().to_string())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(active_id) = this.service.profiles.active_profile_id.clone()
                                                && let Some(p) = this.service.profiles.profiles.iter_mut().find(|p| p.id == active_id)
                                            {
                                                p.active_skin = Some(skin_path.clone());
                                                let _ = this.service.save_all();
                                                this.set_status(format!("Applied skin '{skin_name}'"), cx);
                                            }
                                        }))
                                }),
                            ),
                        )
                    }),
            ),
        )
}
