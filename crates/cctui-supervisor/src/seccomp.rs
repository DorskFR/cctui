//! Seccomp-BPF denylist.
//!
//! `EPERM` for a fixed set of dangerous syscalls, everything else allowed;
//! `clone3` is answered as if the kernel had none.
//! `seccompiler` emits the program (arch guard, per-syscall comparisons,
//! default allow) and `apply_filter` sets `PR_SET_NO_NEW_PRIVS` before
//! installing it.

use anyhow::{Context, Result, anyhow};
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, TargetArch,
};

use crate::syscalls::{allowed_personas, blocked_syscalls, id_setter_argc};

/// The `uid_t`/`gid_t` "leave this field unchanged" sentinel, as seen by seccomp
/// in the (32-bit) argument register.
const ID_UNCHANGED: u64 = 0xFFFF_FFFF;

/// Resolve the seccompiler target arch for the build target. Mirrors the Go
/// `archToken()` switch (unsupported arch is an error).
// The Result is load-bearing on the `cfg(not(...))` arm; clippy only sees one
// cfg arm at a time.
#[allow(clippy::unnecessary_wraps, clippy::missing_const_for_fn)]
fn target_arch() -> Result<TargetArch> {
    #[cfg(target_arch = "x86_64")]
    {
        Ok(TargetArch::x86_64)
    }
    #[cfg(target_arch = "aarch64")]
    {
        Ok(TargetArch::aarch64)
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        Err(anyhow!("unsupported architecture for seccomp"))
    }
}

/// Rules for a uid/gid-setting syscall that return `EPERM` for any real
/// identity *change* while letting a no-op through to the default `Allow`.
///
/// `argc` id arguments are guarded. Each argument gets its own rule, and the
/// rules are combined with logical OR: "this argument is neither the worker id
/// nor the `-1` unchanged sentinel". If any argument tries to switch to a
/// different id, its rule matches and the call is denied; if every argument is
/// the worker id or `-1`, no rule matches and the (harmless) no-op falls
/// through to `Allow`.
///
/// Conditions within a rule are combined with logical AND, so
/// `[Ne worker, Ne unchanged]` means "a value other than worker and other than
/// unchanged". Comparisons use `Dword` (the low 32 bits) because
/// `uid_t`/`gid_t` are 32-bit.
fn id_setter_rules(argc: u8, worker_id: u64) -> Result<Vec<SeccompRule>> {
    (0..argc)
        .map(|arg_index| {
            SeccompRule::new(vec![
                SeccompCondition::new(
                    arg_index,
                    SeccompCmpArgLen::Dword,
                    SeccompCmpOp::Ne,
                    worker_id & ID_UNCHANGED,
                )
                .context("seccomp: worker-id condition")?,
                SeccompCondition::new(
                    arg_index,
                    SeccompCmpArgLen::Dword,
                    SeccompCmpOp::Ne,
                    ID_UNCHANGED,
                )
                .context("seccomp: unchanged-sentinel condition")?,
            ])
            .context("seccomp: id-setter rule")
        })
        .collect()
}

/// One rule denying `personality` unless its persona argument is one of
/// `allowed`: a rule matches only when all its conditions hold, i.e. when the
/// persona is none of the allowed values.
fn persona_rule(allowed: &[u64]) -> Result<Vec<SeccompRule>> {
    let conditions = allowed
        .iter()
        .map(|&persona| {
            SeccompCondition::new(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Ne, persona)
                .context("seccomp: persona condition")
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(vec![SeccompRule::new(conditions).context("seccomp: persona rule")?])
}

/// Rules denying `clone` as soon as one flag asks for a new namespace, as
/// `unshare` is denied.
fn namespace_rules() -> Result<Vec<SeccompRule>> {
    [
        libc::CLONE_NEWNS,
        libc::CLONE_NEWCGROUP,
        libc::CLONE_NEWUTS,
        libc::CLONE_NEWIPC,
        libc::CLONE_NEWUSER,
        libc::CLONE_NEWPID,
        libc::CLONE_NEWNET,
    ]
    .into_iter()
    .map(|flag| {
        let flag = u64::from(flag.cast_unsigned());
        let op = SeccompCmpOp::MaskedEq(flag);
        SeccompCondition::new(0, SeccompCmpArgLen::Dword, op, flag)
            .and_then(|condition| SeccompRule::new(vec![condition]))
            .context("seccomp: clone rule")
    })
    .collect()
}

/// Answer `clone3` as a kernel without it does. Its flags are in memory, where
/// no filter can read them, and the C library then falls back to `clone`.
fn hide_clone3(program: &mut BpfProgram) {
    let step = |code, jt, jf, k| seccompiler::sock_filter { code, jt, jf, k };
    // Behind the three steps of the arch check, as in `deny_x32`.
    let hidden = [
        step(0x20, 0, 0, 0),
        step(0x15, 0, 1, libc::SYS_clone3 as u32),
        step(0x06, 0, 0, u32::from(SeccompAction::Errno(libc::ENOSYS as u32))),
    ];
    *program = [&program[..3], &hidden[..], &program[3..]].concat();
}

/// Deny every x32 call number: x32 shares the architecture of x86-64, so the
/// arch check passes and no rule knows its numbers. Kernels before 5.4 also take
/// its numbers 512 to 547 without the bit; x86-64 has no calls there.
#[cfg(target_arch = "x86_64")]
fn deny_x32(program: &mut BpfProgram) {
    const X32_SYSCALL_BIT: u32 = 0x4000_0000;
    let step = |code, jt, jf, k| seccompiler::sock_filter { code, jt, jf, k };
    // Behind the three steps of the arch check: load the number, go to the
    // denial from the x32 bit on, skip it below 512 and above 547, deny.
    let deny = u32::from(SeccompAction::Errno(libc::EPERM as u32));
    let denial = [
        step(0x20, 0, 0, 0),
        step(0x35, 2, 0, X32_SYSCALL_BIT),
        step(0x35, 0, 2, 512),
        step(0x25, 1, 0, 547),
        step(0x06, 0, 0, deny),
    ];
    *program = [&program[..3], &denial[..], &program[3..]].concat();
}

/// Build the denylist BPF program for a payload running as `worker_id` (used as
/// both the uid and gid the worker is dropped to).
///
/// Each blocked syscall returns `EPERM`; every other syscall is allowed (the
/// mismatch action). The uid/gid-setting syscalls are guarded conditionally so
/// a no-op reset to `worker_id` (or `-1`) is permitted while real identity
/// changes stay denied. Returns the program and the ordered list of
/// blocked syscall names (for logging / the report).
pub fn build(worker_id: u32) -> Result<(BpfProgram, Vec<&'static str>)> {
    let arch = target_arch()?;
    let blocked =
        blocked_syscalls().ok_or_else(|| anyhow!("no syscall number table for this arch"))?;

    let mut rules = std::collections::BTreeMap::new();
    for b in &blocked {
        // Empty rule vec => match unconditionally (blanket EPERM). The
        // id-setting syscalls instead get argument-guarded rules so a no-op
        // reset is allowed but any privilege change is denied.
        let syscall_rules = match (id_setter_argc(b.name), allowed_personas(b.name)) {
            (Some(argc), _) => id_setter_rules(argc, u64::from(worker_id))?,
            (None, Some(allowed)) => persona_rule(allowed)?,
            (None, None) => vec![],
        };
        rules.insert(b.num, syscall_rules);
    }
    rules.insert(libc::SYS_clone, namespace_rules()?);

    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,                     // default: allow
        SeccompAction::Errno(libc::EPERM as u32), // blocked: EPERM
        arch,
    )
    .context("building seccomp filter")?;

    let mut program: BpfProgram = filter.try_into().context("compiling seccomp filter")?;
    hide_clone3(&mut program);
    #[cfg(target_arch = "x86_64")]
    deny_x32(&mut program);
    let names = blocked.iter().map(|b| b.name).collect();
    Ok((program, names))
}

/// Build and install the denylist on the calling thread for a payload running
/// as `worker_id`. Returns the blocked syscall names. `apply_filter` sets
/// `NO_NEW_PRIVS` internally.
pub fn apply(worker_id: u32) -> Result<Vec<&'static str>> {
    let (program, names) = build(worker_id)?;
    seccompiler::apply_filter(&program).context("installing seccomp filter")?;
    Ok(names)
}

#[cfg(test)]
mod every_case;
#[cfg(all(test, any(target_arch = "x86_64", target_arch = "aarch64")))]
mod tests {
    use seccompiler::sock_filter;

    use super::*;
    use crate::syscalls::PERSONALITY_ALLOWED;

    const RET_ALLOW: u32 = 0x7fff_0000;
    const RET_EPERM: u32 = 0x0005_0001;
    const WORKER: u32 = 1000;

    #[cfg(target_arch = "x86_64")]
    const AUDIT_ARCH: u32 = 0x3e | 0x8000_0000 | 0x4000_0000;
    #[cfg(target_arch = "aarch64")]
    const AUDIT_ARCH: u32 = 0xb7 | 0x8000_0000 | 0x4000_0000;

    /// `struct seccomp_data` as the kernel lays it out (little-endian).
    fn seccomp_data(nr: i64, args: [u64; 6]) -> Vec<u8> {
        let mut data = Vec::with_capacity(64);
        data.extend_from_slice(&i32::try_from(nr).unwrap().to_le_bytes());
        data.extend_from_slice(&AUDIT_ARCH.to_le_bytes());
        data.extend_from_slice(&0u64.to_le_bytes());
        for a in args {
            data.extend_from_slice(&a.to_le_bytes());
        }
        data
    }

    /// Minimal classic-BPF interpreter covering the opcodes seccompiler emits.
    /// An unknown opcode panics so the test can never silently pass.
    fn run(program: &[sock_filter], data: &[u8]) -> u32 {
        let load = |k: u32| {
            let at = usize::try_from(k).unwrap();
            u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
        };
        let (mut pc, mut acc) = (0usize, 0u32);
        loop {
            let (code, jt, jf, k) = {
                let ins = &program[pc];
                (ins.code, ins.jt, ins.jf, ins.k)
            };
            pc += 1;
            let jump = |taken: bool| usize::from(if taken { jt } else { jf });
            match code {
                0x20 => acc = load(k),
                0x54 => acc &= k,
                0x05 => pc += usize::try_from(k).unwrap(),
                0x15 => pc += jump(acc == k),
                0x25 => pc += jump(acc > k),
                0x35 => pc += jump(acc >= k),
                0x06 => return k,
                other => panic!("unexpected BPF opcode {other:#x} at {}", pc - 1),
            }
        }
    }

    fn verdict(name: &str, args: [u64; 6]) -> u32 {
        let (program, _) = build(WORKER).unwrap();
        let nr = blocked_syscalls()
            .unwrap()
            .into_iter()
            .find(|b| b.name == name)
            .map_or_else(|| allowed_nr(name), |b| b.num);
        run(&program, &seccomp_data(nr, args))
    }

    #[cfg(target_arch = "x86_64")]
    fn allowed_nr(name: &str) -> i64 {
        match name {
            "read" => 0,
            "write" => 1,
            "mmap" => 9,
            "mprotect" => 10,
            "clone" => 56,
            "execve" => 59,
            "epoll_pwait" => 281,
            "openat" => 257,
            "futex" => 202,
            "clone3" => 435,
            "landlock_create_ruleset" => 444,
            other => panic!("no number for {other}"),
        }
    }

    #[cfg(target_arch = "aarch64")]
    fn allowed_nr(name: &str) -> i64 {
        match name {
            "read" => 63,
            "write" => 64,
            "mmap" => 222,
            "mprotect" => 226,
            "clone" => 220,
            "execve" => 221,
            "epoll_pwait" => 22,
            "openat" => 56,
            "futex" => 98,
            "clone3" => 435,
            "landlock_create_ruleset" => 444,
            other => panic!("no number for {other}"),
        }
    }

    #[test]
    fn new_kernel_surface_syscalls_are_denied() {
        for name in [
            "bpf",
            "keyctl",
            "add_key",
            "request_key",
            "userfaultfd",
            "perf_event_open",
            "io_uring_setup",
            "io_uring_enter",
            "io_uring_register",
            "open_by_handle_at",
        ] {
            assert_eq!(verdict(name, [0; 6]), RET_EPERM, "{name} must return EPERM");
        }
    }

    #[test]
    fn existing_denials_still_hold() {
        for name in ["ptrace", "mount", "unshare", "setns", "chroot", "init_module"] {
            assert_eq!(verdict(name, [0; 6]), RET_EPERM, "{name} must return EPERM");
        }
        assert_eq!(verdict("setuid", [0, 0, 0, 0, 0, 0]), RET_EPERM, "setuid(0) denied");
        assert_eq!(verdict("setuid", [u64::from(WORKER), 0, 0, 0, 0, 0]), RET_ALLOW);
    }

    #[test]
    fn personality_allows_only_the_benign_personas() {
        for &persona in PERSONALITY_ALLOWED {
            assert_eq!(verdict("personality", [persona, 0, 0, 0, 0, 0]), RET_ALLOW, "{persona:#x}");
        }
        for persona in [0x0004_0000_u64, 0x0040_0000, 0x0004_0008] {
            assert_eq!(
                verdict("personality", [persona, 0, 0, 0, 0, 0]),
                RET_EPERM,
                "{persona:#x} must be denied"
            );
        }
    }

    #[test]
    fn the_agent_trees_everyday_syscalls_stay_allowed() {
        for name in [
            "read",
            "write",
            "mmap",
            "mprotect",
            "clone",
            "execve",
            "epoll_pwait",
            "openat",
            "futex",
            "landlock_create_ruleset",
        ] {
            assert_eq!(verdict(name, [0; 6]), RET_ALLOW, "{name} must stay allowed");
        }
    }

    #[test]
    fn a_new_process_gets_no_namespace_of_its_own() {
        const ENOSYS: u32 = 0x0005_0000 | libc::ENOSYS as u32;
        let plain = u64::from((libc::CLONE_VM | libc::CLONE_VFORK | libc::SIGCHLD).cast_unsigned());
        assert_eq!(verdict("clone", [plain, 0, 0, 0, 0, 0]), RET_ALLOW);
        for flag in [libc::CLONE_NEWUSER, libc::CLONE_NEWNS, libc::CLONE_NEWNET, libc::CLONE_NEWPID]
        {
            let flags = plain | u64::from(flag.cast_unsigned());
            assert_eq!(verdict("clone", [flags, 0, 0, 0, 0, 0]), RET_EPERM, "{flag:#x}");
        }
        assert_eq!(verdict("clone3", [0; 6]), ENOSYS);
    }

    /// Runs in the forked child: install the filter, then expect `EPERM` from
    /// calls that would otherwise fail with a different errno or succeed.
    #[allow(unsafe_code)]
    fn probe_in_child(program: &BpfProgram, perf: i64, uring: i64, persona: i64) -> i32 {
        if seccompiler::apply_filter(program).is_err() {
            return 10;
        }
        let eperm = |rc: libc::c_long| {
            rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        };
        // SAFETY: null/zero arguments; the filter answers before the kernel reads them.
        unsafe {
            if !eperm(libc::syscall(perf, 0, 0, -1, -1, 0)) {
                return 11;
            }
            if !eperm(libc::syscall(uring, 1, 0)) {
                return 12;
            }
            if !eperm(libc::syscall(persona, 0x0004_0000)) {
                return 13;
            }
            if libc::syscall(persona, 0xFFFF_FFFF_u32) == -1 {
                return 14;
            }
            if libc::getpid() <= 0 {
                return 15;
            }
            if !eperm(libc::syscall(
                libc::SYS_clone,
                libc::CLONE_NEWUSER | libc::SIGCHLD,
                0,
                0,
                0,
                0,
            )) {
                return 16;
            }
            let child = libc::fork();
            if child == 0 {
                libc::_exit(0);
            }
            if child < 0 || libc::waitpid(child, std::ptr::null_mut(), 0) != child {
                return 17;
            }
        }
        0
    }

    #[test]
    #[allow(unsafe_code)]
    fn installed_filter_denies_new_syscalls_in_the_kernel() {
        let (program, _) = build(WORKER).unwrap();
        let blocked = blocked_syscalls().unwrap();
        let nr = |name: &str| blocked.iter().find(|b| b.name == name).unwrap().num;
        let perf = nr("perf_event_open");
        let uring = nr("io_uring_setup");
        let persona = nr("personality");

        // SAFETY: the child only issues raw syscalls and `_exit`s; it never
        // returns into the test harness.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            let code = probe_in_child(&program, perf, uring, persona);
            // SAFETY: terminate the forked child without running destructors.
            unsafe { libc::_exit(code) };
        }
        let mut status = 0;
        // SAFETY: waiting on the child forked above.
        assert_eq!(unsafe { libc::waitpid(pid, &raw mut status, 0) }, pid);
        assert!(libc::WIFEXITED(status), "child did not exit cleanly: {status:#x}");
        assert_eq!(libc::WEXITSTATUS(status), 0, "child step failed (10=apply, 11+=probe)");
    }
}
