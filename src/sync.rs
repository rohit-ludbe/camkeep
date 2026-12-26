//! The recordings saved on this computer, in a folder for each day.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

pub struct Saved {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub modified: SystemTime,
}

impl Saved {
    /// Files still being written keep changing.
    pub fn settled(&self) -> bool {
        self.modified.elapsed().is_ok_and(|d| d > Duration::from_secs(60))
    }
}

const KINDS: [&str; 4] = ["live", "sdcard", "snapshots", "motion"];

/// The day in a name such as `2026-12-26_19-00-00.mp4`.
fn day_in(file: &str) -> Option<&str> {
    let (day, _) = file.split_once('_')?;
    day.parse::<chrono::NaiveDate>().ok().map(|_| day)
}

/// Every video and snapshot under the storage folder, newest first by the time it was recorded.
pub fn saved_files(root: &Path) -> Vec<Saved> {
    let entries = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().flatten().collect::<Vec<_>>();
    let mut out = Vec::new();
    for kind in KINDS {
        let mut found = Vec::new();
        for e in entries(&root.join(kind)) {
            // Recordings are in a folder for their day. Older ones may still be outside.
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                let day = e.file_name().to_string_lossy().into_owned();
                found.extend(entries(&e.path()).into_iter().map(|f| (format!("{kind}/{day}/"), f)));
            } else {
                found.push((format!("{kind}/"), e));
            }
        }
        for (folder, e) in found {
            let file = e.file_name().to_string_lossy().into_owned();
            let Ok(m) = e.metadata() else { continue };
            if !m.is_file() || file.starts_with('.') || !(file.ends_with(".mp4") || file.ends_with(".jpg")) {
                continue;
            }
            out.push(Saved {
                path: e.path(),
                name: format!("{folder}{file}"),
                size: m.len(),
                modified: m.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            });
        }
    }
    // Names begin with the moment a recording starts. When it was downloaded doesn't matter.
    fn file(s: &Saved) -> &str {
        s.name.rsplit('/').next().unwrap_or_default()
    }
    out.sort_by(|a, b| file(b).cmp(file(a)));
    out
}

/// Moves recordings from before there were day folders into one. Never replaces a file.
pub fn tidy(root: &Path) {
    for kind in ["live", "sdcard"] {
        for s in saved_files(root).iter().filter(|s| s.settled()) {
            let Some(file) = s.name.strip_prefix(kind).and_then(|n| n.strip_prefix('/')) else { continue };
            let Some(day) = day_in(file) else { continue };
            let folder = root.join(kind).join(day);
            let to = folder.join(file);
            if std::fs::create_dir_all(&folder).is_ok() && !to.exists() {
                let _ = std::fs::rename(&s.path, to);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn puts_recordings_in_day_folders() {
        let root = std::env::temp_dir().join(format!("camkeep-tidy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let put = |name: &str, text: &str| {
            let p = root.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            let old = SystemTime::now() - Duration::from_secs(600);
            std::fs::File::options().write(true).open(p).unwrap().set_modified(old).unwrap();
        };
        put("live/2026-12-25_08-00-00.mp4", "a");
        put("sdcard/2026-12-26_07-00-00.mp4", "b");
        put("live/2026-12-26_09-00-00.mp4", "old");
        put("live/2026-12-26/2026-12-26_09-00-00.mp4", "new");
        put("live/holiday_1.mp4", "mine");
        tidy(&root);
        let names: Vec<_> = saved_files(&root).into_iter().map(|s| s.name).collect();
        assert_eq!(names[0], "live/holiday_1.mp4", "a file with another name stays where it is");
        assert!(names[1..3].contains(&"live/2026-12-26_09-00-00.mp4".into()), "nothing is replaced: {names:?}");
        assert_eq!(names[3..], ["sdcard/2026-12-26/2026-12-26_07-00-00.mp4", "live/2026-12-25/2026-12-25_08-00-00.mp4"]);
        assert_eq!(std::fs::read(root.join("live/2026-12-26/2026-12-26_09-00-00.mp4")).unwrap(), b"new");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
