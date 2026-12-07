use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use nova::lsp::LspServer;
use nova::{check_source, check_source_in_dir, run_source_in_dir, run_source_with_output};

fn temp_test_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("nova_stage2_{}_{}", tag, nanos));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn enums_unit_valued_adt_methods_and_cross_module() {
    let dir = temp_test_dir("enums");
    fs::write(
        dir.join("shapes.nv"),
        r#"
export enum Shape:
    Circle(radius: f)
    Rect(w: f, h: f)
    Point

    fn area(self) -> f:
        match self:
            Shape.Circle(r):
                return 3.14 * r * r
            Shape.Rect(w, h):
                return w * h
            Shape.Point:
                return 0.0
"#,
    )
    .unwrap();

    let src = r#"
from shapes import Shape

enum Color:
    Red
    Green
    Blue

enum HttpCode:
    Ok = 200
    NotFound = 404

c: Color = Color.Red
assert(c == Color.Red and c != Color.Blue)
assert_eq(c.name, "Red")
assert_eq(c.ordinal, 0)
assert_eq(type(c), "Color")
assert(isinstance(c, Color))
assert_eq(len(Color.values()), 3)
assert_eq(Color.names(), ["Red", "Green", "Blue"])
assert_eq(Color.from_name("Green"), Color.Green)
assert_eq(HttpCode.Ok.value, 200)
assert_eq(HttpCode.from_value(404), HttpCode.NotFound)

# Unit enums are hashable for sets & maps
seen = {Color.Red, Color.Blue}
seen.add(Color.Red)
assert_eq(len(seen), 2)

# Cross-module ADT enum + methods + payload field access
circ: Shape = Shape.Circle(2.0)
assert_eq(circ.radius, 2.0)
assert_eq(circ.area(), 12.56)
assert_eq(Shape.Rect(3.0, 4.0).area(), 12.0)
assert_eq(Shape.Point.area(), 0.0)
print("enum ok")
"#;
    check_source_in_dir("main.nv", src, dir.clone()).unwrap();
    let mut out = Vec::new();
    run_source_in_dir("main.nv", src, dir.clone(), &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap().replace("\r\n", "\n"),
        "enum ok\n"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pattern_matching_guards_or_ranges_collections_and_types() {
    let src = r#"
enum Packet:
    Ping
    Data(kind: s, payload: list[ig])
    Pair(a: ig, b: ig)

fn classify(x) -> s:
    match x:
        0:
            return "zero"
        1 | 2 | 3:
            return "small"
        -5 to 0:
            return "neg_range"
        n: ig if n > 100:
            return "huge"
        Packet.Ping:
            return "ping"
        Packet.Pair(a, b) if a == b:
            return "equal_pair"
        Packet.Pair(a, b):
            return "pair:" + str(a + b)
        Packet.Data("nums", [first, *rest]):
            return "data:" + str(first) + ":" + str(len(rest))
        (0, y):
            return "y_axis:" + str(y)
        (a, b):
            return "tuple:" + str(a) + "," + str(b)
        txt: s:
            return "str:" + txt
        _: b:
            return "bool"
        other:
            return "other:" + str(other)

assert_eq(classify(0), "zero")
assert_eq(classify(2), "small")
assert_eq(classify(-3), "neg_range")
assert_eq(classify(250), "huge")
assert_eq(classify(Packet.Ping), "ping")
assert_eq(classify(Packet.Pair(7, 7)), "equal_pair")
assert_eq(classify(Packet.Pair(3, 5)), "pair:8")
assert_eq(classify(Packet.Data("nums", [10, 20, 30, 40])), "data:10:3")
assert_eq(classify((0, 9)), "y_axis:9")
assert_eq(classify((4, 5)), "tuple:4,5")
assert_eq(classify("nova"), "str:nova")
assert_eq(classify(true), "bool")
assert_eq(classify(42), "other:42")
print("match ok")
"#;
    check_source("match_test.nv", src).unwrap();
    let mut out = Vec::new();
    run_source_with_output("match_test.nv", src, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap().replace("\r\n", "\n"),
        "match ok\n"
    );
}

#[test]
fn destructuring_nested_rest_const_and_for_loops() {
    let src = r#"
(x, (y, z)) = (1, (2, 3))
assert_eq((x, y, z), (1, 2, 3))

[first, *mid, last] = [10, 20, 30, 40, 50]
assert_eq(first, 10)
assert_eq(mid, [20, 30, 40])
assert_eq(last, 50)

head, *_, tail = (100, 200, 300, 400)
assert_eq(head, 100)
assert_eq(tail, 400)

cont (ca, cb) = (7, 8)
assert_eq(ca + cb, 15)

totals = []
for idx, (a, b) in [(0, (2, 3)), (1, (4, 5))]:
    totals.add(idx * 100 + a + b)
assert_eq(totals, [5, 109])

rest_lens = []
for _, *rest in [[1, 2, 3], [9]]:
    rest_lens.add(len(rest))
assert_eq(rest_lens, [2, 0])
print("destruct ok")
"#;
    check_source("destruct_test.nv", src).unwrap();
    let mut out = Vec::new();
    run_source_with_output("destruct_test.nv", src, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap().replace("\r\n", "\n"),
        "destruct ok\n"
    );

    let const_reassign = r#"
cont (a, b) = (1, 2)
a = 99
"#;
    assert!(check_source("bad_const_destruct.nv", const_reassign).is_err());
}

#[test]
fn operator_overloading_arithmetic_unary_bitwise_index_call() {
    let src = r#"
class Vec2:
    x: f = 0.0
    y: f = 0.0

    init(self, x: f, y: f):
        self.x = x
        self.y = y

    fn add(self, other: Vec2) -> Vec2:
        return Vec2(self.x + other.x, self.y + other.y)

    fn sub(self, other: Vec2) -> Vec2:
        return Vec2(self.x - other.x, self.y - other.y)

    fn mul(self, scalar: f) -> Vec2:
        return Vec2(self.x * scalar, self.y * scalar)

    fn rmul(self, scalar: f) -> Vec2:
        return Vec2(self.x * scalar, self.y * scalar)

    fn neg(self) -> Vec2:
        return Vec2(-self.x, -self.y)

    fn eq(self, other: Vec2) -> b:
        return self.x == other.x and self.y == other.y

    fn getitem(self, idx: ig) -> f:
        if idx == 0:
            return self.x
        return self.y

    fn setitem(self, idx: ig, val: f):
        if idx == 0:
            self.x = val
        else:
            self.y = val

    fn call(self, k: f) -> f:
        return (self.x + self.y) * k

class Mask:
    bits: ig = 0
    init(self, bits: ig):
        self.bits = bits
    fn bitor(self, other: Mask) -> Mask:
        return Mask(self.bits + other.bits)
    fn eq(self, other: Mask) -> b:
        return self.bits == other.bits

v1: Vec2 = Vec2(1.0, 2.0)
v2: Vec2 = Vec2(3.0, 4.0)
v3: Vec2 = v1 + v2
assert_eq(v3, Vec2(4.0, 6.0))
assert_eq(v2 - v1, Vec2(2.0, 2.0))
assert_eq(v1 * 3.0, Vec2(3.0, 6.0))
assert_eq(2.0 * v1, Vec2(2.0, 4.0))
assert_eq(-v1, Vec2(-1.0, -2.0))

v3 += Vec2(1.0, 1.0)
assert_eq(v3[0], 5.0)
v3[1] = 10.0
assert_eq(v3[1], 10.0)
assert_eq(v1(5.0), 15.0)
assert_eq(Mask(2) | Mask(4), Mask(6))
print("ops ok")
"#;
    check_source("ops_test.nv", src).unwrap();
    let mut out = Vec::new();
    run_source_with_output("ops_test.nv", src, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap().replace("\r\n", "\n"),
        "ops ok\n"
    );
}

#[test]
fn custom_decorators_functions_factories_methods_and_classes() {
    let src = r#"
fn uppercase(func):
    fn wrapper(name: s):
        res = func(name)
        return res.upper()
    return wrapper

fn add_bang(times: ig):
    fn dec(func):
        fn wrapper(name: s):
            out = func(name)
            for _ in range(0 to times):
                out = out + "!"
            return out
        return wrapper
    return dec

@add_bang(2)
@uppercase
fn greet(name: s) -> s:
    return "hi " + name

assert_eq(greet("nova"), "HI NOVA!!")

fn attach_version(ver: s):
    fn cls_dec(cls):
        fn factory(x):
            obj = cls(x)
            return obj.val + ":" + ver
        return factory
    return cls_dec

@attach_version("v2")
class Service:
    val: s = ""
    init(self, v: s):
        self.val = v

assert_eq(Service("core"), "core:v2")

fn double_method(m):
    fn wrapped(self, x: ig) -> ig:
        return m(self, x) * 2
    return wrapped

class Calc:
    @double_method
    fn calc(self, x: ig) -> ig:
        return x + 5

c = Calc()
assert_eq(c.calc(10), 30)
print("decorators ok")
"#;
    check_source("decorators_test.nv", src).unwrap();
    let mut out = Vec::new();
    run_source_with_output("decorators_test.nv", src, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap().replace("\r\n", "\n"),
        "decorators ok\n"
    );
}

#[test]
fn generators_yield_lazy_infinite_streams_comprehensions_and_try_finally() {
    let src = r#"
fn naturals(start = 0):
    i = start
    while true:
        yield i
        i += 1

fn filter_even(seq):
    for item in seq:
        if item % 2 == 0:
            yield item

g = naturals(5)
assert_eq(next(g), 5)
assert_eq(g.next(), 6)

taken = []
for n in filter_even(naturals(1)):
    taken.add(n)
    if len(taken) >= 4:
        stop
assert_eq(taken, [2, 4, 6, 8])

fn squares(n: ig):
    for i in range(1 to n + 1):
        yield i * i

assert_eq(list(squares(4)), [1, 4, 9, 16])
assert_eq(sum(squares(4)), 30)
assert_eq(take x * 10 in squares(3), [10, 40, 90])

a, b, c = squares(3)
assert_eq((a, b, c), (1, 4, 9))

# Try/finally cleanup + StopIteration on exhaustion
log = []
fn managed():
    try:
        yield 10
        yield 20
    finally:
        log.add("closed")

mg = managed()
assert_eq(next(mg), 10)
assert_eq(next(mg), 20)
assert_eq(next(mg, -1), -1)
assert_eq(log, ["closed"])

exhausted = false
try:
    x = next(mg)
handle StopIteration:
    exhausted = true
assert(exhausted)
print("yield ok")
"#;
    check_source("yield_test.nv", src).unwrap();
    let mut out = Vec::new();
    run_source_with_output("yield_test.nv", src, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap().replace("\r\n", "\n"),
        "yield ok\n"
    );

    assert!(check_source("bad_yield_top.nv", "yield 1\n").is_err());
    assert!(check_source(
        "bad_yield_par.nv",
        "fn f():\n    par for i in 0 to 4:\n        yield i\n"
    )
    .is_err());
}

#[test]
fn stage2_lsp_enum_symbols_and_keywords() {
    let mut lsp = LspServer::new();
    let _ = lsp.handle_raw_message(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
    let uri = "file:///stage2.nv";
    let text = "enum Direction:\n    North\n    South\n\nfn count_up():\n    yield 1\n";
    let escaped =
        nova::modules::json::stringify_json(&nova::runtime::Value::S(text.to_string()), None)
            .unwrap();
    let did_open = format!(
        r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":"{}","languageId":"nova","version":1,"text":{}}}}}}}"#,
        uri, escaped
    );
    let (open_out, _) = lsp.handle_raw_message(&did_open);
    let diag_str = nova::modules::json::stringify_json(&open_out[0], None).unwrap();
    assert!(diag_str.contains(r#""diagnostics":[]"#));

    let sym_req = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"textDocument/documentSymbol","params":{{"textDocument":{{"uri":"{}"}}}}}}"#,
        uri
    );
    let (sym_out, _) = lsp.handle_raw_message(&sym_req);
    let sym_str = nova::modules::json::stringify_json(&sym_out[0], None).unwrap();
    assert!(sym_str.contains("Direction"));
    assert!(sym_str.contains("North"));
    assert!(sym_str.contains("South"));

    let comp_req = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"textDocument/completion","params":{{"textDocument":{{"uri":"{}"}},"position":{{"line":6,"character":0}}}}}}"#,
        uri
    );
    let (comp_out, _) = lsp.handle_raw_message(&comp_req);
    let comp_str = nova::modules::json::stringify_json(&comp_out[0], None).unwrap();
    assert!(comp_str.contains("enum"));
    assert!(comp_str.contains("yield"));
    assert!(comp_str.contains("next"));
}
