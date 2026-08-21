//! The daemonless process model (SPEC §4.2).
//!
//! A single lockfile `$XDG_RUNTIME_DIR/rwed/rwed.lock` is guarded with
//! `flock(LOCK_EX | LOCK_NB)`. The kernel owns the lock for the lifetime
//! of the open file description, so:
//!   - a stale file can never fake a running session (the lock dies with
//!     the process — crash, panic, kill -9, OOM all release it);
//!   - two fast invocations cannot interleave check-then-write, because
//!     flock itself is the atomic check-and-set.
//!
//! Toggle semantics:
//!   lock busy  → read pid from the lockfile → SIGUSR1 (commit) → exit
//!   lock free  → fork; the child becomes the session (setsid, writes its
//!                pid into the lockfile); the parent exits immediately so
//!                the Sway keybind returns in < 1 ms.

use std::fs::{self, OpenOptions};
use std::io;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use libc::{c_int, flock, fork, kill, setsid, EWOULDBLOCK};

use crate::paths;

/// Outcomes for the *parent* process. The child never returns from
/// `toggle()`/`start()`: it runs the session in place (see the fork arms)
/// so that the `lock` File keeping the flock alive is never dropped.
pub enum ToggleOutcome {
    /// Signalled a running session to commit; its pid.
    Signalled(c_int),
    /// No session was running and we are the parent after forking.
    Spawned(c_int),
}

fn open_lock() -> Result<std::fs::File> {
    let dir = paths::runtime_dir();
    fs::create_dir_all(&dir).context("creating runtime dir")?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(paths::lock_file())
        .context("opening lockfile")
}

/// flock(LOCK_EX | LOCK_NB): Ok when acquired, Err(EWOULDBLOCK) when a
/// session already holds it, Err(other) on real failures (permissions…).
fn try_lock(file: &std::fs::File) -> io::Result<()> {
    loop {
        let r = unsafe { flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if r == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(e);
    }
}

/// Read the session pid stored in the lockfile (best effort).
pub fn read_session_pid() -> Option<i32> {
    let mut f = fs::File::open(paths::lock_file()).ok()?;
    let mut buf = [0u8; 16];
    let n = f.read(&mut buf).ok()?;
    let s = String::from_utf8_lossy(&buf[..n]).trim().to_string();
    s.parse::<i32>().ok()
}

fn signal_session(sig: i32) -> Result<i32> {
    // The pid is written by the child a few milliseconds after start;
    // retry briefly.
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        if let Some(pid) = read_session_pid() {
            match unsafe { kill(pid, sig) } {
                0 => return Ok(pid),
                -1 => {
                    let e = io::Error::last_os_error();
                    match e.raw_os_error() {
                        // ESRCH: that pid is a *stale* value left in the
                        // lockfile by a previous session (the live child
                        // has not overwritten it yet). NOT success —
                        // keep waiting for the live session's pid.
                        Some(libc::ESRCH) => {}
                        _ => return Err(e.into()),
                    }
                }
                _ => return Ok(pid),
            }
        }
        if Instant::now() >= deadline {
            return Err(anyhow!("no live session pid in lockfile (still starting?)"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Remove a stale `active` file if no session actually holds the lock
/// (crash between writing `active` and exiting, or manual lock removal).
pub fn clean_stale_active_if_lock_free() {
    let active = paths::active_file();
    if !active.exists() {
        return;
    }
    let Ok(file) = open_lock() else {
        return;
    };
    let is_free = match try_lock(&file) {
        Ok(()) => {
            let _ = file.set_len(0);
            true
        }
        Err(_) => false,
    };
    if is_free {
        let _ = fs::remove_file(&active);
    }
}

/// Toggle: start a session, or commit the running one (SPEC §4.1).
pub fn toggle() -> Result<ToggleOutcome> {
    clean_stale_active_if_lock_free();

    let lock = open_lock()?;
    match try_lock(&lock) {
        Err(e) if e.raw_os_error() == Some(EWOULDBLOCK) => {
            // A session is running (the kernel holds the lock for it).
            let pid = signal_session(libc::SIGUSR1)?;
            Ok(ToggleOutcome::Signalled(pid))
        }
        Err(e) => Err(anyhow!("flock: {e} — is $XDG_RUNTIME_DIR writable?")),
        Ok(()) => {
            // Lock acquired — held until this process tree dies.
            let pid = unsafe { fork() };
            match pid {
                -1 => Err(io::Error::last_os_error()).map_err(Into::into),
                0 => {
                    // Child: run the session *in place* and never return.
                    // Returning would drop `lock` below, closing the fd
                    // that carries the flock — the session would run
                    // lockless and a second `rwed` could fork a duplicate.
                    crate::session::run()
                }
                n => Ok(ToggleOutcome::Spawned(n)),
            }
        }
    }
}

/// Explicit start: never signals; errors if a session already runs.
pub fn start() -> Result<ToggleOutcome> {
    clean_stale_active_if_lock_free();

    let lock = open_lock()?;
    match try_lock(&lock) {
        Err(e) if e.raw_os_error() == Some(EWOULDBLOCK) => {
            Err(anyhow!(
                "a session is already recording (pid {:?})",
                read_session_pid()
            ))
        }
        Err(e) => Err(anyhow!("flock: {e}")),
        Ok(()) => {
            let pid = unsafe { fork() };
            match pid {
                -1 => Err(io::Error::last_os_error()).map_err(Into::into),
                0 => {
                    // Child: see toggle() — the session runs in place so
                    // the flock-carrying `lock` is never dropped.
                    crate::session::run()
                }
                n => Ok(ToggleOutcome::Spawned(n)),
            }
        }
    }
}

/// Explicit commit (SPEC §7 `rwed stop`): never starts a session.
/// Ok(Some(pid)) = commit signalled, Ok(None) = nothing running (a no-op
/// with a warning in main), Err = real failure (flock error…).
pub fn stop() -> Result<Option<i32>> {
    let lock = open_lock()?;
    match try_lock(&lock) {
        Err(e) if e.raw_os_error() == Some(EWOULDBLOCK) => {
            Ok(Some(signal_session(libc::SIGUSR1)?))
        }
        Err(e) => Err(anyhow!("flock: {e}")),
        Ok(()) => Ok(None),
    }
}

/// Cancel: SIGTERM the running session (drops the recording).
pub fn cancel() -> Result<i32> {
    match read_session_pid() {
        Some(pid) => {
            // kill(pid, 0) = liveness probe. A dead pid here is a stale
            // value in the lockfile (no session running), not a success.
            match unsafe { kill(pid, 0) } {
                0 => {}
                -1 if io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) => {
                    return Err(anyhow!("no running session to cancel"));
                }
                _ => return Err(io::Error::last_os_error().into()),
            }
            if unsafe { kill(pid, libc::SIGTERM) } == 0 {
                Ok(pid)
            } else {
                let e = io::Error::last_os_error();
                match e.raw_os_error() {
                    Some(libc::ESRCH) => Ok(pid), // raced the exit; fine
                    _ => Err(e.into()),
                }
            }
        }
        None => Err(anyhow!("no running session to cancel")),
    }
}

/// Best-effort lock state probe for `rwed doctor` (does not modify the
/// file when it is busy).
pub enum LockProbe {
    Free,
    Busy,
    Error(String),
}

pub fn lock_probe() -> LockProbe {
    let Ok(file) = open_lock() else {
        return LockProbe::Error("cannot open lockfile (runtime dir missing?)".into());
    };
    match try_lock(&file) {
        Ok(()) => LockProbe::Free,
        Err(e) if e.raw_os_error() == Some(EWOULDBLOCK) => LockProbe::Busy,
        Err(e) => LockProbe::Error(e.to_string()),
    }
}

/// Called by the session process (child) right after forking.
/// - setsid: detach from the launching terminal
/// - write our pid into the lockfile (which we already hold)
pub fn session_child_setup() -> io::Result<()> {
    unsafe {
        setsid();
    }
    let pid = std::process::id();
    let mut file = open_lock().map_err(|e| io::Error::other(e.to_string()))?;
    // We already hold the lock on the parent-side fd; rewriting the file
    // content here needs no re-lock (same process).
    file.set_len(0)?;
    file.write_all(pid.to_string().as_bytes())?;
    file.flush()?;
    Ok(())
}
