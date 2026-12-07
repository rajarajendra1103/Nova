use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::ast::{Decorator, ExprKind, Program, Stmt, StmtKind, TypeExpr};
use crate::check_source_in_dir;
use crate::diagnostics::Span;
use crate::lexer::Lexer;
use crate::modules::json::{parse_json, stringify_json};
use crate::parser::Parser;
use crate::runtime::Value;

#[derive(Debug, Clone)]
struct SymbolInfo {
    name: String,
    kind: i64, // LSP SymbolKind (5=Class, 6=Method, 7=Property, 8=Field, 11=Interface, 12=Function, 13=Variable, 14=Constant)
    completion_kind: i64, // LSP CompletionItemKind
    detail: String,
    span: Span,
    children: Vec<SymbolInfo>,
}

/// Stateful Nova Language Server supporting JSON-RPC 2.0 over stdio or custom streams.
pub struct LspServer {
    open_docs: HashMap<String, String>,
    shutdown_requested: bool,
}

impl Default for LspServer {
    fn default() -> Self {
        Self::new()
    }
}

impl LspServer {
    pub fn new() -> Self {
        Self {
            open_docs: HashMap::new(),
            shutdown_requested: false,
        }
    }

    /// Run the LSP server reading `Content-Length` framed messages from stdin and writing to stdout.
    pub fn serve_stdio() -> i32 {
        let stdin = io::stdin();
        let stdout = io::stdout();
        let mut reader = io::BufReader::new(stdin.lock());
        let mut writer = io::BufWriter::new(stdout.lock());
        let mut server = Self::new();
        server.process_stream(&mut reader, &mut writer)
    }

    /// Process a stream of JSON-RPC 2.0 `Content-Length` messages (used by stdio & tests).
    pub fn process_stream<R: BufRead, W: Write>(&mut self, reader: &mut R, writer: &mut W) -> i32 {
        loop {
            let Some(payload) = read_lsp_message(reader) else {
                return if self.shutdown_requested { 0 } else { 1 };
            };
            let (outbound, should_exit) = self.handle_raw_message(&payload);
            for msg in outbound {
                let json = stringify_json(&msg, None).unwrap_or_else(|_| "{}".to_string());
                if write_lsp_message(writer, &json).is_err() {
                    return 1;
                }
            }
            if should_exit {
                return if self.shutdown_requested { 0 } else { 1 };
            }
        }
    }

    /// Handle a single raw JSON-RPC 2.0 message string, returning outbound messages and exit flag.
    pub fn handle_raw_message(&mut self, raw: &str) -> (Vec<Value>, bool) {
        let Ok(val) = parse_json(raw, None) else {
            let err = make_error_response(Value::Null, -32700, "Parse error");
            return (vec![err], false);
        };

        let id = j_get(&val, "id").filter(|v| !matches!(v, Value::Null));
        let method = j_get(&val, "method").and_then(j_str).unwrap_or_default();
        let params = j_get(&val, "params").unwrap_or(Value::Null);

        match method.as_str() {
            "initialize" => {
                let caps = j_obj(vec![
                    (
                        "capabilities",
                        j_obj(vec![
                            ("textDocumentSync", Value::Ig(1)),
                            (
                                "completionProvider",
                                j_obj(vec![(
                                    "triggerCharacters",
                                    j_arr(vec![Value::S(".".into()), Value::S("@".into())]),
                                )]),
                            ),
                            ("hoverProvider", Value::B(true)),
                            ("definitionProvider", Value::B(true)),
                            ("documentSymbolProvider", Value::B(true)),
                        ]),
                    ),
                    (
                        "serverInfo",
                        j_obj(vec![
                            ("name", Value::S("nova-lsp".into())),
                            ("version", Value::S(env!("CARGO_PKG_VERSION").into())),
                        ]),
                    ),
                ]);
                let resp = make_result_response(id.unwrap_or(Value::Null), caps);
                (vec![resp], false)
            }
            "initialized" => (Vec::new(), false),
            "shutdown" => {
                self.shutdown_requested = true;
                (
                    vec![make_result_response(id.unwrap_or(Value::Null), Value::Null)],
                    false,
                )
            }
            "exit" => (Vec::new(), true),
            "textDocument/didOpen" => {
                let td = j_get(&params, "textDocument").unwrap_or(Value::Null);
                let uri = j_get(&td, "uri").and_then(j_str).unwrap_or_default();
                let text = j_get(&td, "text").and_then(j_str).unwrap_or_default();
                if !uri.is_empty() {
                    self.open_docs.insert(uri.clone(), text.clone());
                    let diag = self.build_publish_diagnostics(&uri, &text);
                    return (vec![diag], false);
                }
                (Vec::new(), false)
            }
            "textDocument/didChange" => {
                let td = j_get(&params, "textDocument").unwrap_or(Value::Null);
                let uri = j_get(&td, "uri").and_then(j_str).unwrap_or_default();
                let changes = j_get(&params, "contentChanges").unwrap_or(Value::Null);
                let text = match changes {
                    Value::List(xs) => xs
                        .borrow()
                        .last()
                        .and_then(|c| j_get(c, "text"))
                        .and_then(j_str)
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                if !uri.is_empty() {
                    self.open_docs.insert(uri.clone(), text.clone());
                    let diag = self.build_publish_diagnostics(&uri, &text);
                    return (vec![diag], false);
                }
                (Vec::new(), false)
            }
            "textDocument/didSave" => {
                let td = j_get(&params, "textDocument").unwrap_or(Value::Null);
                let uri = j_get(&td, "uri").and_then(j_str).unwrap_or_default();
                let text = j_get(&params, "text")
                    .and_then(j_str)
                    .or_else(|| self.open_docs.get(&uri).cloned());
                if !uri.is_empty() {
                    if let Some(src) = text {
                        self.open_docs.insert(uri.clone(), src.clone());
                        let diag = self.build_publish_diagnostics(&uri, &src);
                        return (vec![diag], false);
                    }
                }
                (Vec::new(), false)
            }
            "textDocument/didClose" => {
                let td = j_get(&params, "textDocument").unwrap_or(Value::Null);
                let uri = j_get(&td, "uri").and_then(j_str).unwrap_or_default();
                if !uri.is_empty() {
                    self.open_docs.remove(&uri);
                    let clear = j_obj(vec![
                        ("jsonrpc", Value::S("2.0".into())),
                        ("method", Value::S("textDocument/publishDiagnostics".into())),
                        (
                            "params",
                            j_obj(vec![
                                ("uri", Value::S(uri)),
                                ("diagnostics", j_arr(Vec::new())),
                            ]),
                        ),
                    ]);
                    return (vec![clear], false);
                }
                (Vec::new(), false)
            }
            "textDocument/completion" => {
                let result = self.handle_completion(&params);
                (
                    vec![make_result_response(id.unwrap_or(Value::Null), result)],
                    false,
                )
            }
            "textDocument/hover" => {
                let result = self.handle_hover(&params);
                (
                    vec![make_result_response(id.unwrap_or(Value::Null), result)],
                    false,
                )
            }
            "textDocument/definition" => {
                let result = self.handle_definition(&params);
                (
                    vec![make_result_response(id.unwrap_or(Value::Null), result)],
                    false,
                )
            }
            "textDocument/documentSymbol" => {
                let result = self.handle_document_symbol(&params);
                (
                    vec![make_result_response(id.unwrap_or(Value::Null), result)],
                    false,
                )
            }
            _ => {
                if let Some(req_id) = id {
                    (
                        vec![make_error_response(req_id, -32601, "Method not found")],
                        false,
                    )
                } else {
                    (Vec::new(), false)
                }
            }
        }
    }

    fn doc_text(&self, uri: &str) -> String {
        if let Some(t) = self.open_docs.get(uri) {
            return t.clone();
        }
        let path = uri_to_path(uri);
        std::fs::read_to_string(path).unwrap_or_default()
    }

    fn build_publish_diagnostics(&self, uri: &str, text: &str) -> Value {
        let path = uri_to_path(uri);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("buffer.nv");
        let base_dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));

        let diags = match check_source_in_dir(file_name, text, base_dir) {
            Ok(_) => Vec::new(),
            Err(errs) => errs
                .into_iter()
                .map(|d| {
                    let span = d.span.unwrap_or_else(|| Span::new(1, 1));
                    let line0 = span.line.saturating_sub(1) as i64;
                    let col0 = span.column.saturating_sub(1) as i64;
                    j_obj(vec![
                        (
                            "range",
                            j_obj(vec![
                                (
                                    "start",
                                    j_obj(vec![
                                        ("line", Value::Ig(line0)),
                                        ("character", Value::Ig(col0)),
                                    ]),
                                ),
                                (
                                    "end",
                                    j_obj(vec![
                                        ("line", Value::Ig(line0)),
                                        ("character", Value::Ig(col0 + 1)),
                                    ]),
                                ),
                            ]),
                        ),
                        ("severity", Value::Ig(1)),
                        ("source", Value::S("nova".into())),
                        ("message", Value::S(format!("{}: {}", d.kind, d.message))),
                    ])
                })
                .collect(),
        };

        j_obj(vec![
            ("jsonrpc", Value::S("2.0".into())),
            ("method", Value::S("textDocument/publishDiagnostics".into())),
            (
                "params",
                j_obj(vec![
                    ("uri", Value::S(uri.into())),
                    ("diagnostics", j_arr(diags)),
                ]),
            ),
        ])
    }

    fn handle_completion(&self, params: &Value) -> Value {
        let (uri, line0, char0) = extract_doc_pos(params);
        let text = self.doc_text(&uri);
        let prefix = line_prefix_at(&text, line0, char0);
        let parsed = parse_best_effort(&text);
        let symbols = parsed.as_ref().map(collect_symbols).unwrap_or_default();
        let var_types = parsed.as_ref().map(collect_var_classes).unwrap_or_default();

        let mut items = Vec::new();
        let mut seen = HashSet::new();

        if let Some(receiver) = dot_receiver(prefix) {
            // Stdlib module completions
            if let Some(entries) = stdlib_members(receiver) {
                for (name, detail, is_fn) in entries {
                    if seen.insert(name.to_string()) {
                        items.push(completion_item(name, if *is_fn { 3 } else { 21 }, detail));
                    }
                }
                return j_arr(items);
            }
            // Resolve class name either directly or from variable type/constructor inference
            let class_name = var_types
                .get(receiver)
                .map(|s| s.as_str())
                .unwrap_or(receiver);
            if let Some(cls) = symbols.iter().find(|s| s.kind == 5 && s.name == class_name) {
                for child in &cls.children {
                    if seen.insert(child.name.clone()) {
                        items.push(completion_item(
                            &child.name,
                            child.completion_kind,
                            &child.detail,
                        ));
                    }
                }
                return j_arr(items);
            }
        }

        if prefix.trim_end().ends_with('@') || word_before_dot_or_at(prefix) == "@" {
            for (dec, doc) in NOVA_DECORATORS {
                items.push(completion_item(dec, 14, doc));
            }
            return j_arr(items);
        }

        for sym in &symbols {
            if seen.insert(sym.name.clone()) {
                items.push(completion_item(&sym.name, sym.completion_kind, &sym.detail));
            }
        }
        for (kw, doc) in NOVA_KEYWORDS {
            if seen.insert((*kw).to_string()) {
                items.push(completion_item(kw, 14, doc));
            }
        }
        for (ty, doc) in NOVA_TYPES {
            if seen.insert((*ty).to_string()) {
                items.push(completion_item(ty, 25, doc));
            }
        }
        for (bi, sig) in NOVA_BUILTINS {
            if seen.insert((*bi).to_string()) {
                items.push(completion_item(bi, 3, sig));
            }
        }
        for m in [
            "math",
            "fs",
            "json",
            "random",
            "time",
            "path",
            "regex",
            "sys",
            "net",
            "mem",
            "hash",
            "encoding",
            "datetime",
            "csv",
            "xml",
            "compression",
            "process",
            "env",
            "testing",
        ] {
            if seen.insert(m.to_string()) {
                items.push(completion_item(m, 9, "Nova built-in stdlib module"));
            }
        }
        j_arr(items)
    }

    fn handle_hover(&self, params: &Value) -> Value {
        let (uri, line0, char0) = extract_doc_pos(params);
        let text = self.doc_text(&uri);
        let Some((word, qualifier)) = word_at_position(&text, line0, char0) else {
            return Value::Null;
        };

        if let Some(qual) = qualifier.as_deref() {
            if let Some(entries) = stdlib_members(qual) {
                if let Some((_, detail, _)) = entries.iter().find(|(n, _, _)| *n == word) {
                    return hover_markdown(detail);
                }
            }
        }

        if let Some(program) = parse_best_effort(&text) {
            let symbols = collect_symbols(&program);
            let var_types = collect_var_classes(&program);
            if let Some(qual) = qualifier.as_deref() {
                let cls_name = var_types.get(qual).map(|s| s.as_str()).unwrap_or(qual);
                if let Some(cls) = symbols.iter().find(|s| s.kind == 5 && s.name == cls_name) {
                    if let Some(member) = cls.children.iter().find(|c| c.name == word) {
                        return hover_markdown(&member.detail);
                    }
                }
            }
            if let Some(sym) = find_symbol_by_name(&symbols, &word) {
                return hover_markdown(&sym.detail);
            }
        }

        for (bi, sig) in NOVA_BUILTINS {
            if *bi == word {
                return hover_markdown(sig);
            }
        }
        for (ty, doc) in NOVA_TYPES {
            if *ty == word {
                return hover_markdown(&format!("type `{}` — {}", ty, doc));
            }
        }
        for (kw, doc) in NOVA_KEYWORDS {
            if *kw == word {
                return hover_markdown(&format!("keyword `{}` — {}", kw, doc));
            }
        }
        Value::Null
    }

    fn handle_definition(&self, params: &Value) -> Value {
        let (uri, line0, char0) = extract_doc_pos(params);
        let text = self.doc_text(&uri);
        let Some((word, qualifier)) = word_at_position(&text, line0, char0) else {
            return Value::Null;
        };
        let Some(program) = parse_best_effort(&text) else {
            return Value::Null;
        };
        let symbols = collect_symbols(&program);
        let var_types = collect_var_classes(&program);

        let target_span = if let Some(qual) = qualifier.as_deref() {
            let cls_name = var_types.get(qual).map(|s| s.as_str()).unwrap_or(qual);
            symbols
                .iter()
                .find(|s| s.kind == 5 && s.name == cls_name)
                .and_then(|cls| cls.children.iter().find(|c| c.name == word))
                .map(|c| c.span)
        } else {
            find_symbol_by_name(&symbols, &word).map(|s| s.span)
        };

        let Some(span) = target_span else {
            return Value::Null;
        };
        let l0 = span.line.saturating_sub(1) as i64;
        let c0 = span.column.saturating_sub(1) as i64;
        j_obj(vec![
            ("uri", Value::S(uri)),
            (
                "range",
                j_obj(vec![
                    (
                        "start",
                        j_obj(vec![("line", Value::Ig(l0)), ("character", Value::Ig(c0))]),
                    ),
                    (
                        "end",
                        j_obj(vec![
                            ("line", Value::Ig(l0)),
                            ("character", Value::Ig(c0 + word.len() as i64)),
                        ]),
                    ),
                ]),
            ),
        ])
    }

    fn handle_document_symbol(&self, params: &Value) -> Value {
        let td = j_get(params, "textDocument").unwrap_or(Value::Null);
        let uri = j_get(&td, "uri").and_then(j_str).unwrap_or_default();
        let text = self.doc_text(&uri);
        let Some(program) = parse_best_effort(&text) else {
            return j_arr(Vec::new());
        };
        let symbols = collect_symbols(&program);
        j_arr(symbols.iter().map(symbol_to_lsp_doc_symbol).collect())
    }
}

fn parse_best_effort(src: &str) -> Option<Program> {
    let tokens = Lexer::new(src).tokenize().ok()?;
    Parser::new(tokens).parse_program().ok()
}

fn collect_symbols(prog: &Program) -> Vec<SymbolInfo> {
    let mut out = Vec::new();
    for stmt in &prog.statements {
        collect_stmt_symbol(stmt, &mut out);
    }
    out
}

fn collect_stmt_symbol(stmt: &Stmt, out: &mut Vec<SymbolInfo>) {
    match &stmt.kind {
        StmtKind::Export(inner) => collect_stmt_symbol(inner, out),
        StmtKind::FnDecl {
            name,
            type_params,
            params,
            return_type,
            is_async,
            ..
        } => {
            let sig = format_fn_sig(name, type_params, params, return_type.as_ref(), *is_async);
            out.push(SymbolInfo {
                name: name.clone(),
                kind: 12,
                completion_kind: 3,
                detail: sig,
                span: stmt.span,
                children: Vec::new(),
            });
        }
        StmtKind::ClassDecl {
            name,
            type_params,
            parent,
            interfaces,
            is_abstract,
            is_final,
            is_frozen,
            body,
            ..
        } => {
            let mut mods = Vec::new();
            if *is_abstract {
                mods.push("abstract");
            }
            if *is_final {
                mods.push("final");
            }
            if *is_frozen {
                mods.push("frozen");
            }
            let prefix = if mods.is_empty() {
                "class".to_string()
            } else {
                format!("{} class", mods.join(" "))
            };
            let tps = if type_params.is_empty() {
                String::new()
            } else {
                format!("[{}]", type_params.join(", "))
            };
            let mut detail = format!("{} {}{}", prefix, name, tps);
            if let Some(p) = parent {
                detail.push_str(&format!(" extends {}", p));
            }
            if !interfaces.is_empty() {
                detail.push_str(&format!(" implements {}", interfaces.join(", ")));
            }

            let mut children = Vec::new();
            let mut seen_props = HashSet::new();
            for item in body {
                if let StmtKind::FnDecl {
                    name: mname,
                    type_params: mtp,
                    params: mparams,
                    return_type: mret,
                    is_async: masync,
                    decorators,
                    ..
                } = &item.kind
                {
                    let is_prop = decorators.contains(&Decorator::Property);
                    let is_set = decorators.contains(&Decorator::Setter);
                    if is_prop {
                        seen_props.insert(mname.clone());
                    }
                    let msig = format_fn_sig(mname, mtp, mparams, mret.as_ref(), *masync);
                    let msig = if is_prop {
                        format!("@property {}", msig)
                    } else if is_set {
                        format!("@setter {}", msig)
                    } else if decorators.contains(&Decorator::StaticMethod) {
                        format!("@staticmethod {}", msig)
                    } else if decorators.contains(&Decorator::ClassMethod) {
                        format!("@classmethod {}", msig)
                    } else {
                        msig
                    };
                    if !(is_set && seen_props.contains(mname)) {
                        children.push(SymbolInfo {
                            name: mname.clone(),
                            kind: if is_prop { 7 } else { 6 },
                            completion_kind: if is_prop { 10 } else { 2 },
                            detail: msig,
                            span: item.span,
                            children: Vec::new(),
                        });
                    }
                    // Also collect `self.field = ...` declarations inside `init`
                    if mname == "init" {
                        for init_stmt in match &item.kind {
                            StmtKind::FnDecl { body: b, .. } => b.as_slice(),
                            _ => &[],
                        } {
                            if let StmtKind::FieldAssign {
                                target,
                                field,
                                type_ann,
                                ..
                            } = &init_stmt.kind
                            {
                                if matches!(target.kind, ExprKind::Ident(ref id) if id == "self") {
                                    let fdet = match type_ann {
                                        Some(t) => format!("{}.{}: {}", name, field, t),
                                        None => format!("{}.{}", name, field),
                                    };
                                    children.push(SymbolInfo {
                                        name: field.clone(),
                                        kind: 8,
                                        completion_kind: 5,
                                        detail: fdet,
                                        span: init_stmt.span,
                                        children: Vec::new(),
                                    });
                                }
                            }
                        }
                    }
                } else if let StmtKind::Assign {
                    name: attr,
                    type_ann,
                    ..
                } = &item.kind
                {
                    let adet = match type_ann {
                        Some(t) => format!("{}.{}: {}", name, attr, t),
                        None => format!("{}.{}", name, attr),
                    };
                    children.push(SymbolInfo {
                        name: attr.clone(),
                        kind: 8,
                        completion_kind: 5,
                        detail: adet,
                        span: item.span,
                        children: Vec::new(),
                    });
                }
            }

            out.push(SymbolInfo {
                name: name.clone(),
                kind: 5,
                completion_kind: 7,
                detail,
                span: stmt.span,
                children,
            });
        }
        StmtKind::EnumDecl {
            name,
            type_params,
            variants,
            ..
        } => {
            let tps = if type_params.is_empty() {
                String::new()
            } else {
                format!("[{}]", type_params.join(", "))
            };
            let children: Vec<SymbolInfo> = variants
                .iter()
                .map(|v| SymbolInfo {
                    name: v.name.clone(),
                    kind: 22,
                    completion_kind: 20,
                    detail: format!("{}.{}", name, v.name),
                    span: v.span,
                    children: Vec::new(),
                })
                .collect();
            out.push(SymbolInfo {
                name: name.clone(),
                kind: 10,
                completion_kind: 13,
                detail: format!("enum {}{}", name, tps),
                span: stmt.span,
                children,
            });
        }
        StmtKind::InterfaceDecl {
            name,
            type_params,
            methods,
        } => {
            let tps = if type_params.is_empty() {
                String::new()
            } else {
                format!("[{}]", type_params.join(", "))
            };
            let children = methods
                .iter()
                .map(|m| SymbolInfo {
                    name: m.name.clone(),
                    kind: 6,
                    completion_kind: 2,
                    detail: format_fn_sig(&m.name, &[], &m.params, m.return_type.as_ref(), false),
                    span: m.span,
                    children: Vec::new(),
                })
                .collect();
            out.push(SymbolInfo {
                name: name.clone(),
                kind: 11,
                completion_kind: 8,
                detail: format!("interface {}{}", name, tps),
                span: stmt.span,
                children,
            });
        }
        StmtKind::Assign {
            name,
            type_ann,
            is_const,
            ..
        } => {
            let kw = if *is_const { "cont " } else { "" };
            let detail = match type_ann {
                Some(t) => format!("{}{}: {}", kw, name, t),
                None => format!("{}{}", kw, name),
            };
            out.push(SymbolInfo {
                name: name.clone(),
                kind: if *is_const { 14 } else { 13 },
                completion_kind: if *is_const { 21 } else { 6 },
                detail,
                span: stmt.span,
                children: Vec::new(),
            });
        }
        _ => {}
    }
}

fn collect_var_classes(prog: &Program) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for stmt in &prog.statements {
        let s = match &stmt.kind {
            StmtKind::Export(inner) => inner.as_ref(),
            _ => stmt,
        };
        if let StmtKind::Assign {
            name,
            type_ann,
            value,
            ..
        } = &s.kind
        {
            if let Some(TypeExpr::Custom(cname)) = type_ann {
                map.insert(name.clone(), cname.clone());
            } else if let Some(TypeExpr::Generic { name: cname, .. }) = type_ann {
                map.insert(name.clone(), cname.clone());
            } else if let ExprKind::Call { callee, .. } = &value.kind {
                if let ExprKind::Ident(cname) = &callee.kind {
                    map.insert(name.clone(), cname.clone());
                } else if let ExprKind::GenericInst { target, .. } = &callee.kind {
                    if let ExprKind::Ident(cname) = &target.kind {
                        map.insert(name.clone(), cname.clone());
                    }
                }
            }
        }
    }
    map
}

fn find_symbol_by_name<'a>(symbols: &'a [SymbolInfo], name: &str) -> Option<&'a SymbolInfo> {
    if let Some(s) = symbols.iter().find(|s| s.name == name) {
        return Some(s);
    }
    for s in symbols {
        if let Some(c) = s.children.iter().find(|c| c.name == name) {
            return Some(c);
        }
    }
    None
}

fn format_fn_sig(
    name: &str,
    type_params: &[String],
    params: &[crate::ast::Param],
    return_type: Option<&TypeExpr>,
    is_async: bool,
) -> String {
    let tps = if type_params.is_empty() {
        String::new()
    } else {
        format!("[{}]", type_params.join(", "))
    };
    let ps: Vec<String> = params
        .iter()
        .map(|p| match &p.type_ann {
            Some(t) => format!("{}: {}", p.name, t),
            None => p.name.clone(),
        })
        .collect();
    let ret = return_type.map(|t| format!(":{}", t)).unwrap_or_default();
    let kw = if is_async { "async fn" } else { "fn" };
    format!("{}{} {}{}({})", kw, ret, name, tps, ps.join(", "))
}

fn symbol_to_lsp_doc_symbol(sym: &SymbolInfo) -> Value {
    let l0 = sym.span.line.saturating_sub(1) as i64;
    let c0 = sym.span.column.saturating_sub(1) as i64;
    let range = j_obj(vec![
        (
            "start",
            j_obj(vec![("line", Value::Ig(l0)), ("character", Value::Ig(c0))]),
        ),
        (
            "end",
            j_obj(vec![
                ("line", Value::Ig(l0)),
                ("character", Value::Ig(c0 + sym.name.len() as i64)),
            ]),
        ),
    ]);
    let mut fields = vec![
        ("name", Value::S(sym.name.clone())),
        ("detail", Value::S(sym.detail.clone())),
        ("kind", Value::Ig(sym.kind)),
        ("range", range.clone()),
        ("selectionRange", range),
    ];
    if !sym.children.is_empty() {
        fields.push((
            "children",
            j_arr(sym.children.iter().map(symbol_to_lsp_doc_symbol).collect()),
        ));
    }
    j_obj(fields)
}

fn completion_item(label: &str, kind: i64, detail: &str) -> Value {
    j_obj(vec![
        ("label", Value::S(label.into())),
        ("kind", Value::Ig(kind)),
        ("detail", Value::S(detail.into())),
    ])
}

fn hover_markdown(content: &str) -> Value {
    j_obj(vec![(
        "contents",
        j_obj(vec![
            ("kind", Value::S("markdown".into())),
            ("value", Value::S(format!("```nova\n{}\n```", content))),
        ]),
    )])
}

fn extract_doc_pos(params: &Value) -> (String, usize, usize) {
    let td = j_get(params, "textDocument").unwrap_or(Value::Null);
    let uri = j_get(&td, "uri").and_then(j_str).unwrap_or_default();
    let pos = j_get(params, "position").unwrap_or(Value::Null);
    let line = j_get(&pos, "line").and_then(j_int).unwrap_or(0).max(0) as usize;
    let ch = j_get(&pos, "character").and_then(j_int).unwrap_or(0).max(0) as usize;
    (uri, line, ch)
}

fn line_prefix_at(text: &str, line0: usize, char0: usize) -> &str {
    let Some(line) = text.lines().nth(line0) else {
        return "";
    };
    let end = line
        .char_indices()
        .nth(char0)
        .map(|(idx, _)| idx)
        .unwrap_or(line.len());
    &line[..end]
}

fn dot_receiver(prefix: &str) -> Option<&str> {
    let trimmed = prefix.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
    if let Some(before_dot) = trimmed.strip_suffix('.') {
        let ident: String = before_dot
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !ident.is_empty() {
            let start = before_dot.len() - ident.len();
            return Some(&before_dot[start..]);
        }
    }
    None
}

fn word_before_dot_or_at(prefix: &str) -> &str {
    if prefix.ends_with('@') {
        "@"
    } else {
        ""
    }
}

fn word_at_position(text: &str, line0: usize, char0: usize) -> Option<(String, Option<String>)> {
    let line = text.lines().nth(line0)?;
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    if chars.is_empty() {
        return None;
    }
    let idx = char0.min(chars.len().saturating_sub(1));
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let pos = if is_word(chars[idx].1) {
        idx
    } else if idx > 0 && is_word(chars[idx - 1].1) {
        idx - 1
    } else {
        return None;
    };

    let mut start = pos;
    while start > 0 && is_word(chars[start - 1].1) {
        start -= 1;
    }
    let mut end = pos + 1;
    while end < chars.len() && is_word(chars[end].1) {
        end += 1;
    }
    let word: String = chars[start..end].iter().map(|(_, c)| *c).collect();

    let qualifier = if start >= 2 && chars[start - 1].1 == '.' {
        let mut q_start = start - 1;
        while q_start > 0 && is_word(chars[q_start - 1].1) {
            q_start -= 1;
        }
        let q: String = chars[q_start..start - 1].iter().map(|(_, c)| *c).collect();
        if q.is_empty() {
            None
        } else {
            Some(q)
        }
    } else {
        None
    };

    Some((word, qualifier))
}

/// Convert a `file://` URI into a local `PathBuf` (handling Windows drive letters and `%20`).
pub fn uri_to_path(uri: &str) -> PathBuf {
    let raw = uri.strip_prefix("file://").unwrap_or(uri);
    let decoded = raw
        .replace("%20", " ")
        .replace("%3A", ":")
        .replace("%3a", ":");
    let trimmed = if decoded.starts_with('/') && decoded.as_bytes().get(2) == Some(&b':') {
        &decoded[1..]
    } else {
        &decoded
    };
    PathBuf::from(trimmed)
}

fn read_lsp_message<R: BufRead>(reader: &mut R) -> Option<String> {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 {
            return None;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some(len_str) = trimmed
            .strip_prefix("Content-Length:")
            .or_else(|| trimmed.strip_prefix("content-length:"))
        {
            content_length = len_str.trim().parse::<usize>().ok();
        }
    }
    let len = content_length?;
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

fn write_lsp_message<W: Write>(writer: &mut W, json: &str) -> io::Result<()> {
    write!(writer, "Content-Length: {}\r\n\r\n{}", json.len(), json)?;
    writer.flush()
}

fn make_result_response(id: Value, result: Value) -> Value {
    j_obj(vec![
        ("jsonrpc", Value::S("2.0".into())),
        ("id", id),
        ("result", result),
    ])
}

fn make_error_response(id: Value, code: i64, message: &str) -> Value {
    j_obj(vec![
        ("jsonrpc", Value::S("2.0".into())),
        ("id", id),
        (
            "error",
            j_obj(vec![
                ("code", Value::Ig(code)),
                ("message", Value::S(message.into())),
            ]),
        ),
    ])
}

fn j_obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Map(Rc::new(RefCell::new(
        pairs
            .into_iter()
            .map(|(k, v)| (Value::S(k.to_string()), v))
            .collect(),
    )))
}

fn j_arr(items: Vec<Value>) -> Value {
    Value::List(Rc::new(RefCell::new(items)))
}

fn j_get(v: &Value, key: &str) -> Option<Value> {
    if let Value::Map(ps) = v {
        for (k, val) in ps.borrow().iter() {
            if matches!(k, Value::S(s) if s == key) {
                return Some(val.clone());
            }
        }
    }
    None
}

fn j_str(v: Value) -> Option<String> {
    if let Value::S(s) = v {
        Some(s)
    } else {
        None
    }
}

fn j_int(v: Value) -> Option<i64> {
    match v {
        Value::Ig(n) => Some(n),
        Value::F(x) => Some(x as i64),
        _ => None,
    }
}

fn stdlib_members(module: &str) -> Option<&'static [(&'static str, &'static str, bool)]> {
    match module {
        "math" => Some(&[
            ("pi", "math.pi: f = 3.141592653589793", false),
            ("e", "math.e: f = 2.718281828459045", false),
            ("tau", "math.tau: f = 6.283185307179586", false),
            ("inf", "math.inf: f", false),
            ("nan", "math.nan: f", false),
            ("sqrt", "fn:f sqrt(x: f)", true),
            ("power", "fn power(base, exp)", true),
            ("abs", "fn abs(x)", true),
            ("floor", "fn:ig floor(x: f)", true),
            ("ceil", "fn:ig ceil(x: f)", true),
            ("round", "fn:ig round(x: f)", true),
            ("sin", "fn:f sin(x: f)", true),
            ("cos", "fn:f cos(x: f)", true),
            ("tan", "fn:f tan(x: f)", true),
            ("asin", "fn:f asin(x: f)", true),
            ("acos", "fn:f acos(x: f)", true),
            ("atan", "fn:f atan(x: f)", true),
            ("atan2", "fn:f atan2(y: f, x: f)", true),
            ("log", "fn:f log(x: f)", true),
            ("log10", "fn:f log10(x: f)", true),
            ("exp", "fn:f exp(x: f)", true),
            ("gcd", "fn:ig gcd(a: ig, b: ig)", true),
            ("lcm", "fn:ig lcm(a: ig, b: ig)", true),
            ("radians", "fn:f radians(deg: f)", true),
            ("degrees", "fn:f degrees(rad: f)", true),
        ]),
        "fs" => Some(&[
            ("read_file", "fn:s read_file(path: s)", true),
            ("read_text", "fn:s read_text(path: s)", true),
            ("write_file", "fn:b write_file(path: s, content: s)", true),
            ("write_text", "fn:b write_text(path: s, content: s)", true),
            ("append_file", "fn:b append_file(path: s, content: s)", true),
            ("append_text", "fn:b append_text(path: s, content: s)", true),
            ("exists", "fn:b exists(path: s)", true),
            ("is_file", "fn:b is_file(path: s)", true),
            ("is_dir", "fn:b is_dir(path: s)", true),
            ("list_dir", "fn:list[s] list_dir(path: s)", true),
            ("mkdir", "fn:b mkdir(path: s)", true),
            ("remove_file", "fn:b remove_file(path: s)", true),
        ]),
        "json" => Some(&[
            ("parse", "fn parse(text: s)", true),
            ("loads", "fn loads(text: s)", true),
            ("stringify", "fn:s stringify(value)", true),
            ("dumps", "fn:s dumps(value)", true),
        ]),
        "parallel" => Some(&[
            ("sum", "fn parallel.sum(items)", true),
            ("min", "fn parallel.min(items)", true),
            ("max", "fn parallel.max(items)", true),
            ("count", "fn:ig parallel.count(items, pred)", true),
        ]),
        "random" => Some(&[
            ("seed", "fn seed(n: ig)", true),
            ("random", "fn:f random()", true),
            ("uniform", "fn:f uniform(a: f, b: f)", true),
            ("randint", "fn:ig randint(a: ig, b: ig)", true),
            (
                "randrange",
                "fn:ig randrange(start: ig, stop: ig, step?: ig)",
                true,
            ),
            ("choice", "fn choice(seq)", true),
            ("shuffle", "fn shuffle(list)", true),
            ("sample", "fn sample(seq, k: ig)", true),
        ]),
        "time" => Some(&[
            ("now", "fn:f now()", true),
            ("time", "fn:f time()", true),
            ("time_ms", "fn:ig time_ms()", true),
            ("time_ns", "fn:ig time_ns()", true),
            ("monotonic", "fn:f monotonic()", true),
            ("sleep", "fn sleep(secs: f)", true),
            ("sleep_ms", "fn sleep_ms(ms: ig)", true),
            ("elapsed_ms", "fn:f elapsed_ms(start: f)", true),
            ("format_utc", "fn:s format_utc(secs?)", true),
        ]),
        "path" => Some(&[
            ("join", "fn:s join(...parts: s)", true),
            ("basename", "fn:s basename(p: s)", true),
            ("dirname", "fn:s dirname(p: s)", true),
            ("ext", "fn:s ext(p: s)", true),
            ("stem", "fn:s stem(p: s)", true),
            ("normalize", "fn:s normalize(p: s)", true),
            ("abs", "fn:s abs(p: s)", true),
            ("is_abs", "fn:b is_abs(p: s)", true),
            ("split", "fn:tuple[s, s] split(p: s)", true),
            ("sep", "fn:s sep()", true),
        ]),
        "regex" => Some(&[
            ("is_match", "fn:b is_match(pattern: s, text: s)", true),
            ("search", "fn:s? search(pattern: s, text: s)", true),
            ("find_all", "fn:list[s] find_all(pattern: s, text: s)", true),
            ("groups", "fn:list[s] groups(pattern: s, text: s)", true),
            (
                "replace",
                "fn:s replace(pattern: s, text: s, repl: s)",
                true,
            ),
            ("split", "fn:list[s] split(pattern: s, text: s)", true),
        ]),
        "sys" => Some(&[
            ("platform", "fn:s platform()", true),
            ("arch", "fn:s arch()", true),
            ("version", "fn:s version()", true),
            ("pid", "fn:ig pid()", true),
            ("args", "fn:list[s] args()", true),
            ("cwd", "fn:s cwd()", true),
            ("env_get", "fn env_get(key: s, default?)", true),
            ("env_set", "fn env_set(key: s, val: s)", true),
            ("env_has", "fn:b env_has(key: s)", true),
            ("exec", "fn exec(program: s, args?)", true),
        ]),
        "net" => Some(&[
            ("tcp_listen", "fn:ig tcp_listen(host: s, port: ig)", true),
            ("listener_port", "fn:ig listener_port(id: ig)", true),
            ("tcp_accept", "fn:ig tcp_accept(listener_id: ig)", true),
            ("tcp_connect", "fn:ig tcp_connect(host: s, port: ig)", true),
            ("tcp_send", "fn:ig tcp_send(sock_id: ig, data: s)", true),
            (
                "tcp_recv",
                "fn:s tcp_recv(sock_id: ig, max_bytes?: ig)",
                true,
            ),
            ("close", "fn:b close(id: ig)", true),
            ("parse_url", "fn parse_url(url: s)", true),
            ("http_get", "fn http_get(url: s)", true),
            (
                "http_post",
                "fn http_post(url: s, body: s, content_type?: s)",
                true,
            ),
        ]),
        "mem" => Some(&[
            ("weak", "fn weak(obj) — create weak reference", true),
            (
                "drop",
                "fn drop(obj) — deterministic release & cycle break",
                true,
            ),
            (
                "is_alive",
                "fn:b is_alive(obj) — check live reference",
                true,
            ),
            (
                "buffer",
                "fn buffer(bytes: ig) — managed safe byte buffer",
                true,
            ),
            (
                "alloc",
                "fn alloc(bytes: ig) — raw manual allocation (requires unsafe:)",
                true,
            ),
            (
                "realloc",
                "fn realloc(ptr, bytes: ig) — resize raw pointer (requires unsafe:)",
                true,
            ),
            (
                "free",
                "fn free(ptr) — manual free (requires unsafe:)",
                true,
            ),
            ("read_byte", "fn:ig read_byte(ptr, offset: ig)", true),
            (
                "write_byte",
                "fn write_byte(ptr, offset: ig, val: ig)",
                true,
            ),
            ("read_ig", "fn:ig read_ig(ptr, offset: ig)", true),
            ("write_ig", "fn write_ig(ptr, offset: ig, val: ig)", true),
            ("read_f", "fn:f read_f(ptr, offset: ig)", true),
            ("write_f", "fn write_f(ptr, offset: ig, val: f)", true),
            ("copy", "fn copy(dst, src, bytes: ig)", true),
            ("is_valid", "fn:b is_valid(ptr)", true),
            ("addr", "fn:ig addr(ptr)", true),
            (
                "collect",
                "fn:ig collect() — reclaim freed memory slots",
                true,
            ),
            ("stats", "fn stats() — memory telemetry map", true),
        ]),
        "hash" => Some(&[
            ("sha256", "fn:s sha256(data: s) — SHA-256 hex digest", true),
            (
                "hmac_sha256",
                "fn:s hmac_sha256(key: s, data: s) — HMAC-SHA256 hex digest",
                true,
            ),
            ("crc32", "fn:ig crc32(data: s) — IEEE CRC-32 checksum", true),
            (
                "fnv1a",
                "fn:ig fnv1a(data: s) — FNV-1a 64-bit integer hash",
                true,
            ),
        ]),
        "encoding" => Some(&[
            ("base64_encode", "fn:s base64_encode(text: s)", true),
            ("base64_decode", "fn:s base64_decode(text: s)", true),
            ("hex_encode", "fn:s hex_encode(text: s)", true),
            ("hex_decode", "fn:s hex_decode(text: s)", true),
            ("url_encode", "fn:s url_encode(text: s)", true),
            ("url_decode", "fn:s url_decode(text: s)", true),
        ]),
        "datetime" => Some(&[
            ("now_utc", "fn now_utc() — current UTC calendar map", true),
            (
                "from_timestamp",
                "fn from_timestamp(ts: ig|f) — UTC calendar map",
                true,
            ),
            (
                "make_date",
                "fn make_date(year: ig, month: ig, day: ig)",
                true,
            ),
            (
                "make_datetime",
                "fn make_datetime(year: ig, month: ig, day: ig, hour: ig, minute: ig, second: ig)",
                true,
            ),
            (
                "parse_iso",
                "fn parse_iso(text: s) — parse ISO-8601 UTC string",
                true,
            ),
            (
                "format_iso",
                "fn:s format_iso(dt_or_ts) — format ISO-8601 UTC string",
                true,
            ),
            ("add_days", "fn add_days(dt_or_ts, days: ig)", true),
            ("add_seconds", "fn add_seconds(dt_or_ts, seconds: ig)", true),
            ("diff_seconds", "fn:ig diff_seconds(a, b)", true),
            ("is_leap_year", "fn:b is_leap_year(year: ig)", true),
            (
                "days_in_month",
                "fn:ig days_in_month(year: ig, month: ig)",
                true,
            ),
        ]),
        "csv" => Some(&[
            ("parse", "fn:list[list[s]] parse(text: s)", true),
            ("parse_maps", "fn:list[map[s, s]] parse_maps(text: s)", true),
            ("stringify", "fn:s stringify(rows)", true),
            (
                "stringify_maps",
                "fn:s stringify_maps(records, headers?)",
                true,
            ),
        ]),
        "xml" => Some(&[
            (
                "parse",
                "fn parse(text: s) — DOM map {tag, attrs, text, children}",
                true,
            ),
            ("stringify", "fn:s stringify(node)", true),
            ("escape", "fn:s escape(text: s)", true),
            ("unescape", "fn:s unescape(text: s)", true),
        ]),
        "compression" => Some(&[
            ("crc32", "fn:ig crc32(text: s)", true),
            (
                "gzip_compress",
                "fn:s gzip_compress(text: s) — Base64 gzip stream",
                true,
            ),
            ("gzip_decompress", "fn:s gzip_decompress(b64: s)", true),
            ("deflate_b64", "fn:s deflate_b64(text: s)", true),
            ("inflate_b64", "fn:s inflate_b64(b64: s)", true),
            ("zip_write", "fn zip_write(path: s, files: map[s, s])", true),
            ("zip_read", "fn zip_read(path: s) -> map[s, s]", true),
        ]),
        "process" => Some(&[
            (
                "run",
                "fn run(program: s, args?, cwd?, env?) -> {code, ok, stdout, stderr}",
                true,
            ),
            (
                "shell",
                "fn shell(command: s) -> {code, ok, stdout, stderr}",
                true,
            ),
            ("pid", "fn:ig pid()", true),
        ]),
        "env" => Some(&[
            ("get", "fn get(key: s, default?)", true),
            ("set", "fn set(key: s, val: s)", true),
            ("has", "fn:b has(key: s)", true),
            ("remove", "fn remove(key: s)", true),
            ("all", "fn:map[s, s] all()", true),
            ("get_ig", "fn:ig get_ig(key: s, default: ig)", true),
            ("get_b", "fn:b get_b(key: s, default: b)", true),
            ("load_dotenv", "fn:map[s, s] load_dotenv(path?: s)", true),
        ]),
        "testing" => Some(&[
            ("assert_ne", "fn assert_ne(a, b, msg?)", true),
            ("assert_true", "fn assert_true(cond: b, msg?)", true),
            ("assert_false", "fn assert_false(cond: b, msg?)", true),
            ("assert_approx", "fn assert_approx(a, b, tol?, msg?)", true),
            (
                "assert_throws",
                "fn:s assert_throws(fn_val, expected_msg?)",
                true,
            ),
            ("fail", "fn fail(msg?)", true),
        ]),
        _ => None,
    }
}

const NOVA_DECORATORS: &[(&str, &str)] = &[
    ("property", "Computed getter property (@property)"),
    ("setter", "Computed setter property (@setter)"),
    (
        "staticmethod",
        "Static method without self/cls (@staticmethod)",
    ),
    ("classmethod", "Class method receiving cls (@classmethod)"),
    (
        "abstract",
        "Abstract method required by subclasses (@abstract)",
    ),
];

const NOVA_TYPES: &[(&str, &str)] = &[
    ("ig", "64-bit signed integer with overflow traps"),
    ("f", "64-bit IEEE-754 floating-point number"),
    ("s", "UTF-8 string"),
    ("b", "Boolean (true / false)"),
    ("c", "Single Unicode character"),
    ("big", "Arbitrary-precision integer"),
    ("cx", "64-bit complex number (a + bi)"),
    ("list", "Mutable ordered collection list[T]"),
    ("tuple", "Immutable sequence tuple"),
    ("set", "Mutable unique set[T]"),
    ("map", "Insertion-ordered dictionary map[K, V]"),
    (
        "Channel",
        "Thread-safe bounded/unbounded MPSC channel Channel(capacity?)",
    ),
];

const NOVA_KEYWORDS: &[(&str, &str)] = &[
    ("fn", "Declare a function"),
    ("class", "Declare a class"),
    ("interface", "Declare an interface contract"),
    ("extends", "Inherit from a parent class or Error"),
    ("implements", "Implement one or more interfaces"),
    ("init", "Class constructor method"),
    ("self", "Instance receiver"),
    ("super", "Parent class method/init dispatch"),
    ("frozen", "Make class instances immutable after init"),
    ("abstract", "Declare abstract class"),
    ("final", "Prevent subclassing or method overriding"),
    ("public", "Public field/method visibility"),
    ("private", "Private field/method visibility"),
    ("protected", "Subclass-accessible visibility"),
    ("try", "Begin exception handling block"),
    ("handle", "Catch typed or untyped runtime errors"),
    ("finally", "Cleanup block that always runs"),
    ("throw", "Raise or re-throw an error"),
    ("if", "Conditional branch"),
    ("elif", "Else-if branch"),
    ("else", "Fallback branch"),
    ("check", "Multi-branch condition block"),
    ("match", "Pattern matching statement"),
    ("for", "Loop over range or collection"),
    ("par", "Compiler-checked parallel loop (par for)"),
    ("while", "Condition loop"),
    ("skip", "Continue to next loop iteration"),
    ("stop", "Break out of loop"),
    ("return", "Return value(s) from function"),
    ("cont", "Immutable constant binding"),
    ("import", "Import a Nova or stdlib module"),
    ("from", "Selective import from a module"),
    ("as", "Alias import or error binding"),
    ("export", "Export declaration from module"),
    ("async", "Asynchronous function modifier"),
    ("await", "Await a spawned/async Task"),
    (
        "spawn",
        "Run expression on pooled background thread and return Task",
    ),
    ("take", "List/set comprehension expression"),
    ("pass", "Empty no-op body"),
    (
        "arena",
        "Scoped deterministic arena allocation block (arena: / arena a:)",
    ),
    ("unsafe", "Explicit raw manual memory block (unsafe:)"),
    (
        "enum",
        "Declare an enumeration with unit or payload variants",
    ),
    ("yield", "Produce next lazy value from a generator function"),
];

const NOVA_BUILTINS: &[(&str, &str)] = &[
    ("print", "fn print(...values) — write values to stdout"),
    (
        "next",
        "fn next(gen_or_iter, default?) — advance a generator or iterator",
    ),
    (
        "len",
        "fn:ig len(x) — return length of collection, string, or object",
    ),
    ("str", "fn:s str(x) — convert value or call .str()"),
    ("repr", "fn:s repr(x) — developer string representation"),
    ("type", "fn:s type(x) — return runtime type/class name"),
    (
        "isinstance",
        "fn:b isinstance(obj, cls) — check class/error inheritance",
    ),
    (
        "issubclass",
        "fn:b issubclass(sub, sup) — check class hierarchy",
    ),
    (
        "hasattr",
        "fn:b hasattr(obj, name) — check field/attribute existence",
    ),
    (
        "getattr",
        "fn getattr(obj, name) — dynamically read attribute",
    ),
    (
        "setattr",
        "fn setattr(obj, name, val) — dynamically write attribute",
    ),
    (
        "assert",
        "fn assert(cond: b, msg?: s) — raise AssertionError if false",
    ),
    (
        "assert_eq",
        "fn assert_eq(a, b) — raise AssertionError if a != b",
    ),
    ("range", "range(start to stop step n)"),
    (
        "big",
        "fn:big big(x) — convert int or string to arbitrary-precision BigInt",
    ),
    ("cx", "fn:cx cx(re: f, im: f) — construct complex number"),
    (
        "deepcopy",
        "fn deepcopy(x) — deep clone values and instances",
    ),
    ("swap", "fn swap(a, b) — swap two bindings"),
    ("Mutex", "fn Mutex(val) — synchronized lock wrapper"),
    ("Atomic", "fn Atomic(val: ig) — lock-free integer atomic"),
    ("Semaphore", "fn Semaphore(count: ig) — counting semaphore"),
    (
        "CancellationToken",
        "fn CancellationToken() — cooperative cancellation signal for async/spawn tasks",
    ),
    (
        "await_all",
        "fn await_all(tasks) — wait for all Tasks and return their results as a list",
    ),
    (
        "await_any",
        "fn await_any(tasks) — wait for the first completed Task and return its result",
    ),
    (
        "await_timeout",
        "fn await_timeout(task, ms: ig) — await Task up to ms milliseconds or raise TimeoutError",
    ),
    (
        "try_receive",
        "fn try_receive(ch) — non-blocking Channel receive returning null when empty",
    ),
    (
        "recv_timeout",
        "fn recv_timeout(ch, ms: ig) — receive from Channel up to ms milliseconds or null",
    ),
    (
        "drop",
        "fn drop(obj) — deterministic release & cycle breaking",
    ),
    ("Weak", "fn Weak(obj) — create non-owning weak reference"),
];
