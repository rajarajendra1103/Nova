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

fn cmd_output_to_map(out: std::process::Output) -> Value {
    let code = out.status.code().unwrap_or(-1) as i64;
    let ok = out.status.success();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    Value::Map(Rc::new(RefCell::new(vec![
        (Value::S("code".into()), Value::Ig(code)),
        (Value::S("ok".into()), Value::B(ok)),
        (Value::S("stdout".into()), Value::S(stdout)),
        (Value::S("stderr".into()), Value::S(stderr)),
    ])))
}

/// Dispatch `process.*` built-in functions.
pub fn call_process(
    fname: &str,
    args: &[Value],
    span: Option<Span>,
) -> Result<Value, RuntimeError> {
    match fname {
        "pid" => Ok(Value::Ig(std::process::id() as i64)),
        "run" => {
            if args.is_empty() || args.len() > 4 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "process.run(program, [args], [cwd], [env]) expects 1..=4 arguments",
                    span,
                ));
            }
            let prog = expect_str(&args[0], "process.run", span)?;
            let mut cmd = Command::new(prog);
            if let Some(arg_val) = args.get(1) {
                match arg_val {
                    Value::Null => {}
                    Value::List(xs) => {
                        for item in xs.borrow().iter() {
                            cmd.arg(expect_str(item, "process.run", span)?);
                        }
                    }
                    Value::Tuple(xs) => {
                        for item in xs {
                            cmd.arg(expect_str(item, "process.run", span)?);
                        }
                    }
                    _ => {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::TypeError,
                            "process.run() args must be list[s]",
                            span,
                        ))
                    }
                }
            }
            if let Some(cwd_val) = args.get(2) {
                if !matches!(cwd_val, Value::Null) {
                    cmd.current_dir(expect_str(cwd_val, "process.run", span)?);
                }
            }
            if let Some(Value::Map(ps)) = args.get(3) {
                for (k, v) in ps.borrow().iter() {
                    cmd.env(k.format_display(), v.format_display());
                }
            }
            let out = cmd.output().map_err(|e| {
                RuntimeError::new(
                    RuntimeErrorKind::RuntimeError,
                    format!("process.run('{}') failed: {}", prog, e),
                    span,
                )
            })?;
            Ok(cmd_output_to_map(out))
        }
        "shell" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "process.shell(command) expects 1 argument",
                    span,
                ));
            }
            let line = expect_str(&args[0], "process.shell", span)?;
            let mut cmd = if cfg!(windows) {
                let mut c = Command::new("cmd");
                c.args(["/C", line]);
                c
            } else {
                let mut c = Command::new("sh");
                c.args(["-c", line]);
                c
            };
            let out = cmd.output().map_err(|e| {
                RuntimeError::new(
                    RuntimeErrorKind::RuntimeError,
                    format!("process.shell() failed: {}", e),
                    span,
                )
            })?;
            Ok(cmd_output_to_map(out))
        }
        other => Err(RuntimeError::new(
            RuntimeErrorKind::NameError,
            format!("process has no function '{}'", other),
            span,
        )),
    }
}
