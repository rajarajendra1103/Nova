use std::cell::RefCell;
use std::rc::Rc;

use crate::ast::Visibility;
use crate::diagnostics::Span;
use crate::runtime::bigint::BigInt;
use crate::runtime::{RuntimeError, RuntimeErrorKind, Value};

/// Parse a JSON string into a Nova `Value`.
pub fn parse_json(src: &str, span: Option<Span>) -> Result<Value, RuntimeError> {
    let mut parser = JsonParser {
        chars: src.chars().collect(),
        pos: 0,
        depth: 0,
        span,
    };
    parser.skip_ws();
    let val = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos < parser.chars.len() {
        return Err(parser.err(format!(
            "unexpected trailing character '{}' in JSON",
            parser.chars[parser.pos]
        )));
    }
    Ok(val)
}

/// Serialize a Nova `Value` to a JSON string.
pub fn stringify_json(val: &Value, span: Option<Span>) -> Result<String, RuntimeError> {
    let mut out = String::new();
    write_json_value(val, &mut out, 0, span)?;
    Ok(out)
}

struct JsonParser {
    chars: Vec<char>,
    pos: usize,
    depth: usize,
    span: Option<Span>,
}

impl JsonParser {
    fn err(&self, msg: impl Into<String>) -> RuntimeError {
        RuntimeError::new(RuntimeErrorKind::ValueError, msg, self.span)
    }

    fn skip_ws(&mut self) {
        while let Some(&ch) = self.chars.get(self.pos) {
            if matches!(ch, ' ' | '\t' | '\n' | '\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<Value, RuntimeError> {
        self.depth += 1;
        if self.depth > 256 {
            return Err(self.err("JSON nesting depth exceeded"));
        }
        let res = match self.peek() {
            Some('"') => self.parse_string().map(Value::S),
            Some('{') => self.parse_object(),
            Some('[') => self.parse_array(),
            Some('t') => self.expect_kw("true", Value::B(true)),
            Some('f') => self.expect_kw("false", Value::B(false)),
            Some('n') => self.expect_kw("null", Value::Null),
            Some(ch) if ch == '-' || ch.is_ascii_digit() => self.parse_number(),
            Some(ch) => Err(self.err(format!("unexpected character '{}' in JSON", ch))),
            None => Err(self.err("unexpected end of JSON input")),
        };
        self.depth -= 1;
        res
    }

    fn expect_kw(&mut self, kw: &str, val: Value) -> Result<Value, RuntimeError> {
        for expected in kw.chars() {
            if self.peek() != Some(expected) {
                return Err(self.err(format!("expected '{}' in JSON", kw)));
            }
            self.pos += 1;
        }
        Ok(val)
    }

    fn parse_string(&mut self) -> Result<String, RuntimeError> {
        self.pos += 1; // '"'
        let mut s = String::new();
        while let Some(ch) = self.peek() {
            self.pos += 1;
            match ch {
                '"' => return Ok(s),
                '\\' => {
                    let esc = self
                        .peek()
                        .ok_or_else(|| self.err("unterminated escape in JSON string"))?;
                    self.pos += 1;
                    match esc {
                        '"' => s.push('"'),
                        '\\' => s.push('\\'),
                        '/' => s.push('/'),
                        'b' => s.push('\u{0008}'),
                        'f' => s.push('\u{000C}'),
                        'n' => s.push('\n'),
                        'r' => s.push('\r'),
                        't' => s.push('\t'),
                        'u' => {
                            let code = self.read_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                if self.peek() == Some('\\')
                                    && self.chars.get(self.pos + 1) == Some(&'u')
                                {
                                    self.pos += 2;
                                    let low = self.read_hex4()?;
                                    if (0xDC00..=0xDFFF).contains(&low) {
                                        let combined = 0x10000
                                            + (((code as u32 - 0xD800) << 10)
                                                | (low as u32 - 0xDC00));
                                        let c = char::from_u32(combined)
                                            .ok_or_else(|| self.err("invalid unicode surrogate"))?;
                                        s.push(c);
                                        continue;
                                    }
                                }
                                return Err(self.err("unpaired UTF-16 surrogate in JSON string"));
                            }
                            let c = char::from_u32(code as u32)
                                .ok_or_else(|| self.err("invalid unicode scalar in JSON string"))?;
                            s.push(c);
                        }
                        other => {
                            return Err(
                                self.err(format!("invalid escape '\\{}' in JSON string", other))
                            )
                        }
                    }
                }
                c if (c as u32) < 0x20 => {
                    return Err(self.err("unescaped control character in JSON string"));
                }
                c => s.push(c),
            }
        }
        Err(self.err("unterminated JSON string"))
    }

    fn read_hex4(&mut self) -> Result<u16, RuntimeError> {
        let mut val = 0u16;
        for _ in 0..4 {
            let c = self
                .peek()
                .ok_or_else(|| self.err("incomplete \\uXXXX escape in JSON"))?;
            self.pos += 1;
            let d = c
                .to_digit(16)
                .ok_or_else(|| self.err("invalid hex digit in \\uXXXX escape"))?
                as u16;
            val = (val << 4) | d;
        }
        Ok(val)
    }

    fn parse_number(&mut self) -> Result<Value, RuntimeError> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.pos += 1;
        }
        let digit_start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == digit_start {
            return Err(self.err("invalid JSON number"));
        }
        let mut is_float = false;
        if self.peek() == Some('.') {
            is_float = true;
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err(self.err("expected digit after '.' in JSON number"));
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err(self.err("expected digit in JSON exponent"));
            }
        }

        let raw: String = self.chars[start..self.pos].iter().collect();
        if is_float {
            let x = raw
                .parse::<f64>()
                .map_err(|_| self.err(format!("invalid float literal '{}' in JSON", raw)))?;
            Ok(Value::F(x))
        } else if let Ok(n) = raw.parse::<i64>() {
            Ok(Value::Ig(n))
        } else {
            let b = BigInt::parse(&raw).map_err(|msg| self.err(msg))?;
            Ok(Value::Big(b))
        }
    }

    fn parse_array(&mut self) -> Result<Value, RuntimeError> {
        self.pos += 1; // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(']') {
            self.pos += 1;
            return Ok(Value::List(Rc::new(RefCell::new(items))));
        }
        loop {
            self.skip_ws();
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(',') => self.pos += 1,
                Some(']') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(self.err("expected ',' or ']' in JSON array")),
            }
        }
        Ok(Value::List(Rc::new(RefCell::new(items))))
    }

    fn parse_object(&mut self) -> Result<Value, RuntimeError> {
        self.pos += 1; // '{'
        self.skip_ws();
        let mut entries = Vec::new();
        if self.peek() == Some('}') {
            self.pos += 1;
            return Ok(Value::Map(Rc::new(RefCell::new(entries))));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some('"') {
                return Err(self.err("expected string key in JSON object"));
            }
            let key = Value::S(self.parse_string()?);
            self.skip_ws();
            if self.peek() != Some(':') {
                return Err(self.err("expected ':' after key in JSON object"));
            }
            self.pos += 1;
            self.skip_ws();
            let val = self.parse_value()?;
            if let Some((_, existing)) = entries.iter_mut().find(|(k, _)| k.strict_eq(&key)) {
                *existing = val;
            } else {
                entries.push((key, val));
            }
            self.skip_ws();
            match self.peek() {
                Some(',') => self.pos += 1,
                Some('}') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(self.err("expected ',' or '}' in JSON object")),
            }
        }
        Ok(Value::Map(Rc::new(RefCell::new(entries))))
    }
}

fn write_json_value(
    val: &Value,
    out: &mut String,
    depth: usize,
    span: Option<Span>,
) -> Result<(), RuntimeError> {
    if depth > 256 {
        return Err(RuntimeError::new(
            RuntimeErrorKind::ValueError,
            "JSON serialization nesting depth exceeded",
            span,
        ));
    }
    match val {
        Value::Null => out.push_str("null"),
        Value::B(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Ig(n) => out.push_str(&n.to_string()),
        Value::Big(b) => out.push_str(&b.to_string()),
        Value::F(x) => {
            if !x.is_finite() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "cannot serialize non-finite float to JSON",
                    span,
                ));
            }
            out.push_str(&x.to_string());
        }
        Value::C(ch) => write_json_str(&ch.to_string(), out),
        Value::S(s) => write_json_str(s, out),
        Value::List(items) | Value::Set(items) => {
            out.push('[');
            let borrowed = items.borrow();
            for (i, item) in borrowed.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json_value(item, out, depth + 1, span)?;
            }
            out.push(']');
        }
        Value::Tuple(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json_value(item, out, depth + 1, span)?;
            }
            out.push(']');
        }
        Value::Map(pairs) => {
            out.push('{');
            let borrowed = pairs.borrow();
            for (i, (k, v)) in borrowed.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                match k {
                    Value::S(ks) => write_json_str(ks, out),
                    other => {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::TypeError,
                            format!(
                                "JSON object keys must be 's', found '{}'",
                                other.type_name()
                            ),
                            span,
                        ))
                    }
                }
                out.push(':');
                write_json_value(v, out, depth + 1, span)?;
            }
            out.push('}');
        }
        Value::Instance(inst) => {
            out.push('{');
            let ib = inst.borrow();
            let mut public_fields: Vec<(&String, &Value)> = ib
                .fields
                .iter()
                .filter(|(_, slot)| slot.visibility == Visibility::Public)
                .map(|(k, slot)| (k, &slot.value))
                .collect();
            public_fields.sort_by(|a, b| a.0.cmp(b.0));
            for (i, (k, v)) in public_fields.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json_str(k, out);
                out.push(':');
                write_json_value(v, out, depth + 1, span)?;
            }
            out.push('}');
        }
        other => {
            return Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("cannot serialize type '{}' to JSON", other.type_name()),
                span,
            ))
        }
    }
    Ok(())
}

fn write_json_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
