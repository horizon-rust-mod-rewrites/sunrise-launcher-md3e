//! Lightweight localization helper supporting the same languages as Sunrise Launcher.

pub const SUPPORTED_LANGUAGES: &[(&str, &str)] = &[
    ("system", "System Default"),
    ("en", "English"),
    ("uk", "Українська"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("es", "Español"),
    ("pl", "Polski"),
    ("ru", "Русский"),
    ("zh-CN", "简体中文"),
];

pub fn translate<'a>(lang: &str, key: &'a str) -> &'a str {
    match (lang, key) {
        ("uk", "Play") => "Грати",
        ("uk", "Instances") => "Збірки",
        ("uk", "Mods") => "Моди",
        ("uk", "Worlds") => "Світи",
        ("uk", "Servers") => "Сервери",
        ("uk", "Skins") => "Скіни",
        ("uk", "Console") => "Консоль",
        ("uk", "Settings") => "Налаштування",
        ("fr", "Play") => "Jouer",
        ("de", "Play") => "Spielen",
        ("es", "Play") => "Jugar",
        ("pl", "Play") => "Graj",
        ("zh-CN", "Play") => "开始游戏",
        _ => key,
    }
}
