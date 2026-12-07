use nova::{check_source, run_source_with_output};

fn run_capture(src: &str) -> Result<String, String> {
    let mut buf = Vec::new();
    run_source_with_output("phase3.nv", src, &mut buf)?;
    Ok(String::from_utf8(buf).unwrap().replace("\r\n", "\n"))
}

#[test]
fn check_and_match_statements() {
    let src = r#"
age = 20
check:
    age >= 18:
        print("Adult")
    age < 18:
        print("Minor")
    else:
        print("Unknown")

value = 2
match value:
    1:
        print("One")
    2:
        print("Two")
    _:
        print("Other")
"#;
    assert_eq!(run_capture(src).unwrap(), "Adult\nTwo\n");

    let dup_match = r#"
x = 1
match x:
    1:
        print("a")
    1:
        print("b")
"#;
    let err = check_source("phase3.nv", dup_match).unwrap_err();
    assert!(err[0].message.contains("duplicate unreachable pattern"));
}

#[test]
fn list_mutations_sorting_slicing_and_cont() {
    let src = r#"
cont numbers = [10, 20, 30, 40, 50]
print(numbers[to 3])
print(numbers[3 to])
print(numbers[1 to 3])
print(numbers[::-1])

numbers[0] = 100
numbers.add(60)
numbers.expand([70, 80])
numbers.remove(20)
numbers.delete(1)
last = numbers.pop()
print(last)
print(sorted([3, 1, 2]))
print(dsorted([3, 1, 2]))
"#;
    assert_eq!(
        run_capture(src).unwrap(),
        "[10, 20, 30]\n[40, 50]\n[20, 30]\n[50, 40, 30, 20, 10]\n80\n[1, 2, 3]\n[3, 2, 1]\n"
    );

    let rebind_cont = r#"
cont numbers = [10, 20]
numbers = [30, 40]
"#;
    let err = check_source("phase3.nv", rebind_cont).unwrap_err();
    assert!(err[0].message.contains("cannot reassign constant"));

    let zero_step = run_capture("a = [1, 2, 3]\nprint(a[::0])").unwrap_err();
    assert!(zero_step.contains("ValueError"));
}

#[test]
fn tuples_and_multiple_return_unpacking() {
    let src = r#"
point = (10, 20)
single = (10,)
x, y = point
print(x, y, single[0])

fn:(s, f) get_details():
    return "Nova", 1.0

name, version = get_details()
print(name, version)
t = (1, 2, 1, 3)
print(t.count(1), t.index(2))
"#;
    assert_eq!(run_capture(src).unwrap(), "10 20 10\nNova 1.0\n2 1\n");
}

#[test]
fn sets_and_hashability() {
    let src = r#"
a = {1, 2, 3}
b = {3, 4, 5}
print(a | b)
print(a & b)
print(a - b)
print(a ^ b)
print(2 in a)
empty = set()
print(len(empty))
"#;
    assert_eq!(
        run_capture(src).unwrap(),
        "{1, 2, 3, 4, 5}\n{3}\n{1, 2}\n{1, 2, 4, 5}\ntrue\n0\n"
    );

    let unhashable = run_capture("s = {[1, 2]}").unwrap_err();
    assert!(unhashable.contains("TypeError"));
}

#[test]
fn maps_insertion_order_and_methods() {
    let src = r#"
user = {
    "name": "Raja",
    "age": 21
}
user["age"] = 22
user["city"] = "Vijayawada"
print(user["name"], user.get("missing", "N/A"))
print(user.is("city"), user.is("country"))
for k in user:
    print(k)
popped = user.pop("age")
print(popped, len(user))
"#;
    assert_eq!(
        run_capture(src).unwrap(),
        "Raja N/A\ntrue false\nname\nage\ncity\n22 2\n"
    );
}

#[test]
fn string_methods_and_nested_loops() {
    let src = r#"
text = "  Hello Nova  "
clean = text.trim()
print(clean.upper())
print(clean.lower())
print(clean.contains("Nova"), clean.starts_with("Hello"), clean.ends_with("Nova"))
print(clean.replace("Nova", "World"))
print(clean.split(" "))
print("42".to_ig() + 8, "3.5".to_f() + 1.5, len("abc"))

for i in range(3):
    for j in range(3):
        if j == 1:
            skip
        if j == 2:
            stop
        print(i, j)
"#;
    assert_eq!(
        run_capture(src).unwrap(),
        "HELLO NOVA\nhello nova\ntrue true true\nHello World\n[\"Hello\", \"Nova\"]\n50 5.0 3\n0 0\n1 0\n2 0\n"
    );
}
