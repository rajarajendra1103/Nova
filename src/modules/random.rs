use std::cell::Cell;
use std::rc::Rc;

use crate::diagnostics::Span;
use crate::runtime::{RuntimeError, RuntimeErrorKind, Value};

thread_local! {
    static RNG_STATE: Cell<u64> = const { Cell::new(0x9E37_79B9_7F4A_7C15) };
}

fn next_u64() -> u64 {
    RNG_STATE.with(|cell| {
        let mut x = cell.get();
        if x == 0 {
            x = 0x9E37_79B9_7F4A_7C15;
        }
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        cell.set(x);
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    })
}

fn next_f64() -> f64 {
    let bits = next_u64() >> 11;
    (bits as f64) / ((1_u64 << 53) as f64)
}

fn as_float(v: &Value, name: &str, span: Option<Span>) -> Result<f64, RuntimeError> {
    match v {
        Value::Ig(n) => Ok(*n as f64),
        Value::F(x) => Ok(*x),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("{}() expects numeric arguments", name),
            span,
        )),
    }
}

fn as_ig(v: &Value, name: &str, span: Option<Span>) -> Result<i64, RuntimeError> {
    match v {
        Value::Ig(n) => Ok(*n),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("{}() expects integer arguments", name),
            span,
        )),
    }
}

/// Dispatch `random.*` built-in functions.
pub fn call_random(fname: &str, args: &[Value], span: Option<Span>) -> Result<Value, RuntimeError> {
    match fname {
        "seed" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "random.seed(n) expects 1 argument",
                    span,
                ));
            }
            let s = as_ig(&args[0], "random.seed", span)? as u64;
            let mixed = s.wrapping_add(0x9E37_79B9_7F4A_7C15) | 1;
            RNG_STATE.with(|cell| cell.set(mixed));
            Ok(Value::Void)
        }
        "random" => {
            if !args.is_empty() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "random.random() takes no arguments",
                    span,
                ));
            }
            Ok(Value::F(next_f64()))
        }
        "uniform" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "random.uniform(a, b) expects 2 arguments",
                    span,
                ));
            }
            let a = as_float(&args[0], "random.uniform", span)?;
            let b = as_float(&args[1], "random.uniform", span)?;
            Ok(Value::F(a + (b - a) * next_f64()))
        }
        "randint" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "random.randint(a, b) expects 2 arguments",
                    span,
                ));
            }
            let a = as_ig(&args[0], "random.randint", span)?;
            let b = as_ig(&args[1], "random.randint", span)?;
            if a > b {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "random.randint(a, b) requires a <= b",
                    span,
                ));
            }
            let span_len = (b as i128 - a as i128 + 1) as u64;
            let offset = (next_u64() % span_len) as i128;
            Ok(Value::Ig((a as i128 + offset) as i64))
        }
        "randrange" => {
            if args.len() < 2 || args.len() > 3 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "random.randrange(start, stop, [step]) expects 2 or 3 arguments",
                    span,
                ));
            }
            let start = as_ig(&args[0], "random.randrange", span)?;
            let stop = as_ig(&args[1], "random.randrange", span)?;
            let step = if args.len() == 3 {
                as_ig(&args[2], "random.randrange", span)?
            } else {
                1
            };
            if step <= 0 || start >= stop {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "invalid randrange bounds/step",
                    span,
                ));
            }
            let count = ((stop - start + step - 1) / step) as u64;
            let idx = (next_u64() % count) as i64;
            Ok(Value::Ig(start + idx * step))
        }
        "choice" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "random.choice(seq) expects 1 argument",
                    span,
                ));
            }
            match &args[0] {
                Value::List(xs) => {
                    let b = xs.borrow();
                    if b.is_empty() {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::IndexError,
                            "cannot choose from an empty list",
                            span,
                        ));
                    }
                    let idx = (next_u64() as usize) % b.len();
                    Ok(b[idx].clone())
                }
                Value::Tuple(xs) => {
                    if xs.is_empty() {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::IndexError,
                            "cannot choose from an empty tuple",
                            span,
                        ));
                    }
                    let idx = (next_u64() as usize) % xs.len();
                    Ok(xs[idx].clone())
                }
                Value::S(s) => {
                    let chars: Vec<char> = s.chars().collect();
                    if chars.is_empty() {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::IndexError,
                            "cannot choose from an empty string",
                            span,
                        ));
                    }
                    let idx = (next_u64() as usize) % chars.len();
                    Ok(Value::S(chars[idx].to_string()))
                }
                _ => Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "random.choice() expects list, tuple, or string",
                    span,
                )),
            }
        }
        "shuffle" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "random.shuffle(list) expects 1 argument",
                    span,
                ));
            }
            match &args[0] {
                Value::List(xs) => {
                    let mut b = xs.borrow_mut();
                    let n = b.len();
                    for i in (1..n).rev() {
                        let j = (next_u64() as usize) % (i + 1);
                        b.swap(i, j);
                    }
                    Ok(Value::Void)
                }
                _ => Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "random.shuffle() requires a mutable list",
                    span,
                )),
            }
        }
        "sample" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "random.sample(seq, k) expects 2 arguments",
                    span,
                ));
            }
            let k_ig = as_ig(&args[1], "random.sample", span)?;
            if k_ig < 0 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "random.sample() sample size cannot be negative",
                    span,
                ));
            }
            let k = k_ig as usize;
            let mut pool = match &args[0] {
                Value::List(xs) => xs.borrow().clone(),
                Value::Tuple(xs) => xs.clone(),
                Value::Set(xs) => xs.borrow().clone(),
                _ => {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "random.sample() expects list, tuple, or set",
                        span,
                    ))
                }
            };
            if k > pool.len() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "random.sample() k larger than population",
                    span,
                ));
            }
            for i in 0..k {
                let j = i + ((next_u64() as usize) % (pool.len() - i));
                pool.swap(i, j);
            }
            pool.truncate(k);
            Ok(Value::List(Rc::new(std::cell::RefCell::new(pool))))
        }
        other => Err(RuntimeError::new(
            RuntimeErrorKind::NameError,
            format!("random has no function '{}'", other),
            span,
        )),
    }
}
