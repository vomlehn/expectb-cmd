//! Tests of -x and --xtce that run expectb itself: reading a document
//! from standard input, which only a separate process can be given, and
//! a mission split across documents, types in one and the parameters
//! that use them in the other.

mod common;

use common::{expectb, ExitWatch, TestDir, WAIT};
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

/// The readings of what XTCE leaves open that the test documents need,
/// each tcs-xtce 0's, named one by one so that a point a document newly
/// relies on is seen: an argument's calibrator, which there is none of,
/// is read as a parameter's is; an argument given no value is sent as
/// zero; a value an included container assigns is checked; a repeat
/// count counts every copy; a size tag counts bytes and is counted in the
/// size; a boolean's value is true or false, and its encoding may hold
/// either value; unused bits and
/// fixed values aren't checked; and an enumeration's value no label lists
/// or a value outside a ValidRange is an error when it is met.
const TEST_READINGS: &str = "argument-calibrated:as-parameter,\
     argument-no-value:zero,boolean-value:boolean,boolean-values:either,\
     fixed-value-check:ignore,included-assignment:checked,\
     repeat-count:count-all,size-tag-unit:bytes,\
     string-size-includes:counted-in,unlisted-enum:runtime-error,\
     unused-bits:unchecked,valid-range:runtime-error";

/// Run expectb, giving it what standard input reads, and wait for it to
/// end, killing it if it takes longer than WAIT. Its output is read as it
/// comes, so a full pipe can't keep it from ending. A run given an XTCE
/// document reads it with TEST_READINGS.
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
    let xtce = args.iter().any(|a| *a == "-x" || a.starts_with("--xtce"));
    let readings: &[&str] = match xtce {
        true => &["--resolve-open", TEST_READINGS],
        false => &[],
    };
    run_as_given(&[readings, args].concat(), stdin)
}

/// Run expectb as run() does, with only the arguments given.
///
/// # Arguments
///
/// * `args`  - expectb's arguments
/// * `stdin` - What its standard input reads, before it ends
///
/// # Returns
///
/// How it ended, and what it wrote on standard output and error.
fn run_as_given(args: &[&str], stdin: &[u8]) -> Output {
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
    let watch = ExitWatch::new(&child).unwrap();
    let output = std::thread::spawn(move || child.wait_with_output());
    if !watch.wait(Instant::now() + WAIT).unwrap() {
        watch.kill().unwrap();
        panic!("expectb {:?} didn't end within {:?}", args, WAIT);
    }
    output.join().unwrap().unwrap()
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
    for (half, names) in [(&params, "/Types/CountType"), (&types, "/SC/Count")]
    {
        let args = ["-x", half, "-f", &script, "file", "/dev/null", &out];
        let output = run(&args, b"");
        assert!(!output.status.success(), "{:?}", output);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(names), "{}", stderr);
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
    let packets = packets_xtce();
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
    // Checked before joining the device: if expectb failed before it
    // connected, the device is still waiting in accept, and joining it
    // would wait forever
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{}", stderr);
    device.join().unwrap();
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

/// Run a script with status.xtce, or another document, on input read from
/// a file, and say how it ended.
///
/// # Arguments
///
/// * `test`   - The test's name, which names its directory, so that tests
///              run at once don't share one
/// * `xtce`   - The XTCE document
/// * `script` - The script
/// * `input`  - What the file holds
///
/// # Returns
///
/// Whether it succeeded, and what it wrote on standard error.
fn run_on(
    test: &str,
    xtce: &str,
    script: &str,
    input: &[u8],
) -> (bool, String) {
    let dir = TestDir::new(test);
    let path = dir.file("in");
    std::fs::write(&path, input).unwrap();
    let out = dir.file("out");
    let args = ["-x", xtce, "-c", script, "file", &path, &out];
    let output = run(&args, b"");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (output.status.success(), stderr)
}

/// The script the tests of invalid packets run: it expects one status
/// packet, failing if none comes.
const EXPECT_STATUS: &str =
    "config log_user = false; expect within 1 ${/ST/Status};";

#[test]
fn invalid_data_stops_the_script() {
    let status = file("status.xtce");
    // A good packet: Mode SAFE, Level 50
    let (ok, stderr) =
        run_on("xtce-invalid-data", &status, EXPECT_STATUS, &[1, 0, 50]);
    assert!(ok, "{}", stderr);
    // A packet cut short, before its Level is whole
    let (ok, stderr) =
        run_on("xtce-invalid-data", &status, EXPECT_STATUS, &[1, 0]);
    assert!(!ok, "{}", stderr);
    // A packet whose CRC is wrong
    let (ok, stderr) = run_on(
        "xtce-invalid-data",
        &packets_xtce(),
        "config log_user = false; expect within 1 ${/S/Checked};",
        &[0x00, 0x03, 0x00, 0x04, 0x12, 0x34, 0x00, 0x00],
    );
    assert!(!ok, "{}", stderr);
    // A typed variable given a value outside its type, worked out as the
    // script runs, and the error names the type
    let (ok, stderr) = run_on(
        "xtce-invalid-data",
        &status,
        "$l: /ST/LevelType = 50; $x = 200; $l = $x as u16be;",
        b"",
    );
    assert!(!ok, "{}", stderr);
    assert!(
        stderr.contains("$l isn't a value of /ST/LevelType"),
        "{}",
        stderr
    );
    // A wrong type after as: bytes of another size than the type's, and
    // a value that isn't one of an enumeration, as a constant and as one
    // worked out as the script runs
    for (script, message) in [
        ("$x = \"abc\" as /ST/LevelType;", "can't be read as a u16be"),
        (
            "$b = \"abc\"; $x = $b as /ST/LevelType;",
            "can't be read as a u16be",
        ),
        ("$m = 3 as /ST/ModeType;", "isn't one of /ST/ModeType"),
        ("$v = 3; $m = $v as /ST/ModeType;", "isn't one of it"),
        (
            "$l: /ST/LevelType = 50; $l = 200;",
            "isn't one of /ST/LevelType",
        ),
    ] {
        let (ok, stderr) = run_on("xtce-invalid-data", &status, script, b"");
        assert!(!ok, "{}: {}", script, stderr);
        assert!(stderr.contains(message), "{}: {}", script, stderr);
    }
}

#[test]
fn invalid_values_in_a_packet_stop_the_script() {
    // tcsxtce-parse's decoding refuses both, so the packet isn't the
    // container
    let status = file("status.xtce");
    // Mode 3, which no label has
    let (ok, stderr) =
        run_on("xtce-invalid-values", &status, EXPECT_STATUS, &[3, 0, 50]);
    assert!(!ok, "{}", stderr);
    // Level 200, outside its valid range of 0 to 100
    let (ok, stderr) =
        run_on("xtce-invalid-values", &status, EXPECT_STATUS, &[1, 0, 200]);
    assert!(!ok, "{}", stderr);
}

/// Give the path of the demonstration mission these tests use: the part
/// of tcs-xtce's that they name, kept here so that they don't change as
/// that mission grows.
///
/// # Returns
///
/// The path.
fn demo_xtce() -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/xtce/demo.xtce")
        .to_string_lossy()
        .into_owned()
}

#[test]
fn unsupported_container_is_an_error() {
    let demo = demo_xtce();
    // SetWide's Key is a 128-bit integer, wider than a pattern's values
    // can be, so it is refused, not a crash
    let (ok, stderr) = run_on(
        "xtce-unsupported",
        &demo,
        "$c: /Demo/SetWide = expect within 1;",
        b"",
    );
    assert!(!ok, "{}", stderr);
    assert!(
        stderr.contains("128-bit integer field isn't supported"),
        "{}",
        stderr
    );
}

#[test]
fn meta_command_both_ways() {
    // A MetaCommand is the type of the bytes of a command: one built from
    // its arguments is sent with those its base command fixes, APID 300
    // and Opcode 1. PacketLength is an ordinary argument, which standard
    // XTCE can't mark as the packet's length, so the script sets it
    let demo = demo_xtce();
    let dir = TestDir::new("xtce-meta-command");
    let path = dir.file("in");
    std::fs::write(&path, b"").unwrap();
    let out = dir.file("out");
    let script = "$c: /Demo/SetMode = { SeqCount = 5; PacketLength = 1; \
                  Mode = 2; }; send $c;";
    let output = run(&["-x", &demo, "-c", script, "file", &path, &out], b"");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sent = std::fs::read(&out).unwrap();
    assert_eq!(sent, [0x11, 0x2c, 0xc0, 0x05, 0x00, 0x01, 0x01, 0x02]);
    // The same bytes received are expected as one, and its arguments read
    let (ok, stderr) = run_on(
        "xtce-meta-command",
        &demo,
        "config log_user = false; \
         $c: /Demo/SetMode = expect within 1; \
         if $c.Mode != 2 { exit 1; } \
         if $c.SeqCount != 5 { exit 1; }",
        &sent,
    );
    assert!(ok, "{}", stderr);
    // One whose Mode isn't one of ModeArgType's isn't a SetMode
    let mut bad = sent.clone();
    bad[7] = 7;
    let (ok, stderr) = run_on(
        "xtce-meta-command",
        &demo,
        "config log_user = false; \
         $c: /Demo/SetMode = expect within 1; println $c.Mode;",
        &bad,
    );
    assert!(!ok, "{}", stderr);
    // Nor is one of another command, Opcode 2
    let mut other = sent.clone();
    other[6] = 2;
    let (ok, stderr) = run_on(
        "xtce-meta-command",
        &demo,
        "config log_user = false; \
         $c: /Demo/SetMode = expect within 1; println $c.Mode;",
        &other,
    );
    assert!(!ok, "{}", stderr);
}

#[test]
fn arguments_as_sent() {
    // Reboot's Delay is in tenths of a second, given as it is sent: 300
    // for 30 seconds
    let demo = demo_xtce();
    let dir = TestDir::new("xtce-as-sent");
    let path = dir.file("in");
    std::fs::write(&path, b"").unwrap();
    let want = b"\x11\x2c\xc0\x06\x00\x0a\x02\x01\x2c\x01\x00\x05maint";
    let out = dir.file("out");
    let script = "$c: /Demo/Reboot = { SeqCount = 6; PacketLength = 10; \
                  Delay = 300; Force = true; Reason = \"maint\"; }; \
                  send $c;";
    let output = run(&["-x", &demo, "-c", script, "file", &path, &out], b"");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read(&out).unwrap(), want);
    // Received, it is read as sent
    let (ok, stderr) = run_on(
        "xtce-as-sent",
        &demo,
        "config log_user = false; \
         $c: /Demo/Reboot = expect within 1; \
         if $c.Delay != 300 { exit 1; }",
        want,
    );
    assert!(ok, "{}", stderr);
}

#[test]
fn active_parts_are_refused() {
    // A document with a calibrator is refused before the script runs,
    // saying where the calibrator is and that expectb doesn't support it
    let dir = TestDir::new("xtce-active");
    let xtce = dir.file("active.xtce");
    std::fs::write(
        &xtce,
        "<SpaceSystem xmlns=\"http://www.omg.org/spec/XTCE/20250214\" \
         name=\"SC\">\n<TelemetryMetaData><ParameterTypeSet>\n\
         <FloatParameterType name=\"T\"><IntegerDataEncoding>\
         <DefaultCalibrator><PolynomialCalibrator>\
         <Term coefficient=\"2\" exponent=\"1\"/></PolynomialCalibrator>\
         </DefaultCalibrator></IntegerDataEncoding></FloatParameterType>\
         </ParameterTypeSet></TelemetryMetaData>\n</SpaceSystem>\n",
    )
    .unwrap();
    let output = run(&["-x", &xtce, "-c", "exit success;", "pipe", "cat"], b"");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{}", stderr);
    // The document is called by the name it was given with
    let refusal = format!(
        "XTCE: {}: 3:51: <DefaultCalibrator> holds calibrators, which \
         expectb doesn't support",
        xtce
    );
    assert!(stderr.contains(&refusal), "{}", stderr);
}

#[test]
fn xtce_errors_give_their_place() {
    // tcs-xtce's own errors name the document as it was given, the second
    // of two here, and say where in it the error is
    let dir = TestDir::new("xtce-place");
    let plain = dir.file("plain.xtce");
    std::fs::write(
        &plain,
        "<SpaceSystem xmlns=\"http://www.omg.org/spec/XTCE/20250214\" \
         name=\"A\"/>\n",
    )
    .unwrap();
    let unknown = dir.file("unknown.xtce");
    std::fs::write(
        &unknown,
        "<SpaceSystem xmlns=\"http://www.omg.org/spec/XTCE/20250214\" \
         name=\"B\">\n<TelemetryMetaData><ParameterSet>\n  \
         <Parameter name=\"P\" parameterTypeRef=\"Nope\"/>\
         </ParameterSet></TelemetryMetaData>\n</SpaceSystem>\n",
    )
    .unwrap();
    let output = run(
        &[
            "-x",
            &plain,
            "-x",
            &unknown,
            "-c",
            "exit success;",
            "pipe",
            "cat",
        ],
        b"",
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{}", stderr);
    let place = format!("{}: 3:3: unresolved parameter type", unknown);
    assert!(stderr.contains(&place), "{}", stderr);
}

#[test]
fn arguments_whose_count_varies() {
    // Plan's Points repeat as many times as its Leg.Count says, and Fill's
    // Slots run from index 2 to its Last: each is given only the elements
    // sent, which a whole array is read as, numbered from 0, and the rest
    // are none. Fill's Last is worked out from how many Slots it is given
    let demo = demo_xtce();
    let dir = TestDir::new("xtce-varying-count");
    let path = dir.file("in");
    std::fs::write(&path, b"").unwrap();
    for (script, want) in [
        (
            "$c: /Demo/Plan = { SeqCount = 6; PacketLength = 6; \
             Leg = { Mode = 1; Count = 2; }; Points = [10, 20]; }; send $c;",
            &b"\x11\x2e\xc0\x06\x00\x06\x08\x01\x02\x00\x0a\x00\x14"[..],
        ),
        (
            "$c: /Demo/Fill = { SeqCount = 6; PacketLength = 3; \
             Slots = [170, 187]; }; \
             send $c;",
            &b"\x11\x2e\xc0\x06\x00\x03\x0a\x03\xaa\xbb"[..],
        ),
        // A shorter array given later leaves none of the longer one's
        // elements behind
        (
            "$c: /Demo/Fill = { SeqCount = 6; PacketLength = 4; \
             Slots = [1, 2, 3]; }; \
             if true { $d: /Demo/Fill = { SeqCount = 6; PacketLength = 1; \
             Slots = []; }; \
             send $d; }",
            &b"\x11\x2e\xc0\x06\x00\x01\x0a\x01"[..],
        ),
    ] {
        let out = dir.file("out");
        let output =
            run(&["-x", &demo, "-c", script, "file", &path, &out], b"");
        assert!(
            output.status.success(),
            "{}: {}",
            script,
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(std::fs::read(&out).unwrap(), want, "{}", script);
    }
    // Received, the arrays are what was sent, and the rest none
    let (ok, stderr) = run_on(
        "xtce-varying-count",
        &demo,
        "config log_user = false; \
         $c: /Demo/Fill = expect within 1; \
         if $c.Last != 3 { exit 1; } \
         if $c.Slots[0] != 170 { exit 1; } \
         if $c.Slots[1] != 187 { exit 1; } \
         if $c.Slots[2] != none { exit 1; } \
         $a = $c.Slots; if $a[1] != 187 { exit 1; } println $a;",
        b"\x11\x2e\xc0\x06\x00\x03\x0a\x03\xaa\xbb",
    );
    assert!(ok, "{}", stderr);
    // Expected, each is matched by its prefix, whatever its count
    for (command, bytes) in [
        ("Fill", &b"\x11\x2e\xc0\x06\x00\x01\x0a\x01"[..]),
        (
            "Plan",
            &b"\x11\x2e\xc0\x06\x00\x06\x08\x01\x02\x00\x0a\x00\x14"[..],
        ),
        ("Plan", &b"\x11\x2e\xc0\x06\x00\x04\x08\x01\x01\x00\x0a"[..]),
    ] {
        let (ok, stderr) = run_on(
            "xtce-varying-count",
            &demo,
            &format!(
                "config log_user = false; \
                 $c: /Demo/{} = expect within 1; println $c;",
                command
            ),
            bytes,
        );
        assert!(ok, "{}: {}", command, stderr);
    }
}

#[test]
fn arrays_of_aggregates_print_as_lists() {
    // An array of aggregates prints as a list of its elements
    let typed = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../libexpectb/xtce/typed.xtce")
        .to_string_lossy()
        .into_owned();
    let output = run(
        &[
            "-x",
            &typed,
            "-c",
            "${/SC/Atts[0]} = { x = 1; y = 2; }; \
             ${/SC/Atts[1]} = { x = 3; y = 4; }; println ${/SC/Atts};",
            "file",
            "/dev/null",
            "/dev/null",
        ],
        b"",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "[{ x: 1, y: 2 }, { x: 3, y: 4 }]\n"
    );
}

#[test]
fn repeated_containers() {
    // Pairs holds as many copies of the container Pair as its PairCount
    // says, and SetManyLimits of LimitsContainer: each copy is given by
    // its place, whole or by member, and the count is worked out
    let demo = demo_xtce();
    let dir = TestDir::new("xtce-repeated-containers");
    let path = dir.file("in");
    std::fs::write(&path, b"").unwrap();
    let pairs = b"\x11\x2e\xc0\x05\x00\x07\x10\x02\x01\x02\x03\x04\x05\x06";
    for (script, want) in [
        (
            "$c: /Demo/Pairs = { SeqCount = 5; PacketLength = 7; \
             Pair[0] = { PairA = 1; PairB = 515; }; \
             Pair[1].PairA = 4; Pair[1].PairB = 1286; }; send $c;",
            &pairs[..],
        ),
        (
            "$c: /Demo/SetManyLimits = { SeqCount = 3; PacketLength = 11; \
             LimitsContainer[0] = { LimitKind = 7; Lo = -1; Hi = 1; }; \
             LimitsContainer[1] = { LimitKind = 7; Lo = 100; Hi = 200; }; \
             }; send $c;",
            &b"\x11\x2e\xc0\x03\x00\x0b\x13\x02\x07\xff\xff\x00\x01\x07\x00\
               \x64\x00\xc8"[..],
        ),
    ] {
        let out = dir.file("out");
        let output =
            run(&["-x", &demo, "-c", script, "file", &path, &out], b"");
        assert!(
            output.status.success(),
            "{}: {}",
            script,
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(std::fs::read(&out).unwrap(), want, "{}", script);
    }
    // A copy given only some of its members isn't sent
    let (ok, stderr) = run_on(
        "xtce-repeated-containers",
        &demo,
        "$c: /Demo/Pairs = { SeqCount = 5; PacketLength = 7; \
         Pair[0] = { PairA = 1; }; }; \
         send $c;",
        b"",
    );
    assert!(!ok, "{}", stderr);
    assert!(stderr.contains("Pair[0].PairB has no value"), "{}", stderr);
    // Received, and expected whatever its count, its copies are read
    let (ok, stderr) = run_on(
        "xtce-repeated-containers",
        &demo,
        "config log_user = false; \
         $c: /Demo/Pairs = expect within 1; \
         if $c.PairCount != 2 { exit 1; } \
         if $c.Pair[1].PairB != 1286 { exit 1; } \
         if $c.Pair[2].PairA != none { exit 1; } \
         println $c.Pair;",
        pairs,
    );
    assert!(ok, "{}", stderr);
    // Expected, each copy of SetManyLimits must have the LimitKind that
    // Limits' argument assignment gives, 7, and one that hasn't isn't
    // matched
    let limits = |kind: u8| {
        let mut b = b"\x11\x2e\xc0\x03\x00\x0b\x13\x02\x07\xff\xff\x00\x01\
                      \x07\x00\x64\x00\xc8"
            .to_vec();
        b[13] = kind;
        b
    };
    let script = "config log_user = false; \
                  $c: /Demo/SetManyLimits = expect within 1; \
                  if $c == nomatch { exit 1; } \
                  if $c.LimitsContainer[1].Hi != 200 { exit 1; }";
    let (ok, stderr) =
        run_on("xtce-repeated-containers", &demo, script, &limits(7));
    assert!(ok, "{}", stderr);
    let (ok, stderr) =
        run_on("xtce-repeated-containers", &demo, script, &limits(8));
    assert!(!ok, "{}", stderr);
}

#[test]
fn conditional_entries_as_patterns() {
    // A command with an entry included only under a condition, Arm's
    // Level when Force is yes and SetLimits' second copy when Both is
    // true, varies in size, so it is matched by its prefix and measured,
    // even if packing it with trial values never includes the entry
    let demo = demo_xtce();
    for (command, bytes) in [
        (
            "Arm",
            &b"\x11\x2e\xc0\x05\x00\x15\x0d\x01\x07\xa5\xa5\xa5\xa5\xa5\xa5\
               \xa5\xa5\xa5\x0a\x5a\x5a\x5a\x5a\x5a\x5a\x5a\x5a\x50"[..],
        ),
        (
            "SetLimits",
            &b"\x11\x2e\xc0\x02\x00\x0b\x12\x01\x07\xff\xff\x00\x01\x07\xff\
               \xfe\x00\x02"[..],
        ),
    ] {
        let (ok, stderr) = run_on(
            "xtce-conditional-entries",
            &demo,
            &format!(
                "config log_user = false; \
                 $c: /Demo/{} = expect within 1; \
                 if $c == nomatch {{ exit 1; }} println $c;",
                command
            ),
            bytes,
        );
        assert!(ok, "{}: {}", command, stderr);
    }
}

#[test]
fn open_points_are_refused_by_default() {
    // Without a reading, a point XTCE leaves open that a document relies
    // on is refused, saying which reading --resolve-open can give
    let demo = demo_xtce();
    let output =
        run_as_given(&["-x", &demo, "-c", "exit success;", "pipe", "cat"], b"");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{}", stderr);
    assert!(
        stderr.contains("--resolve-open fixed-value-check:reject"),
        "{}",
        stderr
    );
    // Given readings, it is read so: --resolve-open may be given more
    // than once, a later reading of a point winning, and tcs-xtce 0's
    // reading of every point can be asked for at once
    for readings in [
        &["--resolve-open", TEST_READINGS][..],
        &[
            "--resolve-open",
            TEST_READINGS,
            "--resolve-open",
            "fixed-value-check:check",
        ],
        &["--resolve-open", "all:tcsxtce-0"],
    ] {
        let args = [
            readings,
            &["-x", &demo, "-c", "exit success;", "pipe", "cat"],
        ]
        .concat();
        let output = run_as_given(&args, b"");
        assert!(
            output.status.success(),
            "{:?}: {}",
            readings,
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn bad_readings_are_usage_errors() {
    // A reading tcs-xtce doesn't know, or one given with no document, is
    // a mistake in the command line
    let demo = demo_xtce();
    for (args, message) in [
        (
            vec!["--resolve-open", "no-such-issue:reject", "-x", &demo],
            "Invalid --resolve-open: ",
        ),
        (
            vec!["--match-implementation", "nonsense", "-x", &demo],
            "Invalid --match-implementation: ",
        ),
        (
            vec!["--resolve-open", "boolean-value:string", "-x", &demo],
            "Invalid --resolve-open: boolean-value:string makes",
        ),
        (
            vec!["--resolve-open", "fixed-value-check:check"],
            "--resolve-open was given with no XTCE document",
        ),
        (
            vec!["--match-implementation", "partial-byte-order:spp"],
            "--match-implementation was given with no XTCE document",
        ),
    ] {
        let args =
            [&args[..], &["-c", "exit success;", "pipe", "cat"]].concat();
        let output = run_as_given(&args, b"");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{:?}: {}", args, stderr);
        assert!(stderr.contains(message), "{:?}: {}", args, stderr);
    }
}

#[test]
fn utf16_documents_are_read() {
    // A document in UTF-16, with a byte order mark either way, reads as
    // its UTF-8 text does
    let types = std::fs::read_to_string(file("types.xtce")).unwrap();
    let types = types.replacen("encoding=\"UTF-8\"", "encoding=\"UTF-16\"", 1);
    let dir = TestDir::new("xtce-utf16");
    let params = file("params.xtce");
    let script = file("count.expectb");
    for big_endian in [false, true] {
        let mut bytes: Vec<u8> = match big_endian {
            true => vec![0xfe, 0xff],
            false => vec![0xff, 0xfe],
        };
        for unit in types.encode_utf16() {
            bytes.extend(match big_endian {
                true => unit.to_be_bytes(),
                false => unit.to_le_bytes(),
            });
        }
        let utf16 = dir.file("types-utf16.xtce");
        std::fs::write(&utf16, &bytes).unwrap();
        let out = dir.file("out");
        let args = [
            "-x",
            &utf16,
            "-x",
            &params,
            "-f",
            &script,
            "file",
            "/dev/null",
            &out,
        ];
        let output = run(&args, b"");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(std::fs::read(&out).unwrap(), COUNT);
    }
}
