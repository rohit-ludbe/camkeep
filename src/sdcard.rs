//! Lists and downloads the recordings on the camera's SD card.
//!
//! A worker thread holds the connection. The window only sends it requests and
//! reads [`State`]. Nothing here can change or delete anything on the card.

use crate::kp2p::{Clip, Codec, Frame, Kind, LoginRefused, Refused, Session};
use crate::media;
use crate::ts::{Clock, Muxer};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Days, Local, NaiveDate, NaiveDateTime, NaiveTime};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

/// Live recording shares this disk, so leave it some room.
const KEEP_FREE: u64 = 2_000_000_000;
/// Automatic downloads happen unseen, so they stop earlier.
const KEEP_FREE_AUTO: u64 = 10_000_000_000;
const PART: &str = ".part-";

/// Opens a connection.
type Connect<'a> = &'a (dyn Fn() -> Result<Session> + Sync);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Work {
    #[default]
    Idle,
    Listing,
    Downloading,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    OnCard,
    Waiting,
    /// How much is done, from 0 to 1, and how many times faster than real time.
    Loading { done: f32, speed: f32 },
    Saved(PathBuf),
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct Item {
    pub clip: Clip,
    /// By the camera's clock, corrected with the setting for it.
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub status: Status,
}

#[derive(Default)]
pub struct State {
    pub work: Work,
    /// The day that `items` belong to, once it has been listed.
    pub day: Option<NaiveDate>,
    pub items: Vec<Item>,
    pub problem: Option<String>,
    /// How a download of several days is going, or how it went.
    pub several: Option<Several>,
    /// The work was started by the schedule.
    pub auto: bool,
    /// When someone last used the page.
    used: Option<Instant>,
    report: Option<Report>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Several {
    /// The day being worked on, counted from 1.
    pub at: usize,
    pub days: usize,
    pub saved: usize,
}

/// Which recordings of a day to download.
type Wanted = Box<dyn Fn(&Item) -> bool + Send>;

/// How an automatic download went.
pub struct Report {
    pub saved: usize,
    pub problem: Option<String>,
    /// The camera didn't accept the password.
    pub refused: bool,
}

/// Where and what to read. Sent along with every request, so settings can change in between.
#[derive(Clone)]
pub struct Place {
    pub storage: PathBuf,
    pub channel: u32,
    pub clock_offset_hours: i32,
}

enum Ask {
    List(NaiveDate, Place),
    /// By start time, as in [`Clip::start`].
    Download(Vec<i64>, Place),
    /// Everything new on these days that is wanted.
    Days(Vec<NaiveDate>, Wanted, Place),
    /// Everything new on these days that starts between these minutes of the day.
    Auto(Vec<NaiveDate>, (u32, u32), Place),
}

pub struct Card {
    asks: mpsc::Sender<Ask>,
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    cancel: AtomicBool,
    changed: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn set(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().unwrap());
        (self.changed)();
    }

    fn mark(&self, start: i64, status: Status) {
        self.set(|s| {
            if let Some(i) = s.items.iter_mut().find(|i| i.clip.start == start) {
                i.status = status;
            }
        });
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

impl Card {
    /// `connect` opens a new session. `changed` is called whenever there is something new to show.
    pub fn start(
        connect: impl Fn() -> Result<Session> + Send + Sync + 'static,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let shared =
            Arc::new(Shared {
                state: Mutex::default(),
                cancel: AtomicBool::new(false),
                changed: Box::new(changed),
            });
        let (asks, inbox) = mpsc::channel();
        let worker = shared.clone();
        std::thread::spawn(move || run(&connect, &inbox, &worker));
        Self { asks, shared }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.shared.state.lock().unwrap()
    }

    /// Does nothing while other work is going on.
    pub fn list(&self, day: NaiveDate, place: Place) {
        if self.begin(Work::Listing, false) {
            let _ = self.asks.send(Ask::List(day, place));
        }
    }

    pub fn download(&self, starts: Vec<i64>, place: Place) {
        if self.begin(Work::Downloading, false) {
            self.shared.set(|s| {
                for i in s.items.iter_mut().filter(|i| starts.contains(&i.clip.start)) {
                    i.status = Status::Waiting;
                }
            });
            let _ = self.asks.send(Ask::Download(starts, place));
        }
    }

    /// Starts an automatic download. False if other work is going on.
    pub fn auto(&self, days: Vec<NaiveDate>, hours: (u32, u32), place: Place) -> bool {
        self.begin(Work::Listing, true) && self.asks.send(Ask::Auto(days, hours, place)).is_ok()
    }

    /// Downloads everything new on several days, one day after the other.
    pub fn days(&self, days: Vec<NaiveDate>, wanted: impl Fn(&Item) -> bool + Send + 'static, place: Place) {
        if !days.is_empty() && self.begin(Work::Listing, false) {
            self.shared.set(|s| s.several = Some(Several { days: days.len(), ..Default::default() }));
            let _ = self.asks.send(Ask::Days(days, Box::new(wanted), place));
        }
    }

    pub fn take_report(&self) -> Option<Report> {
        self.state().report.take()
    }

    pub fn unused_for(&self, time: Duration) -> bool {
        let s = self.state();
        s.work == Work::Idle && s.used.is_none_or(|t| t.elapsed() > time)
    }

    /// Recordings are being downloaded, or will be as soon as the list is there.
    pub fn downloading(&self) -> bool {
        let s = self.state();
        s.work == Work::Downloading || (s.work == Work::Listing && (s.auto || s.several.is_some()))
    }

    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }

    fn begin(&self, work: Work, auto: bool) -> bool {
        let mut s = self.state();
        if s.work != Work::Idle {
            return false;
        }
        s.work = work;
        s.auto = auto;
        s.problem = None;
        s.several = None;
        if !auto {
            s.used = Some(Instant::now());
        }
        self.shared.cancel.store(false, Ordering::Relaxed);
        true
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Ends when the window drops its [`Card`].
fn run(connect: Connect, inbox: &mpsc::Receiver<Ask>, shared: &Shared) {
    let mut session: Option<Session> = None;
    let mut used = Instant::now();
    loop {
        let ask = match inbox.recv_timeout(Duration::from_secs(1)) {
            Ok(ask) => ask,
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                // Keeps the connection for the next click, but not for ever.
                let alive = session.as_mut().is_some_and(|s| s.poll(Duration::from_millis(10)).is_ok());
                if !alive || used.elapsed() > Duration::from_secs(120) {
                    session = None;
                }
                continue;
            }
        };
        let _awake = (!matches!(ask, Ask::List(..))).then(|| crate::os::Awake::start("Downloading recordings"));
        let result = match ask {
            Ask::List(day, place) => list(connect, &mut session, day, &place, shared),
            Ask::Download(starts, place) => {
                download(connect, &mut session, &starts, &place, KEEP_FREE, shared).and_then(|failed| match failed {
                    0 => Ok(()),
                    _ => bail!("{failed} of {} recordings could not be downloaded", starts.len()),
                })
            }
            Ask::Days(days, wanted, place) => {
                each_day(connect, &mut session, &days, &wanted, KEEP_FREE, &place, &mut 0, shared)
            }
            Ask::Auto(days, hours, place) => {
                let mut saved = 0;
                let result = {
                    let wanted = |i: &Item| within(i.start.time(), hours);
                    each_day(connect, &mut session, &days, &wanted, KEEP_FREE_AUTO, &place, &mut saved, shared)
                };
                let problem = match &result {
                    Err(e) => Some(explain(e)),
                    Ok(()) if shared.cancelled() => Some("Stopped".into()),
                    Ok(()) => None,
                };
                let refused = result.as_ref().is_err_and(|e| e.is::<LoginRefused>());
                shared.set(|s| s.report = Some(Report { saved, problem, refused }));
                result
            }
        };
        used = Instant::now();
        shared.set(|s| {
            s.work = Work::Idle;
            s.auto = false;
            s.problem = result.err().map(|e| explain(&e));
            for i in s.items.iter_mut().filter(|i| matches!(i.status, Status::Waiting | Status::Loading { .. })) {
                i.status = Status::OnCard;
            }
        });
    }
}

fn explain(e: &anyhow::Error) -> String {
    match e.downcast_ref::<LoginRefused>() {
        Some(_) => "The camera didn't accept the saved details. Set it up again".into(),
        None => format!("{e:#}"),
    }
}

/// Runs `work` with a session, and once more with a new one if the connection broke.
fn with_session<T>(
    connect: Connect,
    session: &mut Option<Session>,
    shared: &Shared,
    mut work: impl FnMut(&mut Session) -> Result<T>,
) -> Result<T> {
    let mut retried = false;
    loop {
        if session.is_none() {
            *session = Some(connect()?);
        }
        match work(session.as_mut().unwrap()) {
            Ok(v) => return Ok(v),
            Err(e) => {
                let lost = e.is::<Lost>();
                if lost {
                    *session = None;
                }
                // Only a broken connection is worth a second try.
                if !lost || retried || shared.cancelled() {
                    return Err(e);
                }
                retried = true;
            }
        }
    }
}

/// Marks an error of the connection, as opposed to one of the disk or a refusal.
#[derive(Debug)]
struct Lost;
impl std::fmt::Display for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the connection to the camera broke")
    }
}
impl std::error::Error for Lost {}

/// For errors of a [`Session`]: all but a refusal mean that it can't be used any more.
fn lost(e: anyhow::Error) -> anyhow::Error {
    if e.is::<Refused>() { e } else { e.context(Lost) }
}

// ---------------------------------------------------------------- times

/// The camera counts seconds as if its own clock showed UTC.
fn from_camera(seconds: i64, p: &Place) -> NaiveDateTime {
    DateTime::from_timestamp(seconds + i64::from(p.clock_offset_hours) * 3600, 0).unwrap_or_default().naive_utc()
}

fn to_camera(t: NaiveDateTime, p: &Place) -> i64 {
    t.and_utc().timestamp() - i64::from(p.clock_offset_hours) * 3600
}

// -------------------------------------------------------------- listing

fn list(
    connect: Connect,
    session: &mut Option<Session>,
    day: NaiveDate,
    p: &Place,
    shared: &Shared,
) -> Result<()> {
    shared.set(|s| {
        s.day = None;
        s.items.clear();
    });
    let midnight = |d: NaiveDate| to_camera(d.and_time(NaiveTime::MIN), p);
    let (from, to) = (midnight(day), midnight(day.checked_add_days(Days::new(1)).context("no such day")?) - 1);
    let clips = with_session(connect, session, shared, |s| s.search(p.channel, from, to).map_err(lost))?;
    let saved = Saved::load(&p.storage);
    let mut items: Vec<Item> = (clips.into_iter())
        .map(|clip| {
            let (start, end) = (from_camera(clip.start, p), from_camera(clip.end, p));
            let status = saved.find(&p.storage, start, &clip).map_or(Status::OnCard, Status::Saved);
            Item { clip, start, end, status }
        })
        .collect();
    let mut kinds = BTreeMap::new();
    for i in &items {
        *kinds.entry(i.clip.kind).or_insert(0) += 1;
    }
    eprintln!("SD card, {day}: recordings by type: {kinds:?}");
    items.reverse(); // newest first, like the Recordings page
    shared.set(|s| {
        s.day = Some(day);
        s.items = items;
    });
    Ok(())
}

// ----------------------------------------------------------- downloading

/// What has been downloaded and checked, kept next to the recordings.
#[derive(Default, Serialize, Deserialize)]
struct Saved(BTreeMap<String, Entry>);

#[derive(Serialize, Deserialize)]
struct Entry {
    size: u64,
    sha256: String,
    seconds: f64,
    /// Start and end on the camera.
    clip: (i64, i64),
}

impl Saved {
    fn path(storage: &Path) -> PathBuf {
        storage.join(".sdcard.json")
    }

    fn load(storage: &Path) -> Self {
        std::fs::read(Self::path(storage)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn find(&self, storage: &Path, start: NaiveDateTime, clip: &Clip) -> Option<PathBuf> {
        let name = file_name(start);
        let entry = self.0.get(&name)?;
        if entry.clip != (clip.start, clip.end) {
            return None;
        }
        // In the folder of its day, or outside from before there were any.
        let folder = storage.join("sdcard");
        [folder.join(day_folder(start)).join(&name), folder.join(&name)]
            .into_iter()
            .find(|p| p.metadata().is_ok_and(|m| m.len() == entry.size))
    }
}

fn day_folder(start: NaiveDateTime) -> String {
    start.date().to_string()
}

fn file_name(start: NaiveDateTime) -> String {
    format!("{}.mp4", start.format("%Y-%m-%d_%H-%M-%S"))
}

fn download(
    connect: Connect,
    session: &mut Option<Session>,
    starts: &[i64],
    p: &Place,
    keep_free: u64,
    shared: &Shared,
) -> Result<usize> {
    media::check_storage(&p.storage)?;
    let folder = p.storage.join("sdcard");
    std::fs::create_dir_all(&folder).with_context(|| format!("can't create {}", folder.display()))?;
    // Camkeep may be open twice.
    let lock = File::create(p.storage.join(".sdcard.lock"))?;
    if lock.try_lock().is_err() {
        bail!("Another Camkeep is downloading from the card right now");
    }
    // Left behind if Camkeep was stopped during a download.
    for e in std::fs::read_dir(&folder)?.flatten() {
        if e.file_name().to_string_lossy().starts_with(PART) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let mut wanted: Vec<Item> =
        shared.state.lock().unwrap().items.iter().filter(|i| starts.contains(&i.clip.start)).cloned().collect();
    wanted.sort_by_key(|i| i.clip.start);
    let saved = Saved::load(&p.storage);
    wanted.retain(|i| match saved.find(&p.storage, i.start, &i.clip) {
        Some(path) => {
            shared.mark(i.clip.start, Status::Saved(path));
            false
        }
        None => true,
    });

    one_by_one(connect, session, &wanted, p, &folder, keep_free, shared)
}

/// Returns how many failed.
fn one_by_one(
    connect: Connect,
    session: &mut Option<Session>,
    items: &[Item],
    p: &Place,
    folder: &Path,
    keep_free: u64,
    shared: &Shared,
) -> Result<usize> {
    let mut failed = 0;
    for item in items {
        if shared.cancelled() {
            break;
        }
        let start = item.clip.start;
        if crate::os::free_space(folder).is_some_and(|free| free < keep_free) {
            bail!("The disk is almost full, so the download stopped. Live recording needs the rest");
        }
        shared.mark(start, Status::Loading { done: 0., speed: 0. });
        match with_session(connect, session, shared, |s| fetch(s, item, p, folder, shared)) {
            Ok(Some(path)) => shared.mark(start, Status::Saved(path)),
            Ok(None) => break,
            // Two tries failed. Without a connection the other recordings can't work either.
            Err(e) if session.is_none() => return Err(e),
            Err(e) => {
                failed += 1;
                shared.mark(start, Status::Failed(format!("{e:#}")));
            }
        }
    }
    Ok(failed)
}

/// Lists one day after the other and downloads what is new and wanted.
#[allow(clippy::too_many_arguments)]
fn each_day(
    connect: Connect,
    session: &mut Option<Session>,
    days: &[NaiveDate],
    wanted: &dyn Fn(&Item) -> bool,
    keep_free: u64,
    p: &Place,
    saved: &mut usize,
    shared: &Shared,
) -> Result<()> {
    let mut failed = 0;
    for (n, day) in days.iter().enumerate() {
        if shared.cancelled() {
            break;
        }
        shared.set(|s| {
            s.work = Work::Listing;
            if let Some(d) = &mut s.several {
                d.at = n + 1;
            }
        });
        list(connect, session, *day, p, shared)?;
        // The newest recording may still be growing. The next run gets it.
        let finished = Local::now().naive_local() - chrono::Duration::minutes(2);
        let starts: Vec<i64> = (shared.state.lock().unwrap().items.iter())
            .filter(|i| i.status == Status::OnCard && i.end < finished && wanted(i))
            .map(|i| i.clip.start)
            .collect();
        if starts.is_empty() {
            continue;
        }
        shared.set(|s| {
            s.work = Work::Downloading;
            for i in s.items.iter_mut().filter(|i| starts.contains(&i.clip.start)) {
                i.status = Status::Waiting;
            }
        });
        let result = download(connect, session, &starts, p, keep_free, shared);
        shared.set(|s| {
            *saved += s.items.iter().filter(|i| starts.contains(&i.clip.start) && matches!(i.status, Status::Saved(_))).count();
            if let Some(d) = &mut s.several {
                d.saved = *saved;
            }
        });
        failed += result?;
    }
    if failed > 0 {
        bail!("{failed} recordings could not be downloaded. They are still on the card");
    }
    Ok(())
}

/// The same time twice means all day, and a range may go past midnight.
fn within(time: NaiveTime, (from, to): (u32, u32)) -> bool {
    use chrono::Timelike;
    let at = time.hour() * 60 + time.minute();
    match from.cmp(&to) {
        std::cmp::Ordering::Equal => true,
        std::cmp::Ordering::Less => (from..to).contains(&at),
        std::cmp::Ordering::Greater => at >= from || at < to,
    }
}

/// Files that disappear again unless they are renamed.
struct Parts([PathBuf; 2]);
impl Drop for Parts {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Downloads one recording and checks it. `None` if cancelled.
fn fetch(s: &mut Session, item: &Item, p: &Place, folder: &Path, shared: &Shared) -> Result<Option<PathBuf>> {
    let clip = &item.clip;
    let name = file_name(item.start);
    let target = folder.join(day_folder(item.start)).join(&name);
    if target.exists() || folder.join(&name).exists() {
        bail!("{name} already exists and isn't this recording");
    }
    let parts = Parts(["ts", "mp4"].map(|ext| folder.join(format!("{PART}{}.{ext}", clip.start))));
    let [ts, mp4] = &parts.0;

    s.start_playback(p.channel, clip.start, clip.end).map_err(lost)?;
    let mut out = BufWriter::with_capacity(1 << 20, File::create(ts)?);
    let received = receive(s, clip, &mut out, shared);
    // Also after an error, or the next recording would start with the rest of this one.
    let stopped = s.stop_playback().map_err(lost);
    let Some(Received { codec, sound, millis }) = received? else { return Ok(None) };
    stopped?;
    out.into_inner().map_err(|e| e.into_error())?.sync_all()?;

    let seconds = media::to_mp4(ts, mp4, codec, sound)?;
    if (seconds - millis as f64 / 1000.).abs() > 2. {
        bail!("the saved file is {seconds:.0} sec long instead of {}", millis / 1000);
    }
    let file = File::open(mp4)?;
    let entry = Entry {
        size: file.metadata()?.len(),
        sha256: sha256(&file)?,
        seconds,
        clip: (clip.start, clip.end),
    };
    // The Recordings page shows this as the time a recording ended.
    if let Some(end) = item.end.and_local_timezone(Local).earliest() {
        File::options().write(true).open(mp4)?.set_modified(SystemTime::from(end))?;
    }
    std::fs::create_dir_all(target.parent().unwrap())?;
    // Written first: a crash right here leaves a file to download again, not one nobody checked.
    let mut saved = Saved::load(&p.storage);
    saved.0.insert(name, entry);
    crate::config::write_atomic(&Saved::path(&p.storage), &serde_json::to_vec_pretty(&saved)?)?;
    std::fs::rename(mp4, &target)?;
    Ok(Some(target))
}

struct Received {
    codec: Codec,
    sound: bool,
    millis: u64,
}

/// Writes the frames of one recording. `None` if cancelled.
fn receive(s: &mut Session, clip: &Clip, out: &mut impl Write, shared: &Shared) -> Result<Option<Received>> {
    const QUIET: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 12 });
    let length = clip.seconds().max(1) as u64 * 1000;
    let began = Instant::now();
    let (mut clock, mut buffer, mut span) = (Clock::default(), Vec::new(), Span::new(clip));
    let mut muxer: Option<(Codec, Muxer)> = None;
    let (mut heard, mut told) = (Instant::now(), Instant::now());
    loop {
        if shared.cancelled() {
            return Ok(None);
        }
        // Near the end, a short silence already means that this was all.
        let quiet = if muxer.is_some() && span.complete(clock.millis()) { Duration::from_secs(2) } else { QUIET };
        let Some(f) = s.playback_frame(Duration::from_millis(300)).map_err(lost)? else {
            if heard.elapsed() > quiet {
                break;
            }
            continue;
        };
        heard = Instant::now();
        if muxer.is_none() {
            // A video can only start with a complete picture, and not with one from another recording.
            if f.kind != Kind::Key || !span.begins_with(&f) {
                if began.elapsed() > QUIET * 3 {
                    break;
                }
                continue;
            }
            muxer = Some((f.codec, Muxer::new(f.codec)));
        }
        let (codec, mux) = muxer.as_mut().unwrap();
        let ms = if f.kind == Kind::Audio {
            if span.after(&f) {
                continue;
            }
            clock.audio(&f)
        } else {
            if f.codec != *codec {
                bail!("the video format changes during the recording");
            }
            if span.ends_before(&f, clock.millis()) {
                break;
            }
            clock.video(&f)
        };
        mux.write(&f, ms, &mut buffer);
        out.write_all(&buffer).context("can't write to the disk")?;
        buffer.clear();
        if told.elapsed() > Duration::from_millis(250) {
            told = Instant::now();
            let done = (clock.millis() as f32 / length as f32).min(1.);
            let speed = clock.millis() as f32 / 1000. / began.elapsed().as_secs_f32();
            shared.mark(clip.start, Status::Loading { done, speed });
        }
    }
    let Some((codec, mux)) = muxer else { bail!("the camera sent no video for this recording") };
    let millis = clock.millis();
    if !span.complete(millis) {
        bail!("incomplete: only {} of {} sec arrived", millis / 1000, clip.seconds());
    }
    Ok(Some(Received { codec, sound: mux.sound, millis }))
}

/// Decides which frames belong to a recording. Frames normally carry the time of day in
/// milliseconds. If a camera counts differently, only the length can be compared.
struct Span {
    start: i64,
    end: i64,
    /// Difference between frame times and clip times: whole half hours, as between time zones.
    shift: i64,
    dated: bool,
    last: i64,
}

impl Span {
    /// Clip times are rounded, and key frames come only every few seconds.
    const SLACK: i64 = 3000;

    fn new(c: &Clip) -> Self {
        Self { start: c.start * 1000, end: c.end * 1000, shift: 0, dated: false, last: 0 }
    }

    fn begins_with(&mut self, f: &Frame) -> bool {
        const HALF_HOUR: i64 = 1_800_000;
        let ts = f.ts as i64;
        self.dated = ts > 1_000_000_000_000;
        if !self.dated {
            return true;
        }
        self.shift = (ts - self.start + HALF_HOUR / 2).div_euclid(HALF_HOUR) * HALF_HOUR;
        self.last = ts - self.shift;
        self.last > self.start - 30_000 && self.last < self.end
    }

    fn after(&self, f: &Frame) -> bool {
        self.dated && f.ts as i64 - self.shift >= self.end
    }

    fn ends_before(&mut self, f: &Frame, millis: u64) -> bool {
        if !self.dated {
            return millis as i64 >= self.end - self.start;
        }
        if self.after(f) {
            return true;
        }
        self.last = self.last.max(f.ts as i64 - self.shift);
        false
    }

    fn complete(&self, millis: u64) -> bool {
        let reached = if self.dated { self.last } else { self.start + millis as i64 };
        reached >= self.end - Self::SLACK.min((self.end - self.start) / 2)
    }
}

fn sha256(mut f: &File) -> Result<String> {
    let (mut h, mut b) = (Sha256::new(), vec![0; 1 << 20]);
    loop {
        match f.read(&mut b)? {
            0 => return Ok(crate::sync::hex(&h.finalize())),
            n => h.update(&b[..n]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ts: i64) -> Frame {
        Frame { codec: Codec::H264, kind: Kind::Key, ts: ts as u64, fps: 15, data: vec![] }
    }

    #[test]
    fn camera_times_are_wall_clock() {
        let mut p = Place { storage: PathBuf::new(), channel: 0, clock_offset_hours: 0 };
        // 2026-12-26 18:30:00, whatever the time zone of this Mac.
        assert_eq!(file_name(from_camera(1_798_309_800, &p)), "2026-12-26_18-30-00.mp4");
        p.clock_offset_hours = -2;
        assert_eq!(file_name(from_camera(1_798_309_800, &p)), "2026-12-26_16-30-00.mp4");
        assert_eq!(to_camera(from_camera(1_798_309_800, &p), &p), 1_798_309_800);
    }

    #[test]
    fn hours_of_the_day() {
        let at = |h, m| NaiveTime::from_hms_opt(h, m, 30).unwrap();
        assert!(within(at(3, 0), (0, 0)));
        assert!(within(at(8, 0), (480, 540)) && !within(at(9, 0), (480, 540)));
        // From 10 PM to 6 AM.
        assert!(within(at(23, 0), (1320, 360)) && within(at(5, 59), (1320, 360)) && !within(at(6, 0), (1320, 360)));
    }

    #[test]
    fn knows_where_a_recording_ends() {
        let clip = Clip { start: 1_798_309_800, end: 1_798_309_860, kind: 1 };
        let start = clip.start * 1000;
        // The camera may count in the same time zone as its clips, or in UTC.
        for zone in [0, -19_800_000] {
            let mut s = Span::new(&clip);
            assert!(!s.begins_with(&frame(start + zone - 60_000)), "from the recording before");
            assert!(s.begins_with(&frame(start + zone - 1000)));
            assert!(!s.ends_before(&frame(start + zone + 30_000), 0));
            assert!(!s.complete(0));
            assert!(!s.ends_before(&frame(start + zone + 59_000), 0));
            assert!(s.complete(0));
            assert!(s.ends_before(&frame(start + zone + 60_000), 0));
        }
        // Or from zero.
        let mut s = Span::new(&clip);
        assert!(s.begins_with(&frame(40)));
        assert!(!s.complete(30_000) && s.complete(59_900));
        assert!(!s.ends_before(&frame(59_000), 59_000) && s.ends_before(&frame(60_000), 60_000));
    }
}
