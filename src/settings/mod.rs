//! Personal settings persisted as JSON in `~/.config/tunnel-manager/config.json`.
//!
//! Today this holds the tunnel pre-sets ("bundles"): named lists of tunnels
//! that the TUI opens or closes together. Every field is defaulted, so files
//! written by older versions keep loading as new settings are added.

use crate::config::Tunnel;
use serde_derive::{Deserialize, Serialize};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// A named list of tunnels opened or closed together from the TUI.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    /// Short key typed in the TUI bundle popup to trigger this preset.
    pub code: String,
    pub name: String,
    /// Host names from ~/.ssh/config, in opening order.
    #[serde(default)]
    pub tunnels: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub presets: Vec<Preset>,
}

/// How a typed (possibly partial) code matches the configured presets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CodeMatch {
    /// No preset code starts with the typed text.
    None,
    /// Some codes start with the typed text, none equals it: first such index.
    Partial(usize),
    /// A code equals the typed text and no longer code extends it.
    Exact(usize),
    /// A code equals the typed text but longer codes extend it (e.g. "1"
    /// while "10" exists): needs confirmation before running.
    Ambiguous(usize),
}

impl Settings {
    pub fn path() -> PathBuf {
        let home = std::env::var("HOME").expect("HOME not set");
        PathBuf::from(home).join(".config/tunnel-manager/config.json")
    }

    /// Load settings from `path`. A missing file yields the defaults.
    pub fn load_from(path: &Path) -> Result<Settings, String> {
        match fs::read_to_string(path) {
            Ok(s) => serde_json::from_str(&s)
                .map_err(|e| format!("Failed to parse {}: {}", path.display(), e)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(format!("Failed to read {}: {}", path.display(), e)),
        }
    }

    /// Write settings to `path`, creating its directory when needed. The
    /// previous file is kept as `config.json.bak`, and the new content is
    /// written to a temporary file first so a crash never truncates it.
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)
                .map_err(|e| format!("Failed to create {}: {}", dir.display(), e))?;
        }
        let mut json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize settings: {}", e))?;
        json.push('\n');
        if path.exists() {
            fs::copy(path, path.with_extension("json.bak"))
                .map_err(|e| format!("Failed to write backup: {}", e))?;
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json).map_err(|e| format!("Failed to write {}: {}", tmp.display(), e))?;
        fs::rename(&tmp, path).map_err(|e| format!("Failed to write {}: {}", path.display(), e))
    }

    /// Default code for a new preset: one past the highest numeric code in
    /// use, "1" when there is none.
    pub fn next_code(&self) -> String {
        let max = self
            .presets
            .iter()
            .filter_map(|p| p.code.parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        (max + 1).to_string()
    }

    /// Check `preset` before storing it at `index` (None for a new preset).
    pub fn validate(&self, preset: &Preset, index: Option<usize>) -> Result<(), String> {
        if preset.code.is_empty() {
            return Err("Code cannot be empty".to_string());
        }
        if preset.code.chars().any(char::is_whitespace) {
            return Err("Code cannot contain spaces".to_string());
        }
        if preset.name.trim().is_empty() {
            return Err("Name cannot be empty".to_string());
        }
        if let Some(i) = self.presets.iter().position(|p| p.code == preset.code)
            && Some(i) != index
        {
            return Err(format!(
                "Code '{}' is already used by '{}'",
                preset.code, self.presets[i].name
            ));
        }
        Ok(())
    }

    /// Validate and store `preset` at `index`, or append it when `index` is
    /// None. Returns the preset's index.
    pub fn upsert(&mut self, preset: Preset, index: Option<usize>) -> Result<usize, String> {
        self.validate(&preset, index)?;
        match index {
            Some(i) if i < self.presets.len() => {
                self.presets[i] = preset;
                Ok(i)
            }
            Some(_) => Err("Pre-set no longer exists".to_string()),
            None => {
                self.presets.push(preset);
                Ok(self.presets.len() - 1)
            }
        }
    }

    pub fn match_code(&self, typed: &str) -> CodeMatch {
        if typed.is_empty() {
            return CodeMatch::None;
        }
        let exact = self.presets.iter().position(|p| p.code == typed);
        let longer = self
            .presets
            .iter()
            .position(|p| p.code.len() > typed.len() && p.code.starts_with(typed));
        match (exact, longer) {
            (Some(i), None) => CodeMatch::Exact(i),
            (Some(i), Some(_)) => CodeMatch::Ambiguous(i),
            (None, Some(i)) => CodeMatch::Partial(i),
            (None, None) => CodeMatch::None,
        }
    }
}

/// The member of a preset already using `candidate`'s local port, if any.
/// Remote forwards bind no local port, so they never collide.
pub fn port_collision<'a>(members: &[&'a Tunnel], candidate: &Tunnel) -> Option<&'a Tunnel> {
    let port = candidate.local_bind_port()?;
    members
        .iter()
        .find(|m| m.name != candidate.name && m.local_bind_port() == Some(port))
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preset(code: &str, name: &str, tunnels: &[&str]) -> Preset {
        Preset {
            code: code.to_string(),
            name: name.to_string(),
            tunnels: tunnels.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn tunnel(name: &str, port: Option<u16>) -> Tunnel {
        Tunnel {
            name: name.to_string(),
            local_port: port,
            ..Default::default()
        }
    }

    /// Fresh, empty scratch directory under the system temp dir.
    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tunnel-manager-settings-{}-{}",
            name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn test_path_is_under_home_config() {
        let p = Settings::path();
        assert!(p.ends_with(".config/tunnel-manager/config.json"));
    }

    #[test]
    fn test_load_missing_file_gives_defaults() {
        let dir = scratch_dir("missing");
        let s = Settings::load_from(&dir.join("config.json")).unwrap();
        assert_eq!(s, Settings::default());
    }

    #[test]
    fn test_load_malformed_file_is_an_error() {
        let dir = scratch_dir("malformed");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        fs::write(&path, "{ not json").unwrap();
        assert!(Settings::load_from(&path).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_load_tolerates_missing_and_unknown_fields() {
        let dir = scratch_dir("lenient");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        fs::write(
            &path,
            r#"{"future_setting": true, "presets": [{"code": "7", "name": "x"}]}"#,
        )
        .unwrap();
        let s = Settings::load_from(&path).unwrap();
        assert_eq!(s.presets, vec![preset("7", "x", &[])]);
        fs::write(&path, "{}").unwrap();
        assert_eq!(Settings::load_from(&path).unwrap(), Settings::default());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_save_creates_dir_round_trips_and_keeps_backup() {
        let dir = scratch_dir("save");
        let path = dir.join("nested/config.json");
        let mut s = Settings {
            presets: vec![preset("1", "Work", &["db", "redis"])],
        };
        s.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path).unwrap(), s);
        assert!(!path.with_extension("json.bak").exists());

        let first = fs::read_to_string(&path).unwrap();
        s.presets.push(preset("2", "Home", &["nas"]));
        s.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path).unwrap(), s);
        assert_eq!(fs::read_to_string(path.with_extension("json.bak")).unwrap(), first);
        assert!(!path.with_extension("json.tmp").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_load_and_save_report_io_errors() {
        let dir = scratch_dir("io-errors");
        fs::create_dir_all(dir.join("config.json")).unwrap();
        // a directory where the file should be: unreadable, not "missing"
        let err = Settings::load_from(&dir.join("config.json")).unwrap_err();
        assert!(err.starts_with("Failed to read"), "{}", err);
        // a regular file where the directory should be: unwritable
        fs::write(dir.join("blocker"), "x").unwrap();
        let err = Settings::default()
            .save_to(&dir.join("blocker/config.json"))
            .unwrap_err();
        assert!(err.starts_with("Failed to create"), "{}", err);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_next_code_is_progressive() {
        let mut s = Settings::default();
        assert_eq!(s.next_code(), "1");
        s.presets.push(preset("1", "a", &[]));
        s.presets.push(preset("5", "b", &[]));
        s.presets.push(preset("x", "c", &[]));
        assert_eq!(s.next_code(), "6");
    }

    #[test]
    fn test_validate_rules() {
        let s = Settings {
            presets: vec![preset("1", "Work", &[])],
        };
        assert!(s.validate(&preset("", "n", &[]), None).is_err());
        assert!(s.validate(&preset("a b", "n", &[]), None).is_err());
        assert!(s.validate(&preset("2", "  ", &[]), None).is_err());
        let dup = s.validate(&preset("1", "Other", &[]), None).unwrap_err();
        assert!(dup.contains("Work"), "{}", dup);
        // editing preset 0 may keep its own code
        assert!(s.validate(&preset("1", "Work 2", &[]), Some(0)).is_ok());
        assert!(s.validate(&preset("2", "Home", &[]), None).is_ok());
    }

    #[test]
    fn test_upsert_appends_and_replaces() {
        let mut s = Settings::default();
        assert_eq!(s.upsert(preset("1", "a", &[]), None), Ok(0));
        assert_eq!(s.upsert(preset("2", "b", &[]), None), Ok(1));
        assert_eq!(s.upsert(preset("9", "b2", &["t"]), Some(1)), Ok(1));
        assert_eq!(s.presets[1], preset("9", "b2", &["t"]));
        assert!(s.upsert(preset("1", "dup", &[]), None).is_err());
        assert!(s.upsert(preset("3", "gone", &[]), Some(5)).is_err());
        assert_eq!(s.presets.len(), 2);
    }

    #[test]
    fn test_match_code() {
        let s = Settings {
            presets: vec![
                preset("1", "a", &[]),
                preset("10", "b", &[]),
                preset("2", "c", &[]),
                preset("db", "d", &[]),
            ],
        };
        assert_eq!(s.match_code(""), CodeMatch::None);
        assert_eq!(s.match_code("2"), CodeMatch::Exact(2));
        assert_eq!(s.match_code("1"), CodeMatch::Ambiguous(0));
        assert_eq!(s.match_code("10"), CodeMatch::Exact(1));
        assert_eq!(s.match_code("d"), CodeMatch::Partial(3));
        assert_eq!(s.match_code("3"), CodeMatch::None);
    }

    #[test]
    fn test_port_collision() {
        let db = tunnel("db", Some(5432));
        let web = tunnel("web", Some(8080));
        let remote = tunnel("remote-only", None);
        let members = [&db, &web, &remote];
        assert_eq!(
            port_collision(&members, &tunnel("db-staging", Some(5432))).map(|t| &t.name),
            Some(&"db".to_string())
        );
        assert!(port_collision(&members, &tunnel("redis", Some(6379))).is_none());
        // no local port: nothing to collide with
        assert!(port_collision(&members, &tunnel("other-remote", None)).is_none());
        // a tunnel never collides with itself
        assert!(port_collision(&members, &db).is_none());
    }

    #[test]
    fn test_port_collision_ignores_remote_forwards() {
        // RemoteForward 5432 binds on the remote host: no local clash
        let remote_db = Tunnel {
            is_remote_forward: true,
            ..tunnel("remote-db", Some(5432))
        };
        let db = tunnel("db", Some(5432));
        assert!(port_collision(&[&remote_db], &db).is_none());
        assert!(port_collision(&[&db], &remote_db).is_none());
    }
}
