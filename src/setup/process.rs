//! Finding, stopping and starting the daemon and xbindkeys.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, TryLockError};
use std::io::ErrorKind;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};

const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const START_TIMEOUT: Duration = Duration::from_secs(5);

/// A process held by descriptor, so a signal can't reach another one that got the same number.
pub struct Process {
    pid: i32,
    fd: OwnedFd,
}

impl Process {
    /// All processes for which `wanted` holds. It is asked after the descriptor is open.
    fn find(wanted: impl Fn(i32) -> bool) -> Vec<Self> {
        let Ok(entries) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
            // Cheap test first: most processes aren't wanted
            .filter(|pid| wanted(*pid))
            .filter_map(|pid| {
                let fd = pidfd_open(Pid::from_raw(pid)?, PidfdFlags::empty()).ok()?;
                wanted(pid).then_some(Self { pid, fd })
            })
            .collect()
    }

    /// The command that started this process, with its environment.
    pub fn command(&self) -> Result<Command> {
        let gone = || format!("Can't read how process {} was started", self.pid);
        let mut words = arguments(self.pid).into_iter().map(OsString::from_vec);
        let program = words.next().filter(|word| !word.is_empty());
        let mut command = Command::new(program.with_context(gone)?);
        let environment = fs::read(format!("/proc/{}/environ", self.pid)).with_context(gone)?;
        let variables = environment.split(|b| *b == 0).filter_map(|variable| {
            let equals = variable.iter().position(|b| *b == b'=')?;
            let (name, value) = variable.split_at(equals);
            Some((OsStr::from_bytes(name), OsStr::from_bytes(&value[1..])))
        });
        command
            .args(words)
            .env_clear()
            .envs(variables)
            .current_dir(fs::read_link(format!("/proc/{}/cwd", self.pid)).with_context(gone)?);
        Ok(command)
    }

    /// Ask the process to end, and wait until it has.
    pub fn stop(&self) -> Result<()> {
        match pidfd_send_signal(&self.fd, Signal::TERM) {
            Err(rustix::io::Errno::SRCH) => return Ok(()),
            result => result.with_context(|| format!("Can't stop process {}", self.pid))?,
        }
        let timeout = Timespec::try_from(STOP_TIMEOUT)?;
        // The descriptor becomes readable when the process ends
        let ended = poll(&mut [PollFd::new(&self.fd, PollFlags::IN)], Some(&timeout))?;
        ensure!(ended > 0, "Process {} doesn't stop", self.pid);
        Ok(())
    }
}

fn arguments(pid: i32) -> Vec<Vec<u8>> {
    let line = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let line = line.strip_suffix(b"\0").unwrap_or(&line);
    line.split(|b| *b == 0).map(<[u8]>::to_vec).collect()
}

/// The xbindkeys processes that use `~/.xbindkeysrc` of this home folder.
pub fn xbindkeys(home: &Path) -> Vec<Process> {
    let home = [b"HOME=", home.as_os_str().as_bytes()].concat();
    Process::find(|pid| {
        let name = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        if name.trim_end() != "xbindkeys" {
            return false;
        }
        // Only readable for our own processes
        let environment = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        let other_file = arguments(pid)
            .iter()
            .any(|arg| [&b"-f"[..], b"--file", b"-fg", b"--file-guile"].contains(&arg.as_slice()));
        environment.split(|b| *b == 0).any(|v| v == home) && !other_file
    })
}

/// Start xbindkeys again after it was stopped.
pub fn restart_xbindkeys(command: &mut Command) -> Result<()> {
    // Without `-n` it forks twice to get into the background, and can't be stopped reliably until
    // it is done
    let has_option = command
        .get_args()
        .any(|arg| arg == "-n" || arg == "--nodaemon");
    if !has_option {
        command.arg("-n");
    }
    let child = detach(command).spawn();
    let mut child = child.context("Can't start xbindkeys again")?;
    // It ends at once if it can't use the display or its file
    std::thread::sleep(Duration::from_millis(300));
    ensure!(
        child.try_wait()?.is_none(),
        "xbindkeys didn't start again. Run it yourself: xbindkeys"
    );
    Ok(())
}

fn detach(command: &mut Command) -> &mut Command {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Closing the terminal or pressing Ctrl+C in it must not end the process
        .process_group(0)
}

fn is_locked(lock: &Path) -> Result<bool> {
    let file = match File::open(lock) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        result => result.with_context(|| format!("Can't open {}", lock.display()))?,
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("Can't check {}", lock.display()))
        }
    }
}

fn is_daemon(pid: i32, lock: &Path) -> bool {
    let program = fs::read_link(format!("/proc/{pid}/exe")).unwrap_or_default();
    let is_ours = program
        .file_name()
        .is_some_and(|name| name.as_bytes().starts_with(b"bettrwrite"));
    if !is_ours || arguments(pid).get(1).is_none_or(|arg| arg != b"daemon") {
        return false;
    }
    let Ok(descriptors) = fs::read_dir(format!("/proc/{pid}/fd")) else {
        return false;
    };
    descriptors.flatten().any(|entry| {
        let number = entry.file_name();
        let info = Path::new("/proc")
            .join(format!("{pid}/fdinfo"))
            .join(number);
        fs::read_link(entry.path()).is_ok_and(|target| target == lock)
            // Tells the owner of the lock from a second daemon that is about to give up
            && fs::read_to_string(info).is_ok_and(|info| info.contains("lock:"))
    })
}

/// Returns whether a daemon was running.
pub fn stop_daemon(lock: &Path) -> Result<bool> {
    if !is_locked(lock)? {
        return Ok(false);
    }
    let lock = fs::canonicalize(lock)?;
    let daemons = Process::find(|pid| is_daemon(pid, &lock));
    for daemon in &daemons {
        daemon.stop()?;
    }
    ensure!(
        !daemons.is_empty() && !is_locked(&lock)?,
        "Another program holds {}. Log out and in again to restart bettrWrite.",
        lock.display()
    );
    Ok(true)
}

/// Start the daemon independent of this terminal, and make sure that it stays up.
pub fn start_daemon(mut command: Command, lock: &Path) -> Result<()> {
    let program = command.get_program().to_owned();
    let mut child = detach(&mut command)
        .spawn()
        .with_context(|| format!("Can't start {}", program.display()))?;
    wait_until_ready(&mut child, lock)
        .inspect_err(|_| {
            // Without effect if it ended by itself
            let _ = child.kill();
            let _ = child.wait();
        })
        .map_err(|error| anyhow!("{error}. Run `{} daemon` to see why.", program.display()))
}

fn wait_until_ready(child: &mut Child, lock: &Path) -> Result<()> {
    let start = Instant::now();
    let mut ready_since = None;
    loop {
        if let Some(status) = child.try_wait()? {
            bail!("The daemon stopped right away ({status})");
        }
        if ready_since.is_none() && is_locked(lock)? {
            ready_since = Some(Instant::now());
        }
        // It takes the lock first, so give it a moment to fail at something else
        if ready_since.is_some_and(|ready| ready.elapsed() > Duration::from_millis(500)) {
            return Ok(());
        }
        ensure!(
            start.elapsed() < START_TIMEOUT,
            "The daemon started but isn't ready after {} seconds",
            START_TIMEOUT.as_secs()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
