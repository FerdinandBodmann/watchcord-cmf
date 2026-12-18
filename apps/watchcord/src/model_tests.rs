//! The model against a fake phone and relay: requests are opened with the pairing key like the relay does, replies
//! are sealed and cut into `R1A` records like FMC Companion sends them.
use super::*;

const CODE: &[u8] = b"abcd-efgh-ijkl-mnop-qr23";
const NOW_S: u64 = 1_800_000_000;

fn model() -> Model {
    let mut m = Model::new();
    m.key = wire::key_from_code(CODE);
    m
}

/// Sends every part that is due; returns the joined `http.request` payload and the rpc id.
fn drain(m: &mut Model, now: u32) -> Option<(u8, Vec<u8>)> {
    let mut joined = Vec::new();
    let mut id = 0;
    while let Some(msg) = m.poll(now, NOW_S) {
        let b = msg.as_bytes();
        assert_eq!(&b[..3], b"R1Q");
        id = b[3];
        joined.extend_from_slice(&b[7..]);
        m.sent(0, now);
    }
    (!joined.is_empty()).then_some((id, joined))
}

/// What the relay saw: `(ctr, op, args)`.
fn open(joined: &[u8]) -> (u64, u8, Vec<u8>) {
    assert_eq!(joined[0], rpc::http::POST);
    let url_len = joined[1] as usize;
    assert_eq!(&joined[2..2 + url_len], URL.as_bytes());
    let mut body = joined[2 + url_len..].to_vec();
    let key = wire::key_from_code(CODE).unwrap();
    let (ctr, op, args) = wire::open_request(&key, &mut body).expect("sealed with the pairing key");
    (ctr, op, args.to_vec())
}

/// The phone's answer: HTTP `code` with `body`, as R1A records.
fn records(id: u8, code: u16, body: &[u8]) -> Vec<Vec<u8>> {
    let mut recs = vec![[code.to_le_bytes(), (body.len() as u16).to_le_bytes()].concat()];
    recs.extend(body.chunks(rpc::RECORD_MAX).map(<[u8]>::to_vec));
    let total = recs.len() as u8;
    recs.into_iter().enumerate().map(|(i, r)| [&b"R1A"[..], &[id, rpc::OK, i as u8, total], &r].concat()).collect()
}

fn sealed(ctr: u64, status: u8, payload: &[u8]) -> Vec<u8> {
    let key = wire::key_from_code(CODE).unwrap();
    let mut out = vec![0; wire::BODY_MAX];
    let n = wire::reply(&key, ctr, status, payload, &mut out).unwrap();
    out.truncate(n);
    out
}

fn deliver(m: &mut Model, id: u8, code: u16, body: &[u8], now: u32) -> Got {
    let mut last = Got::Nothing;
    for r in records(id, code, body) {
        let g = m.reply(&r, now);
        if g != Got::Nothing {
            last = g;
        }
    }
    last
}

fn str8(v: &mut Vec<u8>, s: &str) {
    v.push(s.len() as u8);
    v.extend_from_slice(s.as_bytes());
}

fn home_payload() -> Vec<u8> {
    let mut p = vec![2, 1, 2];
    for (id, name) in [(11u64, "Wear OS Devs"), (12, "Rust")] {
        p.extend_from_slice(&id.to_le_bytes());
        p.extend_from_slice(&[3, wire::UNREAD]);
        p.extend_from_slice(&0x5AFFu16.to_le_bytes());
        str8(&mut p, name);
    }
    p
}

fn msgs_payload(ids: std::ops::Range<u64>, more: bool) -> Vec<u8> {
    let mut p = vec![];
    str8(&mut p, "Mira");
    p.push(more as u8);
    p.push(ids.end.saturating_sub(ids.start) as u8);
    for id in ids {
        p.extend_from_slice(&id.to_le_bytes());
        p.extend_from_slice(&1_800_000_000u32.to_le_bytes());
        p.push(0);
        p.extend_from_slice(&0xF800u16.to_le_bytes());
        str8(&mut p, "Sam");
        str8(&mut p, "hello there");
    }
    p
}

#[test]
fn home_round_trip() {
    let mut m = model();
    m.ask(Req::Home, 0);
    let (id, joined) = drain(&mut m, 0).unwrap();
    let (ctr, op, args) = open(&joined);
    assert_eq!((op, args.len()), (wire::OP_HOME, 0));
    assert_eq!(ctr >> 16, NOW_S);
    assert!(m.busy());
    assert_eq!(deliver(&mut m, id, 200, &sealed(ctr, wire::OK, &home_payload()), 10), Got::Changed);
    assert_eq!(m.status, Status::Ok);
    assert_eq!(m.d.guilds().len(), 2);
    assert_eq!(m.d.guilds()[0].name.as_str(), "Wear OS Devs");
    assert_eq!((m.d.guilds()[1].mentions, m.d.guilds()[1].unread), (3, true));
    assert_eq!((m.d.dm_mentions, m.d.dm_unread), (2, 1));
    assert!(!m.busy());
}

#[test]
fn a_reply_for_another_request_or_key_is_refused() {
    let mut m = model();
    m.ask(Req::Home, 0);
    let (id, joined) = drain(&mut m, 0).unwrap();
    let (ctr, _, _) = open(&joined);
    deliver(&mut m, id, 200, &sealed(ctr + 1, wire::OK, &home_payload()), 10);
    assert_eq!(m.status, Status::Unpaired);
    assert!(m.d.guilds().is_empty());

    m.ask(Req::Home, 20);
    let (id, _) = drain(&mut m, 20).unwrap();
    deliver(&mut m, id, 403, b"", 30);
    assert_eq!(m.status, Status::Unpaired);
}

#[test]
fn a_send_keeps_its_counter_when_retried_and_clears_the_draft() {
    let mut m = model();
    m.draft[..2].copy_from_slice(b"hi");
    m.draft_len = 2;
    m.ask(Req::Send(77), 0);
    let (_, first) = drain(&mut m, 0).unwrap();
    let (ctr, op, args) = open(&first);
    assert_eq!(op, wire::OP_SEND);
    assert_eq!(args, [&77u64.to_le_bytes()[..], b"hi"].concat());
    // the phone stays silent: the same sealed request goes again
    let (id, again) = drain(&mut m, 3_000).unwrap();
    assert_eq!(open(&again).0, ctr);
    assert!(m.silent());
    assert_eq!(deliver(&mut m, id, 200, &sealed(ctr, wire::OK, &5u64.to_le_bytes()), 3_100), Got::Sent);
    assert_eq!(m.draft_len, 0);
}

#[test]
fn messages_newest_then_older_page_then_back() {
    let mut m = model();
    m.ask(Req::Messages { channel: 9, before: 0 }, 0);
    let (id, j) = drain(&mut m, 0).unwrap();
    let (ctr, _, args) = open(&j);
    assert_eq!(args, [9u64.to_le_bytes(), 0u64.to_le_bytes()].concat());
    deliver(&mut m, id, 200, &sealed(ctr, wire::OK, &msgs_payload(100..130, true)), 1);
    assert_eq!((m.d.msgs().len(), m.d.more, m.d.typing.as_str()), (30, true, "Mira"));

    // 20 older ones: 40 fit, the 10 newest drop and the chat is detached
    m.ask(Req::Messages { channel: 9, before: 100 }, 2);
    let (id, j) = drain(&mut m, 2).unwrap();
    let ctr = open(&j).0;
    deliver(&mut m, id, 200, &sealed(ctr, wire::OK, &msgs_payload(80..100, false)), 3);
    let ids: Vec<u64> = m.d.msgs().iter().map(|x| x.id).collect();
    assert_eq!(ids, (80..120).collect::<Vec<_>>());
    assert!(m.d.detached && !m.d.more);

    // a poll while detached changes nothing
    m.ask(Req::Messages { channel: 9, before: 0 }, 4);
    let (id, j) = drain(&mut m, 4).unwrap();
    deliver(&mut m, id, 200, &sealed(open(&j).0, wire::OK, &msgs_payload(100..131, true)), 5);
    assert_eq!(m.d.msgs()[0].id, 80);

    // back at the bottom: the newest page replaces it
    m.attach(6);
    let (id, j) = drain(&mut m, 6).unwrap();
    deliver(&mut m, id, 200, &sealed(open(&j).0, wire::OK, &msgs_payload(100..131, true)), 7);
    assert_eq!((m.d.msgs()[0].id, m.d.msgs().last().unwrap().id), (100, 130));
}

#[test]
fn broken_payloads_change_nothing() {
    let mut m = model();
    m.ask(Req::Home, 0);
    let (id, j) = drain(&mut m, 0).unwrap();
    let mut p = home_payload();
    p.pop(); // the last name is cut
    deliver(&mut m, id, 200, &sealed(open(&j).0, wire::OK, &p), 1);
    assert_eq!(m.status, Status::Failed);
    assert!(m.d.guilds().is_empty());
}

#[test]
fn relay_errors_and_phone_statuses_show() {
    let mut m = model();
    m.ask(Req::Dms, 0);
    let (id, j) = drain(&mut m, 0).unwrap();
    deliver(&mut m, id, 200, &sealed(open(&j).0, wire::ERR, b"Token rejected"), 1);
    assert_eq!((m.status, m.reason.as_str()), (Status::Failed, "Token rejected"));

    m.ask(Req::Dms, 2);
    let (id, _) = drain(&mut m, 2).unwrap();
    m.reply(&[b'R', b'1', b'A', id, rpc::ASK, 0, 0], 3);
    assert_eq!(m.status, Status::Ask);
    // asked again by itself
    assert!(drain(&mut m, 3 + 10_000).is_some());
}

#[test]
fn no_key_no_request() {
    let mut m = Model::new();
    m.ask(Req::Home, 0);
    assert!(drain(&mut m, 0).is_none());
}

#[test]
fn key_survives_storage() {
    let m = model();
    let mut blob = [0; 4 + wire::KEY];
    let n = m.save(&mut blob);
    let mut back = Model::new();
    back.load(&blob[..n]);
    assert_eq!(back.key, m.key);
    back.load(b"junk");
    assert_eq!(back.key, m.key);
}

#[test]
fn days_since_epoch() {
    assert_eq!(days(1970, 1, 1), 0);
    assert_eq!(days(2026, 12, 18), 20_805);
}
