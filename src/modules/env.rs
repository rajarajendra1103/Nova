use std::cell::RefCell;
use std::fs;
use std::path::Path;
use std::rc::Rc;

use crate::diagnostics::Span;
use crate::runtime::{RuntimeError, RuntimeErrorKind, Value};

fn expect_str<'a>(v: &'a Value, fname: &str, span: Option<Span>) -> Result<&'a str, RuntimeError> {
    match v {
        Value::S(s) => Ok(s.as_str()),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("{}() expects string argument", fname),
            span,
        )),
    }
}

fn parse_dotenv(content: &str) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map(str::trim).unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim().to_string();
        if key.is_empty() {
            continue;
        }
        let mut val = v.trim().to_string();
        if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
            || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
        {
            val = val[1..val.len() - 1].to_string();
        } else if let Some((before_cmt, _)) = val.split_once('#') {
            val = before_cmt.trim().to_string();
        }
        entries.push((key, val));
    }
    entries
}

/// Dispatch `env.*` built-in functions (environment variables + `.env` config).
pub fn call_env(
    fname: &str,
    args: &[Value],
    base_dir: &Path,
    span: Option<Span>,
) -> Result<Value, RuntimeError> {
    match fname {
        "get" => {
            if args.is_empty() || args.len() > 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "env.get(key, [default]) expects 1 or 2 arguments",
                    span,
                ));
            }
            let key = expect_str(&args[0], "env.get", span)?;
            match std::env::var(key) {
                Ok(v) => Ok(Value::S(v)),
                Err(_) => Ok(args.get(1).cloned().unwrap_or(Value::Null)),
            }
        }
        "set" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "env.set(key, val) expects 2 arguments",
                    span,
                ));
            }
            let key = expect_str(&args[0], "env.set", span)?;
            let val = expect_str(&args[1], "env.set", span)?;
            std::env::set_var(key, val);
            Ok(Value::Void)
        }
        "has" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "env.has(key) expects 1 argument",
                    span,
                ));
            }
            let key = expect_str(&args[0], "env.has", span)?;
            Ok(Value::B(std::env::var_os(key).is_some()))
        }
        "remove" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "env.remove(key) expects 1 argument",
                    span,
                ));
            }
            let key = expect_str(&args[0], "env.remove", span)?;
            std::env::remove_var(key);
            Ok(Value::Void)
        }
        "all" => {
            let pairs: Vec<(Value, Value)> = std::env::vars()
                .map(|(k, v)| (Value::S(k), Value::S(v)))
                .collect();
            Ok(Value::Map(Rc::new(RefCell::new(pairs))))
        }
        "get_ig" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "env.get_ig(key, default) expects 2 arguments",
                    span,
                ));
            }
            let key = expect_str(&args[0], "env.get_ig", span)?;
            let Value::Ig(def) = args[1] else {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "env.get_ig() default must be integer 'ig'",
                    span,
                ));
            };
            match std::env::var(key) {
                Ok(v) => v.trim().parse::<i64>().map(Value::Ig).map_err(|_| {
                    RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!("env var '{}' = '{}' is not an integer", key, v),
                        span,
                    )
                }),
                Err(_) => Ok(Value::Ig(def)),
            }
        }
        "get_b" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "env.get_b(key, default) expects 2 arguments",
                    span,
                ));
            }
            let key = expect_str(&args[0], "env.get_b", span)?;
            let Value::B(def) = args[1] else {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "env.get_b() default must be boolean 'b'",
                    span,
                ));
            };
            match std::env::var(key) {
                Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => Ok(Value::B(true)),
                    "0" | "false" | "no" | "off" => Ok(Value::B(false)),
                    _ => Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!("env var '{}' = '{}' is not a boolean", key, v),
                        span,
                    )),
                },
                Err(_) => Ok(Value::B(def)),
            }
        }
        "load_dotenv" => {
            if args.len() > 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "env.load_dotenv([path]) expects 0 or 1 argument",
                    span,
                ));
            }
            let raw_path = if let Some(v) = args.first() {
                expect_str(v, "env.load_dotenv", span)?
            } else {
                ".env"
            };
            let full = if Path::new(raw_path).is_absolute() {
                Path::new(raw_path).to_path_buf()
            } else {
                base_dir.join(raw_path)
            };
            let content = fs::read_to_string(&full).map_err(|e| {
                RuntimeError::new(
                    RuntimeErrorKind::FileError,
                    format!("cannot read dotenv '{}': {}", full.display(), e),
                    span,
                )
            })?;
            let pairs = parse_dotenv(&content);
            let mut map_entries = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                std::env::set_var(&k, &v);
                map_entries.push((Value::S(k), Value::S(v)));
            }
            Ok(Value::Map(Rc::new(RefCell::new(map_entries))))
        }
        other => Err(RuntimeError::new(
            RuntimeErrorKind::NameError,
            format!("env has no function '{}'", other),
            span,
        )),
    }
}
