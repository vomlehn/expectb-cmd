//! Tests that -v's trace of each command allocates nothing, so that a run
//! traced with -v keeps the default --mem-alloc=parsing-only: asking to
//! see the commands isn't asking for memory to be allocated.

mod common;

use common::expectb;
use std::process::Command;

#[test]
fn test_verbose_keeps_parsing_only() {
    // Commands inside a block are traced while the block runs, so their
    // trace is counted against it: text, numbers, bytes and settings
    for script in [
        "if true { println \"x\"; }",
        "if true { eprintln \"a\\nb\"; }",
        "loop { println \"x\" 5 0x[01]; break; }",
        "if true { $h = env \"HOME\"; }",
        "if true { config log_file = none; }",
    ] {
        let out = Command::new(expectb())
            .args(["-v", "-c", script, "pipe", "cat"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{}: {}", script, stderr);
        assert!(!stderr.contains("allocated"), "{}: {}", script, stderr);
    }
}
