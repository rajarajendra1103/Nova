# Development Rules (`RULES.md`)

## General
- Follow the Rust-based toolchain and architecture in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). Do not switch implementation languages or add heavy backend crates without asking.
- Reuse existing AST, diagnostic, value, and runtime helpers before creating new ones.
- Keep modules focused and functions small. Do not modify unrelated files.
- **Never silently assume open choices**: Before implementing any feature tied to a `proposed — needs confirmation` entry in [docs/DECISIONS.md](docs/DECISIONS.md), ask the user or present 2–3 options with trade-offs and a recommendation.

## Before Coding
- Read [docs/BRIEF.md](docs/BRIEF.md), [docs/PRD.md](docs/PRD.md), [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/DESIGN.md](docs/DESIGN.md), [docs/DECISIONS.md](docs/DECISIONS.md), [docs/MEMORY.md](docs/MEMORY.md), and the active task in [TASKS.md](TASKS.md).
- For any language-rule detail, verify against [Nova - Google Docs.pdf](Nova%20-%20Google%20Docs.pdf) rather than guessing Python or Rust conventions.
- For large phases (e.g., NIR, type checker, parallel safety, backends), write an implementation plan and wait for approval.

## Nova Language & Compiler Invariants
- **Hybrid type accuracy**: Enforce explicit annotations (`x: ig`) statically and check dynamic inferred variables (`x = 20`) at runtime. Never claim Nova is purely statically typed while inferred variables can change types freely.
- **Null safety**: Explicitly typed variables are non-null by default; `T?` requires null checks; `null` only equals `null`.
- **Error-safe numerics**: `/` always returns `f`; `//` floors toward negative infinity; `ig` overflow throws `OverflowError` (never wraps or auto-promotes to `big`); division by zero throws `DivisionError` for both `ig` and `f`.
- **No input guessing**: `input()` always returns `s`.
- **Strict lexical scope**: No `global` or `nonlocal`; functions can read outer scopes but never rebind them.
- **Parallel safety & determinism**: `par for` must reject unsafe shared mutations/aliasing/impure calls statically; `parallel.sum` must partition deterministically and merge in fixed binary-tree order.
- **Single semantics**: Interpreter, JIT, AOT, and WASM must share identical observable behavior. Do not build both a tree-walking interpreter and an NIR interpreter unnecessarily.
- **Non-catchable compile errors**: Syntax and compile-time semantic errors must never be catchable by `try`/`handle`.

## Security & Safety
- Prefer safe Rust; document and isolate any `unsafe` code.
- Validate file paths, UTF-8 inputs, collection hashability, and recursion depth bounds cleanly without Rust panics.

## Testing
- Add unit and integration tests for every language feature and error edge case (happy path + compile-time rejection + runtime error).
- Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test` after every task. Fix all failures before moving on.

## Git & Session Handoff
- Make small, focused commits (`feat:`, `fix:`, `docs:`, `test:`, `refactor:`).
- Update [docs/MEMORY.md](docs/MEMORY.md) and tick finished items in [TASKS.md](TASKS.md) at the end of every work session.

## Reporting
After each task, report:
1. Files changed
2. What was implemented
3. Commands/tests run and exact results
4. Remaining issues or assumptions
