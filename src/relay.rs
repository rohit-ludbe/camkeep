//! Finds the way to a camera through CP Plus's servers, like their web player does.
//!
//! The camera keeps a connection open to CP Plus, so this works without any open
//! port at home. The video passes through CP Plus's relay.

use crate::kp2p::{Session, Way};
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::Ipv4Addr;
use std::time::Duration;

/// Everything here must stay inside CP Plus's own domain, so that a bad reply
/// can't send the camera's secret somewhere else.
const DOMAIN: &str = "cppluscloud.com";

/// Fixed texts from CP Plus's public web player.
const SEEK_SALT: &str = "6_b!U5d2VWsvi%yq";
const LOGIN_SALTS: [&str; 2] = ["quhX9w,OTQNd.kj#", "-6j7.@3yHo7qIprG"];
const ALPHABET: &[u8; 65] = b"fmY1VABKnuLDNM0+Zjdl7vocwi8bk2xCO4=PReFQ9TsXq3WJ6aryEHzSG5IgUph/t";

// No Debug here, so the secret can't end up in a log by accident.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub name: String,
    product: String,
    id: String,
    secret: String,
    user: String,
    server: String,
}

impl Device {
    /// Names the camera without giving away its ID.
    pub fn key(&self) -> String {
        md5_hex(&format!("camkeep {}", self.id))[..8].to_string()
    }

    /// Reads the `getDeviceList` reply of web.ezyliv.com, as copied from the browser. Never empty.
    pub fn all_from_site(text: &str) -> Result<Vec<Self>> {
        const WRONG: &str = "That isn't the getDeviceList reply. Copy its whole response and try again";
        let reply: Value = serde_json::from_str(text.trim()).map_err(|_| anyhow!(WRONG))?;
        let data = match &reply["data"] {
            Value::String(s) => serde_json::from_str(&unscramble(s).context(WRONG)?).map_err(|_| anyhow!(WRONG))?,
            other => other.clone(),
        };
        let list = data["list"].as_array().context(WRONG)?;
        let text = |v: &Value| v.as_str().unwrap_or_default().trim().to_string();
        let found = list.iter().filter_map(|d| {
            let p = &d["deviceParams"];
            let server = text(&d["ngwDomain"]);
            let server = server.rsplit("://").next().unwrap_or_default().split([':', '/']).next().unwrap_or_default();
            let device = Self {
                name: Some(text(&d["nickname"])).filter(|n| !n.is_empty()).unwrap_or_else(|| "Camera".into()),
                product: text(&p["productId"]),
                id: text(&p["deviceUuid"]),
                secret: text(&p["deviceSecret"]),
                user: Some(text(&d["deviceUser"])).filter(|u| !u.is_empty()).unwrap_or_else(|| "admin".into()),
                server: if server.is_empty() { format!("ngw-api.{DOMAIN}") } else { server.to_string() },
            };
            (!device.product.is_empty() && !device.id.is_empty() && !device.secret.is_empty()).then_some(device)
        });
        let found: Vec<Self> = found.collect();
        if found.is_empty() {
            bail!("That reply has no camera with the details Camkeep needs");
        }
        if !found.iter().all(|d| ours(&d.server)) {
            bail!("That reply names a server outside {DOMAIN}, so it was not saved");
        }
        Ok(found)
    }

    pub fn connect(&self) -> Result<Session> {
        Session::connect_via(&self.seek()?, &self.user, &self.password())
    }

    /// The camera's password follows from its other details.
    fn password(&self) -> String {
        let [a, b] = LOGIN_SALTS;
        md5_hex(&format!("{}{a}{}{b}{}", self.product, self.id, self.secret))[8..24].to_string()
    }

    /// Asks CP Plus where to meet the camera.
    fn seek(&self) -> Result<Way> {
        if !ours(&self.server) {
            bail!("the saved server isn't CP Plus's");
        }
        let trace = rand::random_range(0..10_000_000u32);
        let time = chrono::Utc::now().timestamp();
        let body = json!({
            "chCount": 1,
            "deviceId": self.id,
            "deviceSecret": self.secret,
            "extNum": 4,
            "timestamp": time,
            "productId": self.product,
            "traceId": trace,
            "sign": self.sign(time, trace),
        });
        let tls = ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).build();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .https_only(true)
            // A redirect would send the secret along.
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(20)))
            .build()
            .into();
        let mut res = agent
            .post(format!("https://{}/Kp2pClientApi/seek", self.server))
            .header("Content-Type", "application/json")
            .send(body.to_string())
            .context("can't reach CP Plus")?;
        if !res.status().is_success() {
            bail!("CP Plus answered with an error ({})", res.status().as_u16());
        }
        let text = res.body_mut().read_to_string().context("can't read CP Plus's answer")?;
        way(&serde_json::from_str(&text).context("CP Plus sent an answer Camkeep doesn't understand")?, &self.id)
    }

    fn sign(&self, time: i64, trace: u32) -> String {
        let text = format!(
            "chCount=1deviceId={}deviceSecret={}extNum=4productId={}timestamp={time}traceId={trace}{SEEK_SALT}",
            self.id, self.secret, self.product
        );
        md5_hex(&text.to_uppercase())
    }
}

fn ours(host: &str) -> bool {
    let plain = host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    plain && (host == DOMAIN || host.ends_with(&format!(".{DOMAIN}")))
}

fn way(reply: &Value, uid: &str) -> Result<Way> {
    let number = |v: &Value| v.as_u64().or_else(|| v.as_str()?.trim().parse().ok());
    if number(&reply["ack"]) != Some(200) {
        let why: String = reply["msg"].as_str().unwrap_or_default().chars().take(120).collect();
        bail!("CP Plus didn't accept the camera's details: {why} (code {})", number(&reply["ack"]).unwrap_or(0));
    }
    let d = &reply["data"];
    // An empty address: the camera isn't connected to CP Plus at the moment.
    if d["p2p"]["ipv4"].as_str() == Some("0.0.0.0") {
        bail!("CP Plus can't reach the camera right now");
    }
    let find = || {
        let ip: Ipv4Addr = d["p2p"]["ipv4"].as_str()?.parse().ok()?;
        let domain = |v: &Value| v.as_str().map(|s| s.trim_start_matches('.').to_string()).filter(|s| ours(s));
        // Keys are 32 bits wide; a server may write large ones as negative numbers.
        let key = |v: &Value| number(v).map(|n| n as u32).or_else(|| v.as_i64().map(|n| n as u32));
        Some(Way {
            host: format!("{}.{}", ip.to_string().replace('.', "-"), domain(&d["domainSuff"]["p2p"])?),
            port: u16::try_from(number(&d["p2p"]["sslPort"])?).ok()?,
            key: key(&d["conv"]["p2p"])?,
            relay_key: key(&d["conv"]["middle"])?,
            relay_domain: domain(&d["domainSuff"]["middle"])?,
            sid: key(&d["conv"]["ext"][3])?,
            uid: uid.to_string(),
        })
    };
    find().context("CP Plus sent an answer Camkeep doesn't understand")
}

fn md5_hex(text: &str) -> String {
    Md5::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// Undoes the site's scrambling: two digits for the key's length, the key, then the text.
fn unscramble(s: &str) -> Option<String> {
    let place = |c: u8| ALPHABET.iter().position(|&a| a == c);
    let places = |s: &[u8]| s.iter().map(|&c| place(c)).collect::<Option<Vec<_>>>();
    let len: usize = s.get(..2)?.parse().ok()?;
    let key = places(s.get(2..2 + len)?.as_bytes())?;
    let text = places(s.get(2 + len..)?.as_bytes())?;
    let width = key.len().min(32);
    if width == 0 {
        return None;
    }
    let out: Vec<u8> = (text.iter().enumerate())
        .map(|(i, &c)| {
            let (row, col) = (i / width, i % width);
            // From the third row on, the text two rows up takes the key's place.
            let other = if row > 1 { text[(row - 2) * width + col] } else { key[col] };
            let n = if row / 2 == 0 { c + 130 - other - key[col] } else { c + other + key[col] };
            ALPHABET[n % 65]
        })
        .collect();
    String::from_utf8(base64::engine::general_purpose::STANDARD.decode(out).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Made with the site's own functions and a made-up camera.
    const REPLY: &str = "10k3yForTestkDlHkM2cN+EEuh8qmSC6RL4FC5HHVAGzkC2IZ/ZXjmrdpV6gcQIruvKAmC3yJf6d9Rfgbkh+ThDuiXhw6eH=EOU6l8HH6ZK++xaTG8OzmaTVbC0Pz96sRXXHGUggVvTmzRgVXH0SVzyLV8IOh3TLBZi9g9VHF7aAc9U7MUx5NMEO4/8EpQvwxcP1Oa/92=VZQWQHWOBFckI6wsCdKn72rNySgQ4wZvi7PlApORGZp9Q0XdYkeskOnQorGV+F";

    fn device() -> Device {
        Device::all_from_site(&json!({"ack": "200", "msg": "ok", "data": REPLY}).to_string()).unwrap().remove(0)
    }

    #[test]
    fn reads_the_site_reply() {
        let d = device();
        assert_eq!((d.name.as_str(), d.user.as_str(), d.server.as_str()), ("Porch", "admin", "ngw-api.cppluscloud.com"));
        assert_eq!((d.product.as_str(), d.id.as_str(), d.secret.as_str()), ("PROD01", "uuid-000111", "s3cret"));
    }

    #[test]
    fn signs_like_the_site() {
        let d = device();
        assert_eq!(d.sign(1_700_000_000, 12345), "9495e0c4e09bc4d8099f754538f36355");
        assert_eq!(d.password(), "a40ae249ec7e259d");
    }

    #[test]
    fn refuses_other_replies() {
        for bad in ["", "hello", "{}", r#"{"data":"zz"}"#, r#"{"data":"10short"}"#, r#"{"data":{"list":[]}}"#] {
            assert!(Device::all_from_site(bad).is_err(), "{bad}");
        }
        let with = |server: &str| {
            json!({"data": {"list": [{"ngwDomain": server,
                "deviceParams": {"productId": "p", "deviceUuid": "u", "deviceSecret": "top-secret"}}]}})
            .to_string()
        };
        assert!(Device::all_from_site(&with("https://ngw-api.cppluscloud.com:443")).is_ok());
        for bad in ["https://evil.example", "https://cppluscloud.com.evil.example", "https://evilcppluscloud.com"] {
            let e = Device::all_from_site(&with(bad)).err().unwrap().to_string();
            assert!(!e.contains("top-secret"), "{e}");
        }
    }

    #[test]
    fn reads_the_way_to_the_relay() {
        let mut r = json!({"ack": "200", "data": {
            "p2p": {"ipv4": "10.1.2.3", "sslPort": "19001"},
            "conv": {"p2p": "11", "middle": 22, "ext": [1, 2, 3, "44"]},
            "domainSuff": {"p2p": "cppluscloud.com", "middle": "cppluscloud.com"}}});
        let w = way(&r, "u").unwrap();
        assert_eq!((w.host.as_str(), w.port), ("10-1-2-3.cppluscloud.com", 19001));
        assert_eq!((w.key, w.relay_key, w.sid), (11, 22, 44));
        r["data"]["domainSuff"]["middle"] = "evil.example".into();
        assert!(way(&r, "u").is_err());
        assert!(way(&json!({"ack": "401", "msg": "no"}), "u").is_err());
    }
}
