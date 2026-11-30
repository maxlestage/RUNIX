//! Browser side of the Apple pipeline island: its clock, and its first run when it
//! scrolls into view.

use std::cell::Cell;

use paquets::prelude::*;

use super::{every, reduced_motion, watch_visibility};
use crate::islands::{ApplePipe, Log, push_logs};

thread_local! {
    static CLOCK: Cell<bool> = const { Cell::new(false) };
    static AUTO: Cell<bool> = const { Cell::new(false) };
}

/// Starts the clock (once): every 100 ms the pipeline advances while it runs.
pub fn run(pipe: State<ApplePipe>, logs: State<Vec<Log>>) {
    if CLOCK.with(|c| c.replace(true)) {
        return;
    }
    every(100, move || {
        if !pipe.is_alive() || !pipe.with(|p| p.active) {
            return;
        }
        let mut new = Vec::new();
        pipe.update(|p| new = p.step());
        push_logs(logs, new);
    });
}

/// The first run starts by itself when the pipeline scrolls into view.
pub fn autostart(el: &web_sys::Element, pipe: State<ApplePipe>, logs: State<Vec<Log>>) {
    if reduced_motion() {
        return;
    }
    watch_visibility(el, 0.3, move |visible| {
        if !visible || AUTO.with(|a| a.replace(true)) {
            return;
        }
        if pipe.is_alive() && !pipe.with(|p| p.started) {
            let mut new = Vec::new();
            pipe.update(|p| new = p.start());
            push_logs(logs, new);
            run(pipe, logs);
        }
    });
}
