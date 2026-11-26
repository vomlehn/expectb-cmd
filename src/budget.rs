//! The matcher's memory budget, kept by the parser.
//!
//! The memory each `expect` and `match` needs is worked out from its
//! patterns by arithmetic, before anything is compiled. A command is only
//! compiled while the script as a whole still fits the limit, so a script
//! that needs too much is rejected without allocating what it asks for,
//! and the error can still give the full amount the script needs.

use crate::lexer::TokLoc;
use libexpectb::cmd::{Cmds, Match, Try};
use libexpectb::matcher::MatchSizing;
use libexpectb::nfa::Program;
use libexpectb::pattern::Pattern;
use std::cell::RefCell;

/// Make a match command from its tries, compiling their patterns only
/// while the script still fits the budget. A script over its limit fails
/// once it has been parsed, so its commands are never executed.
///
/// # Arguments
///
/// * `budget`    - The budget
/// * `loc`       - Where the match starts
/// * `tries`     - The pattern of each try and the commands it executes
/// * `otherwise` - The commands to execute if no try matches, if any
///
/// # Returns
///
/// The command.
pub fn match_cmd(
    budget: &RefCell<Budget>,
    loc: TokLoc,
    tries: Vec<(Pattern, Cmds)>,
    otherwise: Option<Cmds>,
) -> Match {
    let horns: Vec<&Pattern> =
        tries.iter().map(|(pattern, _)| pattern).collect();
    let fits = budget.borrow_mut().admit("match", loc.lineno(), &horns);
    let tries = tries
        .into_iter()
        .map(|(pattern, cmds)| {
            let pattern = if fits { pattern } else { Pattern::empty() };
            Try::new(pattern, cmds)
        })
        .collect();
    Match::new(tries, otherwise)
}

/// The command with the largest program.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Largest {
    /// The command's name, "expect" or "match"
    pub kind: &'static str,
    /// The line it starts on
    pub line: usize,
    /// The number of instructions in its program
    pub insts: u64,
}

/// What the script's matching commands need, against the limit.
#[derive(Debug)]
pub struct Budget {
    /// The most bytes the matcher may use
    limit: u64,
    /// What the commands seen so far need
    sizing: MatchSizing,
    /// The command with the largest program so far
    largest: Option<Largest>,
    /// Warnings about the patterns, one line each
    warnings: Vec<String>,
}

impl Budget {
    /// Make an empty budget.
    ///
    /// # Arguments
    ///
    /// * `limit` - The most bytes the matcher may use
    ///
    /// # Returns
    ///
    /// The budget.
    pub fn new(limit: u64) -> Budget {
        Budget {
            limit,
            sizing: MatchSizing::default(),
            largest: None,
            warnings: Vec::new(),
        }
    }

    /// Account for a command's patterns, warn about any that can only
    /// finish by being cut short, and say whether the script still fits.
    ///
    /// # Arguments
    ///
    /// * `kind`  - The command's name, "expect" or "match"
    /// * `line`  - The line it starts on
    /// * `horns` - Its patterns
    ///
    /// # Returns
    ///
    /// True if the script so far fits the limit, so the command should be
    /// compiled.
    pub fn admit(
        &mut self,
        kind: &'static str,
        line: usize,
        horns: &[&Pattern],
    ) -> bool {
        let insts = Program::size(horns);
        self.sizing
            .combine(&MatchSizing::for_program(insts, horns.len() as u64));
        if self.largest.map_or(true, |largest| insts > largest.insts) {
            self.largest = Some(Largest { kind, line, insts });
        }

        for horn in horns {
            if horn.waits_for_cut_short() {
                self.warnings.push(format!(
                    "line {}: the pattern {} can only finish by being cut \
                     short, by the timeout, the end of the input or \
                     --max-retries; a lazy repetition such as .*? stops at \
                     the first match",
                    line, horn
                ));
            }
        }

        self.fits()
    }

    /// Give the number of bytes the matcher needs.
    ///
    /// # Returns
    ///
    /// The number of bytes.
    pub fn bytes(&self) -> u64 {
        self.sizing.bytes()
    }

    /// Say whether the script fits the limit.
    ///
    /// # Returns
    ///
    /// True if it fits.
    pub fn fits(&self) -> bool {
        self.bytes() <= self.limit
    }

    /// Give the warnings about the patterns.
    ///
    /// # Returns
    ///
    /// The warnings, one line each.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Describe the command with the largest program.
    ///
    /// # Returns
    ///
    /// A phrase such as "the largest command is the match at line 30,
    /// with 8200 instructions", or an empty string if there is no
    /// matching command.
    fn largest_phrase(&self) -> String {
        match self.largest {
            None => String::new(),
            Some(largest) => format!(
                "; the largest command is the {} at line {}, with {} \
                 instructions",
                largest.kind, largest.line, largest.insts
            ),
        }
    }

    /// Describe a script that needs more than the limit.
    ///
    /// # Returns
    ///
    /// The error message.
    pub fn over_message(&self) -> String {
        format!(
            "matching needs {} bytes, more than --max-match-memory {}{}",
            self.bytes(),
            self.limit,
            self.largest_phrase()
        )
    }

    /// Describe how much of the limit a script uses.
    ///
    /// # Returns
    ///
    /// The report.
    pub fn usage_message(&self) -> String {
        format!(
            "matching uses {} bytes of --max-match-memory {}{}",
            self.bytes(),
            self.limit,
            self.largest_phrase()
        )
    }
}
