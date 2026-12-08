//! The system calls a job on its machine may not make (Linux): a seccomp filter, set on
//! each of its commands before it starts, and on what they start after, refuses those
//! that reach beyond the job, with `EPERM`: mounting or unmounting, entering or making
//! namespaces (`unshare`, `setns`, a `clone` that asks for a new one), loading kernel
//! modules or another kernel, rebooting, the swap, the clock of the machine, the keyrings
//! of the kernel, BPF programs, the performance counters, reading or writing the memory
//! of another process, `userfaultfd`, the kernel log, opening files by handle (a way out
//! of a container), the quotas, accounting, `pivot_root`, `vhangup` and, on x86-64, the
//! I/O ports. `clone3` answers that it does not exist (`ENOSYS`): the C library then uses
//! `clone`, whose flags the filter can read. A system call of another architecture than
//! the agent's (32-bit calls on x86-64) is refused too, so that none goes round the list.
//!
//! The filter is set without `no_new_privs`, which needs the agent to be root: so `sudo`
//! and the other setuid programs work in the job as before. An agent that is not root sets
//! none, and the log of the job says so: its commands are not root either, and the kernel
//! refuses most of these calls to them already, except in a user namespace of their own.

use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

/// The architecture of the system calls allowed (`AUDIT_ARCH_*`).
#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xC000_003E;
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xC000_00B7;

/// The system calls refused to a job, by name (for its log) and number.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub const DENIED: &[(&str, libc::c_long)] = &[
    ("acct", libc::SYS_acct),
    ("add_key", libc::SYS_add_key),
    ("bpf", libc::SYS_bpf),
    ("clock_adjtime", libc::SYS_clock_adjtime),
    ("clock_settime", libc::SYS_clock_settime),
    ("delete_module", libc::SYS_delete_module),
    ("finit_module", libc::SYS_finit_module),
    ("fsconfig", libc::SYS_fsconfig),
    ("fsmount", libc::SYS_fsmount),
    ("fsopen", libc::SYS_fsopen),
    ("fspick", libc::SYS_fspick),
    ("init_module", libc::SYS_init_module),
    ("kexec_file_load", libc::SYS_kexec_file_load),
    ("kexec_load", libc::SYS_kexec_load),
    ("keyctl", libc::SYS_keyctl),
    ("lookup_dcookie", libc::SYS_lookup_dcookie),
    ("mount", libc::SYS_mount),
    ("mount_setattr", libc::SYS_mount_setattr),
    ("move_mount", libc::SYS_move_mount),
    ("name_to_handle_at", libc::SYS_name_to_handle_at),
    ("open_by_handle_at", libc::SYS_open_by_handle_at),
    ("open_tree", libc::SYS_open_tree),
    ("perf_event_open", libc::SYS_perf_event_open),
    ("pivot_root", libc::SYS_pivot_root),
    ("process_vm_readv", libc::SYS_process_vm_readv),
    ("process_vm_writev", libc::SYS_process_vm_writev),
    ("quotactl", libc::SYS_quotactl),
    ("reboot", libc::SYS_reboot),
    ("request_key", libc::SYS_request_key),
    ("setns", libc::SYS_setns),
    ("settimeofday", libc::SYS_settimeofday),
    ("swapoff", libc::SYS_swapoff),
    ("swapon", libc::SYS_swapon),
    ("syslog", libc::SYS_syslog),
    ("umount2", libc::SYS_umount2),
    ("unshare", libc::SYS_unshare),
    ("userfaultfd", libc::SYS_userfaultfd),
    ("vhangup", libc::SYS_vhangup),
    #[cfg(target_arch = "x86_64")]
    ("ioperm", libc::SYS_ioperm),
    #[cfg(target_arch = "x86_64")]
    ("iopl", libc::SYS_iopl),
];

/// The flags of `clone` that make a namespace.
const NEW_NAMESPACES: u32 = (libc::CLONE_NEWNS
    | libc::CLONE_NEWCGROUP
    | libc::CLONE_NEWUTS
    | libc::CLONE_NEWIPC
    | libc::CLONE_NEWUSER
    | libc::CLONE_NEWPID
    | libc::CLONE_NEWNET) as u32;

const LOAD: u16 = 0x20; // BPF_LD | BPF_W | BPF_ABS
const EQUAL: u16 = 0x15; // BPF_JMP | BPF_JEQ | BPF_K
const AT_LEAST: u16 = 0x35; // BPF_JMP | BPF_JGE | BPF_K
const ANY_BIT: u16 = 0x45; // BPF_JMP | BPF_JSET | BPF_K
const RETURN: u16 = 0x06; // BPF_RET | BPF_K
const ALLOW: u32 = 0x7fff_0000; // SECCOMP_RET_ALLOW
const ERRNO: u32 = 0x0005_0000; // SECCOMP_RET_ERRNO

/// Where `struct seccomp_data` keeps the number of the call, its architecture, and the
/// low half of its first argument (little-endian).
const NUMBER: u32 = 0;
const ARCHITECTURE: u32 = 4;
const FIRST_ARGUMENT: u32 = 16;

fn op(code: u16, jt: u8, jf: u8, k: u32) -> libc::sock_filter {
    libc::sock_filter { code, jt, jf, k }
}

/// The filter, as a program of classic BPF.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub fn filter() -> Vec<libc::sock_filter> {
    let refuse = op(RETURN, 0, 0, ERRNO | libc::EPERM as u32);
    let mut program = vec![
        op(LOAD, 0, 0, ARCHITECTURE),
        op(EQUAL, 1, 0, ARCH),
        refuse,
        op(LOAD, 0, 0, NUMBER),
    ];
    // The calls of the x32 ABI, on x86-64.
    #[cfg(target_arch = "x86_64")]
    program.extend([op(AT_LEAST, 0, 1, 0x4000_0000), refuse]);
    for &(_, number) in DENIED {
        program.extend([op(EQUAL, 0, 1, number as u32), refuse]);
    }
    program.extend([
        op(EQUAL, 0, 1, libc::SYS_clone3 as u32),
        op(RETURN, 0, 0, ERRNO | libc::ENOSYS as u32),
        // `clone` asking for a namespace.
        op(EQUAL, 0, 3, libc::SYS_clone as u32),
        op(LOAD, 0, 0, FIRST_ARGUMENT),
        op(ANY_BIT, 0, 1, NEW_NAMESPACES),
        refuse,
        op(RETURN, 0, 0, ALLOW),
    ]);
    program
}

/// The command starts under the filter.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub fn apply(command: &mut Command) {
    let program = filter();
    // SAFETY: the closure only calls prctl, async-signal-safe, on a program built before
    // the fork; nothing is allocated in it.
    unsafe {
        command.pre_exec(move || {
            let prog = libc::sock_fprog {
                len: program.len() as libc::c_ushort,
                filter: program.as_ptr().cast_mut(),
            };
            if libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER as libc::c_ulong,
                &prog as *const libc::sock_fprog,
            ) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
pub fn apply(_: &mut Command) {}

/// Whether the filter can be set here, tried on `true`: how many calls it refuses.
pub fn probe() -> Result<usize, String> {
    if !cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
        return Err("no filter for this architecture".into());
    }
    // SAFETY: geteuid cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        return Err(
            "the agent is not root: without it, the filter would need no_new_privs, \
                    which would stop sudo"
                .into(),
        );
    }
    let mut command = Command::new("true");
    command.stdout(Stdio::null()).stderr(Stdio::null());
    apply(&mut command);
    match command.status() {
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        Ok(s) if s.success() => Ok(DENIED.len() + 2),
        Ok(s) => Err(format!("a command under the filter: {s}")),
        Err(e) => Err(format!("the filter could not be set: {e}")),
    }
}
