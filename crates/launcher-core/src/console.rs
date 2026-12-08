//! Live console ring buffer, search filtering, and privacy-safe log scrubbing.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
    Debug,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogLine {
    pub timestamp: DateTime<Utc>,
    pub level: LogLevel,
    pub source: String,
    pub message: String,
}

#[derive(Clone, Debug, Default)]
pub struct LogBuffer {
    pub lines: Vec<LogLine>,
    pub follow: bool,
}

impl LogBuffer {
    pub fn new() -> Self {
        Self {
            lines: Vec::new(),
            follow: true,
        }
    }

    pub fn clear(&mut self) {
        self.lines.clear();
    }

    pub fn push(&mut self, level: LogLevel, source: impl Into<String>, message: impl Into<String>) {
        self.lines.push(LogLine {
            timestamp: Utc::now(),
            level,
            source: source.into(),
            message: message.into(),
        });
        if self.lines.len() > 5000 {
            self.lines.drain(0..1000);
        }
    }

    pub fn filtered(&self, query: &str) -> Vec<&LogLine> {
        let terms: Vec<String> = query
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .collect();
        if terms.is_empty() {
            return self.lines.iter().collect();
        }
        self.lines
            .iter()
            .filter(|line| {
                let hay = format!("{} {}", line.source, line.message).to_ascii_lowercase();
                terms.iter().all(|t| hay.contains(t))
            })
            .collect()
    }

    /// Scrubs home directory paths, OS usernames, and local player names before sharing to mclo.gs.
    pub fn export_scrubbed(&self, player_names: &[&str]) -> String {
        let home = dirs::home_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let os_user = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_default();

        let mut out = String::new();
        for line in &self.lines {
            let mut text = format!(
                "[{}] [{:?}] [{}] {}\n",
                line.timestamp.format("%H:%M:%S"),
                line.level,
                line.source,
                line.message
            );
            if !home.is_empty() {
                text = text.replace(&home, "<HOME>");
            }
            if os_user.len() >= 3 {
                text = text.replace(&os_user, "<USER>");
            }
            for name in player_names {
                if !name.is_empty() {
                    text = text.replace(name, "<PLAYER>");
                }
            }
            out.push_str(&text);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_player_names() {
        let mut buf = LogBuffer::new();
        buf.push(LogLevel::Info, "client", "Logged in as SecretPlayer123");
        let scrubbed = buf.export_scrubbed(&["SecretPlayer123"]);
        assert!(!scrubbed.contains("SecretPlayer123"));
        assert!(scrubbed.contains("<PLAYER>"));
    }
}
