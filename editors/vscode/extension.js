const vscode = require("vscode");
const cp = require("child_process");

class NovaLspClient {
  constructor(execPath, diagnostics) {
    this.execPath = execPath;
    this.diagnostics = diagnostics;
    this.nextId = 1;
    this.pending = new Map();
    this.buf = Buffer.alloc(0);
    this.proc = cp.spawn(execPath, ["lsp"], { stdio: ["pipe", "pipe", "pipe"] });

    this.proc.stdout.on("data", (chunk) => this.onData(chunk));
    this.proc.stderr.on("data", () => {});
  }

  onData(chunk) {
    this.buf = Buffer.concat([this.buf, chunk]);
    while (true) {
      const headerEnd = this.buf.indexOf("\r\n\r\n");
      if (headerEnd === -1) break;
      const header = this.buf.slice(0, headerEnd).toString("utf8");
      const m = /content-length:\s*(\d+)/i.exec(header);
      if (!m) break;
      const len = Number(m[1]);
      const bodyStart = headerEnd + 4;
      if (this.buf.length < bodyStart + len) break;
      const raw = this.buf.slice(bodyStart, bodyStart + len).toString("utf8");
      this.buf = this.buf.slice(bodyStart + len);
      this.handleMessage(JSON.parse(raw));
    }
  }

  handleMessage(msg) {
    if (msg.id !== undefined && this.pending.has(msg.id)) {
      const { resolve } = this.pending.get(msg.id);
      this.pending.delete(msg.id);
      resolve(msg.result ?? null);
      return;
    }
    if (msg.method === "textDocument/publishDiagnostics" && msg.params) {
      const uri = vscode.Uri.parse(msg.params.uri);
      const items = (msg.params.diagnostics || []).map((d) => {
        const range = new vscode.Range(
          d.range.start.line,
          d.range.start.character,
          d.range.end.line,
          d.range.end.character
        );
        const diag = new vscode.Diagnostic(range, d.message, vscode.DiagnosticSeverity.Error);
        diag.source = "nova";
        return diag;
      });
      this.diagnostics.set(uri, items);
    }
  }

  sendRaw(obj) {
    if (!this.proc || !this.proc.stdin.writable) return;
    const json = JSON.stringify(obj);
    const bytes = Buffer.byteLength(json, "utf8");
    this.proc.stdin.write(`Content-Length: ${bytes}\r\n\r\n${json}`);
  }

  request(method, params) {
    const id = this.nextId++;
    return new Promise((resolve) => {
      this.pending.set(id, { resolve });
      this.sendRaw({ jsonrpc: "2.0", id, method, params });
    });
  }

  notify(method, params) {
    this.sendRaw({ jsonrpc: "2.0", method, params });
  }

  dispose() {
    this.notify("shutdown", {});
    this.notify("exit", {});
    this.proc.kill();
  }
}

function activate(context) {
  const execPath = vscode.workspace.getConfiguration("nova").get("executablePath", "nova");
  const diags = vscode.languages.createDiagnosticCollection("nova");
  const client = new NovaLspClient(execPath, diags);
  context.subscriptions.push(diags, { dispose: () => client.dispose() });

  client.request("initialize", { capabilities: {} }).then(() => {
    client.notify("initialized", {});
    for (const doc of vscode.workspace.textDocuments) {
      if (doc.languageId === "nova") {
        client.notify("textDocument/didOpen", {
          textDocument: { uri: doc.uri.toString(), languageId: "nova", version: doc.version, text: doc.getText() },
        });
      }
    }
  });

  context.subscriptions.push(
    vscode.workspace.onDidOpenTextDocument((doc) => {
      if (doc.languageId === "nova") {
        client.notify("textDocument/didOpen", {
          textDocument: { uri: doc.uri.toString(), languageId: "nova", version: doc.version, text: doc.getText() },
        });
      }
    }),
    vscode.workspace.onDidChangeTextDocument((ev) => {
      if (ev.document.languageId === "nova") {
        client.notify("textDocument/didChange", {
          textDocument: { uri: ev.document.uri.toString(), version: ev.document.version },
          contentChanges: [{ text: ev.document.getText() }],
        });
      }
    }),
    vscode.workspace.onDidCloseTextDocument((doc) => {
      if (doc.languageId === "nova") {
        client.notify("textDocument/didClose", { textDocument: { uri: doc.uri.toString() } });
      }
    }),
    vscode.languages.registerCompletionItemProvider(
      "nova",
      {
        async provideCompletionItems(doc, pos) {
          const res = await client.request("textDocument/completion", {
            textDocument: { uri: doc.uri.toString() },
            position: { line: pos.line, character: pos.character },
          });
          return (res || []).map((it) => {
            const item = new vscode.CompletionItem(it.label, it.kind);
            item.detail = it.detail;
            return item;
          });
        },
      },
      ".",
      "@"
    ),
    vscode.languages.registerHoverProvider("nova", {
      async provideHover(doc, pos) {
        const res = await client.request("textDocument/hover", {
          textDocument: { uri: doc.uri.toString() },
          position: { line: pos.line, character: pos.character },
        });
        if (!res || !res.contents) return null;
        return new vscode.Hover(new vscode.MarkdownString(res.contents.value));
      },
    }),
    vscode.languages.registerDefinitionProvider("nova", {
      async provideDefinition(doc, pos) {
        const res = await client.request("textDocument/definition", {
          textDocument: { uri: doc.uri.toString() },
          position: { line: pos.line, character: pos.character },
        });
        if (!res || !res.uri) return null;
        return new vscode.Location(
          vscode.Uri.parse(res.uri),
          new vscode.Range(res.range.start.line, res.range.start.character, res.range.end.line, res.range.end.character)
        );
      },
    }),
    vscode.languages.registerDocumentSymbolProvider("nova", {
      async provideDocumentSymbols(doc) {
        const res = await client.request("textDocument/documentSymbol", {
          textDocument: { uri: doc.uri.toString() },
        });
        const mapSym = (s) => {
          const rng = new vscode.Range(s.range.start.line, s.range.start.character, s.range.end.line, s.range.end.character);
          const sym = new vscode.DocumentSymbol(s.name, s.detail || "", s.kind, rng, rng);
          sym.children = (s.children || []).map(mapSym);
          return sym;
        };
        return (res || []).map(mapSym);
      },
    })
  );

  context.subscriptions.push(
    vscode.debug.registerDebugConfigurationProvider("nova", {
      resolveDebugConfiguration(_folder, config) {
        if (!config.type && !config.request && !config.name) {
          const editor = vscode.window.activeTextEditor;
          if (editor && editor.document.languageId === "nova") {
            config.type = "nova";
            config.name = "Debug Current Nova File";
            config.request = "launch";
            config.program = "${file}";
          }
        }
        return config;
      },
    }),
    vscode.debug.registerDebugAdapterDescriptorFactory("nova", {
      createDebugAdapterDescriptor() {
        const bin = vscode.workspace.getConfiguration("nova").get("executablePath", "nova");
        return new vscode.DebugAdapterExecutable(bin, ["debug", "--dap"]);
      },
    })
  );
}

exports.activate = activate;
exports.deactivate = () => {};
