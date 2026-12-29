//! The load of a Windows, that keeps none: how many programs ran or waited for a CPU, on
//! average over the last 1, 5 and 15 minutes, as the other systems say it. A thread looks
//! at the machine every 5 seconds from the first time the load is asked for.

/// The seconds between two looks, those of Linux.
#[cfg_attr(not(windows), allow(dead_code))]
const EVERY: f64 = 5.0;

/// The averages after one more look, `seconds` after the one before, that found `now`.
#[cfg_attr(not(windows), allow(dead_code))]
fn averaged(before: Option<[f64; 3]>, now: f64, seconds: f64) -> [f64; 3] {
    // An agent started on a busy machine finds it busy, without waiting for a minute.
    let Some(before) = before else {
        return [now; 3];
    };
    let mut after = before;
    for (average, minutes) in after.iter_mut().zip([1.0, 5.0, 15.0]) {
        let kept = (-seconds / (60.0 * minutes)).exp();
        *average = *average * kept + now * (1.0 - kept);
    }
    after
}

/// The CPUs busy between two looks, out of `cpus`, from how much longer they were idle
/// and ran in all (the time of the system holds that of its idle CPUs).
#[cfg_attr(not(windows), allow(dead_code))]
fn busy(idle: u64, all: u64, cpus: usize) -> f64 {
    match all {
        0 => 0.0,
        all => cpus as f64 * all.saturating_sub(idle) as f64 / all as f64,
    }
}

#[cfg(windows)]
pub(crate) use windows::average;

#[cfg(windows)]
mod windows {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Performance::{
        PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW,
        PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterValue, PdhOpenQueryW,
    };
    use windows_sys::Win32::System::Threading::GetSystemTimes;

    use super::{EVERY, averaged, busy};

    static LOAD: OnceLock<Mutex<Option<[f64; 3]>>> = OnceLock::new();

    /// The load averages; none in the first seconds.
    pub(crate) fn average() -> Option<[f64; 3]> {
        let load = LOAD.get_or_init(|| {
            // Without this thread, a load that is never known.
            let _ = std::thread::Builder::new().name("load".into()).spawn(watch);
            Mutex::new(None)
        });
        load.lock().ok().and_then(|load| *load)
    }

    fn watch() {
        let queue = Queue::new();
        let mut last = (Instant::now(), times());
        // The first look soon: it says how the machine is found.
        let mut wait = Duration::from_secs(1);
        loop {
            std::thread::sleep(wait);
            wait = Duration::from_secs_f64(EVERY);
            let now = (Instant::now(), times());
            let (Some((idle, all)), Some((idle_before, all_before))) = (now.1, last.1) else {
                last = now;
                continue;
            };
            let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
            let running = busy(
                idle.saturating_sub(idle_before),
                all.saturating_sub(all_before),
                cpus,
            );
            let waiting = queue.as_ref().and_then(Queue::length).unwrap_or(0.0);
            let seconds = now.0.duration_since(last.0).as_secs_f64();
            if let Some(Ok(mut load)) = LOAD.get().map(Mutex::lock) {
                *load = Some(averaged(*load, running + waiting, seconds));
            }
            last = now;
        }
    }

    /// How long the CPUs were idle, and ran in all, since the machine started.
    fn times() -> Option<(u64, u64)> {
        let mut read = [FILETIME::default(); 3];
        let [idle, kernel, user] = &mut read;
        // SAFETY: three places to write, valid during the call.
        let ok = unsafe { GetSystemTimes(idle, kernel, user) };
        let whole = |t: &FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
        (ok != 0).then(|| (whole(&read[0]), whole(&read[1]) + whole(&read[2])))
    }

    /// The programs that wait for a CPU, as Windows counts them.
    struct Queue {
        query: PDH_HQUERY,
        counter: PDH_HCOUNTER,
    }

    impl Queue {
        fn new() -> Option<Queue> {
            let name: Vec<u16> = "\\System\\Processor Queue Length\0"
                .encode_utf16()
                .collect();
            let mut queue = Queue {
                query: PDH_HQUERY::default(),
                counter: PDH_HCOUNTER::default(),
            };
            // SAFETY: the handle is written before it is used; the name ends with a zero.
            let made = unsafe {
                PdhOpenQueryW(std::ptr::null(), 0, &mut queue.query) == 0
                    && PdhAddEnglishCounterW(queue.query, name.as_ptr(), 0, &mut queue.counter) == 0
            };
            made.then_some(queue)
        }

        fn length(&self) -> Option<f64> {
            let mut value = PDH_FMT_COUNTERVALUE::default();
            // SAFETY: the query is open as long as `self` is; the value asked for as a
            // double is read as one, once the calls succeeded.
            unsafe {
                let read = PdhCollectQueryData(self.query) == 0
                    && PdhGetFormattedCounterValue(
                        self.counter,
                        PDH_FMT_DOUBLE,
                        std::ptr::null_mut(),
                        &mut value,
                    ) == 0;
                (read && value.CStatus == 0).then_some(value.Anonymous.doubleValue)
            }
        }
    }

    impl Drop for Queue {
        fn drop(&mut self) {
            // SAFETY: opened by `new`, closed once.
            unsafe { PdhCloseQuery(self.query) };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn this_windows_says_how_many_programs_wait_for_a_cpu() {
            assert!(Queue::new().unwrap().length().is_some_and(|n| n >= 0.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_load_rises_and_falls_as_that_of_a_unix() {
        assert_eq!(busy(0, 0, 8), 0.0);
        assert_eq!(busy(100, 100, 8), 0.0);
        assert_eq!(busy(25, 100, 8), 6.0);
        // Found busy, then idle for a minute: a third of it is left over one minute, more
        // over the longer ones.
        let mut load = averaged(None, 16.0, EVERY);
        assert_eq!(load, [16.0; 3]);
        for _ in 0..12 {
            load = averaged(Some(load), 0.0, EVERY);
        }
        assert!((5.8..6.0).contains(&load[0]), "{load:?}");
        assert!(load[0] < load[1] && load[1] < load[2] && load[2] < 16.0);
        // A look that came late counts for the time it took.
        let late = averaged(Some([16.0; 3]), 0.0, 60.0);
        assert!(late.iter().zip(load).all(|(a, b)| (a - b).abs() < 1e-9));
    }
}
