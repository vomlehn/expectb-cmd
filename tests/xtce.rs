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
fn xtce_as_across_documents() {
    // as converts a number received to a type of one document, for a
    // parameter of the other, and the parameter back to a built-in type
    let dir = TestDir::new("xtce-as");
    let (input, out) = (dir.file("in"), dir.file("out"));
    std::fs::write(&input, [0x00, 0x29]).unwrap();
    let (types, params) = (file("types.xtce"), file("params.xtce"));
    let script = file("as.expectb");
    let xtce = format!("--xtce={}", params);
    let args = ["-x", &types, &xtce, "-f", &script, "file", &input, &out];
    let output = run(&args, b"");
    assert!(output.status.success(), "{:?}", output);
    assert_eq!(std::fs::read(&out).unwrap(), [0x00, 0x2a, 0x2a, 0x00, 0x54]);
    // Doubled, 0x8001 is 65538, outside the 16 bits the type is held as:
    // an error, not wrapped to 2
    std::fs::write(&input, [0x80, 0x00]).unwrap();
    let output = run(&args, b"");
    assert!(!output.status.success(), "{:?}", output);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("65538 doesn't fit in a u16be"),
        "{}",
        stderr
    );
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

/// The XTCE of the CCSDS-like packets libexpectb's XTCE tests use, among
/// them Event, whose size varies.
///
/// # Returns
///
/// The path of packets.xtce, as text.
fn packets_xtce() -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../libexpectb/xtce/packets.xtce")
        .to_string_lossy()
        .into_owned()
}

/// An Event packet, APID 2, whose size is that of its note.
///
/// # Arguments
///
/// * `note` - The note it carries, at most 255 bytes
///
/// # Returns
///
/// The packet's bytes: its header, its NoteSize and its note.
fn event(note: &[u8]) -> Vec<u8> {
    let mut p = vec![0x00, 0x02, 0x00, note.len() as u8 + 1];
    p.push(note.len() as u8);
    p.extend_from_slice(note);
    p
}

/// An Hk packet, APID 1, of fixed size: a Temp of 21, an Uptime of 7,
/// Volts of 24.0 and the Heater on.
const HK: [u8; 15] = [
    0x00, 0x01, 0x00, 0x0b, 0x00, 0x15, 0x07, 0x00, 0x00, 0x00, 0x41, 0xc0,
    0x00, 0x00, 0x01,
];

/// The script the socket tests run: it matches Events and Hks until the
/// input ends or nothing comes for a second, printing each.
const PACKET_SCRIPT: &str = "config log_user = false; space_system ${/S} { \
     loop { match within 1 { \
     try($e) ^ ${Event} { println \"Event [\" text($e.Note) \"]\"; } \
     try($h) ^ ${Hk} { println \"Hk\"; } \
     otherwise($o) { println \"nomatch\"; } \
     timeout { break; } eof { println \"eof\"; break; } } } }";

#[test]
fn test_varying_packets_over_tcp() {
    // A device on a TCP connection sends packets whose size varies, back
    // to back with one that doesn't, three bytes to a write, so that a
    // packet comes in pieces across reads; then one it doesn't finish
    // before it closes the connection
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let device = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut stream = event(b"hello");
        stream.extend_from_slice(&HK);
        stream.extend(event(b""));
        stream.extend(event(b"world"));
        stream.extend_from_slice(&event(b"cut short")[..7]);
        for piece in stream.chunks(3) {
            conn.write_all(piece).unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let packets = packets_xtce();
    let script = format!("{} ", PACKET_SCRIPT);
    let out = run(
        &[
            "-v",
            "-x",
            &packets,
            "-c",
            &script,
            "socket:inet,stream,tcp",
            &addr,
        ],
        b"",
    );
    device.join().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{}", stderr);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Event [hello]\nHk\nEvent []\nEvent [world]\neof\n"
    );
    assert!(stderr.contains("none while it ran"), "{}", stderr);
}

#[test]
fn test_varying_packets_over_udp() {
    // A device on a UDP socket answers a request with datagrams, each
    // meant as one packet: those whose measured length is their own are
    // packets, and one a byte longer or cut short isn't
    let device = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = device.local_addr().unwrap().to_string();
    device.set_read_timeout(Some(WAIT)).unwrap();
    let device = std::thread::spawn(move || {
        let mut request = [0u8; 16];
        let (n, from) = device.recv_from(&mut request).unwrap();
        assert_eq!(&request[..n], &[0x01]);
        let mut longer = event(b"hello");
        longer.push(0x99);
        let short = &event(b"hello")[..6];
        let datagrams: [&[u8]; 5] =
            [&event(b"hello"), &longer, &HK, short, &event(b"world")];
        for d in datagrams {
            device.send_to(d, from).unwrap();
        }
    });
    let packets = packets_xtce();
    let script = PACKET_SCRIPT.replacen("{ loop", "{ send 0x[01]; loop", 1);
    let out = run(
        &[
            "-v",
            "-x",
            &packets,
            "-c",
            &script,
            "socket:inet,dgram,udp",
            &addr,
        ],
        b"",
    );
    device.join().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{}", stderr);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Event [hello]\nnomatch\nHk\nnomatch\nEvent [world]\n"
    );
    assert!(stderr.contains("none while it ran"), "{}", stderr);
}
