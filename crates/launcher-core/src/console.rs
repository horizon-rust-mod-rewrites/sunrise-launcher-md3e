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
        self.export_scrubbed_with_secrets(player_names, &[])
    }

    /// Scrubs home directory paths, OS usernames, local player names, explicit secrets,
    /// `GITHUB_TOKEN`/`GH_TOKEN` env values, `Bearer <token>` headers, and GitHub token prefixes.
    pub fn export_scrubbed_with_secrets(&self, player_names: &[&str], extra_secrets: &[&str]) -> String {
        let home = dirs::home_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let os_user = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_default();
        let mut env_secrets = Vec::new();
        for var in ["GITHUB_TOKEN", "GH_TOKEN"] {
            if let Ok(val) = std::env::var(var) {
                let trimmed = val.trim();
                if trimmed.len() >= 4 {
                    env_secrets.push(trimmed.to_string());
                }
            }
        }

        let mut out = String::new();
        for line in &self.lines {
            let mut text = format!(
                "[{}] [{:?}] [{}] {}\n",
                line.timestamp.format("%H:%M:%S"),
                line.level,
                line.source,
                line.message
            );
            for secret in extra_secrets {
                let s = secret.trim();
                if s.len() >= 4 {
                    text = text.replace(s, "<REDACTED>");
                }
            }
            for secret in &env_secrets {
                text = text.replace(secret.as_str(), "<REDACTED>");
            }
            text = scrub_bearer_and_github_tokens(&text);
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

fn scrub_bearer_and_github_tokens(input: &str) -> String {
    let mut text = input.to_string();

    // Redact case-insensitive `Bearer <token>` sequences.
    let mut out = String::with_capacity(text.len());
    let lower = text.to_ascii_lowercase();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("bearer ") {
        let start = pos + rel;
        out.push_str(&text[pos..start]);
        out.push_str(&text[start..start + 7]);
        let mut tok_start = start + 7;
        let extra_spaces = text[tok_start..]
            .find(|c: char| c != ' ' && c != '\t')
            .unwrap_or(text.len() - tok_start);
        out.push_str(&text[tok_start..tok_start + extra_spaces]);
        tok_start += extra_spaces;
        let tok_len = text[tok_start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';'))
            .unwrap_or(text.len() - tok_start);
        if tok_len > 0 {
            out.push_str("<REDACTED>");
        }
        pos = tok_start + tok_len;
    }
    out.push_str(&text[pos..]);
    text = out;

    // Redact common GitHub token prefixes.
    for prefix in ["ghp_", "gho_", "ghu_", "ghs_", "github_pat_"] {
        let mut rebuilt = String::with_capacity(text.len());
        let mut idx = 0;
        while let Some(rel) = text[idx..].find(prefix) {
            let start = idx + rel;
            rebuilt.push_str(&text[idx..start]);
            let after = start + prefix.len();
            let body_len = text[after..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(text.len() - after);
            if body_len >= 4 {
                rebuilt.push_str("<REDACTED>");
                idx = after + body_len;
            } else {
                rebuilt.push_str(prefix);
                idx = after;
            }
        }
        rebuilt.push_str(&text[idx..]);
        text = rebuilt;
    }

    text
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

    #[test]
    fn scrubs_explicit_secrets_bearer_headers_and_github_tokens() {
        let mut buf = LogBuffer::new();
        buf.push(
            LogLevel::Warn,
            "net",
            "token=my_secret_value Authorization: Bearer abc.def.ghi key=ghp_1234567890abcdef pat=github_pat_AbCdEf123456",
        );
        let scrubbed = buf.export_scrubbed_with_secrets(&[], &["my_secret_value"]);
        assert!(!scrubbed.contains("my_secret_value"));
        assert!(!scrubbed.contains("abc.def.ghi"));
        assert!(!scrubbed.contains("ghp_1234567890abcdef"));
        assert!(!scrubbed.contains("github_pat_AbCdEf123456"));
        assert!(scrubbed.contains("Bearer <REDACTED>"));
        assert!(scrubbed.contains("<REDACTED>"));
    }

    #[test]
    fn scrubs_secrets_before_player_names_and_handles_multi_space_bearer() {
        let mut buf = LogBuffer::new();
        buf.push(
            LogLevel::Warn,
            "net",
            "token=ghp_123456789012345678901234567890123456 Authorization: Bearer   abc.def.ghi",
        );
        let scrubbed = buf.export_scrubbed_with_secrets(
            &["ghp"],
            &["ghp_123456789012345678901234567890123456"],
        );
        assert!(!scrubbed.contains("123456789012345678901234567890123456"));
        assert!(!scrubbed.contains("<PLAYER>_"));
        assert!(!scrubbed.contains("abc.def.ghi"));
        assert!(scrubbed.contains("token=<REDACTED>"));
        assert!(scrubbed.contains("Bearer   <REDACTED>"));
    }
}
