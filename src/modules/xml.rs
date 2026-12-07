use std::cell::RefCell;
use std::rc::Rc;

use crate::diagnostics::Span;
use crate::runtime::{RuntimeError, RuntimeErrorKind, Value};

pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

pub fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

struct XmlParser {
    chars: Vec<char>,
    pos: usize,
    span: Option<Span>,
}

impl XmlParser {
    fn err(&self, msg: impl Into<String>) -> RuntimeError {
        RuntimeError::new(RuntimeErrorKind::ValueError, msg, self.span)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn starts_with(&self, s: &str) -> bool {
        let sc: Vec<char> = s.chars().collect();
        self.chars.get(self.pos..self.pos + sc.len()) == Some(&sc[..])
    }

    fn skip_ws_and_misc(&mut self) {
        loop {
            while let Some(c) = self.peek() {
                if c.is_whitespace() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.starts_with("<!--") {
                self.pos += 4;
                while self.pos < self.chars.len() && !self.starts_with("-->") {
                    self.pos += 1;
                }
                if self.starts_with("-->") {
                    self.pos += 3;
                }
                continue;
            }
            if self.starts_with("<?") {
                self.pos += 2;
                while self.pos < self.chars.len() && !self.starts_with("?>") {
                    self.pos += 1;
                }
                if self.starts_with("?>") {
                    self.pos += 2;
                }
                continue;
            }
            break;
        }
    }

    fn read_name(&mut self) -> Result<String, RuntimeError> {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.') {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(self.err("expected XML identifier"));
        }
        Ok(self.chars[start..self.pos].iter().collect())
    }

    fn parse_element(&mut self, depth: usize) -> Result<Value, RuntimeError> {
        if depth > 256 {
            return Err(self.err("XML nesting depth exceeded"));
        }
        self.skip_ws_and_misc();
        if self.peek() != Some('<') {
            return Err(self.err("expected '<' starting XML element"));
        }
        self.pos += 1;
        let tag = self.read_name()?;
        let mut attrs = Vec::new();
        loop {
            while let Some(c) = self.peek() {
                if c.is_whitespace() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.starts_with("/>") {
                self.pos += 2;
                return Ok(make_xml_node(tag, attrs, String::new(), Vec::new()));
            }
            if self.peek() == Some('>') {
                self.pos += 1;
                break;
            }
            let attr_name = self.read_name()?;
            while let Some(c) = self.peek() {
                if c.is_whitespace() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.peek() != Some('=') {
                return Err(self.err("expected '=' after XML attribute name"));
            }
            self.pos += 1;
            while let Some(c) = self.peek() {
                if c.is_whitespace() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            let quote = match self.peek() {
                Some(q @ ('"' | '\'')) => {
                    self.pos += 1;
                    q
                }
                _ => return Err(self.err("expected quoted XML attribute value")),
            };
            let vstart = self.pos;
            while let Some(c) = self.peek() {
                if c == quote {
                    break;
                }
                self.pos += 1;
            }
            if self.peek() != Some(quote) {
                return Err(self.err("unterminated XML attribute value"));
            }
            let val: String = self.chars[vstart..self.pos].iter().collect();
            self.pos += 1;
            attrs.push((Value::S(attr_name), Value::S(xml_unescape(&val))));
        }

        let mut text = String::new();
        let mut children = Vec::new();
        loop {
            if self.starts_with("</") {
                self.pos += 2;
                let close_tag = self.read_name()?;
                if close_tag != tag {
                    return Err(self.err(format!(
                        "mismatched closing tag '</{}>' for '<{}>'",
                        close_tag, tag
                    )));
                }
                while let Some(c) = self.peek() {
                    if c.is_whitespace() {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                if self.peek() != Some('>') {
                    return Err(self.err("expected '>' after closing tag"));
                }
                self.pos += 1;
                break;
            }
            if self.starts_with("<!--") {
                self.skip_ws_and_misc();
                continue;
            }
            if self.peek() == Some('<') {
                children.push(self.parse_element(depth + 1)?);
            } else if let Some(c) = self.peek() {
                text.push(c);
                self.pos += 1;
            } else {
                return Err(self.err(format!("unexpected EOF before closing '</{}>'", tag)));
            }
        }
        Ok(make_xml_node(
            tag,
            attrs,
            xml_unescape(text.trim()),
            children,
        ))
    }
}

fn make_xml_node(
    tag: String,
    attrs: Vec<(Value, Value)>,
    text: String,
    children: Vec<Value>,
) -> Value {
    Value::Map(Rc::new(RefCell::new(vec![
        (Value::S("tag".into()), Value::S(tag)),
        (
            Value::S("attrs".into()),
            Value::Map(Rc::new(RefCell::new(attrs))),
        ),
        (Value::S("text".into()), Value::S(text)),
        (
            Value::S("children".into()),
            Value::List(Rc::new(RefCell::new(children))),
        ),
    ])))
}

fn stringify_node(val: &Value, span: Option<Span>) -> Result<String, RuntimeError> {
    let Value::Map(ps) = val else {
        return Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            "xml.stringify() expects XML node map",
            span,
        ));
    };
    let pb = ps.borrow();
    let get = |key: &str| -> Option<Value> {
        pb.iter()
            .find(|(k, _)| matches!(k, Value::S(s) if s == key))
            .map(|(_, v)| v.clone())
    };
    let tag = match get("tag") {
        Some(Value::S(s)) => s,
        _ => {
            return Err(RuntimeError::new(
                RuntimeErrorKind::ValueError,
                "XML node missing 'tag' string",
                span,
            ))
        }
    };
    let mut out = format!("<{}", tag);
    if let Some(Value::Map(attrs)) = get("attrs") {
        for (k, v) in attrs.borrow().iter() {
            out.push_str(&format!(
                " {}=\"{}\"",
                k.format_display(),
                xml_escape(&v.format_display())
            ));
        }
    }
    let text = match get("text") {
        Some(Value::S(t)) => t,
        _ => String::new(),
    };
    let children = match get("children") {
        Some(Value::List(cs)) => cs.borrow().clone(),
        _ => Vec::new(),
    };
    if text.is_empty() && children.is_empty() {
        out.push_str("/>");
        return Ok(out);
    }
    out.push('>');
    if !text.is_empty() {
        out.push_str(&xml_escape(&text));
    }
    for c in children {
        out.push_str(&stringify_node(&c, span)?);
    }
    out.push_str(&format!("</{}>", tag));
    Ok(out)
}

/// Dispatch `xml.*` built-in functions.
pub fn call_xml(fname: &str, args: &[Value], span: Option<Span>) -> Result<Value, RuntimeError> {
    match fname {
        "parse" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "xml.parse(text) expects 1 argument",
                    span,
                ));
            }
            let Value::S(ref text) = args[0] else {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "xml.parse() expects string",
                    span,
                ));
            };
            let mut p = XmlParser {
                chars: text.chars().collect(),
                pos: 0,
                span,
            };
            let root = p.parse_element(0)?;
            p.skip_ws_and_misc();
            if p.pos < p.chars.len() {
                return Err(p.err("unexpected trailing content after root XML element"));
            }
            Ok(root)
        }
        "stringify" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "xml.stringify(node) expects 1 argument",
                    span,
                ));
            }
            stringify_node(&args[0], span).map(Value::S)
        }
        "escape" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "xml.escape(text) expects 1 argument",
                    span,
                ));
            }
            match &args[0] {
                Value::S(s) => Ok(Value::S(xml_escape(s))),
                _ => Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "xml.escape() expects string",
                    span,
                )),
            }
        }
        "unescape" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "xml.unescape(text) expects 1 argument",
                    span,
                ));
            }
            match &args[0] {
                Value::S(s) => Ok(Value::S(xml_unescape(s))),
                _ => Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "xml.unescape() expects string",
                    span,
                )),
            }
        }
        other => Err(RuntimeError::new(
            RuntimeErrorKind::NameError,
            format!("xml has no function '{}'", other),
            span,
        )),
    }
}
