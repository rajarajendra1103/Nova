use std::fs;
use std::io::{self, BufReader, Cursor, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use nova::bench::{run_benchmarks_with_io, BenchOptions};
use nova::dap::{run_cli_debugger_with_io, DapServer};
use nova::fmt::{format_file, format_source};
use nova::modules::json::parse_json;
use nova::pkg::{pkg_add, pkg_entry_path, pkg_init, pkg_install, pkg_list, pkg_remove};
use nova::{check_file, run_file, run_source_profiled};

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let d = std::env::temp_dir().join(format!("nova_stage4_{}_{}", tag, nanos));
    fs::create_dir_all(&d).unwrap();
    d
}

#[derive(Default)]
struct PipeInner {
    buf: Vec<u8>,
    closed: bool,
}

#[derive(Clone, Default)]
struct SharedPipe {
    state: Arc<(Mutex<PipeInner>, Condvar)>,
}

impl SharedPipe {
    fn close(&self) {
        let mut g = self.state.0.lock().unwrap();
        g.closed = true;
        self.state.1.notify_all();
    }
}

struct PipeWriter(SharedPipe);
impl Write for PipeWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut g = self.0.state.0.lock().unwrap();
        g.buf.extend_from_slice(data);
        self.0.state.1.notify_all();
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct PipeReader(SharedPipe);
impl Read for PipeReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let mut g = self.0.state.0.lock().unwrap();
        while g.buf.is_empty() && !g.closed {
            g = self.0.state.1.wait(g).unwrap();
        }
        if g.buf.is_empty() {
            return Ok(0);
        }
        let n = out.len().min(g.buf.len());
        out[..n].copy_from_slice(&g.buf[..n]);
        g.buf.drain(..n);
        Ok(n)
    }
}

fn send_dap_msg(w: &mut PipeWriter, json_body: &str) {
    let packet = format!("Content-Length: {}\r\n\r\n{}", json_body.len(), json_body);
    w.write_all(packet.as_bytes()).unwrap();
    w.flush().unwrap();
}

fn read_dap_msg(r: &mut BufReader<PipeReader>) -> String {
    let mut len = 0usize;
    loop {
        let mut line = String::new();
        let n = std::io::BufRead::read_line(r, &mut line).unwrap();
        assert!(n > 0, "unexpected EOF waiting for DAP packet");
        let t = line.trim_end_matches(['\r', '\n']);
        if t.is_empty() {
            break;
        }
        if let Some(rest) = t.strip_prefix("Content-Length:") {
            len = rest.trim().parse().unwrap();
        }
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).unwrap();
    String::from_utf8(buf).unwrap()
}

#[test]
fn nova_fmt_formats_cleanly_preserves_comments_and_validates_check() {
    let messy = "\
# Header comment
fn:ig add(x:ig,y:ig):
  z=x+y   # inline note
  return -z


class Boxed:
  val:ig=0
  init(self,v:ig):
    self.val=v

a,*rest=[1,2,3]
m={\"k\":1,\"n\":2}
if a>0 and m[\"k\"]==1:
  print(add(a,m[\"n\"]))
";

    let formatted = format_source(messy).expect("format should succeed");
    assert!(formatted.contains("# Header comment"));
    assert!(formatted.contains("# inline note"));
    assert!(formatted.contains("fn:ig add(x: ig, y: ig):"));
    assert!(formatted.contains("    z = x + y  # inline note"));
    assert!(formatted.contains("    return -z"));
    assert!(formatted.contains("a, *rest = [1, 2, 3]"));
    assert!(formatted.contains("m = {\"k\": 1, \"n\": 2}"));
    // Idempotent second pass
    assert_eq!(format_source(&formatted).unwrap(), formatted);

    // File check / write workflow
    let dir = temp_dir("fmt");
    let fpath = dir.join("sample.nv");
    fs::write(&fpath, messy).unwrap();
    assert!(format_file(&fpath, true).unwrap());
    assert!(!format_file(&fpath, false).is_err());
    assert!(!format_file(&fpath, true).unwrap());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn profiler_and_benchmark_runner_measure_functions_and_emit_json() {
    let src = "\
fn work(n: ig) -> ig:
    acc = 0
    for i in range(1 to n):
        acc += i
    return acc

fn driver() -> ig:
    return work(50) + work(30)

print(driver())
";
    let dir = temp_dir("prof");
    let mut out = Vec::new();
    let prof = run_source_profiled("prof_test.nv", src, dir.clone(), &mut out).unwrap();
    assert_eq!(String::from_utf8(out).unwrap().trim(), "1660");
    assert!(prof.total_stmts > 0);
    assert_eq!(prof.fn_stats.get("driver").map(|p| p.calls), Some(1));
    assert_eq!(prof.fn_stats.get("work").map(|p| p.calls), Some(2));
    let report = prof.format_report();
    assert!(report.contains("=== Nova Profiler Report ==="));
    assert!(report.contains("work"));
    assert!(report.contains("driver"));

    let bench_file = dir.join("bench_math.nv");
    fs::write(
        &bench_file,
        "\
fn bench_sum_small():
    s = 0
    for i in range(1 to 40):
        s += i

fn bench_sum_med():
    s = 0
    for i in range(1 to 120):
        s += i
",
    )
    .unwrap();

    let mut json_out = Vec::new();
    let opts = BenchOptions {
        iterations: 10,
        warmup: 2,
        json: true,
    };
    let cases = run_benchmarks_with_io(&bench_file, &opts, &mut json_out).unwrap();
    assert_eq!(cases.len(), 2);
    for c in &cases {
        assert!(c.min_us <= c.median_us && c.median_us <= c.max_us);
        assert!(c.ops_per_sec > 0.0);
    }
    let json_str = String::from_utf8(json_out).unwrap();
    assert!(parse_json(&json_str, None).is_ok());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dap_debugger_breakpoints_stepping_variables_and_eval() {
    let dir = temp_dir("dap");
    let prog_path = dir.join("debug_target.nv");
    fs::write(
        &prog_path,
        "\
fn compute(n: ig) -> ig:
    acc = n * 2
    acc += 5
    return acc

res = compute(7)
print(res)
",
    )
    .unwrap();
    let prog_json = prog_path.to_string_lossy().replace('\\', "\\\\");

    let c2s = SharedPipe::default();
    let s2c = SharedPipe::default();
    let mut client_write = PipeWriter(c2s.clone());
    let mut client_read = BufReader::new(PipeReader(s2c.clone()));
    let c2s_srv = c2s.clone();
    let s2c_srv = s2c.clone();

    let srv_handle = thread::spawn(move || {
        let mut srv_reader = BufReader::new(PipeReader(c2s_srv));
        let mut srv = DapServer::new(PipeWriter(s2c_srv.clone()));
        let code = srv.process_stream(&mut srv_reader);
        s2c_srv.close();
        code
    });

    send_dap_msg(
        &mut client_write,
        r#"{"seq":1,"type":"request","command":"initialize","arguments":{}}"#,
    );
    let init_resp = read_dap_msg(&mut client_read);
    assert!(init_resp.contains(r#""command":"initialize""#));
    let inited_evt = read_dap_msg(&mut client_read);
    assert!(inited_evt.contains(r#""event":"initialized""#));

    send_dap_msg(
        &mut client_write,
        &format!(
            r#"{{"seq":2,"type":"request","command":"launch","arguments":{{"program":"{}","stopOnEntry":false}}}}"#,
            prog_json
        ),
    );
    assert!(read_dap_msg(&mut client_read).contains(r#""command":"launch""#));

    // Break on line 3 (`acc += 5`) inside `compute`
    send_dap_msg(
        &mut client_write,
        &format!(
            r#"{{"seq":3,"type":"request","command":"setBreakpoints","arguments":{{"source":{{"path":"{}"}},"breakpoints":[{{"line":3}}]}}}}"#,
            prog_json
        ),
    );
    let bp_resp = read_dap_msg(&mut client_read);
    assert!(bp_resp.contains(r#""verified":true"#));

    send_dap_msg(
        &mut client_write,
        r#"{"seq":4,"type":"request","command":"configurationDone","arguments":{}}"#,
    );
    assert!(read_dap_msg(&mut client_read).contains(r#""command":"configurationDone""#));

    // Expect stopped at breakpoint
    let stopped = read_dap_msg(&mut client_read);
    assert!(stopped.contains(r#""event":"stopped""#) && stopped.contains(r#""breakpoint""#));

    // Inspect stackTrace -> scopes -> variables -> evaluate
    send_dap_msg(
        &mut client_write,
        r#"{"seq":5,"type":"request","command":"stackTrace","arguments":{"threadId":1}}"#,
    );
    let st = read_dap_msg(&mut client_read);
    assert!(st.contains(r#""name":"compute""#) && st.contains(r#""line":3"#));

    send_dap_msg(
        &mut client_write,
        r#"{"seq":6,"type":"request","command":"variables","arguments":{"variablesReference":11}}"#,
    );
    let vars = read_dap_msg(&mut client_read);
    assert!(vars.contains(r#""name":"acc""#) && vars.contains(r#""value":"14""#));

    send_dap_msg(
        &mut client_write,
        r#"{"seq":7,"type":"request","command":"evaluate","arguments":{"expression":"acc + 10","frameId":1}}"#,
    );
    let eval_resp = read_dap_msg(&mut client_read);
    assert!(eval_resp.contains(r#""result":"24""#));

    // Step next (to line 4: `return acc`, after `acc += 5`)
    send_dap_msg(
        &mut client_write,
        r#"{"seq":8,"type":"request","command":"next","arguments":{"threadId":1}}"#,
    );
    assert!(read_dap_msg(&mut client_read).contains(r#""command":"next""#));
    let step_stopped = read_dap_msg(&mut client_read);
    assert!(step_stopped.contains(r#""step""#));

    send_dap_msg(
        &mut client_write,
        r#"{"seq":9,"type":"request","command":"evaluate","arguments":{"expression":"acc","frameId":1}}"#,
    );
    let eval_after = read_dap_msg(&mut client_read);
    assert!(eval_after.contains(r#""result":"19""#));

    // Continue and finish
    send_dap_msg(
        &mut client_write,
        r#"{"seq":10,"type":"request","command":"continue","arguments":{"threadId":1}}"#,
    );
    assert!(read_dap_msg(&mut client_read).contains(r#""command":"continue""#));

    let mut saw_terminated = false;
    let mut saw_stdout_19 = false;
    for _ in 0..5 {
        let ev = read_dap_msg(&mut client_read);
        if ev.contains("19") && ev.contains(r#""event":"output""#) {
            saw_stdout_19 = true;
        }
        if ev.contains(r#""event":"terminated""#) {
            saw_terminated = true;
            break;
        }
    }
    assert!(saw_stdout_19);
    assert!(saw_terminated);

    send_dap_msg(
        &mut client_write,
        r#"{"seq":11,"type":"request","command":"disconnect","arguments":{}}"#,
    );
    assert!(read_dap_msg(&mut client_read).contains(r#""command":"disconnect""#));
    c2s.close();
    assert_eq!(srv_handle.join().unwrap(), 0);

    // Also test interactive CLI debugger (`ndb`)
    let mut cli_in = Cursor::new("b 3\nc\nvars\np acc + 1\nc\n");
    let mut cli_out = Vec::new();
    let code = run_cli_debugger_with_io(&prog_path, &mut cli_in, &mut cli_out);
    assert_eq!(code, 0);
    let cli_str = String::from_utf8(cli_out).unwrap();
    assert!(cli_str.contains("acc: ig = 14"));
    assert!(cli_str.contains("(ig) 15"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn nova_pkg_manifest_install_lockfile_imports_and_checks() {
    let root = temp_dir("pkg");
    let leaf_dir = root.join("leaf_pkg");
    let helper_dir = root.join("helper_pkg");
    let app_dir = root.join("my_app");

    // 1. Transitive leaf package
    pkg_init(&leaf_dir, Some("leaf_pkg")).unwrap();
    fs::write(
        leaf_dir.join("src").join("lib.nv"),
        "export fn base_val() -> ig:\n    return 30\n",
    )
    .unwrap();

    // 2. Direct dependency depending on leaf_pkg
    pkg_init(&helper_dir, Some("helper_pkg")).unwrap();
    fs::write(
        helper_dir.join("src").join("lib.nv"),
        "import leaf_pkg\n\nexport fn boosted(x: ig) -> ig:\n    return x + leaf_pkg.base_val()\n",
    )
    .unwrap();
    pkg_add(&helper_dir, "leaf_pkg", Some("../leaf_pkg"), Some("^0.1.0")).unwrap();

    // 3. App package depending on helper_pkg
    pkg_init(&app_dir, Some("my_app")).unwrap();
    let locked = pkg_add(
        &app_dir,
        "helper_pkg",
        Some("../helper_pkg"),
        Some("^0.1.0"),
    )
    .unwrap();
    assert_eq!(locked.len(), 2);
    assert!(app_dir.join("nova.lock").is_file());
    assert!(app_dir.join("nova_packages").join("helper_pkg").is_dir());
    assert!(app_dir.join("nova_packages").join("leaf_pkg").is_dir());

    fs::write(
        app_dir.join("src").join("main.nv"),
        "import helper_pkg\n\nprint(helper_pkg.boosted(12))\n",
    )
    .unwrap();

    let entry = pkg_entry_path(&app_dir).unwrap();
    check_file(&entry).expect("package entry should pass semantic checks");
    run_file(&entry).expect("package entry should execute cleanly");

    let list_out = pkg_list(&app_dir).unwrap();
    assert!(list_out.contains("my_app v0.1.0"));
    assert!(list_out.contains("helper_pkg (^0.1.0) -> v0.1.0 [installed sha256:"));

    // SemVer mismatch check
    let bad_ver = pkg_add(
        &app_dir,
        "helper_pkg",
        Some("../helper_pkg"),
        Some("^2.0.0"),
    );
    assert!(bad_ver.is_err());

    // Restore valid constraint and test clean removal
    pkg_add(
        &app_dir,
        "helper_pkg",
        Some("../helper_pkg"),
        Some("^0.1.0"),
    )
    .unwrap();
    assert!(pkg_remove(&app_dir, "helper_pkg").unwrap());
    assert!(!app_dir.join("nova_packages").join("helper_pkg").exists());
    assert_eq!(pkg_install(&app_dir).unwrap().len(), 0);

    let _ = fs::remove_dir_all(&root);
}
