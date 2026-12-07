# Interface & Language Design (`DESIGN.md`)

> Nova has no GUI. Per the Universal Documentation Guide (Section 6.4), `DESIGN.md` defines the **CLI interface, REPL UX, `.nv` language surface ergonomics, and diagnostic output design**.

## Source of Design
Derived from [Nova - Google Docs.pdf](../Nova%20-%20Google%20Docs.pdf) (Sections 1–52, 67, and Modules/Lambdas/Comprehensions).

## 1. CLI Interface (`nova`)

### Commands
| Command | Purpose | Exit Codes |
|---|---|---|
| `nova run <file.nv>` | Lex, parse, check, and execute `<file.nv>` | `0` success; non-zero on compile/runtime error or CLI usage error |
| `nova check <file.nv>` | Parse and run full semantic/type/parallel-safety validation without executing | `0` valid; non-zero on syntax/semantic errors |
| `nova build <file.nv>` | Compile `<file.nv>` to native executable (LLVM AOT, Phase 6) | `0` build ok; non-zero on error or unsupported backend |
| `nova run --jit <file.nv>` | Execute `<file.nv>` using Cranelift JIT (Phase 6) | `0` success; non-zero on error |
| `nova build --target wasm <file.nv>` | Compile `<file.nv>` to WebAssembly / WASI (future) | `0` build ok; non-zero on error |
| `nova repl` | Launch interactive Read-Eval-Print Loop | `0` on clean exit |

### CLI Behavior Rules
- Preserve exact command names above; do not introduce breaking flags without updating `DECISIONS.md`.
- Print clear usage help on invalid flags or missing file paths, exiting with a non-zero code and writing errors to `stderr`.
- Report missing `.nv` files or unreadable paths cleanly (never panic with raw Rust `unwrap()` stack traces).

## 2. Diagnostic & Error Formatting

### Compile-Time Diagnostics (Syntax & Semantic Errors)
- **Not catchable** by `try`/`handle`.
- Must include:
  1. Severity + Error category (e.g., `SyntaxError`, `TypeError`, `ParallelSafetyError`)
  2. File path, 1-based line number, and column number (sourced from token/AST spans)
  3. Source snippet with caret (`^`) underline when available
  4. Actionable message (e.g., `"cannot assign 'null' to non-nullable type 'ig'; use 'ig?' if null is intended"`)

### Runtime Error Output
- Unhandled runtime errors propagate up the call chain; if uncaught, print:
  1. Error type (`err.type`) and message (`err.message`)
  2. Source location and call stack trace
  3. Any retained cause / secondary diagnostics (e.g., when `finally` raises while an original error is active)
- Exit the affected program with a non-zero exit code.

## 3. `.nv` Language Surface Design

### Program Structure & Lexical Conventions
- Extension: `.nv`.
- Keywords are lowercase; identifiers are case-sensitive.
- Indentation defines blocks; `:` introduces every indented block.
- Top-level statements execute directly—no mandatory `main()` function.
- Comments start with `#`.

### Types & Bindings
- **Inferred (dynamic)**: `age = 20` (reassignment to another type like `age = "Twenty"` is valid).
- **Explicit (static)**: `age: ig = 20` (reassignment to `"Nova"` is a compile-time error).
- **Constants**: `cont MAX = 100` or `cont age: ig = 20`.
- **Primitives**: `ig` (64-bit int), `f` (64-bit float), `b` (`true`/`false`), `s` (UTF-8 string), `c` (`'A'`), `big`, `cx` (`3 + 4i`), `null`.
- **Null safety**: Explicit types are non-null by default; append `?` (`ig?`, `s?`) for optional types and require null checks before use. `null == null` is `true`; `null` never equals `0`, `""`, or `false`.

### Control Flow & Loops
- `if ...:` / `else if ...:` (or `elif` — pending ADR-012) / `else:`
- `check:` block (first matching condition executes, optional trailing `else:`, no fall-through)
- `for x in items:` / `for i in range(0 to 10 step 2):` / `for x in items if x > 10:`
- `while cond:`
- Loop control: `skip` (continue), `stop` (break) — `cont` stays reserved for constants.
- Parallel loop: `par for item in items [if cond]:`

### Collections & Slicing
- `List`: `[10, 20, 30]`, 0-based & negative indexing, exclusive-stop slicing `nums[1 to 3]`, `nums[to 3]`, `nums[3 to]`, `nums[::-1]`.
- `Tuple`: `(10, 20)`, single-element `(10,)`, unpacking `x, y = point`.
- `Set`: `{10, 20}`, empty `set()`, hashable elements only, operators `|`, `&`, `-`, `^`.
- `Map`: `{"name": "Raja", "age": 21}`, hashable keys, insertion-order iteration.
- `take` comprehensions: `take x * x in range(1 to 6) [if cond]` and `set(take ...)`.

### Functions, Scope & Errors
- `fn:ig add(a:ig, b:ig):`, `fn add(a, b):`, `fn:void log(msg:s):`, `fn:(s, f) pair():`.
- Expression lambdas: `(x) => x * x`.
- Strict lexical scope: outer bindings are readable, never reassigned (no `global`/`nonlocal`).
- Error blocks: `try:` / `handle ErrorType as err:` / `handle:` / `finally:` / `throw`.

## 4. UX Requirements (CLI & REPL)
- **REPL states**: Clear prompt (`nova> ` / `... ` for indented blocks), graceful handling of empty lines, syntax errors without crashing the session, and clean exit (`exit` / EOF).
- **Empty / edge outputs**: Consistent formatting when printing empty collections (`[]`, `()`, `set()`, `{}`) and nested collections via `print()`.
- **No silent ambiguity**: Unknown flags, missing files, unclosed blocks, and invalid numeric conversions (`ig("abc")`) must always fail loudly and clearly.
