pub mod ast;
pub mod backends;
pub mod bench;
pub mod cli;
pub mod dap;
pub mod diagnostics;
pub mod fmt;
pub mod interp;
pub mod lexer;
pub mod lsp;
pub mod modules;
pub mod nir;
pub mod parser;
pub mod pkg;
pub mod runtime;
pub mod sema;

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use diagnostics::{Diagnostic, DiagnosticKind};
use interp::Interpreter;
use lexer::Lexer;
use parser::Parser;
use sema::SemanticAnalyzer;

/// Parse and statically validate a Nova source string without executing it.
pub fn check_source(file_name: &str, source: &str) -> Result<ast::Program, Vec<Diagnostic>> {
    check_source_with_analyzer(file_name, source, SemanticAnalyzer::new())
}

/// Parse and statically validate a Nova source string using `base_dir` for cross-module resolution.
pub fn check_source_in_dir(
    file_name: &str,
    source: &str,
    base_dir: PathBuf,
) -> Result<ast::Program, Vec<Diagnostic>> {
    check_source_with_analyzer(file_name, source, SemanticAnalyzer::new_in_dir(base_dir))
}

fn check_source_with_analyzer(
    file_name: &str,
    source: &str,
    analyzer: SemanticAnalyzer,
) -> Result<ast::Program, Vec<Diagnostic>> {
    let tokens = Lexer::new(source)
        .tokenize()
        .map_err(|e| vec![e.with_file(file_name)])?;
    let program = Parser::new(tokens)
        .parse_program()
        .map_err(|e| vec![e.with_file(file_name)])?;
    analyzer.check(&program).map_err(|errs| {
        errs.into_iter()
            .map(|e| {
                if e.file.is_some() {
                    e
                } else {
                    e.with_file(file_name)
                }
            })
            .collect::<Vec<_>>()
    })?;
    Ok(program)
}

/// Check and lower a Nova source string into verified SSA NIR.
pub fn compile_to_nir(file_name: &str, source: &str) -> Result<nir::NirModule, String> {
    let program = check_source(file_name, source).map_err(|diags| {
        diags
            .into_iter()
            .map(|d| d.format(Some(source)))
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    let mut module = nir::lower_program(&program);
    nir::optimize_module(&mut module);
    nir::verify_module(&module).map_err(|errs| errs.join("\n"))?;
    Ok(module)
}

/// Check and execute a Nova source string with a base directory for module resolution.
pub fn run_source_in_dir<W: Write>(
    file_name: &str,
    source: &str,
    base_dir: PathBuf,
    stdout: &mut W,
) -> Result<(), String> {
    let program = match check_source_in_dir(file_name, source, base_dir.clone()) {
        Ok(prog) => prog,
        Err(diags) => {
            let formatted = diags
                .into_iter()
                .map(|d| d.format(Some(source)))
                .collect::<Vec<_>>()
                .join("\n");
            return Err(formatted);
        }
    };

    let mut interp = Interpreter::with_base_dir(stdout, base_dir);
    interp
        .execute(&program)
        .map(|_| ())
        .map_err(|err| err.format(file_name, Some(source)))
}

/// Check and execute a Nova source string, capturing or writing stdout.
pub fn run_source_with_output<W: Write>(
    file_name: &str,
    source: &str,
    stdout: &mut W,
) -> Result<(), String> {
    let base_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    run_source_in_dir(file_name, source, base_dir, stdout)
}

/// Check a `.nv` file from disk.
pub fn check_file(path: &Path) -> Result<(), String> {
    let display = path.display().to_string();
    let source = fs::read_to_string(path).map_err(|e| {
        Diagnostic::new(
            DiagnosticKind::IoError,
            format!("cannot read '{}': {}", display, e),
            None,
        )
        .to_string()
    })?;

    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    check_source_in_dir(&display, &source, base_dir)
        .map(|_| ())
        .map_err(|diags| {
            diags
                .into_iter()
                .map(|d| d.format(Some(&source)))
                .collect::<Vec<_>>()
                .join("\n")
        })
}

/// Run a `.nv` file from disk writing output to standard output.
pub fn run_file(path: &Path) -> Result<(), String> {
    let display = path.display().to_string();
    let source = fs::read_to_string(path).map_err(|e| {
        Diagnostic::new(
            DiagnosticKind::IoError,
            format!("cannot read '{}': {}", display, e),
            None,
        )
        .to_string()
    })?;

    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    let mut out = io::stdout();
    run_source_in_dir(&display, &source, base_dir, &mut out)
}

/// Check, execute, and profile a Nova source string.
pub fn run_source_profiled<W: Write>(
    file_name: &str,
    source: &str,
    base_dir: PathBuf,
    stdout: &mut W,
) -> Result<bench::ProfileCollector, String> {
    let program = check_source_in_dir(file_name, source, base_dir.clone()).map_err(|diags| {
        diags
            .into_iter()
            .map(|d| d.format(Some(source)))
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    let mut interp = Interpreter::with_base_dir(stdout, base_dir);
    interp.set_current_file(file_name);
    interp.enable_profiler();
    interp
        .execute(&program)
        .map_err(|err| err.format(file_name, Some(source)))?;
    Ok(interp.take_profile().unwrap_or_default())
}

/// Run and profile a `.nv` file from disk.
pub fn run_file_profiled(path: &Path) -> Result<bench::ProfileCollector, String> {
    let display = path.display().to_string();
    let source = fs::read_to_string(path).map_err(|e| {
        Diagnostic::new(
            DiagnosticKind::IoError,
            format!("cannot read '{}': {}", display, e),
            None,
        )
        .to_string()
    })?;
    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let mut out = io::stdout();
    run_source_profiled(&display, &source, base_dir, &mut out)
}

/// Check, lower to SSA NIR, JIT-compile via Cranelift, and return captured output.
pub fn run_source_jit(file_name: &str, source: &str) -> Result<String, String> {
    let nir_mod = compile_to_nir(file_name, source)?;
    backends::cranelift_jit::execute_nir_jit(&nir_mod)
}

/// Execute a `.nv` file via the Cranelift JIT backend.
pub fn run_file_jit(path: &Path) -> Result<(), String> {
    let display = path.display().to_string();
    let source = fs::read_to_string(path).map_err(|e| {
        Diagnostic::new(
            DiagnosticKind::IoError,
            format!("cannot read '{}': {}", display, e),
            None,
        )
        .to_string()
    })?;
    let output = run_source_jit(&display, &source)?;
    if !output.is_empty() {
        print!("{}", output);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildTarget {
    NativeExe,
    EmitC,
    Wasm,
    EmitMlir,
}

/// Compile a `.nv` file AOT via SSA NIR -> C11 -> native executable (`cl.exe` / `cc`).
pub fn build_file(
    path: &Path,
    output_override: Option<&Path>,
    emit_c_only: bool,
) -> Result<PathBuf, String> {
    let target = if emit_c_only {
        BuildTarget::EmitC
    } else {
        BuildTarget::NativeExe
    };
    build_file_with_target(path, output_override, target)
}

/// Compile a `.nv` file using the selected target backend (`NativeExe`, `EmitC`, `Wasm`, `EmitMlir`).
pub fn build_file_with_target(
    path: &Path,
    output_override: Option<&Path>,
    target: BuildTarget,
) -> Result<PathBuf, String> {
    let display = path.display().to_string();
    let source = fs::read_to_string(path).map_err(|e| {
        Diagnostic::new(
            DiagnosticKind::IoError,
            format!("cannot read '{}': {}", display, e),
            None,
        )
        .to_string()
    })?;

    let nir_mod = compile_to_nir(&display, &source)?;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("nova_out");
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    match target {
        BuildTarget::Wasm => {
            let wasm_bytes = backends::wasm_aot::emit_wasm(&nir_mod)?;
            let wasm_out = output_override
                .map(Path::to_path_buf)
                .unwrap_or_else(|| parent.join(format!("{}.wasm", stem)));
            fs::write(&wasm_out, wasm_bytes)
                .map_err(|e| format!("failed to write '{}': {}", wasm_out.display(), e))?;
            return Ok(wasm_out);
        }
        BuildTarget::EmitMlir => {
            let mlir_text = backends::mlir::emit_mlir(&nir_mod)?;
            let mlir_out = output_override
                .map(Path::to_path_buf)
                .unwrap_or_else(|| parent.join(format!("{}.mlir", stem)));
            fs::write(&mlir_out, mlir_text)
                .map_err(|e| format!("failed to write '{}': {}", mlir_out.display(), e))?;
            return Ok(mlir_out);
        }
        BuildTarget::EmitC | BuildTarget::NativeExe => {}
    }

    let c_source = backends::aot_c::emit_c(&nir_mod)?;

    if target == BuildTarget::EmitC {
        let c_out = output_override
            .map(Path::to_path_buf)
            .unwrap_or_else(|| parent.join(format!("{}.c", stem)));
        fs::write(&c_out, c_source)
            .map_err(|e| format!("failed to write '{}': {}", c_out.display(), e))?;
        return Ok(c_out);
    }

    let temp_dir = std::env::temp_dir();
    let c_temp = temp_dir.join(format!("{}_{}.c", stem, std::process::id()));
    let obj_temp = temp_dir.join(format!("{}_{}.obj", stem, std::process::id()));
    fs::write(&c_temp, &c_source)
        .map_err(|e| format!("failed to write temporary C file: {}", e))?;

    let exe_ext = if cfg!(windows) { "exe" } else { "out" };
    let exe_out = output_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| parent.join(format!("{}.{}", stem, exe_ext)));

    let status = compile_c_to_native(&c_temp, &obj_temp, &exe_out);
    let _ = fs::remove_file(&c_temp);
    let _ = fs::remove_file(&obj_temp);
    status?;
    Ok(exe_out)
}

fn compile_c_to_native(c_path: &Path, obj_path: &Path, exe_out: &Path) -> Result<(), String> {
    if cfg!(windows) {
        let direct = std::process::Command::new("cl.exe")
            .arg("/nologo")
            .arg("/O2")
            .arg("/W3")
            .arg(format!("/Fo:{}", obj_path.display()))
            .arg(format!("/Fe:{}", exe_out.display()))
            .arg(c_path)
            .output();

        if let Ok(out) = direct {
            if out.status.success() {
                return Ok(());
            }
            return Err(format!(
                "cl.exe failed:\n{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }

        // Fallback: initialize VS 2022 BuildTools environment if cl.exe is not on PATH
        let vcvars = r"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat";
        if Path::new(vcvars).exists() {
            let bat_path =
                std::env::temp_dir().join(format!("nova_msvc_{}.cmd", std::process::id()));
            let bat_body = format!(
                "@echo off\r\ncall \"{}\" >nul\r\ncl.exe /nologo /O2 /W3 /Fo:\"{}\" /Fe:\"{}\" \"{}\"\r\n",
                vcvars,
                obj_path.display(),
                exe_out.display(),
                c_path.display()
            );
            fs::write(&bat_path, bat_body)
                .map_err(|e| format!("failed to write MSVC wrapper script: {}", e))?;
            let out = std::process::Command::new("cmd")
                .args(["/C"])
                .arg(&bat_path)
                .output();
            let _ = fs::remove_file(&bat_path);
            let out = out.map_err(|e| format!("failed to launch MSVC cl.exe: {}", e))?;
            if out.status.success() {
                return Ok(());
            }
            return Err(format!(
                "cl.exe failed:\n{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        Err(
            "MSVC cl.exe not found on PATH and VS 2022 BuildTools vcvars64.bat not found"
                .to_string(),
        )
    } else {
        let out = std::process::Command::new("cc")
            .arg("-O2")
            .arg(c_path)
            .arg("-lm")
            .arg("-o")
            .arg(exe_out)
            .output()
            .map_err(|e| format!("failed to launch C compiler 'cc': {}", e))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(format!(
                "cc failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            ))
        }
    }
}
