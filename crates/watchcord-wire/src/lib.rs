#![no_std]
//! Watchcord's protocol between the watch app and the relay, shared by both so the bytes can't drift apart.
//!
//! The watch reaches the relay only through FMC Companion's `http.request` (one `POST` per call, a reply body of at
//! most 2048 bytes). The BLE channel between watch and phone is readable by anyone nearby who has the channel key, so
//! every body is sealed with AES-SIV under a key both sides derive from the pairing code the relay prints:
//!
//! - request body: `tag(16) ‖ seal(op ‖ ctr:u64 ‖ args)`, associated data [`REQ`];
//! - reply body: `tag(16) ‖ seal(status ‖ payload)`, associated data [`RES`] and the request's `ctr`, so an old reply
//!   can't stand in for a new one.
//!
//! `ctr` is the watch's UTC second `<< 16` plus a sequence number; the relay refuses one it has seen or one more than
//! [`WINDOW_S`] from its own clock, so a recorded "send" can't be replayed.
//!
//! All numbers little-endian; a string is `len:u8 ‖ UTF-8`.

use aes_siv::aead::KeyInit;
use aes_siv::siv::Aes256Siv;
use hkdf::Hkdf;
use sha2::Sha256;

pub const KEY: usize = 64;
pub const TAG: usize = 16;
/// The pairing code: 20 characters of `a-z2-7` (100 bits), spaces and dashes ignored.
pub const CODE_LEN: usize = 20;
pub const CODE_ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
/// FMC Companion's reply body limit.
pub const BODY_MAX: usize = 2048;
/// The most a reply's payload can hold: the body minus the tag and the status byte.
pub const PAYLOAD_MAX: usize = BODY_MAX - TAG - 1;
/// How far a request's second may be from the relay's clock.
pub const WINDOW_S: u64 = 600;

pub const REQ: &[u8] = b"watchcord/1/req";
pub const RES: &[u8] = b"watchcord/1/res";

/// `[]` → home: `dm_mentions:u8 ‖ dm_unread:u8 ‖ n:u8 ‖ n × guild`, guild = `id:u64 ‖ mentions:u8 ‖ flags:u8 ‖
/// color:u16 ‖ name`.
pub const OP_HOME: u8 = 1;
/// `guild:u64` → `n:u8 ‖ n × row`, row = `id:u64 ‖ kind:u8 ‖ flags:u8 ‖ mentions:u8 ‖ name` ([`KIND_CATEGORY`]…).
pub const OP_CHANNELS: u8 = 2;
/// `channel:u64 ‖ before:u64` (0: the newest) → `typing ‖ more:u8 ‖ n:u8 ‖ n × message`, oldest first, message =
/// `id:u64 ‖ unix_s:u32 ‖ flags:u8 ‖ color:u16 ‖ author ‖ text`. Opening a channel marks it read.
pub const OP_MESSAGES: u8 = 3;
/// `channel:u64 ‖ UTF-8 text` → `id:u64` of the new message.
pub const OP_SEND: u8 = 4;
/// `[]` → `n:u8 ‖ n × dm`, dm = `id:u64 ‖ mentions:u8 ‖ flags:u8 ‖ color:u16 ‖ name`.
pub const OP_DMS: u8 = 5;

pub const OK: u8 = 0;
/// Payload: a short reason to show (`"Discord said no"`).
pub const ERR: u8 = 1;

/// Row and message flags.
pub const UNREAD: u8 = 1;
pub const MINE: u8 = 1;
/// Same author as the message before, within 7 minutes: drawn under its header.
pub const GROUPED: u8 = 2;
pub const MENTIONS_ME: u8 = 4;

pub const KIND_CATEGORY: u8 = 0;
pub const KIND_TEXT: u8 = 1;
pub const KIND_VOICE: u8 = 2;

/// The key for a pairing code; `None` unless it has exactly [`CODE_LEN`] characters of [`CODE_ALPHABET`].
pub fn key_from_code(code: &[u8]) -> Option<[u8; KEY]> {
    let mut norm = [0u8; CODE_LEN];
    let mut n = 0;
    for &c in code {
        let c = c.to_ascii_lowercase();
        if c == b' ' || c == b'-' {
            continue;
        }
        if n == CODE_LEN || !CODE_ALPHABET.contains(&c) {
            return None;
        }
        norm[n] = c;
        n += 1;
    }
    if n != CODE_LEN {
        return None;
    }
    let mut key = [0; KEY];
    Hkdf::<Sha256>::new(Some(b"watchcord pairing v1"), &norm).expand(b"watchcord body key", &mut key).ok()?;
    Some(key)
}

fn seal(key: &[u8; KEY], aad: &[&[u8]], data: &mut [u8]) -> Option<[u8; TAG]> {
    Aes256Siv::new(key.into()).encrypt_in_place_detached(aad.iter().copied(), data).ok().map(Into::into)
}

fn open(key: &[u8; KEY], aad: &[&[u8]], tag: &[u8; TAG], data: &mut [u8]) -> bool {
    Aes256Siv::new(key.into()).decrypt_in_place_detached(aad.iter().copied(), data, tag.into()).is_ok()
}

/// A sealed request into `out`; its length, `None` if it doesn't fit.
pub fn request(key: &[u8; KEY], ctr: u64, op: u8, args: &[u8], out: &mut [u8]) -> Option<usize> {
    let n = TAG + 9 + args.len();
    let body = out.get_mut(..n)?;
    body[TAG] = op;
    body[TAG + 1..TAG + 9].copy_from_slice(&ctr.to_le_bytes());
    body[TAG + 9..].copy_from_slice(args);
    let (tag, data) = body.split_at_mut(TAG);
    tag.copy_from_slice(&seal(key, &[REQ], data)?);
    Some(n)
}

/// A request body opened in place: `(ctr, op, args)`.
pub fn open_request<'a>(key: &[u8; KEY], body: &'a mut [u8]) -> Option<(u64, u8, &'a [u8])> {
    if body.len() < TAG + 9 {
        return None;
    }
    let (tag, data) = body.split_at_mut(TAG);
    if !open(key, &[REQ], (&*tag).try_into().ok()?, data) {
        return None;
    }
    let ctr = u64::from_le_bytes(data[1..9].try_into().ok()?);
    Some((ctr, data[0], &data[9..]))
}

/// A sealed reply to request `ctr` into `out`; its length, `None` if the payload is over [`PAYLOAD_MAX`].
pub fn reply(key: &[u8; KEY], ctr: u64, status: u8, payload: &[u8], out: &mut [u8]) -> Option<usize> {
    if payload.len() > PAYLOAD_MAX {
        return None;
    }
    let n = TAG + 1 + payload.len();
    let body = out.get_mut(..n)?;
    body[TAG] = status;
    body[TAG + 1..].copy_from_slice(payload);
    let (tag, data) = body.split_at_mut(TAG);
    tag.copy_from_slice(&seal(key, &[RES, &ctr.to_le_bytes()], data)?);
    Some(n)
}

/// A reply body to request `ctr` opened in place: `(status, payload)`.
pub fn open_reply<'a>(key: &[u8; KEY], ctr: u64, body: &'a mut [u8]) -> Option<(u8, &'a [u8])> {
    if body.len() < TAG + 1 {
        return None;
    }
    let (tag, data) = body.split_at_mut(TAG);
    if !open(key, &[RES, &ctr.to_le_bytes()], (&*tag).try_into().ok()?, data) {
        return None;
    }
    Some((data[0], &data[1..]))
}

/// Reads a payload front to back; every getter is `None` past the end. Copy it to read ahead.
#[derive(Clone, Copy)]
pub struct Reader<'a> {
    b: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Reader { b }
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.b.len() < n {
            return None;
        }
        let (h, t) = self.b.split_at(n);
        self.b = t;
        Some(h)
    }
    pub fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    pub fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    pub fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    pub fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    /// A string; invalid UTF-8 fails the read (the relay only sends whole characters).
    pub fn str(&mut self) -> Option<&'a str> {
        let n = self.u8()? as usize;
        core::str::from_utf8(self.take(n)?).ok()
    }
    pub fn done(&self) -> bool {
        self.b.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &[u8] = b"abcd-efgh-ijkl-mnop-qr23";

    #[test]
    fn codes() {
        assert!(key_from_code(CODE).is_some());
        assert_eq!(key_from_code(CODE), key_from_code(b"ABCD EFGH IJKL MNOP QR23"));
        assert!(key_from_code(b"abcd").is_none());
        assert!(key_from_code(b"abcdefghijklmnopqr018").is_none()); // 0, 1, 8: not base32
        assert!(key_from_code(b"abcdefghijklmnopqr234").is_none()); // 21 characters
        assert_ne!(key_from_code(CODE), key_from_code(b"abcdefghijklmnopqr22"));
    }

    #[test]
    fn round_trips_and_binds_the_reply_to_its_request() {
        let k = key_from_code(CODE).unwrap();
        let mut b = [0u8; 64];
        let n = request(&k, 42, OP_SEND, b"hi", &mut b).unwrap();
        assert_ne!(&b[TAG + 9..n], b"hi"); // sealed
        assert_eq!(open_request(&k, &mut b[..n]), Some((42, OP_SEND, &b"hi"[..])));

        let n = reply(&k, 42, OK, b"payload", &mut b).unwrap();
        let mut copy = b;
        assert!(open_reply(&k, 43, &mut copy[..n]).is_none()); // another request's reply
        assert_eq!(open_reply(&k, 42, &mut b[..n]), Some((OK, &b"payload"[..])));
    }

    #[test]
    fn refuses_tampering_and_other_keys() {
        let k = key_from_code(CODE).unwrap();
        let other = key_from_code(b"zzzzzzzzzzzzzzzzzzzz").unwrap();
        let mut b = [0u8; 64];
        let n = request(&k, 1, OP_HOME, &[], &mut b).unwrap();
        let mut copy = b;
        assert!(open_request(&other, &mut copy[..n]).is_none());
        b[n - 1] ^= 1;
        assert!(open_request(&k, &mut b[..n]).is_none());
        assert!(reply(&k, 1, OK, &[0; PAYLOAD_MAX + 1], &mut [0; 4096]).is_none());
    }

    #[test]
    fn reader() {
        let b = [7, 1, 0, 2, 0, 0, 0, 2, b'h', b'i', 2, 0xff, 0xfe];
        let mut r = Reader::new(&b);
        assert_eq!((r.u8(), r.u16(), r.u32(), r.str()), (Some(7), Some(1), Some(2), Some("hi")));
        assert_eq!(r.str(), None); // not UTF-8
        assert_eq!(Reader::new(&[1, 2]).u32(), None);
    }
}
