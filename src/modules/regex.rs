use std::cell::RefCell;
use std::rc::Rc;

use crate::diagnostics::Span;
use crate::runtime::{RuntimeError, RuntimeErrorKind, Value};

#[derive(Debug, Clone)]
enum ClassAtom {
    Char(char),
    Range(char, char),
    Digit,
    NonDigit,
    Word,
    NonWord,
    Space,
    NonSpace,
}

#[derive(Debug, Clone)]
enum Atom {
    Literal(char),
    Any,
    Digit,
    NonDigit,
    Word,
    NonWord,
    Space,
    NonSpace,
    Class {
        negated: bool,
        items: Vec<ClassAtom>,
    },
    Group(Vec<Vec<Node>>),
}

#[derive(Debug, Clone)]
enum AnchorKind {
    Start,
    End,
    WordBoundary,
}

#[derive(Debug, Clone)]
enum Node {
    Anchor(AnchorKind),
    Repeat {
        atom: Atom,
        min: usize,
        max: Option<usize>,
        lazy: bool,
    },
}

struct RegexParser {
    chars: Vec<char>,
    pos: usize,
    group_count: usize,
    span: Option<Span>,
}

impl RegexParser {
    fn err(&self, msg: impl Into<String>) -> RuntimeError {
        RuntimeError::new(RuntimeErrorKind::ValueError, msg, self.span)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn parse_alts(&mut self) -> Result<Vec<Vec<Node>>, RuntimeError> {
        let mut alts = vec![self.parse_seq()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            alts.push(self.parse_seq()?);
        }
        Ok(alts)
    }

    fn parse_seq(&mut self) -> Result<Vec<Node>, RuntimeError> {
        let mut nodes = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == '|' || ch == ')' {
                break;
            }
            match ch {
                '^' => {
                    self.pos += 1;
                    nodes.push(Node::Anchor(AnchorKind::Start));
                }
                '$' => {
                    self.pos += 1;
                    nodes.push(Node::Anchor(AnchorKind::End));
                }
                '\\' if self.chars.get(self.pos + 1) == Some(&'b') => {
                    self.pos += 2;
                    nodes.push(Node::Anchor(AnchorKind::WordBoundary));
                }
                '*' | '+' | '?' | '{' => {
                    return Err(self.err(format!("nothing to repeat near '{}'", ch)));
                }
                _ => {
                    let atom = self.parse_atom()?;
                    let (min, max, lazy) = self.parse_quantifier()?;
                    nodes.push(Node::Repeat {
                        atom,
                        min,
                        max,
                        lazy,
                    });
                }
            }
        }
        Ok(nodes)
    }

    fn parse_atom(&mut self) -> Result<Atom, RuntimeError> {
        let ch = self.chars[self.pos];
        self.pos += 1;
        match ch {
            '.' => Ok(Atom::Any),
            '(' => {
                self.group_count += 1;
                let inner = self.parse_alts()?;
                if self.peek() != Some(')') {
                    return Err(self.err("unterminated group '(' in regex"));
                }
                self.pos += 1;
                Ok(Atom::Group(inner))
            }
            '[' => self.parse_class(),
            '\\' => {
                let esc = self
                    .peek()
                    .ok_or_else(|| self.err("trailing '\\' in regex"))?;
                self.pos += 1;
                Ok(match esc {
                    'd' => Atom::Digit,
                    'D' => Atom::NonDigit,
                    'w' => Atom::Word,
                    'W' => Atom::NonWord,
                    's' => Atom::Space,
                    'S' => Atom::NonSpace,
                    'n' => Atom::Literal('\n'),
                    'r' => Atom::Literal('\r'),
                    't' => Atom::Literal('\t'),
                    other => Atom::Literal(other),
                })
            }
            other => Ok(Atom::Literal(other)),
        }
    }

    fn parse_class(&mut self) -> Result<Atom, RuntimeError> {
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut items = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == ']' && !items.is_empty() {
                self.pos += 1;
                return Ok(Atom::Class { negated, items });
            }
            if ch == ']' {
                return Err(self.err("empty character class '[]' in regex"));
            }
            let c1 = if ch == '\\' {
                self.pos += 1;
                let esc = self
                    .peek()
                    .ok_or_else(|| self.err("trailing '\\' in character class"))?;
                self.pos += 1;
                match esc {
                    'd' => {
                        items.push(ClassAtom::Digit);
                        continue;
                    }
                    'D' => {
                        items.push(ClassAtom::NonDigit);
                        continue;
                    }
                    'w' => {
                        items.push(ClassAtom::Word);
                        continue;
                    }
                    'W' => {
                        items.push(ClassAtom::NonWord);
                        continue;
                    }
                    's' => {
                        items.push(ClassAtom::Space);
                        continue;
                    }
                    'S' => {
                        items.push(ClassAtom::NonSpace);
                        continue;
                    }
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    o => o,
                }
            } else {
                self.pos += 1;
                ch
            };

            if self.peek() == Some('-') && self.chars.get(self.pos + 1).is_some_and(|&n| n != ']') {
                self.pos += 1;
                let c2 = self.chars[self.pos];
                self.pos += 1;
                if c1 > c2 {
                    return Err(self.err("invalid character range in regex"));
                }
                items.push(ClassAtom::Range(c1, c2));
            } else {
                items.push(ClassAtom::Char(c1));
            }
        }
        Err(self.err("unterminated character class '[' in regex"))
    }

    fn parse_quantifier(&mut self) -> Result<(usize, Option<usize>, bool), RuntimeError> {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.pos += 1;
                (0, None)
            }
            Some('+') => {
                self.pos += 1;
                (1, None)
            }
            Some('?') => {
                self.pos += 1;
                (0, Some(1))
            }
            Some('{') => {
                let save = self.pos;
                self.pos += 1;
                let n1 = self
                    .read_uint()
                    .ok_or_else(|| self.err("invalid '{...}' quantifier"))?;
                let max = if self.peek() == Some(',') {
                    self.pos += 1;
                    if self.peek() == Some('}') {
                        None
                    } else {
                        let n2 = self
                            .read_uint()
                            .ok_or_else(|| self.err("invalid '{m,n}' quantifier"))?;
                        if n2 < n1 {
                            return Err(self.err("invalid '{m,n}' quantifier range"));
                        }
                        Some(n2)
                    }
                } else {
                    Some(n1)
                };
                if self.peek() != Some('}') {
                    self.pos = save;
                    return Ok((1, Some(1), false));
                }
                self.pos += 1;
                (n1, max)
            }
            _ => return Ok((1, Some(1), false)),
        };
        let lazy = if self.peek() == Some('?') {
            self.pos += 1;
            true
        } else {
            false
        };
        Ok((min, max, lazy))
    }

    fn read_uint(&mut self) -> Option<usize> {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            None
        } else {
            self.chars[start..self.pos]
                .iter()
                .collect::<String>()
                .parse()
                .ok()
        }
    }
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn match_char_atom(atom: &Atom, c: char) -> bool {
    match atom {
        Atom::Literal(x) => c == *x,
        Atom::Any => c != '\n',
        Atom::Digit => c.is_ascii_digit(),
        Atom::NonDigit => !c.is_ascii_digit(),
        Atom::Word => is_word_char(c),
        Atom::NonWord => !is_word_char(c),
        Atom::Space => c.is_whitespace(),
        Atom::NonSpace => !c.is_whitespace(),
        Atom::Class { negated, items } => {
            let hit = items.iter().any(|it| match it {
                ClassAtom::Char(x) => c == *x,
                ClassAtom::Range(a, b) => c >= *a && c <= *b,
                ClassAtom::Digit => c.is_ascii_digit(),
                ClassAtom::NonDigit => !c.is_ascii_digit(),
                ClassAtom::Word => is_word_char(c),
                ClassAtom::NonWord => !is_word_char(c),
                ClassAtom::Space => c.is_whitespace(),
                ClassAtom::NonSpace => !c.is_whitespace(),
            });
            if *negated {
                !hit
            } else {
                hit
            }
        }
        Atom::Group(_) => false,
    }
}

struct MatchState {
    groups: Vec<Option<String>>,
}

fn run_alts(alts: &[Vec<Node>], hay: &[char], pos: usize, state: &mut MatchState) -> Option<usize> {
    for seq in alts {
        let saved = state.groups.clone();
        if let Some(end) = run_seq(seq, hay, pos, state) {
            return Some(end);
        }
        state.groups = saved;
    }
    None
}

fn run_seq(seq: &[Node], hay: &[char], pos: usize, state: &mut MatchState) -> Option<usize> {
    let Some((first, rest)) = seq.split_first() else {
        return Some(pos);
    };
    match first {
        Node::Anchor(AnchorKind::Start) => {
            if pos == 0 {
                run_seq(rest, hay, pos, state)
            } else {
                None
            }
        }
        Node::Anchor(AnchorKind::End) => {
            if pos == hay.len() {
                run_seq(rest, hay, pos, state)
            } else {
                None
            }
        }
        Node::Anchor(AnchorKind::WordBoundary) => {
            let left = pos > 0 && is_word_char(hay[pos - 1]);
            let right = pos < hay.len() && is_word_char(hay[pos]);
            if left != right {
                run_seq(rest, hay, pos, state)
            } else {
                None
            }
        }
        Node::Repeat {
            atom,
            min,
            max,
            lazy,
        } => {
            if let Atom::Group(alts) = atom {
                return run_group_repeat(alts, *min, *max, *lazy, rest, hay, pos, state);
            }
            let max_limit = max.unwrap_or(hay.len().saturating_sub(pos));
            let mut matched_positions = vec![pos];
            let mut cur = pos;
            for _ in 0..max_limit {
                if cur < hay.len() && match_char_atom(atom, hay[cur]) {
                    cur += 1;
                    matched_positions.push(cur);
                } else {
                    break;
                }
            }
            if matched_positions.len() - 1 < *min {
                return None;
            }
            if *lazy {
                for &p in matched_positions.iter().skip(*min) {
                    if let Some(end) = run_seq(rest, hay, p, state) {
                        return Some(end);
                    }
                }
            } else {
                for &p in matched_positions[*min..].iter().rev() {
                    if let Some(end) = run_seq(rest, hay, p, state) {
                        return Some(end);
                    }
                }
            }
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_group_repeat(
    alts: &[Vec<Node>],
    min: usize,
    max: Option<usize>,
    lazy: bool,
    rest: &[Node],
    hay: &[char],
    pos: usize,
    state: &mut MatchState,
) -> Option<usize> {
    fn rec(
        alts: &[Vec<Node>],
        count: usize,
        min: usize,
        max: Option<usize>,
        lazy: bool,
        rest: &[Node],
        hay: &[char],
        pos: usize,
        state: &mut MatchState,
    ) -> Option<usize> {
        if lazy && count >= min {
            let saved = state.groups.clone();
            if let Some(end) = run_seq(rest, hay, pos, state) {
                return Some(end);
            }
            state.groups = saved;
        }
        if max.is_none_or(|m| count < m) {
            let saved = state.groups.clone();
            if let Some(next_pos) = run_alts(alts, hay, pos, state) {
                let cap_str: String = hay[pos..next_pos].iter().collect();
                state.groups.push(Some(cap_str));
                if next_pos > pos || count < min {
                    if let Some(end) =
                        rec(alts, count + 1, min, max, lazy, rest, hay, next_pos, state)
                    {
                        return Some(end);
                    }
                }
            }
            state.groups = saved;
        }
        if !lazy && count >= min {
            return run_seq(rest, hay, pos, state);
        }
        None
    }
    rec(alts, 0, min, max, lazy, rest, hay, pos, state)
}

fn compile_regex(pattern: &str, span: Option<Span>) -> Result<Vec<Vec<Node>>, RuntimeError> {
    let mut p = RegexParser {
        chars: pattern.chars().collect(),
        pos: 0,
        group_count: 0,
        span,
    };
    let alts = p.parse_alts()?;
    if p.pos < p.chars.len() {
        return Err(p.err(format!("unexpected '{}' in regex", p.chars[p.pos])));
    }
    Ok(alts)
}

fn find_next(
    alts: &[Vec<Node>],
    hay: &[char],
    start: usize,
) -> Option<(usize, usize, Vec<String>)> {
    for i in start..=hay.len() {
        let mut st = MatchState { groups: Vec::new() };
        if let Some(end) = run_alts(alts, hay, i, &mut st) {
            let caps = st.groups.into_iter().flatten().collect();
            return Some((i, end, caps));
        }
    }
    None
}

fn expect_str<'a>(v: &'a Value, fname: &str, span: Option<Span>) -> Result<&'a str, RuntimeError> {
    match v {
        Value::S(s) => Ok(s.as_str()),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("{}() expects string arguments", fname),
            span,
        )),
    }
}

/// Dispatch `regex.*` built-in functions.
pub fn call_regex(fname: &str, args: &[Value], span: Option<Span>) -> Result<Value, RuntimeError> {
    match fname {
        "is_match" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "regex.is_match(pattern, text) expects 2 arguments",
                    span,
                ));
            }
            let pat = compile_regex(expect_str(&args[0], "regex.is_match", span)?, span)?;
            let hay: Vec<char> = expect_str(&args[1], "regex.is_match", span)?
                .chars()
                .collect();
            Ok(Value::B(find_next(&pat, &hay, 0).is_some()))
        }
        "search" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "regex.search(pattern, text) expects 2 arguments",
                    span,
                ));
            }
            let pat = compile_regex(expect_str(&args[0], "regex.search", span)?, span)?;
            let hay: Vec<char> = expect_str(&args[1], "regex.search", span)?
                .chars()
                .collect();
            Ok(match find_next(&pat, &hay, 0) {
                Some((s, e, _)) => Value::S(hay[s..e].iter().collect()),
                None => Value::Null,
            })
        }
        "groups" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "regex.groups(pattern, text) expects 2 arguments",
                    span,
                ));
            }
            let pat = compile_regex(expect_str(&args[0], "regex.groups", span)?, span)?;
            let hay: Vec<char> = expect_str(&args[1], "regex.groups", span)?
                .chars()
                .collect();
            let items = match find_next(&pat, &hay, 0) {
                Some((_, _, caps)) => caps.into_iter().map(Value::S).collect(),
                None => Vec::new(),
            };
            Ok(Value::List(Rc::new(RefCell::new(items))))
        }
        "find_all" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "regex.find_all(pattern, text) expects 2 arguments",
                    span,
                ));
            }
            let pat = compile_regex(expect_str(&args[0], "regex.find_all", span)?, span)?;
            let hay: Vec<char> = expect_str(&args[1], "regex.find_all", span)?
                .chars()
                .collect();
            let mut out = Vec::new();
            let mut cursor = 0;
            while cursor <= hay.len() {
                match find_next(&pat, &hay, cursor) {
                    Some((s, e, _)) => {
                        out.push(Value::S(hay[s..e].iter().collect()));
                        cursor = if e == s { e + 1 } else { e };
                    }
                    None => break,
                }
            }
            Ok(Value::List(Rc::new(RefCell::new(out))))
        }
        "replace" => {
            if args.len() != 3 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "regex.replace(pattern, text, repl) expects 3 arguments",
                    span,
                ));
            }
            let pat = compile_regex(expect_str(&args[0], "regex.replace", span)?, span)?;
            let hay: Vec<char> = expect_str(&args[1], "regex.replace", span)?
                .chars()
                .collect();
            let repl = expect_str(&args[2], "regex.replace", span)?;
            let mut out = String::new();
            let mut cursor = 0;
            while cursor <= hay.len() {
                match find_next(&pat, &hay, cursor) {
                    Some((s, e, _)) => {
                        for ch in &hay[cursor..s] {
                            out.push(*ch);
                        }
                        out.push_str(repl);
                        cursor = if e == s {
                            if e < hay.len() {
                                out.push(hay[e]);
                            }
                            e + 1
                        } else {
                            e
                        };
                    }
                    None => {
                        for ch in &hay[cursor..] {
                            out.push(*ch);
                        }
                        break;
                    }
                }
            }
            Ok(Value::S(out))
        }
        "split" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "regex.split(pattern, text) expects 2 arguments",
                    span,
                ));
            }
            let pat = compile_regex(expect_str(&args[0], "regex.split", span)?, span)?;
            let hay: Vec<char> = expect_str(&args[1], "regex.split", span)?.chars().collect();
            let mut parts = Vec::new();
            let mut cursor = 0;
            while cursor <= hay.len() {
                match find_next(&pat, &hay, cursor) {
                    Some((s, e, _)) => {
                        parts.push(Value::S(hay[cursor..s].iter().collect()));
                        cursor = if e == s { e + 1 } else { e };
                    }
                    None => {
                        parts.push(Value::S(hay[cursor..].iter().collect()));
                        break;
                    }
                }
            }
            Ok(Value::List(Rc::new(RefCell::new(parts))))
        }
        other => Err(RuntimeError::new(
            RuntimeErrorKind::NameError,
            format!("regex has no function '{}'", other),
            span,
        )),
    }
}
