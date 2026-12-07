# Architecture

## Style
Modular compiler-pipeline architecture in Rust with a shared front-end, central SSA intermediate representation (**NIR**), unified runtime/standard library, and pluggable execution backends.

## Toolchain Pipeline

```
Nova Source Code (.nv)
        │
        ▼
      Lexer          (source text -> tokens with line/column spans, INDENT/DEDENT)
        │
        ▼
      Parser         (recursive-descent statements + Pratt expressions -> AST)
        │
        ▼
  Semantic Analysis  (scope resolution, hybrid type checking, parallel-safety, validation)
        │
        ▼
       NIR           (Nova Intermediate Representation — central SSA form)
        │
        ├──▶ Interpreter     (direct execution — v1 primary engine)
        ├──▶ Cranelift JIT   (runtime compilation via `nova run --jit` — Phase 6)
        ├──▶ LLVM AOT        (native machine code via `nova build` — Phase 6)
        ├──▶ WASM Backend    (browser / WASI targets via `nova build --target wasm` — future)
        └──▶ MLIR / GPU      (tensor / CUDA / Vulkan / SPIR-V — future separate project)

Shared Across Engines: Runtime & Standard Library
(Memory, Value System, Collections, Functions/Closures, Errors, I/O, Scheduler, Strings, Stdlib)
```

> **Note**: Only one interpreter (either AST tree-walking or NIR-based) should be built initially; do not build both unnecessarily. All backends must share identical observable language semantics.

## Components

| Layer | Choice | Responsibility | See `DECISIONS.md` |
|---|---|---|---|
| CLI & Driver | Rust (`nova` binary) | Command dispatch (`run`, `check`, `build`, `repl`), module loading, diagnostic rendering | ADR-001, ADR-011 |
| Lexer | Handwritten Rust lexer | Tokenize `.nv` source, track `INDENT`/`DEDENT`/`NEWLINE`, attach exact line/col spans | ADR-002 |
| Parser & AST | Recursive-descent + Pratt parser | Build semantic AST (`Program`, `TypedDeclaration`, `CheckStatement`, `ParallelForStatement`, etc.) | ADR-002 |
| Semantic Analyzer & Type Checker | Hybrid static/dynamic checker | Enforce explicit type annotations & null safety (`T?`), allow dynamic inferred bindings, validate scopes & error handlers | ADR-003, ADR-004 |
| Parallel Safety Analyzer | Static alias/mutation analyzer | Reject unsafe shared variable/collection/field mutations & side-effecting calls inside `par for` | ADR-007 |
| Middle-End (NIR) | SSA-based IR | Unified lowering target representing constants, ops, branches, loops, calls, collections, checks, errors, parallel loops | ADR-005 |
| Runtime: Value & Memory | Tagged runtime values + automatic memory manager | Represent dynamic & strict values (`ig`, `f`, `b`, `s`, `c`, `big`, `cx`, `null`, collections, closures); manage object lifetimes | ADR-006 |
| Runtime: Collections & Strings | Hashable/ordered containers + UTF-8 strings | Lists, immutable Tuples, hashable Sets, insertion-ordered Maps, Unicode scalar `len()` | ADR-008 |
| Runtime: Error System | Structured call-frame propagation | `Error` hierarchy, `try`/`handle`/`finally`/`throw`, source-located stack traces, secondary error retention | ADR-009 |
| Runtime: Scheduler & Parallel Reductions | Reusable CPU worker pool | Execute `par for` safely and run deterministic binary-tree `parallel.sum/min/max/count` | ADR-007 |
| Module Loader | File-based module cache | Resolve `.nv` files & package directories, enforce `export`, detect circular imports, cache single instance per run | ADR-010 |
| Backends (Phased) | Interpreter -> Cranelift -> LLVM -> WASM | Execute AST/NIR directly first; add JIT, AOT, and WASM without changing front-end semantics | ADR-005 |

## Data Flow

1. **Check mode (`nova check file.nv`)**:
   `File I/O -> Lexer -> Parser -> AST -> Module Resolution -> Semantic Analysis & Hybrid Type Checker -> Diagnostics (exit 0 or non-zero)`
2. **Interpret mode (`nova run file.nv`)**:
   `Check pipeline -> NIR Lowering (if NIR-interpreted) -> Runtime + Interpreter -> Stdout/Stderr`
3. **JIT / AOT / WASM mode (`nova run --jit` / `nova build`)**:
   `Check pipeline -> NIR Lowering -> Backend Codegen (Cranelift / LLVM / WASM) + Runtime Link -> Execution / Binary`

## Semantic Analysis Responsibilities
The semantic pass must validate all 13 areas before execution or code generation:
1. Variable declaration validation (`cont`, inferred, explicit).
2. Undefined-variable detection.
3. Constant (`cont`) reassignment detection.
4. Strict lexical scope resolution (no `global`/`nonlocal`; outer scopes are read-only).
5. Function declaration validation (`fn`, `void`, non-void return on all reachable paths).
6. Parameter validation (required before defaults, default types match annotations).
7. Argument binding validation (positional before named, no duplicates, no unknown names).
8. Return-type validation (explicit, `T?`, tuple returns, mixed inferred rule).
9. Collection type validation (hashability of Set elements and Map keys, typed annotations if enabled).
10. Invalid operation detection (strict `null` checks, incomparable types).
11. Parallel-safety analysis (`par for` aliasing, collection/field mutation, captured/global state, impure `parallel.count` predicates).
12. Error-handler validation (generic `handle:` must be last, max one `finally:` and must be last).
13. Unreachable-code and duplicate-pattern diagnostics where detectable.

## Recommended Folder Structure

```
Nova/
├── docs/
│   ├── BRIEF.md
│   ├── PRD.md
│   ├── ARCHITECTURE.md
│   ├── DESIGN.md
│   ├── DECISIONS.md
│   ├── MEMORY.md
│   ├── TEST_PLAN.md
│   ├── SECURITY.md
│   └── PROMPTS.md
├── RULES.md
├── TASKS.md
├── README.md
├── .gitignore
├── Cargo.toml
├── src/
│   ├── main.rs               # CLI entry point
│   ├── lib.rs                # Toolchain library exports
│   ├── cli/                  # Argument parsing, `run`, `check`, `build`, `repl`
│   ├── diagnostics/          # Source spans, error formatting, stack trace rendering
│   ├── lexer/                # Tokenizer + INDENT/DEDENT state machine
│   ├── ast/                  # AST node definitions
│   ├── parser/               # Recursive-descent + Pratt expression parser
│   ├── sema/                 # Scope, hybrid type checker, null safety, parallel safety
│   ├── modules/              # Module resolver, cycle detector, instance cache
│   ├── nir/                  # SSA intermediate representation & lowering
│   ├── runtime/              # Value representation, memory, error propagation, worker pool
│   ├── stdlib/               # Built-ins (`print`, `input`, conversions, collections, `parallel.*`, strings)
│   ├── interp/               # Interpreter execution engine
│   └── backends/             # Future: `cranelift/`, `llvm/`, `wasm/`
├── tests/
│   ├── lexer_tests.rs
│   ├── parser_tests.rs
│   ├── sema_tests.rs
│   ├── interp_tests.rs
│   ├── nir_tests.rs
│   ├── conformance_tests.rs
│   └── programs/             # `.nv` integration fixtures (Calculator, Banking, etc.)
└── Nova - Google Docs.pdf    # Original language & architecture specification
```

## Architectural Rules
- **Single source of truth for semantics**: Do not duplicate language rules across the interpreter and compiler backends; lower through NIR once NIR is introduced.
- **No silent type coercion or guessing**: `input()` always returns `s`; `ig` overflow throws `OverflowError`; `/` never truncates to `ig`; division by zero throws `DivisionError` even for `f`.
- **Hybrid type integrity**: Statically declared types (`x: ig`) are enforced at compile time; untyped bindings (`x = 20`) carry runtime type tags and may change types dynamically. Never claim Nova is purely statically typed.
- **Lexer/Parser separation**: The AST represents program meaning, not machine instructions; every AST node carries source span metadata for diagnostics.
- **Standard library over keyword bloat**: Prefer standard-library modules/functions (`parallel.*`, `map`, `filter`, `reduce`, `swap`, sync primitives) over adding specialized keywords.
- **Compile-time vs. runtime errors**: Syntax and compile-time type/semantic errors are never catchable by `try`/`handle`.
- **Trusted runtime boundaries**: Memory management, bounds checks, hashability checks, and overflow traps live in the runtime/compiler, not user conventions.
