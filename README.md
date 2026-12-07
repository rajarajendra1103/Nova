# Nova (*Next-gen Omni Versatile Architecture*)

Nova is a general-purpose, Python-inspired, indentation-based programming language (`.nv`) with a hybrid static/dynamic type system and a Rust-based compiler and interpreter toolchain.

> **Status**: v1.1+ Complete Toolchain! Lexer, Pratt/Recursive-Descent Parser, Hybrid Type Checker (with Generics & Cross-Module Checks), TCO Interpreter, Cranelift JIT (`--jit`, OOP/Exceptions/Memory), Native C11 AOT (`nova build`, OOP/Exceptions/Memory), WASM/WASI (`--target wasm`), MLIR Emitter (`--emit-mlir`), Parallel Worker Pool, 19 Pure-Rust Stdlib Modules (`math`, `fs`, `path`, `json`, `random`, `time`, `datetime`, `regex`, `sys`, `process`, `env`, `net`, `mem`, `hash`, `encoding`, `csv`, `xml`, `compression`, `testing`), Stage 2 Ergonomics (`enum`, Pattern Matching + Guards, Nested/`*rest` Destructuring, Operator Overloading, Custom `@decorator`s, Lazy `yield` Generators), Stage 3 Production Concurrency (Non-Blocking Pooled `async fn`/`spawn`, Bounded/Closable `Channel`, Timeouts, `CancellationToken`), Stage 4 Developer Tooling (`nova fmt`, `nova bench`/`--profile`, `nova debug` DAP/CLI, `nova pkg`), Hybrid Auto+Manual Memory (`Weak`/`drop`/`arena:`/`unsafe:`), `nova test`, `nova lsp` + VS Code Extension, and runnable `examples/` pass **84/84 integration tests** across 13 integration suites.

---

## Documentation Index

| Document | Purpose |
|---|---|
| [docs/BRIEF.md](docs/BRIEF.md) | Project discovery profile, scope, constraints, and open questions |
| [docs/PRD.md](docs/PRD.md) | Core v1 features, deferred roadmap, non-functional requirements, success criteria |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Rust compiler pipeline (`Lexer -> Parser -> AST -> Sema -> NIR -> Backends`), runtime, folder layout |
| [docs/DESIGN.md](docs/DESIGN.md) | CLI commands (`nova run/check/build/repl`), diagnostic formatting, `.nv` surface syntax |
| [docs/DECISIONS.md](docs/DECISIONS.md) | Architecture & Language Decision Records (finalized ADRs + open items needing confirmation) |
| [docs/MEMORY.md](docs/MEMORY.md) | Current project status, completed work, known issues, next step |
| [docs/TEST_PLAN.md](docs/TEST_PLAN.md) | 9-level compiler/runtime test strategy + 5 `.nv` reference programs |
| [docs/SECURITY.md](docs/SECURITY.md) | Memory safety, numeric traps, parallel-safety enforcement, input/module validation |
| [docs/PROMPTS.md](docs/PROMPTS.md) | Ready-to-paste Structured Vibe Coding prompts tailored for building Nova |
| [RULES.md](RULES.md) | AI & contributor development rulebook |
| [TASKS.md](TASKS.md) | Phased vertical-slice implementation backlog |

---

## Language Highlights (from Spec)
- **Clean indentation syntax**: `.nv` files, lowercase keywords, block colons `:`, no mandatory `main()`.
- **Hybrid typing & null safety**: Dynamic inferred bindings (`x = 20`) alongside statically enforced types (`x: ig = 20`), non-null by default, opt-in `T?` optionals, strict `null == null`.
- **Error-safe numerics**: `/` always yields `f`; `//` floors toward $-\infty$; `ig` overflow traps with `OverflowError`; division by zero (int & float) traps with `DivisionError`.
- **Strict lexical scope**: No `global` or `nonlocal`; outer variables are read-only inside functions/closures.
- **Built-in CPU parallelism**: Compiler-checked `par for` loops + bit-for-bit deterministic `parallel.sum()`, `parallel.min()`, `parallel.max()`, `parallel.count()`.
- **Structured errors**: `try` / `handle` / `finally` / `throw` with automatic call-chain propagation.

## CLI Usage
```bash
nova check program.nv                   # Parse and validate without executing
nova run program.nv                     # Execute via interpreter (with TCO)
nova run --jit program.nv               # Execute via Cranelift native JIT
nova run --profile program.nv           # Execute with function & statement profiler
nova build program.nv                   # Compile native executable via SSA NIR -> C11 -> cl.exe/cc
nova build program.nv --emit-c          # Emit standalone C11 code from SSA NIR
nova build program.nv --target wasm     # Emit standalone WebAssembly (WASI preview1) .wasm binary
nova build program.nv --emit-mlir       # Emit textual MLIR dialect IR from SSA NIR
nova test [path]                        # Run *_test.nv / test_*.nv test suites
nova fmt [--check|--stdout] [path]      # Format .nv source files canonically
nova bench [path] [--iters N] [--json]  # Run bench_*.nv / *_bench.nv micro-benchmarks
nova debug [--dap | program.nv]         # Run DAP debug adapter or interactive terminal debugger
nova pkg <init|add|remove|install|list|run|check|test>
                                        # Manage nova.toml packages & nova_packages/
nova repl                               # Interactive Nova environment
nova lsp                                # Start stdio Language Server Protocol server
```

## Showcase Examples (`examples/`) & Editor Tooling (`editors/vscode/`)
- **OOP, Interfaces, Generics & Custom Errors**: `nova run examples/01_oop_generics_domain.nv`
- **Data Parallelism & Concurrency**: `nova run examples/02_concurrency_and_parallel.nv`
- **Pure-Rust Stdlib (`math`, `fs`, `json`)**: `nova run examples/03_stdlib_json_fs_math.nv`
- **Pipelines, Lambdas, Match, BigInt & Complex**: `nova run examples/04_data_pipelines_and_match.nv`
- **Test Runner Showcase**: `nova test examples`
- **VS Code Extension**: See [`editors/vscode/README.md`](editors/vscode/README.md) for `.nv` TextMate highlighting + zero-dependency `nova lsp` integration.

## Quick Start for AI-Assisted Development
1. Review the open decisions in [docs/DECISIONS.md](docs/DECISIONS.md) (`ADR-010`–`ADR-017`).
2. Paste the **Kickoff Prompt** from [docs/PROMPTS.md](docs/PROMPTS.md) into your AI coding session.
3. Build one task at a time from [TASKS.md](TASKS.md), keeping [docs/MEMORY.md](docs/MEMORY.md) updated after each session.
