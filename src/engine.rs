//! Keeps the live picture and the recording going. One background thread owns
//! the camera connection, the decoder and the recorder, and restarts whatever stops.
//! The window only sends commands and reads [`State`].

use crate::config::{self, Config, Source};
use crate::live::{Choice, Connect, Live};
use crate::media::{self, Decoder, Input, Picture, Recorder};
use anyhow::{bail, Result};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Video {
    #[default]
    Connecting,
    /// Everything is ready, but the camera isn't sending.
    Waiting,
    Live,
    Problem(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Recording {
    #[default]
    Off,
    /// Switched on, but there is no video to save yet.
    Waiting,
    Starting,
    /// Data is reaching the disk.
    On { since: Instant, file: String, bytes: u64 },
    Problem(String),
}

#[derive(Default)]
pub struct State {
    pub video: Video,
    pub recording: Recording,
    /// The newest picture. The window takes it out to draw it.
    pub picture: Option<Picture>,
    pub size: (usize, usize),
    last_picture: Option<Instant>,
}

enum Command {
    Configure(Config),
    Record(bool),
    Show(bool),
}

pub struct Engine {
    // Dropping the sender is what tells the thread to stop.
    commands: Option<mpsc::Sender<Command>>,
    state: Arc<Mutex<State>>,
    thread: Option<JoinHandle<()>>,
}

type Wake = Arc<dyn Fn() + Send + Sync>;

impl Engine {
    /// `wake` is called whenever there is something new to show.
    /// `connect` opens a connection to the camera, for [`Source::Camera`].
    pub fn start(cfg: Config, connect: Connect, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let (commands, inbox) = mpsc::channel();
        let state = Arc::new(Mutex::new(State::default()));
        let mut worker = Worker::new(cfg, connect, state.clone(), Arc::new(wake));
        let thread = std::thread::spawn(move || worker.run(&inbox));
        Self { commands: Some(commands), state, thread: Some(thread) }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn configure(&self, cfg: Config) {
        self.send(Command::Configure(cfg));
    }

    pub fn record(&self, on: bool) {
        self.send(Command::Record(on));
    }

    /// Whether the window shows this camera. Recording doesn't need that.
    pub fn show(&self, on: bool) {
        self.send(Command::Show(on));
    }

    fn send(&self, c: Command) {
        if let Some(s) = &self.commands {
            let _ = s.send(c);
        }
    }

    /// Finishes the recording and stops every program we started.
    pub fn stop(&mut self) {
        self.commands = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

const TICK: Duration = Duration::from_millis(200);
/// No picture for this long means the video has stopped.
const FROZEN: Duration = Duration::from_secs(5);
/// How long a decoder may run without giving a picture before it is restarted.
const STUCK: Duration = Duration::from_secs(15);
/// How long a recording file may stay the same size. Files grow once per key
/// frame, which can be several seconds apart.
const NOT_WRITING: Duration = Duration::from_secs(30);

struct Worker {
    cfg: Config,
    url: String,
    want_recording: bool,
    shown: bool,
    connect: Connect,
    /// Does all the work when the video comes over the camera's own connection.
    live: Option<Arc<Live>>,
    decoder: Option<(Decoder, Instant)>,
    recorder: Option<Recorder>,
    /// The size of the recording when it last grew, and when that was.
    grew: (String, u64, Instant),
    // Nothing is retried before these times.
    next_decoder: Instant,
    next_recorder: Instant,
    state: Arc<Mutex<State>>,
    wake: Wake,
}

impl Worker {
    fn new(cfg: Config, connect: Connect, state: Arc<Mutex<State>>, wake: Wake) -> Self {
        let now = Instant::now();
        Self {
            want_recording: cfg.record_on_launch,
            shown: true,
            cfg,
            url: String::new(),
            connect,
            live: None,
            decoder: None,
            recorder: None,
            grew: (String::new(), 0, now),
            next_decoder: now,
            next_recorder: now,
            state,
            wake,
        }
    }

    fn run(&mut self, inbox: &mpsc::Receiver<Command>) {
        self.load_url();
        loop {
            match inbox.recv_timeout(TICK) {
                Ok(Command::Configure(cfg)) => self.configure(cfg),
                Ok(Command::Record(on)) => {
                    self.want_recording = on;
                    self.next_recorder = Instant::now();
                }
                Ok(Command::Show(on)) => self.shown = on,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if self.cfg.source == Source::Camera {
                self.keep_camera();
            } else {
                self.keep_video();
                self.keep_recording();
            }
        }
        // The recorder goes first, while there is still video to finish on.
        self.close();
    }

    fn close(&mut self) {
        self.recorder = None;
        self.decoder = None;
        if let Some(l) = self.live.take() {
            l.stop();
        }
    }

    fn configure(&mut self, cfg: Config) {
        self.close();
        self.cfg = cfg;
        self.load_url();
        let now = Instant::now();
        (self.next_decoder, self.next_recorder) = (now, now);
        *self.state.lock().unwrap() = State::default();
        (self.wake)();
    }

    /// The address is a secret with a file of its own.
    fn load_url(&mut self) {
        self.url = match self.cfg.source {
            Source::Url => config::secret(config::CAMERA_URL),
            _ => String::new(),
        };
    }

    fn input(&self) -> Result<Input> {
        Ok(match self.cfg.source {
            Source::Url if self.url.is_empty() => bail!("add the camera's address in Settings"),
            Source::Url => {
                media::check_url(&self.url)?;
                Input::Url(self.url.clone())
            }
            Source::Camera => bail!("this source has its own connection"),
        })
    }

    fn set_video(&self, v: Video) {
        let mut s = self.state.lock().unwrap();
        if s.video != v {
            s.video = v;
            drop(s);
            (self.wake)();
        }
    }

    fn set_recording(&self, r: Recording) {
        let mut s = self.state.lock().unwrap();
        if s.recording != r {
            s.recording = r;
            drop(s);
            (self.wake)();
        }
    }

    fn is_live(&self) -> bool {
        self.state.lock().unwrap().last_picture.is_some_and(|t| t.elapsed() < FROZEN)
    }

    /// Hands the wishes on to [`Live`] and shows how it is doing.
    fn keep_camera(&mut self) {
        let choice = Choice { on: self.want_recording, high: self.cfg.best_picture };
        let live = self.live.get_or_insert_with(|| {
            let (state, wake) = (self.state.clone(), self.wake.clone());
            let screen = Arc::new(move |p| show(&state, &wake, p));
            Live::start(self.connect.clone(), self.cfg.clone(), screen, choice)
        });
        live.show(self.shown);
        let s = live.status();
        if s.choice != choice {
            live.choose(choice);
        }
        let problem = s.problem.map(|p| if p.starts_with("another Camkeep") { "Camkeep is already open and recording".into() } else { p });
        self.set_video(match &problem {
            _ if self.is_live() => Video::Live,
            Some(p) => Video::Problem(p.clone()),
            None => Video::Connecting,
        });
        self.set_recording(match (self.want_recording, s.file, s.since, problem) {
            (false, ..) => Recording::Off,
            (_, Some((file, bytes)), Some(since), _) => Recording::On { since, file, bytes },
            _ if s.recording => Recording::Starting,
            (.., Some(p)) => Recording::Problem(p),
            _ => Recording::Waiting,
        });
    }

    fn keep_video(&mut self) {
        let now = Instant::now();
        if self.is_live() {
            self.set_video(Video::Live);
        }
        if let Some((d, started)) = &mut self.decoder {
            let last = self.state.lock().unwrap().last_picture;
            let quiet = last.map_or(started.elapsed(), |t| t.elapsed().min(started.elapsed()));
            if d.alive() && quiet < STUCK {
                if quiet > FROZEN && last.is_some() {
                    self.set_video(Video::Waiting);
                }
                return;
            }
            let (denied, error) = (d.errors.denied(), d.errors.last());
            self.decoder = None;
            // Otherwise the last picture counts as live for a few more seconds.
            self.state.lock().unwrap().last_picture = None;
            let (video, wait) = match self.cfg.source {
                _ if denied => (Video::Problem("the camera refused the user name or password".into()), 30),
                _ if error.is_empty() => (Video::Waiting, 5),
                _ => (Video::Problem(error), 5),
            };
            self.next_decoder = Instant::now() + Duration::from_secs(wait);
            self.set_video(video);
            return;
        }
        if now < self.next_decoder {
            return;
        }
        let (state, wake) = (self.state.clone(), self.wake.clone());
        let started = self.input().and_then(|input| Decoder::start(&input, move |p| show(&state, &wake, p)));
        match started {
            Ok(d) => self.decoder = Some((d, now)),
            Err(e) => {
                self.next_decoder = now + Duration::from_secs(5);
                self.set_video(Video::Problem(format!("{e:#}")));
            }
        }
    }

    fn keep_recording(&mut self) {
        if !self.want_recording {
            self.recorder = None; // waits until the file is finished
            self.set_recording(Recording::Off);
            return;
        }
        if let Some(r) = &mut self.recorder {
            let alive = r.alive();
            if let Some((file, bytes)) = r.file() {
                if (&file, bytes) != (&self.grew.0, self.grew.1) {
                    self.grew = (file.clone(), bytes, Instant::now());
                }
                if alive && self.grew.2.elapsed() < NOT_WRITING {
                    let since = r.since;
                    self.set_recording(Recording::On { since, file, bytes });
                    return;
                }
            } else if alive && r.since.elapsed() < NOT_WRITING {
                self.set_recording(Recording::Starting);
                return;
            }
            let error = r.errors.last();
            self.recorder = None;
            self.next_recorder = Instant::now() + Duration::from_secs(3);
            // When the camera went away, the recorder stopping is expected.
            if self.is_live() {
                self.set_recording(Recording::Problem(match error.as_str() {
                    "" => "nothing was being saved, trying again".into(),
                    e => e.into(),
                }));
            }
            return;
        }
        if !self.is_live() {
            self.set_recording(Recording::Waiting);
            return;
        }
        if Instant::now() < self.next_recorder {
            return;
        }
        match self.input().and_then(|input| Recorder::start(&input, &self.cfg, true)) {
            Ok(r) => {
                self.grew = (String::new(), 0, Instant::now());
                self.recorder = Some(r);
                self.set_recording(Recording::Starting);
            }
            Err(e) => {
                self.next_recorder = Instant::now() + Duration::from_secs(5);
                self.set_recording(Recording::Problem(format!("{e:#}")));
            }
        }
    }
}

/// Keeps a new picture for the window.
fn show(state: &Mutex<State>, wake: &Wake, p: Picture) {
    let mut s = state.lock().unwrap();
    s.size = (p.w, p.h);
    s.picture = Some(p);
    s.last_picture = Some(Instant::now());
    drop(s);
    wake();
}
