use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::diagnostics::Span;
use crate::runtime::{RuntimeError, RuntimeErrorKind, Value};

enum SocketEntry {
    Listener(TcpListener),
    Stream(TcpStream),
}

struct SocketTable {
    next_id: i64,
    entries: HashMap<i64, SocketEntry>,
}

static SOCKETS: OnceLock<Mutex<SocketTable>> = OnceLock::new();

fn table() -> &'static Mutex<SocketTable> {
    SOCKETS.get_or_init(|| {
        Mutex::new(SocketTable {
            next_id: 1,
            entries: HashMap::new(),
        })
    })
}

fn insert_entry(entry: SocketEntry) -> i64 {
    let mut g = table().lock().unwrap();
    let id = g.next_id;
    g.next_id += 1;
    g.entries.insert(id, entry);
    id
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

fn expect_ig(v: &Value, fname: &str, span: Option<Span>) -> Result<i64, RuntimeError> {
    match v {
        Value::Ig(n) => Ok(*n),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("{}() expects integer argument", fname),
            span,
        )),
    }
}

fn parse_http_url(url: &str, span: Option<Span>) -> Result<(String, u16, String), RuntimeError> {
    let rest = url.strip_prefix("http://").ok_or_else(|| {
        RuntimeError::new(
            RuntimeErrorKind::ValueError,
            "net HTTP client supports 'http://host[:port]/path' URLs",
            span,
        )
    })?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => {
            let port_num = p.parse::<u16>().map_err(|_| {
                RuntimeError::new(RuntimeErrorKind::ValueError, "invalid port in URL", span)
            })?;
            (h.to_string(), port_num)
        }
        None => (host_port.to_string(), 80_u16),
    };
    Ok((host, port, path.to_string()))
}

fn send_http_request(
    method: &str,
    url: &str,
    body: Option<(&str, &str)>,
    span: Option<Span>,
) -> Result<Value, RuntimeError> {
    let (host, port, path) = parse_http_url(url, span)?;
    let addr = format!("{}:{}", host, port);
    let mut stream = TcpStream::connect(&addr).map_err(|e| {
        RuntimeError::new(
            RuntimeErrorKind::FileError,
            format!("HTTP connect to '{}' failed: {}", addr, e),
            span,
        )
    })?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));

    let mut req = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nUser-Agent: nova-net/0.1\r\n",
        method, path, host
    );
    if let Some((payload, ctype)) = body {
        req.push_str(&format!(
            "Content-Type: {}\r\nContent-Length: {}\r\n\r\n{}",
            ctype,
            payload.len(),
            payload
        ));
    } else {
        req.push_str("\r\n");
    }
    stream.write_all(req.as_bytes()).map_err(|e| {
        RuntimeError::new(
            RuntimeErrorKind::FileError,
            format!("HTTP write failed: {}", e),
            span,
        )
    })?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| {
        RuntimeError::new(
            RuntimeErrorKind::FileError,
            format!("HTTP read failed: {}", e),
            span,
        )
    })?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, resp_body) = match text.split_once("\r\n\r\n") {
        Some((h, b)) => (h, b.to_string()),
        None => (text.as_str(), String::new()),
    };
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or("HTTP/1.1 000 Unknown");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((
                Value::S(k.trim().to_ascii_lowercase()),
                Value::S(v.trim().into()),
            ));
        }
    }
    Ok(Value::Map(Rc::new(RefCell::new(vec![
        (Value::S("status".into()), Value::Ig(status_code)),
        (
            Value::S("headers".into()),
            Value::Map(Rc::new(RefCell::new(headers))),
        ),
        (Value::S("body".into()), Value::S(resp_body)),
    ]))))
}

/// Dispatch `net.*` built-in functions.
pub fn call_net(fname: &str, args: &[Value], span: Option<Span>) -> Result<Value, RuntimeError> {
    match fname {
        "tcp_listen" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "net.tcp_listen(host, port) expects 2 arguments",
                    span,
                ));
            }
            let host = expect_str(&args[0], "net.tcp_listen", span)?;
            let port = expect_ig(&args[1], "net.tcp_listen", span)?;
            let addr = format!("{}:{}", host, port);
            let listener = TcpListener::bind(&addr).map_err(|e| {
                RuntimeError::new(
                    RuntimeErrorKind::FileError,
                    format!("net.tcp_listen('{}') failed: {}", addr, e),
                    span,
                )
            })?;
            Ok(Value::Ig(insert_entry(SocketEntry::Listener(listener))))
        }
        "listener_port" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "net.listener_port(id) expects 1 argument",
                    span,
                ));
            }
            let id = expect_ig(&args[0], "net.listener_port", span)?;
            let g = table().lock().unwrap();
            let port = match g.entries.get(&id) {
                Some(SocketEntry::Listener(l)) => {
                    l.local_addr().map(|a| a.port() as i64).map_err(|e| {
                        RuntimeError::new(RuntimeErrorKind::FileError, e.to_string(), span)
                    })?
                }
                _ => {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!("invalid TCP listener handle {}", id),
                        span,
                    ))
                }
            };
            Ok(Value::Ig(port))
        }
        "tcp_accept" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "net.tcp_accept(listener_id) expects 1 argument",
                    span,
                ));
            }
            let id = expect_ig(&args[0], "net.tcp_accept", span)?;
            let listener = {
                let g = table().lock().unwrap();
                match g.entries.get(&id) {
                    Some(SocketEntry::Listener(l)) => l.try_clone().map_err(|e| {
                        RuntimeError::new(RuntimeErrorKind::FileError, e.to_string(), span)
                    })?,
                    _ => {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::ValueError,
                            format!("invalid TCP listener handle {}", id),
                            span,
                        ))
                    }
                }
            };
            let (stream, _) = listener.accept().map_err(|e| {
                RuntimeError::new(
                    RuntimeErrorKind::FileError,
                    format!("accept failed: {}", e),
                    span,
                )
            })?;
            Ok(Value::Ig(insert_entry(SocketEntry::Stream(stream))))
        }
        "tcp_connect" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "net.tcp_connect(host, port) expects 2 arguments",
                    span,
                ));
            }
            let host = expect_str(&args[0], "net.tcp_connect", span)?;
            let port = expect_ig(&args[1], "net.tcp_connect", span)?;
            let addr = format!("{}:{}", host, port);
            let stream = TcpStream::connect(&addr).map_err(|e| {
                RuntimeError::new(
                    RuntimeErrorKind::FileError,
                    format!("net.tcp_connect('{}') failed: {}", addr, e),
                    span,
                )
            })?;
            Ok(Value::Ig(insert_entry(SocketEntry::Stream(stream))))
        }
        "tcp_send" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "net.tcp_send(sock_id, data) expects 2 arguments",
                    span,
                ));
            }
            let id = expect_ig(&args[0], "net.tcp_send", span)?;
            let data = expect_str(&args[1], "net.tcp_send", span)?;
            let mut g = table().lock().unwrap();
            let stream = match g.entries.get_mut(&id) {
                Some(SocketEntry::Stream(s)) => s,
                _ => {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!("invalid TCP stream handle {}", id),
                        span,
                    ))
                }
            };
            stream.write_all(data.as_bytes()).map_err(|e| {
                RuntimeError::new(
                    RuntimeErrorKind::FileError,
                    format!("send failed: {}", e),
                    span,
                )
            })?;
            let _ = stream.flush();
            Ok(Value::Ig(data.len() as i64))
        }
        "tcp_recv" => {
            if args.is_empty() || args.len() > 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "net.tcp_recv(sock_id, [max_bytes]) expects 1 or 2 arguments",
                    span,
                ));
            }
            let id = expect_ig(&args[0], "net.tcp_recv", span)?;
            let max_bytes = if let Some(v) = args.get(1) {
                expect_ig(v, "net.tcp_recv", span)?.max(1) as usize
            } else {
                4096
            };
            let mut stream = {
                let g = table().lock().unwrap();
                match g.entries.get(&id) {
                    Some(SocketEntry::Stream(s)) => s.try_clone().map_err(|e| {
                        RuntimeError::new(RuntimeErrorKind::FileError, e.to_string(), span)
                    })?,
                    _ => {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::ValueError,
                            format!("invalid TCP stream handle {}", id),
                            span,
                        ))
                    }
                }
            };
            let mut buf = vec![0_u8; max_bytes];
            let n = stream.read(&mut buf).map_err(|e| {
                RuntimeError::new(
                    RuntimeErrorKind::FileError,
                    format!("recv failed: {}", e),
                    span,
                )
            })?;
            Ok(Value::S(String::from_utf8_lossy(&buf[..n]).into_owned()))
        }
        "close" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "net.close(id) expects 1 argument",
                    span,
                ));
            }
            let id = expect_ig(&args[0], "net.close", span)?;
            let removed = table().lock().unwrap().entries.remove(&id).is_some();
            Ok(Value::B(removed))
        }
        "parse_url" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "net.parse_url(url) expects 1 argument",
                    span,
                ));
            }
            let url = expect_str(&args[0], "net.parse_url", span)?;
            let (host, port, path) = parse_http_url(url, span)?;
            Ok(Value::Map(Rc::new(RefCell::new(vec![
                (Value::S("scheme".into()), Value::S("http".into())),
                (Value::S("host".into()), Value::S(host)),
                (Value::S("port".into()), Value::Ig(port as i64)),
                (Value::S("path".into()), Value::S(path)),
            ]))))
        }
        "http_get" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "net.http_get(url) expects 1 argument",
                    span,
                ));
            }
            let url = expect_str(&args[0], "net.http_get", span)?;
            send_http_request("GET", url, None, span)
        }
        "http_post" => {
            if args.len() < 2 || args.len() > 3 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "net.http_post(url, body, [content_type]) expects 2 or 3 arguments",
                    span,
                ));
            }
            let url = expect_str(&args[0], "net.http_post", span)?;
            let body = expect_str(&args[1], "net.http_post", span)?;
            let ctype = if let Some(v) = args.get(2) {
                expect_str(v, "net.http_post", span)?
            } else {
                "application/json"
            };
            send_http_request("POST", url, Some((body, ctype)), span)
        }
        other => Err(RuntimeError::new(
            RuntimeErrorKind::NameError,
            format!("net has no function '{}'", other),
            span,
        )),
    }
}
