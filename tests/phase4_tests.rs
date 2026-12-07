use std::fs;
use std::io::Cursor;

use nova::cli::run_repl_with_io;
use nova::{check_source, run_source_in_dir, run_source_with_output};

fn run_capture(src: &str) -> Result<String, String> {
    let mut buf = Vec::new();
    run_source_with_output("phase4.nv", src, &mut buf)?;
    Ok(String::from_utf8(buf).unwrap().replace("\r\n", "\n"))
}

#[test]
fn try_handle_finally_throw_and_propagation() {
    let src = r#"
fn calculate():
    return 10 / 0

fn process():
    return calculate()

try:
    process()
handle DivisionError as err:
    print(err.type, err.message)
finally:
    print("cleanup")

age = 15
try:
    if age < 18:
        throw ValueError("Age must be 18 or above")
handle RuntimeError:
    print("wrong")
handle ValueError as e:
    print(e.message)
"#;
    assert_eq!(
        run_capture(src).unwrap(),
        "DivisionError division by zero\ncleanup\nAge must be 18 or above\n"
    );
}

#[test]
fn error_rethrow_finally_on_return_and_validation() {
    let src = r#"
fn with_finally():
    try:
        return 42
    finally:
        print("finally ran")

print(with_finally())

try:
    try:
        throw ValueError("bad")
    handle ValueError as err:
        print("caught:", err.message)
        throw
handle Error as outer:
    print("rethrown:", outer.type, outer.message)
"#;
    assert_eq!(
        run_capture(src).unwrap(),
        "finally ran\n42\ncaught: bad\nrethrown: ValueError bad\n"
    );

    let bad_order = r#"
try:
    x = 1
handle:
    print("generic")
handle ValueError:
    print("unreachable")
"#;
    let err = check_source("phase4.nv", bad_order).unwrap_err();
    assert!(err[0].message.contains("must be the last handler"));

    let bare_throw_outside = "throw\n";
    let err2 = check_source("phase4.nv", bare_throw_outside).unwrap_err();
    assert!(err2[0].message.contains("inside a 'handle' block"));
}

#[test]
fn modules_exports_caching_and_circular_detection() {
    let temp = std::env::temp_dir().join("nova_phase4_modules_test");
    let _ = fs::remove_dir_all(&temp);
    fs::create_dir_all(temp.join("utilities")).unwrap();

    fs::write(
        temp.join("counter_mod.nv"),
        r#"
print("init counter_mod")
export cont VERSION = 1
export fn:ig add(a:ig, b:ig):
    return a + b
fn hidden():
    return 99
"#,
    )
    .unwrap();

    fs::write(
        temp.join("utilities/strings.nv"),
        r#"
export fn:s shout(text:s):
    return text.upper()
"#,
    )
    .unwrap();

    fs::write(temp.join("cyc_a.nv"), "import cyc_b\n").unwrap();
    fs::write(temp.join("cyc_b.nv"), "import cyc_a\n").unwrap();

    let main_src = r#"
import math
from math import sqrt as square_root
import counter_mod as cm
from counter_mod import add
from utilities.strings import shout

print(math.floor(3.9), square_root(25.0))
print(cm.VERSION, add(3, 4))
print(shout("nova"))
"#;
    let mut out = Vec::new();
    run_source_in_dir("main.nv", main_src, temp.clone(), &mut out).unwrap();
    let text = String::from_utf8(out).unwrap().replace("\r\n", "\n");
    // Notice "init counter_mod" prints ONLY ONCE despite both `import counter_mod` and `from counter_mod import add`
    assert_eq!(text, "init counter_mod\n3 5.0\n1 7\nNOVA\n");

    let mut cyc_out = Vec::new();
    let cyc_err =
        run_source_in_dir("cyc.nv", "import cyc_a\n", temp.clone(), &mut cyc_out).unwrap_err();
    assert!(cyc_err.contains("ImportError"));
    assert!(cyc_err.contains("circular import"));

    let _ = fs::remove_dir_all(&temp);
}

#[test]
fn lambdas_higher_order_functions_and_take_comprehensions() {
    let src = r#"
square = (x) => x * x
add = (a:ig, b:ig) => a + b
print(square(5), add(10, 20))

fn calculate(a:ig, b:ig, operation):
    return operation(a, b)

fn multiplier(value):
    return (x) => x * value

double = multiplier(2)
print(calculate(10, 20, (x, y) => x * y), double(10))

nums = [1, 2, 3, 4, 5]
print(map(nums, (x) => x * x))
print(filter(nums, (x) => x % 2 == 0))
print(reduce(nums, (acc, x) => acc + x, 0))
print(any(nums, (x) => x > 4), all(nums, (x) => x > 0))

squares = take x * x in range(1 to 6)
evens = take x in range(1 to 11) if x % 2 == 0
doubled_gt2 = take x * 2 in nums if x > 2
unique_squares = set(take x * x in range(1 to 6))
print(squares)
print(evens)
print(doubled_gt2)
print(len(unique_squares))
"#;
    assert_eq!(
        run_capture(src).unwrap(),
        "25 30\n200 20\n[1, 4, 9, 16, 25]\n[2, 4]\n15\ntrue true\n[1, 4, 9, 16, 25]\n[2, 4, 6, 8, 10]\n[6, 8, 10]\n5\n"
    );
}

#[test]
fn interactive_repl_session() {
    let input = b"x = 10\nfn double(n):\n    return n * 2\n\nbad syntax ???\ndouble(x)\nexit\n";
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run_repl_with_io(Cursor::new(&input[..]), &mut stdout, &mut stderr);
    assert_eq!(code, 0);
    let out_str = String::from_utf8(stdout).unwrap();
    let err_str = String::from_utf8(stderr).unwrap();
    assert!(out_str.contains("20"));
    assert!(err_str.contains("LexError") || err_str.contains("SyntaxError"));
}
