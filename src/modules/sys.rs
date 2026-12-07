use std::cell::RefCell;
use std::process::Command;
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

/// Dispatch `sys.*` built-in functions.
pub fn call_sys(fname: &str, args: &[Value], span: Option<Span>) -> Result<Value, RuntimeError> {
    match fname {
        "platform" => Ok(Value::S(std::env::consts::OS.to_string())),
        "arch" => Ok(Value::S(std::env::consts::ARCH.to_string())),
        "version" => Ok(Value::S(env!("CARGO_PKG_VERSION").to_string())),
        "pid" => Ok(Value::Ig(std::process::id() as i64)),
        "args" => {
            let list: Vec<Value> = std::env::args().map(Value::S).collect();
            Ok(Value::List(Rc::new(RefCell::new(list))))
        }
        "cwd" => std::env::current_dir()
            .map(|p| Value::S(p.to_string_lossy().into_owned()))
            .map_err(|e| {
                RuntimeError::new(
                    RuntimeErrorKind::FileError,
                    format!("cannot read current directory: {}", e),
                    span,
                )
            }),
        "env_get" => {
            if args.is_empty() || args.len() > 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "sys.env_get(key, [default]) expects 1 or 2 arguments",
                    span,
                ));
            }
            let key = expect_str(&args[0], "sys.env_get", span)?;
            match std::env::var(key) {
                Ok(v) => Ok(Value::S(v)),
                Err(_) => Ok(args.get(1).cloned().unwrap_or(Value::Null)),
            }
        }
        "env_set" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "sys.env_set(key, val) expects 2 arguments",
                    span,
                ));
            }
            let key = expect_str(&args[0], "sys.env_set", span)?;
            let val = expect_str(&args[1], "sys.env_set", span)?;
            std::env::set_var(key, val);
            Ok(Value::Void)
        }
        "env_has" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "sys.env_has(key) expects 1 argument",
                    span,
                ));
            }
            let key = expect_str(&args[0], "sys.env_has", span)?;
            Ok(Value::B(std::env::var_os(key).is_some()))
        }
        "exec" => {
            if args.is_empty() || args.len() > 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "sys.exec(program, [args]) expects 1 or 2 arguments",
                    span,
                ));
            }
            let prog = expect_str(&args[0], "sys.exec", span)?;
            let mut cmd = Command::new(prog);
            if let Some(arg_val) = args.get(1) {
                let list = match arg_val {
                    Value::List(xs) => xs.borrow().clone(),
                    Value::Tuple(xs) => xs.clone(),
                    _ => {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::TypeError,
                            "sys.exec() args must be list[s]",
                            span,
                        ))
                    }
                };
                for item in &list {
                    cmd.arg(expect_str(item, "sys.exec", span)?);
                }
            }
            let out = cmd.output().map_err(|e| {
                RuntimeError::new(
                    RuntimeErrorKind::RuntimeError,
                    format!("sys.exec('{}') failed: {}", prog, e),
                    span,
                )
            })?;
            let code = out.status.code().unwrap_or(-1) as i64;
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            Ok(Value::Map(Rc::new(RefCell::new(vec![
                (Value::S("code".into()), Value::Ig(code)),
                (Value::S("stdout".into()), Value::S(stdout)),
                (Value::S("stderr".into()), Value::S(stderr)),
            ]))))
        }
        other => Err(RuntimeError::new(
            RuntimeErrorKind::NameError,
            format!("sys has no function '{}'", other),
            span,
        )),
    }
}
