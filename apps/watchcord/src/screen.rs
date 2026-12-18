//! What Watchcord draws and what a tap means, through `cmf_wp2_ui::Surface` so host tests and the simulator see the
//! watch's pixels. The screens follow the Wear OS Watchcord:
//!
//! - **Ring**: servers around the edge, the crown turns them, the focused one grows at the top; its name, an Open
//!   pill and a Messages pill (DMs) in the middle.
//! - **Channels** / **DMs**: lists the crown scrolls; unread rows are white with a dot, mentions a red badge.
//! - **Chat**: messages from the bottom up, the crown scrolls (older ones load at the top), "… is typing", and a
//!   bar: back, write, servers.
//! - **Compose**: quick replies and a keyboard. **Type** and **Pair**: the keyboard.
//!
//! Every screen is drawn whole on a change (a reply, the crown, a tap), never per frame.
use crate::keys::{self, Key};
use crate::model::{self, Model, Name, Req, Row, Status};
use cmf_wp2_app::stock;
use cmf_wp2_ui::color::{BLACK as K, Rgb};
use cmf_wp2_ui::draw::{disc, ring, rrect};
use cmf_wp2_ui::font::{self, HEIGHT, width};
use cmf_wp2_ui::geom::{chord, polar};
use cmf_wp2_ui::{C, SIZE, Surface};

pub const BLACK: u16 = stock::BLACK as u16;
pub const WHITE: u16 = stock::WHITE as u16;
pub const GREY: u16 = stock::GREY as u16;
pub const ACCENT: u16 = stock::ACCENT as u16;
const ROW_BG: Rgb = Rgb::from565(stock::ROW_BG as u16);
const KEY_BG: Rgb = Rgb::from565(stock::LETTER_BG as u16);
pub const BLURPLE: Rgb = Rgb(88, 101, 242);
const RED: Rgb = Rgb(237, 66, 69);
const GOLD: Rgb = Rgb(240, 177, 50);

pub const QUICK: [&str; 4] = ["On my way", "Sounds good", "Yes", "Later!"];
const CODE_MAX: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum View {
    Pair,
    Ring,
    Channels,
    Dms,
    Chat,
    Compose,
    Type,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    Nothing,
    Guild(usize),
    OpenGuild,
    OpenDms,
    Row(usize),
    Back,
    Write,
    Home,
    Quick(usize),
    Keyboard,
    Key(Key),
}

/// A list row as last drawn, for taps.
#[derive(Clone, Copy)]
struct Band {
    y0: i32,
    y1: i32,
    i: usize,
}

pub struct Ui {
    pub view: View,
    pub focus: usize,
    pub scroll: usize,
    /// Chat: px scrolled up from the newest message, and the most it can be.
    pub chat_scroll: i32,
    chat_max: i32,
    pub guild: Name,
    pub chat: Name,
    pub chat_id: u64,
    pub chat_dm: bool,
    pub shift: bool,
    pub sym: bool,
    pub code: [u8; CODE_MAX],
    pub code_len: usize,
    pub note: &'static str,
    /// The watch's offset from UTC in minutes, for message times.
    pub offset_min: i32,
    bands: [Band; 12],
    n_bands: usize,
}

impl Ui {
    pub const fn new() -> Ui {
        Ui {
            view: View::Ring,
            focus: 0,
            scroll: 0,
            chat_scroll: 0,
            chat_max: 0,
            guild: Name::EMPTY,
            chat: Name::EMPTY,
            chat_id: 0,
            chat_dm: false,
            shift: false,
            sym: false,
            code: [0; CODE_MAX],
            code_len: 0,
            note: "",
            offset_min: 0,
            bands: [Band { y0: 0, y1: 0, i: 0 }; 12],
            n_bands: 0,
        }
    }

    /// What to ask the relay again while this view shows.
    pub fn poll(&self, m: &Model) -> Option<(Req, u32)> {
        match self.view {
            View::Ring => Some((Req::Home, model::POLL_LIST_MS)),
            View::Dms => Some((Req::Dms, model::POLL_LIST_MS)),
            View::Channels => Some((Req::Channels(m.d.chans_of), model::POLL_LIST_MS)),
            View::Chat | View::Compose | View::Type if !m.d.detached => {
                Some((Req::Messages { channel: self.chat_id, before: 0 }, model::POLL_CHAT_MS))
            }
            _ => None,
        }
    }

    /// One crown detent; `true` if something moved. Scrolling a chat to its top asks for older messages.
    pub fn crown(&mut self, m: &mut Model, delta: i16, now: u32) -> bool {
        let step = delta.signum() as i32;
        match self.view {
            View::Ring => {
                let n = m.d.n_guilds;
                if n == 0 {
                    return false;
                }
                self.focus = (self.focus as i32 + step).rem_euclid(n as i32) as usize;
                true
            }
            View::Channels | View::Dms => {
                let n = if self.view == View::Dms { m.d.n_dms } else { m.d.n_chans };
                let s = (self.scroll as i32 + step).clamp(0, n.saturating_sub(1) as i32) as usize;
                let moved = s != self.scroll;
                self.scroll = s;
                moved
            }
            View::Chat => {
                // crown up (negative) reads older messages
                let to = (self.chat_scroll - step * LINE_H).clamp(0, self.chat_max);
                if to == self.chat_scroll && step < 0 && m.d.more && !m.busy() {
                    if let Some(first) = m.d.msgs().first() {
                        m.ask(Req::Messages { channel: self.chat_id, before: first.id }, now);
                        return true;
                    }
                }
                let moved = to != self.chat_scroll;
                self.chat_scroll = to;
                if to == 0 {
                    m.attach(now);
                }
                moved
            }
            _ => false,
        }
    }

    /// The model moved under the views: keep the focus and scroll inside.
    pub fn fit(&mut self, m: &Model) {
        self.focus = self.focus.min(m.d.n_guilds.saturating_sub(1));
        let n = if self.view == View::Dms { m.d.n_dms } else { m.d.n_chans };
        self.scroll = self.scroll.min(n.saturating_sub(1));
    }

    /// The tap's meaning applied; `true` to redraw.
    pub fn act(&mut self, m: &mut Model, hit: Hit, now: u32) -> Result<bool, ()> {
        match (self.view, hit) {
            (_, Hit::Nothing) => return Ok(false),
            (View::Ring, Hit::Guild(i)) if i == self.focus => return self.act(m, Hit::OpenGuild, now),
            (View::Ring, Hit::Guild(i)) => self.focus = i,
            (View::Ring, Hit::OpenGuild) => {
                let Some(g) = m.d.guilds().get(self.focus).copied() else { return Ok(false) };
                self.guild = g.name;
                self.scroll = 0;
                if m.d.chans_of != g.id {
                    m.d.n_chans = 0;
                    m.d.chans_of = g.id;
                }
                m.ask(Req::Channels(g.id), now);
                self.view = View::Channels;
            }
            (View::Ring, Hit::OpenDms) => {
                self.scroll = 0;
                m.ask(Req::Dms, now);
                self.view = View::Dms;
            }
            (View::Channels, Hit::Row(i)) => {
                let Some(c) = m.d.chans().get(i).copied() else { return Ok(false) };
                if c.kind != watchcord_wire::KIND_TEXT {
                    return Ok(false); // categories and voice channels don't open
                }
                self.open_chat(m, c, false, now);
            }
            (View::Dms, Hit::Row(i)) => {
                let Some(c) = m.d.dms().get(i).copied() else { return Ok(false) };
                self.open_chat(m, c, true, now);
            }
            (View::Chat, Hit::Write) => self.view = View::Compose,
            (View::Chat, Hit::Home) => self.view = View::Ring,
            (View::Compose, Hit::Quick(i)) => {
                let q = QUICK[i].as_bytes();
                m.draft[..q.len()].copy_from_slice(q);
                m.draft_len = q.len();
                m.ask(Req::Send(self.chat_id), now);
                self.view = View::Chat;
                self.chat_scroll = 0;
            }
            (View::Compose, Hit::Keyboard) => {
                self.view = View::Type;
                self.shift = true;
                self.sym = false;
            }
            (View::Type | View::Pair, Hit::Key(k)) => self.key(m, k, now),
            (_, Hit::Back) => return self.back(m, now).map(|_| true),
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn open_chat(&mut self, m: &mut Model, c: Row, dm: bool, now: u32) {
        self.chat = c.name;
        self.chat_id = c.id;
        self.chat_dm = dm;
        self.chat_scroll = 0;
        if m.d.msgs_of != c.id {
            m.d.n_msgs = 0;
            m.d.msgs_of = c.id;
            m.d.detached = false;
            m.d.typing = Name::EMPTY;
        }
        m.ask(Req::Messages { channel: c.id, before: 0 }, now);
        self.view = View::Chat;
    }

    /// BUTTON or the back control: one level up; `Err` leaves the app.
    pub fn back(&mut self, m: &mut Model, now: u32) -> Result<(), ()> {
        self.view = match self.view {
            View::Ring | View::Pair => return Err(()),
            View::Channels | View::Dms => View::Ring,
            View::Chat => {
                if self.chat_dm {
                    m.ask(Req::Dms, now);
                    View::Dms
                } else {
                    m.ask(Req::Channels(m.d.chans_of), now);
                    View::Channels
                }
            }
            View::Compose => View::Chat,
            View::Type => View::Compose,
        };
        Ok(())
    }

    fn key(&mut self, m: &mut Model, k: Key, now: u32) {
        let pairing = self.view == View::Pair;
        let (buf, len, max): (&mut [u8], &mut usize, usize) =
            if pairing { (&mut self.code, &mut self.code_len, CODE_MAX) } else { (&mut m.draft, &mut m.draft_len, model::DRAFT_MAX) };
        match k {
            Key::Ch(c) => {
                let c = if self.shift && !self.sym { c.to_ascii_uppercase() } else { c };
                if *len < max {
                    buf[*len] = c;
                    *len += 1;
                }
                self.shift = false;
            }
            Key::Space if *len < max && *len > 0 => {
                buf[*len] = b' ';
                *len += 1;
            }
            Key::Space => {}
            Key::Del => *len = len.saturating_sub(1),
            Key::Shift => self.shift = !self.shift,
            Key::Sym => self.sym = !self.sym,
            Key::Action if pairing => match watchcord_wire::key_from_code(&self.code[..self.code_len]) {
                Some(key) => {
                    m.key = Some(key);
                    m.status = Status::Waiting;
                    self.note = "";
                    self.code_len = 0;
                    self.view = View::Ring;
                    m.ask(Req::Home, now);
                }
                None => self.note = "20 letters and digits 2-7",
            },
            Key::Action if *len > 0 => {
                m.ask(Req::Send(self.chat_id), now);
                self.view = View::Chat;
                self.chat_scroll = 0;
            }
            Key::Action => {}
        }
    }

    // ----- drawing --------------------------------------------------------------------------------------------

    pub fn draw(&mut self, s: &mut impl Surface, m: &Model) {
        s.rect(0, 0, SIZE, SIZE, BLACK);
        self.n_bands = 0;
        match self.view {
            View::Pair => self.draw_pair(s, m),
            View::Ring => self.draw_ring(s, m),
            View::Channels => {
                title(s, self.guild.as_str());
                self.draw_list(s, m.d.chans(), false);
                back_button(s);
            }
            View::Dms => {
                title(s, "Messages");
                self.draw_list(s, m.d.dms(), true);
                back_button(s);
            }
            View::Chat => self.draw_chat(s, m),
            View::Compose => self.draw_compose(s),
            View::Type => self.draw_type(s, m),
        }
        // the phone or relay's trouble, where every screen has room for it
        // (lists: over their title, the ring and compose: between the pills and the edge)
        if let Some((line, c)) = status(m) {
            let y = match self.view {
                View::Channels | View::Dms => {
                    s.rect(0, 30, SIZE, 40, BLACK);
                    40
                }
                View::Ring | View::Compose => 346,
                _ => return,
            };
            font::fitted(s, C - fit_w(line.as_str(), 300) / 2, y, line.as_str(), 300, c);
        }
    }

    fn draw_pair(&mut self, s: &mut impl Surface, m: &Model) {
        font::centre(s, C, 44, "Pair with your relay", WHITE);
        if !model::url_ok() {
            font::centre(s, C, 190, "No relay address.", ACCENT);
            font::centre(s, C, 220, "Build with", GREY);
            font::centre(s, C, 246, "WATCHCORD_RELAY=https://...", GREY);
            return;
        }
        let note = if !self.note.is_empty() {
            self.note
        } else if m.status == Status::Unpaired {
            "Code doesn't match the relay"
        } else {
            "Type the code the relay printed"
        };
        font::centre(s, C, 72, note, if self.note.is_empty() && m.status != Status::Unpaired { GREY } else { ACCENT });
        let code = core::str::from_utf8(&self.code[..self.code_len]).unwrap_or("");
        field(s, code, "abcd-efgh-...");
        draw_keys(s, self.shift, self.sym, "OK");
    }

    fn draw_ring(&mut self, s: &mut impl Surface, m: &Model) {
        let guilds = m.d.guilds();
        for (i, g) in guilds.iter().enumerate() {
            let Some((x, y, r)) = ring_spot(i, self.focus, guilds.len()) else { continue };
            if i == self.focus {
                ring(s, x, y, r + 3, r + 7, BLURPLE, K);
            }
            avatar(s, x, y, r, g);
            badge(s, x, y, r, g.mentions, g.unread);
        }
        match guilds.get(self.focus) {
            Some(g) => {
                font::fitted(s, C - fit_w(g.name.as_str(), 280) / 2, 170, g.name.as_str(), 280, WHITE);
                let mut buf = [0u8; 24];
                let sub = match (g.mentions, g.unread) {
                    (0, true) => "Unread",
                    (0, false) => "",
                    (1, _) => "1 mention",
                    (n, _) => join(&mut buf, num(n as u32).as_str(), " mentions"),
                };
                font::centre(s, C, 200, sub, GREY);
                pill(s, C, 236, 120, 44, BLURPLE, "Open", WHITE);
            }
            None if m.status == Status::Ok => font::centre(s, C, 190, "No servers", GREY),
            None => font::centre(s, C, 190, "Watchcord", WHITE),
        }
        let mut buf = [0u8; 24];
        let label = if m.d.dm_mentions > 0 { join(&mut buf, "Messages  ", num(m.d.dm_mentions as u32).as_str()) } else { "Messages" };
        pill(s, C, 292, 190, 44, ROW_BG, label, WHITE);
    }

    fn draw_list(&mut self, s: &mut impl Surface, rows: &[Row], dm: bool) {
        let mut y = 78;
        for (i, r) in rows.iter().enumerate().skip(self.scroll) {
            let cat = !dm && r.kind == watchcord_wire::KIND_CATEGORY;
            let h = if cat { 34 } else if dm { 62 } else { 54 };
            if y + h > 400 {
                break;
            }
            let (x0, x1) = chord(y, y + h - 6, 22);
            if cat {
                font::fitted(s, x0 + 14, y + 8, r.name.as_str(), x1 - x0 - 28, GREY);
            } else {
                rrect(s, x0, y, x1 - x0, h - 6, (h - 6) / 2, ROW_BG, K);
                let ty = y + (h - 6 - HEIGHT) / 2 - 1;
                let c = if r.unread || r.mentions > 0 || dm { WHITE } else { GREY };
                let mut x = x0 + 18;
                if r.unread && !dm {
                    disc(s, x0 + 8, y + (h - 6) / 2, 4, Rgb::from565(WHITE), ROW_BG);
                }
                if dm {
                    avatar(s, x0 + 28, y + (h - 6) / 2, 20, r);
                    x = x0 + 58;
                } else {
                    x = font::draw(s, x, ty, if r.kind == watchcord_wire::KIND_VOICE { "~ " } else { "# " }, GREY);
                }
                let room = x1 - x - if r.mentions > 0 { 44 } else { 18 };
                font::fitted(s, x, ty, r.name.as_str(), room, c);
                if r.mentions > 0 {
                    count_badge(s, x1 - 26, y + (h - 6) / 2, r.mentions);
                }
            }
            if self.n_bands < self.bands.len() {
                self.bands[self.n_bands] = Band { y0: y, y1: y + h, i };
                self.n_bands += 1;
            }
            y += h;
        }
        if rows.is_empty() {
            font::centre(s, C, 200, "Loading...", GREY);
        }
    }

    fn draw_chat(&mut self, s: &mut impl Surface, m: &Model) {
        let mut buf = [0u8; 40];
        let head = join(&mut buf, if self.chat_dm { "@" } else { "#" }, self.chat.as_str());
        let w = fit_w(head, 240);
        rrect(s, C - w / 2 - 18, 26, w + 36, 40, 20, ROW_BG, K);
        font::fitted(s, C - w / 2, 35, head, 240, WHITE);

        // bottom up from the newest; only whole lines inside [TOP, BOTTOM) are drawn
        let mut bottom = CHAT_BOTTOM + self.chat_scroll;
        let mut total = 0;
        for msg in m.d.msgs().iter().rev() {
            let mut lines = [""; 8];
            let n = font::wrap(msg.text.as_str(), TEXT_W, &mut lines).max(1);
            let header = msg.flags & watchcord_wire::GROUPED == 0;
            let h = n as i32 * LINE_H + if header { LINE_H } else { 0 } + GAP;
            let top = bottom - h;
            total += h;
            if top < CHAT_BOTTOM && bottom > CHAT_TOP {
                let mut y = top;
                if header {
                    if y >= CHAT_TOP && y + LINE_H <= CHAT_BOTTOM {
                        let c = if msg.flags & watchcord_wire::MINE != 0 { BLURPLE.rgb565() } else { bright(msg.color) };
                        let x = font::draw(s, TEXT_X, y, cut(msg.author.as_str(), 200), c);
                        let mut t = [0u8; 8];
                        font::draw(s, x + 10, y, hhmm(&mut t, msg.unix, self.offset_min), GREY);
                    }
                    y += LINE_H;
                }
                if msg.flags & watchcord_wire::MENTIONS_ME != 0 {
                    let (a, b) = (y.max(CHAT_TOP), (y + n as i32 * LINE_H).min(CHAT_BOTTOM));
                    s.rect(TEXT_X - 12, a, 3, b - a, GOLD.rgb565());
                }
                for (k, line) in lines[..n].iter().enumerate() {
                    if y >= CHAT_TOP && y + LINE_H <= CHAT_BOTTOM {
                        if k + 1 == n && n == lines.len() {
                            font::fitted(s, TEXT_X, y, line, TEXT_W, WHITE);
                        } else {
                            font::draw(s, TEXT_X, y, line, WHITE);
                        }
                    }
                    y += LINE_H;
                }
            }
            bottom = top;
        }
        self.chat_max = (total - (CHAT_BOTTOM - CHAT_TOP)).max(0);
        if m.d.msgs().is_empty() {
            font::centre(s, C, 200, if m.status == Status::Ok && !m.busy() { "No messages yet" } else { "Loading..." }, GREY);
        } else if self.chat_scroll >= self.chat_max && m.d.more {
            font::centre(s, C, CHAT_TOP, if m.busy() { "Loading older..." } else { "Turn up for older" }, GREY);
        }

        // "… is typing", sending, or what went wrong
        let mut buf = [0u8; 48];
        let (line, c) = match status(m) {
            Some((l, c)) => (Name::of(l.as_str()), c),
            None if m.sending() => (Name::of("Sending..."), GREY),
            None if !m.d.typing.as_str().is_empty() => (Name::of(join(&mut buf, m.d.typing.as_str(), " is typing...")), GREY),
            None => (Name::EMPTY, GREY),
        };
        font::fitted(s, C - fit_w(line.as_str(), 280) / 2, 352, line.as_str(), 280, c);

        // the bar: back, write, servers
        disc(s, 140, 412, 28, ROW_BG, K);
        font::centre(s, 140, 401, "<", WHITE);
        disc(s, C, 418, 36, BLURPLE, K);
        font::centre(s, C, 407, "+", WHITE);
        disc(s, 326, 412, 28, ROW_BG, K);
        for (dx, dy) in [(-8, -5), (8, -5), (0, 7)] {
            disc(s, 326 + dx, 412 + dy, 4, Rgb::from565(WHITE), ROW_BG);
        }
    }

    fn draw_compose(&mut self, s: &mut impl Surface) {
        let mut buf = [0u8; 48];
        let head = join(&mut buf, if self.chat_dm { "Message @" } else { "Message #" }, self.chat.as_str());
        let w = fit_w(head, 280);
        rrect(s, C - w / 2 - 18, 34, w + 36, 40, 20, ROW_BG, K);
        font::fitted(s, C - w / 2, 43, head, 280, WHITE);
        for (i, q) in QUICK.iter().enumerate() {
            let (cx, y, w) = quick_spot(i);
            pill(s, cx, y, w, 46, ROW_BG, q, WHITE);
        }
        pill(s, C, 280, 200, 50, BLURPLE, "Keyboard", WHITE);
        back_button(s);
    }

    fn draw_type(&mut self, s: &mut impl Surface, m: &Model) {
        let mut buf = [0u8; 40];
        let head = join(&mut buf, if self.chat_dm { "@" } else { "#" }, self.chat.as_str());
        font::fitted(s, C - fit_w(head, 220) / 2, 52, head, 220, GREY);
        field(s, m.draft(), "Say something...");
        draw_keys(s, self.shift, self.sym, "Send");
    }

    // ----- taps -----------------------------------------------------------------------------------------------

    pub fn hit(&self, m: &Model, x: i32, y: i32) -> Hit {
        match self.view {
            View::Ring => {
                let n = m.d.n_guilds;
                for i in 0..n {
                    if let Some((gx, gy, r)) = ring_spot(i, self.focus, n) {
                        if (x - gx).pow(2) + (y - gy).pow(2) <= (r + 8).pow(2) {
                            return Hit::Guild(i);
                        }
                    }
                }
                if in_box(x, y, C - 70, 230, 140, 56) && n > 0 {
                    Hit::OpenGuild
                } else if in_box(x, y, C - 100, 286, 200, 56) {
                    Hit::OpenDms
                } else {
                    Hit::Nothing
                }
            }
            View::Channels | View::Dms => {
                if near(x, y, C, 428, 34) {
                    return Hit::Back;
                }
                self.bands[..self.n_bands].iter().find(|b| (b.y0..b.y1).contains(&y)).map_or(Hit::Nothing, |b| Hit::Row(b.i))
            }
            View::Chat => {
                if near(x, y, 140, 412, 34) {
                    Hit::Back
                } else if near(x, y, C, 418, 42) {
                    Hit::Write
                } else if near(x, y, 326, 412, 34) {
                    Hit::Home
                } else {
                    Hit::Nothing
                }
            }
            View::Compose => {
                for i in 0..QUICK.len() {
                    let (cx, qy, w) = quick_spot(i);
                    if in_box(x, y, cx - w / 2, qy - 4, w, 54) {
                        return Hit::Quick(i);
                    }
                }
                if in_box(x, y, C - 100, 276, 200, 58) {
                    Hit::Keyboard
                } else if near(x, y, C, 428, 34) {
                    Hit::Back
                } else {
                    Hit::Nothing
                }
            }
            View::Type | View::Pair => {
                let mut hit = Hit::Nothing;
                keys::each_key(self.sym, |k, kx, ky, w| {
                    if (kx..kx + w).contains(&x) && (ky..ky + KEY_H + 6).contains(&y) {
                        hit = Hit::Key(k);
                    }
                });
                hit
            }
        }
    }
}

const CHAT_TOP: i32 = 76;
const CHAT_BOTTOM: i32 = 346;
const LINE_H: i32 = 26;
const GAP: i32 = 8;
const TEXT_X: i32 = 66;
const TEXT_W: i32 = 334;
const KEY_H: i32 = 52;

/// Where server `i` sits on the ring when `focus` is at the top: centre and radius; `None` if it's hidden.
fn ring_spot(i: usize, focus: usize, n: usize) -> Option<(i32, i32, i32)> {
    let n_i = n as i32;
    let mut off = i as i32 - focus as i32;
    if off > n_i / 2 {
        off -= n_i;
    } else if off < -(n_i - 1) / 2 {
        off += n_i;
    }
    // up to 14 spread evenly; more: 14 slots, the ones furthest from the top hidden
    let slots = n_i.clamp(10, 14);
    if off.abs() > slots / 2 - (slots % 2 == 0) as i32 && n_i > slots {
        return None;
    }
    let a = (49152 + off * (65536 / slots)) as u16;
    let (x, y) = polar(178, a);
    Some((x, y, if off == 0 { 36 } else { 26 }))
}

fn quick_spot(i: usize) -> (i32, i32, i32) {
    let w = width(QUICK[i]) + 36;
    let row_w = width(QUICK[i & 2]) + width(QUICK[(i & 2) + 1]) + 72 + 12;
    let left = C - row_w / 2;
    let cx = if i % 2 == 0 { left + w / 2 } else { left + width(QUICK[i - 1]) + 36 + 12 + w / 2 };
    (cx, if i < 2 { 120 } else { 184 }, w)
}

fn in_box(x: i32, y: i32, bx: i32, by: i32, w: i32, h: i32) -> bool {
    (bx..bx + w).contains(&x) && (by..by + h).contains(&y)
}

fn near(x: i32, y: i32, cx: i32, cy: i32, r: i32) -> bool {
    (x - cx).pow(2) + (y - cy).pow(2) <= r * r
}

fn status(m: &Model) -> Option<(Name, u16)> {
    let l = match m.status {
        Status::Ask => "Allow it in FMC Companion",
        Status::Denied => "Turned off in FMC Companion",
        Status::Unpaired => "Pair again: code mismatch",
        Status::Failed => m.reason.as_str(),
        _ if m.silent() => "No phone",
        _ => return None,
    };
    Some((Name::of(l), ACCENT))
}

fn title(s: &mut impl Surface, t: &str) {
    font::fitted(s, C - fit_w(t, 260) / 2, 40, t, 260, WHITE);
}

fn back_button(s: &mut impl Surface) {
    disc(s, C, 428, 26, ROW_BG, K);
    font::centre(s, C, 417, "<", WHITE);
}

fn pill(s: &mut impl Surface, cx: i32, y: i32, w: i32, h: i32, c: Rgb, label: &str, tc: u16) {
    rrect(s, cx - w / 2, y, w, h, h / 2, c, K);
    font::centre(s, cx, y + (h - HEIGHT) / 2 - 1, label, tc);
}

fn field(s: &mut impl Surface, text: &str, placeholder: &str) {
    rrect(s, 64, 100, 338, 50, 25, BLURPLE, K);
    rrect(s, 66, 102, 334, 46, 23, Rgb(16, 16, 20), BLURPLE);
    if text.is_empty() {
        font::draw(s, 86, 114, placeholder, GREY);
        return;
    }
    // the end of the text, where the typing is
    let mut start = 0;
    while width(&text[start..]) > 290 {
        start += text[start..].chars().next().map_or(1, char::len_utf8);
    }
    let x = font::draw(s, 86, 114, &text[start..], WHITE);
    s.rect(x + 2, 112, 2, 24, BLURPLE.rgb565());
}

fn draw_keys(s: &mut impl Surface, shift: bool, sym: bool, action: &str) {
    keys::each_key(sym, |k, x, y, w| {
        let bg = match k {
            Key::Action => BLURPLE,
            Key::Shift if shift => Rgb::from565(WHITE),
            _ => KEY_BG,
        };
        rrect(s, x + 2, y, w - 4, KEY_H, 12, bg, K);
        let mut b = [0u8; 1];
        let label = match k {
            Key::Ch(c) => {
                b[0] = if shift && !sym { c.to_ascii_uppercase() } else { c };
                core::str::from_utf8(&b).unwrap_or("?")
            }
            Key::Shift => "^",
            Key::Del => "Del",
            Key::Sym if sym => "abc",
            Key::Sym => "123",
            Key::Space => "",
            Key::Action => action,
        };
        let c = if matches!(k, Key::Shift) && shift { BLACK } else { WHITE };
        font::centre(s, x + w / 2, y + (KEY_H - HEIGHT) / 2 - 1, label, c);
    });
}

/// A server or DM: its colour and initials.
fn avatar(s: &mut impl Surface, x: i32, y: i32, r: i32, row: &Row) {
    disc(s, x, y, r, Rgb::from565(row.color), K);
    let mut b = [0u8; 8];
    let ini = initials(&mut b, row.name.as_str(), if r >= 30 { 3 } else { 2 });
    font::centre(s, x, y - HEIGHT / 2 - 1, ini, WHITE);
}

fn badge(s: &mut impl Surface, x: i32, y: i32, r: i32, mentions: u8, unread: bool) {
    let d = r * 7 / 10;
    if mentions > 0 {
        count_badge(s, x + d, y + d, mentions);
    } else if unread {
        disc(s, x + d, y - d, 6, Rgb::from565(WHITE), K);
    }
}

fn count_badge(s: &mut impl Surface, x: i32, y: i32, n: u8) {
    disc(s, x, y, 12, RED, K);
    let t = if n > 9 { Name::of("9+") } else { num(n as u32) };
    font::centre(s, x, y - HEIGHT / 2 - 1, t.as_str(), WHITE);
}

/// A dark author colour lifted so it reads on black.
fn bright(c: u16) -> u16 {
    Rgb::from565(c).mix(Rgb(255, 255, 255), 350).rgb565()
}

fn fit_w(t: &str, max: i32) -> i32 {
    width(t).min(max)
}

fn cut(t: &str, px: i32) -> &str {
    font::clip(t, px).0
}

fn initials<'a>(buf: &'a mut [u8; 8], name: &str, max: usize) -> &'a str {
    let mut n = 0;
    for w in name.split_whitespace().take(max) {
        let Some(c) = w.chars().next() else { continue };
        let c = c.to_uppercase().next().unwrap_or(c);
        if n + c.len_utf8() > buf.len() {
            break;
        }
        n += c.encode_utf8(&mut buf[n..]).len();
    }
    core::str::from_utf8(&buf[..n]).unwrap_or("")
}

pub fn num(mut n: u32) -> Name {
    let mut d = [0u8; 10];
    let mut k = d.len();
    loop {
        k -= 1;
        d[k] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    Name::of(core::str::from_utf8(&d[k..]).unwrap_or("0"))
}

fn join<'a, const N: usize>(buf: &'a mut [u8; N], a: &str, b: &str) -> &'a str {
    let mut n = 0;
    for p in [a, b] {
        for ch in p.chars() {
            if n + ch.len_utf8() > N {
                break;
            }
            n += ch.encode_utf8(&mut buf[n..]).len();
        }
    }
    core::str::from_utf8(&buf[..n]).unwrap_or("")
}

/// "14:08" for a message at Unix second `t`, in the watch's zone.
fn hhmm(buf: &mut [u8; 8], t: u32, offset_min: i32) -> &str {
    let m = ((t as i64 / 60 + offset_min as i64).rem_euclid(1440)) as u32;
    let (h, mi) = (m / 60, m % 60);
    *buf = [b'0' + (h / 10) as u8, b'0' + (h % 10) as u8, b':', b'0' + (mi / 10) as u8, b'0' + (mi % 10) as u8, 0, 0, 0];
    core::str::from_utf8(&buf[..5]).unwrap_or("")
}

#[cfg(test)]
#[path = "screen_tests.rs"]
mod tests;
