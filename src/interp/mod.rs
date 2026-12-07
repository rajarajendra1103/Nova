use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::rc::Rc;

use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc, Mutex,
};

use crate::ast::{
    AugOp, BinaryOp, CallArg, Decorator, DestructPattern, EnumVariantDef, Expr, ExprKind,
    ImportItem, MatchPattern, Param, Program, Stmt, StmtKind, TypeExpr, UnaryOp, Visibility,
};
use crate::bench::ProfileCollector;
use crate::dap::{DebugFrame, DebugSession, DebugVar, PausedState};
use crate::diagnostics::Span;
use crate::lexer::Lexer;
use crate::modules::ModuleRegistry;
use crate::parser::Parser;
use crate::runtime::bigint::BigInt;
use crate::runtime::parallel::{
    parallel_count, parallel_for_exec, parallel_minmax, parallel_sum, snapshot_env, SyncValue,
    WorkerPool,
};
use crate::runtime::{
    add_values, cmp_values, compute_slice_indices, div_values, floor_div_values, map_set_entry,
    mod_values, mul_values, pow_values, set_insert_unique, sub_values, Binding, BoundMethodDef,
    CancellationTokenInner, ChannelInner, ClassDef, EnumCtorVal, EnumDef, EnumVariantMeta,
    EnumVariantVal, Env, FieldSlot, FnBody, FunctionDef, GenFrame, GenIter, GeneratorState,
    InstanceObj, InterfaceDef, MethodMeta, ModuleInstance, PropertyDef, RuntimeError,
    RuntimeErrorKind, SemaphoreInner, TaskHandle, TaskInner, Value,
};
use crate::sema::SemanticAnalyzer;

const MAX_CALL_DEPTH: usize = 1000;

enum ControlFlow {
    None,
    Return(Value),
    TailCall {
        func: Rc<FunctionDef>,
        bound: Vec<Option<Value>>,
        span: Span,
    },
    Skip,
    Stop,
}

/// AST tree-walking interpreter for Nova (ADR-010).
pub struct Interpreter<'a, W: Write> {
    stdout: &'a mut W,
    call_depth: usize,
    par_depth: usize,
    try_depth: usize,
    in_async_depth: usize,
    call_stack: Vec<String>,
    owner_class_stack: Vec<String>,
    type_subst_stack: Vec<HashMap<String, TypeExpr>>,
    known_classes: HashMap<String, Rc<ClassDef>>,
    active_errors: Vec<RuntimeError>,
    root_env: Rc<RefCell<Env>>,
    base_dir: PathBuf,
    modules: Rc<RefCell<ModuleRegistry>>,
    exports: HashMap<String, Value>,
    shared_decls: Vec<Stmt>,
    current_file: String,
    call_lines: Vec<(String, usize)>,
    profiler: Option<ProfileCollector>,
    debugger: Option<Arc<DebugSession>>,
}

impl<'a, W: Write> Interpreter<'a, W> {
    pub fn new(stdout: &'a mut W) -> Self {
        let base_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::with_base_dir(stdout, base_dir)
    }

    pub fn with_base_dir(stdout: &'a mut W, base_dir: PathBuf) -> Self {
        Self {
            stdout,
            call_depth: 0,
            par_depth: 0,
            try_depth: 0,
            in_async_depth: 0,
            call_stack: Vec::new(),
            owner_class_stack: Vec::new(),
            type_subst_stack: Vec::new(),
            known_classes: HashMap::new(),
            active_errors: Vec::new(),
            root_env: Env::new(None),
            base_dir,
            modules: Rc::new(RefCell::new(ModuleRegistry::new())),
            exports: HashMap::new(),
            shared_decls: Vec::new(),
            current_file: "<script>".to_string(),
            call_lines: Vec::new(),
            profiler: None,
            debugger: None,
        }
    }

    pub fn set_current_file(&mut self, file: &str) {
        self.current_file = file.to_string();
    }

    pub fn enable_profiler(&mut self) {
        self.profiler = Some(ProfileCollector::new());
    }

    pub fn take_profile(&mut self) -> Option<ProfileCollector> {
        let mut prof = self.profiler.take()?;
        prof.finish();
        Some(prof)
    }

    pub fn set_debugger(&mut self, session: Arc<DebugSession>) {
        self.debugger = Some(session);
    }

    #[inline(never)]
    fn collect_env_debug_vars(env: &Env) -> Vec<DebugVar> {
        let mut vars = Vec::new();
        for (name, b) in &env.vars {
            if matches!(
                b.value,
                Value::Function(_)
                    | Value::Overloaded(_)
                    | Value::Class(_)
                    | Value::Interface(_)
                    | Value::EnumDef(_)
                    | Value::Module(_)
            ) {
                continue;
            }
            vars.push(DebugVar {
                name: name.clone(),
                value: b.value.format_repr(),
                ty: b.value.type_name().to_string(),
            });
        }
        vars.sort_by(|a, b| a.name.cmp(&b.name));
        vars
    }

    #[inline(never)]
    fn debug_pause_check(
        &mut self,
        span: Span,
        env: &Rc<RefCell<Env>>,
    ) -> Result<bool, RuntimeError> {
        let Some(dbg) = self.debugger.clone() else {
            return Ok(true);
        };
        let file = self.current_file.clone();
        let line = span.line;
        let depth = self.call_depth;
        let root_env = Rc::clone(&self.root_env);
        let call_stack = self.call_stack.clone();
        let call_lines = self.call_lines.clone();

        let prev_dbg = self.debugger.take();
        let keep_going = dbg.on_statement(
            &file,
            line,
            depth,
            |reason| {
                let locals = Self::collect_env_debug_vars(&env.borrow());
                let globals = if Rc::ptr_eq(env, &root_env) {
                    locals.clone()
                } else {
                    Self::collect_env_debug_vars(&root_env.borrow())
                };
                let mut frames = Vec::new();
                let top_name = call_stack
                    .last()
                    .cloned()
                    .unwrap_or_else(|| "<module>".to_string());
                frames.push(DebugFrame {
                    id: 1,
                    name: top_name,
                    source: file.clone(),
                    line,
                    locals: locals.clone(),
                    globals: globals.clone(),
                });
                for (next_id, i) in (2i64..).zip((0..call_stack.len()).rev()) {
                    let caller_name = if i == 0 {
                        "<module>".to_string()
                    } else {
                        call_stack[i - 1].clone()
                    };
                    let (src_f, src_l) = call_lines
                        .get(i)
                        .cloned()
                        .unwrap_or_else(|| (file.clone(), 1));
                    frames.push(DebugFrame {
                        id: next_id,
                        name: caller_name,
                        source: src_f,
                        line: src_l,
                        locals: globals.clone(),
                        globals: globals.clone(),
                    });
                }
                PausedState {
                    reason: reason.to_string(),
                    frames,
                }
            },
            |expr_src| {
                let tokens = Lexer::new(expr_src).tokenize().map_err(|d| d.message)?;
                let prog = Parser::new(tokens).parse_program().map_err(|d| d.message)?;
                match prog.statements.first().map(|s| &s.kind) {
                    Some(StmtKind::ExprStmt(expr)) => match self.eval_expr(expr, env) {
                        Ok(val) => Ok((val.format_repr(), val.type_name().to_string())),
                        Err(e) => Err(e.message),
                    },
                    _ => Err("expected expression".to_string()),
                }
            },
        );
        self.debugger = prev_dbg;
        Ok(keep_going)
    }

    pub fn stdout_mut(&mut self) -> &mut W {
        self.stdout
    }

    pub fn execute(&mut self, program: &Program) -> Result<Value, RuntimeError> {
        self.root_env = Env::new(None);
        self.exports.clear();
        self.shared_decls.clear();
        self.execute_incremental(program)
    }

    pub fn execute_incremental(&mut self, program: &Program) -> Result<Value, RuntimeError> {
        let root_env = Rc::clone(&self.root_env);
        for stmt in &program.statements {
            let inner = match &stmt.kind {
                StmtKind::Export(s) => s.as_ref(),
                _ => stmt,
            };
            if matches!(
                inner.kind,
                StmtKind::Import(_)
                    | StmtKind::EnumDecl { .. }
                    | StmtKind::ClassDecl { .. }
                    | StmtKind::InterfaceDecl { .. }
                    | StmtKind::FnDecl { .. }
            ) {
                self.shared_decls.push(stmt.clone());
            }
        }
        self.hoist_functions(&program.statements, &root_env);
        let mut last = Value::Void;
        for stmt in &program.statements {
            if self.debugger.is_none() {
                if let StmtKind::ExprStmt(expr) = &stmt.kind {
                    if let Some(ref mut p) = self.profiler {
                        p.on_stmt();
                    }
                    last = self.eval_expr(expr, &root_env)?;
                    continue;
                }
            }
            last = Value::Void;
            match self.exec_stmt(stmt, &root_env)? {
                ControlFlow::None => {}
                ControlFlow::Return(v) => {
                    last = v;
                    break;
                }
                ControlFlow::TailCall { func, bound, span } => {
                    last = self.exec_user_fn_bound(&func, bound, span)?;
                    break;
                }
                ControlFlow::Skip | ControlFlow::Stop => {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::RuntimeError,
                        "loop control statement outside loop",
                        Some(stmt.span),
                    ));
                }
            }
        }
        Ok(last)
    }

    fn hoist_functions(&mut self, stmts: &[Stmt], env: &Rc<RefCell<Env>>) {
        for stmt in stmts {
            let target = match &stmt.kind {
                StmtKind::Export(inner) => inner.as_ref(),
                _ => stmt,
            };
            match &target.kind {
                StmtKind::FnDecl {
                    name,
                    type_params,
                    params,
                    return_type,
                    body,
                    is_async,
                    ..
                } => {
                    let func = Rc::new(FunctionDef {
                        name: name.clone(),
                        type_params: type_params.clone(),
                        params: params.clone(),
                        return_type: return_type.clone(),
                        body: FnBody::Block(body.clone()),
                        closure_env: Rc::clone(env),
                        is_async: *is_async,
                        owner_class: None,
                    });
                    let mut e = env.borrow_mut();
                    match e.vars.get(name).map(|b| b.value.clone()) {
                        Some(Value::Function(existing)) => {
                            e.vars.insert(
                                name.clone(),
                                Binding {
                                    value: Value::Overloaded(vec![existing, func]),
                                    static_type: None,
                                },
                            );
                        }
                        Some(Value::Overloaded(mut list)) => {
                            list.push(func);
                            e.vars.insert(
                                name.clone(),
                                Binding {
                                    value: Value::Overloaded(list),
                                    static_type: None,
                                },
                            );
                        }
                        _ => {
                            e.vars.insert(
                                name.clone(),
                                Binding {
                                    value: Value::Function(func),
                                    static_type: None,
                                },
                            );
                        }
                    }
                }
                StmtKind::InterfaceDecl {
                    name,
                    type_params: _,
                    methods,
                } => {
                    let iface = Rc::new(InterfaceDef {
                        name: name.clone(),
                        methods: methods.clone(),
                    });
                    env.borrow_mut().vars.insert(
                        name.clone(),
                        Binding {
                            value: Value::Interface(iface),
                            static_type: None,
                        },
                    );
                }
                StmtKind::ClassDecl {
                    name,
                    type_params,
                    parent,
                    parent_type_args,
                    interfaces,
                    is_abstract,
                    is_final,
                    is_frozen,
                    decorators: _,
                    body,
                } => {
                    if let Ok(class_def) = self.build_class_def(
                        name,
                        type_params,
                        parent.as_deref(),
                        parent_type_args,
                        interfaces,
                        *is_abstract,
                        *is_final,
                        *is_frozen,
                        body,
                        env,
                        false,
                    ) {
                        self.known_classes
                            .insert(name.clone(), Rc::clone(&class_def));
                        env.borrow_mut().vars.insert(
                            name.clone(),
                            Binding {
                                value: Value::Class(class_def),
                                static_type: None,
                            },
                        );
                    }
                }
                _ => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_class_def(
        &mut self,
        name: &str,
        type_params: &[String],
        parent: Option<&str>,
        parent_type_args: &[TypeExpr],
        interfaces: &[String],
        is_abstract_explicit: bool,
        is_final: bool,
        is_frozen: bool,
        body: &[Stmt],
        env: &Rc<RefCell<Env>>,
        apply_custom_decorators: bool,
    ) -> Result<Rc<ClassDef>, RuntimeError> {
        let mut hierarchy = vec![name.to_string()];
        let mut base_error_kind = None;
        let mut parent_def: Option<Rc<ClassDef>> = None;

        if let Some(pname) = parent {
            if let Some(kind) = RuntimeErrorKind::from_name(pname) {
                base_error_kind = Some(kind);
                hierarchy.push(pname.to_string());
                if pname != "Error" {
                    hierarchy.push("Error".to_string());
                }
            } else if let Some(Value::Class(pc)) = env.borrow().get_var(pname) {
                base_error_kind = pc.base_error_kind.clone();
                hierarchy.extend(pc.hierarchy.clone());
                parent_def = Some(pc);
            }
        }

        let mut field_defaults = Vec::new();
        let mut class_attrs: HashMap<String, FieldSlot> = HashMap::new();
        let mut methods: HashMap<String, Rc<FunctionDef>> = HashMap::new();
        let mut method_meta: HashMap<String, MethodMeta> = HashMap::new();
        let mut overloads: HashMap<String, Vec<Rc<FunctionDef>>> = HashMap::new();
        let mut abstract_methods: HashSet<String> = HashSet::new();
        let mut final_methods: HashSet<String> = HashSet::new();
        let mut properties: HashMap<String, PropertyDef> = HashMap::new();
        let mut nested_classes: HashMap<String, Rc<ClassDef>> = HashMap::new();

        if let Some(ref pc) = parent_def {
            field_defaults.extend(pc.field_defaults.clone());
            class_attrs.extend(pc.class_attrs.borrow().clone());
            methods.extend(pc.methods.clone());
            method_meta.extend(pc.method_meta.clone());
            overloads.extend(pc.overloads.clone());
            abstract_methods.extend(pc.abstract_methods.clone());
            final_methods.extend(pc.final_methods.clone());
            properties.extend(pc.properties.clone());
        }

        let mut own_abstract = false;
        let mut seen_own_methods: HashSet<String> = HashSet::new();
        for stmt in body {
            match &stmt.kind {
                StmtKind::Assign {
                    name: fname,
                    type_ann,
                    visibility,
                    value,
                    ..
                } => {
                    let attr_val = self.eval_expr(value, env).unwrap_or(Value::Null);
                    class_attrs.insert(
                        fname.clone(),
                        FieldSlot {
                            value: attr_val,
                            visibility: *visibility,
                            type_ann: type_ann.clone(),
                            declaring_class: name.to_string(),
                        },
                    );
                }
                StmtKind::ClassDecl {
                    name: nname,
                    type_params: ntp,
                    parent: np,
                    parent_type_args: npta,
                    interfaces: nifaces,
                    is_abstract: nabs,
                    is_final: nfin,
                    is_frozen: nfrz,
                    decorators: _,
                    body: nbody,
                } => {
                    let full_nested = format!("{}.{}", name, nname);
                    let nc = self.build_class_def(
                        &full_nested,
                        ntp,
                        np.as_deref(),
                        npta,
                        nifaces,
                        *nabs,
                        *nfin,
                        *nfrz,
                        nbody,
                        env,
                        apply_custom_decorators,
                    )?;
                    self.known_classes.insert(full_nested, Rc::clone(&nc));
                    nested_classes.insert(nname.clone(), nc);
                }
                StmtKind::FnDecl {
                    name: mname,
                    type_params: mtp,
                    params,
                    return_type,
                    body: mbody,
                    is_async,
                    visibility,
                    is_final: mfinal,
                    decorators,
                } => {
                    let is_abs = decorators.contains(&Decorator::Abstract);
                    let is_static = decorators.contains(&Decorator::StaticMethod);
                    let is_clsmethod = decorators.contains(&Decorator::ClassMethod);
                    let is_prop = decorators.contains(&Decorator::Property);
                    let is_setter = decorators.contains(&Decorator::Setter);

                    if is_abs {
                        own_abstract = true;
                        abstract_methods.insert(mname.clone());
                    } else {
                        abstract_methods.remove(mname);
                    }
                    if *mfinal {
                        final_methods.insert(mname.clone());
                    }

                    let mut f = Rc::new(FunctionDef {
                        name: format!("{}.{}", name, mname),
                        type_params: mtp.clone(),
                        params: params.clone(),
                        return_type: return_type.clone(),
                        body: FnBody::Block(mbody.clone()),
                        closure_env: Rc::clone(env),
                        is_async: *is_async,
                        owner_class: Some(name.to_string()),
                    });
                    if apply_custom_decorators
                        && decorators.iter().any(|d| matches!(d, Decorator::Custom(_)))
                    {
                        let decorated = self.apply_custom_decorators_val(
                            Value::Function(Rc::clone(&f)),
                            decorators,
                            env,
                            stmt.span,
                        )?;
                        if let Value::Function(wf) = decorated {
                            f = wf;
                        }
                    }

                    if is_prop {
                        let entry =
                            properties
                                .entry(mname.clone())
                                .or_insert_with(|| PropertyDef {
                                    visibility: *visibility,
                                    declaring_class: name.to_string(),
                                    ..Default::default()
                                });
                        entry.getter = Some(Rc::clone(&f));
                        entry.visibility = *visibility;
                    } else if is_setter {
                        let entry =
                            properties
                                .entry(mname.clone())
                                .or_insert_with(|| PropertyDef {
                                    visibility: *visibility,
                                    declaring_class: name.to_string(),
                                    ..Default::default()
                                });
                        entry.setter = Some(Rc::clone(&f));
                    } else {
                        methods.insert(mname.clone(), Rc::clone(&f));
                        method_meta.insert(
                            mname.clone(),
                            MethodMeta {
                                visibility: *visibility,
                                is_static,
                                is_classmethod: is_clsmethod,
                                is_final: *mfinal,
                                is_abstract: is_abs,
                                declaring_class: name.to_string(),
                            },
                        );
                        if seen_own_methods.insert(mname.clone()) {
                            overloads.insert(mname.clone(), vec![f]);
                        } else {
                            overloads.entry(mname.clone()).or_default().push(f);
                        }
                    }
                }
                _ => {}
            }
        }

        let all_interfaces = if let Some(ref pc) = parent_def {
            let mut merged = pc.interfaces.clone();
            for i in interfaces {
                if !merged.contains(i) {
                    merged.push(i.clone());
                }
            }
            merged
        } else {
            interfaces.to_vec()
        };

        Ok(Rc::new(ClassDef {
            name: name.to_string(),
            type_params: type_params.to_vec(),
            parent_name: parent.map(String::from),
            parent_type_args: parent_type_args.to_vec(),
            parent_class: parent_def,
            hierarchy,
            interfaces: all_interfaces,
            is_abstract: is_abstract_explicit || own_abstract,
            is_final,
            is_frozen,
            base_error_kind,
            field_defaults,
            class_attrs: RefCell::new(class_attrs),
            methods,
            method_meta,
            overloads,
            abstract_methods,
            final_methods,
            properties,
            nested_classes,
            def_env: Rc::clone(env),
        }))
    }

    fn exec_block(
        &mut self,
        stmts: &[Stmt],
        env: &Rc<RefCell<Env>>,
    ) -> Result<ControlFlow, RuntimeError> {
        for stmt in stmts {
            match self.exec_stmt(stmt, env)? {
                ControlFlow::None => {}
                cf => return Ok(cf),
            }
        }
        Ok(ControlFlow::None)
    }

    fn exec_stmt(
        &mut self,
        stmt: &Stmt,
        env: &Rc<RefCell<Env>>,
    ) -> Result<ControlFlow, RuntimeError> {
        if let Some(ref mut p) = self.profiler {
            p.on_stmt();
        }
        if self.debugger.is_some() && !self.debug_pause_check(stmt.span, env)? {
            return Err(RuntimeError::new(
                RuntimeErrorKind::CancelledError,
                "debug session terminated",
                Some(stmt.span),
            ));
        }
        match &stmt.kind {
            StmtKind::Assign {
                name,
                is_const: _,
                visibility: _,
                type_ann,
                value,
            } => {
                let val = self.eval_expr(value, env)?;
                let resolved_ann = type_ann.as_ref().map(|t| self.resolve_active_type(t));
                let existing_ty = {
                    let e = env.borrow();
                    e.vars.get(name).and_then(|b| b.static_type.clone())
                };
                if let Some(ref ty) = existing_ty {
                    ensure_runtime_type(ty, &val, Some(stmt.span))?;
                } else if let Some(ref ty) = resolved_ann {
                    ensure_runtime_type(ty, &val, Some(stmt.span))?;
                }
                let mut e = env.borrow_mut();
                if let Some(existing) = e.vars.get_mut(name) {
                    existing.value = val;
                } else {
                    e.vars.insert(
                        name.clone(),
                        Binding {
                            value: val,
                            static_type: resolved_ann,
                        },
                    );
                }
                Ok(ControlFlow::None)
            }
            StmtKind::TupleUnpack { names, value } => {
                let val = self.eval_expr(value, env)?;
                let items = match val {
                    Value::Tuple(v) => v,
                    Value::List(v) => v.borrow().clone(),
                    Value::Generator(gen_rc) => {
                        let mut out = Vec::new();
                        while let Some(item) = self.step_generator(&gen_rc, stmt.span)? {
                            out.push(item);
                        }
                        out
                    }
                    other => {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::TypeError,
                            format!("cannot unpack '{}' into tuple variables", other.type_name()),
                            Some(stmt.span),
                        ));
                    }
                };
                if items.len() != names.len() {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!(
                            "cannot unpack {} values into {} variables",
                            items.len(),
                            names.len()
                        ),
                        Some(stmt.span),
                    ));
                }
                let mut e = env.borrow_mut();
                for (name, item) in names.iter().zip(items) {
                    if let Some(existing) = e.vars.get_mut(name) {
                        if let Some(ref ty) = existing.static_type {
                            ensure_runtime_type(ty, &item, Some(stmt.span))?;
                        }
                        existing.value = item;
                    } else {
                        e.vars.insert(
                            name.clone(),
                            Binding {
                                value: item,
                                static_type: None,
                            },
                        );
                    }
                }
                Ok(ControlFlow::None)
            }
            StmtKind::DestructAssign {
                pattern,
                is_const: _,
                value,
            } => {
                let val = self.eval_expr(value, env)?;
                self.bind_destruct_pattern(pattern, val, env, stmt.span)?;
                Ok(ControlFlow::None)
            }
            StmtKind::IndexAssign {
                target,
                index,
                value,
            } => {
                let tv = self.eval_expr(target, env)?;
                let iv = self.eval_expr(index, env)?;
                let val = self.eval_expr(value, env)?;
                match tv {
                    Value::List(items) => {
                        let idx = expect_ig(&iv, Some(index.span))?;
                        let mut borrowed = items.borrow_mut();
                        let len = borrowed.len() as i64;
                        let actual = if idx < 0 { len + idx } else { idx };
                        if actual < 0 || actual >= len {
                            return Err(RuntimeError::new(
                                RuntimeErrorKind::IndexError,
                                format!("list index {} out of range (len {})", idx, len),
                                Some(stmt.span),
                            ));
                        }
                        borrowed[actual as usize] = val;
                    }
                    Value::Map(pairs) => {
                        map_set_entry(&mut pairs.borrow_mut(), iv, val, Some(stmt.span))?;
                    }
                    Value::Instance(inst) => {
                        let set_m = inst.borrow().class_def.methods.get("setitem").cloned();
                        if let Some(m) = set_m {
                            self.call_user_fn_values(
                                &m,
                                vec![Value::Instance(Rc::clone(&inst)), iv, val],
                                stmt.span,
                            )?;
                        } else {
                            return Err(RuntimeError::new(
                                RuntimeErrorKind::TypeError,
                                format!(
                                    "type '{}' does not support item assignment",
                                    inst.borrow().class_def.name
                                ),
                                Some(stmt.span),
                            ));
                        }
                    }
                    other => {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::TypeError,
                            format!(
                                "type '{}' does not support item assignment",
                                other.type_name()
                            ),
                            Some(stmt.span),
                        ));
                    }
                }
                Ok(ControlFlow::None)
            }
            StmtKind::FieldAssign {
                target,
                field,
                visibility,
                type_ann,
                value,
            } => {
                let tv = self.eval_expr(target, env)?;
                let val = self.eval_expr(value, env)?;
                self.set_object_attr(tv, field, *visibility, type_ann.as_ref(), val, stmt.span)?;
                Ok(ControlFlow::None)
            }
            StmtKind::Check {
                branches,
                else_body,
            } => {
                for (cond, body) in branches {
                    let c = self.eval_expr(cond, env)?;
                    if expect_bool(&c, Some(cond.span))? {
                        return self.exec_block(body, env);
                    }
                }
                if let Some(eb) = else_body {
                    return self.exec_block(eb, env);
                }
                Ok(ControlFlow::None)
            }
            StmtKind::Match { subject, arms } => {
                self.exec_match_stmt(subject, arms, env, stmt.span)
            }
            StmtKind::AugAssign { name, op, value } => {
                let rhs = self.eval_expr(value, env)?;
                let current = env
                    .borrow()
                    .vars
                    .get(name)
                    .map(|b| b.value.clone())
                    .ok_or_else(|| {
                        RuntimeError::new(
                            RuntimeErrorKind::NameError,
                            format!("undefined local variable '{}'", name),
                            Some(stmt.span),
                        )
                    })?;
                let bin_op = match op {
                    AugOp::Add => BinaryOp::Add,
                    AugOp::Sub => BinaryOp::Sub,
                    AugOp::Mul => BinaryOp::Mul,
                    AugOp::Div => BinaryOp::Div,
                    AugOp::FloorDiv => BinaryOp::FloorDiv,
                    AugOp::Mod => BinaryOp::Mod,
                };
                let updated = self.eval_binary_op(bin_op, &current, &rhs, stmt.span)?;
                let mut e = env.borrow_mut();
                if let Some(binding) = e.vars.get_mut(name) {
                    if let Some(ref ty) = binding.static_type {
                        ensure_runtime_type(ty, &updated, Some(stmt.span))?;
                    }
                    binding.value = updated;
                }
                Ok(ControlFlow::None)
            }
            StmtKind::If {
                branches,
                else_body,
            } => {
                for (cond, body) in branches {
                    let c = self.eval_expr(cond, env)?;
                    if expect_bool(&c, Some(cond.span))? {
                        return self.exec_block(body, env);
                    }
                }
                if let Some(eb) = else_body {
                    return self.exec_block(eb, env);
                }
                Ok(ControlFlow::None)
            }
            StmtKind::While { cond, body } => {
                loop {
                    let c = self.eval_expr(cond, env)?;
                    if !expect_bool(&c, Some(cond.span))? {
                        break;
                    }
                    match self.exec_block(body, env)? {
                        ControlFlow::None | ControlFlow::Skip => {}
                        ControlFlow::Stop => break,
                        cf @ (ControlFlow::Return(_) | ControlFlow::TailCall { .. }) => {
                            return Ok(cf)
                        }
                    }
                }
                Ok(ControlFlow::None)
            }
            StmtKind::For {
                var,
                var_pattern,
                iter,
                filter,
                body,
            } => self.exec_for_stmt(
                var,
                var_pattern.as_ref(),
                iter,
                filter.as_ref(),
                body,
                env,
                stmt.span,
            ),
            StmtKind::ParallelFor {
                var,
                iter,
                filter,
                body,
            } => self.exec_par_for_stmt(var, iter, filter.as_ref(), body, env, stmt.span),
            StmtKind::FnDecl {
                name,
                type_params,
                params,
                return_type,
                body,
                is_async,
                decorators,
                ..
            } => {
                if decorators.iter().any(|d| matches!(d, Decorator::Custom(_))) {
                    let base = Value::Function(Rc::new(FunctionDef {
                        name: name.clone(),
                        type_params: type_params.clone(),
                        params: params.clone(),
                        return_type: return_type.clone(),
                        body: FnBody::Block(body.clone()),
                        closure_env: Rc::clone(env),
                        is_async: *is_async,
                        owner_class: None,
                    }));
                    let decorated =
                        self.apply_custom_decorators_val(base, decorators, env, stmt.span)?;
                    env.borrow_mut().vars.insert(
                        name.clone(),
                        Binding {
                            value: decorated,
                            static_type: None,
                        },
                    );
                }
                Ok(ControlFlow::None)
            }
            StmtKind::Yield { .. } => Err(RuntimeError::new(
                RuntimeErrorKind::RuntimeError,
                "'yield' cannot execute outside a generator",
                Some(stmt.span),
            )),
            StmtKind::InterfaceDecl { .. } | StmtKind::Pass => Ok(ControlFlow::None),
            StmtKind::Unsafe { body } => {
                let mut flow = ControlFlow::None;
                for s in body {
                    flow = self.exec_stmt(s, env)?;
                    if !matches!(flow, ControlFlow::None) {
                        break;
                    }
                }
                Ok(flow)
            }
            StmtKind::Arena { binding, body } => {
                let aid = crate::modules::mem::enter_arena();
                let prev = binding.as_ref().and_then(|b| {
                    env.borrow_mut().vars.insert(
                        b.clone(),
                        Binding {
                            value: Value::Arena(aid),
                            static_type: None,
                        },
                    )
                });
                let res: Result<ControlFlow, RuntimeError> = (|| {
                    let mut flow = ControlFlow::None;
                    for s in body {
                        flow = self.exec_stmt(s, env)?;
                        if !matches!(flow, ControlFlow::None) {
                            break;
                        }
                    }
                    Ok(flow)
                })();
                if let Some(ref b) = binding {
                    if let Some(old) = prev {
                        env.borrow_mut().vars.insert(b.clone(), old);
                    } else {
                        env.borrow_mut().vars.remove(b);
                    }
                }
                crate::modules::mem::exit_arena(aid);
                res
            }
            StmtKind::ClassDecl {
                name,
                type_params,
                parent,
                parent_type_args,
                interfaces,
                is_abstract,
                is_final,
                is_frozen,
                decorators,
                body,
            } => {
                let class_def = self.build_class_def(
                    name,
                    type_params,
                    parent.as_deref(),
                    parent_type_args,
                    interfaces,
                    *is_abstract,
                    *is_final,
                    *is_frozen,
                    body,
                    env,
                    true,
                )?;
                self.known_classes
                    .insert(name.clone(), Rc::clone(&class_def));
                let mut cls_val = Value::Class(class_def);
                if decorators.iter().any(|d| matches!(d, Decorator::Custom(_))) {
                    cls_val =
                        self.apply_custom_decorators_val(cls_val, decorators, env, stmt.span)?;
                }
                env.borrow_mut().vars.insert(
                    name.clone(),
                    Binding {
                        value: cls_val,
                        static_type: None,
                    },
                );
                Ok(ControlFlow::None)
            }
            StmtKind::EnumDecl {
                name,
                type_params: _,
                variants,
                methods,
            } => {
                let enum_def = self.build_enum_def(name, variants, methods, env, stmt.span)?;
                env.borrow_mut().vars.insert(
                    name.clone(),
                    Binding {
                        value: Value::EnumDef(enum_def),
                        static_type: None,
                    },
                );
                Ok(ControlFlow::None)
            }
            StmtKind::Try {
                body,
                handlers,
                finally_body,
            } => self.exec_try_stmt(body, handlers, finally_body.as_deref(), env, stmt.span),
            StmtKind::Throw { expr } => {
                if let Some(e) = expr {
                    let val = self.eval_expr(e, env)?;
                    let mut err = match val {
                        Value::Error(err) => *err,
                        Value::Instance(inst)
                            if inst.borrow().class_def.base_error_kind.is_some() =>
                        {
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
                                    let sv = SyncValue::from_value(&slot.value, Some(stmt.span))
                                        .unwrap_or_else(|_| {
                                            SyncValue::S(slot.value.format_display())
                                        });
                                    (k.clone(), sv)
                                })
                                .collect();
                            RuntimeError::with_custom_fields(
                                kind,
                                ib.class_def.name.clone(),
                                ib.class_def.hierarchy.clone(),
                                msg,
                                extra,
                                Some(stmt.span),
                            )
                        }
                        other => RuntimeError::new(
                            RuntimeErrorKind::RuntimeError,
                            other.format_display(),
                            Some(stmt.span),
                        ),
                    };
                    if err.span.is_none() {
                        err.span = Some(stmt.span);
                    }
                    Err(err)
                } else {
                    let err = self.active_errors.last().cloned().ok_or_else(|| {
                        RuntimeError::new(
                            RuntimeErrorKind::RuntimeError,
                            "no active error to re-throw",
                            Some(stmt.span),
                        )
                    })?;
                    Err(err)
                }
            }
            StmtKind::Import(item) => {
                match item {
                    ImportItem::Module { path, alias } => {
                        let module = self.load_module(path, stmt.span)?;
                        let local_name = alias
                            .clone()
                            .unwrap_or_else(|| path.last().cloned().unwrap_or_default());
                        env.borrow_mut().vars.insert(
                            local_name,
                            Binding {
                                value: Value::Module(module),
                                static_type: None,
                            },
                        );
                    }
                    ImportItem::From { path, names } => {
                        let module = self.load_module(path, stmt.span)?;
                        for (orig, alias) in names {
                            let val = module.exports.get(orig).cloned().ok_or_else(|| {
                                RuntimeError::new(
                                    RuntimeErrorKind::ImportError,
                                    format!("module '{}' does not export '{}'", module.name, orig),
                                    Some(stmt.span),
                                )
                            })?;
                            let local_name = alias.clone().unwrap_or_else(|| orig.clone());
                            env.borrow_mut().vars.insert(
                                local_name,
                                Binding {
                                    value: val,
                                    static_type: None,
                                },
                            );
                        }
                    }
                }
                Ok(ControlFlow::None)
            }
            StmtKind::Export(inner) => {
                let res = self.exec_stmt(inner, env)?;
                match &inner.kind {
                    StmtKind::FnDecl { name, .. }
                    | StmtKind::Assign { name, .. }
                    | StmtKind::ClassDecl { name, .. }
                    | StmtKind::InterfaceDecl { name, .. }
                    | StmtKind::EnumDecl { name, .. } => {
                        if let Some(val) = env.borrow().get_var(name) {
                            self.exports.insert(name.clone(), val);
                        }
                    }
                    _ => {}
                }
                Ok(res)
            }
            StmtKind::Return { values } => {
                if values.len() == 1 && self.try_depth == 0 {
                    if let ExprKind::Call { callee, args } = &values[0].kind {
                        if let Some(tc) =
                            self.try_prepare_tail_call(callee, args, env, values[0].span)?
                        {
                            return Ok(tc);
                        }
                    }
                }
                let val = match values.len() {
                    0 => Value::Void,
                    1 => self.eval_expr(&values[0], env)?,
                    _ => {
                        let mut items = Vec::with_capacity(values.len());
                        for v in values {
                            items.push(self.eval_expr(v, env)?);
                        }
                        Value::Tuple(items)
                    }
                };
                Ok(ControlFlow::Return(val))
            }
            StmtKind::Skip => Ok(ControlFlow::Skip),
            StmtKind::Stop => Ok(ControlFlow::Stop),
            StmtKind::ExprStmt(expr) => {
                self.eval_expr(expr, env)?;
                Ok(ControlFlow::None)
            }
        }
    }

    fn eval_iterable(
        &mut self,
        expr: &Expr,
        env: &Rc<RefCell<Env>>,
    ) -> Result<Vec<Value>, RuntimeError> {
        if let ExprKind::Range { start, stop, step } = &expr.kind {
            let start_val = match start {
                Some(s) => expect_ig(&self.eval_expr(s, env)?, Some(s.span))?,
                None => 0,
            };
            let stop_val = expect_ig(&self.eval_expr(stop, env)?, Some(stop.span))?;
            let step_val = match step {
                Some(st) => expect_ig(&self.eval_expr(st, env)?, Some(st.span))?,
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
                    out.push(Value::Ig(cur));
                    cur = cur.saturating_add(step_val);
                }
            } else {
                while cur > stop_val {
                    out.push(Value::Ig(cur));
                    cur = cur.saturating_add(step_val);
                }
            }
            return Ok(out);
        }

        let val = self.eval_expr(expr, env)?;
        self.eval_iterable_from_val(val, expr.span)
    }

    fn eval_iterable_from_val(
        &mut self,
        val: Value,
        span: Span,
    ) -> Result<Vec<Value>, RuntimeError> {
        match val {
            Value::List(items) => Ok(items.borrow().clone()),
            Value::Tuple(items) => Ok(items),
            Value::Set(items) => Ok(items.borrow().clone()),
            Value::Map(pairs) => Ok(pairs.borrow().iter().map(|(k, _)| k.clone()).collect()),
            Value::S(text) => Ok(text.chars().map(|c| Value::S(c.to_string())).collect()),
            Value::Generator(gen_rc) => {
                let mut out = Vec::new();
                while let Some(item) = self.step_generator(&gen_rc, span)? {
                    out.push(item);
                }
                Ok(out)
            }
            Value::Instance(inst) => {
                if let Some(iter_fn) = inst.borrow().class_def.methods.get("iter").cloned() {
                    let iterator = self.call_user_fn_values(
                        &iter_fn,
                        vec![Value::Instance(Rc::clone(&inst))],
                        span,
                    )?;
                    let mut out = Vec::new();
                    let next_fn = match &iterator {
                        Value::Instance(it_inst) => {
                            it_inst.borrow().class_def.methods.get("next").cloned()
                        }
                        _ => None,
                    };
                    if let Some(nf) = next_fn {
                        for _ in 0..100_000 {
                            match self.call_user_fn_values(&nf, vec![iterator.clone()], span) {
                                Ok(Value::Null) => break,
                                Ok(item) => out.push(item),
                                Err(e)
                                    if matches!(
                                        e.kind,
                                        RuntimeErrorKind::EmptyCollectionError
                                            | RuntimeErrorKind::StopIteration
                                    ) =>
                                {
                                    break
                                }
                                Err(e) => return Err(e),
                            }
                        }
                    }
                    return Ok(out);
                }
                Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    format!("type '{}' is not iterable", inst.borrow().class_def.name),
                    Some(span),
                ))
            }
            other => Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("type '{}' is not iterable", other.type_name()),
                Some(span),
            )),
        }
    }

    fn eval_expr(&mut self, expr: &Expr, env: &Rc<RefCell<Env>>) -> Result<Value, RuntimeError> {
        match &expr.kind {
            ExprKind::Int(n) => Ok(Value::Ig(*n)),
            ExprKind::BigInt(raw) => BigInt::parse(raw).map(Value::Big).map_err(|msg| {
                RuntimeError::new(RuntimeErrorKind::ValueError, msg, Some(expr.span))
            }),
            ExprKind::Float(x) => Ok(Value::F(*x)),
            ExprKind::Imag(im) => Ok(Value::Cx(0.0, *im)),
            ExprKind::Bool(b) => Ok(Value::B(*b)),
            ExprKind::Str(s) => Ok(Value::S(s.clone())),
            ExprKind::Null => Ok(Value::Null),
            ExprKind::Await(inner) => {
                let val = self.eval_expr(inner, env)?;
                match val {
                    Value::Task(handle) => handle.wait_value(),
                    other => Ok(other),
                }
            }
            ExprKind::Spawn(inner) => self.spawn_pooled_expr(inner, env, expr.span),
            ExprKind::ChannelInit(_) => Ok(Value::Channel(ChannelInner::new())),
            ExprKind::Ident(name) => env.borrow().get_var(name).ok_or_else(|| {
                RuntimeError::new(
                    RuntimeErrorKind::NameError,
                    format!("undefined variable '{}'", name),
                    Some(expr.span),
                )
            }),
            ExprKind::List(items) => {
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    vals.push(self.eval_expr(item, env)?);
                }
                Ok(Value::List(Rc::new(RefCell::new(vals))))
            }
            ExprKind::Tuple(items) => {
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    vals.push(self.eval_expr(item, env)?);
                }
                Ok(Value::Tuple(vals))
            }
            ExprKind::Set(items) => {
                let mut unique = Vec::new();
                for item in items {
                    let v = self.eval_expr(item, env)?;
                    set_insert_unique(&mut unique, v, Some(item.span))?;
                }
                Ok(Value::Set(Rc::new(RefCell::new(unique))))
            }
            ExprKind::Map(pairs) => {
                let mut entries = Vec::new();
                for (k_expr, v_expr) in pairs {
                    let k = self.eval_expr(k_expr, env)?;
                    let v = self.eval_expr(v_expr, env)?;
                    map_set_entry(&mut entries, k, v, Some(k_expr.span))?;
                }
                Ok(Value::Map(Rc::new(RefCell::new(entries))))
            }
            ExprKind::Unary { op, expr: inner } => {
                let v = self.eval_expr(inner, env)?;
                match op {
                    UnaryOp::Neg => match v {
                        Value::Ig(n) => n.checked_neg().map(Value::Ig).ok_or_else(|| {
                            RuntimeError::new(
                                RuntimeErrorKind::OverflowError,
                                "integer overflow in negation",
                                Some(expr.span),
                            )
                        }),
                        Value::Big(b) => Ok(Value::Big(b.negate())),
                        Value::Cx(re, im) => Ok(Value::Cx(-re, -im)),
                        Value::F(x) => Ok(Value::F(-x)),
                        Value::Instance(ref inst) => {
                            let neg_m = inst.borrow().class_def.methods.get("neg").cloned();
                            let cname = inst.borrow().class_def.name.clone();
                            if let Some(nm) = neg_m {
                                self.call_user_fn_values(&nm, vec![v], expr.span)
                            } else {
                                Err(RuntimeError::new(
                                    RuntimeErrorKind::TypeError,
                                    format!("cannot negate '{}'", cname),
                                    Some(expr.span),
                                ))
                            }
                        }
                        other => Err(RuntimeError::new(
                            RuntimeErrorKind::TypeError,
                            format!("cannot negate '{}'", other.type_name()),
                            Some(expr.span),
                        )),
                    },
                    UnaryOp::Not => {
                        let bm = if let Value::Instance(ref inst) = v {
                            inst.borrow().class_def.methods.get("bool").cloned()
                        } else {
                            None
                        };
                        if let Some(m) = bm {
                            let bv = self.call_user_fn_values(&m, vec![v], expr.span)?;
                            return Ok(Value::B(!expect_bool(&bv, Some(inner.span))?));
                        }
                        Ok(Value::B(!expect_bool(&v, Some(inner.span))?))
                    }
                }
            }
            ExprKind::Binary { left, op, right } => {
                // Short-circuit logical operators
                if *op == BinaryOp::And {
                    let lv = self.eval_expr(left, env)?;
                    if !expect_bool(&lv, Some(left.span))? {
                        return Ok(Value::B(false));
                    }
                    let rv = self.eval_expr(right, env)?;
                    return Ok(Value::B(expect_bool(&rv, Some(right.span))?));
                }
                if *op == BinaryOp::Or {
                    let lv = self.eval_expr(left, env)?;
                    if expect_bool(&lv, Some(left.span))? {
                        return Ok(Value::B(true));
                    }
                    let rv = self.eval_expr(right, env)?;
                    return Ok(Value::B(expect_bool(&rv, Some(right.span))?));
                }

                let lv = self.eval_expr(left, env)?;
                let rv = self.eval_expr(right, env)?;
                match op {
                    BinaryOp::Add
                    | BinaryOp::Sub
                    | BinaryOp::Mul
                    | BinaryOp::Div
                    | BinaryOp::FloorDiv
                    | BinaryOp::Mod
                    | BinaryOp::Pow
                    | BinaryOp::BitOr
                    | BinaryOp::BitAnd
                    | BinaryOp::BitXor => self.eval_binary_op(*op, &lv, &rv, expr.span),
                    BinaryOp::Eq => Ok(Value::B(self.values_equal(&lv, &rv, Some(expr.span))?)),
                    BinaryOp::NotEq => {
                        if let Value::Instance(ref ia) = lv {
                            if let Some(nem) = ia.borrow().class_def.methods.get("ne").cloned() {
                                let res = self.call_user_fn_values(
                                    &nem,
                                    vec![lv.clone(), rv.clone()],
                                    expr.span,
                                )?;
                                return Ok(Value::B(expect_bool(&res, Some(expr.span))?));
                            }
                        }
                        Ok(Value::B(!self.values_equal(&lv, &rv, Some(expr.span))?))
                    }
                    BinaryOp::Lt => Ok(Value::B(
                        self.values_cmp(&lv, &rv, Some(expr.span))?.is_lt(),
                    )),
                    BinaryOp::LtEq => {
                        if let Value::Instance(ref ia) = lv {
                            if let Some(lem) = ia.borrow().class_def.methods.get("le").cloned() {
                                let res = self.call_user_fn_values(
                                    &lem,
                                    vec![lv.clone(), rv.clone()],
                                    expr.span,
                                )?;
                                return Ok(Value::B(expect_bool(&res, Some(expr.span))?));
                            }
                        }
                        Ok(Value::B(
                            self.values_cmp(&lv, &rv, Some(expr.span))?.is_le(),
                        ))
                    }
                    BinaryOp::Gt => Ok(Value::B(
                        self.values_cmp(&lv, &rv, Some(expr.span))?.is_gt(),
                    )),
                    BinaryOp::GtEq => {
                        if let Value::Instance(ref ia) = lv {
                            if let Some(gem) = ia.borrow().class_def.methods.get("ge").cloned() {
                                let res = self.call_user_fn_values(
                                    &gem,
                                    vec![lv.clone(), rv.clone()],
                                    expr.span,
                                )?;
                                return Ok(Value::B(expect_bool(&res, Some(expr.span))?));
                            }
                        }
                        Ok(Value::B(
                            self.values_cmp(&lv, &rv, Some(expr.span))?.is_ge(),
                        ))
                    }
                    BinaryOp::In => match rv {
                        Value::List(items) => {
                            let mut found = false;
                            for x in items.borrow().iter() {
                                if self.values_equal(x, &lv, Some(expr.span))? {
                                    found = true;
                                    break;
                                }
                            }
                            Ok(Value::B(found))
                        }
                        Value::Tuple(items) => {
                            let mut found = false;
                            for x in &items {
                                if self.values_equal(x, &lv, Some(expr.span))? {
                                    found = true;
                                    break;
                                }
                            }
                            Ok(Value::B(found))
                        }
                        Value::Set(items) => {
                            let mut found = false;
                            for x in items.borrow().iter() {
                                if self.values_equal(x, &lv, Some(expr.span))? {
                                    found = true;
                                    break;
                                }
                            }
                            Ok(Value::B(found))
                        }
                        Value::Map(pairs) => {
                            let mut found = false;
                            for (k, _) in pairs.borrow().iter() {
                                if self.values_equal(k, &lv, Some(expr.span))? {
                                    found = true;
                                    break;
                                }
                            }
                            Ok(Value::B(found))
                        }
                        Value::S(hay) => match lv {
                            Value::S(needle) => Ok(Value::B(hay.contains(&needle))),
                            _ => Err(RuntimeError::new(
                                RuntimeErrorKind::TypeError,
                                "'in' string search requires a string left operand",
                                Some(expr.span),
                            )),
                        },
                        Value::Instance(inst) => {
                            let contains_fn =
                                inst.borrow().class_def.methods.get("contains").cloned();
                            if let Some(cf) = contains_fn {
                                let res = self.call_user_fn_values(
                                    &cf,
                                    vec![Value::Instance(Rc::clone(&inst)), lv],
                                    expr.span,
                                )?;
                                Ok(Value::B(expect_bool(&res, Some(expr.span))?))
                            } else {
                                Err(RuntimeError::new(
                                    RuntimeErrorKind::TypeError,
                                    format!(
                                        "'in' is not supported for '{}'",
                                        inst.borrow().class_def.name
                                    ),
                                    Some(expr.span),
                                ))
                            }
                        }
                        other => Err(RuntimeError::new(
                            RuntimeErrorKind::TypeError,
                            format!("'in' is not supported for '{}'", other.type_name()),
                            Some(expr.span),
                        )),
                    },
                    BinaryOp::Is => Ok(Value::B(lv.strict_eq(&rv))),
                    BinaryOp::And | BinaryOp::Or => unreachable!(),
                }
            }
            ExprKind::Index { target, index } => {
                let tv = self.eval_expr(target, env)?;
                let iv_raw = self.eval_expr(index, env)?;
                match tv {
                    Value::List(items) => {
                        let iv = expect_ig(&iv_raw, Some(index.span))?;
                        let borrowed = items.borrow();
                        let len = borrowed.len() as i64;
                        let actual = if iv < 0 { len + iv } else { iv };
                        if actual < 0 || actual >= len {
                            return Err(RuntimeError::new(
                                RuntimeErrorKind::IndexError,
                                format!("list index {} out of range (len {})", iv, len),
                                Some(expr.span),
                            ));
                        }
                        Ok(borrowed[actual as usize].clone())
                    }
                    Value::Tuple(items) => {
                        let iv = expect_ig(&iv_raw, Some(index.span))?;
                        let len = items.len() as i64;
                        let actual = if iv < 0 { len + iv } else { iv };
                        if actual < 0 || actual >= len {
                            return Err(RuntimeError::new(
                                RuntimeErrorKind::IndexError,
                                format!("tuple index {} out of range (len {})", iv, len),
                                Some(expr.span),
                            ));
                        }
                        Ok(items[actual as usize].clone())
                    }
                    Value::Map(pairs) => {
                        iv_raw.ensure_hashable(Some(index.span))?;
                        pairs
                            .borrow()
                            .iter()
                            .find(|(k, _)| k.strict_eq(&iv_raw))
                            .map(|(_, v)| v.clone())
                            .ok_or_else(|| {
                                RuntimeError::new(
                                    RuntimeErrorKind::KeyError,
                                    format!("key {} not found in map", iv_raw.format_repr()),
                                    Some(expr.span),
                                )
                            })
                    }
                    Value::S(s) => {
                        let iv = expect_ig(&iv_raw, Some(index.span))?;
                        let chars: Vec<char> = s.chars().collect();
                        let len = chars.len() as i64;
                        let actual = if iv < 0 { len + iv } else { iv };
                        if actual < 0 || actual >= len {
                            return Err(RuntimeError::new(
                                RuntimeErrorKind::IndexError,
                                format!("string index {} out of range (len {})", iv, len),
                                Some(expr.span),
                            ));
                        }
                        Ok(Value::S(chars[actual as usize].to_string()))
                    }
                    Value::Instance(inst) => {
                        let get_m = inst.borrow().class_def.methods.get("getitem").cloned();
                        if let Some(m) = get_m {
                            self.call_user_fn_values(
                                &m,
                                vec![Value::Instance(Rc::clone(&inst)), iv_raw],
                                expr.span,
                            )
                        } else {
                            Err(RuntimeError::new(
                                RuntimeErrorKind::TypeError,
                                format!("type '{}' is not subscriptable", inst.borrow().class_def.name),
                                Some(expr.span),
                            ))
                        }
                    }
                    other => Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!("cannot index into '{}'", other.type_name()),
                        Some(expr.span),
                    )),
                }
            }
            ExprKind::Slice {
                target,
                start,
                stop,
                step,
            } => {
                let tv = self.eval_expr(target, env)?;
                let start_v = match start {
                    Some(s) => Some(expect_ig(&self.eval_expr(s, env)?, Some(s.span))?),
                    None => None,
                };
                let stop_v = match stop {
                    Some(s) => Some(expect_ig(&self.eval_expr(s, env)?, Some(s.span))?),
                    None => None,
                };
                let step_v = match step {
                    Some(s) => Some(expect_ig(&self.eval_expr(s, env)?, Some(s.span))?),
                    None => None,
                };
                match tv {
                    Value::List(items) => {
                        let borrowed = items.borrow();
                        let idxs = compute_slice_indices(
                            borrowed.len(),
                            start_v,
                            stop_v,
                            step_v,
                            Some(expr.span),
                        )?;
                        let sliced: Vec<Value> =
                            idxs.into_iter().map(|i| borrowed[i].clone()).collect();
                        Ok(Value::List(Rc::new(RefCell::new(sliced))))
                    }
                    Value::Tuple(items) => {
                        let idxs = compute_slice_indices(
                            items.len(),
                            start_v,
                            stop_v,
                            step_v,
                            Some(expr.span),
                        )?;
                        let sliced: Vec<Value> =
                            idxs.into_iter().map(|i| items[i].clone()).collect();
                        Ok(Value::Tuple(sliced))
                    }
                    Value::S(s) => {
                        let chars: Vec<char> = s.chars().collect();
                        let idxs = compute_slice_indices(
                            chars.len(),
                            start_v,
                            stop_v,
                            step_v,
                            Some(expr.span),
                        )?;
                        let sliced: String = idxs.into_iter().map(|i| chars[i]).collect();
                        Ok(Value::S(sliced))
                    }
                    other => Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!("cannot slice '{}'", other.type_name()),
                        Some(expr.span),
                    )),
                }
            }
            ExprKind::MethodCall {
                target,
                method,
                args,
            } => self.eval_method_call_expr(target, method, args, env, expr.span),
            ExprKind::Super => Err(RuntimeError::new(
                RuntimeErrorKind::RuntimeError,
                "'super' must be qualified with a method or constructor name (e.g. 'super.init(...)')",
                Some(expr.span),
            )),
            ExprKind::FieldAccess { target, field } => {
                let tv = self.eval_expr(target, env)?;
                self.get_object_attr(tv, field, expr.span)
            }
            ExprKind::Lambda { params, body } => Ok(Value::Function(Rc::new(FunctionDef {
                name: "<lambda>".to_string(),
                type_params: Vec::new(),
                params: params.clone(),
                return_type: None,
                body: FnBody::Expr(body.clone()),
                closure_env: Rc::clone(env),
                is_async: false,
                owner_class: self.owner_class_stack.last().cloned(),
            }))),
            ExprKind::Take {
                expr: body_expr,
                var,
                iter,
                extra_clauses,
                filter,
            } => {
                let mut clauses: Vec<(String, Expr)> = Vec::with_capacity(1 + extra_clauses.len());
                clauses.push((var.clone(), (**iter).clone()));
                clauses.extend(extra_clauses.iter().cloned());
                let mut result = Vec::new();
                self.eval_take_clauses(body_expr, &clauses, filter.as_deref(), env, &mut result)?;
                Ok(Value::List(Rc::new(RefCell::new(result))))
            }
            ExprKind::GenericInst { target, .. } => self.eval_expr(target, env),
            ExprKind::Call { callee, args } => {
                if let ExprKind::GenericInst { target, type_args } = &callee.kind {
                    let target_val = self.eval_expr(target, env)?;
                    let resolved_targs: Vec<TypeExpr> = type_args
                        .iter()
                        .map(|t| self.resolve_active_type(t))
                        .collect();
                    match target_val {
                        Value::Class(class_def) => {
                            if !class_def.type_params.is_empty()
                                && resolved_targs.len() != class_def.type_params.len()
                            {
                                return Err(RuntimeError::new(
                                    RuntimeErrorKind::TypeError,
                                    format!(
                                        "class '{}' expects {} type argument(s), got {}",
                                        class_def.name,
                                        class_def.type_params.len(),
                                        resolved_targs.len()
                                    ),
                                    Some(expr.span),
                                ));
                            }
                            let mut arg_vals = Vec::with_capacity(args.len());
                            for a in args {
                                arg_vals.push((
                                    a.name.clone(),
                                    self.eval_expr(&a.value, env)?,
                                    a.value.span,
                                ));
                            }
                            return self.instantiate_class_named(
                                &class_def,
                                resolved_targs,
                                arg_vals,
                                expr.span,
                            );
                        }
                        Value::Function(fn_def) => {
                            if !fn_def.type_params.is_empty()
                                && resolved_targs.len() != fn_def.type_params.len()
                            {
                                return Err(RuntimeError::new(
                                    RuntimeErrorKind::TypeError,
                                    format!(
                                        "function '{}' expects {} type argument(s), got {}",
                                        fn_def.name,
                                        fn_def.type_params.len(),
                                        resolved_targs.len()
                                    ),
                                    Some(expr.span),
                                ));
                            }
                            let mut map = HashMap::new();
                            for (tp, targ) in fn_def.type_params.iter().zip(resolved_targs.iter()) {
                                map.insert(tp.clone(), targ.clone());
                            }
                            self.type_subst_stack.push(map);
                            let res = self.call_user_fn(&fn_def, args, env, expr.span);
                            self.type_subst_stack.pop();
                            return res;
                        }
                        other => {
                            return self.invoke_call_with_ast_args(&other, args, env, expr.span);
                        }
                    }
                }
                if let ExprKind::Ident(name) = &callee.kind {
                    if let Some(val) = env.borrow().get_var(name) {
                        return self.invoke_call_with_ast_args(&val, args, env, expr.span);
                    }
                    return self.call_builtin(name, args, env, expr.span);
                }
                let callee_val = self.eval_expr(callee, env)?;
                self.invoke_call_with_ast_args(&callee_val, args, env, expr.span)
            }
            ExprKind::Range { .. } => Err(RuntimeError::new(
                RuntimeErrorKind::RuntimeError,
                "range() can only be iterated in a 'for' loop in this version",
                Some(expr.span),
            )),
        }
    }

    fn load_module(
        &mut self,
        path: &[String],
        span: Span,
    ) -> Result<Rc<ModuleInstance>, RuntimeError> {
        let resolved_file = ModuleRegistry::resolve_file(&self.base_dir, path);
        let cache_key = match &resolved_file {
            Some(p) => p.to_string_lossy().into_owned(),
            None => format!("builtin:{}", path.join(".")),
        };

        if let Some(cached) = self.modules.borrow().cache.get(&cache_key).cloned() {
            return Ok(cached);
        }

        if resolved_file.is_none() {
            if let Some(builtin) = ModuleRegistry::builtin_module(path) {
                self.modules
                    .borrow_mut()
                    .cache
                    .insert(cache_key, Rc::clone(&builtin));
                return Ok(builtin);
            }
            return Err(RuntimeError::new(
                RuntimeErrorKind::ImportError,
                format!("module '{}' not found", path.join(".")),
                Some(span),
            ));
        }

        let file_path = resolved_file.unwrap();
        self.modules
            .borrow_mut()
            .begin_load(&cache_key, Some(span))?;

        let source = match fs::read_to_string(&file_path) {
            Ok(s) => s,
            Err(e) => {
                self.modules.borrow_mut().abort_load(&cache_key);
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ImportError,
                    format!("cannot read module '{}': {}", file_path.display(), e),
                    Some(span),
                ));
            }
        };

        let file_display = file_path.display().to_string();
        let tokens = match Lexer::new(&source).tokenize() {
            Ok(t) => t,
            Err(d) => {
                self.modules.borrow_mut().abort_load(&cache_key);
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ImportError,
                    d.with_file(&file_display).format(Some(&source)),
                    Some(span),
                ));
            }
        };
        let program = match Parser::new(tokens).parse_program() {
            Ok(p) => p,
            Err(d) => {
                self.modules.borrow_mut().abort_load(&cache_key);
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ImportError,
                    d.with_file(&file_display).format(Some(&source)),
                    Some(span),
                ));
            }
        };
        if let Err(diags) = SemanticAnalyzer::new().check(&program) {
            self.modules.borrow_mut().abort_load(&cache_key);
            let msg = diags
                .into_iter()
                .map(|d| d.with_file(&file_display).format(Some(&source)))
                .collect::<Vec<_>>()
                .join("\n");
            return Err(RuntimeError::new(
                RuntimeErrorKind::ImportError,
                msg,
                Some(span),
            ));
        }

        let mod_dir = file_path
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| self.base_dir.clone());
        let mut sub_interp = Interpreter {
            stdout: self.stdout,
            call_depth: self.call_depth,
            par_depth: self.par_depth,
            try_depth: 0,
            in_async_depth: 0,
            call_stack: Vec::new(),
            owner_class_stack: Vec::new(),
            type_subst_stack: Vec::new(),
            known_classes: self.known_classes.clone(),
            active_errors: Vec::new(),
            root_env: Env::new(None),
            base_dir: mod_dir,
            modules: Rc::clone(&self.modules),
            exports: HashMap::new(),
            shared_decls: Vec::new(),
            current_file: file_display.clone(),
            call_lines: Vec::new(),
            profiler: None,
            debugger: self.debugger.clone(),
        };

        if let Err(e) = sub_interp.execute_incremental(&program) {
            self.modules.borrow_mut().abort_load(&cache_key);
            return Err(e);
        }
        self.known_classes.extend(sub_interp.known_classes);

        let instance = Rc::new(ModuleInstance {
            name: path.join("."),
            exports: sub_interp.exports,
        });
        self.modules
            .borrow_mut()
            .finish_load(&cache_key, Rc::clone(&instance));
        Ok(instance)
    }

    fn invoke_call_with_ast_args(
        &mut self,
        callee: &Value,
        args: &[CallArg],
        caller_env: &Rc<RefCell<Env>>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        match callee {
            Value::Function(fn_def) => self.call_user_fn(fn_def, args, caller_env, span),
            Value::BoundMethod(bm) => {
                let mut bound: Vec<Option<Value>> = vec![None; bm.func.params.len()];
                let mut pos_idx = if let Some(ref recv) = bm.receiver {
                    if !bound.is_empty() {
                        bound[0] = Some((**recv).clone());
                        1
                    } else {
                        0
                    }
                } else {
                    0
                };
                for arg in args {
                    let val = self.eval_expr(&arg.value, caller_env)?;
                    if let Some(ref arg_name) = arg.name {
                        let idx = bm
                            .func
                            .params
                            .iter()
                            .position(|p| p.name == *arg_name)
                            .ok_or_else(|| {
                                RuntimeError::new(
                                    RuntimeErrorKind::ValueError,
                                    format!("unknown named argument '{}'", arg_name),
                                    Some(arg.value.span),
                                )
                            })?;
                        bound[idx] = Some(val);
                    } else {
                        if pos_idx >= bm.func.params.len() {
                            return Err(RuntimeError::new(
                                RuntimeErrorKind::ValueError,
                                format!("too many arguments for '{}'", bm.func.name),
                                Some(span),
                            ));
                        }
                        bound[pos_idx] = Some(val);
                        pos_idx += 1;
                    }
                }
                self.exec_user_fn_bound(&bm.func, bound, span)
            }
            Value::Overloaded(list) => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push((
                        a.name.clone(),
                        self.eval_expr(&a.value, caller_env)?,
                        a.value.span,
                    ));
                }
                let chosen = select_overload_ast(list, &vals, Some(span))?;
                let bound = bind_evaluated_args(&chosen, &vals, span)?;
                self.exec_user_fn_bound(&chosen, bound, span)
            }
            Value::Interface(iface) => Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("cannot instantiate interface '{}'", iface.name),
                Some(span),
            )),
            Value::Class(class_def) => self.instantiate_class(class_def, args, caller_env, span),
            Value::EnumCtor(ec) => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval_expr(&a.value, caller_env)?);
                }
                construct_enum_variant(&ec.enum_def, &ec.variant, ec.tag_index, vals, span)
            }
            Value::Instance(inst) => {
                let call_m = inst.borrow().class_def.methods.get("call").cloned();
                if let Some(m) = call_m {
                    let mut full = Vec::with_capacity(args.len() + 1);
                    full.push(Value::Instance(Rc::clone(inst)));
                    for a in args {
                        full.push(self.eval_expr(&a.value, caller_env)?);
                    }
                    self.call_user_fn_values(&m, full, span)
                } else {
                    Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!("type '{}' is not callable", inst.borrow().class_def.name),
                        Some(span),
                    ))
                }
            }
            Value::NativeFn(name) => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    if a.name.is_some() {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::ValueError,
                            format!("built-in '{}' does not accept named arguments", name),
                            Some(a.value.span),
                        ));
                    }
                    vals.push(self.eval_expr(&a.value, caller_env)?);
                }
                self.invoke_native_fn(name, vals, span)
            }
            other => Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("type '{}' is not callable", other.type_name()),
                Some(span),
            )),
        }
    }

    fn invoke_callable_values(
        &mut self,
        callee: &Value,
        arg_vals: Vec<Value>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        match callee {
            Value::Function(fn_def) => self.call_user_fn_values(fn_def, arg_vals, span),
            Value::BoundMethod(bm) => {
                let mut full = Vec::with_capacity(arg_vals.len() + 1);
                if let Some(ref recv) = bm.receiver {
                    full.push((**recv).clone());
                }
                full.extend(arg_vals);
                self.call_user_fn_values(&bm.func, full, span)
            }
            Value::Overloaded(list) => {
                let chosen = select_overload_values(list, &arg_vals, Some(span))?;
                self.call_user_fn_values(&chosen, arg_vals, span)
            }
            Value::Interface(iface) => Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("cannot instantiate interface '{}'", iface.name),
                Some(span),
            )),
            Value::Class(class_def) => self.instantiate_class_values(class_def, arg_vals, span),
            Value::EnumCtor(ec) => {
                construct_enum_variant(&ec.enum_def, &ec.variant, ec.tag_index, arg_vals, span)
            }
            Value::Instance(inst) => {
                let call_m = inst.borrow().class_def.methods.get("call").cloned();
                if let Some(m) = call_m {
                    let mut full = Vec::with_capacity(arg_vals.len() + 1);
                    full.push(Value::Instance(Rc::clone(inst)));
                    full.extend(arg_vals);
                    self.call_user_fn_values(&m, full, span)
                } else {
                    Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!("type '{}' is not callable", inst.borrow().class_def.name),
                        Some(span),
                    ))
                }
            }
            Value::NativeFn(name) => self.invoke_native_fn(name, arg_vals, span),
            other => Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("type '{}' is not callable", other.type_name()),
                Some(span),
            )),
        }
    }

    fn resolve_fs_path(&self, raw: &str) -> PathBuf {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            p
        } else {
            self.base_dir.join(p)
        }
    }

    fn invoke_native_fn(
        &mut self,
        name: &str,
        vals: Vec<Value>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        match name {
            "math.sqrt" => {
                expect_arity(name, &vals, 1, Some(span))?;
                let x = to_f64_val(&vals[0], Some(span))?;
                if x < 0.0 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "sqrt() domain error for negative number",
                        Some(span),
                    ));
                }
                Ok(Value::F(x.sqrt()))
            }
            "math.power" => {
                expect_arity(name, &vals, 2, Some(span))?;
                pow_values(&vals[0], &vals[1], Some(span))
            }
            "math.floor" => {
                expect_arity(name, &vals, 1, Some(span))?;
                Ok(Value::Ig(to_f64_val(&vals[0], Some(span))?.floor() as i64))
            }
            "math.ceil" => {
                expect_arity(name, &vals, 1, Some(span))?;
                Ok(Value::Ig(to_f64_val(&vals[0], Some(span))?.ceil() as i64))
            }
            "math.round" => {
                expect_arity(name, &vals, 1, Some(span))?;
                Ok(Value::Ig(to_f64_val(&vals[0], Some(span))?.round() as i64))
            }
            "math.abs" => {
                expect_arity(name, &vals, 1, Some(span))?;
                Ok(Value::F(to_f64_val(&vals[0], Some(span))?.abs()))
            }
            "math.sin" => {
                expect_arity(name, &vals, 1, Some(span))?;
                Ok(Value::F(to_f64_val(&vals[0], Some(span))?.sin()))
            }
            "math.cos" => {
                expect_arity(name, &vals, 1, Some(span))?;
                Ok(Value::F(to_f64_val(&vals[0], Some(span))?.cos()))
            }
            "math.tan" => {
                expect_arity(name, &vals, 1, Some(span))?;
                Ok(Value::F(to_f64_val(&vals[0], Some(span))?.tan()))
            }
            "math.asin" => {
                expect_arity(name, &vals, 1, Some(span))?;
                let x = to_f64_val(&vals[0], Some(span))?;
                if !(-1.0..=1.0).contains(&x) {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "asin() domain error: expected value in [-1, 1]",
                        Some(span),
                    ));
                }
                Ok(Value::F(x.asin()))
            }
            "math.acos" => {
                expect_arity(name, &vals, 1, Some(span))?;
                let x = to_f64_val(&vals[0], Some(span))?;
                if !(-1.0..=1.0).contains(&x) {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "acos() domain error: expected value in [-1, 1]",
                        Some(span),
                    ));
                }
                Ok(Value::F(x.acos()))
            }
            "math.atan" => {
                expect_arity(name, &vals, 1, Some(span))?;
                Ok(Value::F(to_f64_val(&vals[0], Some(span))?.atan()))
            }
            "math.atan2" => {
                expect_arity(name, &vals, 2, Some(span))?;
                let y = to_f64_val(&vals[0], Some(span))?;
                let x = to_f64_val(&vals[1], Some(span))?;
                Ok(Value::F(y.atan2(x)))
            }
            "math.log" => {
                expect_arity(name, &vals, 1, Some(span))?;
                let x = to_f64_val(&vals[0], Some(span))?;
                if x <= 0.0 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "log() domain error: expected positive number",
                        Some(span),
                    ));
                }
                Ok(Value::F(x.ln()))
            }
            "math.log10" => {
                expect_arity(name, &vals, 1, Some(span))?;
                let x = to_f64_val(&vals[0], Some(span))?;
                if x <= 0.0 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "log10() domain error: expected positive number",
                        Some(span),
                    ));
                }
                Ok(Value::F(x.log10()))
            }
            "math.exp" => {
                expect_arity(name, &vals, 1, Some(span))?;
                Ok(Value::F(to_f64_val(&vals[0], Some(span))?.exp()))
            }
            "math.radians" => {
                expect_arity(name, &vals, 1, Some(span))?;
                Ok(Value::F(to_f64_val(&vals[0], Some(span))?.to_radians()))
            }
            "math.degrees" => {
                expect_arity(name, &vals, 1, Some(span))?;
                Ok(Value::F(to_f64_val(&vals[0], Some(span))?.to_degrees()))
            }
            "math.gcd" => {
                expect_arity(name, &vals, 2, Some(span))?;
                let a = expect_ig(&vals[0], Some(span))?.unsigned_abs();
                let b = expect_ig(&vals[1], Some(span))?.unsigned_abs();
                Ok(Value::Ig(gcd_u64(a, b) as i64))
            }
            "math.lcm" => {
                expect_arity(name, &vals, 2, Some(span))?;
                let a = expect_ig(&vals[0], Some(span))?.unsigned_abs();
                let b = expect_ig(&vals[1], Some(span))?.unsigned_abs();
                if a == 0 || b == 0 {
                    Ok(Value::Ig(0))
                } else {
                    let g = gcd_u64(a, b);
                    Ok(Value::Ig(((a / g) * b) as i64))
                }
            }
            "fs.read_file" | "fs.read_text" => {
                expect_arity(name, &vals, 1, Some(span))?;
                let raw = expect_str(&vals[0], Some(span))?;
                let path = self.resolve_fs_path(&raw);
                fs::read_to_string(&path).map(Value::S).map_err(|e| {
                    RuntimeError::new(
                        RuntimeErrorKind::FileError,
                        format!("failed to read '{}': {}", path.display(), e),
                        Some(span),
                    )
                })
            }
            "fs.write_file" | "fs.write_text" => {
                expect_arity(name, &vals, 2, Some(span))?;
                let raw = expect_str(&vals[0], Some(span))?;
                let content = expect_str(&vals[1], Some(span))?;
                let path = self.resolve_fs_path(&raw);
                fs::write(&path, content).map_err(|e| {
                    RuntimeError::new(
                        RuntimeErrorKind::FileError,
                        format!("failed to write '{}': {}", path.display(), e),
                        Some(span),
                    )
                })?;
                Ok(Value::Void)
            }
            "fs.append_file" | "fs.append_text" => {
                expect_arity(name, &vals, 2, Some(span))?;
                let raw = expect_str(&vals[0], Some(span))?;
                let content = expect_str(&vals[1], Some(span))?;
                let path = self.resolve_fs_path(&raw);
                let mut file = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .map_err(|e| {
                        RuntimeError::new(
                            RuntimeErrorKind::FileError,
                            format!("failed to open '{}' for append: {}", path.display(), e),
                            Some(span),
                        )
                    })?;
                file.write_all(content.as_bytes()).map_err(|e| {
                    RuntimeError::new(
                        RuntimeErrorKind::FileError,
                        format!("failed to append '{}': {}", path.display(), e),
                        Some(span),
                    )
                })?;
                Ok(Value::Void)
            }
            "fs.exists" => {
                expect_arity(name, &vals, 1, Some(span))?;
                let raw = expect_str(&vals[0], Some(span))?;
                Ok(Value::B(self.resolve_fs_path(&raw).exists()))
            }
            "fs.is_file" => {
                expect_arity(name, &vals, 1, Some(span))?;
                let raw = expect_str(&vals[0], Some(span))?;
                Ok(Value::B(self.resolve_fs_path(&raw).is_file()))
            }
            "fs.is_dir" => {
                expect_arity(name, &vals, 1, Some(span))?;
                let raw = expect_str(&vals[0], Some(span))?;
                Ok(Value::B(self.resolve_fs_path(&raw).is_dir()))
            }
            "fs.list_dir" => {
                expect_arity(name, &vals, 1, Some(span))?;
                let raw = expect_str(&vals[0], Some(span))?;
                let path = self.resolve_fs_path(&raw);
                let entries = fs::read_dir(&path).map_err(|e| {
                    RuntimeError::new(
                        RuntimeErrorKind::FileError,
                        format!("failed to list directory '{}': {}", path.display(), e),
                        Some(span),
                    )
                })?;
                let mut names = Vec::new();
                for entry in entries {
                    let entry = entry.map_err(|e| {
                        RuntimeError::new(
                            RuntimeErrorKind::FileError,
                            format!("directory entry error: {}", e),
                            Some(span),
                        )
                    })?;
                    names.push(entry.file_name().to_string_lossy().into_owned());
                }
                names.sort();
                Ok(Value::List(Rc::new(RefCell::new(
                    names.into_iter().map(Value::S).collect(),
                ))))
            }
            "fs.mkdir" => {
                expect_arity(name, &vals, 1, Some(span))?;
                let raw = expect_str(&vals[0], Some(span))?;
                let path = self.resolve_fs_path(&raw);
                fs::create_dir_all(&path).map_err(|e| {
                    RuntimeError::new(
                        RuntimeErrorKind::FileError,
                        format!("failed to create directory '{}': {}", path.display(), e),
                        Some(span),
                    )
                })?;
                Ok(Value::Void)
            }
            "fs.remove_file" => {
                expect_arity(name, &vals, 1, Some(span))?;
                let raw = expect_str(&vals[0], Some(span))?;
                let path = self.resolve_fs_path(&raw);
                fs::remove_file(&path).map_err(|e| {
                    RuntimeError::new(
                        RuntimeErrorKind::FileError,
                        format!("failed to remove '{}': {}", path.display(), e),
                        Some(span),
                    )
                })?;
                Ok(Value::Void)
            }
            "json.parse" | "json.loads" => {
                expect_arity(name, &vals, 1, Some(span))?;
                let raw = expect_str(&vals[0], Some(span))?;
                crate::modules::json::parse_json(&raw, Some(span))
            }
            "json.stringify" | "json.dumps" => {
                expect_arity(name, &vals, 1, Some(span))?;
                crate::modules::json::stringify_json(&vals[0], Some(span)).map(Value::S)
            }
            _ if name.starts_with("random.") => {
                crate::modules::random::call_random(&name["random.".len()..], &vals, Some(span))
            }
            _ if name.starts_with("time.") => {
                crate::modules::time::call_time(&name["time.".len()..], &vals, Some(span))
            }
            _ if name.starts_with("path.") => crate::modules::path::call_path(
                &name["path.".len()..],
                &vals,
                &self.base_dir,
                Some(span),
            ),
            _ if name.starts_with("regex.") => {
                crate::modules::regex::call_regex(&name["regex.".len()..], &vals, Some(span))
            }
            _ if name.starts_with("sys.") => {
                crate::modules::sys::call_sys(&name["sys.".len()..], &vals, Some(span))
            }
            _ if name.starts_with("net.") => {
                crate::modules::net::call_net(&name["net.".len()..], &vals, Some(span))
            }
            _ if name.starts_with("mem.") => {
                crate::modules::mem::call_mem(&name["mem.".len()..], &vals, Some(span))
            }
            _ if name.starts_with("hash.") => {
                crate::modules::hash::call_hash(&name["hash.".len()..], &vals, Some(span))
            }
            _ if name.starts_with("encoding.") => crate::modules::encoding::call_encoding(
                &name["encoding.".len()..],
                &vals,
                Some(span),
            ),
            _ if name.starts_with("datetime.") => crate::modules::datetime::call_datetime(
                &name["datetime.".len()..],
                &vals,
                Some(span),
            ),
            _ if name.starts_with("csv.") => {
                crate::modules::csv::call_csv(&name["csv.".len()..], &vals, Some(span))
            }
            _ if name.starts_with("xml.") => {
                crate::modules::xml::call_xml(&name["xml.".len()..], &vals, Some(span))
            }
            _ if name.starts_with("compression.") => crate::modules::compression::call_compression(
                &name["compression.".len()..],
                &vals,
                &self.base_dir,
                Some(span),
            ),
            _ if name.starts_with("process.") => {
                crate::modules::process::call_process(&name["process.".len()..], &vals, Some(span))
            }
            _ if name.starts_with("env.") => crate::modules::env::call_env(
                &name["env.".len()..],
                &vals,
                &self.base_dir,
                Some(span),
            ),
            "testing.assert_throws" => {
                if vals.is_empty() || vals.len() > 2 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "testing.assert_throws(fn_val, [expected_msg]) expects 1 or 2 arguments",
                        Some(span),
                    ));
                }
                match self.invoke_callable_values(&vals[0], Vec::new(), span) {
                    Ok(_) => Err(RuntimeError::new(
                        RuntimeErrorKind::AssertionError,
                        "testing.assert_throws expected callable to throw an error, but it succeeded",
                        Some(span),
                    )),
                    Err(e) => {
                        if let Some(expected) = vals.get(1) {
                            let pat = expected.format_display();
                            if !e.message.contains(&pat) {
                                return Err(RuntimeError::new(
                                    RuntimeErrorKind::AssertionError,
                                    format!(
                                        "testing.assert_throws expected error containing '{}', got '{}'",
                                        pat, e.message
                                    ),
                                    Some(span),
                                ));
                            }
                        }
                        Ok(Value::S(e.message))
                    }
                }
            }
            _ if name.starts_with("testing.") => {
                crate::modules::testing::call_testing(&name["testing.".len()..], &vals, Some(span))
            }
            _ => Err(RuntimeError::new(
                RuntimeErrorKind::NameError,
                format!("unknown native function '{}'", name),
                Some(span),
            )),
        }
    }

    fn call_user_fn_values(
        &mut self,
        fn_def: &FunctionDef,
        arg_vals: Vec<Value>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let bound: Vec<Option<Value>> = arg_vals.into_iter().map(Some).collect();
        self.exec_user_fn_bound(fn_def, bound, span)
    }

    fn call_user_fn(
        &mut self,
        fn_def: &FunctionDef,
        args: &[CallArg],
        caller_env: &Rc<RefCell<Env>>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let mut bound: Vec<Option<Value>> = vec![None; fn_def.params.len()];
        let mut pos_idx = 0usize;

        for arg in args {
            let val = self.eval_expr(&arg.value, caller_env)?;
            if let Some(arg_name) = &arg.name {
                let idx = fn_def
                    .params
                    .iter()
                    .position(|p| p.name == *arg_name)
                    .ok_or_else(|| {
                        RuntimeError::new(
                            RuntimeErrorKind::ValueError,
                            format!("unknown named argument '{}'", arg_name),
                            Some(arg.value.span),
                        )
                    })?;
                if bound[idx].is_some() {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!("duplicate value for parameter '{}'", arg_name),
                        Some(arg.value.span),
                    ));
                }
                bound[idx] = Some(val);
            } else {
                if pos_idx >= fn_def.params.len() {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!("too many arguments for '{}'", fn_def.name),
                        Some(span),
                    ));
                }
                bound[pos_idx] = Some(val);
                pos_idx += 1;
            }
        }

        self.exec_user_fn_bound(fn_def, bound, span)
    }

    fn exec_user_fn_bound(
        &mut self,
        fn_def: &FunctionDef,
        bound: Vec<Option<Value>>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        if self.call_depth >= MAX_CALL_DEPTH {
            let mut err = RuntimeError::new(
                RuntimeErrorKind::RuntimeError,
                format!("maximum recursion depth ({}) exceeded", MAX_CALL_DEPTH),
                Some(span),
            );
            err.stack = self.call_stack.clone();
            return Err(err);
        }

        if fn_def.is_async {
            if let Some(res) = self.try_spawn_pooled_async_fn(fn_def, &bound, span) {
                return res;
            }
            let mut sync_def = fn_def.clone();
            sync_def.is_async = false;
            self.in_async_depth += 1;
            let res = self.exec_user_fn_bound_sync(&sync_def, bound, span);
            self.in_async_depth -= 1;
            return Ok(Value::Task(TaskHandle::Local(Rc::new(res))));
        }

        self.exec_user_fn_bound_sync(fn_def, bound, span)
    }

    #[inline(never)]
    fn hydrate_worker_env(
        &mut self,
        shared_decls: Vec<Stmt>,
        env_snap: HashMap<String, SyncValue>,
    ) -> Result<(), RuntimeError> {
        if !shared_decls.is_empty() {
            let decl_prog = Program {
                statements: shared_decls,
            };
            self.execute_incremental(&decl_prog)?;
        }
        let root_env = Rc::clone(&self.root_env);
        for (k, sv) in env_snap {
            let skip_fn_overwrite = {
                let e = root_env.borrow();
                matches!(
                    (e.vars.get(&k).map(|b| &b.value), &sv),
                    (
                        Some(
                            Value::Function(_)
                                | Value::Overloaded(_)
                                | Value::Class(_)
                                | Value::EnumDef(_)
                                | Value::Interface(_)
                        ),
                        SyncValue::Function(_)
                    )
                )
            };
            if skip_fn_overwrite {
                continue;
            }
            let val = sv.to_value_with_parent(Some(&root_env));
            root_env.borrow_mut().vars.insert(
                k,
                Binding {
                    value: val,
                    static_type: None,
                },
            );
        }
        Ok(())
    }

    #[inline(never)]
    fn spawn_pooled_expr(
        &self,
        inner: &Expr,
        env: &Rc<RefCell<Env>>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let snap = snapshot_env(&env.borrow(), Some(span))?;
        let expr_clone = inner.clone();
        let shared_decls = self.shared_decls.clone();
        let base_dir = self.base_dir.clone();
        let type_subst_stack = self.type_subst_stack.clone();
        let task = TaskInner::new_pending();
        let task_bg = Arc::clone(&task);
        WorkerPool::global().submit(move || {
            if task_bg.is_cancelled() {
                task_bg.cancel(None);
                return;
            }
            let mut out = io::stdout();
            let mut worker = Interpreter::with_base_dir(&mut out, base_dir);
            worker.type_subst_stack = type_subst_stack;
            let res = (|| {
                worker.hydrate_worker_env(shared_decls, snap)?;
                let w_env = Rc::clone(&worker.root_env);
                let v = worker.eval_expr(&expr_clone, &w_env)?;
                SyncValue::from_value(&v, Some(span))
            })();
            task_bg.resolve(res);
        });
        Ok(Value::Task(TaskHandle::Sync(task)))
    }

    #[inline(never)]
    fn try_spawn_pooled_async_fn(
        &self,
        fn_def: &FunctionDef,
        bound: &[Option<Value>],
        span: Span,
    ) -> Option<Result<Value, RuntimeError>> {
        let mut sync_bound: Vec<Option<SyncValue>> = Vec::with_capacity(bound.len());
        for opt_v in bound {
            match opt_v {
                Some(v) => match SyncValue::from_value(v, Some(span)) {
                    Ok(sv) => sync_bound.push(Some(sv)),
                    Err(_) => return None,
                },
                None => sync_bound.push(None),
            }
        }
        let snap = snapshot_env(&fn_def.closure_env.borrow(), Some(span)).ok()?;
        let fn_name = fn_def.name.clone();
        let fn_type_params = fn_def.type_params.clone();
        let fn_params = fn_def.params.clone();
        let fn_return_type = fn_def.return_type.clone();
        let fn_body = fn_def.body.clone();
        let fn_owner_class = fn_def.owner_class.clone();
        let shared_decls = self.shared_decls.clone();
        let base_dir = self.base_dir.clone();
        let type_subst_stack = self.type_subst_stack.clone();

        let task = TaskInner::new_pending();
        let task_bg = Arc::clone(&task);
        WorkerPool::global().submit(move || {
            if task_bg.is_cancelled() {
                task_bg.cancel(None);
                return;
            }
            let mut out = io::stdout();
            let mut worker = Interpreter::with_base_dir(&mut out, base_dir);
            worker.type_subst_stack = type_subst_stack;
            let res = (|| {
                worker.hydrate_worker_env(shared_decls, snap)?;
                let w_root = Rc::clone(&worker.root_env);
                let sync_def = FunctionDef {
                    name: fn_name,
                    type_params: fn_type_params,
                    params: fn_params,
                    return_type: fn_return_type,
                    body: fn_body,
                    closure_env: w_root.clone(),
                    is_async: false,
                    owner_class: fn_owner_class,
                };
                let restored_bound: Vec<Option<Value>> = sync_bound
                    .into_iter()
                    .map(|ov| ov.map(|sv| sv.to_value_with_parent(Some(&w_root))))
                    .collect();
                worker.in_async_depth += 1;
                let exec_res = worker.exec_user_fn_bound_sync(&sync_def, restored_bound, span);
                worker.in_async_depth -= 1;
                let val = exec_res?;
                SyncValue::from_value(&val, Some(span))
            })();
            task_bg.resolve(res);
        });
        Some(Ok(Value::Task(TaskHandle::Sync(task))))
    }

    fn exec_user_fn_bound_sync(
        &mut self,
        fn_def: &FunctionDef,
        bound: Vec<Option<Value>>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let mut cur_fn = fn_def.clone();
        let mut cur_bound = bound;
        let mut cur_span = span;
        let orig_return_type = fn_def.return_type.clone();

        self.call_depth += 1;
        self.call_stack.push(fn_def.name.clone());
        self.call_lines.push((self.current_file.clone(), span.line));
        if let Some(ref mut p) = self.profiler {
            p.enter_fn(&fn_def.name);
        }

        // If executing an instance method on a generic instance (or subclass of a specialized generic),
        // or calling a generic function without explicit type args, bind type params at runtime
        let pushed_recv_subst = if let Some(Some(Value::Instance(inst))) = cur_bound.first() {
            let ib = inst.borrow();
            let mut map = HashMap::new();
            let mut cur = Some(Rc::clone(&ib.class_def));
            let mut cur_args = ib.type_args.clone();
            while let Some(cd) = cur {
                for (tp, ta) in cd.type_params.iter().zip(cur_args.iter()) {
                    let resolved = ta.substitute(&map);
                    map.insert(tp.clone(), resolved);
                }
                cur_args = cd
                    .parent_type_args
                    .iter()
                    .map(|t| t.substitute(&map))
                    .collect();
                cur = cd.parent_class.clone();
            }
            if !map.is_empty() {
                self.type_subst_stack.push(map);
                true
            } else {
                false
            }
        } else if !cur_fn.type_params.is_empty() {
            let missing_in_stack = cur_fn.type_params.iter().any(|tp| {
                !self
                    .type_subst_stack
                    .iter()
                    .rev()
                    .any(|f| f.contains_key(tp))
            });
            if missing_in_stack {
                let inferred = infer_runtime_type_params_bound(
                    &cur_fn.type_params,
                    &cur_fn.params,
                    &cur_bound,
                );
                if !inferred.is_empty() {
                    self.type_subst_stack.push(inferred);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };

        let ret_res = loop {
            if cur_bound.len() > cur_fn.params.len() {
                break Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    format!("too many arguments for '{}'", cur_fn.name),
                    Some(cur_span),
                ));
            }
            cur_bound.resize(cur_fn.params.len(), None);

            let fn_env = Env::new(Some(Rc::clone(&cur_fn.closure_env)));
            if let FnBody::Block(ref stmts) = cur_fn.body {
                self.hoist_functions(stmts, &fn_env);
            }

            let mut bind_err = None;
            for (i, param) in cur_fn.params.iter().enumerate() {
                let val = match cur_bound[i].take() {
                    Some(v) => v,
                    None => match param.default.as_ref() {
                        Some(def_expr) => match self.eval_expr(def_expr, &cur_fn.closure_env) {
                            Ok(v) => v,
                            Err(e) => {
                                bind_err = Some(e);
                                break;
                            }
                        },
                        None => {
                            bind_err = Some(RuntimeError::new(
                                RuntimeErrorKind::ValueError,
                                format!("missing required argument '{}'", param.name),
                                Some(cur_span),
                            ));
                            break;
                        }
                    },
                };
                let resolved_param_ty = param
                    .type_ann
                    .as_ref()
                    .map(|ty| self.resolve_active_type(ty));
                if let Some(ref ty) = resolved_param_ty {
                    if let Err(e) = ensure_runtime_type(ty, &val, Some(cur_span)) {
                        bind_err = Some(e);
                        break;
                    }
                }
                fn_env.borrow_mut().vars.insert(
                    param.name.clone(),
                    Binding {
                        value: val,
                        static_type: resolved_param_ty,
                    },
                );
            }
            if let Some(e) = bind_err {
                break Err(e);
            }

            let pushed_owner = if let Some(ref oc) = cur_fn.owner_class {
                self.owner_class_stack.push(oc.clone());
                true
            } else {
                false
            };

            if let FnBody::Block(ref stmts) = cur_fn.body {
                if block_contains_yield(stmts) {
                    if pushed_owner {
                        self.owner_class_stack.pop();
                    }
                    let gen = Rc::new(RefCell::new(GeneratorState {
                        fn_name: cur_fn.name.clone(),
                        env: fn_env,
                        frames: vec![GenFrame::Block {
                            stmts: stmts.clone(),
                            pc: 0,
                        }],
                        done: false,
                    }));
                    break Ok(Value::Generator(gen));
                }
            }

            let step_res = match &cur_fn.body {
                FnBody::Block(stmts) => match self.exec_block(stmts, &fn_env) {
                    Ok(ControlFlow::Return(v)) => Ok(Some(v)),
                    Ok(ControlFlow::TailCall { func, bound, span }) => {
                        if pushed_owner {
                            self.owner_class_stack.pop();
                        }
                        if let Some(ref mut p) = self.profiler {
                            p.on_tail_call(&func.name);
                        }
                        cur_fn = (*func).clone();
                        cur_bound = bound;
                        cur_span = span;
                        continue;
                    }
                    Ok(ControlFlow::None) => Ok(Some(Value::Void)),
                    Ok(ControlFlow::Skip | ControlFlow::Stop) => Err(RuntimeError::new(
                        RuntimeErrorKind::RuntimeError,
                        "loop control statement outside loop",
                        Some(cur_span),
                    )),
                    Err(err) => Err(err),
                },
                FnBody::Expr(expr_body) => self.eval_expr(expr_body, &fn_env).map(Some),
            };

            if pushed_owner {
                self.owner_class_stack.pop();
            }
            match step_res {
                Ok(Some(v)) => break Ok(v),
                Ok(None) => unreachable!(),
                Err(e) => break Err(e),
            }
        };

        let resolved_ret_ty = orig_return_type
            .as_ref()
            .map(|t| self.resolve_active_type(t));
        if pushed_recv_subst {
            self.type_subst_stack.pop();
        }
        if let Some(ref mut p) = self.profiler {
            p.exit_fn();
        }
        self.call_lines.pop();
        self.call_stack.pop();
        self.call_depth -= 1;

        let ret_val = match ret_res {
            Ok(v) => v,
            Err(mut err) => {
                err.stack.push(fn_def.name.clone());
                return Err(err);
            }
        };

        if !matches!(ret_val, Value::Generator(_)) {
            if let Some(ref expected_ret) = resolved_ret_ty {
                ensure_runtime_type(expected_ret, &ret_val, Some(cur_span))?;
            }
        }
        Ok(ret_val)
    }

    fn call_builtin(
        &mut self,
        name: &str,
        args: &[CallArg],
        env: &Rc<RefCell<Env>>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        if name == "swap" {
            if args.len() != 2 {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    "swap() takes exactly 2 arguments",
                    Some(span),
                ));
            }
            let v1 = self.eval_expr(&args[0].value, env)?;
            let v2 = self.eval_expr(&args[1].value, env)?;
            if let (ExprKind::Ident(n1), ExprKind::Ident(n2)) =
                (&args[0].value.kind, &args[1].value.kind)
            {
                if n1 != n2 {
                    assign_existing_var(env, n1, v2.clone(), Some(span))?;
                    assign_existing_var(env, n2, v1.clone(), Some(span))?;
                }
            }
            return Ok(Value::Tuple(vec![v2, v1]));
        }

        let mut evaled = Vec::with_capacity(args.len());
        for a in args {
            if a.name.is_some() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    format!("built-in '{}' does not accept named arguments", name),
                    Some(a.value.span),
                ));
            }
            evaled.push(self.eval_expr(&a.value, env)?);
        }

        match name {
            "print" => {
                let mut parts = Vec::with_capacity(evaled.len());
                for v in &evaled {
                    parts.push(self.display_value(v, Some(span))?);
                }
                writeln!(self.stdout, "{}", parts.join(" ")).map_err(|e| {
                    RuntimeError::new(
                        RuntimeErrorKind::RuntimeError,
                        format!("I/O error: {}", e),
                        Some(span),
                    )
                })?;
                Ok(Value::Void)
            }
            "input" => {
                if evaled.len() > 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "input() takes at most 1 prompt argument",
                        Some(span),
                    ));
                }
                if let Some(prompt) = evaled.first() {
                    write!(self.stdout, "{}", prompt.format_display()).map_err(|e| {
                        RuntimeError::new(
                            RuntimeErrorKind::RuntimeError,
                            format!("I/O error: {}", e),
                            Some(span),
                        )
                    })?;
                    let _ = self.stdout.flush();
                }
                let mut line = String::new();
                io::stdin().read_line(&mut line).map_err(|e| {
                    RuntimeError::new(
                        RuntimeErrorKind::RuntimeError,
                        format!("failed to read input: {}", e),
                        Some(span),
                    )
                })?;
                while line.ends_with('\n') || line.ends_with('\r') {
                    line.pop();
                }
                Ok(Value::S(line))
            }
            "next" => {
                if evaled.is_empty() || evaled.len() > 2 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "next(gen_or_iter, [default]) takes 1 or 2 arguments",
                        Some(span),
                    ));
                }
                match &evaled[0] {
                    Value::Generator(gen_rc) => match self.step_generator(gen_rc, span)? {
                        Some(v) => Ok(v),
                        None => {
                            if let Some(def) = evaled.get(1) {
                                Ok(def.clone())
                            } else {
                                Err(RuntimeError::new(
                                    RuntimeErrorKind::StopIteration,
                                    format!("generator '{}' exhausted", gen_rc.borrow().fn_name),
                                    Some(span),
                                ))
                            }
                        }
                    },
                    Value::Instance(inst) => {
                        let nf = inst.borrow().class_def.methods.get("next").cloned();
                        if let Some(m) = nf {
                            match self.call_user_fn_values(&m, vec![evaled[0].clone()], span) {
                                Ok(v) => Ok(v),
                                Err(e)
                                    if matches!(
                                        e.kind,
                                        RuntimeErrorKind::StopIteration
                                            | RuntimeErrorKind::EmptyCollectionError
                                    ) && evaled.len() == 2 =>
                                {
                                    Ok(evaled[1].clone())
                                }
                                Err(e) => Err(e),
                            }
                        } else {
                            Err(RuntimeError::new(
                                RuntimeErrorKind::TypeError,
                                format!("'{}' is not an iterator", inst.borrow().class_def.name),
                                Some(span),
                            ))
                        }
                    }
                    other => Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!(
                            "next() expected generator or iterator, found '{}'",
                            other.type_name()
                        ),
                        Some(span),
                    )),
                }
            }
            "len" => {
                if evaled.len() != 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "len() takes exactly 1 argument",
                        Some(span),
                    ));
                }
                match &evaled[0] {
                    Value::S(s) => Ok(Value::Ig(s.chars().count() as i64)),
                    Value::List(items) => Ok(Value::Ig(items.borrow().len() as i64)),
                    Value::Tuple(items) => Ok(Value::Ig(items.len() as i64)),
                    Value::Set(items) => Ok(Value::Ig(items.borrow().len() as i64)),
                    Value::Map(pairs) => Ok(Value::Ig(pairs.borrow().len() as i64)),
                    Value::Instance(inst) => {
                        let method = {
                            let ib = inst.borrow();
                            ib.class_def.methods.get("len").cloned()
                        };
                        if let Some(m) = method {
                            let res =
                                self.call_user_fn_values(&m, vec![evaled[0].clone()], span)?;
                            match res {
                                Value::Ig(n) => Ok(Value::Ig(n)),
                                other => Err(RuntimeError::new(
                                    RuntimeErrorKind::TypeError,
                                    format!(
                                        "len() method must return 'ig', found '{}'",
                                        other.type_name()
                                    ),
                                    Some(span),
                                )),
                            }
                        } else {
                            Err(RuntimeError::new(
                                RuntimeErrorKind::TypeError,
                                format!(
                                    "len() is not supported for '{}'",
                                    evaled[0].runtime_type_label()
                                ),
                                Some(span),
                            ))
                        }
                    }
                    other => Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!("len() is not supported for '{}'", other.type_name()),
                        Some(span),
                    )),
                }
            }
            "type" => {
                if evaled.len() != 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "type() takes exactly 1 argument",
                        Some(span),
                    ));
                }
                let ty = match &evaled[0] {
                    Value::Instance(inst) => {
                        let ib = inst.borrow();
                        if ib.type_args.is_empty() {
                            ib.class_def.name.clone()
                        } else {
                            let parts: Vec<String> =
                                ib.type_args.iter().map(|t| t.to_string()).collect();
                            format!("{}[{}]", ib.class_def.name, parts.join(", "))
                        }
                    }
                    Value::EnumVariant(ev) => ev.enum_def.name.clone(),
                    Value::EnumDef(ed) => ed.name.clone(),
                    other => other.type_name().to_string(),
                };
                Ok(Value::S(ty))
            }
            "ig" => {
                if evaled.len() != 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "ig() takes exactly 1 argument",
                        Some(span),
                    ));
                }
                match &evaled[0] {
                    Value::Ig(n) => Ok(Value::Ig(*n)),
                    Value::Big(b) => b.to_i64().map(Value::Ig).ok_or_else(|| {
                        RuntimeError::new(
                            RuntimeErrorKind::OverflowError,
                            "big integer overflows 64-bit 'ig'",
                            Some(span),
                        )
                    }),
                    Value::F(x) => Ok(Value::Ig(*x as i64)),
                    Value::B(b) => Ok(Value::Ig(if *b { 1 } else { 0 })),
                    Value::S(s) => s.trim().parse::<i64>().map(Value::Ig).map_err(|_| {
                        RuntimeError::new(
                            RuntimeErrorKind::ValueError,
                            format!("cannot convert '{}' to ig", s),
                            Some(span),
                        )
                    }),
                    other => Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!("cannot convert '{}' to ig", other.type_name()),
                        Some(span),
                    )),
                }
            }
            "f" => {
                if evaled.len() != 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "f() takes exactly 1 argument",
                        Some(span),
                    ));
                }
                match &evaled[0] {
                    Value::Ig(n) => Ok(Value::F(*n as f64)),
                    Value::Big(b) => Ok(Value::F(b.to_f64())),
                    Value::F(x) => Ok(Value::F(*x)),
                    Value::S(s) => s.trim().parse::<f64>().map(Value::F).map_err(|_| {
                        RuntimeError::new(
                            RuntimeErrorKind::ValueError,
                            format!("cannot convert '{}' to f", s),
                            Some(span),
                        )
                    }),
                    other => Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!("cannot convert '{}' to f", other.type_name()),
                        Some(span),
                    )),
                }
            }
            "s" | "str" => {
                if evaled.len() != 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!("{}() takes exactly 1 argument", name),
                        Some(span),
                    ));
                }
                Ok(Value::S(self.display_value(&evaled[0], Some(span))?))
            }
            "repr" => {
                expect_arity(name, &evaled, 1, Some(span))?;
                Ok(Value::S(self.repr_value(&evaled[0], Some(span))?))
            }
            "b" => {
                if evaled.len() != 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "b() takes exactly 1 argument",
                        Some(span),
                    ));
                }
                match &evaled[0] {
                    Value::B(b) => Ok(Value::B(*b)),
                    Value::Ig(n) => Ok(Value::B(*n != 0)),
                    Value::F(x) => Ok(Value::B(*x != 0.0)),
                    Value::S(s) => Ok(Value::B(!s.is_empty())),
                    Value::C(_) => Ok(Value::B(true)),
                    Value::Big(b) => Ok(Value::B(!b.is_zero())),
                    Value::Cx(r, i) => Ok(Value::B(*r != 0.0 || *i != 0.0)),
                    Value::Null => Ok(Value::B(false)),
                    Value::List(l) => Ok(Value::B(!l.borrow().is_empty())),
                    Value::Tuple(t) => Ok(Value::B(!t.is_empty())),
                    Value::Set(s) => Ok(Value::B(!s.borrow().is_empty())),
                    Value::Map(m) => Ok(Value::B(!m.borrow().is_empty())),
                    Value::Instance(inst) => {
                        if let Some(m) = inst.borrow().class_def.methods.get("bool").cloned() {
                            self.call_user_fn_values(&m, vec![evaled[0].clone()], span)
                        } else {
                            Ok(Value::B(true))
                        }
                    }
                    Value::Function(_)
                    | Value::Overloaded(_)
                    | Value::BoundMethod(_)
                    | Value::Class(_)
                    | Value::Interface(_)
                    | Value::Task(_)
                    | Value::Channel(_)
                    | Value::MutexObj(_)
                    | Value::AtomicObj(_)
                    | Value::SemaphoreObj(_)
                    | Value::CancellationToken(_)
                    | Value::NativeFn(_)
                    | Value::Module(_)
                    | Value::Error(_)
                    | Value::EnumDef(_)
                    | Value::EnumCtor { .. }
                    | Value::EnumVariant(_)
                    | Value::Generator(_)
                    | Value::Arena(_) => Ok(Value::B(true)),
                    Value::Weak(w) => Ok(Value::B(!matches!(
                        crate::modules::mem::weak_get(w),
                        Value::Null
                    ))),
                    Value::Ptr(id) | Value::Buffer(id) => {
                        Ok(Value::B(crate::modules::mem::is_block_valid(*id)))
                    }
                    Value::Void => Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "cannot convert void to b",
                        Some(span),
                    )),
                }
            }
            "big" => {
                expect_arity(name, &evaled, 1, Some(span))?;
                match &evaled[0] {
                    Value::Big(b) => Ok(Value::Big(b.clone())),
                    Value::Ig(n) => Ok(Value::Big(BigInt::from_i64(*n))),
                    Value::F(x) => Ok(Value::Big(BigInt::from_i64(*x as i64))),
                    Value::S(s) => BigInt::parse(s.trim()).map(Value::Big).map_err(|msg| {
                        RuntimeError::new(RuntimeErrorKind::ValueError, msg, Some(span))
                    }),
                    other => Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!("cannot convert '{}' to big", other.type_name()),
                        Some(span),
                    )),
                }
            }
            "cx" => {
                if evaled.len() == 1 {
                    match &evaled[0] {
                        Value::Cx(r, i) => Ok(Value::Cx(*r, *i)),
                        Value::Ig(n) => Ok(Value::Cx(*n as f64, 0.0)),
                        Value::F(x) => Ok(Value::Cx(*x, 0.0)),
                        Value::Big(b) => Ok(Value::Cx(b.to_f64(), 0.0)),
                        other => Err(RuntimeError::new(
                            RuntimeErrorKind::TypeError,
                            format!("cannot convert '{}' to cx", other.type_name()),
                            Some(span),
                        )),
                    }
                } else if evaled.len() == 2 {
                    let re = to_f64_val(&evaled[0], Some(span))?;
                    let im = to_f64_val(&evaled[1], Some(span))?;
                    Ok(Value::Cx(re, im))
                } else {
                    Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "cx() takes 1 or 2 numeric arguments",
                        Some(span),
                    ))
                }
            }
            "c" => {
                expect_arity(name, &evaled, 1, Some(span))?;
                match &evaled[0] {
                    Value::C(ch) => Ok(Value::C(*ch)),
                    Value::S(s) if s.chars().count() == 1 => {
                        Ok(Value::C(s.chars().next().unwrap()))
                    }
                    Value::S(s) => Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!(
                            "c() requires single-character string, got length {}",
                            s.chars().count()
                        ),
                        Some(span),
                    )),
                    other => Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!("cannot convert '{}' to c", other.type_name()),
                        Some(span),
                    )),
                }
            }
            "deepcopy" => {
                expect_arity(name, &evaled, 1, Some(span))?;
                Ok(deep_copy_value(&evaled[0]))
            }
            "grapheme_len" => {
                expect_arity(name, &evaled, 1, Some(span))?;
                let text = expect_str(&evaled[0], Some(span))?;
                Ok(Value::Ig(grapheme_count(&text) as i64))
            }
            "Channel" => {
                if evaled.len() > 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "Channel() takes 0 or 1 capacity argument",
                        Some(span),
                    ));
                }
                let cap = if let Some(v) = evaled.first() {
                    let n = expect_ig(v, Some(span))?;
                    if n <= 0 {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::ValueError,
                            "Channel() capacity must be greater than 0",
                            Some(span),
                        ));
                    }
                    Some(n as usize)
                } else {
                    None
                };
                Ok(Value::Channel(ChannelInner::with_capacity(cap)))
            }
            "send" => {
                expect_arity(name, &evaled, 2, Some(span))?;
                let Value::Channel(ref ch) = evaled[0] else {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "send() first argument must be a Channel",
                        Some(span),
                    ));
                };
                let sv = SyncValue::from_value(&evaled[1], Some(span))?;
                ch.send(sv, Some(span))?;
                Ok(Value::Void)
            }
            "receive" => {
                expect_arity(name, &evaled, 1, Some(span))?;
                let Value::Channel(ref ch) = evaled[0] else {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "receive() argument must be a Channel",
                        Some(span),
                    ));
                };
                ch.receive(Some(span)).map(|sv| sv.to_value())
            }
            "try_receive" => {
                expect_arity(name, &evaled, 1, Some(span))?;
                let Value::Channel(ref ch) = evaled[0] else {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "try_receive() argument must be a Channel",
                        Some(span),
                    ));
                };
                Ok(ch
                    .try_receive()
                    .map(|sv| sv.to_value())
                    .unwrap_or(Value::Null))
            }
            "recv_timeout" => {
                expect_arity(name, &evaled, 2, Some(span))?;
                let Value::Channel(ref ch) = evaled[0] else {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "recv_timeout() first argument must be a Channel",
                        Some(span),
                    ));
                };
                let ms = expect_ig(&evaled[1], Some(span))?;
                if ms < 0 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "recv_timeout() timeout must be non-negative",
                        Some(span),
                    ));
                }
                Ok(ch
                    .recv_timeout(ms as u64)
                    .map(|sv| sv.to_value())
                    .unwrap_or(Value::Null))
            }
            "CancellationToken" => {
                expect_arity(name, &evaled, 0, Some(span))?;
                Ok(Value::CancellationToken(CancellationTokenInner::new()))
            }
            "await_all" => {
                expect_arity(name, &evaled, 1, Some(span))?;
                let items = self.extract_items_or_gen(&evaled[0], span)?;
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        Value::Task(handle) => out.push(handle.wait_value()?),
                        other => out.push(other),
                    }
                }
                Ok(Value::List(Rc::new(RefCell::new(out))))
            }
            "await_any" => {
                expect_arity(name, &evaled, 1, Some(span))?;
                let items = self.extract_items_or_gen(&evaled[0], span)?;
                if items.is_empty() {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "await_any() requires at least 1 task",
                        Some(span),
                    ));
                }
                let mut handles = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        Value::Task(h) => handles.push(h),
                        other => return Ok(other),
                    }
                }
                loop {
                    for h in &handles {
                        if h.is_done() {
                            return h.wait_value();
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            "await_timeout" => {
                expect_arity(name, &evaled, 2, Some(span))?;
                let ms = expect_ig(&evaled[1], Some(span))?;
                if ms < 0 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "await_timeout() timeout must be non-negative",
                        Some(span),
                    ));
                }
                match &evaled[0] {
                    Value::Task(handle) => match handle.wait_timeout_value(ms as u64) {
                        Some(res) => res,
                        None => Err(RuntimeError::new(
                            RuntimeErrorKind::TimeoutError,
                            format!("task timed out after {}ms", ms),
                            Some(span),
                        )),
                    },
                    other => Ok(other.clone()),
                }
            }
            "Mutex" => {
                let init = if evaled.is_empty() {
                    SyncValue::Null
                } else {
                    expect_arity(name, &evaled, 1, Some(span))?;
                    SyncValue::from_value(&evaled[0], Some(span))?
                };
                Ok(Value::MutexObj(Arc::new(Mutex::new(init))))
            }
            "Atomic" => {
                let init = if evaled.is_empty() {
                    0
                } else {
                    expect_arity(name, &evaled, 1, Some(span))?;
                    expect_ig(&evaled[0], Some(span))?
                };
                Ok(Value::AtomicObj(Arc::new(AtomicI64::new(init))))
            }
            "Semaphore" => {
                let count = if evaled.is_empty() {
                    1
                } else {
                    expect_arity(name, &evaled, 1, Some(span))?;
                    expect_ig(&evaled[0], Some(span))?
                };
                Ok(Value::SemaphoreObj(SemaphoreInner::new(count)))
            }
            "list" => {
                if evaled.is_empty() {
                    return Ok(Value::List(Rc::new(RefCell::new(Vec::new()))));
                }
                if evaled.len() != 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "list() takes 0 or 1 argument",
                        Some(span),
                    ));
                }
                let items = self.extract_items_or_gen(&evaled[0], span)?;
                Ok(Value::List(Rc::new(RefCell::new(items))))
            }
            "tuple" => {
                if evaled.is_empty() {
                    return Ok(Value::Tuple(Vec::new()));
                }
                if evaled.len() != 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "tuple() takes 0 or 1 argument",
                        Some(span),
                    ));
                }
                Ok(Value::Tuple(self.extract_items_or_gen(&evaled[0], span)?))
            }
            "set" => {
                if evaled.is_empty() {
                    return Ok(Value::Set(Rc::new(RefCell::new(Vec::new()))));
                }
                if evaled.len() != 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "set() takes 0 or 1 argument",
                        Some(span),
                    ));
                }
                let mut unique = Vec::new();
                for item in self.extract_items_or_gen(&evaled[0], span)? {
                    self.rt_set_insert(&mut unique, item, Some(span))?;
                }
                Ok(Value::Set(Rc::new(RefCell::new(unique))))
            }
            "map" => {
                if evaled.is_empty() {
                    return Ok(Value::Map(Rc::new(RefCell::new(Vec::new()))));
                }
                if evaled.len() == 2 {
                    let items = self.extract_items_or_gen(&evaled[0], span)?;
                    let func = evaled[1].clone();
                    let mut out = Vec::with_capacity(items.len());
                    for item in items {
                        out.push(self.invoke_callable_values(&func, vec![item], span)?);
                    }
                    return Ok(Value::List(Rc::new(RefCell::new(out))));
                }
                if evaled.len() != 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "map() takes 0, 1 (entries), or 2 (collection, fn) arguments",
                        Some(span),
                    ));
                }
                match &evaled[0] {
                    Value::Map(m) => Ok(Value::Map(Rc::new(RefCell::new(m.borrow().clone())))),
                    other => {
                        let items = self.extract_items_or_gen(other, span)?;
                        let mut entries = Vec::new();
                        for pair in items {
                            match pair {
                                Value::Tuple(p) if p.len() == 2 => {
                                    map_set_entry(
                                        &mut entries,
                                        p[0].clone(),
                                        p[1].clone(),
                                        Some(span),
                                    )?;
                                }
                                Value::List(p) if p.borrow().len() == 2 => {
                                    let pb = p.borrow();
                                    map_set_entry(
                                        &mut entries,
                                        pb[0].clone(),
                                        pb[1].clone(),
                                        Some(span),
                                    )?;
                                }
                                _ => {
                                    return Err(RuntimeError::new(
                                        RuntimeErrorKind::ValueError,
                                        "map() entries must be 2-element pairs",
                                        Some(span),
                                    ));
                                }
                            }
                        }
                        Ok(Value::Map(Rc::new(RefCell::new(entries))))
                    }
                }
            }
            "filter" => {
                expect_arity(name, &evaled, 2, Some(span))?;
                let items = self.extract_items_or_gen(&evaled[0], span)?;
                let func = evaled[1].clone();
                let mut out = Vec::new();
                for item in items {
                    let keep = self.invoke_callable_values(&func, vec![item.clone()], span)?;
                    if expect_bool(&keep, Some(span))? {
                        out.push(item);
                    }
                }
                Ok(Value::List(Rc::new(RefCell::new(out))))
            }
            "reduce" => {
                if evaled.len() != 2 && evaled.len() != 3 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "reduce() takes 2 or 3 arguments (collection, fn, [initial])",
                        Some(span),
                    ));
                }
                let items = self.extract_items_or_gen(&evaled[0], span)?;
                let func = evaled[1].clone();
                let mut iter = items.into_iter();
                let mut acc = if evaled.len() == 3 {
                    evaled[2].clone()
                } else {
                    iter.next().ok_or_else(|| {
                        RuntimeError::new(
                            RuntimeErrorKind::ValueError,
                            "reduce() of empty collection with no initial value",
                            Some(span),
                        )
                    })?
                };
                for item in iter {
                    acc = self.invoke_callable_values(&func, vec![acc, item], span)?;
                }
                Ok(acc)
            }
            "any" | "all" => {
                expect_arity(name, &evaled, 2, Some(span))?;
                let items = self.extract_items_or_gen(&evaled[0], span)?;
                let func = evaled[1].clone();
                let is_any = name == "any";
                for item in items {
                    let res = self.invoke_callable_values(&func, vec![item], span)?;
                    let matched = expect_bool(&res, Some(span))?;
                    if is_any && matched {
                        return Ok(Value::B(true));
                    }
                    if !is_any && !matched {
                        return Ok(Value::B(false));
                    }
                }
                Ok(Value::B(!is_any))
            }
            "sorted" | "dsorted" => {
                if evaled.len() != 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!("{}() takes exactly 1 argument", name),
                        Some(span),
                    ));
                }
                let mut items = self.extract_items_or_gen(&evaled[0], span)?;
                self.sort_values_rt(&mut items, name == "dsorted", Some(span))?;
                Ok(Value::List(Rc::new(RefCell::new(items))))
            }
            "abs" => {
                if evaled.len() != 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "abs() takes exactly 1 argument",
                        Some(span),
                    ));
                }
                match &evaled[0] {
                    Value::Ig(n) => n.checked_abs().map(Value::Ig).ok_or_else(|| {
                        RuntimeError::new(
                            RuntimeErrorKind::OverflowError,
                            "integer overflow in abs()",
                            Some(span),
                        )
                    }),
                    Value::F(x) => Ok(Value::F(x.abs())),
                    Value::Big(b) => Ok(Value::Big(b.abs())),
                    Value::Cx(re, im) => Ok(Value::F(re.hypot(*im))),
                    other => Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!(
                            "abs() requires numeric argument, found '{}'",
                            other.type_name()
                        ),
                        Some(span),
                    )),
                }
            }
            "round" => {
                if evaled.len() != 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "round() takes exactly 1 argument",
                        Some(span),
                    ));
                }
                match &evaled[0] {
                    Value::Ig(n) => Ok(Value::Ig(*n)),
                    Value::F(x) => Ok(Value::Ig(x.round() as i64)),
                    other => Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!(
                            "round() requires numeric argument, found '{}'",
                            other.type_name()
                        ),
                        Some(span),
                    )),
                }
            }
            "sum" => {
                if evaled.len() != 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "sum() takes a single collection argument",
                        Some(span),
                    ));
                }
                let items = self.extract_items_or_gen(&evaled[0], span)?;
                let mut acc = Value::Ig(0);
                for item in &items {
                    acc = add_values(&acc, item, Some(span))?;
                }
                Ok(acc)
            }
            "min" | "max" => {
                if evaled.len() != 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!("{}() takes a single collection argument", name),
                        Some(span),
                    ));
                }
                let items = self.extract_items_or_gen(&evaled[0], span)?;
                if items.is_empty() {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!("{}() argument is an empty collection", name),
                        Some(span),
                    ));
                }
                let mut best = items[0].clone();
                for item in items.iter().skip(1) {
                    let ord = self.values_cmp(item, &best, Some(span))?;
                    if (name == "min" && ord.is_lt()) || (name == "max" && ord.is_gt()) {
                        best = item.clone();
                    }
                }
                Ok(best)
            }
            "isinstance" => {
                expect_arity(name, &evaled, 2, Some(span))?;
                Ok(Value::B(
                    self.check_isinstance(&evaled[0], &evaled[1], span)?,
                ))
            }
            "issubclass" => {
                expect_arity(name, &evaled, 2, Some(span))?;
                Ok(Value::B(
                    self.check_issubclass(&evaled[0], &evaled[1], span)?,
                ))
            }
            "hasattr" => {
                expect_arity(name, &evaled, 2, Some(span))?;
                let attr = expect_str(&evaled[1], Some(span))?;
                Ok(Value::B(self.has_object_attr(&evaled[0], &attr, span)?))
            }
            "getattr" => {
                if evaled.len() != 2 && evaled.len() != 3 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "getattr() takes 2 or 3 arguments",
                        Some(span),
                    ));
                }
                let attr = expect_str(&evaled[1], Some(span))?;
                match self.get_object_attr(evaled[0].clone(), &attr, span) {
                    Ok(v) => Ok(v),
                    Err(e) => {
                        if evaled.len() == 3 && !e.message.starts_with("cannot access") {
                            Ok(evaled[2].clone())
                        } else {
                            Err(e)
                        }
                    }
                }
            }
            "setattr" => {
                expect_arity(name, &evaled, 3, Some(span))?;
                let attr = expect_str(&evaled[1], Some(span))?;
                self.set_object_attr(
                    evaled[0].clone(),
                    &attr,
                    None,
                    None,
                    evaled[2].clone(),
                    span,
                )?;
                Ok(Value::Void)
            }
            "delattr" => {
                expect_arity(name, &evaled, 2, Some(span))?;
                let attr = expect_str(&evaled[1], Some(span))?;
                self.del_object_attr(&evaled[0], &attr, span)?;
                Ok(Value::Void)
            }
            "dir" => {
                expect_arity(name, &evaled, 1, Some(span))?;
                self.dir_object(&evaled[0], span)
            }
            "hash" => {
                expect_arity(name, &evaled, 1, Some(span))?;
                Ok(Value::Ig(self.hash_value_rt(&evaled[0], span)?))
            }
            "assert" => {
                if evaled.is_empty() || evaled.len() > 2 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "assert() takes 1 or 2 arguments (condition, [message])",
                        Some(span),
                    ));
                }
                if !expect_bool(&evaled[0], Some(span))? {
                    let msg = if evaled.len() == 2 {
                        self.display_value(&evaled[1], Some(span))?
                    } else {
                        "assertion failed".to_string()
                    };
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::AssertionError,
                        msg,
                        Some(span),
                    ));
                }
                Ok(Value::Void)
            }
            "assert_eq" => {
                if evaled.len() != 2 && evaled.len() != 3 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "assert_eq() takes 2 or 3 arguments (actual, expected, [message])",
                        Some(span),
                    ));
                }
                if !self.values_equal(&evaled[0], &evaled[1], Some(span))? {
                    let left_s = self.repr_value(&evaled[0], Some(span))?;
                    let right_s = self.repr_value(&evaled[1], Some(span))?;
                    let msg = if evaled.len() == 3 {
                        format!(
                            "{}: expected {}, got {}",
                            self.display_value(&evaled[2], Some(span))?,
                            right_s,
                            left_s
                        )
                    } else {
                        format!("assertion failed: expected {}, got {}", right_s, left_s)
                    };
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::AssertionError,
                        msg,
                        Some(span),
                    ));
                }
                Ok(Value::Void)
            }
            "drop" => {
                expect_arity("drop", &evaled, 1, Some(span))?;
                crate::modules::mem::drop_value(&evaled[0], Some(span))
            }
            "Weak" | "weak" => {
                expect_arity(name, &evaled, 1, Some(span))?;
                crate::modules::mem::make_weak(&evaled[0], Some(span))
            }
            _ => {
                if let Some(err_kind) = RuntimeErrorKind::from_name(name) {
                    if evaled.len() > 1 {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::ValueError,
                            format!("{}() takes 0 or 1 message argument", name),
                            Some(span),
                        ));
                    }
                    let msg = evaled
                        .first()
                        .map(Value::format_display)
                        .unwrap_or_else(|| name.to_string());
                    return Ok(Value::Error(Box::new(RuntimeError::new(
                        err_kind,
                        msg,
                        Some(span),
                    ))));
                }
                Err(RuntimeError::new(
                    RuntimeErrorKind::NameError,
                    format!("undefined function '{}'", name),
                    Some(span),
                ))
            }
        }
    }
}

fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

fn to_f64_val(v: &Value, span: Option<Span>) -> Result<f64, RuntimeError> {
    match v {
        Value::Ig(n) => Ok(*n as f64),
        Value::F(x) => Ok(*x),
        Value::Big(b) => Ok(b.to_f64()),
        other => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("expected numeric value, found '{}'", other.type_name()),
            span,
        )),
    }
}

fn expect_bool(v: &Value, span: Option<Span>) -> Result<bool, RuntimeError> {
    match v {
        Value::B(b) => Ok(*b),
        other => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("expected boolean 'b', found '{}'", other.type_name()),
            span,
        )),
    }
}

fn expect_ig(v: &Value, span: Option<Span>) -> Result<i64, RuntimeError> {
    match v {
        Value::Ig(n) => Ok(*n),
        other => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("expected integer 'ig', found '{}'", other.type_name()),
            span,
        )),
    }
}

fn ensure_runtime_type(
    expected: &TypeExpr,
    val: &Value,
    span: Option<Span>,
) -> Result<(), RuntimeError> {
    match expected {
        TypeExpr::Void => {
            if matches!(val, Value::Void) {
                return Ok(());
            }
        }
        TypeExpr::Optional(inner) => {
            if matches!(val, Value::Null) {
                return Ok(());
            }
            return ensure_runtime_type(inner, val, span);
        }
        TypeExpr::Ig => {
            if matches!(val, Value::Ig(_)) {
                return Ok(());
            }
        }
        TypeExpr::F => {
            if matches!(val, Value::F(_) | Value::Ig(_)) {
                return Ok(());
            }
        }
        TypeExpr::B => {
            if matches!(val, Value::B(_)) {
                return Ok(());
            }
        }
        TypeExpr::S => {
            if matches!(val, Value::S(_)) {
                return Ok(());
            }
        }
        TypeExpr::Tuple(elems) => {
            if let Value::Tuple(vals) = val {
                if vals.len() == elems.len() {
                    for (e, v) in elems.iter().zip(vals.iter()) {
                        ensure_runtime_type(e, v, span)?;
                    }
                    return Ok(());
                }
            }
        }
        TypeExpr::List(elem_ty) => {
            if let Value::List(items) = val {
                for item in items.borrow().iter() {
                    ensure_runtime_type(elem_ty, item, span)?;
                }
                return Ok(());
            }
        }
        TypeExpr::Set(elem_ty) => {
            if let Value::Set(items) = val {
                for item in items.borrow().iter() {
                    ensure_runtime_type(elem_ty, item, span)?;
                }
                return Ok(());
            }
        }
        TypeExpr::Map(k_ty, v_ty) => {
            if let Value::Map(pairs) = val {
                for (k, v) in pairs.borrow().iter() {
                    ensure_runtime_type(k_ty, k, span)?;
                    ensure_runtime_type(v_ty, v, span)?;
                }
                return Ok(());
            }
        }
        TypeExpr::C => match val {
            Value::C(_) => return Ok(()),
            Value::S(s) if s.chars().count() == 1 => return Ok(()),
            Value::S(s) => {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    format!(
                        "character type 'c' requires a single character, got string of length {}",
                        s.chars().count()
                    ),
                    span,
                ))
            }
            _ => {}
        },
        TypeExpr::Big => {
            if matches!(val, Value::Big(_) | Value::Ig(_)) {
                return Ok(());
            }
        }
        TypeExpr::Cx => {
            if matches!(
                val,
                Value::Cx(_, _) | Value::Ig(_) | Value::F(_) | Value::Big(_)
            ) {
                return Ok(());
            }
        }
        TypeExpr::Channel(_) => {
            if matches!(val, Value::Channel(_)) {
                return Ok(());
            }
        }
        TypeExpr::Generic { name, args } => {
            if let Value::Instance(inst) = val {
                let ib = inst.borrow();
                let matches_class = ib.class_def.hierarchy.iter().any(|h| h == name)
                    || ib.class_def.interfaces.iter().any(|i| i == name);
                if matches_class {
                    if ib.class_def.name == *name {
                        if ib.type_args.is_empty() || ib.type_args == *args {
                            return Ok(());
                        }
                    } else if ib.class_def.parent_type_args.is_empty()
                        || ib.class_def.parent_type_args == *args
                    {
                        return Ok(());
                    }
                }
            }
        }
        TypeExpr::Custom(name) => match val {
            Value::Instance(inst)
                if inst.borrow().class_def.hierarchy.iter().any(|h| h == name)
                    || inst.borrow().class_def.interfaces.iter().any(|i| i == name) =>
            {
                return Ok(());
            }
            Value::Error(err) if err.matches_handler(name) => {
                return Ok(());
            }
            Value::EnumVariant(ev) if ev.enum_def.name == *name => {
                return Ok(());
            }
            _ => {}
        },
    }

    Err(RuntimeError::new(
        RuntimeErrorKind::TypeError,
        format!("expected '{}', found '{}'", expected, val.type_name()),
        span,
    ))
}

#[derive(Copy, Clone)]
enum SetOp {
    Union,
    Intersection,
    SymDiff,
}

fn set_binary_op(
    lv: &Value,
    rv: &Value,
    op: SetOp,
    span: Option<Span>,
) -> Result<Value, RuntimeError> {
    let (Value::Set(a), Value::Set(b)) = (lv, rv) else {
        return Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!(
                "set operator requires two sets, found '{}' and '{}'",
                lv.type_name(),
                rv.type_name()
            ),
            span,
        ));
    };
    let ab = a.borrow();
    let bb = b.borrow();
    let mut result = Vec::new();
    match op {
        SetOp::Union => {
            for x in ab.iter().chain(bb.iter()) {
                set_insert_unique(&mut result, x.clone(), span)?;
            }
        }
        SetOp::Intersection => {
            for x in ab.iter() {
                if bb.iter().any(|y| x.strict_eq(y)) {
                    result.push(x.clone());
                }
            }
        }
        SetOp::SymDiff => {
            for x in ab.iter() {
                if !bb.iter().any(|y| x.strict_eq(y)) {
                    result.push(x.clone());
                }
            }
            for y in bb.iter() {
                if !ab.iter().any(|x| x.strict_eq(y)) {
                    result.push(y.clone());
                }
            }
        }
    }
    Ok(Value::Set(Rc::new(RefCell::new(result))))
}

fn extract_items(v: &Value, span: Span) -> Result<Vec<Value>, RuntimeError> {
    match v {
        Value::List(items) => Ok(items.borrow().clone()),
        Value::Tuple(items) => Ok(items.clone()),
        Value::Set(items) => Ok(items.borrow().clone()),
        Value::Map(pairs) => Ok(pairs.borrow().iter().map(|(k, _)| k.clone()).collect()),
        Value::S(s) => Ok(s.chars().map(|c| Value::S(c.to_string())).collect()),
        other => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("type '{}' is not iterable", other.type_name()),
            Some(span),
        )),
    }
}

fn sort_values(
    items: &mut [Value],
    descending: bool,
    span: Option<Span>,
) -> Result<(), RuntimeError> {
    // Validate pairwise comparability before sorting so incomparable types fail cleanly
    for pair in items.windows(2) {
        let _ = cmp_values(&pair[0], &pair[1], span)?;
    }
    let mut err: Option<RuntimeError> = None;
    items.sort_by(|a, b| {
        if err.is_some() {
            return std::cmp::Ordering::Equal;
        }
        match cmp_values(a, b, span) {
            Ok(ord) => {
                if descending {
                    ord.reverse()
                } else {
                    ord
                }
            }
            Err(e) => {
                err = Some(e);
                std::cmp::Ordering::Equal
            }
        }
    });
    if let Some(e) = err {
        return Err(e);
    }
    Ok(())
}

pub(crate) fn eval_method_call(
    target: Value,
    method: &str,
    args: Vec<Value>,
    span: Option<Span>,
) -> Result<Value, RuntimeError> {
    match target {
        Value::List(items) => match method {
            "add" => {
                expect_arity(method, &args, 1, span)?;
                items.borrow_mut().push(args.into_iter().next().unwrap());
                Ok(Value::Void)
            }
            "expand" => {
                expect_arity(method, &args, 1, span)?;
                let extra = extract_items(&args[0], span.unwrap_or_default())?;
                items.borrow_mut().extend(extra);
                Ok(Value::Void)
            }
            "remove" => {
                expect_arity(method, &args, 1, span)?;
                let mut b = items.borrow_mut();
                let pos = b
                    .iter()
                    .position(|x| x.strict_eq(&args[0]))
                    .ok_or_else(|| {
                        RuntimeError::new(
                            RuntimeErrorKind::ValueError,
                            format!("value {} not found in list", args[0].format_repr()),
                            span,
                        )
                    })?;
                b.remove(pos);
                Ok(Value::Void)
            }
            "delete" => {
                expect_arity(method, &args, 1, span)?;
                let idx = expect_ig(&args[0], span)?;
                let mut b = items.borrow_mut();
                let actual = resolve_index(idx, b.len(), span)?;
                b.remove(actual);
                Ok(Value::Void)
            }
            "pop" => {
                if args.len() > 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "pop() takes 0 or 1 index argument",
                        span,
                    ));
                }
                let mut b = items.borrow_mut();
                if b.is_empty() {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::IndexError,
                        "pop() from empty list",
                        span,
                    ));
                }
                if args.is_empty() {
                    Ok(b.pop().unwrap())
                } else {
                    let idx = expect_ig(&args[0], span)?;
                    let actual = resolve_index(idx, b.len(), span)?;
                    Ok(b.remove(actual))
                }
            }
            "clear" => {
                expect_arity(method, &args, 0, span)?;
                items.borrow_mut().clear();
                Ok(Value::Void)
            }
            "copy" => {
                expect_arity(method, &args, 0, span)?;
                Ok(Value::List(Rc::new(RefCell::new(items.borrow().clone()))))
            }
            "sort" | "dsort" => {
                expect_arity(method, &args, 0, span)?;
                sort_values(&mut items.borrow_mut(), method == "dsort", span)?;
                Ok(Value::Void)
            }
            _ => Err(unknown_method("list", method, span)),
        },
        Value::Tuple(items) => match method {
            "count" => {
                expect_arity(method, &args, 1, span)?;
                let c = items.iter().filter(|x| x.strict_eq(&args[0])).count() as i64;
                Ok(Value::Ig(c))
            }
            "index" => {
                expect_arity(method, &args, 1, span)?;
                let pos = items
                    .iter()
                    .position(|x| x.strict_eq(&args[0]))
                    .ok_or_else(|| {
                        RuntimeError::new(
                            RuntimeErrorKind::ValueError,
                            format!("value {} not found in tuple", args[0].format_repr()),
                            span,
                        )
                    })?;
                Ok(Value::Ig(pos as i64))
            }
            _ => Err(unknown_method("tuple", method, span)),
        },
        Value::Set(items) => match method {
            "add" => {
                expect_arity(method, &args, 1, span)?;
                set_insert_unique(
                    &mut items.borrow_mut(),
                    args.into_iter().next().unwrap(),
                    span,
                )?;
                Ok(Value::Void)
            }
            "remove" => {
                expect_arity(method, &args, 1, span)?;
                let mut b = items.borrow_mut();
                let pos = b
                    .iter()
                    .position(|x| x.strict_eq(&args[0]))
                    .ok_or_else(|| {
                        RuntimeError::new(
                            RuntimeErrorKind::KeyError,
                            format!("value {} not found in set", args[0].format_repr()),
                            span,
                        )
                    })?;
                b.remove(pos);
                Ok(Value::Void)
            }
            "clear" => {
                expect_arity(method, &args, 0, span)?;
                items.borrow_mut().clear();
                Ok(Value::Void)
            }
            "copy" => {
                expect_arity(method, &args, 0, span)?;
                Ok(Value::Set(Rc::new(RefCell::new(items.borrow().clone()))))
            }
            _ => Err(unknown_method("set", method, span)),
        },
        Value::Map(pairs) => match method {
            "get" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "get() takes 1 or 2 arguments (key, [default])",
                        span,
                    ));
                }
                args[0].ensure_hashable(span)?;
                let found = pairs
                    .borrow()
                    .iter()
                    .find(|(k, _)| k.strict_eq(&args[0]))
                    .map(|(_, v)| v.clone());
                Ok(found.unwrap_or_else(|| args.get(1).cloned().unwrap_or(Value::Null)))
            }
            "remove" | "pop" => {
                expect_arity(method, &args, 1, span)?;
                args[0].ensure_hashable(span)?;
                let mut b = pairs.borrow_mut();
                let pos = b
                    .iter()
                    .position(|(k, _)| k.strict_eq(&args[0]))
                    .ok_or_else(|| {
                        RuntimeError::new(
                            RuntimeErrorKind::KeyError,
                            format!("key {} not found in map", args[0].format_repr()),
                            span,
                        )
                    })?;
                let (_, val) = b.remove(pos);
                Ok(if method == "pop" { val } else { Value::Void })
            }
            "keys" => {
                expect_arity(method, &args, 0, span)?;
                let ks: Vec<Value> = pairs.borrow().iter().map(|(k, _)| k.clone()).collect();
                Ok(Value::List(Rc::new(RefCell::new(ks))))
            }
            "values" => {
                expect_arity(method, &args, 0, span)?;
                let vs: Vec<Value> = pairs.borrow().iter().map(|(_, v)| v.clone()).collect();
                Ok(Value::List(Rc::new(RefCell::new(vs))))
            }
            "items" => {
                expect_arity(method, &args, 0, span)?;
                let ps: Vec<Value> = pairs
                    .borrow()
                    .iter()
                    .map(|(k, v)| Value::Tuple(vec![k.clone(), v.clone()]))
                    .collect();
                Ok(Value::List(Rc::new(RefCell::new(ps))))
            }
            "copy" => {
                expect_arity(method, &args, 0, span)?;
                Ok(Value::Map(Rc::new(RefCell::new(pairs.borrow().clone()))))
            }
            "clear" => {
                expect_arity(method, &args, 0, span)?;
                pairs.borrow_mut().clear();
                Ok(Value::Void)
            }
            "update" => {
                expect_arity(method, &args, 1, span)?;
                let Value::Map(other) = &args[0] else {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        "update() requires another map",
                        span,
                    ));
                };
                if !Rc::ptr_eq(&pairs, other) {
                    let mut dst = pairs.borrow_mut();
                    for (k, v) in other.borrow().iter() {
                        map_set_entry(&mut dst, k.clone(), v.clone(), span)?;
                    }
                }
                Ok(Value::Void)
            }
            "is" | "has" => {
                expect_arity(method, &args, 1, span)?;
                args[0].ensure_hashable(span)?;
                let exists = pairs.borrow().iter().any(|(k, _)| k.strict_eq(&args[0]));
                Ok(Value::B(exists))
            }
            _ => Err(unknown_method("map", method, span)),
        },
        Value::S(text) => match method {
            "upper" => {
                expect_arity(method, &args, 0, span)?;
                Ok(Value::S(text.to_uppercase()))
            }
            "lower" => {
                expect_arity(method, &args, 0, span)?;
                Ok(Value::S(text.to_lowercase()))
            }
            "trim" => {
                expect_arity(method, &args, 0, span)?;
                Ok(Value::S(text.trim().to_string()))
            }
            "starts_with" => {
                expect_arity(method, &args, 1, span)?;
                let pat = expect_str(&args[0], span)?;
                Ok(Value::B(text.starts_with(&pat)))
            }
            "ends_with" => {
                expect_arity(method, &args, 1, span)?;
                let pat = expect_str(&args[0], span)?;
                Ok(Value::B(text.ends_with(&pat)))
            }
            "contains" => {
                expect_arity(method, &args, 1, span)?;
                let pat = expect_str(&args[0], span)?;
                Ok(Value::B(text.contains(&pat)))
            }
            "replace" => {
                expect_arity(method, &args, 2, span)?;
                let old = expect_str(&args[0], span)?;
                let new = expect_str(&args[1], span)?;
                Ok(Value::S(text.replace(&old, &new)))
            }
            "split" => {
                if args.len() > 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "split() takes 0 or 1 separator argument",
                        span,
                    ));
                }
                let parts: Vec<Value> = if args.is_empty() {
                    text.split_whitespace()
                        .map(|p| Value::S(p.to_string()))
                        .collect()
                } else {
                    let sep = expect_str(&args[0], span)?;
                    text.split(&sep).map(|p| Value::S(p.to_string())).collect()
                };
                Ok(Value::List(Rc::new(RefCell::new(parts))))
            }
            "to_ig" => {
                expect_arity(method, &args, 0, span)?;
                text.trim().parse::<i64>().map(Value::Ig).map_err(|_| {
                    RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!("cannot convert '{}' to ig", text),
                        span,
                    )
                })
            }
            "to_f" => {
                expect_arity(method, &args, 0, span)?;
                text.trim().parse::<f64>().map(Value::F).map_err(|_| {
                    RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!("cannot convert '{}' to f", text),
                        span,
                    )
                })
            }
            "len" => {
                expect_arity(method, &args, 0, span)?;
                Ok(Value::Ig(text.chars().count() as i64))
            }
            _ => Err(unknown_method("s", method, span)),
        },
        Value::Channel(ch) => match method {
            "send" => {
                expect_arity(method, &args, 1, span)?;
                let sv = SyncValue::from_value(&args[0], span)?;
                ch.send(sv, span)?;
                Ok(Value::Void)
            }
            "try_send" => {
                expect_arity(method, &args, 1, span)?;
                let sv = SyncValue::from_value(&args[0], span)?;
                Ok(Value::B(ch.try_send(sv)))
            }
            "receive" => {
                expect_arity(method, &args, 0, span)?;
                ch.receive(span).map(|sv| sv.to_value())
            }
            "try_receive" | "try_recv" => {
                expect_arity(method, &args, 0, span)?;
                Ok(ch
                    .try_receive()
                    .map(|sv| sv.to_value())
                    .unwrap_or(Value::Null))
            }
            "recv_timeout" | "receive_timeout" => {
                expect_arity(method, &args, 1, span)?;
                let ms = expect_ig(&args[0], span)?;
                if ms < 0 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "recv_timeout() timeout must be non-negative",
                        span,
                    ));
                }
                Ok(ch
                    .recv_timeout(ms as u64)
                    .map(|sv| sv.to_value())
                    .unwrap_or(Value::Null))
            }
            "close" => {
                expect_arity(method, &args, 0, span)?;
                ch.close();
                Ok(Value::Void)
            }
            "is_closed" => {
                expect_arity(method, &args, 0, span)?;
                Ok(Value::B(ch.is_closed()))
            }
            "len" => {
                expect_arity(method, &args, 0, span)?;
                Ok(Value::Ig(ch.len() as i64))
            }
            "is_empty" => {
                expect_arity(method, &args, 0, span)?;
                Ok(Value::B(ch.is_empty()))
            }
            _ => Err(unknown_method("channel", method, span)),
        },
        Value::Task(handle) => match method {
            "wait" | "result" => {
                expect_arity(method, &args, 0, span)?;
                handle.wait_value()
            }
            "wait_timeout" => {
                expect_arity(method, &args, 1, span)?;
                let ms = expect_ig(&args[0], span)?;
                if ms < 0 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "wait_timeout() timeout must be non-negative",
                        span,
                    ));
                }
                match handle.wait_timeout_value(ms as u64) {
                    Some(res) => res,
                    None => Err(RuntimeError::new(
                        RuntimeErrorKind::TimeoutError,
                        format!("task timed out after {}ms", ms),
                        span,
                    )),
                }
            }
            "is_done" => {
                expect_arity(method, &args, 0, span)?;
                Ok(Value::B(handle.is_done()))
            }
            "cancel" => {
                if args.len() > 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "cancel() takes 0 or 1 reason argument",
                        span,
                    ));
                }
                let reason = args.first().map(Value::format_display);
                Ok(Value::B(handle.cancel(reason)))
            }
            "is_cancelled" => {
                expect_arity(method, &args, 0, span)?;
                Ok(Value::B(handle.is_cancelled()))
            }
            _ => Err(unknown_method("task", method, span)),
        },
        Value::CancellationToken(tok) => match method {
            "cancel" => {
                if args.len() > 1 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "cancel() takes 0 or 1 reason argument",
                        span,
                    ));
                }
                let reason = args.first().map(Value::format_display);
                tok.cancel(reason);
                Ok(Value::Void)
            }
            "is_cancelled" => {
                expect_arity(method, &args, 0, span)?;
                Ok(Value::B(tok.is_cancelled()))
            }
            "reason" => {
                expect_arity(method, &args, 0, span)?;
                Ok(tok.reason().map(Value::S).unwrap_or(Value::Null))
            }
            "throw_if_cancelled" => {
                expect_arity(method, &args, 0, span)?;
                tok.throw_if_cancelled(span)?;
                Ok(Value::Void)
            }
            "sleep_ms" => {
                expect_arity(method, &args, 1, span)?;
                let ms = expect_ig(&args[0], span)?;
                if ms < 0 {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        "sleep_ms() duration must be non-negative",
                        span,
                    ));
                }
                Ok(Value::B(tok.sleep_ms(ms as u64)))
            }
            _ => Err(unknown_method("cancellation_token", method, span)),
        },
        Value::MutexObj(m) => match method {
            "get" => {
                expect_arity(method, &args, 0, span)?;
                Ok(m.lock().unwrap().to_value())
            }
            "set" => {
                expect_arity(method, &args, 1, span)?;
                let sv = SyncValue::from_value(&args[0], span)?;
                *m.lock().unwrap() = sv;
                Ok(Value::Void)
            }
            _ => Err(unknown_method("mutex", method, span)),
        },
        Value::AtomicObj(a) => match method {
            "load" => {
                expect_arity(method, &args, 0, span)?;
                Ok(Value::Ig(a.load(Ordering::SeqCst)))
            }
            "store" => {
                expect_arity(method, &args, 1, span)?;
                let v = expect_ig(&args[0], span)?;
                a.store(v, Ordering::SeqCst);
                Ok(Value::Void)
            }
            "fetch_add" => {
                expect_arity(method, &args, 1, span)?;
                let v = expect_ig(&args[0], span)?;
                Ok(Value::Ig(a.fetch_add(v, Ordering::SeqCst)))
            }
            _ => Err(unknown_method("atomic", method, span)),
        },
        Value::SemaphoreObj(s) => match method {
            "acquire" => {
                expect_arity(method, &args, 0, span)?;
                s.acquire();
                Ok(Value::Void)
            }
            "release" => {
                expect_arity(method, &args, 0, span)?;
                s.release();
                Ok(Value::Void)
            }
            _ => Err(unknown_method("semaphore", method, span)),
        },
        other => Err(unknown_method(other.type_name(), method, span)),
    }
}

impl<'a, W: Write> Interpreter<'a, W> {
    fn eval_take_clauses(
        &mut self,
        body_expr: &Expr,
        clauses: &[(String, Expr)],
        filter: Option<&Expr>,
        env: &Rc<RefCell<Env>>,
        out: &mut Vec<Value>,
    ) -> Result<(), RuntimeError> {
        if clauses.is_empty() {
            if let Some(f_expr) = filter {
                let keep = self.eval_expr(f_expr, env)?;
                if !expect_bool(&keep, Some(f_expr.span))? {
                    return Ok(());
                }
            }
            out.push(self.eval_expr(body_expr, env)?);
            return Ok(());
        }

        let (ref var, ref iter_expr) = clauses[0];
        let items = self.eval_iterable(iter_expr, env)?;
        let prev = env.borrow().vars.get(var).cloned();
        for item in items {
            env.borrow_mut().vars.insert(
                var.clone(),
                Binding {
                    value: item,
                    static_type: None,
                },
            );
            self.eval_take_clauses(body_expr, &clauses[1..], filter, env, out)?;
        }
        if let Some(old) = prev {
            env.borrow_mut().vars.insert(var.clone(), old);
        } else {
            env.borrow_mut().vars.remove(var);
        }
        Ok(())
    }

    fn try_prepare_tail_call(
        &mut self,
        callee: &Expr,
        args: &[CallArg],
        env: &Rc<RefCell<Env>>,
        span: Span,
    ) -> Result<Option<ControlFlow>, RuntimeError> {
        let ExprKind::Ident(name) = &callee.kind else {
            return Ok(None);
        };
        let Some(callee_val) = env.borrow().get_var(name) else {
            return Ok(None);
        };
        match callee_val {
            Value::Function(f) if !f.is_async => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push((a.name.clone(), self.eval_expr(&a.value, env)?, a.value.span));
                }
                let bound = bind_evaluated_args(&f, &vals, span)?;
                Ok(Some(ControlFlow::TailCall {
                    func: f,
                    bound,
                    span,
                }))
            }
            Value::Overloaded(list) => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push((a.name.clone(), self.eval_expr(&a.value, env)?, a.value.span));
                }
                let chosen = select_overload_ast(&list, &vals, Some(span))?;
                if chosen.is_async {
                    return Ok(None);
                }
                let bound = bind_evaluated_args(&chosen, &vals, span)?;
                Ok(Some(ControlFlow::TailCall {
                    func: chosen,
                    bound,
                    span,
                }))
            }
            _ => Ok(None),
        }
    }

    fn resolve_active_type(&self, ty: &TypeExpr) -> TypeExpr {
        if self.type_subst_stack.is_empty() {
            return ty.clone();
        }
        let mut combined = HashMap::new();
        for frame in &self.type_subst_stack {
            combined.extend(frame.clone());
        }
        ty.substitute(&combined)
    }

    fn instantiate_class(
        &mut self,
        class_def: &Rc<ClassDef>,
        args: &[CallArg],
        caller_env: &Rc<RefCell<Env>>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let mut arg_vals = Vec::with_capacity(args.len());
        for a in args {
            arg_vals.push((
                a.name.clone(),
                self.eval_expr(&a.value, caller_env)?,
                a.value.span,
            ));
        }
        self.instantiate_class_named(class_def, Vec::new(), arg_vals, span)
    }

    fn instantiate_class_values(
        &mut self,
        class_def: &Rc<ClassDef>,
        arg_vals: Vec<Value>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let wrapped = arg_vals.into_iter().map(|v| (None, v, span)).collect();
        self.instantiate_class_named(class_def, Vec::new(), wrapped, span)
    }

    fn instantiate_class_named(
        &mut self,
        class_def: &Rc<ClassDef>,
        explicit_type_args: Vec<TypeExpr>,
        args: Vec<(Option<String>, Value, Span)>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        if class_def.is_abstract {
            return Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("cannot instantiate abstract class '{}'", class_def.name),
                Some(span),
            ));
        }

        if class_def.base_error_kind.is_some() && !class_def.methods.contains_key("init") {
            let msg = args
                .first()
                .map(|(_, v, _)| v.format_display())
                .unwrap_or_else(|| class_def.name.clone());
            let kind = class_def
                .base_error_kind
                .clone()
                .unwrap_or(RuntimeErrorKind::Error);
            return Ok(Value::Error(Box::new(RuntimeError::with_custom(
                kind,
                class_def.name.clone(),
                class_def.hierarchy.clone(),
                msg,
                Some(span),
            ))));
        }

        let mut resolved_explicit_args = explicit_type_args;
        let mut type_map = HashMap::new();
        if resolved_explicit_args.is_empty() && !class_def.type_params.is_empty() {
            if let Some(inits) = class_def.overloads.get("init") {
                if let Some(init_fn) = inits.first() {
                    let mut pseudo_bound: Vec<Option<Value>> = vec![None; init_fn.params.len()];
                    let offset = if init_fn.params.first().is_some_and(|p| p.name == "self") {
                        1
                    } else {
                        0
                    };
                    let mut pos = offset;
                    for (aname, aval, _) in &args {
                        if let Some(ref name) = aname {
                            if let Some(idx) = init_fn.params.iter().position(|p| p.name == *name) {
                                pseudo_bound[idx] = Some(aval.clone());
                            }
                        } else if pos < pseudo_bound.len() {
                            pseudo_bound[pos] = Some(aval.clone());
                            pos += 1;
                        }
                    }
                    let inferred = infer_runtime_type_params_bound(
                        &class_def.type_params,
                        &init_fn.params,
                        &pseudo_bound,
                    );
                    for tp in &class_def.type_params {
                        if let Some(ty) = inferred.get(tp) {
                            resolved_explicit_args.push(ty.clone());
                        }
                    }
                }
            }
        }
        for (tp, targ) in class_def
            .type_params
            .iter()
            .zip(resolved_explicit_args.iter())
        {
            type_map.insert(tp.clone(), targ.clone());
        }
        let pushed_subst = if !type_map.is_empty() {
            self.type_subst_stack.push(type_map);
            true
        } else {
            false
        };

        let mut fields = HashMap::new();
        for (fname, def_expr, vis, type_ann) in &class_def.field_defaults {
            let val = if let Some(expr) = def_expr {
                match self.eval_expr(expr, &class_def.def_env) {
                    Ok(v) => v,
                    Err(e) => {
                        if pushed_subst {
                            self.type_subst_stack.pop();
                        }
                        return Err(e);
                    }
                }
            } else {
                Value::Null
            };
            let resolved_ann = type_ann.as_ref().map(|t| self.resolve_active_type(t));
            if let Some(ref ty) = resolved_ann {
                if !matches!(val, Value::Null) {
                    if let Err(e) = ensure_runtime_type(ty, &val, Some(span)) {
                        if pushed_subst {
                            self.type_subst_stack.pop();
                        }
                        return Err(e);
                    }
                }
            }
            fields.insert(
                fname.clone(),
                FieldSlot {
                    value: val,
                    visibility: *vis,
                    type_ann: resolved_ann,
                    declaring_class: class_def.name.clone(),
                },
            );
        }

        let inst = Rc::new(RefCell::new(InstanceObj {
            class_def: Rc::clone(class_def),
            type_args: resolved_explicit_args,
            fields,
            initialized: false,
            dropped: false,
        }));

        if let Some(inits) = class_def.overloads.get("init") {
            let mut full_args = Vec::with_capacity(args.len() + 1);
            full_args.push((None, Value::Instance(Rc::clone(&inst)), span));
            full_args.extend(args);
            let chosen = if inits.len() == 1 {
                Rc::clone(&inits[0])
            } else {
                let raw_vals: Vec<(Option<String>, Value)> = full_args
                    .iter()
                    .map(|(n, v, _)| (n.clone(), v.clone()))
                    .collect();
                match select_overload_common(inits, &raw_vals, Some(span)) {
                    Ok(c) => c,
                    Err(e) => {
                        if pushed_subst {
                            self.type_subst_stack.pop();
                        }
                        return Err(e);
                    }
                }
            };
            let bound = match bind_evaluated_args(&chosen, &full_args, span) {
                Ok(b) => b,
                Err(e) => {
                    if pushed_subst {
                        self.type_subst_stack.pop();
                    }
                    return Err(e);
                }
            };
            let ret = self.exec_user_fn_bound_sync(&chosen, bound, span);
            if pushed_subst {
                self.type_subst_stack.pop();
            }
            let ret = ret?;
            if !matches!(ret, Value::Void) {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    format!(
                        "constructor '{}.init' cannot return a value",
                        class_def.name
                    ),
                    Some(span),
                ));
            }
        } else {
            if pushed_subst {
                self.type_subst_stack.pop();
            }
            if !args.is_empty() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    format!(
                        "'{}' takes no constructor arguments, got {}",
                        class_def.name,
                        args.len()
                    ),
                    Some(span),
                ));
            }
        }

        inst.borrow_mut().initialized = true;
        Ok(Value::Instance(inst))
    }

    fn current_owner_class(&self) -> Option<&str> {
        self.owner_class_stack.last().map(String::as_str)
    }

    fn is_subclass_name(&self, sub_name: &str, sup_name: &str) -> bool {
        if sub_name == sup_name {
            return true;
        }
        if let Some(cd) = self.known_classes.get(sub_name) {
            return cd.hierarchy.iter().any(|h| h == sup_name);
        }
        false
    }

    fn can_access_member(&self, vis: &Visibility, declaring_class: &str) -> bool {
        match vis {
            Visibility::Public => true,
            Visibility::Private => self.current_owner_class() == Some(declaring_class),
            Visibility::Protected => match self.current_owner_class() {
                Some(caller) => self.is_subclass_name(caller, declaring_class),
                None => false,
            },
        }
    }

    fn check_member_access(
        &self,
        vis: &Visibility,
        declaring_class: &str,
        member: &str,
        span: Span,
    ) -> Result<(), RuntimeError> {
        if self.can_access_member(vis, declaring_class) {
            return Ok(());
        }
        let kind = match vis {
            Visibility::Private => "private",
            Visibility::Protected => "protected",
            Visibility::Public => "public",
        };
        Err(RuntimeError::new(
            RuntimeErrorKind::RuntimeError,
            format!(
                "cannot access {} member '{}.{}'",
                kind, declaring_class, member
            ),
            Some(span),
        ))
    }

    fn lookup_class_member_attr(
        cd: &Rc<ClassDef>,
        field: &str,
    ) -> Option<(Rc<ClassDef>, FieldSlot)> {
        if let Some(slot) = cd.class_attrs.borrow().get(field) {
            return Some((Rc::clone(cd), slot.clone()));
        }
        if let Some(ref parent) = cd.parent_class {
            return Self::lookup_class_member_attr(parent, field);
        }
        None
    }

    fn get_object_attr(
        &mut self,
        tv: Value,
        field: &str,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        match tv {
            Value::Instance(ref inst) => {
                if inst.borrow().dropped {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::MemoryError,
                        "use-after-free on dropped instance",
                        Some(span),
                    ));
                }
                let (cd, inst_slot, prop_def, method_match) = {
                    let ib = inst.borrow();
                    let cd = Rc::clone(&ib.class_def);
                    let inst_slot = ib.fields.get(field).cloned();
                    let prop_def = cd.properties.get(field).cloned();
                    let method_match = cd
                        .methods
                        .get(field)
                        .cloned()
                        .map(|m| (m, cd.method_meta.get(field).cloned()));
                    (cd, inst_slot, prop_def, method_match)
                };

                if let Some(ref prop) = prop_def {
                    self.check_member_access(&prop.visibility, &prop.declaring_class, field, span)?;
                    if let Some(ref getter) = prop.getter {
                        return self.call_user_fn_values(getter, vec![tv], span);
                    }
                }

                if let Some(slot) = inst_slot {
                    self.check_member_access(&slot.visibility, &slot.declaring_class, field, span)?;
                    return Ok(slot.value);
                }

                if let Some((_, slot)) = Self::lookup_class_member_attr(&cd, field) {
                    self.check_member_access(&slot.visibility, &slot.declaring_class, field, span)?;
                    return Ok(slot.value);
                }

                if let Some((func, meta_opt)) = method_match {
                    let meta = meta_opt.unwrap_or(MethodMeta {
                        visibility: Visibility::Public,
                        is_static: false,
                        is_classmethod: false,
                        is_final: false,
                        is_abstract: false,
                        declaring_class: cd.name.clone(),
                    });
                    self.check_member_access(&meta.visibility, &meta.declaring_class, field, span)?;
                    let receiver = if meta.is_static {
                        None
                    } else if meta.is_classmethod {
                        Some(Box::new(Value::Class(cd)))
                    } else {
                        Some(Box::new(tv))
                    };
                    return Ok(Value::BoundMethod(Rc::new(BoundMethodDef {
                        receiver,
                        func,
                    })));
                }

                if let Some(nested) = cd.nested_classes.get(field) {
                    return Ok(Value::Class(Rc::clone(nested)));
                }

                Err(RuntimeError::new(
                    RuntimeErrorKind::NameError,
                    format!("object of class '{}' has no attribute '{}'", cd.name, field),
                    Some(span),
                ))
            }
            Value::Class(cd) => {
                if let Some((_, slot)) = Self::lookup_class_member_attr(&cd, field) {
                    self.check_member_access(&slot.visibility, &slot.declaring_class, field, span)?;
                    return Ok(slot.value);
                }
                if let Some(nested) = cd.nested_classes.get(field) {
                    return Ok(Value::Class(Rc::clone(nested)));
                }
                if let Some(func) = cd.methods.get(field) {
                    let meta = cd.method_meta.get(field).cloned().unwrap_or(MethodMeta {
                        visibility: Visibility::Public,
                        is_static: false,
                        is_classmethod: false,
                        is_final: false,
                        is_abstract: false,
                        declaring_class: cd.name.clone(),
                    });
                    self.check_member_access(&meta.visibility, &meta.declaring_class, field, span)?;
                    let receiver = if meta.is_classmethod {
                        Some(Box::new(Value::Class(Rc::clone(&cd))))
                    } else {
                        None
                    };
                    return Ok(Value::BoundMethod(Rc::new(BoundMethodDef {
                        receiver,
                        func: Rc::clone(func),
                    })));
                }
                Err(RuntimeError::new(
                    RuntimeErrorKind::NameError,
                    format!("class '{}' has no attribute '{}'", cd.name, field),
                    Some(span),
                ))
            }
            Value::Cx(re, im) => match field {
                "real" => Ok(Value::F(re)),
                "imag" => Ok(Value::F(im)),
                _ => Err(RuntimeError::new(
                    RuntimeErrorKind::NameError,
                    format!("type 'cx' has no field '{}'", field),
                    Some(span),
                )),
            },
            Value::Error(ref err) => {
                if field == "message" {
                    return Ok(Value::S(err.message.clone()));
                }
                if field == "type" {
                    return Ok(Value::S(err.display_kind()));
                }
                if field == "cause" {
                    return match &err.cause {
                        Some(c) => Ok(Value::Error(c.clone())),
                        None => Ok(Value::Null),
                    };
                }
                if let Some(ref custom) = err.custom {
                    if let Some(v) = custom.fields.get(field) {
                        return Ok(v.to_value());
                    }
                }
                Err(RuntimeError::new(
                    RuntimeErrorKind::NameError,
                    format!("error has no field '{}'", field),
                    Some(span),
                ))
            }
            Value::Module(m) => m.exports.get(field).cloned().ok_or_else(|| {
                RuntimeError::new(
                    RuntimeErrorKind::NameError,
                    format!("module '{}' has no attribute '{}'", m.name, field),
                    Some(span),
                )
            }),
            Value::EnumDef(ed) => {
                if let Some(&idx) = ed.variant_map.get(field) {
                    let meta = &ed.variants[idx];
                    if meta.field_names.is_empty() {
                        Ok(Value::EnumVariant(Rc::new(EnumVariantVal {
                            enum_def: Rc::clone(&ed),
                            variant: meta.name.clone(),
                            tag_index: meta.tag_index,
                            value: meta.explicit_value.clone(),
                            fields: Vec::new(),
                            field_names: Vec::new(),
                        })))
                    } else {
                        Ok(Value::EnumCtor(Rc::new(EnumCtorVal {
                            enum_def: Rc::clone(&ed),
                            variant: meta.name.clone(),
                            tag_index: meta.tag_index,
                        })))
                    }
                } else if let Some(m) = ed.methods.get(field) {
                    Ok(Value::BoundMethod(Rc::new(BoundMethodDef {
                        receiver: None,
                        func: Rc::clone(m),
                    })))
                } else {
                    Err(RuntimeError::new(
                        RuntimeErrorKind::NameError,
                        format!("enum '{}' has no variant '{}'", ed.name, field),
                        Some(span),
                    ))
                }
            }
            Value::EnumVariant(ev) => match field {
                "name" => Ok(Value::S(ev.variant.clone())),
                "tag" | "ordinal" => Ok(Value::Ig(ev.tag_index as i64)),
                "value" => Ok(ev
                    .value
                    .clone()
                    .unwrap_or_else(|| Value::Ig(ev.tag_index as i64))),
                "fields" => Ok(Value::Tuple(ev.fields.clone())),
                _ => {
                    for (fname_opt, val) in ev.field_names.iter().zip(ev.fields.iter()) {
                        if fname_opt.as_deref() == Some(field) {
                            return Ok(val.clone());
                        }
                    }
                    if let Some(m) = ev.enum_def.methods.get(field) {
                        Ok(Value::BoundMethod(Rc::new(BoundMethodDef {
                            receiver: Some(Box::new(Value::EnumVariant(Rc::clone(&ev)))),
                            func: Rc::clone(m),
                        })))
                    } else {
                        Err(RuntimeError::new(
                            RuntimeErrorKind::NameError,
                            format!(
                                "enum variant '{}.{}' has no attribute '{}'",
                                ev.enum_def.name, ev.variant, field
                            ),
                            Some(span),
                        ))
                    }
                }
            },
            other => Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("cannot access field '{}' on '{}'", field, other.type_name()),
                Some(span),
            )),
        }
    }

    fn set_object_attr(
        &mut self,
        tv: Value,
        field: &str,
        visibility: Option<Visibility>,
        type_ann: Option<&TypeExpr>,
        val: Value,
        span: Span,
    ) -> Result<(), RuntimeError> {
        match tv {
            Value::Instance(ref inst) => {
                if inst.borrow().dropped {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::MemoryError,
                        "use-after-free on dropped instance",
                        Some(span),
                    ));
                }
                let (cd, initialized, prop_def, existing_slot) = {
                    let ib = inst.borrow();
                    (
                        Rc::clone(&ib.class_def),
                        ib.initialized,
                        ib.class_def.properties.get(field).cloned(),
                        ib.fields.get(field).cloned(),
                    )
                };

                if cd.is_frozen && initialized {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!(
                            "cannot modify field '{}' on frozen class '{}'",
                            field, cd.name
                        ),
                        Some(span),
                    ));
                }

                if let Some(prop) = prop_def {
                    self.check_member_access(&prop.visibility, &prop.declaring_class, field, span)?;
                    if let Some(setter) = prop.setter {
                        let _ = self.call_user_fn_values(&setter, vec![tv, val], span)?;
                        return Ok(());
                    }
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!(
                            "cannot assign to read-only property '{}.{}'",
                            cd.name, field
                        ),
                        Some(span),
                    ));
                }

                let resolved_type_ann = type_ann.map(|t| self.resolve_active_type(t));
                if let Some(ref slot) = existing_slot {
                    self.check_member_access(&slot.visibility, &slot.declaring_class, field, span)?;
                    if let Some(ty) = resolved_type_ann.as_ref().or(slot.type_ann.as_ref()) {
                        ensure_runtime_type(ty, &val, Some(span))?;
                    }
                } else if let Some(ref ty) = resolved_type_ann {
                    ensure_runtime_type(ty, &val, Some(span))?;
                }

                let mut ib = inst.borrow_mut();
                let declaring_class = self.current_owner_class().unwrap_or(&cd.name).to_string();
                let final_vis = existing_slot
                    .as_ref()
                    .map(|s| s.visibility)
                    .or(visibility)
                    .unwrap_or(Visibility::Public);
                let final_type =
                    resolved_type_ann.or_else(|| existing_slot.and_then(|s| s.type_ann));
                ib.fields.insert(
                    field.to_string(),
                    FieldSlot {
                        value: val,
                        visibility: final_vis,
                        type_ann: final_type,
                        declaring_class,
                    },
                );
                Ok(())
            }
            Value::Class(cd) => {
                let existing = cd.class_attrs.borrow().get(field).cloned();
                if let Some(ref slot) = existing {
                    self.check_member_access(&slot.visibility, &slot.declaring_class, field, span)?;
                    if let Some(ty) = type_ann.or(slot.type_ann.as_ref()) {
                        ensure_runtime_type(ty, &val, Some(span))?;
                    }
                } else if let Some(ty) = type_ann {
                    ensure_runtime_type(ty, &val, Some(span))?;
                }
                let final_vis = existing
                    .as_ref()
                    .map(|s| s.visibility)
                    .or(visibility)
                    .unwrap_or(Visibility::Public);
                let final_type = type_ann
                    .cloned()
                    .or_else(|| existing.and_then(|s| s.type_ann));
                cd.class_attrs.borrow_mut().insert(
                    field.to_string(),
                    FieldSlot {
                        value: val,
                        visibility: final_vis,
                        type_ann: final_type,
                        declaring_class: cd.name.clone(),
                    },
                );
                Ok(())
            }
            other => Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("cannot set field '{}' on '{}'", field, other.type_name()),
                Some(span),
            )),
        }
    }

    fn del_object_attr(&self, tv: &Value, field: &str, span: Span) -> Result<(), RuntimeError> {
        match tv {
            Value::Instance(inst) => {
                let cd = Rc::clone(&inst.borrow().class_def);
                if cd.is_frozen && inst.borrow().initialized {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::TypeError,
                        format!(
                            "cannot delete field '{}' on frozen class '{}'",
                            field, cd.name
                        ),
                        Some(span),
                    ));
                }
                let slot = inst.borrow().fields.get(field).cloned();
                let Some(slot) = slot else {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::NameError,
                        format!("object of class '{}' has no attribute '{}'", cd.name, field),
                        Some(span),
                    ));
                };
                self.check_member_access(&slot.visibility, &slot.declaring_class, field, span)?;
                inst.borrow_mut().fields.remove(field);
                Ok(())
            }
            other => Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("delattr() not supported for '{}'", other.type_name()),
                Some(span),
            )),
        }
    }

    fn has_object_attr(&self, tv: &Value, field: &str, _span: Span) -> Result<bool, RuntimeError> {
        match tv {
            Value::Instance(inst) => {
                let ib = inst.borrow();
                if let Some(prop) = ib.class_def.properties.get(field) {
                    return Ok(self.can_access_member(&prop.visibility, &prop.declaring_class));
                }
                if let Some(slot) = ib.fields.get(field) {
                    return Ok(self.can_access_member(&slot.visibility, &slot.declaring_class));
                }
                if let Some((_, slot)) = Self::lookup_class_member_attr(&ib.class_def, field) {
                    return Ok(self.can_access_member(&slot.visibility, &slot.declaring_class));
                }
                if ib.class_def.methods.contains_key(field) {
                    let meta = ib.class_def.method_meta.get(field);
                    if let Some(m) = meta {
                        return Ok(self.can_access_member(&m.visibility, &m.declaring_class));
                    }
                    return Ok(true);
                }
                Ok(ib.class_def.nested_classes.contains_key(field))
            }
            Value::Class(cd) => {
                if let Some((_, slot)) = Self::lookup_class_member_attr(cd, field) {
                    return Ok(self.can_access_member(&slot.visibility, &slot.declaring_class));
                }
                if cd.methods.contains_key(field) {
                    if let Some(m) = cd.method_meta.get(field) {
                        return Ok(self.can_access_member(&m.visibility, &m.declaring_class));
                    }
                    return Ok(true);
                }
                Ok(cd.nested_classes.contains_key(field))
            }
            Value::Error(err) => {
                if matches!(field, "message" | "type" | "cause") {
                    return Ok(true);
                }
                Ok(err
                    .custom
                    .as_ref()
                    .map(|c| c.fields.contains_key(field))
                    .unwrap_or(false))
            }
            Value::Module(m) => Ok(m.exports.contains_key(field)),
            _ => Ok(false),
        }
    }

    fn dir_object(&self, tv: &Value, _span: Span) -> Result<Value, RuntimeError> {
        let mut names = std::collections::BTreeSet::new();
        match tv {
            Value::Instance(inst) => {
                let ib = inst.borrow();
                for (k, slot) in &ib.fields {
                    if self.can_access_member(&slot.visibility, &slot.declaring_class) {
                        names.insert(k.clone());
                    }
                }
                let mut cur = Some(Rc::clone(&ib.class_def));
                while let Some(cd) = cur {
                    for (k, slot) in cd.class_attrs.borrow().iter() {
                        if self.can_access_member(&slot.visibility, &slot.declaring_class) {
                            names.insert(k.clone());
                        }
                    }
                    for (k, prop) in &cd.properties {
                        if self.can_access_member(&prop.visibility, &prop.declaring_class) {
                            names.insert(k.clone());
                        }
                    }
                    for k in cd.methods.keys() {
                        if let Some(m) = cd.method_meta.get(k) {
                            if self.can_access_member(&m.visibility, &m.declaring_class) {
                                names.insert(k.clone());
                            }
                        } else {
                            names.insert(k.clone());
                        }
                    }
                    for k in cd.nested_classes.keys() {
                        names.insert(k.clone());
                    }
                    cur = cd.parent_class.clone();
                }
            }
            Value::Class(cd) => {
                let mut cur = Some(Rc::clone(cd));
                while let Some(c) = cur {
                    for (k, slot) in c.class_attrs.borrow().iter() {
                        if self.can_access_member(&slot.visibility, &slot.declaring_class) {
                            names.insert(k.clone());
                        }
                    }
                    for k in c.methods.keys() {
                        if let Some(m) = c.method_meta.get(k) {
                            if self.can_access_member(&m.visibility, &m.declaring_class) {
                                names.insert(k.clone());
                            }
                        } else {
                            names.insert(k.clone());
                        }
                    }
                    for k in c.nested_classes.keys() {
                        names.insert(k.clone());
                    }
                    cur = c.parent_class.clone();
                }
            }
            Value::Module(m) => {
                for k in m.exports.keys() {
                    names.insert(k.clone());
                }
            }
            Value::Error(_) => {
                names.insert("message".to_string());
                names.insert("type".to_string());
                names.insert("cause".to_string());
            }
            _ => {}
        }
        let items: Vec<Value> = names.into_iter().map(Value::S).collect();
        Ok(Value::List(Rc::new(RefCell::new(items))))
    }

    fn eval_super_method_call(
        &mut self,
        method: &str,
        args: &[CallArg],
        env: &Rc<RefCell<Env>>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let receiver = env
            .borrow()
            .get_var("self")
            .or_else(|| env.borrow().get_var("cls"))
            .ok_or_else(|| {
                RuntimeError::new(
                    RuntimeErrorKind::NameError,
                    "'super' can only be used inside a method",
                    Some(span),
                )
            })?;

        let receiver_cd = match &receiver {
            Value::Instance(inst) => Rc::clone(&inst.borrow().class_def),
            Value::Class(cd) => Rc::clone(cd),
            other => {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    format!("invalid 'super' receiver '{}'", other.type_name()),
                    Some(span),
                ))
            }
        };

        let owner_name = self
            .current_owner_class()
            .unwrap_or(&receiver_cd.name)
            .to_string();

        // Find the ClassDef for the currently executing method's owner class.
        let mut owner_cd = None;
        let mut walk = Some(Rc::clone(&receiver_cd));
        while let Some(c) = walk {
            if c.name == owner_name {
                owner_cd = Some(Rc::clone(&c));
                break;
            }
            walk = c.parent_class.clone();
        }
        let owner_cd = owner_cd
            .or_else(|| self.known_classes.get(&owner_name).cloned())
            .unwrap_or(receiver_cd);

        let mut evaled = Vec::with_capacity(args.len());
        for a in args {
            evaled.push((a.name.clone(), self.eval_expr(&a.value, env)?, a.value.span));
        }

        // Support `super.init(msg)` when subclassing a built-in Error type.
        if owner_cd.parent_class.is_none() {
            if let Some(ref pname) = owner_cd.parent_name {
                if RuntimeErrorKind::from_name(pname).is_some() && method == "init" {
                    let msg = evaled
                        .first()
                        .map(|(_, v, _)| v.clone())
                        .unwrap_or_else(|| Value::S(owner_cd.name.clone()));
                    if let Value::Instance(ref inst) = receiver {
                        inst.borrow_mut().fields.insert(
                            "message".to_string(),
                            FieldSlot {
                                value: msg,
                                visibility: Visibility::Public,
                                type_ann: Some(TypeExpr::S),
                                declaring_class: owner_cd.name.clone(),
                            },
                        );
                    }
                    return Ok(Value::Void);
                }
            }
        }

        let parent_cd = owner_cd.parent_class.clone().ok_or_else(|| {
            RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!("class '{}' has no parent class for 'super'", owner_cd.name),
                Some(span),
            )
        })?;

        let meta = parent_cd.method_meta.get(method).cloned();
        let Some(func) = parent_cd.methods.get(method).cloned() else {
            return Err(RuntimeError::new(
                RuntimeErrorKind::NameError,
                format!(
                    "parent class '{}' has no method '{}'",
                    parent_cd.name, method
                ),
                Some(span),
            ));
        };

        if meta.as_ref().map(|m| m.is_abstract).unwrap_or(false) {
            return Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!(
                    "cannot call abstract method '{}.{}' via super",
                    parent_cd.name, method
                ),
                Some(span),
            ));
        }

        let is_static = meta.as_ref().map(|m| m.is_static).unwrap_or(false);
        let is_classmethod = meta.as_ref().map(|m| m.is_classmethod).unwrap_or(false);
        let full_args = if is_static {
            evaled
        } else if is_classmethod {
            let mut v = Vec::with_capacity(evaled.len() + 1);
            let cls_val = match &receiver {
                Value::Instance(inst) => Value::Class(Rc::clone(&inst.borrow().class_def)),
                other => other.clone(),
            };
            v.push((None, cls_val, span));
            v.extend(evaled);
            v
        } else {
            let mut v = Vec::with_capacity(evaled.len() + 1);
            v.push((None, receiver, span));
            v.extend(evaled);
            v
        };

        let bound = bind_evaluated_args(&func, &full_args, span)?;
        self.exec_user_fn_bound_sync(&func, bound, span)
    }

    fn check_isinstance(&self, obj: &Value, ty: &Value, span: Span) -> Result<bool, RuntimeError> {
        match ty {
            Value::Tuple(items) => {
                for item in items {
                    if self.check_isinstance(obj, item, span)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Value::Class(cd) => match obj {
                Value::Instance(inst) => {
                    let ib = inst.borrow();
                    Ok(ib.class_def.hierarchy.iter().any(|h| h == &cd.name))
                }
                Value::Error(err) => Ok(err.matches_handler(&cd.name)),
                _ => Ok(false),
            },
            Value::EnumDef(ed) => match obj {
                Value::EnumVariant(ev) => Ok(ev.enum_def.name == ed.name),
                _ => Ok(false),
            },
            Value::Interface(iface) => match obj {
                Value::Instance(inst) => Ok(inst
                    .borrow()
                    .class_def
                    .interfaces
                    .iter()
                    .any(|i| i == &iface.name)),
                _ => Ok(false),
            },
            Value::S(name) => match obj {
                Value::Instance(inst) => {
                    let ib = inst.borrow();
                    Ok(ib.class_def.hierarchy.iter().any(|h| h == name)
                        || ib.class_def.interfaces.iter().any(|i| i == name))
                }
                Value::EnumVariant(ev) => Ok(ev.enum_def.name == *name),
                Value::Error(err) => Ok(err.matches_handler(name)),
                other => Ok(other.type_name() == name),
            },
            other => Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!(
                    "isinstance() second argument must be a class, interface, or tuple, got '{}'",
                    other.type_name()
                ),
                Some(span),
            )),
        }
    }

    fn check_issubclass(&self, sub: &Value, sup: &Value, span: Span) -> Result<bool, RuntimeError> {
        let sub_cd = match sub {
            Value::Class(cd) => Rc::clone(cd),
            Value::S(name) => self.known_classes.get(name).cloned().ok_or_else(|| {
                RuntimeError::new(
                    RuntimeErrorKind::NameError,
                    format!("unknown class '{}'", name),
                    Some(span),
                )
            })?,
            other => {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    format!(
                        "issubclass() first argument must be a class, got '{}'",
                        other.type_name()
                    ),
                    Some(span),
                ))
            }
        };
        match sup {
            Value::Tuple(items) => {
                for item in items {
                    if self.check_issubclass(sub, item, span)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Value::Class(sup_cd) => Ok(sub_cd.hierarchy.iter().any(|h| h == &sup_cd.name)),
            Value::Interface(iface) => Ok(sub_cd.interfaces.iter().any(|i| i == &iface.name)),
            Value::S(name) => Ok(sub_cd.hierarchy.iter().any(|h| h == name)
                || sub_cd.interfaces.iter().any(|i| i == name)),
            other => Err(RuntimeError::new(
                RuntimeErrorKind::TypeError,
                format!(
                    "issubclass() second argument must be a class or interface, got '{}'",
                    other.type_name()
                ),
                Some(span),
            )),
        }
    }

    fn display_value(&mut self, v: &Value, span: Option<Span>) -> Result<String, RuntimeError> {
        match v {
            Value::Instance(inst) => {
                let method = {
                    let ib = inst.borrow();
                    ib.class_def
                        .methods
                        .get("str")
                        .or_else(|| ib.class_def.methods.get("repr"))
                        .cloned()
                };
                if let Some(m) = method {
                    let sp = span.unwrap_or_else(|| Span::new(0, 0));
                    let res = self.call_user_fn_values(&m, vec![v.clone()], sp)?;
                    return match res {
                        Value::S(s) => Ok(s),
                        other => Ok(other.format_display()),
                    };
                }
                Ok(v.format_display())
            }
            Value::List(items) => {
                let vals = items.borrow().clone();
                let mut parts = Vec::with_capacity(vals.len());
                for item in &vals {
                    parts.push(self.repr_value(item, span)?);
                }
                Ok(format!("[{}]", parts.join(", ")))
            }
            Value::Tuple(vals) => {
                let mut parts = Vec::with_capacity(vals.len());
                for item in vals {
                    parts.push(self.repr_value(item, span)?);
                }
                if vals.len() == 1 {
                    Ok(format!("({},)", parts[0]))
                } else {
                    Ok(format!("({})", parts.join(", ")))
                }
            }
            Value::Set(items) => {
                let vals = items.borrow().clone();
                if vals.is_empty() {
                    Ok("set()".to_string())
                } else {
                    let mut parts = Vec::with_capacity(vals.len());
                    for item in &vals {
                        parts.push(self.repr_value(item, span)?);
                    }
                    Ok(format!("{{{}}}", parts.join(", ")))
                }
            }
            Value::Map(pairs) => {
                let entries = pairs.borrow().clone();
                let mut parts = Vec::with_capacity(entries.len());
                for (k, val) in &entries {
                    let ks = self.repr_value(k, span)?;
                    let vs = self.repr_value(val, span)?;
                    parts.push(format!("{}: {}", ks, vs));
                }
                Ok(format!("{{{}}}", parts.join(", ")))
            }
            _ => Ok(v.format_display()),
        }
    }

    fn repr_value(&mut self, v: &Value, span: Option<Span>) -> Result<String, RuntimeError> {
        if let Value::Instance(inst) = v {
            let method = {
                let ib = inst.borrow();
                ib.class_def
                    .methods
                    .get("repr")
                    .or_else(|| ib.class_def.methods.get("str"))
                    .cloned()
            };
            if let Some(m) = method {
                let sp = span.unwrap_or_else(|| Span::new(0, 0));
                let res = self.call_user_fn_values(&m, vec![v.clone()], sp)?;
                return match res {
                    Value::S(s) => Ok(s),
                    other => Ok(other.format_display()),
                };
            }
        }
        match v {
            Value::S(s) => Ok(format!("{:?}", s)),
            Value::C(ch) => Ok(format!("'{}'", ch)),
            other => self.display_value(other, span),
        }
    }

    fn values_equal(
        &mut self,
        a: &Value,
        b: &Value,
        span: Option<Span>,
    ) -> Result<bool, RuntimeError> {
        if let (Value::Instance(ia), Value::Instance(_)) = (a, b) {
            let eq_method = ia.borrow().class_def.methods.get("eq").cloned();
            if let Some(m) = eq_method {
                let sp = span.unwrap_or_else(|| Span::new(0, 0));
                let res = self.call_user_fn_values(&m, vec![a.clone(), b.clone()], sp)?;
                return expect_bool(&res, span);
            }
        }
        Ok(a.strict_eq(b))
    }

    fn values_cmp(
        &mut self,
        a: &Value,
        b: &Value,
        span: Option<Span>,
    ) -> Result<std::cmp::Ordering, RuntimeError> {
        if let (Value::Instance(ia), Value::Instance(_)) = (a, b) {
            let (lt_m, gt_m, eq_m) = {
                let ib = ia.borrow();
                (
                    ib.class_def.methods.get("lt").cloned(),
                    ib.class_def.methods.get("gt").cloned(),
                    ib.class_def.methods.get("eq").cloned(),
                )
            };
            let sp = span.unwrap_or_else(|| Span::new(0, 0));
            if let Some(m) = lt_m {
                let res = self.call_user_fn_values(&m, vec![a.clone(), b.clone()], sp)?;
                if expect_bool(&res, span)? {
                    return Ok(std::cmp::Ordering::Less);
                }
                if let Some(ref g) = gt_m {
                    let gres = self.call_user_fn_values(g, vec![a.clone(), b.clone()], sp)?;
                    if expect_bool(&gres, span)? {
                        return Ok(std::cmp::Ordering::Greater);
                    }
                } else {
                    let rres = self.call_user_fn_values(&m, vec![b.clone(), a.clone()], sp)?;
                    if expect_bool(&rres, span)? {
                        return Ok(std::cmp::Ordering::Greater);
                    }
                }
                if let Some(ref e) = eq_m {
                    let eres = self.call_user_fn_values(e, vec![a.clone(), b.clone()], sp)?;
                    if expect_bool(&eres, span)? {
                        return Ok(std::cmp::Ordering::Equal);
                    }
                }
                return Ok(std::cmp::Ordering::Equal);
            }
            if let Some(m) = gt_m {
                let res = self.call_user_fn_values(&m, vec![a.clone(), b.clone()], sp)?;
                if expect_bool(&res, span)? {
                    return Ok(std::cmp::Ordering::Greater);
                }
                let rres = self.call_user_fn_values(&m, vec![b.clone(), a.clone()], sp)?;
                if expect_bool(&rres, span)? {
                    return Ok(std::cmp::Ordering::Less);
                }
                return Ok(std::cmp::Ordering::Equal);
            }
        }
        cmp_values(a, b, span)
    }

    fn rt_set_insert(
        &mut self,
        set: &mut Vec<Value>,
        val: Value,
        span: Option<Span>,
    ) -> Result<bool, RuntimeError> {
        val.ensure_hashable(span)?;
        for existing in set.iter() {
            if self.values_equal(existing, &val, span)? {
                return Ok(false);
            }
        }
        set.push(val);
        Ok(true)
    }

    fn sort_values_rt(
        &mut self,
        items: &mut [Value],
        descending: bool,
        span: Option<Span>,
    ) -> Result<(), RuntimeError> {
        let len = items.len();
        for i in 1..len {
            let mut j = i;
            while j > 0 {
                let ord = self.values_cmp(&items[j], &items[j - 1], span)?;
                let swap = if descending { ord.is_gt() } else { ord.is_lt() };
                if swap {
                    items.swap(j, j - 1);
                    j -= 1;
                } else {
                    break;
                }
            }
        }
        Ok(())
    }

    fn hash_value_rt(&mut self, val: &Value, span: Span) -> Result<i64, RuntimeError> {
        val.ensure_hashable(Some(span))?;
        if let Value::Instance(inst) = val {
            let hash_m = inst.borrow().class_def.methods.get("hash").cloned();
            if let Some(m) = hash_m {
                let res = self.call_user_fn_values(&m, vec![val.clone()], span)?;
                return expect_ig(&res, Some(span));
            }
            return Ok(inst.as_ptr() as usize as i64);
        }
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        val.format_display().hash(&mut h);
        Ok(h.finish() as i64)
    }

    fn extract_items_or_gen(&mut self, v: &Value, span: Span) -> Result<Vec<Value>, RuntimeError> {
        if let Value::Generator(gen_rc) = v {
            let mut out = Vec::new();
            while let Some(item) = self.step_generator(gen_rc, span)? {
                out.push(item);
            }
            Ok(out)
        } else {
            extract_items(v, span)
        }
    }

    fn eval_binary_op(
        &mut self,
        op: BinaryOp,
        lv: &Value,
        rv: &Value,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let (fwd, rev): (&str, Option<&str>) = match op {
            BinaryOp::Add => ("add", Some("radd")),
            BinaryOp::Sub => ("sub", Some("rsub")),
            BinaryOp::Mul => ("mul", Some("rmul")),
            BinaryOp::Div => ("div", Some("rdiv")),
            BinaryOp::FloorDiv => ("floordiv", None),
            BinaryOp::Mod => ("mod", None),
            BinaryOp::Pow => ("pow", None),
            BinaryOp::BitOr => ("bitor", None),
            BinaryOp::BitAnd => ("bitand", None),
            BinaryOp::BitXor => ("bitxor", None),
            _ => ("", None),
        };
        if let Value::Instance(ia) = lv {
            if let Some(m) = ia.borrow().class_def.methods.get(fwd).cloned() {
                return self.call_user_fn_values(&m, vec![lv.clone(), rv.clone()], span);
            }
        }
        if let Some(rev_name) = rev {
            if let Value::Instance(ib) = rv {
                if let Some(m) = ib.borrow().class_def.methods.get(rev_name).cloned() {
                    return self.call_user_fn_values(&m, vec![rv.clone(), lv.clone()], span);
                }
            }
        }
        match op {
            BinaryOp::Add => add_values(lv, rv, Some(span)),
            BinaryOp::Sub => {
                if let (Value::Set(a), Value::Set(b)) = (lv, rv) {
                    let bb = b.borrow();
                    let diff: Vec<Value> = a
                        .borrow()
                        .iter()
                        .filter(|x| !bb.iter().any(|y| x.strict_eq(y)))
                        .cloned()
                        .collect();
                    return Ok(Value::Set(Rc::new(RefCell::new(diff))));
                }
                sub_values(lv, rv, Some(span))
            }
            BinaryOp::Mul => mul_values(lv, rv, Some(span)),
            BinaryOp::Div => div_values(lv, rv, Some(span)),
            BinaryOp::FloorDiv => floor_div_values(lv, rv, Some(span)),
            BinaryOp::Mod => mod_values(lv, rv, Some(span)),
            BinaryOp::Pow => pow_values(lv, rv, Some(span)),
            BinaryOp::BitOr => set_binary_op(lv, rv, SetOp::Union, Some(span)),
            BinaryOp::BitAnd => set_binary_op(lv, rv, SetOp::Intersection, Some(span)),
            BinaryOp::BitXor => set_binary_op(lv, rv, SetOp::SymDiff, Some(span)),
            _ => unreachable!(),
        }
    }

    fn apply_custom_decorators_val(
        &mut self,
        mut val: Value,
        decorators: &[Decorator],
        env: &Rc<RefCell<Env>>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        for dec in decorators.iter().rev() {
            if let Decorator::Custom(expr) = dec {
                let d_fn = self.eval_expr(expr, env)?;
                val = self.invoke_callable_values(&d_fn, vec![val], span)?;
            }
        }
        Ok(val)
    }

    fn build_enum_def(
        &mut self,
        name: &str,
        variant_defs: &[EnumVariantDef],
        method_stmts: &[Stmt],
        env: &Rc<RefCell<Env>>,
        _span: Span,
    ) -> Result<Rc<EnumDef>, RuntimeError> {
        let mut variants = Vec::with_capacity(variant_defs.len());
        let mut variant_map = HashMap::new();
        for (idx, vd) in variant_defs.iter().enumerate() {
            let explicit_value = if let Some(ref val_expr) = vd.value {
                Some(self.eval_expr(val_expr, env)?)
            } else {
                None
            };
            variant_map.insert(vd.name.clone(), idx);
            variants.push(EnumVariantMeta {
                name: vd.name.clone(),
                tag_index: idx,
                field_names: vd.fields.iter().map(|(n, _)| n.clone()).collect(),
                field_types: vd.fields.iter().map(|(_, t)| t.clone()).collect(),
                explicit_value,
            });
        }
        let mut methods = HashMap::new();
        let mut method_meta = HashMap::new();
        for m in method_stmts {
            if let StmtKind::FnDecl {
                name: mname,
                type_params: mtp,
                params,
                return_type,
                body: mbody,
                is_async,
                visibility,
                is_final,
                decorators,
            } = &m.kind
            {
                let mut f = Rc::new(FunctionDef {
                    name: format!("{}.{}", name, mname),
                    type_params: mtp.clone(),
                    params: params.clone(),
                    return_type: return_type.clone(),
                    body: FnBody::Block(mbody.clone()),
                    closure_env: Rc::clone(env),
                    is_async: *is_async,
                    owner_class: Some(name.to_string()),
                });
                if decorators.iter().any(|d| matches!(d, Decorator::Custom(_))) {
                    if let Value::Function(wf) = self.apply_custom_decorators_val(
                        Value::Function(Rc::clone(&f)),
                        decorators,
                        env,
                        m.span,
                    )? {
                        f = wf;
                    }
                }
                methods.insert(mname.clone(), f);
                method_meta.insert(
                    mname.clone(),
                    MethodMeta {
                        visibility: *visibility,
                        is_static: decorators.contains(&Decorator::StaticMethod),
                        is_classmethod: decorators.contains(&Decorator::ClassMethod),
                        is_final: *is_final,
                        is_abstract: false,
                        declaring_class: name.to_string(),
                    },
                );
            }
        }
        Ok(Rc::new(EnumDef {
            name: name.to_string(),
            variants,
            variant_map,
            methods,
            method_meta,
        }))
    }

    fn call_enum_def_method(
        &mut self,
        edef: &Rc<EnumDef>,
        method: &str,
        argv: Vec<Value>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        if let Some(&idx) = edef.variant_map.get(method) {
            return construct_enum_variant(edef, method, idx, argv, span);
        }
        match method {
            "values" => {
                let mut out = Vec::new();
                for meta in &edef.variants {
                    if meta.field_names.is_empty() {
                        out.push(Value::EnumVariant(Rc::new(EnumVariantVal {
                            enum_def: Rc::clone(edef),
                            variant: meta.name.clone(),
                            tag_index: meta.tag_index,
                            value: meta.explicit_value.clone(),
                            fields: Vec::new(),
                            field_names: Vec::new(),
                        })));
                    }
                }
                Ok(Value::List(Rc::new(RefCell::new(out))))
            }
            "names" => Ok(Value::List(Rc::new(RefCell::new(
                edef.variants
                    .iter()
                    .map(|v| Value::S(v.name.clone()))
                    .collect(),
            )))),
            "from_name" => {
                expect_arity("Enum.from_name", &argv, 1, Some(span))?;
                let vname = expect_str(&argv[0], Some(span))?;
                let Some(&idx) = edef.variant_map.get(&vname) else {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!("enum '{}' has no variant named '{}'", edef.name, vname),
                        Some(span),
                    ));
                };
                let meta = &edef.variants[idx];
                if !meta.field_names.is_empty() {
                    return Err(RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!(
                            "enum variant '{}.{}' requires payload arguments",
                            edef.name, vname
                        ),
                        Some(span),
                    ));
                }
                Ok(Value::EnumVariant(Rc::new(EnumVariantVal {
                    enum_def: Rc::clone(edef),
                    variant: meta.name.clone(),
                    tag_index: meta.tag_index,
                    value: meta.explicit_value.clone(),
                    fields: Vec::new(),
                    field_names: Vec::new(),
                })))
            }
            "from_value" => {
                expect_arity("Enum.from_value", &argv, 1, Some(span))?;
                for meta in &edef.variants {
                    let cand = meta
                        .explicit_value
                        .clone()
                        .unwrap_or_else(|| Value::Ig(meta.tag_index as i64));
                    if cand.strict_eq(&argv[0]) && meta.field_names.is_empty() {
                        return Ok(Value::EnumVariant(Rc::new(EnumVariantVal {
                            enum_def: Rc::clone(edef),
                            variant: meta.name.clone(),
                            tag_index: meta.tag_index,
                            value: meta.explicit_value.clone(),
                            fields: Vec::new(),
                            field_names: Vec::new(),
                        })));
                    }
                }
                Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    format!(
                        "enum '{}' has no unit variant with value {}",
                        edef.name,
                        argv[0].format_repr()
                    ),
                    Some(span),
                ))
            }
            _ => {
                if let Some(m) = edef.methods.get(method) {
                    self.call_user_fn_values(m, argv, span)
                } else {
                    Err(unknown_method(&edef.name, method, Some(span)))
                }
            }
        }
    }

    fn call_enum_variant_method(
        &mut self,
        ev: &Rc<EnumVariantVal>,
        method: &str,
        argv: Vec<Value>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        if let Some(m) = ev.enum_def.methods.get(method) {
            let mut full = Vec::with_capacity(argv.len() + 1);
            full.push(Value::EnumVariant(Rc::clone(ev)));
            full.extend(argv);
            self.call_user_fn_values(m, full, span)
        } else {
            Err(unknown_method(&ev.enum_def.name, method, Some(span)))
        }
    }

    fn bind_destruct_pattern(
        &mut self,
        pattern: &DestructPattern,
        val: Value,
        env: &Rc<RefCell<Env>>,
        span: Span,
    ) -> Result<(), RuntimeError> {
        match pattern {
            DestructPattern::Ident(name) => {
                if name == "_" {
                    return Ok(());
                }
                let mut e = env.borrow_mut();
                if let Some(existing) = e.vars.get_mut(name) {
                    if let Some(ref ty) = existing.static_type {
                        ensure_runtime_type(ty, &val, Some(span))?;
                    }
                    existing.value = val;
                } else {
                    e.vars.insert(
                        name.clone(),
                        Binding {
                            value: val,
                            static_type: None,
                        },
                    );
                }
                Ok(())
            }
            DestructPattern::Rest(_) => Err(RuntimeError::new(
                RuntimeErrorKind::ValueError,
                "starred '*rest' target must appear inside a tuple or list pattern",
                Some(span),
            )),
            DestructPattern::Tuple(elems) | DestructPattern::List(elems) => {
                let items = self.extract_items_or_gen(&val, span)?;
                let star_idx = elems
                    .iter()
                    .position(|p| matches!(p, DestructPattern::Rest(_)));
                if let Some(sidx) = star_idx {
                    if elems[sidx + 1..]
                        .iter()
                        .any(|p| matches!(p, DestructPattern::Rest(_)))
                    {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::ValueError,
                            "multiple '*' targets in destructuring pattern are not allowed",
                            Some(span),
                        ));
                    }
                    let min_len = elems.len() - 1;
                    if items.len() < min_len {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::ValueError,
                            format!(
                                "not enough values to unpack (expected at least {}, got {})",
                                min_len,
                                items.len()
                            ),
                            Some(span),
                        ));
                    }
                    let tail_count = elems.len() - 1 - sidx;
                    let star_end = items.len() - tail_count;
                    for (pat, item) in elems[..sidx].iter().zip(items[..sidx].iter()) {
                        self.bind_destruct_pattern(pat, item.clone(), env, span)?;
                    }
                    if let DestructPattern::Rest(Some(ref rname)) = elems[sidx] {
                        let slice =
                            Value::List(Rc::new(RefCell::new(items[sidx..star_end].to_vec())));
                        self.bind_destruct_pattern(
                            &DestructPattern::Ident(rname.clone()),
                            slice,
                            env,
                            span,
                        )?;
                    }
                    for (pat, item) in elems[sidx + 1..].iter().zip(items[star_end..].iter()) {
                        self.bind_destruct_pattern(pat, item.clone(), env, span)?;
                    }
                    Ok(())
                } else {
                    if items.len() != elems.len() {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::ValueError,
                            format!(
                                "cannot unpack {} values into {} targets",
                                items.len(),
                                elems.len()
                            ),
                            Some(span),
                        ));
                    }
                    for (pat, item) in elems.iter().zip(items) {
                        self.bind_destruct_pattern(pat, item, env, span)?;
                    }
                    Ok(())
                }
            }
        }
    }

    fn try_match_pattern(
        &mut self,
        pat: &MatchPattern,
        val: &Value,
        bindings: &mut Vec<(String, Value)>,
        env: &Rc<RefCell<Env>>,
        span: Span,
    ) -> Result<bool, RuntimeError> {
        match pat {
            MatchPattern::Wildcard => Ok(true),
            MatchPattern::Int(n) => self.values_equal(val, &Value::Ig(*n), Some(span)),
            MatchPattern::Float(x) => self.values_equal(val, &Value::F(*x), Some(span)),
            MatchPattern::Bool(b) => self.values_equal(val, &Value::B(*b), Some(span)),
            MatchPattern::Str(s) => self.values_equal(val, &Value::S(s.clone()), Some(span)),
            MatchPattern::Null => Ok(matches!(val, Value::Null)),
            MatchPattern::Binding(name) => {
                bindings.push((name.clone(), val.clone()));
                Ok(true)
            }
            MatchPattern::TypePattern { binding, ty } => {
                let resolved = self.resolve_active_type(ty);
                if ensure_runtime_type(&resolved, val, Some(span)).is_ok() {
                    if let Some(name) = binding {
                        bindings.push((name.clone(), val.clone()));
                    }
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            MatchPattern::Range {
                start,
                end,
                inclusive,
            } => {
                if let Value::Ig(n) = val {
                    Ok(*n >= *start && if *inclusive { *n <= *end } else { *n < *end })
                } else {
                    Ok(false)
                }
            }
            MatchPattern::Or(alts) => {
                for alt in alts {
                    let mut sub = Vec::new();
                    if self.try_match_pattern(alt, val, &mut sub, env, span)? {
                        bindings.extend(sub);
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            MatchPattern::Rest(_) => Ok(false),
            MatchPattern::Tuple(pats) => {
                if let Value::Tuple(items) = val {
                    self.try_match_seq_pattern(pats, items, bindings, env, span)
                } else {
                    Ok(false)
                }
            }
            MatchPattern::List(pats) => {
                if let Value::List(items) = val {
                    let borrowed = items.borrow().clone();
                    self.try_match_seq_pattern(pats, &borrowed, bindings, env, span)
                } else {
                    Ok(false)
                }
            }
            MatchPattern::Enum {
                enum_name,
                variant,
                args,
            } => {
                if let Value::EnumVariant(ev) = val {
                    if let Some(en) = enum_name {
                        if &ev.enum_def.name != en {
                            return Ok(false);
                        }
                    }
                    if &ev.variant != variant || ev.fields.len() != args.len() {
                        return Ok(false);
                    }
                    for (sub_pat, fval) in args.iter().zip(ev.fields.iter()) {
                        if !self.try_match_pattern(sub_pat, fval, bindings, env, span)? {
                            return Ok(false);
                        }
                    }
                    return Ok(true);
                }
                if let Some(en) = enum_name {
                    if args.is_empty() {
                        if let Some(Value::Class(_) | Value::EnumDef(_)) = env.borrow().get_var(en)
                        {
                            // Fall through if subject is not matching EnumVariant
                        }
                    }
                }
                Ok(false)
            }
        }
    }

    fn try_match_seq_pattern(
        &mut self,
        pats: &[MatchPattern],
        items: &[Value],
        bindings: &mut Vec<(String, Value)>,
        env: &Rc<RefCell<Env>>,
        span: Span,
    ) -> Result<bool, RuntimeError> {
        let star_idx = pats.iter().position(|p| matches!(p, MatchPattern::Rest(_)));
        if let Some(sidx) = star_idx {
            let min_len = pats.len() - 1;
            if items.len() < min_len {
                return Ok(false);
            }
            let tail_count = pats.len() - 1 - sidx;
            let star_end = items.len() - tail_count;
            let mut local = Vec::new();
            for (p, item) in pats[..sidx].iter().zip(items[..sidx].iter()) {
                if !self.try_match_pattern(p, item, &mut local, env, span)? {
                    return Ok(false);
                }
            }
            if let MatchPattern::Rest(Some(ref rname)) = pats[sidx] {
                local.push((
                    rname.clone(),
                    Value::List(Rc::new(RefCell::new(items[sidx..star_end].to_vec()))),
                ));
            }
            for (p, item) in pats[sidx + 1..].iter().zip(items[star_end..].iter()) {
                if !self.try_match_pattern(p, item, &mut local, env, span)? {
                    return Ok(false);
                }
            }
            bindings.extend(local);
            Ok(true)
        } else {
            if items.len() != pats.len() {
                return Ok(false);
            }
            let mut local = Vec::new();
            for (p, item) in pats.iter().zip(items.iter()) {
                if !self.try_match_pattern(p, item, &mut local, env, span)? {
                    return Ok(false);
                }
            }
            bindings.extend(local);
            Ok(true)
        }
    }

    fn step_generator(
        &mut self,
        gen_rc: &Rc<RefCell<GeneratorState>>,
        span: Span,
    ) -> Result<Option<Value>, RuntimeError> {
        loop {
            if gen_rc.borrow().done {
                return Ok(None);
            }
            let env = Rc::clone(&gen_rc.borrow().env);
            let frame_count = gen_rc.borrow().frames.len();
            if frame_count == 0 {
                gen_rc.borrow_mut().done = true;
                return Ok(None);
            }

            enum Action {
                Pop,
                ExecStmt(Stmt),
                EvalWhile {
                    cond: Expr,
                    body: Vec<Stmt>,
                },
                StepFor {
                    var: String,
                    var_pattern: Option<DestructPattern>,
                    filter: Option<Expr>,
                    body: Vec<Stmt>,
                    next_item: Option<Value>,
                },
            }

            enum NextGen {
                None,
                StepSub(Rc<RefCell<GeneratorState>>),
            }

            let mut sub_to_step = NextGen::None;
            let action = {
                let mut gs = gen_rc.borrow_mut();
                match gs.frames.last_mut().unwrap() {
                    GenFrame::TryCatch { .. } => Action::Pop,
                    GenFrame::Block { stmts, pc } => {
                        if *pc >= stmts.len() {
                            Action::Pop
                        } else {
                            let s = stmts[*pc].clone();
                            *pc += 1;
                            Action::ExecStmt(s)
                        }
                    }
                    GenFrame::While { cond, body } => Action::EvalWhile {
                        cond: cond.clone(),
                        body: body.clone(),
                    },
                    GenFrame::For {
                        var,
                        var_pattern,
                        iter,
                        filter,
                        body,
                    } => match iter {
                        GenIter::Items(items, idx) => {
                            if *idx >= items.len() {
                                Action::Pop
                            } else {
                                let item = items[*idx].clone();
                                *idx += 1;
                                Action::StepFor {
                                    var: var.clone(),
                                    var_pattern: var_pattern.clone(),
                                    filter: filter.clone(),
                                    body: body.clone(),
                                    next_item: Some(item),
                                }
                            }
                        }
                        GenIter::SubGen(sub_gen) => {
                            sub_to_step = NextGen::StepSub(Rc::clone(sub_gen));
                            Action::StepFor {
                                var: var.clone(),
                                var_pattern: var_pattern.clone(),
                                filter: filter.clone(),
                                body: body.clone(),
                                next_item: None,
                            }
                        }
                    },
                }
            };

            let res: Result<Option<Value>, RuntimeError> = (|| match action {
                Action::Pop => {
                    let popped = gen_rc.borrow_mut().frames.pop();
                    if let Some(GenFrame::TryCatch {
                        finally_body: Some(fb),
                        ..
                    }) = popped
                    {
                        self.exec_block(&fb, &env)?;
                    }
                    Ok(None)
                }
                Action::EvalWhile { cond, body } => {
                    let c = self.eval_expr(&cond, &env)?;
                    if expect_bool(&c, Some(cond.span))? {
                        gen_rc
                            .borrow_mut()
                            .frames
                            .push(GenFrame::Block { stmts: body, pc: 0 });
                    } else {
                        gen_rc.borrow_mut().frames.pop();
                    }
                    Ok(None)
                }
                Action::StepFor {
                    var,
                    var_pattern,
                    filter,
                    body,
                    next_item,
                } => {
                    let item_opt = match sub_to_step {
                        NextGen::None => next_item,
                        NextGen::StepSub(sub_rc) => self.step_generator(&sub_rc, span)?,
                    };
                    if let Some(item) = item_opt {
                        if let Some(pat) = var_pattern {
                            self.bind_destruct_pattern(&pat, item, &env, span)?;
                        } else {
                            env.borrow_mut().vars.insert(
                                var,
                                Binding {
                                    value: item,
                                    static_type: None,
                                },
                            );
                        }
                        if let Some(f_expr) = filter {
                            let keep = self.eval_expr(&f_expr, &env)?;
                            if !expect_bool(&keep, Some(f_expr.span))? {
                                return Ok(None);
                            }
                        }
                        gen_rc
                            .borrow_mut()
                            .frames
                            .push(GenFrame::Block { stmts: body, pc: 0 });
                    } else {
                        gen_rc.borrow_mut().frames.pop();
                    }
                    Ok(None)
                }
                Action::ExecStmt(stmt) => match stmt.kind {
                    StmtKind::Yield { value } => {
                        let yval = if let Some(expr) = value {
                            self.eval_expr(&expr, &env)?
                        } else {
                            Value::Null
                        };
                        Ok(Some(yval))
                    }
                    StmtKind::Return { .. } => {
                        let drained = std::mem::take(&mut gen_rc.borrow_mut().frames);
                        for f in drained.into_iter().rev() {
                            if let GenFrame::TryCatch {
                                finally_body: Some(fb),
                                ..
                            } = f
                            {
                                self.exec_block(&fb, &env)?;
                            }
                        }
                        gen_rc.borrow_mut().done = true;
                        Ok(None)
                    }
                    StmtKind::Stop => {
                        loop {
                            let Some(popped) = gen_rc.borrow_mut().frames.pop() else {
                                break;
                            };
                            if matches!(popped, GenFrame::While { .. } | GenFrame::For { .. }) {
                                break;
                            }
                            if let GenFrame::TryCatch {
                                finally_body: Some(fb),
                                ..
                            } = popped
                            {
                                self.exec_block(&fb, &env)?;
                            }
                        }
                        Ok(None)
                    }
                    StmtKind::Skip => {
                        while let Some(top) = gen_rc.borrow().frames.last() {
                            if matches!(top, GenFrame::While { .. } | GenFrame::For { .. }) {
                                break;
                            }
                            let popped = gen_rc.borrow_mut().frames.pop();
                            if let Some(GenFrame::TryCatch {
                                finally_body: Some(fb),
                                ..
                            }) = popped
                            {
                                self.exec_block(&fb, &env)?;
                            }
                        }
                        Ok(None)
                    }
                    StmtKind::If {
                        branches,
                        else_body,
                    }
                    | StmtKind::Check {
                        branches,
                        else_body,
                    } => {
                        let mut chosen = None;
                        for (cond, body) in branches {
                            let c = self.eval_expr(&cond, &env)?;
                            if expect_bool(&c, Some(cond.span))? {
                                chosen = Some(body);
                                break;
                            }
                        }
                        if chosen.is_none() {
                            chosen = else_body;
                        }
                        if let Some(body) = chosen {
                            gen_rc
                                .borrow_mut()
                                .frames
                                .push(GenFrame::Block { stmts: body, pc: 0 });
                        }
                        Ok(None)
                    }
                    StmtKind::Match { subject, arms } => {
                        let subj = self.eval_expr(&subject, &env)?;
                        for (pat, guard, _, body) in arms {
                            let mut bindings = Vec::new();
                            if self.try_match_pattern(
                                &pat,
                                &subj,
                                &mut bindings,
                                &env,
                                stmt.span,
                            )? {
                                let mut saved = Vec::new();
                                for (bname, bval) in bindings {
                                    let prev = env.borrow_mut().vars.insert(
                                        bname.clone(),
                                        Binding {
                                            value: bval,
                                            static_type: None,
                                        },
                                    );
                                    saved.push((bname, prev));
                                }
                                let ok = if let Some(ref g) = guard {
                                    let gv = self.eval_expr(g, &env)?;
                                    expect_bool(&gv, Some(g.span))?
                                } else {
                                    true
                                };
                                if ok {
                                    gen_rc
                                        .borrow_mut()
                                        .frames
                                        .push(GenFrame::Block { stmts: body, pc: 0 });
                                    break;
                                }
                                let mut e = env.borrow_mut();
                                for (bname, prev) in saved.into_iter().rev() {
                                    if let Some(old) = prev {
                                        e.vars.insert(bname, old);
                                    } else {
                                        e.vars.remove(&bname);
                                    }
                                }
                            }
                        }
                        Ok(None)
                    }
                    StmtKind::While { cond, body } => {
                        gen_rc
                            .borrow_mut()
                            .frames
                            .push(GenFrame::While { cond, body });
                        Ok(None)
                    }
                    StmtKind::For {
                        var,
                        var_pattern,
                        iter,
                        filter,
                        body,
                    } => {
                        let gen_iter = if !matches!(iter.kind, ExprKind::Range { .. }) {
                            let iv = self.eval_expr(&iter, &env)?;
                            if let Value::Generator(sub) = iv {
                                GenIter::SubGen(sub)
                            } else {
                                GenIter::Items(self.eval_iterable_from_val(iv, iter.span)?, 0)
                            }
                        } else {
                            GenIter::Items(self.eval_iterable(&iter, &env)?, 0)
                        };
                        gen_rc.borrow_mut().frames.push(GenFrame::For {
                            var,
                            var_pattern,
                            iter: gen_iter,
                            filter,
                            body,
                        });
                        Ok(None)
                    }
                    StmtKind::Try {
                        body,
                        handlers,
                        finally_body,
                    } => {
                        let mut gs = gen_rc.borrow_mut();
                        gs.frames.push(GenFrame::TryCatch {
                            handlers,
                            finally_body,
                        });
                        gs.frames.push(GenFrame::Block { stmts: body, pc: 0 });
                        Ok(None)
                    }
                    other => {
                        let s = Stmt::new(other, stmt.span);
                        match self.exec_stmt(&s, &env)? {
                            ControlFlow::None => {}
                            ControlFlow::Return(_) => {
                                gen_rc.borrow_mut().done = true;
                            }
                            ControlFlow::Stop => {
                                while let Some(popped) = gen_rc.borrow_mut().frames.pop() {
                                    if matches!(
                                        popped,
                                        GenFrame::While { .. } | GenFrame::For { .. }
                                    ) {
                                        break;
                                    }
                                }
                            }
                            ControlFlow::Skip => {
                                while let Some(top) = gen_rc.borrow().frames.last() {
                                    if matches!(top, GenFrame::While { .. } | GenFrame::For { .. })
                                    {
                                        break;
                                    }
                                    gen_rc.borrow_mut().frames.pop();
                                }
                            }
                            ControlFlow::TailCall {
                                func,
                                bound,
                                span: tspan,
                            } => {
                                let _ = self.exec_user_fn_bound(&func, bound, tspan)?;
                            }
                        }
                        Ok(None)
                    }
                },
            })();

            match res {
                Ok(Some(yielded)) => return Ok(Some(yielded)),
                Ok(None) => {
                    if gen_rc.borrow().done || gen_rc.borrow().frames.is_empty() {
                        gen_rc.borrow_mut().done = true;
                        return Ok(None);
                    }
                }
                Err(err) => {
                    let mut handled = false;
                    loop {
                        let popped = gen_rc.borrow_mut().frames.pop();
                        let Some(frame) = popped else {
                            break;
                        };
                        if let GenFrame::TryCatch {
                            handlers,
                            finally_body,
                        } = frame
                        {
                            for h in &handlers {
                                let matches = match &h.error_type {
                                    None => true,
                                    Some(ty) => err.matches_handler(ty),
                                };
                                if matches {
                                    handled = true;
                                    if let Some(ref b) = h.binding {
                                        env.borrow_mut().vars.insert(
                                            b.clone(),
                                            Binding {
                                                value: Value::Error(Box::new(err.clone())),
                                                static_type: None,
                                            },
                                        );
                                    }
                                    if let Some(ref fb) = finally_body {
                                        gen_rc.borrow_mut().frames.push(GenFrame::Block {
                                            stmts: fb.clone(),
                                            pc: 0,
                                        });
                                    }
                                    gen_rc.borrow_mut().frames.push(GenFrame::Block {
                                        stmts: h.body.clone(),
                                        pc: 0,
                                    });
                                    break;
                                }
                            }
                            if handled {
                                break;
                            }
                            if let Some(fb) = finally_body {
                                let _ = self.exec_block(&fb, &env);
                            }
                        }
                    }
                    if !handled {
                        gen_rc.borrow_mut().done = true;
                        return Err(err);
                    }
                }
            }
        }
    }

    #[inline(never)]
    fn exec_match_stmt(
        &mut self,
        subject: &Expr,
        arms: &[(MatchPattern, Option<Expr>, Span, Vec<Stmt>)],
        env: &Rc<RefCell<Env>>,
        span: Span,
    ) -> Result<ControlFlow, RuntimeError> {
        let subj_val = self.eval_expr(subject, env)?;
        for (pattern, guard, _, body) in arms {
            let mut bindings = Vec::new();
            if self.try_match_pattern(pattern, &subj_val, &mut bindings, env, span)? {
                let mut saved = Vec::new();
                for (bname, bval) in bindings {
                    let prev = env.borrow_mut().vars.insert(
                        bname.clone(),
                        Binding {
                            value: bval,
                            static_type: None,
                        },
                    );
                    saved.push((bname, prev));
                }
                let guard_ok = if let Some(g_expr) = guard {
                    let gval = self.eval_expr(g_expr, env)?;
                    expect_bool(&gval, Some(g_expr.span))?
                } else {
                    true
                };
                if guard_ok {
                    return self.exec_block(body, env);
                }
                let mut e = env.borrow_mut();
                for (bname, prev) in saved.into_iter().rev() {
                    if let Some(old) = prev {
                        e.vars.insert(bname, old);
                    } else {
                        e.vars.remove(&bname);
                    }
                }
            }
        }
        Ok(ControlFlow::None)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn exec_for_stmt(
        &mut self,
        var: &str,
        var_pattern: Option<&DestructPattern>,
        iter: &Expr,
        filter: Option<&Expr>,
        body: &[Stmt],
        env: &Rc<RefCell<Env>>,
        span: Span,
    ) -> Result<ControlFlow, RuntimeError> {
        let run_iter_step =
            |item: Value, this: &mut Self| -> Result<Option<ControlFlow>, RuntimeError> {
                if let Some(pat) = var_pattern {
                    this.bind_destruct_pattern(pat, item, env, span)?;
                } else {
                    env.borrow_mut().vars.insert(
                        var.to_string(),
                        Binding {
                            value: item,
                            static_type: None,
                        },
                    );
                }
                if let Some(f_expr) = filter {
                    let keep = this.eval_expr(f_expr, env)?;
                    if !expect_bool(&keep, Some(f_expr.span))? {
                        return Ok(None);
                    }
                }
                match this.exec_block(body, env)? {
                    ControlFlow::None | ControlFlow::Skip => Ok(None),
                    ControlFlow::Stop => Ok(Some(ControlFlow::None)),
                    cf @ (ControlFlow::Return(_) | ControlFlow::TailCall { .. }) => Ok(Some(cf)),
                }
            };

        if !matches!(iter.kind, ExprKind::Range { .. }) {
            let iter_val = self.eval_expr(iter, env)?;
            if let Value::Generator(gen_rc) = iter_val {
                while let Some(item) = self.step_generator(&gen_rc, span)? {
                    if let Some(cf) = run_iter_step(item, self)? {
                        return Ok(cf);
                    }
                }
                return Ok(ControlFlow::None);
            }
            let items = self.eval_iterable_from_val(iter_val, iter.span)?;
            for item in items {
                if let Some(cf) = run_iter_step(item, self)? {
                    return Ok(cf);
                }
            }
            return Ok(ControlFlow::None);
        }
        let items = self.eval_iterable(iter, env)?;
        for item in items {
            if let Some(cf) = run_iter_step(item, self)? {
                return Ok(cf);
            }
        }
        Ok(ControlFlow::None)
    }

    #[inline(never)]
    fn exec_par_for_stmt(
        &mut self,
        var: &str,
        iter: &Expr,
        filter: Option<&Expr>,
        body: &[Stmt],
        env: &Rc<RefCell<Env>>,
        span: Span,
    ) -> Result<ControlFlow, RuntimeError> {
        let items = self.eval_iterable(iter, env)?;
        if self.par_depth > 0 {
            for item in items {
                env.borrow_mut().vars.insert(
                    var.to_string(),
                    Binding {
                        value: item,
                        static_type: None,
                    },
                );
                if let Some(f_expr) = filter {
                    let keep = self.eval_expr(f_expr, env)?;
                    if !expect_bool(&keep, Some(f_expr.span))? {
                        continue;
                    }
                }
                match self.exec_block(body, env)? {
                    ControlFlow::None | ControlFlow::Skip => {}
                    ControlFlow::Stop => break,
                    cf @ (ControlFlow::Return(_) | ControlFlow::TailCall { .. }) => return Ok(cf),
                }
            }
            return Ok(ControlFlow::None);
        }
        let sync_items: Vec<SyncValue> = items
            .iter()
            .map(|v| SyncValue::from_value(v, Some(span)))
            .collect::<Result<_, _>>()?;
        let captured = snapshot_env(&env.borrow(), Some(span))?;
        self.par_depth += 1;
        let res = parallel_for_exec(var, sync_items, filter.cloned(), body.to_vec(), captured);
        self.par_depth -= 1;
        let bytes = res?;
        if !bytes.is_empty() {
            self.stdout.write_all(&bytes).map_err(|e| {
                RuntimeError::new(
                    RuntimeErrorKind::RuntimeError,
                    format!("I/O error: {}", e),
                    Some(span),
                )
            })?;
        }
        Ok(ControlFlow::None)
    }

    #[inline(never)]
    fn exec_try_stmt(
        &mut self,
        body: &[Stmt],
        handlers: &[crate::ast::HandleClause],
        finally_body: Option<&[Stmt]>,
        env: &Rc<RefCell<Env>>,
        span: Span,
    ) -> Result<ControlFlow, RuntimeError> {
        let _ = span;
        self.try_depth += 1;
        let mut outcome = self.exec_block(body, env);
        self.try_depth -= 1;
        if let Err(err) = outcome {
            let mut handled = false;
            let mut handler_outcome = Ok(ControlFlow::None);
            for h in handlers {
                let matches = match &h.error_type {
                    None => true,
                    Some(ty) => err.matches_handler(ty),
                };
                if matches {
                    handled = true;
                    let prev_var = h.binding.as_ref().and_then(|b| {
                        env.borrow_mut().vars.insert(
                            b.clone(),
                            Binding {
                                value: Value::Error(Box::new(err.clone())),
                                static_type: None,
                            },
                        )
                    });
                    self.active_errors.push(err.clone());
                    handler_outcome = self.exec_block(&h.body, env);
                    self.active_errors.pop();
                    if let Some(ref b) = h.binding {
                        let mut e = env.borrow_mut();
                        if let Some(old) = prev_var {
                            e.vars.insert(b.clone(), old);
                        } else {
                            e.vars.remove(b);
                        }
                    }
                    break;
                }
            }
            outcome = if handled { handler_outcome } else { Err(err) };
        }

        if let Some(fb) = finally_body {
            if let Ok(ControlFlow::TailCall {
                func,
                bound,
                span: tspan,
            }) = outcome
            {
                let val = self.exec_user_fn_bound(&func, bound, tspan)?;
                outcome = Ok(ControlFlow::Return(val));
            }
            match self.exec_block(fb, env) {
                Ok(ControlFlow::None) => {}
                Ok(cf) => outcome = Ok(cf),
                Err(mut fin_err) => {
                    if let Err(orig_err) = outcome {
                        fin_err.secondary.push(orig_err.clone());
                        fin_err.cause = Some(Box::new(orig_err));
                    }
                    return Err(fin_err);
                }
            }
        }
        outcome
    }

    #[inline(never)]
    fn eval_method_call_expr(
        &mut self,
        target: &Expr,
        method: &str,
        args: &[CallArg],
        env: &Rc<RefCell<Env>>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        if let ExprKind::Ident(ns) = &target.kind {
            if ns == "parallel" && env.borrow().get_var("parallel").is_none() {
                let mut evaled = Vec::with_capacity(args.len());
                for a in args {
                    if a.name.is_some() {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::ValueError,
                            format!("parallel.{}() does not accept named arguments", method),
                            Some(a.value.span),
                        ));
                    }
                    evaled.push(self.eval_expr(&a.value, env)?);
                }
                return match method {
                    "sum" => {
                        expect_arity("parallel.sum", &evaled, 1, Some(span))?;
                        let items = extract_items(&evaled[0], span)?;
                        parallel_sum(&items, Some(span))
                    }
                    "min" | "max" => {
                        expect_arity(&format!("parallel.{}", method), &evaled, 1, Some(span))?;
                        let items = extract_items(&evaled[0], span)?;
                        parallel_minmax(&items, method == "max", Some(span))
                    }
                    "count" => {
                        expect_arity("parallel.count", &evaled, 2, Some(span))?;
                        let items = extract_items(&evaled[0], span)?;
                        let Value::Function(pred) = &evaled[1] else {
                            return Err(RuntimeError::new(
                                RuntimeErrorKind::TypeError,
                                "parallel.count() second argument must be a function",
                                Some(span),
                            ));
                        };
                        parallel_count(&items, pred, Some(span))
                    }
                    _ => Err(RuntimeError::new(
                        RuntimeErrorKind::NameError,
                        format!("unknown parallel operation 'parallel.{}'", method),
                        Some(span),
                    )),
                };
            }
        }
        if matches!(target.kind, ExprKind::Super) {
            return self.eval_super_method_call(method, args, env, span);
        }
        let tv = self.eval_expr(target, env)?;
        if let Value::Module(ref m) = tv {
            let member = m.exports.get(method).cloned().ok_or_else(|| {
                RuntimeError::new(
                    RuntimeErrorKind::ImportError,
                    format!("module '{}' has no exported member '{}'", m.name, method),
                    Some(span),
                )
            })?;
            return self.invoke_call_with_ast_args(&member, args, env, span);
        }
        if let Value::Class(ref cdef) = tv {
            if let Some(nested) = cdef.nested_classes.get(method).cloned() {
                return self.instantiate_class(&nested, args, env, span);
            }
            let meta_opt = cdef.method_meta.get(method).cloned();
            if let Some(ref meta) = meta_opt {
                self.check_member_access(&meta.visibility, &meta.declaring_class, method, span)?;
            }
            if let Some(overloads) = cdef.overloads.get(method).cloned() {
                let mut call_vals = Vec::with_capacity(args.len() + 1);
                if meta_opt.as_ref().is_some_and(|m| m.is_classmethod) {
                    call_vals.push(Value::Class(Rc::clone(cdef)));
                }
                for a in args {
                    call_vals.push(self.eval_expr(&a.value, env)?);
                }
                let chosen = if overloads.len() == 1 {
                    Rc::clone(&overloads[0])
                } else {
                    select_overload_values(&overloads, &call_vals, Some(span))?
                };
                return self.call_user_fn_values(&chosen, call_vals, span);
            }
            return Err(unknown_method(&cdef.name, method, Some(span)));
        }
        if let Value::EnumDef(ref edef) = tv {
            let mut argv = Vec::with_capacity(args.len());
            for a in args {
                argv.push(self.eval_expr(&a.value, env)?);
            }
            return self.call_enum_def_method(edef, method, argv, span);
        }
        if let Value::EnumVariant(ref ev) = tv {
            let mut argv = Vec::with_capacity(args.len());
            for a in args {
                argv.push(self.eval_expr(&a.value, env)?);
            }
            return self.call_enum_variant_method(ev, method, argv, span);
        }
        if let Value::Generator(ref gen_rc) = tv {
            let mut argv = Vec::with_capacity(args.len());
            for a in args {
                argv.push(self.eval_expr(&a.value, env)?);
            }
            return match method {
                "next" => match self.step_generator(gen_rc, span)? {
                    Some(v) => Ok(v),
                    None => {
                        if let Some(def) = argv.into_iter().next() {
                            Ok(def)
                        } else {
                            Err(RuntimeError::new(
                                RuntimeErrorKind::StopIteration,
                                format!("generator '{}' exhausted", gen_rc.borrow().fn_name),
                                Some(span),
                            ))
                        }
                    }
                },
                "to_list" => {
                    let mut out = Vec::new();
                    while let Some(v) = self.step_generator(gen_rc, span)? {
                        out.push(v);
                    }
                    Ok(Value::List(Rc::new(RefCell::new(out))))
                }
                "close" => {
                    gen_rc.borrow_mut().done = true;
                    Ok(Value::Void)
                }
                _ => Err(unknown_method("generator", method, Some(span))),
            };
        }
        if matches!(
            tv,
            Value::Weak(_) | Value::Arena(_) | Value::Buffer(_) | Value::Ptr(_)
        ) {
            let mut argv = Vec::with_capacity(args.len());
            for a in args {
                argv.push(self.eval_expr(&a.value, env)?);
            }
            return crate::modules::mem::eval_mem_method(&tv, method, &argv, Some(span));
        }
        if let Value::Instance(ref inst) = tv {
            if inst.borrow().dropped {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::MemoryError,
                    "use-after-free on dropped instance",
                    Some(span),
                ));
            }
            let (meta_opt, overloads_opt, class_name) = {
                let ib = inst.borrow();
                (
                    ib.class_def.method_meta.get(method).cloned(),
                    ib.class_def.overloads.get(method).cloned(),
                    ib.class_def.name.clone(),
                )
            };
            if let Some(overloads) = overloads_opt {
                if let Some(ref meta) = meta_opt {
                    self.check_member_access(
                        &meta.visibility,
                        &meta.declaring_class,
                        method,
                        span,
                    )?;
                }
                let is_static = meta_opt.as_ref().is_some_and(|m| m.is_static);
                let is_clsmethod = meta_opt.as_ref().is_some_and(|m| m.is_classmethod);
                if args.iter().any(|a| a.name.is_some())
                    && overloads.len() == 1
                    && !is_static
                    && !is_clsmethod
                {
                    let mut ast_bound: Vec<Option<Value>> = vec![None; overloads[0].params.len()];
                    if !overloads[0].params.is_empty() && overloads[0].params[0].name == "self" {
                        ast_bound[0] = Some(Value::Instance(Rc::clone(inst)));
                    }
                    let mut pos_idx = if ast_bound.first().is_some_and(Option::is_some) {
                        1
                    } else {
                        0
                    };
                    for ca in args {
                        let v = self.eval_expr(&ca.value, env)?;
                        if let Some(ref aname) = ca.name {
                            let p_idx = overloads[0]
                                .params
                                .iter()
                                .position(|p| p.name == *aname)
                                .ok_or_else(|| {
                                RuntimeError::new(
                                    RuntimeErrorKind::ValueError,
                                    format!("unknown named argument '{}'", aname),
                                    Some(ca.value.span),
                                )
                            })?;
                            ast_bound[p_idx] = Some(v);
                        } else {
                            ast_bound[pos_idx] = Some(v);
                            pos_idx += 1;
                        }
                    }
                    return self.exec_user_fn_bound(&overloads[0], ast_bound, span);
                }
                let mut call_args = Vec::with_capacity(args.len() + 1);
                if is_clsmethod {
                    call_args.push(Value::Class(Rc::clone(&inst.borrow().class_def)));
                } else if !is_static {
                    call_args.push(Value::Instance(Rc::clone(inst)));
                }
                for a in args {
                    if a.name.is_some() {
                        return Err(RuntimeError::new(
                            RuntimeErrorKind::ValueError,
                            format!("method '.{}()' does not accept named arguments", method),
                            Some(a.value.span),
                        ));
                    }
                    call_args.push(self.eval_expr(&a.value, env)?);
                }
                if overloads.len() == 1 {
                    return self.call_user_fn_values(&overloads[0], call_args, span);
                }
                let chosen = select_overload_values(&overloads, &call_args, Some(span))?;
                return self.call_user_fn_values(&chosen, call_args, span);
            }
            if method == "copy" && args.is_empty() {
                let ib = inst.borrow();
                let shallow = InstanceObj {
                    class_def: Rc::clone(&ib.class_def),
                    type_args: ib.type_args.clone(),
                    fields: ib.fields.clone(),
                    initialized: ib.initialized,
                    dropped: false,
                };
                return Ok(Value::Instance(Rc::new(RefCell::new(shallow))));
            }
            return Err(unknown_method(&class_name, method, Some(span)));
        }
        let mut evaled = Vec::with_capacity(args.len());
        for a in args {
            if a.name.is_some() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    format!("method '.{}()' does not accept named arguments", method),
                    Some(a.value.span),
                ));
            }
            evaled.push(self.eval_expr(&a.value, env)?);
        }
        eval_method_call(tv, method, evaled, Some(span))
    }
}

fn construct_enum_variant(
    enum_def: &Rc<EnumDef>,
    variant: &str,
    tag_index: usize,
    fields: Vec<Value>,
    span: Span,
) -> Result<Value, RuntimeError> {
    let meta = &enum_def.variants[tag_index];
    if fields.len() != meta.field_names.len() {
        return Err(RuntimeError::new(
            RuntimeErrorKind::ValueError,
            format!(
                "enum variant '{}.{}' expects {} argument(s), got {}",
                enum_def.name,
                variant,
                meta.field_names.len(),
                fields.len()
            ),
            Some(span),
        ));
    }
    for (val, fty_opt) in fields.iter().zip(meta.field_types.iter()) {
        if let Some(fty) = fty_opt {
            ensure_runtime_type(fty, val, Some(span))?;
        }
    }
    Ok(Value::EnumVariant(Rc::new(EnumVariantVal {
        enum_def: Rc::clone(enum_def),
        variant: variant.to_string(),
        tag_index,
        value: meta.explicit_value.clone(),
        fields,
        field_names: meta.field_names.clone(),
    })))
}

fn block_contains_yield(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|s| match &s.kind {
        StmtKind::Yield { .. } => true,
        StmtKind::If {
            branches,
            else_body,
        }
        | StmtKind::Check {
            branches,
            else_body,
        } => {
            branches.iter().any(|(_, b)| block_contains_yield(b))
                || else_body.as_deref().is_some_and(block_contains_yield)
        }
        StmtKind::Match { arms, .. } => arms.iter().any(|(_, _, _, b)| block_contains_yield(b)),
        StmtKind::While { body, .. }
        | StmtKind::For { body, .. }
        | StmtKind::Unsafe { body }
        | StmtKind::Arena { body, .. } => block_contains_yield(body),
        StmtKind::Try {
            body,
            handlers,
            finally_body,
        } => {
            block_contains_yield(body)
                || handlers.iter().any(|h| block_contains_yield(&h.body))
                || finally_body.as_deref().is_some_and(block_contains_yield)
        }
        _ => false,
    })
}

fn assign_existing_var(
    env: &Rc<RefCell<Env>>,
    name: &str,
    val: Value,
    span: Option<Span>,
) -> Result<(), RuntimeError> {
    let mut cur = Some(Rc::clone(env));
    while let Some(scope) = cur {
        let next = scope.borrow().parent.clone();
        let mut borrowed = scope.borrow_mut();
        if let Some(binding) = borrowed.vars.get_mut(name) {
            if let Some(ref ty) = binding.static_type {
                ensure_runtime_type(ty, &val, span)?;
            }
            binding.value = val;
            return Ok(());
        }
        drop(borrowed);
        cur = next;
    }
    Err(RuntimeError::new(
        RuntimeErrorKind::NameError,
        format!("undefined variable '{}'", name),
        span,
    ))
}

fn bind_evaluated_args(
    fn_def: &FunctionDef,
    vals: &[(Option<String>, Value, Span)],
    span: Span,
) -> Result<Vec<Option<Value>>, RuntimeError> {
    let mut bound: Vec<Option<Value>> = vec![None; fn_def.params.len()];
    let mut pos_idx = 0usize;
    for (arg_name, val, arg_span) in vals {
        if let Some(aname) = arg_name {
            let idx = fn_def
                .params
                .iter()
                .position(|p| p.name == *aname)
                .ok_or_else(|| {
                    RuntimeError::new(
                        RuntimeErrorKind::ValueError,
                        format!("unknown named argument '{}'", aname),
                        Some(*arg_span),
                    )
                })?;
            if bound[idx].is_some() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    format!("duplicate value for parameter '{}'", aname),
                    Some(*arg_span),
                ));
            }
            bound[idx] = Some(val.clone());
        } else {
            if pos_idx >= fn_def.params.len() {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::ValueError,
                    format!("too many arguments for '{}'", fn_def.name),
                    Some(span),
                ));
            }
            bound[pos_idx] = Some(val.clone());
            pos_idx += 1;
        }
    }
    Ok(bound)
}

fn score_runtime_overload(fn_def: &FunctionDef, args: &[(Option<String>, Value)]) -> Option<usize> {
    let mut bound: Vec<Option<usize>> = vec![None; fn_def.params.len()];
    let mut pos_idx = 0usize;
    for (i, (arg_name, _)) in args.iter().enumerate() {
        if let Some(aname) = arg_name {
            let idx = fn_def.params.iter().position(|p| p.name == *aname)?;
            if bound[idx].is_some() {
                return None;
            }
            bound[idx] = Some(i);
        } else {
            if pos_idx >= fn_def.params.len() {
                return None;
            }
            bound[pos_idx] = Some(i);
            pos_idx += 1;
        }
    }
    let mut score = 0usize;
    for (p_idx, param) in fn_def.params.iter().enumerate() {
        if let Some(arg_i) = bound[p_idx] {
            let val = &args[arg_i].1;
            if let Some(ref ty) = param.type_ann {
                score += runtime_type_match_score(ty, val)?;
            } else {
                score += 1;
            }
        } else if param.default.is_none() {
            return None;
        }
    }
    Some(score)
}

fn runtime_type_match_score(expected: &TypeExpr, val: &Value) -> Option<usize> {
    match (expected, val) {
        (TypeExpr::Ig, Value::Ig(_)) => Some(4),
        (TypeExpr::F, Value::F(_)) => Some(4),
        (TypeExpr::F, Value::Ig(_)) => Some(2),
        (TypeExpr::Big, Value::Big(_)) => Some(4),
        (TypeExpr::Big, Value::Ig(_)) => Some(2),
        (TypeExpr::Cx, Value::Cx(_, _)) => Some(4),
        (TypeExpr::Cx, Value::Ig(_) | Value::F(_) | Value::Big(_)) => Some(2),
        (TypeExpr::C, Value::C(_)) => Some(4),
        (TypeExpr::C, Value::S(s)) if s.chars().count() == 1 => Some(2),
        (TypeExpr::B, Value::B(_)) => Some(4),
        (TypeExpr::S, Value::S(_)) => Some(4),
        (TypeExpr::List(_), Value::List(_)) => Some(4),
        (TypeExpr::Set(_), Value::Set(_)) => Some(4),
        (TypeExpr::Map(_, _), Value::Map(_)) => Some(4),
        (TypeExpr::Tuple(_), Value::Tuple(_)) => Some(4),
        (TypeExpr::Channel(_), Value::Channel(_)) => Some(4),
        (TypeExpr::Custom(name), Value::Instance(inst))
            if inst.borrow().class_def.hierarchy.iter().any(|h| h == name) =>
        {
            Some(4)
        }
        (TypeExpr::Optional(_), Value::Null) => Some(3),
        (TypeExpr::Optional(inner), other) => runtime_type_match_score(inner, other),
        _ => None,
    }
}

fn select_overload_ast(
    list: &[Rc<FunctionDef>],
    vals: &[(Option<String>, Value, Span)],
    span: Option<Span>,
) -> Result<Rc<FunctionDef>, RuntimeError> {
    let stripped: Vec<(Option<String>, Value)> = vals
        .iter()
        .map(|(n, v, _)| (n.clone(), v.clone()))
        .collect();
    select_overload_common(list, &stripped, span)
}

fn select_overload_values(
    list: &[Rc<FunctionDef>],
    vals: &[Value],
    span: Option<Span>,
) -> Result<Rc<FunctionDef>, RuntimeError> {
    let stripped: Vec<(Option<String>, Value)> = vals.iter().map(|v| (None, v.clone())).collect();
    select_overload_common(list, &stripped, span)
}

fn select_overload_common(
    list: &[Rc<FunctionDef>],
    args: &[(Option<String>, Value)],
    span: Option<Span>,
) -> Result<Rc<FunctionDef>, RuntimeError> {
    let mut best_score = 0usize;
    let mut best: Vec<Rc<FunctionDef>> = Vec::new();
    for f in list {
        if let Some(s) = score_runtime_overload(f, args) {
            if s > best_score {
                best_score = s;
                best.clear();
                best.push(Rc::clone(f));
            } else if s == best_score {
                best.push(Rc::clone(f));
            }
        }
    }
    if best.is_empty() {
        return Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!(
                "no matching overload found for '{}'",
                list.first().map(|f| f.name.as_str()).unwrap_or("fn")
            ),
            span,
        ));
    }
    if best.len() > 1 {
        return Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!(
                "ambiguous call to overloaded function '{}'",
                list.first().map(|f| f.name.as_str()).unwrap_or("fn")
            ),
            span,
        ));
    }
    Ok(best.into_iter().next().unwrap())
}

fn deep_copy_value(v: &Value) -> Value {
    match v {
        Value::List(items) => {
            let copied: Vec<Value> = items.borrow().iter().map(deep_copy_value).collect();
            Value::List(Rc::new(RefCell::new(copied)))
        }
        Value::Tuple(items) => Value::Tuple(items.iter().map(deep_copy_value).collect()),
        Value::Set(items) => {
            let copied: Vec<Value> = items.borrow().iter().map(deep_copy_value).collect();
            Value::Set(Rc::new(RefCell::new(copied)))
        }
        Value::Map(pairs) => {
            let copied: Vec<(Value, Value)> = pairs
                .borrow()
                .iter()
                .map(|(k, val)| (deep_copy_value(k), deep_copy_value(val)))
                .collect();
            Value::Map(Rc::new(RefCell::new(copied)))
        }
        Value::Instance(inst) => {
            let ib = inst.borrow();
            let mut copied_fields = HashMap::new();
            for (k, slot) in &ib.fields {
                copied_fields.insert(
                    k.clone(),
                    FieldSlot {
                        value: deep_copy_value(&slot.value),
                        visibility: slot.visibility,
                        type_ann: slot.type_ann.clone(),
                        declaring_class: slot.declaring_class.clone(),
                    },
                );
            }
            Value::Instance(Rc::new(RefCell::new(InstanceObj {
                class_def: Rc::clone(&ib.class_def),
                type_args: ib.type_args.clone(),
                fields: copied_fields,
                initialized: ib.initialized,
                dropped: false,
            })))
        }
        other => other.clone(),
    }
}

/// Extended grapheme cluster count implementing UAX #29 core rules (combining marks,
/// variation selectors, skin tone modifiers, ZWJ emoji sequences, regional indicators, CRLF).
fn grapheme_count(s: &str) -> usize {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return 0;
    }
    let mut count = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        count += 1;
        // Handle CRLF as single cluster
        if chars[i] == '\r' && i + 1 < chars.len() && chars[i + 1] == '\n' {
            i += 2;
            continue;
        }
        // Regional Indicator pair (flag emojis)
        if is_regional_indicator(chars[i]) {
            i += 1;
            if i < chars.len() && is_regional_indicator(chars[i]) {
                i += 1;
            }
            while i < chars.len() && is_extend(chars[i]) {
                i += 1;
            }
            continue;
        }
        i += 1;
        // Consume extending characters and ZWJ chains
        loop {
            while i < chars.len() && is_extend(chars[i]) {
                i += 1;
            }
            if i + 1 < chars.len() && chars[i] == '\u{200D}' {
                i += 2; // skip ZWJ and glued base character
                continue;
            }
            break;
        }
    }
    count
}

fn is_regional_indicator(ch: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&ch)
}

fn is_extend(ch: char) -> bool {
    matches!(
        ch,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FE20}'..='\u{FE2F}'
            | '\u{1F3FB}'..='\u{1F3FF}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

fn expect_arity(
    method: &str,
    args: &[Value],
    expected: usize,
    span: Option<Span>,
) -> Result<(), RuntimeError> {
    if args.len() != expected {
        return Err(RuntimeError::new(
            RuntimeErrorKind::ValueError,
            format!(
                "{}() takes {} argument(s), got {}",
                method,
                expected,
                args.len()
            ),
            span,
        ));
    }
    Ok(())
}

fn expect_str(v: &Value, span: Option<Span>) -> Result<String, RuntimeError> {
    match v {
        Value::S(s) => Ok(s.clone()),
        other => Err(RuntimeError::new(
            RuntimeErrorKind::TypeError,
            format!("expected string 's', found '{}'", other.type_name()),
            span,
        )),
    }
}

fn resolve_index(idx: i64, len: usize, span: Option<Span>) -> Result<usize, RuntimeError> {
    let n = len as i64;
    let actual = if idx < 0 { n + idx } else { idx };
    if actual < 0 || actual >= n {
        return Err(RuntimeError::new(
            RuntimeErrorKind::IndexError,
            format!("index {} out of range (len {})", idx, len),
            span,
        ));
    }
    Ok(actual as usize)
}

fn unknown_method(ty: &str, method: &str, span: Option<Span>) -> RuntimeError {
    RuntimeError::new(
        RuntimeErrorKind::RuntimeError,
        format!("type '{}' has no method '{}'", ty, method),
        span,
    )
}

fn infer_runtime_type_params_bound(
    type_params: &[String],
    params: &[Param],
    bound: &[Option<Value>],
) -> HashMap<String, TypeExpr> {
    let mut map = HashMap::new();
    for (p, val_opt) in params.iter().zip(bound.iter()) {
        if let (Some(ref pat), Some(val)) = (&p.type_ann, val_opt) {
            unify_runtime_val(type_params, pat, val, &mut map);
        }
    }
    map
}

fn unify_runtime_val(
    type_params: &[String],
    pat: &TypeExpr,
    val: &Value,
    out: &mut HashMap<String, TypeExpr>,
) {
    match (pat, val) {
        (TypeExpr::Custom(name), _) if type_params.contains(name) => {
            out.entry(name.clone())
                .or_insert_with(|| value_to_type_expr(val));
        }
        (TypeExpr::List(inner), Value::List(items)) => {
            if let Some(first) = items.borrow().first() {
                unify_runtime_val(type_params, inner, first, out);
            }
        }
        (TypeExpr::Set(inner), Value::Set(items)) => {
            if let Some(first) = items.borrow().first() {
                unify_runtime_val(type_params, inner, first, out);
            }
        }
        (TypeExpr::Map(pk, pv), Value::Map(pairs)) => {
            if let Some((k, v)) = pairs.borrow().first() {
                unify_runtime_val(type_params, pk, k, out);
                unify_runtime_val(type_params, pv, v, out);
            }
        }
        (TypeExpr::Tuple(ps), Value::Tuple(vs)) if ps.len() == vs.len() => {
            for (p, v) in ps.iter().zip(vs.iter()) {
                unify_runtime_val(type_params, p, v, out);
            }
        }
        (TypeExpr::Generic { name, args }, Value::Instance(inst)) => {
            let ib = inst.borrow();
            if ib.class_def.name == *name && args.len() == ib.type_args.len() {
                for (p, ta) in args.iter().zip(ib.type_args.iter()) {
                    if let TypeExpr::Custom(tp) = p {
                        if type_params.contains(tp) {
                            out.entry(tp.clone()).or_insert_with(|| ta.clone());
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn value_to_type_expr(val: &Value) -> TypeExpr {
    match val {
        Value::Ig(_) => TypeExpr::Ig,
        Value::F(_) => TypeExpr::F,
        Value::Big(_) => TypeExpr::Big,
        Value::Cx(_, _) => TypeExpr::Cx,
        Value::C(_) => TypeExpr::C,
        Value::B(_) => TypeExpr::B,
        Value::S(_) => TypeExpr::S,
        Value::Void => TypeExpr::Void,
        Value::List(items) => TypeExpr::List(Box::new(
            items
                .borrow()
                .first()
                .map(value_to_type_expr)
                .unwrap_or(TypeExpr::Void),
        )),
        Value::Set(items) => TypeExpr::Set(Box::new(
            items
                .borrow()
                .first()
                .map(value_to_type_expr)
                .unwrap_or(TypeExpr::Void),
        )),
        Value::Tuple(items) => TypeExpr::Tuple(items.iter().map(value_to_type_expr).collect()),
        Value::Instance(inst) => {
            let ib = inst.borrow();
            if ib.type_args.is_empty() {
                TypeExpr::Custom(ib.class_def.name.clone())
            } else {
                TypeExpr::Generic {
                    name: ib.class_def.name.clone(),
                    args: ib.type_args.clone(),
                }
            }
        }
        other => TypeExpr::Custom(other.type_name().to_string()),
    }
}
