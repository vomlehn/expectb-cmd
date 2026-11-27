//! Tests of the statements that talk to the person at the terminal,
//! expect_tty and expect_tty_secret, run at a pseudo-terminal that
//! stands in for the person's.

mod common;

use common::{expectb, Terminal};

/// Run a script at a terminal, on the stdio I/O object, which the script
/// doesn't use.
///
/// # Arguments
///
/// * `options` - expectb's options
/// * `script`  - The script
///
/// # Returns
///
/// The terminal expectb runs at.
fn run(options: &[&str], script: &str) -> Terminal {
    let mut argv = vec![expectb()];
    argv.extend_from_slice(options);
    argv.extend_from_slice(&["-c", script, "stdio"]);
    Terminal::run(&argv)
}

#[test]
fn expect_tty_reads_a_line() {
    let mut terminal = run(
        &[],
        "$a = expect_tty \"name: \"; send_tty \"<\" text($a) \">\";",
    );
    terminal.wait_for("name: ");
    terminal.type_line("alice");
    terminal.wait_for("<alice>");
    assert_eq!(terminal.finish(), 0, "{}", terminal.transcript());
}

#[test]
fn expect_tty_max_limits_a_line() {
    let mut terminal =
        run(&["--expect-tty-max=4"], "$a = expect_tty \"name: \";");
    terminal.wait_for("name: ");
    terminal.type_line("toolong");
    assert_ne!(terminal.finish(), 0, "{}", terminal.transcript());
}

#[test]
fn unbounded_expect_tty_has_no_limit() {
    // unbounded overrides --expect-tty-max, for expect_tty and
    // expect_tty_secret alike
    let mut terminal = run(
        &["--expect-tty-max=4"],
        "$a = unbounded expect_tty \"name: \"; \
         $b = unbounded expect_tty_secret \"secret: \"; \
         send_tty \"<\" text($a) \",\" text($b) \">\";",
    );
    terminal.wait_for("name: ");
    terminal.type_line("toolong");
    terminal.wait_for("secret: ");
    terminal.type_line("longsecret");
    terminal.wait_for("<toolong,longsecret>");
    assert_eq!(terminal.finish(), 0, "{}", terminal.transcript());
}
