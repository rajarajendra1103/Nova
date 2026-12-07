use std::path::{Component, Path, PathBuf};

use crate::diagnostics::Span;
use crate::runtime::{RuntimeError, RuntimeErrorKind, Value};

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

fn normalize_lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Dispatch `path.*` built-in functions.
pub fn call_path(
    fname: &str,
    args: &[Value],
    base_dir: &Path,
    span: Option<Span>,
) -> Result<Value, RuntimeError> {
    match fname {
        "join" => {
            if args.is_empty() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "path.join() expects at least 1 segment",
                    span,
                ));
            }
            let mut pb = PathBuf::new();
            for arg in args {
                pb.push(expect_str(arg, "path.join", span)?);
            }
            Ok(Value::S(pb.to_string_lossy().into_owned()))
        }
        "basename" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "path.basename(p) expects 1 argument",
                    span,
                ));
            }
            let p = Path::new(expect_str(&args[0], "path.basename", span)?);
            let name = p
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok(Value::S(name))
        }
        "dirname" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "path.dirname(p) expects 1 argument",
                    span,
                ));
            }
            let p = Path::new(expect_str(&args[0], "path.dirname", span)?);
            let dir = p
                .parent()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok(Value::S(dir))
        }
        "ext" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "path.ext(p) expects 1 argument",
                    span,
                ));
            }
            let p = Path::new(expect_str(&args[0], "path.ext", span)?);
            let ext = p
                .extension()
                .map(|s| format!(".{}", s.to_string_lossy()))
                .unwrap_or_default();
            Ok(Value::S(ext))
        }
        "stem" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "path.stem(p) expects 1 argument",
                    span,
                ));
            }
            let p = Path::new(expect_str(&args[0], "path.stem", span)?);
            let stem = p
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok(Value::S(stem))
        }
        "normalize" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "path.normalize(p) expects 1 argument",
                    span,
                ));
            }
            let p = Path::new(expect_str(&args[0], "path.normalize", span)?);
            Ok(Value::S(
                normalize_lexical(p).to_string_lossy().into_owned(),
            ))
        }
        "abs" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "path.abs(p) expects 1 argument",
                    span,
                ));
            }
            let raw = Path::new(expect_str(&args[0], "path.abs", span)?);
            let joined = if raw.is_absolute() {
                raw.to_path_buf()
            } else {
                base_dir.join(raw)
            };
            let resolved = joined
                .canonicalize()
                .unwrap_or_else(|_| normalize_lexical(&joined));
            Ok(Value::S(resolved.to_string_lossy().into_owned()))
        }
        "is_abs" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "path.is_abs(p) expects 1 argument",
                    span,
                ));
            }
            let p = Path::new(expect_str(&args[0], "path.is_abs", span)?);
            Ok(Value::B(p.is_absolute()))
        }
        "split" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "path.split(p) expects 1 argument",
                    span,
                ));
            }
            let p = Path::new(expect_str(&args[0], "path.split", span)?);
            let dir = p
                .parent()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let base = p
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok(Value::Tuple(vec![Value::S(dir), Value::S(base)]))
        }
        "sep" => Ok(Value::S(std::path::MAIN_SEPARATOR.to_string())),
        other => Err(RuntimeError::new(
            RuntimeErrorKind::NameError,
            format!("path has no function '{}'", other),
            span,
        )),
    }
}
