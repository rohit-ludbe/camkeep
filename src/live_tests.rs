//! Tests with the real ffmpeg, where ffmpeg plays the camera.
//! Run them with: cargo test -- --include-ignored

use crate::config::{Config, Source};
use crate::engine::{Engine, Recording, State, Video};
use crate::media::{tool, Decoder, Input, Recorder};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

/// Stops the program when the test ends, also when it fails.
struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn folder(name: &str) -> PathBuf {
    static HOME: Once = Once::new();
    let root = std::env::temp_dir().join(format!("camkeep-live-{}", std::process::id()));
    HOME.call_once(|| std::env::set_var("CAMKEEP_HOME", root.join("home")));
    root.join(name)
}

fn camera_args(to: &str, codec: &str) -> Vec<String> {
    let mut a = "-v error -re -f lavfi -i testsrc2=size=1280x720:rate=15 -f lavfi -i sine -preset ultrafast -g 15 -pix_fmt yuv420p -c:a aac -c:v"
        .split(' ')
        .map(String::from)
        .collect::<Vec<_>>();
    a.extend([codec, "-f", "flv", to].map(String::from));
    a
}

fn camera(to: &str, codec: &str) -> Running {
    let mut c = Command::new(tool("ffmpeg").unwrap());
    c.args(camera_args(to, codec)).stdin(Stdio::null()).stderr(Stdio::null());
    Running(c.spawn().unwrap())
}

fn probe(what: &str, from: &str) -> Output {
    Command::new(tool("ffprobe").unwrap())
        .args(["-v", "error", "-show_entries", what, "-of", "csv=p=0", from])
        .output()
        .unwrap()
}

fn wait(what: &str, seconds: u64, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(seconds);
    while !ok() {
        assert!(Instant::now() < until, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Also the ones in day folders.
fn files(dir: &Path) -> Vec<PathBuf> {
    let list = |d: &Path| std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    let mut v: Vec<_> = list(dir).into_iter().flat_map(|p| if p.is_dir() { list(&p) } else { vec![p] }).collect();
    v.sort();
    v
}

/// The window's engine, on a camera that hangs up once.
#[test]
#[ignore = "needs ffmpeg"]
fn window_shows_and_records_the_camera_connection() {
    use crate::kp2p::tests::{connect_to, relay, Card as Fake};
    let (video, audio) = one_second();
    let fake = Fake { clips: vec![], video, audio, password: "secret".into(), played: vec![0].into(), ..Default::default() };
    let way = relay(Arc::new(fake));
    let storage = folder("window");
    let cfg = Config { storage: storage.clone(), ..Config::default() };
    let mut engine = Engine::start(cfg, Arc::new(move || connect_to(&way, "secret")), || {});
    let recording = |s: &State| matches!(&s.recording, Recording::On { bytes, .. } if *bytes > 0);
    wait("a picture", 20, || engine.state().video == Video::Live);
    assert_eq!(engine.state().size, (1280, 720));
    assert_eq!(engine.state().recording, Recording::Off);
    engine.record(true);
    wait("recording", 20, || recording(&engine.state()));
    let dir = storage.join("live");
    wait("recording after the camera hung up", 40, || files(&dir).len() > 1 && recording(&engine.state()));
    engine.stop();
    for f in files(&dir) {
        assert!(probe("format=duration", f.to_str().unwrap()).status.success(), "{f:?} wasn't finished");
    }
}

/// An RTSP camera with a password, played by MediaMTX.
#[test]
#[ignore = "needs ffmpeg, mediamtx and a network"]
fn address_with_a_password_stays_out_of_the_process_list() {
    let (rtmp, rtsp) = (free_port(), free_port());
    let conf = folder("rtsp.yml");
    std::fs::create_dir_all(conf.parent().unwrap()).unwrap();
    std::fs::write(
        &conf,
        format!(
            "rtmpAddress: :{rtmp}\nrtspAddress: 127.0.0.1:{rtsp}\nrtspTransports: [tcp]\nhls: false\nwebrtc: false\n\
             srt: false\nmoq: false\nauthInternalUsers:\n  - user: any\n    permissions:\n      - action: publish\n\
             \x20 - user: viewer\n    pass: hunter22\n    permissions:\n      - action: read\npaths:\n  cam1:\n"
        ),
    )
    .unwrap();
    let mut c = Command::new(tool("mediamtx").unwrap());
    let _server = Running(c.arg(conf).stdout(Stdio::null()).spawn().unwrap());
    wait("receiver", 5, || std::net::TcpStream::connect(("127.0.0.1", rtmp)).is_ok());
    let _cam = camera(&format!("rtmp://127.0.0.1:{rtmp}/cam1"), "libx264");
    std::thread::sleep(Duration::from_secs(3));

    let input = Input::Url(format!("rtsp://viewer:hunter22@127.0.0.1:{rtsp}/cam1"));
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let _decoder = Decoder::start(&input, move |_| {
        seen.fetch_add(1, Ordering::Relaxed);
    })
    .unwrap();
    let cfg = Config { source: Source::Url, storage: folder("url"), ..Config::default() };
    let recorder = Recorder::start(&input, &cfg, true).unwrap();
    wait("pictures", 20, || count.load(Ordering::Relaxed) > 5);
    wait("recording", 20, || recorder.file().is_some());

    let ps = Command::new("/bin/ps").args(["-axww", "-o", "command"]).output().unwrap();
    let ps = String::from_utf8_lossy(&ps.stdout).into_owned();
    assert!(ps.contains("concat"), "the players should be in the list");
    assert!(!ps.contains("hunter22"));

    // A wrong password is recognised, and never shown.
    let bad = Input::Url(format!("rtsp://viewer:wr0ngpass@127.0.0.1:{rtsp}/cam1"));
    let mut d = Decoder::start(&bad, |_| {}).unwrap();
    wait("refusal", 15, || !d.alive());
    std::thread::sleep(Duration::from_millis(300));
    assert!(d.errors.denied(), "{}", d.errors.last());
    assert!(!d.errors.last().contains("wr0ngpass"), "{}", d.errors.last());
}

// -------------------------------------------------------------- SD card

/// One second of real H.264 and AAC, cut into frames.
fn one_second() -> (Vec<(crate::kp2p::Kind, Vec<u8>)>, Vec<Vec<u8>>) {
    use crate::kp2p::Kind;
    let make = |args: &str| {
        let out = Command::new(tool("ffmpeg").unwrap()).args(args.split(' ')).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        out.stdout
    };
    let v = make(
        "-v error -f lavfi -i testsrc2=size=1280x720:rate=15:duration=1 -c:v libx264 -preset ultrafast -g 15 \
         -pix_fmt yuv420p -x264-params aud=1 -f h264 pipe:1",
    );
    // Each picture starts with an "access unit delimiter", which is NAL type 9.
    let starts: Vec<usize> = (0..v.len() - 5).filter(|&i| v[i..].starts_with(&[0, 0, 0, 1, 9])).collect();
    let video = (starts.iter().enumerate())
        .map(|(n, &i)| {
            let data = v[i..starts.get(n + 1).copied().unwrap_or(v.len())].to_vec();
            (if n == 0 { Kind::Key } else { Kind::Delta }, data)
        })
        .collect::<Vec<_>>();
    assert_eq!(video.len(), 15);
    let a = make("-v error -f lavfi -i sine=duration=1 -ar 16000 -c:a aac -f adts pipe:1");
    let (mut audio, mut at) = (Vec::new(), 0);
    while at + 7 <= a.len() {
        let size = usize::from(a[at + 3] & 3) << 11 | usize::from(a[at + 4]) << 3 | usize::from(a[at + 5]) >> 5;
        audio.push(a[at..at + size].to_vec());
        at += size;
    }
    (video, audio)
}

#[test]
#[ignore = "needs ffmpeg"]
fn downloads_from_the_sd_card() {
    use crate::kp2p::tests::{connect_to, relay, Act, Card as Fake};
    use crate::kp2p::Clip;
    use crate::sdcard::{Card, Place, Status, Work};

    let dir = folder("sdcard-test");
    let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 25).unwrap();
    let midnight = day.and_time(chrono::NaiveTime::MIN).and_utc().timestamp();
    let clip = |hour: i64, seconds: i64| Clip { start: midnight + hour * 3600, end: midnight + hour * 3600 + seconds, kind: 1 };
    let (video, audio) = one_second();
    let acts = [Act::Play, Act::DropOnce, Act::CutShort, Act::Refuse, Act::Play];
    let fake = |audio: Vec<Vec<u8>>| {
        Arc::new(Fake {
            clips: acts.iter().enumerate().map(|(i, a)| (clip(i as i64 + 1, 20 + i as i64), *a)).collect(),
            video: video.clone(),
            audio,
            password: "secret".into(),
            played: Default::default(), ..Default::default()
        })
    };
    let open = |camera: &Arc<Fake>| {
        let way = relay(camera.clone());
        Card::start(move || connect_to(&way, "secret"), || {})
    };
    let place = |name: &str| Place { storage: dir.join(name), channel: 0, clock_offset_hours: 0 };
    let idle = |c: &Card| wait("the SD card work to finish", 60, || c.state().work == Work::Idle);

    let camera = fake(audio);
    let card = open(&camera);
    card.list(day, place("a"));
    idle(&card);
    let starts: Vec<i64> = card.state().items.iter().map(|i| i.clip.start).collect();
    assert_eq!(starts.len(), 5);
    assert_eq!(starts[0], clip(5, 0).start, "newest first");

    card.download(starts.clone(), place("a"));
    idle(&card);
    let s = card.state();
    let all = s.items.iter().map(|i| &i.status).collect::<Vec<_>>();
    assert_eq!(s.problem.as_deref(), Some("2 of 5 recordings could not be downloaded"), "{all:?}");
    // Newest first: played, refused, cut short, dropped once, played.
    assert!(matches!(&s.items[1].status, Status::Failed(e) if e.contains("refused")), "{:?}", s.items[1]);
    assert!(matches!(&s.items[2].status, Status::Failed(e) if e.contains("incomplete")), "{:?}", s.items[2]);
    for i in [0, 3, 4] {
        let Status::Saved(path) = &s.items[i].status else { panic!("{:?}", s.items[i]) };
        let name = format!("2026-12-25_0{}-00-00.mp4", 5 - i);
        assert_eq!(path.file_name().unwrap().to_str().unwrap(), name);
        let file = path.to_str().unwrap();
        let read = |what: &str| String::from_utf8(probe(what, file).stdout).unwrap();
        let seconds: f64 = read("format=duration").trim().parse().unwrap();
        assert!((seconds - (24 - i) as f64).abs() < 0.5, "{name} has {seconds} sec");
        assert_eq!(read("stream=codec_name").split_whitespace().collect::<Vec<_>>(), ["h264", "aac"]);
        // Every picture can be decoded.
        let check = Command::new(tool("ffmpeg").unwrap()).args(["-v", "error", "-i", file, "-f", "null", "-"]).output();
        assert_eq!(String::from_utf8(check.unwrap().stderr).unwrap(), "");
        let end = chrono::DateTime::<chrono::Local>::from(path.metadata().unwrap().modified().unwrap()).naive_local();
        assert_eq!(end, s.items[i].end);
    }
    drop(s);
    assert_eq!(files(&dir.join("a/sdcard")).len(), 3, "nothing half-finished is left");
    assert_eq!(crate::sync::saved_files(&dir.join("a")).len(), 3);

    // Saved recordings are known after a restart and not downloaded again.
    let played = camera.played.lock().unwrap().len();
    let card = open(&camera);
    card.list(day, place("a"));
    idle(&card);
    assert!(matches!(card.state().items[0].status, Status::Saved(_)));
    card.download(vec![starts[0]], place("a"));
    idle(&card);
    assert_eq!(card.state().problem, None);
    assert_eq!(camera.played.lock().unwrap().len(), played);

    // A file that isn't ours stays as it is.
    std::fs::create_dir_all(dir.join("b/sdcard")).unwrap();
    let other = dir.join("b/sdcard/2026-12-25_05-00-00.mp4");
    std::fs::write(&other, "mine").unwrap();
    card.list(day, place("b"));
    idle(&card);
    card.download(vec![starts[0]], place("b"));
    idle(&card);
    assert!(matches!(&card.state().items[0].status, Status::Failed(e) if e.contains("already exists")));
    assert_eq!(std::fs::read(&other).unwrap(), b"mine");

    // A camera without a microphone.
    let card = open(&fake(Vec::new()));
    card.list(day, place("c"));
    idle(&card);
    card.download(vec![starts[0]], place("c"));
    idle(&card);
    assert!(matches!(card.state().items[0].status, Status::Saved(_)), "{:?}", card.state().items[0]);
}

fn watches_and_records(silent: bool) {
    use crate::kp2p::tests::{connect_to, relay, Card as Fake};
    use crate::live::{Choice, Live};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (video, audio) = one_second();
    let audio = if silent { vec![] } else { audio };
    // This camera hangs up once, a few seconds into the first live connection.
    let fake = Fake { clips: vec![], video, audio, password: "secret".into(), played: vec![0].into(), ..Default::default() };
    let way = relay(Arc::new(fake));
    let dir = folder(if silent { "live-silent" } else { "live-sound" });
    let cfg = Config { storage: dir.clone(), ..Default::default() };
    let pictures = Arc::new(AtomicUsize::new(0));
    let n = pictures.clone();
    let screen = Arc::new(move |_| {
        n.fetch_add(1, Ordering::Relaxed);
    });
    let live = Live::start(Arc::new(move || connect_to(&way, "secret")), cfg, screen, Choice { on: true, high: false });
    // As for a camera that isn't the one on screen.
    live.show(false);
    wait("recording", 20, || live.status().recording);
    wait("recording after the camera hung up", 30, || files(&dir.join("live")).len() > 1 && live.status().recording);
    let before = pictures.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(pictures.load(Ordering::Relaxed), before, "nobody is looking");
    live.show(true);
    wait("a picture", 20, || pictures.load(Ordering::Relaxed) > before);
    std::thread::sleep(Duration::from_secs(2));

    live.show(false);
    live.choose(Choice::default());
    wait("the recording to end", 15, || !live.status().recording);
    live.stop();
    for f in files(&dir.join("live")) {
        let out = probe("stream=codec_name:format=duration", f.to_str().unwrap());
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(out.status.success() && text.contains("h264") && text.contains("aac") != silent, "{f:?}: {text}");
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn watches_and_records_over_the_camera_connection() {
    watches_and_records(false);
}

#[test]
#[ignore = "needs ffmpeg"]
fn watches_and_records_without_sound() {
    watches_and_records(true);
}

/// The camera plays only one at a time, so it must never be asked for a second one.
#[test]
#[ignore = "needs ffmpeg"]
fn downloads_one_after_the_other() {
    use crate::kp2p::tests::{connect_to, relay, Act, Card as Fake};
    use crate::kp2p::Clip;
    use crate::sdcard::{Card, Place, Status, Work};

    let dir = folder("several");
    let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 25).unwrap();
    let midnight = day.and_time(chrono::NaiveTime::MIN).and_utc().timestamp();
    let (video, audio) = one_second();
    let clips = (1..=7).map(|h| (Clip { start: midnight + h * 3600, end: midnight + h * 3600 + 10, kind: 1 }, Act::Play)).collect();
    let pace = Duration::from_millis(60);
    let fake = Arc::new(Fake { clips, video, audio, password: "secret".into(), pace, ..Default::default() });
    let way = relay(fake.clone());
    let card = Card::start(move || connect_to(&way, "secret"), || {});
    let place = Place { storage: dir.clone(), channel: 0, clock_offset_hours: 0 };
    card.list(day, place.clone());
    wait("the list", 20, || card.state().work == Work::Idle);
    let starts = card.state().items.iter().map(|i| i.clip.start).collect();
    card.download(starts, place);
    wait("the downloads", 60, || card.state().work == Work::Idle);
    let s = card.state();
    assert_eq!(s.problem, None);
    assert!(s.items.iter().all(|i| matches!(i.status, Status::Saved(_))), "{:?}", s.items);
    assert_eq!(files(&dir.join("sdcard")).len(), 7, "nothing half-finished is left");
    // Every one of them is in the list of checked files, although they finish at the same time.
    let list: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join(".sdcard.json")).unwrap()).unwrap();
    assert_eq!(list.as_object().unwrap().len(), 7);
    let most = fake.playing.lock().unwrap().1;
    assert_eq!(most, 1, "at once");
}

#[test]
#[ignore = "needs ffmpeg"]
fn downloads_automatically() {
    use crate::auto::{Auto, Plan};
    use crate::kp2p::tests::{connect_to, relay, Act, Card as Fake};
    use crate::kp2p::Clip;
    use crate::sdcard::{Card, Place, Work};
    use chrono::{Days, Local, NaiveTime};

    let dir = folder("auto-test");
    std::fs::create_dir_all(&dir).unwrap();
    let day = |back| Local::now().date_naive().checked_sub_days(Days::new(back)).unwrap();
    let clip = |back, hour: i64| {
        let start = day(back).and_time(NaiveTime::MIN).and_utc().timestamp() + hour * 3600;
        (Clip { start, end: start + 4, kind: 1 }, Act::Play)
    };
    let (video, audio) = one_second();
    // Too old, wanted, at the wrong time of day, wanted.
    let clips = vec![clip(3, 9), clip(2, 9), clip(2, 20), clip(1, 10)];
    let way = relay(Arc::new(Fake { clips, video, audio, password: "secret".into(), played: Default::default(), ..Default::default() }));
    let card = Card::start(move || connect_to(&way, "secret"), || {});
    let place = || Place { storage: dir.clone(), channel: 0, clock_offset_hours: 0 };
    let auto = Auto::new(dir.join("auto.json"));
    auto.tick(&card, place).unwrap();
    assert!(auto.book().last.is_none(), "off until switched on");

    auto.set(Plan { on: true, days: 3, every_hours: 6, from: 8 * 60, to: 12 * 60 }).unwrap();
    auto.tick(&card, place).unwrap();
    wait("the automatic download", 60, || card.state().work == Work::Idle);
    auto.tick(&card, place).unwrap();
    let last = auto.book().last.unwrap();
    assert_eq!((last.saved, last.problem), (2, None));
    let names: Vec<_> = files(&dir.join("sdcard")).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(names, [format!("{}_09-00-00.mp4", day(2)), format!("{}_10-00-00.mp4", day(1))]);

    auto.tick(&card, place).unwrap();
    assert_eq!(card.state().work, Work::Idle, "not again before it is time");
    auto.run_now(&card, place()).unwrap();
    wait("the second run", 60, || card.state().work == Work::Idle);
    auto.tick(&card, place).unwrap();
    assert_eq!(auto.book().last.unwrap().saved, 0, "nothing twice");
}

#[test]
#[ignore = "needs ffmpeg"]
fn merges_a_day_into_one_video() {
    use crate::merge::{merge, Progress};
    let dir = folder("it's a merge");
    std::fs::create_dir_all(&dir).unwrap();
    let make = |name: &str, size: &str, seconds: u32| {
        let to = dir.join(name);
        let args = format!("-v error -f lavfi -i testsrc2=size={size}:rate=15:duration={seconds} -f lavfi -i sine=duration={seconds} \
            -c:v libx264 -preset ultrafast -g 15 -pix_fmt yuv420p -c:a aac -movflags +frag_keyframe+empty_moov");
        assert!(Command::new(tool("ffmpeg").unwrap()).args(args.split_whitespace()).arg(&to).status().unwrap().success());
        to
    };
    let (a, b, small) = (make("a.mp4", "640x360", 3), make("b.mp4", "640x360", 4), make("c.mp4", "320x180", 2));
    let broken = dir.join("broken.mp4");
    std::fs::write(&broken, "nothing").unwrap();
    let seconds = |f: &Path| -> f64 {
        String::from_utf8(probe("format=duration", f.to_str().unwrap()).stdout).unwrap().trim().parse().unwrap()
    };

    let to = dir.join("Day.mp4");
    let done = merge(&[a.clone(), broken.clone(), small, b.clone()], &to, &Progress::default()).unwrap().unwrap();
    assert_eq!((done.files, done.damaged), (vec![to.clone(), dir.join("Day 2.mp4")], 1));
    assert!((seconds(&to) - 7.).abs() < 0.3 && (seconds(&dir.join("Day 2.mp4")) - 2.).abs() < 0.3);
    let check = Command::new(tool("ffmpeg").unwrap()).args(["-v", "error", "-i", to.to_str().unwrap(), "-f", "null", "-"]).output();
    assert_eq!(String::from_utf8(check.unwrap().stderr).unwrap(), "", "every picture can be decoded");

    assert!(merge(&[broken], &dir.join("x.mp4"), &Progress::default()).is_err());
    let stopped = Progress::default();
    stopped.stop();
    assert!(merge(&[a, b], &dir.join("y.mp4"), &stopped).unwrap().is_none());
    assert_eq!(files(&dir).len(), 6, "nothing half-finished is left: {:?}", files(&dir));
}

/// Live view and a live recording go on while the SD card is downloaded.
#[test]
#[ignore = "needs ffmpeg"]
fn downloads_next_to_live_view_and_recording() {
    use crate::kp2p::tests::{connect_to, relay, Act, Card as Fake};
    use crate::kp2p::Clip;
    use crate::sdcard::{Card, Place, Status, Work};

    let dir = folder("beside");
    let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 25).unwrap();
    let midnight = day.and_time(chrono::NaiveTime::MIN).and_utc().timestamp();
    let (video, audio) = one_second();
    let clips = (1..=2).map(|h| (Clip { start: midnight + h * 3600, end: midnight + h * 3600 + 20, kind: 1 }, Act::Play)).collect();
    let pace = Duration::from_millis(100);
    let fake = Arc::new(Fake { clips, video, audio, password: "secret".into(), pace, ..Default::default() });
    let (way, w) = (relay(fake.clone()), relay(fake));
    let cfg = Config { storage: dir.clone(), ..Config::default() };
    let mut engine = Engine::start(cfg, Arc::new(move || connect_to(&w, "secret")), || {});
    let card = Card::start(move || connect_to(&way, "secret"), || {});
    let place = Place { storage: dir.clone(), channel: 0, clock_offset_hours: 0 };
    wait("a picture", 20, || engine.state().video == Video::Live);
    engine.record(true);
    let since = || if let Recording::On { since, .. } = &engine.state().recording { Some(*since) } else { None };
    wait("recording", 20, || since().is_some());
    let began = since();
    card.list(day, place.clone());
    wait("the list", 20, || card.state().work == Work::Idle);
    card.download(card_starts(&card), place);
    wait("the downloads", 30, || {
        assert_eq!((since(), &engine.state().video), (began, &Video::Live), "interrupted");
        card.state().work == Work::Idle
    });
    assert!(card.state().items.iter().all(|i| matches!(i.status, Status::Saved(_))), "{:?}", card.state().problem);
    engine.stop();
}

fn card_starts(card: &crate::sdcard::Card) -> Vec<i64> {
    card.state().items.iter().map(|i| i.clip.start).collect()
}

/// Several days in one go, taking only what the filters let through.
#[test]
#[ignore = "needs ffmpeg"]
fn downloads_several_days() {
    use crate::kp2p::tests::{connect_to, relay, Act, Card as Fake};
    use crate::kp2p::Clip;
    use crate::sdcard::{Card, Place, Several, Work};

    let dir = folder("days");
    let day = |d| chrono::NaiveDate::from_ymd_opt(2026, 12, d).unwrap();
    let clip = |d, hour: i64, kind| {
        let start = day(d).and_time(chrono::NaiveTime::MIN).and_utc().timestamp() + hour * 3600;
        (Clip { start, end: start + 4, kind }, Act::Play)
    };
    let (video, audio) = one_second();
    let clips = vec![clip(20, 9, 2), clip(20, 10, 1), clip(21, 9, 2), clip(23, 9, 2), clip(23, 11, 2)];
    let way = relay(Arc::new(Fake { clips, video, audio, password: "secret".into(), ..Default::default() }));
    let card = Card::start(move || connect_to(&way, "secret"), || {});
    let place = || Place { storage: dir.clone(), channel: 0, clock_offset_hours: 0 };
    let names = || -> Vec<_> { files(&dir.join("sdcard")).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect() };
    let run = |saved| {
        card.days(vec![day(20), day(22), day(23)], |i| i.clip.kind == 2, place());
        wait("the days", 60, || card.state().work == Work::Idle);
        assert_eq!(card.state().problem, None);
        assert_eq!(card.state().several, Some(Several { at: 3, days: 3, saved }));
        assert_eq!(names(), ["2026-12-20_09-00-00.mp4", "2026-12-23_09-00-00.mp4", "2026-12-23_11-00-00.mp4"]);
    };
    run(3);
    run(0); // nothing twice
    assert!(card.take_report().is_none(), "the schedule has nothing to do with it");
}
