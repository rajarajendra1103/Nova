use crate::diagnostics::Span;
use crate::runtime::{RuntimeError, RuntimeErrorKind, Value};

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode_bytes(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
        out.push(B64_ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64_ALPHABET[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_ALPHABET[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub fn base64_decode_bytes(s: &str, span: Option<Span>) -> Result<Vec<u8>, RuntimeError> {
    let clean: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return Err(RuntimeError::new(
            RuntimeErrorKind::ValueError,
            "invalid base64 length",
            span,
        ));
    }
    let val_of = |c: u8| -> Result<u32, RuntimeError> {
        match c {
            b'A'..=b'Z' => Ok((c - b'A') as u32),
            b'a'..=b'z' => Ok((c - b'a' + 26) as u32),
            b'0'..=b'9' => Ok((c - b'0' + 52) as u32),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(RuntimeError::new(
                RuntimeErrorKind::ValueError,
                format!("invalid base64 character '{}'", c as char),
                span,
            )),
        }
    };
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for (idx, chunk) in clean.as_chunks::<4>().0.iter().enumerate() {
        let is_last = (idx + 1) * 4 == clean.len();
        let pad1 = chunk[2] == b'=';
        let pad2 = chunk[3] == b'=';
        if (!is_last && (pad1 || pad2)) || (pad1 && !pad2) {
            return Err(RuntimeError::new(
                RuntimeErrorKind::ValueError,
                "invalid base64 padding",
                span,
            ));
        }
        let v0 = val_of(chunk[0])?;
        let v1 = val_of(chunk[1])?;
        let v2 = if pad1 { 0 } else { val_of(chunk[2])? };
        let v3 = if pad2 { 0 } else { val_of(chunk[3])? };
        let triple = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
        out.push(((triple >> 16) & 0xff) as u8);
        if !pad1 {
            out.push(((triple >> 8) & 0xff) as u8);
        }
        if !pad2 {
            out.push((triple & 0xff) as u8);
        }
    }
    Ok(out)
}

pub fn hex_encode_bytes(input: &[u8]) -> String {
    let mut s = String::with_capacity(input.len() * 2);
    for b in input {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

pub fn hex_decode_bytes(s: &str, span: Option<Span>) -> Result<Vec<u8>, RuntimeError> {
    let bytes = s.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err(RuntimeError::new(
            RuntimeErrorKind::ValueError,
            "hex string must have even length",
            span,
        ));
    }
    let hex_val = |b: u8| -> Result<u8, RuntimeError> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => Err(RuntimeError::new(
                RuntimeErrorKind::ValueError,
                format!("invalid hex character '{}'", b as char),
                span,
            )),
        }
    };
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        out.push((hex_val(pair[0])? << 4) | hex_val(pair[1])?);
    }
    Ok(out)
}

fn url_encode_str(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn url_decode_str(s: &str, span: Option<Span>) -> Result<String, RuntimeError> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "truncated '%' escape in url_decode",
                        span,
                    ));
                }
                let decoded = hex_decode_bytes(&s[i + 1..i + 3], span)?;
                out.push(decoded[0]);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|e| {
        RuntimeError::new(
            RuntimeErrorKind::ValueError,
            format!("invalid UTF-8 in url_decode: {}", e),
            span,
        )
    })
}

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

/// Dispatch `encoding.*` built-in functions.
pub fn call_encoding(
    fname: &str,
    args: &[Value],
    span: Option<Span>,
) -> Result<Value, RuntimeError> {
    match fname {
        "base64_encode" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "encoding.base64_encode(text) expects 1 argument",
                    span,
                ));
            }
            let s = expect_str(&args[0], "encoding.base64_encode", span)?;
            Ok(Value::S(base64_encode_bytes(s.as_bytes())))
        }
        "base64_decode" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "encoding.base64_decode(b64) expects 1 argument",
                    span,
                ));
            }
            let s = expect_str(&args[0], "encoding.base64_decode", span)?;
            let raw = base64_decode_bytes(s, span)?;
            let text = String::from_utf8(raw).map_err(|e| {
                RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    format!("decoded base64 is not UTF-8: {}", e),
                    span,
                )
            })?;
            Ok(Value::S(text))
        }
        "hex_encode" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "encoding.hex_encode(text) expects 1 argument",
                    span,
                ));
            }
            let s = expect_str(&args[0], "encoding.hex_encode", span)?;
            Ok(Value::S(hex_encode_bytes(s.as_bytes())))
        }
        "hex_decode" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "encoding.hex_decode(hex) expects 1 argument",
                    span,
                ));
            }
            let s = expect_str(&args[0], "encoding.hex_decode", span)?;
            let raw = hex_decode_bytes(s, span)?;
            let text = String::from_utf8(raw).map_err(|e| {
                RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    format!("decoded hex is not UTF-8: {}", e),
                    span,
                )
            })?;
            Ok(Value::S(text))
        }
        "url_encode" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "encoding.url_encode(text) expects 1 argument",
                    span,
                ));
            }
            let s = expect_str(&args[0], "encoding.url_encode", span)?;
            Ok(Value::S(url_encode_str(s)))
        }
        "url_decode" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "encoding.url_decode(text) expects 1 argument",
                    span,
                ));
            }
            let s = expect_str(&args[0], "encoding.url_decode", span)?;
            Ok(Value::S(url_decode_str(s, span)?))
        }
        other => Err(RuntimeError::new(
            RuntimeErrorKind::NameError,
            format!("encoding has no function '{}'", other),
            span,
        )),
    }
}
