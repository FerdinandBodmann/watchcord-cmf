//! Watchcord's state, without `Api`: what the relay sent, which request is out, and the sealed bodies.
//!
//! One relay request at a time ([`Req`]), each a `POST` through FMC Companion's `http.request` with a body sealed by
//! `watchcord-wire`. A request keeps its counter for every retry, and the relay answers a repeat with the same reply,
//! so a send the phone retried is never posted twice. A user's request waits in `next` while another is out; polls
//! (new messages every few seconds in a chat) are scheduled only when nothing else waits.
use companion_rpc as rpc;
use watchcord_wire as wire;

/// The relay's `/w` endpoint, set when the app is built (`WATCHCORD_RELAY=https://… make build APP=watchcord`).
#[cfg(not(test))]
pub const URL: &str = match option_env!("WATCHCORD_RELAY") {
    Some(u) => u,
    None => "",
};
#[cfg(test)]
pub const URL: &str = "https://relay.test/w";

pub fn url_ok() -> bool {
    URL.starts_with("https://") && URL.len() <= 120
}

pub const GUILDS: usize = 64;
pub const CHANS: usize = 64;
pub const DMS: usize = 40;
pub const MSGS: usize = 40;
pub const DRAFT_MAX: usize = 200;

pub const POLL_CHAT_MS: u32 = 4_000;
pub const POLL_LIST_MS: u32 = 20_000;
const ASK_AGAIN_MS: u32 = 10_000;
const RETRY_FAILED_MS: u32 = 15_000;
const LONGEST_MS: u32 = 30_000;
const PART_RETRY_MS: u32 = 100;
/// `api.send`'s "the outbox is full".
const EAGAIN: i32 = -11;

/// A string the relay sent, kept by value (no allocator).
#[derive(Clone, Copy)]
pub struct Str<const N: usize> {
    b: [u8; N],
    n: u8,
}

impl<const N: usize> Str<N> {
    pub const EMPTY: Self = Str { b: [0; N], n: 0 };
    /// `s` cut to `N` bytes at a character boundary.
    pub fn of(s: &str) -> Self {
        let mut n = s.len().min(N);
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        let mut b = [0; N];
        b[..n].copy_from_slice(&s.as_bytes()[..n]);
        Str { b, n: n as u8 }
    }
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.b[..self.n as usize]).unwrap_or("")
    }
}

pub type Name = Str<32>;
pub type Text = Str<255>;

/// A server, a DM or a channel row.
#[derive(Clone, Copy)]
pub struct Row {
    pub id: u64,
    pub kind: u8,
    pub unread: bool,
    pub mentions: u8,
    pub color: u16,
    pub name: Name,
}

impl Row {
    pub const EMPTY: Row = Row { id: 0, kind: 0, unread: false, mentions: 0, color: 0, name: Name::EMPTY };
}

#[derive(Clone, Copy)]
pub struct Msg {
    pub id: u64,
    pub unix: u32,
    pub flags: u8,
    pub color: u16,
    pub author: Name,
    pub text: Text,
}

impl Msg {
    pub const EMPTY: Msg = Msg { id: 0, unix: 0, flags: 0, color: 0, author: Name::EMPTY, text: Text::EMPTY };
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Req {
    Home,
    Dms,
    Channels(u64),
    Messages { channel: u64, before: u64 },
    /// The text is in [`Model::draft`].
    Send(u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Waiting,
    Ok,
    /// FMC Companion asked the user to allow the relay's host.
    Ask,
    Denied,
    /// The relay refused the seal: another pairing code.
    Unpaired,
    /// Network, HTTP or relay error; the reason is in [`Model::reason`].
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Got {
    Nothing,
    Changed,
    /// A send went through: back to the chat.
    Sent,
}

struct Body {
    buf: [u8; wire::BODY_MAX],
    head: Option<rpc::HttpHead>,
    end: usize,
    bad: bool,
}

impl Body {
    const fn new() -> Body {
        Body { buf: [0; wire::BODY_MAX], head: None, end: 0, bad: false }
    }
    fn clear(&mut self) {
        self.head = None;
        self.end = 0;
        self.bad = false;
    }
    /// Record `index` of `total`: the head, then the body in chunks of 121 bytes (as tech-news reads them).
    fn put(&mut self, index: u8, total: u8, record: &[u8]) {
        if index == 0 {
            self.head = rpc::HttpHead::decode(record);
            self.bad |= self.head.is_none();
            return;
        }
        let at = (index as usize - 1) * rpc::RECORD_MAX;
        let to = at + record.len();
        if (index + 1 < total && record.len() != rpc::RECORD_MAX) || record.len() > rpc::RECORD_MAX || to > wire::BODY_MAX {
            self.bad = true;
            return;
        }
        self.buf[at..to].copy_from_slice(record);
        self.end = self.end.max(to);
    }
}

pub struct Model {
    pub key: Option<[u8; wire::KEY]>,
    pub d: Data,
    pub draft: [u8; DRAFT_MAX],
    pub draft_len: usize,
    pub status: Status,
    pub reason: Name,

    call: rpc::Call,
    ids: u8,
    id: u8,
    seq: u16,
    /// The request out now, its counter, and the poll to run when idle.
    cur: Option<(Req, u64)>,
    next: Option<Req>,
    poll: Option<(Req, u32)>,
    part: u8,
    parts: u8,
    part_at: u32,
    sealed: [u8; rpc::JOINED_MAX],
    sealed_len: usize,
    out: [u8; rpc::JOINED_MAX],
    body: Body,
}

fn reached(now: u32, at: u32) -> bool {
    (now.wrapping_sub(at) as i32) >= 0
}

impl Model {
    pub const fn new() -> Model {
        Model {
            key: None,
            d: Data::new(),
            draft: [0; DRAFT_MAX],
            draft_len: 0,
            status: Status::Waiting,
            reason: Name::EMPTY,
            call: rpc::Call::new(LONGEST_MS),
            ids: 0,
            id: 0,
            seq: 0,
            cur: None,
            next: None,
            poll: None,
            part: u8::MAX,
            parts: 0,
            part_at: 0,
            sealed: [0; rpc::JOINED_MAX],
            sealed_len: 0,
            out: [0; rpc::JOINED_MAX],
            body: Body::new(),
        }
    }

    pub fn draft(&self) -> &str {
        core::str::from_utf8(&self.draft[..self.draft_len]).unwrap_or("")
    }

    /// Waiting for a phone that answers.
    pub fn busy(&self) -> bool {
        self.cur.is_some() && !self.call.silent()
    }

    pub fn silent(&self) -> bool {
        self.cur.is_some() && self.call.silent()
    }

    pub fn sending(&self) -> bool {
        matches!(self.cur, Some((Req::Send(_), _))) || matches!(self.next, Some(Req::Send(_)))
    }

    /// Ask for `r` as soon as the line is free; a newer ask replaces an older one still waiting (but never a send).
    pub fn ask(&mut self, r: Req, now: u32) {
        if self.cur.is_some_and(|c| c.0 == r) {
            return;
        }
        if !matches!(self.next, Some(Req::Send(_))) || matches!(r, Req::Send(_)) {
            self.next = Some(r);
        }
        if self.cur.is_none() || self.call.silent() && !matches!(self.cur, Some((Req::Send(_), _))) {
            // a silent phone: the new ask goes instead of the old one
            self.cur = None;
            self.call.now(now);
        }
    }

    /// What to ask again while a screen shows (`None`: nothing).
    pub fn set_poll(&mut self, r: Option<(Req, u32)>, now: u32) {
        self.poll = r;
        if self.cur.is_none() && self.next.is_none() {
            match r {
                Some((_, ms)) => self.call.after(now, ms),
                None => self.call.stop(),
            }
        }
    }

    /// Stop asking (PAUSE): an open request is dropped, a send is kept for RESUME.
    pub fn pause(&mut self) {
        if let Some((Req::Send(c), _)) = self.cur {
            self.next = Some(Req::Send(c));
        }
        self.cur = None;
        self.call.stop();
    }

    pub fn resume(&mut self, now: u32) {
        if self.next.is_some() || self.poll.is_some() {
            self.call.now(now);
        }
    }

    fn ctr(&mut self, utc_s: u64) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        utc_s << 16 | self.seq as u64
    }

    /// Seal `r` into `sealed`; `false` if it can't go (no key, no URL).
    fn seal(&mut self, r: Req, ctr: u64) -> bool {
        let Some(key) = self.key else { return false };
        let mut args = [0u8; 8 + 8 + DRAFT_MAX];
        let (op, n) = match r {
            Req::Home => (wire::OP_HOME, 0),
            Req::Dms => (wire::OP_DMS, 0),
            Req::Channels(g) => {
                args[..8].copy_from_slice(&g.to_le_bytes());
                (wire::OP_CHANNELS, 8)
            }
            Req::Messages { channel, before } => {
                args[..8].copy_from_slice(&channel.to_le_bytes());
                args[8..16].copy_from_slice(&before.to_le_bytes());
                (wire::OP_MESSAGES, 16)
            }
            Req::Send(c) => {
                args[..8].copy_from_slice(&c.to_le_bytes());
                args[8..8 + self.draft_len].copy_from_slice(&self.draft[..self.draft_len]);
                (wire::OP_SEND, 8 + self.draft_len)
            }
        };
        match wire::request(&key, ctr, op, &args[..n], &mut self.sealed) {
            Some(len) if url_ok() && 2 + URL.len() + len <= rpc::JOINED_MAX => {
                self.sealed_len = len;
                true
            }
            _ => false,
        }
    }

    /// The next message to send now, if one is due. Tell [`Model::sent`] what `api.send` said.
    pub fn poll(&mut self, now: u32, utc_s: u64) -> Option<rpc::Msg> {
        if let Some(id) = self.call.due(now, &mut self.ids) {
            if self.cur.is_none() {
                let r = match self.next.take() {
                    Some(r) => r,
                    None => self.poll?.0,
                };
                let ctr = self.ctr(utc_s);
                if !self.seal(r, ctr) {
                    self.call.stop();
                    return None;
                }
                self.cur = Some((r, ctr));
            }
            self.id = id;
            self.part = 0;
            self.part_at = now;
            self.body.clear();
            self.parts = rpc::http_request(id, rpc::http::POST, URL, &self.sealed[..self.sealed_len], &mut self.out).map_or(0, |p| p.total());
        }
        if self.cur.is_none() || self.part >= self.parts || !reached(now, self.part_at) {
            return None;
        }
        let k = self.part as usize;
        rpc::http_request(self.id, rpc::http::POST, URL, &self.sealed[..self.sealed_len], &mut self.out)?.nth(k)
    }

    pub fn sent(&mut self, r: i32, now: u32) {
        if r >= 0 {
            self.part = self.part.saturating_add(1);
        } else if r == EAGAIN {
            self.part_at = now.wrapping_add(PART_RETRY_MS);
        } else {
            self.part = u8::MAX; // no phone: the call's timer asks again
        }
    }

    pub fn wait(&self, now: u32) -> u32 {
        let w = self.call.wait(now);
        if self.cur.is_some() && self.part < self.parts { w.min((self.part_at.wrapping_sub(now) as i32).max(0) as u32) } else { w }
    }

    /// After an answer: the waiting ask, else the screen's poll.
    fn after(&mut self, now: u32, failed_ms: Option<u32>) {
        self.cur = None;
        self.part = u8::MAX;
        if self.next.is_some() {
            self.call.now(now);
        } else if let Some(ms) = failed_ms {
            self.call.after(now, ms);
        } else if let Some((_, ms)) = self.poll {
            self.call.after(now, ms);
        } else {
            self.call.stop();
        }
    }

    fn fail(&mut self, s: Status, why: &str) {
        self.status = s;
        self.reason = Name::of(why);
    }

    /// One message from the phone.
    pub fn reply(&mut self, m: &[u8], now: u32) -> Got {
        let Some((req, ctr)) = self.cur else { return Got::Nothing };
        match self.call.take(m) {
            rpc::Got::Nothing => Got::Nothing,
            rpc::Got::Status(s) => {
                let again = match s {
                    rpc::ASK => {
                        self.fail(Status::Ask, "");
                        ASK_AGAIN_MS
                    }
                    rpc::DENIED => {
                        self.fail(Status::Denied, "");
                        RETRY_FAILED_MS
                    }
                    rpc::TOO_LARGE => {
                        self.fail(Status::Failed, "Reply too large");
                        RETRY_FAILED_MS
                    }
                    _ => {
                        self.fail(Status::Failed, "No network");
                        RETRY_FAILED_MS
                    }
                };
                // the ask isn't lost: it goes again when the timer fires
                if self.next.is_none() && !matches!(req, Req::Home | Req::Dms if self.poll.is_some()) {
                    self.next = Some(req);
                }
                self.cur = None;
                self.part = u8::MAX;
                self.call.after(now, again);
                Got::Changed
            }
            rpc::Got::Record { index, total, record, last } => {
                self.body.put(index, total, record);
                if !last {
                    return Got::Nothing;
                }
                let got = self.take_body(req, ctr);
                let failed = (self.status != Status::Ok).then_some(RETRY_FAILED_MS);
                // shortcut: a send the relay refused is dropped with its reason shown; add a retry pill if needed
                self.after(now, failed);
                got
            }
        }
    }

    fn take_body(&mut self, req: Req, ctr: u64) -> Got {
        let (Some(h), false) = (self.body.head, self.body.bad) else {
            self.fail(Status::Failed, "Broken reply");
            return Got::Changed;
        };
        if h.code == 403 {
            self.fail(Status::Unpaired, "Code doesn't match");
            return Got::Changed;
        }
        if h.code != 200 || h.length as usize != self.body.end {
            let mut r = [0u8; 16];
            let s = Name::of(fmt_code(&mut r, h.code));
            self.fail(Status::Failed, s.as_str());
            return Got::Changed;
        }
        let Some(key) = self.key else { return Got::Nothing };
        let n = self.body.end;
        let Some((status, payload)) = wire::open_reply(&key, ctr, &mut self.body.buf[..n]) else {
            self.fail(Status::Unpaired, "Code doesn't match");
            return Got::Changed;
        };
        if status != wire::OK {
            let why = Name::of(core::str::from_utf8(payload).unwrap_or("Relay error"));
            self.fail(Status::Failed, why.as_str());
            return Got::Changed;
        }
        let len = payload.len();
        // the payload stays in the static body buffer: `d` and `body` are separate fields, no 2 KiB stack copy
        let p = &self.body.buf[wire::TAG + 1..wire::TAG + 1 + len];
        let d = &mut self.d;
        let ok = match req {
            Req::Home => d.take_home(p),
            Req::Dms => take_rows(p, &mut d.dms, &mut d.n_dms, false),
            Req::Channels(g) => {
                d.chans_of = g;
                take_rows(p, &mut d.chans, &mut d.n_chans, true)
            }
            Req::Messages { channel, before } => d.take_messages(p, channel, before),
            Req::Send(_) => {
                self.draft_len = 0;
                self.status = Status::Ok;
                return Got::Sent;
            }
        };
        if ok {
            self.status = Status::Ok;
        } else {
            self.fail(Status::Failed, "Update the app");
        }
        Got::Changed
    }

    /// Back at the bottom of a chat after reading history: the newest page again.
    pub fn attach(&mut self, now: u32) {
        if self.d.detached {
            self.d.detached = false;
            self.ask(Req::Messages { channel: self.d.msgs_of, before: 0 }, now);
        }
    }

    /// Storage: magic and the key.
    pub fn save(&self, out: &mut [u8; 4 + wire::KEY]) -> usize {
        match self.key {
            Some(k) => {
                out[..4].copy_from_slice(b"WCK1");
                out[4..].copy_from_slice(&k);
                out.len()
            }
            None => 0,
        }
    }

    pub fn load(&mut self, b: &[u8]) {
        if b.len() == 4 + wire::KEY && &b[..4] == b"WCK1" {
            self.key = b[4..].try_into().ok();
        }
    }
}

/// What the relay sent. Parsed in two passes (check, then write in place): the lists are kilobytes and the app's
/// stack is 8 KiB.
pub struct Data {
    pub guilds: [Row; GUILDS],
    pub n_guilds: usize,
    pub dm_mentions: u8,
    pub dm_unread: u8,
    pub chans: [Row; CHANS],
    pub n_chans: usize,
    /// The guild whose channels are in `chans`.
    pub chans_of: u64,
    pub dms: [Row; DMS],
    pub n_dms: usize,
    pub msgs: [Msg; MSGS],
    pub n_msgs: usize,
    /// The channel whose messages are in `msgs`.
    pub msgs_of: u64,
    /// Older messages exist before `msgs[0]`.
    pub more: bool,
    /// Showing an older page: new messages wait until the user is back at the bottom.
    pub detached: bool,
    pub typing: Name,
}

impl Data {
    pub const fn new() -> Data {
        Data {
            guilds: [Row::EMPTY; GUILDS],
            n_guilds: 0,
            dm_mentions: 0,
            dm_unread: 0,
            chans: [Row::EMPTY; CHANS],
            n_chans: 0,
            chans_of: 0,
            dms: [Row::EMPTY; DMS],
            n_dms: 0,
            msgs: [Msg::EMPTY; MSGS],
            n_msgs: 0,
            msgs_of: 0,
            more: false,
            detached: false,
            typing: Name::EMPTY,
        }
    }

    pub fn guilds(&self) -> &[Row] {
        &self.guilds[..self.n_guilds]
    }
    pub fn chans(&self) -> &[Row] {
        &self.chans[..self.n_chans]
    }
    pub fn dms(&self) -> &[Row] {
        &self.dms[..self.n_dms]
    }
    pub fn msgs(&self) -> &[Msg] {
        &self.msgs[..self.n_msgs]
    }

    fn take_home(&mut self, p: &[u8]) -> bool {
        let (Some(&m), Some(&u)) = (p.first(), p.get(1)) else { return false };
        let ok = take_rows(&p[2..], &mut self.guilds, &mut self.n_guilds, false);
        if ok {
            self.dm_mentions = m;
            self.dm_unread = u;
        }
        ok
    }

    fn take_messages(&mut self, p: &[u8], channel: u64, before: u64) -> bool {
        let mut r = wire::Reader::new(p);
        let (Some(typing), Some(more), Some(n)) = (r.str(), r.u8(), r.u8()) else { return false };
        let body = r;
        let mut check = r;
        for _ in 0..n {
            if read_msg(&mut check).is_none() {
                return false;
            }
        }
        if !check.done() {
            return false;
        }
        if channel != self.msgs_of {
            self.n_msgs = 0;
            self.detached = false;
            self.msgs_of = channel;
        }
        self.typing = Name::of(typing);
        let mut r = body;
        if before == 0 {
            if self.detached {
                return true; // the user reads history; new ones come when they're back at the bottom
            }
            self.more = more == 1;
            self.n_msgs = 0;
            for _ in 0..n {
                let m = read_msg(&mut r).unwrap();
                if self.n_msgs == MSGS {
                    self.msgs.copy_within(1.., 0); // more than fit: the newest win
                    self.n_msgs -= 1;
                }
                self.msgs[self.n_msgs] = m;
                self.n_msgs += 1;
            }
        } else {
            // an older page in front; the newest drop off when it's full
            let k = (n as usize).min(MSGS);
            let keep = (MSGS - k).min(self.n_msgs);
            self.detached |= keep < self.n_msgs;
            self.msgs.copy_within(..keep, k);
            for i in 0..n as usize {
                let m = read_msg(&mut r).unwrap();
                if i < k {
                    self.msgs[i] = m;
                }
            }
            self.n_msgs = k + keep;
            self.more = more == 1 || k < n as usize;
        }
        true
    }
}

fn read_msg(r: &mut wire::Reader) -> Option<Msg> {
    Some(Msg {
        id: r.u64()?,
        unix: r.u32()?,
        flags: r.u8()?,
        color: r.u16()?,
        author: Name::of(r.str()?),
        text: Text::of(r.str()?),
    })
}

fn read_row(r: &mut wire::Reader, kind: bool) -> Option<Row> {
    let id = r.u64()?;
    let (k, flags, mentions, color) = if kind {
        let k = r.u8()?;
        let f = r.u8()?;
        (k, f, r.u8()?, 0)
    } else {
        let m = r.u8()?;
        let f = r.u8()?;
        (0, f, m, r.u16()?)
    };
    Some(Row { id, kind: k, unread: flags & wire::UNREAD != 0, mentions, color, name: Name::of(r.str()?) })
}

/// `n:u8 ‖ n × row` into `rows` (the first `N`); `kind` rows (channels) carry `kind ‖ flags ‖ mentions`, the others
/// `mentions ‖ flags ‖ color`. Nothing changes unless the whole payload reads.
fn take_rows<const N: usize>(p: &[u8], rows: &mut [Row; N], count: &mut usize, kind: bool) -> bool {
    let mut r = wire::Reader::new(p);
    let Some(n) = r.u8() else { return false };
    let mut check = wire::Reader::new(&p[1..]);
    for _ in 0..n {
        if read_row(&mut check, kind).is_none() {
            return false;
        }
    }
    if !check.done() {
        return false;
    }
    *count = 0;
    for _ in 0..n {
        let row = read_row(&mut r, kind).unwrap();
        if *count < N {
            rows[*count] = row;
            *count += 1;
        }
    }
    true
}

/// "HTTP 502" into `buf`.
fn fmt_code(buf: &mut [u8; 16], code: u16) -> &str {
    buf[..5].copy_from_slice(b"HTTP ");
    let mut n = 5;
    let mut d = [0u8; 5];
    let mut k = 0;
    let mut c = code;
    loop {
        d[k] = b'0' + (c % 10) as u8;
        k += 1;
        c /= 10;
        if c == 0 {
            break;
        }
    }
    while k > 0 {
        k -= 1;
        buf[n] = d[k];
        n += 1;
    }
    core::str::from_utf8(&buf[..n]).unwrap_or("HTTP")
}

/// Days since 1970-01-01 of a civil date.
pub fn days(y: i32, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y } as i64;
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * ((m as i64 + 9) % 12) + 2) / 5 + d as i64 - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
