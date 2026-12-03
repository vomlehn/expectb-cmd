# expectb-cmd
The `expectb` command: it runs scripts that hold a conversation over an
I/O object, such as a network socket, a serial line, a pipe to a
program, a FIFO or a file, as expect(1) does with a program on a
terminal. A script sends bytes, expects a reply that matches a pattern,
and acts on what came back, so that it can play the other end of a
protocol and exit with a failure status as soon as the software under
test says something unexpected. It is built on
[libexpectb](https://github.com/vomlehn/libexpectb), which does the
parsing, matching and I/O; this crate is the command line around it.

> **Warning:** expectb-cmd is an alpha release. It is not fully tested, it is
> not feature complete, and it is subject to rapid change. Comments and
> contributions are encouraged, even at this stage: open an issue at
> https://github.com/vomlehn/expectb-cmd/issues.

    expectb [options] [-f] script io-type[:attributes] [io-args ...]
    expectb -c 'send "hello"; expect "hello"; println "";' pipe cat

## What is here

| Path | What it is |
|---|---|
| `src/main.rs` | the `expectb` command: its options, opening the I/O object, reading XTCE documents with `-x`, and reporting warnings, errors and the exit status |
| `examples/run-on-pty.rs` | `run-on-pty`, for the tests and examples, not installed: it starts a program on a pseudo-terminal and runs a command, such as expectb, with the terminal's other side as file descriptor 3 |
| `docs/expectb.1` | the manual page: the options, the I/O types and the script language |
| `tests/` | tests that run the command from outside, some at a pseudo-terminal |

It is normally built as part of
[expectb](https://github.com/vomlehn/expectb), which holds it and
libexpectb as submodules, with the design documents, examples and
packaging: `cargo build -p expectb` there builds `target/debug/expectb`.

## License

Licensed under either of the Apache License, Version 2.0
([LICENSE-APACHE][apache] or
<http://www.apache.org/licenses/LICENSE-2.0>) or the MIT license
([LICENSE-MIT][mit] or <http://opensource.org/licenses/MIT>), at your
option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.

[apache]: https://github.com/vomlehn/expectb-cmd/blob/main/LICENSE-APACHE
[mit]: https://github.com/vomlehn/expectb-cmd/blob/main/LICENSE-MIT

## Deliverables

- **crates.io:**
  - `expectb`, the `expectb` command (not yet published: the crate is
    `publish = false`). Needs:
    - a Rust toolchain: [rustup](https://rustup.rs) or the system; not
      supplied.
    - `libexpectb`, the same version: the submodule beside this one in an
      [expectb](https://github.com/vomlehn/expectb) checkout; Cargo builds
      it.
    - for libexpectb, a tcs-xtce checkout beside expectb's,
      `../tcs-xtce`; not supplied.
    - `clap`, `dns-lookup`, `libc`, `nix` and `thiserror`: crates.io; Cargo
      fetches them.

## See also

- [libexpectb](https://crates.io/crates/libexpectb): the library this
  command is built on, which parses and runs the scripts.
- [tcs-xtce](https://crates.io/crates/tcs-xtce): the XTCE compiler, whose
  run-time codec libexpectb reads the documents `-x` names with.
- [expectb on PyPI](https://pypi.org/project/expectb/): the same scripts
  run from Python.
- [TCSpecial](https://vomlehn.github.io/tcspecial/): flight software that
  relays commands and telemetry between an operations center and a
  vehicle's devices; expectb is one of the TCS projects around it.
