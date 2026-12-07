use nova::{check_source, run_source_with_output};

fn run_capture(src: &str) -> Result<String, String> {
    let mut buf = Vec::new();
    run_source_with_output("test.nv", src, &mut buf)?;
    Ok(String::from_utf8(buf).unwrap().replace("\r\n", "\n"))
}

#[test]
fn hybrid_typing_inferred_vs_explicit() {
    let ok_src = r#"
age = 20
age = "Twenty"
print(age)
"#;
    assert_eq!(run_capture(ok_src).unwrap(), "Twenty\n");

    let bad_src = r#"
age: ig = 20
age = "Nova"
"#;
    let err = check_source("test.nv", bad_src).unwrap_err();
    assert!(err[0].message.contains("type mismatch"));
}

#[test]
fn constant_cannot_be_reassigned() {
    let src = r#"
cont age = 20
age = 30
"#;
    let err = check_source("test.nv", src).unwrap_err();
    assert!(err[0].message.contains("cannot reassign constant"));
}

#[test]
fn null_safety_and_strict_equality() {
    let bad = r#"
age: ig = null
"#;
    let err = check_source("test.nv", bad).unwrap_err();
    assert!(err[0]
        .message
        .contains("cannot assign 'null' to non-null type"));

    let ok = r#"
middle_name: s? = null
if middle_name != null:
    print(middle_name)
else:
    print("none")
print(null == null)
print(null == 0)
print(null == "")
print(null == false)
"#;
    assert_eq!(
        run_capture(ok).unwrap(),
        "none\ntrue\nfalse\nfalse\nfalse\n"
    );
}

#[test]
fn arithmetic_division_floor_and_traps() {
    let ok = r#"
print(10 / 3)
print(10 / 2)
print(10 // 3)
print(-7 // 2)
print(-7 % 2)
print(10 + 2.5)
print(2 ** 5)
"#;
    let out = run_capture(ok).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].starts_with("3.33333"));
    assert_eq!(lines[1], "5.0");
    assert_eq!(lines[2], "3");
    assert_eq!(lines[3], "-4");
    assert_eq!(lines[4], "1");
    assert_eq!(lines[5], "12.5");
    assert_eq!(lines[6], "32");

    let div_zero_int = run_capture("print(10 / 0)").unwrap_err();
    assert!(div_zero_int.contains("DivisionError"));

    let div_zero_float = run_capture("print(10.0 / 0.0)").unwrap_err();
    assert!(div_zero_float.contains("DivisionError"));

    let zero_over_zero = run_capture("print(0.0 / 0.0)").unwrap_err();
    assert!(zero_over_zero.contains("DivisionError"));

    let overflow = run_capture("x = 9223372036854775807\ny = x + 1").unwrap_err();
    assert!(overflow.contains("OverflowError"));
}

#[test]
fn control_flow_and_loops() {
    let src = r#"
marks = 75
if marks >= 90:
    print("A")
else if marks >= 70:
    print("B")
else:
    print("C")

for i in range(1 to 6):
    if i == 3:
        skip
    print(i)

nums = [5, 12, 8, 20]
for n in nums if n > 10:
    print(n)
"#;
    assert_eq!(run_capture(src).unwrap(), "B\n1\n2\n4\n5\n12\n20\n");
}

#[test]
fn functions_recursion_defaults_named_args_and_lexical_scope() {
    let src = r#"
fn:ig factorial(n:ig):
    if n <= 1:
        return 1
    return n * factorial(n - 1)

fn greet(name:s = "Guest"):
    print("Hello", name)

fn introduce(name:s, age:ig):
    print(name, age)

value = 100
fn calculate():
    value = 50
    print(value)

print(factorial(5))
greet()
greet("Raja")
introduce(age = 21, name = "Raja")
calculate()
print(value)
"#;
    assert_eq!(
        run_capture(src).unwrap(),
        "120\nHello Guest\nHello Raja\nRaja 21\n50\n100\n"
    );
}
