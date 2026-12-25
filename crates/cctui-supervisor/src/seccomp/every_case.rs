//! The filter's own program, run on every system call number and on every kind of argument.

use super::*;

const ALLOW: u32 = 0x7fff_0000;
const EPERM: u32 = 0x0005_0001;
const ENOSYS: u32 = 0x0005_0026;
const KILL_PROCESS: u32 = 0x8000_0000;
const X86_64: u32 = 0xC000_003E;
const AARCH64: u32 = 0xC000_00B7;
const HERE: u32 = if cfg!(target_arch = "x86_64") { X86_64 } else { AARCH64 };

/// Calls a worker may never make, by the numbers of the C library.
const DENIED: &[libc::c_long] = &[
    libc::SYS_ptrace,
    libc::SYS_process_vm_readv,
    libc::SYS_process_vm_writev,
    libc::SYS_mount,
    libc::SYS_umount2,
    libc::SYS_pivot_root,
    libc::SYS_chroot,
    libc::SYS_reboot,
    libc::SYS_kexec_load,
    libc::SYS_kexec_file_load,
    libc::SYS_init_module,
    libc::SYS_finit_module,
    libc::SYS_delete_module,
    libc::SYS_unshare,
    libc::SYS_setns,
    libc::SYS_bpf,
    libc::SYS_perf_event_open,
    libc::SYS_userfaultfd,
    libc::SYS_io_uring_setup,
    libc::SYS_io_uring_enter,
    libc::SYS_io_uring_register,
    libc::SYS_open_by_handle_at,
    libc::SYS_keyctl,
    libc::SYS_add_key,
    libc::SYS_request_key,
];

/// Calls that set a user or group, and how many ids each takes.
const SETTERS: [(libc::c_long, usize); 6] = [
    (libc::SYS_setuid, 1),
    (libc::SYS_setgid, 1),
    (libc::SYS_setreuid, 2),
    (libc::SYS_setregid, 2),
    (libc::SYS_setresuid, 3),
    (libc::SYS_setresgid, 3),
];

fn report(cases: usize, wrong: &[String]) {
    let first: Vec<_> = wrong.iter().take(10).collect();
    assert!(wrong.is_empty(), "{} of {cases} wrong: {first:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn program(worker: u32) -> BpfProgram {
    build(worker).unwrap().0
}

/// What the kernel answers: it runs the program on `struct seccomp_data`, here in 32-bit words.
fn verdict(program: &[seccompiler::sock_filter], arch: u32, call: u32, args: [u64; 6]) -> u32 {
    let mut data = vec![call, arch, 0, 0];
    data.extend(args.iter().flat_map(|arg| [*arg as u32, (*arg >> 32) as u32]));
    let mut at = 0;
    let mut value = 0;
    loop {
        let step = &program[at];
        at += 1;
        let jump = |yes: bool| usize::from(if yes { step.jt } else { step.jf });
        match step.code {
            0x20 => value = data[step.k as usize / 4],
            0x54 => value &= step.k,
            0x05 => at += step.k as usize,
            0x15 => at += jump(value == step.k),
            0x25 => at += jump(value > step.k),
            0x35 => at += jump(value >= step.k),
            0x06 => return step.k,
            other => panic!("unknown step {other:#x}"),
        }
    }
}

/// Every number up to 1023: the listed calls fail, the guarded ones by their argument, all others
/// run. From another architecture each one ends the process.
#[test]
fn every_call_number_is_judged() {
    let worker = 1000;
    let filter = program(worker);
    let mut cases = 0;
    let mut wrong = Vec::new();
    for call in 0..1024_u32 {
        let number = libc::c_long::from(call);
        for arg in [0, u64::from(worker)] {
            let args = [arg; 6];
            let denied = DENIED.contains(&number)
                // x32's own numbers, which old kernels take without its bit.
                || (cfg!(target_arch = "x86_64") && (512..=547).contains(&call))
                || (arg == 0 && SETTERS.iter().any(|(setter, _)| *setter == number))
                || (arg != 0 && number == libc::SYS_personality);
            let want = match number {
                libc::SYS_clone3 => ENOSYS,
                _ if denied => EPERM,
                _ => ALLOW,
            };
            cases += 1;
            let got = verdict(&filter, HERE, call, args);
            if got != want {
                wrong.push(format!("call {call} with {arg}: {got:#x}"));
            }
            for arch in [0, 0x4000_0003, 0x4000_0028, X86_64 ^ AARCH64 ^ HERE] {
                cases += 1;
                if verdict(&filter, arch, call, args) != KILL_PROCESS {
                    wrong.push(format!("call {call} from {arch:#x}"));
                }
            }
        }
    }
    report(cases, &wrong);
}

/// Every pair of the 32 flags `clone` takes, with the bits above them set and not: it runs only
/// without a flag for a new namespace.
#[test]
fn a_clone_runs_only_without_a_new_namespace() {
    const NAMESPACES: u32 = 0x7E02_0000;
    let filter = program(1000);
    let mut cases = 0;
    let mut wrong = Vec::new();
    for one in 0..32 {
        for two in 0..32 {
            for high in [0, u64::from(u32::MAX) << 32] {
                let flags = (1_u32 << one) | (1 << two);
                let want = if flags & NAMESPACES == 0 { ALLOW } else { EPERM };
                cases += 1;
                let args = [u64::from(flags) | high, 0, 0, 0, 0, 0];
                if verdict(&filter, HERE, libc::SYS_clone as u32, args) != want {
                    wrong.push(format!("{flags:#x}"));
                }
            }
        }
    }
    report(cases, &wrong);
}

/// Three arguments of twelve values each: a call that sets ids runs only when each id it takes is
/// the worker's or "unchanged". The kernel looks at the low 32 bits alone, and so does the rule.
#[test]
fn an_id_can_only_be_set_to_what_it_is() {
    const HIGH: u64 = 1 << 32;
    let mut cases = 0;
    let mut wrong = Vec::new();
    for worker in [1, 1000, 65_534, 4_000_000_000_u32] {
        let filter = program(worker);
        let own = u64::from(worker);
        let values = [
            own,
            own | HIGH,
            0xFFFF_FFFF,
            u64::MAX,
            0,
            HIGH,
            own + 1,
            own - 1,
            own & 0xFFF,
            own ^ 0x8000_0000,
            0xFFFF,
            0xFFFF_FFFE,
        ];
        let other = |id: &u64| *id as u32 != worker && *id as u32 != u32::MAX;
        for a in values {
            for b in values {
                for c in values {
                    for (call, takes) in SETTERS {
                        let denied = [a, b, c][..takes].iter().any(other);
                        let want = if denied { EPERM } else { ALLOW };
                        cases += 1;
                        if verdict(&filter, HERE, call as u32, [a, b, c, 7, 7, 7]) != want {
                            wrong.push(format!("{worker}: call {call} {a:#x} {b:#x} {c:#x}"));
                        }
                    }
                }
            }
        }
    }
    report(cases, &wrong);
}

/// Every persona of up to two bits, alone and on top of each harmless one: only the five of
/// Docker's profile run, again by the low 32 bits.
#[test]
fn only_harmless_personas_pass() {
    let harmless = [0, 0x8, 0x2_0000, 0x2_0008, 0xFFFF_FFFF_u64];
    let filter = program(1000);
    let mut cases = 0;
    let mut wrong = Vec::new();
    for base in harmless {
        for one in 0..64 {
            for two in 0..64 {
                let persona = base ^ (1_u64 << one) ^ (1_u64 << two);
                let want = if harmless.contains(&(persona & 0xFFFF_FFFF)) { ALLOW } else { EPERM };
                cases += 1;
                let args = [persona, 1, 1, 1, 1, 1];
                if verdict(&filter, HERE, libc::SYS_personality as u32, args) != want {
                    wrong.push(format!("{persona:#x}"));
                }
            }
        }
    }
    report(cases, &wrong);
}

/// The x32 way into an x86-64 kernel has the same architecture and its own numbers: a call that
/// is denied is denied there too. Four of them have a number of their own.
#[cfg(target_arch = "x86_64")]
#[test]
fn a_denied_call_is_denied_by_its_x32_number() {
    let filter = program(1000);
    let mut wrong = Vec::new();
    let calls = DENIED.iter().copied().chain(SETTERS.iter().map(|(call, _)| *call));
    let cases = calls.clone().count();
    for call in calls {
        let number = match call {
            libc::SYS_ptrace => 521,
            libc::SYS_kexec_load => 528,
            libc::SYS_process_vm_readv => 539,
            libc::SYS_process_vm_writev => 540,
            same => same,
        };
        if verdict(&filter, HERE, 0x4000_0000 | number as u32, [0; 6]) == ALLOW {
            wrong.push(format!("call {call} as x32 {number}"));
        }
    }
    report(cases, &wrong);
}
