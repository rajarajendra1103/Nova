# Project Brief

## Name
Nova (*Next-gen Omni Versatile Architecture*)

## One-line description
A general-purpose, indentation-based programming language (`.nv`) with a hybrid static/dynamic type system and a Rust-based compiler/interpreter toolchain targeting multiple execution backends.

## Project type
Programming language, compiler, interpreter, and CLI toolchain (`nova`).

## Origin
Greenfield implementation from an existing 90-page language & compiler specification ([Nova - Google Docs.pdf](../Nova%20-%20Google%20Docs.pdf)). No Rust source code exists in the workspace yet.

## Users
- **Primary**: Application and systems developers writing `.nv` programs across CLI, web, backend, desktop, mobile, math, AI, and game domains (long-term target domains).
- **Initial / MVP**: The language creator and contributors developing and testing the Nova toolchain and standard library.

## Connectivity
Local-only CLI & toolchain execution for v1. Target `.nv` applications may later use networking or WASM/browser APIs via standard-library or host integrations.

## Data storage
None required for the compiler/CLI toolchain itself (reads `.nv` source files from disk, writes binaries/artifacts or stdout).

## Authentication
None.

## AI / ML involved
- **In the toolchain**: None.
- **As a future target domain**: Nova's long-term roadmap includes AI/ML tensor workloads via MLIR and GPU backends (explicitly deferred beyond v1).

## UI
CLI & REPL interface only (`nova run`, `nova check`, `nova build`, `nova run --jit`, `nova repl`) plus structured compiler/runtime diagnostics. No GUI.

## Tech stack
- **Implementation language**: Rust (chosen in specification).
- **Frontend**: Handwritten Rust lexer (with line/column spans) + recursive-descent & Pratt parser + semantic analyzer / hybrid type checker.
- **Middle-end**: NIR (*Nova Intermediate Representation*, SSA form).
- **Execution backends (phased)**:
  1. Direct Interpreter (v1 MVP — tree-walking or NIR interpreter; see open choice in `DECISIONS.md`)
  2. Cranelift JIT (`nova run --jit`, post-interpreter)
  3. LLVM AOT native compilation (`nova build`, post-NIR)
  4. WebAssembly / WASI (`nova build --target wasm`, future)
  5. MLIR / GPU dialects (CUDA, Vulkan, SPIR-V — future, separate engineering effort)

## Platforms and distribution
- **Development / Host targets**: Windows, Linux, macOS (x86-64, ARM64).
- **Distribution**: Rust binary (`nova` CLI) built with Cargo; later packaged as platform binaries / installers.

## Constraints
- **Scope discipline**: v1 covers language fundamentals through error handling, modules, lambdas, comprehensions, deterministic parallel reductions (`par for` / `parallel.*`), and core built-ins. OOP/custom error classes, function overloading, `async`/`await`, channels/tasks, and GPU/MLIR are explicitly deferred.
- **Semantic consistency**: Interpreter and all compiled backends must share identical observable language semantics.
- **No silent assumptions**: Open language and implementation choices listed below must be confirmed or explicitly delegated (`I decide` / `Ask me` / `AI chooses`) before implementation.

## Open questions (must be resolved before or during Phase 1)
1. **Collection `cont` mutability**: Does `cont` protect only the variable binding (allowing `numbers.add(30)`) or make the collection deeply immutable? *(Spec recommends binding-only protection; needs explicit confirmation.)*
2. **Middle branch keyword**: `else if` or `elif`?
3. **`check` and `match` exact grammar & semantics**: Formalize `check:` grammar and `match` pattern-matching rules (or defer `match` to v1.1).
4. **Interpreter strategy**: Start with an AST tree-walking interpreter or go straight to an NIR interpreter? *(Spec notes: do not build both unnecessarily if one already works.)*
5. **Memory management strategy**: Reference counting, tracing GC, internal Rust-style ownership/borrowing, or hybrid? *(Spec requires automatic memory management without user-written lifetime annotations in v1.)*
6. **Mixed inferred function return types**: Dynamic return type vs. inferred union type when branches return different types?
7. **List `pop()` and slicing edge cases**: Confirm `pop()` defaults to last element when index omitted, and specify out-of-range / zero-step slicing behavior.
8. **Type conversion & `is` / `in` / `map.is(key)` syntax**: Formalize conversion function set (`ig()`, `f()`, `s()`, `b()`, `to_ig()`, `to_f()`), confirm `in` = membership vs. `is` = object identity (and resolve `map.is(key)` naming overlap).
9. **Module initialization & caching**: Confirm one module instance per resolved module identity per execution and package directory layout rules.
10. **Generic / nested collection annotations**: Confirm `list[ig]`, `map[s, ig]` syntax and whether `take` comprehension conditions bind to the iteration variable (`x`) rather than the transformed expression (`x * 2`).
