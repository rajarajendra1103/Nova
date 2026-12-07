use std::fs;
use std::io::Cursor;
use std::path::Path;

use nova::cli::execute;
use nova::lsp::LspServer;
use nova::modules::json::parse_json;
use nova::runtime::Value;
use nova::{check_file, run_source_in_dir};

fn frame_lsp(msg: &str) -> String {
    format!("Content-Length: {}\r\n\r\n{}", msg.len(), msg)
}

#[test]
fn lsp_protocol_diagnostics_completion_hover_definition_and_symbols() {
    let mut server = LspServer::new();

    // 1. Handshake
    let (init_out, exit) =
        server.handle_raw_message(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
    assert!(!exit);
    assert_eq!(init_out.len(), 1);
    let init_json = format!("{:?}", init_out[0]);
    assert!(init_json.contains("nova-lsp"));

    // 2. Open valid Nova document and check clean diagnostics + completions + hover + def + symbols
    let src = r#"import math

class Point:
    init(self, x: ig, y: ig):
        self.x = x
        self.y = y
    @property
    fn norm(self) -> ig:
        return self.x * self.x + self.y * self.y

fn:ig add_one(n: ig):
    return n + 1

pt = Point(3, 4)
v = math.gcd(12, 18)
print(pt.norm, add_one(v))
"#;
    let uri = "file:///C:/workspace/demo.nv";
    let did_open = serde_json_escape_open(uri, src);
    let (open_out, _) = server.handle_raw_message(&did_open);
    assert_eq!(open_out.len(), 1);
    let diag_str = nova::modules::json::stringify_json(&open_out[0], None).unwrap();
    assert!(diag_str.contains("publishDiagnostics"));
    assert!(diag_str.contains(r#""diagnostics":[]"#));

    // Completion on `math.`
    let math_comp_req = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"textDocument/completion","params":{{"textDocument":{{"uri":"{}"}},"position":{{"line":14,"character":9}}}}}}"#,
        uri
    );
    let (comp_out, _) = server.handle_raw_message(&math_comp_req);
    let comp_str = nova::modules::json::stringify_json(&comp_out[0], None).unwrap();
    assert!(comp_str.contains("sqrt"));
    assert!(comp_str.contains("gcd"));

    // Completion on `pt.` (instance inferred from `pt = Point(3, 4)`)
    let pt_comp_req = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"textDocument/completion","params":{{"textDocument":{{"uri":"{}"}},"position":{{"line":15,"character":9}}}}}}"#,
        uri
    );
    let (pt_comp_out, _) = server.handle_raw_message(&pt_comp_req);
    let pt_comp_str = nova::modules::json::stringify_json(&pt_comp_out[0], None).unwrap();
    assert!(pt_comp_str.contains("norm"));
    assert!(pt_comp_str.contains("init"));

    // Hover on `add_one`
    let hover_req = format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"textDocument/hover","params":{{"textDocument":{{"uri":"{}"}},"position":{{"line":15,"character":17}}}}}}"#,
        uri
    );
    let (hover_out, _) = server.handle_raw_message(&hover_req);
    let hover_str = nova::modules::json::stringify_json(&hover_out[0], None).unwrap();
    assert!(hover_str.contains("fn:ig add_one(n: ig)"));

    // Go-to-definition on `Point`
    let def_req = format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"textDocument/definition","params":{{"textDocument":{{"uri":"{}"}},"position":{{"line":13,"character":6}}}}}}"#,
        uri
    );
    let (def_out, _) = server.handle_raw_message(&def_req);
    let def_str = nova::modules::json::stringify_json(&def_out[0], None).unwrap();
    assert!(def_str.contains(r#""line":2"#));

    // Document symbols outline
    let sym_req = format!(
        r#"{{"jsonrpc":"2.0","id":6,"method":"textDocument/documentSymbol","params":{{"textDocument":{{"uri":"{}"}}}}}}"#,
        uri
    );
    let (sym_out, _) = server.handle_raw_message(&sym_req);
    let sym_str = nova::modules::json::stringify_json(&sym_out[0], None).unwrap();
    assert!(sym_str.contains("Point"));
    assert!(sym_str.contains("add_one"));

    // 3. Edit document with a type error -> emits real diagnostic line/col
    let bad_change = format!(
        r#"{{"jsonrpc":"2.0","method":"textDocument/didChange","params":{{"textDocument":{{"uri":"{}"}},"contentChanges":[{{"text":"x: ig = \"oops\"\n"}}]}}}}"#,
        uri
    );
    let (bad_out, _) = server.handle_raw_message(&bad_change);
    let bad_str = nova::modules::json::stringify_json(&bad_out[0], None).unwrap();
    assert!(bad_str.contains("TypeError"));

    // 4. Wire-framed stdio stream processing (`Content-Length` + shutdown/exit)
    let stream_input = format!(
        "{}{}{}",
        frame_lsp(r#"{"jsonrpc":"2.0","id":10,"method":"initialize","params":{}}"#),
        frame_lsp(r#"{"jsonrpc":"2.0","id":11,"method":"shutdown","params":{}}"#),
        frame_lsp(r#"{"jsonrpc":"2.0","method":"exit","params":{}}"#),
    );
    let mut reader = Cursor::new(stream_input.as_bytes());
    let mut writer = Vec::new();
    let mut framed_srv = LspServer::new();
    let exit_code = framed_srv.process_stream(&mut reader, &mut writer);
    assert_eq!(exit_code, 0);
    let reply_text = String::from_utf8(writer).unwrap();
    assert!(reply_text.contains("Content-Length:"));
    assert!(reply_text.contains("nova-lsp"));
    // Verify the first framed payload is valid JSON
    let body_start = reply_text.find("\r\n\r\n").unwrap() + 4;
    let first_len_line = reply_text.lines().next().unwrap();
    let len: usize = first_len_line
        .strip_prefix("Content-Length: ")
        .unwrap()
        .parse()
        .unwrap();
    let parsed = parse_json(&reply_text[body_start..body_start + len], None).unwrap();
    assert!(matches!(parsed, Value::Map(_)));
}

#[test]
fn showcase_examples_check_run_and_test_cleanly() {
    let examples_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    let expected = [
        "01_oop_generics_domain.nv",
        "02_concurrency_and_parallel.nv",
        "03_stdlib_json_fs_math.nv",
        "04_data_pipelines_and_match.nv",
        "05_parallel_loop_simulation.nv",
        "showcase_test.nv",
    ];

    for name in expected {
        let p = examples_dir.join(name);
        check_file(&p).unwrap_or_else(|e| panic!("{} failed check: {}", name, e));
        let src = fs::read_to_string(&p).unwrap();
        let mut out = Vec::new();
        run_source_in_dir(name, &src, examples_dir.clone(), &mut out)
            .unwrap_or_else(|e| panic!("{} failed run: {}", name, e));
        let text = String::from_utf8(out).unwrap();
        if name != "showcase_test.nv" {
            assert!(!text.is_empty(), "{} should print showcase output", name);
        }
    }

    // Run `nova test examples` CLI runner directly
    let code = execute(&[
        "test".to_string(),
        examples_dir.to_string_lossy().into_owned(),
    ]);
    assert_eq!(code, 0, "nova test examples should succeed");
}

fn serde_json_escape_open(uri: &str, text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    format!(
        r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":"{}","languageId":"nova","version":1,"text":"{}"}}}}}}"#,
        uri, escaped
    )
}
