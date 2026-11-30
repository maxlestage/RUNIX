//! Browser side of the lab island: the clock of the simulated fleet, which only runs
//! while the lab is on screen.

use std::cell::Cell;
use std::rc::Rc;

use paquets::prelude::*;

use super::{every, reduced_motion, watch_visibility};
use crate::islands::{Lab, Log, push_logs};

thread_local! {
    static CLOCK: Cell<bool> = const { Cell::new(false) };
}

/// Starts the clock (once): every 100 ms the scheduler of the lab advances.
pub fn start(el: &web_sys::Element, lab: State<Lab>, logs: State<Vec<Log>>) {
    if reduced_motion() || CLOCK.with(|c| c.replace(true)) {
        return;
    }
    let visible = Rc::new(Cell::new(false));
    watch_visibility(el, 0.1, {
        let visible = visible.clone();
        move |now| visible.set(now)
    });
    every(100, move || {
        if !visible.get() || !lab.is_alive() {
            return;
        }
        let mut new = Vec::new();
        lab.update(|l| new = l.step());
        push_logs(logs, new);
    });
}
