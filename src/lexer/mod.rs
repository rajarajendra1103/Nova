use crate::diagnostics::{Diagnostic, DiagnosticKind, Span};

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    // Literals & Identifiers
    Identifier(String),
    Int(i64),
    BigInt(String),
    Float(f64),
    Imag(f64),
    Str(String),
    Bool(bool),
    Null,

    // Keywords
    Cont,
    If,
    Else,
    And,
    Or,
    Not,
    For,
    In,
    Is,
    While,
    Skip,
    Stop,
    Fn,
    Return,
    Void,
    To,
    Step,
    Check,
    Match,
    Try,
    Handle,
    Finally,
    Throw,
    As,
    Import,
    From,
    Export,
    Take,
    Par,
    Class,
    Extends,
    Implements,
    Interface,
    Pass,
    Public,
    Private,
    Protected,
    Abstract,
    Final,
    Frozen,
    Super,
    Async,
    Await,
    Spawn,
    Enum,
    Yield,

    // Operators
    Plus,
    Minus,
    Star,
    Slash,
    SlashSlash,
    Percent,
    StarStar,
    Pipe,
    Ampersand,
    Caret,
    EqualEqual,
    BangEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    Assign,
    PlusAssign,
    MinusAssign,
    StarAssign,
    SlashAssign,
    SlashSlashAssign,
    PercentAssign,

    // Delimiters & Punctuation
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Colon,
    Comma,
    Dot,
    Question,
    At,    // @
    Arrow, // =>

    // Structure
    Newline,
    Indent,
    Dedent,
    Eof,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

impl Token {
    pub fn new(kind: TokenKind, span: Span) -> Self {
        Self { kind, span }
    }
}

/// Handwritten Nova lexer tracking exact line/column spans and Python-style indentation.
pub struct Lexer {
    chars: Vec<char>,
    pos: usize,
    line: usize,
    column: usize,
    indent_stack: Vec<usize>,
    nesting_depth: usize,
    at_line_start: bool,
}

impl Lexer {
    pub fn new(source: &str) -> Self {
        Self {
            chars: source.chars().collect(),
            pos: 0,
            line: 1,
            column: 1,
            indent_stack: vec![0],
            nesting_depth: 0,
            at_line_start: true,
        }
    }

    pub fn tokenize(mut self) -> Result<Vec<Token>, Diagnostic> {
        let mut tokens = Vec::new();

        while !self.is_eof() {
            if self.at_line_start && self.nesting_depth == 0 {
                if let Some(handled) = self.handle_indentation(&mut tokens)? {
                    if handled {
                        continue;
                    }
                }
            }

            if self.is_eof() {
                break;
            }

            let ch = self.peek().unwrap();
            match ch {
                ' ' | '\t' | '\r' => {
                    self.advance();
                }
                '#' => {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.advance();
                    }
                }
                '\n' => {
                    let span = self.current_span();
                    self.advance();
                    if self.nesting_depth == 0
                        && !matches!(
                            tokens.last().map(|t| &t.kind),
                            None | Some(TokenKind::Newline)
                                | Some(TokenKind::Indent)
                                | Some(TokenKind::Dedent)
                        )
                    {
                        tokens.push(Token::new(TokenKind::Newline, span));
                    }
                    self.at_line_start = true;
                }
                '"' | '\'' => {
                    self.at_line_start = false;
                    tokens.push(self.lex_string()?);
                }
                c if c.is_ascii_digit() => {
                    self.at_line_start = false;
                    tokens.push(self.lex_number()?);
                }
                c if is_ident_start(c) => {
                    self.at_line_start = false;
                    tokens.push(self.lex_identifier_or_keyword());
                }
                _ => {
                    self.at_line_start = false;
                    tokens.push(self.lex_symbol()?);
                }
            }
        }

        if self.nesting_depth > 0 {
            return Err(Diagnostic::new(
                DiagnosticKind::LexError,
                "unclosed delimiter ('(', '[', or '{')",
                Some(self.current_span()),
            ));
        }

        if !matches!(
            tokens.last().map(|t| &t.kind),
            None | Some(TokenKind::Newline) | Some(TokenKind::Dedent)
        ) {
            tokens.push(Token::new(TokenKind::Newline, self.current_span()));
        }

        let eof_span = self.current_span();
        while self.indent_stack.len() > 1 {
            self.indent_stack.pop();
            tokens.push(Token::new(TokenKind::Dedent, eof_span));
        }

        tokens.push(Token::new(TokenKind::Eof, eof_span));
        Ok(tokens)
    }

    fn handle_indentation(&mut self, tokens: &mut Vec<Token>) -> Result<Option<bool>, Diagnostic> {
        let line_span = self.current_span();
        let mut spaces = 0usize;

        while let Some(c) = self.peek() {
            match c {
                ' ' => {
                    spaces += 1;
                    self.advance();
                }
                '\t' => {
                    return Err(Diagnostic::new(
                        DiagnosticKind::LexError,
                        "tabs are not allowed for indentation; use spaces",
                        Some(self.current_span()),
                    ));
                }
                '\r' => {
                    self.advance();
                }
                '#' => {
                    while let Some(cc) = self.peek() {
                        if cc == '\n' {
                            break;
                        }
                        self.advance();
                    }
                    if self.peek() == Some('\n') {
                        self.advance();
                    }
                    self.at_line_start = true;
                    return Ok(Some(true));
                }
                '\n' => {
                    self.advance();
                    self.at_line_start = true;
                    return Ok(Some(true));
                }
                _ => break,
            }
        }

        if self.is_eof() {
            self.at_line_start = false;
            return Ok(None);
        }

        self.at_line_start = false;
        let current_indent = *self.indent_stack.last().unwrap();

        if spaces > current_indent {
            self.indent_stack.push(spaces);
            tokens.push(Token::new(TokenKind::Indent, line_span));
        } else if spaces < current_indent {
            while let Some(&top) = self.indent_stack.last() {
                if top == spaces {
                    break;
                }
                if top < spaces {
                    return Err(Diagnostic::new(
                        DiagnosticKind::LexError,
                        "inconsistent dedent level",
                        Some(line_span),
                    ));
                }
                self.indent_stack.pop();
                tokens.push(Token::new(TokenKind::Dedent, line_span));
            }
        }

        Ok(Some(false))
    }

    fn lex_string(&mut self) -> Result<Token, Diagnostic> {
        let start_span = self.current_span();
        let quote = self.advance().unwrap();
        let mut value = String::new();

        while let Some(c) = self.peek() {
            if c == quote {
                self.advance();
                return Ok(Token::new(TokenKind::Str(value), start_span));
            }
            if c == '\n' {
                return Err(Diagnostic::new(
                    DiagnosticKind::LexError,
                    "unterminated string literal",
                    Some(start_span),
                ));
            }
            if c == '\\' {
                self.advance();
                let esc = self.advance().ok_or_else(|| {
                    Diagnostic::new(
                        DiagnosticKind::LexError,
                        "unterminated escape sequence in string",
                        Some(start_span),
                    )
                })?;
                match esc {
                    'n' => value.push('\n'),
                    't' => value.push('\t'),
                    'r' => value.push('\r'),
                    '\\' => value.push('\\'),
                    '"' => value.push('"'),
                    '\'' => value.push('\''),
                    other => {
                        return Err(Diagnostic::new(
                            DiagnosticKind::LexError,
                            format!("unknown escape sequence '\\{}'", other),
                            Some(self.current_span()),
                        ));
                    }
                }
            } else {
                value.push(c);
                self.advance();
            }
        }

        Err(Diagnostic::new(
            DiagnosticKind::LexError,
            "unterminated string literal",
            Some(start_span),
        ))
    }

    fn lex_number(&mut self) -> Result<Token, Diagnostic> {
        let start_span = self.current_span();
        let mut raw = String::new();
        let mut is_float = false;

        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                raw.push(c);
                self.advance();
            } else if c == '.' && !is_float && self.peek_next().is_some_and(|n| n.is_ascii_digit())
            {
                is_float = true;
                raw.push(c);
                self.advance();
            } else {
                break;
            }
        }

        if self.peek() == Some('i') && !self.peek_next().is_some_and(is_ident_continue) {
            self.advance();
            let val: f64 = raw.parse().map_err(|_| {
                Diagnostic::new(
                    DiagnosticKind::LexError,
                    format!("invalid imaginary literal '{}i'", raw),
                    Some(start_span),
                )
            })?;
            return Ok(Token::new(TokenKind::Imag(val), start_span));
        }

        if is_float {
            let val: f64 = raw.parse().map_err(|_| {
                Diagnostic::new(
                    DiagnosticKind::LexError,
                    format!("invalid float literal '{}'", raw),
                    Some(start_span),
                )
            })?;
            Ok(Token::new(TokenKind::Float(val), start_span))
        } else if let Ok(val) = raw.parse::<i64>() {
            Ok(Token::new(TokenKind::Int(val), start_span))
        } else {
            Ok(Token::new(TokenKind::BigInt(raw), start_span))
        }
    }

    fn lex_identifier_or_keyword(&mut self) -> Token {
        let start_span = self.current_span();
        let mut ident = String::new();
        while let Some(c) = self.peek() {
            if is_ident_continue(c) {
                ident.push(c);
                self.advance();
            } else {
                break;
            }
        }

        let kind = match ident.as_str() {
            "true" => TokenKind::Bool(true),
            "false" => TokenKind::Bool(false),
            "null" => TokenKind::Null,
            "cont" => TokenKind::Cont,
            "if" => TokenKind::If,
            "else" => TokenKind::Else,
            "and" => TokenKind::And,
            "or" => TokenKind::Or,
            "not" => TokenKind::Not,
            "for" => TokenKind::For,
            "in" => TokenKind::In,
            "is" => TokenKind::Is,
            "while" => TokenKind::While,
            "skip" => TokenKind::Skip,
            "stop" => TokenKind::Stop,
            "fn" => TokenKind::Fn,
            "return" => TokenKind::Return,
            "void" => TokenKind::Void,
            "to" => TokenKind::To,
            "step" => TokenKind::Step,
            "check" => TokenKind::Check,
            "match" => TokenKind::Match,
            "try" => TokenKind::Try,
            "handle" => TokenKind::Handle,
            "finally" => TokenKind::Finally,
            "throw" => TokenKind::Throw,
            "as" => TokenKind::As,
            "import" => TokenKind::Import,
            "from" => TokenKind::From,
            "export" => TokenKind::Export,
            "take" => TokenKind::Take,
            "par" => TokenKind::Par,
            "class" => TokenKind::Class,
            "extends" => TokenKind::Extends,
            "implements" => TokenKind::Implements,
            "interface" => TokenKind::Interface,
            "pass" => TokenKind::Pass,
            "public" => TokenKind::Public,
            "private" => TokenKind::Private,
            "protected" => TokenKind::Protected,
            "abstract" => TokenKind::Abstract,
            "final" => TokenKind::Final,
            "frozen" => TokenKind::Frozen,
            "super" => TokenKind::Super,
            "async" => TokenKind::Async,
            "await" => TokenKind::Await,
            "spawn" => TokenKind::Spawn,
            "enum" => TokenKind::Enum,
            "yield" => TokenKind::Yield,
            _ => TokenKind::Identifier(ident),
        };
        Token::new(kind, start_span)
    }

    fn lex_symbol(&mut self) -> Result<Token, Diagnostic> {
        let span = self.current_span();
        let ch = self.advance().unwrap();
        let kind = match ch {
            '+' => {
                if self.match_char('=') {
                    TokenKind::PlusAssign
                } else {
                    TokenKind::Plus
                }
            }
            '-' => {
                if self.match_char('=') {
                    TokenKind::MinusAssign
                } else {
                    TokenKind::Minus
                }
            }
            '*' => {
                if self.match_char('*') {
                    TokenKind::StarStar
                } else if self.match_char('=') {
                    TokenKind::StarAssign
                } else {
                    TokenKind::Star
                }
            }
            '/' => {
                if self.match_char('/') {
                    if self.match_char('=') {
                        TokenKind::SlashSlashAssign
                    } else {
                        TokenKind::SlashSlash
                    }
                } else if self.match_char('=') {
                    TokenKind::SlashAssign
                } else {
                    TokenKind::Slash
                }
            }
            '%' => {
                if self.match_char('=') {
                    TokenKind::PercentAssign
                } else {
                    TokenKind::Percent
                }
            }
            '=' => {
                if self.match_char('=') {
                    TokenKind::EqualEqual
                } else if self.match_char('>') {
                    TokenKind::Arrow
                } else {
                    TokenKind::Assign
                }
            }
            '!' => {
                if self.match_char('=') {
                    TokenKind::BangEqual
                } else {
                    return Err(Diagnostic::new(
                        DiagnosticKind::LexError,
                        "unexpected '!' (use 'not' for logical negation or '!=' for inequality)",
                        Some(span),
                    ));
                }
            }
            '<' => {
                if self.match_char('=') {
                    TokenKind::LessEqual
                } else {
                    TokenKind::Less
                }
            }
            '>' => {
                if self.match_char('=') {
                    TokenKind::GreaterEqual
                } else {
                    TokenKind::Greater
                }
            }
            '(' => {
                self.nesting_depth += 1;
                TokenKind::LParen
            }
            ')' => {
                self.nesting_depth = self.nesting_depth.saturating_sub(1);
                TokenKind::RParen
            }
            '[' => {
                self.nesting_depth += 1;
                TokenKind::LBracket
            }
            ']' => {
                self.nesting_depth = self.nesting_depth.saturating_sub(1);
                TokenKind::RBracket
            }
            '{' => {
                self.nesting_depth += 1;
                TokenKind::LBrace
            }
            '}' => {
                self.nesting_depth = self.nesting_depth.saturating_sub(1);
                TokenKind::RBrace
            }
            ':' => TokenKind::Colon,
            ',' => TokenKind::Comma,
            '.' => TokenKind::Dot,
            '?' => TokenKind::Question,
            '@' => TokenKind::At,
            '|' => TokenKind::Pipe,
            '&' => TokenKind::Ampersand,
            '^' => TokenKind::Caret,
            other => {
                return Err(Diagnostic::new(
                    DiagnosticKind::LexError,
                    format!("unexpected character '{}'", other),
                    Some(span),
                ));
            }
        };

        Ok(Token::new(kind, span))
    }

    fn current_span(&self) -> Span {
        Span::new(self.line, self.column)
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.chars.len()
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_next(&self) -> Option<char> {
        self.chars.get(self.pos + 1).copied()
    }

    fn advance(&mut self) -> Option<char> {
        let ch = self.chars.get(self.pos).copied()?;
        self.pos += 1;
        if ch == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(ch)
    }

    fn match_char(&mut self, expected: char) -> bool {
        if self.peek() == Some(expected) {
            self.advance();
            true
        } else {
            false
        }
    }
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident_continue(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}
