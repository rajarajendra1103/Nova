use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::ast::{Expr, ExprKind, Program, Stmt, StmtKind};
use crate::check_source_in_dir;
use crate::diagnostics::Span;
use crate::interp::Interpreter;
use crate::modules::json::stringify_json;
use crate::runtime::Value;

#[derive(Debug, Clone, Default)]
pub struct FnProfile {
    pub calls: u64,
    pub total_ns: u128,
    pub self_ns: u128,
}

#[derive(Debug, Clone)]
struct ActiveFrame {
    name: String,
    started: Instant,
    child_ns: u128,
}

/// Lightweight execution profiler for `nova run --profile`.
#[derive(Debug, Clone)]
pub struct ProfileCollector {
    pub started_at: Instant,
    pub elapsed_ns: u128,
    pub total_stmts: u64,
    pub fn_stats: HashMap<String, FnProfile>,
    active_stack: Vec<ActiveFrame>,
}

impl Default for ProfileCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl ProfileCollector {
    pub fn new() -> Self {
        Self {
            started_at: Instant::now(),
            elapsed_ns: 0,
            total_stmts: 0,
            fn_stats: HashMap::new(),
            active_stack: Vec::new(),
        }
    }

    pub fn on_stmt(&mut self) {
        self.total_stmts += 1;
    }

    pub fn enter_fn(&mut self, name: &str) {
        self.active_stack.push(ActiveFrame {
            name: name.to_string(),
            started: Instant::now(),
            child_ns: 0,
        });
    }

    pub fn on_tail_call(&mut self, name: &str) {
        let entry = self.fn_stats.entry(name.to_string()).or_default();
        entry.calls += 1;
    }

    pub fn exit_fn(&mut self) {
        let Some(frame) = self.active_stack.pop() else {
            return;
        };
        let elapsed = frame.started.elapsed().as_nanos();
        let self_ns = elapsed.saturating_sub(frame.child_ns);
        if let Some(parent) = self.active_stack.last_mut() {
            parent.child_ns = parent.child_ns.saturating_add(elapsed);
        }
        let entry = self.fn_stats.entry(frame.name).or_default();
        entry.calls += 1;
        entry.total_ns = entry.total_ns.saturating_add(elapsed);
        entry.self_ns = entry.self_ns.saturating_add(self_ns);
    }

    pub fn finish(&mut self) {
        while !self.active_stack.is_empty() {
            self.exit_fn();
        }
        self.elapsed_ns = self.started_at.elapsed().as_nanos();
    }

    pub fn sorted_functions(&self) -> Vec<(String, FnProfile)> {
        let mut rows: Vec<(String, FnProfile)> = self
            .fn_stats
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        rows.sort_by(|a, b| b.1.total_ns.cmp(&a.1.total_ns).then_with(|| a.0.cmp(&b.0)));
        rows
    }

    pub fn format_report(&self) -> String {
        let total_ms = self.elapsed_ns as f64 / 1_000_000.0;
        let denom = self.elapsed_ns.max(1) as f64;
        let mut out = String::new();
        out.push_str("\n=== Nova Profiler Report ===\n");
        out.push_str(&format!(
            "Total wall time: {:.3} ms | Statements executed: {}\n",
            total_ms, self.total_stmts
        ));
        let rows = self.sorted_functions();
        if rows.is_empty() {
            out.push_str("(no function calls recorded)\n");
            return out;
        }
        out.push_str(&format!(
            "{:<28} {:>10} {:>12} {:>12} {:>8}\n",
            "Function", "Calls", "Total (ms)", "Self (ms)", "Self %"
        ));
        out.push_str(&format!("{:-<74}\n", ""));
        for (name, prof) in rows {
            let fn_total_ms = prof.total_ns as f64 / 1_000_000.0;
            let fn_self_ms = prof.self_ns as f64 / 1_000_000.0;
            let pct = (prof.self_ns as f64 / denom) * 100.0;
            out.push_str(&format!(
                "{:<28} {:>10} {:>12.3} {:>12.3} {:>7.1}%\n",
                name, prof.calls, fn_total_ms, fn_self_ms, pct
            ));
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct BenchCaseResult {
    pub file: String,
    pub name: String,
    pub iterations: usize,
    pub min_us: f64,
    pub mean_us: f64,
    pub median_us: f64,
    pub p95_us: f64,
    pub max_us: f64,
    pub ops_per_sec: f64,
}

#[derive(Debug, Clone)]
pub struct BenchOptions {
    pub iterations: usize,
    pub warmup: usize,
    pub json: bool,
}

impl Default for BenchOptions {
    fn default() -> Self {
        Self {
            iterations: 30,
            warmup: 3,
            json: false,
        }
    }
}

pub fn run_benchmarks_with_io<W: Write>(
    target: &Path,
    opts: &BenchOptions,
    out: &mut W,
) -> Result<Vec<BenchCaseResult>, String> {
    if !target.exists() {
        return Err(format!("Benchmark path not found: {}", target.display()));
    }
    let mut files = Vec::new();
    if target.is_file() {
        files.push(target.to_path_buf());
    } else {
        collect_bench_files(target, &mut files);
        files.sort();
    }

    if files.is_empty() {
        let _ = writeln!(out, "No Nova benchmark files found in {}", target.display());
        return Ok(Vec::new());
    }

    let iters = opts.iterations.max(1);
    let mut results = Vec::new();

    for file in &files {
        let display = file.display().to_string();
        let source =
            fs::read_to_string(file).map_err(|e| format!("cannot read '{}': {}", display, e))?;
        let base_dir = file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let program =
            check_source_in_dir(&display, &source, base_dir.clone()).map_err(|diags| {
                diags
                    .into_iter()
                    .map(|d| d.format(Some(&source)))
                    .collect::<Vec<_>>()
                    .join("\n")
            })?;

        let bench_fns: Vec<String> = program
            .statements
            .iter()
            .filter_map(|s| match &s.kind {
                StmtKind::FnDecl { name, params, .. }
                    if name.starts_with("bench_") && params.is_empty() =>
                {
                    Some(name.clone())
                }
                _ => None,
            })
            .collect();

        if bench_fns.is_empty() {
            let res = measure_program(
                &display, "<script>", &program, &base_dir, &source, opts, iters,
            )?;
            results.push(res);
        } else {
            for bf in bench_fns {
                let mut stmts = program.statements.clone();
                stmts.push(Stmt::new(
                    StmtKind::ExprStmt(Expr::new(
                        ExprKind::Call {
                            callee: Box::new(Expr::new(
                                ExprKind::Ident(bf.clone()),
                                Span::default(),
                            )),
                            args: Vec::new(),
                        },
                        Span::default(),
                    )),
                    Span::default(),
                ));
                let single_prog = Program { statements: stmts };
                let res =
                    measure_program(&display, &bf, &single_prog, &base_dir, &source, opts, iters)?;
                results.push(res);
            }
        }
    }

    if opts.json {
        let entries: Vec<Value> = results
            .iter()
            .map(|r| {
                Value::Map(std::rc::Rc::new(std::cell::RefCell::new(vec![
                    (Value::S("file".into()), Value::S(r.file.clone())),
                    (Value::S("name".into()), Value::S(r.name.clone())),
                    (
                        Value::S("iterations".into()),
                        Value::Ig(r.iterations as i64),
                    ),
                    (Value::S("min_us".into()), Value::F(r.min_us)),
                    (Value::S("mean_us".into()), Value::F(r.mean_us)),
                    (Value::S("median_us".into()), Value::F(r.median_us)),
                    (Value::S("p95_us".into()), Value::F(r.p95_us)),
                    (Value::S("max_us".into()), Value::F(r.max_us)),
                    (Value::S("ops_per_sec".into()), Value::F(r.ops_per_sec)),
                ])))
            })
            .collect();
        let root = Value::Map(std::rc::Rc::new(std::cell::RefCell::new(vec![(
            Value::S("benchmarks".into()),
            Value::List(std::rc::Rc::new(std::cell::RefCell::new(entries))),
        )])));
        let json = stringify_json(&root, None).unwrap_or_else(|_| "{}".to_string());
        let _ = writeln!(out, "{}", json);
    } else {
        let _ = writeln!(
            out,
            "{:<32} {:>7} {:>10} {:>10} {:>10} {:>11}",
            "Benchmark", "Iters", "Min (us)", "Med (us)", "P95 (us)", "Ops/sec"
        );
        let _ = writeln!(out, "{:-<85}", "");
        for r in &results {
            let label = if r.name == "<script>" {
                r.file.clone()
            } else {
                r.name.clone()
            };
            let _ = writeln!(
                out,
                "{:<32} {:>7} {:>10.1} {:>10.1} {:>10.1} {:>11.1}",
                label, r.iterations, r.min_us, r.median_us, r.p95_us, r.ops_per_sec
            );
        }
    }

    Ok(results)
}

fn measure_program(
    file_display: &str,
    name: &str,
    program: &Program,
    base_dir: &Path,
    source: &str,
    opts: &BenchOptions,
    iters: usize,
) -> Result<BenchCaseResult, String> {
    for _ in 0..opts.warmup {
        let mut sink = io::sink();
        let mut interp = Interpreter::with_base_dir(&mut sink, base_dir.to_path_buf());
        interp
            .execute(program)
            .map_err(|e| e.format(file_display, Some(source)))?;
    }

    let mut samples_ns = Vec::with_capacity(iters);
    for _ in 0..iters {
        let mut sink = io::sink();
        let mut interp = Interpreter::with_base_dir(&mut sink, base_dir.to_path_buf());
        let t0 = Instant::now();
        interp
            .execute(program)
            .map_err(|e| e.format(file_display, Some(source)))?;
        samples_ns.push(t0.elapsed().as_nanos());
    }

    samples_ns.sort_unstable();
    let sum_ns: u128 = samples_ns.iter().sum();
    let min_us = samples_ns[0] as f64 / 1_000.0;
    let max_us = samples_ns[samples_ns.len() - 1] as f64 / 1_000.0;
    let mean_ns = sum_ns as f64 / iters as f64;
    let mean_us = mean_ns / 1_000.0;
    let mid = samples_ns.len() / 2;
    let median_us = if samples_ns.len() % 2 == 1 {
        samples_ns[mid] as f64 / 1_000.0
    } else {
        (samples_ns[mid - 1] as f64 + samples_ns[mid] as f64) / 2_000.0
    };
    let p95_idx = ((samples_ns.len() as f64 * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(samples_ns.len() - 1);
    let p95_us = samples_ns[p95_idx] as f64 / 1_000.0;
    let ops_per_sec = if mean_ns > 0.0 {
        1_000_000_000.0 / mean_ns
    } else {
        0.0
    };

    Ok(BenchCaseResult {
        file: file_display.to_string(),
        name: name.to_string(),
        iterations: iters,
        min_us,
        mean_us,
        median_us,
        p95_us,
        max_us,
        ops_per_sec,
    })
}

fn collect_bench_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if matches!(
                name.as_str(),
                "target" | ".git" | "node_modules" | "nova_packages"
            ) {
                continue;
            }
            collect_bench_files(&path, out);
        } else if name.ends_with(".nv")
            && (name.ends_with("_bench.nv") || name.starts_with("bench_"))
        {
            out.push(path);
        }
    }
}
