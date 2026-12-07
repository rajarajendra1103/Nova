# Product Requirements Document (PRD)

## Product
Nova Programming Language & Toolchain (`nova`)

## Problem
Developers often have to choose between Python-like readability/rapid prototyping and compiled-language performance/type safety. Existing languages either force heavy boilerplate (`main()`, braces, verbose annotations) from day one, or lack a safe, unified path from quick scripting to predictable static checks, parallel CPU execution, and native/WASM compilation.

## Target users
- **Language learners & scripters**: Want clean indentation-based syntax, zero boilerplate entry files, and dynamic flexibility.
- **Application & systems developers**: Want gradual strictness (explicit type annotations, null safety `T?`, trapped overflow/division errors, deterministic CPU parallelism `par for`), plus a clean upgrade path to JIT/AOT performance.

## Goal
Deliver a working, tested v1 Rust-based Nova toolchain (`nova` CLI + frontend + runtime) that executes `.nv` programs reliably with consistent semantics across the core language specification.

## Core features (by release phase)

### v1 Core Language & Toolchain
1. **Zero-boilerplate program structure**: `.nv` source files, case-sensitive identifiers, lowercase keywords, indentation-based blocks with `:`, top-level execution without mandatory `main()`.
2. **Hybrid type system & null safety**:
   - Dynamic inferred variables (`age = 20`, reassignable across types).
   - Static explicitly typed variables (`age: ig = 20`) enforced at compile time.
   - Constants via `cont`.
   - Primitives: `ig` (signed 64-bit integer), `f` (IEEE 754 64-bit float), `b` (boolean), `s` (UTF-8 string), `c` (Unicode scalar), `big` (arbitrary-precision integer), `cx` (complex), `null`.
   - Non-null by default on typed declarations; opt-in optionals via `T?` requiring null checks; strict `null` equality (`null == null` only).
3. **Predictable arithmetic & operators**:
   - `/` always returns `f`; `//` floors toward $-\infty$; implicit widening (`ig + f -> f`, `ig + big -> big`).
   - Fixed-width `ig` overflow throws `OverflowError` (no silent wrap or auto-promotion to `big`).
   - Division by zero (including `f` `10.0 / 0.0` and `0.0 / 0.0`) throws `DivisionError` (no `Infinity`/`NaN` from division).
   - Comparison, short-circuit boolean-only logical operators (`and`, `or`, `not`), augmented assignments (`+=`, `-=`, `*=`, `/=`, `//=`, `%=`), membership (`in`), set ops (`|`, `&`, `-`, `^`).
4. **Control flow & loops**:
   - `if` / `else if` (or `elif` — see `DECISIONS.md`) / `else`, `check:` first-match branch block, `match` (if finalized for v1).
   - `for` over collections and `range(...)` (`to`, `step`), conditional `for ... if ...`, `while`, `skip` (continue), `stop` (break).
5. **Collections & strings**:
   - `List` (mutable, ordered, 0-based & negative indexing, exclusive-stop slicing `[start to stop:step]`, `add`, `expand`, `remove`, `delete`, `pop`, `clear`, `copy`, `sort`/`dsort`).
   - `Tuple` (immutable, unpacking, multi-return values).
   - `Set` (unique hashable elements, set algebra).
   - `Map` (key-value pairs, hashable keys, insertion-order iteration).
   - Strings (single/double quotes, UTF-8, `len()` counting Unicode scalar values, `upper`, `lower`, `trim`, `starts_with`, `ends_with`, `contains`, `replace`, `split`, `to_ig`, `to_f`).
6. **Functions & strict lexical scope**:
   - `fn` with optional parameter/return annotations (`fn:ig`, `fn:(s, f)`, `fn:void`), default params (evaluated per call), named arguments, recursion with safe stack/limit reporting.
   - Strict lexical scoping without `global` or `nonlocal` (inner functions can read outer scope, local assignment never mutates outer bindings).
   - Expression-bodied lambdas (`(x) => x * x`) and first-class higher-order functions.
7. **Structured error handling**:
   - `try` / `handle [ErrorType as err]` / `finally` / `throw`.
   - Error hierarchy (`Error`, `RuntimeError` -> `DivisionError`, `IndexError`, `KeyError`, `NameError`, `TypeError`, `ValueError`, `FileError`, `ImportError`).
   - Automatic call-stack propagation, re-throw (`throw` with no args), `finally` retention of original cause.
8. **Built-in I/O & core functions**:
   - `print()`, `input()` (always returns `s`, never guesses types), `len()`, `type()`, conversion functions (`ig()`, `f()`, `s()`, `b()`, `list()`, `tuple()`, `set()`, `map()`), `sum()`, `min()`, `max()`, `abs()`, `round()`, `sorted()`, `dsorted()`.
9. **Parallel loops & deterministic reductions**:
   - `par for` with compiler-enforced parallel-safety analysis (rejecting unsafe shared mutations, aliased mutable refs, side-effecting calls, shared global state) executed on a reusable CPU worker pool.
   - `parallel.sum()`, `parallel.min()`, `parallel.max()`, `parallel.count()` with deterministic binary-tree reduction order.
10. **Modules & comprehensions**:
    - `.nv` file modules (`import`, `from ... import ...`, `as`, explicit `export`, circular import detection, single-instance module caching).
    - `take` comprehensions (`take expr in collection [if cond]`, `set(take ...)`).
11. **CLI & Frontend**:
    - `nova run`, `nova check`, `nova build`, `nova run --jit`, `nova repl`.

### MVP (Smallest useful vertical slice)
- Handwritten Rust lexer + parser + AST + semantic validator + interpreter + `nova run` / `nova check` CLI executing `.nv` programs with variables, `ig`/`f`/`s`/`b`/`null`, arithmetic, `if`/`else`, `while`/`for`, `fn`, `print()`, and basic `DivisionError`/`OverflowError`/`TypeError` diagnostics.

### Out of scope for v1 (explicitly deferred)
- **v1.1+**: Function overloading (needs dynamic-call overload resolution policy), `match` advanced destructuring (if not finalized in v1), nested comprehensions (if parser complexity warrants deferral), `map`/`filter`/`reduce`/`any`/`all` full stdlib expansion, grapheme-aware string length, deep-copy stdlib utility, tail-call optimization (TCO).
- **Future major versions**: OOP and custom error classes, `async` / `await` cooperative executor, `spawn` tasks & `Channel[T]` synchronization primitives, Cranelift JIT / LLVM AOT / WASM backends (phased after core interpreter + NIR), MLIR and GPU backends (CUDA, Vulkan, SPIR-V), optional low-level manual memory control, domain libraries (GUI, mobile, 2D/3D games, embedded).

## Non-functional requirements
- **Correctness & Safety**: Trapped integer overflow (`OverflowError`), trapped float/int division by zero (`DivisionError`), strict null safety on typed declarations, compile-time rejection of unsafe `par for` shared mutations.
- **Diagnostics**: Clear compiler and runtime errors retaining exact file, line, column, and stack trace.
- **Semantic Equivalence**: All execution engines (Interpreter, JIT, AOT, WASM) must produce identical observable results for any valid `.nv` program.
- **Determinism**: `parallel.sum()` must produce bit-for-bit identical floating-point results across runs and core counts.
- **Supported platforms**: Windows, Linux, macOS (x86-64, ARM64) for the Rust toolchain.

## Success criteria
A user can:
1. Run `nova check program.nv` to catch syntax, scope, type, null-safety, and parallel-safety errors with exact line/column diagnostics before execution.
2. Run `nova run program.nv` (and interact in `nova repl`) to execute all 5 reference test programs: **Calculator**, **Student Management**, **Banking**, **Inventory Management**, and **Text Analyzer**.
3. Pass the multi-level test suite (Lexer, Parser, Type Checker, Interpreter, NIR, Runtime, and Backend Conformance once backends are added) with zero silent type/numeric errors.
