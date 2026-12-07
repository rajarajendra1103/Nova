use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use nova::{check_source, check_source_in_dir, run_source_in_dir, run_source_with_output};

fn run_ok(src: &str) -> String {
    if let Err(diags) = check_source("test.nv", src) {
        panic!("unexpected static check error:\n{:?}\n---\n{}", diags, src);
    }
    let mut out = Vec::new();
    run_source_with_output("test.nv", src, &mut out)
        .unwrap_or_else(|e| panic!("unexpected runtime error:\n{}\n---\n{}", e, src));
    String::from_utf8(out).unwrap().replace("\r\n", "\n")
}

fn check_err(src: &str) -> String {
    match check_source("test.nv", src) {
        Err(diags) => diags
            .iter()
            .map(|d| d.message.clone())
            .collect::<Vec<_>>()
            .join("\n"),
        Ok(_) => panic!("expected static check error, but succeeded:\n{}", src),
    }
}

fn runtime_err(src: &str) -> String {
    let mut out = Vec::new();
    match run_source_with_output("test.nv", src, &mut out) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("expected runtime error, but succeeded:\n{}", src),
    }
}

fn temp_test_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("nova_oop_{}_{}", tag, nanos));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn stage1_2_classes_init_shorthand_defaults_named_args_and_guards() {
    let src = "\
class Student:
    init(self, name: s, age: ig = 18):
        self.name: s = name
        self.age: ig = age
    fn info(self):
        return self.name + \":\" + str(self.age)

class Counter:
    count: ig = 0

s1 = Student(\"Asha\")
s2 = Student(age=21, name=\"Ravi\")
c = Counter()
print(s1.info())
print(s2.info())
print(c.count)
";
    assert_eq!(run_ok(src), "Asha:18\nRavi:21\n0\n");

    let bad_ret = "\
class Bad:
    init(self):
        return 42
";
    assert!(check_err(bad_ret).contains("cannot return a value"));

    let fail_init = "\
class Positive:
    init(self, x: ig):
        if x < 0:
            throw ValueError(\"negative\")
        self.x = x

ok = false
try:
    p = Positive(-1)
handle ValueError as e:
    ok = true
print(ok)
";
    assert_eq!(run_ok(fail_init), "true\n");
}

#[test]
fn stage3_4_class_attrs_shadowing_bound_methods_static_and_classmethod() {
    let src = "\
class Student:
    school: s = \"ABC School\"
    created: ig = 0

    init(self, name: s):
        self.name = name
        Student.created += 1

    @staticmethod
    fn is_adult(age: ig):
        return age >= 18

    @classmethod
    fn with_prefix(cls, name: s):
        return cls(\"Dr. \" + name)

    fn greet(self, prefix: s):
        return prefix + \" \" + self.name

    fn display(self):
        return self.name + \"@\" + self.school

s1 = Student(\"Neha\")
s2 = Student.with_prefix(\"Kiran\")
s1.school = \"XYZ Academy\"
print(s1.display())
print(s2.display())
Student.school = \"Global High\"
print(s2.display())
print(s1.display())
print(Student.created)
print(Student.is_adult(20), s1.is_adult(15))
op = s1.greet
print(op(\"Hello\"))
print(Student.display(s2))
";
    assert_eq!(
        run_ok(src),
        "Neha@XYZ Academy\nDr. Kiran@ABC School\nDr. Kiran@Global High\nNeha@XYZ Academy\n2\ntrue false\nHello Neha\nDr. Kiran@Global High\n"
    );
}

#[test]
fn stage5_encapsulation_access_control_and_properties() {
    let src = "\
class BankAccount:
    init(self, owner: s, initial: f):
        self.owner = owner
        self.private _balance: f = initial
        self.protected audit_code: s = \"AUD\"

    @property
    fn balance(self):
        return self._get_bal()

    @setter
    fn balance(self, value: f):
        if value < 0.0:
            throw ValueError(\"negative balance\")
        self._balance = value

    @property
    fn label(self):
        return \"Acct:\" + self.owner

    private fn _get_bal(self):
        return self._balance

    fn deposit(self, amount: f):
        self._balance += amount

class PremiumAccount extends BankAccount:
    fn code(self):
        return self.audit_code

acct = BankAccount(\"Maya\", 100.0)
acct.deposit(50.0)
print(acct.balance)
acct.balance = 225.0
print(acct.balance)
print(acct.label)
pa = PremiumAccount(\"Leo\", 300.0)
print(pa.code())
";
    assert_eq!(run_ok(src), "150.0\n225.0\nAcct:Maya\nAUD\n");

    // Private access blocked statically
    let priv_access = "\
class Box:
    init(self):
        self.private secret = 99
    private fn hide(self):
        return 1
b = Box()
print(b.secret)
";
    assert!(check_err(priv_access).contains("private"));

    // Read-only property cannot be assigned
    let ro_prop = "\
class Ro:
    init(self, v):
        self.v = v
    @property
    fn val(self):
        return self.v
r = Ro(5)
r.val = 10
";
    assert!(check_err(ro_prop).contains("read-only"));

    // Protected field blocked from outside
    let prot_outside = "\
class Base:
    init(self):
        self.protected x = 7
b = Base()
print(b.x)
";
    assert!(check_err(prot_outside).contains("protected"));
}

#[test]
fn stage6_7_inheritance_super_polymorphism_and_nested_classes() {
    let src = "\
class Animal:
    init(self, name: s):
        self.name = name
    fn :s speak(self):
        return self.name + \": ...\"

class Dog extends Animal:
    init(self, name: s, breed: s):
        super.init(name)
        self.breed = breed
    fn :s speak(self):
        return super.speak() + \" Woof\"

class University:
    class Department:
        init(self, title: s):
            self.title = title
        fn name(self):
            return self.title

a: Animal = Dog(\"Rex\", \"Husky\")
print(a.speak())
d = University.Department(\"CS\")
print(d.name())
";
    assert_eq!(run_ok(src), "Rex: ... Woof\nCS\n");
}

#[test]
fn stage8_9_abstract_interfaces_final_and_frozen() {
    let src = "\
interface Printable:
    fn show(self) -> s

interface Serializable:
    fn encode(self) -> s

abstract class Shape:
    @abstract
    fn area(self) -> f
    fn describe(self):
        return \"area=\" + str(self.area())

final class Circle extends Shape implements Printable, Serializable:
    init(self, r: f):
        self.r = r
    fn :f area(self):
        return 3.14 * self.r * self.r
    fn :s show(self):
        return \"Circle(\" + str(self.r) + \")\"
    fn :s encode(self):
        return \"json:circle\"

frozen class Point:
    init(self, x: ig, y: ig):
        self.x = x
        self.y = y

c = Circle(2.0)
p_iface: Printable = c
print(c.describe())
print(p_iface.show(), c.encode())
pt = Point(3, 4)
print(pt.x, pt.y)
";
    assert_eq!(run_ok(src), "area=12.56\nCircle(2.0) json:circle\n3 4\n");

    // Cannot instantiate abstract class
    let abs_inst = "\
abstract class Base:
    @abstract
    fn go(self)
b = Base()
";
    assert!(check_err(abs_inst).contains("abstract"));

    // Must implement interface method
    let missing_iface = "\
interface Runner:
    fn run(self) -> ig
class Bad implements Runner:
    pass
";
    assert!(check_err(missing_iface).contains("Runner.run"));

    // Cannot subclass final class
    let sub_final = "\
final class Sealed:
    pass
class Sub extends Sealed:
    pass
";
    assert!(check_err(sub_final).contains("final"));

    // Frozen class cannot mutate outside init
    let mutate_frozen = "\
frozen class Config:
    init(self, port: ig):
        self.port = port
c = Config(8080)
c.port = 9090
";
    assert!(check_err(mutate_frozen).contains("frozen"));
    assert!(runtime_err(mutate_frozen).contains("frozen"));
}

#[test]
fn stage10_special_methods_without_dunders() {
    let src = "\
class BoxIter:
    init(self, items):
        self.items = items
        self.idx = 0
    fn next(self):
        if self.idx >= len(self.items):
            throw StopIteration(\"done\")
        v = self.items[self.idx]
        self.idx += 1
        return v

class Bag:
    init(self, items, tag: ig):
        self.items = items
        self.tag = tag
    fn str(self):
        return \"Bag(\" + str(len(self.items)) + \")\"
    fn repr(self):
        return \"Bag#\" + str(self.tag)
    fn eq(self, other):
        return self.tag == other.tag
    fn lt(self, other):
        return self.tag < other.tag
    fn gt(self, other):
        return self.tag > other.tag
    fn len(self):
        return len(self.items)
    fn contains(self, x):
        return x in self.items
    fn iter(self):
        return BoxIter(self.items)
    fn hash(self):
        return self.tag * 31

b1 = Bag([1, 2, 3], 10)
b2 = Bag([9], 10)
b3 = Bag([4, 5], 20)
print(b1)
print(repr(b1))
print(b1 == b2, b1 is b2)
print(b1 < b3, b3 > b1)
print(len(b1), 2 in b1, 99 in b1)
print(hash(b1))
acc = []
for x in b1:
    acc.add(x * 10)
print(acc)
s = set([b1, b2, b3])
print(len(s))
";
    assert_eq!(
        run_ok(src),
        "Bag(3)\nBag#10\ntrue false\ntrue true\n3 true false\n310\n[10, 20, 30]\n2\n"
    );
}

#[test]
fn stage11_reflection_and_copy() {
    let src = "\
class Base:
    init(self):
        self.private hidden = 123
        self.a = 10

class Child extends Base:
    init(self):
        super.init()
        self.b = 20

c = Child()
print(type(c))
print(isinstance(c, Child), isinstance(c, Base))
print(issubclass(Child, Base))
print(hasattr(c, \"a\"), hasattr(c, \"hidden\"))
print(getattr(c, \"a\"), getattr(c, \"missing\", 99))
setattr(c, \"z\", 55)
print(c.z)
delattr(c, \"z\")
print(hasattr(c, \"z\"))
print(\"hidden\" in dir(c), \"a\" in dir(c))
";
    assert_eq!(
        run_ok(src),
        "Child\ntrue true\ntrue\ntrue false\n10 99\n55\nfalse\nfalse true\n"
    );
}

#[test]
fn stage12_13_14_modules_collections_and_custom_errors() {
    let dir = temp_test_dir("modules_err");
    let animal_nv = dir.join("animal.nv");
    let main_nv = dir.join("main.nv");

    fs::write(
        &animal_nv,
        "\
export class Animal:
    init(self, name: s):
        self.name = name
    fn speak(self):
        return self.name
",
    )
    .unwrap();

    let main_src = "\
from animal import Animal

class Dog extends Animal:
    init(self, name: s):
        super.init(name)
    fn speak(self):
        return super.speak() + \"!\"

class AgeError extends ValueError:
    init(self, msg: s, age: ig):
        super.init(msg)
        self.age = age

pack: list[Animal] = [Dog(\"Max\"), Dog(\"Luna\")]
for a in pack:
    print(a.speak())

try:
    throw AgeError(\"too young\", 12)
handle AgeError as e:
    print(e.message, e.age)
";
    fs::write(&main_nv, main_src).unwrap();

    let mut out = Vec::new();
    run_source_in_dir("main.nv", main_src, dir.clone(), &mut out).unwrap();
    let stdout = String::from_utf8(out).unwrap().replace("\r\n", "\n");
    assert_eq!(stdout, "Max!\nLuna!\ntoo young 12\n");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stage10_11_copy_final_fn_and_collection_integration() {
    let src = "\
class Score:
    init(self, name: s, pts: ig, tags):
        self.name = name
        self.pts = pts
        self.tags = tags
    fn str(self):
        return self.name + \":\" + str(self.pts)
    fn lt(self, other):
        return self.pts < other.pts
    fn gt(self, other):
        return self.pts > other.pts
    fn eq(self, other):
        return self.pts == other.pts

s1 = Score(\"A\", 30, [1, 2])
s2 = Score(\"B\", 10, [3])
s3 = Score(\"C\", 20, [4])

ordered = sorted([s1, s2, s3])
print(ordered)
print(min([s1, s2, s3]), max([s1, s2, s3]))
names = map(ordered, (o) => o.name)
top = filter(ordered, (o) => o.pts >= 20)
print(names, len(top))

sh = s1.copy()
sh.tags.add(99)
print(len(s1.tags))

dp = deepcopy(s2)
dp.tags.add(88)
print(len(s2.tags), len(dp.tags))
";
    assert_eq!(
        run_ok(src),
        "[B:10, C:20, A:30]\nB:10 A:30\n[\"B\", \"C\", \"A\"] 2\n3\n1 2\n"
    );

    let override_final = "\
class Base:
    final fn lock(self):
        return 1
class Sub extends Base:
    fn lock(self):
        return 2
";
    assert!(check_err(override_final).contains("final"));
}

#[test]
fn stage15_generics_classes_functions_and_type_checking() {
    let src = "\
class Box[T]:
    init(self, value: T):
        self.value: T = value
    fn :T get(self):
        return self.value
    fn set(self, v: T):
        self.value = v

class Pair[K, V]:
    init(self, key: K, val: V):
        self.key: K = key
        self.val: V = val
    fn :K first(self):
        return self.key
    fn :V second(self):
        return self.val

class IntBox extends Box[ig]:
    init(self, n: ig):
        super.init(n)
    fn :ig doubled(self):
        return self.get() * 2

fn :T identity[T](x: T):
    return x

fn :T pick_first[T](items: list[T]):
    return items[0]

b1: Box[ig] = Box[ig](42)
b2 = Box[s](\"hello\")
p = Pair[s, ig](\"age\", 25)
ib = IntBox(7)
inferred = Box(\"auto\")
n: ig = b1.get()
s_val: s = b2.get()
print(n, s_val, type(b1), isinstance(b1, Box))
b1.set(99)
print(b1.get(), b1.value)
print(p.first(), p.second())
print(ib.doubled(), inferred.get())
print(identity[ig](10), identity(\"ok\"), pick_first([100, 200]))
";
    assert_eq!(
        run_ok(src),
        "42 hello Box[ig] true\n99 99\nage 25\n14 auto\n10 ok 100\n"
    );

    // Generic constructor arg mismatch caught statically
    let bad_ctor = "\
class Box[T]:
    init(self, value: T):
        self.value: T = value
b = Box[ig](\"wrong\")
";
    assert!(check_err(bad_ctor).contains("type mismatch"));

    // Generic method return / param mismatch caught statically
    let bad_method = "\
class Box[T]:
    init(self, value: T):
        self.value: T = value
    fn :T get(self):
        return self.value
b = Box[ig](5)
wrong: s = b.get()
";
    assert!(check_err(bad_method).contains("type mismatch"));

    // Generic variable assignment mismatch caught statically & at runtime
    let bad_assign = "\
class Box[T]:
    init(self, value: T):
        self.value: T = value
b: Box[s] = Box[ig](123)
";
    assert!(check_err(bad_assign).contains("type mismatch"));
    assert!(runtime_err(bad_assign).contains("TypeError"));

    // Wrong generic type argument count rejected statically
    let wrong_arity = "\
class Box[T]:
    init(self, value: T):
        self.value: T = value
b = Box[ig, s](1)
";
    assert!(check_err(wrong_arity).contains("expects 1 type argument"));
}

#[test]
fn stage16_cross_module_static_checks_oop_and_generics() {
    let dir = temp_test_dir("cross_mod_sema");

    fs::write(
        dir.join("models.nv"),
        "\
export final class Sealed:
    pass

export class Account:
    init(self, owner: s, bal: f):
        self.owner: s = owner
        self.bal: f = bal
        self.private secret: ig = 77
        self.protected tier: s = \"gold\"
    fn :f balance(self):
        return self.bal

export class Box[T]:
    init(self, item: T):
        self.item: T = item
    fn :T get(self):
        return self.item
",
    )
    .unwrap();

    // Valid cross-module generic + protected access in subclass passes static check
    let valid_main = "\
import models
from models import Account, Box

class VipAccount extends Account:
    init(self, owner: s):
        super.init(owner, 0.0)
    fn :s get_tier(self):
        return self.tier

v = VipAccount(\"Neha\")
b: Box[ig] = models.Box[ig](55)
print(v.get_tier(), b.get())
";
    check_source_in_dir("main.nv", valid_main, dir.clone())
        .unwrap_or_else(|e| panic!("unexpected cross-module check error: {:?}", e));

    let mut out = Vec::new();
    run_source_in_dir("main.nv", valid_main, dir.clone(), &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap().replace("\r\n", "\n"),
        "gold 55\n"
    );

    // Non-exported symbol caught by check_source_in_dir before running
    let bad_export = "from models import DoesNotExist\n";
    let err1 = check_source_in_dir("bad1.nv", bad_export, dir.clone()).unwrap_err();
    assert!(err1.iter().any(|d| d.message.contains("does not export")));

    // Extending final class from another module caught statically
    let extend_final = "\
from models import Sealed
class Bad extends Sealed:
    pass
";
    let err2 = check_source_in_dir("bad2.nv", extend_final, dir.clone()).unwrap_err();
    assert!(err2.iter().any(|d| d.message.contains("final class")));

    // Accessing private field of imported class caught statically
    let priv_field = "\
from models import Account
a = Account(\"Sam\", 1.0)
print(a.secret)
";
    let err3 = check_source_in_dir("bad3.nv", priv_field, dir.clone()).unwrap_err();
    assert!(err3.iter().any(|d| d.message.contains("private")));

    // Imported generic class type mismatch caught statically
    let bad_gen = "\
from models import Box
b = Box[ig](10)
x: s = b.get()
";
    let err4 = check_source_in_dir("bad4.nv", bad_gen, dir.clone()).unwrap_err();
    assert!(err4.iter().any(|d| d.message.contains("type mismatch")));

    let _ = fs::remove_dir_all(&dir);
}
