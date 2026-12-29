//! A forge or a registry that fails now and answers a moment later (a 502, a connection
//! cut in the middle of a clone) fails no job: Git and Docker are run again, less and
//! less often. They tell what happened in words only: those of a failure that may pass
//! are known here, any other is believed at once.

use std::time::{Duration, Instant};

/// The seconds waited before each new try, when the site is there but fails.
const FAILS: &[u64] = &[1, 2, 5, 10, 20];
/// The same when it does not even answer: a machine without network is told so soon.
const SILENT: &[u64] = &[1, 2, 4];

/// It would be the same, whatever else is said.
const SAME: &[&str] = &[
    "permission denied",
    "access denied",
    "authentication failed",
    "unauthorized",
    "could not read username",
    "host key verification failed",
    "certificate",
    "not our ref",
    "unadvertised object",
    "manifest unknown",
    // Docker Hub's: hours, not seconds.
    "pull rate limit",
    "no space left",
    // Docker itself does not run here.
    "docker daemon",
    "docker api",
    "docker_engine",
    "dial unix",
];

/// The site is there, and fails or cuts its answer.
const FAILING: &[&str] = &[
    "returned error: 408",
    "returned error: 429",
    "returned error: 5",
    "http 429",
    "http 5",
    "http status: 5",
    "http status code: 5",
    "status code 5",
    "internal server error",
    "bad gateway",
    "service unavailable",
    "gateway time",
    "too many requests",
    "toomanyrequests",
    "early eof",
    "unexpected eof",
    ": eof",
    "unexpected disconnect",
    "hung up unexpectedly",
    "invalid index-pack output",
    "empty reply from server",
    "transfer closed",
    "connection reset",
    "connection was reset",
    "connection closed by",
    "recv failure",
    "send failure",
    "broken pipe",
    "not closed cleanly",
];

/// Nobody answers.
const SILENCE: &[&str] = &[
    // Nor anyone any more: Git and `ssh` left after two minutes without a byte.
    "operation too slow",
    "not responding",
    "could not resolve",
    "name resolution",
    "no such host",
    "server misbehaving",
    "failed to connect",
    "couldn't connect",
    "could not connect",
    "connection refused",
    "timed out",
    "timeout",
    "deadline exceeded",
    "network is unreachable",
    "no route to host",
];

/// What to wait before running Git or Docker again after `tries` new tries, from what the
/// last one `said` of its failure; none when it would fail the same, or often enough.
pub fn wait(said: &str, tries: usize) -> Option<Duration> {
    let said = said.to_lowercase();
    let any = |words: &[&str]| words.iter().any(|w| said.contains(w));
    let waits = if any(SAME) {
        return None;
    } else if any(&SILENCE[..2]) {
        SILENT
    } else if any(FAILING) {
        FAILS
    } else if any(SILENCE) {
        SILENT
    } else {
        return None;
    };
    waits.get(tries).map(|s| Duration::from_secs(*s))
}

/// Whether `said` is that nobody answered.
pub(crate) fn silent(said: &str) -> bool {
    let said = said.to_lowercase();
    SILENCE.iter().any(|w| said.contains(w))
}

/// Waits so long, or until `over`.
pub fn pause(wait: Duration, over: &dyn Fn() -> bool) {
    let until = Instant::now() + wait;
    while !over() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seconds(said: &str) -> Vec<u64> {
        (0..)
            .map_while(|tries| wait(said, tries))
            .map(|w| w.as_secs())
            .collect()
    }

    #[test]
    fn a_failure_that_may_pass_is_told_from_one_that_will_not() {
        for said in [
            "fatal: unable to access 'https://github.com/a/b/': The requested URL returned error: 504",
            "error: RPC failed; HTTP 502 curl 22 The requested URL returned error: 502\nfatal: the remote end hung up unexpectedly",
            "error: RPC failed; curl 56 Recv failure: Connection reset by peer",
            "fetch-pack: unexpected disconnect while reading sideband packet\nfatal: early EOF\nfatal: fetch-pack: invalid index-pack output",
            "kex_exchange_identification: Connection closed by remote host\nConnection closed by 192.0.2.1 port 22",
            "Error response from daemon: received unexpected HTTP status: 503 Service Unavailable",
            "Error response from daemon: Get \"https://registry-1.docker.io/v2/\": EOF",
            "toomanyrequests: Rate exceeded",
        ] {
            assert_eq!(seconds(said), FAILS, "{said}");
        }
        for said in [
            "fatal: unable to access 'https://github.com/a/b/': Could not resolve host: github.com",
            "fatal: unable to access 'http://127.0.0.1:1/a/': Failed to connect to 127.0.0.1 port 1 after 0 ms: Couldn't connect to server",
            "Error response from daemon: Get \"https://ghcr.io/v2/\": net/http: request canceled while waiting for connection (Client.Timeout exceeded while awaiting headers)",
            "Error response from daemon: Get \"https://ghcr.io/v2/\": net/http: TLS handshake timeout",
            "dial tcp: lookup ghcr.io on 127.0.0.53:53: no such host",
            "error: RPC failed; curl 28 Operation too slow. Less than 1 bytes/sec transferred the last 120 seconds\nfatal: early EOF",
            "Timeout, server git.example.org not responding.\nfatal: the remote end hung up unexpectedly",
        ] {
            assert_eq!(seconds(said), SILENT, "{said}");
        }
        for said in [
            "",
            "fatal: repository 'https://github.com/a/none/' not found",
            "fatal: repository '/srv/none' does not exist",
            "fatal: Authentication failed for 'https://github.com/a/b/'",
            "fatal: unable to access 'https://github.com/a/b/': The requested URL returned error: 403",
            "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.",
            "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
            "fatal: remote error: upload-pack: not our ref 0123\nfatal: the remote end hung up unexpectedly",
            "fatal: unable to access 'https://git.example/': SSL certificate problem: unable to get local issuer certificate",
            "Error response from daemon: manifest for alpine:none not found: manifest unknown: manifest unknown",
            "Error response from daemon: pull access denied for none, repository does not exist or may require 'docker login'",
            "Error response from daemon: toomanyrequests: You have reached your unauthenticated pull rate limit.",
            "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?",
            "failed to connect to the docker API at unix:///var/run/docker.sock: connect: no such file or directory",
            "write /var/lib/docker/tmp/GetImageBlob1: no space left on device",
        ] {
            assert_eq!(seconds(said), [0u64; 0], "{said}");
        }
    }

    #[test]
    fn a_wait_ends_when_the_job_does() {
        let began = Instant::now();
        pause(Duration::from_secs(30), &|| {
            began.elapsed() > Duration::from_millis(100)
        });
        assert!(began.elapsed() < Duration::from_secs(5));
        pause(Duration::from_millis(80), &|| false);
        assert!(began.elapsed() >= Duration::from_millis(180));
    }
}
