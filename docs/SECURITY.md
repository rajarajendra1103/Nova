# Security & Safety (`SECURITY.md`)

> Tailored for a compiler, interpreter, runtime, and CLI toolchain in Rust.

## 1. Compiler & Runtime Memory Safety
- Implement the toolchain in safe Rust wherever possible; isolate and justify any `unsafe` blocks (e.g., FFI bindings to LLVM/Cranelift or low-level runtime primitives) with safety invariants and tests.
- Bound recursion depth cleanly in both the parser (preventing stack overflow on deeply nested adversarial `.nv` syntax) and the runtime evaluator (reporting safe stack/recursion-limit errors instead of crashing the host process).

## 2. Numeric & Arithmetic Safety
- **Integer overflow**: Never allow unchecked wrapping on `ig`; always use checked arithmetic (`checked_add`, `checked_mul`, etc.) and raise `OverflowError`.
- **Division by zero**: Guard integer and floating-point `/` and `//` and `%` divisors before executing CPU division instructions; raise `DivisionError` consistently.

## 3. Concurrency & Parallel Safety (`par for`)
- Enforce static parallel-safety rules in semantic analysis before running `par for`:
  - Reject shared variable rebinding inside `par for`.
  - Reject aliased mutable references, collection mutations, object field mutations, global state writes, and side-effecting calls inside `par for` and `parallel.count` predicates.
- Ensure the Rust worker pool uses thread-safe synchronization internally so user `.nv` code cannot trigger data races or undefined behavior.

## 4. Input, File & Module Loading Validation
- Validate all CLI paths, module import paths, and `.nv` source inputs:
  - Enforce UTF-8 validation on source files and `input()` streams cleanly with diagnostics rather than panicking.
  - Detect and reject circular imports before infinite recursion occurs.
  - Prevent path traversal outside intended module roots if package/project sandboxing rules are configured.
  - Reject unhashable mutable keys/elements in `Set` and `Map` to prevent hash-table corruption.

## 5. Secrets & Toolchain Hygiene
- No secrets, tokens, or private datasets are committed to Git.
- Keep environment configuration minimal (`.gitignore` excludes `target/`, binaries, and local env files).

## 6. Dependencies & Distribution
- Audit Rust crate dependencies (`cargo audit` / license checks) before adding new crates, especially heavy native dependencies like LLVM or Cranelift.
- When the future WASM target (`nova build --target wasm`) is implemented, enforce capability boundaries via WASI/host imports rather than implicit host filesystem/network access.
