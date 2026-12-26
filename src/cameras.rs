//! The owner's cameras: how to reach each one, and which folder its recordings go to.
//!
//! What opens a camera is in a private file, see `config`. `cameras.json` only remembers the folders, so a
//! camera that is removed and added again finds its old recordings.

use crate::config;
use crate::live::Connect;
use crate::relay::Device;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Camera {
    /// Names the camera in files. Made from its ID, but doesn't give it away.
    pub key: String,
    pub name: String,
    /// Inside the recordings folder. Empty for the first camera, which uses that folder itself.
    pub folder: String,
    pub connect: Connect,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Home {
    key: String,
    folder: String,
}

/// How to reach a camera right now, which can change while it is in use.
pub type Slot = Arc<Mutex<Option<Connect>>>;

pub fn through(slot: &Slot) -> Connect {
    let slot = slot.clone();
    Arc::new(move || {
        let connect = slot.lock().unwrap().clone();
        connect.context("add the camera in Settings first")?()
    })
}

/// A camera's own folder in `root`.
pub fn inside(root: &Path, folder: &str) -> PathBuf {
    if folder.is_empty() { root.into() } else { root.join(folder) }
}

type Keep = fn(&str) -> Result<()>;

pub struct Cameras {
    file: PathBuf,
    keep: Keep,
    devices: Mutex<Vec<Device>>,
}

impl Cameras {
    pub fn open(home: PathBuf) -> Self {
        let devices = serde_json::from_str(&config::secret(config::CAMERAS)).unwrap_or_default();
        Self::with(home, |text| config::set_secret(config::CAMERAS, text), devices)
    }

    fn with(home: PathBuf, keep: Keep, devices: Vec<Device>) -> Self {
        Self { file: home.join("cameras.json"), keep, devices: Mutex::new(devices) }
    }

    pub fn list(&self) -> Result<Vec<Camera>> {
        self.cameras(&self.devices.lock().unwrap())
    }

    /// Adds every camera in a `getDeviceList` reply. Known ones get their new details.
    pub fn add(&self, text: &str) -> Result<Vec<Camera>> {
        let new = Device::all_from_site(text)?;
        self.change(|devices| {
            for d in new {
                match devices.iter_mut().find(|old| old.key() == d.key()) {
                    Some(old) => *old = d,
                    None => devices.push(d),
                }
            }
        })
    }

    /// Forgets how to reach a camera. Its recordings stay.
    pub fn remove(&self, key: &str) -> Result<Vec<Camera>> {
        self.change(|devices| devices.retain(|d| d.key() != key))
    }

    fn change(&self, f: impl FnOnce(&mut Vec<Device>)) -> Result<Vec<Camera>> {
        let mut devices = self.devices.lock().unwrap();
        let mut new = devices.clone();
        f(&mut new);
        (self.keep)(&serde_json::to_string(&new)?)?;
        *devices = new;
        self.cameras(&devices)
    }

    fn cameras(&self, devices: &[Device]) -> Result<Vec<Camera>> {
        let old: Vec<Home> = std::fs::read(&self.file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let mut homes = old.clone();
        let list = (devices.iter())
            .map(|d| {
                let key = d.key();
                let folder = match homes.iter().find(|h| h.key == key) {
                    Some(h) => h.folder.clone(),
                    None => {
                        let folder = free_folder(&d.name, &homes);
                        homes.push(Home { key: key.clone(), folder: folder.clone() });
                        folder
                    }
                };
                let device = d.clone();
                Camera { key, name: d.name.clone(), folder, connect: Arc::new(move || device.connect()) }
            })
            .collect();
        if homes != old {
            config::write_atomic(&self.file, &serde_json::to_vec_pretty(&homes)?)?;
        }
        Ok(list)
    }
}

/// A folder named after the camera that no other camera uses.
fn free_folder(name: &str, homes: &[Home]) -> String {
    if homes.iter().all(|h| !h.folder.is_empty()) {
        return String::new();
    }
    // The name comes from outside, so nothing that could lead to another folder may stay in it.
    let safe: String = name.chars().filter(|c| c.is_alphanumeric() || " -_".contains(*c)).take(40).collect();
    let safe = Some(safe.trim()).filter(|s| !s.is_empty()).unwrap_or("Camera");
    // The first camera's recordings are in folders with these names. Macs ignore upper and lower case.
    let taken = |f: &str| {
        ["live", "sdcard", "snapshots", "motion"].contains(&f.to_lowercase().as_str())
            || homes.iter().any(|h| h.folder.to_lowercase() == f.to_lowercase())
    };
    std::iter::once(safe.to_string()).chain((2..).map(|n| format!("{safe} {n}"))).find(|f| !taken(f)).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn reply(cameras: &[(&str, &str)]) -> String {
        let list: Vec<_> = (cameras.iter())
            .map(|(id, name)| json!({"nickname": name, "deviceParams": {"productId": "p", "deviceUuid": id, "deviceSecret": "s"}}))
            .collect();
        json!({ "data": { "list": list } }).to_string()
    }

    fn folders(list: &[Camera]) -> Vec<&str> {
        list.iter().map(|c| c.folder.as_str()).collect()
    }

    #[test]
    fn every_camera_keeps_its_own_folder() {
        let home = std::env::temp_dir().join(format!("camkeep-cameras-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let open = || Cameras::with(home.clone(), |_| Ok(()), vec![]);
        let c = open();
        assert!(c.list().unwrap().is_empty());
        assert_eq!(folders(&c.add(&reply(&[("a", "Door")])).unwrap()), [""], "the first one keeps the old place");
        let all = c.add(&reply(&[("b", "Door"), ("a", "Gate"), ("c", "door"), ("d", "../Live"), ("e", "/..")])).unwrap();
        assert_eq!(folders(&all), ["", "Door", "door 2", "Live 2", "Camera"]);
        assert_eq!(all[0].name, "Gate", "takes over a new name");

        let left = c.remove(&all[0].key).unwrap();
        assert_eq!(folders(&left), ["Door", "door 2", "Live 2", "Camera"], "nobody else moves in");
        // Also after a restart, and in another order.
        assert_eq!(folders(&open().add(&reply(&[("c", "x"), ("a", "y"), ("f", "New")])).unwrap()), ["door 2", "", "New"]);
        assert!(!std::fs::read_to_string(home.join("cameras.json")).unwrap().contains("deviceSecret"));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_failed_save_changes_nothing() {
        let c = Cameras::with(std::env::temp_dir().join("camkeep-never"), |_| anyhow::bail!("locked"), vec![]);
        assert!(c.add(&reply(&[("a", "Door")])).is_err());
        assert!(c.list().unwrap().is_empty());
    }
}
