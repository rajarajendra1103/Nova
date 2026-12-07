use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use crate::check_source_in_dir;
use crate::interp::Interpreter;
use crate::modules::json::{parse_json, stringify_json};
use crate::runtime::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugAction {
    Continue,
    Next,
    StepIn,
    StepOut,
    Terminate,
}

#[derive(Debug, Clone)]
enum StepMode {
    Run,
    StepIn {
        prev_file: String,
        prev_line: usize,
    },
    StepOver {
        target_depth: usize,
        prev_file: String,
        prev_line: usize,
    },
    StepOut {
        target_depth: usize,
    },
    PauseNext,
}

#[derive(Debug, Clone)]
pub struct DebugVar {
    pub name: String,
    pub value: String,
    pub ty: String,
}

#[derive(Debug, Clone)]
pub struct DebugFrame {
    pub id: i64,
    pub name: String,
    pub source: String,
    pub line: usize,
    pub locals: Vec<DebugVar>,
    pub globals: Vec<DebugVar>,
}

#[derive(Debug, Clone)]
pub struct PausedState {
    pub reason: String,
    pub frames: Vec<DebugFrame>,
}

struct DebugShared {
    breakpoints: HashMap<String, HashSet<usize>>,
    mode: StepMode,
    paused: Option<PausedState>,
    pending_action: Option<DebugAction>,
    pending_eval: Option<String>,
    eval_result: Option<Result<(String, String), String>>,
    terminated: bool,
    event_sink: Option<Arc<Mutex<Box<dyn Write + Send>>>>,
    dap_seq: Arc<Mutex<i64>>,
}

/// Thread-safe coordinator between `Interpreter` execution and DAP / CLI debuggers.
pub struct DebugSession {
    shared: Mutex<DebugShared>,
    cvar: Condvar,
}

impl Default for DebugSession {
    fn default() -> Self {
        Self::new()
    }
}

impl DebugSession {
    pub fn new() -> Self {
        Self {
            shared: Mutex::new(DebugShared {
                breakpoints: HashMap::new(),
                mode: StepMode::Run,
                paused: None,
                pending_action: None,
                pending_eval: None,
                eval_result: None,
                terminated: false,
                event_sink: None,
                dap_seq: Arc::new(Mutex::new(1)),
            }),
            cvar: Condvar::new(),
        }
    }

    pub fn set_stop_on_entry(&self) {
        let mut s = self.shared.lock().unwrap();
        s.mode = StepMode::PauseNext;
    }

    pub fn set_breakpoints(&self, source_path: &str, lines: &[usize]) -> Vec<usize> {
        let key = normalize_path_key(source_path);
        let set: HashSet<usize> = lines.iter().copied().collect();
        let mut verified: Vec<usize> = lines.to_vec();
        verified.sort_unstable();
        verified.dedup();
        self.shared.lock().unwrap().breakpoints.insert(key, set);
        verified
    }

    pub fn resume(&self, action: DebugAction) {
        let mut s = self.shared.lock().unwrap();
        s.paused = None;
        if action == DebugAction::Terminate {
            s.terminated = true;
        }
        s.pending_action = Some(action);
        self.cvar.notify_all();
    }

    pub fn request_pause(&self) {
        let mut s = self.shared.lock().unwrap();
        s.mode = StepMode::PauseNext;
        self.cvar.notify_all();
    }

    pub fn paused_snapshot(&self) -> Option<PausedState> {
        self.shared.lock().unwrap().paused.clone()
    }

    pub fn is_terminated(&self) -> bool {
        self.shared.lock().unwrap().terminated
    }

    pub fn mark_terminated(&self) {
        let mut s = self.shared.lock().unwrap();
        s.terminated = true;
        s.paused = None;
        self.cvar.notify_all();
    }

    pub fn evaluate_while_paused(&self, expr: &str) -> Result<(String, String), String> {
        let mut s = self.shared.lock().unwrap();
        if s.paused.is_none() {
            return Err("target is not paused".to_string());
        }
        s.eval_result = None;
        s.pending_eval = Some(expr.to_string());
        self.cvar.notify_all();
        while s.eval_result.is_none() && s.paused.is_some() && !s.terminated {
            s = self.cvar.wait(s).unwrap();
        }
        s.eval_result
            .take()
            .unwrap_or_else(|| Err("evaluation aborted".to_string()))
    }

    /// Called by `Interpreter` before executing a statement at `(file, line, depth)`.
    /// Returns `false` if debugging was terminated by the user.
    pub fn on_statement<F, E>(
        &self,
        file: &str,
        line: usize,
        depth: usize,
        build_snapshot: F,
        mut eval_expr_fn: E,
    ) -> bool
    where
        F: FnOnce(&str) -> PausedState,
        E: FnMut(&str) -> Result<(String, String), String>,
    {
        if line == 0 {
            return true;
        }
        let mut s = self.shared.lock().unwrap();
        if s.terminated {
            return false;
        }

        let norm_file = normalize_path_key(file);
        let file_base = Path::new(file)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(file)
            .to_ascii_lowercase();

        let hit_bp = s.breakpoints.iter().any(|(k, set)| {
            set.contains(&line)
                && (k == &norm_file
                    || Path::new(k)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(k)
                        .to_ascii_lowercase()
                        == file_base)
        });

        let stop_reason = if hit_bp {
            Some("breakpoint")
        } else {
            match &s.mode {
                StepMode::Run => None,
                StepMode::PauseNext => Some("entry"),
                StepMode::StepIn {
                    prev_file,
                    prev_line,
                } => {
                    if *prev_line != line || prev_file != &norm_file {
                        Some("step")
                    } else {
                        None
                    }
                }
                StepMode::StepOver {
                    target_depth,
                    prev_file,
                    prev_line,
                } => {
                    if depth < *target_depth
                        || (depth == *target_depth
                            && (*prev_line != line || prev_file != &norm_file))
                    {
                        Some("step")
                    } else {
                        None
                    }
                }
                StepMode::StepOut { target_depth } => {
                    if depth < *target_depth {
                        Some("step")
                    } else {
                        None
                    }
                }
            }
        };

        let Some(reason) = stop_reason else {
            return true;
        };

        let snap = build_snapshot(reason);
        s.paused = Some(snap);
        s.pending_action = None;
        let sink_opt = s.event_sink.clone();
        let seq_arc = Arc::clone(&s.dap_seq);
        drop(s);

        if let Some(sink) = sink_opt {
            emit_dap_event_to(
                &sink,
                &seq_arc,
                "stopped",
                Some(j_obj(vec![
                    ("reason", Value::S(reason.to_string())),
                    ("threadId", Value::Ig(1)),
                    ("allThreadsStopped", Value::B(true)),
                ])),
            );
        } else {
            self.cvar.notify_all();
        }

        let mut s = self.shared.lock().unwrap();
        loop {
            if s.terminated {
                s.paused = None;
                self.cvar.notify_all();
                return false;
            }
            if let Some(expr_src) = s.pending_eval.take() {
                drop(s);
                let res = eval_expr_fn(&expr_src);
                s = self.shared.lock().unwrap();
                s.eval_result = Some(res);
                self.cvar.notify_all();
                continue;
            }
            if let Some(act) = s.pending_action.take() {
                s.paused = None;
                match act {
                    DebugAction::Continue => s.mode = StepMode::Run,
                    DebugAction::StepIn => {
                        s.mode = StepMode::StepIn {
                            prev_file: norm_file,
                            prev_line: line,
                        }
                    }
                    DebugAction::Next => {
                        s.mode = StepMode::StepOver {
                            target_depth: depth,
                            prev_file: norm_file,
                            prev_line: line,
                        }
                    }
                    DebugAction::StepOut => {
                        s.mode = StepMode::StepOut {
                            target_depth: depth,
                        }
                    }
                    DebugAction::Terminate => {
                        s.terminated = true;
                        self.cvar.notify_all();
                        return false;
                    }
                }
                self.cvar.notify_all();
                return true;
            }
            s = self.cvar.wait(s).unwrap();
        }
    }
}

pub fn normalize_path_key(raw: &str) -> String {
    let p = Path::new(raw);
    let canon = fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(raw));
    let mut s = canon.to_string_lossy().replace('\\', "/");
    if s.starts_with("//?/") {
        s = s.trim_start_matches("//?/").to_string();
    }
    if cfg!(windows) {
        s = s.to_ascii_lowercase();
    }
    s
}

/// Interactive terminal debugger (`nova debug <file.nv>`).
pub fn run_cli_debugger(program_path: &Path) -> i32 {
    let stdin = io::stdin();
    let mut reader = io::BufReader::new(stdin.lock());
    let mut out = io::stdout();
    run_cli_debugger_with_io(program_path, &mut reader, &mut out)
}

pub fn run_cli_debugger_with_io<R: BufRead, W: Write>(
    program_path: &Path,
    reader: &mut R,
    out: &mut W,
) -> i32 {
    let display = program_path.display().to_string();
    let source = match fs::read_to_string(program_path) {
        Ok(s) => s,
        Err(e) => {
            let _ = writeln!(out, "Cannot read '{}': {}", display, e);
            return 1;
        }
    };
    let base_dir = program_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    let program = match check_source_in_dir(&display, &source, base_dir.clone()) {
        Ok(p) => p,
        Err(diags) => {
            for d in diags {
                let _ = writeln!(out, "{}", d.format(Some(&source)));
            }
            return 1;
        }
    };

    let session = Arc::new(DebugSession::new());
    session.set_stop_on_entry();
    let bg_session = Arc::clone(&session);
    let bg_file = display.clone();
    let bg_base = base_dir;

    let _ = writeln!(
        out,
        "Nova Debugger attached to {} (commands: c=continue, n=next, s=step, o=out, b <line>, vars, bt, p <expr>, q=quit)",
        display
    );

    let err_slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let bg_err = Arc::clone(&err_slot);
    let handle = thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let mut stdout_buf = io::stdout();
            let mut interp = Interpreter::with_base_dir(&mut stdout_buf, bg_base);
            interp.set_current_file(&bg_file);
            interp.set_debugger(Arc::clone(&bg_session));
            if let Err(e) = interp.execute(&program) {
                if !bg_session.is_terminated() {
                    *bg_err.lock().unwrap() = Some(e.format(&bg_file, Some(&source)));
                }
            }
            bg_session.mark_terminated();
        })
        .unwrap();

    loop {
        {
            let mut guard = session.shared.lock().unwrap();
            while guard.paused.is_none() && !guard.terminated {
                guard = session.cvar.wait(guard).unwrap();
            }
            if guard.terminated && guard.paused.is_none() {
                break;
            }
        }

        if let Some(snap) = session.paused_snapshot() {
            if let Some(top) = snap.frames.first() {
                let _ = writeln!(
                    out,
                    "[{}] {} at {}:{}",
                    snap.reason, top.name, top.source, top.line
                );
            }
        }

        loop {
            let _ = write!(out, "(ndb) ");
            let _ = out.flush();
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => {
                    session.resume(DebugAction::Terminate);
                    break;
                }
                Ok(_) => {}
                Err(_) => {
                    session.resume(DebugAction::Terminate);
                    break;
                }
            }
            let cmd = line.trim();
            if cmd == "c" || cmd == "continue" {
                session.resume(DebugAction::Continue);
                break;
            } else if cmd == "n" || cmd == "next" {
                session.resume(DebugAction::Next);
                break;
            } else if cmd == "s" || cmd == "step" {
                session.resume(DebugAction::StepIn);
                break;
            } else if cmd == "o" || cmd == "out" {
                session.resume(DebugAction::StepOut);
                break;
            } else if cmd == "q" || cmd == "quit" {
                session.resume(DebugAction::Terminate);
                break;
            } else if let Some(rest) = cmd.strip_prefix("b ") {
                if let Ok(ln) = rest.trim().parse::<usize>() {
                    session.set_breakpoints(&display, &[ln]);
                    let _ = writeln!(out, "Breakpoint set at {}:{}", display, ln);
                } else {
                    let _ = writeln!(out, "Invalid line number '{}'", rest);
                }
            } else if cmd == "bt" {
                if let Some(snap) = session.paused_snapshot() {
                    for f in &snap.frames {
                        let _ = writeln!(out, "  #{} {} ({}:{})", f.id, f.name, f.source, f.line);
                    }
                }
            } else if cmd == "vars" {
                if let Some(snap) = session.paused_snapshot() {
                    if let Some(top) = snap.frames.first() {
                        for v in &top.locals {
                            let _ = writeln!(out, "  {}: {} = {}", v.name, v.ty, v.value);
                        }
                    }
                }
            } else if let Some(expr) = cmd.strip_prefix("p ") {
                match session.evaluate_while_paused(expr.trim()) {
                    Ok((val, ty)) => {
                        let _ = writeln!(out, "({}) {}", ty, val);
                    }
                    Err(e) => {
                        let _ = writeln!(out, "eval error: {}", e);
                    }
                }
            } else if !cmd.is_empty() {
                let _ = writeln!(out, "Unknown debugger command '{}'", cmd);
            }
        }
    }

    let _ = handle.join();
    if let Some(err_msg) = err_slot.lock().unwrap().take() {
        let _ = writeln!(out, "{}", err_msg);
        return 1;
    }
    0
}

/// DAP JSON-RPC server (`nova debug --dap`).
pub struct DapServer {
    session: Arc<DebugSession>,
    seq: Arc<Mutex<i64>>,
    pending_launch: Option<(PathBuf, bool)>,
    worker: Option<thread::JoinHandle<()>>,
    sink: Arc<Mutex<Box<dyn Write + Send>>>,
}

impl DapServer {
    pub fn new<W: Write + Send + 'static>(writer: W) -> Self {
        let session = Arc::new(DebugSession::new());
        let sink: Arc<Mutex<Box<dyn Write + Send>>> = Arc::new(Mutex::new(Box::new(writer)));
        let seq = Arc::new(Mutex::new(1));
        {
            let mut s = session.shared.lock().unwrap();
            s.event_sink = Some(Arc::clone(&sink));
            s.dap_seq = Arc::clone(&seq);
        }
        Self {
            session,
            seq,
            pending_launch: None,
            worker: None,
            sink,
        }
    }

    pub fn serve_stdio() -> i32 {
        let stdin = io::stdin();
        let mut reader = io::BufReader::new(stdin.lock());
        let mut server = Self::new(io::BufWriter::new(io::stdout()));
        server.process_stream(&mut reader)
    }

    pub fn process_stream<R: BufRead>(&mut self, reader: &mut R) -> i32 {
        loop {
            let Some(raw) = read_dap_message(reader) else {
                self.session.resume(DebugAction::Terminate);
                if let Some(h) = self.worker.take() {
                    let _ = h.join();
                }
                return 0;
            };
            let should_exit = self.handle_raw_message(&raw);
            if should_exit {
                self.session.resume(DebugAction::Terminate);
                if let Some(h) = self.worker.take() {
                    let _ = h.join();
                }
                return 0;
            }
        }
    }

    fn next_seq(&self) -> i64 {
        let mut g = self.seq.lock().unwrap();
        let v = *g;
        *g += 1;
        v
    }

    fn send_response(
        &self,
        req_seq: i64,
        cmd: &str,
        success: bool,
        body: Option<Value>,
        msg: Option<&str>,
    ) {
        let mut pairs = vec![
            ("seq", Value::Ig(self.next_seq())),
            ("type", Value::S("response".into())),
            ("request_seq", Value::Ig(req_seq)),
            ("success", Value::B(success)),
            ("command", Value::S(cmd.to_string())),
        ];
        if let Some(b) = body {
            pairs.push(("body", b));
        }
        if let Some(m) = msg {
            pairs.push(("message", Value::S(m.to_string())));
        }
        send_dap_packet(&self.sink, &j_obj(pairs));
    }

    fn emit_event(&self, event: &str, body: Option<Value>) {
        emit_dap_event_to(&self.sink, &self.seq, event, body);
    }

    fn handle_raw_message(&mut self, raw: &str) -> bool {
        let Ok(msg) = parse_json(raw, None) else {
            return false;
        };
        let req_seq = j_get(&msg, "seq").and_then(j_ig).unwrap_or(0);
        let cmd = j_get(&msg, "command").and_then(j_str).unwrap_or_default();
        let args = j_get(&msg, "arguments").unwrap_or(Value::Null);

        match cmd.as_str() {
            "initialize" => {
                let caps = j_obj(vec![
                    ("supportsConfigurationDoneRequest", Value::B(true)),
                    ("supportsEvaluateForHovers", Value::B(true)),
                    ("supportsTerminateRequest", Value::B(true)),
                    ("supportsStepBack", Value::B(false)),
                ]);
                self.send_response(req_seq, "initialize", true, Some(caps), None);
                self.emit_event("initialized", None);
            }
            "launch" => {
                let prog = j_get(&args, "program").and_then(j_str).unwrap_or_default();
                let stop_on_entry = j_get(&args, "stopOnEntry")
                    .and_then(|v| match v {
                        Value::B(b) => Some(b),
                        _ => None,
                    })
                    .unwrap_or(false);
                let path = PathBuf::from(&prog);
                if prog.is_empty() || !path.is_file() {
                    self.send_response(
                        req_seq,
                        "launch",
                        false,
                        None,
                        Some(&format!("Program file not found: '{}'", prog)),
                    );
                    return false;
                }
                if stop_on_entry {
                    self.session.set_stop_on_entry();
                }
                self.pending_launch = Some((path, stop_on_entry));
                self.send_response(req_seq, "launch", true, None, None);
            }
            "setBreakpoints" => {
                let src_path = j_get(&args, "source")
                    .and_then(|s| j_get(&s, "path"))
                    .and_then(j_str)
                    .unwrap_or_default();
                let mut req_lines = Vec::new();
                if let Some(Value::List(bps)) = j_get(&args, "breakpoints") {
                    for bp in bps.borrow().iter() {
                        if let Some(ln) = j_get(bp, "line").and_then(j_ig) {
                            if ln > 0 {
                                req_lines.push(ln as usize);
                            }
                        }
                    }
                }
                let verified_lines = self.session.set_breakpoints(&src_path, &req_lines);
                let bp_objs: Vec<Value> = verified_lines
                    .into_iter()
                    .map(|ln| {
                        j_obj(vec![
                            ("verified", Value::B(true)),
                            ("line", Value::Ig(ln as i64)),
                        ])
                    })
                    .collect();
                self.send_response(
                    req_seq,
                    "setBreakpoints",
                    true,
                    Some(j_obj(vec![("breakpoints", j_arr(bp_objs))])),
                    None,
                );
            }
            "configurationDone" => {
                self.send_response(req_seq, "configurationDone", true, None, None);
                self.start_target_if_pending();
            }
            "threads" => {
                let threads = j_arr(vec![j_obj(vec![
                    ("id", Value::Ig(1)),
                    ("name", Value::S("main".into())),
                ])]);
                self.send_response(
                    req_seq,
                    "threads",
                    true,
                    Some(j_obj(vec![("threads", threads)])),
                    None,
                );
            }
            "stackTrace" => {
                let snap = self.session.paused_snapshot();
                let frames: Vec<Value> = snap
                    .map(|s| {
                        s.frames
                            .into_iter()
                            .map(|f| {
                                j_obj(vec![
                                    ("id", Value::Ig(f.id)),
                                    ("name", Value::S(f.name)),
                                    (
                                        "source",
                                        j_obj(vec![
                                            (
                                                "name",
                                                Value::S(
                                                    Path::new(&f.source)
                                                        .file_name()
                                                        .and_then(|n| n.to_str())
                                                        .unwrap_or(&f.source)
                                                        .to_string(),
                                                ),
                                            ),
                                            ("path", Value::S(f.source)),
                                        ]),
                                    ),
                                    ("line", Value::Ig(f.line as i64)),
                                    ("column", Value::Ig(1)),
                                ])
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let total = frames.len() as i64;
                self.send_response(
                    req_seq,
                    "stackTrace",
                    true,
                    Some(j_obj(vec![
                        ("stackFrames", j_arr(frames)),
                        ("totalFrames", Value::Ig(total)),
                    ])),
                    None,
                );
            }
            "scopes" => {
                let frame_id = j_get(&args, "frameId").and_then(j_ig).unwrap_or(1);
                let locals_ref = frame_id * 10 + 1;
                let globals_ref = frame_id * 10 + 2;
                let scopes = j_arr(vec![
                    j_obj(vec![
                        ("name", Value::S("Locals".into())),
                        ("variablesReference", Value::Ig(locals_ref)),
                        ("expensive", Value::B(false)),
                    ]),
                    j_obj(vec![
                        ("name", Value::S("Globals".into())),
                        ("variablesReference", Value::Ig(globals_ref)),
                        ("expensive", Value::B(false)),
                    ]),
                ]);
                self.send_response(
                    req_seq,
                    "scopes",
                    true,
                    Some(j_obj(vec![("scopes", scopes)])),
                    None,
                );
            }
            "variables" => {
                let var_ref = j_get(&args, "variablesReference")
                    .and_then(j_ig)
                    .unwrap_or(0);
                let frame_id = var_ref / 10;
                let is_globals = var_ref % 10 == 2;
                let vars: Vec<Value> = self
                    .session
                    .paused_snapshot()
                    .and_then(|s| s.frames.into_iter().find(|f| f.id == frame_id))
                    .map(|f| {
                        let list = if is_globals { f.globals } else { f.locals };
                        list.into_iter()
                            .map(|v| {
                                j_obj(vec![
                                    ("name", Value::S(v.name)),
                                    ("value", Value::S(v.value)),
                                    ("type", Value::S(v.ty)),
                                    ("variablesReference", Value::Ig(0)),
                                ])
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.send_response(
                    req_seq,
                    "variables",
                    true,
                    Some(j_obj(vec![("variables", j_arr(vars))])),
                    None,
                );
            }
            "evaluate" => {
                let expr = j_get(&args, "expression")
                    .and_then(j_str)
                    .unwrap_or_default();
                match self.session.evaluate_while_paused(&expr) {
                    Ok((val, ty)) => {
                        self.send_response(
                            req_seq,
                            "evaluate",
                            true,
                            Some(j_obj(vec![
                                ("result", Value::S(val)),
                                ("type", Value::S(ty)),
                                ("variablesReference", Value::Ig(0)),
                            ])),
                            None,
                        );
                    }
                    Err(err) => {
                        self.send_response(req_seq, "evaluate", false, None, Some(&err));
                    }
                }
            }
            "continue" => {
                self.send_response(
                    req_seq,
                    "continue",
                    true,
                    Some(j_obj(vec![("allThreadsContinued", Value::B(true))])),
                    None,
                );
                self.session.resume(DebugAction::Continue);
            }
            "next" => {
                self.send_response(req_seq, "next", true, None, None);
                self.session.resume(DebugAction::Next);
            }
            "stepIn" => {
                self.send_response(req_seq, "stepIn", true, None, None);
                self.session.resume(DebugAction::StepIn);
            }
            "stepOut" => {
                self.send_response(req_seq, "stepOut", true, None, None);
                self.session.resume(DebugAction::StepOut);
            }
            "pause" => {
                self.session.request_pause();
                self.send_response(req_seq, "pause", true, None, None);
            }
            "terminate" | "disconnect" => {
                self.session.resume(DebugAction::Terminate);
                self.send_response(req_seq, &cmd, true, None, None);
                self.emit_event("terminated", None);
                return true;
            }
            other => {
                self.send_response(
                    req_seq,
                    other,
                    false,
                    None,
                    Some(&format!("Unsupported DAP command '{}'", other)),
                );
            }
        }
        false
    }

    fn start_target_if_pending(&mut self) {
        let Some((path, _stop)) = self.pending_launch.take() else {
            return;
        };
        let display = path.display().to_string();
        let Ok(source) = fs::read_to_string(&path) else {
            self.emit_event(
                "output",
                Some(j_obj(vec![
                    ("category", Value::S("stderr".into())),
                    ("output", Value::S(format!("Cannot read {}\n", display))),
                ])),
            );
            self.emit_event("terminated", None);
            return;
        };
        let base_dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let program = match check_source_in_dir(&display, &source, base_dir.clone()) {
            Ok(p) => p,
            Err(diags) => {
                let formatted = diags
                    .into_iter()
                    .map(|d| d.format(Some(&source)))
                    .collect::<Vec<_>>()
                    .join("\n");
                self.emit_event(
                    "output",
                    Some(j_obj(vec![
                        ("category", Value::S("stderr".into())),
                        ("output", Value::S(format!("{}\n", formatted))),
                    ])),
                );
                self.emit_event("terminated", None);
                return;
            }
        };

        let session = Arc::clone(&self.session);
        let sink = Arc::clone(&self.sink);
        let seq = Arc::clone(&self.seq);
        let handle = thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let mut out_buf = Vec::new();
                let exit_code = {
                    let mut interp = Interpreter::with_base_dir(&mut out_buf, base_dir);
                    interp.set_current_file(&display);
                    interp.set_debugger(Arc::clone(&session));
                    match interp.execute(&program) {
                        Ok(_) => 0,
                        Err(e) => {
                            if !session.is_terminated() {
                                emit_dap_event_to(
                                    &sink,
                                    &seq,
                                    "output",
                                    Some(j_obj(vec![
                                        ("category", Value::S("stderr".into())),
                                        (
                                            "output",
                                            Value::S(format!(
                                                "{}\n",
                                                e.format(&display, Some(&source))
                                            )),
                                        ),
                                    ])),
                                );
                            }
                            1
                        }
                    }
                };
                if !out_buf.is_empty() {
                    emit_dap_event_to(
                        &sink,
                        &seq,
                        "output",
                        Some(j_obj(vec![
                            ("category", Value::S("stdout".into())),
                            (
                                "output",
                                Value::S(String::from_utf8_lossy(&out_buf).into_owned()),
                            ),
                        ])),
                    );
                }
                session.mark_terminated();
                emit_dap_event_to(
                    &sink,
                    &seq,
                    "exited",
                    Some(j_obj(vec![("exitCode", Value::Ig(exit_code))])),
                );
                emit_dap_event_to(&sink, &seq, "terminated", None);
            })
            .unwrap();
        self.worker = Some(handle);
    }
}

fn emit_dap_event_to(
    sink: &Arc<Mutex<Box<dyn Write + Send>>>,
    seq: &Arc<Mutex<i64>>,
    event: &str,
    body: Option<Value>,
) {
    let s = {
        let mut g = seq.lock().unwrap();
        let v = *g;
        *g += 1;
        v
    };
    let mut pairs = vec![
        ("seq", Value::Ig(s)),
        ("type", Value::S("event".into())),
        ("event", Value::S(event.to_string())),
    ];
    if let Some(b) = body {
        pairs.push(("body", b));
    }
    send_dap_packet(sink, &j_obj(pairs));
}

fn send_dap_packet(sink: &Arc<Mutex<Box<dyn Write + Send>>>, payload: &Value) {
    let json = stringify_json(payload, None).unwrap_or_else(|_| "{}".to_string());
    let mut guard = sink.lock().unwrap();
    let _ = write!(guard, "Content-Length: {}\r\n\r\n{}", json.len(), json);
    let _ = guard.flush();
}

fn read_dap_message<R: BufRead>(reader: &mut R) -> Option<String> {
    let mut content_len: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 {
            return None;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some(rest) = trimmed
            .strip_prefix("Content-Length:")
            .or_else(|| trimmed.strip_prefix("content-length:"))
        {
            content_len = rest.trim().parse::<usize>().ok();
        }
    }
    let len = content_len?;
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

fn j_obj(pairs: Vec<(&str, Value)>) -> Value {
    let entries = pairs
        .into_iter()
        .map(|(k, v)| (Value::S(k.to_string()), v))
        .collect();
    Value::Map(std::rc::Rc::new(std::cell::RefCell::new(entries)))
}

fn j_arr(items: Vec<Value>) -> Value {
    Value::List(std::rc::Rc::new(std::cell::RefCell::new(items)))
}

fn j_get(obj: &Value, key: &str) -> Option<Value> {
    match obj {
        Value::Map(m) => m
            .borrow()
            .iter()
            .find(|(k, _)| matches!(k, Value::S(s) if s == key))
            .map(|(_, v)| v.clone()),
        _ => None,
    }
}

fn j_str(v: Value) -> Option<String> {
    match v {
        Value::S(s) => Some(s),
        _ => None,
    }
}

fn j_ig(v: Value) -> Option<i64> {
    match v {
        Value::Ig(n) => Some(n),
        Value::F(x) => Some(x as i64),
        _ => None,
    }
}
