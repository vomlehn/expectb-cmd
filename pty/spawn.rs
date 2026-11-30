//! Start a program on a pseudo-terminal, as the leader of a session of
//! its own, with the terminal as its standard input, output and error and
//! as its controlling terminal, as expect(1)'s spawn does.
//!
//! This is shared, by `#[path]`, by examples/run-on-pty.rs and by the
//! tests' tests/common/mod.rs; it isn't part of expectb itself.

use std::fs::File;
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

use nix::fcntl::{fcntl, FcntlArg, FdFlag};

/// Make a pseudo-terminal, neither of whose sides goes to a child unless
/// it is given to it.
///
/// # Returns
///
/// The terminal's other side, which the program is talked to on, and the
/// terminal's side for the program.
///
/// # Errors
///
/// Returns a message if it can't be made or set up.
pub fn open() -> Result<(File, File), String> {
    let pty = nix::pty::openpty(None, None)
        .map_err(|e| format!("can't make a pseudo-terminal: {}", e))?;
    // SAFETY: openpty() gave both descriptors, which nothing else owns
    let (other, terminal) = unsafe {
        (File::from_raw_fd(pty.master), File::from_raw_fd(pty.slave))
    };
    for fd in [other.as_raw_fd(), terminal.as_raw_fd()] {
        fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))
            .map_err(|e| format!("can't set up the pseudo-terminal: {}", e))?;
    }
    Ok((other, terminal))
}

/// Start a program on a pseudo-terminal, as the leader of a session of
/// its own with the terminal as its controlling terminal.
///
/// # Arguments
///
/// * `argv`     - The program and its arguments
/// * `terminal` - The terminal's side for the program
///
/// # Returns
///
/// The running program.
///
/// # Errors
///
/// Returns a message if it can't be started.
pub fn start<S: AsRef<str>>(
    argv: &[S],
    terminal: &File,
) -> Result<Child, String> {
    let stdio = || -> Result<Stdio, String> {
        terminal
            .try_clone()
            .map(Stdio::from)
            .map_err(|e| format!("can't set up the pseudo-terminal: {}", e))
    };
    let program = argv[0].as_ref();
    let mut command = Command::new(program);
    command
        .args(argv[1..].iter().map(|a| a.as_ref()))
        .stdin(stdio()?)
        .stdout(stdio()?)
        .stderr(stdio()?);
    // SAFETY: between fork and exec, only async-signal-safe calls are
    // made: setsid, and ioctl to take the terminal as the controlling one
    unsafe {
        command.pre_exec(|| {
            nix::unistd::setsid().map_err(std::io::Error::from)?;
            if libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn().map_err(|e| format!("{}: {}", program, e))
}
