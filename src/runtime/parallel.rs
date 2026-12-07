use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc, Condvar, Mutex, OnceLock,
};
use std::thread;

use crate::ast::{BinaryOp, Expr, ExprKind, Param, Stmt, StmtKind, UnaryOp};
use crate::diagnostics::Span;
use crate::runtime::bigint::BigInt;
use crate::runtime::{
    add_values, cmp_values, div_values, floor_div_values, mod_values, mul_values, pow_values,
    sub_values, Binding, CancellationTokenInner, ChannelInner, Env, FnBody, FunctionDef,
    RuntimeError, RuntimeErrorKind, SemaphoreInner, TaskHandle, TaskInner, Value,
};

const FIXED_CHUNK_SIZE: usize = 64;

type JobFn = Box<dyn FnOnce() + Send + 'static>;

struct PoolState {
    queue: Vec<JobFn>,
    idle_workers: usize,
    shutdown: bool,
}

/// Reusable CPU thread pool for `par for`, `parallel.*`, `spawn`, and non-blocking `async fn`.
pub struct WorkerPool {
    state: Arc<(Mutex<PoolState>, Condvar)>,
    workers: Vec<thread::JoinHandle<()>>,
}

impl WorkerPool {
    pub fn new(num_threads: usize) -> Self {
        let count = num_threads.max(1);
        let state = Arc::new((
            Mutex::new(PoolState {
                queue: Vec::new(),
                idle_workers: 0,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let mut workers = Vec::with_capacity(count);
        for _ in 0..count {
            let pair = Arc::clone(&state);
            workers.push(thread::spawn(move || {
                let (lock, cvar) = &*pair;
                loop {
                    let job = {
                        let mut guard = lock.lock().unwrap();
                        guard.idle_workers += 1;
                        while guard.queue.is_empty() && !guard.shutdown {
                            guard = cvar.wait(guard).unwrap();
                        }
                        guard.idle_workers = guard.idle_workers.saturating_sub(1);
                        if guard.shutdown && guard.queue.is_empty() {
                            return;
                        }
                        guard.queue.remove(0)
                    };
                    job();
                }
            }));
        }
        Self { state, workers }
    }

    pub fn global() -> &'static Self {
        static POOL: OnceLock<WorkerPool> = OnceLock::new();
        POOL.get_or_init(|| {
            let n = thread::available_parallelism()
                .map(|p| p.get())
                .unwrap_or(4)
                .max(4);
            WorkerPool::new(n)
        })
    }

    /// Submit a fire-and-forget job onto an idle pool worker (or overflow thread if all workers are busy).
    pub fn submit<F>(&self, job: F)
    where
        F: FnOnce() + Send + 'static,
    {
        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock().unwrap();
        if !guard.shutdown && guard.idle_workers > guard.queue.len() {
            guard.queue.push(Box::new(job));
            cvar.notify_one();
            return;
        }
        drop(guard);
        let _ = thread::Builder::new()
            .stack_size(4 * 1024 * 1024)
            .spawn(job);
    }

    /// Execute independent indexed tasks on the reusable worker pool and return results in index order.
    pub fn map_indexed<T: Send + 'static, F>(&self, jobs: Vec<F>) -> Vec<T>
    where
        F: FnOnce() -> T + Send + 'static,
    {
        if jobs.is_empty() {
            return Vec::new();
        }
        if jobs.len() == 1 {
            return jobs.into_iter().map(|f| f()).collect();
        }

        let total = jobs.len();
        let results: Arc<Mutex<Vec<Option<T>>>> =
            Arc::new(Mutex::new((0..total).map(|_| None).collect()));
        let done_pair = Arc::new((Mutex::new(0usize), Condvar::new()));

        {
            let (lock, cvar) = &*self.state;
            let mut guard = lock.lock().unwrap();
            for (idx, job) in jobs.into_iter().enumerate() {
                let res_ref = Arc::clone(&results);
                let done_ref = Arc::clone(&done_pair);
                guard.queue.push(Box::new(move || {
                    let val = job();
                    {
                        let mut r = res_ref.lock().unwrap();
                        r[idx] = Some(val);
                    }
                    let (dl, dc) = &*done_ref;
                    let mut count = dl.lock().unwrap();
                    *count += 1;
                    if *count == total {
                        dc.notify_all();
                    }
                }));
            }
            cvar.notify_all();
        }

        let (dl, dc) = &*done_pair;
        let mut count = dl.lock().unwrap();
        while *count < total {
            count = dc.wait(count).unwrap();
        }

        let mut guard = results.lock().unwrap();
        guard.iter_mut().map(|slot| slot.take().unwrap()).collect()
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.state;
        {
            let mut guard = lock.lock().unwrap();
            guard.shutdown = true;
            cvar.notify_all();
        }
        while let Some(w) = self.workers.pop() {
            let _ = w.join();
        }
    }
}

/// Thread-safe snapshot of a Nova runtime value for parallel worker execution.
#[derive(Debug, Clone)]
pub enum SyncValue {
    Ig(i64),
    F(f64),
    Big(BigInt),
    Cx(f64, f64),
    C(char),
    B(bool),
    S(String),
    Null,
    List(Vec<SyncValue>),
    Tuple(Vec<SyncValue>),
    Set(Vec<SyncValue>),
    Map(Vec<(SyncValue, SyncValue)>),
    Function(Arc<SyncFn>),
    Channel(Arc<ChannelInner>),
    MutexObj(Arc<Mutex<SyncValue>>),
    AtomicObj(Arc<AtomicI64>),
    SemaphoreObj(Arc<SemaphoreInner>),
    CancellationToken(Arc<CancellationTokenInner>),
    BuiltinModule(String),
    NativeFn(String),
    Task(Arc<TaskInner>),
    Void,
}

#[derive(Debug, Clone)]
pub struct SyncFn {
    pub name: String,
    pub params: Vec<Param>,
    pub body: SyncFnBody,
    pub captured: HashMap<String, SyncValue>,
}

#[derive(Debug, Clone)]
pub enum SyncFnBody {
    Block(Vec<Stmt>),
    Expr(Box<Expr>),
}

impl SyncValue {
    pub fn from_value(v: &Value, span: Option<Span>) -> Result<Self, RuntimeError> {
        let mut seen = HashMap::new();
        Self::from_value_seen(v, span, &mut seen)
    }

    fn from_value_seen(
        v: &Value,
        span: Option<Span>,
        fn_cache: &mut HashMap<usize, Option<Arc<SyncFn>>>,
    ) -> Result<Self, RuntimeError> {
        match v {
            Value::Ig(n) => Ok(SyncValue::Ig(*n)),
            Value::F(x) => Ok(SyncValue::F(*x)),
            Value::Big(b) => Ok(SyncValue::Big(b.clone())),
            Value::Cx(r, i) => Ok(SyncValue::Cx(*r, *i)),
            Value::C(ch) => Ok(SyncValue::C(*ch)),
            Value::B(b) => Ok(SyncValue::B(*b)),
            Value::S(s) => Ok(SyncValue::S(s.clone())),
            Value::Null => Ok(SyncValue::Null),
            Value::Channel(ch) => Ok(SyncValue::Channel(Arc::clone(ch))),
            Value::MutexObj(m) => Ok(SyncValue::MutexObj(Arc::clone(m))),
            Value::AtomicObj(a) => Ok(SyncValue::AtomicObj(Arc::clone(a))),
            Value::SemaphoreObj(s) => Ok(SyncValue::SemaphoreObj(Arc::clone(s))),
            Value::CancellationToken(t) => Ok(SyncValue::CancellationToken(Arc::clone(t))),
            Value::Module(m)
                if {
                    let parts: Vec<String> = m.name.split('.').map(String::from).collect();
                    crate::modules::ModuleRegistry::builtin_module(&parts).is_some()
                } =>
            {
                Ok(SyncValue::BuiltinModule(m.name.clone()))
            }
            Value::NativeFn(n) => Ok(SyncValue::NativeFn(n.clone())),
            Value::Task(TaskHandle::Sync(t)) => Ok(SyncValue::Task(Arc::clone(t))),
            Value::Void => Ok(SyncValue::Void),
            Value::List(items) => {
                let mut out = Vec::with_capacity(items.borrow().len());
                for item in items.borrow().iter() {
                    out.push(Self::from_value_seen(item, span, fn_cache)?);
                }
                Ok(SyncValue::List(out))
            }
            Value::Tuple(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(Self::from_value_seen(item, span, fn_cache)?);
                }
                Ok(SyncValue::Tuple(out))
            }
            Value::Set(items) => {
                let mut out = Vec::with_capacity(items.borrow().len());
                for item in items.borrow().iter() {
                    out.push(Self::from_value_seen(item, span, fn_cache)?);
                }
                Ok(SyncValue::Set(out))
            }
            Value::Map(pairs) => {
                let mut out = Vec::with_capacity(pairs.borrow().len());
                for (k, val) in pairs.borrow().iter() {
                    out.push((
                        Self::from_value_seen(k, span, fn_cache)?,
                        Self::from_value_seen(val, span, fn_cache)?,
                    ));
                }
                Ok(SyncValue::Map(out))
            }
            Value::Function(f) => {
                let ptr = Rc::as_ptr(f) as usize;
                if let Some(entry) = fn_cache.get(&ptr) {
                    return Ok(match entry {
                        Some(arc) => SyncValue::Function(Arc::clone(arc)),
                        None => SyncValue::Null,
                    });
                }
                fn_cache.insert(ptr, None);
                let arc = Arc::new(snapshot_fn_seen(f, span, fn_cache)?);
                fn_cache.insert(ptr, Some(Arc::clone(&arc)));
                Ok(SyncValue::Function(arc))
            }
            other => Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!(
                    "cannot share value of type '{}' across parallel tasks",
                    other.type_name()
                ),
                span,
            )),
        }
    }

    pub fn to_value(&self) -> Value {
        self.to_value_with_parent(None)
    }

    pub fn to_value_with_parent(&self, parent: Option<&Rc<RefCell<Env>>>) -> Value {
        match self {
            SyncValue::Ig(n) => Value::Ig(*n),
            SyncValue::F(x) => Value::F(*x),
            SyncValue::Big(b) => Value::Big(b.clone()),
            SyncValue::Cx(r, i) => Value::Cx(*r, *i),
            SyncValue::C(ch) => Value::C(*ch),
            SyncValue::B(b) => Value::B(*b),
            SyncValue::S(s) => Value::S(s.clone()),
            SyncValue::Null => Value::Null,
            SyncValue::List(items) => Value::List(Rc::new(RefCell::new(
                items
                    .iter()
                    .map(|i| i.to_value_with_parent(parent))
                    .collect(),
            ))),
            SyncValue::Tuple(items) => Value::Tuple(
                items
                    .iter()
                    .map(|i| i.to_value_with_parent(parent))
                    .collect(),
            ),
            SyncValue::Set(items) => Value::Set(Rc::new(RefCell::new(
                items
                    .iter()
                    .map(|i| i.to_value_with_parent(parent))
                    .collect(),
            ))),
            SyncValue::Map(pairs) => Value::Map(Rc::new(RefCell::new(
                pairs
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.to_value_with_parent(parent),
                            v.to_value_with_parent(parent),
                        )
                    })
                    .collect(),
            ))),
            SyncValue::Function(f) => {
                let closure_env = Env::new(parent.cloned());
                {
                    let mut ce = closure_env.borrow_mut();
                    for (k, v) in &f.captured {
                        ce.vars.insert(
                            k.clone(),
                            Binding {
                                value: v.to_value_with_parent(parent),
                                static_type: None,
                            },
                        );
                    }
                }
                Value::Function(Rc::new(FunctionDef {
                    name: f.name.clone(),
                    type_params: Vec::new(),
                    params: f.params.clone(),
                    return_type: None,
                    body: match &f.body {
                        SyncFnBody::Block(b) => FnBody::Block(b.clone()),
                        SyncFnBody::Expr(e) => FnBody::Expr(e.clone()),
                    },
                    closure_env,
                    is_async: false,
                    owner_class: None,
                }))
            }
            SyncValue::Channel(ch) => Value::Channel(Arc::clone(ch)),
            SyncValue::MutexObj(m) => Value::MutexObj(Arc::clone(m)),
            SyncValue::AtomicObj(a) => Value::AtomicObj(Arc::clone(a)),
            SyncValue::SemaphoreObj(s) => Value::SemaphoreObj(Arc::clone(s)),
            SyncValue::CancellationToken(t) => Value::CancellationToken(Arc::clone(t)),
            SyncValue::BuiltinModule(name) => {
                let parts: Vec<String> = name.split('.').map(String::from).collect();
                if let Some(m) = crate::modules::ModuleRegistry::builtin_module(&parts) {
                    Value::Module(m)
                } else {
                    Value::Null
                }
            }
            SyncValue::NativeFn(n) => Value::NativeFn(n.clone()),
            SyncValue::Task(t) => Value::Task(TaskHandle::Sync(Arc::clone(t))),
            SyncValue::Void => Value::Void,
        }
    }
}

pub fn snapshot_env(
    env: &Env,
    span: Option<Span>,
) -> Result<HashMap<String, SyncValue>, RuntimeError> {
    let mut fn_cache = HashMap::new();
    snapshot_env_seen(env, span, &mut fn_cache)
}

fn snapshot_env_seen(
    env: &Env,
    span: Option<Span>,
    fn_cache: &mut HashMap<usize, Option<Arc<SyncFn>>>,
) -> Result<HashMap<String, SyncValue>, RuntimeError> {
    let mut out = if let Some(ref parent) = env.parent {
        snapshot_env_seen(&parent.borrow(), span, fn_cache)?
    } else {
        HashMap::new()
    };
    for (k, b) in &env.vars {
        if let Value::Function(ref f) = b.value {
            let ptr = Rc::as_ptr(f) as usize;
            if let Some(None) = fn_cache.get(&ptr) {
                continue;
            }
        }
        if let Ok(sv) = SyncValue::from_value_seen(&b.value, span, fn_cache) {
            out.insert(k.clone(), sv);
        }
    }
    Ok(out)
}

fn snapshot_fn(f: &FunctionDef, span: Option<Span>) -> Result<SyncFn, RuntimeError> {
    let mut fn_cache = HashMap::new();
    snapshot_fn_seen(f, span, &mut fn_cache)
}

fn snapshot_fn_seen(
    f: &FunctionDef,
    span: Option<Span>,
    fn_cache: &mut HashMap<usize, Option<Arc<SyncFn>>>,
) -> Result<SyncFn, RuntimeError> {
    let captured = snapshot_env_seen(&f.closure_env.borrow(), span, fn_cache)?;
    let body = match &f.body {
        FnBody::Block(stmts) => SyncFnBody::Block(stmts.clone()),
        FnBody::Expr(e) => SyncFnBody::Expr(e.clone()),
    };
    Ok(SyncFn {
        name: f.name.clone(),
        params: f.params.clone(),
        body,
        captured,
    })
}

/// Binary-tree associative merge preserving exact deterministic index order (independent of thread scheduling).
fn binary_tree_merge<T, F>(mut items: Vec<T>, merge: F) -> Result<T, RuntimeError>
where
    F: Fn(T, T) -> Result<T, RuntimeError>,
{
    assert!(!items.is_empty());
    while items.len() > 1 {
        let mut next = Vec::with_capacity(items.len().div_ceil(2));
        let mut iter = items.into_iter();
        while let Some(left) = iter.next() {
            if let Some(right) = iter.next() {
                next.push(merge(left, right)?);
            } else {
                next.push(left);
            }
        }
        items = next;
    }
    Ok(items.into_iter().next().unwrap())
}

/// Deterministic `parallel.sum(items)` (PDF p. 28).
pub fn parallel_sum(items: &[Value], span: Option<Span>) -> Result<Value, RuntimeError> {
    if items.is_empty() {
        return Ok(Value::Ig(0));
    }
    let sync_items: Vec<SyncValue> = items
        .iter()
        .map(|v| SyncValue::from_value(v, span))
        .collect::<Result<_, _>>()?;

    let chunks: Vec<Vec<SyncValue>> = sync_items
        .chunks(FIXED_CHUNK_SIZE)
        .map(|c| c.to_vec())
        .collect();

    let jobs: Vec<_> = chunks
        .into_iter()
        .map(|chunk| {
            move || -> Result<SyncValue, RuntimeError> {
                let mut iter = chunk.into_iter();
                let mut acc = iter.next().unwrap().to_value();
                for item in iter {
                    acc = add_values(&acc, &item.to_value(), span)?;
                }
                SyncValue::from_value(&acc, span)
            }
        })
        .collect();

    let partials = WorkerPool::global()
        .map_indexed(jobs)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;

    let final_val = binary_tree_merge(partials, |a, b| {
        let sum = add_values(&a.to_value(), &b.to_value(), span)?;
        SyncValue::from_value(&sum, span)
    })?;
    Ok(final_val.to_value())
}

/// Deterministic `parallel.min(items)` / `parallel.max(items)` (PDF p. 28).
pub fn parallel_minmax(
    items: &[Value],
    is_max: bool,
    span: Option<Span>,
) -> Result<Value, RuntimeError> {
    if items.is_empty() {
        return Err(RuntimeError::new(
            RuntimeErrorKind::EmptyCollectionError,
            format!(
                "parallel.{}() called on empty collection",
                if is_max { "max" } else { "min" }
            ),
            span,
        ));
    }
    let sync_items: Vec<SyncValue> = items
        .iter()
        .map(|v| SyncValue::from_value(v, span))
        .collect::<Result<_, _>>()?;

    let chunks: Vec<Vec<SyncValue>> = sync_items
        .chunks(FIXED_CHUNK_SIZE)
        .map(|c| c.to_vec())
        .collect();

    let jobs: Vec<_> = chunks
        .into_iter()
        .map(|chunk| {
            move || -> Result<SyncValue, RuntimeError> {
                let mut iter = chunk.into_iter();
                let mut best = iter.next().unwrap().to_value();
                for item in iter {
                    let v = item.to_value();
                    let ord = cmp_values(&v, &best, span)?;
                    if (is_max && ord.is_gt()) || (!is_max && ord.is_lt()) {
                        best = v;
                    }
                }
                SyncValue::from_value(&best, span)
            }
        })
        .collect();

    let partials = WorkerPool::global()
        .map_indexed(jobs)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;

    let final_val = binary_tree_merge(partials, |a, b| {
        let av = a.to_value();
        let bv = b.to_value();
        let ord = cmp_values(&av, &bv, span)?;
        if (is_max && ord.is_gt()) || (!is_max && ord.is_lt()) {
            Ok(a)
        } else {
            Ok(b)
        }
    })?;
    Ok(final_val.to_value())
}

/// Deterministic `parallel.count(items, fn)` (PDF p. 28).
pub fn parallel_count(
    items: &[Value],
    pred: &FunctionDef,
    span: Option<Span>,
) -> Result<Value, RuntimeError> {
    if items.is_empty() {
        return Ok(Value::Ig(0));
    }
    let sync_items: Vec<SyncValue> = items
        .iter()
        .map(|v| SyncValue::from_value(v, span))
        .collect::<Result<_, _>>()?;
    let sync_fn = Arc::new(snapshot_fn(pred, span)?);

    let chunks: Vec<Vec<SyncValue>> = sync_items
        .chunks(FIXED_CHUNK_SIZE)
        .map(|c| c.to_vec())
        .collect();

    let jobs: Vec<_> = chunks
        .into_iter()
        .map(|chunk| {
            let fn_ref = Arc::clone(&sync_fn);
            move || -> Result<i64, RuntimeError> {
                let mut count = 0i64;
                for item in chunk {
                    let res = eval_sync_fn(&fn_ref, vec![item], span)?;
                    match res {
                        SyncValue::B(true) => count += 1,
                        SyncValue::B(false) => {}
                        other => {
                            return Err(RuntimeError::new(
                                RuntimeErrorKind::TypeError,
                                format!(
                                    "parallel.count() predicate must return boolean 'b', found '{}'",
                                    other.to_value().type_name()
                                ),
                                span,
                            ));
                        }
                    }
                }
                Ok(count)
            }
        })
        .collect();

    let partials = WorkerPool::global()
        .map_indexed(jobs)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;

    let total = binary_tree_merge(partials, |a, b| {
        a.checked_add(b).ok_or_else(|| {
            RuntimeError::new(
                RuntimeErrorKind::OverflowError,
                "integer overflow in parallel.count()",
                span,
            )
        })
    })?;
    Ok(Value::Ig(total))
}

/// Execute `par for` iterations across the reusable CPU worker pool, returning chunk stdout bytes.
pub fn parallel_for_exec(
    var: &str,
    items: Vec<SyncValue>,
    filter: Option<Expr>,
    body: Vec<Stmt>,
    captured: HashMap<String, SyncValue>,
) -> Result<Vec<u8>, RuntimeError> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let captured_arc = Arc::new(captured);
    let filter_arc = Arc::new(filter);
    let body_arc = Arc::new(body);
    let var_name = Arc::new(var.to_string());

    let chunks: Vec<Vec<SyncValue>> = items.chunks(FIXED_CHUNK_SIZE).map(|c| c.to_vec()).collect();
    let jobs: Vec<_> = chunks
        .into_iter()
        .map(|chunk| {
            let cap = Arc::clone(&captured_arc);
            let flt = Arc::clone(&filter_arc);
            let bdy = Arc::clone(&body_arc);
            let vn = Arc::clone(&var_name);
            move || -> Result<Vec<u8>, RuntimeError> {
                let mut local_env = (*cap).clone();
                let mut out_buf = Vec::new();
                for item in chunk {
                    local_env.insert((*vn).clone(), item);
                    if let Some(ref f_expr) = *flt {
                        let keep = eval_sync_expr(f_expr, &local_env, &mut out_buf)?;
                        match keep {
                            SyncValue::B(true) => {}
                            SyncValue::B(false) => continue,
                            other => {
                                return Err(RuntimeError::new(
                                    RuntimeErrorKind::TypeError,
                                    format!(
                                        "for filter condition must be boolean 'b', found '{}'",
                                        other.to_value().type_name()
                                    ),
                                    Some(f_expr.span),
                                ));
                            }
                        }
                    }
                    match exec_sync_block(&bdy, &mut local_env, &mut out_buf)? {
                        SyncFlow::None | SyncFlow::Skip => {}
                        SyncFlow::Stop | SyncFlow::Return(_) => break,
                    }
                }
                Ok(out_buf)
            }
        })
        .collect();

    let chunk_outputs = WorkerPool::global()
        .map_indexed(jobs)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;

    let mut combined = Vec::new();
    for buf in chunk_outputs {
        combined.extend(buf);
    }
    Ok(combined)
}

enum SyncFlow {
    None,
    Return(SyncValue),
    Skip,
    Stop,
}

fn eval_sync_fn(
    f: &SyncFn,
    args: Vec<SyncValue>,
    span: Option<Span>,
) -> Result<SyncValue, RuntimeError> {
    if args.len() > f.params.len() {
        return Err(RuntimeError::new(
            RuntimeErrorKind::ValueError,
            format!("too many arguments for '{}'", f.name),
            span,
        ));
    }
    let mut env = f.captured.clone();
    env.insert(f.name.clone(), SyncValue::Function(Arc::new(f.clone())));
    let mut dummy_out = Vec::new();
    for (i, param) in f.params.iter().enumerate() {
        if let Some(val) = args.get(i) {
            env.insert(param.name.clone(), val.clone());
        } else if let Some(ref def) = param.default {
            let v = eval_sync_expr(def, &f.captured, &mut dummy_out)?;
            env.insert(param.name.clone(), v);
        } else {
            return Err(RuntimeError::new(
                RuntimeErrorKind::ValueError,
                format!("missing required argument '{}'", param.name),
                span,
            ));
        }
    }

    match &f.body {
        SyncFnBody::Expr(expr) => eval_sync_expr(expr, &env, &mut dummy_out),
        SyncFnBody::Block(stmts) => match exec_sync_block(stmts, &mut env, &mut dummy_out)? {
            SyncFlow::Return(v) => Ok(v),
            _ => Ok(SyncValue::Null),
        },
    }
}

fn exec_sync_block(
    stmts: &[Stmt],
    env: &mut HashMap<String, SyncValue>,
    out_buf: &mut Vec<u8>,
) -> Result<SyncFlow, RuntimeError> {
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::Assign { name, value, .. } => {
                let v = eval_sync_expr(value, env, out_buf)?;
                env.insert(name.clone(), v);
            }
            StmtKind::If {
                branches,
                else_body,
            }
            | StmtKind::Check {
                branches,
                else_body,
            } => {
                let mut ran = false;
                for (c, b) in branches {
                    if let SyncValue::B(true) = eval_sync_expr(c, env, out_buf)? {
                        ran = true;
                        match exec_sync_block(b, env, out_buf)? {
                            SyncFlow::None => {}
                            cf => return Ok(cf),
                        }
                        break;
                    }
                }
                if !ran {
                    if let Some(eb) = else_body {
                        match exec_sync_block(eb, env, out_buf)? {
                            SyncFlow::None => {}
                            cf => return Ok(cf),
                        }
                    }
                }
            }
            StmtKind::For {
                var,
                var_pattern: _,
                iter,
                filter,
                body,
            }
            | StmtKind::ParallelFor {
                var,
                iter,
                filter,
                body,
            } => {
                let items = eval_sync_iterable(iter, env, out_buf)?;
                for item in items {
                    env.insert(var.clone(), item);
                    if let Some(f_expr) = filter {
                        if let SyncValue::B(false) = eval_sync_expr(f_expr, env, out_buf)? {
                            continue;
                        }
                    }
                    match exec_sync_block(body, env, out_buf)? {
                        SyncFlow::None | SyncFlow::Skip => {}
                        SyncFlow::Stop => break,
                        SyncFlow::Return(v) => return Ok(SyncFlow::Return(v)),
                    }
                }
            }
            StmtKind::Return { values } => {
                let val = if values.is_empty() {
                    SyncValue::Null
                } else if values.len() == 1 {
                    eval_sync_expr(&values[0], env, out_buf)?
                } else {
                    let mut vs = Vec::with_capacity(values.len());
                    for v in values {
                        vs.push(eval_sync_expr(v, env, out_buf)?);
                    }
                    SyncValue::Tuple(vs)
                };
                return Ok(SyncFlow::Return(val));
            }
            StmtKind::Skip => return Ok(SyncFlow::Skip),
            StmtKind::Stop => return Ok(SyncFlow::Stop),
            StmtKind::ExprStmt(e) => {
                eval_sync_expr(e, env, out_buf)?;
            }
            _ => {}
        }
    }
    Ok(SyncFlow::None)
}

fn eval_sync_expr(
    expr: &Expr,
    env: &HashMap<String, SyncValue>,
    out_buf: &mut Vec<u8>,
) -> Result<SyncValue, RuntimeError> {
    match &expr.kind {
        ExprKind::Int(n) => Ok(SyncValue::Ig(*n)),
        ExprKind::Float(x) => Ok(SyncValue::F(*x)),
        ExprKind::BigInt(raw) => {
            Ok(SyncValue::Big(BigInt::parse(raw).map_err(|e| {
                RuntimeError::new(RuntimeErrorKind::ValueError, e, Some(expr.span))
            })?))
        }
        ExprKind::Imag(im) => Ok(SyncValue::Cx(0.0, *im)),
        ExprKind::Bool(b) => Ok(SyncValue::B(*b)),
        ExprKind::Str(s) => Ok(SyncValue::S(s.clone())),
        ExprKind::Null => Ok(SyncValue::Null),
        ExprKind::Await(inner) => {
            let v = eval_sync_expr(inner, env, out_buf)?;
            match v {
                SyncValue::Task(t) => t.wait_result(),
                other => Ok(other),
            }
        }
        ExprKind::Ident(name) => env.get(name).cloned().ok_or_else(|| {
            RuntimeError::new(
                RuntimeErrorKind::NameError,
                format!("undefined variable '{}'", name),
                Some(expr.span),
            )
        }),
        ExprKind::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for i in items {
                out.push(eval_sync_expr(i, env, out_buf)?);
            }
            Ok(SyncValue::List(out))
        }
        ExprKind::Tuple(items) => {
            let mut out = Vec::with_capacity(items.len());
            for i in items {
                out.push(eval_sync_expr(i, env, out_buf)?);
            }
            Ok(SyncValue::Tuple(out))
        }
        ExprKind::Index { target, index } => {
            let tv = eval_sync_expr(target, env, out_buf)?;
            let iv = eval_sync_expr(index, env, out_buf)?;
            let SyncValue::Ig(idx) = iv else {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "index must be integer 'ig'",
                    Some(index.span),
                ));
            };
            match tv {
                SyncValue::List(items) | SyncValue::Tuple(items) => {
                    let len = items.len() as i64;
                    let actual = if idx < 0 { len + idx } else { idx };
                    if actual < 0 || actual >= len {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::IndexError,
                            format!("index {} out of range", idx),
                            Some(expr.span),
                        ));
                    }
                    Ok(items[actual as usize].clone())
                }
                _ => Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "cannot index inside parallel worker",
                    Some(expr.span),
                )),
            }
        }
        ExprKind::Unary { op, expr: inner } => {
            let v = eval_sync_expr(inner, env, out_buf)?;
            match op {
                UnaryOp::Neg => match v {
                    SyncValue::Ig(n) => n.checked_neg().map(SyncValue::Ig).ok_or_else(|| {
                        RuntimeError::new(
                            RuntimeErrorKind::OverflowError,
                            "integer overflow",
                            Some(expr.span),
                        )
                    }),
                    SyncValue::Big(b) => Ok(SyncValue::Big(b.negate())),
                    SyncValue::Cx(r, i) => Ok(SyncValue::Cx(-r, -i)),
                    SyncValue::F(x) => Ok(SyncValue::F(-x)),
                    _ => Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "cannot negate value",
                        Some(expr.span),
                    )),
                },
                UnaryOp::Not => match v {
                    SyncValue::B(b) => Ok(SyncValue::B(!b)),
                    _ => Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "not requires boolean",
                        Some(expr.span),
                    )),
                },
            }
        }
        ExprKind::Binary { left, op, right } => {
            if *op == BinaryOp::And {
                if let SyncValue::B(false) = eval_sync_expr(left, env, out_buf)? {
                    return Ok(SyncValue::B(false));
                }
                return eval_sync_expr(right, env, out_buf);
            }
            if *op == BinaryOp::Or {
                if let SyncValue::B(true) = eval_sync_expr(left, env, out_buf)? {
                    return Ok(SyncValue::B(true));
                }
                return eval_sync_expr(right, env, out_buf);
            }
            let lv = eval_sync_expr(left, env, out_buf)?.to_value();
            let rv = eval_sync_expr(right, env, out_buf)?.to_value();
            let res = match op {
                BinaryOp::Add => add_values(&lv, &rv, Some(expr.span))?,
                BinaryOp::Sub => sub_values(&lv, &rv, Some(expr.span))?,
                BinaryOp::Mul => mul_values(&lv, &rv, Some(expr.span))?,
                BinaryOp::Div => div_values(&lv, &rv, Some(expr.span))?,
                BinaryOp::FloorDiv => floor_div_values(&lv, &rv, Some(expr.span))?,
                BinaryOp::Mod => mod_values(&lv, &rv, Some(expr.span))?,
                BinaryOp::Pow => pow_values(&lv, &rv, Some(expr.span))?,
                BinaryOp::Eq => Value::B(lv.strict_eq(&rv)),
                BinaryOp::NotEq => Value::B(!lv.strict_eq(&rv)),
                BinaryOp::Lt => Value::B(cmp_values(&lv, &rv, Some(expr.span))?.is_lt()),
                BinaryOp::LtEq => Value::B(cmp_values(&lv, &rv, Some(expr.span))?.is_le()),
                BinaryOp::Gt => Value::B(cmp_values(&lv, &rv, Some(expr.span))?.is_gt()),
                BinaryOp::GtEq => Value::B(cmp_values(&lv, &rv, Some(expr.span))?.is_ge()),
                _ => {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::RuntimeError,
                        "unsupported operator inside parallel worker",
                        Some(expr.span),
                    ));
                }
            };
            SyncValue::from_value(&res, Some(expr.span))
        }
        ExprKind::Call { callee, args } => {
            if let ExprKind::Ident(n) = &callee.kind {
                if n == "print" {
                    let mut parts = Vec::with_capacity(args.len());
                    for a in args {
                        let v = eval_sync_expr(&a.value, env, out_buf)?.to_value();
                        parts.push(v.format_display());
                    }
                    use std::io::Write;
                    let _ = writeln!(out_buf, "{}", parts.join(" "));
                    return Ok(SyncValue::Null);
                }
                if n == "send" && args.len() == 2 {
                    let ch = eval_sync_expr(&args[0].value, env, out_buf)?;
                    let val = eval_sync_expr(&args[1].value, env, out_buf)?;
                    if let SyncValue::Channel(c) = ch {
                        c.send(val, Some(expr.span))?;
                        return Ok(SyncValue::Null);
                    }
                }
                if n == "receive" && args.len() == 1 {
                    let ch = eval_sync_expr(&args[0].value, env, out_buf)?;
                    if let SyncValue::Channel(c) = ch {
                        return c.receive(Some(expr.span));
                    }
                }
                if n == "try_receive" && args.len() == 1 {
                    let ch = eval_sync_expr(&args[0].value, env, out_buf)?;
                    if let SyncValue::Channel(c) = ch {
                        return Ok(c.try_receive().unwrap_or(SyncValue::Null));
                    }
                }
                if n == "recv_timeout" && args.len() == 2 {
                    let ch = eval_sync_expr(&args[0].value, env, out_buf)?;
                    let ms = eval_sync_expr(&args[1].value, env, out_buf)?;
                    if let (SyncValue::Channel(c), SyncValue::Ig(m)) = (ch, ms) {
                        return Ok(c.recv_timeout(m.max(0) as u64).unwrap_or(SyncValue::Null));
                    }
                }
                if let Some(SyncValue::Function(f)) = env.get(n) {
                    let mut vals = Vec::with_capacity(args.len());
                    for a in args {
                        vals.push(eval_sync_expr(&a.value, env, out_buf)?);
                    }
                    return eval_sync_fn(f, vals, Some(expr.span));
                }
            }
            Err(RuntimeError::new(
                RuntimeErrorKind::RuntimeError,
                "unsupported call inside parallel worker",
                Some(expr.span),
            ))
        }
        ExprKind::MethodCall {
            target,
            method,
            args,
        } => {
            let tv = eval_sync_expr(target, env, out_buf)?;
            let mut argv = Vec::with_capacity(args.len());
            for a in args {
                argv.push(eval_sync_expr(&a.value, env, out_buf)?);
            }
            match (tv, method.as_str()) {
                (SyncValue::Channel(ch), "send") if argv.len() == 1 => {
                    ch.send(argv.into_iter().next().unwrap(), Some(expr.span))?;
                    Ok(SyncValue::Null)
                }
                (SyncValue::Channel(ch), "try_send") if argv.len() == 1 => {
                    Ok(SyncValue::B(ch.try_send(argv.into_iter().next().unwrap())))
                }
                (SyncValue::Channel(ch), "receive") if argv.is_empty() => {
                    ch.receive(Some(expr.span))
                }
                (SyncValue::Channel(ch), "try_receive" | "try_recv") if argv.is_empty() => {
                    Ok(ch.try_receive().unwrap_or(SyncValue::Null))
                }
                (SyncValue::Channel(ch), "recv_timeout" | "receive_timeout") if argv.len() == 1 => {
                    if let SyncValue::Ig(ms) = argv[0] {
                        Ok(ch.recv_timeout(ms.max(0) as u64).unwrap_or(SyncValue::Null))
                    } else {
                        Err(RuntimeError::new(
                            RuntimeErrorKind::TypeError,
                            "recv_timeout(ms) expects integer milliseconds 'ig'",
                            Some(expr.span),
                        ))
                    }
                }
                (SyncValue::Channel(ch), "close") if argv.is_empty() => {
                    ch.close();
                    Ok(SyncValue::Null)
                }
                (SyncValue::Channel(ch), "is_closed") if argv.is_empty() => {
                    Ok(SyncValue::B(ch.is_closed()))
                }
                (SyncValue::Channel(ch), "len") if argv.is_empty() => {
                    Ok(SyncValue::Ig(ch.len() as i64))
                }
                (SyncValue::Channel(ch), "is_empty") if argv.is_empty() => {
                    Ok(SyncValue::B(ch.is_empty()))
                }
                (SyncValue::CancellationToken(tok), "is_cancelled") if argv.is_empty() => {
                    Ok(SyncValue::B(tok.is_cancelled()))
                }
                (SyncValue::CancellationToken(tok), "throw_if_cancelled") if argv.is_empty() => {
                    tok.throw_if_cancelled(Some(expr.span))?;
                    Ok(SyncValue::Null)
                }
                (SyncValue::CancellationToken(tok), "cancel") if argv.len() <= 1 => {
                    let r = argv.into_iter().next().map(|v| match v {
                        SyncValue::S(s) => s,
                        other => other.to_value().format_display(),
                    });
                    tok.cancel(r);
                    Ok(SyncValue::Null)
                }
                (SyncValue::MutexObj(m), "get") if argv.is_empty() => Ok(m.lock().unwrap().clone()),
                (SyncValue::MutexObj(m), "set") if argv.len() == 1 => {
                    *m.lock().unwrap() = argv.into_iter().next().unwrap();
                    Ok(SyncValue::Null)
                }
                (SyncValue::AtomicObj(a), "load") if argv.is_empty() => {
                    Ok(SyncValue::Ig(a.load(Ordering::SeqCst)))
                }
                (SyncValue::AtomicObj(a), "store") if argv.len() == 1 => {
                    if let SyncValue::Ig(v) = argv[0] {
                        a.store(v, Ordering::SeqCst);
                        return Ok(SyncValue::Null);
                    }
                    Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "atomic.store expects ig",
                        Some(expr.span),
                    ))
                }
                (SyncValue::AtomicObj(a), "fetch_add") if argv.len() == 1 => {
                    if let SyncValue::Ig(v) = argv[0] {
                        return Ok(SyncValue::Ig(a.fetch_add(v, Ordering::SeqCst)));
                    }
                    Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "atomic.fetch_add expects ig",
                        Some(expr.span),
                    ))
                }
                (SyncValue::SemaphoreObj(s), "acquire") if argv.is_empty() => {
                    s.acquire();
                    Ok(SyncValue::Null)
                }
                (SyncValue::SemaphoreObj(s), "release") if argv.is_empty() => {
                    s.release();
                    Ok(SyncValue::Null)
                }
                _ => Err(RuntimeError::new(
                    RuntimeErrorKind::RuntimeError,
                    format!(
                        "unsupported method call '{}' inside parallel worker",
                        method
                    ),
                    Some(expr.span),
                )),
            }
        }
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::RuntimeError,
            "unsupported expression inside parallel worker",
            Some(expr.span),
        )),
    }
}

fn eval_sync_iterable(
    expr: &Expr,
    env: &HashMap<String, SyncValue>,
    out_buf: &mut Vec<u8>,
) -> Result<Vec<SyncValue>, RuntimeError> {
    if let ExprKind::Range { start, stop, step } = &expr.kind {
        let start_val = match start {
            Some(s) => match eval_sync_expr(s, env, out_buf)? {
                SyncValue::Ig(n) => n,
                _ => {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "range() bounds must be ig",
                        Some(s.span),
                    ))
                }
            },
            None => 0,
        };
        let stop_val = match eval_sync_expr(stop, env, out_buf)? {
            SyncValue::Ig(n) => n,
            _ => {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "range() bounds must be ig",
                    Some(stop.span),
                ))
            }
        };
        let step_val = match step {
            Some(st) => match eval_sync_expr(st, env, out_buf)? {
                SyncValue::Ig(n) => n,
                _ => {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "range() step must be ig",
                        Some(st.span),
                    ))
                }
            },
            None => 1,
        };
        if step_val == 0 {
            return Err(RuntimeError::new(
                RuntimeErrorKind::ValueError,
                "range() step cannot be zero",
                Some(expr.span),
            ));
        }
        let mut out = Vec::new();
        let mut cur = start_val;
        if step_val > 0 {
            while cur < stop_val {
                out.push(SyncValue::Ig(cur));
                cur = cur.saturating_add(step_val);
            }
        } else {
            while cur > stop_val {
                out.push(SyncValue::Ig(cur));
                cur = cur.saturating_add(step_val);
            }
        }
        return Ok(out);
    }

    match eval_sync_expr(expr, env, out_buf)? {
        SyncValue::List(items) | SyncValue::Tuple(items) | SyncValue::Set(items) => Ok(items),
        SyncValue::Map(pairs) => Ok(pairs.into_iter().map(|(k, _)| k).collect()),
        SyncValue::S(s) => Ok(s.chars().map(|c| SyncValue::S(c.to_string())).collect()),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            "value is not iterable",
            Some(expr.span),
        )),
    }
}

/// Spawn an expression concurrently on the shared WorkerPool and return a Task handle.
pub fn spawn_sync_expr(
    expr: Expr,
    env: &Env,
    span: Option<Span>,
) -> Result<Arc<TaskInner>, RuntimeError> {
    let snap = snapshot_env(env, span)?;
    let task = TaskInner::new_pending();
    let task_bg = Arc::clone(&task);
    WorkerPool::global().submit(move || {
        let mut out_buf = Vec::new();
        let res = eval_sync_expr(&expr, &snap, &mut out_buf);
        if !out_buf.is_empty() {
            use std::io::Write;
            let _ = std::io::stdout().write_all(&out_buf);
        }
        task_bg.resolve(res);
    });
    Ok(task)
}
