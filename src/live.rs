//! Live video straight from the camera, for watching and for recording.
//!
//! One thread holds the connection, the same kind the SD card uses, and only while someone
//! watches or recording is on. The camera needs no address of this computer for it.

use crate::config::Config;
use crate::kp2p::{Codec, Event, Kind, LoginRefused, Session};
use crate::media::{Decoder, Input, Picture, Recorder};
use crate::ts::{Clock, Muxer};
use anyhow::{bail, Result};
use std::fs::File;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

pub type Connect = Arc<dyn Fn() -> Result<Session> + Send + Sync>;
/// Gets every picture, for the window.
pub type Screen = Arc<dyn Fn(Picture) + Send + Sync>;

/// What the owner chose.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Choice {
    pub on: bool,
    /// The camera's best picture. It takes several times the space and internet data.
    pub high: bool,
}

#[derive(Default)]
struct State {
    choice: Choice,
    recording: bool,
    problem: Option<String>,
    /// Don't connect again before this time.
    after: Option<Instant>,
    refused: bool,
    file: Option<(String, u64)>,
    since: Option<Instant>,
    stop: bool,
    /// A connection is open, or a file is still being finished.
    busy: bool,
}

pub struct Status {
    pub choice: Choice,
    pub recording: bool,
    pub problem: Option<String>,
    /// The file being written and its size, and when recording began.
    pub file: Option<(String, u64)>,
    pub since: Option<Instant>,
}

pub struct Live {
    connect: Connect,
    cfg: Config,
    screen: Screen,
    /// The window shows this camera, not another one.
    seen: AtomicBool,
    state: Mutex<State>,
}

impl Live {
    /// The window watches one camera at a time. See [`Live::show`].
    pub fn start(connect: Connect, cfg: Config, screen: Screen, choice: Choice) -> Arc<Self> {
        let state = Mutex::new(State { choice, ..Default::default() });
        let me = Arc::new(Self { connect, cfg, screen, seen: AtomicBool::new(true), state });
        let weak = Arc::downgrade(&me);
        std::thread::spawn(move || run(&weak));
        me
    }

    /// Whether the window needs pictures. Recording goes on without.
    pub fn show(&self, seen: bool) {
        if !self.seen.swap(seen, Ordering::Relaxed) && seen {
            self.set(|s| if !s.refused { (s.after, s.problem) = (None, None) });
        }
    }

    fn seen(&self) -> bool {
        self.seen.load(Ordering::Relaxed)
    }

    pub fn choose(&self, choice: Choice) {
        self.set(|s| {
            s.choice = choice;
            if !s.refused {
                (s.after, s.problem) = (None, None);
            }
        });
    }

    pub fn status(&self) -> Status {
        let s = self.state.lock().unwrap();
        Status {
            choice: s.choice,
            recording: s.recording,
            problem: s.problem.clone(),
            file: s.file.clone(),
            since: s.since,
        }
    }

    /// Ends the connection and waits until the current file is finished.
    pub fn stop(&self) {
        self.set(|s| s.stop = true);
        let until = Instant::now() + Duration::from_secs(12);
        while self.state.lock().unwrap().busy && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn set(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().unwrap());
    }

    fn choice(&self) -> Choice {
        self.state.lock().unwrap().choice
    }

    fn needed(&self) -> bool {
        let waiting = self.state.lock().unwrap().after.is_some_and(|t| t > Instant::now());
        !waiting && self.wanted()
    }

    fn wanted(&self) -> bool {
        !self.state.lock().unwrap().stop && (self.seen() || self.choice().on)
    }

    /// Runs until nobody needs it any more, or something breaks.
    fn session(&self) -> Result<()> {
        let high = self.choice().high;
        let mut session = (self.connect)()?;
        session.start_live(self.cfg.channel, !high)?;
        let (mut mux, mut clock, mut buffer): (Option<(Codec, Muxer)>, _, _) = (None, Clock::default(), Vec::new());
        let mut recorder: Option<(Recorder, File)> = None;
        let (began, mut heard, mut sound) = (Instant::now(), Instant::now(), false);
        let (mut decoder, mut looked): (Option<Decoder>, _) = (None, Instant::now());
        let mut retry_recording = Instant::now();
        loop {
            let choice = self.choice();
            if !self.wanted() || choice.high != high {
                return Ok(());
            }
            if heard.elapsed() > Duration::from_secs(10) {
                bail!("the camera sends no live picture");
            }
            if !choice.on || recorder.as_mut().is_some_and(|(r, _)| !r.alive()) {
                recorder = None;
            }
            if looked.elapsed() > Duration::from_secs(1) || recorder.is_none() {
                looked = Instant::now();
                let (file, since) = (recorder.as_ref().and_then(|(r, _)| r.file()), recorder.as_ref().map(|(r, _)| r.since));
                self.set(|s| (s.recording, s.file, s.since) = (recorder.is_some(), file, since));
            }
            if !self.seen() || decoder.as_mut().is_some_and(|d| !d.alive()) {
                decoder = None;
            }

            let Some(Event::Media(f)) = session.poll(Duration::from_millis(300))? else { continue };
            let picture = f.kind != Kind::Audio && matches!(f.codec, Codec::H264 | Codec::H265);
            if f.kind != Kind::Audio && !picture {
                continue;
            }
            if picture {
                heard = Instant::now();
            }
            if mux.is_none() {
                if f.kind != Kind::Key {
                    continue;
                }
                mux = Some((f.codec, Muxer::new(f.codec)));
            }
            let (codec, writer) = mux.as_mut().unwrap();
            if picture && f.codec != *codec {
                bail!("the video format changed");
            }
            let ms = if picture { clock.video(&f) } else { clock.audio(&f) };
            writer.write(&f, ms, &mut buffer);
            sound |= writer.sound;
            // ffmpeg has to know from the start whether there is sound, so listen for a moment first.
            // And a video can only start with a complete picture.
            if f.kind == Kind::Key && decoder.is_none() && self.seen() {
                let screen = self.screen.clone();
                decoder = Some(Decoder::start(&Input::Pipe(*codec), move |p| screen(p))?);
            }
            if f.kind == Kind::Key && (sound || began.elapsed() > Duration::from_secs(3)) {
                let input = Input::Pipe(*codec);
                if choice.on && recorder.is_none() && Instant::now() >= retry_recording {
                    match self.record(&input, sound) {
                        Ok(r) => {
                            recorder = Some(r);
                            self.set(|s| s.problem = None);
                        }
                        Err(e) => {
                            retry_recording = Instant::now() + Duration::from_secs(15);
                            self.set(|s| s.problem = Some(format!("{e:#}")));
                        }
                    }
                }
            }
            if decoder.as_mut().is_some_and(|d| !d.write(&buffer)) {
                decoder = None;
            }
            if recorder.as_mut().is_some_and(|(r, _)| !r.write(&buffer)) {
                recorder = None;
            }
            buffer.clear();
        }
    }

    /// The file is a lock: two recordings in one folder could overwrite each other.
    fn record(&self, input: &Input, sound: bool) -> Result<(Recorder, File)> {
        let cfg = &self.cfg;
        crate::media::check_storage(&cfg.storage)?;
        std::fs::create_dir_all(&cfg.storage)?;
        let lock = File::create(cfg.storage.join(".live.lock"))?;
        if lock.try_lock().is_err() {
            bail!("another Camkeep is recording to the same folder");
        }
        Ok((Recorder::start(input, cfg, sound)?, lock))
    }
}

fn run(live: &Weak<Live>) {
    let mut pause = 2;
    loop {
        let Some(me) = live.upgrade().filter(|l| !l.state.lock().unwrap().stop) else { return };
        if !me.needed() {
            drop(me);
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        let began = Instant::now();
        me.set(|s| s.busy = true);
        let result = me.session();
        if began.elapsed() > Duration::from_secs(60) {
            pause = 2;
        }
        me.set(|s| {
            (s.recording, s.busy, s.file, s.since) = (false, false, None, None);
            let Err(e) = result else { return };
            eprintln!("live video: {e:#}");
            s.refused = e.is::<LoginRefused>();
            // Repeated wrong logins could lock the camera, so wait for new details.
            let wait = if s.refused { 86_400 } else { pause };
            s.after = Some(Instant::now() + Duration::from_secs(wait));
            s.problem = Some(if s.refused { "the camera didn't accept the saved details".into() } else { format!("{e:#}") });
        });
        pause = (pause * 2).min(60);
    }
}
