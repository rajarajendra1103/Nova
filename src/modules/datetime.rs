use std::cell::RefCell;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::diagnostics::Span;
use crate::runtime::{RuntimeError, RuntimeErrorKind, Value};

pub fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

pub fn days_in_month_num(year: i64, month: i64) -> Option<i64> {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
        4 | 6 | 9 | 11 => Some(30),
        2 => Some(if is_leap(year) { 29 } else { 28 }),
        _ => None,
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}

fn weekday_name(days: i64) -> &'static str {
    // 1970-01-01 was Thursday (index 4 in Sun=0..Sat=6, here Mon=0..Sun=6 -> 3)
    match (days + 3).rem_euclid(7) {
        0 => "Monday",
        1 => "Tuesday",
        2 => "Wednesday",
        3 => "Thursday",
        4 => "Friday",
        5 => "Saturday",
        _ => "Sunday",
    }
}

fn build_dt_map(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> Value {
    let days = days_from_civil(year, month, day);
    let ts = days * 86_400 + hour * 3600 + minute * 60 + second;
    let iso = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year, month, day, hour, minute, second
    );
    Value::Map(Rc::new(RefCell::new(vec![
        (Value::S("year".into()), Value::Ig(year)),
        (Value::S("month".into()), Value::Ig(month)),
        (Value::S("day".into()), Value::Ig(day)),
        (Value::S("hour".into()), Value::Ig(hour)),
        (Value::S("minute".into()), Value::Ig(minute)),
        (Value::S("second".into()), Value::Ig(second)),
        (
            Value::S("weekday".into()),
            Value::S(weekday_name(days).into()),
        ),
        (Value::S("is_leap".into()), Value::B(is_leap(year))),
        (Value::S("timestamp".into()), Value::Ig(ts)),
        (Value::S("iso".into()), Value::S(iso)),
    ])))
}

fn dt_from_timestamp(ts: i64) -> Value {
    let days = ts.div_euclid(86_400);
    let rem = ts.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    build_dt_map(y, m, d, rem / 3600, (rem % 3600) / 60, rem % 60)
}

fn validate_components(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    span: Option<Span>,
) -> Result<(), RuntimeError> {
    let Some(max_day) = days_in_month_num(year, month) else {
        return Err(RuntimeError::new(
            RuntimeErrorKind::ValueError,
            format!("month {} out of range 1..=12", month),
            span,
        ));
    };
    if day < 1 || day > max_day {
        return Err(RuntimeError::new(
            RuntimeErrorKind::ValueError,
            format!(
                "day {} out of range 1..={} for {}-{:02}",
                day, max_day, year, month
            ),
            span,
        ));
    }
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=59).contains(&second) {
        return Err(RuntimeError::new(
            RuntimeErrorKind::ValueError,
            "time-of-day field out of valid range",
            span,
        ));
    }
    Ok(())
}

fn extract_timestamp(v: &Value, fname: &str, span: Option<Span>) -> Result<i64, RuntimeError> {
    match v {
        Value::Ig(ts) => Ok(*ts),
        Value::F(ts) => Ok(*ts as i64),
        Value::Map(ps) => {
            for (k, val) in ps.borrow().iter() {
                if matches!(k, Value::S(s) if s == "timestamp") {
                    if let Value::Ig(ts) = val {
                        return Ok(*ts);
                    }
                }
            }
            Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("{}() map must be a datetime object", fname),
                span,
            ))
        }
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("{}() expects datetime map or timestamp", fname),
            span,
        )),
    }
}

fn expect_ig(v: &Value, fname: &str, span: Option<Span>) -> Result<i64, RuntimeError> {
    match v {
        Value::Ig(n) => Ok(*n),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("{}() expects integer arguments", fname),
            span,
        )),
    }
}

fn parse_iso_str(raw: &str, span: Option<Span>) -> Result<Value, RuntimeError> {
    let s = raw.trim().trim_end_matches('Z');
    let (date_part, time_part) =
        if let Some((d, t)) = s.split_once('T').or_else(|| s.split_once(' ')) {
            (d, Some(t))
        } else {
            (s, None)
        };
    let dparts: Vec<&str> = date_part.split('-').collect();
    if dparts.len() != 3 {
        return Err(RuntimeError::new(
            RuntimeErrorKind::ValueError,
            format!("invalid ISO date '{}'", raw),
            span,
        ));
    }
    let y: i64 = dparts[0].parse().map_err(|_| {
        RuntimeError::new(
            RuntimeErrorKind::ValueError,
            "invalid year in ISO date",
            span,
        )
    })?;
    let m: i64 = dparts[1].parse().map_err(|_| {
        RuntimeError::new(
            RuntimeErrorKind::ValueError,
            "invalid month in ISO date",
            span,
        )
    })?;
    let d: i64 = dparts[2].parse().map_err(|_| {
        RuntimeError::new(
            RuntimeErrorKind::ValueError,
            "invalid day in ISO date",
            span,
        )
    })?;
    let (hr, min, sec) = if let Some(tp) = time_part {
        let tp_clean = tp.split('.').next().unwrap_or(tp);
        let tparts: Vec<&str> = tp_clean.split(':').collect();
        if tparts.len() != 3 {
            return Err(RuntimeError::new(
                RuntimeErrorKind::ValueError,
                format!("invalid ISO time '{}'", raw),
                span,
            ));
        }
        let hr: i64 = tparts[0].parse().map_err(|_| {
            RuntimeError::new(
                RuntimeErrorKind::ValueError,
                "invalid hour in ISO time",
                span,
            )
        })?;
        let min: i64 = tparts[1].parse().map_err(|_| {
            RuntimeError::new(
                RuntimeErrorKind::ValueError,
                "invalid minute in ISO time",
                span,
            )
        })?;
        let sec: i64 = tparts[2].parse().map_err(|_| {
            RuntimeError::new(
                RuntimeErrorKind::ValueError,
                "invalid second in ISO time",
                span,
            )
        })?;
        (hr, min, sec)
    } else {
        (0, 0, 0)
    };
    validate_components(y, m, d, hr, min, sec, span)?;
    Ok(build_dt_map(y, m, d, hr, min, sec))
}

/// Dispatch `datetime.*` built-in functions (calendar & ISO-8601 operations).
pub fn call_datetime(
    fname: &str,
    args: &[Value],
    span: Option<Span>,
) -> Result<Value, RuntimeError> {
    match fname {
        "now_utc" => {
            if !args.is_empty() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "datetime.now_utc() takes no arguments",
                    span,
                ));
            }
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            Ok(dt_from_timestamp(ts))
        }
        "from_timestamp" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "datetime.from_timestamp(secs) expects 1 argument",
                    span,
                ));
            }
            let ts = extract_timestamp(&args[0], "datetime.from_timestamp", span)?;
            Ok(dt_from_timestamp(ts))
        }
        "make_date" => {
            if args.len() != 3 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "datetime.make_date(year, month, day) expects 3 arguments",
                    span,
                ));
            }
            let y = expect_ig(&args[0], "datetime.make_date", span)?;
            let m = expect_ig(&args[1], "datetime.make_date", span)?;
            let d = expect_ig(&args[2], "datetime.make_date", span)?;
            validate_components(y, m, d, 0, 0, 0, span)?;
            Ok(build_dt_map(y, m, d, 0, 0, 0))
        }
        "make_datetime" => {
            if args.len() != 6 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "datetime.make_datetime(y, m, d, hr, min, sec) expects 6 arguments",
                    span,
                ));
            }
            let y = expect_ig(&args[0], "datetime.make_datetime", span)?;
            let m = expect_ig(&args[1], "datetime.make_datetime", span)?;
            let d = expect_ig(&args[2], "datetime.make_datetime", span)?;
            let hr = expect_ig(&args[3], "datetime.make_datetime", span)?;
            let min = expect_ig(&args[4], "datetime.make_datetime", span)?;
            let sec = expect_ig(&args[5], "datetime.make_datetime", span)?;
            validate_components(y, m, d, hr, min, sec, span)?;
            Ok(build_dt_map(y, m, d, hr, min, sec))
        }
        "parse_iso" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "datetime.parse_iso(text) expects 1 argument",
                    span,
                ));
            }
            match &args[0] {
                Value::S(s) => parse_iso_str(s, span),
                _ => Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "datetime.parse_iso() expects string",
                    span,
                )),
            }
        }
        "format_iso" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "datetime.format_iso(dt) expects 1 argument",
                    span,
                ));
            }
            let ts = extract_timestamp(&args[0], "datetime.format_iso", span)?;
            let dt = dt_from_timestamp(ts);
            if let Value::Map(ps) = dt {
                for (k, v) in ps.borrow().iter() {
                    if matches!(k, Value::S(s) if s == "iso") {
                        return Ok(v.clone());
                    }
                }
            }
            unreachable!()
        }
        "add_days" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "datetime.add_days(dt, days) expects 2 arguments",
                    span,
                ));
            }
            let ts = extract_timestamp(&args[0], "datetime.add_days", span)?;
            let days = expect_ig(&args[1], "datetime.add_days", span)?;
            Ok(dt_from_timestamp(ts + days * 86_400))
        }
        "add_seconds" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "datetime.add_seconds(dt, secs) expects 2 arguments",
                    span,
                ));
            }
            let ts = extract_timestamp(&args[0], "datetime.add_seconds", span)?;
            let secs = expect_ig(&args[1], "datetime.add_seconds", span)?;
            Ok(dt_from_timestamp(ts + secs))
        }
        "diff_seconds" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "datetime.diff_seconds(a, b) expects 2 arguments",
                    span,
                ));
            }
            let a = extract_timestamp(&args[0], "datetime.diff_seconds", span)?;
            let b = extract_timestamp(&args[1], "datetime.diff_seconds", span)?;
            Ok(Value::Ig(a - b))
        }
        "is_leap_year" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "datetime.is_leap_year(year) expects 1 argument",
                    span,
                ));
            }
            Ok(Value::B(is_leap(expect_ig(
                &args[0],
                "datetime.is_leap_year",
                span,
            )?)))
        }
        "days_in_month" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "datetime.days_in_month(year, month) expects 2 arguments",
                    span,
                ));
            }
            let y = expect_ig(&args[0], "datetime.days_in_month", span)?;
            let m = expect_ig(&args[1], "datetime.days_in_month", span)?;
            days_in_month_num(y, m).map(Value::Ig).ok_or_else(|| {
                RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    format!("invalid month {}", m),
                    span,
                )
            })
        }
        other => Err(RuntimeError::new(
            RuntimeErrorKind::NameError,
            format!("datetime has no function '{}'", other),
            span,
        )),
    }
}
