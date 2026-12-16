//! Tests of ExitWatch, which the other tests wait for expectb with: it
//! must say a process has exited only once it has, give up at its
//! deadline otherwise, and kill a process that is still running.

mod common;

use common::{ExitWatch, WAIT};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Start cat reading a pipe the test holds open, so that it runs until
/// the test closes the pipe or kills it.
///
/// # Returns
///
/// The process.
fn cat() -> std::process::Child {
    Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
}

#[test]
fn a_running_process_runs_past_the_deadline() {
    // cat can't exit while its input is open, so the wait ends at its
    // deadline, saying so, and not before it
    let mut child = cat();
    let watch = ExitWatch::new(&child);
    let start = Instant::now();
    let deadline = start + Duration::from_millis(100);
    assert!(!watch.wait(deadline));
    assert!(Instant::now() >= deadline);
    assert!(child.try_wait().unwrap().is_none());
    // Closing its input ends it, which the wait then sees
    drop(child.stdin.take());
    assert!(watch.wait(Instant::now() + WAIT));
    assert!(child.wait().unwrap().success());
}

#[test]
fn an_exit_already_made_is_seen() {
    // A process that has exited, though not been waited for, is seen at
    // once, even with a deadline that has passed
    let mut child = cat();
    drop(child.stdin.take());
    let watch = ExitWatch::new(&child);
    assert!(watch.wait(Instant::now() + WAIT));
    assert!(watch.wait(Instant::now()));
    assert!(child.wait().unwrap().success());
}

#[test]
fn kill_ends_it() {
    // Killing through the watch ends the process, by SIGKILL
    use std::os::unix::process::ExitStatusExt;
    let mut child = cat();
    let watch = ExitWatch::new(&child);
    watch.kill();
    assert!(watch.wait(Instant::now() + WAIT));
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
}
