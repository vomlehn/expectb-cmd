//! Tests of -x and --xtce that run expectb itself: reading a document
//! from standard input, which only a separate process can be given, and
//! a mission split across documents, types in one and the parameters
//! that use them in the other.

mod common;

use common::{expectb, TestDir, WAIT};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Give the path of one of these tests' files.
///
/// # Arguments
///
/// * `name` - The file's name, in tests/xtce
///
/// # Returns
///
/// The path, as text.
fn file(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/xtce")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

/// Run expectb, giving it what standard input reads, and wait for it to
/// end, killing it if it takes longer than WAIT.
///
/// # Arguments
///
/// * `args`  - expectb's arguments
/// * `stdin` - What its standard input reads, before it ends
///
/// # Returns
///
/// How it ended, and what it wrote on standard output and error.
fn run(args: &[&str], stdin: &[u8]) -> Output {
    let mut child = Command::new(expectb())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Closing the pipe ends standard input, after the document
    let mut pipe = child.stdin.take().unwrap();
    pipe.write_all(stdin).unwrap();
    drop(pipe);
    let deadline = Instant::now() + WAIT;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("expectb {:?} didn't end within {:?}", args, WAIT);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

/// What count.expectb sends: /SC/Count, 42, as a 16-bit unsigned integer,
/// most significant byte first.
const COUNT: [u8; 2] = [0x00, 0x2a];

#[test]
fn xtce_from_standard_input() {
    // -x - reads the parameters' document from standard input, and the
    // script, from a file, sets and sends a parameter of it
    let dir = TestDir::new("xtce-stdin");
    let out = dir.path.join("out").to_string_lossy().into_owned();
    let params = std::fs::read(file("params.xtce")).unwrap();
    let (types, script) = (file("types.xtce"), file("count.expectb"));
    let args = [
        "-x",
        &types,
        "-x",
        "-",
        "-f",
        &script,
        "file",
        "/dev/null",
        &out,
    ];
    let output = run(&args, &params);
    assert!(output.status.success(), "{:?}", output);
    assert_eq!(std::fs::read(&out).unwrap(), COUNT);
}

#[test]
fn xtce_split_across_documents() {
    // -x and --xtce together give both halves of the mission, and the
    // script runs
    let dir = TestDir::new("xtce-split");
    let out = dir.path.join("out").to_string_lossy().into_owned();
    let (types, params) = (file("types.xtce"), file("params.xtce"));
    let script = file("count.expectb");
    let xtce = format!("--xtce={}", params);
    let args = [
        "-x",
        &types,
        &xtce,
        "-f",
        &script,
        "file",
        "/dev/null",
        &out,
    ];
    let output = run(&args, b"");
    assert!(output.status.success(), "{:?}", output);
    assert_eq!(std::fs::read(&out).unwrap(), COUNT);
    // Either half alone fails, so both are read: without the types, the
    // parameter's type can't be resolved, and without the parameters,
    // there is no parameter
    for half in [&types, &params] {
        let args = ["-x", half, "-f", &script, "file", "/dev/null", &out];
        let output = run(&args, b"");
        assert!(!output.status.success(), "{:?}", output);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("/SC/Count"), "{}", stderr);
    }
}

#[test]
fn test_bad_packet_under_parsing_only() {
    // A packet whose CRC is wrong is nomatch under the default
    // --mem-alloc=parsing-only, and handling it allocates nothing: the
    // codec's error holds the field's number, not a copy of its name
    let packets = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../libexpectb/xtce/packets.xtce")
        .to_string_lossy()
        .into_owned();
    let script = "config log_user = false; \
                  $b: /S/Checked = expect within 1; \
                  if $b == nomatch { println \"nomatch\"; }";
    let out = run(
        &[
            "-v",
            "-x",
            &packets,
            "-c",
            script,
            "pipe",
            "printf",
            "\\000\\003\\000\\004\\022\\064\\000\\000",
        ],
        b"",
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{}", stderr);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "nomatch\n");
    assert!(stderr.contains("none while it ran"), "{}", stderr);
    assert!(!stderr.contains("handling errors"), "{}", stderr);
}

#[test]
fn test_varying_packets_under_parsing_only() {
    // Packets whose size varies are matched by their prefix and read
    // whole under the default --mem-alloc=parsing-only, allocating
    // nothing while the script runs
    let packets = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../libexpectb/xtce/packets.xtce")
        .to_string_lossy()
        .into_owned();
    let script = "config log_user = false; space_system ${/S} { loop { \
                  match within 1 { \
                  try($e) ^ ${Event} { println text($e.Note); } \
                  timeout { break; } eof { break; } } } }";
    let out = run(
        &[
            "-v",
            "-x",
            &packets,
            "-c",
            script,
            "pipe",
            "printf",
            "\\000\\002\\000\\006\\005hello\\000\\002\\000\\001\\000",
        ],
        b"",
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{}", stderr);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello\n\n");
    assert!(stderr.contains("none while it ran"), "{}", stderr);
}
