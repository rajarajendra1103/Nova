use std::fs;
use std::path::{Path, PathBuf};

use crate::lexer::Lexer;
use crate::parser::Parser;

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokKind {
    Word(String),
    Str(String),
    Op(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Colon,
    Dot,
    At,
    Question,
}

impl TokKind {
    fn as_str(&self) -> &str {
        match self {
            TokKind::Word(s) | TokKind::Str(s) | TokKind::Op(s) => s,
            TokKind::LParen => "(",
            TokKind::RParen => ")",
            TokKind::LBracket => "[",
            TokKind::RBracket => "]",
            TokKind::LBrace => "{",
            TokKind::RBrace => "}",
            TokKind::Comma => ",",
            TokKind::Colon => ":",
            TokKind::Dot => ".",
            TokKind::At => "@",
            TokKind::Question => "?",
        }
    }

    fn is_word_or_lit(&self) -> bool {
        matches!(self, TokKind::Word(_) | TokKind::Str(_))
    }

    fn is_binary_or_assign_op(&self) -> bool {
        matches!(self, TokKind::Op(_))
    }
}

fn is_control_kw_before_paren(word: &str) -> bool {
    matches!(
        word,
        "if" | "elif"
            | "while"
            | "for"
            | "in"
            | "to"
            | "step"
            | "not"
            | "and"
            | "or"
            | "is"
            | "return"
            | "yield"
            | "throw"
            | "match"
            | "check"
            | "case"
            | "take"
            | "await"
            | "spawn"
            | "as"
            | "from"
            | "import"
            | "export"
            | "par"
            | "handle"
    )
}

fn is_unary_context_kw(word: &str) -> bool {
    matches!(
        word,
        "return"
            | "yield"
            | "throw"
            | "if"
            | "elif"
            | "while"
            | "in"
            | "to"
            | "step"
            | "and"
            | "or"
            | "not"
            | "is"
            | "take"
            | "await"
            | "spawn"
            | "case"
            | "for"
    )
}

fn split_code_and_comment(line: &str) -> (&str, Option<&str>) {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'#' {
            return (&line[..i], Some(&line[i..]));
        }
        i += 1;
    }
    (line, None)
}

fn tokenize_code_line(code: &str) -> Vec<TokKind> {
    let chars: Vec<char> = code.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            let start = i;
            let quote = c;
            i += 1;
            while i < chars.len() {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 2;
                    continue;
                }
                if chars[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            out.push(TokKind::Str(s));
            continue;
        }
        if c.is_ascii_alphanumeric() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                if chars[i].is_ascii_digit()
                    && i + 1 < chars.len()
                    && (chars[i + 1] == 'e' || chars[i + 1] == 'E')
                    && i + 2 < chars.len()
                    && (chars[i + 2] == '+' || chars[i + 2] == '-')
                {
                    i += 3;
                    continue;
                }
                i += 1;
            }
            let w: String = chars[start..i].iter().collect();
            out.push(TokKind::Word(w));
            continue;
        }
        if i + 2 < chars.len() && chars[i] == '/' && chars[i + 1] == '/' && chars[i + 2] == '=' {
            out.push(TokKind::Op("//=".to_string()));
            i += 3;
            continue;
        }
        if i + 1 < chars.len() {
            let two: String = chars[i..i + 2].iter().collect();
            if matches!(
                two.as_str(),
                "==" | "!="
                    | "<="
                    | ">="
                    | "+="
                    | "-="
                    | "*="
                    | "/="
                    | "%="
                    | "//"
                    | "**"
                    | "->"
                    | "=>"
            ) {
                out.push(TokKind::Op(two));
                i += 2;
                continue;
            }
        }
        match c {
            '(' => out.push(TokKind::LParen),
            ')' => out.push(TokKind::RParen),
            '[' => out.push(TokKind::LBracket),
            ']' => out.push(TokKind::RBracket),
            '{' => out.push(TokKind::LBrace),
            '}' => out.push(TokKind::RBrace),
            ',' => out.push(TokKind::Comma),
            ':' => out.push(TokKind::Colon),
            '.' => out.push(TokKind::Dot),
            '@' => out.push(TokKind::At),
            '?' => out.push(TokKind::Question),
            _ => out.push(TokKind::Op(c.to_string())),
        }
        i += 1;
    }
    out
}

fn format_code_tokens(tokens: &[TokKind], initial_bracket_depth: i32) -> (String, i32) {
    let mut out = String::new();
    let mut bracket_depth = initial_bracket_depth;
    let mut square_depth: i32 = 0;
    let mut prev_was_unary_op = false;

    for (idx, tok) in tokens.iter().enumerate() {
        let prev = if idx > 0 {
            Some(&tokens[idx - 1])
        } else {
            None
        };
        let prev2 = if idx > 1 {
            Some(&tokens[idx - 2])
        } else {
            None
        };
        let next = tokens.get(idx + 1);

        let is_unary_sign = matches!(tok, TokKind::Op(op) if op == "-" || op == "+")
            && match prev {
                None => true,
                Some(
                    TokKind::LParen
                    | TokKind::LBracket
                    | TokKind::LBrace
                    | TokKind::Comma
                    | TokKind::Colon,
                ) => true,
                Some(p) if p.is_binary_or_assign_op() => true,
                Some(TokKind::Word(w)) => is_unary_context_kw(w),
                _ => false,
            };

        let is_splat_star = matches!(tok, TokKind::Op(op) if op == "*")
            && matches!(next, Some(TokKind::Word(_)))
            && match prev {
                None => true,
                Some(TokKind::LParen | TokKind::LBracket | TokKind::Comma) => true,
                Some(TokKind::Word(w)) => w == "for" || w == "cont",
                _ => false,
            };

        let need_space = match prev {
            None => false,
            Some(_) if prev_was_unary_op => false,
            Some(p) => match (p, tok) {
                (TokKind::LParen | TokKind::LBracket | TokKind::LBrace | TokKind::At, _) => false,
                (_, TokKind::RParen | TokKind::RBracket | TokKind::RBrace | TokKind::Comma) => {
                    false
                }
                (TokKind::Dot, _) | (_, TokKind::Dot) | (_, TokKind::Question) => false,
                (_, TokKind::Colon) => false,
                (TokKind::Colon, _) => {
                    let is_fn_ret_prefix = matches!(prev2, Some(TokKind::Word(w)) if w == "fn");
                    !is_fn_ret_prefix && square_depth == 0
                }
                (TokKind::Word(w), TokKind::LParen) => is_control_kw_before_paren(w),
                (TokKind::RParen | TokKind::RBracket, TokKind::LParen) => false,
                (
                    TokKind::Word(_)
                    | TokKind::RParen
                    | TokKind::RBracket
                    | TokKind::Question
                    | TokKind::Str(_),
                    TokKind::LBracket,
                ) => {
                    matches!(p, TokKind::Word(w) if is_control_kw_before_paren(w))
                }
                (TokKind::Op(_), TokKind::LParen | TokKind::LBracket | TokKind::LBrace) => true,
                (TokKind::Comma, _) => true,
                (TokKind::Op(_), _) => true,
                (_, TokKind::Op(_)) => true,
                (TokKind::Question, _) => true,
                (TokKind::RParen | TokKind::RBracket | TokKind::RBrace, t)
                    if t.is_word_or_lit() =>
                {
                    true
                }
                (a, b) if a.is_word_or_lit() && b.is_word_or_lit() => true,
                (TokKind::Word(w), TokKind::LBrace) => !w.is_empty(),
                _ => false,
            },
        };

        if need_space && !out.is_empty() {
            out.push(' ');
        }
        out.push_str(tok.as_str());

        if matches!(tok, TokKind::LParen | TokKind::LBracket | TokKind::LBrace) {
            bracket_depth += 1;
        } else if matches!(tok, TokKind::RParen | TokKind::RBracket | TokKind::RBrace)
            && bracket_depth > 0
        {
            bracket_depth -= 1;
        }
        if matches!(tok, TokKind::LBracket) {
            square_depth += 1;
        } else if matches!(tok, TokKind::RBracket) && square_depth > 0 {
            square_depth -= 1;
        }
        prev_was_unary_op = is_unary_sign || is_splat_star;
    }

    (out, bracket_depth)
}

/// Normalize Nova source code cleanly while preserving comments and validating syntax.
pub fn format_source(src: &str) -> Result<String, String> {
    let normalized_tabs = src.replace("\r\n", "\n").replace('\r', "\n");
    let tokens = Lexer::new(&normalized_tabs)
        .tokenize()
        .map_err(|d| d.format(Some(&normalized_tabs)))?;
    Parser::new(tokens)
        .parse_program()
        .map_err(|d| d.format(Some(&normalized_tabs)))?;

    let mut out_lines: Vec<String> = Vec::new();
    let mut indent_stack: Vec<usize> = vec![0];
    let mut bracket_depth: i32 = 0;
    let mut blank_run: usize = 0;

    for raw_line in normalized_tabs.split('\n') {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            if !out_lines.is_empty() && blank_run == 0 {
                out_lines.push(String::new());
            }
            blank_run += 1;
            continue;
        }
        blank_run = 0;

        let raw_indent = raw_line.chars().take_while(|c| *c == ' ').count();
        let starts_closer =
            trimmed.starts_with(')') || trimmed.starts_with(']') || trimmed.starts_with('}');
        let canonical_indent = if bracket_depth > 0 {
            let base_level = indent_stack.len().saturating_sub(1);
            let extra = if starts_closer { 0 } else { 1 };
            "    ".repeat(base_level + extra)
        } else if trimmed.starts_with('#') {
            if raw_indent == 0 {
                String::new()
            } else if let Some(pos) = indent_stack.iter().rposition(|&col| col == raw_indent) {
                "    ".repeat(pos)
            } else if raw_indent > *indent_stack.last().unwrap() {
                "    ".repeat(indent_stack.len())
            } else {
                "    ".repeat(indent_stack.len().saturating_sub(1))
            }
        } else {
            let top = *indent_stack.last().unwrap();
            if raw_indent > top {
                indent_stack.push(raw_indent);
            } else {
                while indent_stack.len() > 1 && *indent_stack.last().unwrap() > raw_indent {
                    indent_stack.pop();
                }
            }
            "    ".repeat(indent_stack.len() - 1)
        };

        let (code_part, comment_part) = split_code_and_comment(trimmed);
        let code_tokens = tokenize_code_line(code_part.trim());
        let (formatted_code, next_depth) = format_code_tokens(&code_tokens, bracket_depth);
        bracket_depth = next_depth;

        let mut line_out = String::new();
        line_out.push_str(&canonical_indent);
        line_out.push_str(&formatted_code);
        if let Some(cmt) = comment_part {
            if !formatted_code.is_empty() {
                line_out.push_str("  ");
            }
            line_out.push_str(cmt.trim_end());
        }
        out_lines.push(line_out);
    }

    while out_lines.last().is_some_and(|l| l.is_empty()) {
        out_lines.pop();
    }
    let mut formatted = out_lines.join("\n");
    if !formatted.is_empty() {
        formatted.push('\n');
    }

    // Round-trip safety check: formatted output must remain syntactically valid
    let check_tokens = Lexer::new(&formatted)
        .tokenize()
        .map_err(|d| d.format(Some(&formatted)))?;
    Parser::new(check_tokens)
        .parse_program()
        .map_err(|d| d.format(Some(&formatted)))?;

    Ok(formatted)
}

/// Format a `.nv` file in place (or verify formatting when `check_only` is true).
/// Returns `Ok(true)` if the file needed formatting changes.
pub fn format_file(path: &Path, check_only: bool) -> Result<bool, String> {
    let original =
        fs::read_to_string(path).map_err(|e| format!("cannot read '{}': {}", path.display(), e))?;
    let formatted = format_source(&original)
        .map_err(|e| format!("failed to format '{}':\n{}", path.display(), e))?;
    let norm_orig = original.replace("\r\n", "\n");
    if norm_orig == formatted {
        return Ok(false);
    }
    if !check_only {
        fs::write(path, &formatted)
            .map_err(|e| format!("cannot write '{}': {}", path.display(), e))?;
    }
    Ok(true)
}

/// Recursively collect `.nv` files under `target`, ignoring build/package directories.
pub fn collect_nova_files(target: &Path, out: &mut Vec<PathBuf>) {
    if target.is_file() {
        if target.extension().and_then(|s| s.to_str()) == Some("nv") {
            out.push(target.to_path_buf());
        }
        return;
    }
    let Ok(entries) = fs::read_dir(target) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if p.is_dir() {
            if matches!(
                name.as_str(),
                "target" | ".git" | "node_modules" | "nova_packages"
            ) {
                continue;
            }
            collect_nova_files(&p, out);
        } else if name.ends_with(".nv") {
            out.push(p);
        }
    }
    out.sort();
}
