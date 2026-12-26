//! Puts the recordings of a day together in one video, without re-encoding.

use crate::media::{command, finish};
use crate::os::{self, Guard};
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// Shared with the window, which shows it and can stop the work.
#[derive(Default)]
pub struct Progress {
    done: AtomicU64,
    total: AtomicU64,
    stop: AtomicBool,
}

impl Progress {
    pub fn percent(&self) -> u64 {
        (self.done.load(Ordering::Relaxed) * 100 / self.total.load(Ordering::Relaxed).max(1)).min(99)
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

pub struct Merged {
    pub files: Vec<PathBuf>,
    /// How many recordings can't be read, and were left out.
    pub damaged: usize,
}

/// One video can't change its size or format halfway, so each kind gets a video of its own.
#[derive(PartialEq)]
struct Kind(String);

struct Group {
    kind: Kind,
    hevc: bool,
    seconds: f64,
    size: u64,
    files: Vec<PathBuf>,
}

/// `files` in the order of time. `None` if it was stopped.
pub fn merge(files: &[PathBuf], to: &Path, progress: &Progress) -> Result<Option<Merged>> {
    let folder = to.parent().context("choose a folder")?;
    os::check_storage(to)?;
    let (mut groups, mut damaged): (Vec<Group>, usize) = (Vec::new(), 0);
    for f in files {
        if progress.stopped() {
            return Ok(None);
        }
        let Some((kind, hevc, seconds)) = look(f)? else {
            damaged += 1;
            continue;
        };
        let size = f.metadata()?.len();
        match groups.iter_mut().find(|g| g.kind == kind) {
            Some(g) => {
                g.files.push(f.clone());
                g.seconds += seconds;
                g.size += size;
            }
            None => groups.push(Group { kind, hevc, seconds, size, files: vec![f.clone()] }),
        }
    }
    if groups.is_empty() {
        bail!("there is no recording that can be read");
    }
    let total: u64 = groups.iter().map(|g| g.size).sum();
    if os::free_space(folder).is_some_and(|free| free < total + total / 20 + 100_000_000) {
        bail!("there isn't enough free space in that folder");
    }
    progress.total.store(total, Ordering::Relaxed);

    let (mut out, mut before) = (Vec::new(), 0);
    for (i, g) in groups.iter().enumerate() {
        // The owner agreed to replace the first one. The others get a free name.
        let target = if i == 0 { to.to_path_buf() } else { free_name(to) };
        if !join(g, &target, before, progress)? {
            return Ok(None);
        }
        before += g.size;
        out.push(target);
    }
    Ok(Some(Merged { files: out, damaged }))
}

fn free_name(to: &Path) -> PathBuf {
    let stem = to.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    (2..).map(|n| to.with_file_name(format!("{stem} {n}.mp4"))).find(|p| !p.exists()).unwrap()
}

/// What a recording is made of, whether it is H.265, and its length. `None` if it is damaged.
fn look(file: &Path) -> Result<Option<(Kind, bool, f64)>> {
    let out = command("ffprobe")?
        .args(["-v", "error", "-of", "json", "-show_entries"])
        .arg("format=duration:stream=codec_type,codec_name,width,height,sample_rate,channels")
        .arg(file)
        .stdin(Stdio::null())
        .output()?;
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    let of = |kind: &str| v["streams"].as_array().and_then(|s| s.iter().find(|s| s["codec_type"] == kind)).cloned();
    let seconds = v["format"]["duration"].as_str().and_then(|s| s.parse::<f64>().ok()).filter(|s| *s > 0.);
    let (Some(video), Some(seconds)) = (of("video"), seconds) else { return Ok(None) };
    let text = |v: &Value, names: &[&str]| names.iter().map(|n| v[*n].to_string()).collect::<Vec<_>>().join(" ");
    let sound = of("audio").map(|a| text(&a, &["codec_name", "sample_rate", "channels"])).unwrap_or_default();
    let kind = Kind(format!("{} / {sound}", text(&video, &["codec_name", "width", "height"])));
    Ok(Some((kind, video["codec_name"] == "hevc", seconds)))
}

/// Files that disappear again, whatever happens.
struct Temporary([PathBuf; 2]);
impl Drop for Temporary {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// `false` if it was stopped.
fn join(g: &Group, to: &Path, before: u64, progress: &Progress) -> Result<bool> {
    let id = format!("{}-{}", std::process::id(), rand::random::<u32>());
    let temporary =
        Temporary([std::env::temp_dir().join(format!("camkeep-{id}.txt")), to.with_file_name(format!(".camkeep-{id}.mp4"))]);
    let [list, part] = &temporary.0;
    let mut text = String::from("ffconcat version 1.0\n");
    for f in &g.files {
        let f = f.to_str().filter(|f| !f.contains(['\n', '\r'])).context("a folder has a name that can't be used")?;
        text += &format!("file '{}'\n", f.replace('\'', "'\\''"));
    }
    std::fs::write(list, text)?;

    let mut c = command("ffmpeg")?;
    c.args(["-hide_banner", "-nostdin", "-loglevel", "fatal", "-f", "concat", "-safe", "0", "-i"]).arg(list);
    c.args(["-map", "0:v:0", "-map", "0:a:0?", "-c", "copy"]);
    if g.hevc {
        c.args(["-tag:v", "hvc1"]); // QuickTime won't play it otherwise
    }
    c.args(["-movflags", "+faststart", "-f", "mp4"]).arg(part);
    let mut child = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().context("can't start ffmpeg")?;
    let _guard = Guard::watch(&child).inspect_err(|_| finish(&mut child, Duration::ZERO))?;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if progress.stopped() {
            finish(&mut child, Duration::ZERO);
            return Ok(false);
        }
        progress.done.store(before + part.metadata().map_or(0, |m| m.len()).min(g.size), Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(200));
    };
    let seconds = look(part)?.map_or(0., |(.., s)| s);
    // Each recording can end with sound that is a little longer or shorter than its picture.
    if !status.success() || (seconds - g.seconds).abs() > 2. + 0.5 * g.files.len() as f64 {
        bail!("the video came out {seconds:.0} sec long instead of {:.0}, so it was not kept", g.seconds);
    }
    std::fs::rename(part, to)?;
    Ok(true)
}
