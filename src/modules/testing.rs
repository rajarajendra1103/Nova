use crate::diagnostics::Span;
use crate::runtime::{RuntimeError, RuntimeErrorKind, Value};

fn as_f64(v: &Value, fname: &str, span: Option<Span>) -> Result<f64, RuntimeError> {
    match v {
        Value::Ig(n) => Ok(*n as f64),
        Value::F(x) => Ok(*x),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("{}() expects numeric values", fname),
            span,
        )),
    }
}

/// Dispatch non-callback `testing.*` helpers (`testing.assert_throws` is handled by Interpreter).
pub fn call_testing(
    fname: &str,
    args: &[Value],
    span: Option<Span>,
) -> Result<Value, RuntimeError> {
    match fname {
        "assert_ne" => {
            if args.len() < 2 || args.len() > 3 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "testing.assert_ne(a, b, [msg]) expects 2 or 3 arguments",
                    span,
                ));
            }
            if args[0].strict_eq(&args[1]) {
                let msg = args.get(2).map(Value::format_display).unwrap_or_else(|| {
                    format!(
                        "assert_ne failed: {} == {}",
                        args[0].format_repr(),
                        args[1].format_repr()
                    )
                });
                return Err(RuntimeError::new(
                    RuntimeErrorKind::AssertionError,
                    msg,
                    span,
                ));
            }
            Ok(Value::Void)
        }
        "assert_true" => {
            if args.is_empty() || args.len() > 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "testing.assert_true(cond, [msg]) expects 1 or 2 arguments",
                    span,
                ));
            }
            if !matches!(args[0], Value::B(true)) {
                let msg = args
                    .get(1)
                    .map(Value::format_display)
                    .unwrap_or_else(|| "expected true".to_string());
                return Err(RuntimeError::new(
                    RuntimeErrorKind::AssertionError,
                    msg,
                    span,
                ));
            }
            Ok(Value::Void)
        }
        "assert_false" => {
            if args.is_empty() || args.len() > 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "testing.assert_false(cond, [msg]) expects 1 or 2 arguments",
                    span,
                ));
            }
            if !matches!(args[0], Value::B(false)) {
                let msg = args
                    .get(1)
                    .map(Value::format_display)
                    .unwrap_or_else(|| "expected false".to_string());
                return Err(RuntimeError::new(
                    RuntimeErrorKind::AssertionError,
                    msg,
                    span,
                ));
            }
            Ok(Value::Void)
        }
        "assert_approx" => {
            if args.len() < 2 || args.len() > 4 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "testing.assert_approx(a, b, [tol], [msg]) expects 2..=4 arguments",
                    span,
                ));
            }
            let a = as_f64(&args[0], "testing.assert_approx", span)?;
            let b = as_f64(&args[1], "testing.assert_approx", span)?;
            let tol = match args.get(2) {
                Some(Value::S(_)) | None => 1e-6,
                Some(v) => as_f64(v, "testing.assert_approx", span)?,
            };
            if (a - b).abs() > tol {
                let custom_msg = args.get(3).or_else(|| match args.get(2) {
                    Some(v @ Value::S(_)) => Some(v),
                    _ => None,
                });
                let msg = custom_msg
                    .map(Value::format_display)
                    .unwrap_or_else(|| format!("assert_approx failed: |{} - {}| > {}", a, b, tol));
                return Err(RuntimeError::new(
                    RuntimeErrorKind::AssertionError,
                    msg,
                    span,
                ));
            }
            Ok(Value::Void)
        }
        "fail" => {
            let msg = args
                .first()
                .map(Value::format_display)
                .unwrap_or_else(|| "test failed explicitly".to_string());
            Err(RuntimeError::new(
                RuntimeErrorKind::AssertionError,
                msg,
                span,
            ))
        }
        other => Err(RuntimeError::new(
            RuntimeErrorKind::NameError,
            format!("testing has no function '{}'", other),
            span,
        )),
    }
}
