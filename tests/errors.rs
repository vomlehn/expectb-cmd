//! Tests of what expectb says when it can't do what was asked, and how
//! it exits: each message starts with the program's name and says what
//! to change, in the script's terms, and a mistake in the command line
//! exits 2, as clap's own usage errors do.

mod common;

use common::expectb;
use std::io::Write;
use std::process::{Command, Output, Stdio};

/// Run expectb and collect what it printed and how it exited.
///
/// # Arguments
///
/// * `args` - The command line after the program's name
///
/// # Returns
///
/// The output and exit status.
fn run(args: &[&str]) -> Output {
    Command::new(expectb()).args(args).output().unwrap()
}

/// Check that a run exited with `code` and said everything in `wanted`
/// on standard error, after the program's name.
///
/// # Arguments
///
/// * `out`    - The run's output
/// * `code`   - The exit status it should have
/// * `wanted` - Text the message should hold
fn assert_says(out: &Output, code: i32, wanted: &[&str]) {
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(code), "{}", err);
    assert!(err.starts_with("expectb: "), "{}", err);
    for w in wanted {
        assert!(err.contains(w), "{:?} doesn't say {:?}", err, w);
    }
}

#[test]
fn a_missing_io_type_is_a_usage_error() {
    let out = run(&["-c", "exit success;"]);
    assert_says(&out, 2, &["No I/O type given", "pipe cat"]);
}

#[test]
fn an_unknown_io_type_is_a_usage_error() {
    let out = run(&["-c", "exit success;", "nosuch"]);
    assert_says(&out, 2, &["Unknown I/O type \"nosuch\"", "I/O OBJECTS"]);
}

#[test]
fn a_bad_option_value_is_a_usage_error() {
    let out = run(&["-t", "soon", "-c", "exit success;", "pipe", "cat"]);
    assert_says(&out, 2, &["Invalid --timeout value \"soon\""]);
}

#[test]
fn a_syntax_error_names_the_token_and_what_could_come() {
    // The parser's own message gave the position twice and the token by
    // its name in the grammar, LParen
    let out = run(&["-c", "match { try \"x\" { } }", "pipe", "cat"]);
    assert_says(
        &out,
        1,
        &["Line 1: column 14: `\"x\"` can't come here; expected `(`"],
    );
}

#[test]
fn a_script_cut_short_says_so() {
    let out = run(&["-c", "send \"x\"", "pipe", "cat"]);
    assert_says(
        &out,
        1,
        &["the script ends in the middle of a command", "`;`"],
    );
}

#[test]
fn a_timeout_shows_text_as_text() {
    let out = run(&[
        "-t",
        "1",
        "-c",
        "expect \"goodbye\\n\";",
        "pipe",
        "printf",
        "hello\\n",
    ]);
    assert_says(
        &out,
        1,
        &["Timed out waiting for \"goodbye\\n\", received \"hello\\n\""],
    );
}

#[test]
fn a_timeout_shows_other_bytes_in_hex() {
    let out =
        run(&["-t", "1", "-c", "expect 0x[80];", "pipe", "printf", "\\001"]);
    assert_says(&out, 1, &["waiting for 0x[80], received 0x[01]"]);
}

/// Run expectb with the script given on its standard input, as `-f -`,
/// and collect what it printed and how it exited.
///
/// # Arguments
///
/// * `script` - The script's bytes, which need not be UTF-8
///
/// # Returns
///
/// The output and exit status.
fn run_script_bytes(script: &[u8]) -> Output {
    let mut child = Command::new(expectb())
        .args(["-f", "-", "pipe", "cat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(script).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn a_script_that_is_not_utf8_names_the_line_and_column() {
    // The second line's "é" is a two-byte character, so the Latin-1 byte
    // 0xe9 after it is in the third column in characters, the fourth in
    // bytes
    let out = run_script_bytes(b"exit success;\n\xc3\xa9x\xe9;\n");
    assert_says(
        &out,
        1,
        &["standard input, line 2, column 3", "must be UTF-8", "iconv"],
    );
}

#[test]
fn a_utf16_script_says_how_to_convert_it() {
    for bom in [&b"\xff\xfe"[..], &b"\xfe\xff"[..]] {
        let mut script = bom.to_vec();
        script.extend_from_slice(b"e\0x\0");
        let out = run_script_bytes(&script);
        assert_says(
            &out,
            1,
            &[
                "standard input looks like UTF-16",
                "must be UTF-8",
                "iconv -f UTF-16 -t UTF-8",
            ],
        );
    }
}

#[test]
fn a_utf8_byte_order_mark_is_skipped() {
    let out = run_script_bytes(b"\xef\xbb\xbfexit success;\n");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{}", err);
}
