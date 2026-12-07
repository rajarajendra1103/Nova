use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{types, AbiParam, InstBuilder, StackSlotData, StackSlotKind};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{default_libcall_names, FuncId, Linkage, Module};

use crate::ast::{BinaryOp, TypeExpr, UnaryOp, Visibility};
use crate::interp::eval_method_call;
use crate::nir::{
    BlockId, NirClassMeta, NirCollectionKind, NirConst, NirFunction, NirModule, NirOp,
    NirParallelOp, Terminator, ValueId,
};
use crate::runtime::bigint::BigInt;
use crate::runtime::parallel::{parallel_minmax, parallel_sum, SyncValue};
use crate::runtime::{
    add_values, cmp_values, compute_slice_indices, div_values, floor_div_values, map_set_entry,
    mod_values, mul_values, pow_values, set_insert_unique, sub_values, BoundMethodDef, ClassDef,
    Env, FieldSlot, FnBody, FunctionDef, InstanceObj, MethodMeta, PropertyDef, RuntimeError,
    RuntimeErrorKind, Value,
};

struct JitRtState {
    vals: Vec<Value>,
    stdout: Vec<u8>,
    error: Option<RuntimeError>,
    last_caught: Option<RuntimeError>,
    globals: HashMap<String, i64>,
    fn_ptrs: HashMap<String, (*const u8, usize)>,
    classes: HashMap<String, Rc<ClassDef>>,
}

impl JitRtState {
    fn new(
        fn_ptrs: HashMap<String, (*const u8, usize)>,
        classes: HashMap<String, Rc<ClassDef>>,
    ) -> Self {
        Self {
            vals: vec![Value::Void, Value::Null],
            stdout: Vec::new(),
            error: None,
            last_caught: None,
            globals: HashMap::new(),
            fn_ptrs,
            classes,
        }
    }

    fn alloc(&mut self, v: Value) -> i64 {
        let id = self.vals.len() as i64;
        self.vals.push(v);
        id
    }

    fn get(&self, handle: i64) -> Value {
        self.vals
            .get(handle as usize)
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn set_err(&mut self, err: RuntimeError) -> i64 {
        if self.error.is_none() {
            self.error = Some(err);
        }
        0
    }
}

fn make_jit_fn_stub(full_name: String, owner_class: Option<String>) -> Rc<FunctionDef> {
    Rc::new(FunctionDef {
        name: full_name,
        type_params: Vec::new(),
        params: Vec::new(),
        return_type: None,
        body: FnBody::Block(Vec::new()),
        closure_env: Env::new(None),
        is_async: false,
        owner_class,
    })
}

fn build_jit_classes(metas: &[NirClassMeta]) -> HashMap<String, Rc<ClassDef>> {
    let mut classes: HashMap<String, Rc<ClassDef>> = HashMap::new();
    for m in metas {
        let parent_class = m.parent.as_ref().and_then(|p| classes.get(p).cloned());
        let mut methods = HashMap::new();
        let mut method_meta = HashMap::new();
        for (mname, full_fn) in &m.methods {
            methods.insert(
                mname.clone(),
                make_jit_fn_stub(full_fn.clone(), Some(m.name.clone())),
            );
            method_meta.insert(
                mname.clone(),
                MethodMeta {
                    visibility: Visibility::Public,
                    is_static: m.static_methods.contains(mname),
                    is_classmethod: m.class_methods.contains(mname),
                    is_final: false,
                    is_abstract: false,
                    declaring_class: m.name.clone(),
                },
            );
        }
        let mut properties = HashMap::new();
        for (pname, (g_opt, s_opt)) in &m.properties {
            properties.insert(
                pname.clone(),
                PropertyDef {
                    getter: g_opt
                        .as_ref()
                        .map(|f| make_jit_fn_stub(f.clone(), Some(m.name.clone()))),
                    setter: s_opt
                        .as_ref()
                        .map(|f| make_jit_fn_stub(f.clone(), Some(m.name.clone()))),
                    visibility: Visibility::Public,
                    declaring_class: m.name.clone(),
                },
            );
        }
        let base_error_kind = m
            .base_error_kind
            .as_deref()
            .and_then(RuntimeErrorKind::from_name);
        let cls = Rc::new(ClassDef {
            name: m.name.clone(),
            type_params: Vec::new(),
            parent_name: m.parent.clone(),
            parent_type_args: Vec::new(),
            parent_class,
            hierarchy: m.hierarchy.clone(),
            interfaces: m.interfaces.clone(),
            is_abstract: m.is_abstract,
            is_final: false,
            is_frozen: m.is_frozen,
            base_error_kind,
            field_defaults: Vec::new(),
            class_attrs: RefCell::new(HashMap::new()),
            methods,
            method_meta,
            overloads: HashMap::new(),
            abstract_methods: HashSet::new(),
            final_methods: HashSet::new(),
            properties,
            nested_classes: HashMap::new(),
            def_env: Env::new(None),
        });
        classes.insert(m.name.clone(), cls);
    }
    classes
}

thread_local! {
    static JIT_RT: RefCell<Option<JitRtState>> = const { RefCell::new(None) };
}

fn with_rt<F: FnOnce(&mut JitRtState) -> i64>(f: F) -> i64 {
    JIT_RT.with(|cell| {
        let mut guard = cell.borrow_mut();
        let rt = guard.as_mut().expect("JIT runtime initialized");
        if rt.error.is_some() {
            return 0;
        }
        f(rt)
    })
}

extern "C" fn nv_jit_const_int(n: i64) -> i64 {
    with_rt(|rt| rt.alloc(Value::Ig(n)))
}

extern "C" fn nv_jit_const_float(bits: u64) -> i64 {
    with_rt(|rt| rt.alloc(Value::F(f64::from_bits(bits))))
}

extern "C" fn nv_jit_const_bool(b: i64) -> i64 {
    with_rt(|rt| rt.alloc(Value::B(b != 0)))
}

extern "C" fn nv_jit_const_null() -> i64 {
    1
}

extern "C" fn nv_jit_const_str(ptr: *const u8, len: usize) -> i64 {
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    let text = std::str::from_utf8(bytes).unwrap_or_default().to_string();
    with_rt(|rt| rt.alloc(Value::S(text)))
}

fn lookup_instance_method(h: i64, mname: &str) -> Option<String> {
    JIT_RT.with(|cell| {
        let guard = cell.borrow();
        let rt = guard.as_ref().expect("JIT runtime initialized");
        if rt.error.is_some() {
            return None;
        }
        if let Value::Instance(inst) = rt.get(h) {
            inst.borrow()
                .class_def
                .methods
                .get(mname)
                .map(|f| f.name.clone())
        } else {
            None
        }
    })
}

extern "C" fn nv_jit_unary(op_code: i64, operand: i64) -> i64 {
    if op_code == 0 {
        if let Some(fn_name) = lookup_instance_method(operand, "neg") {
            return call_jit_named(&fn_name, &[operand]);
        }
    }
    with_rt(|rt| {
        let v = rt.get(operand);
        match op_code {
            0 => match v {
                Value::Ig(n) => match n.checked_neg() {
                    Some(r) => rt.alloc(Value::Ig(r)),
                    None => rt.set_err(RuntimeError::new(
                        RuntimeErrorKind::OverflowError,
                        "integer overflow in negation",
                        None,
                    )),
                },
                Value::F(x) => rt.alloc(Value::F(-x)),
                Value::Big(b) => rt.alloc(Value::Big(b.negate())),
                Value::Cx(r, i) => rt.alloc(Value::Cx(-r, -i)),
                other => rt.set_err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    format!("cannot negate '{}'", other.type_name()),
                    None,
                )),
            },
            1 => match v {
                Value::B(b) => rt.alloc(Value::B(!b)),
                other => rt.set_err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    format!("'not' requires boolean, found '{}'", other.type_name()),
                    None,
                )),
            },
            _ => 0,
        }
    })
}

fn encode_binop(op: BinaryOp) -> i64 {
    match op {
        BinaryOp::Add => 0,
        BinaryOp::Sub => 1,
        BinaryOp::Mul => 2,
        BinaryOp::Div => 3,
        BinaryOp::FloorDiv => 4,
        BinaryOp::Mod => 5,
        BinaryOp::Pow => 6,
        BinaryOp::Eq => 7,
        BinaryOp::NotEq => 8,
        BinaryOp::Lt => 9,
        BinaryOp::LtEq => 10,
        BinaryOp::Gt => 11,
        BinaryOp::GtEq => 12,
        BinaryOp::And => 13,
        BinaryOp::Or => 14,
        BinaryOp::In => 15,
        BinaryOp::Is => 16,
        BinaryOp::BitOr => 17,
        BinaryOp::BitAnd => 18,
        BinaryOp::BitXor => 19,
    }
}

extern "C" fn nv_jit_binary(op_code: i64, l_h: i64, r_h: i64) -> i64 {
    if matches!(op_code, 7 | 8 | 9 | 10 | 11 | 12 | 16) {
        let custom_op = match op_code {
            7 | 16 | 8 => Some("eq"),
            9 => Some("lt"),
            10 => Some("le"),
            11 => Some("gt"),
            12 => Some("ge"),
            _ => None,
        };
        if let Some(mname) = custom_op {
            if let Some(fn_name) = lookup_instance_method(l_h, mname) {
                let res_h = call_jit_named(&fn_name, &[l_h, r_h]);
                return with_rt(|rt| {
                    let b = match rt.get(res_h) {
                        Value::B(b) => b,
                        _ => false,
                    };
                    rt.alloc(Value::B(if op_code == 8 { !b } else { b }))
                });
            }
        }
    }
    if matches!(op_code, 0..=6 | 17..=19) {
        let (fwd, rev): (&str, Option<&str>) = match op_code {
            0 => ("add", Some("radd")),
            1 => ("sub", Some("rsub")),
            2 => ("mul", Some("rmul")),
            3 => ("div", Some("rdiv")),
            4 => ("floordiv", Some("rfloordiv")),
            5 => ("mod", Some("rmod")),
            6 => ("pow", Some("rpow")),
            17 => ("bitor", None),
            18 => ("bitand", None),
            19 => ("bitxor", None),
            _ => unreachable!(),
        };
        if let Some(fn_name) = lookup_instance_method(l_h, fwd) {
            return call_jit_named(&fn_name, &[l_h, r_h]);
        }
        if let Some(rev_m) = rev {
            if let Some(fn_name) = lookup_instance_method(r_h, rev_m) {
                return call_jit_named(&fn_name, &[r_h, l_h]);
            }
        }
    }
    with_rt(|rt| {
        let lv = rt.get(l_h);
        let rv = rt.get(r_h);
        let res = match op_code {
            0 => add_values(&lv, &rv, None),
            1 => sub_values(&lv, &rv, None),
            2 => mul_values(&lv, &rv, None),
            3 => div_values(&lv, &rv, None),
            4 => floor_div_values(&lv, &rv, None),
            5 => mod_values(&lv, &rv, None),
            6 => pow_values(&lv, &rv, None),
            7 | 16 => Ok(Value::B(lv.strict_eq(&rv))),
            8 => Ok(Value::B(!lv.strict_eq(&rv))),
            9 => cmp_values(&lv, &rv, None).map(|o| Value::B(o.is_lt())),
            10 => cmp_values(&lv, &rv, None).map(|o| Value::B(o.is_le())),
            11 => cmp_values(&lv, &rv, None).map(|o| Value::B(o.is_gt())),
            12 => cmp_values(&lv, &rv, None).map(|o| Value::B(o.is_ge())),
            17 => match (&lv, &rv) {
                (Value::Ig(a), Value::Ig(b)) => Ok(Value::Ig(a | b)),
                _ => Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "'|' requires integer or bitor-overloaded operands",
                    None,
                )),
            },
            18 => match (&lv, &rv) {
                (Value::Ig(a), Value::Ig(b)) => Ok(Value::Ig(a & b)),
                _ => Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "'&' requires integer or bitand-overloaded operands",
                    None,
                )),
            },
            19 => match (&lv, &rv) {
                (Value::Ig(a), Value::Ig(b)) => Ok(Value::Ig(a ^ b)),
                _ => Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "'^' requires integer or bitxor-overloaded operands",
                    None,
                )),
            },
            13 => match (lv, rv) {
                (Value::B(a), Value::B(b)) => Ok(Value::B(a && b)),
                _ => Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "'and' requires boolean operands",
                    None,
                )),
            },
            14 => match (lv, rv) {
                (Value::B(a), Value::B(b)) => Ok(Value::B(a || b)),
                _ => Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "'or' requires boolean operands",
                    None,
                )),
            },
            15 => match rv {
                Value::List(xs) => Ok(Value::B(xs.borrow().iter().any(|x| x.strict_eq(&lv)))),
                Value::Tuple(xs) => Ok(Value::B(xs.iter().any(|x| x.strict_eq(&lv)))),
                Value::Set(xs) => Ok(Value::B(xs.borrow().iter().any(|x| x.strict_eq(&lv)))),
                Value::Map(ps) => Ok(Value::B(ps.borrow().iter().any(|(k, _)| k.strict_eq(&lv)))),
                Value::S(hay) => match lv {
                    Value::S(needle) => Ok(Value::B(hay.contains(&needle))),
                    _ => Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "'in' requires string left operand",
                        None,
                    )),
                },
                _ => Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "'in' unsupported for type",
                    None,
                )),
            },
            _ => Err(RuntimeError::new(
                RuntimeErrorKind::RuntimeError,
                "unsupported binary op in JIT",
                None,
            )),
        };
        match res {
            Ok(v) => rt.alloc(v),
            Err(e) => rt.set_err(e),
        }
    })
}

extern "C" fn nv_jit_truthy(v_h: i64) -> i64 {
    if let Some(fn_name) = lookup_instance_method(v_h, "bool") {
        let r_h = call_jit_named(&fn_name, &[v_h]);
        return with_rt(|rt| match rt.get(r_h) {
            Value::B(b) => i64::from(b),
            _ => 0,
        });
    }
    JIT_RT.with(|cell| {
        let mut guard = cell.borrow_mut();
        let rt = guard.as_mut().expect("JIT runtime initialized");
        if rt.error.is_some() {
            return 0;
        }
        match rt.get(v_h) {
            Value::B(b) => i64::from(b),
            Value::Instance(_) => 1,
            other => {
                rt.set_err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    format!("expected boolean 'b', found '{}'", other.type_name()),
                    None,
                ));
                0
            }
        }
    })
}

extern "C" fn nv_jit_make_collection(kind: i64, ptr: *const i64, len: usize) -> i64 {
    let handles = if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    };
    with_rt(|rt| {
        let items: Vec<Value> = handles.iter().map(|&h| rt.get(h)).collect();
        match kind {
            0 => rt.alloc(Value::List(Rc::new(RefCell::new(items)))),
            1 => rt.alloc(Value::Tuple(items)),
            2 => {
                let mut uniq = Vec::new();
                for it in items {
                    if let Err(e) = set_insert_unique(&mut uniq, it, None) {
                        return rt.set_err(e);
                    }
                }
                rt.alloc(Value::Set(Rc::new(RefCell::new(uniq))))
            }
            _ => 0,
        }
    })
}

extern "C" fn nv_jit_make_map(ptr: *const i64, pair_count: usize) -> i64 {
    let flat = if pair_count == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, pair_count * 2) }
    };
    with_rt(|rt| {
        let mut entries = Vec::new();
        for pair in flat.as_chunks::<2>().0 {
            let k = rt.get(pair[0]);
            let v = rt.get(pair[1]);
            if let Err(e) = map_set_entry(&mut entries, k, v, None) {
                return rt.set_err(e);
            }
        }
        rt.alloc(Value::Map(Rc::new(RefCell::new(entries))))
    })
}

extern "C" fn nv_jit_index(target_h: i64, idx_h: i64) -> i64 {
    if let Some(fn_name) = lookup_instance_method(target_h, "getitem") {
        return call_jit_named(&fn_name, &[target_h, idx_h]);
    }
    with_rt(|rt| {
        let tv = rt.get(target_h);
        let iv = rt.get(idx_h);
        let res = match (tv, iv) {
            (Value::List(items), Value::Ig(idx)) => {
                let b = items.borrow();
                let len = b.len() as i64;
                let actual = if idx < 0 { len + idx } else { idx };
                if actual < 0 || actual >= len {
                    Err(RuntimeError::new(
                        RuntimeErrorKind::IndexError,
                        format!("list index {} out of range", idx),
                        None,
                    ))
                } else {
                    Ok(b[actual as usize].clone())
                }
            }
            (Value::Tuple(items), Value::Ig(idx)) => {
                let len = items.len() as i64;
                let actual = if idx < 0 { len + idx } else { idx };
                if actual < 0 || actual >= len {
                    Err(RuntimeError::new(
                        RuntimeErrorKind::IndexError,
                        format!("tuple index {} out of range", idx),
                        None,
                    ))
                } else {
                    Ok(items[actual as usize].clone())
                }
            }
            (Value::Map(pairs), key) => pairs
                .borrow()
                .iter()
                .find(|(k, _)| k.strict_eq(&key))
                .map(|(_, v)| v.clone())
                .ok_or_else(|| {
                    RuntimeError::new(RuntimeErrorKind::KeyError, "key not found in map", None)
                }),
            (Value::S(s), Value::Ig(idx)) => {
                let chars: Vec<char> = s.chars().collect();
                let len = chars.len() as i64;
                let actual = if idx < 0 { len + idx } else { idx };
                if actual < 0 || actual >= len {
                    Err(RuntimeError::new(
                        RuntimeErrorKind::IndexError,
                        format!("string index {} out of range", idx),
                        None,
                    ))
                } else {
                    Ok(Value::S(chars[actual as usize].to_string()))
                }
            }
            (other, _) => Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("cannot index '{}'", other.type_name()),
                None,
            )),
        };
        match res {
            Ok(v) => rt.alloc(v),
            Err(e) => rt.set_err(e),
        }
    })
}

extern "C" fn nv_jit_index_store(target_h: i64, idx_h: i64, val_h: i64) -> i64 {
    if let Some(fn_name) = lookup_instance_method(target_h, "setitem") {
        call_jit_named(&fn_name, &[target_h, idx_h, val_h]);
        return 0;
    }
    with_rt(|rt| {
        let tv = rt.get(target_h);
        let iv = rt.get(idx_h);
        let val = rt.get(val_h);
        match (tv, iv) {
            (Value::List(items), Value::Ig(idx)) => {
                let mut b = items.borrow_mut();
                let len = b.len() as i64;
                let actual = if idx < 0 { len + idx } else { idx };
                if actual < 0 || actual >= len {
                    return rt.set_err(RuntimeError::new(
                        RuntimeErrorKind::IndexError,
                        format!("list index {} out of range", idx),
                        None,
                    ));
                }
                b[actual as usize] = val;
                0
            }
            (Value::Map(pairs), key) => {
                if let Err(e) = map_set_entry(&mut pairs.borrow_mut(), key, val, None) {
                    return rt.set_err(e);
                }
                0
            }
            _ => rt.set_err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                "cannot assign by index",
                None,
            )),
        }
    })
}

extern "C" fn nv_jit_slice(
    target_h: i64,
    has_s: i64,
    s_h: i64,
    has_e: i64,
    e_h: i64,
    has_st: i64,
    st_h: i64,
) -> i64 {
    with_rt(|rt| {
        let get_opt_ig = |rt: &JitRtState, has: i64, h: i64| -> Result<Option<i64>, RuntimeError> {
            if has == 0 {
                return Ok(None);
            }
            match rt.get(h) {
                Value::Ig(n) => Ok(Some(n)),
                other => Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    format!("slice bound must be ig, found '{}'", other.type_name()),
                    None,
                )),
            }
        };
        let s = match get_opt_ig(rt, has_s, s_h) {
            Ok(v) => v,
            Err(e) => return rt.set_err(e),
        };
        let e = match get_opt_ig(rt, has_e, e_h) {
            Ok(v) => v,
            Err(err) => return rt.set_err(err),
        };
        let st = match get_opt_ig(rt, has_st, st_h) {
            Ok(v) => v,
            Err(err) => return rt.set_err(err),
        };
        match rt.get(target_h) {
            Value::List(items) => {
                let b = items.borrow();
                match compute_slice_indices(b.len(), s, e, st, None) {
                    Ok(idxs) => {
                        let out: Vec<Value> = idxs.into_iter().map(|i| b[i].clone()).collect();
                        rt.alloc(Value::List(Rc::new(RefCell::new(out))))
                    }
                    Err(err) => rt.set_err(err),
                }
            }
            Value::S(txt) => {
                let chars: Vec<char> = txt.chars().collect();
                match compute_slice_indices(chars.len(), s, e, st, None) {
                    Ok(idxs) => {
                        let out: String = idxs.into_iter().map(|i| chars[i]).collect();
                        rt.alloc(Value::S(out))
                    }
                    Err(err) => rt.set_err(err),
                }
            }
            other => rt.set_err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("cannot slice '{}'", other.type_name()),
                None,
            )),
        }
    })
}

extern "C" fn nv_jit_cast(val_h: i64, tag: i64) -> i64 {
    if tag == 2 {
        let s = format_handle_display(val_h);
        return with_rt(|rt| rt.alloc(Value::S(s)));
    }
    if tag == 3 {
        if let Some(fn_name) = lookup_instance_method(val_h, "bool") {
            return call_jit_named(&fn_name, &[val_h]);
        }
        return with_rt(|rt| {
            let b = match rt.get(val_h) {
                Value::B(b) => b,
                Value::Ig(n) => n != 0,
                Value::F(x) => x != 0.0,
                Value::S(s) => !s.is_empty(),
                Value::Null => false,
                Value::List(l) => !l.borrow().is_empty(),
                _ => true,
            };
            rt.alloc(Value::B(b))
        });
    }
    with_rt(|rt| {
        let v = rt.get(val_h);
        match tag {
            0 => match v {
                Value::Ig(n) => rt.alloc(Value::Ig(n)),
                Value::F(x) => rt.alloc(Value::Ig(x as i64)),
                Value::Big(b) => match b.to_i64() {
                    Some(n) => rt.alloc(Value::Ig(n)),
                    None => rt.set_err(RuntimeError::new(
                        RuntimeErrorKind::OverflowError,
                        "big overflows ig",
                        None,
                    )),
                },
                Value::B(b) => rt.alloc(Value::Ig(i64::from(b))),
                Value::S(s) => match s.trim().parse::<i64>() {
                    Ok(n) => rt.alloc(Value::Ig(n)),
                    Err(_) => rt.set_err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!("cannot convert '{}' to ig", s),
                        None,
                    )),
                },
                other => rt.set_err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    format!("cannot convert '{}' to ig", other.type_name()),
                    None,
                )),
            },
            1 => match v {
                Value::Ig(n) => rt.alloc(Value::F(n as f64)),
                Value::F(x) => rt.alloc(Value::F(x)),
                Value::Big(b) => rt.alloc(Value::F(b.to_f64())),
                Value::S(s) => match s.trim().parse::<f64>() {
                    Ok(x) => rt.alloc(Value::F(x)),
                    Err(_) => rt.set_err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!("cannot convert '{}' to f", s),
                        None,
                    )),
                },
                other => rt.set_err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    format!("cannot convert '{}' to f", other.type_name()),
                    None,
                )),
            },
            _ => val_h,
        }
    })
}

fn call_jit_ptr(code_ptr: *const u8, expected_arity: usize, args: &[i64]) -> i64 {
    if args.len() != expected_arity {
        return with_rt(|rt| {
            rt.set_err(RuntimeError::new(
                RuntimeErrorKind::ValueError,
                format!(
                    "expected {} argument(s), got {}",
                    expected_arity,
                    args.len()
                ),
                None,
            ))
        });
    }
    unsafe {
        match args.len() {
            0 => {
                let f: extern "C" fn() -> i64 = std::mem::transmute(code_ptr);
                f()
            }
            1 => {
                let f: extern "C" fn(i64) -> i64 = std::mem::transmute(code_ptr);
                f(args[0])
            }
            2 => {
                let f: extern "C" fn(i64, i64) -> i64 = std::mem::transmute(code_ptr);
                f(args[0], args[1])
            }
            3 => {
                let f: extern "C" fn(i64, i64, i64) -> i64 = std::mem::transmute(code_ptr);
                f(args[0], args[1], args[2])
            }
            4 => {
                let f: extern "C" fn(i64, i64, i64, i64) -> i64 = std::mem::transmute(code_ptr);
                f(args[0], args[1], args[2], args[3])
            }
            5 => {
                let f: extern "C" fn(i64, i64, i64, i64, i64) -> i64 =
                    std::mem::transmute(code_ptr);
                f(args[0], args[1], args[2], args[3], args[4])
            }
            6 => {
                let f: extern "C" fn(i64, i64, i64, i64, i64, i64) -> i64 =
                    std::mem::transmute(code_ptr);
                f(args[0], args[1], args[2], args[3], args[4], args[5])
            }
            7 => {
                let f: extern "C" fn(i64, i64, i64, i64, i64, i64, i64) -> i64 =
                    std::mem::transmute(code_ptr);
                f(
                    args[0], args[1], args[2], args[3], args[4], args[5], args[6],
                )
            }
            8 => {
                let f: extern "C" fn(i64, i64, i64, i64, i64, i64, i64, i64) -> i64 =
                    std::mem::transmute(code_ptr);
                f(
                    args[0], args[1], args[2], args[3], args[4], args[5], args[6], args[7],
                )
            }
            _ => with_rt(|rt| {
                rt.set_err(RuntimeError::new(
                    RuntimeErrorKind::RuntimeError,
                    "JIT calls support up to 8 arguments",
                    None,
                ))
            }),
        }
    }
}

fn call_jit_named(full_name: &str, args: &[i64]) -> i64 {
    let ptr_opt = JIT_RT.with(|cell| {
        let guard = cell.borrow();
        let rt = guard.as_ref().expect("JIT runtime initialized");
        if rt.error.is_some() {
            return None;
        }
        rt.fn_ptrs.get(full_name).copied()
    });
    match ptr_opt {
        Some((ptr, arity)) => call_jit_ptr(ptr, arity, args),
        None => with_rt(|rt| {
            rt.set_err(RuntimeError::new(
                RuntimeErrorKind::NameError,
                format!("function '{}' is not compiled in JIT", full_name),
                None,
            ))
        }),
    }
}

fn format_handle_display(h: i64) -> String {
    let custom_str = JIT_RT.with(|cell| {
        let guard = cell.borrow();
        let rt = guard.as_ref().expect("JIT runtime initialized");
        if let Value::Instance(inst) = rt.get(h) {
            inst.borrow()
                .class_def
                .methods
                .get("str")
                .map(|f| f.name.clone())
        } else {
            None
        }
    });
    if let Some(fn_name) = custom_str {
        let res_h = call_jit_named(&fn_name, &[h]);
        return JIT_RT.with(|cell| {
            let guard = cell.borrow();
            let rt = guard.as_ref().expect("JIT runtime initialized");
            rt.get(res_h).format_display()
        });
    }
    JIT_RT.with(|cell| {
        let guard = cell.borrow();
        let rt = guard.as_ref().expect("JIT runtime initialized");
        rt.get(h).format_display()
    })
}

fn format_handle_repr(h: i64) -> String {
    let custom_repr = JIT_RT.with(|cell| {
        let guard = cell.borrow();
        let rt = guard.as_ref().expect("JIT runtime initialized");
        if let Value::Instance(inst) = rt.get(h) {
            let b = inst.borrow();
            b.class_def
                .methods
                .get("repr")
                .or_else(|| b.class_def.methods.get("str"))
                .map(|f| f.name.clone())
        } else {
            None
        }
    });
    if let Some(fn_name) = custom_repr {
        let res_h = call_jit_named(&fn_name, &[h]);
        return JIT_RT.with(|cell| {
            let guard = cell.borrow();
            let rt = guard.as_ref().expect("JIT runtime initialized");
            rt.get(res_h).format_display()
        });
    }
    JIT_RT.with(|cell| {
        let guard = cell.borrow();
        let rt = guard.as_ref().expect("JIT runtime initialized");
        match rt.get(h) {
            Value::S(s) => format!("\"{}\"", s),
            other => other.format_display(),
        }
    })
}

extern "C" fn nv_jit_call_builtin(
    name_ptr: *const u8,
    name_len: usize,
    argv_ptr: *const i64,
    argc: usize,
) -> i64 {
    let name_bytes = unsafe { std::slice::from_raw_parts(name_ptr, name_len) };
    let name = std::str::from_utf8(name_bytes).unwrap_or_default();
    let args_h = if argc == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(argv_ptr, argc) }
    };

    if name == "print" {
        let has_err = JIT_RT.with(|cell| {
            cell.borrow()
                .as_ref()
                .expect("JIT runtime initialized")
                .error
                .is_some()
        });
        if has_err {
            return 0;
        }
        let mut parts = Vec::with_capacity(args_h.len());
        for &h in args_h {
            parts.push(format_handle_display(h));
        }
        return with_rt(|rt| {
            use std::io::Write;
            let _ = writeln!(rt.stdout, "{}", parts.join(" "));
            0
        });
    }
    if name == "str" && !args_h.is_empty() {
        let s = format_handle_display(args_h[0]);
        return with_rt(|rt| rt.alloc(Value::S(s)));
    }
    if name == "repr" && !args_h.is_empty() {
        let s = format_handle_repr(args_h[0]);
        return with_rt(|rt| rt.alloc(Value::S(s)));
    }
    if name == "len" && !args_h.is_empty() {
        let custom_len = JIT_RT.with(|cell| {
            let guard = cell.borrow();
            let rt = guard.as_ref().expect("JIT runtime initialized");
            if rt.error.is_some() {
                return None;
            }
            if let Value::Instance(inst) = rt.get(args_h[0]) {
                inst.borrow()
                    .class_def
                    .methods
                    .get("len")
                    .map(|f| f.name.clone())
            } else {
                None
            }
        });
        if let Some(fn_name) = custom_len {
            return call_jit_named(&fn_name, &[args_h[0]]);
        }
    }
    if let Some(kind) = RuntimeErrorKind::from_name(name) {
        return with_rt(|rt| {
            let msg = args_h
                .first()
                .map(|&h| rt.get(h).format_display())
                .unwrap_or_else(|| kind.to_string());
            rt.alloc(Value::Error(Box::new(RuntimeError::new(kind, msg, None))))
        });
    }

    with_rt(|rt| {
        let vals: Vec<Value> = args_h.iter().map(|&h| rt.get(h)).collect();
        match name {
            "len" => match vals.first() {
                Some(Value::S(s)) => rt.alloc(Value::Ig(s.chars().count() as i64)),
                Some(Value::List(xs)) => rt.alloc(Value::Ig(xs.borrow().len() as i64)),
                Some(Value::Tuple(xs)) => rt.alloc(Value::Ig(xs.len() as i64)),
                Some(Value::Set(xs)) => rt.alloc(Value::Ig(xs.borrow().len() as i64)),
                Some(Value::Map(xs)) => rt.alloc(Value::Ig(xs.borrow().len() as i64)),
                _ => rt.set_err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "len() unsupported type",
                    None,
                )),
            },
            "abs" => match vals.first() {
                Some(Value::Ig(n)) => rt.alloc(Value::Ig(n.wrapping_abs())),
                Some(Value::F(x)) => rt.alloc(Value::F(x.abs())),
                Some(Value::Big(b)) => rt.alloc(Value::Big(b.abs())),
                _ => rt.set_err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "abs() requires numeric argument",
                    None,
                )),
            },
            "round" => match vals.first() {
                Some(Value::Ig(n)) => rt.alloc(Value::Ig(*n)),
                Some(Value::F(x)) => rt.alloc(Value::Ig(x.round() as i64)),
                _ => 0,
            },
            "big" => match vals.first() {
                Some(Value::Big(b)) => rt.alloc(Value::Big(b.clone())),
                Some(Value::Ig(n)) => rt.alloc(Value::Big(BigInt::from_i64(*n))),
                Some(Value::S(s)) => match BigInt::parse(s.trim()) {
                    Ok(b) => rt.alloc(Value::Big(b)),
                    Err(e) => rt.set_err(RuntimeError::new(RuntimeErrorKind::ValueError, e, None)),
                },
                _ => 0,
            },
            "cx" => {
                if vals.len() == 2 {
                    let r = match &vals[0] {
                        Value::Ig(n) => *n as f64,
                        Value::F(x) => *x,
                        _ => 0.0,
                    };
                    let i = match &vals[1] {
                        Value::Ig(n) => *n as f64,
                        Value::F(x) => *x,
                        _ => 0.0,
                    };
                    rt.alloc(Value::Cx(r, i))
                } else {
                    0
                }
            }
            "sum" => {
                if let Some(Value::List(xs)) = vals.first() {
                    let mut acc = Value::Ig(0);
                    for item in xs.borrow().iter() {
                        match add_values(&acc, item, None) {
                            Ok(next) => acc = next,
                            Err(e) => return rt.set_err(e),
                        }
                    }
                    rt.alloc(acc)
                } else {
                    0
                }
            }
            "type" => match vals.first() {
                Some(Value::Instance(inst)) => {
                    let cname = inst.borrow().class_def.name.clone();
                    rt.alloc(Value::S(cname))
                }
                Some(v) => rt.alloc(Value::S(v.type_name().to_string())),
                None => 0,
            },
            "isinstance" => {
                if vals.len() >= 2 {
                    let target_name = match &vals[1] {
                        Value::Class(c) => Some(c.name.clone()),
                        Value::S(s) => Some(s.clone()),
                        _ => None,
                    };
                    let ok = match (&vals[0], target_name) {
                        (Value::Instance(inst), Some(ref tn)) => {
                            inst.borrow().class_def.hierarchy.iter().any(|h| h == tn)
                        }
                        (Value::Error(e), Some(ref tn)) => e.matches_handler(tn),
                        (v, Some(ref tn)) => v.type_name() == tn,
                        _ => false,
                    };
                    rt.alloc(Value::B(ok))
                } else {
                    rt.alloc(Value::B(false))
                }
            }
            "issubclass" => {
                if vals.len() >= 2 {
                    let ok = match (&vals[0], &vals[1]) {
                        (Value::Class(sub), Value::Class(sup)) => {
                            sub.hierarchy.iter().any(|h| h == &sup.name)
                        }
                        _ => false,
                    };
                    rt.alloc(Value::B(ok))
                } else {
                    rt.alloc(Value::B(false))
                }
            }
            "assert" => {
                let cond = matches!(vals.first(), Some(Value::B(true)));
                if cond {
                    0
                } else {
                    let msg = vals
                        .get(1)
                        .map(Value::format_display)
                        .unwrap_or_else(|| "assertion failed".to_string());
                    rt.set_err(RuntimeError::new(
                        RuntimeErrorKind::AssertionError,
                        msg,
                        None,
                    ))
                }
            }
            "assert_eq" => {
                if vals.len() >= 2 && vals[0].strict_eq(&vals[1]) {
                    0
                } else {
                    let a = vals.first().map(Value::format_display).unwrap_or_default();
                    let b = vals.get(1).map(Value::format_display).unwrap_or_default();
                    rt.set_err(RuntimeError::new(
                        RuntimeErrorKind::AssertionError,
                        format!("assert_eq failed: {} != {}", a, b),
                        None,
                    ))
                }
            }
            "drop" => {
                let Some(v) = vals.first() else {
                    return rt.set_err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "drop() expects 1 argument",
                        None,
                    ));
                };
                match crate::modules::mem::drop_value(v, None) {
                    Ok(_) => 0,
                    Err(e) => rt.set_err(e),
                }
            }
            "Weak" | "weak" => {
                let Some(v) = vals.first() else {
                    return rt.set_err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "weak() expects 1 argument",
                        None,
                    ));
                };
                match crate::modules::mem::make_weak(v, None) {
                    Ok(w) => rt.alloc(w),
                    Err(e) => rt.set_err(e),
                }
            }
            other => {
                if let Some(mfn) = other.strip_prefix("mem.") {
                    return match crate::modules::mem::call_mem(mfn, &vals, None) {
                        Ok(v) => rt.alloc(v),
                        Err(e) => rt.set_err(e),
                    };
                }
                rt.set_err(RuntimeError::new(
                    RuntimeErrorKind::NameError,
                    format!("function '{}' is not available in JIT runtime", other),
                    None,
                ))
            }
        }
    })
}

fn new_instance_by_name(cls_name: &str, args: &[i64]) -> i64 {
    enum InitPlan {
        Method(String),
        BaseError,
        Empty,
        BadArity,
    }
    let setup: Result<(i64, InitPlan), ()> = JIT_RT.with(|cell| {
        let mut guard = cell.borrow_mut();
        let rt = guard.as_mut().expect("JIT runtime initialized");
        if rt.error.is_some() {
            return Err(());
        }
        let Some(cls) = rt.classes.get(cls_name).cloned() else {
            rt.set_err(RuntimeError::new(
                RuntimeErrorKind::NameError,
                format!("unknown class '{}'", cls_name),
                None,
            ));
            return Err(());
        };
        if cls.is_abstract {
            rt.set_err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("cannot instantiate abstract class '{}'", cls_name),
                None,
            ));
            return Err(());
        }
        let inst = Rc::new(RefCell::new(InstanceObj {
            class_def: cls.clone(),
            type_args: Vec::new(),
            fields: HashMap::new(),
            initialized: false,
            dropped: false,
        }));
        let inst_h = rt.alloc(Value::Instance(inst));
        let plan = if let Some(init_fn) = cls.methods.get("init") {
            InitPlan::Method(init_fn.name.clone())
        } else if cls.base_error_kind.is_some() {
            InitPlan::BaseError
        } else if args.is_empty() {
            InitPlan::Empty
        } else {
            InitPlan::BadArity
        };
        Ok((inst_h, plan))
    });

    let (inst_h, plan) = match setup {
        Ok(pair) => pair,
        Err(()) => return 0,
    };

    match plan {
        InitPlan::Method(fn_name) => {
            let mut full_args = Vec::with_capacity(1 + args.len());
            full_args.push(inst_h);
            full_args.extend_from_slice(args);
            let _ = call_jit_named(&fn_name, &full_args);
        }
        InitPlan::BaseError => {
            JIT_RT.with(|cell| {
                let guard = cell.borrow();
                let rt = guard.as_ref().expect("JIT runtime initialized");
                if let Value::Instance(inst) = rt.get(inst_h) {
                    let msg = args
                        .first()
                        .map(|&h| rt.get(h).format_display())
                        .unwrap_or_else(|| cls_name.to_string());
                    inst.borrow_mut().fields.insert(
                        "message".to_string(),
                        FieldSlot {
                            value: Value::S(msg),
                            visibility: Visibility::Public,
                            type_ann: None,
                            declaring_class: cls_name.to_string(),
                        },
                    );
                }
            });
        }
        InitPlan::Empty => {}
        InitPlan::BadArity => {
            return with_rt(|rt| {
                rt.set_err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    format!("{}() takes no arguments", cls_name),
                    None,
                ))
            });
        }
    }

    JIT_RT.with(|cell| {
        let guard = cell.borrow();
        let rt = guard.as_ref().expect("JIT runtime initialized");
        if rt.error.is_some() {
            return 0;
        }
        if let Value::Instance(inst) = rt.get(inst_h) {
            inst.borrow_mut().initialized = true;
        }
        inst_h
    })
}

extern "C" fn nv_jit_class_ref(ptr: *const u8, len: usize) -> i64 {
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    let name = std::str::from_utf8(bytes).unwrap_or_default();
    with_rt(|rt| {
        if let Some(cls) = rt.classes.get(name).cloned() {
            rt.alloc(Value::Class(cls))
        } else {
            rt.set_err(RuntimeError::new(
                RuntimeErrorKind::NameError,
                format!("undefined class '{}'", name),
                None,
            ))
        }
    })
}

extern "C" fn nv_jit_new_instance(
    c_ptr: *const u8,
    c_len: usize,
    argv_ptr: *const i64,
    argc: usize,
) -> i64 {
    let c_bytes = unsafe { std::slice::from_raw_parts(c_ptr, c_len) };
    let cls_name = std::str::from_utf8(c_bytes).unwrap_or_default();
    let args = if argc == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(argv_ptr, argc) }
    };
    new_instance_by_name(cls_name, args)
}

extern "C" fn nv_jit_field_get(target_h: i64, f_ptr: *const u8, f_len: usize) -> i64 {
    let f_bytes = unsafe { std::slice::from_raw_parts(f_ptr, f_len) };
    let field = std::str::from_utf8(f_bytes).unwrap_or_default();

    enum Action {
        Done(i64),
        CallGetter(String),
    }

    let action = JIT_RT.with(|cell| {
        let mut guard = cell.borrow_mut();
        let rt = guard.as_mut().expect("JIT runtime initialized");
        if rt.error.is_some() {
            return Action::Done(0);
        }
        match rt.get(target_h) {
            Value::Instance(inst) => {
                let ib = inst.borrow();
                if ib.dropped {
                    return Action::Done(rt.set_err(RuntimeError::new(
                        RuntimeErrorKind::MemoryError,
                        "use-after-free on dropped instance",
                        None,
                    )));
                }
                if let Some(slot) = ib.fields.get(field) {
                    return Action::Done(rt.alloc(slot.value.clone()));
                }
                if let Some(prop) = ib.class_def.properties.get(field) {
                    if let Some(ref getter) = prop.getter {
                        return Action::CallGetter(getter.name.clone());
                    }
                }
                let mut cur = Some(ib.class_def.clone());
                while let Some(c) = cur {
                    if let Some(slot) = c.class_attrs.borrow().get(field) {
                        return Action::Done(rt.alloc(slot.value.clone()));
                    }
                    cur = c.parent_class.clone();
                }
                if let Some(m) = ib.class_def.methods.get(field) {
                    return Action::Done(rt.alloc(Value::BoundMethod(Rc::new(BoundMethodDef {
                        receiver: Some(Box::new(Value::Instance(inst.clone()))),
                        func: m.clone(),
                    }))));
                }
                Action::Done(rt.set_err(RuntimeError::new(
                    RuntimeErrorKind::NameError,
                    format!("'{}' instance has no field '{}'", ib.class_def.name, field),
                    None,
                )))
            }
            Value::Class(cls) => {
                let mut cur = Some(cls.clone());
                while let Some(c) = cur {
                    if let Some(slot) = c.class_attrs.borrow().get(field) {
                        return Action::Done(rt.alloc(slot.value.clone()));
                    }
                    cur = c.parent_class.clone();
                }
                if let Some(m) = cls.methods.get(field) {
                    return Action::Done(rt.alloc(Value::BoundMethod(Rc::new(BoundMethodDef {
                        receiver: Some(Box::new(Value::Class(cls.clone()))),
                        func: m.clone(),
                    }))));
                }
                Action::Done(rt.set_err(RuntimeError::new(
                    RuntimeErrorKind::NameError,
                    format!("class '{}' has no attribute '{}'", cls.name, field),
                    None,
                )))
            }
            Value::Error(err) => {
                if field == "message" {
                    return Action::Done(rt.alloc(Value::S(err.message.clone())));
                }
                if field == "type" {
                    return Action::Done(rt.alloc(Value::S(err.display_kind())));
                }
                if field == "cause" {
                    return match &err.cause {
                        Some(c) => Action::Done(rt.alloc(Value::Error(c.clone()))),
                        None => Action::Done(1),
                    };
                }
                if let Some(ref custom) = err.custom {
                    if let Some(v) = custom.fields.get(field) {
                        return Action::Done(rt.alloc(v.to_value()));
                    }
                }
                Action::Done(rt.set_err(RuntimeError::new(
                    RuntimeErrorKind::NameError,
                    format!("error has no field '{}'", field),
                    None,
                )))
            }
            other => Action::Done(rt.set_err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("cannot access field '{}' on '{}'", field, other.type_name()),
                None,
            ))),
        }
    });

    match action {
        Action::Done(h) => h,
        Action::CallGetter(fn_name) => call_jit_named(&fn_name, &[target_h]),
    }
}

extern "C" fn nv_jit_field_set(target_h: i64, f_ptr: *const u8, f_len: usize, val_h: i64) -> i64 {
    let f_bytes = unsafe { std::slice::from_raw_parts(f_ptr, f_len) };
    let field = std::str::from_utf8(f_bytes).unwrap_or_default();

    let setter_fn: Result<Option<String>, ()> = JIT_RT.with(|cell| {
        let mut guard = cell.borrow_mut();
        let rt = guard.as_mut().expect("JIT runtime initialized");
        if rt.error.is_some() {
            return Err(());
        }
        let val = rt.get(val_h);
        match rt.get(target_h) {
            Value::Instance(inst) => {
                let mut ib = inst.borrow_mut();
                if ib.dropped {
                    rt.set_err(RuntimeError::new(
                        RuntimeErrorKind::MemoryError,
                        "use-after-free on dropped instance",
                        None,
                    ));
                    return Err(());
                }
                if ib.class_def.is_frozen && ib.initialized {
                    rt.set_err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!(
                            "cannot modify field '{}' of frozen class '{}'",
                            field, ib.class_def.name
                        ),
                        None,
                    ));
                    return Err(());
                }
                if let Some(prop) = ib.class_def.properties.get(field) {
                    if let Some(ref setter) = prop.setter {
                        return Ok(Some(setter.name.clone()));
                    } else if prop.getter.is_some() {
                        rt.set_err(RuntimeError::new(
                            RuntimeErrorKind::TypeError,
                            format!("property '{}' has no setter", field),
                            None,
                        ));
                        return Err(());
                    }
                }
                let cls_name = ib.class_def.name.clone();
                ib.fields.insert(
                    field.to_string(),
                    FieldSlot {
                        value: val,
                        visibility: Visibility::Public,
                        type_ann: None,
                        declaring_class: cls_name,
                    },
                );
                Ok(None)
            }
            Value::Class(cls) => {
                let cls_name = cls.name.clone();
                cls.class_attrs.borrow_mut().insert(
                    field.to_string(),
                    FieldSlot {
                        value: val,
                        visibility: Visibility::Public,
                        type_ann: None,
                        declaring_class: cls_name,
                    },
                );
                Ok(None)
            }
            other => {
                rt.set_err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    format!("cannot set field '{}' on '{}'", field, other.type_name()),
                    None,
                ));
                Err(())
            }
        }
    });

    match setter_fn {
        Ok(Some(fn_name)) => {
            let _ = call_jit_named(&fn_name, &[target_h, val_h]);
            val_h
        }
        Ok(None) => val_h,
        Err(()) => 0,
    }
}

extern "C" fn nv_jit_method_call(
    target_h: i64,
    m_ptr: *const u8,
    m_len: usize,
    argv_ptr: *const i64,
    argc: usize,
) -> i64 {
    let m_bytes = unsafe { std::slice::from_raw_parts(m_ptr, m_len) };
    let method = std::str::from_utf8(m_bytes).unwrap_or_default();
    let args_h = if argc == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(argv_ptr, argc) }
    };

    enum Dispatch {
        JitCall(String, Vec<i64>),
        BuiltinOrErr,
    }

    let dispatch = JIT_RT.with(|cell| {
        let mut guard = cell.borrow_mut();
        let rt = guard.as_mut().expect("JIT runtime initialized");
        if rt.error.is_some() {
            return Dispatch::BuiltinOrErr;
        }
        match rt.get(target_h) {
            Value::Instance(inst) => {
                if inst.borrow().dropped {
                    rt.set_err(RuntimeError::new(
                        RuntimeErrorKind::MemoryError,
                        "use-after-free on dropped instance",
                        None,
                    ));
                    return Dispatch::BuiltinOrErr;
                }
                let cls = inst.borrow().class_def.clone();
                if let Some(m) = cls.methods.get(method) {
                    let meta = cls.method_meta.get(method);
                    if meta.is_some_and(|x| x.is_static) {
                        return Dispatch::JitCall(m.name.clone(), args_h.to_vec());
                    } else if meta.is_some_and(|x| x.is_classmethod) {
                        let cls_h = rt.alloc(Value::Class(cls.clone()));
                        let mut full = Vec::with_capacity(1 + args_h.len());
                        full.push(cls_h);
                        full.extend_from_slice(args_h);
                        return Dispatch::JitCall(m.name.clone(), full);
                    } else {
                        let mut full = Vec::with_capacity(1 + args_h.len());
                        full.push(target_h);
                        full.extend_from_slice(args_h);
                        return Dispatch::JitCall(m.name.clone(), full);
                    }
                }
                Dispatch::BuiltinOrErr
            }
            Value::Class(cls) => {
                if let Some(m) = cls.methods.get(method) {
                    let meta = cls.method_meta.get(method);
                    if meta.is_some_and(|x| x.is_classmethod) {
                        let mut full = Vec::with_capacity(1 + args_h.len());
                        full.push(target_h);
                        full.extend_from_slice(args_h);
                        return Dispatch::JitCall(m.name.clone(), full);
                    }
                    return Dispatch::JitCall(m.name.clone(), args_h.to_vec());
                }
                Dispatch::BuiltinOrErr
            }
            _ => Dispatch::BuiltinOrErr,
        }
    });

    match dispatch {
        Dispatch::JitCall(fn_name, full_args) => call_jit_named(&fn_name, &full_args),
        Dispatch::BuiltinOrErr => with_rt(|rt| {
            let tv = rt.get(target_h);
            let argv: Vec<Value> = args_h.iter().map(|&h| rt.get(h)).collect();
            if matches!(
                tv,
                Value::Weak(_) | Value::Arena(_) | Value::Buffer(_) | Value::Ptr(_)
            ) {
                return match crate::modules::mem::eval_mem_method(&tv, method, &argv, None) {
                    Ok(v) => rt.alloc(v),
                    Err(e) => rt.set_err(e),
                };
            }
            match eval_method_call(tv, method, argv, None) {
                Ok(v) => rt.alloc(v),
                Err(e) => rt.set_err(e),
            }
        }),
    }
}

extern "C" fn nv_jit_super_call(
    c_ptr: *const u8,
    c_len: usize,
    recv_h: i64,
    m_ptr: *const u8,
    m_len: usize,
    argv_ptr: *const i64,
    argc: usize,
) -> i64 {
    let cls_name = std::str::from_utf8(unsafe { std::slice::from_raw_parts(c_ptr, c_len) })
        .unwrap_or_default();
    let method = std::str::from_utf8(unsafe { std::slice::from_raw_parts(m_ptr, m_len) })
        .unwrap_or_default();
    let args_h = if argc == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(argv_ptr, argc) }
    };

    enum SuperPlan {
        Call(String, Vec<i64>),
        BaseErrorInit,
        Done(i64),
    }

    let plan = JIT_RT.with(|cell| {
        let mut guard = cell.borrow_mut();
        let rt = guard.as_mut().expect("JIT runtime initialized");
        if rt.error.is_some() {
            return SuperPlan::Done(0);
        }
        let Some(cls) = rt.classes.get(cls_name).cloned() else {
            return SuperPlan::Done(rt.set_err(RuntimeError::new(
                RuntimeErrorKind::NameError,
                format!("unknown class '{}' in super", cls_name),
                None,
            )));
        };
        if let Some(parent) = cls.parent_class.clone() {
            if let Some(m) = parent.methods.get(method) {
                let meta = parent.method_meta.get(method);
                if meta.is_some_and(|x| x.is_static) {
                    return SuperPlan::Call(m.name.clone(), args_h.to_vec());
                } else if meta.is_some_and(|x| x.is_classmethod) {
                    let p_h = rt.alloc(Value::Class(parent.clone()));
                    let mut full = Vec::with_capacity(1 + args_h.len());
                    full.push(p_h);
                    full.extend_from_slice(args_h);
                    return SuperPlan::Call(m.name.clone(), full);
                } else {
                    let mut full = Vec::with_capacity(1 + args_h.len());
                    full.push(recv_h);
                    full.extend_from_slice(args_h);
                    return SuperPlan::Call(m.name.clone(), full);
                }
            }
        }
        if cls.base_error_kind.is_some() && method == "init" {
            return SuperPlan::BaseErrorInit;
        }
        SuperPlan::Done(rt.set_err(RuntimeError::new(
            RuntimeErrorKind::NameError,
            format!("super class of '{}' has no method '{}'", cls_name, method),
            None,
        )))
    });

    match plan {
        SuperPlan::Call(fn_name, full_args) => call_jit_named(&fn_name, &full_args),
        SuperPlan::BaseErrorInit => with_rt(|rt| {
            if let Some(&msg_h) = args_h.first() {
                let msg = rt.get(msg_h).format_display();
                if let Value::Instance(inst) = rt.get(recv_h) {
                    inst.borrow_mut().fields.insert(
                        "message".to_string(),
                        FieldSlot {
                            value: Value::S(msg),
                            visibility: Visibility::Public,
                            type_ann: None,
                            declaring_class: cls_name.to_string(),
                        },
                    );
                }
            }
            recv_h
        }),
        SuperPlan::Done(h) => h,
    }
}

extern "C" fn nv_jit_parallel_reduce(op_code: i64, items_h: i64, pred_h: i64) -> i64 {
    if op_code == 3 {
        let setup: Result<Vec<i64>, ()> = JIT_RT.with(|cell| {
            let mut guard = cell.borrow_mut();
            let rt = guard.as_mut().expect("JIT runtime initialized");
            if rt.error.is_some() {
                return Err(());
            }
            let items = match rt.get(items_h) {
                Value::List(xs) => xs.borrow().clone(),
                Value::Tuple(xs) => xs,
                _ => {
                    rt.set_err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "parallel.count() expects iterable collection",
                        None,
                    ));
                    return Err(());
                }
            };
            Ok(items.into_iter().map(|v| rt.alloc(v)).collect())
        });
        let item_handles = match setup {
            Ok(v) => v,
            Err(()) => return 0,
        };
        let mut count = 0_i64;
        for ih in item_handles {
            let res_h = nv_jit_call_value(pred_h, &ih, 1);
            let keep = JIT_RT.with(|cell| {
                let guard = cell.borrow();
                let rt = guard.as_ref().expect("JIT runtime initialized");
                if rt.error.is_some() {
                    return None;
                }
                Some(matches!(rt.get(res_h), Value::B(true)))
            });
            match keep {
                Some(true) => count += 1,
                Some(false) => {}
                None => return 0,
            }
        }
        return with_rt(|rt| rt.alloc(Value::Ig(count)));
    }
    with_rt(|rt| {
        let items = match rt.get(items_h) {
            Value::List(xs) => xs.borrow().clone(),
            Value::Tuple(xs) => xs,
            _ => {
                return rt.set_err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "parallel reduction expects iterable collection",
                    None,
                ))
            }
        };
        let res = match op_code {
            0 => parallel_sum(&items, None),
            1 => parallel_minmax(&items, false, None),
            2 => parallel_minmax(&items, true, None),
            _ => Err(RuntimeError::new(
                RuntimeErrorKind::RuntimeError,
                "unsupported parallel op in JIT",
                None,
            )),
        };
        match res {
            Ok(v) => rt.alloc(v),
            Err(e) => rt.set_err(e),
        }
    })
}

extern "C" fn nv_jit_load_global(ptr: *const u8, len: usize) -> i64 {
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    let name = std::str::from_utf8(bytes).unwrap_or_default();
    with_rt(|rt| *rt.globals.get(name).unwrap_or(&1))
}

extern "C" fn nv_jit_store_global(ptr: *const u8, len: usize, val: i64) -> i64 {
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    let name = std::str::from_utf8(bytes).unwrap_or_default().to_string();
    with_rt(|rt| {
        rt.globals.insert(name, val);
        val
    })
}

extern "C" fn nv_jit_throw(val_h: i64) -> i64 {
    with_rt(|rt| {
        if val_h == 0 {
            if let Some(err) = rt.last_caught.clone() {
                return rt.set_err(err);
            }
            return rt.set_err(RuntimeError::new(
                RuntimeErrorKind::RuntimeError,
                "no active error to re-throw",
                None,
            ));
        }
        let err = match rt.get(val_h) {
            Value::Error(e) => *e,
            Value::Instance(inst) if inst.borrow().class_def.base_error_kind.is_some() => {
                let ib = inst.borrow();
                let kind = ib
                    .class_def
                    .base_error_kind
                    .clone()
                    .unwrap_or(RuntimeErrorKind::Error);
                let msg = ib
                    .fields
                    .get("message")
                    .or_else(|| ib.fields.get("msg"))
                    .map(|s| s.value.format_display())
                    .unwrap_or_else(|| ib.class_def.name.clone());
                let extra: HashMap<String, SyncValue> = ib
                    .fields
                    .iter()
                    .map(|(k, slot)| {
                        let sv = SyncValue::from_value(&slot.value, None)
                            .unwrap_or_else(|_| SyncValue::S(slot.value.format_display()));
                        (k.clone(), sv)
                    })
                    .collect();
                RuntimeError::with_custom_fields(
                    kind,
                    ib.class_def.name.clone(),
                    ib.class_def.hierarchy.clone(),
                    msg,
                    extra,
                    None,
                )
            }
            other => {
                RuntimeError::new(RuntimeErrorKind::RuntimeError, other.format_display(), None)
            }
        };
        rt.set_err(err)
    })
}

extern "C" fn nv_jit_has_error() -> i64 {
    JIT_RT.with(|cell| {
        let guard = cell.borrow();
        let rt = guard.as_ref().expect("JIT runtime initialized");
        i64::from(rt.error.is_some())
    })
}

extern "C" fn nv_jit_get_caught_error() -> i64 {
    JIT_RT.with(|cell| {
        let mut guard = cell.borrow_mut();
        let rt = guard.as_mut().expect("JIT runtime initialized");
        let err = rt.error.take().unwrap_or_else(|| {
            RuntimeError::new(RuntimeErrorKind::RuntimeError, "unknown error", None)
        });
        rt.last_caught = Some(err.clone());
        rt.alloc(Value::Error(Box::new(err)))
    })
}

extern "C" fn nv_jit_error_matches(err_h: i64, ty_ptr: *const u8, ty_len: usize) -> i64 {
    let ty_name = std::str::from_utf8(unsafe { std::slice::from_raw_parts(ty_ptr, ty_len) })
        .unwrap_or_default();
    with_rt(|rt| {
        let matched = match rt.get(err_h) {
            Value::Error(e) => e.matches_handler(ty_name),
            _ => false,
        };
        rt.alloc(Value::B(matched))
    })
}

extern "C" fn nv_jit_make_closure(ptr: *const u8, len: usize) -> i64 {
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    let name = std::str::from_utf8(bytes).unwrap_or_default().to_string();
    with_rt(|rt| rt.alloc(Value::NativeFn(name)))
}

extern "C" fn nv_jit_call_value(callee_h: i64, argv_ptr: *const i64, argc: usize) -> i64 {
    let args = if argc == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(argv_ptr, argc) }
    };

    enum Target {
        Ptr((*const u8, usize), Vec<i64>),
        Builtin(String),
        Construct(String),
        ErrDone,
    }

    let target = JIT_RT.with(|cell| {
        let mut guard = cell.borrow_mut();
        let rt = guard.as_mut().expect("JIT runtime initialized");
        if rt.error.is_some() {
            return Target::ErrDone;
        }
        match rt.get(callee_h) {
            Value::NativeFn(name) => match rt.fn_ptrs.get(&name).copied() {
                Some(pair) => Target::Ptr(pair, args.to_vec()),
                None => Target::Builtin(name),
            },
            Value::Function(f) => match rt.fn_ptrs.get(&f.name).copied() {
                Some(pair) => Target::Ptr(pair, args.to_vec()),
                None => {
                    rt.set_err(RuntimeError::new(
                        RuntimeErrorKind::NameError,
                        format!("function '{}' is not compiled in JIT", f.name),
                        None,
                    ));
                    Target::ErrDone
                }
            },
            Value::BoundMethod(bm) => match rt.fn_ptrs.get(&bm.func.name).copied() {
                Some(pair) => {
                    let mut full = Vec::with_capacity(1 + args.len());
                    if let Some(ref recv) = bm.receiver {
                        full.push(rt.alloc((**recv).clone()));
                    }
                    full.extend_from_slice(args);
                    Target::Ptr(pair, full)
                }
                None => {
                    rt.set_err(RuntimeError::new(
                        RuntimeErrorKind::NameError,
                        format!("method '{}' is not compiled in JIT", bm.func.name),
                        None,
                    ));
                    Target::ErrDone
                }
            },
            Value::Class(cls) => Target::Construct(cls.name.clone()),
            Value::Instance(inst) => {
                let fn_opt = inst
                    .borrow()
                    .class_def
                    .methods
                    .get("call")
                    .map(|f| f.name.clone());
                match fn_opt {
                    Some(cname) => match rt.fn_ptrs.get(&cname).copied() {
                        Some(pair) => {
                            let mut full = Vec::with_capacity(1 + args.len());
                            full.push(callee_h);
                            full.extend_from_slice(args);
                            Target::Ptr(pair, full)
                        }
                        None => {
                            rt.set_err(RuntimeError::new(
                                RuntimeErrorKind::NameError,
                                format!("method '{}' is not compiled in JIT", cname),
                                None,
                            ));
                            Target::ErrDone
                        }
                    },
                    None => {
                        rt.set_err(RuntimeError::new(
                            RuntimeErrorKind::TypeError,
                            format!("type '{}' is not callable", inst.borrow().class_def.name),
                            None,
                        ));
                        Target::ErrDone
                    }
                }
            }
            other => {
                rt.set_err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    format!("type '{}' is not callable", other.type_name()),
                    None,
                ));
                Target::ErrDone
            }
        }
    });

    match target {
        Target::Ptr((code_ptr, expected_arity), full_args) => {
            call_jit_ptr(code_ptr, expected_arity, &full_args)
        }
        Target::Builtin(builtin_name) => {
            nv_jit_call_builtin(builtin_name.as_ptr(), builtin_name.len(), argv_ptr, argc)
        }
        Target::Construct(cls_name) => new_instance_by_name(&cls_name, args),
        Target::ErrDone => 0,
    }
}

extern "C" fn nv_jit_arena_enter() -> i64 {
    with_rt(|rt| {
        let aid = crate::modules::mem::enter_arena();
        rt.alloc(Value::Arena(aid))
    })
}

extern "C" fn nv_jit_arena_exit(aid_h: i64) -> i64 {
    JIT_RT.with(|cell| {
        let guard = cell.borrow();
        let rt = guard.as_ref().expect("JIT runtime initialized");
        if let Value::Arena(aid) = rt.get(aid_h) {
            crate::modules::mem::exit_arena(aid);
        }
    });
    0
}

struct HelperIds {
    const_int: FuncId,
    const_float: FuncId,
    const_bool: FuncId,
    const_null: FuncId,
    const_str: FuncId,
    unary: FuncId,
    binary: FuncId,
    truthy: FuncId,
    make_collection: FuncId,
    make_map: FuncId,
    index: FuncId,
    index_store: FuncId,
    slice: FuncId,
    cast: FuncId,
    call_builtin: FuncId,
    call_value: FuncId,
    make_closure: FuncId,
    method_call: FuncId,
    parallel_reduce: FuncId,
    load_global: FuncId,
    store_global: FuncId,
    throw_err: FuncId,
    class_ref: FuncId,
    new_instance: FuncId,
    field_get: FuncId,
    field_set: FuncId,
    super_call: FuncId,
    has_error: FuncId,
    get_caught_error: FuncId,
    error_matches: FuncId,
    arena_enter: FuncId,
    arena_exit: FuncId,
}

/// Compile and execute an SSA `NirModule` using Cranelift JIT native machine code.
pub fn execute_nir_jit(module_nir: &NirModule) -> Result<String, String> {
    let mut flag_builder = settings::builder();
    flag_builder
        .set("use_colocated_libcalls", "false")
        .map_err(|e| e.to_string())?;
    flag_builder
        .set("is_pic", "false")
        .map_err(|e| e.to_string())?;
    let isa_builder = cranelift_native::builder().map_err(|e| e.to_string())?;
    let isa = isa_builder
        .finish(settings::Flags::new(flag_builder))
        .map_err(|e| e.to_string())?;

    let mut builder = JITBuilder::with_isa(isa, default_libcall_names());
    builder.symbol("nv_jit_const_int", nv_jit_const_int as *const u8);
    builder.symbol("nv_jit_const_float", nv_jit_const_float as *const u8);
    builder.symbol("nv_jit_const_bool", nv_jit_const_bool as *const u8);
    builder.symbol("nv_jit_const_null", nv_jit_const_null as *const u8);
    builder.symbol("nv_jit_const_str", nv_jit_const_str as *const u8);
    builder.symbol("nv_jit_unary", nv_jit_unary as *const u8);
    builder.symbol("nv_jit_binary", nv_jit_binary as *const u8);
    builder.symbol("nv_jit_truthy", nv_jit_truthy as *const u8);
    builder.symbol(
        "nv_jit_make_collection",
        nv_jit_make_collection as *const u8,
    );
    builder.symbol("nv_jit_make_map", nv_jit_make_map as *const u8);
    builder.symbol("nv_jit_index", nv_jit_index as *const u8);
    builder.symbol("nv_jit_index_store", nv_jit_index_store as *const u8);
    builder.symbol("nv_jit_slice", nv_jit_slice as *const u8);
    builder.symbol("nv_jit_cast", nv_jit_cast as *const u8);
    builder.symbol("nv_jit_call_builtin", nv_jit_call_builtin as *const u8);
    builder.symbol("nv_jit_call_value", nv_jit_call_value as *const u8);
    builder.symbol("nv_jit_make_closure", nv_jit_make_closure as *const u8);
    builder.symbol("nv_jit_method_call", nv_jit_method_call as *const u8);
    builder.symbol(
        "nv_jit_parallel_reduce",
        nv_jit_parallel_reduce as *const u8,
    );
    builder.symbol("nv_jit_load_global", nv_jit_load_global as *const u8);
    builder.symbol("nv_jit_store_global", nv_jit_store_global as *const u8);
    builder.symbol("nv_jit_throw", nv_jit_throw as *const u8);
    builder.symbol("nv_jit_class_ref", nv_jit_class_ref as *const u8);
    builder.symbol("nv_jit_new_instance", nv_jit_new_instance as *const u8);
    builder.symbol("nv_jit_field_get", nv_jit_field_get as *const u8);
    builder.symbol("nv_jit_field_set", nv_jit_field_set as *const u8);
    builder.symbol("nv_jit_super_call", nv_jit_super_call as *const u8);
    builder.symbol("nv_jit_has_error", nv_jit_has_error as *const u8);
    builder.symbol(
        "nv_jit_get_caught_error",
        nv_jit_get_caught_error as *const u8,
    );
    builder.symbol("nv_jit_error_matches", nv_jit_error_matches as *const u8);
    builder.symbol("nv_jit_arena_enter", nv_jit_arena_enter as *const u8);
    builder.symbol("nv_jit_arena_exit", nv_jit_arena_exit as *const u8);

    let mut jit = JITModule::new(builder);
    let helpers = declare_helpers(&mut jit)?;

    let mut user_fn_ids: HashMap<String, FuncId> = HashMap::new();
    for f in &module_nir.functions {
        let mut sig = jit.make_signature();
        for _ in &f.params {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let fid = jit
            .declare_function(&f.name, Linkage::Local, &sig)
            .map_err(|e| e.to_string())?;
        user_fn_ids.insert(f.name.clone(), fid);
    }

    let mut str_data_ids = Vec::new();
    let mut builder_ctx = FunctionBuilderContext::new();
    for f in &module_nir.functions {
        compile_jit_function(
            &mut jit,
            &mut builder_ctx,
            f,
            &user_fn_ids,
            &helpers,
            &mut str_data_ids,
        )?;
    }

    jit.finalize_definitions().map_err(|e| e.to_string())?;
    let mut fn_ptrs = HashMap::new();
    for f in &module_nir.functions {
        let fid = user_fn_ids[&f.name];
        fn_ptrs.insert(
            f.name.clone(),
            (jit.get_finalized_function(fid), f.params.len()),
        );
    }
    let entry_id = user_fn_ids[&module_nir.entry_function];
    let code_ptr = jit.get_finalized_function(entry_id);
    let entry_fn: extern "C" fn() -> i64 = unsafe { std::mem::transmute(code_ptr) };

    let classes = build_jit_classes(&module_nir.classes);
    JIT_RT.with(|cell| {
        *cell.borrow_mut() = Some(JitRtState::new(fn_ptrs, classes));
    });
    let _ = entry_fn();

    let (stdout_bytes, err_opt) = JIT_RT.with(|cell| {
        let rt = cell.borrow_mut().take().unwrap();
        (rt.stdout, rt.error)
    });

    if let Some(err) = err_opt {
        return Err(err.format("<jit>", None));
    }

    Ok(String::from_utf8_lossy(&stdout_bytes).into_owned())
}

fn declare_imp(
    jit: &mut JITModule,
    name: &str,
    params: &[types::Type],
    ret: types::Type,
) -> Result<FuncId, String> {
    let mut sig = jit.make_signature();
    for &p in params {
        sig.params.push(AbiParam::new(p));
    }
    sig.returns.push(AbiParam::new(ret));
    jit.declare_function(name, Linkage::Import, &sig)
        .map_err(|e| e.to_string())
}

fn declare_helpers(jit: &mut JITModule) -> Result<HelperIds, String> {
    let ptr_ty = jit.target_config().pointer_type();
    Ok(HelperIds {
        const_int: declare_imp(jit, "nv_jit_const_int", &[types::I64], types::I64)?,
        const_float: declare_imp(jit, "nv_jit_const_float", &[types::I64], types::I64)?,
        const_bool: declare_imp(jit, "nv_jit_const_bool", &[types::I64], types::I64)?,
        const_null: declare_imp(jit, "nv_jit_const_null", &[], types::I64)?,
        const_str: declare_imp(jit, "nv_jit_const_str", &[ptr_ty, ptr_ty], types::I64)?,
        unary: declare_imp(jit, "nv_jit_unary", &[types::I64, types::I64], types::I64)?,
        binary: declare_imp(
            jit,
            "nv_jit_binary",
            &[types::I64, types::I64, types::I64],
            types::I64,
        )?,
        truthy: declare_imp(jit, "nv_jit_truthy", &[types::I64], types::I64)?,
        make_collection: declare_imp(
            jit,
            "nv_jit_make_collection",
            &[types::I64, ptr_ty, ptr_ty],
            types::I64,
        )?,
        make_map: declare_imp(jit, "nv_jit_make_map", &[ptr_ty, ptr_ty], types::I64)?,
        index: declare_imp(jit, "nv_jit_index", &[types::I64, types::I64], types::I64)?,
        index_store: declare_imp(
            jit,
            "nv_jit_index_store",
            &[types::I64, types::I64, types::I64],
            types::I64,
        )?,
        slice: declare_imp(
            jit,
            "nv_jit_slice",
            &[
                types::I64,
                types::I64,
                types::I64,
                types::I64,
                types::I64,
                types::I64,
                types::I64,
            ],
            types::I64,
        )?,
        cast: declare_imp(jit, "nv_jit_cast", &[types::I64, types::I64], types::I64)?,
        call_builtin: declare_imp(
            jit,
            "nv_jit_call_builtin",
            &[ptr_ty, ptr_ty, ptr_ty, ptr_ty],
            types::I64,
        )?,
        call_value: declare_imp(
            jit,
            "nv_jit_call_value",
            &[types::I64, ptr_ty, ptr_ty],
            types::I64,
        )?,
        make_closure: declare_imp(jit, "nv_jit_make_closure", &[ptr_ty, ptr_ty], types::I64)?,
        method_call: declare_imp(
            jit,
            "nv_jit_method_call",
            &[types::I64, ptr_ty, ptr_ty, ptr_ty, ptr_ty],
            types::I64,
        )?,
        parallel_reduce: declare_imp(
            jit,
            "nv_jit_parallel_reduce",
            &[types::I64, types::I64, types::I64],
            types::I64,
        )?,
        load_global: declare_imp(jit, "nv_jit_load_global", &[ptr_ty, ptr_ty], types::I64)?,
        store_global: declare_imp(
            jit,
            "nv_jit_store_global",
            &[ptr_ty, ptr_ty, types::I64],
            types::I64,
        )?,
        throw_err: declare_imp(jit, "nv_jit_throw", &[types::I64], types::I64)?,
        class_ref: declare_imp(jit, "nv_jit_class_ref", &[ptr_ty, ptr_ty], types::I64)?,
        new_instance: declare_imp(
            jit,
            "nv_jit_new_instance",
            &[ptr_ty, ptr_ty, ptr_ty, ptr_ty],
            types::I64,
        )?,
        field_get: declare_imp(
            jit,
            "nv_jit_field_get",
            &[types::I64, ptr_ty, ptr_ty],
            types::I64,
        )?,
        field_set: declare_imp(
            jit,
            "nv_jit_field_set",
            &[types::I64, ptr_ty, ptr_ty, types::I64],
            types::I64,
        )?,
        super_call: declare_imp(
            jit,
            "nv_jit_super_call",
            &[ptr_ty, ptr_ty, types::I64, ptr_ty, ptr_ty, ptr_ty, ptr_ty],
            types::I64,
        )?,
        has_error: declare_imp(jit, "nv_jit_has_error", &[], types::I64)?,
        get_caught_error: declare_imp(jit, "nv_jit_get_caught_error", &[], types::I64)?,
        error_matches: declare_imp(
            jit,
            "nv_jit_error_matches",
            &[types::I64, ptr_ty, ptr_ty],
            types::I64,
        )?,
        arena_enter: declare_imp(jit, "nv_jit_arena_enter", &[], types::I64)?,
        arena_exit: declare_imp(jit, "nv_jit_arena_exit", &[types::I64], types::I64)?,
    })
}

fn compile_jit_function(
    jit: &mut JITModule,
    builder_ctx: &mut FunctionBuilderContext,
    nir_fn: &NirFunction,
    user_fn_ids: &HashMap<String, FuncId>,
    helpers: &HelperIds,
    owned_strings: &mut Vec<Box<[u8]>>,
) -> Result<(), String> {
    let mut ctx = jit.make_context();
    for _ in &nir_fn.params {
        ctx.func.signature.params.push(AbiParam::new(types::I64));
    }
    ctx.func.signature.returns.push(AbiParam::new(types::I64));

    let ptr_ty = jit.target_config().pointer_type();
    let mut fb = FunctionBuilder::new(&mut ctx.func, builder_ctx);

    let mut block_map: HashMap<BlockId, cranelift_codegen::ir::Block> = HashMap::new();
    for bb in &nir_fn.blocks {
        block_map.insert(bb.id, fb.create_block());
    }

    // Collect edge phi assignments AND allocate one Cranelift Variable per Phi instruction.
    let mut phi_vars: HashMap<ValueId, Variable> = HashMap::new();
    let mut edge_copies: HashMap<(BlockId, BlockId), Vec<(Variable, ValueId)>> = HashMap::new();
    for bb in &nir_fn.blocks {
        for inst in &bb.insts {
            if let NirOp::Phi(pairs) = &inst.op {
                let var = fb.declare_var(types::I64);
                phi_vars.insert(inst.dest, var);
                for (pred_bb, src_vid) in pairs {
                    edge_copies
                        .entry((*pred_bb, bb.id))
                        .or_default()
                        .push((var, *src_vid));
                }
            }
        }
    }

    let entry_cl_bb = block_map[&nir_fn.entry];
    fb.append_block_params_for_function_params(entry_cl_bb);

    let mut val_map: HashMap<ValueId, cranelift_codegen::ir::Value> = HashMap::new();
    for (i, (_, vid, _)) in nir_fn.params.iter().enumerate() {
        let pval = fb.block_params(entry_cl_bb)[i];
        val_map.insert(*vid, pval);
    }

    // Compute active try-catch stack at the entry of each basic block via CFG worklist.
    let bb_by_id: HashMap<BlockId, &crate::nir::BasicBlock> =
        nir_fn.blocks.iter().map(|b| (b.id, b)).collect();
    let mut entry_stacks: HashMap<BlockId, Vec<BlockId>> = HashMap::new();
    entry_stacks.insert(nir_fn.entry, Vec::new());
    let mut worklist: VecDeque<BlockId> = VecDeque::new();
    worklist.push_back(nir_fn.entry);
    while let Some(bid) = worklist.pop_front() {
        let mut stack = entry_stacks.get(&bid).cloned().unwrap_or_default();
        if let Some(bb) = bb_by_id.get(&bid) {
            for inst in &bb.insts {
                match &inst.op {
                    NirOp::TryBegin { catch_block } => {
                        if let std::collections::hash_map::Entry::Vacant(e) =
                            entry_stacks.entry(*catch_block)
                        {
                            e.insert(stack.clone());
                            worklist.push_back(*catch_block);
                        }
                        stack.push(*catch_block);
                    }
                    NirOp::TryEnd => {
                        stack.pop();
                    }
                    _ => {}
                }
            }
            let succs: Vec<BlockId> = match &bb.terminator {
                Some(Terminator::Jump(t)) => vec![*t],
                Some(Terminator::CondBranch {
                    then_bb, else_bb, ..
                }) => vec![*then_bb, *else_bb],
                _ => vec![],
            };
            for succ in succs {
                if let std::collections::hash_map::Entry::Vacant(e) = entry_stacks.entry(succ) {
                    e.insert(stack.clone());
                    worklist.push_back(succ);
                }
            }
        }
    }

    // Initialize all phi variables to 0 in entry block before entering CFG
    fb.switch_to_block(entry_cl_bb);
    let zero_i64 = fb.ins().iconst(types::I64, 0);
    for &var in phi_vars.values() {
        fb.def_var(var, zero_i64);
    }

    // Emit RPO / pre-ordered blocks so definitions precede uses within blocks; Variables handle loops.
    for (idx, bb) in nir_fn.blocks.iter().enumerate() {
        let cl_bb = block_map[&bb.id];
        if idx > 0 {
            fb.switch_to_block(cl_bb);
        }
        let mut try_stack = entry_stacks.get(&bb.id).cloned().unwrap_or_default();

        for inst in &bb.insts {
            if let NirOp::TryBegin { catch_block } = &inst.op {
                try_stack.push(*catch_block);
                val_map.insert(inst.dest, zero_i64);
                continue;
            }
            if matches!(inst.op, NirOp::TryEnd) {
                try_stack.pop();
                val_map.insert(inst.dest, zero_i64);
                continue;
            }

            let can_trap = matches!(
                inst.op,
                NirOp::Unary { .. }
                    | NirOp::Binary { .. }
                    | NirOp::Index { .. }
                    | NirOp::IndexStore { .. }
                    | NirOp::Slice { .. }
                    | NirOp::Cast { .. }
                    | NirOp::Call { .. }
                    | NirOp::CallValue { .. }
                    | NirOp::MethodCall { .. }
                    | NirOp::SuperMethodCall { .. }
                    | NirOp::NewInstance { .. }
                    | NirOp::FieldAccess { .. }
                    | NirOp::FieldStore { .. }
                    | NirOp::ParallelReduce { .. }
            );

            let v = match &inst.op {
                NirOp::Phi(_) => fb.use_var(phi_vars[&inst.dest]),
                NirOp::Const(c) => match c {
                    NirConst::Int(n) => {
                        let fref = jit.declare_func_in_func(helpers.const_int, fb.func);
                        let arg = fb.ins().iconst(types::I64, *n);
                        let call = fb.ins().call(fref, &[arg]);
                        fb.inst_results(call)[0]
                    }
                    NirConst::Float(x) => {
                        let fref = jit.declare_func_in_func(helpers.const_float, fb.func);
                        let arg = fb.ins().iconst(types::I64, x.to_bits() as i64);
                        let call = fb.ins().call(fref, &[arg]);
                        fb.inst_results(call)[0]
                    }
                    NirConst::Bool(b) => {
                        let fref = jit.declare_func_in_func(helpers.const_bool, fb.func);
                        let arg = fb.ins().iconst(types::I64, i64::from(*b));
                        let call = fb.ins().call(fref, &[arg]);
                        fb.inst_results(call)[0]
                    }
                    NirConst::Null => {
                        let fref = jit.declare_func_in_func(helpers.const_null, fb.func);
                        let call = fb.ins().call(fref, &[]);
                        fb.inst_results(call)[0]
                    }
                    NirConst::Str(s) => {
                        let (ptr_v, len_v) = emit_static_str(&mut fb, ptr_ty, s, owned_strings);
                        let fref = jit.declare_func_in_func(helpers.const_str, fb.func);
                        let call = fb.ins().call(fref, &[ptr_v, len_v]);
                        fb.inst_results(call)[0]
                    }
                },
                NirOp::Unary { op, operand } => {
                    let fref = jit.declare_func_in_func(helpers.unary, fb.func);
                    let opc = fb.ins().iconst(
                        types::I64,
                        match op {
                            UnaryOp::Neg => 0,
                            UnaryOp::Not => 1,
                        },
                    );
                    let av = val_map[operand];
                    let call = fb.ins().call(fref, &[opc, av]);
                    fb.inst_results(call)[0]
                }
                NirOp::Binary { op, left, right } => {
                    let fref = jit.declare_func_in_func(helpers.binary, fb.func);
                    let opc = fb.ins().iconst(types::I64, encode_binop(*op));
                    let lv = val_map[left];
                    let rv = val_map[right];
                    let call = fb.ins().call(fref, &[opc, lv, rv]);
                    fb.inst_results(call)[0]
                }
                NirOp::MakeCollection { kind, items } => {
                    let kind_code = match kind {
                        NirCollectionKind::List => 0,
                        NirCollectionKind::Tuple => 1,
                        NirCollectionKind::Set => 2,
                    };
                    let (arr_ptr, arr_len) = emit_handle_array(&mut fb, ptr_ty, items, &val_map);
                    let k_v = fb.ins().iconst(types::I64, kind_code);
                    let fref = jit.declare_func_in_func(helpers.make_collection, fb.func);
                    let call = fb.ins().call(fref, &[k_v, arr_ptr, arr_len]);
                    fb.inst_results(call)[0]
                }
                NirOp::MakeMap(pairs) => {
                    let flat: Vec<ValueId> = pairs.iter().flat_map(|(k, v)| [*k, *v]).collect();
                    let (arr_ptr, _) = emit_handle_array(&mut fb, ptr_ty, &flat, &val_map);
                    let count_v = fb.ins().iconst(ptr_ty, pairs.len() as i64);
                    let fref = jit.declare_func_in_func(helpers.make_map, fb.func);
                    let call = fb.ins().call(fref, &[arr_ptr, count_v]);
                    fb.inst_results(call)[0]
                }
                NirOp::Index { target, index } => {
                    let fref = jit.declare_func_in_func(helpers.index, fb.func);
                    let call = fb.ins().call(fref, &[val_map[target], val_map[index]]);
                    fb.inst_results(call)[0]
                }
                NirOp::IndexStore {
                    target,
                    index,
                    value,
                } => {
                    let fref = jit.declare_func_in_func(helpers.index_store, fb.func);
                    let call = fb
                        .ins()
                        .call(fref, &[val_map[target], val_map[index], val_map[value]]);
                    fb.inst_results(call)[0]
                }
                NirOp::Slice {
                    target,
                    start,
                    stop,
                    step,
                } => {
                    let has_s = fb.ins().iconst(types::I64, i64::from(start.is_some()));
                    let s_v = start.map(|id| val_map[&id]).unwrap_or(zero_i64);
                    let has_e = fb.ins().iconst(types::I64, i64::from(stop.is_some()));
                    let e_v = stop.map(|id| val_map[&id]).unwrap_or(zero_i64);
                    let has_st = fb.ins().iconst(types::I64, i64::from(step.is_some()));
                    let st_v = step.map(|id| val_map[&id]).unwrap_or(zero_i64);
                    let fref = jit.declare_func_in_func(helpers.slice, fb.func);
                    let call = fb.ins().call(
                        fref,
                        &[val_map[target], has_s, s_v, has_e, e_v, has_st, st_v],
                    );
                    fb.inst_results(call)[0]
                }
                NirOp::Cast { value, target } => {
                    let tag = match target {
                        TypeExpr::Ig => 0,
                        TypeExpr::F => 1,
                        TypeExpr::S => 2,
                        TypeExpr::B => 3,
                        _ => -1,
                    };
                    let t_v = fb.ins().iconst(types::I64, tag);
                    let fref = jit.declare_func_in_func(helpers.cast, fb.func);
                    let call = fb.ins().call(fref, &[val_map[value], t_v]);
                    fb.inst_results(call)[0]
                }
                NirOp::Call { callee, args } => {
                    if let Some(&fid) = user_fn_ids.get(callee) {
                        let fref = jit.declare_func_in_func(fid, fb.func);
                        let arg_vals: Vec<_> = args.iter().map(|id| val_map[id]).collect();
                        let call = fb.ins().call(fref, &arg_vals);
                        fb.inst_results(call)[0]
                    } else {
                        let (n_ptr, n_len) =
                            emit_static_str(&mut fb, ptr_ty, callee, owned_strings);
                        let (a_ptr, a_len) = emit_handle_array(&mut fb, ptr_ty, args, &val_map);
                        let fref = jit.declare_func_in_func(helpers.call_builtin, fb.func);
                        let call = fb.ins().call(fref, &[n_ptr, n_len, a_ptr, a_len]);
                        fb.inst_results(call)[0]
                    }
                }
                NirOp::CallValue { callee, args } => {
                    let (a_ptr, a_len) = emit_handle_array(&mut fb, ptr_ty, args, &val_map);
                    let fref = jit.declare_func_in_func(helpers.call_value, fb.func);
                    let call = fb.ins().call(fref, &[val_map[callee], a_ptr, a_len]);
                    fb.inst_results(call)[0]
                }
                NirOp::MakeClosure { fn_name, .. } => {
                    let (n_ptr, n_len) = emit_static_str(&mut fb, ptr_ty, fn_name, owned_strings);
                    let fref = jit.declare_func_in_func(helpers.make_closure, fb.func);
                    let call = fb.ins().call(fref, &[n_ptr, n_len]);
                    fb.inst_results(call)[0]
                }
                NirOp::MethodCall {
                    target,
                    method,
                    args,
                } => {
                    let (m_ptr, m_len) = emit_static_str(&mut fb, ptr_ty, method, owned_strings);
                    let (a_ptr, a_len) = emit_handle_array(&mut fb, ptr_ty, args, &val_map);
                    let fref = jit.declare_func_in_func(helpers.method_call, fb.func);
                    let call = fb
                        .ins()
                        .call(fref, &[val_map[target], m_ptr, m_len, a_ptr, a_len]);
                    fb.inst_results(call)[0]
                }
                NirOp::ParallelReduce {
                    op,
                    items,
                    predicate,
                } => {
                    let opc = fb.ins().iconst(
                        types::I64,
                        match op {
                            NirParallelOp::Sum => 0,
                            NirParallelOp::Min => 1,
                            NirParallelOp::Max => 2,
                            NirParallelOp::Count => 3,
                        },
                    );
                    let pred_v = predicate.map(|id| val_map[&id]).unwrap_or(zero_i64);
                    let fref = jit.declare_func_in_func(helpers.parallel_reduce, fb.func);
                    let call = fb.ins().call(fref, &[opc, val_map[items], pred_v]);
                    fb.inst_results(call)[0]
                }
                NirOp::LoadGlobal(name) => {
                    let (p, l) = emit_static_str(&mut fb, ptr_ty, name, owned_strings);
                    let fref = jit.declare_func_in_func(helpers.load_global, fb.func);
                    let call = fb.ins().call(fref, &[p, l]);
                    fb.inst_results(call)[0]
                }
                NirOp::StoreGlobal { name, value } => {
                    let (p, l) = emit_static_str(&mut fb, ptr_ty, name, owned_strings);
                    let fref = jit.declare_func_in_func(helpers.store_global, fb.func);
                    let call = fb.ins().call(fref, &[p, l, val_map[value]]);
                    fb.inst_results(call)[0]
                }
                NirOp::FieldAccess { target, field } => {
                    let (f_ptr, f_len) = emit_static_str(&mut fb, ptr_ty, field, owned_strings);
                    let fref = jit.declare_func_in_func(helpers.field_get, fb.func);
                    let call = fb.ins().call(fref, &[val_map[target], f_ptr, f_len]);
                    fb.inst_results(call)[0]
                }
                NirOp::FieldStore {
                    target,
                    field,
                    value,
                } => {
                    let (f_ptr, f_len) = emit_static_str(&mut fb, ptr_ty, field, owned_strings);
                    let fref = jit.declare_func_in_func(helpers.field_set, fb.func);
                    let call = fb
                        .ins()
                        .call(fref, &[val_map[target], f_ptr, f_len, val_map[value]]);
                    fb.inst_results(call)[0]
                }
                NirOp::ClassRef(cname) => {
                    let (c_ptr, c_len) = emit_static_str(&mut fb, ptr_ty, cname, owned_strings);
                    let fref = jit.declare_func_in_func(helpers.class_ref, fb.func);
                    let call = fb.ins().call(fref, &[c_ptr, c_len]);
                    fb.inst_results(call)[0]
                }
                NirOp::NewInstance { class_name, args } => {
                    let (c_ptr, c_len) =
                        emit_static_str(&mut fb, ptr_ty, class_name, owned_strings);
                    let (a_ptr, a_len) = emit_handle_array(&mut fb, ptr_ty, args, &val_map);
                    let fref = jit.declare_func_in_func(helpers.new_instance, fb.func);
                    let call = fb.ins().call(fref, &[c_ptr, c_len, a_ptr, a_len]);
                    fb.inst_results(call)[0]
                }
                NirOp::SuperMethodCall {
                    class_name,
                    receiver,
                    method,
                    args,
                } => {
                    let (c_ptr, c_len) =
                        emit_static_str(&mut fb, ptr_ty, class_name, owned_strings);
                    let (m_ptr, m_len) = emit_static_str(&mut fb, ptr_ty, method, owned_strings);
                    let (a_ptr, a_len) = emit_handle_array(&mut fb, ptr_ty, args, &val_map);
                    let fref = jit.declare_func_in_func(helpers.super_call, fb.func);
                    let call = fb.ins().call(
                        fref,
                        &[c_ptr, c_len, val_map[receiver], m_ptr, m_len, a_ptr, a_len],
                    );
                    fb.inst_results(call)[0]
                }
                NirOp::GetCaughtError => {
                    let fref = jit.declare_func_in_func(helpers.get_caught_error, fb.func);
                    let call = fb.ins().call(fref, &[]);
                    fb.inst_results(call)[0]
                }
                NirOp::ErrorMatches { error, type_name } => {
                    let (t_ptr, t_len) = emit_static_str(&mut fb, ptr_ty, type_name, owned_strings);
                    let fref = jit.declare_func_in_func(helpers.error_matches, fb.func);
                    let call = fb.ins().call(fref, &[val_map[error], t_ptr, t_len]);
                    fb.inst_results(call)[0]
                }
                NirOp::ArenaEnter => {
                    let fref = jit.declare_func_in_func(helpers.arena_enter, fb.func);
                    let call = fb.ins().call(fref, &[]);
                    fb.inst_results(call)[0]
                }
                NirOp::ArenaExit(aid) => {
                    let fref = jit.declare_func_in_func(helpers.arena_exit, fb.func);
                    let _ = fb.ins().call(fref, &[val_map[aid]]);
                    zero_i64
                }
                NirOp::CheckType { value, .. } | NirOp::CheckNonNull { value } => val_map[value],
                _ => zero_i64,
            };
            val_map.insert(inst.dest, v);

            if can_trap {
                if let Some(&catch_bb) = try_stack.last() {
                    let err_ref = jit.declare_func_in_func(helpers.has_error, fb.func);
                    let err_call = fb.ins().call(err_ref, &[]);
                    let err_flag = fb.inst_results(err_call)[0];
                    let has_err = fb.ins().icmp_imm_s(IntCC::NotEqual, err_flag, 0);
                    let ok_bb = fb.create_block();
                    fb.ins()
                        .brif(has_err, block_map[&catch_bb], &[], ok_bb, &[]);
                    fb.switch_to_block(ok_bb);
                }
            }
        }

        match &bb.terminator {
            Some(Terminator::Jump(target)) => {
                if let Some(copies) = edge_copies.get(&(bb.id, *target)) {
                    for (var, src_vid) in copies {
                        if let Some(&sv) = val_map.get(src_vid) {
                            fb.def_var(*var, sv);
                        }
                    }
                }
                fb.ins().jump(block_map[target], &[]);
            }
            Some(Terminator::CondBranch {
                cond,
                then_bb,
                else_bb,
            }) => {
                let fref = jit.declare_func_in_func(helpers.truthy, fb.func);
                let ccall = fb.ins().call(fref, &[val_map[cond]]);
                if let Some(&catch_bb) = try_stack.last() {
                    let err_ref = jit.declare_func_in_func(helpers.has_error, fb.func);
                    let err_call = fb.ins().call(err_ref, &[]);
                    let err_flag = fb.inst_results(err_call)[0];
                    let has_err = fb.ins().icmp_imm_s(IntCC::NotEqual, err_flag, 0);
                    let ok_bb = fb.create_block();
                    fb.ins()
                        .brif(has_err, block_map[&catch_bb], &[], ok_bb, &[]);
                    fb.switch_to_block(ok_bb);
                }
                let flag = fb.inst_results(ccall)[0];
                let cmp = fb.ins().icmp_imm_s(IntCC::NotEqual, flag, 0);

                // If both edges copy phi vars, emit through dedicated trampoline or pre-def safely
                if !edge_copies.contains_key(&(bb.id, *then_bb))
                    && !edge_copies.contains_key(&(bb.id, *else_bb))
                {
                    fb.ins()
                        .brif(cmp, block_map[then_bb], &[], block_map[else_bb], &[]);
                } else {
                    let then_tramp = fb.create_block();
                    let else_tramp = fb.create_block();
                    fb.ins().brif(cmp, then_tramp, &[], else_tramp, &[]);

                    fb.switch_to_block(then_tramp);
                    if let Some(copies) = edge_copies.get(&(bb.id, *then_bb)) {
                        for (var, src_vid) in copies {
                            if let Some(&sv) = val_map.get(src_vid) {
                                fb.def_var(*var, sv);
                            }
                        }
                    }
                    fb.ins().jump(block_map[then_bb], &[]);

                    fb.switch_to_block(else_tramp);
                    if let Some(copies) = edge_copies.get(&(bb.id, *else_bb)) {
                        for (var, src_vid) in copies {
                            if let Some(&sv) = val_map.get(src_vid) {
                                fb.def_var(*var, sv);
                            }
                        }
                    }
                    fb.ins().jump(block_map[else_bb], &[]);
                }
            }
            Some(Terminator::Return(Some(v))) => {
                let rv = val_map[v];
                fb.ins().return_(&[rv]);
            }
            Some(Terminator::Return(None)) | None => {
                fb.ins().return_(&[zero_i64]);
            }
            Some(Terminator::Throw(v)) => {
                let tv = v.map(|id| val_map[&id]).unwrap_or(zero_i64);
                let fref = jit.declare_func_in_func(helpers.throw_err, fb.func);
                let _ = fb.ins().call(fref, &[tv]);
                if let Some(&catch_bb) = try_stack.last() {
                    fb.ins().jump(block_map[&catch_bb], &[]);
                } else {
                    fb.ins().return_(&[zero_i64]);
                }
            }
        }
    }

    fb.seal_all_blocks();
    fb.finalize(jit.target_config());

    let fid = user_fn_ids[&nir_fn.name];
    jit.define_function(fid, &mut ctx)
        .map_err(|e| format!("Cranelift codegen failed for '{}': {:?}", nir_fn.name, e))?;
    jit.clear_context(&mut ctx);
    Ok(())
}

fn emit_static_str(
    fb: &mut FunctionBuilder<'_>,
    ptr_ty: types::Type,
    text: &str,
    owned_strings: &mut Vec<Box<[u8]>>,
) -> (cranelift_codegen::ir::Value, cranelift_codegen::ir::Value) {
    let boxed: Box<[u8]> = text.as_bytes().to_vec().into_boxed_slice();
    let ptr = boxed.as_ptr() as usize as i64;
    let len = boxed.len() as i64;
    owned_strings.push(boxed);
    (fb.ins().iconst(ptr_ty, ptr), fb.ins().iconst(ptr_ty, len))
}

fn emit_handle_array(
    fb: &mut FunctionBuilder<'_>,
    ptr_ty: types::Type,
    ids: &[ValueId],
    val_map: &HashMap<ValueId, cranelift_codegen::ir::Value>,
) -> (cranelift_codegen::ir::Value, cranelift_codegen::ir::Value) {
    if ids.is_empty() {
        return (fb.ins().iconst(ptr_ty, 0), fb.ins().iconst(ptr_ty, 0));
    }
    let bytes = (ids.len() * 8) as u32;
    let slot =
        fb.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, bytes, 3));
    for (i, id) in ids.iter().enumerate() {
        let v = val_map[id];
        fb.ins().stack_store(ptr_ty, v, slot, (i * 8) as i32);
    }
    let ptr = fb.ins().stack_addr(ptr_ty, slot, 0);
    let len = fb.ins().iconst(ptr_ty, ids.len() as i64);
    (ptr, len)
}
