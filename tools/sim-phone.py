#!/usr/bin/env python3
"""A fake FMC Companion and Watchcord relay for the SDK simulator, so the watch app can be tried end to end
without a watch, a phone or Discord.

    scripts/sim watchcord --tcp 7777 ...        (in fmctools/apps, built with WATCHCORD_RELAY set)
    python3 tools/sim-phone.py 7777             (pair the watch with: abcd efgh ijkl mnop qr23)

It answers the app's `http.request` messages like the companion does (R1A records, a 121-byte body chunk each)
and the requests like the relay does, sealed with AES-SIV under the pairing code's key, from sample data.
Needs `pip install cryptography`.
"""
import socket, struct, sys, time
from cryptography.hazmat.primitives.ciphers.aead import AESSIV
from cryptography.hazmat.primitives.kdf.hkdf import HKDF
from cryptography.hazmat.primitives import hashes

CODE = b"abcdefghijklmnopqr23"
KEY = HKDF(hashes.SHA256(), 64, b"watchcord pairing v1", b"watchcord body key").derive(CODE)
SIV = AESSIV(KEY)

def s8(s): b = s.encode()[:255]; return bytes([len(b)]) + b
def rgb(r, g, b): return struct.pack("<H", (r >> 3) << 11 | (g >> 2) << 5 | b >> 3)

GUILDS = [(11, "Wear OS Devs", 2, 1, rgb(88, 101, 242)), (12, "Pixel Club", 0, 1, rgb(52, 152, 219)),
          (13, "Rust Lang", 0, 0, rgb(237, 66, 69)), (14, "Iris Gang", 5, 1, rgb(59, 165, 93)),
          (15, "Big Nerds", 0, 0, rgb(26, 188, 156)), (16, "Design Crew", 0, 0, rgb(235, 69, 158)),
          (17, "Mod Workshop", 1, 1, rgb(160, 130, 40)), (18, "No Ops", 0, 0, rgb(60, 70, 90)),
          (19, "Sigma", 0, 1, rgb(155, 89, 182)), (20, "Linux Rice", 0, 0, rgb(250, 166, 26))]
CHANS = [(100, 0, 0, 0, "INFORMATION"), (101, 1, 0, 0, "rules"), (102, 1, 1, 0, "announcements"),
         (103, 0, 0, 0, "TEXT"), (104, 1, 1, 2, "general"), (105, 1, 0, 0, "off-topic"), (106, 2, 0, 0, "Lounge")]
DMS = [(200, "Mira", 2), (201, "Jonas", 1), (202, "Sam", 0)]
MSGS = {104: [(300, "Sam", 0, "how does it feel on the CMF Watch 3 Pro?"),
              (301, "You", 1, "smooth, even with Discord going through the phone"),
              (302, "Mira", 4, "@You ship it already!")]}
next_id = 400

def answer(op, args):
    global next_id
    if op == 1:  # home
        p = bytes([3, 1, len(GUILDS)])
        for gid, name, men, unread, col in GUILDS:
            p += struct.pack("<QBB", gid, men, unread) + col + s8(name)
        return 0, p
    if op == 5:  # dms
        p = bytes([len(DMS)])
        for i, name, men in DMS:
            p += struct.pack("<QBB", i, men, int(men > 0)) + rgb(235, 69, 158) + s8(name)
        return 0, p
    if op == 2:  # channels
        p = bytes([len(CHANS)])
        for cid, kind, unread, men, name in CHANS:
            p += struct.pack("<QBBB", cid, kind, unread, men) + s8(name)
        return 0, p
    if op == 3:  # messages
        cid, before = struct.unpack("<QQ", args)
        msgs = [m for m in MSGS.get(cid, []) if before == 0 or m[0] < before]
        p = s8("Mira" if cid == 104 else "") + bytes([0, len(msgs)])
        for mid, author, flags, text in msgs:
            p += struct.pack("<QIB", mid, int(time.time()) - 600 + mid, flags) + rgb(250, 166, 26) + s8(author) + s8(text)
        return 0, p
    if op == 4:  # send
        cid = struct.unpack("<Q", args[:8])[0]
        next_id += 1
        MSGS.setdefault(cid, []).append((next_id, "You", 1, args[8:].decode()))
        return 0, struct.pack("<Q", next_id)
    return 1, b"Update the relay"

def relay(body):
    """The relay: (http code, body)."""
    try:
        clear = SIV.decrypt(body, [b"watchcord/1/req"])
    except Exception:
        return 403, b""
    op, ctr, args = clear[0], struct.unpack("<Q", clear[1:9])[0], clear[9:]
    status, payload = answer(op, args)
    print(f"  relay: op {op} ctr {ctr >> 16}:{ctr & 0xffff} -> {len(payload)} B", flush=True)
    return 200, SIV.encrypt(bytes([status]) + payload, [b"watchcord/1/res", struct.pack("<Q", ctr)])

def main(port):
    sock = socket.create_connection(("127.0.0.1", port))
    f = sock.makefile("rw")
    parts = {}
    for line in f:
        m = bytes.fromhex(line.strip())
        if m[:3] != b"R1Q" or m[4] != 0x41:
            continue
        rid, idx, total, chunk = m[3], m[5], m[6], m[7:]
        parts.setdefault(rid, {})[idx] = chunk
        if len(parts[rid]) < total:
            continue
        joined = b"".join(parts.pop(rid)[i] for i in range(total))
        url_len = joined[1]
        print(f"phone: POST {joined[2:2 + url_len].decode()} ({len(joined) - 2 - url_len} B)", flush=True)
        code, body = relay(joined[2 + url_len:])
        recs = [struct.pack("<HH", code, len(body))] + [body[i:i + 121] for i in range(0, len(body), 121)]
        for i, r in enumerate(recs):
            f.write((b"R1A" + bytes([rid, 0, i, len(recs)]) + r).hex() + "\n")
            f.flush()
            time.sleep(0.04)  # the watch's inbox holds 4 messages: pace like BLE does

if __name__ == "__main__":
    main(int(sys.argv[1]) if len(sys.argv) > 1 else 7777)
