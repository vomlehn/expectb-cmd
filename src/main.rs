/*
 * Parse and execute Expectb command file
 */

use clap::{App, Arg, ArgMatches};
use libc::{EXIT_FAILURE, EXIT_SUCCESS};
use std::fs::read_to_string;
use std::io::{self, Read};
use std::time::Duration;
use std::{env, process};
use thiserror::Error;

use libexpectb::cmd::Cmds;
use libexpectb::debug::set_debug;
use libexpectb::io::Io;
use libexpectb::socket::Socket;
use libexpectb::{Expectb, ExpectbExecutorError};
use nix::sys::time::TimeSpec;

#[macro_use]
extern crate lalrpop_util;

use crate::budget::Budget;
use crate::lexer::Lexer;
use std::cell::RefCell;

lalrpop_mod!(pub parser); // Synthesized by LALRPOP

mod budget;
mod lexer;
mod parser_error;
mod parsing_error;

// L = location, T = Tok<'_>, E = Error
#[derive(Debug, Error)]
pub enum ExpectbAppError {
    // FIXME: remove this
    #[error("dummy error, remove this")]
    DummyError,

    #[error("Unable to read command file {0}: {1}")]
    CantReadCommandFile(String, io::Error),

    #[error("No command file given")]
    MissingCmdfile,

    #[error("No I/O type given")]
    MissingIoType,

    // FIXME: this probably shouldn't have Lexer things like Tok, LexicalError, etc
    // LALRPOP detected a parsing error
    #[error("Parse error: {0}")]
    ParseError(String),

    // Parser detected an error not detected by LALRPOP
    #[error("ParserError: {0}")]
    ParserError(#[from] parser_error::ParserError),

    #[error("Execution failed: {0}")]
    ExecutionFailed(ExpectbExecutorError),

    #[error(
        "Invalid --max-retries value \"{0}\", must be an integer or \"none\""
    )]
    InvalidMaxRetries(String),

    #[error("Invalid --timeout value \"{0}\", must be a positive number of seconds or \"none\"")]
    InvalidTimeout(String),

    #[error("Invalid --max-buffer value \"{0}\", must be a positive integer")]
    InvalidMaxBuffer(String),

    #[error(
        "Invalid --max-match-memory value \"{0}\", must be a number of \
         bytes, which may end in K or M"
    )]
    InvalidMaxMatchMemory(String),

    // The script's matching commands need more memory than allowed
    #[error("{0}")]
    MatchMemory(String),

    #[error("Unknown I/O type \"{0}\"")]
    UnknownIoType(String),

    #[error("Unable to create {0} I/O object: {1}")]
    IoCreateFailed(String, ExpectbExecutorError),
}

// Defaults for command line options
const DEFAULT_MAX_RETRIES: u32 = 3;
const DEFAULT_TIMEOUT: f64 = 1.0;
const DEFAULT_MAX_MATCH_MEMORY: u64 = 64 * 1024;

fn main() {
    let args: Vec<String> = env::args().collect();
    let args_as_str: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    let status = match expectb_app_from_args(args_as_str) {
        Err(e) => {
            eprintln!("Final status is an error: {}", e);
            EXIT_FAILURE
        }
        Ok(_) => EXIT_SUCCESS,
    };
    process::exit(status);
}

/// Parse the command line, read the script and run it.
///
/// # Arguments
///
/// * `args` - The command line, starting with the program name
///
/// # Errors
///
/// Returns an error if the script can't be read, compiled or executed, or
/// the command line is invalid.
fn expectb_app_from_args<'a>(
    args: Vec<&'a str>,
) -> Result<(), ExpectbAppError> {
    let app = parse_cmdline(&args);
    let invocation = Invocation::from_matches(&app)?;
    let input = read_script(&invocation)?;

    parse_and_execute(&app, &invocation, &input)
}

/// What the command line asks for: where the script comes from, and the
/// I/O object to run it on. As with expect(1), the script is the -c
/// commands, in the order given, followed by the contents of the command
/// file, if there is one.
#[derive(Debug, PartialEq)]
struct Invocation<'a> {
    /// Script text given with -c, in command line order
    commands: Vec<&'a str>,
    /// The command file, given by -f, --from-file or the first positional
    /// argument. "-" means standard input
    cmdfile: Option<&'a str>,
    /// The I/O type and its attributes
    io: &'a str,
    /// The I/O object-specific arguments
    io_args: Vec<&'a str>,
}

impl<'a> Invocation<'a> {
    /// Sort the parsed command line into script sources and I/O object.
    /// The first positional argument is the command file only when
    /// neither -c nor -f gives a script; otherwise it is the I/O type.
    ///
    /// # Arguments
    ///
    /// * `app` - The parsed command line
    ///
    /// # Returns
    ///
    /// The script sources and I/O object the command line asks for.
    ///
    /// # Errors
    ///
    /// Returns `MissingCmdfile` if nothing gives a script, or
    /// `MissingIoType` if no positional argument is left for the I/O type.
    fn from_matches(
        app: &'a ArgMatches,
    ) -> Result<Invocation<'a>, ExpectbAppError> {
        let commands: Vec<&str> = match app.values_of("COMMANDS") {
            None => Vec::new(),
            Some(values) => values.collect(),
        };
        let mut args = match app.values_of("ARGS") {
            None => Vec::new(),
            Some(values) => values.collect::<Vec<&str>>(),
        }
        .into_iter();
        let cmdfile = match app.value_of("FROMFILE") {
            Some(cmdfile) => Some(cmdfile),
            None if commands.is_empty() => args.next(),
            None => None,
        };
        if cmdfile.is_none() && commands.is_empty() {
            return Err(ExpectbAppError::MissingCmdfile);
        }
        let io = args.next().ok_or(ExpectbAppError::MissingIoType)?;

        Ok(Invocation {
            commands,
            cmdfile,
            io,
            io_args: args.collect(),
        })
    }
}

/// Read the whole script before any of it is run: the -c commands, one
/// per line, then the command file. Unlike expect(1), a script on
/// standard input is read to its end, not one command at a time.
///
/// # Arguments
///
/// * `invocation` - Where the script comes from
///
/// # Returns
///
/// The text of the script.
///
/// # Errors
///
/// Returns `CantReadCommandFile` if the command file or standard input
/// can't be read.
fn read_script(invocation: &Invocation) -> Result<String, ExpectbAppError> {
    let mut script = String::new();
    for command in &invocation.commands {
        script.push_str(command);
        script.push('\n');
    }

    let result = match invocation.cmdfile {
        None => return Ok(script),
        Some("-") => io::stdin().read_to_string(&mut script).map(|_| ()),
        Some(cmdfile) => {
            read_to_string(cmdfile).map(|text| script.push_str(&text))
        }
    };

    result.map_err(|e| {
        let name = match invocation.cmdfile {
            Some("-") => "standard input",
            cmdfile => cmdfile.unwrap_or(""),
        };
        ExpectbAppError::CantReadCommandFile(name.to_string(), e)
    })?;
    Ok(script)
}

/// Check the options and compile the script before creating the I/O
/// object, so that errors are found, and --no-execute returns, without
/// touching the I/O object; then run the script.
///
/// # Arguments
///
/// * `app`        - The parsed command line
/// * `invocation` - The I/O object the command line asks for
/// * `input`      - The text of the script
///
/// # Errors
///
/// Returns an error if an option is invalid, the script doesn't compile,
/// the I/O object can't be created or the script fails.
fn parse_and_execute(
    app: &ArgMatches,
    invocation: &Invocation,
    input: &str,
) -> Result<(), ExpectbAppError> {
    let max_buffer = parse_max_buffer(app.value_of("MAXBUFFER"))?;
    let max_retries = parse_max_retries(app.value_of("MAXRETRIES"))?;
    let timeout = parse_timeout(app.value_of("TIMEOUT"))?;
    let max_match_memory =
        parse_max_match_memory(app.value_of("MAXMATCHMEMORY"))?;
    let verbose = if app.is_present("VERBOSE") { 1 } else { 0 };
    let (cmds, budget) = compile_with_limit(&input, max_match_memory)?;

    for warning in budget.warnings() {
        eprintln!("expectb: warning: {}", warning);
    }
    if verbose > 0 {
        eprintln!("expectb: {}", budget.usage_message());
    }

    if app.is_present("NOEXECUTE") {
        return Ok(());
    }

    let args = invocation.io_args.clone();
    libexpectb::debug!("I/O arguments are {:?}", args);

    let io = make_io(invocation.io, args)?;

    run(Expectb::new(
        max_buffer,
        max_retries,
        timeout,
        verbose,
        io,
        cmds,
    ))
}

fn parse_cmdline(args: &[&str]) -> ArgMatches {
    let app = App::new("expectb")
        .version("0.1.0")
        .author("David M. VomLehn")
        .about("I/O test tool")
        .override_usage("expectb [OPTIONS] [-c <commands>]... \
            [-f <cmdfile> | <cmdfile>] <io-type> [io-args]...")
        .arg(Arg::with_name("DEBUG")
             .help("Print debugging information on stderr")
             .takes_value(false)
             .short('d')
             .long("debug"))
        .arg(Arg::with_name("NOEXECUTE")
             .help("Parse command file for errors but don't execute it")
             .value_name("no-execute")
             .takes_value(false)
             .short('n')
             .long("no-execute"))
        .arg(Arg::with_name("MAXBUFFER")
             .help("Size of a read, and of the input buffer (integer, \
                 default 4096, or 65536 for a datagram socket)")
             .value_name("max-buffer")
             .takes_value(true)
             .short('m')
             .long("max-buffer"))
        .arg(Arg::with_name("MAXMATCHMEMORY")
             .help("Most memory expect and match commands may use \
                 (bytes, may end in K or M, default 64K)")
             .value_name("max-match-memory")
             .takes_value(true)
             .long("max-match-memory"))
        .arg(Arg::with_name("MAXRETRIES")
             .help("Maximum number of retries (integer or \"none\", default 3)")
             .value_name("max-retries")
            .takes_value(true)
            .short('r')
            .long("max-retries"))
        .arg(Arg::with_name("TIMEOUT")
             .help("Read timeout (float or \"none\", default 1.0")
             .value_name("timeout")
            .takes_value(true)
            .short('t')
            .long("timeout"))
        .arg(Arg::with_name("VERBOSE")
             .help("Print each command on stderr as it is executed")
             .takes_value(false)
             .short('v')
             .long("verbose"))
        .arg(Arg::with_name("COMMANDS")
             .help("Run these commands before any command file (repeatable)")
             .value_name("commands")
             .takes_value(true)
             .multiple_occurrences(true)
             .allow_hyphen_values(true)
             .short('c'))
        .arg(Arg::with_name("FROMFILE")
             .help("Read commands from this file, \"-\" for standard input")
             .value_name("cmdfile")
             .takes_value(true)
             .allow_hyphen_values(true)
             .short('f')
             .long("from-file"))
        .arg(Arg::with_name("ARGS")
             .help("Command file, unless -c or -f is given, then the \
                 I/O type and its arguments")
             .value_name("args")
             .multiple(true))
        .get_matches_from(args);
    set_debug(app.is_present("DEBUG"));
    libexpectb::debug!("Command line {:?}", args);
    app
}

/// Parse the --max-buffer value, the size of a read.
///
/// # Arguments
///
/// * `value` - The option's value, if given
///
/// # Returns
///
/// The size, a positive integer, or None for the I/O object's default.
///
/// # Errors
///
/// Returns `InvalidMaxBuffer` if the value isn't a positive integer.
fn parse_max_buffer(
    value: Option<&str>,
) -> Result<Option<usize>, ExpectbAppError> {
    match value {
        None => Ok(None),
        Some(value) => match value.parse::<usize>() {
            Ok(max_buffer) if max_buffer > 0 => Ok(Some(max_buffer)),
            _ => Err(ExpectbAppError::InvalidMaxBuffer(value.to_string())),
        },
    }
}

/// Parse the --max-match-memory value: a number of bytes, which may end
/// in K (times 1024) or M (times 1024 * 1024).
///
/// # Arguments
///
/// * `value` - The option's value, if given
///
/// # Returns
///
/// The number of bytes; the default is 64K.
///
/// # Errors
///
/// Returns `InvalidMaxMatchMemory` if the value isn't a number of bytes.
fn parse_max_match_memory(value: Option<&str>) -> Result<u64, ExpectbAppError> {
    let value = match value {
        None => return Ok(DEFAULT_MAX_MATCH_MEMORY),
        Some(value) => value,
    };
    let (digits, scale) = match value.strip_suffix(['K', 'k']) {
        Some(digits) => (digits, 1024),
        None => match value.strip_suffix(['M', 'm']) {
            Some(digits) => (digits, 1024 * 1024),
            None => (value, 1),
        },
    };
    digits
        .parse::<u64>()
        .ok()
        .and_then(|bytes| bytes.checked_mul(scale))
        .ok_or_else(|| {
            ExpectbAppError::InvalidMaxMatchMemory(value.to_string())
        })
}

// Parse the --max-retries value: an integer or "none" for no limit. The
// default is 3.
fn parse_max_retries(
    value: Option<&str>,
) -> Result<Option<u32>, ExpectbAppError> {
    match value {
        None => Ok(Some(DEFAULT_MAX_RETRIES)),
        Some("none") => Ok(None),
        Some(value) => match value.parse::<u32>() {
            Ok(max_retries) => Ok(Some(max_retries)),
            Err(_) => {
                Err(ExpectbAppError::InvalidMaxRetries(value.to_string()))
            }
        },
    }
}

// Parse the --timeout value: a positive number of seconds or "none" to wait
// forever. The default is 1.0.
fn parse_timeout(
    value: Option<&str>,
) -> Result<Option<TimeSpec>, ExpectbAppError> {
    let seconds = match value {
        None => DEFAULT_TIMEOUT,
        Some("none") => return Ok(None),
        Some(value) => match value.parse::<f64>() {
            Ok(seconds) => seconds,
            Err(_) => {
                return Err(ExpectbAppError::InvalidTimeout(value.to_string()))
            }
        },
    };

    match Duration::try_from_secs_f64(seconds) {
        Ok(duration) if !duration.is_zero() => {
            Ok(Some(TimeSpec::from(duration)))
        }
        _ => Err(ExpectbAppError::InvalidTimeout(
            value.unwrap_or("").to_string(),
        )),
    }
}

/// Compile a script, with the default limit on the matcher's memory.
///
/// # Arguments
///
/// * `input` - The text of the script
///
/// # Returns
///
/// The commands.
///
/// # Errors
///
/// Returns an error if the script doesn't parse or needs too much memory.
pub fn compile(input: &str) -> Result<Cmds, ExpectbAppError> {
    compile_with_limit(input, DEFAULT_MAX_MATCH_MEMORY).map(|(cmds, _)| cmds)
}

/// Compile a script. The memory each expect and match needs is worked
/// out as it is parsed, and they are only compiled while the script fits
/// the limit.
///
/// # Arguments
///
/// * `input` - The text of the script
/// * `limit` - The most bytes the matcher may use
///
/// # Returns
///
/// The commands, and the budget, which holds the memory they need and any
/// warnings about their patterns.
///
/// # Errors
///
/// Returns a parse error, or `MatchMemory`, giving the memory the whole
/// script needs, if that is more than the limit.
pub fn compile_with_limit(
    input: &str,
    limit: u64,
) -> Result<(Cmds, Budget), ExpectbAppError> {
    let lexer = Lexer::new(&input);
    let budget = RefCell::new(Budget::new(limit));

    let parser = parser::ProgramParser::new();
    let cmds = match parser.parse(&budget, lexer) {
        Err(e) => return Err(ExpectbAppError::ParseError(e.to_string())),
        Ok(Err(e)) => return Err(ExpectbAppError::ParserError(e)),
        Ok(Ok(cmds)) => cmds,
    };

    let budget = budget.into_inner();
    if !budget.fits() {
        return Err(ExpectbAppError::MatchMemory(budget.over_message()));
    }
    Ok((cmds, budget))
}

// This parses off the I/O type and an associated specifiers
//
// * io_info    I/O type and attributes. If there are no
//              attributes, this contains no colons and the
//              attributes vector passed to the structs
//              implementing Io have zero elements. If
//              attributes are present, they follow a colon and
//              are separated from each other by a comma. No
//              commas means one attribute, one comma separates
//              two attributes, two commas separate three
//              attributes, etc.
//
//              Leading and trailing spaces are removed from
//              attributes, though embedded spaces are fine.
//              Naturally, commas are excluded from attributes
//              but all other characters are allowed.
fn make_io(
    io_info: &str,
    args: Vec<&str>,
) -> Result<Box<dyn Io>, ExpectbAppError> {
    let (io_type, io_attrs) = match io_info.find(':') {
        None => (io_info, Vec::<&str>::new()),
        Some(pos) => {
            let mut trimmed_attrs =
                io_info[pos + 1..].split(',').collect::<Vec<&str>>();
            for i in 0..trimmed_attrs.len() {
                let old_attr = trimmed_attrs[i].trim();
                trimmed_attrs[i] = &old_attr;
            }
            (&io_info[..pos], trimmed_attrs)
        }
    };
    libexpectb::debug!(
        "I/O type {} attributes {:?} arguments {:?}",
        io_type,
        io_attrs,
        args
    );

    let io_res = match io_type {
        "socket" => Socket::new(&io_attrs, &args),
        _ => return Err(ExpectbAppError::UnknownIoType(io_type.to_string())),
    };

    io_res.map_err(|e| ExpectbAppError::IoCreateFailed(io_type.to_string(), e))
}

fn run<'input>(mut expectb: Expectb) -> Result<(), ExpectbAppError> {
    match expectb.execute() {
        Err(e) => Err(ExpectbAppError::ExecutionFailed(e)),
        Ok(_) => Ok(()),
    }
}

#[derive(Error, Debug)]
pub enum Error {
    #[error("unknown error")]
    Unknown,
    #[error("Timeout must not be negative value")]
    NegativeTimeout(&'static str),
    #[error("Timeout must be less than 2^63-1")]
    TimeoutTooBig(&'static str),
    #[error("Network address family '{0}' is unknown")]
    UnknownAddressFamily(&'static str),
}

// Test code. Note that I'd normally want the test_parser_*() functions to
// be in the parser code, but I don't know how to do that.
#[cfg(test)]
mod tests {
    /*
        use clap::ArgMatches;
        use crate::lexer::{Lexer};
        use crate::parser::ProgramParser;
        use dns_lookup::{AddrInfoHints, getaddrinfo};
    //    use lalrpop_util::ErrorRecovery;
        use libexpectb::Expectb;
        use libexpectb::expect::{ExpectByte, ExpectExpr, ExpectLiteral};
        use libexpectb::send::{SendExpr};
        use libexpectb::cmd::{Break, Cmds, Exit, ExitStatus,
            Loop, Match, Print, Println, Send, Try};
        use std::io::Read;
        use nix::sys::socket::{AddressFamily, SockType};
        use std::net::{TcpListener, TcpStream, UdpSocket};
        use std::sync::{Arc, Mutex};
        use std::thread;
        use super::{make_expectb, parse_and_execute, parse_cmdline};

        #[test]
        fn test_parser_empty() {
            let input = "";
            let lexer = Lexer::new(input);
    //        let mut errors = Vec::<ErrorRecovery<usize, Tok<'_>, &'static str>>::new();
            let cmds = ProgramParser::new().parse(lexer).unwrap();
            assert!(cmds.is_ok());
            let cmds = cmds.unwrap();
            println!("cmds: {}", cmds);
            assert_eq!(cmds.len(), 0);
        }

        #[test]
        fn test_parser_comment() {
            let input = "# This file has only a comment\n";
            let lexer = Lexer::new(input);
    //        let mut errors = Vec::<ErrorRecovery<usize, Tok<'_>, &'static str>>::new();
            let cmds = ProgramParser::new().parse(lexer).unwrap();
            assert!(cmds.is_ok());
            let cmds = cmds.unwrap();
            println!("cmds: {}", cmds);
            assert_eq!(cmds.len(), 0);
        }

        #[test]
        fn test_parser_one_command() {
            let input = "println \"Well, hello there\";\n";
            let lexer = Lexer::new(input);
    //        let mut errors =
    //            Vec::<ErrorRecovery<usize, Tok<'_>, &'static str>>::new();
            let cmds = ProgramParser::new().parse(lexer).unwrap();
            assert!(cmds.is_ok());
            let cmds = cmds.unwrap();
            println!("cmds: {}", cmds);
            assert_eq!(cmds.len(), 1);
        }

        #[test]
        fn test_parser_multiple_command() {
            let input = "println \"One\";\n".to_owned() +
                "println \"Two \" \"Three\";\n";
            let lexer = Lexer::new(input.as_str());
    //        let mut errors = Vec::<ErrorRecovery<usize, Tok<'_>, &'static str>>::new();
            let cmds = ProgramParser::new().parse(lexer).unwrap();
            assert!(cmds.is_ok());
            let cmds = cmds.unwrap();
            println!("cmds: {}", cmds);
            assert_eq!(cmds.len(), 2);
        }

        #[test]
        fn test_execute_printing() {
            println!("Testing println and print");


            let mut cmds = Cmds::new();
            cmds.push(Box::new(Println::new("This is from println".to_string())));
            cmds.push(Box::new(Print::new("This ".to_string())));
            cmds.push(Box::new(Print::new("is from print\n".to_string())));

            let mut expectb = test_make_expectb_udp_ip(cmds, None);
            expectb.execute().unwrap();
        }

        #[test]
        #[ignore]                   // Not possible to test in test framework
        fn test_execute_exit_failure() {
            println!("Exit with failure status");

            let mut cmds = Cmds::new();
            cmds.push(Box::new(Exit::new(ExitStatus::Failure)));

            let mut expectb = test_make_expectb_udp_ip(cmds, None);
            expectb.execute().unwrap();
        }

        #[test]
        #[ignore]                   // Not possible to test in test framework
        fn test_execute_exit_success() {
            println!("Exit with success status");

            let mut cmds = Cmds::new();
            cmds.push(Box::new(Exit::new(ExitStatus::Success)));

            let mut expectb = test_make_expectb_udp_ip(cmds, None);
            expectb.execute().unwrap();
        }

        #[test]
        fn test_execute_loop_break() {
            println!("Execute a loop with a break");
            println!("Building commands");

            let mut loop_cmds = Cmds::new();
            loop_cmds.push(Box::new(Println::new("Before break".to_string())));
            loop_cmds.push(Box::new(Break::new()));
            loop_cmds.push(Box::new(Println::new("Should not see this".to_string())));

            let mut cmds = Cmds::new();
            cmds.push(Box::new(Println::new("Before loop".to_string())));
            cmds.push(Box::new(Loop::new(loop_cmds)));
            cmds.push(Box::new(Println::new("After loop".to_string())));

            println!("Executing commands");
            let mut expectb = test_make_expectb_udp_ip(cmds, None);
            expectb.execute().unwrap();
        }

        // Set up a series of commands with println and match statements
        fn test_match_setup()->Cmds {
            let mut cmds = Cmds::new();
            cmds.push(Box::new(Println::new("Before match".to_string())));

            // Create an expression to match against
            let mut expect_literal1 = ExpectLiteral::new();
            expect_literal1.push(ExpectByte::new(0x00u8, 0xffu8));
            let mut expect_expr1 = ExpectExpr::new();
            expect_expr1.append(&mut expect_literal1);

            // Now create a command for it.
            let mut cmds1 = Cmds::new();
            cmds1.push(Box::new(Println::new("Match case 1".to_string())));

            // Bundle them up in a Try
            let try1 = Try::new(expect_expr1, cmds1);
            let mut tries1 = Vec::<Try>::new();
            tries1.push(try1);

            // And create the match command
            let match_cmd1 = Match::new(tries1, None);
            cmds.push(Box::new(match_cmd1));

            // Now,do the same but also create a command for the otherwise clause
            let mut expect_literal2 = ExpectLiteral::new();
            expect_literal2.push(ExpectByte::new(0x0au8, 0x0fu8));
            let mut expect_expr2 = ExpectExpr::new();
            expect_expr2.append(&mut expect_literal2);
            let mut cmds2 = Cmds::new();
            cmds2.push(Box::new(Println::new("Match case 2".to_string())));
            let try2 = Try::new(expect_expr2, cmds2);
            let mut tries2 = Vec::<Try>::new();
            tries2.push(try2);

            let mut cmds3 = Cmds::new();
            cmds3.push(Box::new(Println::new("Otherwise".to_string())));

            let match_cmd2 = Match::new(tries2, Some(cmds3));
            cmds.push(Box::new(match_cmd2));

            cmds
        }

        #[test]
        fn test_match_first() {
            println!("Test match first");

            let cmds = test_match_setup();

            let mut expectb = test_make_expectb_udp_ip(cmds, None);
            expectb.execute().unwrap();
        }

        #[test]
        fn test_expect() {
        }

        #[test]
        fn test_send_udp_ip() {
            println!("Testing UDP/IP send");
            const BUF: [u8; 3] = [0x01u8, 0x02u8, 0x03u8];
            let host_ports = ["localhost:30000", "localhost:30001"];

            let mut cmds = Cmds::new();
            cmds.push(Box::new(Println::new("Sending a packet".to_string())));
            let send_expr = SendExpr::new();
            cmds.push(Box::new(Send::new(send_expr)));
            let mut expectb = test_make_expectb_udp_ip(cmds, Some(&host_ports));

            let sock = test_bind_udp_ip(host_ports[0]);
            let builder = thread::Builder::new();

            let th: Result<thread::JoinHandle<Result<usize, std::io::Error>>,
                std::io::Error> =
                builder.spawn(move || {
    println!("Receiving on socket {:?}", sock.local_addr().unwrap());
                let mut actual_buf = [0; BUF.len()];
                match sock.recv(&mut actual_buf) {
                    Err(e)=>Err(e),
                    Ok(size)=>{
                        assert_eq!(size, actual_buf.len());
                        assert_eq!(BUF, actual_buf);
                        Ok(size)
                    },
                }
            });
            assert!(th.is_ok());

            expectb.execute().unwrap();

            let res = th.unwrap().join();
            assert!(res.is_ok());

            let thread_res = res.unwrap();
            assert!(thread_res.is_ok());
            assert_eq!(thread_res.unwrap(), BUF.len());
        }

        #[test]
        fn test_send_tcp_ip() {
            println!("Testing TCP/IP send");
            const BUF: [u8; 3] = [0x10u8, 0x20u8, 0x30u8];
            let host_ports = ["localhost:30000"];

            let mut cmds = Cmds::new();
            cmds.push(Box::new(Println::new("Sending a packet".to_string())));
            let send_expr = SendExpr::new();
            cmds.push(Box::new(Send::new(send_expr)));
            let th: Result<thread::JoinHandle<Result<usize, std::io::Error>>,
                std::io::Error> = {
                let m = Arc::new(Mutex::new(0));
                let m_clone = m.clone();
                let _dummy = m.lock().unwrap();
                let builder = thread::Builder::new();

                let th: Result<thread::JoinHandle<Result<usize, std::io::Error>>,
                    std::io::Error> = builder.spawn(move || {
                    let _dummy = m_clone.lock().unwrap();
                    let mut stream = test_bind_tcp_ip_listener(host_ports[0]);
        println!("Receiving on stream {:?}", stream.local_addr().unwrap());
                    let mut actual_buf = [0; BUF.len()];
                    match stream.read(&mut actual_buf) {
                        Err(e)=>Err(e),
                        Ok(size)=>{
                            assert_eq!(size, actual_buf.len());
                            assert_eq!(BUF, actual_buf);
                            Ok(size)
                        },
                    }
                });
                th
            };

            assert!(th.is_ok());
    println!("making an Expectb");
            let mut expectb = test_make_expectb_tcp_ip(cmds, &host_ports);
            expectb.execute().unwrap();

            let res = th.unwrap().join();
            assert!(res.is_ok());

            let thread_res = res.unwrap();
            assert!(thread_res.is_ok());
            assert_eq!(thread_res.unwrap(), BUF.len());
        }

        #[test]
        fn test_cmdline_empty() {
            let _app = parse_cmdline(&["expectb"]);
        }

        #[test]
        fn test_cmdline_command_file_only() {
            let app = parse_cmdline(&["expectb", "cmdfile.bexpect"]);

            let cmdfile = app.value_of("CMDFILE").unwrap();
            println!("Command file: {}", cmdfile);
            assert_eq!(cmdfile, "cmdfile.bexpect");

        }

        #[test]
        fn test_cmdline_iotype() {
            let app = parse_cmdline(&["expectb", "cmdfile.bexpect", "fifo"]);
            check_cmdfile_iotype(&app, "cmdfile.bexpect", "fifo");
        }

        #[test]
        fn test_cmdline_verbose() {
            let app = parse_cmdline(&["expectb", "cmdfile.bexpect", "fifo"]);
            assert!(!app.is_present("VERBOSE"));
            println!("{} occurrences of -v", app.occurrences_of("VERBOSE"));
            check_cmdfile_iotype(&app, "cmdfile.bexpect", "fifo");

            let app = parse_cmdline(&["expectb", "-v", "cmdfile.bexpect", "fifo"]);
            assert!(app.is_present("VERBOSE"));
            assert_eq!(app.occurrences_of("VERBOSE"), 1);
            check_cmdfile_iotype(&app, "cmdfile.bexpect", "fifo");

    /* FIXME: enable this when I can figure out multiple -v flags
            let app = parse_cmdline(&["expectb", "-v", "-v", "cmdfile.bexpect",
                "fifo"]);
            assert!(app.is_present("VERBOSE"));
            assert_eq!(app.occurrences_of("VERBOSE"), 2);
            check_cmdfile_iotype(&app, "cmdfile.bexpect", "fifo");
    */
        }

        #[test]
        fn test_cmdline_io_args() {
            let app = parse_cmdline(&["expectb", "cmdfile.bexpect", "fifo"]);
            assert!(!app.is_present("IOARGS"));
            assert_eq!(app.occurrences_of("IOARGS"), 0);
            check_cmdfile_iotype(&app, "cmdfile.bexpect", "fifo");

            let app = parse_cmdline(&["expectb", "cmdfile.bexpect", "fifo",
                "arg1"]);
            assert!(app.is_present("IOARGS"));
            assert_eq!(app.occurrences_of("IOARGS"), 1);
            let args: Vec<_> = app.values_of("IOARGS").unwrap().collect();
            assert_eq!(args.len(), 1);
            println!("args: {:?}", args);
            assert_eq!(args, ["arg1"]);
            check_cmdfile_iotype(&app, "cmdfile.bexpect", "fifo");

            let app = parse_cmdline(&["expectb", "cmdfile.bexpect", "fifo",
                "arg1", "arg2"]);
            assert!(app.is_present("IOARGS"));
            assert_eq!(app.occurrences_of("IOARGS"), 2);
            let args: Vec<_> = app.values_of("IOARGS").unwrap().collect();
            assert_eq!(args.len(), 2);
            println!("args: {:?}", args);
            assert_eq!(args, ["arg1", "arg2"]);
            check_cmdfile_iotype(&app, "cmdfile.bexpect", "fifo");
        }

        #[test]
        // Verify we can create a socket from the command line arguments
        fn test_cmdfile() {
            let app = parse_cmdline(&["expectb", "cmdfile.bexpect",
                "socket:inet, dgram, ip", "localhost:30000", "localhost:30001"]);
            assert!(app.is_present("IOARGS"));
            assert_eq!(app.occurrences_of("IOARGS"), 2);
            let args: Vec<_> = app.values_of("IOARGS").unwrap().collect();
            assert_eq!(args.len(), 2);
            println!("args: {:?}", args);
            assert_eq!(args, ["localhost:30000", "localhost:30001"]);
            check_cmdfile_iotype(&app, "cmdfile.bexpect", "socket:inet, dgram, ip");
        }

        // Verify that the command file name and I/O type are set properly
        fn check_cmdfile_iotype(app: &ArgMatches,
            expected_cmdfile: &str, expected_io: &str) {
            let cmdfile = app.value_of("CMDFILE").unwrap();
            println!("Command file: {}", cmdfile);
            assert_eq!(cmdfile, expected_cmdfile);

            let io = app.value_of("IO").unwrap();
            println!("I/O type: {}", io);
            assert_eq!(io, expected_io);
        }

        #[test]
        fn test_expectb_print() {
            let app = parse_cmdline(&["expectb", "cmdfile.bexpect",
                "socket: inet, dgram, ip", "localhost:30000", "localhost:30001"]);
            assert!(app.is_present("IOARGS"));
            assert_eq!(app.occurrences_of("IOARGS"), 2);
            let args: Vec<_> = app.values_of("IOARGS").unwrap().collect();
            assert_eq!(args.len(), 2);
            println!("args: {:?}", args);
            assert_eq!(args, ["localhost:30000", "localhost:30001"]);
            check_cmdfile_iotype(&app, "cmdfile.bexpect",
                "socket: inet, dgram, ip");
            let input = "# From test_expectb\n".to_owned() +
                "println \"Hi there\";\n";
            let expectb = make_expectb(&app, &input);
            assert!(expectb.is_ok());
            expectb.unwrap().execute().unwrap();
        }

        #[test]
        fn test_expectb_sleep() {
            let app = parse_cmdline(&["expectb", "cmdfile.bexpect",
                "socket: inet, dgram, ip", "localhost:30000", "localhost:30001"]);
            assert!(app.is_present("IOARGS"));
            assert_eq!(app.occurrences_of("IOARGS"), 2);
            let args: Vec<_> = app.values_of("IOARGS").unwrap().collect();
            assert_eq!(args.len(), 2);
            println!("args: {:?}", args);
            assert_eq!(args, ["localhost:30000", "localhost:30001"]);
            check_cmdfile_iotype(&app, "cmdfile.bexpect",
                "socket: inet, dgram, ip");
            let input = "# From test_expectb\n".to_owned() +
                "print \"Sleeping for two and a half seconds... \";\n" +
                "sleep 2.5;\n" +
                "println \"done!\";\n";
            let expectb = make_expectb(&app, &input);
            assert!(expectb.is_ok());
            expectb.unwrap().execute().unwrap();
        }

        // Create an Expectb for a UDP/IP socket
        fn test_make_expectb_udp_ip(cmds: Cmds, host_ports_opt: Option<&[&str]>)->
            Expectb {
            let address_family = "inet";
            let sock_type = "dgram";
            let protocol = "udp";
            let attributes = [address_family, sock_type, protocol];
            let host_ports = match host_ports_opt {
                None=>&["localhost"],
                Some(host_ports)=>host_ports,
            };
            let io = libexpectb::socket::Socket::new(&attributes, host_ports)
                .unwrap();
            Expectb::new(None, None, None, 3, io, cmds)
        }

        // Create an Expectb for a TCP/IP socket
        fn test_make_expectb_tcp_ip(cmds: Cmds, host_ports: &[&str])->
            Expectb {
            let address_family = "inet";
            let sock_type = "stream";
            let protocol = "tcp";
            let attributes = [address_family, sock_type, protocol];
            let io = libexpectb::socket::Socket::new(&attributes, host_ports)
                .unwrap();
            Expectb::new(None, None, None, 3, io, cmds)
        }

        // Create a UDP socket from a given host:port string
        fn test_bind_udp_ip(host_ports: &str)->UdpSocket {
            let vec = host_ports.split(":").collect::<Vec<&str>>();
            assert_eq!(vec.len(), 2);
            let hints = AddrInfoHints {
                socktype:   SockType::Datagram as i32,
                protocol:   0,
                address:    AddressFamily::Inet as i32,
                flags:      0,
            };
            let addrinfos = match getaddrinfo(Some(&vec[0]), Some(&vec[1]),
                Some(hints)) {
                Err(e)=> panic!("DNS lookup error: {:?}", e),
                Ok(addrinfos)=>addrinfos,
            };
            for addrinfo in addrinfos {
                match UdpSocket::bind(addrinfo.unwrap().sockaddr) {
                    Err(_)=>continue,
                    Ok(sock)=>return sock,
                }
            }
            panic!("Unable to make UDP/IP socket");
        }

        // Create a TCP socket from a given host:port string
        fn test_bind_tcp_ip_listener(host_ports: &str)->TcpStream {
            let vec = host_ports.split(":").collect::<Vec<&str>>();
            assert_eq!(vec.len(), 2);
            let hints = AddrInfoHints {
                socktype:   SockType::Stream as i32,
                protocol:   0,
                address:    AddressFamily::Inet as i32,
                flags:      0,
            };
            let addrinfos = match getaddrinfo(Some(&vec[0]), Some(&vec[1]),
                Some(hints)) {
                Err(e)=> panic!("DNS lookup error: {:?}", e),
                Ok(addrinfos)=>addrinfos,
            };

            for addrinfo in addrinfos {
                let sockaddr = addrinfo.unwrap().sockaddr;
                let listener = match TcpListener::bind(sockaddr) {
                    Err(_)=>continue,
                    Ok(listener)=>listener,
                };

    println!("Accepting connection");
                let stream = match listener.accept() {
                    Err(_)=>continue,
                    Ok(result)=>result.0,
                };

                return stream;
            }

            panic!("Unable to make listening TCP/IP socket");
        }

        #[test]
        fn test_send_hex_string() {
            let input = "send [48 69 20 68 65 78 a];\n".to_owned();
            let lexer = Lexer::new(input.as_str());
    //        let mut errors = Vec::<ErrorRecovery<usize, Tok<'_>,
    //            &'static str>>::new();
            let cmds = ProgramParser::new().parse(lexer)
                .unwrap();
            assert!(cmds.is_ok());
            let cmds = cmds.unwrap();
            println!("cmds: {}", cmds);
            assert_eq!(cmds.len(), 1);
        }

        #[test]
        fn test_send_text_string() {
            let input = "send \"Hi text\n\";\n".to_owned();
            let lexer = Lexer::new(input.as_str());
    //        let mut errors = Vec::<ErrorRecovery<usize, Tok<'_>,
    //            &'static str>>::new();
            let cmds = ProgramParser::new().parse(lexer)
                .unwrap();
            assert!(cmds.is_ok());
            let cmds = cmds.unwrap();
            println!("cmds: {}", cmds);
            assert_eq!(cmds.len(), 1);
        }

        #[test]
        fn test_expect_hex_string() {
            let input = "expect [48 69 20 68 65 78 a];\n"
                .to_owned();
            let lexer = Lexer::new(input.as_str());
    //        let mut errors = Vec::<ErrorRecovery<usize, Tok<'_>,
    //            &'static str>>::new();
            let cmds = ProgramParser::new()
                .parse(lexer)
                .unwrap();
            assert!(cmds.is_ok());
            let cmds = cmds.unwrap();
            println!("cmds: {}", cmds);
            assert_eq!(cmds.len(), 1);
        }

        #[test]
        fn test_expect_text_string() {
            let input = "expect \"Hi text\n\";\n".to_owned();
            let lexer = Lexer::new(input.as_str());
    //        let mut errors = Vec::<ErrorRecovery<usize, Tok<'_>,
    //            &'static str>>::new();
            let cmds = ProgramParser::new()
                .parse(lexer)
                .unwrap();
            assert!(cmds.is_ok());
            let cmds = cmds.unwrap();
            println!("cmds: {}", cmds);
            assert_eq!(cmds.len(), 1);
        }

        #[test]
        fn test_send_text_string_execute() {
            let input = "send \"Hi text\n\";\n";
            let app = parse_cmdline(&["expectb", "cmdfile.bexpect",
                "socket: inet, dgram, ip", "localhost:30000",
                "localhost:30001"]);

            let result = parse_and_execute(app, input);
            assert!(if let Err(e) = result {
                println!("Unexpected error: {}", e);
                false
            } else {
                true
            })
        }
    */

    use super::{compile, ExpectbAppError, Invocation};

    // Compile input and return the commands as a string
    fn compile_to_string(input: &str) -> String {
        match compile(input) {
            Err(e) => panic!("compile of {:?} failed: {}", input, e),
            Ok(cmds) => cmds.to_string(),
        }
    }

    #[test]
    fn test_compile_send() {
        assert_eq!(compile_to_string("send [48 69];"), "send [48 69];");
    }

    #[test]
    fn test_compile_send_multiple_literals() {
        assert_eq!(compile_to_string("send [01] [2 ff];"), "send [01 02 ff];");
    }

    #[test]
    fn test_compile_send_empty() {
        assert_eq!(compile_to_string("send [];"), "send [];");
    }

    #[test]
    fn test_compile_send_text() {
        assert_eq!(compile_to_string("send \"Hi\" [0a];"), "send [48 69 0a];");
    }

    #[test]
    fn test_compile_send_escapes() {
        // In the script, the string is "a\r\n\\b"
        assert_eq!(
            compile_to_string("send \"a\\r\\n\\\\b\";"),
            "send [61 0d 0a 5c 62];"
        );
    }

    #[test]
    fn test_compile_invalid_escape() {
        match compile("send [01] \"ab\\t\";") {
            Ok(cmds) => panic!("expected an error, got {}", cmds),
            Err(ExpectbAppError::ParseError(msg)) => {
                println!("error: {}", msg);
                assert!(msg.contains("Line 1: column 12: "));
                assert!(msg.contains("Invalid escape sequence"));
            }
            Err(e) => panic!("unexpected error {}", e),
        }
    }

    #[test]
    fn test_execute_expect_escapes() {
        let r = run("expect \"OK\\r\\n\";", vec![Some(b"OK\r\n")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
    }

    #[test]
    fn test_compile_print_strings() {
        assert_eq!(
            compile_to_string("print \"one\" \" two\";"),
            "print \"one two\";"
        );
        assert_eq!(
            compile_to_string("println \"a\\r\\nb\";"),
            "println \"a\\r\\nb\";"
        );
    }

    #[test]
    fn test_compile_round_trip() {
        // Commands display as script text that compiles to the same commands
        let script = "loop { send \"hi\\r\\n\"; match { \
            try \"A\" [0a:0f] { println \"got A\"; break; } \
            otherwise { exit failure; } } sleep 0.5; }";
        let displayed = compile_to_string(script);
        assert_eq!(
            displayed,
            "loop { send [68 69 0d 0a]; match { \
            try [41 0a:0f] { println \"got A\"; break; } \
            otherwise { exit failure; } } sleep 0.5; }"
        );
        assert_eq!(compile_to_string(&displayed), displayed);
    }

    /// Run the command line in args on script, without reading a command
    /// file.
    ///
    /// # Arguments
    ///
    /// * `args`   - The command line, without the program name
    /// * `script` - The script to run in place of the command file
    ///
    /// # Returns
    ///
    /// The result of running the script.
    fn run_cmdline(args: &[&str], script: &str) -> Result<(), ExpectbAppError> {
        let mut cmdline = vec!["expectb"];
        cmdline.extend_from_slice(args);
        let app = super::parse_cmdline(&cmdline);
        let invocation = Invocation::from_matches(&app)?;
        super::parse_and_execute(&app, &invocation, script)
    }

    /// Sort the command line in args into script sources and I/O object.
    ///
    /// # Arguments
    ///
    /// * `args` - The command line, without the program name
    /// * `test` - Called with the result
    fn with_invocation<F>(args: &[&str], test: F)
    where
        F: FnOnce(Result<Invocation, ExpectbAppError>),
    {
        let mut cmdline = vec!["expectb"];
        cmdline.extend_from_slice(args);
        let app = super::parse_cmdline(&cmdline);
        test(Invocation::from_matches(&app));
    }

    #[test]
    fn test_invocation_positional_cmdfile() {
        with_invocation(&["script", "socket", "a", "b"], |inv| {
            assert_eq!(
                inv.unwrap(),
                Invocation {
                    commands: vec![],
                    cmdfile: Some("script"),
                    io: "socket",
                    io_args: vec!["a", "b"]
                }
            );
        });
        with_invocation(&["-", "socket"], |inv| {
            assert_eq!(inv.unwrap().cmdfile, Some("-"));
        });
    }

    #[test]
    fn test_invocation_from_file() {
        for flag in ["-f", "--from-file"] {
            let args = [flag, "script", "socket", "a"];
            with_invocation(&args, |inv| {
                assert_eq!(
                    inv.unwrap(),
                    Invocation {
                        commands: vec![],
                        cmdfile: Some("script"),
                        io: "socket",
                        io_args: vec!["a"]
                    }
                );
            });
        }
        with_invocation(&["-f", "-", "socket"], |inv| {
            assert_eq!(inv.unwrap().cmdfile, Some("-"));
        });
    }

    #[test]
    fn test_invocation_commands() {
        with_invocation(
            &["-c", "send \"a\";", "-c", "exit success;", "socket", "x"],
            |inv| {
                assert_eq!(
                    inv.unwrap(),
                    Invocation {
                        commands: vec!["send \"a\";", "exit success;"],
                        cmdfile: None,
                        io: "socket",
                        io_args: vec!["x"]
                    }
                );
            },
        );
        with_invocation(&["-c", "break;", "-f", "script", "socket"], |inv| {
            let inv = inv.unwrap();
            assert_eq!(inv.commands, vec!["break;"]);
            assert_eq!(inv.cmdfile, Some("script"));
            assert_eq!(inv.io, "socket");
        });
    }

    #[test]
    fn test_invocation_missing_cmdfile() {
        with_invocation(&[], |inv| {
            assert!(matches!(inv, Err(ExpectbAppError::MissingCmdfile)));
        });
    }

    #[test]
    fn test_invocation_missing_io_type() {
        with_invocation(&["script"], |inv| {
            assert!(matches!(inv, Err(ExpectbAppError::MissingIoType)));
        });
        with_invocation(&["-c", "break;", "-f", "script"], |inv| {
            assert!(matches!(inv, Err(ExpectbAppError::MissingIoType)));
        });
    }

    #[test]
    fn test_read_script() {
        let path = std::env::temp_dir()
            .join(format!("expectb-test-{}", std::process::id()));
        std::fs::write(&path, "exit success;\n").unwrap();
        let inv = Invocation {
            commands: vec!["print \"a\";", "break;"],
            cmdfile: path.to_str(),
            io: "socket",
            io_args: vec![],
        };
        let script = super::read_script(&inv);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(script.unwrap(), "print \"a\";\nbreak;\nexit success;\n");

        let inv = Invocation {
            commands: vec![],
            cmdfile: Some("/nonexistent/expectb"),
            io: "socket",
            io_args: vec![],
        };
        match super::read_script(&inv) {
            Err(ExpectbAppError::CantReadCommandFile(name, _)) => {
                assert_eq!(name, "/nonexistent/expectb")
            }
            result => panic!("Unexpected result {:?}", result),
        }
    }

    #[test]
    fn test_no_execute_skips_io() {
        // Listening on an address that isn't local would fail, so this only
        // succeeds if --no-execute doesn't create the I/O object
        let result = run_cmdline(
            &[
                "-n",
                "cmdfile",
                "socket:inet,stream,tcp,passive",
                "8.8.8.8:80",
            ],
            "send \"x\";",
        );
        assert!(result.is_ok(), "{:?}", result);
    }

    #[test]
    fn test_parse_error_before_io() {
        let result = run_cmdline(&["cmdfile", "serial", "/dev/ttyS0"], "send;");
        assert!(
            matches!(result, Err(ExpectbAppError::ParseError(_))),
            "{:?}",
            result
        );
    }

    #[test]
    fn test_unknown_io_type() {
        let result =
            run_cmdline(&["cmdfile", "serial", "/dev/ttyS0"], "send \"x\";");
        match result {
            Err(ExpectbAppError::UnknownIoType(io_type)) => {
                assert_eq!(io_type, "serial")
            }
            _ => panic!("Unexpected result {:?}", result),
        }
    }

    #[test]
    fn test_io_create_failed() {
        let result = run_cmdline(
            &["cmdfile", "socket:inet,stream,tcp", "127.0.0.1:1"],
            "send \"x\";",
        );
        match result {
            Err(ExpectbAppError::IoCreateFailed(
                io_type,
                ExpectbExecutorError::ConnectFailed(addr, _),
            )) => {
                assert_eq!(io_type, "socket");
                assert_eq!(addr.to_string(), "127.0.0.1:1");
            }
            _ => panic!("Unexpected result {:?}", result),
        }
    }

    #[test]
    fn test_invalid_max_buffer() {
        let result = run_cmdline(
            &["-m", "abc", "cmdfile", "socket", "127.0.0.1:1"],
            "send \"x\";",
        );
        assert!(
            matches!(result, Err(ExpectbAppError::InvalidMaxBuffer(_))),
            "{:?}",
            result
        );
    }

    #[test]
    fn test_compile_eprint_strings() {
        assert_eq!(
            compile_to_string("eprint \"one\" \" two\";"),
            "eprint \"one two\";"
        );
        assert_eq!(
            compile_to_string("eprintln \"a\\r\\nb\";"),
            "eprintln \"a\\r\\nb\";"
        );
    }

    #[test]
    fn test_compile_sleep() {
        assert_eq!(compile_to_string("sleep 1;"), "sleep 1;");
        assert_eq!(compile_to_string("sleep 0;"), "sleep 0;");
        assert_eq!(compile_to_string("sleep 2.5;"), "sleep 2.5;");
        assert_eq!(compile_to_string("sleep 1e1 ;"), "sleep 10;");
        assert_eq!(
            compile_to_string("loop { sleep 3; break; }"),
            "loop { sleep 3; break; }"
        );
    }

    #[test]
    fn test_compile_sleep_negative() {
        match compile("sleep -1;") {
            Ok(cmds) => panic!("expected an error, got {}", cmds),
            Err(ExpectbAppError::ParseError(msg)) => {
                assert!(msg.contains("Line 1: column 7: "), "{}", msg);
                assert!(msg.contains("Invalid sleep time \"-1\""), "{}", msg);
            }
            Err(e) => panic!("unexpected error {}", e),
        }
    }

    #[test]
    fn test_parse_max_retries() {
        use super::parse_max_retries;
        assert_eq!(parse_max_retries(None).unwrap(), Some(3));
        assert_eq!(parse_max_retries(Some("7")).unwrap(), Some(7));
        assert_eq!(parse_max_retries(Some("none")).unwrap(), None);
        assert!(matches!(
            parse_max_retries(Some("-1")),
            Err(ExpectbAppError::InvalidMaxRetries(_))
        ));
        assert!(matches!(
            parse_max_retries(Some("x")),
            Err(ExpectbAppError::InvalidMaxRetries(_))
        ));
    }

    #[test]
    fn test_parse_timeout() {
        use super::parse_timeout;
        assert_eq!(
            Duration::from(parse_timeout(None).unwrap().unwrap()),
            Duration::from_secs(1)
        );
        assert_eq!(
            Duration::from(parse_timeout(Some("2.5")).unwrap().unwrap()),
            Duration::from_millis(2500)
        );
        assert!(parse_timeout(Some("none")).unwrap().is_none());
        for bad in ["0", "-1", "abc", "nan", "inf"] {
            assert!(
                matches!(
                    parse_timeout(Some(bad)),
                    Err(ExpectbAppError::InvalidTimeout(_))
                ),
                "{}",
                bad
            );
        }
    }

    #[test]
    fn test_compile_expect_text() {
        assert_eq!(compile_to_string("expect \"A\" [42];"), "expect [41 42];");
    }

    #[test]
    fn test_compile_expect_masks() {
        assert_eq!(
            compile_to_string("expect [41:F0 0a];"),
            "expect [41:f0 0a];"
        );
    }

    #[test]
    fn test_compile_match_try() {
        let cmds = compile("match { try [a:f] { break; } }").unwrap();
        assert_eq!(cmds.len(), 1);
    }

    use libexpectb::io::{Input, Io, Output};
    use libexpectb::{Expectb, ExpectbExecutorError};
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;
    use std::time::Duration;

    // I/O object that returns scripted input and records output. Each read
    // returns the next chunk of input, with None meaning the read timed out.
    struct MockIo {
        input: VecDeque<Option<Vec<u8>>>,
        output: Rc<RefCell<Vec<u8>>>,
        reads: Rc<RefCell<usize>>,
    }

    impl Input for MockIo {
        fn pin(&self) {}
        fn unpin(&self) {}
        fn read(
            &mut self,
            buf: &mut [u8],
            _timeout: Option<Duration>,
        ) -> Result<Option<usize>, ExpectbExecutorError> {
            *self.reads.borrow_mut() += 1;
            match self.input.pop_front() {
                None => Ok(Some(0)),    // End of input
                Some(None) => Ok(None), // Timeout
                Some(Some(chunk)) => {
                    buf[..chunk.len()].copy_from_slice(&chunk);
                    Ok(Some(chunk.len()))
                }
            }
        }
    }

    impl Output for MockIo {
        fn write(&mut self, buf: &[u8]) -> Result<usize, ExpectbExecutorError> {
            self.output.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
    }

    impl Io for MockIo {}

    struct RunResult {
        result: Result<(), ExpectbExecutorError>,
        output: Vec<u8>,
        reads: usize,
    }

    // Compile and execute a script with the given input chunks
    fn run(script: &str, input: Vec<Option<&[u8]>>) -> RunResult {
        let output = Rc::new(RefCell::new(Vec::<u8>::new()));
        let reads = Rc::new(RefCell::new(0));
        let io = MockIo {
            input: input.into_iter().map(|c| c.map(|c| c.to_vec())).collect(),
            output: output.clone(),
            reads: reads.clone(),
        };
        let cmds = compile(script).unwrap();
        let mut expectb =
            Expectb::new(None, Some(3), None, 0, Box::new(io), cmds);
        let result = expectb.execute();
        let output = output.borrow().clone();
        let reads = *reads.borrow();
        RunResult {
            result,
            output,
            reads,
        }
    }

    #[test]
    fn test_execute_expect_split_input() {
        let r = run("expect [48 69];", vec![Some(b"H"), Some(b"i")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.reads, 2);
    }

    #[test]
    fn test_execute_expect_leftover_input() {
        // One read supplies the data for both expects
        let r =
            run("expect [01]; expect [02]; send [aa];", vec![Some(&[1, 2])]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.reads, 1);
        assert_eq!(r.output, vec![0xaa]);
    }

    #[test]
    fn test_execute_expect_mask() {
        let r = run("expect [41:f0] \"B\";", vec![Some(&[0x4f, 0x42])]);
        assert!(r.result.is_ok(), "{:?}", r.result);
    }

    #[test]
    fn test_execute_expect_mismatch() {
        let r = run("expect [48 69]; send [aa];", vec![Some(b"Hx")]);
        match r.result {
            Err(ExpectbExecutorError::ExpectMismatch(expected, received)) => {
                assert_eq!(expected, "[48 69]");
                assert_eq!(received, b"Hx".to_vec());
            }
            other => panic!("expected a mismatch, got {:?}", other),
        }
        assert!(r.output.is_empty());
    }

    #[test]
    fn test_execute_expect_timeout() {
        let r = run("expect [48 69];", vec![Some(b"H"), None]);
        match r.result {
            Err(ExpectbExecutorError::ExpectTimeout(expected, received)) => {
                assert_eq!(expected, "[48 69]");
                assert_eq!(received, b"H".to_vec());
            }
            other => panic!("expected a timeout, got {:?}", other),
        }
    }

    #[test]
    fn test_execute_expect_max_retries() {
        // Each read returns one byte, and only 3 reads are allowed
        let r = run(
            "expect [01 02 03 04];",
            vec![Some(&[1]), Some(&[2]), Some(&[3]), Some(&[4])],
        );
        assert!(
            matches!(r.result, Err(ExpectbExecutorError::ExpectTimeout(_, _))),
            "{:?}",
            r.result
        );
        assert_eq!(r.reads, 3);
    }

    #[test]
    fn test_execute_match_longest() {
        let script = "match { try [01] { send [aa]; } \
            try [01 02] { send [bb]; } }";
        let r = run(script, vec![Some(&[1]), Some(&[2])]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xbb]);
    }

    #[test]
    fn test_execute_match_shorter_on_timeout() {
        let script = "match { try [01] { send [aa]; } \
            try [01 02] { send [bb]; } }";
        let r = run(script, vec![Some(&[1]), None]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xaa]);
    }

    #[test]
    fn test_execute_match_otherwise() {
        let script = "match { try [01] { send [aa]; } \
            otherwise { send [cc]; } }";
        let r = run(script, vec![Some(&[5])]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xcc]);
    }

    #[test]
    fn test_execute_match_consumes_input() {
        // The match consumes 01, leaving 02 for the expect
        let script = "match { try [01] { send [aa]; } } expect [02];";
        let r = run(script, vec![Some(&[1, 2])]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xaa]);
    }

    #[test]
    fn test_compile_invalid_byte() {
        match compile("send [01\n 123];") {
            Ok(cmds) => panic!("expected an error, got {}", cmds),
            Err(ExpectbAppError::ParseError(msg)) => {
                println!("error: {}", msg);
                assert!(msg.contains("Line 2: column 2: "));
                assert!(msg.contains("Invalid byte \"123\""));
            }
            Err(e) => panic!("unexpected error {}", e),
        }
    }

    /// Compile input that should fail, and give the parse error message.
    ///
    /// # Arguments
    ///
    /// * `input` - The script
    ///
    /// # Returns
    ///
    /// The message.
    fn parse_error(input: &str) -> String {
        match compile(input) {
            Ok(cmds) => {
                panic!("expected an error from {:?}, got {}", input, cmds)
            }
            Err(ExpectbAppError::ParseError(msg)) => msg,
            Err(e) => panic!("unexpected error {}", e),
        }
    }

    #[test]
    fn test_compile_operators_round_trip() {
        let script = "expect [02] ( \"ok\" | [e0:f0] ) .{2} [03]; \
            match { try [10:f0] .*? [0d 0a] { break; } \
            try \"ERR\" [30-39]+ { break; } \
            try [01]{2} { break; } try [01]{2,}? ( . . )* [ff]{0,3} { break; } }";
        let displayed = compile_to_string(script);
        assert_eq!(
            displayed,
            "expect [02] ( [6f 6b] | [e0:f0] ) .{2} [03]; \
            match { try [10:f0] .*? [0d 0a] { break; } \
            try [45 52 52] [30-39]+ { break; } \
            try [01]{2} { break; } try [01]{2,}? ( . . )* [ff]{0,3} { break; } }"
        );
        assert_eq!(compile_to_string(&displayed), displayed);
    }

    #[test]
    fn test_compile_quantifier_tokens() {
        assert_eq!(
            compile_to_string("expect .* .+ .? .*? .+? .?? .{3}?;"),
            "expect .* .+ .? .*? .+? .?? .{3}?;"
        );
        // {0,} and {1,} are * and +
        assert_eq!(compile_to_string("expect .{0,} .{1,};"), "expect .* .+;");
    }

    #[test]
    fn test_compile_repeat_beside_block() {
        // {2} repeats and { starts the block, with or without spaces
        assert_eq!(
            compile_to_string(
                "match { try [01]{2}{ break; } try [02] {3} { break; } }"
            ),
            "match { try [01]{2} { break; } try [02]{3} { break; } }"
        );
    }

    #[test]
    fn test_compile_dot_and_numbers() {
        assert_eq!(compile_to_string("sleep .5;"), "sleep 0.5;");
        assert_eq!(compile_to_string("sleep +1;"), "sleep 1;");
        assert_eq!(compile_to_string("expect ..;"), "expect . .;");
    }

    #[test]
    fn test_compile_empty_alternatives() {
        assert!(parse_error("expect \"a\" |;").contains("Empty alternative"));
        assert!(parse_error("expect | \"a\";").contains("Empty alternative"));
        let msg = parse_error("expect ( \"a\" | | \"b\" );");
        assert!(
            msg.contains("Line 1: column 14: Empty alternative"),
            "{}",
            msg
        );
        assert!(parse_error("expect ( );").contains("Empty parentheses"));
        // A wholly empty pattern, and an explicit empty hex string, are fine
        assert_eq!(compile_to_string("expect;"), "expect [];");
        assert_eq!(
            compile_to_string("expect ( [] | \"a\" );"),
            "expect ( [] | [61] );"
        );
    }

    #[test]
    fn test_compile_invalid_repeats_and_ranges() {
        assert!(parse_error("expect .{3,2};")
            .contains("Invalid repetition \"{3,2}\""));
        assert!(parse_error("expect .{99999999999};")
            .contains("Invalid repetition"));
        assert!(
            parse_error("expect [39-30];").contains("Invalid byte range 39-30")
        );
        assert!(parse_error("send [30-39];").contains("Unrecognized token"));
    }

    #[test]
    fn test_execute_lazy_scan() {
        let script = "expect .*? [0d 0a]; expect \"next\";";
        let r = run(script, vec![Some(b"junk\r\nne"), Some(b"xt")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
    }

    #[test]
    fn test_execute_match_alternation() {
        let script = "loop { match { \
            try \"ERR\" [30-39]+ { send [ee]; } \
            try ( \"ok\" | \"OK\" ) { send [aa]; } \
            otherwise { break; } } }";
        let r = run(script, vec![Some(b"OKERR42okERR7x")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xaa, 0xee, 0xaa, 0xee]);
    }

    #[test]
    fn test_execute_match_discards_examined() {
        // [01] wins, but 01 02 are both consumed; 05 is left
        let script = "match { try [01] { send [aa]; } \
            try [01 02 03] { send [bb]; } } expect [05];";
        let r = run(script, vec![Some(&[1, 2, 5])]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xaa]);
    }

    #[test]
    fn test_parse_max_match_memory() {
        use super::parse_max_match_memory;
        assert_eq!(parse_max_match_memory(None).unwrap(), 65536);
        assert_eq!(parse_max_match_memory(Some("100")).unwrap(), 100);
        assert_eq!(parse_max_match_memory(Some("345K")).unwrap(), 345 * 1024);
        assert_eq!(parse_max_match_memory(Some("2m")).unwrap(), 2 << 20);
        for bad in ["", "K", "1.5M", "-1", "99999999999999999999"] {
            assert!(
                matches!(
                    parse_max_match_memory(Some(bad)),
                    Err(ExpectbAppError::InvalidMaxMatchMemory(_))
                ),
                "{:?}",
                bad
            );
        }
    }

    #[test]
    fn test_max_buffer_zero_invalid() {
        let result = run_cmdline(
            &["-m", "0", "cmdfile", "socket", "127.0.0.1:1"],
            "send \"x\";",
        );
        assert!(
            matches!(result, Err(ExpectbAppError::InvalidMaxBuffer(_))),
            "{:?}",
            result
        );
    }

    #[test]
    fn test_match_memory_limit() {
        // Too much: the error gives the whole script's needs, though the
        // first command alone is over the limit
        let script = "expect .{10000};\nexpect .{20000};";
        match super::compile_with_limit(script, 64 * 1024) {
            Err(ExpectbAppError::MatchMemory(msg)) => {
                // 30002 * 12 + 20001 * 24 + 4 + 16 + 256
                assert_eq!(
                    msg,
                    "matching needs 840324 bytes, more than \
                     --max-match-memory 65536; the largest command is \
                     the expect at line 2, with 20001 instructions"
                );
            }
            Err(e) => panic!("unexpected error {}", e),
            Ok(_) => panic!("expected an error"),
        }
        // Raising the limit to exactly that is enough
        let (_, budget) = super::compile_with_limit(script, 840324).unwrap();
        assert_eq!(budget.bytes(), 840324);
    }

    #[test]
    fn test_match_memory_typo_is_cheap() {
        // Would be about 4G instructions if compiled
        let script = "expect .{4000000000};";
        assert!(matches!(
            super::compile_with_limit(script, 64 * 1024),
            Err(ExpectbAppError::MatchMemory(_))
        ));
    }

    #[test]
    fn test_match_memory_examples() {
        // The three examples in docs/matching.md
        let mask_sock =
            include_str!("../../examples/mask-sock/mask-sock.expectb");
        let (_, budget) =
            super::compile_with_limit(mask_sock, 64 * 1024).unwrap();
        assert_eq!(budget.bytes(), 592);

        let mut smtp = String::new();
        for _ in 0..20 {
            smtp.push_str("expect \"220 \" .*? [0d 0a];\n");
        }
        for _ in 0..5 {
            smtp.push_str(
                "match { try \"250\" .*? [0d 0a] { break; } \
                 try \"4\" [30-39]{2} .*? [0d 0a] { break; } \
                 try \"5\" [30-39]{2} .*? [0d 0a] { break; } }\n",
            );
        }
        let (_, budget) = super::compile_with_limit(&smtp, 64 * 1024).unwrap();
        assert_eq!(budget.bytes(), 4976);

        let mut frames = String::from("match {\n");
        for n in 0..8 {
            frames.push_str(&format!(
                "try [1a cf fc 1d] [{:02x}] .{{1019}} {{ break; }}\n",
                n
            ));
        }
        frames.push_str("}\n");
        for _ in 0..10 {
            frames.push_str("expect [1a cf fc 1d] [00] .{1019};\n");
        }
        assert!(matches!(
            super::compile_with_limit(&frames, 64 * 1024),
            Err(ExpectbAppError::MatchMemory(_))
        ));
        let (_, budget) = super::compile_with_limit(&frames, 1 << 20).unwrap();
        assert_eq!(budget.bytes(), 418588);
    }

    #[test]
    fn test_cut_short_warning() {
        let script = "expect .* [0d 0a];\nexpect .*? [0d 0a];\n\
            expect [30-39]*;\nexpect ( [00-7f] | [80-ff] ){2,};";
        let (_, budget) = super::compile_with_limit(script, 64 * 1024).unwrap();
        let warnings = budget.warnings();
        assert_eq!(warnings.len(), 2, "{:?}", warnings);
        assert!(warnings[0].starts_with("line 1: the pattern .* [0d 0a] "));
        assert!(warnings[1].starts_with("line 4: "));
    }
}
