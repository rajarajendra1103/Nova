use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};

use crate::diagnostics::Span;
use crate::runtime::{RuntimeError, RuntimeErrorKind, Value, WeakRef};

#[derive(Debug)]
struct MemBlock {
    data: Vec<u8>,
    freed: bool,
    is_raw: bool,
    arena_id: Option<u64>,
}

#[derive(Debug)]
struct MemState {
    next_id: u64,
    next_arena: u64,
    blocks: HashMap<u64, MemBlock>,
    arena_stack: Vec<u64>,
    active_arenas: HashSet<u64>,
    dropped_containers: HashSet<usize>,
    live_allocs: u64,
    freed_allocs: u64,
    live_bytes: u64,
    arena_cleanups: u64,
}

static MEM: OnceLock<Mutex<MemState>> = OnceLock::new();

fn state() -> &'static Mutex<MemState> {
    MEM.get_or_init(|| {
        Mutex::new(MemState {
            next_id: 1,
            next_arena: 1,
            blocks: HashMap::new(),
            arena_stack: Vec::new(),
            active_arenas: HashSet::new(),
            dropped_containers: HashSet::new(),
            live_allocs: 0,
            freed_allocs: 0,
            live_bytes: 0,
            arena_cleanups: 0,
        })
    })
}

fn mem_err(msg: impl Into<String>, span: Option<Span>) -> RuntimeError {
    RuntimeError::new(RuntimeErrorKind::MemoryError, msg, span)
}

fn expect_ig(v: &Value, fname: &str, span: Option<Span>) -> Result<i64, RuntimeError> {
    match v {
        Value::Ig(n) => Ok(*n),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("{}() expects integer argument", fname),
            span,
        )),
    }
}

fn expect_f(v: &Value, fname: &str, span: Option<Span>) -> Result<f64, RuntimeError> {
    match v {
        Value::F(x) => Ok(*x),
        Value::Ig(n) => Ok(*n as f64),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("{}() expects numeric argument", fname),
            span,
        )),
    }
}

fn expect_block_id(v: &Value, fname: &str, span: Option<Span>) -> Result<u64, RuntimeError> {
    match v {
        Value::Ptr(id) | Value::Buffer(id) => Ok(*id),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("{}() expects Ptr or Buffer handle", fname),
            span,
        )),
    }
}

/// Push a new active arena frame onto the arena stack and return its handle ID.
pub fn enter_arena() -> u64 {
    let mut g = state().lock().unwrap();
    let aid = g.next_arena;
    g.next_arena += 1;
    g.arena_stack.push(aid);
    g.active_arenas.insert(aid);
    aid
}

/// Pop an arena frame and free every buffer/pointer allocated inside that arena.
pub fn exit_arena(arena_id: u64) {
    let mut g = state().lock().unwrap();
    if let Some(pos) = g.arena_stack.iter().rposition(|&id| id == arena_id) {
        g.arena_stack.remove(pos);
    }
    g.active_arenas.remove(&arena_id);

    let mut freed_now = 0_u64;
    let mut freed_bytes = 0_u64;
    for blk in g.blocks.values_mut() {
        if blk.arena_id == Some(arena_id) && !blk.freed {
            blk.freed = true;
            freed_bytes += blk.data.len() as u64;
            blk.data.clear();
            blk.data.shrink_to_fit();
            freed_now += 1;
        }
    }
    g.live_allocs = g.live_allocs.saturating_sub(freed_now);
    g.freed_allocs += freed_now;
    g.live_bytes = g.live_bytes.saturating_sub(freed_bytes);
    g.arena_cleanups += 1;
}

pub fn alloc_block(
    bytes: usize,
    is_raw: bool,
    arena_override: Option<u64>,
    span: Option<Span>,
) -> Result<u64, RuntimeError> {
    if bytes > 256 * 1024 * 1024 {
        return Err(mem_err("allocation size exceeds 256MB safety cap", span));
    }
    let mut g = state().lock().unwrap();
    let arena_id = match arena_override {
        Some(aid) => {
            if !g.active_arenas.contains(&aid) {
                return Err(mem_err("use-after-free: arena is no longer active", span));
            }
            Some(aid)
        }
        None => g.arena_stack.last().copied(),
    };
    let id = g.next_id;
    g.next_id += 1;
    g.blocks.insert(
        id,
        MemBlock {
            data: vec![0_u8; bytes],
            freed: false,
            is_raw,
            arena_id,
        },
    );
    g.live_allocs += 1;
    g.live_bytes += bytes as u64;
    Ok(id)
}

pub fn free_block(id: u64, span: Option<Span>) -> Result<(), RuntimeError> {
    let mut g = state().lock().unwrap();
    let blk = g
        .blocks
        .get_mut(&id)
        .ok_or_else(|| mem_err("invalid memory handle", span))?;
    if blk.freed {
        return Err(mem_err("double free detected on memory handle", span));
    }
    let len = blk.data.len() as u64;
    blk.freed = true;
    blk.data.clear();
    blk.data.shrink_to_fit();
    g.live_allocs = g.live_allocs.saturating_sub(1);
    g.freed_allocs += 1;
    g.live_bytes = g.live_bytes.saturating_sub(len);
    Ok(())
}

pub fn realloc_block(id: u64, new_bytes: usize, span: Option<Span>) -> Result<u64, RuntimeError> {
    if new_bytes > 256 * 1024 * 1024 {
        return Err(mem_err("reallocation size exceeds 256MB safety cap", span));
    }
    let mut g = state().lock().unwrap();
    let old_blk = g
        .blocks
        .get_mut(&id)
        .ok_or_else(|| mem_err("invalid pointer in realloc", span))?;
    if old_blk.freed {
        return Err(mem_err("use-after-free in realloc", span));
    }
    let old_len = old_blk.data.len();
    let is_raw = old_blk.is_raw;
    let arena_id = old_blk.arena_id;
    let mut new_data = vec![0_u8; new_bytes];
    let copy_len = old_len.min(new_bytes);
    new_data[..copy_len].copy_from_slice(&old_blk.data[..copy_len]);
    old_blk.freed = true;
    old_blk.data.clear();

    let new_id = g.next_id;
    g.next_id += 1;
    g.blocks.insert(
        new_id,
        MemBlock {
            data: new_data,
            freed: false,
            is_raw,
            arena_id,
        },
    );
    g.freed_allocs += 1;
    g.live_bytes = g.live_bytes.saturating_sub(old_len as u64) + new_bytes as u64;
    Ok(new_id)
}

pub fn resize_buffer_in_place(
    id: u64,
    new_bytes: usize,
    span: Option<Span>,
) -> Result<(), RuntimeError> {
    if new_bytes > 256 * 1024 * 1024 {
        return Err(mem_err("buffer resize exceeds 256MB safety cap", span));
    }
    let mut g = state().lock().unwrap();
    let old_len = {
        let blk = g
            .blocks
            .get_mut(&id)
            .ok_or_else(|| mem_err("invalid buffer handle", span))?;
        if blk.freed {
            return Err(mem_err("use-after-free in buffer.resize()", span));
        }
        let ol = blk.data.len();
        blk.data.resize(new_bytes, 0);
        ol
    };
    g.live_bytes = g.live_bytes.saturating_sub(old_len as u64) + new_bytes as u64;
    Ok(())
}

fn read_bytes<const N: usize>(
    id: u64,
    off: i64,
    span: Option<Span>,
) -> Result<[u8; N], RuntimeError> {
    if off < 0 {
        return Err(mem_err("negative byte offset", span));
    }
    let g = state().lock().unwrap();
    let blk = g
        .blocks
        .get(&id)
        .ok_or_else(|| mem_err("invalid memory handle", span))?;
    if blk.freed {
        return Err(mem_err("use-after-free on released memory", span));
    }
    let start = off as usize;
    let end = start
        .checked_add(N)
        .ok_or_else(|| mem_err("memory offset overflow", span))?;
    if end > blk.data.len() {
        return Err(mem_err(
            format!(
                "out-of-bounds memory read: offset {}..{} exceeds {} bytes",
                start,
                end,
                blk.data.len()
            ),
            span,
        ));
    }
    let mut arr = [0_u8; N];
    arr.copy_from_slice(&blk.data[start..end]);
    Ok(arr)
}

fn write_bytes<const N: usize>(
    id: u64,
    off: i64,
    bytes: [u8; N],
    span: Option<Span>,
) -> Result<(), RuntimeError> {
    if off < 0 {
        return Err(mem_err("negative byte offset", span));
    }
    let mut g = state().lock().unwrap();
    let blk = g
        .blocks
        .get_mut(&id)
        .ok_or_else(|| mem_err("invalid memory handle", span))?;
    if blk.freed {
        return Err(mem_err("use-after-free on released memory", span));
    }
    let start = off as usize;
    let end = start
        .checked_add(N)
        .ok_or_else(|| mem_err("memory offset overflow", span))?;
    if end > blk.data.len() {
        return Err(mem_err(
            format!(
                "out-of-bounds memory write: offset {}..{} exceeds {} bytes",
                start,
                end,
                blk.data.len()
            ),
            span,
        ));
    }
    blk.data[start..end].copy_from_slice(&bytes);
    Ok(())
}

pub fn block_len(id: u64, span: Option<Span>) -> Result<i64, RuntimeError> {
    let g = state().lock().unwrap();
    let blk = g
        .blocks
        .get(&id)
        .ok_or_else(|| mem_err("invalid memory handle", span))?;
    if blk.freed {
        return Err(mem_err("use-after-free on released memory", span));
    }
    Ok(blk.data.len() as i64)
}

pub fn is_block_valid(id: u64) -> bool {
    let g = state().lock().unwrap();
    g.blocks.get(&id).is_some_and(|b| !b.freed)
}

pub fn make_weak(v: &Value, span: Option<Span>) -> Result<Value, RuntimeError> {
    match v {
        Value::Instance(inst) => Ok(Value::Weak(WeakRef::Instance(Rc::downgrade(inst)))),
        Value::List(xs) => Ok(Value::Weak(WeakRef::List(Rc::downgrade(xs)))),
        Value::Set(xs) => Ok(Value::Weak(WeakRef::Set(Rc::downgrade(xs)))),
        Value::Map(ps) => Ok(Value::Weak(WeakRef::Map(Rc::downgrade(ps)))),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("cannot create weak reference to '{}'", v.type_name()),
            span,
        )),
    }
}

pub fn weak_get(w: &WeakRef) -> Value {
    let g = state().lock().unwrap();
    match w {
        WeakRef::Instance(p) => match p.upgrade() {
            Some(rc) if !rc.borrow().dropped => Value::Instance(rc),
            _ => Value::Null,
        },
        WeakRef::List(p) => match p.upgrade() {
            Some(rc) if !g.dropped_containers.contains(&(Rc::as_ptr(&rc) as usize)) => {
                Value::List(rc)
            }
            _ => Value::Null,
        },
        WeakRef::Set(p) => match p.upgrade() {
            Some(rc) if !g.dropped_containers.contains(&(Rc::as_ptr(&rc) as usize)) => {
                Value::Set(rc)
            }
            _ => Value::Null,
        },
        WeakRef::Map(p) => match p.upgrade() {
            Some(rc) if !g.dropped_containers.contains(&(Rc::as_ptr(&rc) as usize)) => {
                Value::Map(rc)
            }
            _ => Value::Null,
        },
    }
}

pub fn is_value_alive(v: &Value) -> bool {
    match v {
        Value::Instance(inst) => !inst.borrow().dropped,
        Value::Weak(w) => !matches!(weak_get(w), Value::Null),
        Value::Ptr(id) | Value::Buffer(id) => is_block_valid(*id),
        Value::Arena(aid) => state().lock().unwrap().active_arenas.contains(aid),
        Value::List(rc) => !state()
            .lock()
            .unwrap()
            .dropped_containers
            .contains(&(Rc::as_ptr(rc) as usize)),
        Value::Set(rc) => !state()
            .lock()
            .unwrap()
            .dropped_containers
            .contains(&(Rc::as_ptr(rc) as usize)),
        Value::Map(rc) => !state()
            .lock()
            .unwrap()
            .dropped_containers
            .contains(&(Rc::as_ptr(rc) as usize)),
        _ => true,
    }
}

/// Deterministically drop/release an instance, collection, buffer, or raw pointer.
pub fn drop_value(v: &Value, span: Option<Span>) -> Result<Value, RuntimeError> {
    match v {
        Value::Ptr(id) | Value::Buffer(id) => {
            free_block(*id, span)?;
            Ok(Value::Void)
        }
        Value::Instance(inst) => {
            let mut ib = inst.borrow_mut();
            if ib.dropped {
                return Err(mem_err("double drop on instance", span));
            }
            ib.dropped = true;
            ib.fields.clear();
            let mut g = state().lock().unwrap();
            g.freed_allocs += 1;
            Ok(Value::Void)
        }
        Value::List(xs) => {
            let addr = Rc::as_ptr(xs) as usize;
            xs.borrow_mut().clear();
            let mut g = state().lock().unwrap();
            if !g.dropped_containers.insert(addr) {
                return Err(mem_err("double drop on list", span));
            }
            g.freed_allocs += 1;
            Ok(Value::Void)
        }
        Value::Set(xs) => {
            let addr = Rc::as_ptr(xs) as usize;
            xs.borrow_mut().clear();
            let mut g = state().lock().unwrap();
            if !g.dropped_containers.insert(addr) {
                return Err(mem_err("double drop on set", span));
            }
            g.freed_allocs += 1;
            Ok(Value::Void)
        }
        Value::Map(ps) => {
            let addr = Rc::as_ptr(ps) as usize;
            ps.borrow_mut().clear();
            let mut g = state().lock().unwrap();
            if !g.dropped_containers.insert(addr) {
                return Err(mem_err("double drop on map", span));
            }
            g.freed_allocs += 1;
            Ok(Value::Void)
        }
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("cannot drop primitive value of type '{}'", v.type_name()),
            span,
        )),
    }
}

/// Dispatch methods called on `Weak`, `Buffer`, `Ptr`, or `Arena` handles.
pub fn eval_mem_method(
    target: &Value,
    method: &str,
    args: &[Value],
    span: Option<Span>,
) -> Result<Value, RuntimeError> {
    match target {
        Value::Weak(w) => match method {
            "get" if args.is_empty() => Ok(weak_get(w)),
            "is_alive" if args.is_empty() => Ok(Value::B(!matches!(weak_get(w), Value::Null))),
            _ => Err(RuntimeError::new(
                RuntimeErrorKind::NameError,
                format!("weak has no method '{}'", method),
                span,
            )),
        },
        Value::Arena(aid) => match method {
            "is_active" if args.is_empty() => Ok(Value::B(
                state().lock().unwrap().active_arenas.contains(aid),
            )),
            "alloc" if args.len() == 1 => {
                let sz = expect_ig(&args[0], "arena.alloc", span)?;
                if sz < 0 {
                    return Err(mem_err("allocation size cannot be negative", span));
                }
                Ok(Value::Ptr(alloc_block(
                    sz as usize,
                    true,
                    Some(*aid),
                    span,
                )?))
            }
            "buffer" if args.len() == 1 => {
                let sz = expect_ig(&args[0], "arena.buffer", span)?;
                if sz < 0 {
                    return Err(mem_err("buffer size cannot be negative", span));
                }
                Ok(Value::Buffer(alloc_block(
                    sz as usize,
                    false,
                    Some(*aid),
                    span,
                )?))
            }
            _ => Err(RuntimeError::new(
                RuntimeErrorKind::NameError,
                format!("arena has no method '{}'", method),
                span,
            )),
        },
        Value::Buffer(id) => match method {
            "len" if args.is_empty() => Ok(Value::Ig(block_len(*id, span)?)),
            "is_valid" if args.is_empty() => Ok(Value::B(is_block_valid(*id))),
            "free" if args.is_empty() => {
                free_block(*id, span)?;
                Ok(Value::Void)
            }
            "resize" if args.len() == 1 => {
                let n = expect_ig(&args[0], "buffer.resize", span)?;
                if n < 0 {
                    return Err(mem_err("buffer size cannot be negative", span));
                }
                resize_buffer_in_place(*id, n as usize, span)?;
                Ok(Value::Void)
            }
            "read_u8" | "read_byte" if args.len() == 1 => {
                let off = expect_ig(&args[0], method, span)?;
                let b = read_bytes::<1>(*id, off, span)?;
                Ok(Value::Ig(b[0] as i64))
            }
            "write_u8" | "write_byte" if args.len() == 2 => {
                let off = expect_ig(&args[0], method, span)?;
                let val = expect_ig(&args[1], method, span)?;
                write_bytes::<1>(*id, off, [(val & 0xff) as u8], span)?;
                Ok(Value::Void)
            }
            "read_ig" if args.len() == 1 => {
                let off = expect_ig(&args[0], method, span)?;
                let b = read_bytes::<8>(*id, off, span)?;
                Ok(Value::Ig(i64::from_le_bytes(b)))
            }
            "write_ig" if args.len() == 2 => {
                let off = expect_ig(&args[0], method, span)?;
                let val = expect_ig(&args[1], method, span)?;
                write_bytes::<8>(*id, off, val.to_le_bytes(), span)?;
                Ok(Value::Void)
            }
            "read_f" if args.len() == 1 => {
                let off = expect_ig(&args[0], method, span)?;
                let b = read_bytes::<8>(*id, off, span)?;
                Ok(Value::F(f64::from_le_bytes(b)))
            }
            "write_f" if args.len() == 2 => {
                let off = expect_ig(&args[0], method, span)?;
                let val = expect_f(&args[1], method, span)?;
                write_bytes::<8>(*id, off, val.to_le_bytes(), span)?;
                Ok(Value::Void)
            }
            _ => Err(RuntimeError::new(
                RuntimeErrorKind::NameError,
                format!("buffer has no method '{}'", method),
                span,
            )),
        },
        Value::Ptr(id) => match method {
            "is_valid" if args.is_empty() => Ok(Value::B(is_block_valid(*id))),
            "len" if args.is_empty() => Ok(Value::Ig(block_len(*id, span)?)),
            _ => Err(RuntimeError::new(
                RuntimeErrorKind::NameError,
                format!("ptr has no method '{}'", method),
                span,
            )),
        },
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            "not a memory handle",
            span,
        )),
    }
}

/// Dispatch `mem.*` module calls.
pub fn call_mem(fname: &str, args: &[Value], span: Option<Span>) -> Result<Value, RuntimeError> {
    match fname {
        "weak" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.weak(obj) expects 1 argument",
                    span,
                ));
            }
            make_weak(&args[0], span)
        }
        "drop" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.drop(obj) expects 1 argument",
                    span,
                ));
            }
            drop_value(&args[0], span)
        }
        "is_alive" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.is_alive(obj) expects 1 argument",
                    span,
                ));
            }
            Ok(Value::B(is_value_alive(&args[0])))
        }
        "buffer" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.buffer(bytes) expects 1 argument",
                    span,
                ));
            }
            let n = expect_ig(&args[0], "mem.buffer", span)?;
            if n < 0 {
                return Err(mem_err("buffer size cannot be negative", span));
            }
            Ok(Value::Buffer(alloc_block(n as usize, false, None, span)?))
        }
        "alloc" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.alloc(bytes) expects 1 argument",
                    span,
                ));
            }
            let n = expect_ig(&args[0], "mem.alloc", span)?;
            if n < 0 {
                return Err(mem_err("allocation size cannot be negative", span));
            }
            Ok(Value::Ptr(alloc_block(n as usize, true, None, span)?))
        }
        "realloc" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.realloc(ptr, new_bytes) expects 2 arguments",
                    span,
                ));
            }
            let id = expect_block_id(&args[0], "mem.realloc", span)?;
            let n = expect_ig(&args[1], "mem.realloc", span)?;
            if n < 0 {
                return Err(mem_err("reallocation size cannot be negative", span));
            }
            Ok(Value::Ptr(realloc_block(id, n as usize, span)?))
        }
        "free" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.free(ptr) expects 1 argument",
                    span,
                ));
            }
            let id = expect_block_id(&args[0], "mem.free", span)?;
            free_block(id, span)?;
            Ok(Value::Void)
        }
        "read_byte" | "read_u8" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.read_byte(ptr, offset) expects 2 arguments",
                    span,
                ));
            }
            let id = expect_block_id(&args[0], fname, span)?;
            let off = expect_ig(&args[1], fname, span)?;
            Ok(Value::Ig(read_bytes::<1>(id, off, span)?[0] as i64))
        }
        "write_byte" | "write_u8" => {
            if args.len() != 3 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.write_byte(ptr, offset, val) expects 3 arguments",
                    span,
                ));
            }
            let id = expect_block_id(&args[0], fname, span)?;
            let off = expect_ig(&args[1], fname, span)?;
            let val = expect_ig(&args[2], fname, span)?;
            write_bytes::<1>(id, off, [(val & 0xff) as u8], span)?;
            Ok(Value::Void)
        }
        "read_ig" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.read_ig(ptr, offset) expects 2 arguments",
                    span,
                ));
            }
            let id = expect_block_id(&args[0], fname, span)?;
            let off = expect_ig(&args[1], fname, span)?;
            Ok(Value::Ig(i64::from_le_bytes(read_bytes::<8>(
                id, off, span,
            )?)))
        }
        "write_ig" => {
            if args.len() != 3 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.write_ig(ptr, offset, val) expects 3 arguments",
                    span,
                ));
            }
            let id = expect_block_id(&args[0], fname, span)?;
            let off = expect_ig(&args[1], fname, span)?;
            let val = expect_ig(&args[2], fname, span)?;
            write_bytes::<8>(id, off, val.to_le_bytes(), span)?;
            Ok(Value::Void)
        }
        "read_f" => {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.read_f(ptr, offset) expects 2 arguments",
                    span,
                ));
            }
            let id = expect_block_id(&args[0], fname, span)?;
            let off = expect_ig(&args[1], fname, span)?;
            Ok(Value::F(f64::from_le_bytes(read_bytes::<8>(
                id, off, span,
            )?)))
        }
        "write_f" => {
            if args.len() != 3 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.write_f(ptr, offset, val) expects 3 arguments",
                    span,
                ));
            }
            let id = expect_block_id(&args[0], fname, span)?;
            let off = expect_ig(&args[1], fname, span)?;
            let val = expect_f(&args[2], fname, span)?;
            write_bytes::<8>(id, off, val.to_le_bytes(), span)?;
            Ok(Value::Void)
        }
        "copy" => {
            if args.len() != 3 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.copy(dst, src, bytes) expects 3 arguments",
                    span,
                ));
            }
            let dst = expect_block_id(&args[0], fname, span)?;
            let src = expect_block_id(&args[1], fname, span)?;
            let count = expect_ig(&args[2], fname, span)?;
            if count < 0 {
                return Err(mem_err("mem.copy byte count cannot be negative", span));
            }
            let n = count as usize;
            let mut g = state().lock().unwrap();
            let src_slice = {
                let sblk = g
                    .blocks
                    .get(&src)
                    .ok_or_else(|| mem_err("invalid source ptr", span))?;
                if sblk.freed {
                    return Err(mem_err("use-after-free on source ptr in mem.copy", span));
                }
                if n > sblk.data.len() {
                    return Err(mem_err("mem.copy source out of bounds", span));
                }
                sblk.data[..n].to_vec()
            };
            let dblk = g
                .blocks
                .get_mut(&dst)
                .ok_or_else(|| mem_err("invalid dest ptr", span))?;
            if dblk.freed {
                return Err(mem_err("use-after-free on dest ptr in mem.copy", span));
            }
            if n > dblk.data.len() {
                return Err(mem_err("mem.copy destination out of bounds", span));
            }
            dblk.data[..n].copy_from_slice(&src_slice);
            Ok(Value::Void)
        }
        "is_valid" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.is_valid(ptr) expects 1 argument",
                    span,
                ));
            }
            let id = expect_block_id(&args[0], fname, span)?;
            Ok(Value::B(is_block_valid(id)))
        }
        "addr" => {
            if args.len() != 1 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.addr(ptr) expects 1 argument",
                    span,
                ));
            }
            let id = expect_block_id(&args[0], fname, span)?;
            Ok(Value::Ig(id as i64))
        }
        "collect" => {
            if !args.is_empty() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.collect() takes no arguments",
                    span,
                ));
            }
            let mut g = state().lock().unwrap();
            let before = g.blocks.len();
            g.blocks.retain(|_, b| !b.freed);
            let reclaimed = (before - g.blocks.len()) as i64;
            Ok(Value::Ig(reclaimed))
        }
        "stats" => {
            if !args.is_empty() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "mem.stats() takes no arguments",
                    span,
                ));
            }
            let g = state().lock().unwrap();
            Ok(Value::Map(Rc::new(RefCell::new(vec![
                (
                    Value::S("live_allocs".into()),
                    Value::Ig(g.live_allocs as i64),
                ),
                (
                    Value::S("freed_allocs".into()),
                    Value::Ig(g.freed_allocs as i64),
                ),
                (
                    Value::S("live_bytes".into()),
                    Value::Ig(g.live_bytes as i64),
                ),
                (
                    Value::S("arenas_active".into()),
                    Value::Ig(g.active_arenas.len() as i64),
                ),
                (
                    Value::S("arena_cleanups".into()),
                    Value::Ig(g.arena_cleanups as i64),
                ),
            ]))))
        }
        other => Err(RuntimeError::new(
            RuntimeErrorKind::NameError,
            format!("mem has no function '{}'", other),
            span,
        )),
    }
}
