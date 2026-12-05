//! In a step with exec rules an allowed exec is followed to its exec stop,
//! where the new image has not run yet and its argv is the kernel's own copy
//! in a fresh address space. That image must be the one the guard judged:
//! same argv, same file (or the script the judged file names, run by its
//! `#!` interpreter). Anything else was rewritten between the check and the
//! kernel's read, and is killed.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use super::argv::ExecRequest;
use super::notify::ExecKind;

const BINPRM_BUF_SIZE: usize = 256;
const AT_EMPTY_PATH: u64 = 0x1000;
const AT_FDCWD: u32 = 0xFFFF_FF9C;
const PTRACE_EVENT_EXEC: i32 = 4;
const MAXSYMLINKS: usize = 40;

pub const CHANGED: &str = "the exec changed between the guard's check and the kernel's read \
                           (its arguments or file were rewritten), so the new program was killed";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileId {
    dev: u64,
    ino: u64,
}

impl FileId {
    fn of(meta: &fs::Metadata) -> Self {
        Self { dev: meta.dev(), ino: meta.ino() }
    }
}

/// The path and flags of an exec as the target passed them, before any
/// resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPath {
    pub kind: ExecKind,
    pub path: String,
    pub dirfd: u32,
    pub flags: u64,
}

impl RawPath {
    /// The name the kernel gives the file in a script's argv.
    #[must_use]
    pub fn kernel_filename(&self) -> String {
        let fd = self.dirfd.cast_signed();
        match self.kind {
            ExecKind::Execve => self.path.clone(),
            ExecKind::Execveat if self.dirfd == AT_FDCWD || self.path.starts_with('/') => {
                self.path.clone()
            }
            ExecKind::Execveat if self.path.is_empty() => format!("/dev/fd/{fd}"),
            ExecKind::Execveat => format!("/dev/fd/{fd}/{}", self.path),
        }
    }

    /// The path that reaches the same file from this process, through the
    /// target's root, cwd or dirfd.
    #[must_use]
    pub fn through_proc(&self, pid: u32) -> String {
        let at_fd = self.kind == ExecKind::Execveat && self.dirfd != AT_FDCWD;
        if at_fd && self.path.is_empty() && self.flags & AT_EMPTY_PATH != 0 {
            format!("/proc/{pid}/fd/{}", self.dirfd)
        } else if self.path.starts_with('/') {
            format!("/proc/{pid}/root{}", self.path)
        } else if at_fd {
            format!("/proc/{pid}/fd/{}/{}", self.dirfd, self.path)
        } else {
            format!("/proc/{pid}/cwd/{}", self.path)
        }
    }
}

/// What the guard judged, with the judged file held open so its inode number
/// cannot be reused before the exec stop.
#[derive(Debug)]
pub struct Judged {
    pub argv: Vec<String>,
    pub filename: String,
    pub file: Option<FileId>,
    pub shebang: Option<Vec<String>>,
    pub real_path: Option<String>,
    /// The file and every symlink naming it belong to the image (root-owned,
    /// not group or world writable), so the agent could not have made them.
    pub trusted: bool,
    _pin: Option<File>,
}

impl Judged {
    /// Open the judged file as the target names it. A file the guard cannot
    /// open has no identity, and an exec of it that succeeds is refused.
    pub fn pin(pid: u32, raw: &RawPath, argv: Vec<String>) -> Self {
        let filename = raw.kernel_filename();
        let path = raw.through_proc(pid);
        let open = |flags| OpenOptions::new().read(true).custom_flags(flags).open(&path);
        let pin = open(libc::O_NONBLOCK | libc::O_NOCTTY).or_else(|_| open(libc::O_PATH)).ok();
        let meta = pin.as_ref().and_then(|f| f.metadata().ok());
        let file = meta.as_ref().map(FileId::of);
        let shebang = match (&pin, &meta) {
            (Some(f), Some(m)) if m.is_file() => read_head(f).ok().and_then(|h| parse_shebang(&h)),
            _ => None,
        };
        let real_path = pin.as_ref().and_then(|f| {
            let link = fs::read_link(format!("/proc/self/fd/{}", f.as_raw_fd())).ok()?;
            Some(link.to_string_lossy().into_owned())
        });
        let trusted = meta.as_ref().is_some_and(|m| image_owned(m.uid(), m.mode()))
            && links_trusted(pid, Path::new(&path));
        Self { argv, filename, file, shebang, real_path, trusted, _pin: pin }
    }

    /// The kernel's argv for a script run by its interpreter.
    fn script_argv(&self, line: &[String]) -> Vec<String> {
        script_argv(line, &self.filename, &self.argv)
    }

    /// Every name the exec runs under: as passed, as the resolved file, and
    /// as the interpreter run of a script. Any of them matching a disallowed
    /// phrase denies.
    #[must_use]
    pub fn commands(&self, request: &ExecRequest) -> Vec<String> {
        let mut out = request.match_commands();
        let resolved =
            self.real_path.iter().map(|p| ExecRequest { path: p.clone(), argv: self.argv.clone() });
        let script = self
            .shebang
            .iter()
            .map(|line| ExecRequest { path: line[0].clone(), argv: self.script_argv(line) });
        for command in resolved.chain(script).flat_map(|r| r.match_commands()) {
            if !out.contains(&command) {
                out.push(command);
            }
        }
        out
    }

    /// What must also pass a step's exec table when the agent could have
    /// made the name: the interpreter run of a script, else the resolved
    /// binary when its name differs.
    #[must_use]
    pub fn grant_checks(&self, request: &ExecRequest) -> Vec<ExecRequest> {
        if self.trusted {
            return Vec::new();
        }
        if let Some(line) = &self.shebang {
            return vec![ExecRequest { path: line[0].clone(), argv: self.script_argv(line) }];
        }
        self.real_path
            .iter()
            .filter(|real| basename(real) != basename(&request.path))
            .map(|real| ExecRequest { path: real.clone(), argv: self.argv.clone() })
            .collect()
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

#[must_use]
pub fn script_argv(line: &[String], filename: &str, argv: &[String]) -> Vec<String> {
    line.iter().cloned().chain([filename.to_string()]).chain(argv.iter().skip(1).cloned()).collect()
}

#[must_use]
pub const fn image_owned(uid: u32, mode: u32) -> bool {
    uid == 0 && mode & 0o022 == 0
}

/// Whether every symlink from `start` to the file it names is root-owned.
fn links_trusted(pid: u32, start: &Path) -> bool {
    let mut path = start.to_path_buf();
    for _ in 0..MAXSYMLINKS {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return false;
        };
        if !meta.file_type().is_symlink() {
            return true;
        }
        let Ok(target) = fs::read_link(&path) else {
            return false;
        };
        if meta.uid() != 0 {
            return false;
        }
        path = if target.is_absolute() {
            PathBuf::from(format!("/proc/{pid}/root{}", target.display()))
        } else {
            path.parent().map_or_else(|| target.clone(), |dir| dir.join(&target))
        };
    }
    false
}

fn read_head(file: &File) -> io::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(BINPRM_BUF_SIZE);
    file.take(BINPRM_BUF_SIZE as u64).read_to_end(&mut head)?;
    Ok(head)
}

/// The interpreter and optional argument of a `#!` line, split as
/// `binfmt_script` splits it.
#[must_use]
pub fn parse_shebang(head: &[u8]) -> Option<Vec<String>> {
    let line = head.strip_prefix(b"#!")?;
    let line = line.split(|&b| b == b'\n').next().unwrap_or_default();
    let blank = |b: &u8| *b == b' ' || *b == b'\t';
    let start = line.iter().position(|b| !blank(b))?;
    let line = &line[start..];
    let end = line.iter().position(blank).unwrap_or(line.len());
    let mut out = vec![String::from_utf8_lossy(&line[..end]).into_owned()];
    let rest = &line[end..];
    if let (Some(from), Some(to)) =
        (rest.iter().position(|b| !blank(b)), rest.iter().rposition(|b| !blank(b)))
    {
        out.push(String::from_utf8_lossy(&rest[from..=to]).into_owned());
    }
    Some(out)
}

/// The new image at its exec stop.
#[derive(Debug, Default)]
pub struct Observed {
    pub cmdline: Vec<String>,
    pub exe_path: String,
    pub exe: Option<FileId>,
    pub interpreter: Option<FileId>,
}

impl Observed {
    pub fn read(pid: u32, judged: &Judged) -> Self {
        let cmdline = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let exe_link = format!("/proc/{pid}/exe");
        let interpreter = judged.shebang.as_ref().and_then(|line| {
            let raw = RawPath {
                kind: ExecKind::Execve,
                path: line[0].clone(),
                dirfd: AT_FDCWD,
                flags: 0,
            };
            fs::metadata(raw.through_proc(pid)).ok().map(|m| FileId::of(&m))
        });
        Self {
            cmdline: parse_cmdline(&cmdline),
            exe_path: fs::read_link(&exe_link)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            exe: fs::metadata(&exe_link).ok().map(|m| FileId::of(&m)),
            interpreter,
        }
    }
}

#[must_use]
pub fn parse_cmdline(bytes: &[u8]) -> Vec<String> {
    let Some(body) = bytes.strip_suffix(b"\0").or_else(|| (!bytes.is_empty()).then_some(bytes))
    else {
        return Vec::new();
    };
    body.split(|&b| b == 0).map(|a| String::from_utf8_lossy(a).into_owned()).collect()
}

/// The kernel runs an empty argv as `[""]`.
fn same_argv(seen: &[String], judged: &[String]) -> bool {
    seen == judged || (judged.is_empty() && seen.len() == 1 && seen[0].is_empty())
}

/// Whether the image at the exec stop is the exec the guard judged.
pub fn verify(judged: &Judged, seen: &Observed) -> Result<(), &'static str> {
    let Some(exe) = seen.exe else {
        return Err(CHANGED);
    };
    if judged.file == Some(exe) && same_argv(&seen.cmdline, &judged.argv) {
        return Ok(());
    }
    if let Some(line) = &judged.shebang
        && seen.interpreter == Some(exe)
        && seen.cmdline == judged.script_argv(line)
    {
        return Ok(());
    }
    Err(CHANGED)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waited {
    Gone,
    Exec,
    /// Stopped short of an exec: released with `inject` re-delivered.
    Stopped {
        inject: i32,
    },
}

/// Read a `waitpid` status of a tracee seized with `PTRACE_O_TRACEEXEC`.
/// `None` is a status to wait past.
#[must_use]
pub const fn waited(status: i32) -> Option<Waited> {
    if libc::WIFEXITED(status) || libc::WIFSIGNALED(status) {
        return Some(Waited::Gone);
    }
    if !libc::WIFSTOPPED(status) {
        return None;
    }
    match (status >> 16) & 0xff {
        PTRACE_EVENT_EXEC => Some(Waited::Exec),
        0 => Some(Waited::Stopped { inject: libc::WSTOPSIG(status) }),
        _ => Some(Waited::Stopped { inject: 0 }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(ToString::to_string).collect()
    }

    const BIN: FileId = FileId { dev: 1, ino: 10 };
    const OTHER: FileId = FileId { dev: 1, ino: 11 };
    const SH: FileId = FileId { dev: 1, ino: 12 };

    fn judged(argv: &[&str], file: FileId, shebang: Option<&[&str]>) -> Judged {
        Judged {
            argv: strings(argv),
            filename: "/work/run.sh".into(),
            file: Some(file),
            shebang: shebang.map(strings),
            real_path: None,
            trusted: false,
            _pin: None,
        }
    }

    fn seen(cmdline: &[&str], exe: FileId, interpreter: Option<FileId>) -> Observed {
        Observed { cmdline: strings(cmdline), exe_path: String::new(), exe: Some(exe), interpreter }
    }

    #[test]
    fn the_judged_exec_passes() {
        let j = judged(&["git", "--version"], BIN, None);
        assert_eq!(verify(&j, &seen(&["git", "--version"], BIN, None)), Ok(()));
    }

    #[test]
    fn rewritten_argv_is_refused() {
        let j = judged(&["git", "--version"], BIN, None);
        assert_eq!(verify(&j, &seen(&["git", "push"], BIN, None)), Err(CHANGED));
    }

    #[test]
    fn a_swapped_file_with_the_same_argv_is_refused() {
        let j = judged(&["true", "push"], BIN, None);
        assert_eq!(verify(&j, &seen(&["true", "push"], OTHER, None)), Err(CHANGED));
    }

    #[test]
    fn an_unidentified_file_is_refused() {
        let mut j = judged(&["true"], BIN, None);
        j.file = None;
        assert_eq!(verify(&j, &seen(&["true"], BIN, None)), Err(CHANGED));
        let j = judged(&["true"], BIN, None);
        let mut s = seen(&["true"], BIN, None);
        s.exe = None;
        assert_eq!(verify(&j, &s), Err(CHANGED));
    }

    #[test]
    fn an_empty_argv_runs_as_one_empty_string() {
        let j = judged(&[], BIN, None);
        assert_eq!(verify(&j, &seen(&[""], BIN, None)), Ok(()));
        assert_eq!(verify(&j, &seen(&[], BIN, None)), Ok(()));
        assert_eq!(verify(&j, &seen(&["x"], BIN, None)), Err(CHANGED));
    }

    #[test]
    fn a_script_runs_under_its_interpreter() {
        let j = judged(&["run.sh", "a"], BIN, Some(&["/bin/sh", "-e"]));
        let ok = seen(&["/bin/sh", "-e", "/work/run.sh", "a"], SH, Some(SH));
        assert_eq!(verify(&j, &ok), Ok(()));
    }

    #[test]
    fn a_forged_interpreter_line_is_refused() {
        let j = judged(&["run.sh", "a"], BIN, Some(&["/bin/sh"]));
        let forged = seen(&["/usr/bin/git", "push", "/work/run.sh", "a"], OTHER, Some(SH));
        assert_eq!(verify(&j, &forged), Err(CHANGED));
        let j = judged(&["run.sh", "a"], BIN, None);
        let forged = seen(&["/usr/bin/git", "push", "/work/run.sh", "a"], OTHER, None);
        assert_eq!(verify(&j, &forged), Err(CHANGED));
    }

    #[test]
    fn a_script_run_by_another_binary_is_refused() {
        let j = judged(&["run.sh"], BIN, Some(&["/bin/sh"]));
        assert_eq!(verify(&j, &seen(&["/bin/sh", "/work/run.sh"], OTHER, Some(SH))), Err(CHANGED));
    }

    #[test]
    fn shebang_lines_split_like_the_kernel() {
        assert_eq!(parse_shebang(b"#!/bin/sh\necho"), Some(strings(&["/bin/sh"])));
        assert_eq!(
            parse_shebang(b"#! /usr/bin/env  python3 -u \t\nx"),
            Some(strings(&["/usr/bin/env", "python3 -u"]))
        );
        assert_eq!(parse_shebang(b"#!/bin/bash"), Some(strings(&["/bin/bash"])));
        assert_eq!(parse_shebang(b"#!   \n"), None);
        assert_eq!(parse_shebang(b"\x7fELF"), None);
        assert_eq!(parse_shebang(b""), None);
    }

    #[test]
    fn cmdline_splits_on_nul() {
        assert_eq!(parse_cmdline(b"git\0push\0"), strings(&["git", "push"]));
        assert_eq!(parse_cmdline(b"\0"), strings(&[""]));
        assert_eq!(parse_cmdline(b"a\0\0b\0"), strings(&["a", "", "b"]));
        assert!(parse_cmdline(b"").is_empty());
    }

    fn raw(kind: ExecKind, path: &str, dirfd: u32, flags: u64) -> RawPath {
        RawPath { kind, path: path.into(), dirfd, flags }
    }

    #[test]
    fn kernel_filenames_follow_execveat() {
        assert_eq!(raw(ExecKind::Execve, "run.sh", 0, 0).kernel_filename(), "run.sh");
        assert_eq!(raw(ExecKind::Execveat, "/a/b", 5, 0).kernel_filename(), "/a/b");
        assert_eq!(raw(ExecKind::Execveat, "b", AT_FDCWD, 0).kernel_filename(), "b");
        assert_eq!(raw(ExecKind::Execveat, "b", 5, 0).kernel_filename(), "/dev/fd/5/b");
        assert_eq!(raw(ExecKind::Execveat, "", 5, AT_EMPTY_PATH).kernel_filename(), "/dev/fd/5");
    }

    #[test]
    fn paths_resolve_through_the_targets_view() {
        assert_eq!(
            raw(ExecKind::Execve, "/usr/bin/git", 0, 0).through_proc(7),
            "/proc/7/root/usr/bin/git"
        );
        assert_eq!(raw(ExecKind::Execve, "bin/x", 0, 0).through_proc(7), "/proc/7/cwd/bin/x");
        assert_eq!(raw(ExecKind::Execveat, "x", AT_FDCWD, 0).through_proc(7), "/proc/7/cwd/x");
        assert_eq!(raw(ExecKind::Execveat, "x", 4, 0).through_proc(7), "/proc/7/fd/4/x");
        assert_eq!(raw(ExecKind::Execveat, "", 4, AT_EMPTY_PATH).through_proc(7), "/proc/7/fd/4");
    }

    #[test]
    fn wait_statuses_are_classified() {
        let stopped = |sig: i32, event: i32| (event << 16) | (sig << 8) | 0x7f;
        assert_eq!(waited(stopped(libc::SIGTRAP, PTRACE_EVENT_EXEC)), Some(Waited::Exec));
        assert_eq!(waited(stopped(libc::SIGTRAP, 128)), Some(Waited::Stopped { inject: 0 }));
        assert_eq!(waited(stopped(libc::SIGSTOP, 128)), Some(Waited::Stopped { inject: 0 }));
        assert_eq!(
            waited(stopped(libc::SIGUSR1, 0)),
            Some(Waited::Stopped { inject: libc::SIGUSR1 })
        );
        assert_eq!(waited(7 << 8), Some(Waited::Gone));
        assert_eq!(waited(libc::SIGKILL), Some(Waited::Gone));
        assert_eq!(waited(0xffff), None);
    }

    fn request(path: &str, argv: &[&str]) -> ExecRequest {
        ExecRequest { path: path.into(), argv: strings(argv) }
    }

    #[test]
    fn a_symlink_is_judged_under_the_binary_it_reaches() {
        let mut j = judged(&["ok", "push"], BIN, None);
        j.real_path = Some("/usr/bin/git".into());
        let commands = j.commands(&request("/tmp/ok", &["ok", "push"]));
        assert!(commands.contains(&"ok push".to_string()), "{commands:?}");
        assert!(commands.contains(&"git push".to_string()), "{commands:?}");
        let checks = j.grant_checks(&request("/tmp/ok", &["ok", "push"]));
        assert_eq!(checks, vec![request("/usr/bin/git", &["ok", "push"])]);
    }

    #[test]
    fn a_script_is_judged_as_its_interpreter_run() {
        let mut j = judged(&["run.sh", "origin"], BIN, Some(&["/usr/bin/git", "push"]));
        j.real_path = Some("/work/run.sh".into());
        let req = request("/work/run.sh", &["run.sh", "origin"]);
        let commands = j.commands(&req);
        assert!(commands.contains(&"git push /work/run.sh origin".to_string()), "{commands:?}");
        assert_eq!(
            j.grant_checks(&req),
            vec![request("/usr/bin/git", &["/usr/bin/git", "push", "/work/run.sh", "origin"])]
        );
    }

    #[test]
    fn image_aliases_and_scripts_skip_the_extra_grant_checks() {
        let mut j = judged(&["awk", "1"], BIN, None);
        j.real_path = Some("/usr/bin/mawk".into());
        j.trusted = true;
        let req = request("/usr/bin/awk", &["awk", "1"]);
        assert!(j.grant_checks(&req).is_empty());
        assert!(j.commands(&req).contains(&"mawk 1".to_string()));
        let mut same = judged(&["git"], BIN, None);
        same.real_path = Some("/usr/lib/git-core/git".into());
        assert!(same.grant_checks(&request("/usr/bin/git", &["git"])).is_empty());
    }

    #[test]
    fn only_root_owned_unshared_files_are_the_images() {
        assert!(image_owned(0, 0o100_755));
        assert!(!image_owned(0, 0o100_775));
        assert!(!image_owned(0, 0o100_757));
        assert!(!image_owned(1000, 0o100_755));
    }

    #[test]
    fn pinning_resolves_symlinks_and_reads_the_interpreter_line() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("run.sh");
        fs::write(&script, "#!/bin/sh -e\necho\n").unwrap();
        let link = dir.path().join("ok");
        std::os::unix::fs::symlink(&script, &link).unwrap();
        let raw = RawPath {
            kind: ExecKind::Execve,
            path: link.to_string_lossy().into_owned(),
            dirfd: 0,
            flags: 0,
        };
        let j = Judged::pin(std::process::id(), &raw, strings(&["ok"]));
        let real = fs::canonicalize(&script).unwrap();
        assert_eq!(j.real_path.as_deref(), Some(real.to_str().unwrap()));
        assert_eq!(j.shebang, Some(strings(&["/bin/sh", "-e"])));
        assert!(j.file.is_some());
        let mine = fs::metadata(&script).unwrap().uid() != 0;
        if mine {
            assert!(!j.trusted, "a file the agent owns is not the image's");
        }
    }
}
