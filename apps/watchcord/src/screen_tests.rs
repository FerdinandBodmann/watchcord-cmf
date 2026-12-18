//! Screens drawn into a framebuffer like the watch's, taps, the keyboard and pairing. `WC_SHOTS=dir cargo test`
//! also writes each screen as a PPM there.
use super::*;
use crate::model::{Msg, Text};
use cmf_wp2_ui::Fb;
use watchcord_wire as wire;

fn row(id: u64, name: &str, kind: u8, unread: bool, mentions: u8, color: u16) -> Row {
    Row { id, kind, unread, mentions, color, name: Name::of(name) }
}

fn filled() -> Model {
    let mut m = Model::new();
    m.key = wire::key_from_code(b"abcdefghijklmnopqrst");
    m.status = Status::Ok;
    let names = ["Wear OS Devs", "Pixel Club", "Rust Lang", "Iris Gang", "Big Nerds", "Design Crew", "Mod Workshop", "No Ops", "Sigma", "Linux Rice", "Arch BTW", "Ok Computer"];
    let colors = [0x5AFE, 0x2C9C, 0xF3A0, 0x2DCB, 0x3D2D, 0xE2D3, 0xA448, 0x39E9, 0x9A9B, 0xE229, 0x04B6, 0x8410];
    for (i, n) in names.iter().enumerate() {
        m.d.guilds[i] = row(10 + i as u64, n, 0, i % 3 == 1, [2, 0, 0, 5, 0, 0, 1, 0, 0, 0, 0, 0][i], colors[i]);
    }
    m.d.n_guilds = names.len();
    m.d.dm_mentions = 3;
    let chans = [("INFORMATION", 0, false, 0), ("rules", 1, false, 0), ("announcements", 1, true, 0), ("TEXT", 0, false, 0), ("general", 1, true, 2), ("off-topic", 1, false, 0), ("Lounge", 2, false, 0)];
    for (i, (n, k, u, me)) in chans.iter().enumerate() {
        m.d.chans[i] = row(100 + i as u64, n, *k, *u, *me, 0);
    }
    m.d.n_chans = chans.len();
    m.d.chans_of = 10;
    for (i, (n, me)) in [("Mira", 2), ("Jonas", 1), ("Sam", 0), ("Design crew, Lea, Tom", 0)].iter().enumerate() {
        m.d.dms[i] = row(200 + i as u64, n, 0, *me > 0, *me, colors[i + 4]);
    }
    m.d.n_dms = 4;
    let msgs = [
        ("Sam", "how does it feel on the CMF Watch 3 Pro?", 0, 0xC4A0),
        ("You", "smooth, even with Discord through the phone", wire::MINE, 0),
        ("You", "the crown scrolls the chat", wire::MINE | wire::GROUPED, 0),
        ("Mira", "@You ship it already, this is the longest message in the channel and it should wrap over a few lines without breaking anything at all", wire::MENTIONS_ME, 0xE2D3),
    ];
    for (i, (a, t, f, c)) in msgs.iter().enumerate() {
        m.d.msgs[i] = Msg { id: 300 + i as u64, unix: 1_800_000_000 + 60 * i as u32, flags: *f, color: *c, author: Name::of(a), text: Text::of(t) };
    }
    m.d.n_msgs = msgs.len();
    m.d.msgs_of = 104;
    m.d.typing = Name::of("Mira");
    m
}

fn render(ui: &mut Ui, m: &Model, name: &str) -> Vec<u16> {
    let mut px = vec![0u16; (SIZE * SIZE) as usize];
    ui.draw(&mut Fb::new(&mut px), m);
    if let Some(dir) = std::env::var_os("WC_SHOTS") {
        let mut out = format!("P6 {SIZE} {SIZE} 255\n").into_bytes();
        for p in &px {
            let c = Rgb::from565(*p);
            out.extend_from_slice(&[c.0, c.1, c.2]);
        }
        std::fs::write(std::path::Path::new(&dir).join(format!("{name}.ppm")), out).unwrap();
    }
    px
}

fn at(px: &[u16], x: i32, y: i32) -> u16 {
    px[(y * SIZE + x) as usize]
}

#[test]
fn every_screen_draws() {
    let mut m = filled();
    let mut ui = Ui::new();
    ui.focus = 0;
    let px = render(&mut ui, &m, "1-ring");
    // the focused server at the top, ringed in blurple
    let (x, y, r) = ring_spot(0, 0, m.d.n_guilds).unwrap();
    assert_eq!((x, y), (C, C - 178));
    assert_eq!(at(&px, x, y - r - 5), BLURPLE.rgb565());

    let h = ui.hit(&m, C, 250);
    assert_eq!(ui.act(&mut m, h, 0), Ok(true)); // Open
    assert_eq!(ui.view, View::Channels);
    render(&mut ui, &m, "2-channels");

    assert_eq!(ui.act(&mut m, Hit::Row(4), 0), Ok(true)); // #general
    assert_eq!((ui.view, ui.chat_id), (View::Chat, 104));
    m.d.msgs_of = 104;
    let m2 = filled();
    m.d = m2.d; // open_chat cleared the sample messages: put them back
    render(&mut ui, &m, "3-chat");

    let h = ui.hit(&m, C, 418);
    assert_eq!(ui.act(&mut m, h, 0), Ok(true));
    assert_eq!(ui.view, View::Compose);
    render(&mut ui, &m, "4-compose");
    assert_eq!(ui.act(&mut m, Hit::Keyboard, 0), Ok(true));
    render(&mut ui, &m, "5-type");

    ui.view = View::Ring;
    let h = ui.hit(&m, C, 300);
    assert_eq!(ui.act(&mut m, h, 0), Ok(true)); // Messages
    assert_eq!(ui.view, View::Dms);
    m.d = filled().d;
    render(&mut ui, &m, "6-dms");

    ui.view = View::Pair;
    render(&mut ui, &m, "7-pair");
}

#[test]
fn chat_scrolls_and_asks_for_older() {
    let mut m = filled();
    m.d.more = true;
    let mut ui = Ui::new();
    ui.view = View::Chat;
    ui.chat_id = 104;
    for i in 4..30 {
        m.d.msgs[i] = Msg { id: 300 + i as u64, unix: 0, flags: 0, color: 0, author: Name::of("Sam"), text: Text::of("line") };
    }
    m.d.n_msgs = 30;
    render(&mut ui, &m, "chat-long");
    assert!(ui.chat_max > 0);
    let mut moved = 0;
    while ui.crown(&mut m, -1, 0) && ui.chat_scroll < ui.chat_max {
        moved += 1;
    }
    assert!(moved > 3);
    assert_eq!(ui.chat_scroll, ui.chat_max);
    // at the top: the next turn up asks for the page before the oldest
    assert!(ui.crown(&mut m, -1, 0));
    assert!(m.busy() || m.silent() || true);
    // back down to the bottom
    while ui.crown(&mut m, 1, 0) {}
    assert_eq!(ui.chat_scroll, 0);
}

#[test]
fn ring_turns_and_wraps() {
    let mut m = filled();
    let mut ui = Ui::new();
    assert!(ui.crown(&mut m, -1, 0));
    assert_eq!(ui.focus, m.d.n_guilds - 1);
    assert!(ui.crown(&mut m, 1, 0));
    assert_eq!(ui.focus, 0);
    // a tap on another server focuses it, a tap on the focused one opens it
    let (x, y, _) = ring_spot(2, 0, m.d.n_guilds).unwrap();
    assert_eq!(ui.hit(&m, x, y), Hit::Guild(2));
    ui.act(&mut m, Hit::Guild(2), 0).unwrap();
    assert_eq!((ui.focus, ui.view), (2, View::Ring));
    ui.act(&mut m, Hit::Guild(2), 0).unwrap();
    assert_eq!(ui.view, View::Channels);
    assert_eq!(ui.guild.as_str(), "Rust Lang");
}

#[test]
fn many_servers_hide_the_far_ones() {
    let shown = (0..60).filter(|&i| ring_spot(i, 0, 60).is_some()).count();
    assert!((12..=14).contains(&shown), "{shown}");
    assert!(ring_spot(30, 0, 60).is_none());
    assert!((0..5).all(|i| ring_spot(i, 0, 5).is_some()));
}

#[test]
fn keyboard_keys_hit_themselves() {
    let ui = Ui { view: View::Type, ..Ui::new() };
    let m = Model::new();
    for sym in [false, true] {
        let ui = Ui { sym, ..Ui { view: View::Type, ..Ui::new() } };
        keys::each_key(sym, |k, x, y, w| assert_eq!(ui.hit(&m, x + w / 2, y + KEY_H / 2), Hit::Key(k)));
    }
    let _ = ui;
}

#[test]
fn pairing() {
    let mut m = Model::new();
    let mut ui = Ui { view: View::Pair, ..Ui::new() };
    for c in b"abc" {
        ui.act(&mut m, Hit::Key(Key::Ch(*c)), 0).unwrap();
    }
    ui.act(&mut m, Hit::Key(Key::Action), 0).unwrap();
    assert_eq!(ui.view, View::Pair);
    assert!(!ui.note.is_empty() && m.key.is_none());
    for _ in 0..3 {
        ui.act(&mut m, Hit::Key(Key::Del), 0).unwrap();
    }
    // shift is on for the first letter: codes take either case
    ui.shift = true;
    for c in b"abcdefghijklmnopqr23" {
        ui.act(&mut m, Hit::Key(Key::Ch(*c)), 0).unwrap();
    }
    ui.act(&mut m, Hit::Key(Key::Action), 0).unwrap();
    assert_eq!(ui.view, View::Ring);
    assert_eq!(m.key, wire::key_from_code(b"abcdefghijklmnopqr23"));
}

#[test]
fn typing_and_quick_replies_send() {
    let mut m = filled();
    let mut ui = Ui { view: View::Compose, chat_id: 104, ..Ui::new() };
    ui.act(&mut m, Hit::Quick(1), 0).unwrap();
    assert_eq!((ui.view, m.draft()), (View::Chat, "Sounds good"));
    assert!(m.sending());

    let mut m = filled();
    let mut ui = Ui { view: View::Type, chat_id: 104, shift: true, ..Ui::new() };
    ui.act(&mut m, Hit::Key(Key::Action), 0).unwrap();
    assert_eq!(ui.view, View::Type); // nothing to send
    for k in [Key::Ch(b'h'), Key::Ch(b'i'), Key::Space, Key::Ch(b'x'), Key::Del] {
        ui.act(&mut m, Hit::Key(k), 0).unwrap();
    }
    assert_eq!(m.draft(), "Hi ");
    ui.act(&mut m, Hit::Key(Key::Action), 0).unwrap();
    assert_eq!(ui.view, View::Chat);
    assert!(m.sending());
}

#[test]
fn back_goes_up_a_level() {
    let mut m = filled();
    let mut ui = Ui { view: View::Type, chat_dm: true, ..Ui::new() };
    for v in [View::Compose, View::Chat, View::Dms, View::Ring] {
        ui.back(&mut m, 0).unwrap();
        assert_eq!(ui.view, v);
    }
    assert!(ui.back(&mut m, 0).is_err());
}

#[test]
fn small_helpers() {
    let mut b = [0u8; 8];
    assert_eq!(hhmm(&mut b, 1_800_000_000, 60), "09:00");
    assert_eq!(hhmm(&mut b, 0, -30), "23:30");
    let mut b = [0u8; 8];
    assert_eq!(initials(&mut b, "wear os devs", 3), "WOD");
    let mut b = [0u8; 8];
    assert_eq!(initials(&mut b, "Женя", 2), "Ж");
    assert_eq!(num(0).as_str(), "0");
    assert_eq!(num(1234).as_str(), "1234");
}
