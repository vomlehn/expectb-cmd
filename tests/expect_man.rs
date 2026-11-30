//! Tests that run the examples in examples/expect-man the way an expect(1)
//! script is run: a person runs expectb at a terminal, and the program the
//! script talks to runs on a pseudo-terminal of its own, as expect(1)'s
//! spawn runs one.
//!
//! Each test runs expectb on a pseudo-terminal, standing in for the
//! person: it reads what expectb shows there and types where the script
//! asks, as for a password. expectb doesn't start programs itself, so
//! run-on-pty starts the program on a pseudo-terminal, as expect(1)'s
//! spawn would, and gives expectb the terminal's other side with the fd
//! I/O type. The program is test/bin/responder.py, which plays the
//! program each example of the man page talks to and writes what it
//! receives to a log, or fake-login, which asks for a password, then runs
//! a shell.

mod common;

use common::{
    examples, expectb, logged, responder_log, runners, Terminal, TestDir,
};

/// Run an example against the responder, which run-on-pty starts on a
/// pseudo-terminal, as an expect(1) script would spawn it.
///
/// # Arguments
///
/// * `example` - The example's name, as "send-hello"
/// * `dir`     - The test's directory, for the responder's log
///
/// # Returns
///
/// The terminal expectb runs at.
fn run_example(example: &str, dir: &TestDir) -> Terminal {
    let script = examples().join(format!("{}.expectb", example));
    let responder = runners().join("responder.py");
    let log = responder_log(&dir);
    on_pty(
        &["python3", responder.to_str().unwrap(), example, &log],
        &[script.to_str().unwrap()],
    )
}

/// Give the path of run-on-pty, an example of this crate, which cargo
/// test builds beside the tests, in target/debug/examples.
///
/// # Returns
///
/// The path, as text.
///
/// # Panics
///
/// If it hasn't been built, as when only some of the tests were built.
fn run_on_pty() -> String {
    let path = std::path::Path::new(expectb())
        .with_file_name("examples")
        .join("run-on-pty");
    assert!(
        path.exists(),
        "{} isn't built: run cargo build --example run-on-pty",
        path.display()
    );
    path.to_string_lossy().into_owned()
}

/// Run expectb at a terminal, talking to a program that run-on-pty starts
/// on a pseudo-terminal of its own and gives expectb as file descriptor 3.
///
/// # Arguments
///
/// * `program` - The program and its arguments
/// * `before`  - expectb's arguments before the I/O object: its options
///               and the script
///
/// # Returns
///
/// The terminal expectb runs at.
fn on_pty(program: &[&str], before: &[&str]) -> Terminal {
    let run_on_pty = run_on_pty();
    let mut argv = vec![run_on_pty.as_str()];
    argv.extend_from_slice(program);
    argv.push("--");
    argv.push(expectb());
    argv.extend_from_slice(before);
    argv.extend_from_slice(&["fd", "3"]);
    Terminal::run(&argv)
}

/// Run an example that asks nothing of the person, and check that it
/// succeeds.
///
/// # Arguments
///
/// * `example` - The example's name
/// * `shown`   - Text the terminal must show, in order
///
/// # Returns
///
/// What the responder logged.
fn check_example(example: &str, shown: &[&str]) -> String {
    let dir = TestDir::new(example);
    let mut terminal = run_example(example, &dir);
    for text in shown {
        terminal.wait_for(text);
    }
    let status = terminal.finish();
    assert_eq!(status, 0, "the terminal showed:\n{}", terminal.transcript());
    logged(&dir)
}

#[test]
fn send_hello() {
    // The return arrives as a newline, as the terminal makes it
    let log = check_example("send-hello", &[]);
    assert!(log.contains("received b'hello world\\n'"), "{}", log);
}

#[test]
fn leftover() {
    check_example(
        "leftover",
        &["abcdefgh", "abcd was consumed and efgh was left"],
    );
}

#[test]
fn indices() {
    check_example("indices", &["matched bbbcabkkkk, leaving a"]);
}

#[test]
fn login_glob() {
    check_example("login-glob", &["busy", "connected"]);
}

#[test]
fn login_regexp() {
    check_example("login-regexp", &["busy", "connected"]);
}

#[test]
fn send_human() {
    let log = check_example("send-human", &[]);
    assert!(log.contains("I'm hungry.  Let's do lunch.\\n"), "{}", log);
    assert!(log.contains("Goodd party lash night!\\n"), "{}", log);
}

#[test]
fn uart_speed() {
    // The responder ignores what comes before it is ready, so the script
    // waits through a timeout and sends a return again
    let log = check_example("uart-speed", &["got the prompt"]);
    assert!(log.contains("received b'speed 9600\\n'"), "{}", log);
    assert!(log.contains(": ready"), "{}", log);
}

#[test]
fn secure_telnet() {
    let dir = TestDir::new("secure-telnet");
    let mut terminal = run_example("secure-telnet", &dir);
    terminal.wait_for("Password for very.secure.gov: ");
    terminal.type_line("hunter2");
    let status = terminal.finish();
    assert_eq!(status, 0, "the terminal showed:\n{}", terminal.transcript());
    // Echo was off while the password was typed
    assert!(!terminal.transcript().contains("hunter2"));
    let log = logged(&dir);
    assert!(log.contains("received b'hunter2\\n'"), "{}", log);
}

/// Run the rlogin example, logging in to fake-login's shell as alice on
/// localhost, the host and user given as variables with --var.
///
/// # Arguments
///
/// * `interact` - True to run with --interact
/// * `password` - The password to type
///
/// # Returns
///
/// The terminal expectb runs at, once the password has been typed.
fn rlogin(interact: bool, password: &str) -> Terminal {
    let options: &[&str] = match interact {
        true => &["--interact"],
        false => &[],
    };
    rlogin_with(options, password)
}

/// Run the rlogin example as rlogin() does, with expectb's options.
///
/// # Arguments
///
/// * `options`  - expectb's options
/// * `password` - The password to type
///
/// # Returns
///
/// The terminal expectb runs at, once the password has been typed.
fn rlogin_with(options: &[&str], password: &str) -> Terminal {
    let script = examples().join("rlogin.expectb");
    let login = runners().join("fake-login");
    let mut before = vec!["--var", "host=localhost", "--var", "user=alice"];
    before.extend_from_slice(options);
    before.push(script.to_str().unwrap());
    let mut terminal = on_pty(&[login.to_str().unwrap()], &before);
    terminal.wait_for("password (for alice) on localhost: ");
    terminal.type_line(password);
    terminal
}

#[test]
fn rlogin_logs_in() {
    let mut terminal = rlogin(false, "secret");
    terminal.wait_for("logged in");
    let status = terminal.finish();
    assert_eq!(status, 0, "the terminal showed:\n{}", terminal.transcript());
    assert!(!terminal.transcript().contains("secret"));
}

#[test]
fn rlogin_logs_in_without_allocating() {
    // With a limit on the line typed, everything rlogin keeps has room
    // made for it before it runs, which the run checks
    let mut terminal = rlogin_with(
        &["--mem-alloc=parsing-only", "--expect-tty-max=64"],
        "secret",
    );
    terminal.wait_for("logged in");
    let status = terminal.finish();
    assert_eq!(status, 0, "the terminal showed:\n{}", terminal.transcript());
}

#[test]
fn rlogin_wrong_password() {
    // The expect(1) script's bare exit is exit success
    let mut terminal = rlogin(false, "wrong");
    terminal.wait_for("invalid password or account");
    let status = terminal.finish();
    assert_eq!(status, 0, "the terminal showed:\n{}", terminal.transcript());
}

#[test]
fn rlogin_interact() {
    // Once logged in, the person uses the shell, as with interact
    let mut terminal = rlogin(true, "secret");
    terminal.wait_for("logged in");
    terminal.type_line("echo $((6 * 7))");
    terminal.wait_for("42");
    terminal.type_line("exit");
    let status = terminal.finish();
    assert_eq!(status, 0, "the terminal showed:\n{}", terminal.transcript());
}
