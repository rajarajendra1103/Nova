# Reusable Prompt Library (`PROMPTS.md`)

> Ready-to-paste prompts from the Universal Project Documentation Guide (Sections 8, 11, 15), tailored for **Nova**. Replace `[brackets]` before pasting.

---

## 1. Universal Kickoff & Open-Choice Resolution

### Kickoff Prompt (start here before writing code)
```text
Read these files before making any changes (skip any that do not exist):
docs/BRIEF.md, docs/PRD.md, docs/ARCHITECTURE.md, docs/DESIGN.md, RULES.md,
TASKS.md, docs/DECISIONS.md, docs/MEMORY.md.

Do not write code yet.
1. Summarize the Nova project in your own words.
2. List anything missing, contradictory, or unclear across the docs.
3. For each open choice in docs/DECISIONS.md (ADR-010 through ADR-017), ask me
   one clear question or give 2-3 options with trade-offs and a recommendation.
4. Confirm which docs we need right now and which remain out of scope.
5. Propose the implementation plan for TASK-001 and TASK-002.

Wait for my answers before continuing.
```

---

## 2. Six-Part Master Coding Prompt

```text
CONTEXT
We are building Nova, a general-purpose programming language and Rust-based
compiler/interpreter toolchain (.nv files).
Read docs/BRIEF.md, docs/PRD.md, docs/ARCHITECTURE.md, docs/DESIGN.md,
docs/DECISIONS.md, and RULES.md.
Current state is in docs/MEMORY.md. Current task is [TASK-ID] in TASKS.md.

TASK
[One small, well-scoped compiler/runtime/CLI task.]

FILES
Relevant files and folders:
[src/path/one]
[tests/path/two]
(If unsure which files to touch, list your planned files and wait for my OK.)

CONSTRAINTS
- Follow docs/ARCHITECTURE.md and finalized ADRs in docs/DECISIONS.md.
- Do not silently decide any `proposed — needs confirmation` ADR; ask first.
- Reuse existing diagnostic, AST, and runtime helpers.
- Do not add new crates/dependencies without asking and explaining why.
- Do not modify unrelated files.
- Compile-time errors must never be catchable by `try`/`handle`; numeric errors
  (`OverflowError`, `DivisionError`) must trap accurately.

ACCEPTANCE CRITERIA
- [Observable behavior 1]
- [Observable behavior 2]
- [Compile-time or runtime error behavior]

TESTING
- Add unit and integration tests for happy paths and failure cases.
- Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`.
- Fix all failures before reporting.

After implementation, report:
1. Files changed
2. What was implemented
3. Tests executed and results
4. Remaining issues and anything you assumed
```

---

## 3. Session & Planning Prompts

### Start / Resume Session
```text
Read docs/MEMORY.md, TASKS.md, docs/DECISIONS.md, and RULES.md.
Summarize where we are in 5 lines, name the next task, and propose its plan.
Do not write code until I approve.
```

### Plan Before Coding
```text
Read the project docs and [TASK-ID].
Do not write code yet. Explain:
1. What you understand the task to be (citing relevant rules in Nova - Google Docs.pdf if needed)
2. Which files you will create or change
3. Step-by-step implementation plan
4. Risks and open questions (including any unconfirmed ADRs)
5. How we will test it

Wait for my approval.
```

### End-of-Session Handoff
```text
Update docs/MEMORY.md: current status, completed items, current task, known issues,
next step. Tick finished tasks in TASKS.md. If we confirmed any open ADR or made
a lasting technical choice today, update docs/DECISIONS.md. Do not change anything else.
```

---

## 4. Nova-Specific Build Focus Snippets (swap into TASK above)

### Lexer / Parser Feature
```text
TASK: Implement [construct] in the lexer and parser.
- Preserve exact line/column spans on every token and AST node.
- Keep AST nodes semantic (no machine instructions).
- Do not alter existing operator precedence unless specified in the Nova spec.
- Tests: valid syntax, indentation/dedentation edge cases, invalid syntax diagnostics.
```

### Semantic / Hybrid Type Checker Rule
```text
TASK: Enforce [type / scope / null-safety / parallel-safety] rule in src/sema/.
- Distinguish statically annotated bindings (`x: ig`) from dynamic inferred bindings (`x = 20`).
- Ensure compile-time errors fail `nova check` and cannot be caught at runtime.
- Tests: valid cases, rejected invalid cases with accurate line/column error spans.
```

### Runtime / Built-in / Error Handling Feature
```text
TASK: Implement [built-in / collection op / error propagation] in runtime/stdlib.
- Share semantics cleanly so future NIR backends produce identical results.
- Never panic in Rust on invalid user `.nv` input; raise the appropriate Nova Error type.
- Tests: happy path, empty/boundary inputs, runtime error type & message checks.
```

### Backend / Conformance Verification
```text
TASK: Lower [feature] from NIR to [Cranelift / LLVM / WASM].
- Verify exact output matches the Interpreter across tests/programs/*.nv.
- Verify `parallel.sum` remains bit-for-bit deterministic across thread counts.
```

---

## 5. Review, Security & Debugging Prompts

### Code Review
```text
Review [files / feature] against docs/PRD.md, docs/ARCHITECTURE.md, docs/DESIGN.md,
RULES.md, docs/TEST_PLAN.md, and docs/SECURITY.md.
Check: correctness against Nova language rules, architecture boundaries, Rust safety,
error handling, duplication, and missing tests.
Do not modify anything yet. Report all issues by severity, then wait.
```

### Debug Root Cause
```text
ERROR: [paste error or failing .nv test]
EXPECTED BEHAVIOR: ...
ACTUAL BEHAVIOR: ...
STEPS TO REPRODUCE: ...
ENVIRONMENT: [OS, Rust version, command run]
CONSTRAINTS: Do not change finalized Nova language semantics or break existing tests.

Do not modify code yet. Find the root cause:
1. What is failing
2. Why it is failing
3. Which file/stage (lexer, parser, sema, nir, runtime, interp) is responsible
4. The smallest fix
5. Regression test to add before/after the fix
```

### Pre-Release Check
```text
Check Nova against the release readiness criteria:
all 5 tests/programs/*.nv passing, error/edge states handled, conformance across
enabled backends, cargo fmt/clippy/test/build passing, dependency licenses audited,
and docs (README, MEMORY, DECISIONS, TASKS) synced.
Report pass, fail, or not applicable for each. Do not fix anything yet.
```
