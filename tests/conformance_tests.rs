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
fn conformance_enums_and_methods() {
    let src = r#"
enum HttpCode:
    Ok = 200
    NotFound = 404

enum Shape:
    Circle(radius: f)
    Rect(w: f, h: f)
    Empty

    fn:f area(self):
        match self:
            Shape.Circle(r):
                return 3.0 * r * r
            Shape.Rect(w, h):
                return w * h
            Shape.Empty:
                return 0.0

c = HttpCode.Ok
print(c.name, c.value, HttpCode.from_name("NotFound").value, HttpCode.from_value(200).name)
print(len(HttpCode.names()), len(HttpCode.values()))

s1 = Shape.Circle(2.0)
s2 = Shape.Rect(3.0, 4.0)
s3 = Shape.Empty
print(s1, s2, s3)
print(s1.area(), s2.area(), s3.area())
print(s1 == Shape.Circle(2.0), s1 == s2, s3 == Shape.Empty)
"#;
    assert_conformance("enums_and_methods", src);
}

#[test]
fn conformance_extended_match_and_destructuring() {
    let src = r#"
enum Msg:
    Num(x: ig)
    Pair(a: ig, b: ig)

fn:s inspect(val):
    match val:
        -5 to 0:
            return "neg-range"
        1 | 2 | 3:
            return "small-or"
        Msg.Num(n) if n > 10:
            return "big-enum:" + str(n)
        Msg.Pair(a, b):
            return "pair:" + str(a + b)
        [head, *mid, tail]:
            return "seq:" + str(head) + ":" + str(len(mid)) + ":" + str(tail)
        txt: s:
            return "str:" + txt
        other:
            return "other:" + str(other)

print(inspect(-3))
print(inspect(2))
print(inspect(Msg.Num(25)))
print(inspect(Msg.Num(4)))
print(inspect(Msg.Pair(6, 7)))
print(inspect([10, 20, 30, 40]))
print(inspect("hello"))

(a, (b, c)) = (1, (2, 3))
[first, *rest, last] = [10, 20, 30, 40, 50]
print(a, b, c, first, rest, last)

acc = 0
for (k, v) in [(1, 10), (2, 20), (3, 30)]:
    acc = acc + k * v
print("for-unpack:", acc)
"#;
    assert_conformance("match_and_destruct", src);
}

#[test]
fn conformance_operator_overloading() {
    let src = r#"
class Vec2:
    init(self, x: ig, y: ig):
        self.x = x
        self.y = y

    fn str(self):
        return "(" + str(self.x) + "," + str(self.y) + ")"

    fn add(self, other):
        if isinstance(other, Vec2):
            return Vec2(self.x + other.x, self.y + other.y)
        return Vec2(self.x + other, self.y + other)

    fn radd(self, lhs):
        return Vec2(lhs + self.x, lhs + self.y)

    fn sub(self, other):
        return Vec2(self.x - other.x, self.y - other.y)

    fn mul(self, k: ig):
        return Vec2(self.x * k, self.y * k)

    fn neg(self):
        return Vec2(-self.x, -self.y)

    fn eq(self, other):
        if not isinstance(other, Vec2):
            return false
        return self.x == other.x and self.y == other.y

    fn lt(self, other):
        return (self.x + self.y) < (other.x + other.y)

    fn le(self, other):
        return (self.x + self.y) <= (other.x + other.y)

    fn bitor(self, other):
        return Vec2(self.x + other.x, self.y + other.y)

    fn getitem(self, idx: ig):
        if idx == 0:
            return self.x
        return self.y

    fn setitem(self, idx: ig, val: ig):
        if idx == 0:
            self.x = val
        else:
            self.y = val

    fn call(self, scale: ig):
        return (self.x + self.y) * scale

    fn:b bool(self):
        return self.x != 0 or self.y != 0

v1 = Vec2(2, 3)
v2 = Vec2(4, 1)
print(v1 + v2, 10 + v1, v2 - v1, v1 * 3, -v1)
print(v1 == Vec2(2, 3), v1 == v2, v1 < Vec2(5, 5), v1 <= Vec2(2, 3))
print(Vec2(1, 2) | Vec2(4, 1))
v1[0] = 9
print(v1[0], v1[1], v1(10))
print(b(v1), b(Vec2(0, 0)))
if b(v1):
    print("truthy")
if not b(Vec2(0, 0)):
    print("falsy")
"#;
    assert_conformance("operator_overloading", src);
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
