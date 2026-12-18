//! Discord data into the watch's packed payloads (`watchcord-wire` documents each layout). Every payload stays under
//! `wire::PAYLOAD_MAX`: lists are cut where the next entry wouldn't fit, messages from the newest back.
use crate::discord;
use serde_json::Value;
use std::collections::HashMap;
use watchcord_wire as wire;

pub struct Row {
    pub id: u64,
    pub kind: u8,
    pub unread: bool,
    pub mentions: i32,
    pub name: String,
}

/// Longest names the watch can show in a row; texts are cut by the string's u8 length.
const NAME_MAX: usize = 32;
const TEXT_MAX: usize = 255;

/// `s` cut to at most `max` bytes at a character boundary.
pub fn cut(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut i = max;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    &s[..i]
}

fn str8(out: &mut Vec<u8>, s: &str, max: usize) {
    let s = cut(s, max.min(255));
    out.push(s.len() as u8);
    out.extend_from_slice(s.as_bytes());
}

/// A colour for an id, from Discord's own avatar and role colours, as RGB565.
pub fn color(id: u64) -> u16 {
    const P: [(u8, u8, u8); 8] = [
        (88, 101, 242),  // blurple
        (59, 165, 93),   // green
        (250, 166, 26),  // yellow
        (237, 66, 69),   // red
        (235, 69, 158),  // fuchsia
        (26, 188, 156),  // teal
        (52, 152, 219),  // blue
        (155, 89, 182),  // purple
    ];
    let (r, g, b) = P[((id >> 22) ^ id) as usize % P.len()];
    ((r as u16 >> 3) << 11) | ((g as u16 >> 2) << 5) | (b as u16 >> 3)
}

fn clamp8(n: i32) -> u8 {
    n.clamp(0, 255) as u8
}

/// `n × (id ‖ mentions ‖ flags ‖ color ‖ name)` after `head`, as many as fit.
fn rows(head: Vec<u8>, rows: &[Row], kind: bool) -> Vec<u8> {
    let mut out = head;
    let n_at = out.len();
    out.push(0);
    let mut n = 0u8;
    for r in rows {
        let mut e = r.id.to_le_bytes().to_vec();
        if kind {
            e.push(r.kind);
            e.push(r.unread as u8);
            e.push(clamp8(r.mentions));
        } else {
            e.push(clamp8(r.mentions));
            e.push(r.unread as u8);
            e.extend_from_slice(&color(r.id).to_le_bytes());
        }
        str8(&mut e, &r.name, NAME_MAX);
        // shortcut: a list longer than one reply is cut at the end; page it if someone has 60+ servers
        if out.len() + e.len() > wire::PAYLOAD_MAX || n == u8::MAX {
            break;
        }
        out.extend(e);
        n += 1;
    }
    out[n_at] = n;
    out
}

pub fn home(dm_mentions: i32, dm_unread: usize, guilds: &[Row]) -> Vec<u8> {
    rows(vec![clamp8(dm_mentions), clamp8(dm_unread as i32)], guilds, false)
}

pub fn dms(dms: &[Row]) -> Vec<u8> {
    rows(vec![], dms, false)
}

pub fn channels(chans: &[Row]) -> Vec<u8> {
    rows(vec![], chans, true)
}

/// `page` oldest first: the newest that fit, still oldest first.
pub fn messages(page: &[Value], more: bool, typing: &str, me: &str, names: &HashMap<String, String>) -> Vec<u8> {
    let mut head = Vec::new();
    str8(&mut head, typing, NAME_MAX);
    let mut entries: Vec<Vec<u8>> = Vec::new();
    let mut size = head.len() + 2;
    let mut cut_off = false;
    for (i, m) in page.iter().enumerate().rev() {
        let mut flags = 0;
        if m["author"]["id"] == me {
            flags |= wire::MINE;
        }
        if discord::grouped(i.checked_sub(1).map(|p| &page[p]), m) {
            flags |= wire::GROUPED;
        }
        if discord::mentions_me(m, me) {
            flags |= wire::MENTIONS_ME;
        }
        let ts = chrono::DateTime::parse_from_rfc3339(m["timestamp"].as_str().unwrap_or("")).map(|t| t.timestamp() as u32).unwrap_or(0);
        let mut e = discord::snowflake(&m["id"]).to_le_bytes().to_vec();
        e.extend_from_slice(&ts.to_le_bytes());
        e.push(flags);
        e.extend_from_slice(&color(discord::snowflake(&m["author"]["id"])).to_le_bytes());
        let author = m["member"]["nick"].as_str().map(String::from).unwrap_or_else(|| discord::display_name(&m["author"]));
        str8(&mut e, &author, NAME_MAX);
        str8(&mut e, &discord::message_text(m, names), TEXT_MAX);
        if size + e.len() > wire::PAYLOAD_MAX || entries.len() == u8::MAX as usize {
            cut_off = true;
            break;
        }
        size += e.len();
        entries.push(e);
    }
    // the oldest one kept loses its group: the header it hangs under isn't sent
    if let Some(oldest) = entries.last_mut() {
        oldest[12] &= !wire::GROUPED;
    }
    let mut out = head;
    out.push((more || cut_off) as u8);
    out.push(entries.len() as u8);
    for e in entries.into_iter().rev() {
        out.extend(e);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn msg(id: u64, author: &str, text: &str, minute: u32) -> Value {
        json!({"id": id.to_string(), "type": 0, "author": {"id": author, "username": author}, "content": text,
               "timestamp": format!("2026-12-18T10:{minute:02}:00+00:00"), "mentions": []})
    }

    /// Decodes a messages payload the way the watch does.
    fn read(p: &[u8]) -> (String, bool, Vec<(u64, u8, String, String)>) {
        let mut r = wire::Reader::new(p);
        let typing = r.str().unwrap().to_string();
        let more = r.u8().unwrap() == 1;
        let n = r.u8().unwrap();
        let mut out = vec![];
        for _ in 0..n {
            let id = r.u64().unwrap();
            r.u32().unwrap();
            let flags = r.u8().unwrap();
            r.u16().unwrap();
            out.push((id, flags, r.str().unwrap().into(), r.str().unwrap().into()));
        }
        assert!(r.done());
        (typing, more, out)
    }

    #[test]
    fn messages_fit_and_keep_the_newest() {
        let long = "ж".repeat(300); // 600 bytes, cut at a char boundary
        let page: Vec<Value> = (0..40).map(|i| msg(100 + i, if i % 2 == 0 { "me" } else { "sam" }, &long, i as u32)).collect();
        let p = messages(&page, false, "Mira", "me", &HashMap::new());
        assert!(p.len() <= wire::PAYLOAD_MAX);
        let (typing, more, got) = read(&p);
        assert_eq!(typing, "Mira");
        assert!(more); // not all of them fit
        assert_eq!(got.last().unwrap().0, 139);
        assert!(got.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(got.iter().all(|m| m.3.len() <= TEXT_MAX && m.3.chars().all(|c| c == 'ж')));
        assert_eq!(got.last().unwrap().1 & wire::MINE, 0); // 139 is sam's
    }

    #[test]
    fn grouping_survives_the_cut() {
        let page = vec![msg(1, "sam", "a", 0), msg(2, "sam", "b", 1), msg(3, "sam", "c", 2)];
        let (_, more, got) = read(&messages(&page, false, "", "me", &HashMap::new()));
        assert!(!more);
        assert_eq!(got.iter().map(|m| m.1 & wire::GROUPED).collect::<Vec<_>>(), vec![0, wire::GROUPED, wire::GROUPED]);
    }

    #[test]
    fn long_lists_are_cut_to_one_reply() {
        let rows: Vec<Row> = (0..200).map(|i| Row { id: i, kind: 1, unread: i % 3 == 0, mentions: 300, name: "x".repeat(40) }).collect();
        let p = home(2, 1, &rows);
        assert!(p.len() <= wire::PAYLOAD_MAX);
        let mut r = wire::Reader::new(&p);
        assert_eq!((r.u8(), r.u8()), (Some(2), Some(1)));
        let n = r.u8().unwrap();
        assert!(n > 30);
        for i in 0..n as u64 {
            assert_eq!(r.u64(), Some(i));
            assert_eq!(r.u8(), Some(255)); // mentions clamp
            assert_eq!(r.u8(), Some((i % 3 == 0) as u8));
            r.u16().unwrap();
            assert_eq!(r.str().map(str::len), Some(NAME_MAX));
        }
        assert!(r.done());
    }
}
