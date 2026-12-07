# Architecture & Language Decisions (`DECISIONS.md`)

> **Rule**: Finalized decisions (`active`) must not be changed without user approval. Decisions marked `proposed — needs confirmation` reflect recommendations from [Nova - Google Docs.pdf](../Nova%20-%20Google%20Docs.pdf) and **must be confirmed before coding the affected feature**.

---

## Part A: Finalized Architectural & Language Decisions

### ADR-001: Toolchain Implementation Language
- **Decision**: Implement the Nova compiler, interpreter, runtime, and CLI in **Rust**.
- **Options considered**: Rust, C++, Go, Python prototype.
- **Reason**: Memory safety, strong pattern matching/enums for AST/IR, zero-cost abstractions, native performance, and first-class bindings to Cranelift and LLVM.
- **Trade-offs**: Higher initial Rust borrow-checker complexity for runtime object graphs; slower initial compile times for LLVM integration.
- **Status**: `active`

### ADR-002: Front-End Parsing Strategy
- **Decision**: Handwritten Rust lexer (retaining exact line/column spans + `INDENT`/`DEDENT`) paired with a recursive-descent parser for statements/declarations and a Pratt parser for expressions/operator precedence.
- **Options considered**: Parser generator (`lalrpop`/`pest`), handwritten recursive-descent + Pratt.
- **Reason**: Indentation-sensitive Python-like grammar and clear custom compiler diagnostics are much cleaner in a handwritten lexer/parser.
- **Trade-offs**: More manual parser code to maintain as grammar grows.
- **Status**: `active`

### ADR-003: Hybrid Type System & Null Safety
- **Decision**: Unannotated declarations (`x = 20`) are dynamically typed and may change types on reassignment; explicitly annotated declarations (`x: ig = 20`) are statically enforced at compile time and non-null by default. Optional types use `T?` and require null checks before use; `null` only equals `null`.
- **Options considered**: Purely dynamic, purely static, hybrid static/dynamic.
- **Reason**: Supports zero-friction scripting while giving strict static guarantees where annotated.
- **Trade-offs**: Compiler and runtime must maintain both static type rules and runtime type tags; Nova must not be described as purely statically typed.
- **Status**: `active`

### ADR-004: Strict Lexical Scoping (No `global` / `nonlocal`)
- **Decision**: Variable assignments inside functions always create or update local bindings. Functions and closures may read outer/module constants and variables but cannot rebind them.
- **Options considered**: Python-style `global`/`nonlocal`, strict read-only outer scope.
- **Reason**: Keeps functions predictable, AOT-optimizable, and safe for `par for` parallel execution.
- **Trade-offs**: Stateful updates must be passed as parameters and returned explicitly.
- **Status**: `active`

### ADR-005: Predictable Arithmetic & Error-Safe Numerics
- **Decision**:
  - `/` always returns `f` (float); `//` floors toward $-\infty$ (`ig`).
  - Mixed numeric ops widen implicitly (`ig + f -> f`, `ig + big -> big`).
  - Fixed-width `ig` overflow throws runtime `OverflowError` (never wraps silently or auto-promotes to `big`).
  - Division by zero throws runtime `DivisionError` for both `ig` and `f` (no `Infinity`/`NaN` returned from division).
- **Options considered**: Silent wrap-around, auto-promotion to `big`, IEEE 754 Inf/NaN propagation.
- **Reason**: Eliminates silent numeric corruption and hardware-dependent edge bugs.
- **Trade-offs**: Requires explicit checked arithmetic and zero-divisor guards in interpreter and compiled backends.
- **Status**: `active`

### ADR-006: SSA Intermediate Representation (NIR) & Phased Backends
- **Decision**: Lower AST/semantic output to a central SSA-based **NIR** serving multiple backends: Interpreter first, then Cranelift JIT, LLVM AOT, and WASM (with MLIR/GPU deferred as a separate future project).
- **Options considered**: Separate compiler per backend, bytecode VM only, unified SSA IR.
- **Reason**: Avoids duplicating front-end/semantic work and enforces identical observable semantics across execution engines.
- **Trade-offs**: Upfront IR design investment before native/JIT codegen.
- **Status**: `active`

### ADR-007: Parallel Loops (`par for`) & Deterministic Reductions
- **Decision**: `par for` runs on a reusable CPU worker pool with unspecified iteration order; compiler semantic analysis must reject unsafe shared mutations (variable assignment, aliased mutable refs, collection/field mutation, side-effecting calls, global state). Nested `par for` executes sequentially under current policy. Built-in `parallel.sum/min/max/count` use deterministic index partitioning and fixed binary-tree reduction order.
- **Options considered**: Runtime locking everywhere, non-deterministic parallel reductions, implicit GPU offloading.
- **Reason**: Guarantees bit-for-bit deterministic float reductions and prevents data races statically.
- **Trade-offs**: Requires conservative alias/purity analysis in the semantic checker.
- **Status**: `active`

### ADR-008: Structured Error Handling & Input Discipline
- **Decision**: Use `try` / `handle` / `finally` / `throw` with automatic call-stack propagation, bare `throw` re-throws, `finally` retaining original cause, and non-catchable compile/syntax errors. `input()` always returns `s` (never auto-guesses types).
- **Options considered**: Result values only, unchecked exceptions, implicit `input()` parsing.
- **Reason**: Explicit, safe control over failures without ambiguous input coercion.
- **Trade-offs**: Custom error classes are deferred until OOP is added.
- **Status**: `active`

### ADR-009: Control Flow & Slicing Rules
- **Decision**:
  - `check:` evaluates conditions top-down, runs only the first matching branch, and allows a trailing `else:`.
  - Loop control uses `skip` (continue) and `stop` (break); `cont` stays reserved for constants.
  - Conditional `for x in xs if cond:` skips non-matching items rather than terminating the loop.
  - List slicing uses exclusive stop index (`collection[start to stop:step]`).
- **Status**: `active`

---

## Part B: Confirmed V1 Decisions (Resolved from Open Proposals)

> Approved by the user in Phase 1 (`TASK-001`) based on [Nova - Google Docs.pdf](../Nova%20-%20Google%20Docs.pdf).

### ADR-010: Interpreter Engine Choice
- **Decision**: Build an **AST tree-walking interpreter first**, and add **NIR** before Cranelift JIT and LLVM AOT backends.
- **Options considered**: AST tree-walking interpreter first vs. NIR + NIR interpreter directly.
- **Reason**: Enables a faster, simpler Phase 2 MVP while deferring SSA NIR complexity until Phase 5/6 when JIT and AOT require it. Do not build both an AST interpreter and an NIR interpreter unnecessarily.
- **Trade-offs**: Execution logic will lower through NIR when JIT/AOT backends are introduced.
- **Status**: `active`

### ADR-011: Memory Management Strategy (Superseded by ADR-025)
- **Decision**: Originally used automatic reference counting (`Rc`/`Arc`) only; expanded into **Hybrid Automatic + Manual Memory Management** in `ADR-025`.
- **Status**: `superseded by ADR-025`

### ADR-012: `cont` Collection Mutability (PDF Decision #2)
- **Decision**: `cont` provides **binding-only protection**; a `cont` variable cannot be reassigned, while the contents of mutable collections bound to it (e.g., `numbers.add(30)`) remain mutable.
- **Options considered**: Binding-only protection vs. deeply immutable collections on `cont`.
- **Reason**: Matches the spec's binding-immutability model (`cont` protects the binding, not automatically object contents).
- **Trade-offs**: Mutating a `cont` collection inside `par for` must still be rejected by parallel-safety analysis.
- **Status**: `active`

### ADR-013: Middle Branch Keyword
- **Decision**: Use **`else if`** for multi-branch conditionals (`if ...: ... else if ...: ... else:`).
- **Options considered**: `else if` vs. `elif`.
- **Reason**: Prioritizes readability over keyword brevity.
- **Status**: `active`

### ADR-014: `match` Statement & Formal `check` Grammar
- **Decision**: Support `check:` in v1 (first matching condition executes, optional trailing `else:`, no fall-through) and include `match` with single-branch matching, `_` default, no implicit fall-through, and compile-time rejection of detectable duplicate unreachable patterns.
- **Status**: `active`

### ADR-015: `ig` Range, Mixed Return Inference, & Collection Semantics (PDF Decisions #1, #4–#9, #16)
- **Decision**:
  - `#1 ig range`: Signed 64-bit (`i64`); `big` uses arbitrary precision.
  - `#4 Mixed inferred returns`: Dynamic return type unless a union type is declared.
  - `#5 Map iteration`: Insertion order, iterating keys by default.
  - `#6 Set iteration`: Unspecified order; elements must be hashable.
  - `#7 List pop()`: Default omitted index to the last element.
  - `#8 String len()`: Count Unicode scalar values (grapheme-aware functions deferred).
  - `#9 Logical operators`: Boolean-only operands with short-circuit evaluation (`and`, `or`, `not`).
  - `#16 Collection type annotations`: `list[ig]`, `map[s, ig]`, etc.
- **Status**: `active`

### ADR-016: `is` vs. `in`, Swapping, Slicing Bounds, & Map Key Check
- **Decision**:
  - `in` performs collection membership testing; `is` performs object identity comparison.
  - Use `swap(a, b)` rather than a special `<>` operator.
  - For Map key existence, prefer `has(key)` / `contains(key)` or method-qualified `.is(key)` cleanly in parser without colliding with the `is` binary operator.
  - Slicing with step `0` throws `ValueError`; out-of-range slice bounds clamp gracefully like standard Pythonic slices.
- **Status**: `active`

### ADR-017: Modules, Lambdas, & Comprehensions (`v1` Defaults)
- **Decision**:
  - **Modules**: Each `.nv` file is a module; explicit `export`; `import`, `from ... import ...`, `as`; circular import detection; one cached module instance per resolved module identity per program execution.
  - **Lambdas**: Expression-bodied only (`(a, b) => a + b`) with lexical closures (no multi-statement lambdas in v1).
  - **Comprehensions**: `take expr in collection [if cond]` for lists, `set(take ...)` for sets; `if` condition refers to the iteration variable; nested comprehensions deferred if parser complexity warrants.
  - **Previously deferred, now implemented in v1.1+ (`ADR-018`)**: Function overloading, `async`/`await`, `spawn`/`Channel[T]`, OOP/custom error classes, TCO, Cranelift JIT, WASM, and MLIR emitter.
- **Status**: `active`

### ADR-018: v1.1+ Overloading, Concurrency, OOP, TCO, & Multi-Target NIR Backends
- **Decision**:
  - **Function Overloading**: Overload by arity/named params/parameter types only; reject return-type-only distinction and ambiguous dynamic calls statically in `sema`. Exact parameter type match takes precedence over implicit widening.
  - **Async & Concurrency**: `async fn` returns a `TaskHandle`; `await` is disallowed inside synchronous `fn` and permitted inside `async fn` or top level. `spawn` executes thread-safe `SyncValue` closures on OS threads communicating via `Channel[T]`, `Mutex`, `Atomic`, and `Semaphore`.
  - **OOP & Custom Errors**: Support single-inheritance `class Name[(Parent)]:`, `init`, `self` methods, field defaults/assignment, and `try`/`handle` hierarchy matching for classes inheriting built-in error types.
  - **Backends (`nova run --jit`, `--target wasm`, `--emit-mlir`)**: Lower SSA NIR natively via Cranelift `0.135.1` JIT (`cranelift_jit.rs`), standalone WebAssembly WASI binary emitter (`wasm_aot.rs`), and textual MLIR dialect IR (`mlir.rs`).
- **Status**: `active`

### ADR-019: Complete Nova OOP Specification (Stages 1–14, No Dunder Syntax)
- **Decision**:
  - **Class & Inheritance Model**: Support `extends` (and legacy `(Parent)`), `implements`, `interface`, `pass`, `super.init(...)`/`super.method(...)`, `final class` / `final fn`, `abstract class` / `@abstract`, `frozen class`, and nested classes (`Outer.Inner(...)`). Generic classes (`Box[T]`) remain deferred to v1.1+ per spec.
  - **Visibility, Properties, & Decorators**: Enforce `public`, `private`, `protected` on fields (`self.private x = v`) and methods statically in `sema` and dynamically at runtime (`interp` & reflection builtins). Support `@staticmethod`, `@classmethod` (`cls`), `@property`, `@setter`, and bound first-class methods (`obj.m`).
  - **Special Methods Without `__`**: Use clean plain method names (`init`, `str`, `repr`, `eq`, `lt`, `gt`, `len`, `contains`, `iter`, `next`, `hash`) plus `StopIteration` and reflection builtins (`type`, `isinstance`, `issubclass`, `hasattr`, `getattr`, `setattr`, `delattr`, `dir`, `hash`). Custom error subclasses extending built-in errors support extra instance fields preserved on `throw`/`handle`.
- **Status**: `active`

### ADR-020: Generics (`Box[T]`) & Cross-Module Static Checking (`sema`)
- **Decision**:
  - **Generics**: Support type parameters (`class Box[T]:`, `class Pair[K, V]:`, `interface Comparable[T]:`, `fn identity[T](...)`) with explicit instantiation (`Box[ig](42)`) and constructor/call type-argument inference (`Box(42)`), generic inheritance (`extends Box[ig]`), and runtime reified type arguments on `InstanceObj`.
  - **Cross-Module Static Checks**: Equip `SemanticAnalyzer` (`new_in_dir`, `check_source_in_dir`) with recursive `.nv` module resolution, static circular-import detection (`DiagnosticKind::ImportError`), missing-export diagnostics, and full propagation of exported classes, interfaces, generics, visibilities (`private`/`protected`), `final` modifiers, and module namespaces across files.
- **Status**: `active`

### ADR-021: Pure-Rust Stdlib (`math`, `fs`, `json`), Assertions, & `nova test`
- **Decision**:
  - **Built-in Native Modules**: Implement `math` (trigonometry, logs, `gcd`/`lcm`, `round`/`abs`, constants `tau`/`inf`/`nan`), `fs` (file/directory I/O raising `FileError`, resolving relative paths against `base_dir`), and pure-Rust `json` (`parse`/`loads` and `stringify`/`dumps`, including public fields of `InstanceObj`) in `src/modules/` with complete static signatures in `src/sema/`.
  - **Testing Builtins & Runner**: Add `assert`, `assert_eq`, `AssertionError`, and the `nova test [path]` CLI subcommand (`src/cli/`) discovering `*_test.nv`/`test_*.nv` and executing each `test_*()` function in an isolated interpreter instance.
- **Status**: `active`

### ADR-022: Native JIT & C11 AOT Compiled OOP + Exception Dispatch (`nir`, `cranelift_jit`, `aot_c`)
- **Decision**:
  - **SSA NIR Extension (`src/nir/`)**: Add `NirClassMeta` descriptors (`hierarchy`, `methods`, `static_methods`, `class_methods`, `properties` disambiguated as `__prop_get`/`__prop_set`, `is_frozen`, `base_error_kind`), `NirOp::{FieldStore, ClassRef, NewInstance, SuperMethodCall, GetCaughtError, ErrorMatches}`, typed `try`/`handle`/`finally` lowering with `finally_bb` Phi insertion, and CFG-correct loop `skip`/`stop` (`LoopCtx`) Phi merging at `step_bb`/`exit_bb`.
  - **Cranelift JIT (`src/backends/cranelift_jit.rs`)**: Lower all OOP ops, custom special methods (`str`, `repr`, `eq`, `lt`, `gt`, `len`), `@property`/`@setter`, `@staticmethod`/`@classmethod`, `super`, `frozen` enforcement, custom error fields, and `parallel.count`. Use a CFG `TryBegin`/`TryEnd` worklist with checked `nv_jit_has_error()` branches inside JIT frames (avoiding `setjmp`/`longjmp` across Cranelift stack frames) and release `JIT_RT` borrows before nested calls.
  - **Native C11 AOT (`src/backends/aot_c.rs`)**: Emit static `NovaClass`/`NovaMethod`/`NovaProp` descriptor tables and C11 OOP/Error helpers (`NV_CLASS`, `NV_OBJ`, `NV_BOUND_METHOD`, `NV_ERROR`, `nv_new_instance`, `nv_get_field`, `nv_set_field`, `nv_method_call`, `nv_super_call`, `nv_call_val`, `nv_throw_val`, `nv_err_matches`), resetting `nv_try_top` cleanly before function returns.
- **Status**: `active`

### ADR-023: Zero-Dependency Language Server (`nova lsp`), VS Code Extension, & Showcase Examples
- **Decision**:
  - **Language Server Protocol (`src/lsp/mod.rs`, `nova lsp`)**: Reuse the pure-Rust JSON parser/serializer (`src/modules/json.rs`) for `Content-Length` stdio JSON-RPC 2.0 framing without external dependencies. Provide live cross-module diagnostics (`textDocument/publishDiagnostics`), dot-aware & decorator-aware completions (`textDocument/completion`), Markdown hover docs (`textDocument/hover`), go-to-definition (`textDocument/definition`), and hierarchical outlines (`textDocument/documentSymbol`).
  - **Editor Tooling (`editors/vscode/`)**: Package a standalone VS Code extension with TextMate grammar (`syntaxes/nova.tmLanguage.json`), bracket/indentation configuration (`language-configuration.json`), and a zero-dependency Node stdio LSP client (`extension.js`).
  - **Showcase Examples (`examples/`)**: Maintain verified runnable `.nv` demonstrations covering OOP/generics/errors, `par for`/`spawn`/`Channel`/`Mutex`/`Atomic`, `math`/`fs`/`json` stdlib, data pipelines/`big`/`cx`, and `nova test`.
- **Status**: `active`

### ADR-024: Extended Pure-Rust Standard Library (`random`, `time`, `path`, `regex`, `sys`, `net`)
- **Decision**:
  - Implement 6 additional zero-dependency stdlib modules in `src/modules/` backed by Rust `std` and pure-Rust engines: `random` (deterministic SplitMix/XorShift64* PRNG with `seed`, `randint`, `randrange`, `uniform`, `choice`, `shuffle`, `sample`), `time` (`now`, `time_ms`, `time_ns`, `monotonic`, `sleep`, `sleep_ms`, `elapsed_ms`, `format_utc`), `path` (`join`, `basename`, `dirname`, `ext`, `stem`, `normalize`, `abs`, `is_abs`, `split`, `sep`), `regex` (pure-Rust NFA/backtracking engine supporting classes, quantifiers, groups, alternation, anchors, `is_match`, `search`, `find_all`, `groups`, `replace`, `split`), `sys` (`platform`, `arch`, `version`, `pid`, `args`, `cwd`, `env_get`, `env_set`, `env_has`, `exec`), and `net` (`tcp_listen`, `listener_port`, `tcp_accept`, `tcp_connect`, `tcp_send`, `tcp_recv`, `close`, `parse_url`, `http_get`, `http_post`).
  - Provide complete static signatures in `src/sema/mod.rs`, interpreter dispatch in `src/interp/mod.rs`, and LSP completion/hover metadata in `src/lsp/mod.rs`.
- **Status**: `active`

### ADR-025: Hybrid Automatic + Manual Memory Management (`arena:`, `unsafe:`, `Weak`, `drop`, `Buffer`, `mem`)
- **Decision**:
  - **Automatic Mode (Default)**: Standard Nova variables, collections, and OOP instances remain automatic (`Rc`/`Arc`) with deterministic cycle breaking via `Weak` / `mem.weak(obj)` and explicit `drop(obj)` tombstones (`MemoryError` on use-after-drop / double-drop).
  - **Scoped Deterministic Arenas (`arena:` / `arena a:`)**: Bulk-allocate buffers (`mem.buffer`, `a.buffer`, `a.alloc`) and automatically release all arena-owned allocations upon exiting the block (normal, `return`, or `throw`), wired through Interpreter, SSA NIR (`ArenaEnter`/`ArenaExit`), Cranelift JIT, and C11 AOT (`nv_arena_enter`/`nv_arena_exit`).
  - **Raw Manual Memory (`unsafe:` + `mem`)**: Gate `mem.alloc`, `mem.realloc`, `mem.free`, `mem.read_*`, `mem.write_*`, `mem.copy`, and `mem.addr` behind static `unsafe:` block verification in `sema` (rejecting raw calls outside `unsafe:`). Enforce bounds, use-after-free, and double-free checks (`MemoryError`) across Interpreter, JIT, and C11 AOT.
- **Status**: `active`

### ADR-026: Stage 1 Pure-Rust Standard Library Expansion (`hash`, `encoding`, `datetime`, `csv`, `xml`, `compression`, `process`, `env`, `testing`)
- **Decision**:
  - Add 9 zero-dependency stdlib modules implemented purely in Rust `std` without adding external crates:
    - `hash`: FIPS 180-4 `sha256`, RFC 2104 `hmac_sha256`, IEEE `crc32`, and `fnv1a`.
    - `encoding`: RFC 4648 `base64_encode`/`base64_decode`, `hex_encode`/`hex_decode`, and RFC 3986 `url_encode`/`url_decode`.
    - `datetime`: UTC Gregorian calendar operations cleanly separated from Unix/monotonic `time` (`now_utc`, `from_timestamp`, `make_date`, `make_datetime`, `parse_iso`, `format_iso`, `add_days`, `add_seconds`, `diff_seconds`, `is_leap_year`, `days_in_month`).
    - `csv` & `xml`: RFC-4180 CSV parser/serializer (`parse`, `parse_maps`, `stringify`, `stringify_maps`) and pure-Rust XML DOM parser/serializer (`parse`, `stringify`, `escape`, `unescape`).
    - `compression`: IEEE `crc32`, pure-Rust LZ77 + RFC 1951 DEFLATE/inflate (`deflate_b64`, `inflate_b64`), RFC 1952 gzip (`gzip_compress`, `gzip_decompress`), and PKZIP `.zip` reader/writer (`zip_write`, `zip_read`).
    - `process` & `env`: Subprocess execution (`run`, `shell`, `pid`) and process environment + `.env` loader (`get`, `set`, `has`, `remove`, `all`, `get_ig`, `get_b`, `load_dotenv`).
    - `testing`: Structured test assertion helpers (`assert_ne`, `assert_true`, `assert_false`, `assert_approx`, `assert_throws`, `fail`).
  - Wire static signatures into `src/sema/mod.rs`, runtime dispatch into `src/interp/mod.rs`, completions/hover into `src/lsp/mod.rs`, and syntax highlighting into `editors/vscode/syntaxes/nova.tmLanguage.json`.
- **Status**: `active`

### ADR-027: Stage 2 Language Ergonomics (`enum`, Pattern Matching, Destructuring, Operator Overloading, Decorators, `yield`)
- **Decision**:
  - **Enumerations (`enum`)**: Support both unit/explicit-value enums (`Color.Red`, `HttpCode.Ok = 200`, `.values()`, `.names()`, `.from_name()`, `.from_value()`) and algebraic payload variants (`Shape.Circle(radius: f)`) with enum methods (`self`), hashability, `isinstance`, and cross-module `export enum`.
  - **Extended Pattern Matching (`match`)**: Support half-open ranges (`-5 to 0`), alternation (`|`), structural tuple/list patterns with `*rest`, enum variant destructuring (`Shape.Circle(r)`), typed patterns (`txt: s`), bindings (`other`), and boolean `if` guards with non-leaking scope on guard failure.
  - **Full Destructuring**: Extend assignment (including `cont`) and `for` loop targets to nested tuple/list patterns and `*rest` slicing (preserving `TupleUnpack` and `ParallelFor` static safety checks).
  - **Operator Overloading**: Support idiomatic non-dunder special methods (`add`/`radd`, `sub`/`rsub`, `mul`/`rmul`, `div`/`rdiv`, `floordiv`, `mod`, `pow`, `neg`, `bitor`/`bitand`/`bitxor`, `ne`/`le`/`ge`, `getitem`/`setitem`, `call`, `bool`) across `sema` and `interp`.
  - **User-Defined Decorators**: Generalize `@expr` parsing (`@dec`, `@factory(args)`, `@mod.dec`) for top-level/nested `fn`, `class`, and class methods with bottom-up application order.
  - **Generators (`yield`)**: Compile functions containing `yield` into resumable frame-stack `GeneratorState` instances supporting lazy infinite streaming (`for x in gen():`, `next()`, `gen.next()`, `gen.to_list()`), nested generator pipelines, comprehensions/`list()`/`sum()`, and `try`/`finally` cleanup on exhaustion or early return.
- **Status**: `active`

### ADR-028: Stage 3 Production Concurrency & Async Runtime (`WorkerPool`, Channels, Timeouts, `CancellationToken`)
- **Decision**:
  - **Shared `WorkerPool` + Overflow Fallback (`src/runtime/parallel.rs`)**: Route `par for`, `parallel.*`, `spawn`, and `async fn` onto the global thread-safe `WorkerPool`. Track `idle_workers` so when all pooled workers are occupied (e.g., nested `spawn`/`async` calling `await`), overflow worker threads prevent pool starvation deadlocks.
  - **Non-Blocking `async fn` & Pooled `spawn` (`src/interp/mod.rs`)**: Hydrate worker `Interpreter` instances with `shared_decls` (`Import`, `EnumDecl`, `ClassDecl`, `InterfaceDecl`, `FnDecl`) plus `SyncValue` environment snapshots (including `Void`, `Channel`, `CancellationToken`, `Mutex`, `Atomic`, `Semaphore`, and captured closures), gracefully falling back to local execution only when non-sendable thread-local objects (such as mutable class `Instance`s) are passed directly.
  - **Bounded/Closable `Channel`s (`src/runtime/mod.rs`)**: Support `Channel()` (unbounded) and `Channel(capacity)` (bounded backpressure), plus `try_send`, `try_receive`/`try_recv`, `recv_timeout`/`receive_timeout`, `close`, `is_closed`, `len`, and `is_empty`.
  - **Task Coordination, Timeouts, & Cooperative Cancellation**: Add `Task` methods (`wait`, `wait_timeout`, `is_done`, `cancel`, `is_cancelled`), coordination builtins (`await_all`, `await_any`, `await_timeout`), `CancellationToken()` (`cancel`, `is_cancelled`, `reason`, `throw_if_cancelled`, `sleep_ms`), and typed errors `CancelledError` / `TimeoutError` (matching `RuntimeError`/`Error` handlers).
- **Status**: `active`

### ADR-029: Stage 4 Developer Tooling (`nova fmt`, `nova bench`/`--profile`, `nova debug` DAP, `nova pkg`)
- **Decision**:
  - **Code Formatter (`src/fmt/mod.rs`, `nova fmt`)**: Comment-preserving lexical formatter normalizing indentation to 4 spaces, canonicalizing operator/delimiter spacing and blank lines, validating syntax via `Lexer`/`Parser` round-trip, and supporting `--check` and `--stdout`.
  - **Profiler & Benchmark Runner (`src/bench/mod.rs`, `nova run --profile`, `nova bench`)**: Lightweight zero-overhead-when-disabled `ProfileCollector` hook on `Interpreter` tracking per-function call counts, inclusive/self durations, and statement counts; `nova bench [path]` discovers `bench_*.nv` / `*_bench.nv` micro-benchmarks (`bench_*()` functions) and outputs min/median/p95/max latency & ops/sec (text or `--json`).
  - **DAP & CLI Debugger (`src/dap/mod.rs`, `nova debug [--dap]`, `editors/vscode/`)**: Thread-safe `DebugSession` coordinator supporting breakpoints, `stopOnEntry`, `continue`/`next`/`stepIn`/`stepOut`/`pause`, stack traces, variable inspection (`Locals`/`Globals`), and live expression evaluation (`evaluate` / `p <expr>`), wired into both VS Code Debug Adapter Protocol (`nova debug --dap` + `"debuggers"` in `editors/vscode/package.json`) and interactive terminal debugging (`nova debug <file.nv>`).
  - **Pure-Rust Package Manager (`src/pkg/mod.rs`, `nova pkg`)**: Manage `nova.toml` manifests (`[package]`, `[dependencies]` with SemVer constraints and path/registry resolution), generate `nova.lock` lockfiles with SHA-256 checksums via `crate::modules::hash::sha256_bytes`, materialize dependencies into `nova_packages/`, and resolve `import <pkg>` transparently in `ModuleRegistry::resolve_file` across compiler, interpreter, and LSP.
- **Status**: `active`

### ADR-030: NIR Parity Phase 1 & SSA Optimizer (`enum`, Extended `match`, Destructuring, Operators -> AOT/JIT)
- **Decision**:
  - **SSA NIR Optimizer (`src/nir/opt.rs`, `optimize_module`)**: Run fixed-point optimization passes inside `compile_to_nir` prior to backend codegen: trap-safe constant folding, constant-branch simplification, Reverse Post-Order (RPO) unreachable-block pruning (preserving `TryBegin` catch edges), trivial `Phi` copy propagation, and dead pure-instruction elimination, followed by `verify_module`.
  - **Full `enum`, Extended `match`, & Destructuring Lowering (`src/nir/mod.rs`)**: Lower unit/valued/payload `enum` declarations (`methods`, `str`/`repr`/`eq`, `names`/`values`/`from_name`/`from_value`), `DestructAssign`, `For` destructuring (`var_pattern`), and all `match` patterns (`Range`, `Or`, `Tuple`/`List`/`*rest`, `Enum`, `TypePattern`, `Binding`, `if` guards) directly onto NIR so both C11 AOT and Cranelift JIT execute them identically to the interpreter.
  - **Compiled Operator Overloading (`src/backends/aot_c.rs`, `src/backends/cranelift_jit.rs`, `src/backends/wasm_aot.rs`, `src/backends/mlir.rs`)**: Dispatch non-dunder special methods (`add`/`radd`, `sub`/`rsub`, `mul`/`rmul`, `div`/`rdiv`, `floordiv`, `mod`, `pow`, `neg`, `le`, `ge`, `bitor`/`bitand`/`bitxor`, `getitem`/`setitem`, `call`, `bool`), `in`, and `NirOp::Slice` consistently across C11 AOT and Cranelift JIT.
- **Status**: `active`
