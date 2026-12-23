//! The log of a job in the memory of the server. A server keeps the logs of years: that of
//! a job that ended is kept as the database keeps it, compressed, and opened when someone
//! reads it.

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

use runix_db::Packed;
use runix_executor::Stream;
use runix_runner::phases::{self, StepTime};
use runix_runner::protocol::Line;

/// The lines of a job: the first ones compressed, once it ended, then the others.
#[derive(Clone, Default)]
pub(crate) struct Log {
    packed: Option<Packed>,
    rest: Vec<Line>,
    /// What is asked of the logs of every job at once: read once, until a line comes.
    said: OnceLock<Said>,
}

/// What the server looks for in a log without anyone reading it.
#[derive(Clone)]
struct Said {
    /// It held a credential (redacted when it arrived).
    leaked: bool,
    /// The time each step took, and the end of the job they were timed with.
    steps: Arc<[StepTime]>,
    ended: Option<u64>,
}

impl Said {
    fn of(lines: &[Line], ended: Option<u64>) -> Said {
        Said {
            leaked: lines
                .iter()
                .any(|l| l.stream == Stream::Runix && l.text.starts_with(crate::LEAKED)),
            steps: phases::steps(lines, ended).into(),
            ended,
        }
    }
}

impl Log {
    /// A log as the database has it: what is packed, then the lines after it.
    pub(crate) fn stored(packed: Option<Packed>, rest: Vec<Line>) -> Log {
        Log {
            packed,
            rest,
            said: OnceLock::new(),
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
        self.said.take();
        self.rest.push(line);
    }

    /// Its lines, opened when they are packed.
    pub(crate) fn lines(&self) -> Cow<'_, [Line]> {
        self.after(0)
    }

    /// Its lines after the first `from`: nothing is opened for those after what is packed.
    pub(crate) fn after(&self, from: usize) -> Cow<'_, [Line]> {
        let closed = self.closed();
        if let Some(packed) = self.packed.as_ref().filter(|_| from < closed) {
            let mut lines = packed.open().unwrap_or_else(|e| {
                tracing::error!("a log cannot be opened: {e}");
                // As many as there were: those after them keep their numbers.
                vec![Line::now(Stream::Runix, "this line cannot be read any more"); closed]
            });
            lines.drain(..from.min(lines.len()));
            lines.extend_from_slice(&self.rest);
            return Cow::Owned(lines);
        }
        Cow::Borrowed(&self.rest[(from - closed).min(self.rest.len())..])
    }

    /// The lines after the first `written`, which the database has (what is packed is
    /// always among them).
    pub(crate) fn unwritten(&self, written: usize) -> &[Line] {
        &self.rest[written.saturating_sub(self.closed()).min(self.rest.len())..]
    }

    /// The database packed its first lines: they are kept as it keeps them.
    pub(crate) fn pack(&mut self, packed: Packed, ended: Option<u64>) {
        let lines = packed.lines;
        if lines < self.closed() || lines > self.len() {
            return;
        }
        // Read while it is open, now that its end is known.
        if self.said.get().is_some_and(|said| said.ended != ended) {
            self.said.take();
        }
        self.said(ended);
        self.rest.drain(..lines - self.closed());
        self.rest.shrink_to_fit();
        self.packed = Some(packed);
    }

    /// How its first lines are kept, once packed.
    pub(crate) fn packed(&self) -> Option<&Packed> {
        self.packed.as_ref()
    }

    fn said(&self, ended: Option<u64>) -> &Said {
        self.said.get_or_init(|| Said::of(&self.lines(), ended))
    }

    /// Whether it held a credential (redacted when it arrived).
    pub(crate) fn leaked(&self) -> bool {
        self.said(None).leaked
    }

    /// The steps of the job, timed, the last one until `ended`.
    pub(crate) fn steps(&self, ended: Option<u64>) -> Arc<[StepTime]> {
        let said = self.said(ended);
        if said.ended == ended {
            return said.steps.clone();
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

        log.pack(Packed::of(&all).unwrap(), Some(9_000));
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
        log.pack(Packed::of(&all[..52]).unwrap(), Some(9_500));
        assert_eq!((log.rest.len(), log.lines().as_ref()), (1, &all[..]));
        // Never what it does not have, nor less than before.
        log.pack(Packed::of(&all[..10]).unwrap(), Some(9_500));
        let more: Vec<Line> = (0..99).map(line).collect();
        log.pack(Packed::of(&more).unwrap(), Some(9_500));
        assert_eq!(log.lines().as_ref(), &all[..]);
    }

    #[test]
    fn what_a_log_says_follows_its_lines_and_the_end_of_the_job() {
        let mut log = Log::default();
        log.push(step("make", 1_000));
        // Asked while the job runs, then once it ended.
        assert!(!log.leaked());
        assert_eq!(log.steps(None)[0].ms, 0);
        assert_eq!(log.steps(Some(4_000))[0].ms, 3_000);
        log.pack(Packed::of(&log.lines()).unwrap(), Some(4_000));
        assert_eq!(log.steps(Some(4_000))[0].ms, 3_000);
        assert!(!log.leaked());

        log.push(Line::now(
            Stream::Runix,
            format!("{} (key) in the line above: redacted", crate::LEAKED),
        ));
        assert!(log.leaked());
        log.pack(Packed::of(&log.lines()).unwrap(), Some(4_000));
        assert!(log.leaked());

        // One that cannot be opened any more says so, and keeps the numbers of its lines.
        let mut broken = Packed::of(&[line(0), line(1)]).unwrap();
        broken.data = Arc::from(&b"not gzip"[..]);
        let log = Log::stored(Some(broken), vec![line(2)]);
        let lines = log.lines();
        assert!(lines[0].text.contains("cannot be read"), "{lines:?}");
        assert_eq!((lines.len(), &lines[2]), (3, &line(2)));
    }
}
