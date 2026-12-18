//! Watchcord relay: the Discord side of Watchcord for the CMF Watch 3 Pro.
//!
//! The watch has no internet; FMC Companion on the phone forwards its HTTPS requests and gives back at most 2048
//! bytes. This relay holds the Discord session (REST plus the gateway, from the Wear OS Watchcord), keeps unread and
//! mention counts and recent messages, and answers each request with a small packed reply sealed under the pairing
//! code's key (`watchcord-wire`). The Discord token never leaves this machine.
//!
//! Run: `DISCORD_TOKEN=… watchcord-relay` (or put the token in `<data dir>/token`). It listens on
//! `WATCHCORD_ADDR` (default `127.0.0.1:8787`); put an HTTPS tunnel in front (README).
#[allow(dead_code)]
mod discord;
mod gateway;
mod net;
mod pack;

use discord::Client;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use watchcord_wire as wire;

/// Cached Discord data older than this is fetched again.
const STALE: Duration = Duration::from_secs(600);
/// A channel's messages are read from REST again after this, gateway or not.
const MESSAGES_STALE: Duration = Duration::from_secs(60);
const KEEP_MESSAGES: usize = 100;
const TYPING: Duration = Duration::from_secs(10);

struct Guild {
    at: Instant,
    rows: Vec<discord::ChanRow>,
    /// "#<channel id>" and "&<role id>" → name, for mentions in message text.
    names: HashMap<String, String>,
}

#[derive(Default)]
struct State {
    me: String,
    guilds: Vec<Value>,
    guilds_at: Option<Instant>,
    dms: Vec<Value>,
    dms_at: Option<Instant>,
    guild: HashMap<String, Guild>,
    /// channel id → guild id, for channels whose guild was listed.
    chan_guild: HashMap<String, String>,
    unread: HashSet<String>,
    mentions: HashMap<String, i32>,
    /// channel id → messages, oldest first, and when REST last filled them.
    messages: HashMap<String, (Instant, Vec<Value>, bool)>,
    typing: HashMap<String, (String, Instant)>,
    /// The channel the watch has open: its new messages aren't unread.
    open: Option<String>,
}

fn data_dir() -> PathBuf {
    std::env::var_os("WATCHCORD_DIR").map(PathBuf::from).unwrap_or_else(|| {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        home.join(".config/watchcord-relay")
    })
}

/// The pairing code, made once and kept next to the token.
fn pairing_code(dir: &std::path::Path) -> String {
    let path = dir.join("code");
    if let Ok(c) = std::fs::read_to_string(&path) {
        if wire::key_from_code(c.trim().as_bytes()).is_some() {
            return c.trim().to_string();
        }
    }
    let mut raw = [0u8; wire::CODE_LEN];
    getrandom::fill(&mut raw).expect("no randomness");
    let code: String = raw
        .iter()
        .enumerate()
        .flat_map(|(i, b)| {
            let c = wire::CODE_ALPHABET[(b & 31) as usize] as char;
            (i > 0 && i % 4 == 0).then_some('-').into_iter().chain([c])
        })
        .collect();
    std::fs::write(&path, &code).expect("can't write the pairing code");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    code
}

fn unix_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// Refuses replays: a counter seen before, or one whose second is far from now.
struct Replay {
    seen: HashSet<u64>,
    order: VecDeque<u64>,
}

impl Replay {
    fn fresh(&mut self, ctr: u64, now_s: u64) -> bool {
        if (ctr >> 16).abs_diff(now_s) > wire::WINDOW_S || !self.seen.insert(ctr) {
            return false;
        }
        self.order.push_back(ctr);
        if self.order.len() > 4096 {
            self.seen.remove(&self.order.pop_front().unwrap());
        }
        true
    }
}

struct Relay {
    client: Client,
    state: Arc<Mutex<State>>,
    gateway: std::sync::mpsc::Sender<Value>,
}

type Answer = Result<Vec<u8>, String>;

impl Relay {
    fn guilds(&self) -> Result<Vec<Value>, String> {
        {
            let s = self.state.lock().unwrap();
            if s.guilds_at.is_some_and(|t| t.elapsed() < STALE) {
                return Ok(s.guilds.clone());
            }
        }
        let g = self.client.get("/users/@me/guilds")?.as_array().cloned().unwrap_or_default();
        let mut s = self.state.lock().unwrap();
        s.guilds = g.clone();
        s.guilds_at = Some(Instant::now());
        Ok(g)
    }

    fn dms(&self) -> Result<Vec<Value>, String> {
        {
            let s = self.state.lock().unwrap();
            if s.dms_at.is_some_and(|t| t.elapsed() < STALE) {
                return Ok(s.dms.clone());
            }
        }
        let mut d = self.client.get("/users/@me/channels")?.as_array().cloned().unwrap_or_default();
        // newest conversation first, as Discord lists them
        d.sort_by_key(|c| std::cmp::Reverse(discord::snowflake(&c["last_message_id"])));
        let mut s = self.state.lock().unwrap();
        s.dms = d.clone();
        s.dms_at = Some(Instant::now());
        Ok(d)
    }

    /// A guild's visible channels and its names, fetched like the Wear OS app does (channels, roles, my member).
    fn guild(&self, id: &str) -> Result<(), String> {
        if self.state.lock().unwrap().guild.get(id).is_some_and(|g| g.at.elapsed() < STALE) {
            return Ok(());
        }
        let chans = self.client.get(&format!("/guilds/{id}/channels"))?.as_array().cloned().unwrap_or_default();
        let roles = self.client.get(&format!("/guilds/{id}/roles")).unwrap_or(json!([])).as_array().cloned().unwrap_or_default();
        let member = self.client.get(&format!("/users/@me/guilds/{id}/member")).unwrap_or(json!({}));
        let my_roles: Vec<String> =
            member["roles"].as_array().into_iter().flatten().filter_map(|r| r.as_str().map(String::from)).collect();
        let me = self.state.lock().unwrap().me.clone();
        let owner = self.guilds()?.iter().any(|g| g["id"] == id && g["owner"] == true);
        let rows = discord::channel_rows(&chans, |c| discord::can_view(c, id, &me, &my_roles, &roles, owner));
        let mut names = HashMap::new();
        for c in &chans {
            names.insert(format!("#{}", c["id"].as_str().unwrap_or("")), c["name"].as_str().unwrap_or("").to_string());
        }
        for r in &roles {
            names.insert(format!("&{}", r["id"].as_str().unwrap_or("")), r["name"].as_str().unwrap_or("").to_string());
        }
        let mut s = self.state.lock().unwrap();
        for r in rows.iter().filter(|r| r.kind != 0) {
            s.chan_guild.insert(r.id.clone(), id.to_string());
        }
        s.guild.insert(id.to_string(), Guild { at: Instant::now(), rows, names });
        Ok(())
    }

    fn home(&self) -> Answer {
        let guilds = self.guilds()?;
        let dms = self.dms()?;
        let s = self.state.lock().unwrap();
        let dm_ids: Vec<&str> = dms.iter().filter_map(|c| c["id"].as_str()).collect();
        let dm_mentions: i32 = dm_ids.iter().map(|id| s.mentions.get(*id).copied().unwrap_or(0)).sum();
        let dm_unread = dm_ids.iter().filter(|id| s.unread.contains(**id)).count();
        let rows: Vec<pack::Row> = guilds
            .iter()
            .map(|g| {
                let id = g["id"].as_str().unwrap_or("");
                pack::Row {
                    id: discord::snowflake(&g["id"]),
                    kind: 0,
                    unread: s.unread.contains(id),
                    mentions: s.mentions.get(id).copied().unwrap_or(0),
                    name: g["name"].as_str().unwrap_or("?").to_string(),
                }
            })
            .collect();
        Ok(pack::home(dm_mentions, dm_unread, &rows))
    }

    fn channels(&self, guild: u64) -> Answer {
        let id = guild.to_string();
        self.guild(&id)?;
        let s = self.state.lock().unwrap();
        let rows: Vec<pack::Row> = s.guild[&id]
            .rows
            .iter()
            .map(|r| pack::Row {
                id: r.id.parse().unwrap_or(0),
                kind: r.kind as u8,
                unread: s.unread.contains(&r.id),
                mentions: s.mentions.get(&r.id).copied().unwrap_or(0),
                name: r.name.clone(),
            })
            .collect();
        Ok(pack::channels(&rows))
    }

    fn dm_list(&self) -> Answer {
        let dms = self.dms()?;
        let s = self.state.lock().unwrap();
        let rows: Vec<pack::Row> = dms
            .iter()
            .map(|c| {
                let id = c["id"].as_str().unwrap_or("");
                pack::Row {
                    id: discord::snowflake(&c["id"]),
                    kind: 0,
                    unread: s.unread.contains(id),
                    mentions: s.mentions.get(id).copied().unwrap_or(0),
                    name: discord::dm_name(c),
                }
            })
            .collect();
        Ok(pack::dms(&rows))
    }

    fn messages(&self, channel: u64, before: u64) -> Answer {
        let cid = channel.to_string();
        let gid = self.state.lock().unwrap().chan_guild.get(&cid).cloned();
        if let Some(g) = &gid {
            self.guild(g)?;
        }
        let page: Vec<Value>;
        let more: bool;
        if before == 0 {
            let cached = self.state.lock().unwrap().messages.get(&cid).filter(|m| m.0.elapsed() < MESSAGES_STALE).map(|m| (m.1.clone(), m.2));
            (page, more) = match cached {
                Some(c) => c,
                None => {
                    let mut got = self.client.get(&format!("/channels/{cid}/messages?limit=50"))?.as_array().cloned().unwrap_or_default();
                    got.reverse();
                    let full = got.len() == 50;
                    self.state.lock().unwrap().messages.insert(cid.clone(), (Instant::now(), got.clone(), full));
                    // large guilds only send live events for channels someone subscribed to
                    if let Some(g) = &gid {
                        let _ = self.gateway.send(gateway::subscribe(g, &cid));
                    }
                    (got, full)
                }
            };
            self.mark_read(&cid, gid.as_deref(), page.last());
        } else {
            let mut got = self.client.get(&format!("/channels/{cid}/messages?limit=50&before={before}"))?.as_array().cloned().unwrap_or_default();
            got.reverse();
            more = got.len() == 50;
            page = got;
        }
        let s = self.state.lock().unwrap();
        let names = gid.as_ref().and_then(|g| s.guild.get(g)).map(|g| g.names.clone()).unwrap_or_default();
        let typing = s.typing.get(&cid).filter(|t| t.1.elapsed() < TYPING).map(|t| t.0.clone()).unwrap_or_default();
        Ok(pack::messages(&page, more, &typing, &s.me, &names))
    }

    /// The watch opened the channel: it is read, here and (like the Wear OS app) on Discord.
    fn mark_read(&self, cid: &str, gid: Option<&str>, last: Option<&Value>) {
        let mut s = self.state.lock().unwrap();
        s.open = Some(cid.to_string());
        let was = s.unread.remove(cid);
        let cleared = s.mentions.remove(cid).unwrap_or(0);
        if let Some(g) = gid {
            if let Some(m) = s.mentions.get_mut(g) {
                *m = (*m - cleared).max(0);
            }
            let rows = s.guild.get(g).map(|g| g.rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>()).unwrap_or_default();
            if !rows.iter().any(|r| s.unread.contains(r)) {
                s.unread.remove(g);
            }
        }
        if let (true, Some(last)) = (was, last.and_then(|m| m["id"].as_str())) {
            let path = format!("/channels/{cid}/messages/{last}/ack");
            let c = Client::new(self.client.token().to_string());
            std::thread::spawn(move || c.post(&path, json!({"token": null})));
        }
    }

    fn send(&self, channel: u64, text: &[u8]) -> Answer {
        let text = std::str::from_utf8(text).map_err(|_| "Bad text".to_string())?.trim();
        if text.is_empty() || text.chars().count() > 2000 {
            return Err("Empty or too long".into());
        }
        let m = self.client.post(&format!("/channels/{channel}/messages"), discord::send_body(text))?;
        self.on_message(&m, true);
        Ok(discord::snowflake(&m["id"]).to_le_bytes().to_vec())
    }

    fn answer(&self, op: u8, args: &[u8]) -> Answer {
        let mut r = wire::Reader::new(args);
        match op {
            wire::OP_HOME => self.home(),
            wire::OP_DMS => self.dm_list(),
            wire::OP_CHANNELS => self.channels(r.u64().ok_or("Bad request")?),
            wire::OP_MESSAGES => {
                let channel = r.u64().ok_or("Bad request")?;
                self.messages(channel, r.u64().ok_or("Bad request")?)
            }
            wire::OP_SEND => self.send(r.u64().ok_or("Bad request")?, &args[8..]),
            _ => Err("Update the relay".into()),
        }
    }

    /// A new message, from the gateway or our own send.
    fn on_message(&self, d: &Value, mine: bool) {
        let cid = d["channel_id"].as_str().unwrap_or("").to_string();
        let mut s = self.state.lock().unwrap();
        if let Some((_, list, _)) = s.messages.get_mut(&cid) {
            if !list.iter().any(|m| m["id"] == d["id"]) {
                list.push(d.clone());
                let over = list.len().saturating_sub(KEEP_MESSAGES);
                list.drain(..over);
            }
        }
        s.typing.remove(&cid);
        if mine || d["author"]["id"] == s.me.as_str() || s.open.as_deref() == Some(&cid) {
            return;
        }
        let gid = d["guild_id"].as_str().map(String::from);
        let ping = gid.is_none() || discord::mentions_me(d, &s.me);
        s.unread.insert(cid.clone());
        if let Some(g) = &gid {
            s.unread.insert(g.clone());
        }
        if ping {
            *s.mentions.entry(cid).or_default() += 1;
            if let Some(g) = gid {
                *s.mentions.entry(g).or_default() += 1;
            }
        }
    }

    fn on_event(&self, t: &str, d: Value) {
        match t {
            "MESSAGE_CREATE" => self.on_message(&d, false),
            "MESSAGE_UPDATE" | "MESSAGE_DELETE" => {
                let mut s = self.state.lock().unwrap();
                let Some((_, list, _)) = s.messages.get_mut(d["channel_id"].as_str().unwrap_or("")) else { return };
                let Some(i) = list.iter().position(|m| m["id"] == d["id"]) else { return };
                if t == "MESSAGE_DELETE" {
                    list.remove(i);
                } else if let (Some(old), Some(new)) = (list[i].as_object_mut(), d.as_object()) {
                    old.extend(new.clone()); // an update carries only what changed
                }
            }
            "TYPING_START" => {
                let mut s = self.state.lock().unwrap();
                if d["user_id"] == s.me.as_str() {
                    return;
                }
                let cid = d["channel_id"].as_str().unwrap_or("").to_string();
                let name = if d["member"]["user"].is_object() {
                    d["member"]["nick"].as_str().map(String::from).unwrap_or_else(|| discord::display_name(&d["member"]["user"]))
                } else {
                    // a DM: the name from its recipients
                    s.dms
                        .iter()
                        .flat_map(|c| c["recipients"].as_array().cloned().unwrap_or_default())
                        .find(|u| u["id"] == d["user_id"])
                        .map(|u| discord::display_name(&u))
                        .unwrap_or_else(|| "Someone".into())
                };
                s.typing.insert(cid, (name, Instant::now()));
            }
            "CHANNEL_CREATE" => self.state.lock().unwrap().dms_at = None,
            _ => {}
        }
    }
}

fn main() {
    #[allow(deprecated)] // the provider the Wear OS app uses; same TLS stack
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = data_dir();
    std::fs::create_dir_all(&dir).expect("can't create the data dir");
    let token = std::env::var("DISCORD_TOKEN")
        .ok()
        .or_else(|| std::fs::read_to_string(dir.join("token")).ok())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| {
            eprintln!("No Discord token: set DISCORD_TOKEN or write it to {}", dir.join("token").display());
            std::process::exit(2);
        });
    let code = pairing_code(&dir);
    let key = wire::key_from_code(code.as_bytes()).unwrap();

    let client = Client::new(token.clone());
    let me = match client.get("/users/@me") {
        Ok(u) => u,
        Err(e) => {
            eprintln!("Discord refused the token: {e}");
            std::process::exit(2);
        }
    };
    let state = Arc::new(Mutex::new(State { me: me["id"].as_str().unwrap_or("").to_string(), ..Default::default() }));

    let relay = Arc::new_cyclic(|weak: &std::sync::Weak<Relay>| {
        let w = weak.clone();
        let gateway = gateway::spawn(
            token,
            move |t, d| {
                if let Some(r) = w.upgrade() {
                    r.on_event(t, d);
                }
            },
            |_| {
                eprintln!("Discord logged the token out; update it and restart.");
                std::process::exit(3);
            },
        );
        Relay { client, state, gateway }
    });

    let addr = std::env::var("WATCHCORD_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".into());
    let server = tiny_http::Server::http(&addr).expect("can't listen");
    println!("Watchcord relay for {} on http://{addr}/w", discord::display_name(&me));
    println!("Pairing code (type it on the watch): {code}");

    let mut replay = Replay { seen: HashSet::new(), order: VecDeque::new() };
    let mut replies: HashMap<u64, Vec<u8>> = HashMap::new();
    let mut reply_order = VecDeque::new();
    for mut req in server.incoming_requests() {
        let mut body = Vec::new();
        let ok_shape = *req.method() == tiny_http::Method::Post && req.url() == "/w";
        let _ = req.as_reader().take(4096).read_to_end(&mut body);
        let opened = if ok_shape { wire::open_request(&key, &mut body) } else { None };
        let Some((ctr, op, args)) = opened else {
            // a wrong code or a stranger: no hint what went wrong
            let _ = req.respond(tiny_http::Response::empty(403));
            continue;
        };
        // the phone retries a request it got no answer for: the same reply again, never a second send
        if let Some(b) = replies.get(&ctr) {
            let _ = req.respond(tiny_http::Response::from_data(b.clone()));
            continue;
        }
        let (status, payload) = if !replay.fresh(ctr, unix_s()) {
            (wire::ERR, b"Watch clock is off".to_vec())
        } else {
            match relay.answer(op, args) {
                Ok(p) => (wire::OK, p),
                Err(e) if e == discord::UNAUTHORIZED => (wire::ERR, b"Token rejected".to_vec()),
                Err(e) => (wire::ERR, pack::cut(&e, 60).as_bytes().to_vec()),
            }
        };
        let mut out = vec![0u8; wire::BODY_MAX];
        let n = wire::reply(&key, ctr, status, &payload, &mut out).expect("pack keeps under the limit");
        out.truncate(n);
        replies.insert(ctr, out.clone());
        reply_order.push_back(ctr);
        if reply_order.len() > 64 {
            replies.remove(&reply_order.pop_front().unwrap());
        }
        let _ = req.respond(tiny_http::Response::from_data(out).with_header(
            "Content-Type: application/octet-stream".parse::<tiny_http::Header>().unwrap(),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replays_are_refused() {
        let mut r = Replay { seen: HashSet::new(), order: VecDeque::new() };
        let now = 1_800_000_000;
        assert!(r.fresh(now << 16 | 1, now));
        assert!(!r.fresh(now << 16 | 1, now)); // the same request again
        assert!(r.fresh(now << 16 | 2, now));
        assert!(!r.fresh((now - wire::WINDOW_S - 1) << 16, now)); // too old
    }

    #[test]
    fn pairing_codes_decode() {
        let dir = std::env::temp_dir().join(format!("wc-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let c = pairing_code(&dir);
        assert_eq!(c.len(), 24); // 20 + 4 dashes
        assert!(wire::key_from_code(c.as_bytes()).is_some());
        assert_eq!(pairing_code(&dir), c); // kept
        std::fs::remove_dir_all(dir).unwrap();
    }
}
