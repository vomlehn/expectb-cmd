//! run-on-pty: run a program on a pseudo-terminal, then a command that
//! talks to it.
//!
//! Run as: run-on-pty program [arg ...] -- command [arg ...]
//!
//! This does outside expectb what expect(1)'s spawn does inside a script.
//! It starts program on a new pseudo-terminal, as the leader of a session
//! of its own, with the terminal as its standard input, output and error
//! and as its controlling terminal, so it behaves as it would for a person
//! at a terminal. Then it runs command with the terminal's other side as
//! file descriptor 3, which expectb's fd I/O type takes:
//!
//!     run-on-pty ./fake-login -- expectb --var host=h rlogin.expectb fd 3
//!
//! command keeps run-on-pty's standard input, output and error, so expectb
//! still has the person's terminal for expect_tty and log_user.
//! run-on-pty exits with command's status, or 128 plus the signal that
//! ended it. If program hasn't exited a second after command has, it is
//! killed; until then the terminal stays open, so that program can still
//! read what it was sent last.

use std::fs::File;
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{exit, Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use nix::fcntl::{fcntl, FcntlArg, FdFlag};

/// The descriptor command gets the terminal's other side as.
const COMMAND_FD: RawFd = 3;

/// How long program has to exit after command has.
const GRACE: Duration = Duration::from_secs(1);

/// The usage message.
const USAGE: &str = "usage: run-on-pty program [arg ...] -- command [arg ...]";

/// Run program on a pseudo-terminal and command beside it, and exit with
/// command's status.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (program, command) = match split_args(&args) {
        Some(split) => split,
        None => {
            eprintln!("{}", USAGE);
            exit(2);
        }
    };
    let status = match run(program, command) {
        Ok(status) => status,
        Err(message) => {
            eprintln!("run-on-pty: {}", message);
            exit(127);
        }
    };
    exit(exit_code(status));
}

/// Split the arguments at the first `--` into program and command.
///
/// # Arguments
///
/// * `args` - The arguments, without run-on-pty's own name
///
/// # Returns
///
/// The program and its arguments, and the command and its arguments; or
/// None if there is no `--` or either side is empty.
fn split_args(args: &[String]) -> Option<(&[String], &[String])> {
    let at = args.iter().position(|a| a == "--")?;
    let (program, command) = (&args[..at], &args[at + 1..]);
    match program.is_empty() || command.is_empty() {
        true => None,
        false => Some((program, command)),
    }
}

/// Start program on a pseudo-terminal, run command with the terminal's
/// other side as descriptor 3, wait for command, then give program its
/// grace to exit.
///
/// # Arguments
///
/// * `program` - The program and its arguments
/// * `command` - The command and its arguments
///
/// # Returns
///
/// Command's exit status.
///
/// # Errors
///
/// Returns a message if the pseudo-terminal can't be made or either can't
/// be started.
fn run(program: &[String], command: &[String]) -> Result<ExitStatus, String> {
    let pty = nix::pty::openpty(None, None)
        .map_err(|e| format!("can't make a pseudo-terminal: {}", e))?;
    // SAFETY: openpty() gave both descriptors, which nothing else owns
    let (other, terminal) = unsafe {
        (File::from_raw_fd(pty.master), File::from_raw_fd(pty.slave))
    };
    // Neither side goes to a child unless it is given to it
    for fd in [other.as_raw_fd(), terminal.as_raw_fd()] {
        fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))
            .map_err(|e| format!("can't set up the pseudo-terminal: {}", e))?;
    }

    let mut program_child = start_program(program, &terminal)?;
    drop(terminal);

    let status = run_command(command, other.as_raw_fd());
    // The terminal stays open while the program has its grace, so that it
    // can read what it was sent last, which closing it would throw away
    stop_program(&mut program_child);
    drop(other);
    status
}

/// Start a program on a pseudo-terminal, as the leader of a session of its
/// own with the terminal as its controlling terminal.
///
/// # Arguments
///
/// * `program`  - The program and its arguments
/// * `terminal` - The terminal's side for the program
///
/// # Returns
///
/// The running program.
///
/// # Errors
///
/// Returns a message if it can't be started.
fn start_program(program: &[String], terminal: &File) -> Result<Child, String> {
    let stdio = || -> Result<Stdio, String> {
        terminal
            .try_clone()
            .map(Stdio::from)
            .map_err(|e| format!("can't set up the pseudo-terminal: {}", e))
    };
    let mut command = Command::new(&program[0]);
    command
        .args(&program[1..])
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
    command
        .spawn()
        .map_err(|e| format!("{}: {}", program[0], e))
}

/// Run the command with the terminal's other side as descriptor 3, and
/// wait for it.
///
/// # Arguments
///
/// * `command` - The command and its arguments
/// * `other`   - The terminal's other side
///
/// # Returns
///
/// Its exit status.
///
/// # Errors
///
/// Returns a message if it can't be started.
fn run_command(command: &[String], other: RawFd) -> Result<ExitStatus, String> {
    let mut child = Command::new(&command[0]);
    child.args(&command[1..]);
    // SAFETY: between fork and exec, only async-signal-safe calls are
    // made: dup2, and fcntl to let the descriptor through exec
    unsafe {
        child.pre_exec(move || {
            if other == COMMAND_FD {
                // Already in place, but closed on exec
                if libc::fcntl(COMMAND_FD, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            } else if libc::dup2(other, COMMAND_FD) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    child.status().map_err(|e| format!("{}: {}", command[0], e))
}

/// Wait a while for the program to exit, then kill it if it hasn't.
///
/// # Arguments
///
/// * `child` - The program
fn stop_program(child: &mut Child) {
    let deadline = Instant::now() + GRACE;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Give the status to exit with for command's: its exit code, or 128
/// plus the signal that ended it, as a shell gives.
///
/// # Arguments
///
/// * `status` - Command's status
///
/// # Returns
///
/// The code.
fn exit_code(status: ExitStatus) -> i32 {
    match (status.code(), status.signal()) {
        (Some(code), _) => code,
        (None, Some(signal)) => 128 + signal,
        (None, None) => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::split_args;

    /// Make owned arguments from words.
    ///
    /// # Arguments
    ///
    /// * `words` - The words
    ///
    /// # Returns
    ///
    /// The arguments.
    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn test_split_args() {
        let a =
            args(&["prog", "x", "--", "expectb", "s", "fd", "3", "--", "h"]);
        let (program, command) = split_args(&a).unwrap();
        assert_eq!(program, &args(&["prog", "x"])[..]);
        assert_eq!(command, &args(&["expectb", "s", "fd", "3", "--", "h"])[..]);
        assert!(split_args(&args(&["prog"])).is_none());
        assert!(split_args(&args(&["--", "expectb"])).is_none());
        assert!(split_args(&args(&["prog", "--"])).is_none());
    }
}
