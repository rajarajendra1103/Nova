pub mod bigint;
pub mod parallel;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, AtomicI64, Ordering},
    Arc, Condvar, Mutex,
};
use std::time::{Duration, Instant};

use crate::ast::{
    DestructPattern, Expr, HandleClause, InterfaceMethodSig, Param, Stmt, TypeExpr, Visibility,
};
use crate::diagnostics::Span;
use bigint::BigInt;
use parallel::SyncValue;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeErrorKind {
    Error,
    RuntimeError,
    DivisionError,
    OverflowError,
    IndexError,
    KeyError,
    NameError,
    TypeError,
    ValueError,
    FileError,
    ImportError,
    EmptyCollectionError,
    StopIteration,
    AssertionError,
    MemoryError,
    CancelledError,
    TimeoutError,
}

impl RuntimeErrorKind {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "Error" => Some(Self::Error),
            "RuntimeError" => Some(Self::RuntimeError),
            "DivisionError" => Some(Self::DivisionError),
            "OverflowError" => Some(Self::OverflowError),
            "IndexError" => Some(Self::IndexError),
            "KeyError" => Some(Self::KeyError),
            "NameError" => Some(Self::NameError),
            "TypeError" => Some(Self::TypeError),
            "ValueError" => Some(Self::ValueError),
            "FileError" => Some(Self::FileError),
            "ImportError" => Some(Self::ImportError),
            "EmptyCollectionError" => Some(Self::EmptyCollectionError),
            "StopIteration" => Some(Self::StopIteration),
            "AssertionError" => Some(Self::AssertionError),
            "MemoryError" => Some(Self::MemoryError),
            "CancelledError" => Some(Self::CancelledError),
            "TimeoutError" => Some(Self::TimeoutError),
            _ => None,
        }
    }

    /// Error inheritance matching (PDF Section 45).
    pub fn matches(&self, handler_type: &str) -> bool {
        match handler_type {
            "Error" => true,
            "RuntimeError" => matches!(
                self,
                Self::RuntimeError
                    | Self::DivisionError
                    | Self::IndexError
                    | Self::KeyError
                    | Self::NameError
                    | Self::OverflowError
                    | Self::EmptyCollectionError
                    | Self::MemoryError
                    | Self::CancelledError
                    | Self::TimeoutError
            ),
            other => Self::from_name(other).as_ref() == Some(self),
        }
    }
}

impl fmt::Display for RuntimeErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RuntimeErrorKind::Error => write!(f, "Error"),
            RuntimeErrorKind::RuntimeError => write!(f, "RuntimeError"),
            RuntimeErrorKind::DivisionError => write!(f, "DivisionError"),
            RuntimeErrorKind::OverflowError => write!(f, "OverflowError"),
            RuntimeErrorKind::IndexError => write!(f, "IndexError"),
            RuntimeErrorKind::KeyError => write!(f, "KeyError"),
            RuntimeErrorKind::NameError => write!(f, "NameError"),
            RuntimeErrorKind::TypeError => write!(f, "TypeError"),
            RuntimeErrorKind::ValueError => write!(f, "ValueError"),
            RuntimeErrorKind::FileError => write!(f, "FileError"),
            RuntimeErrorKind::ImportError => write!(f, "ImportError"),
            RuntimeErrorKind::EmptyCollectionError => write!(f, "EmptyCollectionError"),
            RuntimeErrorKind::StopIteration => write!(f, "StopIteration"),
            RuntimeErrorKind::AssertionError => write!(f, "AssertionError"),
            RuntimeErrorKind::MemoryError => write!(f, "MemoryError"),
            RuntimeErrorKind::CancelledError => write!(f, "CancelledError"),
            RuntimeErrorKind::TimeoutError => write!(f, "TimeoutError"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CustomErrorData {
    pub class_name: String,
    pub hierarchy: Vec<String>,
    pub fields: HashMap<String, crate::runtime::parallel::SyncValue>,
}

#[derive(Debug, Clone)]
pub struct RuntimeError {
    pub kind: RuntimeErrorKind,
    pub message: String,
    pub span: Option<Span>,
    pub stack: Vec<String>,
    pub cause: Option<Box<RuntimeError>>,
    pub secondary: Vec<RuntimeError>,
    pub custom: Option<Box<CustomErrorData>>,
}

impl RuntimeError {
    pub fn new(kind: RuntimeErrorKind, message: impl Into<String>, span: Option<Span>) -> Self {
        Self {
            kind,
            message: message.into(),
            span,
            stack: Vec::new(),
            cause: None,
            secondary: Vec::new(),
            custom: None,
        }
    }

    pub fn with_custom(
        kind: RuntimeErrorKind,
        class_name: impl Into<String>,
        hierarchy: Vec<String>,
        message: impl Into<String>,
        span: Option<Span>,
    ) -> Self {
        Self::with_custom_fields(kind, class_name, hierarchy, message, HashMap::new(), span)
    }

    pub fn with_custom_fields(
        kind: RuntimeErrorKind,
        class_name: impl Into<String>,
        hierarchy: Vec<String>,
        message: impl Into<String>,
        fields: HashMap<String, crate::runtime::parallel::SyncValue>,
        span: Option<Span>,
    ) -> Self {
        Self {
            kind,
            message: message.into(),
            span,
            stack: Vec::new(),
            cause: None,
            secondary: Vec::new(),
            custom: Some(Box::new(CustomErrorData {
                class_name: class_name.into(),
                hierarchy,
                fields,
            })),
        }
    }

    pub fn display_kind(&self) -> String {
        self.custom
            .as_ref()
            .map(|c| c.class_name.clone())
            .unwrap_or_else(|| self.kind.to_string())
    }

    pub fn matches_handler(&self, handler_type: &str) -> bool {
        if let Some(ref c) = self.custom {
            if c.hierarchy.iter().any(|cls| cls == handler_type) {
                return true;
            }
        }
        self.kind.matches(handler_type)
    }

    pub fn format(&self, file_name: &str, source: Option<&str>) -> String {
        let k = self.display_kind();
        let mut out = match self.span {
            Some(s) => format!(
                "{}:{}:{}: {}: {}",
                file_name, s.line, s.column, k, self.message
            ),
            None => format!("{}: {}: {}", file_name, k, self.message),
        };
        if let (Some(src), Some(span)) = (source, self.span) {
            if span.line > 0 {
                if let Some(line_text) = src.lines().nth(span.line - 1) {
                    let caret_pad = " ".repeat(span.column.saturating_sub(1));
                    out.push_str(&format!(
                        "\n  |\n{:>3} | {}\n  | {}^",
                        span.line, line_text, caret_pad
                    ));
                }
            }
        }
        if !self.stack.is_empty() {
            out.push_str("\nStack trace:");
            for frame in self.stack.iter().rev() {
                out.push_str(&format!("\n  at {}", frame));
            }
        }
        if let Some(ref cause) = self.cause {
            out.push_str(&format!(
                "\nCaused by: {}: {}",
                cause.display_kind(),
                cause.message
            ));
        }
        for sec in &self.secondary {
            out.push_str(&format!(
                "\nSecondary diagnostic: {}: {}",
                sec.display_kind(),
                sec.message
            ));
        }
        out
    }
}

#[derive(Debug, Clone)]
pub enum FnBody {
    Block(Vec<Stmt>),
    Expr(Box<Expr>),
}

#[derive(Debug, Clone)]
pub struct FunctionDef {
    pub name: String,
    pub type_params: Vec<String>,
    pub params: Vec<Param>,
    pub return_type: Option<TypeExpr>,
    pub body: FnBody,
    pub closure_env: Rc<RefCell<Env>>,
    pub is_async: bool,
    pub owner_class: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FieldSlot {
    pub value: Value,
    pub visibility: Visibility,
    pub type_ann: Option<TypeExpr>,
    pub declaring_class: String,
}

#[derive(Debug, Clone)]
pub struct MethodMeta {
    pub visibility: Visibility,
    pub is_static: bool,
    pub is_classmethod: bool,
    pub is_final: bool,
    pub is_abstract: bool,
    pub declaring_class: String,
}

#[derive(Debug, Clone, Default)]
pub struct PropertyDef {
    pub getter: Option<Rc<FunctionDef>>,
    pub setter: Option<Rc<FunctionDef>>,
    pub visibility: Visibility,
    pub declaring_class: String,
}

#[derive(Debug, Clone)]
pub struct EnumVariantMeta {
    pub name: String,
    pub tag_index: usize,
    pub field_names: Vec<Option<String>>,
    pub field_types: Vec<Option<TypeExpr>>,
    pub explicit_value: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct EnumDef {
    pub name: String,
    pub variants: Vec<EnumVariantMeta>,
    pub variant_map: HashMap<String, usize>,
    pub methods: HashMap<String, Rc<FunctionDef>>,
    pub method_meta: HashMap<String, MethodMeta>,
}

#[derive(Debug, Clone)]
pub struct EnumCtorVal {
    pub enum_def: Rc<EnumDef>,
    pub variant: String,
    pub tag_index: usize,
}

#[derive(Debug, Clone)]
pub struct EnumVariantVal {
    pub enum_def: Rc<EnumDef>,
    pub variant: String,
    pub tag_index: usize,
    pub value: Option<Value>,
    pub fields: Vec<Value>,
    pub field_names: Vec<Option<String>>,
}

#[derive(Debug, Clone)]
pub enum GenIter {
    Items(Vec<Value>, usize),
    SubGen(Rc<RefCell<GeneratorState>>),
}

#[derive(Debug, Clone)]
pub enum GenFrame {
    Block {
        stmts: Vec<Stmt>,
        pc: usize,
    },
    While {
        cond: Expr,
        body: Vec<Stmt>,
    },
    For {
        var: String,
        var_pattern: Option<DestructPattern>,
        iter: GenIter,
        filter: Option<Expr>,
        body: Vec<Stmt>,
    },
    TryCatch {
        handlers: Vec<HandleClause>,
        finally_body: Option<Vec<Stmt>>,
    },
}

#[derive(Debug, Clone)]
pub struct GeneratorState {
    pub fn_name: String,
    pub env: Rc<RefCell<Env>>,
    pub frames: Vec<GenFrame>,
    pub done: bool,
}

#[derive(Debug, Clone)]
pub struct InterfaceDef {
    pub name: String,
    pub methods: Vec<InterfaceMethodSig>,
}

#[derive(Debug, Clone)]
pub struct BoundMethodDef {
    pub receiver: Option<Box<Value>>,
    pub func: Rc<FunctionDef>,
}

#[derive(Debug, Clone)]
pub struct ClassDef {
    pub name: String,
    pub type_params: Vec<String>,
    pub parent_name: Option<String>,
    pub parent_type_args: Vec<TypeExpr>,
    pub parent_class: Option<Rc<ClassDef>>,
    pub hierarchy: Vec<String>,
    pub interfaces: Vec<String>,
    pub is_abstract: bool,
    pub is_final: bool,
    pub is_frozen: bool,
    pub base_error_kind: Option<RuntimeErrorKind>,
    pub field_defaults: Vec<(String, Option<Expr>, Visibility, Option<TypeExpr>)>,
    pub class_attrs: RefCell<HashMap<String, FieldSlot>>,
    pub methods: HashMap<String, Rc<FunctionDef>>,
    pub method_meta: HashMap<String, MethodMeta>,
    pub overloads: HashMap<String, Vec<Rc<FunctionDef>>>,
    pub abstract_methods: HashSet<String>,
    pub final_methods: HashSet<String>,
    pub properties: HashMap<String, PropertyDef>,
    pub nested_classes: HashMap<String, Rc<ClassDef>>,
    pub def_env: Rc<RefCell<Env>>,
}

#[derive(Debug, Clone)]
pub struct InstanceObj {
    pub class_def: Rc<ClassDef>,
    pub type_args: Vec<TypeExpr>,
    pub fields: HashMap<String, FieldSlot>,
    pub initialized: bool,
    pub dropped: bool,
}

#[derive(Debug, Clone)]
pub enum WeakRef {
    Instance(std::rc::Weak<RefCell<InstanceObj>>),
    List(std::rc::Weak<RefCell<Vec<Value>>>),
    Set(std::rc::Weak<RefCell<Vec<Value>>>),
    Map(std::rc::Weak<RefCell<Vec<(Value, Value)>>>),
}

#[derive(Debug)]
pub struct TaskInner {
    pub state: Mutex<Option<Result<SyncValue, RuntimeError>>>,
    pub cvar: Condvar,
    pub cancelled: AtomicBool,
    pub handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl TaskInner {
    pub fn new_ready(res: Result<SyncValue, RuntimeError>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(Some(res)),
            cvar: Condvar::new(),
            cancelled: AtomicBool::new(false),
            handle: Mutex::new(None),
        })
    }

    pub fn new_pending() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(None),
            cvar: Condvar::new(),
            cancelled: AtomicBool::new(false),
            handle: Mutex::new(None),
        })
    }

    pub fn resolve(&self, res: Result<SyncValue, RuntimeError>) {
        let mut g = self.state.lock().unwrap();
        if g.is_none() {
            *g = Some(res);
            self.cvar.notify_all();
        }
    }

    pub fn cancel(&self, reason: Option<String>) -> bool {
        self.cancelled.store(true, Ordering::SeqCst);
        let mut g = self.state.lock().unwrap();
        if g.is_none() {
            let msg = reason.unwrap_or_else(|| "task was cancelled".to_string());
            *g = Some(Err(RuntimeError::new(
                RuntimeErrorKind::CancelledError,
                msg,
                None,
            )));
            self.cvar.notify_all();
            true
        } else {
            false
        }
    }

    pub fn is_done(&self) -> bool {
        self.state.lock().unwrap().is_some()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn wait_result(&self) -> Result<SyncValue, RuntimeError> {
        if let Some(h) = self.handle.lock().unwrap().take() {
            let _ = h.join();
        }
        let mut g = self.state.lock().unwrap();
        while g.is_none() {
            g = self.cvar.wait(g).unwrap();
        }
        g.as_ref().unwrap().clone()
    }

    pub fn wait_timeout(&self, ms: u64) -> Option<Result<SyncValue, RuntimeError>> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        let mut g = self.state.lock().unwrap();
        while g.is_none() {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (guard, wait_res) = self.cvar.wait_timeout(g, deadline - now).unwrap();
            g = guard;
            if wait_res.timed_out() && g.is_none() {
                return None;
            }
        }
        Some(g.as_ref().unwrap().clone())
    }
}

#[derive(Debug)]
pub struct ChannelState {
    pub queue: VecDeque<SyncValue>,
    pub closed: bool,
    pub capacity: Option<usize>,
}

#[derive(Debug)]
pub struct ChannelInner {
    pub state: Mutex<ChannelState>,
    pub cvar: Condvar,
}

impl ChannelInner {
    pub fn new() -> Arc<Self> {
        Self::with_capacity(None)
    }

    pub fn with_capacity(capacity: Option<usize>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ChannelState {
                queue: VecDeque::new(),
                closed: false,
                capacity,
            }),
            cvar: Condvar::new(),
        })
    }

    pub fn send(&self, val: SyncValue, span: Option<Span>) -> Result<(), RuntimeError> {
        let mut st = self.state.lock().unwrap();
        loop {
            if st.closed {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "cannot send on closed Channel",
                    span,
                ));
            }
            if st.capacity.is_none_or(|cap| st.queue.len() < cap) {
                st.queue.push_back(val);
                self.cvar.notify_all();
                return Ok(());
            }
            st = self.cvar.wait(st).unwrap();
        }
    }

    pub fn try_send(&self, val: SyncValue) -> bool {
        let mut st = self.state.lock().unwrap();
        if st.closed {
            return false;
        }
        if st.capacity.is_none_or(|cap| st.queue.len() < cap) {
            st.queue.push_back(val);
            self.cvar.notify_all();
            true
        } else {
            false
        }
    }

    pub fn receive(&self, span: Option<Span>) -> Result<SyncValue, RuntimeError> {
        let mut st = self.state.lock().unwrap();
        loop {
            if let Some(item) = st.queue.pop_front() {
                self.cvar.notify_all();
                return Ok(item);
            }
            if st.closed {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::EmptyCollectionError,
                    "cannot receive from closed empty Channel",
                    span,
                ));
            }
            st = self.cvar.wait(st).unwrap();
        }
    }

    pub fn try_receive(&self) -> Option<SyncValue> {
        let mut st = self.state.lock().unwrap();
        let item = st.queue.pop_front();
        if item.is_some() {
            self.cvar.notify_all();
        }
        item
    }

    pub fn recv_timeout(&self, ms: u64) -> Option<SyncValue> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        let mut st = self.state.lock().unwrap();
        loop {
            if let Some(item) = st.queue.pop_front() {
                self.cvar.notify_all();
                return Some(item);
            }
            if st.closed {
                return None;
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (guard, wait_res) = self.cvar.wait_timeout(st, deadline - now).unwrap();
            st = guard;
            if wait_res.timed_out() && st.queue.is_empty() {
                return None;
            }
        }
    }

    pub fn close(&self) {
        let mut st = self.state.lock().unwrap();
        st.closed = true;
        self.cvar.notify_all();
    }

    pub fn is_closed(&self) -> bool {
        self.state.lock().unwrap().closed
    }

    pub fn len(&self) -> usize {
        self.state.lock().unwrap().queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.state.lock().unwrap().queue.is_empty()
    }
}

#[derive(Debug)]
pub struct CancellationTokenInner {
    pub cancelled: AtomicBool,
    pub reason: Mutex<Option<String>>,
    pub cvar: Condvar,
    pub lock: Mutex<()>,
}

impl CancellationTokenInner {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            cancelled: AtomicBool::new(false),
            reason: Mutex::new(None),
            cvar: Condvar::new(),
            lock: Mutex::new(()),
        })
    }

    pub fn cancel(&self, reason: Option<String>) {
        if reason.is_some() {
            *self.reason.lock().unwrap() = reason;
        }
        self.cancelled.store(true, Ordering::SeqCst);
        let _g = self.lock.lock().unwrap();
        self.cvar.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn reason(&self) -> Option<String> {
        self.reason.lock().unwrap().clone()
    }

    pub fn throw_if_cancelled(&self, span: Option<Span>) -> Result<(), RuntimeError> {
        if self.is_cancelled() {
            let msg = self
                .reason()
                .unwrap_or_else(|| "operation cancelled".to_string());
            return Err(RuntimeError::new(
                RuntimeErrorKind::CancelledError,
                msg,
                span,
            ));
        }
        Ok(())
    }

    pub fn sleep_ms(&self, ms: u64) -> bool {
        if self.is_cancelled() {
            return false;
        }
        let deadline = Instant::now() + Duration::from_millis(ms);
        let mut g = self.lock.lock().unwrap();
        while !self.is_cancelled() {
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            let (guard, wait_res) = self.cvar.wait_timeout(g, deadline - now).unwrap();
            g = guard;
            if self.is_cancelled() {
                return false;
            }
            if wait_res.timed_out() {
                return true;
            }
        }
        false
    }
}

#[derive(Debug)]
pub struct SemaphoreInner {
    pub count: Mutex<i64>,
    pub cvar: Condvar,
}

impl SemaphoreInner {
    pub fn new(initial: i64) -> Arc<Self> {
        Arc::new(Self {
            count: Mutex::new(initial.max(0)),
            cvar: Condvar::new(),
        })
    }

    pub fn acquire(&self) {
        let mut c = self.count.lock().unwrap();
        while *c <= 0 {
            c = self.cvar.wait(c).unwrap();
        }
        *c -= 1;
    }

    pub fn release(&self) {
        let mut c = self.count.lock().unwrap();
        *c += 1;
        self.cvar.notify_one();
    }
}

#[derive(Debug, Clone)]
pub struct Binding {
    pub value: Value,
    pub static_type: Option<TypeExpr>,
}

#[derive(Debug)]
pub struct Env {
    pub vars: HashMap<String, Binding>,
    pub parent: Option<Rc<RefCell<Env>>>,
}

impl Env {
    pub fn new(parent: Option<Rc<RefCell<Env>>>) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self {
            vars: HashMap::new(),
            parent,
        }))
    }

    pub fn get_var(&self, name: &str) -> Option<Value> {
        if let Some(b) = self.vars.get(name) {
            return Some(b.value.clone());
        }
        self.parent.as_ref().and_then(|p| p.borrow().get_var(name))
    }
}

#[derive(Debug, Clone)]
pub struct ModuleInstance {
    pub name: String,
    pub exports: HashMap<String, Value>,
}

#[derive(Debug, Clone)]
pub enum TaskHandle {
    Sync(Arc<TaskInner>),
    Local(Rc<Result<Value, RuntimeError>>),
}

impl TaskHandle {
    pub fn wait_value(&self) -> Result<Value, RuntimeError> {
        match self {
            TaskHandle::Sync(inner) => inner.wait_result().map(|sv| sv.to_value()),
            TaskHandle::Local(res) => (**res).clone(),
        }
    }

    pub fn wait_timeout_value(&self, ms: u64) -> Option<Result<Value, RuntimeError>> {
        match self {
            TaskHandle::Sync(inner) => inner.wait_timeout(ms).map(|r| r.map(|sv| sv.to_value())),
            TaskHandle::Local(res) => Some((**res).clone()),
        }
    }

    pub fn is_done(&self) -> bool {
        match self {
            TaskHandle::Sync(inner) => inner.is_done(),
            TaskHandle::Local(_) => true,
        }
    }

    pub fn cancel(&self, reason: Option<String>) -> bool {
        match self {
            TaskHandle::Sync(inner) => inner.cancel(reason),
            TaskHandle::Local(_) => false,
        }
    }

    pub fn is_cancelled(&self) -> bool {
        match self {
            TaskHandle::Sync(inner) => inner.is_cancelled(),
            TaskHandle::Local(_) => false,
        }
    }
}

/// Runtime value representation supporting both dynamic and statically checked values.
#[derive(Debug, Clone)]
pub enum Value {
    Ig(i64),
    F(f64),
    Big(BigInt),
    Cx(f64, f64),
    C(char),
    B(bool),
    S(String),
    Null,
    List(Rc<RefCell<Vec<Value>>>),
    Tuple(Vec<Value>),
    Set(Rc<RefCell<Vec<Value>>>),
    Map(Rc<RefCell<Vec<(Value, Value)>>>),
    Function(Rc<FunctionDef>),
    Overloaded(Vec<Rc<FunctionDef>>),
    BoundMethod(Rc<BoundMethodDef>),
    Class(Rc<ClassDef>),
    Interface(Rc<InterfaceDef>),
    Instance(Rc<RefCell<InstanceObj>>),
    EnumDef(Rc<EnumDef>),
    EnumCtor(Rc<EnumCtorVal>),
    EnumVariant(Rc<EnumVariantVal>),
    Generator(Rc<RefCell<GeneratorState>>),
    Task(TaskHandle),
    Channel(Arc<ChannelInner>),
    MutexObj(Arc<Mutex<SyncValue>>),
    AtomicObj(Arc<AtomicI64>),
    SemaphoreObj(Arc<SemaphoreInner>),
    CancellationToken(Arc<CancellationTokenInner>),
    NativeFn(String),
    Module(Rc<ModuleInstance>),
    Error(Box<RuntimeError>),
    Weak(WeakRef),
    Ptr(u64),
    Buffer(u64),
    Arena(u64),
    Void,
}

impl Value {
    pub fn type_name(&self) -> &str {
        match self {
            Value::Ig(_) => "ig",
            Value::F(_) => "f",
            Value::Big(_) => "big",
            Value::Cx(_, _) => "cx",
            Value::C(_) => "c",
            Value::B(_) => "b",
            Value::S(_) => "s",
            Value::Null => "null",
            Value::List(_) => "list",
            Value::Tuple(_) => "tuple",
            Value::Set(_) => "set",
            Value::Map(_) => "map",
            Value::Function(_)
            | Value::Overloaded(_)
            | Value::BoundMethod(_)
            | Value::NativeFn(_) => "fn",
            Value::Class(_) => "class",
            Value::Interface(_) => "interface",
            Value::EnumDef(_) => "enum",
            Value::EnumCtor { .. } => "fn",
            Value::EnumVariant(_) => "enum",
            Value::Generator(_) => "generator",
            Value::Instance(inst) => {
                // Static string leak avoided by returning "instance" or handling in custom helper
                let _ = inst;
                "object"
            }
            Value::Task(_) => "task",
            Value::Channel(_) => "channel",
            Value::MutexObj(_) => "mutex",
            Value::AtomicObj(_) => "atomic",
            Value::SemaphoreObj(_) => "semaphore",
            Value::CancellationToken(_) => "cancellation_token",
            Value::Module(_) => "module",
            Value::Error(_) => "error",
            Value::Weak(_) => "weak",
            Value::Ptr(_) => "ptr",
            Value::Buffer(_) => "buffer",
            Value::Arena(_) => "arena",
            Value::Void => "void",
        }
    }

    pub fn runtime_type_label(&self) -> String {
        match self {
            Value::Instance(inst) => inst.borrow().class_def.name.clone(),
            Value::EnumVariant(ev) => ev.enum_def.name.clone(),
            Value::EnumDef(ed) => ed.name.clone(),
            Value::Class(c) => c.name.clone(),
            Value::Error(e) => e.display_kind(),
            other => other.type_name().to_string(),
        }
    }

    /// Hashability rule (PDF Sections 18 & 19): mutable Lists, Sets, and Maps are not hashable.
    pub fn ensure_hashable(&self, span: Option<Span>) -> Result<(), RuntimeError> {
        match self {
            Value::Ig(_)
            | Value::F(_)
            | Value::Big(_)
            | Value::Cx(_, _)
            | Value::C(_)
            | Value::B(_)
            | Value::S(_)
            | Value::Null => Ok(()),
            Value::Instance(inst) => {
                let ib = inst.borrow();
                if ib.class_def.methods.contains_key("hash")
                    || !ib.class_def.methods.contains_key("eq")
                {
                    Ok(())
                } else {
                    Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!(
                            "unhashable object '{}': implements 'eq' without 'hash'",
                            ib.class_def.name
                        ),
                        span,
                    ))
                }
            }
            Value::Tuple(items) => {
                for item in items {
                    item.ensure_hashable(span)?;
                }
                Ok(())
            }
            Value::EnumVariant(ev) => {
                for f in &ev.fields {
                    f.ensure_hashable(span)?;
                }
                Ok(())
            }
            _ => Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("unhashable type '{}'", self.type_name()),
                span,
            )),
        }
    }

    /// Strict Nova equality: `null` compares equal ONLY to `null`.
    pub fn strict_eq(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Null, Value::Null) => true,
            (Value::Null, _) | (_, Value::Null) => false,
            (Value::Ig(a), Value::Ig(b)) => a == b,
            (Value::Big(a), Value::Big(b)) => a.cmp_val(b) == std::cmp::Ordering::Equal,
            (Value::Ig(a), Value::Big(b)) => {
                BigInt::from_i64(*a).cmp_val(b) == std::cmp::Ordering::Equal
            }
            (Value::Big(a), Value::Ig(b)) => {
                a.cmp_val(&BigInt::from_i64(*b)) == std::cmp::Ordering::Equal
            }
            (Value::F(a), Value::F(b)) => a == b,
            (Value::Ig(a), Value::F(b)) => (*a as f64) == *b,
            (Value::F(a), Value::Ig(b)) => *a == (*b as f64),
            (Value::Big(a), Value::F(b)) => a.to_f64() == *b,
            (Value::F(a), Value::Big(b)) => *a == b.to_f64(),
            (Value::Cx(ar, ai), Value::Cx(br, bi)) => ar == br && ai == bi,
            (Value::Cx(ar, ai), Value::Ig(b)) => *ai == 0.0 && *ar == (*b as f64),
            (Value::Ig(a), Value::Cx(br, bi)) => *bi == 0.0 && (*a as f64) == *br,
            (Value::Cx(ar, ai), Value::F(b)) => *ai == 0.0 && *ar == *b,
            (Value::F(a), Value::Cx(br, bi)) => *bi == 0.0 && *a == *br,
            (Value::C(a), Value::C(b)) => a == b,
            (Value::B(a), Value::B(b)) => a == b,
            (Value::S(a), Value::S(b)) => a == b,
            (Value::Tuple(a), Value::Tuple(b)) => {
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.strict_eq(y))
            }
            (Value::List(a), Value::List(b)) => {
                if Rc::ptr_eq(a, b) {
                    return true;
                }
                let ab = a.borrow();
                let bb = b.borrow();
                ab.len() == bb.len() && ab.iter().zip(bb.iter()).all(|(x, y)| x.strict_eq(y))
            }
            (Value::Set(a), Value::Set(b)) => {
                if Rc::ptr_eq(a, b) {
                    return true;
                }
                let ab = a.borrow();
                let bb = b.borrow();
                ab.len() == bb.len() && ab.iter().all(|x| bb.iter().any(|y| x.strict_eq(y)))
            }
            (Value::Map(a), Value::Map(b)) => {
                if Rc::ptr_eq(a, b) {
                    return true;
                }
                let ab = a.borrow();
                let bb = b.borrow();
                ab.len() == bb.len()
                    && ab.iter().all(|(k, v)| {
                        bb.iter()
                            .find(|(bk, _)| bk.strict_eq(k))
                            .is_some_and(|(_, bv)| v.strict_eq(bv))
                    })
            }
            (Value::Function(a), Value::Function(b)) => Rc::ptr_eq(a, b),
            (Value::BoundMethod(a), Value::BoundMethod(b)) => Rc::ptr_eq(a, b),
            (Value::Class(a), Value::Class(b)) => Rc::ptr_eq(a, b),
            (Value::Interface(a), Value::Interface(b)) => Rc::ptr_eq(a, b),
            (Value::Instance(a), Value::Instance(b)) => Rc::ptr_eq(a, b),
            (Value::EnumDef(a), Value::EnumDef(b)) => Rc::ptr_eq(a, b),
            (Value::EnumVariant(a), Value::EnumVariant(b)) => {
                a.enum_def.name == b.enum_def.name
                    && a.tag_index == b.tag_index
                    && a.fields.len() == b.fields.len()
                    && a.fields
                        .iter()
                        .zip(b.fields.iter())
                        .all(|(x, y)| x.strict_eq(y))
            }
            (Value::Generator(a), Value::Generator(b)) => Rc::ptr_eq(a, b),
            (Value::NativeFn(a), Value::NativeFn(b)) => a == b,
            (Value::Module(a), Value::Module(b)) => Rc::ptr_eq(a, b),
            (Value::CancellationToken(a), Value::CancellationToken(b)) => Arc::ptr_eq(a, b),
            (Value::Channel(a), Value::Channel(b)) => Arc::ptr_eq(a, b),
            (Value::MutexObj(a), Value::MutexObj(b)) => Arc::ptr_eq(a, b),
            (Value::AtomicObj(a), Value::AtomicObj(b)) => Arc::ptr_eq(a, b),
            (Value::SemaphoreObj(a), Value::SemaphoreObj(b)) => Arc::ptr_eq(a, b),
            (Value::Ptr(a), Value::Ptr(b)) => a == b,
            (Value::Buffer(a), Value::Buffer(b)) => a == b,
            (Value::Arena(a), Value::Arena(b)) => a == b,
            _ => false,
        }
    }

    pub fn format_display(&self) -> String {
        match self {
            Value::Ig(n) => n.to_string(),
            Value::Big(b) => b.to_string(),
            Value::Cx(re, im) => {
                let re_str = if re.fract() == 0.0 && re.is_finite() {
                    format!("{}", *re as i64)
                } else {
                    re.to_string()
                };
                let im_abs = im.abs();
                let im_str = if im_abs.fract() == 0.0 && im_abs.is_finite() {
                    format!("{}i", im_abs as i64)
                } else {
                    format!("{}i", im_abs)
                };
                if *re == 0.0 {
                    if *im < 0.0 {
                        format!("-{}", im_str)
                    } else {
                        im_str
                    }
                } else if *im < 0.0 {
                    format!("{} - {}", re_str, im_str)
                } else {
                    format!("{} + {}", re_str, im_str)
                }
            }
            Value::C(ch) => ch.to_string(),
            Value::F(x) => {
                if x.fract() == 0.0 && x.is_finite() {
                    format!("{:.1}", x)
                } else {
                    x.to_string()
                }
            }
            Value::B(b) => b.to_string(),
            Value::S(s) => s.clone(),
            Value::Null => "null".to_string(),
            Value::List(items) => {
                let parts: Vec<String> = items.borrow().iter().map(Value::format_repr).collect();
                format!("[{}]", parts.join(", "))
            }
            Value::Tuple(items) => {
                let parts: Vec<String> = items.iter().map(Value::format_repr).collect();
                if items.len() == 1 {
                    format!("({},)", parts[0])
                } else {
                    format!("({})", parts.join(", "))
                }
            }
            Value::Set(items) => {
                let borrowed = items.borrow();
                if borrowed.is_empty() {
                    "set()".to_string()
                } else {
                    let parts: Vec<String> = borrowed.iter().map(Value::format_repr).collect();
                    format!("{{{}}}", parts.join(", "))
                }
            }
            Value::Map(pairs) => {
                let parts: Vec<String> = pairs
                    .borrow()
                    .iter()
                    .map(|(k, v)| format!("{}: {}", k.format_repr(), v.format_repr()))
                    .collect();
                format!("{{{}}}", parts.join(", "))
            }
            Value::Function(f) => format!("<fn {}>", f.name),
            Value::Overloaded(fs) => format!(
                "<overloaded fn {} ({} variants)>",
                fs.first().map(|f| f.name.as_str()).unwrap_or("?"),
                fs.len()
            ),
            Value::BoundMethod(bm) => format!("<bound method {}>", bm.func.name),
            Value::Class(c) => format!("<class {}>", c.name),
            Value::Interface(i) => format!("<interface {}>", i.name),
            Value::EnumDef(e) => format!("<enum {}>", e.name),
            Value::EnumCtor(ec) => format!("<enum variant {}.{}>", ec.enum_def.name, ec.variant),
            Value::EnumVariant(ev) => {
                if ev.fields.is_empty() {
                    format!("{}.{}", ev.enum_def.name, ev.variant)
                } else {
                    let parts: Vec<String> = ev.fields.iter().map(Value::format_repr).collect();
                    format!("{}.{}({})", ev.enum_def.name, ev.variant, parts.join(", "))
                }
            }
            Value::Generator(g) => format!("<generator {}>", g.borrow().fn_name),
            Value::Instance(inst) => format!("<{} instance>", inst.borrow().class_def.name),
            Value::Task(_) => "<task>".to_string(),
            Value::Channel(_) => "<channel>".to_string(),
            Value::MutexObj(_) => "<mutex>".to_string(),
            Value::AtomicObj(a) => {
                format!("<atomic {}>", a.load(std::sync::atomic::Ordering::SeqCst))
            }
            Value::SemaphoreObj(_) => "<semaphore>".to_string(),
            Value::CancellationToken(t) => {
                format!("<cancellation_token cancelled={}>", t.is_cancelled())
            }
            Value::NativeFn(n) => format!("<builtin fn {}>", n),
            Value::Module(m) => format!("<module {}>", m.name),
            Value::Error(e) => format!("{}: {}", e.display_kind(), e.message),
            Value::Weak(_) => "<weak ref>".to_string(),
            Value::Ptr(id) => format!("<ptr 0x{:08x}>", id),
            Value::Buffer(id) => format!("<buffer #{}>", id),
            Value::Arena(id) => format!("<arena #{}>", id),
            Value::Void => "void".to_string(),
        }
    }

    pub fn format_repr(&self) -> String {
        match self {
            Value::S(s) => format!("\"{}\"", s),
            Value::C(ch) => format!("'{}'", ch),
            _ => self.format_display(),
        }
    }
}

/// Error-safe arithmetic matching Nova's numeric rules (ADR-005).
pub fn add_values(a: &Value, b: &Value, span: Option<Span>) -> Result<Value, RuntimeError> {
    match (a, b) {
        (Value::Ig(x), Value::Ig(y)) => x.checked_add(*y).map(Value::Ig).ok_or_else(|| {
            RuntimeError::new(
                RuntimeErrorKind::OverflowError,
                "integer overflow in addition",
                span,
            )
        }),
        (Value::Big(x), Value::Big(y)) => Ok(Value::Big(x.add(y))),
        (Value::Ig(x), Value::Big(y)) => Ok(Value::Big(BigInt::from_i64(*x).add(y))),
        (Value::Big(x), Value::Ig(y)) => Ok(Value::Big(x.add(&BigInt::from_i64(*y)))),
        (Value::Big(x), Value::F(y)) => Ok(Value::F(x.to_f64() + *y)),
        (Value::F(x), Value::Big(y)) => Ok(Value::F(*x + y.to_f64())),
        (Value::Cx(ar, ai), Value::Cx(br, bi)) => Ok(Value::Cx(ar + br, ai + bi)),
        (Value::Cx(ar, ai), Value::Ig(b)) => Ok(Value::Cx(ar + (*b as f64), *ai)),
        (Value::Ig(a), Value::Cx(br, bi)) => Ok(Value::Cx((*a as f64) + br, *bi)),
        (Value::Cx(ar, ai), Value::F(b)) => Ok(Value::Cx(ar + b, *ai)),
        (Value::F(a), Value::Cx(br, bi)) => Ok(Value::Cx(a + br, *bi)),
        (Value::Ig(x), Value::F(y)) => Ok(Value::F((*x as f64) + *y)),
        (Value::F(x), Value::Ig(y)) => Ok(Value::F(*x + (*y as f64))),
        (Value::F(x), Value::F(y)) => Ok(Value::F(*x + *y)),
        (Value::S(x), Value::S(y)) => Ok(Value::S(format!("{}{}", x, y))),
        (Value::S(x), Value::C(y)) => Ok(Value::S(format!("{}{}", x, y))),
        (Value::C(x), Value::S(y)) => Ok(Value::S(format!("{}{}", x, y))),
        (Value::C(x), Value::C(y)) => Ok(Value::S(format!("{}{}", x, y))),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("cannot add '{}' and '{}'", a.type_name(), b.type_name()),
            span,
        )),
    }
}

pub fn sub_values(a: &Value, b: &Value, span: Option<Span>) -> Result<Value, RuntimeError> {
    match (a, b) {
        (Value::Ig(x), Value::Ig(y)) => x.checked_sub(*y).map(Value::Ig).ok_or_else(|| {
            RuntimeError::new(
                RuntimeErrorKind::OverflowError,
                "integer overflow in subtraction",
                span,
            )
        }),
        (Value::Big(x), Value::Big(y)) => Ok(Value::Big(x.sub(y))),
        (Value::Ig(x), Value::Big(y)) => Ok(Value::Big(BigInt::from_i64(*x).sub(y))),
        (Value::Big(x), Value::Ig(y)) => Ok(Value::Big(x.sub(&BigInt::from_i64(*y)))),
        (Value::Big(x), Value::F(y)) => Ok(Value::F(x.to_f64() - *y)),
        (Value::F(x), Value::Big(y)) => Ok(Value::F(*x - y.to_f64())),
        (Value::Cx(ar, ai), Value::Cx(br, bi)) => Ok(Value::Cx(ar - br, ai - bi)),
        (Value::Cx(ar, ai), Value::Ig(b)) => Ok(Value::Cx(ar - (*b as f64), *ai)),
        (Value::Ig(a), Value::Cx(br, bi)) => Ok(Value::Cx((*a as f64) - br, -*bi)),
        (Value::Cx(ar, ai), Value::F(b)) => Ok(Value::Cx(ar - b, *ai)),
        (Value::F(a), Value::Cx(br, bi)) => Ok(Value::Cx(a - br, -*bi)),
        (Value::Ig(x), Value::F(y)) => Ok(Value::F((*x as f64) - *y)),
        (Value::F(x), Value::Ig(y)) => Ok(Value::F(*x - (*y as f64))),
        (Value::F(x), Value::F(y)) => Ok(Value::F(*x - *y)),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!(
                "cannot subtract '{}' and '{}'",
                a.type_name(),
                b.type_name()
            ),
            span,
        )),
    }
}

pub fn mul_values(a: &Value, b: &Value, span: Option<Span>) -> Result<Value, RuntimeError> {
    match (a, b) {
        (Value::Ig(x), Value::Ig(y)) => x.checked_mul(*y).map(Value::Ig).ok_or_else(|| {
            RuntimeError::new(
                RuntimeErrorKind::OverflowError,
                "integer overflow in multiplication",
                span,
            )
        }),
        (Value::Big(x), Value::Big(y)) => Ok(Value::Big(x.mul(y))),
        (Value::Ig(x), Value::Big(y)) => Ok(Value::Big(BigInt::from_i64(*x).mul(y))),
        (Value::Big(x), Value::Ig(y)) => Ok(Value::Big(x.mul(&BigInt::from_i64(*y)))),
        (Value::Big(x), Value::F(y)) => Ok(Value::F(x.to_f64() * *y)),
        (Value::F(x), Value::Big(y)) => Ok(Value::F(*x * y.to_f64())),
        (Value::Cx(ar, ai), Value::Cx(br, bi)) => {
            Ok(Value::Cx(ar * br - ai * bi, ar * bi + ai * br))
        }
        (Value::Cx(ar, ai), Value::Ig(b)) => {
            let bf = *b as f64;
            Ok(Value::Cx(ar * bf, ai * bf))
        }
        (Value::Ig(a), Value::Cx(br, bi)) => {
            let af = *a as f64;
            Ok(Value::Cx(af * br, af * bi))
        }
        (Value::Cx(ar, ai), Value::F(b)) => Ok(Value::Cx(ar * b, ai * b)),
        (Value::F(a), Value::Cx(br, bi)) => Ok(Value::Cx(a * br, a * bi)),
        (Value::Ig(x), Value::F(y)) => Ok(Value::F((*x as f64) * *y)),
        (Value::F(x), Value::Ig(y)) => Ok(Value::F(*x * (*y as f64))),
        (Value::F(x), Value::F(y)) => Ok(Value::F(*x * *y)),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!(
                "cannot multiply '{}' and '{}'",
                a.type_name(),
                b.type_name()
            ),
            span,
        )),
    }
}

/// True division `/`: always returns `f`, traps division by zero for both `ig` and `f`.
pub fn div_values(a: &Value, b: &Value, span: Option<Span>) -> Result<Value, RuntimeError> {
    if matches!(a, Value::Cx(_, _)) || matches!(b, Value::Cx(_, _)) {
        let (ar, ai) = to_complex(a, span)?;
        let (br, bi) = to_complex(b, span)?;
        let denom = br * br + bi * bi;
        if denom == 0.0 {
            return Err(RuntimeError::new(
                RuntimeErrorKind::DivisionError,
                "division by zero",
                span,
            ));
        }
        return Ok(Value::Cx(
            (ar * br + ai * bi) / denom,
            (ai * br - ar * bi) / denom,
        ));
    }
    let lhs = to_f64_numeric(a, span)?;
    let rhs = to_f64_numeric(b, span)?;
    if rhs == 0.0 {
        return Err(RuntimeError::new(
            RuntimeErrorKind::DivisionError,
            "division by zero",
            span,
        ));
    }
    Ok(Value::F(lhs / rhs))
}

/// Floor division `//`: rounds toward negative infinity; returns `ig` for `ig // ig`.
pub fn floor_div_values(a: &Value, b: &Value, span: Option<Span>) -> Result<Value, RuntimeError> {
    match (a, b) {
        (Value::Ig(x), Value::Ig(y)) => {
            if *y == 0 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::DivisionError,
                    "division by zero",
                    span,
                ));
            }
            let q = floor_div_i64(*x, *y).ok_or_else(|| {
                RuntimeError::new(
                    RuntimeErrorKind::OverflowError,
                    "integer overflow in floor division",
                    span,
                )
            })?;
            Ok(Value::Ig(q))
        }
        (Value::Big(x), Value::Big(y)) => {
            let (q, _) = x
                .floor_div_mod(y)
                .map_err(|msg| RuntimeError::new(RuntimeErrorKind::DivisionError, msg, span))?;
            Ok(Value::Big(q))
        }
        (Value::Big(x), Value::Ig(y)) => {
            let (q, _) = x
                .floor_div_mod(&BigInt::from_i64(*y))
                .map_err(|msg| RuntimeError::new(RuntimeErrorKind::DivisionError, msg, span))?;
            Ok(Value::Big(q))
        }
        (Value::Ig(x), Value::Big(y)) => {
            let (q, _) = BigInt::from_i64(*x)
                .floor_div_mod(y)
                .map_err(|msg| RuntimeError::new(RuntimeErrorKind::DivisionError, msg, span))?;
            Ok(Value::Big(q))
        }
        _ => {
            let lhs = to_f64_numeric(a, span)?;
            let rhs = to_f64_numeric(b, span)?;
            if rhs == 0.0 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::DivisionError,
                    "division by zero",
                    span,
                ));
            }
            Ok(Value::F((lhs / rhs).floor()))
        }
    }
}

/// Modulus `%`: consistent with floor division (`a == (a // b) * b + (a % b)`).
pub fn mod_values(a: &Value, b: &Value, span: Option<Span>) -> Result<Value, RuntimeError> {
    match (a, b) {
        (Value::Ig(x), Value::Ig(y)) => {
            if *y == 0 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::DivisionError,
                    "division by zero",
                    span,
                ));
            }
            let q = floor_div_i64(*x, *y).ok_or_else(|| {
                RuntimeError::new(
                    RuntimeErrorKind::OverflowError,
                    "integer overflow in modulo",
                    span,
                )
            })?;
            let prod = q.checked_mul(*y).ok_or_else(|| {
                RuntimeError::new(
                    RuntimeErrorKind::OverflowError,
                    "integer overflow in modulo",
                    span,
                )
            })?;
            let rem = x.checked_sub(prod).ok_or_else(|| {
                RuntimeError::new(
                    RuntimeErrorKind::OverflowError,
                    "integer overflow in modulo",
                    span,
                )
            })?;
            Ok(Value::Ig(rem))
        }
        (Value::Big(x), Value::Big(y)) => {
            let (_, r) = x
                .floor_div_mod(y)
                .map_err(|msg| RuntimeError::new(RuntimeErrorKind::DivisionError, msg, span))?;
            Ok(Value::Big(r))
        }
        (Value::Big(x), Value::Ig(y)) => {
            let (_, r) = x
                .floor_div_mod(&BigInt::from_i64(*y))
                .map_err(|msg| RuntimeError::new(RuntimeErrorKind::DivisionError, msg, span))?;
            Ok(Value::Big(r))
        }
        (Value::Ig(x), Value::Big(y)) => {
            let (_, r) = BigInt::from_i64(*x)
                .floor_div_mod(y)
                .map_err(|msg| RuntimeError::new(RuntimeErrorKind::DivisionError, msg, span))?;
            Ok(Value::Big(r))
        }
        _ => {
            let lhs = to_f64_numeric(a, span)?;
            let rhs = to_f64_numeric(b, span)?;
            if rhs == 0.0 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::DivisionError,
                    "division by zero",
                    span,
                ));
            }
            let q = (lhs / rhs).floor();
            Ok(Value::F(lhs - q * rhs))
        }
    }
}

pub fn pow_values(a: &Value, b: &Value, span: Option<Span>) -> Result<Value, RuntimeError> {
    if let Value::Cx(ar, ai) = a {
        let exp = to_f64_numeric(b, span)?;
        let r = ar.hypot(*ai);
        let theta = ai.atan2(*ar);
        let new_r = r.powf(exp);
        let new_theta = theta * exp;
        return Ok(Value::Cx(new_r * new_theta.cos(), new_r * new_theta.sin()));
    }
    match (a, b) {
        (Value::Ig(base), Value::Ig(exp)) if *exp >= 0 => {
            let e = u32::try_from(*exp).map_err(|_| {
                RuntimeError::new(RuntimeErrorKind::OverflowError, "exponent overflow", span)
            })?;
            base.checked_pow(e).map(Value::Ig).ok_or_else(|| {
                RuntimeError::new(
                    RuntimeErrorKind::OverflowError,
                    "integer overflow in power",
                    span,
                )
            })
        }
        (Value::Big(base), Value::Ig(exp)) if *exp >= 0 => {
            let e = u32::try_from(*exp).map_err(|_| {
                RuntimeError::new(RuntimeErrorKind::OverflowError, "exponent overflow", span)
            })?;
            Ok(Value::Big(base.pow_u32(e)))
        }
        (Value::Big(base), Value::Big(exp)) if !exp.neg => {
            let e_i64 = exp.to_i64().ok_or_else(|| {
                RuntimeError::new(RuntimeErrorKind::OverflowError, "exponent overflow", span)
            })?;
            let e = u32::try_from(e_i64).map_err(|_| {
                RuntimeError::new(RuntimeErrorKind::OverflowError, "exponent overflow", span)
            })?;
            Ok(Value::Big(base.pow_u32(e)))
        }
        _ => {
            let lhs = to_f64_numeric(a, span)?;
            let rhs = to_f64_numeric(b, span)?;
            Ok(Value::F(lhs.powf(rhs)))
        }
    }
}

pub fn cmp_values(
    a: &Value,
    b: &Value,
    span: Option<Span>,
) -> Result<std::cmp::Ordering, RuntimeError> {
    match (a, b) {
        (Value::Ig(x), Value::Ig(y)) => Ok(x.cmp(y)),
        (Value::Big(x), Value::Big(y)) => Ok(x.cmp_val(y)),
        (Value::Ig(x), Value::Big(y)) => Ok(BigInt::from_i64(*x).cmp_val(y)),
        (Value::Big(x), Value::Ig(y)) => Ok(x.cmp_val(&BigInt::from_i64(*y))),
        (Value::Ig(x), Value::F(y)) => (*x as f64).partial_cmp(y).ok_or_else(|| {
            RuntimeError::new(RuntimeErrorKind::ValueError, "cannot compare NaN", span)
        }),
        (Value::F(x), Value::Ig(y)) => x.partial_cmp(&(*y as f64)).ok_or_else(|| {
            RuntimeError::new(RuntimeErrorKind::ValueError, "cannot compare NaN", span)
        }),
        (Value::Big(x), Value::F(y)) => x.to_f64().partial_cmp(y).ok_or_else(|| {
            RuntimeError::new(RuntimeErrorKind::ValueError, "cannot compare NaN", span)
        }),
        (Value::F(x), Value::Big(y)) => x.partial_cmp(&y.to_f64()).ok_or_else(|| {
            RuntimeError::new(RuntimeErrorKind::ValueError, "cannot compare NaN", span)
        }),
        (Value::F(x), Value::F(y)) => x.partial_cmp(y).ok_or_else(|| {
            RuntimeError::new(RuntimeErrorKind::ValueError, "cannot compare NaN", span)
        }),
        (Value::C(x), Value::C(y)) => Ok(x.cmp(y)),
        (Value::S(x), Value::S(y)) => Ok(x.cmp(y)),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("cannot compare '{}' and '{}'", a.type_name(), b.type_name()),
            span,
        )),
    }
}

fn to_f64_numeric(v: &Value, span: Option<Span>) -> Result<f64, RuntimeError> {
    match v {
        Value::Ig(n) => Ok(*n as f64),
        Value::F(x) => Ok(*x),
        Value::Big(b) => Ok(b.to_f64()),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("expected numeric operand, found '{}'", v.type_name()),
            span,
        )),
    }
}

fn to_complex(v: &Value, span: Option<Span>) -> Result<(f64, f64), RuntimeError> {
    match v {
        Value::Cx(r, i) => Ok((*r, *i)),
        Value::Ig(n) => Ok((*n as f64, 0.0)),
        Value::F(x) => Ok((*x, 0.0)),
        Value::Big(b) => Ok((b.to_f64(), 0.0)),
        _ => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!(
                "expected numeric/complex operand, found '{}'",
                v.type_name()
            ),
            span,
        )),
    }
}

fn floor_div_i64(a: i64, b: i64) -> Option<i64> {
    let q = a.checked_div(b)?;
    let r = a.checked_rem(b)?;
    if r != 0 && ((r < 0) != (b < 0)) {
        q.checked_sub(1)
    } else {
        Some(q)
    }
}

/// Insert element into a Set backing vector if not already present (preserving uniqueness).
pub fn set_insert_unique(
    items: &mut Vec<Value>,
    val: Value,
    span: Option<Span>,
) -> Result<(), RuntimeError> {
    val.ensure_hashable(span)?;
    if !items.iter().any(|existing| existing.strict_eq(&val)) {
        items.push(val);
    }
    Ok(())
}

/// Insert or overwrite a key-value pair in an insertion-ordered Map.
pub fn map_set_entry(
    pairs: &mut Vec<(Value, Value)>,
    key: Value,
    val: Value,
    span: Option<Span>,
) -> Result<(), RuntimeError> {
    key.ensure_hashable(span)?;
    if let Some((_, existing_val)) = pairs.iter_mut().find(|(k, _)| k.strict_eq(&key)) {
        *existing_val = val;
    } else {
        pairs.push((key, val));
    }
    Ok(())
}

/// Compute slice indices with exclusive stop, negative indexing, negative steps, and clamping.
pub fn compute_slice_indices(
    len: usize,
    start: Option<i64>,
    stop: Option<i64>,
    step: Option<i64>,
    span: Option<Span>,
) -> Result<Vec<usize>, RuntimeError> {
    let step_val = step.unwrap_or(1);
    if step_val == 0 {
        return Err(RuntimeError::new(
            RuntimeErrorKind::ValueError,
            "slice step cannot be zero",
            span,
        ));
    }
    let n = len as i64;
    let mut indices = Vec::new();
    if step_val > 0 {
        let mut s = match start {
            Some(v) => {
                let idx = if v < 0 { n + v } else { v };
                idx.clamp(0, n)
            }
            None => 0,
        };
        let e = match stop {
            Some(v) => {
                let idx = if v < 0 { n + v } else { v };
                idx.clamp(0, n)
            }
            None => n,
        };
        while s < e {
            indices.push(s as usize);
            s += step_val;
        }
    } else {
        let mut s = match start {
            Some(v) => {
                let idx = if v < 0 { n + v } else { v };
                if idx >= n {
                    n - 1
                } else {
                    idx
                }
            }
            None => n - 1,
        };
        let e = match stop {
            Some(v) => {
                let idx = if v < 0 { n + v } else { v };
                if idx < -1 {
                    -1
                } else {
                    idx
                }
            }
            None => -1,
        };
        while s > e {
            if s >= 0 && s < n {
                indices.push(s as usize);
            }
            s += step_val;
        }
    }
    Ok(indices)
}
