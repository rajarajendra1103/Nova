use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use nova::{
    build_file_with_target, check_source, run_source_jit, run_source_with_output, BuildTarget,
};

fn run_interp(src: &str) -> String {
    let mut out = Vec::new();
    run_source_with_output("test.nv", src, &mut out)
        .unwrap_or_else(|e| panic!("unexpected interpreter error:\n{}\n---\n{}", e, src));
    String::from_utf8(out).unwrap().replace("\r\n", "\n")
}

fn temp_test_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("nova_adv_{}_{}", tag, nanos));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn big_integers_and_overflow_literals() {
    let src = "\
huge = 999999999999999999999999999999
b2 = big(\"1000000000000000000000000000001\")
print(huge + b2)
print(1 + big(20))
print(b2 - huge)
print(big(2) ** 100)
print(big(-17) // big(5))
print(big(-17) % big(5))
print(abs(big(-42)))
";
    let out = run_interp(src);
    assert_eq!(
        out,
        "2000000000000000000000000000000\n21\n2\n1267650600228229401496703205376\n-4\n3\n42\n"
    );
}

#[test]
fn complex_numbers_and_single_char_type() {
    let src = "\
z1: cx = 3 + 4i
z2 = cx(1, -2)
print(z1 + z2)
print(z1 * z2)
print(z1.real, z1.imag)
print(abs(z1))
print((10 + 0i) / (2 + 0i))
ch: c = 'a'
ch2 = c(\"z\")
print(ch + ch2)
";
    let out = run_interp(src);
    assert_eq!(out, "4 + 2i\n11 - 2i\n3.0 4.0\n5.0\n5 + 0i\naz\n");

    let err = check_source("bad_c.nv", "ch: c = \"ab\"").unwrap_err();
    assert!(!err.is_empty());
}

#[test]
fn swap_deepcopy_grapheme_len_and_nested_take() {
    let src = "\
a = 10
b = 20
swap(a, b)
print(a, b)

orig = [[1, 2], [3, 4]]
cloned = deepcopy(orig)
cloned[0].add(99)
print(len(orig[0]), len(cloned[0]))

print(grapheme_len(\"e\u{0301}\"), grapheme_len(\"👨\u{200D}👩\u{200D}👧\"), grapheme_len(\"🇺🇸\"), grapheme_len(\"a\\r\\nb\"))

pairs = take x * 10 + y in [1, 2] for y in [3, 4] if x + y >= 5
print(pairs)

tri = take x + y in range(3) for y in range(x + 1)
print(tri)
";
    let out = run_interp(src);
    assert_eq!(
        out,
        "20 10\n2 3\n1 1 1 3\n[14, 23, 24]\n[0, 1, 2, 2, 3, 4]\n"
    );
}

#[test]
fn tail_call_optimization_deep_recursion() {
    let src = "\
fn :ig sum_tco(n: ig, acc: ig):
    if n <= 0:
        return acc
    return sum_tco(n - 1, acc + n)

fn :b is_even_tco(n: ig):
    if n == 0:
        return true
    return is_odd_tco(n - 1)

fn :b is_odd_tco(n: ig):
    if n == 0:
        return false
    return is_even_tco(n - 1)

print(sum_tco(20000, 0))
print(is_even_tco(5000))
print(is_odd_tco(5001))
";
    let out = run_interp(src);
    assert_eq!(out, "200010000\ntrue\ntrue\n");
}

#[test]
fn function_overloading_and_compile_time_rejection() {
    let src = "\
fn :s describe(x: ig):
    return \"int:\" + s(x)

fn :s describe(x: f):
    return \"float:\" + s(x)

fn :s describe(x: s, repeat: ig = 1):
    return \"str:\" + x + \"x\" + s(repeat)

print(describe(7))
print(describe(2.5))
print(describe(\"hi\"))
print(describe(\"hi\", 3))
";
    assert_eq!(run_interp(src), "int:7\nfloat:2.5\nstr:hix1\nstr:hix3\n");

    // Return-type-only distinction must be rejected
    let ret_only = "\
fn :ig f1(x: ig):
    return x
fn :s f1(x: ig):
    return s(x)
";
    assert!(check_source("ret_only.nv", ret_only).is_err());

    // Ambiguous call when a dynamic value could match multiple typed overloads
    let ambig = "\
fn :ig ov(x: ig):
    return x
fn :f ov(x: f):
    return x
fn get_dyn():
    return 1
d = get_dyn()
print(ov(d))
";
    assert!(check_source("ambig.nv", ambig).is_err());
}

#[test]
fn oop_classes_inheritance_and_custom_errors() {
    let src = "\
class Counter:
    value = 0
    fn init(self, start: ig):
        self.value = start
    fn :ig inc(self, delta: ig):
        self.value = self.value + delta
        return self.value

class CustomValidationError(ValueError):
    fn init(self, message: s):
        self.message = message

c1 = Counter(10)
print(c1.value, c1.inc(5))

try:
    throw CustomValidationError(\"bad payload\")
handle CustomValidationError as e:
    print(\"caught exact:\", e.type, e.message)

try:
    throw CustomValidationError(\"parent match\")
handle ValueError as e:
    print(\"caught parent:\", e.type, e.message)
";
    assert_eq!(
        run_interp(src),
        "10 15\ncaught exact: CustomValidationError bad payload\ncaught parent: CustomValidationError parent match\n"
    );
}

#[test]
fn async_await_spawn_channel_and_sync_stdlib() {
    let src = "\
async fn :ig double_async(x: ig):
    return x * 2

t = double_async(21)
print(await t)

ch = Channel[ig]()
m = Mutex(100)
a = Atomic(0)
sem = Semaphore(1)

fn worker(ch, m, a, sem, v: ig):
    sem.acquire()
    m.set(m.get() + v)
    a.fetch_add(v)
    send(ch, v * 10)
    sem.release()

t1 = spawn worker(ch, m, a, sem, 5)
t2 = spawn worker(ch, m, a, sem, 7)
await t1
await t2

r1 = receive(ch)
r2 = receive(ch)
print(r1 + r2, m.get(), a.load())
";
    assert_eq!(run_interp(src), "42\n120 112 12\n");

    // await inside a synchronous function must be rejected
    let bad_sync = "\
async fn :ig helper():
    return 1
fn :ig caller():
    return await helper()
";
    assert!(check_source("bad_await.nv", bad_sync).is_err());
}

#[test]
fn cranelift_jit_conformance_tests() {
    let programs = [
        "\
x = 10
y = 20
print(x + y * 2)
print(17 // 5, -17 // 5, -17 % 5)
print(7 / 2)
",
        "\
fn :ig fib(n: ig):
    if n <= 1:
        return n
    return fib(n - 1) + fib(n - 2)

acc = 0
for i in range(1 to 6):
    acc += i * i
print(fib(10), acc)
",
        "\
xs = [1, 2, 3, 4]
xs.add(5)
print(len(xs), xs[4], parallel.sum(xs))
",
    ];

    for (idx, src) in programs.iter().enumerate() {
        let interp_out = run_interp(src);
        let jit_out = run_source_jit(&format!("jit_{}.nv", idx), src)
            .unwrap_or_else(|e| panic!("JIT failed on case {}: {}", idx, e))
            .replace("\r\n", "\n");
        assert_eq!(
            jit_out, interp_out,
            "JIT/Interpreter mismatch on case {}",
            idx
        );
    }

    // Division by zero should trap cleanly in JIT without UB
    let err = run_source_jit("div0.nv", "print(10 / 0)").unwrap_err();
    assert!(err.contains("DivisionError"));
}

#[test]
fn wasm_target_and_mlir_emitter_outputs() {
    let dir = temp_test_dir("targets");
    let nv_path = dir.join("prog.nv");
    fs::write(
        &nv_path,
        "\
fn :ig add_two(a: ig, b: ig):
    return a + b

total = add_two(19, 23)
print(total)
",
    )
    .unwrap();

    let wasm_path = build_file_with_target(&nv_path, None, BuildTarget::Wasm).unwrap();
    let wasm = fs::read(&wasm_path).unwrap();
    assert_eq!(
        &wasm[0..8],
        &[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]
    );
    assert!(wasm
        .windows("wasi_snapshot_preview1".len())
        .any(|w| w == b"wasi_snapshot_preview1"));
    assert!(wasm.windows("_start".len()).any(|w| w == b"_start"));

    let mlir_path = build_file_with_target(&nv_path, None, BuildTarget::EmitMlir).unwrap();
    let mlir = fs::read_to_string(&mlir_path).unwrap();
    assert!(mlir.contains("module @nova_module"));
    assert!(mlir.contains("func.func @add_two"));
    assert!(mlir.contains("arith.addi"));
    assert!(mlir.contains("func.return"));

    let _ = fs::remove_dir_all(&dir);
}
