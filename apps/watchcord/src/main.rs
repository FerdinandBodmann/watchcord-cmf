//! Watchcord for the CMF Watch 3 Pro (and Watch Pro 2): Discord on the wrist, ported from the Wear OS Watchcord.
//!
//! The watch has no internet. Each screen asks the Watchcord relay (on your own computer, holding the Discord
//! session) through FMC Companion's `http.request`; bodies are sealed with the pairing code's key, since the BLE
//! channel can be read by anyone nearby with its key. `model.rs` is the requests and data, `screen.rs` the drawing
//! and taps, `relay/` (outside this crate) the other end.
//!
//! - First start: type the relay's pairing code on the keyboard.
//! - Ring: the crown turns the servers, tap the top one or Open; Messages opens DMs.
//! - Chat: the crown scrolls (older ones load at the top), new messages come every few seconds; + writes.
//! - BUTTON goes back a level, and leaves from the ring.
#![cfg_attr(any(target_os = "none", wp2_sim), no_main, cfg_attr(target_os = "none", no_std))]

#[cfg_attr(not(any(target_os = "none", wp2_sim)), allow(dead_code))]
mod keys;
#[cfg_attr(not(any(target_os = "none", wp2_sim)), allow(dead_code))]
mod model;
#[cfg_attr(not(any(target_os = "none", wp2_sim)), allow(dead_code))]
mod screen;

#[cfg(not(any(target_os = "none", wp2_sim)))]
fn main() {}

#[cfg(any(target_os = "none", wp2_sim))]
mod device {
    use crate::model::{self, Got, Model, days};
    use crate::screen::{Ui, View};
    use cmf_wp2_app::{Api, BUTTON, CROWN, MSG_MAX, PAUSE, RESUME, TOUCH_DOWN, TOUCH_UP};
    use cmf_wp2_ui::haptic::{Motor, TICK};
    use core::ptr::addr_of_mut;
    use watchcord_wire as wire;

    cmf_wp2_app::entry!(main);
    cmf_wp2_app::app_icon!();

    /// Longest press that still counts as a tap.
    const TAP_MS: u32 = 600;

    // kilobytes of lists and a 2 KiB body: off the 8 KiB stack
    static mut MODEL: Model = Model::new();
    static mut UI: Ui = Ui::new();

    /// The watch's UTC second and its zone's offset in minutes (0 if the phone never set one).
    fn clock(api: &Api) -> (u64, i32) {
        api.time().map_or((0, 0), |t| {
            let off = if t.utc_offset_min == i16::MIN { 0 } else { t.utc_offset_min as i32 };
            let local = days(t.year as i32, t.month as u32, t.day as u32) * 86_400
                + t.hour as i64 * 3600
                + t.minute as i64 * 60
                + t.second as i64;
            ((local - off as i64 * 60).max(0) as u64, off)
        })
    }

    fn main(api: &'static Api) -> i32 {
        let m = unsafe { &mut *addr_of_mut!(MODEL) };
        let ui = unsafe { &mut *addr_of_mut!(UI) };
        let mut blob = [0u8; 4 + wire::KEY];
        let n = api.load(&mut blob);
        if n > 0 {
            m.load(&blob[..n as usize]);
        }
        api.own_back(true); // BUTTON goes back a level; a no-op on a loader before ABI 1.3
        ui.view = if m.key.is_some() && model::url_ok() { View::Ring } else { View::Pair };
        if ui.view == View::Ring {
            m.ask(model::Req::Home, api.now());
        }
        let mut motor = Motor::new(api);
        let mut paused = false;
        let mut redraw = true;
        let mut touch: Option<(i32, i32, u32)> = None;
        let mut msg = [0u8; MSG_MAX];
        let mut saved = m.key;
        let mut polled = None;
        // the ring's focused server sits where the loader draws the time: the bar goes there, nowhere else
        let mut bar = true;
        loop {
            motor.update();
            if !paused {
                let poll = ui.poll(m);
                if poll != polled {
                    m.set_poll(poll, api.now());
                    polled = poll;
                }
                let (utc, off) = clock(api);
                while let Some(req) = m.poll(api.now(), utc) {
                    let r = api.send(&req); // -107 with no phone: the retry timer asks again
                    m.sent(r, api.now());
                    if r < 0 {
                        break;
                    }
                    redraw = true;
                }
                if redraw {
                    if bar != (ui.view != View::Ring) {
                        bar = !bar;
                        api.status_bar(bar); // -22 on a loader without it: the time stays over the ring
                    }
                    ui.offset_min = off;
                    ui.fit(m);
                    let mut s = api;
                    ui.draw(&mut s, m);
                    api.show();
                }
            }
            redraw = false;
            if m.key != saved {
                let k = m.save(&mut blob);
                api.save(&blob[..k]);
                saved = m.key;
            }
            let wait = if paused { u32::MAX } else { m.wait(api.now()).min(motor.wait().unwrap_or(u32::MAX)) };
            let e = api.event(wait);
            // every turn: the inbox holds 4 messages and a reply is up to 18
            while let Some(r) = api.recv(&mut msg) {
                match m.reply(r, api.now()) {
                    Got::Nothing => {}
                    Got::Changed => redraw = true,
                    Got::Sent => {
                        motor.play(TICK);
                        // the new message, at once
                        m.ask(model::Req::Messages { channel: ui.chat_id, before: 0 }, api.now());
                        redraw = true;
                    }
                }
            }
            if m.status == model::Status::Unpaired && ui.view != View::Pair {
                ui.view = View::Pair;
                redraw = true;
            }
            let Some(e) = e else { continue };
            match e.kind {
                BUTTON => {
                    if ui.back(m, api.now()).is_err() {
                        motor.off();
                        api.status_bar(true);
                        return 0;
                    }
                    redraw = true;
                }
                PAUSE => {
                    touch = None;
                    motor.off();
                    m.pause();
                    polled = None;
                    paused = true;
                }
                RESUME => {
                    paused = false;
                    m.resume(api.now());
                    redraw = true; // the loader repainted the old frame
                }
                CROWN if !paused => redraw |= ui.crown(m, e.delta, api.now()),
                // A tap acts on the finger's lift, at the place it went down (UP's x/y are unreliable).
                TOUCH_DOWN if !paused => touch = Some((e.x as i32, e.y as i32, api.now())),
                TOUCH_UP if !paused => {
                    let Some((x, y, at)) = touch.take() else { continue };
                    if api.now().wrapping_sub(at) > TAP_MS {
                        continue;
                    }
                    let hit = ui.hit(m, x, y);
                    match ui.act(m, hit, api.now()) {
                        Ok(true) => {
                            motor.play(TICK);
                            redraw = true;
                        }
                        Ok(false) => {}
                        Err(()) => {
                            motor.off();
                            api.status_bar(true);
                            return 0;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}
