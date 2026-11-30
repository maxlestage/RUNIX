//! Browser side of the pipeline island: the clock of the simulation.

use std::cell::Cell;

use paquets::prelude::*;

use super::{every, reduced_motion, watch_visibility};
use crate::islands::{Log, Sim, push_logs};

thread_local! {
    static CLOCK: Cell<bool> = const { Cell::new(false) };
    static AUTO: Cell<bool> = const { Cell::new(false) };
}

/// Starts the clock (once): every 100 ms, the scheduler advances while it has work.
pub fn run(sim: State<Sim>, logs: State<Vec<Log>>) {
    if CLOCK.with(|c| c.replace(true)) {
        return;
    }
    every(100, move || {
        if !sim.is_alive() || !sim.with(|s| s.active) {
            return;
        }
        let mut new = Vec::new();
        sim.update(|s| new = s.step());
        push_logs(logs, new);
    });
}

/// The first run starts by itself when the pipeline scrolls into view.
pub fn autostart(el: &web_sys::Element, sim: State<Sim>, logs: State<Vec<Log>>) {
    if reduced_motion() {
        return;
    }
    watch_visibility(el, 0.35, move |visible| {
        if !visible || AUTO.with(|a| a.replace(true)) {
            return;
        }
        if sim.is_alive() && !sim.with(|s| s.started) {
            let mut new = Vec::new();
            sim.update(|s| new = s.start());
            push_logs(logs, new);
            run(sim, logs);
        }
    });
}
