//! Client for the kp2p camera protocol used by JUAN / EseeCloud hardware,
//! which CP Plus ezyLiv cameras are built on.
//!
//! Layers: TCP (or TLS) > WebSocket > "IOT" frames > "P2PK" commands and media.
//!
//! The wire format was documented by these MIT-licensed projects (see NOTICE):
//! levvy0g/hiseeu-c90-unchained and MLA-FR/eseecloud-hass-integration.

use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

const ARQ_HELLO: [u8; 16] = [
    0xd9, 0xff, 0xcc, 0x02, 0x8c, 0x38, 0xee, 0xd2, 0xd1, 0x99, 0xac, 0x60, 0x26, 0x94, 0x7f, 0xae,
];
const ARQ_ACK: [u8; 16] = [
    0x96, 0xd5, 0x39, 0x0d, 0x12, 0xfc, 0xbe, 0x8f, 0x47, 0x90, 0xd9, 0x32, 0xcc, 0xd8, 0x49, 0xf3,
];
const ARQ_TAG: [u8; 4] = [0xce, 0xfa, 0xef, 0xfe];
const IOT_TAG: [u8; 4] = [0xab, 0xbc, 0xcd, 0xde];

const IOT_TURN_REQ: u32 = 12;
const IOT_TURN_RES: u32 = 16;
const IOT_PING: u32 = 17;
const IOT_PONG: u32 = 18;
const IOT_DATA: u32 = 19;
const IOT_OPEN_REQ: u32 = 20;
const IOT_OPEN_RES: u32 = 21;
const IOT_RELAY_LOGIN_REQ: u32 = 36;
const IOT_RELAY_LOGIN_RES: u32 = 37;
const IOT_DATA_PRIOR: u32 = 43;

const API_AUTH: u32 = 10;
const API_AUTH_RSP: u32 = 11;
const API_LIVE: u32 = 30;
const API_PLAYBACK: u32 = 40;
const API_PLAYBACK_RSP: u32 = 41;

const LEGACY_AES_KEY: &[u8; 16] = b"~!JUAN*&Vision-=";
/// Recordings of every kind: continuous, motion and so on.
const ANY_KIND: u32 = 15;
const MAX_FRAME: usize = 16 * 1024 * 1024;

fn u32le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
    Aac,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Audio,
    Key,
    Delta,
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub codec: Codec,
    pub kind: Kind,
    pub ts: u64,
    pub fps: u32,
    pub data: Vec<u8>,
}

/// The way to a camera through CP Plus's servers. `crate::relay` asks for one per session.
pub struct Way {
    pub host: String,
    pub port: u16,
    /// Opens the first server, which then names the relay.
    pub key: u32,
    pub relay_key: u32,
    /// The end of the relay's name, such as `cppluscloud.com`.
    pub relay_domain: String,
    pub sid: u32,
    /// The camera's own ID.
    pub uid: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Clip {
    pub start: i64,
    pub end: i64,
    pub kind: u32,
}

impl Clip {
    pub fn seconds(&self) -> i64 {
        (self.end - self.start).max(0)
    }
}

#[derive(Debug)]
pub enum Event {
    /// A command reply. `body` is everything after the 24-byte header.
    Api { cmd: u32, result: i32, body: Vec<u8> },
    Media(Frame),
}

/// The camera answered and said no. Retrying will not help.
#[derive(Debug)]
pub struct LoginRefused(pub i32);
impl std::fmt::Display for LoginRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the camera refused the device password (code {})", self.0)
    }
}
impl std::error::Error for LoginRefused {}

/// The camera said no to one request. The connection itself is fine.
#[derive(Debug)]
pub struct Refused(&'static str, i32);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the camera refused to {} (code {})", self.0, self.1)
    }
}
impl std::error::Error for Refused {}

enum Stream {
    /// Only the simulated camera in the tests. The app always encrypts.
    #[cfg(test)]
    Plain(TcpStream),
    Tls(Box<native_tls::TlsStream<TcpStream>>),
}

impl Stream {
    fn dial(host: &str, port: u16) -> Result<TcpStream> {
        let addr = (host, port)
            .to_socket_addrs()
            .with_context(|| format!("can't look up {host}"))?
            .next()
            .ok_or_else(|| anyhow!("can't look up {host}"))?;
        let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
        tcp.set_nodelay(true)?;
        tcp.set_read_timeout(Some(Duration::from_secs(6)))?;
        tcp.set_write_timeout(Some(Duration::from_secs(8)))?;
        Ok(tcp)
    }

    /// A server on the internet, with the same certificate checks as a browser.
    fn open_public(host: &str, port: u16) -> Result<Self> {
        let tls = native_tls::TlsConnector::new()?
            .connect(host, Self::dial(host, port)?)
            .map_err(|e| anyhow!("secure connection to {host} failed: {e}"))?;
        Ok(Self::Tls(Box::new(tls)))
    }

    fn set_read_timeout(&self, d: Duration) -> std::io::Result<()> {
        let tcp = match self {
            #[cfg(test)]
            Self::Plain(s) => s,
            Self::Tls(s) => s.get_ref(),
        };
        tcp.set_read_timeout(Some(d.max(Duration::from_millis(1))))
    }

    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            #[cfg(test)]
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => s.read(buf),
        }
    }

    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        match self {
            #[cfg(test)]
            Self::Plain(s) => s.write_all(buf),
            Self::Tls(s) => {
                s.write_all(buf)?;
                s.flush()
            }
        }
    }
}

/// Just enough WebSocket. The camera's HTTP parser is case-sensitive about
/// header names, which rules out most WebSocket libraries.
struct Ws {
    stream: Stream,
    rx: Vec<u8>,
    partial: Vec<u8>,
}

impl Ws {
    fn upgrade(mut stream: Stream, host: &str, port: u16) -> Result<Self> {
        let key = base64::engine::general_purpose::STANDARD.encode(rand::random::<[u8; 16]>());
        stream.write_all(
            format!(
                "GET / HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\n\
                 Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n\
                 Sec-WebSocket-Version: 13\r\n\r\n"
            )
            .as_bytes(),
        )?;
        let mut rx = Vec::new();
        let mut chunk = [0u8; 4096];
        let end = loop {
            if let Some(i) = rx.windows(4).position(|w| w == b"\r\n\r\n") {
                break i;
            }
            if rx.len() > 16 * 1024 {
                bail!("unexpected reply from the camera");
            }
            let n = stream.read(&mut chunk)?;
            if n == 0 {
                bail!("the camera closed the connection during the handshake");
            }
            rx.extend_from_slice(&chunk[..n]);
        };
        let head = String::from_utf8_lossy(&rx[..end]).into_owned();
        let status = head.lines().next().unwrap_or("").to_string();
        if status.split_whitespace().nth(1) != Some("101") {
            bail!("the camera refused the connection ({status})");
        }
        rx.drain(..end + 4);
        Ok(Self { stream, rx, partial: Vec::new() })
    }

    fn send_op(&mut self, op: u8, data: &[u8]) -> Result<()> {
        let mut out = Vec::with_capacity(data.len() + 14);
        out.push(0x80 | op);
        match data.len() {
            n if n < 126 => out.push(0x80 | n as u8),
            n if n < 65536 => {
                out.push(0x80 | 126);
                out.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                out.push(0x80 | 127);
                out.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        let mask: [u8; 4] = rand::random();
        out.extend_from_slice(&mask);
        out.extend(data.iter().enumerate().map(|(i, b)| b ^ mask[i & 3]));
        self.stream.write_all(&out).context("lost the camera while sending")
    }

    /// Takes one whole message out of the buffer, if there is one.
    fn take_message(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            if self.rx.len() < 2 {
                return Ok(None);
            }
            let (fin, op) = (self.rx[0] & 0x80 != 0, self.rx[0] & 0x0f);
            let masked = self.rx[1] & 0x80 != 0;
            let mut len = (self.rx[1] & 0x7f) as usize;
            let mut pos = 2;
            if len == 126 {
                if self.rx.len() < 4 {
                    return Ok(None);
                }
                len = u16::from_be_bytes([self.rx[2], self.rx[3]]) as usize;
                pos = 4;
            } else if len == 127 {
                if self.rx.len() < 10 {
                    return Ok(None);
                }
                let mut b = [0u8; 8];
                b.copy_from_slice(&self.rx[2..10]);
                len = usize::try_from(u64::from_be_bytes(b)).unwrap_or(usize::MAX);
                pos = 10;
            }
            if len > MAX_FRAME {
                bail!("the camera sent an impossibly large message");
            }
            let mut mask = [0u8; 4];
            if masked {
                if self.rx.len() < pos + 4 {
                    return Ok(None);
                }
                mask.copy_from_slice(&self.rx[pos..pos + 4]);
                pos += 4;
            }
            if self.rx.len() < pos + len {
                return Ok(None);
            }
            let mut body = self.rx[pos..pos + len].to_vec();
            self.rx.drain(..pos + len);
            if masked {
                body.iter_mut().enumerate().for_each(|(i, b)| *b ^= mask[i & 3]);
            }
            match op {
                0x8 => bail!("the camera ended the session"),
                0x9 => self.send_op(0xA, &body)?,
                0xA => {}
                _ => {
                    if self.partial.len() + body.len() > MAX_FRAME {
                        bail!("the camera sent an impossibly large message");
                    }
                    self.partial.extend_from_slice(&body);
                    if fin {
                        return Ok(Some(std::mem::take(&mut self.partial)));
                    }
                }
            }
        }
    }

    fn recv(&mut self, wait: Duration) -> Result<Option<Vec<u8>>> {
        let deadline = Instant::now() + wait;
        let mut chunk = [0u8; 64 * 1024];
        loop {
            if let Some(m) = self.take_message()? {
                return Ok(Some(m));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.stream.set_read_timeout(left)?;
            match self.stream.read(&mut chunk) {
                Ok(0) => bail!("the camera closed the connection"),
                Ok(n) => self.rx.extend_from_slice(&chunk[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(e).context("lost the camera"),
            }
        }
    }
}

// ------------------------------------------------------------------ session

struct Pending {
    head: Frame,
    size: usize,
}

pub struct Session {
    ws: Ws,
    sid: u32,
    seq: u32,
    pending: Option<Pending>,
    ready: VecDeque<Event>,
    last_ping: Instant,
    ping: [u8; 96],
}

impl Session {
    /// The first exchange on a new connection.
    fn greet(ws: Ws, key: u32, sid: u32) -> Result<Self> {
        let mut s = Self {
            ws,
            sid,
            seq: 0,
            pending: None,
            ready: VecDeque::new(),
            last_ping: Instant::now(),
            ping: [0; 96],
        };
        let mut hello = ARQ_HELLO.to_vec();
        hello.extend_from_slice(&key.to_le_bytes());
        s.ws.send_op(2, &hello)?;
        let until = Instant::now() + Duration::from_secs(6);
        loop {
            let m = s.recv_until(until, "the camera didn't answer the hello")?;
            if m.starts_with(&ARQ_TAG) {
                continue;
            }
            if m.starts_with(&ARQ_ACK) {
                return Ok(s);
            }
            bail!("the camera speaks a different protocol");
        }
    }

    fn opened(&mut self, wait: Duration) -> Result<()> {
        let m = self.wait_iot(IOT_OPEN_RES, wait, "the camera didn't open a session")?;
        match u32le(&m, 24) as i32 {
            0 => Ok(()),
            code => bail!("the camera refused a session (code {code})"),
        }
    }

    /// Waits for one kind of reply. The result still has its 32-byte header.
    fn wait_iot(&mut self, cmd: u32, wait: Duration, error: &str) -> Result<Vec<u8>> {
        let until = Instant::now() + wait;
        loop {
            let m = self.recv_until(until, error)?;
            if m.len() >= 32 && m.starts_with(&IOT_TAG) && u32le(&m, 4) == cmd {
                return Ok(m);
            }
        }
    }

    /// Connects through CP Plus's relay and logs in, the way their web player does.
    /// The first server names the relay; the camera then joins us there.
    pub fn connect_via(w: &Way, user: &str, password: &str) -> Result<Self> {
        Self::connect_via_with(w, user, password, |host, port| {
            Ws::upgrade(Stream::open_public(host, port)?, host, port)
        })
    }

    /// `open` is only different in tests, whose servers have no public certificate.
    fn connect_via_with(
        w: &Way,
        user: &str,
        password: &str,
        open: impl Fn(&str, u16) -> Result<Ws>,
    ) -> Result<Self> {
        let wait = Duration::from_secs(20);
        let ws = open(&w.host, w.port)?;
        let mut first = Self::greet(ws, w.key, w.sid)?;
        let mut ask = [0u8; 40];
        copy_str(&mut ask[..32], &w.uid);
        ask[36] = 1; // one channel
        first.send_iot(IOT_TURN_REQ, &ask)?;
        let m = first.wait_iot(IOT_TURN_RES, wait, "CP Plus didn't reach the camera. Check that it is online")?;
        if m.len() < 32 + 64 {
            bail!("CP Plus named no relay");
        }
        // The address comes last byte first. The secure port is one above the plain one.
        let host = format!("{}-{}-{}-{}.{}", m[75], m[74], m[73], m[72], w.relay_domain);
        let port = u16::try_from(u32le(&m, 92)).ok().and_then(|p| p.checked_add(1)).context("CP Plus named no relay")?;
        drop(first);

        let ws = open(&host, port)?;
        let mut s = Self::greet(ws, w.relay_key, w.sid)?;
        copy_str(&mut s.ping, &w.uid);
        s.send_iot(IOT_RELAY_LOGIN_REQ, &w.sid.to_le_bytes())?;
        s.wait_iot(IOT_RELAY_LOGIN_RES, wait, "the relay didn't answer")?;
        let mut open = [0u8; 40];
        open[..12].copy_from_slice(&words(&[1, w.sid, 1]));
        s.send_iot(IOT_OPEN_REQ, &open)?;
        s.opened(wait)?;
        match s.login(user, password)? {
            0 => Ok(s),
            code => bail!(LoginRefused(code)),
        }
    }

    fn recv_until(&mut self, until: Instant, error: &str) -> Result<Vec<u8>> {
        let left = until.saturating_duration_since(Instant::now());
        self.ws.recv(left)?.ok_or_else(|| anyhow!("{error}"))
    }

    fn login(&mut self, user: &str, pass: &str) -> Result<i32> {
        let mut b = legacy_block(user).to_vec();
        b.extend_from_slice(&legacy_block(pass));
        self.send_api(API_AUTH, &b, false)?;
        let until = Instant::now() + Duration::from_secs(8);
        while Instant::now() < until {
            if let Some(Event::Api { cmd: API_AUTH_RSP, result, .. }) =
                self.poll(Duration::from_millis(500))?
            {
                return Ok(result);
            }
        }
        bail!("the camera didn't answer the login")
    }

    fn send_iot(&mut self, cmd: u32, payload: &[u8]) -> Result<()> {
        let mut m = vec![0u8; 32];
        m[..4].copy_from_slice(&IOT_TAG);
        m[4..8].copy_from_slice(&cmd.to_le_bytes());
        m[11] = 1;
        m[16..20].copy_from_slice(&self.sid.to_le_bytes());
        m[28..32].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        m.extend_from_slice(payload);
        let mut prefix = ARQ_TAG.to_vec();
        prefix.extend_from_slice(&(m.len() as u32).to_le_bytes());
        self.ws.send_op(2, &prefix)?;
        self.ws.send_op(2, &m)
    }

    fn send_api(&mut self, cmd: u32, body: &[u8], priority: bool) -> Result<()> {
        self.seq += 1;
        let mut m = b"P2PK".to_vec();
        for v in [1, self.seq, cmd, 0, body.len() as u32] {
            m.extend_from_slice(&v.to_le_bytes());
        }
        m.extend_from_slice(body);
        self.send_iot(if priority { IOT_DATA_PRIOR } else { IOT_DATA }, &m)
    }

    /// Waits up to `wait` for the next reply or media frame.
    pub fn poll(&mut self, wait: Duration) -> Result<Option<Event>> {
        let deadline = Instant::now() + wait;
        loop {
            if let Some(e) = self.ready.pop_front() {
                return Ok(Some(e));
            }
            if self.last_ping.elapsed() > Duration::from_secs(10) {
                self.last_ping = Instant::now();
                let ping = self.ping;
                self.send_iot(IOT_PING, &ping)?;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let Some(m) = self.ws.recv(left)? else { return Ok(None) };
            if m.len() < 32 || !m.starts_with(&IOT_TAG) {
                continue;
            }
            match u32le(&m, 4) {
                IOT_PING => self.send_iot(IOT_PONG, &[0; 96])?,
                IOT_DATA | IOT_DATA_PRIOR => self.on_data(&m[32..]),
                _ => {}
            }
        }
    }

    fn on_data(&mut self, mut p: &[u8]) {
        while !p.is_empty() {
            let is_api = p.len() >= 24 && p.starts_with(b"P2PK");
            if let Some(mut pend) = self.pending.take() {
                let missing = pend.size - pend.head.data.len();
                if missing <= 40 && (p.starts_with(b"MARF") || p.starts_with(b"NARF")) {
                    // Some firmware counts part of the header in the size, so this one was complete.
                    self.ready.push_back(Event::Media(pend.head));
                    continue;
                }
                // Only a well-formed command may interrupt a split video frame.
                if !(is_api && u32le(p, 20) as usize == p.len() - 24) {
                    let take = missing.min(p.len());
                    pend.head.data.extend_from_slice(&p[..take]);
                    p = &p[take..];
                    if pend.head.data.len() == pend.size {
                        self.ready.push_back(Event::Media(pend.head));
                    } else {
                        self.pending = Some(pend);
                    }
                    continue;
                }
                self.pending = Some(pend);
            }
            if is_api {
                self.ready.push_back(Event::Api {
                    cmd: u32le(p, 12),
                    result: u32le(p, 16) as i32,
                    body: p[24..].to_vec(),
                });
                return;
            }
            if p.starts_with(b"NARF") {
                if p.len() < 40 {
                    return;
                }
                p = &p[40..];
            }
            if p.len() < 64 || !p.starts_with(b"MARF") {
                return;
            }
            let size = u32le(p, 12) as usize;
            if size > MAX_FRAME {
                return;
            }
            let playback = u32le(p, 8) == 1;
            if u32le(p, 8) > 1 {
                // Not camera media.
                p = &p[(64 + size).min(p.len())..];
                continue;
            }
            // SD card frames have 8 more bytes before the codec. Some cameras mark them as live
            // and give only a number instead, so try the usual place too.
            let shift = if playback && parse_codec(&p[40..48]) != Codec::Other { 8 } else { 0 };
            let head = Frame {
                // Other frame types carry no picture, such as 15 for privacy mode.
                codec: if u32le(p, 24) <= 2 { parse_codec(&p[32 + shift..40 + shift]) } else { Codec::Other },
                kind: match u32le(p, 24) {
                    0 => Kind::Audio,
                    1 => Kind::Key,
                    _ => Kind::Delta,
                },
                ts: u64::from_le_bytes(p[16..24].try_into().unwrap()),
                fps: u32le(p, 40 + shift),
                data: Vec::with_capacity(size),
            };
            p = &p[64..];
            if size > 0 {
                self.pending = Some(Pending { head, size });
            }
        }
    }

    // ------------------------------------------------------------- commands

    pub fn start_live(&mut self, channel: u32, sub_stream: bool) -> Result<()> {
        self.send_api(API_LIVE, &words(&[channel, sub_stream as u32, 2]), false)
    }

    pub fn search(&mut self, channel: u32, start: i64, end: i64) -> Result<Vec<Clip>> {
        const PAGE: u32 = 100;
        let mut clips: Vec<Clip> = Vec::new();
        for page in 0..500 {
            let mut w = [0u32; 13];
            (w[0], w[2], w[6]) = (1, 1 << (channel & 31), ANY_KIND);
            (w[8], w[9], w[11], w[12]) = (start as u32, end as u32, page * PAGE, PAGE);
            self.send_api(API_PLAYBACK, &words(&w), false)?;
            let body = self.playback_reply(1)?;
            if body.len() < 52 {
                bail!("the camera sent a search reply Camkeep doesn't understand");
            }
            let (sent, total) = (u32le(&body, 44), u32le(&body, 48));
            let before = clips.len();
            for r in body[52..].chunks_exact(20) {
                let c = Clip { kind: u32le(r, 4), start: u32le(r, 8).into(), end: u32le(r, 12).into() };
                if c.start > 0 && c.end > c.start && !clips.iter().any(|o| o.start == c.start) {
                    clips.push(c);
                }
            }
            // Also stops if a camera keeps repeating the same page.
            if sent == 0 || (page + 1) * PAGE >= total || clips.len() == before {
                break;
            }
        }
        clips.sort_by_key(|c| c.start);
        Ok(clips)
    }

    fn playback_reply(&mut self, what: u32) -> Result<Vec<u8>> {
        let until = Instant::now() + Duration::from_secs(12);
        while Instant::now() < until {
            if let Some(Event::Api { cmd: API_PLAYBACK_RSP, result, body, .. }) =
                self.poll(Duration::from_millis(500))?
            {
                if body.len() >= 4 && u32le(&body, 0) != what {
                    continue;
                }
                if result != 0 {
                    bail!(Refused("search the SD card", result));
                }
                return Ok(body);
            }
        }
        bail!("the camera didn't answer the SD card search")
    }

    /// Asks for everything recorded between two times, in the mode the web player
    /// uses for saving a file. The video arrives through [`Session::poll`].
    pub fn start_playback(&mut self, channel: u32, start: i64, end: i64) -> Result<()> {
        let mut w = [0u32; 13];
        (w[0], w[1], w[2], w[6]) = (3, 1, 1 << (channel & 31), ANY_KIND);
        (w[8], w[9]) = (start as u32, end as u32);
        self.send_api(API_PLAYBACK, &words(&w), false)
    }

    /// The next picture or sound of a recording. `None` means nothing came for that long.
    pub fn playback_frame(&mut self, wait: Duration) -> Result<Option<Frame>> {
        let until = Instant::now() + wait;
        loop {
            match self.poll(until.saturating_duration_since(Instant::now()))? {
                None => return Ok(None),
                Some(Event::Media(f)) if f.codec != Codec::Other => return Ok(Some(f)),
                Some(Event::Api { cmd: API_PLAYBACK_RSP, result, .. }) if result != 0 => {
                    bail!(Refused("play this recording", result))
                }
                Some(_) => {}
            }
        }
    }

    /// Stops playback and throws away whatever was still on its way.
    pub fn stop_playback(&mut self) -> Result<()> {
        let mut w = [0u32; 13];
        w[0] = 2;
        self.send_api(API_PLAYBACK, &words(&w), true)?;
        let limit = Instant::now() + Duration::from_secs(5);
        while Instant::now() < limit && self.poll(Duration::from_millis(400))?.is_some() {}
        self.pending = None;
        self.ready.clear();
        Ok(())
    }
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn copy_str(dst: &mut [u8], s: &str) {
    let n = s.len().min(dst.len());
    dst[..n].copy_from_slice(&s.as_bytes()[..n]);
}

fn parse_codec(b: &[u8]) -> Codec {
    // Live video names its codec in text; SD card playback uses a number.
    match b {
        _ if b.starts_with(b"H265") || b.starts_with(b"HEVC") => Codec::H265,
        _ if b.starts_with(b"H264") => Codec::H264,
        _ if b.starts_with(b"AAC") => Codec::Aac,
        [0x0f, 0, ..] => Codec::H265,
        [0x0e, 0, ..] => Codec::H264,
        [0x08, 0, ..] => Codec::Aac,
        _ => Codec::Other,
    }
}

fn legacy_block(text: &str) -> [u8; 32] {
    let mut b = [0u8; 32];
    copy_str(&mut b[..31], text);
    let cipher = aes::Aes128::new(GenericArray::from_slice(LEGACY_AES_KEY));
    for block in b.chunks_exact_mut(16) {
        cipher.encrypt_block(GenericArray::from_mut_slice(block));
    }
    b
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn legacy_block_matches_reference() {
        let hex: String = legacy_block("admin").iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "c85f111a922abe0691cc43859ab119f3998a2144ca6a3e9306197b414157bbbd");
    }

    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    // ------------------------------------- a simulated relay with an SD card

    /// What the simulated camera does when asked to play a recording.
    #[derive(Clone, Copy, PartialEq)]
    pub enum Act {
        Play,
        /// Loses the connection halfway, but only the first time.
        DropOnce,
        /// Stops sending halfway.
        CutShort,
        Refuse,
    }

    #[derive(Default)]
    pub struct Card {
        pub clips: Vec<(Clip, Act)>,
        /// One second of video, and of sound, repeated for as long as a clip lasts.
        pub video: Vec<(Kind, Vec<u8>)>,
        pub audio: Vec<Vec<u8>>,
        pub password: String,
        pub played: Mutex<Vec<i64>>,
        /// How long one second of a recording takes to send.
        pub pace: Duration,
        /// Recordings playing now, and the most there ever were.
        pub playing: Mutex<(usize, usize)>,
    }

    const KEYS: (u32, u32, u32) = (11, 22, 44);

    /// Plays both of CP Plus's servers and the camera behind them.
    pub fn relay(card: Arc<Card>) -> Way {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for tcp in listener.incoming().flatten() {
                let card = card.clone();
                std::thread::spawn(move || serve_card(tcp, &card, port));
            }
        });
        Way {
            host: "first".into(),
            port,
            key: KEYS.0,
            relay_key: KEYS.1,
            relay_domain: "relay".into(),
            sid: KEYS.2,
            uid: "uuid-000111".into(),
        }
    }

    /// Like [`Session::connect_via`], but every name leads to this Mac, without TLS.
    pub fn connect_to(w: &Way, password: &str) -> Result<Session> {
        Session::connect_via_with(w, "admin", password, |host, port| {
            assert!(host == "first" || host == "127-0-0-1.relay", "{host}");
            Ws::upgrade(Stream::Plain(Stream::dial("127.0.0.1", port)?), "127.0.0.1", port)
        })
    }

    fn iot(cmd: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; 32];
        out[..4].copy_from_slice(&IOT_TAG);
        out[4..8].copy_from_slice(&cmd.to_le_bytes());
        out.extend(payload);
        out
    }

    fn api(cmd: u32, result: i32, body: &[u8]) -> Vec<u8> {
        let mut p = b"P2PK".to_vec();
        p.extend(words(&[1, 1, cmd, result as u32, body.len() as u32]));
        p.extend(body);
        iot(IOT_DATA, &p)
    }

    /// One SD card frame. `kind` is the number the camera uses.
    fn marf(kind: u32, codec: &[u8], ts: u64, data: &[u8]) -> Vec<u8> {
        let mut m = b"MARF".to_vec();
        m.extend(words(&[0, 1, data.len() as u32]));
        m.extend(ts.to_le_bytes());
        m.extend(words(&[kind, 0, 1, 0]));
        m.extend(codec);
        m.resize(48, 0);
        m.extend(words(&[15, 1280, 720, 0]));
        m.extend(data);
        m
    }

    /// One live frame. The codec sits 8 bytes earlier than in SD card frames.
    fn live(kind: u32, codec: &[u8], ts: u64, data: &[u8]) -> Vec<u8> {
        let mut m = b"MARF".to_vec();
        m.extend(words(&[0, 0, data.len() as u32]));
        m.extend(ts.to_le_bytes());
        m.extend(words(&[kind, 0]));
        m.extend(codec);
        m.resize(40, 0);
        m.extend(words(&[15, 1280, 720, 0, 0, 0]));
        m.extend(data);
        m
    }

    fn serve_card(mut tcp: TcpStream, card: &Card, port: u16) -> Result<()> {
        use std::io::{Read, Write};
        let (mut head, mut b) = (Vec::new(), [0u8; 1]);
        while !head.ends_with(b"\r\n\r\n") {
            tcp.read_exact(&mut b)?;
            head.push(b[0]);
        }
        tcp.write_all(b"HTTP/1.1 101 Switching Protocols\r\n\r\n")?;
        let mut ws = Ws { stream: Stream::Plain(tcp), rx: Vec::new(), partial: Vec::new() };
        let mut key = 0;
        while let Some(m) = ws.recv(Duration::from_secs(30))? {
            if m.starts_with(&ARQ_HELLO) {
                key = u32le(&m, 16);
                ws.send_op(2, &ARQ_ACK)?;
                continue;
            }
            if !m.starts_with(&IOT_TAG) {
                continue;
            }
            let p = &m[32..];
            match (u32le(&m, 4), key) {
                (IOT_TURN_REQ, k) if k == KEYS.0 => {
                    assert!(p.len() == 40 && p.starts_with(b"uuid-000111\0") && u32le(p, 36) == 1);
                    let mut r = vec![0u8; 64];
                    r[40..44].copy_from_slice(&[1, 0, 0, 127]);
                    r[60..64].copy_from_slice(&u32::from(port - 1).to_le_bytes());
                    ws.send_op(2, &iot(IOT_TURN_RES, &r))?;
                }
                (IOT_RELAY_LOGIN_REQ, k) if k == KEYS.1 => ws.send_op(2, &iot(IOT_RELAY_LOGIN_RES, &[]))?,
                (IOT_OPEN_REQ, k) if k == KEYS.1 => {
                    assert_eq!((p.len(), u32le(p, 4), u32le(p, 8)), (40, KEYS.2, 1));
                    ws.send_op(2, &iot(IOT_OPEN_RES, &[0; 8]))?;
                }
                (IOT_DATA | IOT_DATA_PRIOR, k) if k == KEYS.1 && p.starts_with(b"P2PK") => {
                    let body = &p[24..];
                    match (u32le(p, 12), u32le(body, 0)) {
                        (API_AUTH, _) => {
                            let ok = body[32..] == legacy_block(&card.password);
                            ws.send_op(2, &api(API_AUTH_RSP, if ok { 0 } else { -20 }, &[]))?;
                        }
                        (API_PLAYBACK, 1) => {
                            let (from, to) = (i64::from(u32le(body, 32)), i64::from(u32le(body, 36)));
                            let found: Vec<Clip> =
                                card.clips.iter().map(|c| c.0).filter(|c| c.start >= from && c.start <= to).collect();
                            // Small pages, so that listing a day needs several.
                            let page = &found[(u32le(body, 44) as usize).min(found.len())..];
                            let page = &page[..page.len().min(u32le(body, 48) as usize)];
                            let mut w = [0u32; 13];
                            (w[0], w[11], w[12]) = (1, page.len() as u32, found.len() as u32);
                            let mut r = words(&w);
                            for c in page {
                                r.extend(words(&[0, c.kind, c.start as u32, c.end as u32, 0]));
                            }
                            ws.send_op(2, &api(API_PLAYBACK_RSP, 0, &r))?;
                        }
                        (API_PLAYBACK, 3) => {
                            {
                                let mut p = card.playing.lock().unwrap();
                                p.0 += 1;
                                p.1 = p.1.max(p.0);
                            }
                            let go_on = play(&mut ws, card, u32le(body, 32).into());
                            card.playing.lock().unwrap().0 -= 1;
                            if !go_on? {
                                return Ok(());
                            }
                        }
                        (API_PLAYBACK, _) => ws.send_op(2, &api(API_PLAYBACK_RSP, 0, &body[..4]))?,
                        // Ends when the watcher hangs up.
                        (API_LIVE, _) => {
                            // With one entry in the list, the first connection breaks.
                            let breaks = card.played.lock().unwrap().pop().is_some();
                            for s in 0..150u64 {
                                if breaks && s == 20 {
                                    return Ok(());
                                }
                                for (i, a) in card.audio.iter().enumerate() {
                                    let ts = s * 1000 + (i * 1000 / card.audio.len()) as u64;
                                    ws.send_op(2, &iot(IOT_DATA, &live(0, &[8, 0], ts, a)))?;
                                }
                                for (i, (kind, data)) in card.video.iter().enumerate() {
                                    let ts = s * 1000 + (i * 1000 / card.video.len()) as u64;
                                    let m = live(if *kind == Kind::Key { 1 } else { 2 }, b"H264", ts, data);
                                    for part in m.chunks(9000) {
                                        ws.send_op(2, &iot(IOT_DATA, part))?;
                                    }
                                }
                                std::thread::sleep(Duration::from_millis(400));
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// False if the connection has to break.
    fn play(ws: &mut Ws, card: &Card, start: i64) -> Result<bool> {
        let (clip, mut act) = *card.clips.iter().find(|c| c.0.start == start).context("no such clip")?;
        let again = card.played.lock().unwrap().contains(&start);
        card.played.lock().unwrap().push(start);
        if again && act == Act::DropOnce {
            act = Act::Play;
        }
        if act == Act::Refuse {
            ws.send_op(2, &api(API_PLAYBACK_RSP, -5, &words(&[3])))?;
            return Ok(true);
        }
        ws.send_op(2, &api(API_PLAYBACK_RSP, 0, &words(&[3])))?;
        // Goes on into the next recording, as a camera may.
        let seconds = if act == Act::Play { clip.seconds() + 3 } else { clip.seconds() / 2 };
        for s in 0..seconds {
            if s < clip.seconds() {
                std::thread::sleep(card.pace);
            }
            let at = |i: usize, n: usize| (start + s) as u64 * 1000 + (i * 1000 / n) as u64;
            for (i, a) in card.audio.iter().enumerate() {
                ws.send_op(2, &iot(IOT_DATA, &marf(0, &[8, 0], at(i, card.audio.len()), a)))?;
            }
            // Not a picture, so it must not end up in the video.
            ws.send_op(2, &iot(IOT_DATA, &marf(15, b"H264", at(0, 1), &[7; 50])))?;
            for (i, (kind, data)) in card.video.iter().enumerate() {
                let m = marf(if *kind == Kind::Key { 1 } else { 2 }, b"H264", at(i, card.video.len()), data);
                // Large frames arrive in pieces.
                for part in m.chunks(9000) {
                    ws.send_op(2, &iot(IOT_DATA, part))?;
                }
            }
        }
        Ok(act != Act::DropOnce)
    }

    pub fn card(count: i64) -> Arc<Card> {
        let clip = |i| Clip { start: 1_700_000_000 + i * 100, end: 1_700_000_004 + i * 100, kind: 2 };
        Arc::new(Card {
            clips: (0..count).map(|i| (clip(i), Act::Play)).collect(),
            video: vec![(Kind::Key, vec![1; 20_000]), (Kind::Delta, vec![2; 300])],
            audio: vec![vec![3; 100]],
            password: "secret".into(),
            played: Mutex::default(),
            ..Default::default()
        })
    }

    #[test]
    fn lists_and_plays_through_the_relay() {
        let card = card(250);
        let mut s = connect_to(&relay(card.clone()), "secret").unwrap();
        let all = s.search(0, 1_700_000_000, 1_700_086_399).unwrap();
        assert_eq!(all, card.clips.iter().map(|c| c.0).collect::<Vec<_>>());
        assert!(s.search(0, 1, 2).unwrap().is_empty());

        s.start_playback(0, all[1].start, all[1].end).unwrap();
        for second in 0..2 {
            for (kind, codec, size) in
                [(Kind::Audio, Codec::Aac, 100), (Kind::Key, Codec::H264, 20_000), (Kind::Delta, Codec::H264, 300)]
            {
                let f = s.playback_frame(Duration::from_secs(5)).unwrap().unwrap();
                assert_eq!((f.kind, f.codec, f.data.len()), (kind, codec, size));
                assert_eq!(f.ts / 1000, all[1].start as u64 + second);
            }
        }
        s.stop_playback().unwrap();
        assert!(s.playback_frame(Duration::from_millis(100)).unwrap().is_none());
    }

    #[test]
    fn relay_login_can_be_refused() {
        let e = connect_to(&relay(card(1)), "wrong").err().unwrap();
        assert!(e.is::<LoginRefused>(), "{e:#}");
    }

    #[test]
    fn relay_needs_a_real_certificate() {
        // Signed by itself, like anyone pretending to be CP Plus could do.
        let id = include_bytes!("../tests/fixtures/self-signed.p12");
        let tls = native_tls::TlsAcceptor::new(native_tls::Identity::from_pkcs12(id, "test").unwrap()).unwrap();
        let listener = TcpListener::bind("localhost:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || tls.accept(listener.accept().unwrap().0).is_ok());
        let e = Stream::open_public("localhost", port).err().unwrap();
        assert!(e.to_string().contains("secure connection"), "{e:#}");
    }
}
