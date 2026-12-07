use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use nova::cli::run_test_suite_with_io;
use nova::{check_source, run_source_in_dir, run_source_with_output};

fn temp_test_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("nova_stdlib_{}_{}", tag, nanos));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn math_stdlib_constants_and_functions() {
    let src = "\
import math
from math import sqrt, gcd, lcm, sin, cos, round, abs

assert(math.pi > 3.14)
assert(math.tau > 6.28)
assert_eq(sqrt(16.0), 4.0)
assert_eq(math.power(2, 5), 32)
assert_eq(math.floor(3.9), 3)
assert_eq(math.ceil(3.1), 4)
assert_eq(round(3.6), 4)
assert_eq(abs(-7.5), 7.5)
assert_eq(gcd(24, 36), 12)
assert_eq(lcm(4, 6), 12)
assert(sin(0.0) == 0.0 and cos(0.0) == 1.0)
print(gcd(18, 12), lcm(3, 5))
";
    check_source("math_check.nv", src).unwrap();
    let mut out = Vec::new();
    run_source_with_output("math_check.nv", src, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap().replace("\r\n", "\n"),
        "6 15\n"
    );

    let bad = "\
import math
print(math.gcd(\"a\", \"b\"))
";
    assert!(check_source("bad_math.nv", bad).is_err());
}

#[test]
fn fs_stdlib_read_write_append_dirs_and_errors() {
    let dir = temp_test_dir("fs");
    let src = "\
import fs
from fs import read_file, write_file, append_file, exists

fs.mkdir(\"sub\")
assert(fs.is_dir(\"sub\"))
write_file(\"sub/hello.txt\", \"Hello\")
append_file(\"sub/hello.txt\", \" Nova!\")
assert(exists(\"sub/hello.txt\") and fs.is_file(\"sub/hello.txt\"))
text = read_file(\"sub/hello.txt\")
assert_eq(text, \"Hello Nova!\")
entries = fs.list_dir(\"sub\")
assert_eq(entries, [\"hello.txt\"])
fs.remove_file(\"sub/hello.txt\")
assert(not exists(\"sub/hello.txt\"))

caught = false
try:
    x = read_file(\"missing.txt\")
handle FileError as e:
    caught = true
assert(caught)
print(text)
";
    let mut out = Vec::new();
    run_source_in_dir("fs_test.nv", src, dir.clone(), &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap().replace("\r\n", "\n"),
        "Hello Nova!\n"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn json_stdlib_parse_stringify_roundtrip_and_oop() {
    let src = "\
import json
from json import parse, stringify

class User:
    init(self, name: s, active: b):
        self.name: s = name
        self.active: b = active
        self.private token: s = \"secret\"

payload = \"{\\\"name\\\":\\\"Asha\\\",\\\"scores\\\":[10,20,30],\\\"ok\\\":true,\\\"extra\\\":null}\"
data = parse(payload)
assert_eq(data[\"name\"], \"Asha\")
assert_eq(data[\"scores\"], [10, 20, 30])
assert_eq(data[\"ok\"], true)
assert(data[\"extra\"] == null)

u = User(\"Ravi\", true)
u_json = stringify(u)
parsed_user = parse(u_json)
assert_eq(parsed_user[\"name\"], \"Ravi\")
assert_eq(parsed_user[\"active\"], true)
assert(not parsed_user.is(\"token\"))

bad = false
try:
    x = parse(\"{invalid}\")
handle ValueError as e:
    bad = true
assert(bad)
print(u_json)
";
    check_source("json_check.nv", src).unwrap();
    let mut out = Vec::new();
    run_source_with_output("json_check.nv", src, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap().replace("\r\n", "\n"),
        "{\"active\":true,\"name\":\"Ravi\"}\n"
    );
}

#[test]
fn assert_and_nova_test_cli_runner() {
    let dir = temp_test_dir("cli_test");

    fs::write(
        dir.join("helper.nv"),
        "\
export fn :ig add(a: ig, b: ig):
    return a + b
",
    )
    .unwrap();

    fs::write(
        dir.join("math_ok_test.nv"),
        "\
from helper import add

shared = [10]

fn test_add():
    shared.add(5)
    assert_eq(add(shared[0], shared[1]), 15)

fn test_isolation():
    # shared resets cleanly because each test runs isolated
    assert_eq(len(shared), 1)
",
    )
    .unwrap();

    let mut ok_out = Vec::new();
    let ok_code = run_test_suite_with_io(&dir, &mut ok_out);
    let ok_text = String::from_utf8(ok_out).unwrap().replace("\r\n", "\n");
    assert_eq!(ok_code, 0, "unexpected failure:\n{}", ok_text);
    assert!(ok_text.contains("PASS"));
    assert!(ok_text.contains("2 passed, 0 failed (2 total)"));

    let fail_file = dir.join("failing_test.nv");
    fs::write(
        &fail_file,
        "\
fn test_fail():
    assert_eq(1 + 1, 3, \"math broken\")
",
    )
    .unwrap();

    let mut fail_out = Vec::new();
    let fail_code = run_test_suite_with_io(&fail_file, &mut fail_out);
    let fail_text = String::from_utf8(fail_out).unwrap().replace("\r\n", "\n");
    assert_eq!(fail_code, 1);
    assert!(fail_text.contains("FAIL"));
    assert!(fail_text.contains("AssertionError"));
    assert!(fail_text.contains("0 passed, 1 failed (1 total)"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn random_time_path_and_regex_stdlib() {
    let src = r#"
import random
import time
import path
import regex

# random
random.seed(12345)
r1 = random.randint(1, 100)
random.seed(12345)
r2 = random.randint(1, 100)
assert_eq(r1, r2)
assert(random.random() >= 0.0 and random.random() < 1.0)
assert(random.randrange(0, 10, 2) % 2 == 0)
items = [10, 20, 30, 40]
picked = random.choice(items)
assert(picked in items)
samp = random.sample(items, 2)
assert_eq(len(samp), 2)
random.shuffle(items)
assert_eq(len(items), 4)

# time
t0 = time.monotonic()
time.sleep_ms(10)
elapsed = time.elapsed_ms(t0)
assert(elapsed >= 0.0)
assert(time.now() > 1700000000.0)
assert(time.time_ms() > 0)
assert_eq(time.format_utc(0), "1970-01-01 00:00:00 UTC")

# path
joined = path.join("src", "modules", "mod.rs")
assert_eq(path.basename(joined), "mod.rs")
assert_eq(path.ext(joined), ".rs")
assert_eq(path.stem(joined), "mod")
assert_eq(path.basename(path.normalize("a/b/../c/file.nv")), "file.nv")
d_part, f_part = path.split("folder/demo.nv")
assert_eq(d_part, "folder")
assert_eq(f_part, "demo.nv")

# regex
assert(regex.is_match("^hello\\s+\\w+!$", "hello   nova!"))
assert_eq(regex.search("\\d+", "order #4829 ready"), "4829")
assert_eq(regex.find_all("\\d+", "a1 b22 c333"), ["1", "22", "333"])
assert_eq(regex.groups("(\\w+)=(\\d+)", "port=8080"), ["port", "8080"])
assert_eq(regex.replace("\\s+", "a   b\tc", "-"), "a-b-c")
assert_eq(regex.split(",\\s*", "x, y, z"), ["x", "y", "z"])
"#;
    check_source("stdlib_rtpr.nv", src).unwrap();
    let mut out = Vec::new();
    run_source_with_output("stdlib_rtpr.nv", src, &mut out).unwrap();
}

#[test]
fn sys_and_net_loopback_stdlib() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    // Spin up a tiny loopback HTTP/1.1 test server for net.http_get & net.http_post
    let http_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let http_port = http_listener.local_addr().unwrap().port();
    let http_srv = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut sock, _) = http_listener.accept().unwrap();
            let mut buf = [0_u8; 2048];
            let n = sock.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let body = if req.starts_with("POST ") {
                "posted-ok"
            } else {
                "hi nova"
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes());
        }
    });

    let src = format!(
        r#"
import sys
import net

assert(len(sys.platform()) > 0)
assert(len(sys.arch()) > 0)
assert(sys.pid() > 0)
assert(len(sys.cwd()) > 0)
sys.env_set("NOVA_TEST_KEY", "hello_nova")
assert(sys.env_has("NOVA_TEST_KEY"))
assert_eq(sys.env_get("NOVA_TEST_KEY", ""), "hello_nova")
assert_eq(sys.env_get("NOVA_MISSING_KEY_XYZ", "fallback"), "fallback")

u = net.parse_url("http://127.0.0.1:8080/health")
assert_eq(u["host"], "127.0.0.1")
assert_eq(u["port"], 8080)
assert_eq(u["path"], "/health")

# Loopback raw TCP listener + connect + accept + send + recv + close
listener = net.tcp_listen("127.0.0.1", 0)
tcp_port = net.listener_port(listener)
client = net.tcp_connect("127.0.0.1", tcp_port)
server_conn = net.tcp_accept(listener)
sent = net.tcp_send(client, "ping-nova")
assert_eq(sent, 9)
got = net.tcp_recv(server_conn, 64)
assert_eq(got, "ping-nova")
assert(net.close(client))
assert(net.close(server_conn))
assert(net.close(listener))

# HTTP/1.1 GET and POST against loopback server
r_get = net.http_get("http://127.0.0.1:{http_port}/ping")
assert_eq(r_get["status"], 200)
assert_eq(r_get["body"], "hi nova")

r_post = net.http_post("http://127.0.0.1:{http_port}/submit", "{{\"ok\":true}}")
assert_eq(r_post["status"], 200)
assert_eq(r_post["body"], "posted-ok")
print("net ok:", r_get["status"], r_get["body"], r_post["body"])
"#
    );
    check_source("stdlib_sys_net.nv", &src).unwrap();
    let mut out = Vec::new();
    run_source_with_output("stdlib_sys_net.nv", &src, &mut out).unwrap();
    http_srv.join().unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap().replace("\r\n", "\n"),
        "net ok: 200 hi nova posted-ok\n"
    );
}

#[test]
fn hybrid_memory_safety_checks_and_realloc_collect() {
    // 1. Static checker rejects raw mem ops outside `unsafe:`
    let bad_raw = "\
import mem
p = mem.alloc(16)
";
    assert!(check_source("bad_raw.nv", bad_raw).is_err());

    let bad_from_raw = "\
from mem import alloc, free
p = alloc(16)
";
    assert!(check_source("bad_from_raw.nv", bad_from_raw).is_err());

    // 2. Runtime traps double-free, use-after-free, out-of-bounds, and realloc invalidation
    let src = r#"
import mem

# Double free caught by try/handle MemoryError
unsafe:
    p = mem.alloc(8)
    mem.write_ig(p, 0, 123)
    p2 = mem.realloc(p, 24)
    assert(not mem.is_valid(p))
    assert_eq(mem.read_ig(p2, 0), 123)
    mem.free(p2)

    double_caught = false
    try:
        mem.free(p2)
    handle MemoryError:
        double_caught = true
    assert(double_caught)

# Out-of-bounds on managed buffer caught cleanly
b = mem.buffer(8)
b.write_u8(0, 255)
assert_eq(b.read_u8(0), 255)
oob = false
try:
    x = b.read_ig(4)
handle MemoryError:
    oob = true
assert(oob)
b.free()

# Telemetry and reclamation
reclaimed = mem.collect()
st = mem.stats()
assert(reclaimed >= 1)
assert(st["freed_allocs"] >= 2)
print("mem ok")
"#;
    check_source("mem_checks.nv", src).unwrap();
    let mut out = Vec::new();
    run_source_with_output("mem_checks.nv", src, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap().replace("\r\n", "\n"),
        "mem ok\n"
    );
}

#[test]
fn hash_encoding_and_datetime_stdlib() {
    let src = r#"
import hash
import encoding
import datetime
from hash import sha256, hmac_sha256, crc32
from encoding import base64_encode, base64_decode, hex_encode, hex_decode, url_encode, url_decode

# NIST SHA-256 test vector ("abc")
assert_eq(sha256("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
assert_eq(crc32("123456789"), 3421780262)
assert(hash.fnv1a("nova") != 0)
assert_eq(hash.fnv1a("nova"), hash.fnv1a("nova"))
# RFC 4231 HMAC-SHA256 vector 1 (key = 20 x 0x0b? Let's test standard ASCII key "Jefe" / "what do ya want for nothing?")
assert_eq(
    hmac_sha256("Jefe", "what do ya want for nothing?"),
    "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
)

# RFC 4648 Base64, Hex, URL percent-encoding
b64 = base64_encode("Many hands make light work.")
assert_eq(b64, "TWFueSBoYW5kcyBtYWtlIGxpZ2h0IHdvcmsu")
assert_eq(base64_decode(b64), "Many hands make light work.")
hx = hex_encode("Nova!")
assert_eq(hx, "4e6f766121")
assert_eq(hex_decode(hx), "Nova!")
enc_url = url_encode("hello world/a+b=1")
assert_eq(enc_url, "hello%20world%2Fa%2Bb%3D1")
assert_eq(url_decode(enc_url), "hello world/a+b=1")

# Datetime calendar operations (cleanly separated from time)
assert(datetime.is_leap_year(2024))
assert(not datetime.is_leap_year(1900))
assert_eq(datetime.days_in_month(2024, 2), 29)
d = datetime.make_date(2025, 12, 31)
assert_eq(datetime.format_iso(d), "2025-12-31T00:00:00Z")
next_day = datetime.add_days(d, 1)
assert_eq(datetime.format_iso(next_day), "2026-01-01T00:00:00Z")
assert_eq(datetime.diff_seconds(next_day, d), 86400)
parsed = datetime.parse_iso("2026-06-15T14:30:45Z")
assert_eq(parsed["year"], 2026)
assert_eq(parsed["month"], 6)
assert_eq(parsed["day"], 15)
assert_eq(parsed["hour"], 14)
assert_eq(parsed["minute"], 30)
assert_eq(parsed["second"], 45)
now_dt = datetime.now_utc()
assert(now_dt["year"] >= 2024)
print("hash_enc_dt ok")
"#;
    check_source("hash_enc_dt.nv", src).unwrap();
    let mut out = Vec::new();
    run_source_with_output("hash_enc_dt.nv", src, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap().replace("\r\n", "\n"),
        "hash_enc_dt ok\n"
    );
}

#[test]
fn csv_xml_and_compression_zip_gzip_stdlib() {
    let dir = temp_test_dir("csv_xml_zip");
    let src = r#"
import csv
import xml
import compression

# CSV parse + stringify (quoted commas & doubled quotes)
raw_csv = "name,role,note\nAlice,Admin,\"hello, world\"\nBob,User,\"said \"\"hi\"\"\"\n"
rows = csv.parse(raw_csv)
assert_eq(len(rows), 3)
assert_eq(rows[1][2], "hello, world")
assert_eq(rows[2][2], "said \"hi\"")

recs = csv.parse_maps(raw_csv)
assert_eq(recs[0]["name"], "Alice")
assert_eq(recs[1]["note"], "said \"hi\"")
re_csv = csv.stringify_maps(recs, ["name", "role", "note"])
assert_eq(len(csv.parse_maps(re_csv)), 2)

# XML parse + stringify + escape
raw_xml = "<catalog version=\"1.0\"><book id=\"b1\">Nova &amp; Rust</book><empty/></catalog>"
doc = xml.parse(raw_xml)
assert_eq(doc["tag"], "catalog")
assert_eq(doc["attrs"]["version"], "1.0")
assert_eq(doc["children"][0]["text"], "Nova & Rust")
assert_eq(doc["children"][1]["tag"], "empty")
rendered = xml.stringify(doc)
doc2 = xml.parse(rendered)
assert_eq(doc2["children"][0]["attrs"]["id"], "b1")
assert_eq(xml.escape("a < b & c > d"), "a &lt; b &amp; c &gt; d")
assert_eq(xml.unescape("a &lt; b &amp; c"), "a < b & c")

# Compression: CRC32, DEFLATE, gzip, and real .zip archive roundtrip
sample = "Nova programming language! Nova programming language! 1234567890"
assert_eq(compression.crc32("123456789"), 3421780262)
def_b64 = compression.deflate_b64(sample)
assert_eq(compression.inflate_b64(def_b64), sample)
gz_b64 = compression.gzip_compress(sample)
assert_eq(compression.gzip_decompress(gz_b64), sample)

compression.zip_write("bundle.zip", {
    "hello.txt": "Hello from Nova ZIP! Hello from Nova ZIP!",
    "sub/data.csv": re_csv
})
extracted = compression.zip_read("bundle.zip")
assert_eq(extracted["hello.txt"], "Hello from Nova ZIP! Hello from Nova ZIP!")
assert_eq(extracted["sub/data.csv"], re_csv)
print("csv_xml_zip ok")
"#;
    check_source("csv_xml_zip.nv", src).unwrap();
    let mut out = Vec::new();
    run_source_in_dir("csv_xml_zip.nv", src, dir.clone(), &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap().replace("\r\n", "\n"),
        "csv_xml_zip ok\n"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn process_env_dotenv_and_testing_stdlib() {
    let dir = temp_test_dir("proc_env_testing");
    fs::write(
        dir.join(".env"),
        "# comment\nNOVA_STAGE1_HOST=\"localhost\"\nNOVA_STAGE1_PORT=8080\nNOVA_STAGE1_FLAG=true\n",
    )
    .unwrap();

    let src = r#"
import env
import process
import testing

# .env loading + typed lookups + set/has/remove
loaded = env.load_dotenv()
assert_eq(loaded["NOVA_STAGE1_HOST"], "localhost")
assert(env.has("NOVA_STAGE1_PORT"))
assert_eq(env.get_ig("NOVA_STAGE1_PORT", 3000), 8080)
assert_eq(env.get_b("NOVA_STAGE1_FLAG", false), true)
assert_eq(env.get("NOVA_STAGE1_MISSING", "fallback"), "fallback")
env.set("NOVA_STAGE1_TEMP", "42")
assert_eq(env.get("NOVA_STAGE1_TEMP"), "42")
env.remove("NOVA_STAGE1_TEMP")
assert(not env.has("NOVA_STAGE1_TEMP"))

# Subprocess execution & PID
assert(process.pid() > 0)
res = process.shell("echo nova_proc_ok")
assert(res["ok"])
assert_eq(res["code"], 0)
assert(res["stdout"].contains("nova_proc_ok"))

# testing helpers including assert_throws with callable & message match
testing.assert_ne(10, 20)
testing.assert_true(2 + 2 == 4)
testing.assert_false(false)
testing.assert_approx(3.14159, 3.14160, 0.001)

fn boom():
    throw "kaboom happened"

msg = testing.assert_throws(boom, "kaboom")
assert(msg.contains("kaboom"))

threw_as_expected = false
try:
    testing.fail("deliberate")
handle AssertionError as e:
    threw_as_expected = e.message.contains("deliberate")
assert(threw_as_expected)
print("proc_env_testing ok")
"#;
    check_source("proc_env_testing.nv", src).unwrap();
    let mut out = Vec::new();
    run_source_in_dir("proc_env_testing.nv", src, dir.clone(), &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap().replace("\r\n", "\n"),
        "proc_env_testing ok\n"
    );
    let _ = fs::remove_dir_all(&dir);
}
