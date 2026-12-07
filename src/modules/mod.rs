pub mod compression;
pub mod csv;
pub mod datetime;
pub mod encoding;
pub mod env;
pub mod hash;
pub mod json;
pub mod mem;
pub mod net;
pub mod path;
pub mod process;
pub mod random;
pub mod regex;
pub mod sys;
pub mod testing;
pub mod time;
pub mod xml;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::diagnostics::Span;
use crate::runtime::{ModuleInstance, RuntimeError, RuntimeErrorKind, Value};

/// Tracks cached module instances and active import stacks for circular-import detection.
#[derive(Debug, Default)]
pub struct ModuleRegistry {
    pub cache: HashMap<String, Rc<ModuleInstance>>,
    pub loading_stack: HashSet<String>,
}

impl ModuleRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolve a Nova module path (e.g. `["utilities", "strings"]`) relative to `base_dir`,
    /// falling back to project `src/` and installed `nova_packages/` dependencies.
    pub fn resolve_file(base_dir: &Path, path: &[String]) -> Option<PathBuf> {
        if path.is_empty() {
            return None;
        }
        let mut candidate = base_dir.to_path_buf();
        for seg in &path[..path.len() - 1] {
            candidate.push(seg);
        }
        candidate.push(format!("{}.nv", path.last().unwrap()));
        if candidate.is_file() {
            return Some(candidate.canonicalize().unwrap_or(candidate));
        }

        let start = base_dir
            .canonicalize()
            .unwrap_or_else(|_| base_dir.to_path_buf());
        let mut cur_opt: Option<&Path> = Some(start.as_path());
        while let Some(cur) = cur_opt {
            // Check `<project>/src/<mod...>.nv`
            let mut src_mod = cur.join("src");
            for seg in &path[..path.len() - 1] {
                src_mod.push(seg);
            }
            src_mod.push(format!("{}.nv", path.last().unwrap()));
            if src_mod.is_file() {
                return Some(src_mod.canonicalize().unwrap_or(src_mod));
            }

            // Check `<project>/nova_packages/<pkg>/...`
            let pkg_root = cur.join("nova_packages");
            if pkg_root.is_dir() {
                let pkg = &path[0];
                if path.len() == 1 {
                    let candidates = [
                        pkg_root.join(pkg).join("src").join("lib.nv"),
                        pkg_root.join(pkg).join("src").join(format!("{}.nv", pkg)),
                        pkg_root.join(pkg).join(format!("{}.nv", pkg)),
                        pkg_root.join(pkg).join("lib.nv"),
                        pkg_root.join(format!("{}.nv", pkg)),
                    ];
                    for cand in candidates {
                        if cand.is_file() {
                            return Some(cand.canonicalize().unwrap_or(cand));
                        }
                    }
                } else {
                    for base_sub in [pkg_root.join(pkg).join("src"), pkg_root.join(pkg)] {
                        let mut sub = base_sub;
                        for seg in &path[1..path.len() - 1] {
                            sub.push(seg);
                        }
                        sub.push(format!("{}.nv", path.last().unwrap()));
                        if sub.is_file() {
                            return Some(sub.canonicalize().unwrap_or(sub));
                        }
                    }
                }
            }
            cur_opt = cur.parent();
        }
        None
    }

    /// Built-in standard-library modules (used when no local `.nv` file matches).
    pub fn builtin_module(path: &[String]) -> Option<Rc<ModuleInstance>> {
        if path.len() != 1 {
            return None;
        }
        match path[0].as_str() {
            "math" => {
                let mut exports = HashMap::new();
                exports.insert("pi".to_string(), Value::F(std::f64::consts::PI));
                exports.insert("e".to_string(), Value::F(std::f64::consts::E));
                exports.insert("tau".to_string(), Value::F(std::f64::consts::TAU));
                exports.insert("inf".to_string(), Value::F(f64::INFINITY));
                exports.insert("nan".to_string(), Value::F(f64::NAN));
                for fname in [
                    "sqrt", "power", "floor", "ceil", "round", "abs", "sin", "cos", "tan", "asin",
                    "acos", "atan", "atan2", "log", "log10", "exp", "gcd", "lcm", "radians",
                    "degrees",
                ] {
                    exports.insert(
                        fname.to_string(),
                        Value::NativeFn(format!("math.{}", fname)),
                    );
                }
                Some(Rc::new(ModuleInstance {
                    name: "math".to_string(),
                    exports,
                }))
            }
            "fs" => {
                let mut exports = HashMap::new();
                for fname in [
                    "read_file",
                    "read_text",
                    "write_file",
                    "write_text",
                    "append_file",
                    "append_text",
                    "exists",
                    "is_file",
                    "is_dir",
                    "list_dir",
                    "mkdir",
                    "remove_file",
                ] {
                    exports.insert(fname.to_string(), Value::NativeFn(format!("fs.{}", fname)));
                }
                Some(Rc::new(ModuleInstance {
                    name: "fs".to_string(),
                    exports,
                }))
            }
            "json" => {
                let mut exports = HashMap::new();
                for fname in ["parse", "loads", "stringify", "dumps"] {
                    exports.insert(
                        fname.to_string(),
                        Value::NativeFn(format!("json.{}", fname)),
                    );
                }
                Some(Rc::new(ModuleInstance {
                    name: "json".to_string(),
                    exports,
                }))
            }
            "random" => {
                let mut exports = HashMap::new();
                for fname in [
                    "seed",
                    "random",
                    "uniform",
                    "randint",
                    "randrange",
                    "choice",
                    "shuffle",
                    "sample",
                ] {
                    exports.insert(
                        fname.to_string(),
                        Value::NativeFn(format!("random.{}", fname)),
                    );
                }
                Some(Rc::new(ModuleInstance {
                    name: "random".to_string(),
                    exports,
                }))
            }
            "time" => {
                let mut exports = HashMap::new();
                for fname in [
                    "now",
                    "time",
                    "time_ms",
                    "time_ns",
                    "monotonic",
                    "sleep",
                    "sleep_ms",
                    "elapsed_ms",
                    "format_utc",
                ] {
                    exports.insert(
                        fname.to_string(),
                        Value::NativeFn(format!("time.{}", fname)),
                    );
                }
                Some(Rc::new(ModuleInstance {
                    name: "time".to_string(),
                    exports,
                }))
            }
            "path" => {
                let mut exports = HashMap::new();
                for fname in [
                    "join",
                    "basename",
                    "dirname",
                    "ext",
                    "stem",
                    "normalize",
                    "abs",
                    "is_abs",
                    "split",
                    "sep",
                ] {
                    exports.insert(
                        fname.to_string(),
                        Value::NativeFn(format!("path.{}", fname)),
                    );
                }
                Some(Rc::new(ModuleInstance {
                    name: "path".to_string(),
                    exports,
                }))
            }
            "regex" => {
                let mut exports = HashMap::new();
                for fname in [
                    "is_match", "search", "find_all", "groups", "replace", "split",
                ] {
                    exports.insert(
                        fname.to_string(),
                        Value::NativeFn(format!("regex.{}", fname)),
                    );
                }
                Some(Rc::new(ModuleInstance {
                    name: "regex".to_string(),
                    exports,
                }))
            }
            "sys" => {
                let mut exports = HashMap::new();
                for fname in [
                    "platform", "arch", "version", "pid", "args", "cwd", "env_get", "env_set",
                    "env_has", "exec",
                ] {
                    exports.insert(fname.to_string(), Value::NativeFn(format!("sys.{}", fname)));
                }
                Some(Rc::new(ModuleInstance {
                    name: "sys".to_string(),
                    exports,
                }))
            }
            "net" => {
                let mut exports = HashMap::new();
                for fname in [
                    "tcp_listen",
                    "listener_port",
                    "tcp_accept",
                    "tcp_connect",
                    "tcp_send",
                    "tcp_recv",
                    "close",
                    "parse_url",
                    "http_get",
                    "http_post",
                ] {
                    exports.insert(fname.to_string(), Value::NativeFn(format!("net.{}", fname)));
                }
                Some(Rc::new(ModuleInstance {
                    name: "net".to_string(),
                    exports,
                }))
            }
            "mem" => {
                let mut exports = HashMap::new();
                for fname in [
                    "weak",
                    "drop",
                    "is_alive",
                    "buffer",
                    "alloc",
                    "realloc",
                    "free",
                    "read_byte",
                    "read_u8",
                    "write_byte",
                    "write_u8",
                    "read_ig",
                    "write_ig",
                    "read_f",
                    "write_f",
                    "copy",
                    "is_valid",
                    "addr",
                    "collect",
                    "stats",
                ] {
                    exports.insert(fname.to_string(), Value::NativeFn(format!("mem.{}", fname)));
                }
                Some(Rc::new(ModuleInstance {
                    name: "mem".to_string(),
                    exports,
                }))
            }
            "hash" => Self::native_module("hash", &["sha256", "hmac_sha256", "crc32", "fnv1a"]),
            "encoding" => Self::native_module(
                "encoding",
                &[
                    "base64_encode",
                    "base64_decode",
                    "hex_encode",
                    "hex_decode",
                    "url_encode",
                    "url_decode",
                ],
            ),
            "datetime" => Self::native_module(
                "datetime",
                &[
                    "now_utc",
                    "from_timestamp",
                    "make_date",
                    "make_datetime",
                    "parse_iso",
                    "format_iso",
                    "add_days",
                    "add_seconds",
                    "diff_seconds",
                    "is_leap_year",
                    "days_in_month",
                ],
            ),
            "csv" => Self::native_module(
                "csv",
                &["parse", "parse_maps", "stringify", "stringify_maps"],
            ),
            "xml" => Self::native_module("xml", &["parse", "stringify", "escape", "unescape"]),
            "compression" => Self::native_module(
                "compression",
                &[
                    "crc32",
                    "gzip_compress",
                    "gzip_decompress",
                    "deflate_b64",
                    "inflate_b64",
                    "zip_write",
                    "zip_read",
                ],
            ),
            "process" => Self::native_module("process", &["run", "shell", "pid"]),
            "env" => Self::native_module(
                "env",
                &[
                    "get",
                    "set",
                    "has",
                    "remove",
                    "all",
                    "get_ig",
                    "get_b",
                    "load_dotenv",
                ],
            ),
            "testing" => Self::native_module(
                "testing",
                &[
                    "assert_ne",
                    "assert_true",
                    "assert_false",
                    "assert_approx",
                    "assert_throws",
                    "fail",
                ],
            ),
            _ => None,
        }
    }

    fn native_module(name: &str, funcs: &[&str]) -> Option<Rc<ModuleInstance>> {
        let mut exports = HashMap::new();
        for fname in funcs {
            exports.insert(
                (*fname).to_string(),
                Value::NativeFn(format!("{}.{}", name, fname)),
            );
        }
        Some(Rc::new(ModuleInstance {
            name: name.to_string(),
            exports,
        }))
    }

    pub fn begin_load(&mut self, key: &str, span: Option<Span>) -> Result<(), RuntimeError> {
        if self.loading_stack.contains(key) {
            return Err(RuntimeError::new(
                RuntimeErrorKind::ImportError,
                format!("circular import detected involving '{}'", key),
                span,
            ));
        }
        self.loading_stack.insert(key.to_string());
        Ok(())
    }

    pub fn finish_load(&mut self, key: &str, instance: Rc<ModuleInstance>) {
        self.loading_stack.remove(key);
        self.cache.insert(key.to_string(), instance);
    }

    pub fn abort_load(&mut self, key: &str) {
        self.loading_stack.remove(key);
    }
}
