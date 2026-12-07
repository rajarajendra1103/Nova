use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::diagnostics::Span;
use crate::runtime::{RuntimeError, RuntimeErrorKind, Value};

static PROCESS_START: OnceLock<Instant> = OnceLock::new();

fn start_instant() -> &'static Instant {
    PROCESS_START.get_or_init(Instant::now)
}

fn unix_duration() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

fn format_utc_timestamp(secs_total: i64) -> String {
    let days = secs_total.div_euclid(86_400);
    let rem = secs_total.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    // Howard Hinnant civil-from-days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };

    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        year, m, d, hour, minute, second
    )
}

/// Dispatch `time.*` built-in functions.
pub fn call_time(fname: &str, args: &[Value], span: Option<Span>) -> Result<Value, RuntimeError> {
    match fname {
        "now" | "time" => {
            if !args.is_empty() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    format!("time.{}() takes no arguments", fname),
                    span,
                ));
            }
            Ok(Value::F(unix_duration().as_secs_f64()))
        }
        "time_ms" => {
            if !args.is_empty() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "time.time_ms() takes no arguments",
                    span,
                ));
            }
            Ok(Value::Ig(unix_duration().as_millis() as i64))
        }
        "time_ns" => {
            if !args.is_empty() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "time.time_ns() takes no arguments",
                    span,
                ));
            }
            Ok(Value::Ig(unix_duration().as_nanos() as i64))
        }
        "monotonic" => {
            if !args.is_empty() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "time.monotonic() takes no arguments",
                    span,
                ));
            }
            Ok(Value::F(start_instant().elapsed().as_secs_f64()))
        }
        "sleep" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "time.sleep(secs) expects 1 argument",
                    span,
                ));
            }
            let secs = match &args[0] {
                Value::Ig(n) => *n as f64,
                Value::F(x) => *x,
                _ => {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "time.sleep() expects numeric seconds",
                        span,
                    ))
                }
            };
            if secs < 0.0 || !secs.is_finite() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "time.sleep() requires finite non-negative seconds",
                    span,
                ));
            }
            thread::sleep(Duration::from_secs_f64(secs));
            Ok(Value::Void)
        }
        "sleep_ms" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "time.sleep_ms(ms) expects 1 argument",
                    span,
                ));
            }
            let ms = match &args[0] {
                Value::Ig(n) if *n >= 0 => *n as u64,
                Value::Ig(_) => {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "time.sleep_ms() requires non-negative milliseconds",
                        span,
                    ))
                }
                _ => {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "time.sleep_ms() expects integer milliseconds",
                        span,
                    ))
                }
            };
            thread::sleep(Duration::from_millis(ms));
            Ok(Value::Void)
        }
        "elapsed_ms" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "time.elapsed_ms(start_monotonic) expects 1 argument",
                    span,
                ));
            }
            let start = match &args[0] {
                Value::Ig(n) => *n as f64,
                Value::F(x) => *x,
                _ => {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "time.elapsed_ms() expects numeric monotonic timestamp",
                        span,
                    ))
                }
            };
            let now_mono = start_instant().elapsed().as_secs_f64();
            Ok(Value::F((now_mono - start) * 1000.0))
        }
        "format_utc" => {
            if args.len() > 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "time.format_utc([secs]) takes at most 1 argument",
                    span,
                ));
            }
            let ts = match args.first() {
                Some(Value::Ig(n)) => *n,
                Some(Value::F(x)) => *x as i64,
                Some(_) => {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "time.format_utc() expects numeric timestamp",
                        span,
                    ))
                }
                None => unix_duration().as_secs() as i64,
            };
            Ok(Value::S(format_utc_timestamp(ts)))
        }
        other => Err(RuntimeError::new(
            RuntimeErrorKind::NameError,
            format!("time has no function '{}'", other),
            span,
        )),
    }
}
