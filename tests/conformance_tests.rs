use std::fs;
use std::process::Command;

use nova::{build_file, run_source_jit, run_source_with_output};

fn assert_conformance(name: &str, src: &str) {
    let mut interp_buf = Vec::new();
    run_source_with_output(name, src, &mut interp_buf).expect("interpreter execution failed");
    let interp_out = String::from_utf8(interp_buf).unwrap().replace("\r\n", "\n");

    let jit_out = run_source_jit(&format!("{}_jit.nv", name), src)
        .expect("Cranelift JIT execution failed")
        .replace("\r\n", "\n");
    assert_eq!(
        jit_out, interp_out,
        "JIT conformance mismatch on '{}'",
        name
    );

    let temp_dir = std::env::temp_dir().join("nova_aot_conformance");
    let _ = fs::create_dir_all(&temp_dir);
    let nv_path = temp_dir.join(format!("{}.nv", name));
    let exe_path = temp_dir.join(if cfg!(windows) {
        format!("{}.exe", name)
    } else {
        format!("{}.out", name)
    });
    fs::write(&nv_path, src).unwrap();

    let built = build_file(&nv_path, Some(&exe_path), false).expect("AOT build failed");
    let output = Command::new(&built)
        .output()
        .expect("failed to execute native binary");
    assert!(
        output.status.success(),
        "native binary failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let aot_out = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
    assert_eq!(aot_out, interp_out, "conformance mismatch on '{}'", name);

    let _ = fs::remove_file(&nv_path);
    let _ = fs::remove_file(&built);
}

#[test]
fn conformance_arithmetic_loops_and_recursion() {
    let src = r#"
fn:ig factorial(n: ig):
    if n <= 1:
        return 1
    return n * factorial(n - 1)

print(factorial(6))
print(10 / 2, 10 // 3, -7 // 2, -7 % 2)
print(null == null, null == 0, null == "")

count = 0
sum_val = 0
while count < 5:
    sum_val += count
    count += 1
print(sum_val)

total = 0
for i in range(1 to 6):
    if i == 3:
        skip
    total += i
print(total)
"#;
    assert_conformance("arith_loops_rec", src);
}

#[test]
fn conformance_collections_check_match_and_parallel_reductions() {
    let src = r#"
nums = [10, 20, 30, 40]
nums[0] = 15
print(nums[0], len(nums))
print(parallel.sum(nums), parallel.min(nums), parallel.max(nums))
print(parallel.count(nums, (x) => x >= 20))

for n in nums if n >= 20:
    print(n)

score = 82
check:
    score >= 90:
        print("A")
    score >= 75:
        print("B")
    else:
        print("C")

code = 2
match code:
    1:
        print("One")
    2:
        print("Two")
    _:
        print("Other")
"#;
    assert_conformance("collections_parallel", src);
}

#[test]
fn aot_traps_division_by_zero_and_emit_c() {
    let temp_dir = std::env::temp_dir().join("nova_aot_traps");
    let _ = fs::create_dir_all(&temp_dir);
    let nv_path = temp_dir.join("divzero.nv");
    let c_path = temp_dir.join("divzero.c");
    let exe_path = temp_dir.join(if cfg!(windows) {
        "divzero.exe"
    } else {
        "divzero.out"
    });
    fs::write(&nv_path, "print(10.0 / 0.0)\n").unwrap();

    let emitted = build_file(&nv_path, Some(&c_path), true).unwrap();
    let c_text = fs::read_to_string(&emitted).unwrap();
    assert!(c_text.contains("nv_div"));

    let built = build_file(&nv_path, Some(&exe_path), false).unwrap();
    let out = Command::new(&built).output().unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("DivisionError"));

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn conformance_oop_classes_inheritance_and_super() {
    let src = r#"
class Animal:
    kingdom = "Animalia"
    init(self, name: s):
        self.name = name
    fn speak(self):
        return self.name + " makes sound"

class Dog extends Animal:
    init(self, name: s, breed: s):
        super.init(name)
        self.breed = breed
    fn speak(self):
        return super.speak() + " (woof)"

class Cat extends Animal:
    fn speak(self):
        return self.name + " meows"

d = Dog("Rex", "Shepherd")
c = Cat("Misty")
print(Animal.kingdom, d.kingdom, d.breed)
pets = [d, c]
for p in pets:
    print(p.speak())
print(isinstance(d, Animal), isinstance(d, Dog), issubclass(Dog, Animal), type(d))
"#;
    assert_conformance("oop_inheritance_super", src);
}

#[test]
fn conformance_oop_properties_static_classmethod_and_frozen() {
    let src = r#"
class BankAccount:
    bank_name = "NovaBank"
    init(self, owner: s, initial: f):
        self.owner = owner
        self._bal = initial

    @property
    fn balance(self):
        return self._bal

    @setter
    fn balance(self, v: f):
        if v < 0.0:
            throw ValueError("negative balance")
        self._bal = v

    @staticmethod
    fn fee():
        return 2.5

    @classmethod
    fn info(cls):
        return cls.bank_name

frozen class Point:
    init(self, x: ig, y: ig):
        self.x = x
        self.y = y

acct = BankAccount("Ada", 100.0)
print(acct.balance, BankAccount.fee(), acct.fee(), BankAccount.info())
acct.balance += 50.0
print(acct.balance)

fn mutate_point(obj):
    obj.x = 10

p = Point(3, 4)
print(p.x, p.y)
try:
    mutate_point(p)
handle TypeError as e:
    print("caught frozen:", isinstance(e, "TypeError"))
"#;
    assert_conformance("oop_props_frozen", src);
}

#[test]
fn conformance_oop_special_methods_and_bound_methods() {
    let src = r#"
class Vec2:
    init(self, x: ig, y: ig):
        self.x = x
        self.y = y
    fn str(self):
        return "Vec2(" + str(self.x) + "," + str(self.y) + ")"
    fn eq(self, other):
        return self.x == other.x and self.y == other.y
    fn lt(self, other):
        return (self.x * self.x + self.y * self.y) < (other.x * other.x + other.y * other.y)
    fn len(self):
        return 2
    fn add_x(self, dx: ig):
        return self.x + dx

a = Vec2(3, 4)
b = Vec2(3, 4)
c = Vec2(6, 8)
print(a, str(a), len(a))
print(a == b, a != c, a < c, c < a)
bound_fn = a.add_x
ctor = Vec2
d = ctor(10, 20)
print(bound_fn(7), d.x, d.y)
"#;
    assert_conformance("oop_special_methods", src);
}

#[test]
fn conformance_exceptions_typed_finally_and_custom_errors() {
    let src = r#"
class AgeError extends ValueError:
    init(self, msg: s, age: ig):
        super.init(msg)
        self.age = age

fn:ig risky(x: ig):
    res: ig = 0
    try:
        if x == 0:
            res = 100 // x
        else:
            if x < 0:
                throw AgeError("too young", x)
            res = x * 2
    handle DivisionError as e:
        print("div:", e.message)
        res = -1
    finally:
        print("done:", x)
    return res

print(risky(5))
print(risky(0))

try:
    r = risky(-3)
handle AgeError as ae:
    print("custom:", ae.message, ae.age, isinstance(ae, "ValueError"))
finally:
    print("outer finally")

try:
    try:
        throw ValueError("inner")
    handle IndexError:
        print("wrong")
    finally:
        print("inner finally")
handle ValueError as ve:
    print("rethrow caught:", ve.message)
"#;
    assert_conformance("exceptions_custom", src);
}

#[test]
fn conformance_hybrid_auto_and_manual_memory() {
    let src = r#"
import mem

class Node:
    init(self, label: s):
        self.label = label

# 1. Weak ref + deterministic drop
n = Node("root")
w = Weak(n)
print("before:", w.is_alive(), w.get().label)
drop(n)
print("after:", w.is_alive(), w.get() == null, mem.is_alive(n))

# 2. Safe managed byte buffer
buf = mem.buffer(16)
buf.write_ig(0, 4242)
buf.write_f(8, 3.5)
print("buf:", buf.len(), buf.read_ig(0), buf.read_f(8))
buf.free()
print("buf valid:", buf.is_valid())

# 3. Scoped deterministic arena cleanup
dangling = null
arena sc:
    ab = sc.buffer(16)
    ab.write_ig(0, 99)
    print("in arena:", sc.is_active(), ab.read_ig(0), ab.is_valid())
    dangling = ab

print("after arena:", dangling.is_valid())
try:
    x = dangling.read_ig(0)
handle MemoryError as me:
    print("arena trap:", me.type)

# 4. Unsafe raw manual alloc / write / read / copy / free
unsafe:
    p1 = mem.alloc(16)
    p2 = mem.alloc(16)
    mem.write_ig(p1, 0, 777)
    mem.write_f(p1, 8, 2.5)
    mem.copy(p2, p1, 16)
    print("unsafe:", mem.read_ig(p2, 0), mem.read_f(p2, 8), mem.is_valid(p1))
    mem.free(p1)
    mem.free(p2)
    print("freed:", mem.is_valid(p1), mem.is_valid(p2))
"#;
    assert_conformance("hybrid_memory", src);
}
