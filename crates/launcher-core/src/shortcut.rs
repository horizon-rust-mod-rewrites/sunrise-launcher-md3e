//! Cross-platform desktop shortcut creation for launching an instance directly.

use crate::instance::Instance;
use crate::net::sanitize_path_segment;
use anyhow::Result;
use std::path::PathBuf;

fn sanitize_single_line(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn create_desktop_shortcut(instance: &Instance) -> Result<PathBuf> {
    let desktop_dir = std::env::var("SUNRISE_LAUNCHER_DESKTOP")
        .map(PathBuf::from)
        .unwrap_or_else(|_| dirs::desktop_dir().unwrap_or_else(|| PathBuf::from(".")));
    std::fs::create_dir_all(&desktop_dir)?;

    let clean_name = sanitize_single_line(&instance.name);
    let clean_id = sanitize_path_segment(&sanitize_single_line(&instance.id));
    let clean_engine = sanitize_single_line(instance.engine.as_str());

    #[cfg(target_os = "windows")]
    let (filename, content) = (
        format!("sunrise-md3e-{clean_id}.cmd"),
        format!(
            "@echo off\r\nsunrise-launcher-cli.exe play --instance \"{clean_id}\" --run\r\n"
        ),
    );

    #[cfg(target_os = "macos")]
    let (filename, content) = (
        format!("sunrise-md3e-{clean_id}.command"),
        format!(
            "#!/bin/sh\n# Launch {clean_name} ({clean_engine})\nexec sunrise-launcher-cli play --instance '{clean_id}' --run\n"
        ),
    );

    #[cfg(all(unix, not(target_os = "macos")))]
    let (filename, content) = (
        format!("sunrise-md3e-{clean_id}.desktop"),
        format!(
            "[Desktop Entry]\nType=Application\nName={clean_name}\nExec=sunrise-launcher-cli play --instance {clean_id} --run\nCategories=Game;\nComment=Launch {clean_name} ({clean_engine})\n"
        ),
    );

    let path = desktop_dir.join(filename);
    std::fs::write(&path, content)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
    }

    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineId;

    #[test]
    fn creates_run_shortcut_and_strips_injected_newlines() {
        let dir = std::env::temp_dir().join(format!("sunrise-shortcut-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut inst = Instance::new("My\nGame\r\nName", "Default", EngineId::new("sunrise"), &dir);
        inst.id = "sunrise-abc\nExec=evil".into();

        // Write via isolated temp desktop override
        unsafe {
            std::env::set_var("SUNRISE_LAUNCHER_DESKTOP", &dir);
        }
        let path = create_desktop_shortcut(&inst).unwrap();
        unsafe {
            std::env::remove_var("SUNRISE_LAUNCHER_DESKTOP");
        }

        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("--run"));
        assert!(!body.contains("My\nGame"));
        assert!(!body.contains("\nExec=evil"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
