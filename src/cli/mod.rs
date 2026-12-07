use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use crate::ast::{Expr, ExprKind, Program, Stmt, StmtKind};
use crate::bench::{run_benchmarks_with_io, BenchOptions};
use crate::dap::{run_cli_debugger, DapServer};
use crate::diagnostics::Span;
use crate::fmt::{collect_nova_files, format_file, format_source};
use crate::interp::Interpreter;
use crate::lexer::Lexer;
use crate::lsp::LspServer;
use crate::parser::Parser;
use crate::pkg::{pkg_add, pkg_entry_path, pkg_init, pkg_install, pkg_list, pkg_remove};
use crate::sema::SemanticAnalyzer;
use crate::{
    build_file_with_target, check_file, check_source_in_dir, run_file, run_file_jit,
    run_file_profiled, BuildTarget,
};

const USAGE: &str = "\
Nova (Next-gen Omni Versatile Architecture) CLI
Usage:
  nova run [--jit|--profile] <file.nv>                  Execute (optionally with JIT or profiler)
  nova check <file.nv>                                  Parse and validate without running
  nova build <file.nv> [--emit-c|--emit-mlir|--target wasm] [-o <out>]
                                                        Compile via C AOT, WASM, or MLIR
  nova test [path]                                      Run Nova test files (*_test.nv / test_*.nv)
  nova fmt [--check|--stdout] [path]                    Format Nova source files cleanly
  nova bench [path] [--iters N] [--warmup W] [--json]   Run micro-benchmarks (bench_*.nv)
  nova debug [--dap | <file.nv>]                        Run DAP server or terminal debugger
  nova pkg <init|add|remove|install|list|run|check|test>
                                                        Manage nova.toml packages & dependencies
  nova repl                                             Start interactive Nova environment
  nova lsp                                              Start Language Server Protocol (stdio)
  nova --help | -h                                      Show this help message";

/// Dispatch CLI arguments and return process exit code.
pub fn execute(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{}", USAGE);
        return if args.is_empty() { 1 } else { 0 };
    }

    match args[0].as_str() {
        "run" => handle_run(&args[1..]),
        "check" => handle_check(&args[1..]),
        "build" => handle_build(&args[1..]),
        "test" => handle_test(&args[1..]),
        "fmt" => handle_fmt(&args[1..]),
        "bench" => handle_bench(&args[1..]),
        "debug" => handle_debug(&args[1..]),
        "pkg" => handle_pkg(&args[1..]),
        "repl" => run_repl(),
        "lsp" => LspServer::serve_stdio(),
        other => {
            eprintln!("Unknown command '{}'.\n\n{}", other, USAGE);
            1
        }
    }
}

fn handle_run(args: &[String]) -> i32 {
    if args.len() == 2 && args[0] == "--jit" {
        return match run_file_jit(Path::new(&args[1])) {
            Ok(()) => 0,
            Err(msg) => {
                eprintln!("{}", msg);
                1
            }
        };
    }
    if args.len() == 2 && args[0] == "--profile" {
        return match run_file_profiled(Path::new(&args[1])) {
            Ok(report) => {
                print!("{}", report.format_report());
                0
            }
            Err(msg) => {
                eprintln!("{}", msg);
                1
            }
        };
    }
    if args.len() != 1 {
        eprintln!("Usage: nova run [--jit|--profile] <file.nv>");
        return 1;
    }
    match run_file(Path::new(&args[0])) {
        Ok(()) => 0,
        Err(msg) => {
            eprintln!("{}", msg);
            1
        }
    }
}

fn handle_fmt(args: &[String]) -> i32 {
    let mut check_only = false;
    let mut to_stdout = false;
    let mut target_arg: Option<&str> = None;

    for arg in args {
        match arg.as_str() {
            "--check" => check_only = true,
            "--stdout" => to_stdout = true,
            s if target_arg.is_none() => target_arg = Some(s),
            other => {
                eprintln!("Unexpected argument '{}' in 'nova fmt'", other);
                return 1;
            }
        }
    }

    let target = target_arg
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    if !target.exists() {
        eprintln!("Path not found: {}", target.display());
        return 1;
    }

    if to_stdout {
        if !target.is_file() {
            eprintln!("'nova fmt --stdout' requires a single .nv file");
            return 1;
        }
        let Ok(src) = fs::read_to_string(&target) else {
            eprintln!("Cannot read '{}'", target.display());
            return 1;
        };
        return match format_source(&src) {
            Ok(formatted) => {
                print!("{}", formatted);
                0
            }
            Err(e) => {
                eprintln!("{}", e);
                1
            }
        };
    }

    let mut files = Vec::new();
    collect_nova_files(&target, &mut files);
    if files.is_empty() {
        println!("No Nova files found in {}", target.display());
        return 0;
    }

    let mut changed = 0usize;
    for f in &files {
        match format_file(f, check_only) {
            Ok(true) => {
                changed += 1;
                if check_only {
                    println!("Would reformat: {}", f.display());
                } else {
                    println!("Formatted: {}", f.display());
                }
            }
            Ok(false) => {}
            Err(e) => {
                eprintln!("{}", e);
                return 1;
            }
        }
    }

    if check_only && changed > 0 {
        eprintln!("{} file(s) need formatting.", changed);
        return 1;
    }
    0
}

fn handle_bench(args: &[String]) -> i32 {
    let mut opts = BenchOptions::default();
    let mut target_arg: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => opts.json = true,
            "--iters" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| s.parse::<usize>().ok()) else {
                    eprintln!("Expected positive integer after '--iters'");
                    return 1;
                };
                opts.iterations = val.max(1);
            }
            "--warmup" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| s.parse::<usize>().ok()) else {
                    eprintln!("Expected integer after '--warmup'");
                    return 1;
                };
                opts.warmup = val;
            }
            s if target_arg.is_none() => target_arg = Some(s),
            other => {
                eprintln!("Unexpected argument '{}' in 'nova bench'", other);
                return 1;
            }
        }
        i += 1;
    }
    let target = target_arg
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let mut stdout = io::stdout();
    match run_benchmarks_with_io(&target, &opts, &mut stdout) {
        Ok(_) => 0,
        Err(msg) => {
            eprintln!("{}", msg);
            1
        }
    }
}

fn handle_debug(args: &[String]) -> i32 {
    if args.len() == 1 && args[0] == "--dap" {
        return DapServer::serve_stdio();
    }
    if args.len() == 1 {
        return run_cli_debugger(Path::new(&args[0]));
    }
    eprintln!("Usage: nova debug [--dap | <file.nv>]");
    1
}

fn handle_pkg(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!(
            "Usage: nova pkg <init [name] | add <name> [--path <dir>] [--version <ver>] | remove <name> | install | list | run | check | test>"
        );
        return 1;
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    match args[0].as_str() {
        "init" => {
            let name = args.get(1).map(String::as_str);
            match pkg_init(&cwd, name) {
                Ok(()) => {
                    println!("Initialized Nova package in {}", cwd.display());
                    0
                }
                Err(e) => {
                    eprintln!("{}", e);
                    1
                }
            }
        }
        "add" => {
            let Some(dep_name) = args.get(1) else {
                eprintln!("Usage: nova pkg add <name> [--path <dir>] [--version <ver>]");
                return 1;
            };
            let mut path_opt: Option<&str> = None;
            let mut ver_opt: Option<&str> = None;
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--path" => {
                        i += 1;
                        path_opt = args.get(i).map(String::as_str);
                        if path_opt.is_none() {
                            eprintln!("Expected directory path after '--path'");
                            return 1;
                        }
                    }
                    "--version" => {
                        i += 1;
                        ver_opt = args.get(i).map(String::as_str);
                        if ver_opt.is_none() {
                            eprintln!("Expected semver string after '--version'");
                            return 1;
                        }
                    }
                    other => {
                        eprintln!("Unexpected argument '{}' in 'nova pkg add'", other);
                        return 1;
                    }
                }
                i += 1;
            }
            match pkg_add(&cwd, dep_name, path_opt, ver_opt) {
                Ok(locked) => {
                    println!("Added '{}' ({} locked package(s)).", dep_name, locked.len());
                    0
                }
                Err(e) => {
                    eprintln!("{}", e);
                    1
                }
            }
        }
        "remove" => {
            let Some(dep_name) = args.get(1) else {
                eprintln!("Usage: nova pkg remove <name>");
                return 1;
            };
            match pkg_remove(&cwd, dep_name) {
                Ok(true) => {
                    println!("Removed '{}'.", dep_name);
                    0
                }
                Ok(false) => {
                    eprintln!("Dependency '{}' not found in nova.toml", dep_name);
                    1
                }
                Err(e) => {
                    eprintln!("{}", e);
                    1
                }
            }
        }
        "install" => match pkg_install(&cwd) {
            Ok(locked) => {
                println!("Installed {} package(s).", locked.len());
                0
            }
            Err(e) => {
                eprintln!("{}", e);
                1
            }
        },
        "list" | "tree" => match pkg_list(&cwd) {
            Ok(out) => {
                print!("{}", out);
                0
            }
            Err(e) => {
                eprintln!("{}", e);
                1
            }
        },
        "run" => match pkg_entry_path(&cwd) {
            Ok(entry) => match run_file(&entry) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("{}", e);
                    1
                }
            },
            Err(e) => {
                eprintln!("{}", e);
                1
            }
        },
        "check" => match pkg_entry_path(&cwd) {
            Ok(entry) => match check_file(&entry) {
                Ok(()) => {
                    println!("OK: {}", entry.display());
                    0
                }
                Err(e) => {
                    eprintln!("{}", e);
                    1
                }
            },
            Err(e) => {
                eprintln!("{}", e);
                1
            }
        },
        "test" => {
            let mut stdout = io::stdout();
            run_test_suite_with_io(&cwd, &mut stdout)
        }
        other => {
            eprintln!("Unknown 'nova pkg' subcommand '{}'", other);
            1
        }
    }
}

fn handle_check(args: &[String]) -> i32 {
    if args.len() != 1 {
        eprintln!("Usage: nova check <file.nv>");
        return 1;
    }
    match check_file(Path::new(&args[0])) {
        Ok(()) => {
            println!("OK: {}", args[0]);
            0
        }
        Err(msg) => {
            eprintln!("{}", msg);
            1
        }
    }
}

fn handle_build(args: &[String]) -> i32 {
    let mut target = BuildTarget::NativeExe;
    let mut file_arg: Option<&str> = None;
    let mut out_arg: Option<&str> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--emit-c" => target = BuildTarget::EmitC,
            "--emit-mlir" => target = BuildTarget::EmitMlir,
            "--target" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Expected target name after '--target'");
                    return 1;
                }
                match args[i].as_str() {
                    "wasm" | "wasi" => target = BuildTarget::Wasm,
                    "native" | "c" => target = BuildTarget::NativeExe,
                    other => {
                        eprintln!(
                            "Unknown build target '{}' (expected 'wasm' or 'native')",
                            other
                        );
                        return 1;
                    }
                }
            }
            "-o" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Expected path after '-o'");
                    return 1;
                }
                out_arg = Some(&args[i]);
            }
            s if file_arg.is_none() => file_arg = Some(s),
            other => {
                eprintln!("Unexpected argument '{}' in 'nova build'", other);
                return 1;
            }
        }
        i += 1;
    }

    let Some(file) = file_arg else {
        eprintln!("Usage: nova build <file.nv> [--emit-c|--emit-mlir|--target wasm] [-o <output>]");
        return 1;
    };

    match build_file_with_target(Path::new(file), out_arg.map(Path::new), target) {
        Ok(out_path) => {
            println!("Built: {}", out_path.display());
            0
        }
        Err(msg) => {
            eprintln!("{}", msg);
            1
        }
    }
}

fn handle_test(args: &[String]) -> i32 {
    if args.len() > 1 {
        eprintln!("Usage: nova test [path]");
        return 1;
    }
    let target = args
        .first()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let mut stdout = io::stdout();
    run_test_suite_with_io(&target, &mut stdout)
}

/// Discover and execute Nova `.nv` test files, writing test results to `out`.
pub fn run_test_suite_with_io<W: Write>(target: &Path, out: &mut W) -> i32 {
    if !target.exists() {
        let _ = writeln!(out, "Test path not found: {}", target.display());
        return 1;
    }

    let mut files = Vec::new();
    if target.is_file() {
        files.push(target.to_path_buf());
    } else {
        collect_nova_test_files(target, &mut files);
        files.sort();
    }

    if files.is_empty() {
        let _ = writeln!(out, "No Nova test files found in {}", target.display());
        return 0;
    }

    let mut passed = 0usize;
    let mut failed = 0usize;

    for file in &files {
        let display = file.display().to_string();
        let source = match fs::read_to_string(file) {
            Ok(s) => s,
            Err(e) => {
                let _ = writeln!(out, "FAIL {}: cannot read file ({})", display, e);
                failed += 1;
                continue;
            }
        };
        let base_dir = file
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
                let _ = writeln!(out, "FAIL {}:\n{}", display, formatted);
                failed += 1;
                continue;
            }
        };

        let test_fns: Vec<String> = program
            .statements
            .iter()
            .filter_map(|s| match &s.kind {
                StmtKind::FnDecl { name, params, .. }
                    if name.starts_with("test_") && params.is_empty() =>
                {
                    Some(name.clone())
                }
                _ => None,
            })
            .collect();

        if test_fns.is_empty() {
            let mut buf = Vec::new();
            let mut interp = Interpreter::with_base_dir(&mut buf, base_dir);
            match interp.execute(&program) {
                Ok(_) => {
                    let _ = writeln!(out, "PASS {}", display);
                    passed += 1;
                }
                Err(err) => {
                    let _ = writeln!(
                        out,
                        "FAIL {}:\n{}",
                        display,
                        err.format(&display, Some(&source))
                    );
                    failed += 1;
                }
            }
        } else {
            let _ = writeln!(out, "Running {} ({} test(s)):", display, test_fns.len());
            for tf in test_fns {
                let mut isolated_stmts = program.statements.clone();
                isolated_stmts.push(Stmt::new(
                    StmtKind::ExprStmt(Expr::new(
                        ExprKind::Call {
                            callee: Box::new(Expr::new(
                                ExprKind::Ident(tf.clone()),
                                Span::default(),
                            )),
                            args: Vec::new(),
                        },
                        Span::default(),
                    )),
                    Span::default(),
                ));
                let isolated_prog = Program {
                    statements: isolated_stmts,
                };
                let mut buf = Vec::new();
                let mut interp = Interpreter::with_base_dir(&mut buf, base_dir.clone());
                match interp.execute(&isolated_prog) {
                    Ok(_) => {
                        let _ = writeln!(out, "  PASS {}::{}", display, tf);
                        passed += 1;
                    }
                    Err(err) => {
                        let _ = writeln!(
                            out,
                            "  FAIL {}::{}:\n{}",
                            display,
                            tf,
                            err.format(&display, Some(&source))
                        );
                        failed += 1;
                    }
                }
            }
        }
    }

    let total = passed + failed;
    let _ = writeln!(
        out,
        "Test summary: {} passed, {} failed ({} total)",
        passed, failed, total
    );
    if failed == 0 {
        0
    } else {
        1
    }
}

fn collect_nova_test_files(dir: &Path, out: &mut Vec<PathBuf>) {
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
            collect_nova_test_files(&path, out);
        } else if name.ends_with(".nv") && (name.ends_with("_test.nv") || name.starts_with("test_"))
        {
            out.push(path);
        }
    }
}

/// Interactive Read-Eval-Print Loop (`nova repl`).
pub fn run_repl() -> i32 {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    run_repl_with_io(stdin.lock(), &mut stdout, &mut stderr)
}

/// Testable REPL loop using supplied reader/writers.
pub fn run_repl_with_io<R: BufRead, W: Write, E: Write>(
    mut reader: R,
    stdout: &mut W,
    stderr: &mut E,
) -> i32 {
    let _ = writeln!(stdout, "Nova REPL (type 'exit' or Ctrl+D/Ctrl+Z to quit)");
    let base_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut sema = SemanticAnalyzer::new();
    let mut interp = Interpreter::with_base_dir(stdout, base_dir);
    let mut buffer = String::new();
    let mut in_block = false;

    loop {
        let prompt = if in_block { "... " } else { "nova> " };
        let _ = write!(interp.stdout_mut(), "{}", prompt);
        let _ = interp.stdout_mut().flush();

        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => {
                if !buffer.trim().is_empty() {
                    eval_repl_chunk(&buffer, &mut sema, &mut interp, stderr);
                }
                break;
            }
            Ok(_) => {}
            Err(e) => {
                let _ = writeln!(stderr, "REPL read error: {}", e);
                return 1;
            }
        }

        let trimmed = line.trim();
        if !in_block && (trimmed == "exit" || trimmed == "quit") {
            break;
        }

        if in_block && trimmed.is_empty() {
            in_block = false;
            eval_repl_chunk(&buffer, &mut sema, &mut interp, stderr);
            buffer.clear();
            continue;
        }

        if !in_block && trimmed.is_empty() {
            continue;
        }

        buffer.push_str(&line);
        if trimmed.ends_with(':') {
            in_block = true;
            continue;
        }

        if !in_block {
            eval_repl_chunk(&buffer, &mut sema, &mut interp, stderr);
            buffer.clear();
        }
    }
    0
}

fn eval_repl_chunk<W: Write, E: Write>(
    src: &str,
    sema: &mut SemanticAnalyzer,
    interp: &mut Interpreter<'_, W>,
    stderr: &mut E,
) {
    let tokens = match Lexer::new(src).tokenize() {
        Ok(t) => t,
        Err(diag) => {
            let _ = writeln!(stderr, "{}", diag.with_file("<repl>").format(Some(src)));
            return;
        }
    };
    let program = match Parser::new(tokens).parse_program() {
        Ok(p) => p,
        Err(diag) => {
            let _ = writeln!(stderr, "{}", diag.with_file("<repl>").format(Some(src)));
            return;
        }
    };
    if let Err(diags) = sema.check_incremental(&program) {
        for d in diags {
            let _ = writeln!(stderr, "{}", d.with_file("<repl>").format(Some(src)));
        }
        return;
    }
    match interp.execute_incremental(&program) {
        Ok(val) => {
            if !matches!(val, crate::runtime::Value::Void)
                && program
                    .statements
                    .last()
                    .is_some_and(|s| matches!(s.kind, crate::ast::StmtKind::ExprStmt(_)))
            {
                let _ = writeln!(interp.stdout_mut(), "{}", val.format_display());
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "{}", err.format("<repl>", Some(src)));
        }
    }
}
