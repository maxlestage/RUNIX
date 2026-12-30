//! The log of a job in the memory of the server. A server keeps the logs of years: that of
//! a job that ended is kept as the database keeps it, compressed, and opened when someone
//! reads it; nobody read it for a while, it is left in the database, if there is one.

use std::borrow::Cow;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use runix_db::{Db, Packed};
use runix_executor::Stream;
use runix_runner::phases::{self, StepTime};
use runix_runner::protocol::Line;
use serde::{Deserialize, Serialize};

use crate::folded::{self, Open};

/// The lines of a job: the first ones compressed, once it ended, then the others.
#[derive(Clone, Default)]
pub(crate) struct Log {
    packed: Option<Closed>,
    rest: Vec<Line>,
    /// What is asked of the logs of every job at once: read once, until a line comes.
    said: OnceLock<Said>,
    /// The database has it too.
    told: bool,
}

/// Where the database has the log of a job.
#[derive(Clone)]
pub(crate) struct Place {
    pub(crate) db: Db,
    pub(crate) pipeline: u64,
    pub(crate) job: usize,
}

impl Place {
    async fn ask(&self) -> Result<Packed, String> {
        match self.db.log(self.pipeline, self.job).await {
            Ok(Some(packed)) => Ok(packed),
            Ok(None) => Err("the database does not have it any more".into()),
            Err(e) => Err(e.to_string()),
        }
    }

    /// What it has there. The server waits for it, as for what it writes, when it was not
    /// brought before ([`Away::bring`]).
    fn read(&self) -> Result<Packed, String> {
        use tokio::runtime::{Handle, RuntimeFlavor};
        let runtime = Handle::try_current().map_err(|e| e.to_string())?;
        if runtime.runtime_flavor() == RuntimeFlavor::CurrentThread {
            return Err("nothing else can run meanwhile".into());
        }
        tokio::task::block_in_place(|| runtime.block_on(self.ask()))
    }
}

/// A log that is in the database only.
pub(crate) struct Away(Arc<Held>);

impl Away {
    /// Brings it here, for those who will read it under the lock of the server.
    pub(crate) async fn bring(self) {
        let Some(place) = &self.0.place else { return };
        // What cannot be read now is told by who reads it.
        if let Ok(packed) = place.ask().await {
            *self.0.lock() = Some((packed, Instant::now()));
            folded::opened(&self.0);
        }
    }
}

/// The first `lines` lines, `raw` bytes before they were compressed into `stored`.
#[derive(Clone)]
struct Closed {
    lines: usize,
    raw: u64,
    stored: u64,
    held: Arc<Held>,
}

/// Compressed lines, here (and since when nobody read them) or in the database only.
struct Held {
    here: Mutex<Option<(Packed, Instant)>>,
    place: Option<Place>,
}

impl Held {
    fn lock(&self) -> MutexGuard<'_, Option<(Packed, Instant)>> {
        self.here.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Open for Held {
    fn fold(&self, idle: Duration) -> bool {
        let mut here = self.lock();
        match &*here {
            Some((_, read)) if read.elapsed() < idle => true,
            Some(_) if self.place.is_some() => {
                *here = None;
                folded::freed();
                false
            }
            _ => false,
        }
    }
}

impl Closed {
    fn new(packed: Packed, place: Option<Place>) -> Closed {
        let new = Closed {
            lines: packed.lines,
            raw: packed.raw,
            stored: packed.stored,
            held: Arc::new(Held {
                here: Mutex::new(packed.data.is_some().then(|| (packed, Instant::now()))),
                place,
            }),
        };
        if new.held.place.is_some() && new.held.lock().is_some() {
            folded::opened(&new.held);
        }
        new
    }

    fn open(&self) -> Result<Vec<Line>, String> {
        let mut here = self.held.lock();
        let packed = match here.as_mut() {
            Some((packed, read)) => {
                *read = Instant::now();
                packed.clone()
            }
            None => {
                let place = self.held.place.as_ref().ok_or("it is lost")?;
                let packed = place.read()?;
                *here = Some((packed.clone(), Instant::now()));
                folded::opened(&self.held);
                packed
            }
        };
        drop(here);
        let mut lines = packed.open().map_err(|e| e.to_string())?;
        if lines.len() < self.lines {
            return Err(format!("{} lines of {}", lines.len(), self.lines));
        }
        // More of them were packed since.
        lines.truncate(self.lines);
        Ok(lines)
    }
}

/// What the server looks for in a log without anyone reading it.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Said {
    /// It held a credential (redacted when it arrived).
    leaked: bool,
    /// The time each step took, and the end of the job they were timed with.
    steps: Arc<Vec<StepTime>>,
    ended: Option<u64>,
    /// Its lines were not kept any longer: one says so in their place.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    forgotten: bool,
}

impl Said {
    fn of(lines: &[Line], ended: Option<u64>) -> Said {
        Said {
            leaked: lines
                .iter()
                .any(|l| l.stream == Stream::Runix && l.text.starts_with(crate::LEAKED)),
            steps: phases::steps(lines, ended).into(),
            ended,
            forgotten: false,
        }
    }
}

impl Log {
    /// A log as the database has it: what is packed, then the lines after it.
    pub(crate) fn stored(packed: Option<Packed>, rest: Vec<Line>, place: Place) -> Log {
        // Said of what is packed alone.
        let said = (packed.as_ref())
            .filter(|_| rest.is_empty())
            .and_then(|p| Said::deserialize(p.said.as_ref()?).ok());
        Log {
            packed: packed.map(|packed| Closed::new(packed, Some(place))),
            rest,
            told: said.is_some(),
            said: said.map(OnceLock::from).unwrap_or_default(),
        }
    }

    /// How many of its lines are packed.
    fn closed(&self) -> usize {
        self.packed.as_ref().map_or(0, |p| p.lines)
    }

    pub(crate) fn len(&self) -> usize {
        self.closed() + self.rest.len()
    }

    pub(crate) fn push(&mut self, line: Line) {
        // What the server adds to a log not kept any longer says nothing of its steps; a job
        // run again does.
        let aside = line.stream == Stream::Runix && !line.text.starts_with("$ ");
        if !(aside && self.is_forgotten()) {
            self.said.take();
        }
        self.told = false;
        self.rest.push(line);
    }

    /// Its lines, opened when they are packed.
    pub(crate) fn lines(&self) -> Cow<'_, [Line]> {
        self.after(0)
    }

    /// Its lines, or why they cannot be read now.
    pub(crate) fn whole(&self) -> Result<Cow<'_, [Line]>, String> {
        self.read_after(0).map_err(|e| {
            tracing::error!("a log cannot be opened: {e}");
            format!("the log cannot be read now: {e}")
        })
    }

    /// Its lines after the first `from`: nothing is opened for those after what is packed.
    pub(crate) fn after(&self, from: usize) -> Cow<'_, [Line]> {
        self.read_after(from).unwrap_or_else(|e| {
            tracing::error!("a log cannot be opened: {e}");
            // As many as there were: those after them keep their numbers.
            let lost = Line::now(Stream::Runix, "this line cannot be read now");
            let mut lines = vec![lost; self.closed().saturating_sub(from)];
            lines.extend_from_slice(&self.rest);
            Cow::Owned(lines)
        })
    }

    fn read_after(&self, from: usize) -> Result<Cow<'_, [Line]>, String> {
        let closed = self.closed();
        if let Some(packed) = self.packed.as_ref().filter(|_| from < closed) {
            let mut lines = packed.open()?;
            lines.drain(..from);
            lines.extend_from_slice(&self.rest);
            return Ok(Cow::Owned(lines));
        }
        Ok(Cow::Borrowed(
            &self.rest[(from - closed).min(self.rest.len())..],
        ))
    }

    /// The lines after the first `written`, which the database has (what is packed is
    /// always among them).
    pub(crate) fn unwritten(&self, written: usize) -> &[Line] {
        &self.rest[written.saturating_sub(self.closed()).min(self.rest.len())..]
    }

    /// Its first lines were packed, by the database (at `place`) when there is one: they are
    /// kept that way.
    pub(crate) fn pack(&mut self, packed: Packed, ended: Option<u64>, place: Option<Place>) {
        let lines = packed.lines;
        if lines < self.closed() || lines > self.len() {
            return;
        }
        // Read while it is open, now that its end is known.
        if (self.said.get()).is_some_and(|said| said.ended != ended && !said.forgotten) {
            self.said.take();
        }
        self.said(ended);
        self.rest.drain(..lines - self.closed());
        self.rest.shrink_to_fit();
        self.packed = Some(Closed::new(packed, place));
        self.told = false;
    }

    /// It, when it is in the database only.
    pub(crate) fn away(&self) -> Option<Away> {
        let held = &self.packed.as_ref()?.held;
        let away = held.place.is_some() && held.lock().is_none();
        away.then(|| Away(held.clone()))
    }

    pub(crate) fn is_packed(&self) -> bool {
        self.packed.is_some()
    }

    /// What its first lines took before they were compressed, and since.
    pub(crate) fn sizes(&self) -> Option<(u64, u64)> {
        self.packed.as_ref().map(|p| (p.raw, p.stored))
    }

    /// Whether it is all packed, and the database does not have what is known of it.
    pub(crate) fn is_untold(&self) -> bool {
        !self.told && self.is_packed() && self.rest.is_empty()
    }

    /// What that is, and of how many lines.
    pub(crate) fn untold(&self) -> Option<(usize, serde_json::Value)> {
        if !self.is_untold() {
            return None;
        }
        let said = serde_json::to_value(self.said.get()?).ok()?;
        Some((self.packed.as_ref()?.lines, said))
    }

    /// Whether its lines were not kept any longer.
    pub(crate) fn is_forgotten(&self) -> bool {
        self.said.get().is_some_and(|said| said.forgotten)
    }

    /// What is still to be known of it once its lines are gone.
    pub(crate) fn last_words(&self, ended: Option<u64>) -> serde_json::Value {
        let said = Said {
            forgotten: true,
            ..self.said(ended)
        };
        serde_json::to_value(said).unwrap_or_default()
    }

    /// Its lines are not kept any longer: `line` is there instead, as in the database.
    pub(crate) fn forget(&mut self, line: Packed, said: &serde_json::Value, place: Option<Place>) {
        *self = Log {
            packed: Some(Closed::new(line, place)),
            rest: Vec::new(),
            told: true,
            said: Said::deserialize(said)
                .map(OnceLock::from)
                .unwrap_or_default(),
        };
    }

    /// The database has what is known of its first `lines` lines.
    pub(crate) fn told(&mut self, lines: usize) {
        self.told = self.rest.is_empty() && self.closed() == lines;
    }

    fn said(&self, ended: Option<u64>) -> Said {
        if let Some(said) = self.said.get() {
            return said.clone();
        }
        match self.read_after(0) {
            Ok(lines) => (self.said).get_or_init(|| Said::of(&lines, ended)).clone(),
            // Looked for again the next time.
            Err(e) => {
                tracing::error!("a log cannot be opened: {e}");
                Said::default()
            }
        }
    }

    /// Whether it held a credential (redacted when it arrived).
    pub(crate) fn leaked(&self) -> bool {
        self.said(None).leaked
    }

    /// The steps of the job, timed, the last one until `ended`.
    pub(crate) fn steps(&self, ended: Option<u64>) -> Arc<Vec<StepTime>> {
        let said = self.said(ended);
        if said.ended == ended {
            return said.steps;
        }
        phases::steps(&self.lines(), ended).into()
    }

    /// Reads what will be asked of it, before anyone waits for it.
    pub(crate) fn read(&self, ended: Option<u64>) {
        self.said(ended);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(n: usize) -> Line {
        Line {
            stream: Stream::Stdout,
            text: format!("line {n}"),
            at: Some(1_000 + n as u64),
        }
    }

    fn step(command: &str, at: u64) -> Line {
        Line {
            stream: Stream::Runix,
            text: format!("$ {command}"),
            at: Some(at),
        }
    }

    #[test]
    fn a_packed_log_reads_as_it_was_and_goes_on() {
        let mut log = Log::default();
        let mut all = vec![step("cargo test", 1_000)];
        all.extend((1..50).map(line));
        all.iter().cloned().for_each(|l| log.push(l));
        assert_eq!(log.unwritten(48), &all[48..]);

        log.pack(Packed::of(&all).unwrap(), Some(9_000), None);
        assert!(log.rest.is_empty(), "kept twice");
        assert_eq!((log.len(), log.lines().as_ref()), (50, &all[..]));
        assert_eq!(log.steps(Some(9_000))[0].ms, 8_000);
        assert!(log.unwritten(50).is_empty());

        // More lines after it: they are read with those before, or alone without opening it.
        all.extend((50..53).map(line));
        all[50..].iter().cloned().for_each(|l| log.push(l));
        assert_eq!(log.len(), 53);
        for from in [0, 1, 49, 50, 51, 53, 60] {
            assert_eq!(
                log.after(from).as_ref(),
                &all[from.min(53)..],
                "after {from}"
            );
        }
        assert!(matches!(log.after(50), Cow::Borrowed(_)));
        assert_eq!(log.unwritten(51), &all[51..]);

        // Packed as far as the database could: the others stay.
        log.pack(Packed::of(&all[..52]).unwrap(), Some(9_500), None);
        assert_eq!((log.rest.len(), log.lines().as_ref()), (1, &all[..]));
        // Never what it does not have, nor less than before.
        log.pack(Packed::of(&all[..10]).unwrap(), Some(9_500), None);
        let more: Vec<Line> = (0..99).map(line).collect();
        log.pack(Packed::of(&more).unwrap(), Some(9_500), None);
        assert_eq!(log.lines().as_ref(), &all[..]);
    }

    #[test]
    fn a_log_not_kept_any_longer_still_tells_what_was_read_of_it() {
        let mut log = Log::default();
        let runix = |text: String| Line {
            stream: Stream::Runix,
            text,
            at: Some(2_000),
        };
        let all = [
            step("make", 1_000),
            runix(format!("{} a token", crate::LEAKED)),
            line(3),
        ];
        all.iter().cloned().for_each(|l| log.push(l));
        log.pack(Packed::of(&all).unwrap(), Some(4_000), None);
        assert!(!log.is_forgotten());
        let said = log.last_words(Some(4_000));
        let gone = runix("not kept any more".into());
        log.forget(
            Packed::of(std::slice::from_ref(&gone)).unwrap(),
            &said,
            None,
        );
        assert!(log.is_forgotten() && log.leaked());
        assert_eq!(log.lines().as_ref(), std::slice::from_ref(&gone));
        assert_eq!(log.steps(Some(4_000))[0].ms, 3_000);
        // What the server says of its artifacts since does not bring it back; a job run again
        // does.
        log.push(runix("artifact dist expired".into()));
        assert!(log.is_forgotten() && log.leaked());
        log.pack(Packed::of(&log.lines()).unwrap(), Some(4_000), None);
        assert!(log.is_forgotten() && log.len() == 2);
        log.push(step("make", 5_000));
        assert!(!log.is_forgotten());
        assert_eq!(log.steps(Some(6_000))[0].ms, 1_000);
    }

    #[test]
    fn what_a_log_says_follows_its_lines_and_the_end_of_the_job() {
        let mut log = Log::default();
        log.push(step("make", 1_000));
        // Asked while the job runs, then once it ended.
        assert!(!log.leaked());
        assert_eq!(log.steps(None)[0].ms, 0);
        assert_eq!(log.steps(Some(4_000))[0].ms, 3_000);
        log.pack(Packed::of(&log.lines()).unwrap(), Some(4_000), None);
        assert_eq!(log.steps(Some(4_000))[0].ms, 3_000);
        assert!(!log.leaked());

        log.push(Line::now(
            Stream::Runix,
            format!("{} (key) in the line above: redacted", crate::LEAKED),
        ));
        assert!(log.leaked());
        log.pack(Packed::of(&log.lines()).unwrap(), Some(4_000), None);
        assert!(log.leaked());

        // One that cannot be opened any more says so, and keeps the numbers of its lines.
        let mut broken = Packed::of(&[line(0), line(1)]).unwrap();
        broken.data = Some(Arc::from(&b"not gzip"[..]));
        let log = Log {
            packed: Some(Closed::new(broken, None)),
            rest: vec![line(2)],
            ..Log::default()
        };
        let lines = log.lines();
        assert!(lines[0].text.contains("cannot be read"), "{lines:?}");
        assert_eq!((lines.len(), &lines[2]), (3, &line(2)));
    }
}
