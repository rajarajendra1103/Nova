# Project Memory

## Current status
**v1.1+ Toolchain, Complete OOP, Generics (`Box[T]`), Cross-Module Static Checking, 19 Pure-Rust Stdlib Modules (`math`, `fs`, `json`, `random`, `time`, `path`, `regex`, `sys`, `net`, `mem`, `hash`, `encoding`, `datetime`, `csv`, `xml`, `compression`, `process`, `env`, `testing`), Stage 2 Ergonomics (`enum`, `match`, Destructuring, Operators, Decorators, `yield`), Stage 3 Production Concurrency (`WorkerPool`, Non-Blocking `async fn`/`spawn`, Bounded/Closable `Channel`, Timeouts, `CancellationToken`), Stage 4 Developer Tooling (`nova fmt`, `nova bench`/`--profile`, `nova debug` DAP/CLI, `nova pkg`), Hybrid Auto+Manual Memory (`Weak`, `drop`, `arena:`, `unsafe:`), `nova test`, Compiled JIT/AOT OOP/Exceptions/Memory, LSP/VS Code Tooling, & Showcase Examples Complete.**
All 84 integration tests across 13 test suites pass offline (`cargo fmt --check`, `cargo clippy --all-targets --offline -- -D warnings`, `cargo test --offline`, `cargo build --release --offline`).

## Completed
- **Phase 1–5 (`TASK-001`–`TASK-019`)**: ADRs, Cargo setup, diagnostics/CLI, Lexer, AST, Parser, Hybrid Type Checker, AST Interpreter, control flow (`if`/`else if`/`else`/`check`/`match`/loops), collections (`List`/`Tuple`/`Set`/`Map`/slicing), strings, functions, error handling (`try`/`handle`/`finally`/`throw`), modules/imports, lambdas, `take` comprehensions, `nova repl`, `par for` safety & worker pool, deterministic `parallel.*`, and SSA NIR.
- **Phase 6 (`TASK-020`–`TASK-023`)**:
  - Verified all 5 `.nv` reference programs (`calculator.nv`, `student_management.nv`, `banking.nv`, `inventory.nv`, `text_analyzer.nv`).
  - Implemented Cranelift `0.135.1` JIT backend (`src/backends/cranelift_jit.rs`, `nova run --jit`) lowering SSA NIR to native code with C-ABI runtime helpers (`nv_jit_*`) and conformance tests against Interpreter.
  - Implemented zero-dependency NIR -> C11 AOT compiler backend (`src/backends/aot_c.rs`) wired to `nova build <file.nv>` (`--emit-c`, `-o`).
  - Implemented direct SSA NIR -> WebAssembly WASI preview1 binary backend (`src/backends/wasm_aot.rs`, `nova build --target wasm`) and textual MLIR emitter (`src/backends/mlir.rs`, `nova build --emit-mlir`).
- **v1.1+ Spec Features (`tests/advanced_features_tests.rs`)**:
  - Added arbitrary-precision `BigInt` (`src/runtime/bigint.rs`, `big`), complex `cx` (`3 + 4i`, `cx()`, `.real`/`.imag`), enforced 1-char `c`, `swap(a, b)`, `deepcopy()`, `grapheme_len()`, nested `take` comprehensions, and Tail-Call Optimization (TCO).
  - Implemented function overloading (exact-match priority, rejecting return-type-only overloads and ambiguous dynamic calls at compile time).
  - Implemented complete Nova OOP spec (`ADR-019`, `tests/oop_spec_tests.rs`): `extends`/`implements`/`interface`/`pass`/`super`, `@staticmethod`/`@classmethod`/`@property`/`@setter`/`@abstract`, `public`/`private`/`protected`, `abstract`/`final`/`frozen`, nested classes, non-dunder special methods (`init`, `str`, `repr`, `eq`, `lt`, `gt`, `len`, `contains`, `iter`, `next`, `hash`), `StopIteration`, reflection (`type`, `isinstance`, `issubclass`, `hasattr`, `getattr`, `setattr`, `delattr`, `dir`, `hash`), `.copy()`/`deepcopy()`, cross-module exported classes, and custom error classes with extra fields.
  - Implemented Generics (`Box[T]`, `Pair[K, V]`, generic `fn`/`interface`/`extends`, type inference, runtime `type_args` reification) and Cross-Module Static Checking (`check_source_in_dir`, static missing-export/circular/final/private checks) (`ADR-020`).
  - Implemented pure-Rust Stdlib (`math`, `fs`, `json` in `src/modules/`), `assert`/`assert_eq`/`AssertionError`, and `nova test [path]` CLI runner (`tests/stdlib_and_test_runner.rs`, `ADR-021`).
  - Lowered complete OOP (`class`, inheritance, `super`, `@property`/`@setter`, `@staticmethod`/`@classmethod`, `frozen`, `str`/`eq`/`lt`/`len`, bound methods, custom errors with fields) and typed `try`/`handle`/`finally`/`throw` through SSA NIR (`src/nir/`) into both Cranelift JIT (`src/backends/cranelift_jit.rs`) and native C11 AOT (`src/backends/aot_c.rs`) with 3-engine conformance verification (`tests/conformance_tests.rs`, `ADR-022`).
  - Built zero-dependency Language Server (`src/lsp/mod.rs`, `nova lsp`), VS Code extension + TextMate grammar (`editors/vscode/`), 5 verified `.nv` showcase examples (`examples/`), and LSP/examples integration tests (`tests/lsp_and_examples_tests.rs`, `ADR-023`).
  - Expanded Pure-Rust Stdlib (`src/modules/`) with `random`, `time`, `path`, `regex`, `sys`, and `net` (TCP sockets + HTTP/1.1 client), wired into `sema`, `interp`, and `lsp` (`ADR-024`, `tests/stdlib_and_test_runner.rs`).
  - Implemented Hybrid Automatic + Manual Memory Management (`ADR-025`): automatic default + `Weak`/`drop` cycle breaking, scoped `arena:`/`arena a:` deterministic bulk cleanup, managed `mem.buffer`, and `unsafe:`-gated `mem.alloc`/`realloc`/`free`/`read_*`/`write_*`/`copy` with `MemoryError` safety across Interpreter, Cranelift JIT, and Native C11 AOT.
  - Completed Stage 1 Pure-Rust Stdlib Expansion (`ADR-026`, `tests/stdlib_and_test_runner.rs`): `hash`, `encoding`, `datetime`, `csv`, `xml`, `compression` (DEFLATE/gzip/ZIP), `process`, `env` (with `.env` loader), and `testing` (`assert_throws`, `assert_approx`, etc.), wired across `modules`, `sema`, `interp`, `lsp`, and VS Code syntax highlighting.
  - Completed Stage 2 Language Ergonomics (`ADR-027`, `tests/stage2_ergonomics_tests.rs`): `enum` (unit, valued, & algebraic payload variants + methods), extended `match` patterns & `if` guards, nested/`*rest` destructuring in assignments and `for` loops, non-dunder operator overloading (`add`/`radd`/`sub`/`mul`/`div`/`neg`/`getitem`/`setitem`/`call`/`bitor`...), user-defined `@decorator`s, and resumable `yield` lazy generators.
  - Implemented `async`/`await` (disallowing `await` inside sync `fn`), multi-threaded `spawn`, `Channel[T]()`, `send`/`receive`, `Mutex`, `Atomic`, and `Semaphore`.
  - Completed Stage 3 Production Concurrency & Async Runtime (`ADR-028`, `tests/stage3_concurrency_tests.rs`): unified `spawn` & truly non-blocking `async fn` onto a starvation-safe `WorkerPool` with worker `Interpreter` hydration, bounded/closable `Channel(capacity?)` (`try_send`/`try_receive`/`recv_timeout`/`close`/`is_closed`/`len`/`is_empty`), `Task` inspection/timeouts/cancel (`is_done`, `wait_timeout`, `cancel`, `is_cancelled`), `await_all`/`await_any`/`await_timeout`, `CancellationToken`, and `CancelledError`/`TimeoutError`.
  - Completed Stage 4 Developer Tooling (`ADR-029`, `tests/stage4_tooling_tests.rs`): `nova fmt` canonical formatter (`src/fmt/mod.rs`), `nova run --profile` & `nova bench` micro-benchmark runner (`src/bench/mod.rs`), `nova debug [--dap]` DAP/CLI debugger + VS Code debug adapter (`src/dap/mod.rs`, `editors/vscode/`), and `nova pkg` (`nova.toml`, `nova.lock` SHA-256 checksums, `nova_packages/` import resolution in `src/pkg/mod.rs` & `src/modules/mod.rs`).

## Current task
**All planned tasks and spec roadmap items complete.**

## Known issues
- Standalone GPU hardware driver execution (CUDA/Vulkan/SPIR-V kernels) is outside host toolchain scope; NIR -> MLIR lowering (`--emit-mlir`) provides the compiler-side IR bridge.
- On this Windows host, building Rust binaries requires VS 2022 `vcvars64.bat` environment initialization.

## Next step
Maintain conformance & feature coverage as additional stdlib packages or GPU kernel runtimes are added.
