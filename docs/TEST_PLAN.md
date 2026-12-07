# Test Plan (`TEST_PLAN.md`)

> Derived from [Nova - Google Docs.pdf](../Nova%20-%20Google%20Docs.pdf) (Section 68) and the Universal Documentation Guide (Section 10).

## Quality Gate Per Task
Every completed task must pass:
1. `cargo fmt --check`
2. `cargo clippy --all-targets -- -D warnings`
3. `cargo test` (unit + integration tests)

---

## 1. Multi-Level Testing Architecture

| Test Level | Scope & What to Verify |
|---|---|
| **Lexer** | Keywords, identifiers (case-sensitivity), `ig`/`f`/`big`/`cx`/`s`/`c`/`b`/`null` literals, single/double quotes, operators (`//`, `**`, `=>`, `+=`, etc.), `INDENT`/`DEDENT`/`NEWLINE` edge cases, exact line/column spans. |
| **Parser** | Operator precedence (Pratt), indentation blocks, `if`/`check`/`match`, `for`/`while`/`par for`, `fn` declarations/defaults/named args, `try`/`handle`/`finally`/`throw`, collections, slicing `[start to stop:step]`, lambdas, `take` comprehensions, syntax error recovery/messages. |
| **Semantic & Type Checker** | Explicit type enforcement vs. dynamic inferred reassignment; `cont` reassignment rejection; non-null by default & `T?` null-check enforcement; strict `null` equality; strict lexical scope (no outer mutation); non-void return path completeness; `par for` unsafe shared mutation/aliasing rejection; hashability of Set/Map keys; unreachable/duplicate handler rules. |
| **Interpreter** | Arithmetic (`/` returns `f`, `//` floors toward $-\infty$, widening `ig + f -> f`, `ig + big -> big`), runtime `OverflowError` and `DivisionError` (including `f` `/ 0.0`), short-circuit `and`/`or`/`not`, collection mutation & slicing, recursion & stack-limit errors, `try`/`handle`/`finally`/`throw` propagation & secondary errors, module caching & circular import rejection, `par for` & deterministic `parallel.*` reductions. |
| **NIR** | AST-to-SSA lowering correctness, SSA invariants/verification, representation of branches/loops/closures/errors/parallel ops. |
| **Backend (Phase 6)** | Cranelift JIT, LLVM AOT, and WASM codegen accuracy against reference semantics. |
| **Runtime** | Memory allocation/release (no leaks/double-frees), value tagging, collection edge cases, error objects (`err.message`, `err.type`), worker pool thread reuse. |
| **Conformance** | **Identical observable output** (stdout, stderr, exit codes, bit-for-bit `parallel.sum` float results) across Interpreter, JIT, AOT, and WASM on the same `.nv` corpus. |
| **Stress** | Large programs, deep recursion limits, large collections, high-iteration `par for` pools, repeated `parallel.sum()` determinism across differing core counts. |

---

## 2. Reference `.nv` Integration Test Programs
Per Section 68 of the Nova specification, implement and execute these 5 real-world `.nv` programs to surface missing language features and verify end-to-end behavior:

1. **Calculator** (`tests/programs/calculator.nv`) — arithmetic (`+`, `-`, `*`, `/`, `//`, `%`, `**`), `input()` + explicit `ig()`/`f()` conversions, `DivisionError`/`OverflowError`/`ValueError` handling via `try`/`handle`.
2. **Student Management** (`tests/programs/student_management.nv`) — lists/maps, nested collections, sorting (`sort`/`dsort`/`sorted`/`dsorted`), functions with default/named args, optional types (`T?`), string operations.
3. **Banking** (`tests/programs/banking.nv`) — state passing without `global` (strict lexical scope), `cont` constants, validation with `throw ValueError(...)`, `finally` cleanup, tuple multi-returns.
4. **Inventory Management** (`tests/programs/inventory.nv`) — maps/sets, membership (`in`), comprehensions (`take`), lambdas/higher-order helpers, `par for` / `parallel.sum` totals.
5. **Text Analyzer** (`tests/programs/text_analyzer.nv`) — UTF-8 string methods (`upper`, `lower`, `trim`, `split`, `contains`, `replace`, `len()`), frequency maps, sorting, file/module structure.

---

## 3. CLI & Edge-Case Matrix
- **CLI**: `nova run`, `nova check`, `nova build`, `nova repl` with valid files, missing files, invalid `.nv` syntax, uncaught runtime errors, bad flags, and non-zero exit codes.
- **Negative tests**: Compile-time errors must **not** be caught by `try`/`handle`; `input()` must **not** auto-convert `"123"` to `ig`; `null == 0`, `null == ""`, and `null == false` must all evaluate to `false`.
