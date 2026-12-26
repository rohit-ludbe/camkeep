//! Settings (a JSON file) and secrets (private files).

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    /// The camera's own connection, with the details from CP Plus's website.
    #[serde(alias = "Rtmp", alias = "Direct")]
    Camera,
    /// Any address ffmpeg can open, such as RTSP on other CP Plus models.
    Url,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub source: Source,
    pub channel: u32,
    /// Takes several times the space and internet data.
    pub best_picture: bool,
    /// Hours to add to the camera's clip times if its clock is off.
    pub clock_offset_hours: i32,
    pub storage: PathBuf,
    pub segment_minutes: u32,
    /// 0 keeps everything.
    pub keep_days: u32,
    pub record_on_launch: bool,
    pub auto_backup: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            source: Source::Camera,
            channel: 0,
            best_picture: false,
            clock_offset_hours: 0,
            storage: dirs::video_dir().or_else(dirs::home_dir).unwrap_or_default().join("Camkeep"),
            segment_minutes: 10,
            keep_days: 0,
            record_on_launch: false,
            auto_backup: false,
        }
    }
}

pub fn dir() -> PathBuf {
    std::env::var_os("CAMKEEP_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::config_dir().unwrap_or_default().join("Camkeep"))
}

/// Writes through a temporary file so a crash can't leave half a file.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).with_context(|| format!("can't create {}", p.display()))?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, data).with_context(|| format!("can't write {}", tmp.display()))?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

impl Config {
    pub fn load() -> Self {
        Self::load_from(&dir())
    }

    pub fn load_from(dir: &Path) -> Self {
        std::fs::read(dir.join("config.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// What is wrong with the settings, if anything.
    pub fn problem(&self) -> Option<&'static str> {
        if !self.storage.is_absolute() {
            Some("Choose a folder for recordings")
        } else {
            None
        }
    }

    pub fn save(&self) -> Result<()> {
        self.save_in(&dir())
    }

    pub fn save_in(&self, dir: &Path) -> Result<()> {
        write_atomic(&dir.join("config.json"), &serde_json::to_vec_pretty(self)?)
    }
}

/// The address for [`Source::Url`]. It can contain a password, so it is a secret too.
pub const CAMERA_URL: &str = "camera-url";
/// How to reach the cameras through CP Plus. A list of `relay::Device`.
pub const CAMERAS: &str = "cameras";

/// Secrets are in files of their own that only this user can read, never in the settings file.
fn secret_file(dir: &Path, name: &str) -> PathBuf {
    dir.join("private").join(name)
}

pub fn secret(name: &str) -> String {
    std::fs::read_to_string(secret_file(&dir(), name)).unwrap_or_default()
}

pub fn set_secret(name: &str, value: &str) -> Result<()> {
    crate::os::write_private(&secret_file(&dir(), name), value.as_bytes()).context("can't save the details")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_settings_still_load() {
        // From before the camera's own connection replaced RTMP.
        let old = r#"{"source":"Rtmp","rtmp_port":1936,"rtmp_path":"x","segment_minutes":5}"#;
        let c: Config = serde_json::from_str(old).unwrap();
        assert_eq!((c.source, c.segment_minutes, c.problem()), (Source::Camera, 5, None));
    }
}
