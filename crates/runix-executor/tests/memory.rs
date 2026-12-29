//! What a job made the agent hold is given back once it is over. Alone in its program: the
//! memory looked at is that of the whole process.
#![cfg(all(target_os = "linux", target_env = "gnu"))]

/// The memory this process holds, in megabytes.
fn held() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
    line.split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u64>()
        .unwrap()
        / 1024
}

#[test]
fn what_large_reports_took_is_given_back() {
    // Many small pieces, as the tests of a report are; one in a thousand stays, spread
    // among the others: the allocator alone gives nothing back.
    let kept = std::thread::spawn(|| {
        let all: Vec<String> = (0..1_000_000).map(|i| format!("{i:0100}")).collect();
        let kept: Vec<String> = all.into_iter().step_by(1000).collect();
        kept
    })
    .join()
    .unwrap();
    let before = held();
    assert!(before > 90, "{before} MB");
    runix_executor::give_back_memory();
    let after = held();
    assert!(after < before / 2, "{before} MB, then {after} MB");
    assert_eq!(kept.len(), 1000);
}
