use std::cell::RefCell;
use std::rc::Rc;

use crate::diagnostics::Span;
use crate::runtime::{RuntimeError, RuntimeErrorKind, Value};

fn parse_csv_rows(text: &str, span: Option<Span>) -> Result<Vec<Vec<String>>, RuntimeError> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut in_quotes = false;
    let mut field_started = false;

    while i < chars.len() {
        let ch = chars[i];
        if in_quotes {
            if ch == '"' {
                if chars.get(i + 1) == Some(&'"') {
                    field.push('"');
                    i += 2;
                    continue;
                } else {
                    in_quotes = false;
                    i += 1;
                    continue;
                }
            }
            field.push(ch);
            i += 1;
        } else {
            match ch {
                '"' if !field_started => {
                    in_quotes = true;
                    field_started = true;
                    i += 1;
                }
                ',' => {
                    row.push(std::mem::take(&mut field));
                    field_started = false;
                    i += 1;
                }
                '\r' => {
                    if chars.get(i + 1) == Some(&'\n') {
                        i += 1;
                    }
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                    field_started = false;
                    i += 1;
                }
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                    field_started = false;
                    i += 1;
                }
                other => {
                    field.push(other);
                    field_started = true;
                    i += 1;
                }
            }
        }
    }
    if in_quotes {
        return Err(RuntimeError::new(
            RuntimeErrorKind::ValueError,
            "unterminated quoted field in CSV",
            span,
        ));
    }
    if field_started || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}

fn csv_escape_field(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Dispatch `csv.*` built-in functions.
pub fn call_csv(fname: &str, args: &[Value], span: Option<Span>) -> Result<Value, RuntimeError> {
    match fname {
        "parse" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "csv.parse(text) expects 1 argument",
                    span,
                ));
            }
            let Value::S(ref text) = args[0] else {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "csv.parse() expects string",
                    span,
                ));
            };
            let rows = parse_csv_rows(text, span)?;
            let out = rows
                .into_iter()
                .map(|r| Value::List(Rc::new(RefCell::new(r.into_iter().map(Value::S).collect()))))
                .collect();
            Ok(Value::List(Rc::new(RefCell::new(out))))
        }
        "parse_maps" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "csv.parse_maps(text) expects 1 argument",
                    span,
                ));
            }
            let Value::S(ref text) = args[0] else {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "csv.parse_maps() expects string",
                    span,
                ));
            };
            let rows = parse_csv_rows(text, span)?;
            if rows.is_empty() {
                return Ok(Value::List(Rc::new(RefCell::new(Vec::new()))));
            }
            let headers = &rows[0];
            let mut records = Vec::with_capacity(rows.len().saturating_sub(1));
            for row in rows.iter().skip(1) {
                let mut pairs = Vec::with_capacity(headers.len());
                for (idx, h) in headers.iter().enumerate() {
                    let val = row.get(idx).cloned().unwrap_or_default();
                    pairs.push((Value::S(h.clone()), Value::S(val)));
                }
                records.push(Value::Map(Rc::new(RefCell::new(pairs))));
            }
            Ok(Value::List(Rc::new(RefCell::new(records))))
        }
        "stringify" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "csv.stringify(rows) expects 1 argument",
                    span,
                ));
            }
            let rows = match &args[0] {
                Value::List(xs) => xs.borrow().clone(),
                Value::Tuple(xs) => xs.clone(),
                _ => {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "csv.stringify() expects list of rows",
                        span,
                    ))
                }
            };
            let mut lines = Vec::with_capacity(rows.len());
            for row_val in rows {
                let cells = match row_val {
                    Value::List(xs) => xs.borrow().clone(),
                    Value::Tuple(xs) => xs,
                    _ => {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::TypeError,
                            "each CSV row must be a list or tuple",
                            span,
                        ))
                    }
                };
                let encoded: Vec<String> = cells
                    .iter()
                    .map(|c| csv_escape_field(&c.format_display()))
                    .collect();
                lines.push(encoded.join(","));
            }
            Ok(Value::S(lines.join("\n")))
        }
        "stringify_maps" => {
            if args.is_empty() || args.len() > 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "csv.stringify_maps(records, [headers]) expects 1 or 2 arguments",
                    span,
                ));
            }
            let records = match &args[0] {
                Value::List(xs) => xs.borrow().clone(),
                Value::Tuple(xs) => xs.clone(),
                _ => {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "csv.stringify_maps() expects list of maps",
                        span,
                    ))
                }
            };
            let headers: Vec<String> = if let Some(hv) = args.get(1) {
                match hv {
                    Value::List(xs) => xs.borrow().iter().map(Value::format_display).collect(),
                    Value::Tuple(xs) => xs.iter().map(Value::format_display).collect(),
                    _ => {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::TypeError,
                            "headers must be a list of strings",
                            span,
                        ))
                    }
                }
            } else if let Some(Value::Map(first)) = records.first() {
                first
                    .borrow()
                    .iter()
                    .map(|(k, _)| k.format_display())
                    .collect()
            } else {
                Vec::new()
            };
            if headers.is_empty() {
                return Ok(Value::S(String::new()));
            }
            let mut lines = vec![headers
                .iter()
                .map(|h| csv_escape_field(h))
                .collect::<Vec<_>>()
                .join(",")];
            for rec in records {
                let Value::Map(ps) = rec else {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "each record in csv.stringify_maps() must be a map",
                        span,
                    ));
                };
                let pb = ps.borrow();
                let line: Vec<String> = headers
                    .iter()
                    .map(|h| {
                        let v = pb
                            .iter()
                            .find(|(k, _)| k.format_display() == *h)
                            .map(|(_, val)| val.format_display())
                            .unwrap_or_default();
                        csv_escape_field(&v)
                    })
                    .collect();
                lines.push(line.join(","));
            }
            Ok(Value::S(lines.join("\n")))
        }
        other => Err(RuntimeError::new(
            RuntimeErrorKind::NameError,
            format!("csv has no function '{}'", other),
            span,
        )),
    }
}
