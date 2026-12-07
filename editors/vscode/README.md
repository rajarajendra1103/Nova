# Nova VS Code Extension

Zero-dependency Visual Studio Code extension for the **Nova** (`.nv`) language.

## Features
- Full TextMate syntax highlighting (`syntaxes/nova.tmLanguage.json`)
- Bracket matching, comment toggling (`#` / `//`), and colon indentation rules (`language-configuration.json`)
- Built-in JSON-RPC 2.0 client connecting over stdio to `nova lsp`:
  - Live cross-module diagnostics (`textDocument/publishDiagnostics`)
  - Context-aware completions (`math.`, `fs.`, `json.`, class fields/methods/properties, `@` decorators)
  - Hover signatures & documentation
  - Go-to-Definition for classes, methods, functions, interfaces, and variables
- Integrated Debug Adapter Protocol (`nova debug --dap`) for breakpoints, stepping (`F10`/`F11`/`Shift+F11`), variable inspection, stack traces, and Watch/Debug Console expression evaluation (`F5` / Launch Nova File)

## Setup
1. Build or install `nova` so `nova` is on your `PATH` (or configure `nova.executablePath` in VS Code settings).
2. Symlink or copy `editors/vscode` into `~/.vscode/extensions/nova-lang`.
3. Open any `.nv` file (such as `examples/01_oop_generics_domain.nv`).
