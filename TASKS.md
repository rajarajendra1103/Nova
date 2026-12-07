# Tasks (`TASKS.md`)

> Build one vertical slice at a time: **Understand > Plan > Implement > Test > Review > Commit > Update MEMORY.md**.

## Phase 1: Setup & Open Decisions
- [x] `TASK-001` Confirm open design choices in `docs/DECISIONS.md` (`ADR-010` through `ADR-017`, especially interpreter vs. NIR-first, memory strategy, `else if`/`elif`, `cont` collection mutability, `match` v1 scope).
- [x] `TASK-002` Initialize Cargo workspace (`Cargo.toml`, module skeleton under `src/`, `.gitignore` verification, `cargo test` & `cargo clippy` baseline).
- [x] `TASK-003` Build diagnostic & source-span infrastructure (`src/diagnostics/`) with line/column formatting and non-panicking CLI error reporting (`nova run`, `nova check`, `nova build`, `nova repl` stubs).

## Phase 2: Core Pipeline Vertical Slice (MVP)
- [x] `TASK-004` Implement handwritten Lexer (`src/lexer/`) for identifiers, keywords, `ig`/`f`/`s`/`c`/`b`/`null` literals, operators, punctuation, `NEWLINE`, and `INDENT`/`DEDENT` tracking with source spans + unit tests.
- [x] `TASK-005` Implement AST & Pratt/Recursive-Descent Parser (`src/ast/`, `src/parser/`) for variables, constants (`cont`), expressions, `if`/`else`, `print()`, and single-line blocks + parser tests.
- [x] `TASK-006` Implement initial Semantic Analyzer & Hybrid Type Checker (`src/sema/`) for inferred vs. explicit types, `cont` immutability, null safety (`T?`), and strict lexical scope + negative tests.
- [x] `TASK-007` Implement core Runtime Values, Error-Safe Arithmetic (`/` -> `f`, `//`, `OverflowError`, `DivisionError` on `ig` & `f`, `big` promotion), and Chosen Execution Engine (`TASK-001` decision) + `nova check` / `nova run` end-to-end vertical slice.

## Phase 3: Control Flow, Collections, Strings & Functions
- [x] `TASK-008` Implement `else if`/`elif`, `check:` statement, `match` (if confirmed for v1), boolean-only short-circuit `and`/`or`/`not`, and strict `null` equality (`==`, `!=`).
- [x] `TASK-009` Implement `for` (collections + `range(start to stop step n)`), conditional `for ... if ...`, `while`, `skip`, `stop`, and nested loops.
- [x] `TASK-010` Implement Collections (`List`, `Tuple`, `Set`, `Map`) with hashability checks, insertion-order Map iteration, `len()`, sorting (`sort`/`dsort`/`sorted`/`dsorted`), and exclusive-stop slicing `[start to stop:step]`.
- [x] `TASK-011` Implement String system (single/double quotes, Unicode scalar `len()`, string methods `upper`, `lower`, `trim`, `starts_with`, `ends_with`, `contains`, `replace`, `split`, `to_ig`, `to_f`) and built-ins (`input()`, conversions, `type()`, `sum`, `min`, `max`, `abs`, `round`).
- [x] `TASK-012` Implement Functions (`fn`, explicit/inferred/tuple/`void` returns, default parameters evaluated per call, named arguments, recursion with stack-limit protection, read-only outer lexical scope).

## Phase 4: Error Handling, Modules, Lambdas & Comprehensions
- [x] `TASK-013` Implement Error Handling (`try` / `handle [Type as err]` / `finally` / `throw`, bare `throw` re-throw, error hierarchy, stack traces, retained cause on `finally` error, non-catchable compile errors).
- [x] `TASK-014` Implement Modules & Imports (`import`, `from ... import ...`, `as`, explicit `export`, circular import detection, single-instance module caching).
- [x] `TASK-015` Implement Expression Lambdas (`(x) => expr`), first-class functions/closures, and `take` list/set comprehensions.
- [x] `TASK-016` Implement `nova repl` interactive mode (multi-line indented input, persistent session scope, resilient error recovery).

## Phase 5: Parallelism & NIR
- [x] `TASK-017` Implement Static Parallel-Safety Analyzer (`par for` aliasing, collection/field mutation, global/captured state, impure function checks).
- [x] `TASK-018` Implement Reusable Worker Pool Scheduler, `par for` execution, and deterministic `parallel.sum`, `parallel.min`, `parallel.max`, `parallel.count`.
- [x] `TASK-019` Implement / Finalize SSA NIR (`src/nir/`) lowering & verifier covering all v1 constructs (if AST tree-walking was chosen in Phase 2).

## Phase 6: Reference Programs, Backends & Release
- [x] `TASK-020` Write and verify the 5 `.nv` reference programs (`tests/programs/`: Calculator, Student Management, Banking, Inventory Management, Text Analyzer) and fix any exposed spec gaps.
- [x] `TASK-021` Implement Cranelift JIT backend (`nova run --jit`) lowering from NIR + conformance tests against Interpreter.
- [x] `TASK-022` Implement zero-dependency native AOT backend (`nova build`, NIR -> C11 -> `cl.exe`/`cc`, plus `--emit-c`) + cross-engine conformance suite.
- [x] `TASK-023` Run full pre-release checklist (format, clippy, conformance, release build, docs sync).

## Completed Roadmap (v1.1+ / PDF Full Spec)
- [x] Extended primitive & stdlib types: arbitrary-precision `big` (`overflow literal` + `big()` + `ig + big -> big`), complex `cx` (`a + bi` + `cx(re, im)` + `.real`/`.imag`), single-char `c`, `swap(a, b)`, `deepcopy(x)`, `grapheme_len(s)`, nested `take` comprehensions, and Tail-Call Optimization (TCO).
- [x] Function overloading with static exact-match resolution, rejection of return-type-only overloads, and compile-time ambiguity errors.
- [x] `async`/`await`, `spawn` tasks, `Channel[T]` (`send`/`receive`), and synchronization stdlib (`Mutex`, `Atomic`, `Semaphore`).
- [x] OOP classes (`class Name:`, fields, `init`, `self` methods, single inheritance) & custom error classes (`try`/`handle` hierarchy matching).
- [x] WASM/WASI binary backend (`nova build --target wasm`) emitting standalone `.wasm` bytes directly from SSA NIR.
- [x] MLIR textual dialect emitter (`nova build --emit-mlir`) lowering SSA NIR to `func.func`/`arith`/`cf` dialects.
- [x] Complete Nova OOP Specification (Stages 1–14, `ADR-019`): `extends`/`implements`/`interface`/`pass`/`super`, decorators, `public`/`private`/`protected`, `abstract`/`final`/`frozen`, nested classes, non-dunder special methods, reflection, `.copy()`/`deepcopy()`, cross-module classes, and custom errors.
- [x] Generics (`Box[T]`, `Pair[K, V]`, generic functions/interfaces/inheritance, type inference) + Cross-Module Static Checks (`check_source_in_dir`, `ADR-020`).
- [x] Pure-Rust Stdlib (`math`, `fs`, `json`), `assert`/`assert_eq`/`AssertionError`, & `nova test` CLI runner (`ADR-021`).
- [x] JIT (`cranelift_jit`) & Native C11 AOT (`aot_c`) Compiled OOP + Exception Dispatch (`ADR-022`) with 3-engine conformance verification (`tests/conformance_tests.rs`).
- [x] Zero-dependency Language Server (`nova lsp` in `src/lsp/`), VS Code Extension (`editors/vscode/`), & Runnable Showcase Examples (`examples/`, `ADR-023`).
- [x] Extended Pure-Rust Stdlib (`random`, `time`, `path`, `regex`, `sys`, `net`) with static signatures, LSP completions, and integration tests (`ADR-024`).
- [x] Hybrid Automatic + Manual Memory Management (`arena:`, `unsafe:`, `Weak`, `drop`, `Buffer`, `mem`, `MemoryError`) across Interpreter, JIT, and C11 AOT (`ADR-025`).
- [x] Stage 1 Pure-Rust Stdlib Expansion (`hash`, `encoding`, `datetime`, `csv`, `xml`, `compression`, `process`, `env`, `testing`) with zero external crates (`ADR-026`).
- [x] Stage 2 Language Ergonomics (`enum`, extended `match` patterns & guards, nested/`*rest` destructuring, non-dunder operator overloading, custom `@decorator`s, lazy `yield` generators) (`ADR-027`).
- [x] Stage 3 Production Concurrency & Async Runtime (`WorkerPool` unified `spawn` & non-blocking `async fn`, bounded/closable `Channel`, `await_all`/`await_any`/`await_timeout`, `Task` inspection/timeouts/cancel, `CancellationToken`, `CancelledError`/`TimeoutError`) (`ADR-028`).
- [x] Stage 4 Developer Tooling (`nova fmt`, `nova run --profile` & `nova bench`, `nova debug` DAP/CLI + VS Code F5 launch, `nova pkg` with `nova.toml`/`nova.lock`/`nova_packages/`) (`ADR-029`).
- [x] Option B Phase 1 — NIR Parity & SSA Optimizer (`enum`, extended `match` patterns/guards, `*rest`/nested destructuring, compiled operator overloading, `NirOp::Slice`, `optimize_module` RPO/folding/DCE across AOT & Cranelift JIT) (`ADR-030`).
