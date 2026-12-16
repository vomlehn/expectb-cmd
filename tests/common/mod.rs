//! What the tests that run expectb at a terminal share: a pseudo-terminal
//! that stands in for the person's, which a test reads what expectb shows
//! on and types on, and a directory of a test's own.

// Each test file uses only some of this
#![allow(dead_code)]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::process::Child;
use std::time::{Duration, Instant};

#[path = "../../pty/spawn.rs"]
mod spawn;

/// The longest a test waits for what it is looking for. The examples keep
/// expect(1)'s ten-second timeout, which uart-speed waits through.
pub const WAIT: Duration = Duration::from_secs(30);

/// Give the directory the expect(1) man page examples are in.
///
/// # Returns
///
/// The directory.
pub fn examples() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../examples/expect-man")
}

/// Give the directory of the common test tools, such as the responder and
/// fake-login, which play what the expect(1) man page examples talk to.
///
/// # Returns
///
/// The directory.
#[allow(dead_code)]
pub fn runners() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../test/bin")
}

/// Give the path of the expectb being tested.
///
/// # Returns
///
/// The path.
pub fn expectb() -> &'static str {
    env!("CARGO_BIN_EXE_expectb")
}

pub use libexpectb::test_util::TestDir;

/// Give the path of the responder's log, in a test's directory.
///
/// # Arguments
///
/// * `dir` - The test's directory
///
/// # Returns
///
/// The path.
pub fn responder_log(dir: &TestDir) -> String {
    dir.file("responder.log")
}

/// Give what the responder logged, in a test's directory.
///
/// # Arguments
///
/// * `dir` - The test's directory
///
/// # Returns
///
/// The log, or nothing if there is none.
pub fn logged(dir: &TestDir) -> String {
    fs::read_to_string(responder_log(dir)).unwrap_or_default()
}

/// A way to wait for a process to exit, with a deadline, and to kill it,
/// without polling: a Linux pidfd, which poll() finds readable once the
/// process has exited, and which names that process alone, so a signal
/// sent through it can't reach another that has taken its process id.
pub struct ExitWatch {
    /// The pidfd
    fd: OwnedFd,
}

impl ExitWatch {
    /// Watch a process that hasn't been waited for yet.
    ///
    /// # Arguments
    ///
    /// * `child` - The process
    ///
    /// # Returns
    ///
    /// The watch.
    ///
    /// # Panics
    ///
    /// Panics if the kernel can't give a pidfd, as before Linux 5.3.
    pub fn new(child: &Child) -> ExitWatch {
        // SAFETY: pidfd_open takes a process id and flags, and gives a new
        // file descriptor, which nothing else owns, or -1
        let fd = unsafe {
            libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0)
        };
        assert!(fd >= 0, "pidfd_open: {}", std::io::Error::last_os_error());
        // SAFETY: fd is a file descriptor just opened, owned by nothing else
        ExitWatch {
            fd: unsafe { OwnedFd::from_raw_fd(fd as i32) },
        }
    }

    /// Wait, sleeping in poll(), until the process exits or the deadline
    /// passes. The process isn't reaped: Child::wait does that after.
    ///
    /// # Arguments
    ///
    /// * `deadline` - When to give up
    ///
    /// # Returns
    ///
    /// True if it has exited, false if the deadline passed first.
    pub fn wait(&self, deadline: Instant) -> bool {
        use nix::errno::Errno;
        use nix::poll::{poll, PollFd, PollFlags};
        loop {
            // Rounded up, so as not to give up before the deadline
            let left = deadline.saturating_duration_since(Instant::now());
            let ms = left.as_nanos().div_ceil(1_000_000);
            let ms = ms.min(i32::MAX as u128) as i32;
            let raw = self.fd.as_fd().as_raw_fd();
            let mut fds = [PollFd::new(raw, PollFlags::POLLIN)];
            match poll(&mut fds, ms) {
                Ok(0) => return false,
                Ok(_) => return true,
                // A signal cut the sleep short: sleep for what is left
                Err(Errno::EINTR) => continue,
                Err(e) => panic!("poll on a pidfd: {}", e),
            }
        }
    }

    /// Kill the process with SIGKILL, through the pidfd.
    pub fn kill(&self) {
        // SAFETY: pidfd_send_signal takes the pidfd, a signal, a NULL
        // siginfo and flags; it reads nothing else
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.fd.as_raw_fd(),
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            );
        }
    }
}

/// A command running at a terminal of its own, as a person would run it,
/// with what it has shown there.
pub struct Terminal {
    /// The terminal's other side, which the test reads and types on
    other: File,
    /// The command
    child: Child,
    /// Everything shown on the terminal so far
    shown: Vec<u8>,
    /// How much of shown has been looked through by wait_for
    seen: usize,
    /// True once the terminal's input has ended
    ended: bool,
}

impl Terminal {
    /// Run a command at a new terminal, which is its standard input,
    /// output and error and its controlling terminal, as /dev/tty.
    ///
    /// # Arguments
    ///
    /// * `argv` - The command and its arguments
    ///
    /// # Returns
    ///
    /// The terminal.
    pub fn run(argv: &[&str]) -> Terminal {
        let (other, terminal) = spawn::open().unwrap();
        let child = spawn::start(argv, &terminal).unwrap();
        drop(terminal);
        Terminal {
            other,
            child,
            shown: Vec::new(),
            seen: 0,
            ended: false,
        }
    }

    /// Wait for text to be shown on the terminal, after what earlier waits
    /// found.
    ///
    /// # Arguments
    ///
    /// * `text` - The text
    ///
    /// # Panics
    ///
    /// Panics, showing the terminal, if the text isn't shown in time.
    pub fn wait_for(&mut self, text: &str) {
        let deadline = Instant::now() + WAIT;
        loop {
            let rest = &self.shown[self.seen..];
            if let Some(at) = find(rest, text.as_bytes()) {
                self.seen += at + text.len();
                return;
            }
            if !self.read(deadline) {
                panic!(
                    "{:?} wasn't shown; the terminal showed:\n{}",
                    text,
                    self.transcript()
                );
            }
        }
    }

    /// Read what the terminal shows next.
    ///
    /// # Arguments
    ///
    /// * `deadline` - When to give up
    ///
    /// # Returns
    ///
    /// False at the end of the input or the deadline.
    fn read(&mut self, deadline: Instant) -> bool {
        use nix::poll::{poll, PollFd, PollFlags};
        if self.ended {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let ms = (deadline - now).as_millis().min(i32::MAX as u128) as i32;
        let mut fds = [PollFd::new(self.other.as_raw_fd(), PollFlags::POLLIN)];
        if poll(&mut fds, ms).unwrap() == 0 {
            return false;
        }
        let mut buf = [0u8; 4096];
        match self.other.read(&mut buf) {
            Ok(n) if n > 0 => {
                self.shown.extend_from_slice(&buf[..n]);
                true
            }
            // A terminal no one has open any more gives EIO
            _ => {
                self.ended = true;
                false
            }
        }
    }

    /// Type text, with no Enter after it.
    ///
    /// # Arguments
    ///
    /// * `text` - The text
    pub fn type_text(&mut self, text: &str) {
        self.other.write_all(text.as_bytes()).unwrap();
    }

    /// Type a line, ending it with Enter.
    ///
    /// # Arguments
    ///
    /// * `line` - The line, without the Enter
    pub fn type_line(&mut self, line: &str) {
        self.other.write_all(line.as_bytes()).unwrap();
        self.other.write_all(b"\r").unwrap();
    }

    /// Wait for the command to exit, reading what it shows until then.
    ///
    /// # Returns
    ///
    /// Its exit status.
    ///
    /// # Panics
    ///
    /// Panics, showing the terminal, if it doesn't exit in time.
    pub fn finish(&mut self) -> i32 {
        let deadline = Instant::now() + WAIT;
        while self.read(deadline) {}
        if !ExitWatch::new(&self.child).wait(deadline) {
            let _ = self.child.kill();
            panic!(
                "the command didn't exit; the terminal showed:\n{}",
                self.transcript()
            );
        }
        self.child.wait().unwrap().code().unwrap_or(-1)
    }

    /// Give what the terminal has shown, for a failure's message.
    ///
    /// # Returns
    ///
    /// The text.
    pub fn transcript(&self) -> String {
        String::from_utf8_lossy(&self.shown).into_owned()
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Find bytes in other bytes.
///
/// # Arguments
///
/// * `haystack` - Where to look
/// * `needle`   - What to look for
///
/// # Returns
///
/// Where it starts, if it is there.
pub fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}
