/*
 * Parse and execute Expectb command file
 */

use clap::{App, Arg, ArgMatches};
use libc::{EXIT_FAILURE, EXIT_SUCCESS};
use std::fs::read_to_string;
use std::io::{self, Read, Write};
use std::time::Duration;
use std::{env, process};
use thiserror::Error;

use libexpectb::cmd::Cmds;
use libexpectb::debug::set_debug;
use libexpectb::io::Io;
use libexpectb::{Ending, Expectb, ExpectbExecutorError, RunOptions};
use nix::sys::time::TimeSpec;

use libexpectb::alloc::MemAlloc;
use libexpectb::budget::Budget;
use libexpectb::parse::{
    compile_with_options, CompileError, CompileOptions, Compiled, Recursion,
};
use libexpectb::parser_error;
use libexpectb::value::Value;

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
         bytes, which may end in K or M, or \"report\""
    )]
    InvalidMaxMatchMemory(String),

    #[error(
        "Invalid --expect-tty-max value \"{0}\", must be a positive number \
         of bytes, which may end in K or M, or \"none\""
    )]
    InvalidExpectTtyMax(String),

    #[error(
        "Invalid --match-max value \"{0}\", must be a positive number of \
         bytes, which may end in K or M, or \"unbounded\""
    )]
    InvalidMatchMax(String),

    #[error("Invalid --var value \"{0}\", must be name=value")]
    InvalidVar(String),

    #[error(
        "Invalid --mem-alloc value \"{0}\", must be \"any\" or \
         \"parsing-only\""
    )]
    InvalidMemAlloc(String),

    #[error(
        "Invalid --recursion value \"{0}\", must be \"error\", \"warn\" \
         or \"allow\""
    )]
    InvalidRecursion(String),
    #[error(
        "Invalid --stack-check value \"{0}\", must be \"true\" or \"false\""
    )]
    InvalidStackCheck(String),

    // Something in the script would allocate while it runs, under
    // --mem-alloc=parsing-only, found with -n
    #[error("{0}")]
    WouldAllocate(String),

    // The script's matching commands need more memory than allowed
    #[error("{0}")]
    MatchMemory(String),

    #[error(
        "The script and the stdio I/O object can't both use standard input"
    )]
    StdinTwice,

    #[error("Unable to read XTCE document {0}: {1}")]
    CantReadXtce(String, io::Error),

    #[error("XTCE: {0}")]
    BadXtce(String),

    #[error(
        "Only one of the script, an XTCE document and the stdio I/O \
         object can use standard input"
    )]
    XtceStdinTwice,

    #[error("Unknown I/O type \"{0}\"")]
    UnknownIoType(String),

    #[error("Unable to create {0} I/O object: {1}")]
    IoCreateFailed(String, ExpectbExecutorError),
}

// Defaults for command line options
// As in expect(1): a ten-second timeout, and no limit on reads
const DEFAULT_MAX_RETRIES: Option<u32> = None;
const DEFAULT_TIMEOUT: f64 = 10.0;
const DEFAULT_MAX_MATCH_MEMORY: u64 = 64 * 1024;

/// Count every allocation, so that --mem-alloc=parsing-only can be
/// checked and -v and memory can report what is allocated
#[global_allocator]
static ALLOCATOR: libexpectb::alloc::Counting = libexpectb::alloc::Counting;

fn main() {
    let args: Vec<String> = env::args().collect();
    let args_as_str: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    let status = match expectb_app_from_args(args_as_str) {
        Err(e) => {
            eprintln!("Final status is an error: {}", e);
            EXIT_FAILURE
        }
        Ok(true) => EXIT_SUCCESS,
        // The script ran exit failure
        Ok(false) => EXIT_FAILURE,
    };
    process::exit(status);
}

/// Parse the command line, read the script and run it.
///
/// # Arguments
///
/// * `args` - The command line, starting with the program name
///
/// # Returns
///
/// True if the script succeeded, false if it ran exit failure.
///
/// # Errors
///
/// Returns an error if the script can't be read, compiled or executed, or
/// the command line is invalid.
fn expectb_app_from_args<'a>(
    args: Vec<&'a str>,
) -> Result<bool, ExpectbAppError> {
    let app = parse_cmdline(&args);
    let invocation = Invocation::from_matches(&app)?;
    check_xtce_stdin(&app, &invocation)?;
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
) -> Result<bool, ExpectbAppError> {
    let max_buffer = parse_max_buffer(app.value_of("MAXBUFFER"))?;
    let max_retries = parse_max_retries(app.value_of("MAXRETRIES"))?;
    let timeout = parse_timeout(app.value_of("TIMEOUT"))?;
    let max_match_memory =
        parse_max_match_memory(app.value_of("MAXMATCHMEMORY"))?;
    let verbose = if app.is_present("VERBOSE") { 1 } else { 0 };
    let variables = parse_vars(app.values_of("VAR"))?;
    let expect_tty_max = parse_expect_tty_max(app.value_of("EXPECTTTYMAX"))?;
    let match_max = parse_match_max(app.value_of("MATCHMAX"))?;
    let options = CompileOptions {
        max_match_memory,
        recursion: parse_recursion(app.value_of("RECURSION"))?,
    };
    let codec = read_xtce(app)?.map(|doc| doc.codec());
    let compiled = libexpectb::parse::compile_with_xtce(
        input,
        &options,
        &libexpectb::functions::Functions::builtin(),
        &variables,
        codec.as_ref().map(|c| c as &dyn libexpectb::xtce::Xtce),
    )
    .map_err(app_error)?;
    let (cmds, budget) = (compiled.cmds, compiled.budget);

    for warning in budget.warnings() {
        eprintln!("expectb: warning: {}", warning);
    }
    for warning in &compiled.warnings {
        eprintln!("expectb: {}", warning);
    }
    // With "report" there is no limit, and the memory used is always
    // reported. It is known exactly once the script is compiled, so it is
    // reported before the script runs, and even if it then fails.
    if verbose > 0 || max_match_memory.is_none() {
        eprintln!("expectb: {}", budget.usage_message());
    }

    let mem_alloc = parse_mem_alloc(app.value_of("MEMALLOC"))?;
    let stack_check = parse_stack_check(app.value_of("STACKCHECK"))?;
    if app.is_present("NOEXECUTE") {
        // The I/O object isn't made, so only the commands are checked
        if mem_alloc == MemAlloc::ParsingOnly {
            let wrong = cmds.parsing_only_problems(match_max, expect_tty_max);
            if !wrong.is_empty() {
                return Err(ExpectbAppError::WouldAllocate(
                    ExpectbExecutorError::CantKeepParsingOnly(wrong.join("; "))
                        .to_string(),
                ));
            }
        }
        return Ok(true);
    }

    // With stdio, standard input and output are the conversation, so the
    // script can't also be read from standard input, and the conversation
    // isn't copied to standard output as well
    let stdio = invocation.io.split(':').next() == Some("stdio");
    if stdio && invocation.cmdfile == Some("-") {
        return Err(ExpectbAppError::StdinTwice);
    }

    let args = invocation.io_args.clone();
    libexpectb::debug!("I/O arguments are {:?}", args);

    let io = make_io(invocation.io, args)?;

    let options = RunOptions {
        read_size: max_buffer,
        max_retries,
        timeout: timeout.map(Duration::from),
        verbose,
        // As in expect(1), whose log_user is 1 until a script says
        // otherwise, the conversation is shown; "config log_user = false;"
        // turns it off
        log_user: !stdio,
        match_max,
        expect_tty_max,
        mem_alloc,
        check_allocation: true,
        stack_check,
    };
    let mut expectb = Expectb::new(io, cmds, &options)
        .map_err(ExpectbAppError::ExecutionFailed)?;
    if let Some(codec) = codec {
        expectb.set_xtce(Box::new(codec));
    }
    run(expectb, app.is_present("INTERACT"), verbose > 0)
}

/// Check that -x - reads standard input only if nothing else does: another
/// -x -, the script or the stdio I/O object. It is checked before
/// anything is read, so that nothing waits on standard input first.
///
/// # Arguments
///
/// * `app`        - The parsed command line
/// * `invocation` - Where the script comes from and the I/O object
///
/// # Errors
///
/// Returns XtceStdinTwice if standard input is asked for twice.
fn check_xtce_stdin(
    app: &ArgMatches,
    invocation: &Invocation,
) -> Result<(), ExpectbAppError> {
    let files: Vec<&str> =
        app.values_of("XTCE").map_or_else(Vec::new, |f| f.collect());
    let users = files.iter().filter(|f| **f == "-").count()
        + usize::from(invocation.cmdfile == Some("-"))
        + usize::from(invocation.io.split(':').next() == Some("stdio"));
    match files.contains(&"-") && users > 1 {
        true => Err(ExpectbAppError::XtceStdinTwice),
        false => Ok(()),
    }
}

/// Read the XTCE documents -x and --xtce give, resolved together, as one
/// mission split across them; "-" reads one from standard input.
///
/// # Arguments
///
/// * `app` - The parsed command line
///
/// # Returns
///
/// The documents, or None if none is given.
///
/// # Errors
///
/// Returns an error if a document can't be read or resolved.
fn read_xtce(
    app: &ArgMatches,
) -> Result<Option<libexpectb::xtce::XtceDoc>, ExpectbAppError> {
    let Some(files) = app.values_of("XTCE") else {
        return Ok(None);
    };
    let files: Vec<&str> = files.collect();
    let mut texts = Vec::with_capacity(files.len());
    for file in &files {
        let text = match *file {
            "-" => {
                let mut text = Vec::new();
                io::stdin().read_to_end(&mut text).map(|_| text)
            }
            file => std::fs::read(file),
        };
        let name = match *file {
            "-" => "standard input",
            file => file,
        };
        texts.push(
            text.map_err(|e| {
                ExpectbAppError::CantReadXtce(name.to_string(), e)
            })?,
        );
    }
    let texts: Vec<&[u8]> = texts.iter().map(Vec::as_slice).collect();
    libexpectb::xtce::XtceDoc::read_all(&texts)
        .map(Some)
        .map_err(ExpectbAppError::BadXtce)
}

/// Parse the --recursion value.
///
/// # Arguments
///
/// * `value` - The value given, if any
///
/// # Returns
///
/// What a procedure that recurses is; an error if no value is given.
///
/// # Errors
///
/// Returns `InvalidRecursion` for a value that isn't one.
fn parse_recursion(value: Option<&str>) -> Result<Recursion, ExpectbAppError> {
    match value {
        None | Some("error") => Ok(Recursion::Error),
        Some("warn") => Ok(Recursion::Warn),
        Some("allow") => Ok(Recursion::Allow),
        Some(other) => {
            Err(ExpectbAppError::InvalidRecursion(other.to_string()))
        }
    }
}

/// Parse the --stack-check value.
///
/// # Arguments
///
/// * `value` - The value given, if any
///
/// # Returns
///
/// True to check each call's room on the stack, as when no value is
/// given.
///
/// # Errors
///
/// Returns `InvalidStackCheck` for a value that isn't true or false.
fn parse_stack_check(value: Option<&str>) -> Result<bool, ExpectbAppError> {
    match value {
        None | Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(other) => {
            Err(ExpectbAppError::InvalidStackCheck(other.to_string()))
        }
    }
}

/// Parse the --mem-alloc value.
///
/// # Arguments
///
/// * `value` - The value given, if any
///
/// # Returns
///
/// When memory may be allocated; only until the script runs if no value
/// is given.
///
/// # Errors
///
/// Returns `InvalidMemAlloc` for a value that isn't one.
fn parse_mem_alloc(value: Option<&str>) -> Result<MemAlloc, ExpectbAppError> {
    match value {
        Some("any") => Ok(MemAlloc::Any),
        None | Some("parsing-only") => Ok(MemAlloc::ParsingOnly),
        Some(other) => Err(ExpectbAppError::InvalidMemAlloc(other.to_string())),
    }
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
        .arg(Arg::with_name("EXPECTTTYMAX")
             .help("Longest line expect_tty and expect_tty_secret take (bytes, \
                 may end in K or M, 2000 by default, or \"none\" for no \
                 limit)")
             .value_name("expect-tty-max")
             .takes_value(true)
             .long("expect-tty-max"))
        .arg(Arg::with_name("MATCHMAX")
             .help("Most an expect or match keeps of what came, unless it \
                 gives its own max (bytes, may end in K or M, or \
                 \"unbounded\"; 2000 by default, as expect(1)'s match_max)")
             .value_name("match-max")
             .takes_value(true)
             .long("match-max"))
        .arg(Arg::with_name("INTERACT")
             .help("Once the script has run successfully, connect the \
                 terminal to the I/O object until the other end closes")
             .takes_value(false)
             .long("interact"))
        .arg(Arg::with_name("MAXBUFFER")
             .help("Size of a read, and of the input buffer (integer, \
                 default 4096, or 65536 for a datagram socket)")
             .value_name("max-buffer")
             .takes_value(true)
             .short('m')
             .long("max-buffer"))
        .arg(Arg::with_name("MAXMATCHMEMORY")
             .help("Most memory expect and match commands may use \
                 (bytes, may end in K or M, default 64K), or \"report\" \
                 for no limit and a report of what is used")
             .value_name("max-match-memory")
             .takes_value(true)
             .long("max-match-memory"))
        .arg(Arg::with_name("MAXRETRIES")
             .help("Maximum number of reads one expect or match may issue \
                 (integer or \"none\", the default, as in expect(1))")
             .value_name("max-retries")
            .takes_value(true)
            .short('r')
            .long("max-retries"))
        .arg(Arg::with_name("TIMEOUT")
             .help("Seconds one expect or match waits (float or \"none\", \
                 default 10, as in expect(1))")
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
        .arg(Arg::with_name("XTCE")
             .help("Read an XTCE document, for the script's ${...} names; \
                 several are resolved together, as one mission; \"-\" \
                 reads standard input (repeatable)")
             .value_name("file")
             .takes_value(true)
             .multiple_occurrences(true)
             .number_of_values(1)
             .short('x')
             .long("xtce"))
        .arg(Arg::with_name("VAR")
             .help("Start the script with the variable $name set to value \
                 (repeatable)")
             .value_name("name=value")
             .takes_value(true)
             .multiple_occurrences(true)
             .number_of_values(1)
             .long("var"))
        .arg(Arg::with_name("MEMALLOC")
             .help("When memory may be allocated: \"parsing-only\", the \
                 default, only until the script starts running, or \"any\"")
             .value_name("when")
             .takes_value(true)
             .long("mem-alloc"))
        .arg(Arg::with_name("RECURSION")
             .help("What a procedure that calls itself, directly or through \
                 others, is: \"error\", the default, \"warn\" or \"allow\"")
             .value_name("what")
             .takes_value(true)
             .long("recursion"))
        .arg(Arg::with_name("STACKCHECK")
             .help("Whether each call of a procedure checks that the \
                 thread's stack has room for it: \"true\", the default, or \
                 \"false\"")
             .value_name("bool")
             .takes_value(true)
             .long("stack-check"))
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
/// in K (times 1024) or M (times 1024 * 1024), or "report", for no limit.
///
/// # Arguments
///
/// * `value` - The option's value, if given
///
/// # Returns
///
/// The number of bytes, or None for "report"; the default is 64K.
///
/// # Errors
///
/// Returns `InvalidMaxMatchMemory` if the value isn't a number of bytes or
/// "report".
fn parse_max_match_memory(
    value: Option<&str>,
) -> Result<Option<u64>, ExpectbAppError> {
    let value = match value {
        None => return Ok(Some(DEFAULT_MAX_MATCH_MEMORY)),
        Some("report") => return Ok(None),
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
        .map(Some)
        .ok_or_else(|| {
            ExpectbAppError::InvalidMaxMatchMemory(value.to_string())
        })
}

/// Parse the --expect-tty-max value: a number of bytes, which may end in K
/// or M, or "none" for no limit; 2000 if not given.
///
/// # Arguments
///
/// * `value` - The option's value, if given
///
/// # Returns
///
/// The number of bytes, or None for no limit.
///
/// # Errors
///
/// Returns `InvalidExpectTtyMax` if the value isn't a number of bytes or
/// "none".
fn parse_expect_tty_max(
    value: Option<&str>,
) -> Result<Option<usize>, ExpectbAppError> {
    match value {
        None => Ok(Some(libexpectb::DEFAULT_EXPECT_TTY_MAX)),
        Some("none") => Ok(None),
        Some(value) => match parse_max_match_memory(Some(value)) {
            Ok(Some(n)) if n > 0 => Ok(Some(n as usize)),
            _ => Err(ExpectbAppError::InvalidExpectTtyMax(value.to_string())),
        },
    }
}

/// Parse the --match-max value: a number of bytes, which may end in K or
/// M, or "unbounded" for no limit.
///
/// # Arguments
///
/// * `value` - The value, if given
///
/// # Returns
///
/// The number, or None for no limit; 2000, expect(1)'s, if not given.
///
/// # Errors
///
/// Returns `InvalidMatchMax` for anything else.
fn parse_match_max(
    value: Option<&str>,
) -> Result<Option<usize>, ExpectbAppError> {
    match value {
        None => Ok(Some(libexpectb::DEFAULT_MATCH_MAX)),
        Some("unbounded") => Ok(None),
        Some(value) => match parse_max_match_memory(Some(value)) {
            Ok(Some(n)) if n > 0 => Ok(Some(n as usize)),
            _ => Err(ExpectbAppError::InvalidMatchMax(value.to_string())),
        },
    }
}

// Parse the --max-retries value: an integer or "none" for no limit. The
// default is no limit, as in expect(1).
fn parse_max_retries(
    value: Option<&str>,
) -> Result<Option<u32>, ExpectbAppError> {
    match value {
        None => Ok(DEFAULT_MAX_RETRIES),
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
// forever. The default is 10, as in expect(1).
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
    compile_with_limit(input, Some(DEFAULT_MAX_MATCH_MEMORY))
        .map(|(cmds, _)| cmds)
}

/// Compile a script. The memory each expect and match needs is worked
/// out as it is parsed, and they are only compiled while the script fits
/// the limit.
///
/// # Arguments
///
/// * `input` - The text of the script
/// * `limit` - The most bytes the matcher may use, or None for no limit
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
    limit: Option<u64>,
) -> Result<(Cmds, Budget), ExpectbAppError> {
    libexpectb::parse::compile_with_limit(input, limit).map_err(app_error)
}

/// Compile a script with options, starting with the variables given.
///
/// # Arguments
///
/// * `input`     - The text of the script
/// * `options`   - How to compile it
/// * `variables` - Each variable's name and value
///
/// # Returns
///
/// The compiled script.
///
/// # Errors
///
/// As compile_with_limit(), or a ParseError for a bad name or a name
/// overriding another when the options make that an error.
pub fn compile_script(
    input: &str,
    options: &CompileOptions,
    variables: &[(&str, Value)],
) -> Result<Compiled, ExpectbAppError> {
    compile_with_options(input, options, variables).map_err(app_error)
}

/// Turn an error from compiling into one of expectb's.
///
/// # Arguments
///
/// * `e` - The error
///
/// # Returns
///
/// The error.
fn app_error(e: CompileError) -> ExpectbAppError {
    match e {
        CompileError::Parse(e) => ExpectbAppError::ParseError(e),
        CompileError::Parser(e) => ExpectbAppError::ParserError(e),
        CompileError::MatchMemory(e) => ExpectbAppError::MatchMemory(e),
        CompileError::Resolve(e) => ExpectbAppError::ParseError(e),
        e @ CompileError::BadVariable(_) => {
            ExpectbAppError::ParseError(e.to_string())
        }
    }
}

/// Parse the --var values, each name=value, into the variables the
/// script starts with, holding the value's bytes.
///
/// # Arguments
///
/// * `values` - The values given, if any
///
/// # Returns
///
/// Each variable's name and value.
///
/// # Errors
///
/// Returns `InvalidVar` for a value with no "=".
fn parse_vars<'a>(
    values: Option<clap::Values<'a>>,
) -> Result<Vec<(&'a str, Value)>, ExpectbAppError> {
    let mut variables = Vec::new();
    for var in values.into_iter().flatten() {
        match var.split_once('=') {
            Some((name, value)) => {
                variables.push((name, Value::Bytes(value.as_bytes().to_vec())))
            }
            None => return Err(ExpectbAppError::InvalidVar(var.to_string())),
        }
    }
    Ok(variables)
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
    let io_type = io_info.split(':').next().unwrap_or(io_info);
    libexpectb::io::open(io_info, &args).map_err(|e| match e {
        ExpectbExecutorError::UnknownIoType(t) => {
            ExpectbAppError::UnknownIoType(t)
        }
        e => ExpectbAppError::IoCreateFailed(io_type.to_string(), e),
    })
}

/// Run the script and, if it succeeds and `interact` is set, hand the I/O
/// object to the user, as expect(1)'s interact does.
///
/// # Arguments
///
/// * `expectb`  - The script, ready to run
/// * `interact` - True to start an interactive session after the script
/// * `verbose`  - True to report the memory allocated once it has run,
///                whether it succeeds or fails
///
/// # Errors
///
/// Returns the error of the script, or of the interactive session.
fn run(
    mut expectb: Expectb,
    interact: bool,
    verbose: bool,
) -> Result<bool, ExpectbAppError> {
    let result = expectb.execute();
    if verbose {
        let mut err = io::stderr();
        let _ = write!(err, "expectb: memory: ");
        let _ = expectb.write_memory_report(&mut err, "while it ran");
        let _ = writeln!(err);
    }
    let ending = result.map_err(ExpectbAppError::ExecutionFailed)?;
    // A script that ends with exit doesn't start a session, as in
    // expect(1), where exit comes after interact
    if interact && ending == Ending::Completed {
        expectb
            .interact()
            .map_err(ExpectbAppError::ExecutionFailed)?;
    }
    Ok(ending.success())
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
            let input = "send 0x[48 69 20 68 65 78 a];\n".to_owned();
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
            let input = "expect 0x[48 69 20 68 65 78 a];\n"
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

    /// A directory of a test's own, under the system's temporary
    /// directory, removed when it is dropped, so that a test that fails
    /// leaves nothing behind.
    struct TestDir {
        /// The directory
        path: std::path::PathBuf,
    }

    impl TestDir {
        /// Make an empty directory for a test, removing any a test that
        /// ran before with the same name left.
        ///
        /// # Arguments
        ///
        /// * `name` - The directory's name, unique to the test
        ///
        /// # Returns
        ///
        /// The directory.
        fn new(name: String) -> TestDir {
            let path = std::env::temp_dir().join(name);
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            TestDir { path }
        }
    }

    // A test's directory is used as the path it is
    impl std::ops::Deref for TestDir {
        type Target = std::path::Path;

        fn deref(&self) -> &std::path::Path {
            &self.path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    // Compile input and return the commands as a string
    fn compile_to_string_unresolved(input: &str) -> String {
        // Bind every name the snippets use first, so that they resolve
        let prefix = "$y = 0x[00]; $a = 0x[00]; $s = 0x[00]; $t = 0x[00]; \
            $b = 0x[00]; $w = 0x[00]; ";
        let cmds = compile(&format!("{}{}", prefix, input))
            .unwrap_or_else(|e| panic!("{}: {}", input, e));
        cmds.to_string()
    }

    fn compile_to_string(input: &str) -> String {
        match compile(input) {
            Err(e) => panic!("compile of {:?} failed: {}", input, e),
            Ok(cmds) => cmds.to_string(),
        }
    }

    #[test]
    fn test_compile_send() {
        assert_eq!(compile_to_string("send 0x[48 69];"), "send 0x[48 69];");
    }

    #[test]
    fn test_compile_send_multiple_literals() {
        assert_eq!(
            compile_to_string("send 0x[01] 0x[2 ff];"),
            "send 0x[01 02 ff];"
        );
    }

    #[test]
    fn test_compile_send_empty() {
        assert_eq!(compile_to_string("send 0x[];"), "send 0x[];");
    }

    #[test]
    fn test_compile_send_text() {
        assert_eq!(
            compile_to_string("send \"Hi\" 0x[0a];"),
            "send 0x[48 69 0a];"
        );
    }

    #[test]
    fn test_compile_send_escapes() {
        // In the script, the string is "a\r\n\\b"
        assert_eq!(
            compile_to_string("send \"a\\r\\n\\\\b\";"),
            "send 0x[61 0d 0a 5c 62];"
        );
    }

    #[test]
    fn test_compile_invalid_escape() {
        match compile("send 0x[01] \"ab\\t\";") {
            Ok(cmds) => panic!("expected an error, got {}", cmds),
            Err(ExpectbAppError::ParseError(msg)) => {
                println!("error: {}", msg);
                assert!(msg.contains("Line 1: column 14: "));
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
            try($_) \"A\" 0x[0a:0f] { println \"got A\"; break; } \
            otherwise { exit failure; } } sleep 0.5; }";
        let displayed = compile_to_string(script);
        assert_eq!(
            displayed,
            "loop { send 0x[68 69 0d 0a]; match { \
            try($_) 0x[41 0a:0f] { println \"got A\"; break; } \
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
    fn run_cmdline(
        args: &[&str],
        script: &str,
    ) -> Result<bool, ExpectbAppError> {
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
                    io_args: vec!["a", "b"],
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
                        io_args: vec!["a"],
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
                        io_args: vec!["x"],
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
        let dir =
            TestDir::new(format!("expectb-read-script-{}", std::process::id()));
        let path = dir.join("script");
        std::fs::write(&path, "exit success;\n").unwrap();
        let inv = Invocation {
            commands: vec!["print \"a\";", "break;"],
            cmdfile: path.to_str(),
            io: "socket",
            io_args: vec![],
        };
        let script = super::read_script(&inv);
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
                assert!(
                    msg.contains("sleep takes a number of seconds that isn't"),
                    "{}",
                    msg
                );
            }
            Err(e) => panic!("unexpected error {}", e),
        }
    }

    #[test]
    fn test_parse_max_retries() {
        use super::parse_max_retries;
        assert_eq!(parse_max_retries(None).unwrap(), None);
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
            Duration::from_secs(10)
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
        assert_eq!(
            compile_to_string("expect \"A\" 0x[42];"),
            "expect 0x[41 42];"
        );
    }

    #[test]
    fn test_compile_expect_masks() {
        assert_eq!(
            compile_to_string("expect 0x[41:F0 0a];"),
            "expect 0x[41:f0 0a];"
        );
    }

    #[test]
    fn test_compile_match_try() {
        let cmds = compile("match { try($_) 0x[a:f] { break; } }").unwrap();
        assert_eq!(cmds.len(), 1);
    }

    use libexpectb::cmd::{Cmds, ExitStatus};
    use libexpectb::io::{Input, Io, Output};
    use libexpectb::parse::CompileOptions;
    use libexpectb::value::Value;
    use libexpectb::{Ending, Expectb, ExpectbExecutorError};
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::time::Duration;

    // I/O object that returns scripted input and records output. Each read
    // returns the next chunk of input, with None meaning the read timed out.
    struct MockIo {
        input: VecDeque<Option<Vec<u8>>>,
        output: Arc<Mutex<Vec<u8>>>,
        reads: Arc<Mutex<usize>>,
        // The timeout each read was given
        timeouts: Arc<Mutex<Vec<Option<Duration>>>>,
    }

    impl Input for MockIo {
        fn pin(&self) {}
        fn unpin(&self) {}
        fn read(
            &mut self,
            buf: &mut [u8],
            timeout: Option<Duration>,
        ) -> Result<Option<usize>, ExpectbExecutorError> {
            *self.reads.lock().unwrap() += 1;
            self.timeouts.lock().unwrap().push(timeout);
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
            self.output.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
    }

    impl Io for MockIo {}

    struct RunResult {
        result: Result<Ending, ExpectbExecutorError>,
        output: Vec<u8>,
        reads: usize,
        timeouts: Vec<Option<Duration>>,
    }

    // Compile and execute a script with the given input chunks
    fn run(script: &str, input: Vec<Option<&[u8]>>) -> RunResult {
        run_cmds(compile(script).unwrap(), input)
    }

    // Execute compiled commands with the given input chunks
    fn run_cmds(cmds: Cmds, input: Vec<Option<&[u8]>>) -> RunResult {
        let output = Arc::new(Mutex::new(Vec::<u8>::new()));
        let reads = Arc::new(Mutex::new(0));
        let timeouts = Arc::new(Mutex::new(Vec::new()));
        let io = MockIo {
            input: input.into_iter().map(|c| c.map(|c| c.to_vec())).collect(),
            output: output.clone(),
            reads: reads.clone(),
            timeouts: timeouts.clone(),
        };
        let options = libexpectb::RunOptions {
            max_retries: Some(3),
            timeout: None,
            log_user: false,
            // MockIo keeps what is written in a Vec, which grows, so the
            // tests allow allocation
            mem_alloc: libexpectb::alloc::MemAlloc::Any,
            ..libexpectb::RunOptions::default()
        };
        let mut expectb = Expectb::new(Box::new(io), cmds, &options).unwrap();
        let result = expectb.execute();
        let output = output.lock().unwrap().clone();
        let reads = *reads.lock().unwrap();
        let timeouts = timeouts.lock().unwrap().clone();
        RunResult {
            result,
            output,
            reads,
            timeouts,
        }
    }

    #[test]
    fn test_end_anchor_matches_at_end_of_read() {
        // The $ in the banner is followed by more, so only the last one,
        // at the end of the read, is the prompt
        let r = run(
            "expect .*? \"$ \" $; send 0x[aa];",
            vec![Some(b"motd $ more\r\n$ ")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xaa]);
        assert_eq!(r.reads, 1);
    }

    #[test]
    fn test_end_anchor_across_reads() {
        // The first read ends with "x" after the "$ ", so the prompt only
        // matches at the end of the second
        let r = run(
            "expect .*? \"$ \" $; send 0x[aa];",
            vec![Some(b"$ x"), Some(b"\r\n$ ")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xaa]);
        assert_eq!(r.reads, 2);
    }

    #[test]
    fn test_end_anchor_fails_when_more_follows() {
        let r = run("expect ^ \"ab\" $;", vec![Some(b"abc")]);
        assert!(
            matches!(r.result, Err(ExpectbExecutorError::ExpectMismatch(..))),
            "{:?}",
            r.result
        );
        let r = run("expect \"ab\" $; send 0x[aa];", vec![Some(b"ab")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xaa]);
    }

    #[test]
    fn test_end_anchor_then_byte_never_matches() {
        let r = run("expect \"a\" $ \"b\";", vec![Some(b"a"), Some(b"b")]);
        assert!(r.result.is_err(), "{:?}", r.result);
    }

    #[test]
    fn test_capture_and_send() {
        let r = run(
            "$r = expect \"OK\" 0x[0d 0a]; send 0x[3e] $r;",
            vec![Some(b"OK\r\n")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b">OK\r\n");
    }

    #[test]
    fn test_capture_needs_a_limit() {
        // A capture with no longest match keeps up to the default, or
        // its own max
        assert!(compile("$l = expect .*? 0x[0d 0a];").is_ok());
        assert!(compile("$l = expect max unbounded .*? 0x[0d 0a];").is_ok());
        assert!(compile("$l = expect max 80 .*? 0x[0d 0a];").is_ok());
        assert!(compile("$l = expect .{0,80}? 0x[0d 0a];").is_ok());
        assert!(compile("expect max 0 \"a\";").is_err());
        assert!(compile("expect max 2 max 3 \"a\";").is_err());
        assert_eq!(
            compile("$l = expect within 2 max 80 .*? 0x[0a];")
                .unwrap()
                .to_string(),
            "$l = expect within 2 max 80 .*? 0x[0a];"
        );
        // More than its max with nothing matched is an overrun, which
        // keeps what came, all of it; the byte that overran is left
        let script = "$l = expect max 4 .*? \"z\"; \
            if $l == overrun { send \"o\"; } $t = call truncated($l); \
            if $t { send \"t\"; } $r = call received($l); send $r; \
            $n = expect 0x[65]; send $n;";
        let r = run(script, vec![Some(b"abcdefz")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"oabcde");
        let r = run(script, vec![Some(b"abz"), Some(b"e")]);
        assert_eq!(r.output, b"abze", "{:?}", r.result);
        // So with a max no match is cut short, even anchored with ^
        let r = run(
            "$l = expect max 2 ^ \"abc\"; if $l == overrun { send \"o\"; }",
            vec![Some(b"abc")],
        );
        assert_eq!(r.output, b"o", "{:?}", r.result);
        assert!(compile("$t = call truncated(\"x\");").is_err());
        assert!(compile("$r = call received();").is_err());
    }

    #[test]
    fn test_names_are_checked() {
        assert!(compile("send $nobody;").is_err());
        assert!(compile("loop { $x = \"a\"; break; } send $x;").is_err());
        assert!(compile("$x = \"a\"; loop { send $x; break; }").is_ok());
        assert!(compile("$p = pattern \"a\"; send $p;").is_err());
        assert!(compile("call no_such_function();").is_err());
        assert!(compile("$c = call crc16_ibm_3740(\"x\");").is_err());
        assert!(compile("$c = call crc16_ibm_3740(\"x\", be);").is_ok());
    }

    #[test]
    fn test_kinds_of_value() {
        let script = "$r = expect ^ \"ab\"; \
            if $r == timeout { send 0x[01]; } \
            else if $r == eof { send 0x[02]; } \
            else if $r == nomatch { $b = call received($r); send 0x[03] $b; } \
            else { send 0x[04] $r; }";
        assert_eq!(run(script, vec![None]).output, vec![1]);
        assert_eq!(run(script, vec![]).output, vec![2]);
        assert_eq!(run(script, vec![Some(b"ax")]).output, b"\x03a");
        assert_eq!(run(script, vec![Some(b"ab")]).output, b"\x04ab");
    }

    #[test]
    fn test_assigned_match() {
        let script = "$m = match { try($s) ^ 0x[10:f0] . { send 0x[aa] $s; } \
            otherwise { send 0x[cc]; } } \
            if $m == nomatch { send 0x[dd]; } else if $m == timeout { send 0x[ee]; }";
        let r = run(script, vec![Some(&[0x12, 0x34])]);
        assert_eq!(r.output, vec![0xaa, 0x12, 0x34]);
        // otherwise runs for nomatch, then the value is nomatch
        let r = run(script, vec![Some(&[0x55])]);
        assert_eq!(r.output, vec![0xcc, 0xdd]);
        // a timeout doesn't run otherwise
        let r = run(script, vec![None]);
        assert_eq!(r.output, vec![0xee]);
    }

    #[test]
    fn test_crc_calls() {
        let r = run(
            "$c = call crc16_ibm_3740(\"123456789\", be); send $c;",
            vec![],
        );
        assert_eq!(r.output, vec![0x29, 0xb1]);
        let r = run(
            "crc mine { width 16; polynomial 0x1021; init 0xffff; \
             reflect_data false; reflect_remainder false; final_xor 0; } \
             $c = call mine(\"123456789\", le); send $c;",
            vec![],
        );
        assert_eq!(r.output, vec![0xb1, 0x29]);
        // A CRC can't take a built-in's name, and needs every parameter
        assert!(compile(
            "crc received { width 8; polynomial 7; init 0; \
            reflect_data false; reflect_remainder false; final_xor 0; }"
        )
        .is_err());
        assert!(compile("crc short { width 8; }").is_err());
    }

    #[test]
    fn test_names_in_patterns() {
        let r = run(
            "$p = pattern \"a\" | \"b\"; $x = \"c\"; expect $p $x; send 0x[01];",
            vec![Some(b"bc")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![1]);
        // A pattern is reused; another one needs another name, as binding
        // a name twice in a block is an error
        let r = run(
            "$p = pattern \"a\"; expect $p; expect $p; $q = pattern \"b\"; \
             expect $q; send 0x[01];",
            vec![Some(b"aab")],
        );
        assert_eq!(r.output, vec![1]);
        assert!(compile("$p = pattern \"a\"; $p = pattern \"b\";").is_err());
    }

    #[test]
    fn test_loop_values() {
        let r = run("$v = loop { break \"done\"; } send $v;", vec![]);
        assert_eq!(r.output, b"done");
        assert!(compile("$v = loop { break; }").is_err());
        assert!(compile("loop { break \"x\"; }").is_err());
    }

    #[test]
    fn test_config_get_and_settings() {
        // run() gives no timeout and three reads
        let r = run(
            "$t = config timeout; $n = config max_retries; \
             if $t == none { if $n == 3 { send 0x[01]; } }",
            vec![],
        );
        assert_eq!(r.output, vec![1]);
        assert!(compile("$x = config nonsense;").is_err());
        let r = run(
            "$u = config user; $h = config host; \
             if $u == 0x[] { send 0x[01]; } if $h == 0x[] { send 0x[02]; } send 0x[03];",
            vec![],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![3]);
        let r = run(
            "config anycase = true; expect \"abc\"; send 0x[01];",
            vec![Some(b"ABC")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        // The old names of the pacing settings are gone
        assert!(compile("config send_slow = 1 0.001;").is_err());
        assert!(compile("config send_human = 1 1 1 0 1;").is_err());
    }

    #[test]
    fn test_within() {
        // within is the command's timeout, and config's is used again
        // after it
        let r = run(
            "config timeout = 7; expect within 0.5 \"a\"; expect \"b\";",
            vec![Some(b"a"), Some(b"b")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        let secs: Vec<f64> = r
            .timeouts
            .iter()
            .map(|t| t.unwrap().as_secs_f64())
            .collect();
        assert!(secs[0] <= 0.5 && secs[0] > 0.4, "{:?}", secs);
        assert!(secs[1] > 6.9, "{:?}", secs);
        let r = run(
            "match within 2 { try($_) \"a\" { send 0x[01]; } } \
             $x = match within 3 peek { try($_) \"b\" { } }",
            vec![Some(b"a"), Some(b"b")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert!(r.timeouts[0].unwrap().as_secs_f64() > 1.9);
        assert!(r.timeouts[1].unwrap().as_secs_f64() > 2.9);
        for bad in [
            "expect within 0 \"a\";",
            "expect within -1 \"a\";",
            "expect within \"a\";",
            "expect within 1 within 2 \"a\";",
            "expect peek peek \"a\";",
            "expect within 1 continue;",
        ] {
            assert!(compile(bad).is_err(), "{}", bad);
        }
        assert_eq!(
            compile("expect peek within 1.5 \"a\";")
                .unwrap()
                .to_string(),
            "expect within 1.5 peek 0x[61];"
        );
    }

    #[test]
    fn test_peek() {
        // What peek matched is seen again by the next command, and what
        // came after it too
        let r = run(
            "expect peek \"ab\"; expect \"abc\"; send 0x[01];",
            vec![Some(b"abc")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![1]);
        // A match that spans reads is put back whole
        let r = run(
            "expect peek \"abcd\"; $x = expect \"abcdef\"; send $x;",
            vec![Some(b"ab"), Some(b"cd"), Some(b"ef")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"abcdef");
        // In a match, the winner's match is left, and an assigned one
        // still gives it as its value
        let r = run(
            "$m = match peek { try($_) \"x\" { } try($_) \"ab\" { } } \
             send $m; expect \"ab\"; send 0x[01];",
            vec![Some(b"ab")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"ab\x01");
        // Nothing matched leaves nothing to give back, and the input is
        // left as without peek
        let r = run(
            "match peek { try($_) ^ \"x\" { } otherwise { send 0x[02]; } } \
             expect \"ay\"; send 0x[01];",
            vec![Some(b"ay")],
        );
        assert_eq!(r.output, vec![2, 1], "{:?}", r.result);
        // What peek keeps must be bounded, as a capture must
        assert!(compile("expect peek .*? \"$ \";").is_err());
        assert!(compile("expect peek max unbounded .*? \"$ \";").is_ok());
        assert!(compile("match peek { try($_) .* { } }").is_err());
        assert!(compile("match peek max unbounded { try($_) .* { } }").is_ok());
        assert!(compile("expect peek .{0,200}? \"$ \";").is_ok());
    }

    #[test]
    fn test_clause_names() {
        // A clause's name holds what came, of its kind
        let r = run(
            "match { try($_) .*? \"zz\" { } timeout($t) { \
                 $g = call received($t); send $g; if $t == timeout { send 0x[01]; } } }",
            vec![Some(b"ab"), None],
        );
        assert_eq!(r.output, b"ab\x01", "{:?}", r.result);
        let r = run(
            "match { try($_) .*? \"zz\" { } eof($e) { $g = call received($e); send $g; } }",
            vec![Some(b"ab")],
        );
        assert_eq!(r.output, b"ab", "{:?}", r.result);
        let r = run(
            "match { try($_) ^ \"ab\" { } otherwise($n) { $g = call received($n); \
                 send 0x[01] $g; } }",
            vec![Some(b"ax")],
        );
        assert_eq!(r.output, b"\x01a", "{:?}", r.result);
        // An assigned match's name is seen in its clauses
        let r = run(
            "$r = match { try($_) .*? \"zz\" { } timeout { $g = call received($r); \
                 send $g; } }",
            vec![Some(b"ab"), None],
        );
        assert_eq!(r.output, b"ab", "{:?}", r.result);
        // But not in its patterns, which see the name bound before it
        let r = run(
            "$r = \"a\"; $r = match { try($_) $r { send $r; } }",
            vec![Some(b"a")],
        );
        assert_eq!(r.output, b"a", "{:?}", r.result);
        let text =
            "match { try($_) 0x[78] {} timeout($t) {} eof {} otherwise($n) {} }";
        assert_eq!(compile(text).unwrap().to_string(), text);
        // The name is in parentheses, as a Rust match arm takes apart an
        // enum variant
        assert!(compile("match { try($_) \"x\" {} timeout $t {} }").is_err());
        // Every try names what it matched, so a group can follow the name
        assert!(compile("match { try \"x\" {} }").is_err());
        assert!(compile("match { try $x = \"x\" {} }").is_err());
        let r = run(
            "match { try($c) ( \"ok\" | \"OK\" ) { send $c; } }",
            vec![Some(b"..OK")],
        );
        assert_eq!(r.output, b"OK", "{:?}", r.result);
        assert_eq!(
            compile("expect_after { eof($e) {} }").unwrap().to_string(),
            "expect_after { eof($e) {} }"
        );
    }

    #[test]
    fn test_match_timeout_eof() {
        // A timeout runs timeout, the end of the input eof, and otherwise
        // what neither has a clause for
        let script = "match { try($_) ^ \"a\" { send 0x[01]; } \
            timeout { send 0x[0f]; } eof { send 0x[0e]; } otherwise { send 0x[00]; } }";
        assert_eq!(run(script, vec![None, None, None]).output, vec![0x0f]);
        assert_eq!(run(script, vec![]).output, vec![0x0e]);
        assert_eq!(run(script, vec![Some(b"x")]).output, vec![0]);
        assert_eq!(run(script, vec![Some(b"a")]).output, vec![1]);
        // Without its own clause, otherwise runs for a timeout, as before
        let script = "match { try($_) \"a\" { } eof { send 0x[0e]; } \
            otherwise { send 0x[00]; } }";
        assert_eq!(run(script, vec![None, None, None]).output, vec![0]);
        // Any order; expect continue works in them, as in otherwise
        let script = "match { try($_) \"ok\" { send 0x[01]; } \
            eof { send 0x[0e]; } timeout { send 0x[0d]; expect continue; } }";
        let r = run(script, vec![None, Some(b"ok")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0x0d, 1]);
        // The match's own clause comes before expect_after's
        let script = "expect_after { timeout { send 0x[0a]; } } \
            match { try($_) \"a\" { } timeout { send 0x[0f]; } }";
        assert_eq!(run(script, vec![None, None, None]).output, vec![0x0f]);
        // An assigned match runs its clause, and its value is still the
        // timeout or eof
        let script = "$m = match { try($_) \"a\" { } eof { send 0x[0e]; } } \
            if $m == eof { send 0x[01]; }";
        assert_eq!(run(script, vec![]).output, vec![0x0e, 1]);
        for bad in [
            "match { try($_) \"a\" { } timeout { } timeout { } }",
            "match { try($_) \"a\" { } eof { } eof { } }",
            "match { try($_) \"a\" { } otherwise { } otherwise { } }",
            "match { timeout { } }",
            "match { try($_) \"a\" { } timeout { } try($_) \"b\" { } }",
        ] {
            assert!(compile(bad).is_err(), "{}", bad);
        }
        assert_eq!(
            compile(
                "match { try($_) \"a\" { } otherwise { } eof { } timeout { } }"
            )
            .unwrap()
            .to_string(),
            "match { try($_) 0x[61] {} timeout {} eof {} otherwise {} }"
        );
    }

    #[test]
    fn test_mem_alloc() {
        let app = |args: &[&str]| {
            let mut all = vec!["expectb"];
            all.extend_from_slice(args);
            super::expectb_app_from_args(all)
        };
        // A script that allocates nothing runs, checked, on a file
        let r = app(&[
            "--mem-alloc=parsing-only",
            "-c",
            "send \"hi\"; if 0x[01] == 0x[01] { memory; } loop { break; } \
             $t = call timestamp(); if ($t 0x[01]) != $t { send $t; }",
            "file",
            "/dev/null",
            "/dev/null",
        ]);
        assert!(matches!(r, Ok(true)), "{:?}", r);
        // One that would is refused before it runs, and by -n
        for n in [false, true] {
            let mut args = vec!["--mem-alloc=parsing-only"];
            if n {
                args.push("-n");
            }
            args.extend_from_slice(&[
                "-c",
                "$x = expect max unbounded .* \"a\";",
                "file",
                "/dev/null",
                "/dev/null",
            ]);
            let e = app(&args).unwrap_err().to_string();
            assert!(
                e.contains("the assignment to $x at line 1"),
                "{}: {}",
                n,
                e
            );
        }
        // Under any, the same script runs
        let r = app(&["-c", "$x = \"a\";", "file", "/dev/null", "/dev/null"]);
        assert!(matches!(r, Ok(true)), "{:?}", r);
        let r = app(&["--mem-alloc=never", "-c", "", "file", "/dev/null"]);
        assert!(r.is_err());
        assert_eq!(compile("memory;").unwrap().to_string(), "memory;");
    }

    #[test]
    fn test_assignments_without_allocating() {
        // Assignments and captures, checked under parsing-only, on a file
        let dir =
            TestDir::new(format!("expectb-assign-{}", std::process::id()));
        let input = dir.join("in");
        let output = dir.join("out");
        std::fs::write(&input, "hello\ny\n").unwrap();
        let script = "$t = config timeout; $a = \"ab\"; $b = $a 0x[2c] $a; \
            $l = expect .{0,10}? 0x[0a]; \
            $m = match { try($_) \"x\" { } try($y) \"y\" 0x[0a] { send $y; } } \
            $e = expect within 0.1 \"zz\"; \
            if $e == eof { send $b; } send $l; send $m;";
        let r = super::expectb_app_from_args(vec![
            "expectb",
            "--mem-alloc=parsing-only",
            "-c",
            script,
            "file",
            input.to_str().unwrap(),
            output.to_str().unwrap(),
        ]);
        assert!(matches!(r, Ok(true)), "{:?}", r);
        assert_eq!(
            std::fs::read(&output).unwrap(),
            b"y\nab,abhello\ny\n".to_vec()
        );
        // A capture with no longest length can't have its buffer made
        let mut wrong = Vec::new();
        compile("$l = expect max unbounded .*? 0x[0a];")
            .unwrap()
            .allocating(&mut wrong);
        assert_eq!(wrong, vec!["the assignment to $l at line 1"]);
    }

    #[test]
    fn test_search_as_expect() {
        // A pattern is searched for; a capture, and an assigned command's
        // value, is the match itself, as expect(1)'s $expect_out(0,string)
        let r = run(
            "match { try($p) \"Password:\" { send $p; } } $x = expect \"ok\"; send $x;",
            vec![Some(b"login\r\nPassword:"), Some(b"...ok")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"Password:ok");
        // What was skipped is consumed with the match, and what follows
        // is left for the next command
        let r = run(
            "expect \"b\"; expect ^ \"c\"; send 0x[01];",
            vec![Some(b"abc")],
        );
        assert_eq!(r.output, vec![1], "{:?}", r.result);
        // peek gives back only the match
        let r = run(
            "expect peek \"ab\"; expect ^ \"ab\"; send 0x[01];",
            vec![Some(b"xxab")],
        );
        assert_eq!(r.output, vec![1], "{:?}", r.result);
        // Nothing matching keeps what came, which a timeout's value holds
        let r = run(
            "$x = expect \"zz\"; if $x == timeout { $g = call received($x); send $g; }",
            vec![Some(b"abc"), None],
        );
        assert_eq!(r.output, b"abc", "{:?}", r.result);
        // .*? in front still makes the skipped bytes part of the match
        let r = run("$x = expect .*? \"c\"; send $x;", vec![Some(b"abc")]);
        assert_eq!(r.output, b"abc", "{:?}", r.result);
    }

    #[test]
    fn test_search_without_allocating() {
        // However much comes before a match, a capture of a pattern with a
        // longest match needs only room for it, checked under
        // parsing-only, on a file, with a window far smaller than the scan
        let dir =
            TestDir::new(format!("expectb-search-{}", std::process::id()));
        let input = dir.join("in");
        let output = dir.join("out");
        let mut text = vec![b'.'; 5000];
        text.extend_from_slice(b"Password:");
        std::fs::write(&input, &text).unwrap();
        let r = super::expectb_app_from_args(vec![
            "expectb",
            "--mem-alloc=parsing-only",
            "--match-max=8000",
            "-m",
            "64",
            "-c",
            "config log_user = false; match { try($p) \"Password:\" { \
             $t = call truncated($p); send $p; if !$t { send \"!\"; } } }",
            "file",
            input.to_str().unwrap(),
            output.to_str().unwrap(),
        ]);
        assert!(matches!(r, Ok(true)), "{:?}", r);
        assert_eq!(std::fs::read(&output).unwrap(), b"Password:!".to_vec());
    }

    #[test]
    fn test_truncating_without_allocating() {
        // An overrun beyond --match-max, again and again, allocates
        // nothing, checked under parsing-only, on a file; the byte that
        // overran is left for the next command
        let dir = TestDir::new(format!("expectb-trunc-{}", std::process::id()));
        let input = dir.join("in");
        let output = dir.join("out");
        std::fs::write(&input, "0123456789abcdefghijz\nxy").unwrap();
        let r = super::expectb_app_from_args(vec![
            "expectb",
            "--mem-alloc=parsing-only",
            "--match-max=4",
            "-c",
            "config log_user = false; loop { $k = expect .*? \"z\"; \
             if $k != overrun { send $k; break; } \
             $g = call received($k); send $g \"|\"; } \
             match { try($_) .*? \"q\" { } eof($e) { $g = call received($e); send $g; } }",
            "file",
            input.to_str().unwrap(),
            output.to_str().unwrap(),
        ]);
        assert!(matches!(r, Ok(true)), "{:?}", r);
        assert_eq!(
            std::fs::read(&output).unwrap(),
            b"0123|4567|89ab|cdef|ghij|z\nxy".to_vec()
        );
        // With no default limit, what relies on it is refused
        let e = super::expectb_app_from_args(vec![
            "expectb",
            "--mem-alloc=parsing-only",
            "--match-max=unbounded",
            "-n",
            "-c",
            "$k = expect .*? \"z\";",
            "file",
            "/dev/null",
            "/dev/null",
        ])
        .unwrap_err()
        .to_string();
        assert!(e.contains("line 1 keeps up to the default"), "{}", e);
    }

    #[test]
    fn test_the_rest_without_allocating() {
        // Patterns that use names, expect_before, peek, loop values,
        // calls, comparisons and prints of several pieces, and settings,
        // checked under parsing-only, on a file
        let dir = TestDir::new(format!("expectb-rest-{}", std::process::id()));
        let input = dir.join("in");
        let output = dir.join("out");
        let log = dir.join("log");
        std::fs::write(&input, "hello\nyes\nab\n").unwrap();
        let script = format!(
            "config log_user = false; config log_file = \"{}\"; \
             config log_file = none; \
             $a = \"he\"; $p = pattern $a \"llo\"; \
             expect_before {{ try($_) \"zz\" {{ send \"bad\"; }} }} \
             expect $p 0x[0a]; \
             expect_before {{ }} \
             expect peek \"y\"; $y = expect \"yes\" 0x[0a]; \
             match {{ try($q) $p {{ }} try($_) \"a\" $a? \"b\" 0x[0a] {{ \
                 $r = call received(\"a\" \"b\"); send $r; }} }} \
             $l = loop {{ break $a \"!\"; }} \
             $c = call crc16_ibm_3740($a \"llo\", be); \
             if ($a \"llo\") == \"hello\" {{ send $l; }} \
             $h = config host; $f = config log_file; \
             if $f == none {{ $e = \"\"; eprint text($e $e); \
                 print text($e $e); send_tty text($e) text($e); }} \
             send $y $c;",
            log.display()
        );
        let r = super::expectb_app_from_args(vec![
            "expectb",
            "--mem-alloc=parsing-only",
            "-c",
            &script,
            "file",
            input.to_str().unwrap(),
            output.to_str().unwrap(),
        ]);
        assert!(matches!(r, Ok(true)), "{:?}", r);
        let out = std::fs::read(&output).unwrap();
        // What received() gave, the loop's value, then the line and its
        // two-byte CRC
        assert_eq!(out.len(), 11, "{:?}", out);
        assert_eq!(&out[..9], b"abhe!yes\n");
    }

    #[test]
    fn test_control() {
        assert_eq!(
            compile("control io tty|fd break;").unwrap().to_string(),
            "control io tty|fd break;"
        );
        // Checked against each type's actions when parsed
        for bad in [
            "control io socket break;",
            "control io tty|socket break;",
            "control io serial break;",
            "control io tty|tty break;",
            "control io tty break 1;",
            "control io tty;",
            "control io break;",
            "control tty break;",
            "send break;",
        ] {
            assert!(compile(bad).is_err(), "{}", bad);
        }
        let e = match compile("control io pipe break;") {
            Err(e) => e.to_string(),
            Ok(_) => panic!("break on a pipe compiled"),
        };
        assert!(
            e.contains("the pipe I/O type has no action \"break\""),
            "{}",
            e
        );
        // An I/O object of another type fails before anything runs,
        // naming the line; MockIo has no type
        let r = run("send 0x[01];\ncontrol io tty break;", vec![]);
        let e = r.result.as_ref().unwrap_err().to_string();
        assert!(e.contains("line 2: control io tty break"), "{}", e);
        assert!(e.contains("not tty"), "{}", e);
        assert!(r.output.is_empty());
    }

    #[test]
    fn test_exit_numbers() {
        let r = run("exit 0;", vec![]);
        assert_eq!(r.result.unwrap(), Ending::Exited(ExitStatus::Success));
        let r = run("exit 3;", vec![]);
        assert_eq!(r.result.unwrap(), Ending::Exited(ExitStatus::Failure));
    }

    #[test]
    fn test_env() {
        // HOME is set in any environment cargo runs tests in
        let home = std::env::var("HOME").unwrap();
        let r = run("$h = env \"HOME\"; send $h;", vec![]);
        assert_eq!(r.output, home.as_bytes());
        assert!(compile("$x = env \"EXPECTB_NO_SUCH_VARIABLE_SET\";").is_err());
    }

    #[test]
    fn test_log_file() {
        let dir =
            TestDir::new(format!("expectb-log-test-{}", std::process::id()));
        let log = dir.join("log");
        let script = format!(
            "config log_user = false; config log_all = true; \
             config log_file = \"{}\"; expect \"hi\"; \
             config log_file = none; expect \"x\";",
            log.display()
        );
        let r = run(&script, vec![Some(b"hi"), Some(b"x")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(std::fs::read(&log).unwrap(), b"hi");
    }

    #[test]
    fn test_log_options() {
        let dir =
            TestDir::new(format!("expectb-log-options-{}", std::process::id()));
        let log = dir.join("log");
        std::fs::write(&log, b"old ").unwrap();
        // What is read is logged as log_user shows it, unless log_all;
        // send_log writes to the log alone; the log is appended to
        let script = format!(
            "config log_user = false; config log_file = \"{}\"; \
             expect \"a\"; send_log \"[\" text(0x[41]) \"]\"; \
             config log_all = true; expect \"b\"; config log_file = none;",
            log.display()
        );
        let r = run(&script, vec![Some(b"a"), Some(b"b")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert!(r.output.is_empty());
        assert_eq!(std::fs::read(&log).unwrap(), b"old [A]b");
        // log_append = false empties the file first
        let script = format!(
            "config log_append = false; config log_file = \"{}\"; \
             send_log \"new\"; $a = config log_append; \
             if $a == false {{ send \"y\"; }}",
            log.display()
        );
        let r = run(&script, vec![]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"y");
        assert_eq!(std::fs::read(&log).unwrap(), b"new");
        // With no log, send_log writes nothing, and isn't an error
        let r = run("send_log \"x\";", vec![]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        for script in [
            "config log_append = false;",
            "config log_all = true;",
            "send_log \"x\";",
        ] {
            assert_eq!(compile_to_string(script), script);
        }
    }

    #[test]
    fn test_config_match_max() {
        // config match_max sets the default max of what an expect keeps
        let r = run(
            "config match_max = 3; $m = config match_max; \
             if $m == 3 { send \"y\"; } $x = expect .*? \"z\"; \
             if $x == overrun { $r = call received($x); send $r; }",
            vec![Some(b"abcdez")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"yabc");
        for script in ["config match_max = 10;", "config match_max = none;"] {
            assert_eq!(compile_to_string(script), script);
        }
        for script in [
            "config match_max = 0;",
            "config match_max = 1.5;",
            "config match_max = true;",
        ] {
            assert!(compile(script).is_err(), "{}", script);
        }
        // Memory is sized for the largest, so a none in the script means
        // a default max with no limit
        let cmds =
            compile("config match_max = none; $x = expect .*? \"a\";").unwrap();
        let wrong = cmds.parsing_only_problems(Some(100), Some(100));
        assert!(wrong.iter().any(|w| w.contains("no limit")), "{:?}", wrong);
        let cmds = compile("config match_max = 50; expect \"a\";").unwrap();
        assert!(cmds.parsing_only_problems(Some(100), Some(100)).is_empty());
        assert_eq!(cmds.most_match_max(Some(10)), Some(50));
        assert_eq!(cmds.most_match_max(Some(100)), Some(100));
        assert_eq!(cmds.most_match_max(None), None);
    }

    #[test]
    fn test_procedures() {
        // Calls, before the declaration too; typed parameters and results;
        // return from inside a loop and a match
        let script = "fn greet($who) { send \"hi \" $who 0x[0a]; } \
            call greet(\"ann\"); \
            $d = call double(21); send $d; \
            fn double($n: u16be) -> u16be { return $n * 2; } \
            fn upto($limit: u8) -> u8 { \
                $i: u8 = 0; \
                loop { $i += 1; if $i == $limit { return $i; } } } \
            $u = call upto(3); send $u; \
            fn first() -> bytes { \
                match { try($m) \"ok\" { return $m; } } return \"none\"; } \
            $f = call first(); send $f;";
        let r = run(script, vec![Some(b"ok")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"hi ann\n\x00\x2a\x03ok");
        // A parameter is the procedure's own: changing it leaves the
        // caller's name as it was
        let r = run(
            "$a = \"x\"; fn f($p) { $p = \"y\"; send $p; } call f($a); \
             send $a;",
            vec![],
        );
        assert_eq!(r.output, b"yx");
        // A declaration is written as it was given
        assert_eq!(
            compile("fn f($a: u8, $b) -> u8 { return $a; }")
                .unwrap()
                .to_string(),
            "fn f($a: u8, $b) -> u8 { return $a; }"
        );
    }

    #[test]
    fn test_procedure_errors() {
        let refused = [
            // A body sees its parameters and names, not the script's
            ("$t = 1; fn f() { send $t; } call f();", "$t isn't bound"),
            ("return;", "return is only allowed in a procedure"),
            ("fn f() { break; } call f();", "break isn't in a loop"),
            ("if true { fn f() { } }", "only at the top level"),
            ("fn f($a) { } call f(1, 2);", "f takes 1 argument, not 2"),
            ("fn f($a) { } call f(be);", "f takes values, not words"),
            ("fn f() { } $x = call f();", "f returns nothing"),
            (
                "fn f($a) { if $a == 1 { return; } return 2; } call f(1);",
                "returns nothing elsewhere",
            ),
            (
                "fn f() -> u8 { return; } call f();",
                "its return must give one",
            ),
            ("fn timestamp() { }", "a built-in function"),
            ("fn g() { } fn g() { }", "declared on line 1"),
            (
                "fn f() { match { try($_) \"a\" { } } expect continue; }",
                "expect continue",
            ),
        ];
        for (script, want) in refused {
            match compile(script) {
                Err(e) => {
                    assert!(e.to_string().contains(want), "{}: {}", script, e)
                }
                Ok(_) => panic!("{} compiled", script),
            }
        }
        // A variable given to the script is seen in a body
        let host = [("host", Value::Bytes(b"h".to_vec()))];
        let compiled = super::compile_script(
            "fn f() { send $host; } call f();",
            &CompileOptions::default(),
            &host,
        )
        .unwrap();
        assert_eq!(run_cmds(compiled.cmds, vec![]).output, b"h");
    }

    #[test]
    fn test_recursion() {
        use libexpectb::parse::Recursion;
        let options = |recursion| CompileOptions {
            recursion,
            ..CompileOptions::default()
        };
        // Direct, mutual and three-way recursion are each an error, by
        // default, naming the calls
        for (script, want) in [
            (
                "fn f() { call f(); }",
                "line 1: recursion: f calls itself at line 1; allow it with \
                 --recursion=allow",
            ),
            (
                "fn a() { call b(); }\nfn b() { call a(); }",
                "line 1: recursion: a calls b at line 1, which calls a at \
                 line 2; allow it with --recursion=allow",
            ),
            (
                "fn a() { call b(); }\nfn b() { call c(); }\n\
                 fn c() { call a(); }",
                "line 1: recursion: a calls b at line 1, which calls c at \
                 line 2, which calls a at line 3; allow it with \
                 --recursion=allow",
            ),
        ] {
            let e = compile(script).err().map(|e| e.to_string());
            assert!(e.as_deref().is_some_and(|e| e.contains(want)), "{:?}", e);
        }
        // Allowed, it runs, saving the procedure's names at each call
        let fact = "fn fact($n: u32be) -> u32be { \
                if $n <= 1 { return 1; } \
                $less = call fact($n - 1); return $n * $less; } \
            $r = call fact(10); send $r;";
        let warned =
            super::compile_script(fact, &options(Recursion::Warn), &[])
                .unwrap();
        assert_eq!(
            warned.warnings,
            vec!["line 1: warning: recursion: fact calls itself at line 1"]
        );
        let allowed =
            super::compile_script(fact, &options(Recursion::Allow), &[])
                .unwrap();
        assert!(allowed.warnings.is_empty());
        let r = run_cmds(allowed.cmds, vec![]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, 3_628_800u32.to_be_bytes());
        // Calls nest at most procs::MAX_DEPTH deep, or as deep as the
        // thread's stack has room for, whichever comes first: in a debug
        // build, on a test's thread, the stack does
        let endless = "fn f($n: u32be) { call f($n + 1); } call f(0);";
        let compiled =
            super::compile_script(endless, &options(Recursion::Allow), &[])
                .unwrap();
        let r = run_cmds(compiled.cmds, vec![]);
        let e = r.result.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(
            e.contains("deeper than 1000") || e.contains("--stack-check=false"),
            "{}",
            e
        );
        assert!(super::parse_recursion(Some("maybe")).is_err());
        assert_eq!(super::parse_stack_check(None).ok(), Some(true));
        assert_eq!(super::parse_stack_check(Some("false")).ok(), Some(false));
        assert!(super::parse_stack_check(Some("0")).is_err());
    }

    #[test]
    fn test_procedures_parsing_only() {
        // A script with procedures, and no recursion, runs under the
        // default, --mem-alloc=parsing-only, checked; with recursion
        // allowed, it is refused
        let dir = TestDir::new(format!("expectb-procs-{}", std::process::id()));
        let output = dir.join("out");
        let output = output.to_str().unwrap();
        let script = "fn twice($s) -> bytes { return $s $s; } \
            $a = call twice(\"ab\"); $b = call twice(\"cd\"); send $a $b;";
        let r = super::expectb_app_from_args(vec![
            "expectb",
            "-c",
            script,
            "file",
            "/dev/null",
            output,
        ]);
        assert!(matches!(r, Ok(true)), "{:?}", r);
        assert_eq!(std::fs::read(output).unwrap(), b"ababcdcd");
        let r = super::expectb_app_from_args(vec![
            "expectb",
            "--recursion=allow",
            "-c",
            "fn f($n: u8) { if $n > 0 { call f($n - 1); } } call f(3);",
            "file",
            "/dev/null",
            output,
        ]);
        let e = r.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(e.contains("the procedure f at line 1"), "{}", e);
    }

    #[test]
    fn test_interact_errors() {
        for (script, want) in [
            (
                "interact { input($_) \"a\" .* { } }",
                "an input pattern needs a longest match",
            ),
            ("interact { input($_) ^ \"a\" { } }", "can't start with ^"),
            (
                "$p = pattern \"a\"; interact { output($_) $p { } }",
                "can't use names yet",
            ),
            ("interact peek { }", "doesn't take peek"),
            ("interact { typed($_) \"a\" { } }", "input, output, timeout"),
            (
                "interact { timeout { } timeout { } }",
                "more than one timeout",
            ),
            (
                "interact { input($_) \"a\" { interact; } }",
                "in another interact's clause",
            ),
            (
                "match { try($_) \"a\" { interact { input($_) \"b\" { \
                 expect continue; } } } }",
                "expect continue",
            ),
        ] {
            match compile(script) {
                Err(e) => {
                    assert!(e.to_string().contains(want), "{}: {}", script, e)
                }
                Ok(_) => panic!("{} compiled", script),
            }
        }
        // Written as it was given
        for script in [
            "interact;",
            "interact within (5) { input($k) 0x[7e 2e] { break; } \
             output($_) 0x[6f 6b] { send 0x[79]; } timeout {} \
             eof($e) {} }",
        ] {
            assert_eq!(compile(script).unwrap().to_string(), script);
        }
    }

    #[test]
    fn test_xtce_option() {
        // -x and --xtce read XTCE documents, resolved together, for the
        // script's ${...} names and types
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let icmp = root.join("examples/ping/icmp.xtce");
        let settings = root.join("libexpectb/xtce/expectb.xtce");
        let (icmp, settings) =
            (icmp.to_str().unwrap(), settings.to_str().unwrap());
        let dir =
            TestDir::new(format!("expectb-xtce-option-{}", std::process::id()));
        let output = dir.join("out");
        let output = output.to_str().unwrap();
        let script = "$r: /ICMP/V4/EchoRequest = { Checksum = 0; \
            Identifier = 1; SequenceNumber = 2; \
            Data = 0x[00 01 02 03 04 05 06 07 08 09 0a 0b 0c 0d 0e 0f]; }; \
            send $r;";
        let xtce = format!("--xtce={}", settings);
        let r = super::expectb_app_from_args(vec![
            "expectb",
            "-x",
            icmp,
            &xtce,
            "-c",
            script,
            "file",
            "/dev/null",
            output,
        ]);
        assert!(matches!(r, Ok(true)), "{:?}", r);
        let mut want = vec![8, 0, 0, 0, 0, 1, 0, 2];
        want.extend(0..16u8);
        assert_eq!(std::fs::read(output).unwrap(), want);
        // Without one, an XTCE name is a parse error that says so
        let r = super::expectb_app_from_args(vec![
            "expectb",
            "-n",
            "-c",
            script,
            "file",
            "/dev/null",
            output,
        ]);
        let e = format!("{}", r.unwrap_err());
        assert!(e.contains("no XTCE document was given"), "{}", e);
        // Standard input can't give both the script and a document
        let r = super::expectb_app_from_args(vec![
            "expectb",
            "-x",
            "-",
            "-f",
            "-",
            "file",
            "/dev/null",
            output,
        ]);
        assert!(matches!(r, Err(ExpectbAppError::XtceStdinTwice)), "{:?}", r);
        let r = super::expectb_app_from_args(vec![
            "expectb",
            "-x",
            "-",
            "-c",
            "exit success;",
            "stdio",
        ]);
        assert!(matches!(r, Err(ExpectbAppError::XtceStdinTwice)), "{:?}", r);
        // A document that can't be read, or isn't XTCE, is an error
        let missing = dir.join("missing.xtce");
        let r = super::expectb_app_from_args(vec![
            "expectb",
            "-x",
            missing.to_str().unwrap(),
            "-c",
            "exit success;",
            "file",
            "/dev/null",
            output,
        ]);
        assert!(
            matches!(r, Err(ExpectbAppError::CantReadXtce(_, _))),
            "{:?}",
            r
        );
        let bad = dir.join("bad.xtce");
        std::fs::write(&bad, "not XTCE").unwrap();
        let r = super::expectb_app_from_args(vec![
            "expectb",
            "-x",
            bad.to_str().unwrap(),
            "-c",
            "exit success;",
            "file",
            "/dev/null",
            output,
        ]);
        assert!(matches!(r, Err(ExpectbAppError::BadXtce(_))), "{:?}", r);
    }

    #[test]
    fn test_overrun() {
        // A match takes its overrun clause when more than its max comes
        // with nothing matched, with what came; the byte that overran is
        // left for the next command
        let script = "match max 3 { try($_) .*? \"z\" { send \"m\"; } \
            overrun($o) { $r = call received($o); send \"o\" $r; } \
            otherwise { send \"n\"; } } $n = expect 0x[64]; send $n;";
        let r = run(script, vec![Some(b"abcdz")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"oabcd");
        let r = run(script, vec![Some(b"abz"), Some(b"d")]);
        assert_eq!(r.output, b"md", "{:?}", r.result);
        // With no overrun clause, otherwise runs, as for a timeout
        let r = run(
            "match max 2 { try($_) .*? \"z\" {} otherwise { send \"n\"; } }",
            vec![Some(b"abcz")],
        );
        assert_eq!(r.output, b"n", "{:?}", r.result);
        // A plain expect fails
        let r = run("expect max 2 .*? \"z\";", vec![Some(b"abcz")]);
        assert!(
            matches!(
                r.result,
                Err(ExpectbExecutorError::ExpectOverrun(_, 2, _))
            ),
            "{:?}",
            r.result
        );
        // The default max applies to a pattern that is searched for
        let r = run(
            "config match_max = 2; $x = expect \"z\"; \
             if $x == overrun { send \"o\"; }",
            vec![Some(b"abcz")],
        );
        assert_eq!(r.output, b"o", "{:?}", r.result);
        // expect_before and expect_after may give an overrun clause
        let r = run(
            "expect_before { overrun { send \"b\"; } } \
             expect max 2 .*? \"z\";",
            vec![Some(b"abcz")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"b");
        assert!(compile("match { try($_) \"a\" {} overrun {} overrun {} }")
            .is_err());
        assert!(compile("expect_after { overrun {} overrun {} }").is_err());
        for script in [
            "match max 3 { try($_) 0x[61] {} overrun($o) {} }",
            "expect_before { overrun { exit failure; } }",
            "if $x == overrun { exit failure; }",
        ] {
            let script = format!("$x = 0x[00]; {}", script);
            assert_eq!(compile_to_string(&script), script);
        }
    }

    #[test]
    fn test_on_exit() {
        // on_exit's commands run when the script ends, however it ends
        let r = run("on_exit { send \"bye\"; } send \"hi\";", vec![]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"hibye");
        let r = run("on_exit { send \"bye\"; } exit failure;", vec![]);
        assert!(
            matches!(r.result, Ok(Ending::Exited(ExitStatus::Failure))),
            "{:?}",
            r.result
        );
        assert_eq!(r.output, b"bye");
        // The last one to run counts, and its exit gives the status
        let r = run(
            "on_exit { send \"1\"; } on_exit { send \"2\"; exit success; } \
             exit failure;",
            vec![],
        );
        assert!(
            matches!(r.result, Ok(Ending::Exited(ExitStatus::Success))),
            "{:?}",
            r.result
        );
        assert_eq!(r.output, b"2");
        // One not reached isn't run
        let r = run("if false { on_exit { send \"x\"; } }", vec![]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert!(r.output.is_empty());
        // A failure still runs it, and stays the error
        let r = run(
            "on_exit { send \"bye\"; exit success; } expect \"x\";",
            vec![None],
        );
        assert!(r.result.is_err(), "{:?}", r.result);
        assert_eq!(r.output, b"bye");
        assert_eq!(
            compile_to_string("on_exit { send \"a\"; }"),
            "on_exit { send 0x[61]; }"
        );
    }

    #[test]
    fn test_new_syntax_displays() {
        for script in [
            "$x = 0x[01] \"ab\" $y;",
            "if $a == timeout { send 0x[01]; } else { send 0x[02]; }",
            "println \"seq \" $s text($t);",
            "send_tty \"done\";",
            "$p = expect_tty;",
            "$p = expect_tty_secret \"Password: \";",
            "$c = call crc16_ibm_3740($b, be);",
            "$v = loop { break $w; }",
            "$p = pattern ( 0x[61] | 0x[62] ) $;",
            "match { try($m) 0x[01] {} }",
        ] {
            let cmds = compile_to_string_unresolved(script);
            assert!(!cmds.is_empty(), "{}", script);
        }
    }

    #[test]
    fn test_expect_continue() {
        // Each "busy" line continues the match, until "ok"
        let script =
            "match { try($_) \"busy\" 0x[0a] { send 0x[01]; expect continue; } \
            try($_) \"ok\" 0x[0a] { send 0x[02]; } }";
        let r = run(script, vec![Some(b"busy\nbusy\nok\n")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![1, 1, 2]);
        // In otherwise, as expect(1)'s timeout {exp_continue} does
        let script = "match { try($_) \"ok\" { send 0x[02]; } \
            otherwise { send 0x[0d]; expect continue; } }";
        let r = run(script, vec![None, None, Some(b"ok")]);
        assert_eq!(r.output, vec![0x0d, 0x0d, 2]);
        assert!(compile("expect continue;").is_err());
        // expect(1)'s spelling isn't expectb's, and it isn't a value
        assert!(compile("match { try($_) 0x[01] { exp_continue; } }").is_err());
        assert!(
            compile("match { try($_) 0x[01] { $x = expect continue; } }")
                .is_err()
        );
        assert!(compile("loop { expect continue; }").is_err());
        assert!(compile(
            "match { try($_) 0x[01] { loop { expect continue; } } }"
        )
        .is_ok());
        // Keeping the timer is a setting, not part of expect continue
        assert!(compile(
            "match { try($_) 0x[01] { expect continue continue_timer; } }"
        )
        .is_err());
        let script = "$c = config continue_timer; if $c { send 0x[ff]; } \
            config continue_timer = true; $c = config continue_timer; \
            if $c { send 0x[01]; } \
            match { try($_) \"ok\" { send 0x[02]; } \
            otherwise { send 0x[0d]; expect continue; } }";
        let r = run(script, vec![None, Some(b"ok")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![1, 0x0d, 2]);
    }

    #[test]
    fn test_expect_before_and_after() {
        // expect_before's try wins over the expect's own, and its eof
        // handler runs for an expect that sees the end of the input
        let script = "expect_before { try($_) \"BUSY\" { send 0x[bb]; } \
            eof { send 0x[ee]; } } expect \"BUSY\"; expect \"x\";";
        let r = run(script, vec![Some(b"BUSY")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xbb, 0xee]);
        // expect_after's try is used only when nothing else matches
        let script = "expect_after { try($_) \"ERR\" { send 0x[ee]; } } \
            expect \"OK\"; expect \"ERR\"; send 0x[01];";
        let r = run(script, vec![Some(b"OKERR")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![1]);
        let r = run(script, vec![Some(b"ERR")]);
        assert_eq!(r.output, vec![0xee]);
        // Order on a timeout: expect_before's, then otherwise, then
        // expect_after's, as expect(1) has it
        let both = "expect_before { timeout { send 0x[01]; } } \
            expect_after { timeout { send 0x[03]; } }";
        let r = run(
            &format!(
                "{} match {{ try($_) \"x\" {{}} otherwise {{ send 0x[02]; }} }}",
                both
            ),
            vec![None],
        );
        assert_eq!(r.output, vec![1]);
        let r = run(
            "expect_after { timeout { send 0x[03]; } } \
             match { try($_) \"x\" {} otherwise { send 0x[02]; } }",
            vec![None],
        );
        assert_eq!(r.output, vec![2]);
        let r = run(
            "expect_after { timeout { send 0x[03]; } } expect \"x\";",
            vec![None],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![3]);
        // An empty block clears it, so the expect fails again
        let r = run(
            "expect_after { timeout { send 0x[03]; } } expect_after {} expect \"x\";",
            vec![None],
        );
        assert!(r.result.is_err());
        // An assigned command ignores them
        let r = run(
            "expect_before { timeout { send 0x[01]; } } $x = expect \"a\"; \
             if $x == timeout { send 0x[02]; }",
            vec![None],
        );
        assert_eq!(r.output, vec![2]);
        assert!(compile("expect_before { timeout {} timeout {} }").is_err());
        // A clause's name gives what the command it is added to took in
        let r = run(
            "expect_after { eof($e) { $got = call received($e); send 0x[ee] $got; } } \
             expect \"abc\";",
            vec![Some(b"ab")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"\xeeab");
    }

    #[test]
    fn test_if_not_equal() {
        // != is true when the values differ, and else if follows it
        let script = "$a = \"x\"; \
            if $a != \"y\" { send 0x[01]; } else { send 0x[ff]; } \
            if $a != \"x\" { send 0x[ff]; } else if $a == \"x\" { send 0x[02]; } \
            if 0x[00] != 0x[00] { send 0x[ff]; } else { send 0x[03]; }";
        let r = run(script, vec![]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![1, 2, 3]);
    }

    #[test]
    fn test_vars() {
        // --var gives the script variables, which it may read, not change
        let app = super::parse_cmdline(&[
            "expectb", "--var", "host=h1", "--var", "$n=a=b", "-c", "", "stdio",
        ]);
        let variables = super::parse_vars(app.values_of("VAR")).unwrap();
        assert_eq!(
            variables,
            vec![
                ("host", Value::Bytes(b"h1".to_vec())),
                ("$n", Value::Bytes(b"a=b".to_vec())),
            ]
        );
        let options = CompileOptions::default();
        let compiled =
            super::compile_script("send $host $n;", &options, &variables)
                .unwrap();
        assert!(compiled.warnings.is_empty());
        let r = run_cmds(compiled.cmds, vec![]);
        assert_eq!(r.output, b"h1a=b");
        let e = super::compile_script("$host = \"h2\";", &options, &variables)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(e.contains("$host is a variable given"), "{}", e);

        assert!(super::parse_vars(
            super::parse_cmdline(&["expectb", "--var", "x", "-c", "", "s"])
                .values_of("VAR")
        )
        .is_err());
        let bad = [("1x", Value::NoneValue)];
        assert!(super::compile_script("", &options, &bad).is_err());

        // The script's arguments aren't built in: argv is a word
        assert!(compile("send argv(0);").is_err());
        assert!(compile("if argc == 0 { }").is_err());
        let r = run("$argv = \"own\"; send $argv;", vec![]);
        assert_eq!(r.output, b"own");
    }

    #[test]
    fn test_exit_ends_the_run() {
        // exit ends the run with its status, and runs nothing after it
        let r = run("send 0x[aa]; exit failure; send 0x[bb];", vec![]);
        assert_eq!(r.result.unwrap(), Ending::Exited(ExitStatus::Failure));
        assert_eq!(r.output, vec![0xaa]);
        let r = run("exit success;", vec![]);
        assert!(r.result.unwrap().success());
        let r = run("send 0x[aa];", vec![]);
        assert_eq!(r.result.unwrap(), Ending::Completed);
    }

    #[test]
    fn test_config_max_retries() {
        // Four reads are more than the three run() allows, until config
        // lifts the limit
        let chunks =
            || vec![Some(&b"a"[..]), Some(b"b"), Some(b"c"), Some(b"d")];
        let r = run("expect \"abcd\";", chunks());
        assert!(r.result.is_err(), "{:?}", r.result);
        let r = run(
            "config max_retries = none; expect \"abcd\"; send 0x[aa];",
            chunks(),
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xaa]);
        let r = run("config max_retries = 2; expect \"abc\";", chunks());
        assert!(r.result.is_err(), "{:?}", r.result);
    }

    #[test]
    fn test_config_parse() {
        assert_eq!(
            compile_to_string(
                "config timeout = 2.5; config timeout = none;\n\
                 config max_retries = 7; config log_user = false;\n\
                 expect \"$ \" $;"
            ),
            "config timeout = 2.5; config timeout = none; \
             config max_retries = 7; config log_user = false; \
             expect 0x[24 20] $;"
        );
        for bad in [
            "config timeout = 0;",
            "config timeout = -1;",
            "config max_retries = 1.5;",
            "config log_user = 2;",
            "config log_user = none;",
            "config bogus = 1;",
            "config timeout 1;",
            "send $x;",
        ] {
            assert!(compile(bad).is_err(), "{} compiled", bad);
        }
    }

    #[test]
    fn test_execute_expect_split_input() {
        let r = run("expect 0x[48 69];", vec![Some(b"H"), Some(b"i")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.reads, 2);
    }

    #[test]
    fn test_execute_expect_leftover_input() {
        // One read supplies the data for both expects
        let r = run(
            "expect 0x[01]; expect 0x[02]; send 0x[aa];",
            vec![Some(&[1, 2])],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.reads, 1);
        assert_eq!(r.output, vec![0xaa]);
    }

    #[test]
    fn test_execute_expect_mask() {
        let r = run("expect 0x[41:f0] \"B\";", vec![Some(&[0x4f, 0x42])]);
        assert!(r.result.is_ok(), "{:?}", r.result);
    }

    #[test]
    fn test_execute_expect_mismatch() {
        // Only a pattern anchored with ^ can fail before the input ends,
        // as in expect(1); one searched for waits for more
        let r = run("expect ^ 0x[48 69]; send 0x[aa];", vec![Some(b"Hx")]);
        match r.result {
            Err(ExpectbExecutorError::ExpectMismatch(expected, received)) => {
                assert_eq!(expected, "^ 0x[48 69]");
                assert_eq!(received, b"Hx".to_vec());
            }
            other => panic!("expected a mismatch, got {:?}", other),
        }
        assert!(r.output.is_empty());
    }

    #[test]
    fn test_execute_expect_timeout() {
        let r = run("expect 0x[48 69];", vec![Some(b"H"), None]);
        match r.result {
            Err(ExpectbExecutorError::ExpectTimeout(expected, received)) => {
                assert_eq!(expected, "0x[48 69]");
                assert_eq!(received, b"H".to_vec());
            }
            other => panic!("expected a timeout, got {:?}", other),
        }
    }

    #[test]
    fn test_execute_expect_max_retries() {
        // Each read returns one byte, and only 3 reads are allowed
        let r = run(
            "expect 0x[01 02 03 04];",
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
    fn test_execute_match_first_try_wins() {
        // [01] has matched by the end of the first read, so it wins, as
        // in expect(1), and 02 is left for the next command
        let script = "match { try($_) 0x[01] { send 0x[aa]; } \
            try($_) 0x[01 02] { send 0x[bb]; } } expect 0x[02];";
        let r = run(script, vec![Some(&[1]), Some(&[2])]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xaa]);
        assert_eq!(r.reads, 2);

        // In one read, both match, and the first listed wins, however
        // long the other's match
        let r = run(script, vec![Some(&[1, 2])]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xaa]);
        let script = "match { try($_) 0x[01 02] { send 0x[bb]; } \
            try($_) 0x[01] { send 0x[aa]; } }";
        let r = run(script, vec![Some(&[1, 2])]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xbb]);
    }

    #[test]
    fn test_execute_match_prompt_without_timeout() {
        // The first try matches the prompt at the end of the read, while
        // the second is still looking; the match decides at once rather
        // than waiting for the timeout, which run() would report as a
        // third read
        let script = "match { try($_) .*? \"Password:\" { send 0x[aa]; } \
            try($_) .*? \"incorrect\" { send 0x[bb]; } }";
        let r = run(script, vec![Some(b"Password: ")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xaa]);
        assert_eq!(r.reads, 1);
    }

    #[test]
    fn test_execute_greedy_takes_the_read() {
        // A greedy repetition stops at the end of the read, as a greedy
        // regular expression takes all of expect(1)'s buffer
        let r = run(
            "expect .* 0x[0d 0a]; send 0x[aa];",
            vec![Some(b"a\r\nb\r\n"), Some(b"c\r\n")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xaa]);
        assert_eq!(r.reads, 1);
    }

    #[test]
    fn test_execute_match_shorter_on_timeout() {
        let script = "match { try($_) 0x[01] { send 0x[aa]; } \
            try($_) 0x[01 02] { send 0x[bb]; } }";
        let r = run(script, vec![Some(&[1]), None]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xaa]);
    }

    #[test]
    fn test_execute_match_otherwise() {
        let script = "match { try($_) 0x[01] { send 0x[aa]; } \
            otherwise { send 0x[cc]; } }";
        let r = run(script, vec![Some(&[5])]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xcc]);
    }

    #[test]
    fn test_execute_match_consumes_input() {
        // The match consumes 01, leaving 02 for the expect
        let script = "match { try($_) 0x[01] { send 0x[aa]; } } expect 0x[02];";
        let r = run(script, vec![Some(&[1, 2])]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xaa]);
    }

    #[test]
    fn test_byte_bases() {
        // Bytes may be written in hex, decimal or binary, each a byte
        let r = run(
            "send 0d[72 105] 0b[00100001]; expect 0d[48-57]+ 0x[0a]; \
             send 0x[01];",
            vec![Some(b"42\n")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"Hi!\x01");
        assert!(compile("send 0d[256];").is_err());
        assert!(compile("send 0b[100000000];").is_err());
        assert!(compile("send [01];").is_err());
        assert_eq!(
            compile("send 0d[10];").unwrap().to_string(),
            "send 0x[0a];"
        );
    }

    /// The script the expression tests run, and the bytes it sends
    const EXPRESSIONS: (&str, &[u8]) = (
        "$seq: u16be = 0x1234; $n = $seq + 1; send $n; \
         send \"id \" $n + 1 0x[0a]; \
         $b: u8 = 200; send $b - 100; \
         $x = $n as u16le; send $x; \
         $a: [u8; 3] = [1, 2, 3]; send $a; send $a[1..]; \
         $h = 0x[01 02 03 04]; send $h[2..4] as u16be as u32be; \
         if $n > 3 && $b == 200 { send \"y\"; } else { send \"n\"; } \
         $c = 5; $c += 2; if $c == 7 { send \"7\"; } \
         send ($n >> 8) as u8; \
         $s = \"ab\" $h[0..=1]; send $s; \
         if (\"a\" \"b\") == \"ab\" { send \"j\"; } \
         $f: f32be = 1.5; send $f; \
         send call crc16_ibm_3740(\"123456789\", be); \
         if call crc16_ibm_3740(\"1\", be) != 0x[00 00] { send \"c\"; } \
         $i: i8 = 5; send $i -1; send $i (-1 as i8); \
         $l = 3; $l <<= 2; if $l == 12 || call missing_never_called() { \
             send 0b1010_1010 as u8; } \
         println \"n = \" $n + 1 \", a = \" $a;",
        b"\x12\x35id \x12\x36\x0a\x64\x35\x12\x01\x02\x03\x02\x03\
          \x00\x00\x03\x04y7\x12ab\x01\x02j\x3f\xc0\x00\x00\x29\xb1c\
          \x04\x05\xff\xaa",
    );

    #[test]
    fn test_expressions() {
        // The call in the || isn't made, as the left side decides it, so
        // a function the table lacks would only fail when parsed
        let script = EXPRESSIONS.0.replace(
            " || call missing_never_called()",
            " || call timestamp() == \"never\"",
        );
        let r = run(&script, vec![]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, EXPRESSIONS.1);
        // A call on the right of && or || is made only when the left side
        // doesn't decide: this one fails if it is made
        let failing = "call crc16_ibm_3740(\"1\", sideways) == 0x[]";
        let r = run(
            &format!(
                "if true || {f} {{ send \"t\"; }} \
                 if false && {f} {{ }} send \"f\";",
                f = failing
            ),
            vec![],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"tf");
        let r = run(&format!("if false || {} {{ }}", failing), vec![]);
        assert!(format!("{:?}", r.result).contains("be or le"));
    }

    #[test]
    fn test_expressions_without_allocating() {
        let dir = TestDir::new(format!("expectb-expr-{}", std::process::id()));
        let output = dir.join("out");
        let script = EXPRESSIONS
            .0
            .replace(" || call missing_never_called()", "")
            .replace("println \"n = \" $n + 1 \", a = \" $a;", "");
        let r = super::expectb_app_from_args(vec![
            "expectb",
            "--mem-alloc=parsing-only",
            "-c",
            &script,
            "file",
            "/dev/null",
            output.to_str().unwrap(),
        ]);
        assert!(matches!(r, Ok(true)), "{:?}", r);
        assert_eq!(std::fs::read(&output).unwrap(), EXPRESSIONS.1);
    }

    #[test]
    fn test_assignment_updates() {
        // An assignment updates the binding in scope, so a loop can count
        let r = run(
            "$i = 0; $l = loop { $i += 1; if $i == 3 { break $i; } } \
             send $l as u8;",
            vec![],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"\x03");
        // and what an inner block sets is seen after it
        let r = run("$x = \"a\"; if true { $x = \"b\"; } send $x;", vec![]);
        assert_eq!(r.output, b"b");
        // A type after : binds the name anew, until the block ends
        let r = run(
            "$x = \"a\"; if true { $x: bytes = \"b\"; send $x; } send $x;",
            vec![],
        );
        assert_eq!(r.output, b"ba");
        // A name declared with a type keeps it
        let r = run("$n: u8 = 1; $n = 255; send $n;", vec![]);
        assert_eq!(r.output, b"\xff");
        let r = run("$n: u8 = 1; $n = 256;", vec![]);
        assert!(format!("{:?}", r.result).contains("doesn't fit in a u8"));
        assert!(parse_error("$n: u8 = 1; $n = \"a\";")
            .contains("can't be given the type u8"));
    }

    #[test]
    fn test_updated_sizes_settle() {
        let app = |script: &str| {
            super::expectb_app_from_args(vec![
                "expectb",
                "--mem-alloc=parsing-only",
                "-c",
                script,
                "file",
                "/dev/null",
                "/dev/null",
            ])
        };
        // The send is sized for the longest $x holds, though the
        // assignment that widens it comes after it
        let r =
            app("$x = \"\"; $i = 0; loop { send $x; $x = \"abc\"; $i += 1; \
             if $i == 2 { break; } }");
        assert!(matches!(r, Ok(true)), "{:?}", r);
        // A name a loop joins more to each time has no limit, so it can't
        // keep to parsing-only
        let r = app(
            "$x = \"a\"; $i = 0; loop { $x = $x \"a\"; send $x; $i += 1; \
             if $i == 2 { break; } }",
        );
        assert!(r.is_err(), "{:?}", r);
        let r = run(
            "$x = \"a\"; $i = 0; loop { $x = $x \"a\"; $i += 1; \
             if $i == 3 { break; } } send $x;",
            vec![],
        );
        assert_eq!(r.output, b"aaaa");
    }

    #[test]
    fn test_anycase() {
        // config anycase matches letters in either case, both ways
        for (pattern, input) in
            [("password:", &b"PassWord:"[..]), ("ABC", b"abc")]
        {
            let r = run(
                &format!("config anycase = true; expect \"{}\";", pattern),
                vec![Some(input)],
            );
            assert!(r.result.is_ok(), "{}: {:?}", pattern, r.result);
            let r = run(&format!("expect \"{}\";", pattern), vec![Some(input)]);
            assert!(r.result.is_err(), "{} matched without anycase", pattern);
        }
        // anycase on one expect is for that one alone
        let r = run(
            "expect anycase \"abc\"; expect \"def\"; send 0x[01];",
            vec![Some(b"ABCdef")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![1]);
        let r = run(
            "expect anycase \"abc\"; expect \"def\";",
            vec![Some(b"ABCDEF")],
        );
        assert!(r.result.is_err());
        // Only letters change case: 0x[5b], [, doesn't match {
        let r = run("expect anycase 0x[5b];", vec![Some(b"{")]);
        assert!(r.result.is_err());
        let r = run(
            "match anycase { try($_) \"ok\" { send 0x[01]; } }",
            vec![Some(b"OK")],
        );
        assert_eq!(r.output, vec![1]);
        assert_eq!(
            compile_to_string("expect anycase \"a\";"),
            "expect anycase 0x[61];"
        );
        assert!(parse_error("config nocase = true;").contains("anycase"));
        assert!(parse_error("expect anycase anycase \"a\";").contains("twice"));
        assert!(parse_error("expect sometimes \"a\";").contains("anycase"));
    }

    #[test]
    fn test_send_paced() {
        // config slow and config human are set as XTCE aggregates are, and
        // pace send slow and send human
        let slow = "config slow = { Bytes = 2; Seconds = 0.001; };";
        let human = "config human = { Average = 0.001; WordAverage = 0.002; \
                     Variability = 1; Min = 0; Max = 0.01; };";
        assert_eq!(compile_to_string(slow), slow);
        assert_eq!(compile_to_string(human), human);
        let r = run(
            &format!(
                "{} {} send slow \"abcde\"; $s = \"fg\"; send slow $s; \
                 send human \"hi there\"; send \"!\";",
                slow, human
            ),
            vec![],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"abcdefghi there!");
        assert_eq!(compile_to_string("send slow \"a\";"), "send slow 0x[61];");
        // A member is read back on its own
        let r = run(
            &format!(
                "{} $b = config slow.Bytes; if $b == 2 {{ send \"y\"; }} \
                 $a = config human.Average; if $a == none {{ send \"n\"; }}",
                slow
            ),
            vec![],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"yn");
        // Sending paced with no setting is an error when it runs
        let r = run("send human \"x\";", vec![]);
        assert!(
            format!("{:?}", r.result).contains("needs config human"),
            "{:?}",
            r.result
        );
        for (script, message) in [
            ("config slow = { Bytes = 2; };", "needs Seconds"),
            (
                "config slow = { Bytes = 2; Seconds = 1; Size = 3; };",
                "no member Size",
            ),
            (
                "config slow = { Bytes = 2; Bytes = 3; Seconds = 1; };",
                "twice",
            ),
            ("config slow = { Bytes = 0; Seconds = 1; };", "at least 1"),
            (
                "config slow = { Bytes = 2.5; Seconds = 1; };",
                "whole number",
            ),
            (
                "config slow = { Bytes = 2; Seconds = -1; };",
                "isn't negative",
            ),
            (
                "config human = { Average = 1; WordAverage = 1; \
                 Variability = 0; Min = 0; Max = 1; };",
                "more than 0",
            ),
            (
                "config human = { Average = 1; WordAverage = 1; \
                 Variability = 1; Min = 2; Max = 1; };",
                "at least human.Min",
            ),
            ("config timeout = { Bytes = 1; };", "only slow and human"),
            ("config slow = 1 0.5;", "in braces"),
            ("$x = config slow;", "isn't a value"),
            ("$x = config human.Speed;", "no setting"),
            ("send fast \"x\";", "slow or human"),
        ] {
            let e = parse_error(script);
            assert!(e.contains(message), "{}: {}", script, e);
        }
    }

    #[test]
    fn test_bools_are_true_and_false() {
        // Settings that are on or off take true or false, not 1 or 0
        for setting in ["log_user", "anycase", "continue_timer"] {
            assert!(parse_error(&format!("config {} = 1;", setting))
                .contains("true or false"));
            assert_eq!(
                compile_to_string(&format!("config {} = true;", setting)),
                format!("config {} = true;", setting)
            );
        }
        // and config gives them as bools
        let r = run(
            "config anycase = true; $n = config anycase; if $n { send \"y\"; } \
             $t = call truncated($n); if !$t { send \"n\"; }",
            vec![],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"yn");
        let r = run("$n = config anycase; if $n == 0 { }", vec![]);
        assert!(format!("{:?}", r.result).contains("bool"), "{:?}", r.result);
        // A CRC's reflections are true or false, and its numbers numbers
        let crc = |refin: &str, width: &str| {
            format!(
                "crc c {{ width {}; polynomial 0x1021; init 0xffff; \
                 reflect_data {}; reflect_remainder false; final_xor 0; }}",
                width, refin
            )
        };
        assert!(compile(&crc("false", "16")).is_ok());
        assert!(parse_error(&crc("0", "16")).contains("true or false"));
        assert!(parse_error(&crc("false", "true")).contains("are numbers"));
    }

    #[test]
    fn test_constants_from_variables() {
        // Variables given to the script, as --var gives them, as text,
        // are constants within, max, sleep and repetition counts may use
        let vars = vec![
            ("n", Value::Bytes(b"3".to_vec())),
            ("t", Value::Bytes(b"0.25".to_vec())),
            ("word", Value::Bytes(b"abc".to_vec())),
        ];
        let options = CompileOptions::default();
        let compile = |script: &str| {
            super::compile_script(script, &options, &vars)
                .map(|c| c.cmds)
                .map_err(|e| e.to_string())
        };
        let cmds = compile(
            "expect within ($t * 4.0) max ($n * 100) .{($n)} \"z\"; \
             expect .{($n - 1), ($n)}? \"y\"; send \"ok\"; sleep $t;",
        )
        .unwrap();
        assert!(cmds.to_string().contains(".{3} 0x[7a]"), "{}", cmds);
        let r = run_cmds(cmds, vec![Some(b"abcz"), Some(b"dey")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"ok");
        for (script, want) in [
            ("expect .{($m)};", "isn't known when the script is parsed"),
            (
                "expect .{($word)};",
                "isn't known when the script is parsed",
            ),
            ("expect .{($n), (2)};", "least count is more than its most"),
            ("expect .{($n - 4)};", "a whole number"),
            ("sleep $n - 4;", "isn't negative"),
        ] {
            let message = compile(script).err().unwrap();
            assert!(message.contains(want), "{}: {}", script, message);
        }
    }

    #[test]
    fn test_typed_names_in_patterns() {
        // A typed number, or an array, matches its bytes in its byte order
        let r = run(
            "$n: u16be = 0x1234; $a: [u8; 2] = [5, 6]; \
             expect ^ $n $a; send \"ok\";",
            vec![Some(b"\x12\x34\x05\x06")],
        );
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, b"ok");
        let r = run("$n: u16 = 1; expect $n;", vec![Some(b"\x00\x01")]);
        assert!(format!("{:?}", r.result).contains("no byte order"));
    }

    #[test]
    fn test_expression_errors() {
        // Found when the script is parsed
        let errors = [
            ("$x: u16 = 1; send $x;", "no byte order"),
            ("send 5;", "no size or byte order"),
            ("$a: u8 = 1; $b: u16 = 2; $c = $a + $b;", "same type"),
            ("if 0x[01] { }", "if takes a bool"),
            ("if 1 < 2 < 3 { }", "comparisons can't follow"),
            ("$x: u8 = 1.5;", "can't be given the type u8"),
            ("$x: u8 = 0x[01];", "read bytes as a number"),
            (
                "$x = 0x[01 02] as u32be;",
                "2 bytes can't be read as a u32be",
            ),
            ("$x = 1 + \"a\";", "+ takes numbers, not bytes"),
            ("$x: u16 = 1; $y = -$x;", "doesn't apply to a u16"),
            ("$x = [1, 2.5];", "must have one type"),
            ("$x: u17 = 1;", "isn't a built-in type"),
            ("$x = 1 as u8be;", "isn't a built-in type"),
            ("$x = 1; if $x { }", "if takes a bool"),
            ("$x = true + true;", "doesn't apply to a bool"),
            (
                "expect within (1 + $x) \"a\";",
                "isn't known when the script is parsed",
            ),
            ("$x = expect \"a\"; $y: u8 = expect \"b\";", "gives bytes"),
        ];
        for (script, want) in errors {
            let msg = parse_error(script);
            assert!(msg.contains(want), "{}: {}", script, msg);
        }
        // Found when it runs
        let failures = [
            ("$x: u8 = 256;", "256 doesn't fit in a u8"),
            ("$x: u8 = 255; $y = $x + 1;", "overflow"),
            ("$z = 1 / 0;", "divides by zero"),
            ("$h = 0x[01]; send $h[3];", "out of range"),
            ("$h = 0x[01]; send $h[0..2];", "out of range"),
            ("$x = 1 << 200;", "shifts too far"),
            (
                "$t = call timestamp(); $u = $t as u8;",
                "can't be read as a u8",
            ),
        ];
        for (script, want) in failures {
            let r = run(script, vec![]);
            let msg = format!("{:?}", r.result);
            assert!(msg.contains(want), "{}: {}", script, msg);
        }
    }

    #[test]
    fn test_expressions_display() {
        for script in [
            "$x: u16be = 1 + 2 * 3;",
            "$x = (1 + 2) * 3;",
            "$x = -(1 + 2) as i8;",
            "$x = 1 - (2 - 3);",
            "$x = [1, 2, 3];",
            "$x = 0x[01 02];\n$y = $x[0..1] $x[1..=1] $x[..];",
            "$x = 1;\n$x += 2;",
            "$x: [u8; 2] = [1, 2];\nsend $x (-1 as i8);",
            "if 1 < 2 && !(3 == 4) || true {\n}",
            "$x = 0.5 * 2.0;",
            "$x = call timestamp() == 0x[] || false;",
        ] {
            let once = compile_to_string(script);
            assert_eq!(compile_to_string(&once), once, "{}", script);
        }
        assert_eq!(
            compile_to_string("$x = 1+2*3 as u8;"),
            "$x = 1 + 2 * 3 as u8;"
        );
        assert_eq!(compile_to_string("$x = (1 + 2);"), "$x = 1 + 2;");
    }

    #[test]
    fn test_compile_invalid_byte() {
        match compile("send 0x[01\n 123];") {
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
        let script = "expect 0x[02] ( \"ok\" | 0x[e0:f0] ) .{2} 0x[03]; \
            match { try($_) 0x[10:f0] .*? 0x[0d 0a] { break; } \
            try($_) \"ERR\" 0x[30-39]+ { break; } \
            try($_) 0x[01]{2} { break; } try($_) 0x[01]{2,}? ( . . )* 0x[ff]{0,3} { break; } }";
        let displayed = compile_to_string(script);
        assert_eq!(
            displayed,
            "expect 0x[02] ( 0x[6f 6b] | 0x[e0:f0] ) .{2} 0x[03]; \
            match { try($_) 0x[10:f0] .*? 0x[0d 0a] { break; } \
            try($_) 0x[45 52 52] 0x[30-39]+ { break; } \
            try($_) 0x[01]{2} { break; } try($_) 0x[01]{2,}? ( . . )* 0x[ff]{0,3} { break; } }"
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
                "match { try($_) 0x[01]{2}{ break; } try($_) 0x[02] {3} { break; } }"
            ),
            "match { try($_) 0x[01]{2} { break; } try($_) 0x[02]{3} { break; } }"
        );
    }

    #[test]
    fn test_compile_dot_and_numbers() {
        assert_eq!(compile_to_string("sleep .5;"), "sleep 0.5;");
        // sleep takes a constant: numbers and operators
        assert_eq!(compile_to_string("sleep 2.0 * 0.25;"), "sleep 0.5;");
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
        assert_eq!(compile_to_string("expect;"), "expect 0x[];");
        assert_eq!(
            compile_to_string("expect ( 0x[] | \"a\" );"),
            "expect ( 0x[] | 0x[61] );"
        );
    }

    #[test]
    fn test_compile_invalid_repeats_and_ranges() {
        assert!(parse_error("expect .{3,2};")
            .contains("Invalid repetition \"{3,2}\""));
        assert!(parse_error("expect .{99999999999};")
            .contains("Invalid repetition"));
        assert!(parse_error("expect 0x[39-30];")
            .contains("Invalid byte range 39-30"));
        assert!(parse_error("send 0x[30-39];").contains("Unrecognized token"));
    }

    #[test]
    fn test_execute_lazy_scan() {
        let script = "expect .*? 0x[0d 0a]; expect \"next\";";
        let r = run(script, vec![Some(b"junk\r\nne"), Some(b"xt")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
    }

    #[test]
    fn test_execute_match_alternation() {
        let script = "loop { match { \
            try($_) ^ \"ERR\" 0x[30-39]+ { send 0x[ee]; } \
            try($_) ^ ( \"ok\" | \"OK\" ) { send 0x[aa]; } \
            otherwise { break; } } }";
        let r = run(script, vec![Some(b"OKERR42okERR7x")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xaa, 0xee, 0xaa, 0xee]);
        // Searched for, the first try in the order written wins wherever
        // its match is, as in expect(1), and what it skipped is consumed
        let script = script.replace("^ ", "");
        let r = run(&script, vec![Some(b"OKERR42okERR7x")]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xee, 0xee]);
    }

    #[test]
    fn test_execute_match_leaves_the_rest() {
        // [01] wins, and only it is consumed: 02 05 are left, though the
        // other try looked at 02, as expect(1) leaves what follows a match
        let script = "match { try($_) 0x[01] { send 0x[aa]; } \
            try($_) 0x[01 02 03] { send 0x[bb]; } } expect 0x[02 05];";
        let r = run(script, vec![Some(&[1, 2, 5])]);
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert_eq!(r.output, vec![0xaa]);
    }

    #[test]
    fn test_parse_max_match_memory() {
        use super::parse_max_match_memory;
        assert_eq!(parse_max_match_memory(None).unwrap(), Some(65536));
        assert_eq!(parse_max_match_memory(Some("100")).unwrap(), Some(100));
        assert_eq!(
            parse_max_match_memory(Some("345K")).unwrap(),
            Some(345 * 1024)
        );
        assert_eq!(parse_max_match_memory(Some("2m")).unwrap(), Some(2 << 20));
        assert_eq!(parse_max_match_memory(Some("report")).unwrap(), None);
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
        match super::compile_with_limit(script, Some(64 * 1024)) {
            Err(ExpectbAppError::MatchMemory(msg)) => {
                // 30002 * 12 + 20001 * 24 + 4 + 16 + 256
                assert_eq!(
                    msg,
                    "matching needs 1160348 bytes, more than \
                     --max-match-memory 65536; the largest command is \
                     the expect at line 2, with 20001 instructions"
                );
            }
            Err(e) => panic!("unexpected error {}", e),
            Ok(_) => panic!("expected an error"),
        }
        // Raising the limit to exactly that is enough
        let (_, budget) =
            super::compile_with_limit(script, Some(1160348)).unwrap();
        assert_eq!(budget.bytes(), 1160348);
    }

    #[test]
    fn test_match_memory_typo_is_cheap() {
        // Would be about 4G instructions if compiled
        let script = "expect .{4000000000};";
        assert!(matches!(
            super::compile_with_limit(script, Some(64 * 1024)),
            Err(ExpectbAppError::MatchMemory(_))
        ));
    }

    #[test]
    fn test_match_memory_examples() {
        // The three examples in docs/matching.md
        let mask_sock =
            include_str!("../../examples/mask-sock/mask-sock.expectb");
        let (_, budget) =
            super::compile_with_limit(mask_sock, Some(64 * 1024)).unwrap();
        assert_eq!(budget.bytes(), 800);

        let mut smtp = String::new();
        for _ in 0..20 {
            smtp.push_str("expect \"220 \" .*? 0x[0d 0a];\n");
        }
        for _ in 0..5 {
            smtp.push_str(
                "match { try($_) \"250\" .*? 0x[0d 0a] { break; } \
                 try($_) \"4\" 0x[30-39]{2} .*? 0x[0d 0a] { break; } \
                 try($_) \"5\" 0x[30-39]{2} .*? 0x[0d 0a] { break; } }\n",
            );
        }
        let (_, budget) =
            super::compile_with_limit(&smtp, Some(64 * 1024)).unwrap();
        assert_eq!(budget.bytes(), 5432);

        let mut frames = String::from("match {\n");
        for n in 0..8 {
            frames.push_str(&format!(
                "try($_) 0x[1a cf fc 1d] 0x[{:02x}] .{{1019}} {{ break; }}\n",
                n
            ));
        }
        frames.push_str("}\n");
        for _ in 0..10 {
            frames.push_str("expect 0x[1a cf fc 1d] 0x[00] .{1019};\n");
        }
        assert!(matches!(
            super::compile_with_limit(&frames, Some(64 * 1024)),
            Err(ExpectbAppError::MatchMemory(_))
        ));
        let (_, budget) =
            super::compile_with_limit(&frames, Some(1 << 20)).unwrap();
        assert_eq!(budget.bytes(), 549852);
    }

    #[test]
    fn test_match_memory_report() {
        // "report" has no limit, so a script over the default compiles,
        // and the report says how much it uses
        let mut frames = String::new();
        for _ in 0..10 {
            frames.push_str("expect 0x[1a cf fc 1d] 0x[00] .{1019};\n");
        }
        assert!(matches!(
            super::compile_with_limit(&frames, Some(64 * 1024)),
            Err(ExpectbAppError::MatchMemory(_))
        ));
        let (_, budget) = super::compile_with_limit(&frames, None).unwrap();
        assert!(budget.bytes() > 64 * 1024);
        let report = budget.usage_message();
        assert!(
            report.starts_with(&format!(
                "matching uses {} bytes, with no --max-match-memory limit; ",
                budget.bytes()
            )),
            "{}",
            report
        );
    }

    #[test]
    fn test_print_reserved_characters() {
        for c in ["{", "}", "%"] {
            for cmd in ["print", "println", "eprint", "eprintln"] {
                let script = format!("{} \"ok\" \"a{}b\";", cmd, c);
                let msg = parse_error(&script);
                assert!(
                    msg.contains(&format!(
                        "Line 1: column {}: A lone '{}' is reserved in \
                         print strings",
                        cmd.len() + 8,
                        c
                    )),
                    "{}",
                    msg
                );
            }
        }
        // An odd number of braces leaves one alone
        assert!(parse_error("print \"{{{\";").contains("A lone '{'"));
        // They are still fine in data, where {{ is two bytes and \% is
        // not an escape
        assert_eq!(
            compile_to_string("send \"{%}\"; expect \"{{}}\";"),
            "send 0x[7b 25 7d]; expect 0x[7b 7b 7d 7d];"
        );
        assert!(parse_error("send \"\\%\";").contains("Invalid escape"));
    }

    #[test]
    fn test_print_escapes() {
        // {{, }} and \% print the characters, and display as written
        let script = "println \"{{x}} 50\\% {{{{\";";
        assert_eq!(compile_to_string(script), script);
        assert_eq!(
            compile_to_string("print \"{{\" \"}}\";"),
            "print \"{{}}\";"
        );
    }
}
