//! A small MPEG-TS writer. It gives camera frames real timestamps, so ffmpeg
//! can decode, record and convert them with the right speed and sound.

use crate::kp2p::{Codec, Frame, Kind};

const PMT_PID: u16 = 0x1000;
const VIDEO_PID: u16 = 0x100;
const AUDIO_PID: u16 = 0x101;

/// Turns camera timestamps into a steady clock that starts at zero.
#[derive(Default)]
pub struct Clock {
    last_raw: Option<u64>,
    now: u64,
}

impl Clock {
    pub fn video(&mut self, f: &Frame) -> u64 {
        let nominal = 1000 / u64::from(if f.fps == 0 { 15 } else { f.fps.min(60) });
        if let Some(last) = self.last_raw {
            // Missing, frozen or jumping timestamps fall back to the frame rate.
            self.now += match f.ts.wrapping_sub(last) {
                d @ 1..=5000 => d,
                _ => nominal,
            };
        }
        self.last_raw = Some(f.ts);
        self.now
    }

    pub fn audio(&self, f: &Frame) -> u64 {
        let delta = f.ts as i64 - self.last_raw.unwrap_or(f.ts) as i64;
        if delta.abs() <= 3000 { self.now.saturating_add_signed(delta) } else { self.now }
    }

    pub fn millis(&self) -> u64 {
        self.now
    }
}

pub struct Muxer {
    codec: Codec,
    counters: [u8; 4],
    /// Sound that fits in this container was written.
    pub sound: bool,
}

impl Muxer {
    pub fn new(codec: Codec) -> Self {
        Self { codec, counters: [0; 4], sound: false }
    }

    pub fn write(&mut self, f: &Frame, ms: u64, out: &mut Vec<u8>) {
        match f.kind {
            Kind::Audio => {
                // Only AAC with its own headers fits in this container.
                if f.codec == Codec::Aac && f.data.len() > 7 && f.data[0] == 0xff && f.data[1] & 0xf0 == 0xf0 {
                    self.sound = true;
                    self.pes(AUDIO_PID, 0xC0, &f.data, ms, false, out);
                }
            }
            _ => {
                if f.kind == Kind::Key {
                    self.tables(out);
                }
                self.pes(VIDEO_PID, 0xE0, &f.data, ms, f.kind == Kind::Key, out);
            }
        }
    }

    fn counter(&mut self, pid: u16) -> u8 {
        let c = &mut self.counters[match pid {
            0 => 0,
            PMT_PID => 1,
            VIDEO_PID => 2,
            _ => 3,
        }];
        let v = *c;
        *c = (*c + 1) & 0x0f;
        v
    }

    fn tables(&mut self, out: &mut Vec<u8>) {
        let pat = [0x00, 0x01, 0xE0 | (PMT_PID >> 8) as u8, PMT_PID as u8];
        self.section(0, 0x00, &pat, out);
        let v = if self.codec == Codec::H264 { 0x1b } else { 0x24 };
        let pmt = [
            0xE0 | (VIDEO_PID >> 8) as u8, VIDEO_PID as u8, 0xF0, 0x00,
            v, 0xE0 | (VIDEO_PID >> 8) as u8, VIDEO_PID as u8, 0xF0, 0x00,
            0x0f, 0xE0 | (AUDIO_PID >> 8) as u8, AUDIO_PID as u8, 0xF0, 0x00,
        ];
        self.section(PMT_PID, 0x02, &pmt, out);
    }

    fn section(&mut self, pid: u16, table: u8, body: &[u8], out: &mut Vec<u8>) {
        let len = body.len() + 9;
        let mut s = vec![table, 0xB0 | (len >> 8) as u8, len as u8, 0x00, 0x01, 0xC1, 0x00, 0x00];
        s.extend_from_slice(body);
        s.extend_from_slice(&crc32(&s).to_be_bytes());
        let start = out.len();
        let cc = self.counter(pid);
        out.extend_from_slice(&[0x47, 0x40 | (pid >> 8) as u8, pid as u8, 0x10 | cc, 0x00]);
        out.extend_from_slice(&s);
        out.resize(start + 188, 0xff);
    }

    fn pes(&mut self, pid: u16, id: u8, data: &[u8], ms: u64, key: bool, out: &mut Vec<u8>) {
        let pts = ((ms + 1000) * 90) & 0x1_ffff_ffff;
        let len = if id == 0xE0 || data.len() + 8 > 0xffff { 0 } else { data.len() + 8 };
        let mut pes = vec![0, 0, 1, id, (len >> 8) as u8, len as u8, 0x80, 0x80, 5];
        pes.extend_from_slice(&[
            0x21 | ((pts >> 29) as u8 & 0x0e),
            (pts >> 22) as u8,
            0x01 | ((pts >> 14) as u8 & 0xfe),
            (pts >> 7) as u8,
            0x01 | ((pts << 1) as u8 & 0xfe),
        ]);
        pes.extend_from_slice(data);

        let mut first = true;
        let mut rest = &pes[..];
        while !rest.is_empty() {
            let mut adapt: Vec<u8> = Vec::new();
            if first && pid == VIDEO_PID {
                let pcr = pts.saturating_sub(9000); // 100 ms ahead of display
                adapt.extend_from_slice(&[
                    0x10 | if key { 0x40 } else { 0 },
                    (pcr >> 25) as u8, (pcr >> 17) as u8, (pcr >> 9) as u8, (pcr >> 1) as u8,
                    ((pcr << 7) as u8 & 0x80) | 0x7e, 0,
                ]);
            }
            let mut has_adapt = !adapt.is_empty();
            let room = 184 - if has_adapt { adapt.len() + 1 } else { 0 };
            let take = room.min(rest.len());
            let mut stuffing = room - take;
            if stuffing > 0 && !has_adapt {
                has_adapt = true;
                stuffing -= 1; // the length byte itself
                if stuffing > 0 {
                    adapt.push(0);
                    stuffing -= 1;
                }
            }
            let cc = self.counter(pid);
            out.extend_from_slice(&[
                0x47,
                if first { 0x40 } else { 0 } | (pid >> 8) as u8,
                pid as u8,
                if has_adapt { 0x30 } else { 0x10 } | cc,
            ]);
            if has_adapt {
                out.push((adapt.len() + stuffing) as u8);
                out.extend_from_slice(&adapt);
                out.resize(out.len() + stuffing, 0xff);
            }
            out.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            first = false;
        }
    }
}

fn crc32(data: &[u8]) -> u32 {
    data.iter().fold(0xffff_ffff, |mut c, &b| {
        c ^= u32::from(b) << 24;
        for _ in 0..8 {
            c = if c & 0x8000_0000 != 0 { (c << 1) ^ 0x04c1_1db7 } else { c << 1 };
        }
        c
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(kind: Kind, n: usize, ts: u64) -> Frame {
        Frame { codec: Codec::H265, kind, ts, fps: 25, data: vec![1; n] }
    }

    #[test]
    fn packets_are_always_188_bytes() {
        let mut m = Muxer::new(Codec::H265);
        for n in 1..800 {
            let mut out = Vec::new();
            m.write(&frame(if n % 2 == 0 { Kind::Key } else { Kind::Delta }, n, 0), n as u64, &mut out);
            assert_eq!(out.len() % 188, 0, "size {n}");
            assert!(out.chunks(188).all(|p| p[0] == 0x47), "size {n}");
        }
    }

    #[test]
    fn clock_survives_bad_timestamps() {
        let mut c = Clock::default();
        let t = |c: &mut Clock, ts| c.video(&frame(Kind::Delta, 1, ts));
        assert_eq!(t(&mut c, 1000), 0);
        assert_eq!(t(&mut c, 1050), 50);
        assert_eq!(t(&mut c, 1050), 90); // frozen
        assert_eq!(t(&mut c, 99_000_000), 130); // jump
        assert_eq!(t(&mut c, 5), 170); // backwards
    }
}
