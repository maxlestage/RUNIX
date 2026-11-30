//! Browser side of the Mac agent island: its clock, and its first start when it scrolls
//! into view.

use std::cell::Cell;

use paquets::prelude::*;

use super::{every, reduced_motion, watch_visibility};
use crate::islands::{Log, MacAgent, push_logs};

thread_local! {
    static CLOCK: Cell<bool> = const { Cell::new(false) };
    static AUTO: Cell<bool> = const { Cell::new(false) };
}

/// Starts the clock (once): every 100 ms the agent advances while it has work.
pub fn run(agent: State<MacAgent>, logs: State<Vec<Log>>) {
    if CLOCK.with(|c| c.replace(true)) {
        return;
    }
    every(100, move || {
        if !agent.is_alive() || !agent.with(MacAgent::active) {
            return;
        }
        let mut new = Vec::new();
        agent.update(|a| new = a.step());
        push_logs(logs, new);
    });
}

/// The agent starts by itself when it scrolls into view.
pub fn autostart(el: &web_sys::Element, agent: State<MacAgent>, logs: State<Vec<Log>>) {
    if reduced_motion() {
        return;
    }
    watch_visibility(el, 0.3, move |visible| {
        if !visible || AUTO.with(|a| a.replace(true)) {
            return;
        }
        if agent.is_alive() && agent.with(|a| a.phase == crate::islands::AgentPhase::Stopped) {
            let mut new = Vec::new();
            agent.update(|a| new = a.start());
            push_logs(logs, new);
            run(agent, logs);
        }
    });
}
