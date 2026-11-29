//! What the tests that run expectb at a terminal share: a pseudo-terminal
//! that stands in for the person's, which a test reads what expectb shows
//! on and types on, and a directory of a test's own.

// Each test file uses only some of this
#![allow(dead_code)]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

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
    env!("CARGO_BIN_EXE_expectb-all")
}

/// A directory of a test's own, removed when the test ends.
pub struct TestDir {
    /// The directory
    pub path: PathBuf,
}

impl TestDir {
    /// Make a directory for a test.
    ///
    /// # Arguments
    ///
    /// * `name` - The test's name, which the directory's name includes
    ///
    /// # Returns
    ///
    /// The directory.
    pub fn new(name: &str) -> TestDir {
        let path = std::env::temp_dir().join(format!(
            "expectb-test-{}-{}",
            name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        TestDir { path }
    }

    /// Give the path of the responder's log.
    ///
    /// # Returns
    ///
    /// The path.
    pub fn log(&self) -> String {
        self.path
            .join("responder.log")
            .to_string_lossy()
            .into_owned()
    }

    /// Give what the responder logged.
    ///
    /// # Returns
    ///
    /// The log.
    pub fn logged(&self) -> String {
        fs::read_to_string(self.log()).unwrap_or_default()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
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
        let pty = nix::pty::openpty(None, None).unwrap();
        // SAFETY: openpty() gave both descriptors, which nothing else owns
        let (other, terminal) = unsafe {
            (File::from_raw_fd(pty.master), File::from_raw_fd(pty.slave))
        };
        // Only the test holds the other side
        nix::fcntl::fcntl(
            other.as_raw_fd(),
            nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC),
        )
        .unwrap();
        let mut command = Command::new(argv[0]);
        command
            .args(&argv[1..])
            .stdin(Stdio::from(terminal.try_clone().unwrap()))
            .stdout(Stdio::from(terminal.try_clone().unwrap()))
            .stderr(Stdio::from(terminal.try_clone().unwrap()));
        // SAFETY: between fork and exec, only async-signal-safe calls are
        // made: setsid, and ioctl to take the terminal as the controlling
        // one
        unsafe {
            command.pre_exec(|| {
                nix::unistd::setsid().map_err(std::io::Error::from)?;
                if libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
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
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code().unwrap_or(-1);
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                panic!(
                    "the command didn't exit; the terminal showed:\n{}",
                    self.transcript()
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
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
