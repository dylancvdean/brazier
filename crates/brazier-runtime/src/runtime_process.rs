//! Keep engine processes tied to the daemon even when its destructors cannot run.

use std::ffi::OsStr;
use tokio::process::Command;

pub const LAUNCH_FAILED: i32 = 125;

pub(crate) fn probe_launched(status: std::process::ExitStatus) -> bool {
    status
        .code()
        .is_some_and(|code| !cfg!(unix) || code != LAUNCH_FAILED)
}

#[cfg(unix)]
pub use unix::{contain_children, run_helper, stop_children};
#[cfg(unix)]
pub(crate) use unix::{library_path_key, library_path_key_for};

pub(crate) fn command(program: impl AsRef<OsStr>) -> Command {
    Command::from(std_command(program))
}

pub(crate) fn std_command(program: impl AsRef<OsStr>) -> std::process::Command {
    #[cfg(unix)]
    if let Some(command) = unix::guarded_command(program.as_ref()) {
        return command;
    }
    brazier_protocol::desktop::background_command(program)
}

#[cfg(unix)]
mod unix {
    use std::{
        ffi::OsStr,
        io::{self, PipeReader, PipeWriter},
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::process::CommandExt as _,
        },
        path::PathBuf,
        process::Stdio,
        sync::{Mutex, OnceLock},
    };

    use anyhow::{Context, ensure};
    use std::process::Command;

    const EXEC: &str = "--internal-runtime-exec";
    const WATCH: &str = "--internal-runtime-watch";
    const RUNTIME_LIBRARY_PATH: &str = "BRAZIER_INTERNAL_RUNTIME_LIBRARY_PATH";
    static LIFETIME: OnceLock<(PathBuf, PipeReader, Mutex<Option<PipeWriter>>)> = OnceLock::new();

    pub fn contain_children() -> anyhow::Result<()> {
        let (reader, writer) = io::pipe().context("create runtime lifetime pipe")?;
        LIFETIME
            .set((std::env::current_exe()?, reader, Mutex::new(Some(writer))))
            .map_err(|_| anyhow::anyhow!("runtime containment already initialized"))
    }

    pub fn stop_children() {
        if let Some((_, _, writer)) = LIFETIME.get() {
            writer.lock().unwrap().take();
        }
    }

    pub(super) fn guarded_command(program: &OsStr) -> Option<Command> {
        let (executable, reader, _) = LIFETIME.get()?;
        let fd = reader.as_raw_fd();
        let mut command = Command::new(executable);
        command.args([OsStr::new(EXEC), OsStr::new(&fd.to_string()), program]);
        command.process_group(0);
        // Only the launcher inherits the read end. The daemon's write end
        // stays close-on-exec so its death always signals EOF.
        unsafe {
            command.pre_exec(move || set_inheritable(fd, true));
        }
        Some(command)
    }

    pub(crate) fn library_path_key() -> &'static str {
        if cfg!(target_os = "macos") {
            "DYLD_LIBRARY_PATH"
        } else {
            "LD_LIBRARY_PATH"
        }
    }

    pub(crate) fn library_path_key_for(command: &std::process::Command) -> &'static str {
        if command.get_args().next() == Some(OsStr::new(EXEC)) {
            RUNTIME_LIBRARY_PATH
        } else {
            library_path_key()
        }
    }

    fn set_inheritable(fd: libc::c_int, inheritable: bool) -> io::Result<()> {
        let flags = if inheritable { 0 } else { libc::FD_CLOEXEC };
        if unsafe { libc::fcntl(fd, libc::F_SETFD, flags) } == -1 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn run_helper() -> Option<anyhow::Result<()>> {
        let mut args = std::env::args_os().skip(1);
        let mode = args.next()?;
        let result = match mode.to_str()? {
            EXEC => (|| {
                let fd = args
                    .next()
                    .and_then(|arg| arg.to_str()?.parse().ok())
                    .context("missing runtime lifetime descriptor")?;
                let program = args.next().context("missing runtime program")?;
                ensure!(
                    fd > libc::STDERR_FILENO && unsafe { libc::getpgrp() == libc::getpid() },
                    "runtime launcher requires an isolated group and lifetime pipe"
                );
                set_inheritable(fd, false)?;
                let reader = unsafe { OwnedFd::from_raw_fd(fd) };
                std::process::Command::new(std::env::current_exe()?)
                    .arg(WATCH)
                    .arg(std::process::id().to_string())
                    .stdin(Stdio::from(reader))
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .context("start runtime watchdog")?;
                let mut runtime = std::process::Command::new(program);
                runtime.args(args);
                if let Some(path) = std::env::var_os(RUNTIME_LIBRARY_PATH) {
                    runtime
                        .env_remove(RUNTIME_LIBRARY_PATH)
                        .env(library_path_key(), path);
                }
                // Keep the runtime at the PID already tracked by Tokio.
                Err(runtime.exec().into())
            })(),
            WATCH => (|| {
                let group = args
                    .next()
                    .and_then(|arg| arg.to_str()?.parse::<libc::pid_t>().ok())
                    .context("missing runtime process group")?;
                ensure!(group > 1 && unsafe { libc::getpgrp() } == group);
                watch(group);
                Ok(())
            })(),
            _ => return None,
        };
        Some(result)
    }

    fn watch(group: libc::pid_t) {
        let mut fd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        unsafe {
            for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
                libc::signal(signal, libc::SIG_IGN);
            }
            while libc::getppid() == group {
                match libc::poll(&raw mut fd, 1, 250) {
                    0 => {}
                    -1 if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
                    _ => break,
                }
            }
            // We are still a member, so this group ID cannot have been recycled.
            libc::killpg(group, libc::SIGKILL);
        }
    }
}

#[cfg(windows)]
pub fn contain_children() -> anyhow::Result<()> {
    use std::{
        io, mem,
        os::windows::io::{FromRawHandle, OwnedHandle},
        ptr,
        sync::OnceLock,
    };

    use anyhow::Context;
    use windows_sys::Win32::System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        },
        Threading::GetCurrentProcess,
    };

    static JOB: OnceLock<OwnedHandle> = OnceLock::new();
    if JOB.get().is_some() {
        anyhow::bail!("runtime containment already initialized");
    }
    let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error()).context("create runtime Job Object");
    }
    let job = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if unsafe {
        SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            mem::size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error()).context("configure runtime Job Object");
    }
    // Assign the daemon before any runtime starts. Children inherit the job
    // at creation; no suspended-process or post-spawn assignment race.
    if unsafe { AssignProcessToJobObject(handle, GetCurrentProcess()) } == 0 {
        return Err(io::Error::last_os_error()).context("join runtime Job Object");
    }
    // The non-inheritable handle must close at process exit, not at Rust scope exit.
    let _ = JOB.set(job);
    Ok(())
}

#[cfg(not(any(unix, windows)))]
pub fn contain_children() -> anyhow::Result<()> {
    Ok(())
}
