//! Everything that runs ffmpeg.

use crate::config::Config;
use crate::kp2p::Codec;
use crate::os::{self, interrupt, Guard};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{Days, Local, NaiveDate};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub use crate::os::{check_storage, tool};

pub fn command(name: &str) -> Result<Command> {
    let path = tool(name).ok_or_else(|| anyhow!("ffmpeg isn't installed. {}", os::how_to_install()))?;
    let mut c = Command::new(path);
    os::quiet(&mut c);
    Ok(c)
}

#[derive(Clone)]
pub enum Input {
    /// An address the owner typed, which may contain a password.
    Url(String),
    /// MPEG-TS written to the process.
    Pipe(Codec),
}

fn add_input(c: &mut Command, input: &Input) {
    match input {
        Input::Url(_) => {
            // Every user of this computer can read a program's arguments, so the
            // address goes in through stdin instead. See `playlist`.
            c.args(["-protocol_whitelist", "pipe,rtsp,rtsps,rtp,srtp,rtmp,rtmps,http,https,tls,tcp,udp,crypto"]);
            c.args(["-safe", "0", "-f", "concat", "-i", "pipe:0"]);
        }
        Input::Pipe(_) => {
            c.args(["-f", "mpegts", "-i", "pipe:0"]);
        }
    }
}

const SCHEMES: [&str; 6] = ["rtsp://", "rtsps://", "rtmp://", "rtmps://", "http://", "https://"];

pub fn check_url(url: &str) -> Result<()> {
    if !SCHEMES.iter().any(|s| url.starts_with(s)) {
        bail!("the camera address must start with rtsp://, rtmp:// or http://");
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        bail!("the camera address can't contain spaces");
    }
    Ok(())
}

/// A one-entry ffmpeg playlist that opens `url`.
fn playlist(url: &str) -> Result<String> {
    check_url(url)?;
    let options = if url.starts_with("rtsp") {
        "option rtsp_transport tcp\noption timeout 10000000\n"
    } else if url.starts_with("rtmp") {
        "option rtmp_enhanced_codecs hvc1\noption rw_timeout 10000000\n"
    } else {
        "option rw_timeout 10000000\n"
    };
    Ok(format!("ffconcat version 1.0\nfile '{}'\n{options}", url.replace('\'', "'\\''")))
}

/// Starts ffmpeg or ffprobe. The returned stdin is only there for [`Input::Pipe`].
fn spawn(c: &mut Command, input: &Input) -> Result<(Child, Option<ChildStdin>, Errors)> {
    let list = match input {
        Input::Url(u) => Some(playlist(u)?),
        _ => None,
    };
    let mut child = c.stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().context("can't start ffmpeg")?;
    let secret = if let Input::Url(u) = input { u.clone() } else { String::new() };
    let errors = Errors::watch(child.stderr.take().unwrap(), secret);
    let mut stdin = child.stdin.take();
    if let Some(list) = list {
        // Taking stdin out closes it at the end of this block, which ends the playlist.
        if let Some(mut s) = stdin.take() {
            let _ = s.write_all(list.as_bytes()); // if this fails, ffmpeg's own error says why
        }
    }
    Ok((child, stdin, errors))
}

/// The last thing ffmpeg complained about, safe to show.
#[derive(Clone, Default)]
pub struct Errors(Arc<Mutex<(String, bool)>>);

impl Errors {
    fn watch(stderr: ChildStderr, secret: String) -> Self {
        let me = Self::default();
        let to = me.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line);
                let low = line.to_lowercase();
                let mut e = to.0.lock().unwrap();
                e.1 |= low.contains("authentication failed") || low.contains("401 unauthorized");
                if !line.trim().is_empty() && !line.contains("Last message repeated") {
                    e.0 = redact(&line, &secret);
                }
            }
        });
        me
    }

    pub fn last(&self) -> String {
        self.0.lock().unwrap().0.clone()
    }

    pub fn denied(&self) -> bool {
        self.0.lock().unwrap().1
    }
}

/// ffmpeg repeats addresses in its errors, password included.
fn redact(line: &str, url: &str) -> String {
    if url.is_empty() {
        return line.trim().to_string();
    }
    let mut out = line.replace(url, "the camera address");
    // It also prints parts of the address on their own.
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (login, place) = rest.split_once('/').unwrap_or((rest, ""));
    let login = login.rsplit_once('@').map_or("", |(l, _)| l);
    let query = place.split_once('?').map_or("", |(_, q)| q);
    for part in [login, login.split_once(':').map_or("", |(_, p)| p), query] {
        if !part.is_empty() {
            out = out.replace(part, "***");
        }
    }
    out.trim().to_string()
}

pub struct Picture {
    pub w: usize,
    pub h: usize,
    /// Blue, green, red, alpha: the order GPUI draws.
    pub bgra: Vec<u8>,
}

/// Decodes video to pictures and hands each one to `on_picture`.
pub struct Decoder {
    child: Child,
    pub stdin: Option<ChildStdin>,
    pub errors: Errors,
}

impl Decoder {
    pub fn start(input: &Input, mut on_picture: impl FnMut(Picture) + Send + 'static) -> Result<Self> {
        let mut c = command("ffmpeg")?;
        c.args(["-hide_banner", "-nostdin", "-loglevel", "error"]);
        c.args(["-fflags", "nobuffer", "-flags", "low_delay"]);
        c.args(["-probesize", "1000000", "-analyzeduration", "1000000"]);
        if cfg!(target_os = "macos") {
            c.args(["-hwaccel", "videotoolbox"]);
        }
        add_input(&mut c, input);
        c.args(["-map", "0:v:0", "-vf", "scale='min(1920,iw)':-2", "-fps_mode", "passthrough"]);
        c.args(["-c:v", "ppm", "-f", "image2pipe", "pipe:1"]);
        c.stdout(Stdio::piped());
        let (mut child, stdin, errors) = spawn(&mut c, input)?;
        let out = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            let mut r = BufReader::with_capacity(1 << 20, out);
            while let Ok(p) = read_ppm(&mut r) {
                on_picture(p);
            }
        });
        Ok(Self { child, stdin, errors })
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn write(&mut self, ts: &[u8]) -> bool {
        self.stdin.as_mut().is_some_and(|s| s.write_all(ts).is_ok())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_ppm(r: &mut impl BufRead) -> Result<Picture> {
    let mut fields = Vec::new();
    while fields.len() < 4 {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            bail!("end of video");
        }
        fields.extend(line.split_whitespace().map(str::to_string));
    }
    if fields[0] != "P6" {
        bail!("unexpected picture data");
    }
    let (w, h): (usize, usize) = (fields[1].parse()?, fields[2].parse()?);
    if w == 0 || h == 0 || w * h > 1 << 26 {
        bail!("unexpected picture size");
    }
    let mut rgb = vec![0; w * h * 3];
    r.read_exact(&mut rgb)?;
    let bgra = rgb.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
    Ok(Picture { w, h, bgra })
}

/// Saves video as a series of MP4 files, without re-encoding.
pub struct Recorder {
    child: Child,
    stdin: Option<ChildStdin>,
    dir: PathBuf,
    /// The day whose folders were made last.
    day: NaiveDate,
    /// Files that were there before we started.
    before: HashSet<String>,
    pub errors: Errors,
    pub since: Instant,
    // Fields are dropped after `Drop::drop` runs, so this outlives the recording.
    _guard: Guard,
}

impl Recorder {
    pub fn start(input: &Input, cfg: &Config, sound: bool) -> Result<Self> {
        check_storage(&cfg.storage)?;
        let dir = cfg.storage.join("live");
        let day = make_day_folders(&dir)?;
        let hevc = match input {
            Input::Pipe(codec) => *codec == Codec::H265,
            _ => video_codec(input).as_deref() == Some("hevc"),
        };
        let before = recordings(&dir).collect();
        let mut c = command("ffmpeg")?;
        c.args(["-hide_banner", "-nostdin", "-loglevel", "error"]);
        add_input(&mut c, input);
        c.args(["-map", "0:v:0", "-c:v", "copy"]);
        if sound {
            c.args(["-map", "0:a:0?", "-c:a", "aac"]);
        }
        if hevc {
            c.args(["-tag:v", "hvc1"]); // QuickTime won't play it otherwise
        }
        c.args(["-f", "segment", "-segment_time"]);
        c.arg((cfg.segment_minutes.max(1) * 60).to_string());
        c.args(["-segment_atclocktime", "1", "-reset_timestamps", "1", "-strftime", "1"]);
        // Fragmented files stay playable if the computer loses power mid-recording.
        c.args(["-segment_format", "mp4", "-segment_format_options"]);
        c.arg("movflags=+frag_keyframe+empty_moov+default_base_moof");
        c.arg(dir.join("%Y-%m-%d").join("%Y-%m-%d_%H-%M-%S.mp4"));
        c.stdout(Stdio::null());
        let (mut child, stdin, errors) = spawn(&mut c, input)?;
        let guard = Guard::watch(&child).inspect_err(|_| finish(&mut child, Duration::ZERO))?;
        Ok(Self { child, stdin, dir, day, before, errors, since: Instant::now(), _guard: guard })
    }

    pub fn write(&mut self, ts: &[u8]) -> bool {
        self.stdin.as_mut().is_some_and(|s| s.write_all(ts).is_ok())
    }

    /// The file being written and its size, once there is one.
    pub fn file(&self) -> Option<(String, u64)> {
        // Their names sort by time.
        let name = recordings(&self.dir).filter(|n| !self.before.contains(n)).max()?;
        let size = self.dir.join(&name[..10]).join(&name).metadata().ok()?.len();
        (size > 0).then_some((name, size))
    }

    pub fn alive(&mut self) -> bool {
        // ffmpeg doesn't make folders, so tomorrow's has to be there before midnight.
        if self.day != Local::now().date_naive() {
            if let Ok(day) = make_day_folders(&self.dir) {
                self.day = day;
            }
        }
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        // Either of these makes ffmpeg finish the file properly before it quits.
        if self.stdin.take().is_none() {
            interrupt(&mut self.child);
        }
        finish(&mut self.child, Duration::from_secs(6));
        // Only goes away if it is empty.
        if let Some(tomorrow) = self.day.checked_add_days(Days::new(1)) {
            let _ = std::fs::remove_dir(self.dir.join(tomorrow.to_string()));
        }
    }
}

/// Every day has a folder of its own, such as `2026-12-26`. Makes the ones for today and tomorrow.
fn make_day_folders(dir: &Path) -> Result<NaiveDate> {
    let today = Local::now().date_naive();
    for day in [Some(today), today.checked_add_days(Days::new(1))].into_iter().flatten() {
        let folder = dir.join(day.to_string());
        std::fs::create_dir_all(&folder).with_context(|| format!("can't create {}", folder.display()))?;
    }
    Ok(today)
}

/// The names of the recordings around today, which is all a running recorder can have made.
fn recordings(dir: &Path) -> impl Iterator<Item = String> + '_ {
    let today = Local::now().date_naive();
    [today.checked_sub_days(Days::new(1)), Some(today), today.checked_add_days(Days::new(1))]
        .into_iter()
        .flatten()
        .flat_map(|day| std::fs::read_dir(dir.join(day.to_string())))
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".mp4") && n.len() > 10 && n.is_ascii() && !n.starts_with('.'))
}

pub fn finish(child: &mut Child, wait: Duration) {
    let until = Instant::now() + wait;
    while Instant::now() < until {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn video_codec(input: &Input) -> Option<String> {
    let mut c = command("ffprobe").ok()?;
    c.args(["-v", "error"]);
    add_input(&mut c, input);
    c.args(["-select_streams", "v:0", "-show_entries", "stream=codec_name", "-of", "csv=p=0"]);
    c.stdout(Stdio::piped());
    let (child, _stdin, _) = spawn(&mut c, input).ok()?;
    let out = child.wait_with_output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().trim_end_matches(',').to_string())
}

/// Converts a downloaded clip to MP4 and returns its length in seconds.
pub fn to_mp4(ts: &Path, mp4: &Path, codec: Codec, sound: bool) -> Result<f64> {
    let mut c = command("ffmpeg")?;
    c.args(["-hide_banner", "-loglevel", "error", "-y", "-i"]).arg(ts);
    c.args(["-map", "0:v:0", "-c", "copy"]);
    if sound {
        // Left out otherwise: the file always announces a sound track, and ffmpeg fails if it is empty.
        c.args(["-map", "0:a:0"]);
    }
    if codec == Codec::H265 {
        c.args(["-tag:v", "hvc1"]);
    }
    c.args(["-movflags", "+faststart", "-f", "mp4"]).arg(mp4);
    let out = c.stdin(Stdio::null()).output()?;
    if !out.status.success() {
        bail!("couldn't convert the clip: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let out = command("ffprobe")?
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
        .arg(mp4)
        .output()?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .context("the converted clip can't be read back")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_cannot_break_out_of_the_playlist() {
        assert!(playlist("rtsp://cam/a\nfile '/etc/passwd'").is_err());
        assert!(playlist("file:///etc/passwd").is_err());
        assert!(playlist("rtsp://u:it's@cam/1").unwrap().contains(r"file 'rtsp://u:it'\''s@cam/1'"));
    }

    #[test]
    fn errors_never_show_the_password() {
        let url = "rtsp://admin:s3cret@10.0.0.9:554/live?token=t0ken";
        for line in [
            format!("Impossible to open '{url}'"),
            "tcp://admin:s3cret@10.0.0.9:554 failed".into(),
            "bad password s3cret".into(),
            "GET /live?token=t0ken failed".into(),
        ] {
            let out = redact(&line, url);
            assert!(!out.contains("s3cret") && !out.contains("t0ken"), "{out}");
        }
    }
}
