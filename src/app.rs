//! The window: Live, Recordings, SD Card and Settings, drawn with GPUI.
//!
//! GPUI works a little like React: `render` describes the whole window from the
//! current values, and `cx.notify()` asks for it to be drawn again.

use crate::auto::{Auto, Plan};
use crate::cameras::{inside, through, Camera, Cameras, Slot};
use crate::config::{self, Config, Source};
use crate::engine::{Engine, Recording, Video};
use crate::look::{self, card, dot, icon, large_title, look, pill, row, small, Look, MONO, ON_VIDEO, TEXT, TITLE, TITLE_BAR};
use crate::media::{self, Picture};
use crate::merge::{self, Progress};
use crate::os;
use crate::sdcard::{self, Card, Status, Work};
use crate::sync::{self, Saved};
use chrono::{DateTime, Datelike, Days, Local, NaiveDate, NaiveDateTime, Timelike};
use gpui::prelude::*;
use gpui::{
    actions, div, img, point, px, rgb, rgba, size, uniform_list, AnyElement, App, Bounds, ClipboardItem, Context, Div,
    Entity, FocusHandle, FontWeight, KeyBinding, Menu, MenuItem, ObjectFit, PathPromptOptions, PromptLevel,
    RenderImage, Role, SharedString, Stateful, TitlebarOptions, UniformList, UniformListScrollHandle, Window, WindowBackgroundAppearance, WindowBounds,
    WindowOptions,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputState};
use gpui_component::switch::Switch;
use gpui_component::date_picker::{DatePicker, DatePickerEvent, DatePickerState};
use gpui_component::tooltip::Tooltip;
use gpui_component::scroll::ScrollableElement;
use gpui_component::{Disableable, Root, Sizable};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

actions!(camkeep, [ShowLive, ShowRecordings, ShowCard, ShowSettings, ToggleRecording, ToggleFullScreen, CloseWindow, Quit]);

const SEGMENTS: [u32; 5] = [5, 10, 15, 30, 60];
/// Hours of the day to filter by.
const TIMES: [(&str, (u32, u32)); 5] =
    [("Any time", (0, 24)), ("12 to 6 AM", (0, 6)), ("6 AM to 12", (6, 12)), ("12 to 6 PM", (12, 18)), ("6 PM to 12", (18, 24))];
/// When automatic downloads look, in minutes after midnight.
const HOURS: [(&str, (u32, u32)); 3] = [("Any time", (0, 0)), ("6 AM to 6 PM", (360, 1080)), ("6 PM to 6 AM", (1080, 360))];

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Live,
    Recordings,
    Card,
    Settings,
}

fn shortcuts() -> Vec<KeyBinding> {
    // The key for shortcuts is Command on a Mac and Ctrl elsewhere.
    macro_rules! main_key {
        ($key:literal) => {
            if cfg!(target_os = "macos") { concat!("cmd-", $key) } else { concat!("ctrl-", $key) }
        };
    }
    vec![
        KeyBinding::new(main_key!("1"), ShowLive, None),
        KeyBinding::new(main_key!("2"), ShowRecordings, None),
        KeyBinding::new(main_key!("3"), ShowCard, None),
        KeyBinding::new(main_key!("4"), ShowSettings, None),
        KeyBinding::new(main_key!(","), ShowSettings, None),
        KeyBinding::new(main_key!("r"), ToggleRecording, None),
        KeyBinding::new(if cfg!(target_os = "macos") { "ctrl-cmd-f" } else { "f11" }, ToggleFullScreen, None),
        KeyBinding::new(main_key!("w"), CloseWindow, None),
        KeyBinding::new(main_key!("q"), Quit, None),
    ]
}

pub fn run() {
    gpui_platform::application().with_assets(gpui_kit_assets::AllAssets).run(|cx: &mut App| {
        crate::os::full_speed_when_hidden();
        gpui_component::init(cx);
        look::load_fonts(cx);
        cx.bind_keys(shortcuts());
        cx.set_menus([
            Menu::new("Camkeep").items([
                MenuItem::action("Settings…", ShowSettings),
                MenuItem::separator(),
                MenuItem::action("Quit Camkeep", Quit),
            ]),
            Menu::new("Camera").items([MenuItem::action("Start or Stop Recording", ToggleRecording)]),
            Menu::new("Window").items([
                MenuItem::action("Live", ShowLive),
                MenuItem::action("Recordings", ShowRecordings),
                MenuItem::action("SD Card", ShowCard),
                MenuItem::separator(),
                MenuItem::action("Enter or Exit Full Screen", ToggleFullScreen),
                MenuItem::action(if cfg!(target_os = "macos") { "Close and Continue in Background" } else { "Close" }, CloseWindow),
            ]),
        ]);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1120.), px(720.)), cx))),
            window_min_size: Some(size(px(760.), px(480.))),
            titlebar: Some(TitlebarOptions {
                title: Some("Camkeep".into()),
                appears_transparent: cfg!(target_os = "macos"),
                traffic_light_position: Some(point(px(19.), px(19.))),
            }),
            // Other systems draw the title bar themselves, and may not be able to blur.
            window_background: if cfg!(target_os = "macos") {
                WindowBackgroundAppearance::Blurred
            } else {
                WindowBackgroundAppearance::Opaque
            },
            ..Default::default()
        };
        let opened = cx.open_window(options, |window, cx| {
            look::follow_system(window, cx);
            window.observe_window_appearance(look::follow_system).detach();
            let app = cx.new(|cx| Camkeep::new(window, cx));

            // On a Mac, closing only hides Camkeep. Elsewhere it quits, so ask first if that ends something.
            let view = app.downgrade();
            window.on_window_should_close(cx, move |window, cx| {
                view.update(cx, |app, cx| app.close(window, cx)).unwrap_or(true)
            });
            // However the app quits, the current file gets finished.
            let view = app.downgrade();
            cx.on_app_quit(move |cx| {
                let _ = view.update(cx, |app, _| app.stop());
                async {}
            })
            .detach();
            cx.new(|cx| Root::new(app, window, cx))
        });
        cx.spawn(async move |cx| {
            if let Err(e) = opened.await {
                eprintln!("can't open the window: {e:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });
}

struct Camkeep {
    /// Never empty: without a camera there is one that can't connect.
    cams: Vec<Cam>,
    /// The one on screen. Every page shows only this camera.
    now: usize,
    /// Missing until the saved details were read.
    store: Option<Arc<Cameras>>,
    /// Tells the window that a camera or its SD card has something new.
    tell: async_channel::Sender<()>,
    cfg: Config,
    page: Page,
    focus: FocusHandle,
    /// The picture on screen, and the one before it. GPUI keeps every picture
    /// on the graphics card until told otherwise, so old ones are dropped here,
    /// one step late because the last drawn frame may still use them.
    pictures: [Option<Arc<RenderImage>>; 2],
    files: Vec<Saved>,
    /// `files` with a heading for each day.
    rows: Vec<Row>,
    /// Settings that are being edited but not saved yet.
    draft: Config,
    url_input: Entity<InputState>,
    message: Option<Result<&'static str, String>>,
    /// Shows the instructions although a camera is already set up.
    adding: bool,
    /// Closed, but still at work. Only on a Mac.
    hidden: bool,
    filter: Filter,
    /// The day shown on the SD card page.
    day: NaiveDate,
    /// Where the lists of the Recordings and SD card pages are scrolled to.
    file_scroll: UniformListScrollHandle,
    card_scroll: UniformListScrollHandle,
    /// The calendars of the SD card and Recordings pages.
    card_date: Entity<DatePickerState>,
    range_date: Entity<DatePickerState>,
    /// SD card days to download in one go, while the box for that is open.
    several: Option<BTreeSet<NaiveDate>>,
    file_date: Entity<DatePickerState>,
    /// Days with recordings, for the calendar.
    file_days: Arc<Mutex<BTreeSet<NaiveDate>>>,
    /// Day folders that are open on the Recordings page.
    open_days: BTreeSet<NaiveDate>,
    /// One video being made of several recordings, and how the last one went.
    merging: Option<Arc<Progress>>,
    merged: Option<Result<(String, PathBuf), String>>,
    /// Make one video of this SD card day as soon as all of it is downloaded.
    then_merge: Option<(String, NaiveDate, PathBuf)>,
    /// Recordings picked there, by start time.
    picked: BTreeSet<i64>,
    /// What went wrong when adding the camera.
    setup_problem: Option<String>,
}

/// What the Recordings and SD Card pages show.
#[derive(Clone, Copy, PartialEq)]
struct Filter {
    /// `live` or `sdcard`, or empty for both.
    from: &'static str,
    time: (u32, u32),
    /// Recordings: only this day.
    day: Option<NaiveDate>,
    oldest_first: bool,
    /// SD card: `Some(true)` for saved ones, `Some(false)` for the others.
    saved: Option<bool>,
    /// SD card: at least this many seconds long.
    length: i64,
    /// SD card: only what the camera marked as motion.
    motion: bool,
}

impl Default for Filter {
    fn default() -> Self {
        Self { from: "", time: TIMES[0].1, day: None, oldest_first: false, saved: None, length: 0, motion: false }
    }
}

impl Filter {
    fn hour(&self, start: Option<NaiveDateTime>) -> bool {
        self.time == TIMES[0].1 || start.is_some_and(|s| (self.time.0..self.time.1).contains(&s.hour()))
    }

    fn file(&self, f: &Saved) -> bool {
        (self.from.is_empty() || f.name.starts_with(&format!("{}/", self.from))) && self.day.is_none_or(|d| d == day_of(f)) && self.hour(started(f))
    }

    fn item(&self, i: &sdcard::Item) -> bool {
        self.saved.is_none_or(|s| s == matches!(i.status, Status::Saved(_)))
            && i.clip.seconds() >= self.length
            && (!self.motion || i.clip.kind == MOTION)
            && self.hour(Some(i.start))
    }
}

/// One camera and everything that works on it.
struct Cam {
    /// Empty if there is no camera.
    key: String,
    name: String,
    folder: String,
    slot: Slot,
    engine: Engine,
    card: Card,
    auto: Auto,
    shown: (Video, Recording),
}

impl Cam {
    fn new(c: Option<Camera>, cfg: Config, tell: &async_channel::Sender<()>) -> Self {
        let (key, name, folder, connect) = match c {
            Some(c) => (c.key, c.name, c.folder, Some(c.connect)),
            None => Default::default(),
        };
        // The first camera's settings are where they were when there was only one.
        let home = if folder.is_empty() { config::dir() } else { config::dir().join("cameras").join(&key) };
        let slot = Slot::default();
        *slot.lock().unwrap() = connect;
        let connect = through(&slot);
        let wake = || {
            let tell = tell.clone();
            move || {
                let _ = tell.try_send(());
            }
        };
        Self {
            engine: Engine::start(cfg, connect.clone(), wake()),
            card: Card::start(move || connect(), wake()),
            auto: Auto::new(home.join("auto.json")),
            shown: Default::default(),
            key,
            name,
            folder,
            slot,
        }
    }

    fn ready(&self) -> bool {
        !self.key.is_empty()
    }

    fn recording_wanted(&self) -> bool {
        self.shown.1 != Recording::Off
    }
}

impl Camkeep {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = Config::load();
        // One waiting message is enough: it only means "look again".
        let (tell, told) = async_channel::bounded(1);
        cx.spawn(async move |this, cx| {
            while told.recv().await.is_ok() {
                if this.update(cx, |app, cx| app.refresh(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        // Keeps the clock and the file list moving when nothing else happens.
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let ok = this.update(cx, |app, cx| {
                if app.merging.is_some() || app.cams.iter().any(|c| matches!(c.shown.1, Recording::On { .. })) {
                    cx.notify();
                }
                if app.page == Page::Recordings {
                    app.load_files(cx);
                }
                app.merge_when_downloaded(cx);
                for cam in app.cams.iter().filter(|c| c.ready()) {
                    if let Err(e) = cam.auto.tick(&cam.card, || app.place(cam)) {
                        eprintln!("automatic download: {e:#}");
                    }
                }
            });
            if ok.is_err() {
                break;
            }
        })
        .detach();

        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let url_input = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("Saved address is kept"));
        // Typing can make the Save button appear.
        cx.observe(&url_input, |_, _, cx| cx.notify()).detach();
        Self::open_cameras(cx);
        let card_date = cx.new(|cx| {
            let mut s = DatePickerState::new(window, cx).date_format("%-d %B %Y").disabled_matcher(|d: &jiff::civil::Date| from_calendar(*d) > Local::now().date_naive());
            s.set_date(to_calendar(Local::now().date_naive()), window, cx);
            s
        });
        cx.observe_window_activation(window, |a, window, cx| {
            if a.hidden && window.is_window_active() {
                a.hidden = false;
                a.show_cameras();
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&card_date, |a, _, DatePickerEvent::Change(d), cx| {
            if let Some(d) = d.start() {
                let day = from_calendar(d.date());
                if day != a.day {
                    a.show_day(day, cx);
                }
            }
        })
        .detach();
        let range_date = cx.new(|cx| {
            DatePickerState::range(window, cx)
                .date_format("%-d %b %Y")
                .disabled_matcher(|d: &jiff::civil::Date| from_calendar(*d) > Local::now().date_naive())
        });
        cx.subscribe(&range_date, |a, _, DatePickerEvent::Change(d), cx| {
            if let (Some(from), Some(to), Some(days)) = (d.start(), d.end(), &mut a.several) {
                days.extend(days_between(from_calendar(from.date()), from_calendar(to.date()), Local::now().date_naive()));
                cx.notify();
            }
        })
        .detach();
        let file_days: Arc<Mutex<BTreeSet<NaiveDate>>> = Arc::default();
        let file_date = cx.new(|cx| {
            let days = file_days.clone();
            DatePickerState::new(window, cx)
                .date_format("%-d %B %Y")
                .disabled_matcher(move |d: &jiff::civil::Date| !days.lock().unwrap().contains(&from_calendar(*d)))
        });
        cx.subscribe(&file_date, |a, _, DatePickerEvent::Change(d), cx| {
            let day = d.start().map(|d| from_calendar(d.date()));
            a.set_filter(|f| f.day = day, cx);
        })
        .detach();
        Self {
            file_scroll: Default::default(),
            card_scroll: Default::default(),
            card_date,
            range_date,
            several: None,
            hidden: false,
            file_date,
            file_days,
            open_days: [Local::now().date_naive()].into(),
            merging: None,
            merged: None,
            then_merge: None,
            cams: vec![Cam::new(None, cfg.clone(), &tell)],
            now: 0,
            store: None,
            tell,
            page: Page::Live,
            focus,
            pictures: [None, None],
            files: Vec::new(),
            rows: Vec::new(),
            url_input,
            draft: cfg.clone(),
            cfg,
            message: None,
            adding: false,
            filter: Filter::default(),
            day: Local::now().date_naive(),
            picked: BTreeSet::new(),
            setup_problem: None,
        }
    }

    fn open_cameras(cx: &mut Context<Self>) {
        let read = cx.background_executor().spawn(async { Cameras::open(config::dir()) });
        cx.spawn(async move |this, cx| {
            let store = Arc::new(read.await);
            let _ = this.update(cx, |app, cx| {
                app.store = Some(store.clone());
                app.use_cameras(store.list(), true, cx);
            });
        })
        .detach();
    }

    /// Takes over what the engine has to show.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let (mut picture, mut changed) = (None, false);
        for (i, cam) in self.cams.iter_mut().enumerate() {
            let mut s = cam.engine.state();
            let new = s.picture.take();
            if i == self.now {
                picture = new;
            }
            let shown = (s.video.clone(), s.recording.clone());
            drop(s);
            changed |= shown != cam.shown;
            cam.shown = shown;
        }
        // The SD card uses the same bell.
        changed |= self.page == Page::Card;
        if let Some(p) = picture.filter(|_| self.page == Page::Live) {
            self.show_picture(p, cx);
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    fn show_picture(&mut self, p: Picture, cx: &mut Context<Self>) {
        let Some(buffer) = image::RgbaImage::from_raw(p.w as u32, p.h as u32, p.bgra) else { return };
        let new = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
        let [current, old] = &mut self.pictures;
        if let Some(old) = std::mem::replace(old, current.replace(new)) {
            cx.drop_image(old, None);
        }
    }

    fn load_files(&mut self, cx: &mut Context<Self>) {
        let (root, key) = (self.storage(self.cam()), self.cam().key.clone());
        let read = cx.background_executor().spawn(async move { sync::saved_files(&root) });
        cx.spawn(async move |this, cx| {
            let files = read.await;
            let _ = this.update(cx, |app, cx| {
                if app.cam().key != key {
                    return;
                }
                *app.file_days.lock().unwrap() = files.iter().map(day_of).collect();
                app.files = files;
                app.arrange();
                cx.notify();
            });
        })
        .detach();
    }

    /// Puts the filtered files in order, under a heading for each day.
    fn arrange(&mut self) {
        let mut shown: Vec<usize> = (0..self.files.len()).filter(|i| self.filter.file(&self.files[*i])).collect();
        if self.filter.oldest_first {
            shown.reverse();
        }
        let open = |day| self.filter.day.is_some() || self.open_days.contains(&day);
        self.rows = group_by_day(&self.files, &shown, open, Local::now().date_naive());
    }

    fn set_filter(&mut self, change: impl FnOnce(&mut Filter), cx: &mut Context<Self>) {
        change(&mut self.filter);
        self.picked.clear();
        self.arrange();
        cx.notify();
    }

    fn cam(&self) -> &Cam {
        &self.cams[self.now]
    }

    fn storage(&self, cam: &Cam) -> PathBuf {
        inside(&self.cfg.storage, &cam.folder)
    }

    /// The settings for one camera. An address of another make takes the place of the first one.
    fn cfg_for(&self, first: bool, folder: &str) -> Config {
        let source = if first { self.cfg.source } else { Source::Camera };
        Config { source, storage: inside(&self.cfg.storage, folder), ..self.cfg.clone() }
    }

    /// Goes on with the cameras that stay, and ends the work on those that are gone.
    fn use_cameras(&mut self, list: anyhow::Result<Vec<Camera>>, opening: bool, cx: &mut Context<Self>) {
        let list = match list {
            Ok(l) => l,
            Err(e) => {
                self.setup_problem = Some(format!("{e:#}"));
                return cx.notify();
            }
        };
        let shown = self.cam().key.clone();
        let mut old = std::mem::take(&mut self.cams);
        for (i, c) in list.into_iter().enumerate() {
            let mut cfg = self.cfg_for(i == 0, &c.folder);
            let cam = match old.iter().position(|o| o.key == c.key) {
                Some(at) => {
                    let mut cam = old.remove(at);
                    cam.name = c.name;
                    *cam.slot.lock().unwrap() = Some(c.connect);
                    // This cuts a recording in two, so leave one that works alone.
                    if !matches!(cam.shown.1, Recording::On { .. }) {
                        cam.engine.configure(cfg);
                    }
                    cam
                }
                None => {
                    // "Record when Camkeep opens" doesn't mean a camera that is added later.
                    cfg.record_on_launch &= opening;
                    Cam::new(Some(c), cfg, &self.tell)
                }
            };
            self.cams.push(cam);
        }
        if self.cams.is_empty() {
            let cfg = Config { record_on_launch: false, ..self.cfg_for(true, "") };
            self.cams.push(Cam::new(None, cfg, &self.tell));
        }
        // Finishing a file takes a moment, so not here.
        std::thread::spawn(move || drop(old));
        let now = self.cams.iter().position(|c| c.key == shown).unwrap_or(0);
        self.select(now, cx);
        self.tidy(cx);
    }

    /// Recordings from before there were day folders get one too.
    fn tidy(&self, cx: &mut Context<Self>) {
        let roots: Vec<_> = self.cams.iter().map(|c| self.storage(c)).collect();
        cx.background_executor().spawn(async move { roots.iter().for_each(|r| sync::tidy(r)) }).detach();
    }

    /// Asks where to, and makes one video of these recordings.
    fn save_as_one(&mut self, files: Vec<PathBuf>, day: NaiveDate, cx: &mut Context<Self>) {
        self.ask_where(day, cx, move |app, to, cx| app.merge(files, to, cx));
    }

    fn ask_where(&self, day: NaiveDate, cx: &mut Context<Self>, then: impl FnOnce(&mut Self, PathBuf, &mut Context<Self>) + 'static) {
        let name = Some(self.cam().name.as_str()).filter(|n| !n.is_empty()).unwrap_or("Camera");
        let name: String = name.chars().filter(|c| c.is_alphanumeric() || " -_".contains(*c)).collect();
        let folder = dirs::download_dir().unwrap_or_else(|| self.cfg.storage.clone());
        let answer = cx.prompt_for_new_path(&folder, Some(&format!("{} {day}.mp4", name.trim())));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(to))) = answer.await {
                let to = if to.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4")) { to } else { to.with_extension("mp4") };
                let _ = this.update(cx, |app, cx| then(app, to, cx));
            }
        })
        .detach();
    }

    fn merge(&mut self, files: Vec<PathBuf>, to: PathBuf, cx: &mut Context<Self>) {
        if self.merging.is_some() {
            return;
        }
        let progress = Arc::new(Progress::default());
        (self.merging, self.merged) = (Some(progress.clone()), None);
        let work = cx.background_executor().spawn(async move { merge::merge(&files, &to, &progress) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |app, cx| {
                app.merging = None;
                app.merged = match result {
                    Ok(None) => None,
                    Ok(Some(m)) => {
                        let mut text = match m.files.len() {
                            1 => "Saved as one video".to_string(),
                            n => format!("Saved as {n} videos, because the picture's size or format changed that day"),
                        };
                        match m.damaged {
                            0 => {}
                            1 => text += ". 1 recording can't be read and was left out",
                            n => text += &format!(". {n} recordings can't be read and were left out"),
                        }
                        m.files.into_iter().next().map(|f| Ok((text, f)))
                    }
                    Err(e) => Some(Err(format!("No video was made: {e:#}"))),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Makes one video of a day on the Recordings page, of what the filters show.
    fn merge_day(&mut self, day: NaiveDate, window: &mut Window, cx: &mut Context<Self>) {
        let of = |a: &Self, kind: &str| -> Vec<PathBuf> {
            let mut v: Vec<_> = (a.files.iter())
                .filter(|f| day_of(f) == day && a.filter.file(f) && f.settled() && f.name.starts_with(kind) && f.name.ends_with(".mp4"))
                .collect();
            v.sort_by_key(|f| started(f));
            v.into_iter().map(|f| f.path.clone()).collect()
        };
        let (live, sdcard) = (of(self, "live/"), of(self, "sdcard/"));
        if live.is_empty() || sdcard.is_empty() {
            let files = [live, sdcard].concat();
            if !files.is_empty() {
                self.save_as_one(files, day, cx);
            }
            return;
        }
        let answer = window.prompt(
            PromptLevel::Info,
            "Which recordings?",
            Some("This day has live recordings and SD card downloads. They can show the same moments, so one video takes only one kind."),
            &["SD card", "Live", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let files = match answer.await {
                Ok(0) => sdcard,
                Ok(1) => live,
                _ => return,
            };
            let _ = this.update(cx, |app, cx| app.save_as_one(files, day, cx));
        })
        .detach();
    }

    /// Downloads what is missing of the SD card day, then makes one video of it.
    fn merge_card_day(&mut self, cx: &mut Context<Self>) {
        let day = self.day;
        self.ask_where(day, cx, move |app, to, cx| {
            let cam = app.cam();
            let missing: Vec<i64> = {
                let s = cam.card.state();
                if s.day != Some(day) || s.work != Work::Idle {
                    return;
                }
                s.items.iter().filter(|i| !matches!(i.status, Status::Saved(_))).map(|i| i.clip.start).collect()
            };
            let key = cam.key.clone();
            if !missing.is_empty() {
                cam.card.download(missing, app.place(cam));
            }
            (app.then_merge, app.merged) = (Some((key, day, to)), None);
            app.merge_when_downloaded(cx);
            cx.notify();
        });
    }

    fn merge_when_downloaded(&mut self, cx: &mut Context<Self>) {
        let Some((key, day, to)) = self.then_merge.clone() else { return };
        let Some(cam) = self.cams.iter().find(|c| c.key == key) else {
            self.then_merge = None;
            return;
        };
        let s = cam.card.state();
        // Right after asking, the download may not have begun.
        if s.work != Work::Idle || s.items.iter().any(|i| matches!(i.status, Status::Waiting | Status::Loading { .. })) {
            return;
        }
        let mut items: Vec<_> = s.items.iter().collect();
        items.sort_by_key(|i| i.clip.start);
        let files: Vec<PathBuf> = (items.iter())
            .filter_map(|i| if let Status::Saved(p) = &i.status { Some(p.clone()) } else { None })
            .collect();
        let missing = items.len() - files.len();
        let same = s.day == Some(day);
        drop(items);
        drop(s);
        self.then_merge = None;
        if same && missing == 0 && !files.is_empty() {
            self.merge(files, to, cx);
        } else {
            self.merged = Some(Err(format!(
                "No video was made: {}",
                if same { format!("{missing} of the day's recordings are not downloaded") } else { "another day was opened".into() }
            )));
            cx.notify();
        }
    }

    /// Shows another camera, on the same page.
    fn select(&mut self, now: usize, cx: &mut Context<Self>) {
        self.now = now.min(self.cams.len() - 1);
        self.show_cameras();
        for old in std::mem::take(&mut self.pictures).into_iter().flatten() {
            cx.drop_image(old, None);
        }
        self.picked.clear();
        self.files.clear();
        self.arrange();
        self.load_files(cx);
        let day = self.cam().card.state().day;
        if let Some(day) = day {
            self.day = day;
        }
        if self.page == Page::Card {
            self.open_card();
        }
        cx.notify();
    }

    /// Finishes every recording, all at the same time.
    fn stop(&mut self) {
        if let Some(p) = &self.merging {
            p.stop();
        }
        std::thread::scope(|s| {
            for c in &mut self.cams {
                s.spawn(|| c.engine.stop());
            }
        });
    }

    fn go(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        self.message = None;
        self.focus.focus(window, cx);
        if page == Page::Recordings {
            self.load_files(cx);
        }
        if page == Page::Card {
            self.open_card();
        }
        cx.notify();
    }

    fn recording_wanted(&self) -> bool {
        self.cam().recording_wanted()
    }

    fn toggle_recording(&mut self) {
        self.cam().engine.record(!self.recording_wanted());
    }

    /// True if the window should go away for good.
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !cfg!(target_os = "macos") {
            return self.may_quit(window, cx);
        }
        if window.is_fullscreen() {
            window.toggle_fullscreen();
        } else {
            self.hidden = true;
            self.show_cameras();
            // A click on the Dock icon brings it back.
            cx.hide();
        }
        false
    }

    /// Nobody watches a hidden window, so live view needn't use internet data for it.
    fn show_cameras(&self) {
        for (i, c) in self.cams.iter().enumerate() {
            c.engine.show(i == self.now && !self.hidden);
        }
    }

    /// True if Camkeep can quit now. Otherwise asks, and quits later.
    fn may_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let recording = self.cams.iter().any(Cam::recording_wanted);
        let downloading = self.cams.iter().any(|c| c.card.downloading());
        let (question, more) = match (recording, downloading) {
            (false, false) => return true,
            (true, false) => ("Stop recording and quit?", "Camkeep only records while it is open."),
            (false, true) => ("Stop the download and quit?", "Finished recordings are kept. Start the download again to get the rest."),
            (true, true) => ("Stop recording and downloading, and quit?", "Finished recordings are kept. Start the download again to get the rest."),
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            question,
            Some(more),
            &["Stop and Quit", "Cancel"],
            cx,
        );
        cx.spawn(async move |_, cx| {
            if answer.await == Ok(0) {
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        false
    }

    fn save_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.message = Some(self.try_save(cx).map(|()| "Saved").map_err(|e| format!("{e:#}")));
        if matches!(self.message, Some(Ok(_))) {
            // The address is saved now. Don't keep it in the window as well.
            self.url_input.update(cx, |i, cx| i.set_value("", window, cx));
        }
        cx.notify();
    }

    /// True if the page shows something that isn't saved yet.
    fn unsaved(&self, cx: &App) -> bool {
        self.draft != self.cfg || !self.url_input.read(cx).value().is_empty()
    }

    fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.draft = self.cfg.clone();
        self.message = None;
        self.url_input.update(cx, |i, cx| i.set_value("", window, cx));
        cx.notify();
    }

    fn try_save(&mut self, cx: &mut Context<Self>) -> anyhow::Result<()> {
        let new = self.draft.clone();
        if let Some(p) = new.problem() {
            anyhow::bail!(p);
        }
        media::check_storage(&new.storage)?;
        let url = self.url_input.read(cx).value().trim().to_string();
        let new_url = new.source == Source::Url && !url.is_empty();
        if new_url {
            media::check_url(&url)?;
            config::set_secret(config::CAMERA_URL, &url)?;
        }
        new.save()?;
        self.draft = new.clone();
        // Restarting the video cuts the recording in two, so only do it for a real change.
        if new != self.cfg || new_url {
            self.cfg = new;
            for (i, c) in self.cams.iter().enumerate() {
                c.engine.configure(self.cfg_for(i == 0, &c.folder));
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------- sidebar

    fn sidebar(&self, l: Look, cx: &mut Context<Self>) -> impl IntoElement {
        let item = |label: &'static str, symbol: &'static str, page: Page| {
            let on = self.page == page;
            div()
                .id(label)
                .role(Role::Button)
                .aria_label(label)
                .aria_selected(on)
                .flex()
                .items_center()
                .gap_2p5()
                .h(px(32.))
                .px_2p5()
                .rounded(px(7.))
                .when(on, |d| d.bg(l.fill).font_weight(FontWeight::MEDIUM))
                .child(icon(symbol, 17., l.accent))
                .child(label)
                .on_click(cx.listener(move |a, _, w, cx| a.go(page, w, cx)))
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(208.))
            .h_full()
            .px_2p5()
            .pb_3()
            .pt(TITLE_BAR)
            .gap_0p5()
            .bg(l.sidebar)
            .border_r_1()
            .border_color(l.line)
            .child(item("Live", "video", Page::Live))
            .child(item("Recordings", "film", Page::Recordings))
            .child(item("SD Card", "memory-stick", Page::Card))
            .child(item("Settings", "settings", Page::Settings))
            .when(self.cams.len() > 1, |d| {
                d.child(small(l, "Cameras").px_2p5().pt_4().pb_1()).children(self.cams.iter().enumerate().map(|(i, c)| {
                    let on = i == self.now;
                    let recording = matches!(c.shown.1, Recording::On { .. });
                    div()
                        .id(SharedString::from(format!("camera-{}", c.key)))
                        .role(Role::Button)
                        .aria_label(if recording { format!("{}, recording", c.name) } else { c.name.clone() })
                        .aria_selected(on)
                        .flex()
                        .items_center()
                        .gap_2p5()
                        .h(px(32.))
                        .px_2p5()
                        .rounded(px(7.))
                        .when(on, |d| d.bg(l.fill).font_weight(FontWeight::MEDIUM))
                        .child(div().flex_1().min_w_0().truncate().child(c.name.clone()))
                        .when(recording, |d| d.child(dot(l.red)))
                        .on_click(cx.listener(move |a, _, _, cx| a.select(i, cx)))
                }))
            })
            .child(div().flex_1())
            .when_some(self.merging.clone(), |d, p| {
                d.child(note(l).child(div().flex_1().child(format!("Making one video, {}%", p.percent()))).child(
                    Button::new("stop-merging").label("Stop").small().on_click(move |_, _, _| p.stop()),
                ))
            })
            .when_some(self.merged.clone(), |d, m| {
                let (text, file) = match m {
                    Ok((text, file)) => (text, Some(file)),
                    Err(e) => (e, None),
                };
                d.child(
                    note(l)
                        .flex_col()
                        .items_start()
                        .child(div().w_full().child(text))
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .when_some(file, |d, f| {
                                    d.child(Button::new("show-merged").label("Show").small().on_click(move |_, _, cx| cx.reveal_path(&f)))
                                })
                                .child(Button::new("hide-merged").label("Close").small().on_click(cx.listener(|a, _, _, cx| {
                                    a.merged = None;
                                    cx.notify();
                                }))),
                        ),
                )
            })
            .when(self.page != Page::Live && self.recording_wanted(), |d| {
                let (color, text) = self.recording_status(l);
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2p5()
                        .py_2()
                        .rounded(px(7.))
                        .bg(l.fill)
                        .text_size(px(12.))
                        .child(dot(color))
                        .child(div().min_w_0().flex_1().child(text)),
                )
            })
    }

    // ---------------------------------------------------------------- live

    fn recording_status(&self, l: Look) -> (gpui::Rgba, String) {
        match &self.cam().shown.1 {
            Recording::Off => (l.dim, "Not recording".into()),
            Recording::Waiting => (l.orange, "Recording starts when video arrives".into()),
            Recording::Starting => (l.orange, "Starting to record".into()),
            Recording::On { since, .. } => (l.red, format!("Recording {}", clock(since.elapsed()))),
            Recording::Problem(e) => (l.orange, format!("Not recording: {e}")),
        }
    }

    fn live(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let l = look(cx);
        let live = self.cam().shown.0 == Video::Live;
        let height = self.cam().engine.state().size.1;
        let picture = self.pictures[0].clone().filter(|_| live);
        div()
            .relative()
            .size_full()
            .bg(rgb(0x000000))
            .text_color(rgb(ON_VIDEO))
            .when_some(picture, |d, p| {
                d.child(img(p).absolute().inset_0().size_full().object_fit(ObjectFit::Contain))
            })
            .when(!live, |d| {
                // Leaves room for the controls below, so the two never overlap.
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .bottom(px(96.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(self.no_video(cx)),
                )
            })
            .child(
                div()
                    .absolute()
                    .top_3()
                    .left_4()
                    .right_4()
                    .flex()
                    .justify_between()
                    .gap_4()
                    .child(if live {
                        pill().child(dot(l.green)).child(format!("Live  {height}p"))
                    } else {
                        div()
                    })
                    .when(self.recording_wanted(), |d| {
                        let (color, text) = self.recording_status(l);
                        d.child(pill().min_w_0().child(dot(color)).child(div().min_w_0().truncate().child(text)))
                    }),
            )
            .child(
                div().absolute().bottom_5().left_0().right_0().flex().justify_center().child(
                    div()
                        .flex()
                        .items_center()
                        .gap_4()
                        .px_4()
                        .py_2()
                        .rounded_full()
                        .bg(rgba(0x2c2c2ed9))
                        .border_1()
                        .border_color(rgba(0xffffff1f))
                        .shadow_lg()
                        .child(
                            round_button("open-recordings", "film", "Recordings")
                                .on_click(cx.listener(|a, _, w, cx| a.go(Page::Recordings, w, cx))),
                        )
                        .child(self.record_button(cx))
                        .child(
                            round_button("fullscreen", "maximize-2", "Full screen")
                                .on_click(|_, window, _| window.toggle_fullscreen()),
                        ),
                ),
            )
    }

    /// Like the one in the Camera app: a red circle that turns into a square while recording.
    fn record_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let on = self.recording_wanted();
        let label = if on { "Stop recording" } else { "Record" };
        div()
            .id("record")
            .role(Role::Button)
            .aria_label(label)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(48.))
            .rounded_full()
            .border_2()
            .border_color(rgb(0xffffff))
            .hover(|d| d.bg(rgba(0xffffff1a)))
            .child(
                div()
                    .bg(rgb(0xd20f39))
                    .map(|d| if on { d.size(px(20.)).rounded(px(5.)) } else { d.size(px(38.)).rounded_full() }),
            )
            .tooltip(move |window, cx| Tooltip::new(format!("{label}  {}", os::RECORD_KEY)).build(window, cx))
            .on_click(cx.listener(|a, _, _, _| a.toggle_recording()))
    }

    /// What to do when there is no picture.
    fn no_video(&self, cx: &mut Context<Self>) -> Div {
        let dim = rgb(0xa1a1a6);
        let page = |symbol: &'static str, title: &'static str, text: String| {
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_3()
                .w_full()
                .max_w(px(480.))
                .px_6()
                .text_center()
                .child(icon(symbol, 44., rgb(0x7c7c80)))
                .child(div().font_family(TITLE).text_size(px(22.)).line_height(px(30.)).child(title))
                .child(div().w_full().text_color(dim).child(text))
        };
        match &self.cam().shown.0 {
            _ if self.cfg.source == Source::Camera && self.store.is_some() && !self.cam().ready() => page(
                "video",
                "Add your camera",
                "Camkeep needs your camera's details once. Settings shows where to find them.".into(),
            )
            .child(
                Button::new("open-settings")
                    .primary()
                    .label("Open Settings")
                    .on_click(cx.listener(|a, _, w, cx| a.go(Page::Settings, w, cx))),
            ),
            Video::Live | Video::Connecting => div().text_color(dim).child("Connecting to the camera"),
            Video::Waiting => page(
                "video-off",
                "The camera isn't answering",
                "Camkeep tries again every few seconds. Check that the camera has power and Wi-Fi.".into(),
            ),
            Video::Problem(e) => {
                page("triangle-alert", "No video", format!("Camkeep keeps trying. The last problem was: {e}"))
            }
        }
    }

    // ---------------------------------------------------------- recordings

    fn recordings(&self, l: Look, cx: &mut Context<Self>) -> impl IntoElement {
        let folder = self.storage(self.cam()).join("live");
        let (count, total) = self.rows.iter().fold((0, 0), |(n, sum), r| match r {
            Row::Day { count, size, .. } => (n + count, sum + size),
            Row::File { .. } => (n, sum),
        });
        let summary = match count {
            0 if !self.files.is_empty() => "Nothing matches the filters".to_string(),
            0 => "Nothing saved yet".to_string(),
            1 => format!("1 recording, {}", bytes(total)),
            n => format!("{n} recordings, {}", bytes(total)),
        };
        // Drawn row by row, so thousands of recordings stay quick to scroll.
        let list = uniform_list(
            "files",
            self.rows.len(),
            cx.processor(move |app, range: std::ops::Range<usize>, _, cx| {
                range.filter_map(|i| Some(app.list_row(i, app.rows.get(i)?, l, cx))).collect::<Vec<_>>()
            }),
        );
        div()
            .flex()
            .flex_col()
            .size_full()
            .pt(TITLE_BAR)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_end()
                    .justify_between()
                    .gap_4()
                    .px_8()
                    .pb_2()
                    .child(div().min_w_0().child(large_title("Recordings")).child(div().text_color(l.dim).child(summary)))
                    .child(
                        Button::new("folder")
                            .label(os::SHOW_FILE)
                            .disabled(!folder.is_dir())
                            .on_click(move |_, _, cx| cx.open_with_system(&folder)),
                    ),
            )
            .child(
                filters()
                    .child(
                        div().w(px(190.)).child(
                            DatePicker::new(&self.file_date).placeholder("All days").accessibility_label("Only this day").cleanable(true).small(),
                        ),
                    )
                    .child(segmented(
                        l,
                        "from",
                        [("All", ""), ("Live", "live"), ("SD card", "sdcard")].map(|(t, v)| (t.into(), self.filter.from == v, v)),
                        cx.listener(|a, v: &&'static str, _, cx| a.set_filter(|f| f.from = v, cx)),
                    ))
                    .child(self.time_filter(l, cx))
                    .child(segmented(
                        l,
                        "order",
                        [("Newest first", false), ("Oldest first", true)]
                            .map(|(t, v)| (t.into(), self.filter.oldest_first == v, v)),
                        cx.listener(|a, v: &bool, _, cx| a.set_filter(|f| f.oldest_first = *v, cx)),
                    )),
            )
            .child(if self.rows.is_empty() {
                let (title, help) = if self.files.is_empty() {
                    ("No recordings", "Open Live and press the red button to start one.")
                } else {
                    ("Nothing matches", "Choose other filters to see your recordings.")
                };
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .pb(TITLE_BAR)
                    .child(icon("film", 44., l.dim))
                    .child(div().mt_1().font_family(TITLE).text_size(px(18.)).line_height(px(26.)).child(title))
                    .child(div().text_color(l.dim).child(help))
                    .into_any_element()
            } else {
                scrolling(list, &self.file_scroll).into_any_element()
            })
    }

    fn time_filter(&self, l: Look, cx: &mut Context<Self>) -> Div {
        segmented(
            l,
            "time",
            TIMES.map(|(t, v)| (t.into(), self.filter.time == v, v)),
            cx.listener(|a, v: &(u32, u32), _, cx| a.set_filter(|f| f.time = *v, cx)),
        )
    }

    fn list_row(&self, i: usize, r: &Row, l: Look, cx: &mut Context<Self>) -> AnyElement {
        // Every row has the same height, which the list relies on.
        let line = div().w_full().h(px(56.)).px_8();
        let (f, first, last) = match r {
            Row::Day { day, name, count, size, open } => {
                let (day, open) = (*day, *open);
                let what = if *count == 1 { "1 recording".to_string() } else { format!("{count} recordings") };
                return line
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .id(i)
                            .role(Role::Button)
                            .aria_label(format!("{name}, {what}"))
                            .aria_expanded(open)
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_2p5()
                            .h(px(44.))
                            .px_2()
                            .rounded(px(8.))
                            .hover(|d| d.bg(l.fill))
                            .child(icon(if open { "chevron-down" } else { "chevron-right" }, 15., l.dim))
                            .child(icon(if open { "folder-open" } else { "folder" }, 18., l.accent))
                            .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(name.clone()))
                            .child(small(l, format!("{what}, {}", bytes(*size))).truncate())
                            .on_click(cx.listener(move |a, _, _, cx| {
                                if !a.open_days.remove(&day) {
                                    a.open_days.insert(day);
                                }
                                a.arrange();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("merge", i))
                            .label("Save as One Video…")
                            .small()
                            .disabled(self.merging.is_some())
                            .on_click(cx.listener(move |a, _, w, cx| a.merge_day(day, w, cx))),
                    )
                    .into_any_element();
            }
            Row::File { index, first, last } => match self.files.get(*index) {
                Some(f) => (f, *first, *last),
                None => return line.into_any_element(),
            },
        };
        let file = f.name.rsplit('/').next().unwrap_or(&f.name);
        let now = matches!(&self.cam().shown.1, Recording::On { file: open, .. } if open == file);
        let (play, reveal) = (f.path.clone(), f.path.clone());
        let group = SharedString::from(format!("file-{i}"));
        line.child(
            div()
                .id(i)
                .group(group.clone())
                .role(Role::Button)
                .aria_label(format!("Play {}", time_range(file, f, now)))
                .flex()
                .items_center()
                .gap_3()
                .size_full()
                .px_3()
                .bg(l.card)
                .border_x_1()
                .border_t_1()
                .border_color(l.line)
                .when(first, |d| d.rounded_t(px(10.)))
                .when(last, |d| d.rounded_b(px(10.)).border_b_1())
                .on_click(move |_, _, cx| cx.open_with_system(&play))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(34.))
                        .rounded(px(8.))
                        .bg(l.fill)
                        .child(icon("play", 14., l.accent)),
                )
                .child(
                    div().flex_1().min_w_0().child(div().truncate().child(time_range(file, f, now))).child(if now {
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(px(11.5))
                            .text_color(l.red)
                            .child("Recording now")
                    } else {
                        small(
                            l,
                            format!(
                                "{}, {}, {}{}",
                                day_of(f).format("%-d %b %Y"),
                                length(f),
                                bytes(f.size),
                                if f.name.starts_with("sdcard/") { ", from the SD card" } else { "" }
                            ),
                        )
                    }),
                )
                .child(
                    div()
                        .id(("reveal", i))
                        .role(Role::Button)
                        .aria_label(os::SHOW_FILE)
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(30.))
                        .rounded(px(7.))
                        .hover(|d| d.bg(l.fill))
                        .child(icon("folder", 15., l.dim))
                        .tooltip(|window, cx| Tooltip::new(os::SHOW_FILE).build(window, cx))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation(); // or the row would also play the file
                            cx.reveal_path(&reveal);
                        }),
                ),
        )
        .into_any_element()
    }

    // ------------------------------------------------------------- SD card

    fn place(&self, cam: &Cam) -> sdcard::Place {
        sdcard::Place {
            storage: self.storage(cam),
            channel: self.cfg.channel,
            clock_offset_hours: self.cfg.clock_offset_hours,
        }
    }

    fn open_card(&mut self) {
        // Before the details were read there is no camera. `use_cameras` calls this again.
        if self.cam().ready() && self.cam().card.state().day.is_none() {
            self.cam().card.list(self.day, self.place(self.cam()));
        }
    }

    fn show_day(&mut self, day: NaiveDate, cx: &mut Context<Self>) {
        self.day = day;
        self.picked.clear();
        self.cam().card.list(day, self.place(self.cam()));
        cx.notify();
    }

    fn remove_camera(&mut self, key: String, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Remove \u{201c}{name}\u{201d}?"),
            Some("Camkeep stops recording it and forgets how to reach it. Its recordings stay on this computer."),
            &["Remove", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update(cx, |app, cx| {
                    if let Some(store) = app.store.clone() {
                        app.use_cameras(store.remove(&key), false, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// Takes the camera's details from the clipboard, so they never show on screen.
    fn add_camera(&mut self, cx: &mut Context<Self>) {
        let text = cx.read_from_clipboard().and_then(|c| c.text()).unwrap_or_default();
        let Some(store) = self.store.clone() else { return };
        match store.add(&text) {
            Ok(list) => {
                // The secret is saved now, so don't leave it lying around.
                cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
                self.setup_problem = None;
                self.adding = false;
                self.use_cameras(Ok(list), false, cx);
            }
            Err(e) => self.setup_problem = Some(format!("{e:#}")),
        }
        cx.notify();
    }

    fn sd_card(&self, l: Look, cx: &mut Context<Self>) -> Div {
        let page = div().flex().flex_col().size_full().pt(TITLE_BAR);
        match self.store {
            None => page.px_8().child(large_title("SD Card")),
            Some(_) if !self.cam().ready() => page.px_8().child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_4()
                    .child(large_title("SD Card"))
                    .child(div().text_color(l.dim).child("Add your camera first, then its recordings appear here."))
                    .child(
                        Button::new("open-settings")
                            .primary()
                            .label("Open Settings")
                            .on_click(cx.listener(|a, _, w, cx| a.go(Page::Settings, w, cx))),
                    ),
            ),
            Some(_) => self.card_list(page, l, cx),
        }
    }

    /// Automatic downloads: the switch, when, and how the last run went.
    fn auto_box(&self, l: Look, cx: &mut Context<Self>) -> Div {
        let (book, busy) = (self.cam().auto.book(), self.cam().card.state().auto);
        let plan = book.plan.clone();
        let problem = book.last.as_ref().filter(|_| !busy).and_then(|r| r.problem.clone());
        let last = book.last.as_ref().map(|r| {
            let saved = match r.saved {
                0 => "nothing new".to_string(),
                1 => "1 new recording".to_string(),
                n => format!("{n} new recordings"),
            };
            format!("Last check {}, {saved}. ", r.at.format("%-d %b, %-I:%M %p"))
        });
        let text = match (busy, book.next()) {
            (true, _) => "Downloading now".to_string(),
            (_, Some(next)) if next > Local::now() => {
                format!("{}Next check {}.", last.unwrap_or_default(), next.format("%-d %b, %-I:%M %p"))
            }
            (_, Some(_)) => "Starts when the SD card page has been left alone for 5 minutes".to_string(),
            _ => format!("{}Off", last.unwrap_or_default()),
        };
        // Changes one part of the plan and saves it.
        fn change(a: &mut Camkeep, f: impl FnOnce(&mut Plan), cx: &mut Context<Camkeep>) {
            let mut plan = a.cam().auto.book().plan;
            f(&mut plan);
            if let Err(e) = a.cam().auto.set(plan) {
                eprintln!("automatic download: {e:#}");
            }
            cx.notify();
        }
        card(l)
            .flex_none()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .px_4()
                    .pt_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().font_weight(FontWeight::MEDIUM).child("Automatic download"))
                            .child(small(l, text)),
                    )
                    .child(Button::new("auto-now").label("Run Now").disabled(busy).on_click(cx.listener(|a, _, _, cx| {
                        let place = a.place(a.cam());
                        if let Err(e) = a.cam().auto.run_now(&a.cam().card, place) {
                            eprintln!("automatic download: {e:#}");
                        }
                        cx.notify();
                    })))
                    .child(
                        Switch::new("auto-on")
                            .accessibility_label("Automatic download")
                            .checked(plan.on)
                            .color(l.green)
                            .on_click(cx.listener(|a, on: &bool, _, cx| change(a, |p| p.on = *on, cx))),
                    ),
            )
            .when_some(problem, |d, e| d.child(div().px_4().pt_1().text_color(l.red).child(e)))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .px_4()
                    .py_3()
                    .child(segmented(
                        l,
                        "every",
                        [("Hourly", 1), ("Every 6 hours", 6), ("Daily", 24)].map(|(t, v)| (t.into(), plan.every_hours == v, v)),
                        cx.listener(|a, v: &u32, _, cx| change(a, |p| p.every_hours = *v, cx)),
                    ))
                    .child(segmented(
                        l,
                        "days",
                        [("Today", 1), ("2 days", 2), ("7 days", 7), ("31 days", 31)].map(|(t, v)| (t.into(), plan.days == v, v)),
                        cx.listener(|a, v: &u32, _, cx| change(a, |p| p.days = *v, cx)),
                    ))
                    .child(segmented(
                        l,
                        "hours",
                        HOURS.map(|(t, v)| (t.into(), (plan.from, plan.to) == v, v)),
                        cx.listener(|a, v: &(u32, u32), _, cx| change(a, |p| (p.from, p.to) = *v, cx)),
                    )),
            )
    }

    fn card_setup(&self, l: Look, cx: &mut Context<Self>) -> Div {
        let step = |n: usize, text: &'static str| {
            div()
                .flex()
                .gap_3()
                .px_4()
                .py_2p5()
                .when(n > 1, |d| d.border_t_1().border_color(l.line))
                .child(div().flex_none().w(px(14.)).text_color(l.dim).child(n.to_string()))
                .child(div().flex_1().min_w_0().child(text))
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().px_1().text_color(l.dim).child(
                "Live video, recording and the SD card all use this connection. It goes through CP Plus's servers, like \
                 their own website, and needs your cameras' details from there once. All cameras of your account are added.",
            ))
            .child(
                card(l)
                    .child(step(1, "In Chrome or Edge, sign in at web.ezyliv.com."))
                    .child(step(2, "Press F12 (⌥⌘I on a Mac), choose the Network tab, then reload the page."))
                    .child(step(3, "Type getDeviceList in the Filter box."))
                    .child(step(4, "Right-click the result, then choose Copy > Copy response."))
                    .child(step(5, "Come back here and press the button.")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        Button::new("add-camera")
                            .primary()
                            .label("Add Cameras from Clipboard")
                            .on_click(cx.listener(|a, _, _, cx| a.add_camera(cx))),
                    )
                    .when(self.cam().ready(), |d| {
                        d.child(Button::new("cancel-adding").label("Cancel").on_click(cx.listener(|a, _, _, cx| {
                            a.adding = false;
                            cx.notify();
                        })))
                    })
                    .when_some(self.setup_problem.clone(), |d, e| {
                        d.child(div().flex_1().min_w_0().text_color(l.red).child(e))
                    }),
            )
            .child(small(
                l,
                "The copied text opens your cameras, so don't share it. Camkeep keeps it in a private file on this computer and empties the clipboard.",
            ))
    }

    fn card_list(&self, page: Div, l: Look, cx: &mut Context<Self>) -> Div {
        let s = self.cam().card.state();
        let today = Local::now().date_naive();
        let (work, total) = (s.work, s.items.len());
        let shown: Vec<usize> = (0..total).filter(|i| self.filter.item(&s.items[*i])).collect();
        let count = shown.len();
        let idle = work == Work::Idle;
        let left = shown.iter().filter(|i| !matches!(s.items[**i].status, Status::Saved(_))).count();
        let several = s.several;
        let summary = match (work, s.day) {
            (Work::Listing, _) => "Reading the card".to_string(),
            (Work::Downloading, _) => {
                let waiting = s.items.iter().filter(|i| matches!(i.status, Status::Waiting | Status::Loading { .. }));
                format!("Downloading, {} to go", waiting.count())
            }
            (Work::Idle, None) => String::new(),
            (Work::Idle, Some(_)) if count < total => format!("{count} of {total} recordings"),
            (Work::Idle, Some(_)) => match total {
                0 => "Nothing on the card for this day".to_string(),
                1 => "1 recording".to_string(),
                n => format!("{n} recordings, {} saved on this computer", n - left),
            },
        };
        let problem = s.problem.clone();
        drop(s);

        let step = |id: &'static str, symbol: &'static str, label: &'static str, day: Option<NaiveDate>| {
            let day = day.filter(|_| idle);
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .flex()
                .items_center()
                .justify_center()
                .size(px(28.))
                .rounded(px(7.))
                .child(icon(symbol, 16., if day.is_some() { l.accent } else { l.dim }))
                .when_some(day, |d, day| {
                    d.hover(|d| d.bg(l.fill)).on_click(cx.listener(move |a, _, _, cx| a.show_day(day, cx)))
                })
        };
        let days = div()
            .flex()
            .items_center()
            .gap_1()
            .child(step("day-before", "chevron-left", "Day before", self.day.checked_sub_days(Days::new(1))))
            .child(
                div()
                    .w(px(180.))
                    .child(DatePicker::new(&self.card_date).accessibility_label("Day on the SD card").disabled(!idle).small()),
            )
            .child(step(
                "day-after",
                "chevron-right",
                "Day after",
                self.day.checked_add_days(Days::new(1)).filter(|d| *d <= today),
            ));
        let action = if work == Work::Downloading || (!idle && several.is_some()) {
            Button::new("cancel").label("Stop").on_click(cx.listener(|a, _, _, _| a.cam().card.cancel()))
        } else {
            let label = match self.picked.len() {
                0 if count < total => "Download These".to_string(),
                0 => "Download All".to_string(),
                n => format!("Download {n}"),
            };
            Button::new("download").primary().label(label).disabled(!idle || left == 0).on_click(cx.listener(
                |a, _, _, cx| {
                    let picked = std::mem::take(&mut a.picked);
                    let wanted = (a.cam().card.state().items.iter())
                        .filter(|i| !matches!(i.status, Status::Saved(_)) && a.filter.item(i))
                        .map(|i| i.clip.start)
                        .filter(|start| picked.is_empty() || picked.contains(start))
                        .collect();
                    a.cam().card.download(wanted, a.place(a.cam()));
                    cx.notify();
                },
            ))
        };
        let open: Vec<i64> = {
            let s = self.cam().card.state();
            let items = shown.iter().filter_map(|i| s.items.get(*i));
            items.filter(|i| !matches!(i.status, Status::Saved(_))).map(|i| i.clip.start).collect()
        };
        let all = !open.is_empty() && open.iter().all(|s| self.picked.contains(s));
        let select = Button::new("select-all")
            .label(if all { "Select None" } else { "Select All" })
            .disabled(!idle || open.is_empty())
            .on_click(cx.listener(move |a, _, _, cx| {
                a.picked = if all { BTreeSet::new() } else { open.iter().copied().collect() };
                cx.notify();
            }));
        let one = Button::new("card-merge")
            .label("Day as One Video…")
            .disabled(!idle || total == 0 || self.merging.is_some() || self.then_merge.is_some())
            .tooltip("Downloads what is missing of this day and puts it together")
            .on_click(cx.listener(|a, _, _, cx| a.merge_card_day(cx)));
        let many = Button::new("several")
            .label("Several Days…")
            .disabled(!idle)
            .tooltip("Choose several days and download them in one go")
            .on_click(cx.listener(|a, _, _, cx| {
                a.several = if a.several.is_some() { None } else { Some(BTreeSet::new()) };
                cx.notify();
            }));
        let list = uniform_list(
            "card",
            count,
            cx.processor(move |app, range: std::ops::Range<usize>, _, cx| {
                let s = app.cam().card.state();
                let some = shown.get(range.clone()).unwrap_or_default();
                let items: Vec<_> = some.iter().filter_map(|i| s.items.get(*i).cloned()).collect();
                drop(s);
                range.zip(items).map(|(i, item)| app.card_row(i, count, item, l, cx)).collect::<Vec<_>>()
            }),
        );
        page.child(
            div()
                .flex()
                .flex_none()
                .items_end()
                .justify_between()
                .gap_4()
                .px_8()
                .pb_4()
                .child(div().min_w_0().child(large_title("SD Card")).child(div().text_color(l.dim).child(summary)))
                .child(days),
        )
        .child(div().flex_none().px_8().pb_4().child(self.auto_box(l, cx)))
        .child(div().flex().flex_none().flex_wrap().gap_2().px_8().pb_3().child(select).child(action).child(one).child(many))
        .when_some(self.several.clone(), |d, days| d.child(self.days_box(l, days, several, idle, cx)))
        .child(
            filters()
                .child(segmented(
                    l,
                    "status",
                    [("All", None), ("Not saved", Some(false)), ("Saved", Some(true))]
                        .map(|(t, v)| (t.into(), self.filter.saved == v, v)),
                    cx.listener(|a, v: &Option<bool>, _, cx| a.set_filter(|f| f.saved = *v, cx)),
                ))
                .child(self.time_filter(l, cx))
                .child(segmented(
                    l,
                    "length",
                    [("Any length", 0), ("1 min or more", 60), ("5 min or more", 300)]
                        .map(|(t, v)| (t.into(), self.filter.length == v, v)),
                    cx.listener(|a, v: &i64, _, cx| a.set_filter(|f| f.length = *v, cx)),
                ))
                .child(segmented(
                    l,
                    "reason",
                    [("Everything", false), ("Motion only", true)].map(|(t, v)| (t.into(), self.filter.motion == v, v)),
                    cx.listener(|a, v: &bool, _, cx| a.set_filter(|f| f.motion = *v, cx)),
                )),
        )
        .when_some(problem, |d, e| {
            d.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_3()
                    .mx_8()
                    .mb_4()
                    .px_4()
                    .py_2p5()
                    .rounded(px(10.))
                    .bg(l.fill)
                    .child(icon("triangle-alert", 16., l.orange))
                    .child(div().flex_1().min_w_0().child(e))
                    .child(Button::new("again").label("Try Again").disabled(!idle).on_click(cx.listener(
                        |a, _, _, cx| {
                            let day = a.day;
                            a.show_day(day, cx);
                        },
                    )))
                    .child(Button::new("setup").label("Set Up Again").disabled(!idle).on_click(cx.listener(
                        |a, _, w, cx| {
                            a.adding = true;
                            a.go(Page::Settings, w, cx);
                        },
                    ))),
            )
        })
        .child(scrolling(list, &self.card_scroll))
    }

    /// Chooses several days of the SD card and downloads them.
    fn days_box(&self, l: Look, days: BTreeSet<NaiveDate>, went: Option<sdcard::Several>, idle: bool, cx: &mut Context<Self>) -> Div {
        let recordings = |n: usize| if n == 1 { "1 recording".to_string() } else { format!("{n} recordings") };
        let text = match went {
            Some(s) if !idle => format!("Day {} of {}, {} saved so far", s.at.max(1), s.days, recordings(s.saved)),
            Some(s) => format!("{} saved", recordings(s.saved)),
            None if days.is_empty() => "Click the first and the last day in the calendar. You can add more days after that".into(),
            None => "Click a day to leave it out. The filters below apply to every day".into(),
        };
        let label = match days.len() {
            1 => "Download 1 Day".to_string(),
            n => format!("Download {n} Days"),
        };
        let chips = days.iter().map(|&day| {
            Button::new(("chosen-day", day.num_days_from_ce() as usize))
                .label(format!("{}  ×", day.format("%-d %b")))
                .accessibility_label(format!("Leave out {}", day.format("%-d %B")))
                .small()
                .disabled(!idle)
                .on_click(cx.listener(move |a, _, _, cx| {
                    if let Some(days) = &mut a.several {
                        days.remove(&day);
                    }
                    cx.notify();
                }))
        });
        let chips: Vec<_> = chips.collect();
        div().flex_none().px_8().pb_3().child(
            card(l)
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(div().w(px(250.)).child(
                            DatePicker::new(&self.range_date).placeholder("Add days").accessibility_label("Days to download").disabled(!idle).small(),
                        ))
                        .child(div().flex_1().min_w_0().child(small(l, text)))
                        .when(!days.is_empty(), |d| {
                            d.child(Button::new("no-days").label("Clear").disabled(!idle).on_click(cx.listener(|a, _, w, cx| {
                                a.several = Some(BTreeSet::new());
                                a.range_date.update(cx, |s, cx| s.set_date(gpui_component::calendar::Date::Range(None, None), w, cx));
                                cx.notify();
                            })))
                        })
                        .child(Button::new("get-days").primary().label(label).disabled(!idle || days.is_empty()).on_click(cx.listener(
                            |a, _, _, cx| {
                                let filter = Filter { saved: None, ..a.filter };
                                let days = a.several.iter().flatten().copied().collect();
                                a.picked.clear();
                                a.cam().card.days(days, move |i| filter.item(i), a.place(a.cam()));
                                cx.notify();
                            },
                        ))),
                )
                .when(!chips.is_empty(), |d| {
                    d.child(div().id("chosen-days").flex().flex_wrap().gap_2().max_h(px(96.)).overflow_y_scroll().children(chips))
                }),
        )
    }

    fn card_row(&self, i: usize, count: usize, item: sdcard::Item, l: Look, cx: &mut Context<Self>) -> AnyElement {
        let start = item.clip.start;
        let picked = self.picked.contains(&start);
        let times = format!("{} to {}", item.start.format("%-I:%M:%S %p"), item.end.format("%-I:%M:%S %p"));
        let saved = match &item.status {
            Status::Saved(path) => Some(path.clone()),
            _ => None,
        };
        let (color, note) = match &item.status {
            Status::OnCard => (l.dim, String::new()),
            Status::Waiting => (l.dim, "Waiting".into()),
            Status::Loading { done, speed } if *speed > 0. => {
                (l.accent, format!("{:.0}%, {speed:.1}× real time", done * 100.))
            }
            Status::Loading { .. } => (l.accent, "Starting".into()),
            Status::Saved(_) => (l.green, "Saved".into()),
            Status::Failed(e) => (l.red, e.clone()),
        };
        let symbol = match (&saved, picked) {
            (Some(_), _) => "play",
            (None, true) => "check",
            (None, false) => "film",
        };
        let label = if saved.is_some() { format!("Play {times}") } else { format!("Choose {times}") };
        div()
            .w_full()
            .h(px(74.))
            .px_8()
            .child(
                div()
                    .id(i)
                    .role(Role::Button)
                    .aria_label(label)
                    .aria_selected(picked)
                    .flex()
                    .items_center()
                    .gap_3()
                    .size_full()
                    .px_3()
                    .bg(l.card)
                    .border_x_1()
                    .border_t_1()
                    .border_color(l.line)
                    .when(i == 0, |d| d.rounded_t(px(10.)))
                    .when(i + 1 == count, |d| d.rounded_b(px(10.)).border_b_1())
                    .on_click(cx.listener(move |a, _, _, cx| {
                        if let Some(path) = &saved {
                            cx.open_with_system(path);
                        } else if !a.picked.remove(&start) {
                            a.picked.insert(start);
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(34.))
                            .rounded(px(8.))
                            .bg(l.fill)
                            .child(icon(symbol, 14., if symbol == "film" { l.dim } else { l.accent })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().child(times))
                            .child(small(l, format!("{}, {}", item.start.format("%-d %b %Y"), duration(item.clip.seconds()))))
                            .child(small(l, reason(item.clip.kind))),
                    )
                    .child(div().max_w(px(320.)).truncate().text_size(px(12.)).font_family(MONO).text_color(color).child(note)),
            )
            .into_any_element()
    }

    // ------------------------------------------------------------ settings

    fn settings(&self, l: Look, cx: &mut Context<Self>) -> impl IntoElement {
        let group = |title: &'static str| {
            div().flex().flex_col().gap_2().w_full().child(div().px_1().font_family(TITLE).text_size(px(18.)).line_height(px(26.)).child(title))
        };
        let direct = self.draft.source == Source::Camera;
        let sources = segmented(
            l,
            "source",
            [("CP Plus camera", Source::Camera), ("Other address", Source::Url)]
                .map(|(t, v)| (t.into(), self.draft.source == v, v)),
            cx.listener(|a, s: &Source, _, cx| {
                a.draft.source = *s;
                cx.notify();
            }),
        );
        let quality = segmented(
            l,
            "quality",
            [("Standard", false), ("Best", true)].map(|(t, v)| (t.into(), self.draft.best_picture == v, v)),
            cx.listener(|a, v: &bool, _, cx| {
                a.draft.best_picture = *v;
                cx.notify();
            }),
        );
        let camera = if self.store.is_none() {
            div()
        } else if self.adding || !self.cam().ready() {
            self.card_setup(l, cx)
        } else {
            card(l)
                .children(self.cams.iter().enumerate().map(|(i, c)| {
                    let (key, name) = (c.key.clone(), c.name.clone());
                    row(l, i == 0, "", "")
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                // Makes up for the empty label.
                                .ml(px(-16.))
                                .child(div().truncate().child(c.name.clone()))
                                .child(small(l, format!("Saves to {}", self.storage(c).display())).truncate()),
                        )
                        .child(
                            Button::new(SharedString::from(format!("remove-{}", c.key)))
                                .label("Remove")
                                .on_click(cx.listener(move |a, _, w, cx| a.remove_camera(key.clone(), &name, w, cx))),
                        )
                }))
                .child(row(l, false, "Add cameras", "Or give the ones above new details").child(
                    Button::new("add").label("Add…").on_click(cx.listener(|a, _, _, cx| {
                        (a.adding, a.setup_problem) = (true, None);
                        cx.notify();
                    })),
                ))
        };
        let lengths = segmented(
            l,
            "segments",
            SEGMENTS.map(|m| (SharedString::from(m.to_string()), self.draft.segment_minutes == m, m)),
            cx.listener(|a, m: &u32, _, cx| {
                a.draft.segment_minutes = *m;
                cx.notify();
            }),
        );
        let video = card(l)
            .child(row(l, true, "Source", "").child(sources))
            .when(direct, |d| d.child(row(l, false, "Picture", "Best takes several times the space and internet data").child(quality)))
            .when(!direct, |d| {
                d.child(
                    row(l, false, "Address", "RTSP, RTMP or HTTP. Kept in a private file because it can hold a password")
                        .child(div().w(px(250.)).child(Input::new(&self.url_input).aria_label("Camera address"))),
                )
            });
        let recording = card(l)
            .child(
                row(l, true, "Save to", "Live recordings and SD card downloads").child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .justify_end()
                        .gap_3()
                        .child(
                            div().min_w_0().truncate().text_color(l.dim).child(self.draft.storage.display().to_string()),
                        )
                        .child(
                            Button::new("choose")
                                .label("Choose…")
                                .on_click(cx.listener(|a, _, _, cx| a.choose_folder(cx))),
                        ),
                ),
            )
            .child(row(l, false, "New file every", "In minutes").child(lengths))
            .child(
                row(l, false, "Record when Camkeep opens", "").child(
                    Switch::new("autostart")
                        .accessibility_label("Record when Camkeep opens")
                        .checked(self.draft.record_on_launch)
                        .color(l.green)
                        .on_click(cx.listener(|a, on: &bool, _, cx| {
                            a.draft.record_on_launch = *on;
                            cx.notify();
                        })),
                ),
            );
        let unsaved = self.unsaved(cx);
        let note = match &self.message {
            Some(Err(e)) => div().text_color(l.red).child(e.clone()),
            Some(Ok(t)) if !unsaved => div().text_color(l.dim).child(*t),
            _ => div(),
        };
        div()
            .id("settings")
            .size_full()
            .overflow_y_scroll()
            .pt(TITLE_BAR)
            .px_8()
            .pb_8()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .w_full()
                    .max_w(px(640.))
                    .child(large_title("Settings"))
                    .child(group("Cameras").child(camera))
                    .child(group("Video").child(video))
                    .child(group("Recording").child(recording))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .min_h(px(32.))
                            .child(note.flex_1().min_w_0().px_1())
                            .when(unsaved, |d| {
                                d.child(
                                    Button::new("revert")
                                        .label("Revert")
                                        .on_click(cx.listener(|a, _, w, cx| a.revert(w, cx))),
                                )
                                .child(
                                    Button::new("save")
                                        .primary()
                                        .label("Save")
                                        .on_click(cx.listener(|a, _, w, cx| a.save_settings(w, cx))),
                                )
                            }),
                    ),
            )
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let answer = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = answer.await else { return };
            let Some(path): Option<PathBuf> = paths.into_iter().next() else { return };
            let _ = this.update(cx, |app, cx| {
                app.draft.storage = path;
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for Camkeep {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let l = look(cx);
        // A download of several days moves from one to the next.
        let working = {
            let s = self.cam().card.state();
            s.day.filter(|_| s.several.is_some() && s.work != Work::Idle)
        };
        self.day = working.unwrap_or(self.day);
        // The day also changes with the arrows.
        let day = to_calendar(self.day);
        if self.card_date.read(cx).date_time().start().map(|d| d.date()) != Some(day) {
            self.card_date.update(cx, |s, cx| s.set_date(day, window, cx));
        }
        let page = match self.page {
            Page::Live => self.live(cx).into_any_element(),
            Page::Recordings => self.recordings(l, cx).into_any_element(),
            Page::Card => self.sd_card(l, cx).into_any_element(),
            Page::Settings => self.settings(l, cx).into_any_element(),
        };
        div()
            .track_focus(&self.focus)
            .on_action(cx.listener(|a, _: &ShowLive, w, cx| a.go(Page::Live, w, cx)))
            .on_action(cx.listener(|a, _: &ShowRecordings, w, cx| a.go(Page::Recordings, w, cx)))
            .on_action(cx.listener(|a, _: &ShowCard, w, cx| a.go(Page::Card, w, cx)))
            .on_action(cx.listener(|a, _: &ShowSettings, w, cx| a.go(Page::Settings, w, cx)))
            .on_action(cx.listener(|a, _: &ToggleRecording, _, _| a.toggle_recording()))
            .on_action(|_: &ToggleFullScreen, w, _| w.toggle_fullscreen())
            .on_action(cx.listener(|a, _: &CloseWindow, w, cx| {
                if a.close(w, cx) {
                    w.remove_window();
                }
            }))
            .on_action(cx.listener(|a, _: &Quit, w, cx| {
                if a.may_quit(w, cx) {
                    cx.quit();
                }
            }))
            .flex()
            .size_full()
            .font_family(TEXT)
            .text_size(px(13.))
            .line_height(px(18.))
            .text_color(l.text)
            .child(self.sidebar(l, cx))
            .child(div().flex_1().min_w_0().h_full().bg(l.page).child(page))
    }
}

/// An icon button for the controls on top of the video.
fn round_button(id: &'static str, symbol: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(36.))
        .rounded_full()
        .hover(|d| d.bg(rgba(0xffffff26)))
        .child(icon(symbol, 17., rgb(ON_VIDEO)))
        .tooltip(move |window, cx| Tooltip::new(label).build(window, cx))
}

/// The line of filters under a page's title.
/// A small box at the bottom of the sidebar.
fn note(l: Look) -> Div {
    div().flex().items_center().gap_2().mb_1().px_2p5().py_2().rounded(px(7.)).bg(l.fill).text_size(px(12.))
}

/// How the camera marks recordings that it made because something moved.
const MOTION: u32 = 2;

/// Why the camera made a recording. A guess: only 2 is documented, and for another camera.
fn reason(kind: u32) -> &'static str {
    match kind {
        1 => "Continuous recording",
        MOTION => "Motion detected",
        _ => "Reason unknown",
    }
}

/// A long list with a bar at the side that can be dragged.
fn scrolling(list: UniformList, handle: &UniformListScrollHandle) -> Div {
    div()
        .relative()
        .w_full()
        .flex_1()
        .min_h_0()
        .child(list.track_scroll(handle).size_full().pb_6())
        .vertical_scrollbar(handle)
}

fn filters() -> Div {
    div().flex().flex_none().flex_wrap().gap_2().px_8().pb_4()
}

/// A row of choices where one is raised, like the ones in macOS.
fn segmented<T: Copy + 'static, const N: usize>(
    l: Look,
    id: &'static str,
    choices: [(SharedString, bool, T); N],
    pick: impl Fn(&T, &mut Window, &mut App) + 'static,
) -> Div {
    let pick = std::rc::Rc::new(pick);
    div().flex().flex_none().p(px(2.)).rounded(px(8.)).bg(l.fill).children(choices.map(|(label, on, value)| {
        let pick = pick.clone();
        div()
            .id(SharedString::from(format!("{id}-{label}")))
            .role(Role::RadioButton)
            .aria_label(label.clone())
            .aria_selected(on)
            .flex()
            .items_center()
            .justify_center()
            .h(px(24.))
            .min_w(px(40.))
            .px_3()
            .rounded(px(6.))
            .when(on, |d| d.bg(l.knob).shadow_sm().font_weight(FontWeight::MEDIUM))
            .child(label)
            .on_click(move |_, window, cx| pick(&value, window, cx))
    }))
}

fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn bytes(n: u64) -> String {
    match n {
        0..1_000_000 => format!("{} KB", n / 1000),
        1_000_000..1_000_000_000 => format!("{} MB", n / 1_000_000),
        _ => format!("{:.1} GB", n as f64 / 1e9),
    }
}

/// One line of the Recordings page.
enum Row {
    Day { day: NaiveDate, name: SharedString, count: usize, size: u64, open: bool },
    File { index: usize, first: bool, last: bool },
}

/// Puts each day's files in a folder. `shown` says which files, in the order to show them.
fn group_by_day(files: &[Saved], shown: &[usize], open: impl Fn(NaiveDate) -> bool, today: NaiveDate) -> Vec<Row> {
    let mut rows = Vec::new();
    for day in shown.chunk_by(|a, b| day_of(&files[*a]) == day_of(&files[*b])) {
        let date = day_of(&files[day[0]]);
        let open = open(date);
        let size = day.iter().map(|i| files[*i].size).sum();
        rows.push(Row::Day { day: date, name: day_name(date, today).into(), count: day.len(), size, open });
        if open {
            let last = day.len() - 1;
            rows.extend(day.iter().enumerate().map(|(n, &index)| Row::File { index, first: n == 0, last: n == last }));
        }
    }
    rows
}

/// The day a recording was made, whenever it was downloaded.
fn day_of(f: &Saved) -> NaiveDate {
    started(f).map_or_else(|| DateTime::<Local>::from(f.modified).date_naive(), |t| t.date())
}

fn to_calendar(d: NaiveDate) -> jiff::civil::Date {
    jiff::civil::date(d.year() as i16, d.month() as i8, d.day() as i8)
}

/// Both ends count, but not days that haven't come yet.
fn days_between(from: NaiveDate, to: NaiveDate, today: NaiveDate) -> Vec<NaiveDate> {
    from.iter_days().take_while(|d| *d <= to.min(today)).collect()
}

fn from_calendar(d: jiff::civil::Date) -> NaiveDate {
    NaiveDate::from_ymd_opt(d.year().into(), d.month() as u32, d.day() as u32).unwrap_or_default()
}

fn day_name(day: NaiveDate, today: NaiveDate) -> String {
    match (today - day).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => day.format("%A, %-d %B %Y").to_string(),
    }
}

/// Recordings are named after the moment they start.
fn started(f: &Saved) -> Option<NaiveDateTime> {
    let file = f.name.rsplit('/').next()?;
    NaiveDateTime::parse_from_str(file.rsplit_once('.')?.0, "%Y-%m-%d_%H-%M-%S").ok()
}

/// A recording is last written to when it ends.
fn ended(f: &Saved) -> NaiveDateTime {
    DateTime::<Local>::from(f.modified).naive_local()
}

fn time_range(file: &str, f: &Saved, still_going: bool) -> String {
    let Some(start) = started(f) else { return file.to_string() };
    let start = start.format("%-I:%M %p").to_string();
    if still_going {
        return format!("Since {start}");
    }
    format!("{start} to {}", ended(f).format("%-I:%M %p"))
}

fn length(f: &Saved) -> String {
    duration(started(f).map_or(0, |s| (ended(f) - s).num_seconds()).max(0))
}

fn duration(seconds: i64) -> String {
    if seconds < 60 { format!("{seconds} sec") } else { format!("{} min", (seconds + 30) / 60) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(name: &str) -> Saved {
        let start = NaiveDateTime::parse_from_str(name, "%Y-%m-%d_%H-%M-%S").unwrap();
        let end = start.and_local_timezone(Local).unwrap() + chrono::Duration::minutes(10);
        Saved { path: PathBuf::new(), name: format!("live/{name}.mp4"), size: 1, modified: end.into() }
    }

    #[test]
    fn shortcuts_can_be_understood() {
        assert_eq!(shortcuts().len(), 9); // a wrong one panics
    }

    #[test]
    fn labels() {
        let f = saved("2026-12-26_17-04-09");
        assert_eq!(time_range("", &f, false), "5:04 PM to 5:14 PM");
        assert_eq!(time_range("", &f, true), "Since 5:04 PM");
        assert_eq!(length(&f), "10 min");
        assert_eq!(clock(Duration::from_secs(3725)), "1:02:05");
        assert_eq!(bytes(45_600_000), "45 MB");
    }

    #[test]
    fn filters() {
        let f = saved("2026-12-26_17-04-09");
        assert!(Filter::default().file(&f));
        assert!(Filter { from: "live", time: (12, 18), ..Default::default() }.file(&f));
        assert!(!Filter { from: "sdcard", ..Default::default() }.file(&f));
        assert!(!Filter { time: (18, 24), ..Default::default() }.file(&f));
        let start = started(&f).unwrap();
        assert!(Filter { day: Some(start.date()), ..Default::default() }.file(&f));
        assert!(!Filter { day: start.date().pred_opt(), ..Default::default() }.file(&f));
        assert_eq!(from_calendar(to_calendar(start.date())), start.date());
        let clip = crate::kp2p::Clip { start: 0, end: 90, kind: 0 };
        let mut item = sdcard::Item { clip, start, end: start, status: Status::OnCard };
        assert!(Filter { saved: Some(false), length: 60, ..Default::default() }.item(&item));
        assert!(!Filter { saved: Some(true), ..Default::default() }.item(&item));
        assert!(!Filter { length: 300, ..Default::default() }.item(&item));
        let first = start.date();
        assert_eq!(days_between(first, first + Days::new(5), first + Days::new(2)).len(), 3, "not the future");
        assert_eq!(days_between(first, first, first), [first]);
        let only = Filter { motion: true, ..Default::default() };
        assert!(!only.item(&item));
        item.clip.kind = MOTION;
        assert!(only.item(&item));
    }

    #[test]
    fn days_are_grouped_newest_first() {
        let files = ["2026-12-26_09-00-00", "2026-12-26_08-00-00", "2026-12-25_23-00-00", "2026-12-20_10-00-00"].map(saved);
        let today = NaiveDate::from_ymd_opt(2026, 12, 26).unwrap();
        let files_day = today - Days::new(6);
        let text: Vec<String> = group_by_day(&files, &[0, 1, 2, 3], |d| d != files_day, today)
            .iter()
            .map(|r| match r {
                Row::Day { name, count, size, .. } => format!("{name} {count} {size}"),
                Row::File { index, first, last } => format!("{index} {first} {last}"),
            })
            .collect();
        assert_eq!(
            text,
            [
                "Today 2 2", "0 true false", "1 false true", "Yesterday 1 1", "2 true true",
                "Sunday, 20 December 2026 1 1"
            ]
        );
    }
}
