//! Discord gateway: one thread, plain JSON, reconnects with backoff.
use crate::net;
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use tungstenite::Message;

const EVENTS: &[&str] = &[
    "MESSAGE_CREATE",
    "MESSAGE_UPDATE",
    "MESSAGE_DELETE",
    "MESSAGE_REACTION_ADD",
    "MESSAGE_REACTION_REMOVE",
    "TYPING_START",
    "CHANNEL_CREATE",
];

#[derive(Deserialize)]
struct Frame<'a> {
    op: u8,
    #[serde(default)]
    s: Option<u64>,
    #[serde(default)]
    t: Option<&'a str>,
    #[serde(borrow, default)]
    d: Option<&'a RawValue>,
}

pub enum End {
    /// Token rejected: stop and log out.
    LoggedOut,
}

/// Returns a sender for outgoing ops (e.g. guild subscriptions).
pub fn spawn(token: String, on_event: impl Fn(&str, Value) + Send + 'static, on_end: impl FnOnce(End) + Send + 'static) -> Sender<Value> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut backoff = 1;
        loop {
            match session(&token, &rx, &on_event) {
                Ok(()) => return on_end(End::LoggedOut),
                Err(e) if e == "closed" => return, // app dropped the sender
                Err(_) => {
                    std::thread::sleep(Duration::from_secs(backoff));
                    backoff = (backoff * 2).min(30);
                }
            }
        }
    });
    tx
}

fn session(token: &str, out: &Receiver<Value>, on_event: &impl Fn(&str, Value)) -> Result<(), String> {
    // shortcut: always re-identifies instead of resuming; fine for a watch, upgrade if Discord rate-limits identifies.
    let mut ws = net::connect("wss://gateway.discord.gg/?v=10&encoding=json", None)?;
    let mut seq: Option<u64> = None;
    let mut interval = Duration::from_secs(40);
    let mut next_beat = Instant::now() + interval;
    let mut acked = true;
    loop {
        loop {
            match out.try_recv() {
                Ok(op) => net::send(&mut ws, &op)?,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(_) => return Err("closed".into()),
            }
        }
        if Instant::now() >= next_beat {
            if !acked {
                return Err("heartbeat timeout".into());
            }
            net::send(&mut ws, &json!({"op": 1, "d": seq}))?;
            acked = false;
            next_beat = Instant::now() + interval;
        }
        let text = match net::read(&mut ws)? {
            None => continue,
            Some(Message::Text(t)) => t,
            Some(Message::Close(f)) => {
                let code: u16 = f.map(|f| f.code.into()).unwrap_or(0);
                return if code == 4004 { Ok(()) } else { Err(format!("closed {code}")) };
            }
            Some(_) => continue,
        };
        let f: Frame = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        if f.s.is_some() {
            seq = f.s;
        }
        match f.op {
            10 => {
                let d: Value = f.d.map(|d| serde_json::from_str(d.get()).unwrap_or_default()).unwrap_or_default();
                interval = Duration::from_millis(d["heartbeat_interval"].as_u64().unwrap_or(41250));
                next_beat = Instant::now() + interval.mul_f32(0.5);
                net::send(&mut ws, &identify(token))?;
            }
            11 => acked = true,
            1 => net::send(&mut ws, &json!({"op": 1, "d": seq}))?,
            7 => return Err("reconnect".into()),
            9 => {
                std::thread::sleep(Duration::from_secs(3));
                return Err("invalid session".into());
            }
            0 => {
                if let (Some(t), Some(d)) = (f.t, f.d) {
                    if EVENTS.contains(&t) {
                        if let Ok(v) = serde_json::from_str(d.get()) {
                            on_event(t, v);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn identify(token: &str) -> Value {
    json!({"op": 2, "d": {
        "token": token,
        "capabilities": 0,
        "properties": {"os": "Linux", "browser": "Chrome", "device": "", "system_locale": "en-US",
                       "browser_user_agent": crate::discord::UA, "browser_version": "131.0.0.0",
                       "os_version": "", "referrer": "", "referring_domain": "", "release_channel": "stable"},
        "presence": {"status": "unknown", "since": 0, "activities": [], "afk": false},
        "compress": false
    }})
}

/// Ask for live events of a channel in a (possibly large) guild.
pub fn subscribe(guild: &str, channel: &str) -> Value {
    json!({"op": 37, "d": {"subscriptions": {guild: {
        "typing": true, "activities": false, "threads": true, "channels": {channel: [[0, 99]]}
    }}}})
}
