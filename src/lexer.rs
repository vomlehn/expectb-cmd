// LALRPOP doesn't really support a full lexer so it has to be
// written manually. That's what this is.
//
// FIXME: need to re-read the LALRPOP docs to see if it can
// parse the revised lexical specification.

// FIXME: this is for when this is changed to use regular expressions
//use regex::bytes::*;
use std::fmt;
use std::str::CharIndices;
use thiserror::Error;

//
struct LexerItem<'input> {
    res: Result<(Tok<'input>, TokLoc<'input>), LexicalError<'input>>,
}

pub type ParserItem<'input> =
    Result<(TokLoc<'input>, Tok<'input>, TokLoc<'input>), LexicalError<'input>>;

impl<'input> From<LexerItem<'input>> for ParserItem<'input> {
    fn from(lexer_item: LexerItem<'input>) -> ParserItem<'input> {
        match lexer_item.res {
            Err(e) => Err(e),
            Ok((tok, tok_loc)) => Ok((tok_loc, tok, tok_loc)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tok<'input> {
    Bar(&'input str),
    Break(&'input str),
    Colon(&'input str),
    Comment(&'input str),
    Dash(&'input str),
    Dot(&'input str),
    Eprint(&'input str),
    Eprintln(&'input str),
    Exit(&'input str),
    ExitFailure(&'input str),
    ExitSuccess(&'input str),
    Expect(&'input str),
    HexByte(&'input str),
    HexStringStart(&'input str),
    Id(&'input str),
    Integer(&'input str),
    LBrace(&'input str),
    Loop(&'input str),
    LParen(&'input str),
    Match(&'input str),
    Float(&'input str),
    Otherwise(&'input str),
    Plus(&'input str),
    PlusLazy(&'input str),
    Print(&'input str),
    Println(&'input str),
    Question(&'input str),
    QuestionLazy(&'input str),
    RBracket(&'input str),
    RBrace(&'input str),
    Repeat(&'input str),
    RepeatLazy(&'input str),
    RParen(&'input str),
    Semicolon(&'input str),
    Send(&'input str),
    Sleep(&'input str),
    Star(&'input str),
    StarLazy(&'input str),
    TextString(&'input str),
    Try(&'input str),
    Invalid(LexicalError<'input>),
}

impl<'input> Tok<'input> {
    // Return the value of a HexByte token, which must have one or two hex
    // digits. The location is used for reporting errors.
    pub fn hex_byte_value(
        &self,
        loc: TokLoc<'input>,
    ) -> Result<u8, LexicalError<'input>> {
        match self {
            Tok::HexByte(token) if token.len() <= 2 => {
                u8::from_str_radix(token, 16)
                    .map_err(|_| LexicalError::InvalidByte(token, loc))
            }
            Tok::HexByte(token) => Err(LexicalError::InvalidByte(token, loc)),
            _ => {
                panic!("internal error: hex_byte_value() called on {:?}", self)
            }
        }
    }

    /// Give the bounds of a Repeat or RepeatLazy token: `{n}`, `{n,}` or
    /// `{n,m}`, perhaps followed by `?`.
    ///
    /// # Arguments
    ///
    /// * `loc` - The location of the token, for reporting errors
    ///
    /// # Returns
    ///
    /// The fewest and the most repetitions, None for no limit.
    ///
    /// # Errors
    ///
    /// Returns `InvalidRepeat` if a number is too big for 32 bits or the
    /// first is more than the second.
    pub fn repeat_bounds(
        &self,
        loc: TokLoc<'input>,
    ) -> Result<(u32, Option<u32>), LexicalError<'input>> {
        let token = match self {
            Tok::Repeat(token) | Tok::RepeatLazy(token) => *token,
            _ => panic!("internal error: repeat_bounds() called on {:?}", self),
        };
        let invalid = || LexicalError::InvalidRepeat(token, loc);
        let inner = token
            .trim_end_matches('?')
            .trim_start_matches('{')
            .trim_end_matches('}');
        let number = |text: &str| text.parse::<u32>().map_err(|_| invalid());

        let (min, max) = match inner.split_once(',') {
            None => {
                let n = number(inner)?;
                (n, Some(n))
            }
            Some((min, "")) => (number(min)?, None),
            Some((min, max)) => (number(min)?, Some(number(max)?)),
        };
        match max {
            Some(max) if max < min => Err(invalid()),
            _ => Ok((min, max)),
        }
    }

    // Return the bytes of a TextString token, with the escape sequences \r
    // (carriage return), \n (linefeed) and \\ (backslash) replaced. The
    // location is used for reporting errors.
    pub fn text_string_bytes(
        &self,
        loc: TokLoc<'input>,
    ) -> Result<Vec<u8>, LexicalError<'input>> {
        let token = match self {
            Tok::TextString(token) => token,
            _ => panic!(
                "internal error: text_string_bytes() called on {:?}",
                self
            ),
        };
        let mut bytes = Vec::<u8>::new();
        let mut chars = token.chars();

        while let Some(c) = chars.next() {
            let c = match c {
                '\\' => match chars.next() {
                    Some('r') => '\r',
                    Some('n') => '\n',
                    Some('\\') => '\\',
                    _ => return Err(LexicalError::InvalidEscape(token, loc)),
                },
                c => c,
            };
            let mut buf = [0u8; 4];
            bytes.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        }

        Ok(bytes)
    }
}

impl<'input> fmt::Display for Tok<'input> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Tok::Bar(token)
            | Tok::Break(token)
            | Tok::Colon(token)
            | Tok::Comment(token)
            | Tok::Dash(token)
            | Tok::Dot(token)
            | Tok::Eprint(token)
            | Tok::Eprintln(token)
            | Tok::Exit(token)
            | Tok::ExitFailure(token)
            | Tok::ExitSuccess(token)
            | Tok::Expect(token)
            | Tok::HexByte(token)
            | Tok::HexStringStart(token)
            | Tok::Id(token)
            | Tok::LBrace(token)
            | Tok::Loop(token)
            | Tok::LParen(token)
            | Tok::Match(token)
            | Tok::Float(token)
            | Tok::Otherwise(token)
            | Tok::Plus(token)
            | Tok::PlusLazy(token)
            | Tok::Print(token)
            | Tok::Println(token)
            | Tok::Question(token)
            | Tok::QuestionLazy(token)
            | Tok::RBracket(token)
            | Tok::RBrace(token)
            | Tok::Repeat(token)
            | Tok::RepeatLazy(token)
            | Tok::RParen(token)
            | Tok::Semicolon(token)
            | Tok::Send(token)
            | Tok::Sleep(token)
            | Tok::Star(token)
            | Tok::StarLazy(token)
            | Tok::TextString(token)
            | Tok::Try(token)
            | Tok::Integer(token) => write!(f, "{}", token),
            Tok::Invalid(lexical_error) => write!(f, "{}", lexical_error),
        }
    }
}

// Lexical parsing errors
// FIXME: is the comment on the next line useful? I think it
// got separated from the thing to which it was to apply
// L = usize, T = Tok<'_>, E = LexicalError
#[derive(Clone, Copy, Debug, Error, PartialEq)]
pub enum LexicalError<'input> {
    // FIXME: remove this
    #[error("Unknown error")]
    Unknown,
    #[error("Unexpected end of file")]
    UnexpectedEOF,
    #[error("Invalid input: {0}")]
    InvalidInput(&'input str, TokLoc<'input>),
    #[error("Invalid keyword: {0}{1}")]
    InvalidKeyword(&'input str, TokLoc<'input>),
    #[error("{1}Invalid byte \"{0}\", must be one or two hex digits")]
    InvalidByte(&'input str, TokLoc<'input>),
    #[error("{1}Invalid escape sequence in \"{0}\", must be \\r, \\n or \\\\")]
    InvalidEscape(&'input str, TokLoc<'input>),
    #[error("{1}Invalid sleep time \"{0}\", must be a number of seconds that is not negative")]
    InvalidSleepTime(&'input str, TokLoc<'input>),
    #[error(
        "{1}Invalid repetition \"{0}\", must be {{n}}, {{n,}} or {{n,m}} \
         with n no more than m, each less than 2^32"
    )]
    InvalidRepeat(&'input str, TokLoc<'input>),
    #[error(
        "{2}Invalid byte range {0:02x}-{1:02x}, the first byte must be no \
         more than the second"
    )]
    InvalidRange(u8, u8, TokLoc<'input>),
    #[error("{0}Empty alternative; write ( a )? rather than ( a | )")]
    EmptyAlternative(TokLoc<'input>),
    #[error("{0}Empty parentheses")]
    EmptyGroup(TokLoc<'input>),
}

/* FIXME: remove this
// Information about each parsed token.
// lineno: Line number where the first character of the token
//      appears, starting at one.
// col: column number of the first character of the string,
//      starting at zero
// string: a reference slice containing the token characters
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct LexerTokenInfo<'input> {
    pub loc:    TokLoc,
    pub string: &'input str,
}

impl<'input> LexerTokenInfo<'input> {
    pub fn new(loc: TokLoc, string: &'input str)->
        LexerTokenInfo {
        LexerTokenInfo {
            loc:    loc,
            string: string,
        }
    }
}

impl<'input> fmt::Display for LexerTokenInfo<'input> {
    fn fmt(&self, f: &mut fmt::Formatter)->fmt::Result {
        write!(f, "{}", self.string)
    }
}
*/

// Location of a token
// * offset:    Offset within the char_indices associated with a character
//
// * lineno:    Line number of a character, starting at 1
//
// * col:       Column number of a character, starting at 1
//
// * input:     Input string
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TokLoc<'input> {
    offset: usize,
    lineno: usize,
    col: usize,
    input: &'input str,
}

impl<'input> TokLoc<'input> {
    pub fn new(input: &'input str) -> TokLoc<'input> {
        TokLoc {
            offset: 0,
            lineno: 1,
            col: 1,
            input: input,
        }
    }
}

impl<'input> TokLoc<'input> {
    /// Give the line the location is on.
    ///
    /// # Returns
    ///
    /// The line number, starting at 1.
    pub fn lineno(&self) -> usize {
        self.lineno
    }
}

impl<'input> fmt::Display for TokLoc<'input> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Line {}: column {}: ", self.lineno, self.col)
    }
}

impl<'input> Default for TokLoc<'input> {
    fn default() -> TokLoc<'input> {
        TokLoc {
            offset: 0,
            lineno: 0,
            col: 0,
            input: "",
        }
    }
}

// Parse information
// * chars      Holds indices into the UTF-8 charactgers in input
//
// * input      String of UTF-8 characters to parse
//
// * cur_char   Cache holding the current character:
//
//      *       None if at end of file
//
//      *       Some(None) if there is no cached character
//
//      *       Some(Some(offset within input, current character)) if a cached
//              character
//
// FIXME: this might be changed to Option<Result<char, Error>> so that I/O
// errors could be handled in a more sophisticated fashion.
//
// * prev_char  The character read before the current one, used to track
//              line and column numbers
//
// * in_hex     True between the [ and ] of a hex string, where the input is
//              hex bytes and colons rather than keywords and numbers
//
// * state:     The state of the lexical analyzer
//
// * loc:       Location information about the current character
#[derive(Clone, Debug)]
pub struct Lexer<'input> {
    chars: CharIndices<'input>,
    cur_char: Option<Option<char>>,
    prev_char: Option<char>,
    in_hex: bool,
    cur_loc: TokLoc<'input>,
    start_loc: TokLoc<'input>,
}

impl<'input> Lexer<'input> {
    pub fn new(input: &'input str) -> Lexer<'input> {
        let cur_loc = TokLoc::new(input);
        Lexer {
            chars: input.char_indices(),
            cur_char: Some(None),
            prev_char: None,
            in_hex: false,
            cur_loc: cur_loc.clone(),
            start_loc: cur_loc,
        }
    }

    // Move cur_loc to the character at the given offset, which is just
    // after the previously read character, or to the end of the input.
    fn advance_loc(&mut self, offset: usize) {
        match self.prev_char {
            None => {} // First character, already at 1:1
            Some('\n') => {
                self.cur_loc.lineno += 1;
                self.cur_loc.col = 1;
            }
            Some(_) => self.cur_loc.col += 1,
        }
        self.cur_loc.offset = offset;
    }

    // Record the starting location of a token
    pub fn start(&mut self) {
        self.start_loc = self.cur_loc.clone()
    }

    // Retrieve the current character.
    //
    // Returns: None if at end of file, Some(c) for the next character. Reading
    // a new character moves cur_loc to it; at end of file, cur_loc moves just
    // past the end of the input.
    pub fn cur_char(&mut self) -> Option<char> {
        match self.cur_char {
            None => None,
            Some(cache) => match cache {
                None => match self.chars.next() {
                    None => {
                        let len = self.cur_loc.input.len();
                        self.advance_loc(len);
                        self.cur_char = None;
                        None
                    }
                    Some((offset, c)) => {
                        self.advance_loc(offset);
                        self.prev_char = Some(c);
                        self.cur_char = Some(Some(c));
                        Some(c)
                    }
                },
                Some(c) => Some(c),
            },
        }
    }

    // If we have a queued character, discard it. This way, we will read the
    // next character when cur_char() is called
    pub fn discard_char(&mut self) {
        if self.cur_char.is_some() && self.cur_char.unwrap().is_some() {
            self.cur_char = Some(None);
        }
    }

    // Get the current character and discard it.
    //
    // Returns None if at the end of the file, otherwise Some(c) with the
    // character
    pub fn next_char(&mut self) -> Option<char> {
        match self.cur_char {
            None => None, // EOF
            Some(_cache) => {
                let c = self.cur_char();
                self.discard_char();
                c
            }
        }
    }

    // Return the current token as a string
    pub fn token(&mut self) -> &'input str {
        &self.cur_loc.input[self.start_loc.offset..self.cur_loc.offset]
    }

    // Return the location of the start of the token
    pub fn tok_loc(&mut self) -> TokLoc<'input> {
        self.start_loc.clone()
    }

    // Return the token string and location for a single character token
    // whose character was just read by next_char().
    fn single_char_token(&mut self) -> (&'input str, TokLoc<'input>) {
        self.start();
        self.cur_char(); // Move cur_loc past the token
        (self.token(), self.tok_loc())
    }

    /// Give the token string and location of a token whose first
    /// character was just read by next_char(), and which may have a second
    /// character, such as `*` and `*?`.
    ///
    /// # Arguments
    ///
    /// * `second` - The character that may follow
    ///
    /// # Returns
    ///
    /// The token string, its location and true if it has the second
    /// character.
    fn maybe_two_char_token(
        &mut self,
        second: char,
    ) -> (&'input str, TokLoc<'input>, bool) {
        self.start();
        self.maybe_two_char_token_started(second)
    }

    /// Like maybe_two_char_token(), when start() has already been called
    /// on the first character.
    ///
    /// # Arguments
    ///
    /// * `second` - The character that may follow
    ///
    /// # Returns
    ///
    /// The token string, its location and true if it has the second
    /// character.
    fn maybe_two_char_token_started(
        &mut self,
        second: char,
    ) -> (&'input str, TokLoc<'input>, bool) {
        let both = self.cur_char() == Some(second);
        if both {
            self.discard_char();
            self.cur_char(); // Move cur_loc past the token
        }
        (self.token(), self.tok_loc(), both)
    }

    /// Make a token from the result of maybe_two_char_token().
    ///
    /// # Arguments
    ///
    /// * `parts` - The token string, location and whether it has the
    ///             second character
    /// * `one`   - Makes the token without the second character
    /// * `two`   - Makes the token with it
    ///
    /// # Returns
    ///
    /// The token, ready for the parser.
    fn one_or_two(
        parts: (&'input str, TokLoc<'input>, bool),
        one: fn(&'input str) -> Tok<'input>,
        two: fn(&'input str) -> Tok<'input>,
    ) -> ParserItem<'input> {
        let (token, tok_loc, both) = parts;
        let tok = match both {
            false => one(token),
            true => two(token),
        };
        ParserItem::from(LexerItem {
            res: Ok((tok, tok_loc)),
        })
    }

    /// Discard a run of decimal digits, if any.
    fn skip_digits(&mut self) {
        while let Some('0'..='9') = self.cur_char() {
            self.discard_char();
        }
    }

    /// Parse a repetition count: `{n}`, `{n,}` or `{n,m}`, perhaps followed
    /// by `?` to make it lazy. The `{` has been read and start() called on
    /// it, and the current character is a digit. The parser checks the
    /// numbers.
    ///
    /// # Returns
    ///
    /// A Repeat or RepeatLazy token, or an error.
    fn repeat(&mut self) -> LexerItem<'input> {
        self.skip_digits();
        if self.cur_char() == Some(',') {
            self.discard_char();
            self.skip_digits();
        }
        if self.cur_char() != Some('}') {
            return self.invalid();
        }
        self.discard_char();
        let lazy = self.cur_char() == Some('?');
        if lazy {
            self.discard_char();
            self.cur_char(); // Move cur_loc past the token
        }
        let tok = match lazy {
            false => Tok::Repeat(self.token()),
            true => Tok::RepeatLazy(self.token()),
        };
        LexerItem {
            res: Ok((tok, self.tok_loc())),
        }
    }

    fn comment(&mut self) {
        loop {
            match self.cur_char() {
                None => break,
                Some('\n') => break,
                Some(_) => self.discard_char(),
            }
        }
    }

    // Parse a number. We are passed the first character, which was just read
    // by next_char() and is one that can start a number, i.e. a digit, a
    // period, or a plus or minus sign.
    fn number(&mut self, c: char) -> LexerItem<'input> {
        self.start();

        match c {
            '0'..='9' => return self.number_digit(),
            '-' | '+' => return self.number_sign(),
            '.' => return self.number_dot(),
            c => panic!("internal error: unexpected character {:?}", c),
        }
    }

    // The first character was a sign, either plus or minus. We allow a digit
    // or a dot after this.
    fn number_sign(&mut self) -> LexerItem<'input> {
        let c = self.cur_char();

        match c {
            None => return self.invalid(),
            Some('0'..='9') => {
                self.discard_char();
                return self.number_digit();
            }
            Some('.') => {
                self.discard_char();
            }
            Some(_) => return self.invalid(),
        }

        // We have a sign, followed by a dot. We need to have at least one
        // digit next
        let c = self.cur_char();

        match c {
            None => self.invalid(),
            Some('0'..='9') => {
                self.discard_char();
                self.number_digit()
            }
            Some(_) => return self.invalid(),
        }
    }

    // We have at least one digit to the left of any possible period so far,
    // collect up any more
    fn number_digit(&mut self) -> LexerItem<'input> {
        loop {
            let c = self.cur_char();

            match c {
                None => {
                    let number = Tok::Float(self.token());
                    return LexerItem::<'input> {
                        res: Ok((number, self.tok_loc())),
                    };
                }
                Some('0'..='9') => {
                    self.discard_char();
                }
                Some('.') => {
                    self.discard_char();
                    return self.number_dot();
                }
                Some('e') | Some('E') => {
                    self.discard_char();
                    return self.number_exponent();
                }
                Some(_) => {
                    let number = Tok::Float(self.token());
                    return LexerItem {
                        res: Ok((number, self.tok_loc())),
                    };
                }
            }
        }
    }

    // We parsed one or more digits, then a period. What's next? Possible
    // digits after the period
    fn number_dot(&mut self) -> LexerItem<'input> {
        loop {
            let c = self.cur_char();

            match c {
                None => {
                    let number = Tok::Float(self.token());
                    return LexerItem {
                        res: Ok((number, self.tok_loc())),
                    };
                }
                Some('0'..='9') => {
                    self.discard_char();
                }
                Some('e') | Some('E') => {
                    self.discard_char();
                    return self.number_exponent();
                }
                Some(_) => {
                    let number = Tok::Float(self.token());
                    return LexerItem {
                        res: Ok((number, self.tok_loc())),
                    };
                }
            }
        }
    }

    // We saw the 'e' or 'E' that marks the start of an exponent
    fn number_exponent(&mut self) -> LexerItem<'input> {
        // There may be a sign, either positive or negative, next.
        match self.cur_char() {
            None => return self.invalid(),
            Some('+') | Some('-') => self.discard_char(),
            _ => {}
        };

        // Now we need at least one digit
        match self.cur_char() {
            None => return self.invalid(),
            Some('0'..='9') => {
                self.discard_char();
            }
            Some(_) => return self.invalid(),
        }

        // Gather up any more digits
        loop {
            match self.cur_char() {
                None => {
                    let number = Tok::Float(self.token());
                    return LexerItem {
                        res: Ok((number, self.tok_loc())),
                    };
                }
                Some('0'..='9') => {
                    self.discard_char();
                }
                _ => {
                    let number = Tok::Float(self.token());
                    return LexerItem {
                        res: Ok((number, self.tok_loc())),
                    };
                }
            }
        }
    }

    // Parse a keyword. The current character is known to be a valid keyword
    // characters. Chop it off and let keyword_cont() take it from there.
    fn keyword(&mut self) -> LexerItem<'input> {
        self.start();
        self.discard_char();
        self.keyword_cont()
    }

    // Parse a keyword. We are passed the first character of the keyword,
    // which is known to be a valid keyword character. The current character
    // may or may not be a valid keyword characters and could be EOF.
    // The function start() must have been called to mark the beginning of
    // the keyword.
    fn keyword_cont(&mut self) -> LexerItem<'input> {
        // FIXME: just FIXME
        loop {
            let c = self.cur_char();

            match c {
                None => {
                    let token = self.token();
                    return self.lookup_keyword(token);
                }
                Some('a'..='z') | Some('A'..='Z') | Some('0'..='9')
                | Some('_') => {
                    self.discard_char();
                }
                Some(_) => {
                    let token = self.token();
                    return self.lookup_keyword(token);
                }
            }
        }
    }

    fn lookup_keyword(&mut self, cmd: &str) -> LexerItem<'input> {
        let tok = match cmd {
            "break" => Tok::Break(self.token()),
            "eprint" => Tok::Eprint(self.token()),
            "eprintln" => Tok::Eprintln(self.token()),
            "exit" => Tok::Exit(self.token()),
            "expect" => Tok::Expect(self.token()),
            "failure" => Tok::ExitFailure(self.token()),
            "loop" => Tok::Loop(self.token()),
            "match" => Tok::Match(self.token()),
            "otherwise" => Tok::Otherwise(self.token()),
            "print" => Tok::Print(self.token()),
            "println" => Tok::Println(self.token()),
            "send" => Tok::Send(self.token()),
            "sleep" => Tok::Sleep(self.token()),
            "success" => Tok::ExitSuccess(self.token()),
            "try" => Tok::Try(self.token()),
            _ => {
                return LexerItem {
                    res: Err(LexicalError::InvalidKeyword(
                        self.token(),
                        self.tok_loc(),
                    )),
                }
            }
        };
        LexerItem {
            res: Ok((tok, self.tok_loc())),
        }
    }

    // Parse a text string. We've discarded the quote character by the time we
    // get here
    //
    // Returns: Ok(Tok, TokLoc) on success, Err(LexicalError) on failure
    fn text_string(&mut self) -> LexerItem<'input> {
        // The token is the text between the quotes
        self.cur_char();
        self.start();

        loop {
            match self.next_char() {
                None => {
                    return LexerItem {
                        res: Err(LexicalError::UnexpectedEOF),
                    }
                }
                Some('"') => {
                    return LexerItem {
                        res: Ok((
                            Tok::TextString(self.token()),
                            self.tok_loc(),
                        )),
                    }
                }
                Some(_) => {}
            }
        }
    }

    // Parse a sequence of hex digits inside a hex string. The first digit was
    // just read by next_char(). The parser decides whether the value fits in
    // a byte.
    fn hex_byte(&mut self) -> LexerItem<'input> {
        self.start();

        loop {
            match self.cur_char() {
                Some(c) if c.is_ascii_hexdigit() => self.discard_char(),
                _ => {
                    return LexerItem {
                        res: Ok((Tok::HexByte(self.token()), self.tok_loc())),
                    }
                }
            }
        }
    }

    // Get the next token inside a hex string, i.e. between [ and ]
    fn next_hex(&mut self) -> Option<ParserItem<'input>> {
        loop {
            match self.next_char() {
                None => return None, // EOF, the parser reports the missing ]
                Some(' ') | Some('\t') | Some('\n') => {}
                Some(':') => {
                    let (token, tok_loc) = self.single_char_token();
                    return Some(ParserItem::from(LexerItem {
                        res: Ok((Tok::Colon(token), tok_loc)),
                    }));
                }
                Some('-') => {
                    let (token, tok_loc) = self.single_char_token();
                    return Some(ParserItem::from(LexerItem {
                        res: Ok((Tok::Dash(token), tok_loc)),
                    }));
                }
                Some(']') => {
                    self.in_hex = false;
                    let (token, tok_loc) = self.single_char_token();
                    return Some(ParserItem::from(LexerItem {
                        res: Ok((Tok::RBracket(token), tok_loc)),
                    }));
                }
                Some(c) if c.is_ascii_hexdigit() => {
                    return Some(ParserItem::from(self.hex_byte()))
                }
                Some(_) => {
                    self.start();
                    return Some(ParserItem::from(self.invalid()));
                }
            }
        }
    }

    // Skip a whitespace sequence, if any. We've discarded the initial
    // whitespace character.
    fn skip_whitespace(&mut self) {
        loop {
            match self.cur_char() {
                None => break,
                Some(' ') | Some('\t') | Some('\n') => self.discard_char(),
                Some(_) => break,
            }
        }
    }

    // Handle invalid input by gobbling up everything up to a character that
    // may mark the end of a syntactical unit.
    fn invalid(&mut self) -> LexerItem<'input> {
        let result: LexerItem<'input>;

        loop {
            match self.cur_char() {
                None => {
                    result = LexerItem {
                        res: Err(LexicalError::InvalidInput(
                            self.token(),
                            self.tok_loc(),
                        )),
                    };
                    break;
                }
                Some(';') | Some(':') | Some('}') | Some(']') | Some('\n')
                | Some(' ') => {
                    result = LexerItem {
                        res: Err(LexicalError::InvalidInput(
                            self.token(),
                            self.tok_loc(),
                        )),
                    };
                    break;
                }
                Some(_) => self.discard_char(),
            }
        }

        result
    }
}

impl<'input> Iterator for Lexer<'input> {
    type Item = ParserItem<'input>;

    //fn next(&mut self) -> Option<Self::Item> {
    fn next<'a>(&mut self) -> Option<Self::Item> {
        if self.in_hex {
            return self.next_hex();
        }

        loop {
            let c = self.next_char();

            // FIXME: if cur_char becomes Option<Result<char, Error>>, some
            // changes are needed here.
            match c {
                None => return None, // EOF

                Some('\n') => {}
                Some(':') => {
                    let (token, tok_loc) = self.single_char_token();
                    return Some(ParserItem::from(LexerItem {
                        res: Ok((Tok::Colon(token), tok_loc)),
                    }));
                }
                Some(';') => {
                    let (token, tok_loc) = self.single_char_token();
                    return Some(ParserItem::from(LexerItem {
                        res: Ok((Tok::Semicolon(token), tok_loc)),
                    }));
                }
                // A { followed by a digit is a repetition count, and
                // otherwise starts a block
                Some('{') => {
                    self.start();
                    if let Some('0'..='9') = self.cur_char() {
                        return Some(ParserItem::from(self.repeat()));
                    }
                    return Some(ParserItem::from(LexerItem {
                        res: Ok((Tok::LBrace(self.token()), self.tok_loc())),
                    }));
                }
                Some('(') => {
                    let (token, tok_loc) = self.single_char_token();
                    return Some(ParserItem::from(LexerItem {
                        res: Ok((Tok::LParen(token), tok_loc)),
                    }));
                }
                Some(')') => {
                    let (token, tok_loc) = self.single_char_token();
                    return Some(ParserItem::from(LexerItem {
                        res: Ok((Tok::RParen(token), tok_loc)),
                    }));
                }
                Some('|') => {
                    let (token, tok_loc) = self.single_char_token();
                    return Some(ParserItem::from(LexerItem {
                        res: Ok((Tok::Bar(token), tok_loc)),
                    }));
                }
                Some('*') => {
                    let parts = self.maybe_two_char_token('?');
                    return Some(Self::one_or_two(
                        parts,
                        Tok::Star,
                        Tok::StarLazy,
                    ));
                }
                Some('?') => {
                    let parts = self.maybe_two_char_token('?');
                    return Some(Self::one_or_two(
                        parts,
                        Tok::Question,
                        Tok::QuestionLazy,
                    ));
                }
                // A + or . followed by a digit (or, for +, a .) starts a
                // number, and otherwise is an operator
                Some('+') => {
                    self.start();
                    match self.cur_char() {
                        Some('0'..='9') | Some('.') => {
                            return Some(ParserItem::from(self.number_sign()))
                        }
                        _ => {}
                    }
                    let parts = self.maybe_two_char_token_started('?');
                    return Some(Self::one_or_two(
                        parts,
                        Tok::Plus,
                        Tok::PlusLazy,
                    ));
                }
                Some('.') => {
                    self.start();
                    if let Some('0'..='9') = self.cur_char() {
                        return Some(ParserItem::from(self.number_dot()));
                    }
                    return Some(ParserItem::from(LexerItem {
                        res: Ok((Tok::Dot(self.token()), self.tok_loc())),
                    }));
                }
                Some('}') => {
                    let (token, tok_loc) = self.single_char_token();
                    return Some(ParserItem::from(LexerItem {
                        res: Ok((Tok::RBrace(token), tok_loc)),
                    }));
                }
                Some(']') => {
                    let (token, tok_loc) = self.single_char_token();
                    return Some(ParserItem::from(LexerItem {
                        res: Ok((Tok::RBracket(token), tok_loc)),
                    }));
                }
                Some('"') => return Some(ParserItem::from(self.text_string())),
                Some(' ') | Some('\t') => self.skip_whitespace(),
                Some('#') => self.comment(),
                Some('[') => {
                    self.in_hex = true;
                    let (token, tok_loc) = self.single_char_token();
                    return Some(ParserItem::from(LexerItem {
                        res: Ok((Tok::HexStringStart(token), tok_loc)),
                    }));
                }
                Some('a'..='z') | Some('A'..='Z') | Some('_') => {
                    return Some(ParserItem::from(self.keyword()))
                }
                Some(c @ ('0'..='9' | '-')) => {
                    return Some(ParserItem::from(self.number(c)))
                }
                Some(_) => {
                    self.start();
                    return Some(ParserItem::from(self.invalid()));
                }
            };
        }
    }
}

#[cfg(test)]
mod test {
    use super::{Lexer, LexerItem, Tok, TokLoc};

    #[test]
    fn test_iterator_empty_input() {
        let mut lexer = Lexer::new("");
        let c = lexer.next_char();
        assert!(c.is_none());
    }

    #[test]
    fn test_iterator_cur_discard_char() {
        let mut lexer = Lexer::new("abc");

        let c = lexer.cur_char();
        println!("c0 {:?}", c);
        assert!(c.is_some());
        assert_eq!(c.unwrap(), 'a');
        assert_eq!(lexer.cur_loc.offset, 0);

        let c = lexer.cur_char();
        println!("c1 {:?}", c);
        assert!(c.is_some());
        assert_eq!(c.unwrap(), 'a');
        assert_eq!(lexer.cur_loc.offset, 0);

        lexer.discard_char();
        let c = lexer.cur_char();
        println!("c2 {:?}", c);
        assert!(c.is_some());
        assert_eq!(c.unwrap(), 'b');
        assert_eq!(lexer.cur_loc.offset, 1);

        let c = lexer.cur_char();
        println!("c3 {:?}", c);
        assert!(c.is_some());
        assert_eq!(c.unwrap(), 'b');
        assert_eq!(lexer.cur_loc.offset, 1);

        lexer.discard_char();
        let c = lexer.cur_char();
        println!("c4 {:?}", c);
        assert!(c.is_some());
        assert_eq!(c.unwrap(), 'c');
        assert_eq!(lexer.cur_loc.offset, 2);

        lexer.discard_char();
        let c = lexer.cur_char();
        println!("c5 {:?}", c);
        assert!(c.is_none());
    }

    #[test]
    fn test_iterator_next() {
        let mut lexer = Lexer::new("abc");

        let c = lexer.next_char();
        println!("c0 {:?}", c);
        assert!(c.is_some());
        assert_eq!(c.unwrap(), 'a');
        assert_eq!(lexer.cur_loc.offset, 0);

        let c = lexer.next_char();
        println!("c1 {:?}", c);
        assert!(c.is_some());
        assert_eq!(c.unwrap(), 'b');
        assert_eq!(lexer.cur_loc.offset, 1);

        let c = lexer.next_char();
        println!("c2 {:?}", c);
        assert!(c.is_some());
        assert_eq!(c.unwrap(), 'c');
        assert_eq!(lexer.cur_loc.offset, 2);

        let c = lexer.next_char();
        println!("c3 {:?}", c);
        assert!(c.is_none());
    }

    #[test]
    fn test_lexer_empty_input() {
        let lexer = Lexer::new("");
        for token in lexer {
            println!("token {:?}", token);
        }
    }

    #[test]
    fn test_lexer_comment() {
        let lexer = Lexer::new("# This is a comment\n");
        for _token in lexer {
            panic!("There shouldn't be aything in lexer");
        }
        println!("Reached EOF");
    }

    #[test]
    fn test_lexer_tokens() {
        let input = "break;";
        let lexer = Lexer::new(&input);
        let mut i = 0;
        for tok in lexer {
            println!("actual token {:?}", tok);
            assert!(tok.is_ok());
            let actual = tok.unwrap();

            match i {
                0 => test_assert_match(
                    actual,
                    (
                        Tok::Break("break"),
                        TokLoc {
                            offset: 0,
                            lineno: 1,
                            col: 1,
                            input: &input,
                        },
                    ),
                ),
                1 => test_assert_match(
                    actual,
                    (
                        Tok::Semicolon(";"),
                        TokLoc {
                            offset: 5,
                            lineno: 1,
                            col: 6,
                            input: &input,
                        },
                    ),
                ),
                _ => assert!(false),
            }
            i = i + 1;
        }
    }

    #[test]
    fn test_lexer_number() {
        struct TestData<'input> {
            input: &'static str,
            expected: LexerItem<'input>,
        }
        const TEST_DATA: [TestData; 1] = [
            TestData {
                input: "0",
                expected: LexerItem {
                    res: Ok((
                        Tok::Float("0"),
                        TokLoc {
                            offset: 0,
                            lineno: 1,
                            col: 1,
                            input: "0",
                        },
                    )),
                },
            },
            /*
                                `
                                Some(Ok((0, Tok::Float(SimpleToken {
                                    info: LexerTokenInfo {
                                        lineno: 1,
                                        col: 1,
                                        string: "0",
                                    },
                                }), 1)))},
                        TestData {input: "12",
                            expected: Some(Ok((0, Tok::Float(SimpleToken {
                                    info: LexerTokenInfo {
                                        lineno: 1,
                                        col: 1,
                                        string: "12",
                                    },
                                }), 2)))},
                        TestData {input: "+0",
                            expected: Some(Ok((0, Tok::Float(SimpleToken {
                                    info: LexerTokenInfo {
                                        lineno: 1,
                                        col: 1,
                                        string: "+0",
                                    },
                                }), 2)))},
                        TestData {input: "-0",
                            expected: Some(Ok((0, Tok::Float(SimpleToken {
                                    info: LexerTokenInfo {
                                        lineno: 1,
                                        col: 1,
                                        string: "-0",
                                    },
                                }), 2)))},
                        TestData {input: "-.",
                            expected: Some(Ok((0, Tok::Invalid(
                                LexicalError::InvalidInput(LexerTokenInfo {
                                            lineno: 1,
                                            col: 1,
                                            string: "-.",
                                        },
                                    )), 2)))},
                        TestData {input: "0.1",
                            expected: Some(Ok((0, Tok::Float(SimpleToken {
                                    info: LexerTokenInfo {
                                        lineno: 1,
                                        col: 1,
                                        string: "0.1",
                                    },
                                }), 3)))},
                        TestData {input: "123.456",
                            expected: Some(Ok((0, Tok::Float(SimpleToken {
                                    info: LexerTokenInfo {
                                        lineno: 1,
                                        col: 1,
                                        string: "123.456",
                                    },
                                }), 7)))},
                        TestData {input: "-.9",
                            expected: Some(Ok((0, Tok::Float(SimpleToken {
                                    info: LexerTokenInfo {
                                        lineno: 1,
                                        col: 1,
                                        string: "-.9",
                                    },
                                }), 3)))},
                        TestData {input: "-.98",
                            expected: Some(Ok((0, Tok::Float(SimpleToken {
                                    info: LexerTokenInfo {
                                        lineno: 1,
                                        col: 1,
                                        string: "-.98",
                                    },
                                }), 4)))},
                        TestData {input: "1e7",
                            expected: Some(Ok((0, Tok::Float(SimpleToken {
                                    info: LexerTokenInfo {
                                        lineno: 1,
                                        col: 1,
                                        string: "1e7",
                                    },
                                }), 3)))},
                        TestData {input: "1e+7",
                            expected: Some(Ok((0, Tok::Float(SimpleToken {
                                    info: LexerTokenInfo {
                                        lineno: 1,
                                        col: 1,
                                        string: "1e+7",
                                    },
                                }), 4)))},
                        TestData {input: "1e-7",
                            expected: Some(Ok((0, Tok::Float(SimpleToken {
                                    info: LexerTokenInfo {
                                        lineno: 1,
                                        col: 1,
                                        string: "1e-7",
                                    },
                                }), 4)))},
                        TestData {input: "1e-76",
                            expected: Some(Ok((0, Tok::Float(SimpleToken {
                                    info: LexerTokenInfo {
                                        lineno: 1,
                                        col: 1,
                                        string: "1e-76",
                                    },
                                }), 5)))},
            */
        ];

        for test_data in TEST_DATA {
            let mut lexer = Lexer::new(test_data.input);
            let expected = test_data.expected;
            let expected_value = expected.res.unwrap();

            let actual = lexer.next();
            let actual_value = actual.unwrap().unwrap();

            println!("input {} expected {:?}", test_data.input, expected_value);
            println!("   actual {:?}", actual_value);
            assert_eq!(expected_value.0, actual_value.1);
            assert_eq!(expected_value.1, actual_value.2);
        }
    }

    #[test]
    fn test_lexer_all_tokens() {
        let input = "# This is a test of the lexer\n".to_owned()
            + "\t# This was indented with a tab\n"
            + "send [0123 ff 1 0] [aa];\n"
            + "expect [f0:f0 0f : 0f ];\n"
            + "sleep 0.1;\n"
            + "loop {\n"
            + "    match {\n"
            + "    try [a:f] { break; }\n"
            + "    try [12:7f ab] {\n"
            + "        println \"string\";\n"
            + "        print \"one\" \" two\" \"\\n\";\n"
            + "        exit success;\n"
            + "    }\n"
            + "    otherwise {\n"
            + "        println \"text string\"\n"
            + "            \"over two lines\";\n"
            + "    }\n"
            + "}\n"
            + "exit failure;\n"
            + "# end of input\n";
        println!();
        print!("{}", input);
        let lexer = Lexer::new(&input);

        for lex in lexer {
            println!("token {:?}", lex);
        }
        println!("Reached EOF");
    }

    #[test]
    fn test_lexer_hex_string_brackets() {
        let input = "send [];";
        let lexer = Lexer::new(&input);
        let expected = [
            (Tok::Send("send"), 0, 1),
            (Tok::HexStringStart("["), 5, 6),
            (Tok::RBracket("]"), 6, 7),
            (Tok::Semicolon(";"), 7, 8),
        ];
        let mut i = 0;
        for actual in lexer {
            println!("actual token {:?}", actual);
            assert!(actual.is_ok());
            assert!(i < expected.len());
            let (tok, offset, col) = expected[i];
            test_assert_match(
                actual.unwrap(),
                (
                    tok,
                    TokLoc {
                        offset: offset,
                        lineno: 1,
                        col: col,
                        input: &input,
                    },
                ),
            );
            i = i + 1;
        }
        assert_eq!(i, expected.len());
    }

    #[test]
    fn test_lexer_hex_bytes() {
        let input = "expect [f0:F0 a\n 0123];";
        let lexer = Lexer::new(&input);
        let expected = [
            (Tok::Expect("expect"), 0, 1, 1),
            (Tok::HexStringStart("["), 7, 1, 8),
            (Tok::HexByte("f0"), 8, 1, 9),
            (Tok::Colon(":"), 10, 1, 11),
            (Tok::HexByte("F0"), 11, 1, 12),
            (Tok::HexByte("a"), 14, 1, 15),
            (Tok::HexByte("0123"), 17, 2, 2),
            (Tok::RBracket("]"), 21, 2, 6),
            (Tok::Semicolon(";"), 22, 2, 7),
        ];
        let mut i = 0;
        for actual in lexer {
            println!("actual token {:?}", actual);
            assert!(actual.is_ok());
            assert!(i < expected.len());
            let (tok, offset, lineno, col) = expected[i];
            test_assert_match(
                actual.unwrap(),
                (
                    tok,
                    TokLoc {
                        offset: offset,
                        lineno: lineno,
                        col: col,
                        input: &input,
                    },
                ),
            );
            i = i + 1;
        }
        assert_eq!(i, expected.len());
    }

    #[test]
    fn test_lexer_hex_invalid() {
        let input = "[zz:ff]";
        let tokens: Vec<_> = Lexer::new(&input).collect();
        println!("tokens {:?}", tokens);
        assert_eq!(tokens.len(), 5);
        assert!(matches!(tokens[0], Ok((_, Tok::HexStringStart("["), _))));
        assert!(matches!(
            tokens[1],
            Err(super::LexicalError::InvalidInput("zz", _))
        ));
        assert!(matches!(tokens[2], Ok((_, Tok::Colon(":"), _))));
        assert!(matches!(tokens[3], Ok((_, Tok::HexByte("ff"), _))));
        assert!(matches!(tokens[4], Ok((_, Tok::RBracket("]"), _))));
    }

    #[test]
    fn test_lexer_pattern_tokens() {
        let input = "( | ) . * *? + +? ? ?? {2} {2,}? { [30-39] .5 +1";
        let tokens: Vec<Tok> =
            Lexer::new(&input).map(|t| t.unwrap().1).collect();
        assert_eq!(
            tokens,
            vec![
                Tok::LParen("("),
                Tok::Bar("|"),
                Tok::RParen(")"),
                Tok::Dot("."),
                Tok::Star("*"),
                Tok::StarLazy("*?"),
                Tok::Plus("+"),
                Tok::PlusLazy("+?"),
                Tok::Question("?"),
                Tok::QuestionLazy("??"),
                Tok::Repeat("{2}"),
                Tok::RepeatLazy("{2,}?"),
                Tok::LBrace("{"),
                Tok::HexStringStart("["),
                Tok::HexByte("30"),
                Tok::Dash("-"),
                Tok::HexByte("39"),
                Tok::RBracket("]"),
                Tok::Float(".5"),
                Tok::Float("+1"),
            ]
        );
    }

    #[test]
    fn test_repeat_bounds() {
        let loc = TokLoc::new("");
        assert_eq!(Tok::Repeat("{3}").repeat_bounds(loc), Ok((3, Some(3))));
        assert_eq!(Tok::Repeat("{3,}").repeat_bounds(loc), Ok((3, None)));
        assert_eq!(
            Tok::RepeatLazy("{0,7}?").repeat_bounds(loc),
            Ok((0, Some(7)))
        );
        assert!(Tok::Repeat("{7,3}").repeat_bounds(loc).is_err());
        assert!(Tok::Repeat("{4294967296}").repeat_bounds(loc).is_err());
    }

    fn test_assert_match(
        actual: (TokLoc, Tok, TokLoc),
        expected: (Tok, TokLoc),
    ) {
        assert_eq!(actual.1, expected.0);
        assert_eq!(actual.2, expected.1);
    }
}
