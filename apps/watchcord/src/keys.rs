//! The on-screen keyboard's layout, from the Authenticator app (fmctools/apps, MIT). Drawing and input are in
//! `screen.rs`.
//! The row layout is adapted from cmf-watch-sdk PR 34 (MIT).

/*
MIT License

Copyright (c) 2026 Egor Kolesnikov

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
*/

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Ch(u8),
    Shift,
    Del,
    Sym,
    Space,
    Action,
}

pub fn each_key(symbols: bool, mut visit: impl FnMut(Key, i32, i32, i32)) {
    for (row, y) in [184, 242, 300, 358].into_iter().enumerate() {
        let (letters, width): (&[u8], i32) = match (row, symbols) {
            (0, false) => (b"qwertyuiop", 44),
            (0, true) => (b"1234567890", 44),
            (1, false) => (b"asdfghjkl", 44),
            (1, true) => (b"@#&-+()/'", 44),
            (2, false) => (b"zxcvbnm", 42),
            (2, true) => (b"\"*:;!?,", 42),
            _ => (b"", 0),
        };
        let total = match row {
            2 => 7 * width + 92,
            3 => 286,
            _ => letters.len() as i32 * width,
        };
        let mut x = 233 - total / 2;
        let mut key = |kind, w| {
            visit(kind, x, y, w);
            x += w;
        };
        if row == 2 {
            key(if symbols { Key::Ch(b'.') } else { Key::Shift }, 46);
        }
        for &letter in letters {
            key(Key::Ch(letter), width);
        }
        if row == 2 {
            key(Key::Del, 46);
        } else if row == 3 {
            key(Key::Sym, 54);
            key(Key::Space, 174);
            key(Key::Action, 58);
        }
    }
}
