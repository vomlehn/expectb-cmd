//! Tests of interact inside a script, at a pseudo-terminal that stands in
//! for the person's, with cat on a pipe as the program, which sends back
//! what the person types.

mod common;

use common::{expectb, Terminal};

/// Run a script at a terminal, on cat through a pipe, under the default,
/// --mem-alloc=parsing-only, so that the run is checked.
///
/// # Arguments
///
/// * `script` - The script
///
/// # Returns
///
/// The terminal expectb runs at.
fn run(script: &str) -> Terminal {
    Terminal::run(&[expectb(), "-c", script, "pipe", "cat"])
}

#[test]
fn interact_escape_returns_to_the_script() {
    // What is typed goes to cat, which sends it back to be shown; ~.
    // runs its clause, which leaves, and the script goes on
    let mut terminal =
        run("interact { input($_) \"~.\" { break; } } println \"<back>\";");
    terminal.type_line("hello");
    terminal.wait_for("hello");
    terminal.type_text("~.");
    terminal.wait_for("<back>");
    assert_eq!(terminal.finish(), 0, "{}", terminal.transcript());
}

#[test]
fn interact_sends_what_stops_matching() {
    // ~ is held while ~. may follow, and sent with the x once it can't
    let mut terminal =
        run("interact { input($_) \"~.\" { break; } } println \"<back>\";");
    terminal.type_line("~x");
    terminal.wait_for("~x");
    terminal.type_text("~.");
    terminal.wait_for("<back>");
    assert_eq!(terminal.finish(), 0, "{}", terminal.transcript());
}

#[test]
fn interact_output_clause_replies() {
    // When cat sends PING, the clause sends PONG, which cat sends back
    let mut terminal = run("interact { input($_) \"~.\" { break; } \
         output($p) \"PING\" { send \"PONG \" $p hex [0a]; } }");
    terminal.type_line("PING");
    terminal.wait_for("PONG PING");
    terminal.type_text("~.");
    assert_eq!(terminal.finish(), 0, "{}", terminal.transcript());
}

#[test]
fn interact_break_gives_a_value() {
    let mut terminal = run(
        "$why = interact { input($k) \"q\" { break \"quit \" $k; } } \
         println \"<\" text($why) \">\";",
    );
    terminal.type_text("q");
    terminal.wait_for("<quit q>");
    assert_eq!(terminal.finish(), 0, "{}", terminal.transcript());
}

#[test]
fn interact_timeout() {
    // Nothing comes for a second, so the timeout clause runs
    let mut terminal = run(
        "interact within (1) { timeout { println \"<tick>\"; break; } } \
         println \"<back>\";",
    );
    terminal.wait_for("<tick>");
    terminal.wait_for("<back>");
    assert_eq!(terminal.finish(), 0, "{}", terminal.transcript());
}

#[test]
fn interact_eof() {
    // The program ends, so the eof clause runs, and the script goes on
    let mut terminal = Terminal::run(&[
        expectb(),
        "-c",
        "interact { eof { println \"<eof>\"; } } println \"<back>\";",
        "pipe",
        "echo",
        "hi",
    ]);
    terminal.wait_for("hi");
    terminal.wait_for("<eof>");
    terminal.wait_for("<back>");
    assert_eq!(terminal.finish(), 0, "{}", terminal.transcript());
}

#[test]
fn plain_interact_goes_on_after() {
    // interact; alone copies until the program ends, then the script goes
    // on
    let mut terminal = Terminal::run(&[
        expectb(),
        "-c",
        "interact; println \"<back>\";",
        "pipe",
        "echo",
        "hi",
    ]);
    terminal.wait_for("hi");
    terminal.wait_for("<back>");
    assert_eq!(terminal.finish(), 0, "{}", terminal.transcript());
}
