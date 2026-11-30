//! Browser side of the terminal island: types the session in a loop while it is on
//! screen.

use std::cell::Cell;
use std::rc::Rc;

use paquets::prelude::*;

use super::{reduced_motion, request_frame, watch_visibility};
use crate::islands::session_ticks;

/// Milliseconds per tick (one typed character).
const TICK: f64 = 42.0;
/// Ticks the finished session stays before it is typed again.
const PAUSE: usize = 90;

pub fn start(el: &web_sys::Element, tick: State<usize>) {
    if reduced_motion() {
        return;
    }
    let total = session_ticks();
    tick.set(0);
    let visible = Rc::new(Cell::new(false));
    let running = Rc::new(Cell::new(false));
    watch_visibility(el, 0.25, {
        let visible = visible.clone();
        move |now| {
            visible.set(now);
            if !now || running.replace(true) {
                return;
            }
            let visible = visible.clone();
            let running = running.clone();
            let mut last = None;
            let mut elapsed = 0.0;
            request_frame(move |time| {
                if !tick.is_alive() {
                    return false;
                }
                if !visible.get() {
                    // Resumes where it stopped when it comes back on screen.
                    running.set(false);
                    return false;
                }
                let before = last.replace(time).unwrap_or(time);
                elapsed += (time - before).min(100.0);
                let at = tick.get();
                let mut next = at;
                while elapsed >= TICK {
                    elapsed -= TICK;
                    next += 1;
                }
                if next >= total + PAUSE {
                    next = 0;
                }
                if next != at {
                    tick.set(next);
                }
                true
            });
        }
    });
}
