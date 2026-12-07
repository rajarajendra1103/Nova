use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use crate::ast::{
    AugOp, BinaryOp, CallArg, Decorator, DestructPattern, EnumVariantDef, Expr, ExprKind,
    ImportItem, InterfaceMethodSig, MatchPattern, Param, Program, Stmt, StmtKind, TypeExpr,
    UnaryOp, Visibility,
};
use crate::diagnostics::{Diagnostic, DiagnosticKind, Span};
use crate::lexer::Lexer;
use crate::modules::ModuleRegistry;
use crate::parser::Parser;

#[derive(Debug, Clone)]
enum InferredType {
    Known(TypeExpr),
    Dynamic,
    NullLiteral,
}

#[derive(Debug, Clone)]
struct VarBinding {
    is_const: bool,
    static_type: Option<TypeExpr>,
    current_narrowed: Option<TypeExpr>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
struct FnSig {
    type_params: Vec<String>,
    params: Vec<Param>,
    return_type: Option<TypeExpr>,
    body: Vec<Stmt>,
    #[allow(dead_code)]
    is_async: bool,
    visibility: Visibility,
    is_final: bool,
    is_abstract: bool,
    is_static: bool,
    is_classmethod: bool,
    decorators: Vec<Decorator>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
struct ClassInfo {
    name: String,
    type_params: Vec<String>,
    parent: Option<String>,
    parent_type_args: Vec<TypeExpr>,
    interfaces: Vec<String>,
    is_abstract: bool,
    is_final: bool,
    is_frozen: bool,
    is_error: bool,
    fields: HashSet<String>,
    field_types: HashMap<String, TypeExpr>,
    methods: HashMap<String, Vec<FnSig>>,
    abstract_methods: HashSet<String>,
    final_methods: HashSet<String>,
    member_visibilities: HashMap<String, (Visibility, String)>,
    properties_getter: HashSet<String>,
    properties_setter: HashSet<String>,
    nested_classes: HashMap<String, ClassInfo>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
struct InterfaceInfo {
    type_params: Vec<String>,
    methods: Vec<InterfaceMethodSig>,
}

type EnumVariantFields = Vec<(Option<String>, Option<TypeExpr>)>;

#[derive(Debug, Clone)]
#[allow(dead_code)]
struct EnumInfo {
    name: String,
    type_params: Vec<String>,
    variants: HashMap<String, EnumVariantFields>,
    methods: HashMap<String, Vec<FnSig>>,
}

#[derive(Debug, Clone, Default)]
struct ModuleExportsSema {
    name: String,
    vars: HashMap<String, VarBinding>,
    fns: HashMap<String, Vec<FnSig>>,
    classes: HashMap<String, ClassInfo>,
    interfaces: HashMap<String, InterfaceInfo>,
    enums: HashMap<String, EnumInfo>,
}

struct FrameScope {
    vars: HashMap<String, VarBinding>,
    fns: HashMap<String, Vec<FnSig>>,
    classes: HashMap<String, ClassInfo>,
    interfaces: HashMap<String, InterfaceInfo>,
    enums: HashMap<String, EnumInfo>,
    modules: HashMap<String, ModuleExportsSema>,
}

impl FrameScope {
    fn new() -> Self {
        Self {
            vars: HashMap::new(),
            fns: HashMap::new(),
            classes: HashMap::new(),
            interfaces: HashMap::new(),
            enums: HashMap::new(),
            modules: HashMap::new(),
        }
    }
}

/// Semantic analyzer and hybrid static/dynamic type checker for Nova.
pub struct SemanticAnalyzer {
    frames: Vec<FrameScope>,
    builtins: HashSet<String>,
    loop_depth: usize,
    in_handler_depth: usize,
    unsafe_depth: usize,
    raw_mem_bindings: HashSet<String>,
    fn_return_stack: Vec<Option<TypeExpr>>,
    fn_is_async_stack: Vec<bool>,
    current_class_stack: Vec<String>,
    in_init_stack: Vec<bool>,
    base_dir: Option<PathBuf>,
    loading_modules: HashSet<String>,
    checked_modules: HashMap<String, ModuleExportsSema>,
    errors: Vec<Diagnostic>,
}

impl Default for SemanticAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl SemanticAnalyzer {
    pub fn new() -> Self {
        let builtins = [
            "print",
            "input",
            "len",
            "type",
            "ig",
            "f",
            "s",
            "b",
            "c",
            "big",
            "cx",
            "abs",
            "min",
            "max",
            "sum",
            "round",
            "list",
            "tuple",
            "set",
            "map",
            "sorted",
            "dsorted",
            "swap",
            "deepcopy",
            "grapheme_len",
            "filter",
            "reduce",
            "any",
            "all",
            // Concurrency & sync stdlib
            "send",
            "receive",
            "try_receive",
            "recv_timeout",
            "Channel",
            "Mutex",
            "Atomic",
            "Semaphore",
            "CancellationToken",
            "await_all",
            "await_any",
            "await_timeout",
            // Reflection & special-method builtins
            "next",
            "str",
            "repr",
            "isinstance",
            "issubclass",
            "hasattr",
            "getattr",
            "setattr",
            "delattr",
            "dir",
            "hash",
            // Built-in error constructors
            "Error",
            "RuntimeError",
            "DivisionError",
            "OverflowError",
            "IndexError",
            "KeyError",
            "NameError",
            "TypeError",
            "ValueError",
            "FileError",
            "ImportError",
            "EmptyCollectionError",
            "StopIteration",
            "AssertionError",
            "MemoryError",
            "CancelledError",
            "TimeoutError",
            // Assertions
            "assert",
            "assert_eq",
            // Memory control builtins
            "drop",
            "Weak",
            "weak",
            // Built-in namespaces
            "parallel",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        Self::with_base_opt(builtins, None)
    }

    pub fn new_in_dir(base_dir: PathBuf) -> Self {
        let mut s = Self::new();
        s.base_dir = Some(base_dir);
        s
    }

    fn with_base_opt(builtins: HashSet<String>, base_dir: Option<PathBuf>) -> Self {
        Self {
            frames: vec![FrameScope::new()],
            builtins,
            loop_depth: 0,
            in_handler_depth: 0,
            unsafe_depth: 0,
            raw_mem_bindings: HashSet::new(),
            fn_return_stack: Vec::new(),
            fn_is_async_stack: Vec::new(),
            current_class_stack: Vec::new(),
            in_init_stack: Vec::new(),
            base_dir,
            loading_modules: HashSet::new(),
            checked_modules: HashMap::new(),
            errors: Vec::new(),
        }
    }

    pub fn check(mut self, program: &Program) -> Result<(), Vec<Diagnostic>> {
        self.check_incremental(program)
    }

    pub fn check_incremental(&mut self, program: &Program) -> Result<(), Vec<Diagnostic>> {
        self.errors.clear();
        self.predeclare_functions(&program.statements);
        for stmt in &program.statements {
            self.check_stmt(stmt);
        }
        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(std::mem::take(&mut self.errors))
        }
    }

    fn predeclare_functions(&mut self, stmts: &[Stmt]) {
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
                    visibility,
                    is_final,
                    decorators,
                } => {
                    if let Err(msg) = validate_params(params) {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::SemanticError,
                            msg,
                            Some(target.span),
                        ));
                    }
                    let new_sig = FnSig {
                        type_params: type_params.clone(),
                        params: params.clone(),
                        return_type: return_type.clone(),
                        body: body.clone(),
                        is_async: *is_async,
                        visibility: *visibility,
                        is_final: *is_final,
                        is_abstract: decorators.contains(&Decorator::Abstract),
                        is_static: decorators.contains(&Decorator::StaticMethod),
                        is_classmethod: decorators.contains(&Decorator::ClassMethod),
                        decorators: decorators.clone(),
                    };
                    let list = self
                        .frames
                        .last_mut()
                        .unwrap()
                        .fns
                        .entry(name.clone())
                        .or_default();
                    let param_sig: Vec<Option<TypeExpr>> =
                        params.iter().map(|p| p.type_ann.clone()).collect();
                    if list.iter().any(|existing| {
                        existing
                            .params
                            .iter()
                            .map(|p| p.type_ann.clone())
                            .collect::<Vec<_>>()
                            == param_sig
                    }) {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::SemanticError,
                            format!(
                                "conflicting overload for '{}': parameter signature already defined (return type alone cannot distinguish overloads)",
                                name
                            ),
                            Some(target.span),
                        ));
                    } else {
                        list.push(new_sig);
                    }
                }
                StmtKind::InterfaceDecl {
                    name,
                    type_params,
                    methods,
                } => {
                    self.frames.last_mut().unwrap().interfaces.insert(
                        name.clone(),
                        InterfaceInfo {
                            type_params: type_params.clone(),
                            methods: methods.clone(),
                        },
                    );
                }
                StmtKind::Import(item) => {
                    self.apply_import_to_current_frame(item, target.span, true);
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
                    let info = self.build_class_info_sema(
                        name,
                        type_params,
                        parent.as_deref(),
                        parent_type_args,
                        interfaces,
                        *is_abstract,
                        *is_final,
                        *is_frozen,
                        body,
                        target.span,
                    );
                    self.frames
                        .last_mut()
                        .unwrap()
                        .classes
                        .insert(name.clone(), info);
                }
                StmtKind::EnumDecl {
                    name,
                    type_params,
                    variants,
                    methods,
                } => {
                    let einfo = self.build_enum_info_sema(
                        name,
                        type_params,
                        variants,
                        methods,
                        target.span,
                    );
                    self.frames
                        .last_mut()
                        .unwrap()
                        .enums
                        .insert(name.clone(), einfo);
                }
                _ => {}
            }
        }
    }

    fn check_stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Assign {
                name,
                is_const,
                type_ann,
                value,
                ..
            } => {
                let val_type = self.check_expr(value);
                let frame = self.frames.last().unwrap();

                if let Some(existing) = frame.vars.get(name).cloned() {
                    if existing.is_const {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::SemanticError,
                            format!("cannot reassign constant '{}'", name),
                            Some(stmt.span),
                        ));
                        return;
                    }
                    if *is_const {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::SemanticError,
                            format!("cannot redeclare '{}' as 'cont'", name),
                            Some(stmt.span),
                        ));
                        return;
                    }
                    if let Some(new_ann) = type_ann {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::SemanticError,
                            format!(
                                "variable '{}' already has a declaration in this scope",
                                name
                            ),
                            Some(stmt.span),
                        ));
                        let _ = new_ann;
                        return;
                    }
                    if let Some(ref expected) = existing.static_type {
                        if let Err(msg) = self.check_assignable(expected, &val_type) {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::TypeError,
                                msg,
                                Some(stmt.span),
                            ));
                        }
                    }
                    if let Some(binding) = self.frames.last_mut().unwrap().vars.get_mut(name) {
                        binding.current_narrowed = if existing.static_type.is_none() {
                            match &val_type {
                                InferredType::Known(
                                    ty @ (TypeExpr::Custom(_) | TypeExpr::Generic { .. }),
                                ) => Some(ty.clone()),
                                _ => None,
                            }
                        } else {
                            None
                        };
                    }
                } else {
                    if let Some(expected) = type_ann {
                        if *expected == TypeExpr::C {
                            if let ExprKind::Str(lit) = &value.kind {
                                if lit.chars().count() != 1 {
                                    self.errors.push(Diagnostic::new(
                                        DiagnosticKind::TypeError,
                                        format!(
                                            "type mismatch: character type 'c' requires a single character, found string of length {}",
                                            lit.chars().count()
                                        ),
                                        Some(stmt.span),
                                    ));
                                }
                            }
                        }
                        if let Err(msg) = self.check_assignable(expected, &val_type) {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::TypeError,
                                msg,
                                Some(stmt.span),
                            ));
                        }
                    }
                    let inferred_custom = if type_ann.is_none() {
                        match &val_type {
                            InferredType::Known(
                                ty @ (TypeExpr::Custom(_) | TypeExpr::Generic { .. }),
                            ) => Some(ty.clone()),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    self.frames.last_mut().unwrap().vars.insert(
                        name.clone(),
                        VarBinding {
                            is_const: *is_const,
                            static_type: type_ann.clone(),
                            current_narrowed: inferred_custom,
                        },
                    );
                }
            }
            StmtKind::TupleUnpack { names, value } => {
                let _ = self.check_expr(value);
                let frame = self.frames.last_mut().unwrap();
                for name in names {
                    if let Some(existing) = frame.vars.get_mut(name) {
                        if existing.is_const {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::SemanticError,
                                format!("cannot reassign constant '{}'", name),
                                Some(stmt.span),
                            ));
                        }
                    } else {
                        frame.vars.insert(
                            name.clone(),
                            VarBinding {
                                is_const: false,
                                static_type: None,
                                current_narrowed: None,
                            },
                        );
                    }
                }
            }
            StmtKind::DestructAssign {
                pattern,
                is_const,
                value,
            } => {
                let _ = self.check_expr(value);
                self.bind_destruct_pattern_sema(pattern, *is_const, stmt.span, None);
            }
            StmtKind::IndexAssign {
                target,
                index,
                value,
            } => {
                let _tty = self.check_expr(target);
                let _ity = self.check_expr(index);
                let _vty = self.check_expr(value);
            }
            StmtKind::FieldAssign {
                target,
                field,
                visibility: _,
                type_ann,
                value,
            } => {
                let tty = self.check_expr(target);
                let vty = self.check_expr(value);
                if let Some(expected) = type_ann {
                    if let Err(msg) = self.check_assignable(expected, &vty) {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::TypeError,
                            msg,
                            Some(stmt.span),
                        ));
                    }
                }
                if let InferredType::Known(ref tty_concrete) = tty {
                    if let Some((cls_name, type_map)) = self.resolve_type_subst(tty_concrete) {
                        if let Some(cinfo) = self.lookup_class(&cls_name).cloned() {
                            if cinfo.is_frozen && self.in_init_stack.last().copied() != Some(true) {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::TypeError,
                                    format!(
                                        "cannot modify attribute '{}' on frozen class '{}'",
                                        field, cls_name
                                    ),
                                    Some(stmt.span),
                                ));
                            }
                            if cinfo.properties_getter.contains(field)
                                && !cinfo.properties_setter.contains(field)
                            {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::SemanticError,
                                    format!(
                                        "property '{}.{}' is read-only (no @setter defined)",
                                        cls_name, field
                                    ),
                                    Some(stmt.span),
                                ));
                            }
                            if type_ann.is_none() {
                                if let Some(ft) = cinfo.field_types.get(field) {
                                    let expected_ft = ft.substitute(&type_map);
                                    if let Err(msg) = self.check_assignable(&expected_ft, &vty) {
                                        self.errors.push(Diagnostic::new(
                                            DiagnosticKind::TypeError,
                                            msg,
                                            Some(stmt.span),
                                        ));
                                    }
                                }
                            }
                            self.check_member_visibility(&cinfo, field, stmt.span);
                        }
                    }
                }
            }
            StmtKind::Check {
                branches,
                else_body,
            } => {
                for (cond, body) in branches {
                    let cond_ty = self.check_expr(cond);
                    if let InferredType::Known(t) = &cond_ty {
                        if *t != TypeExpr::B {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::TypeError,
                                format!("check condition must be boolean 'b', found '{}'", t),
                                Some(cond.span),
                            ));
                        }
                    }
                    for s in body {
                        self.check_stmt(s);
                    }
                }
                if let Some(eb) = else_body {
                    for s in eb {
                        self.check_stmt(s);
                    }
                }
            }
            StmtKind::Match { subject, arms } => {
                let _ = self.check_expr(subject);
                let mut seen_patterns: Vec<MatchPattern> = Vec::new();
                let mut seen_wildcard = false;
                for (pat, guard, arm_span, body) in arms {
                    if seen_wildcard {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::SemanticError,
                            "unreachable match arm after '_' default pattern",
                            Some(*arm_span),
                        ));
                    }
                    if guard.is_none()
                        && matches!(pat, MatchPattern::Wildcard | MatchPattern::Binding(_))
                    {
                        seen_wildcard = true;
                    } else if guard.is_none()
                        && matches!(
                            pat,
                            MatchPattern::Int(_)
                                | MatchPattern::Float(_)
                                | MatchPattern::Bool(_)
                                | MatchPattern::Str(_)
                                | MatchPattern::Null
                        )
                        && seen_patterns.iter().any(|p| p == pat)
                    {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::SemanticError,
                            "duplicate unreachable pattern in match statement",
                            Some(*arm_span),
                        ));
                    } else if guard.is_none() {
                        seen_patterns.push(pat.clone());
                    }
                    let mut saved = Vec::new();
                    self.bind_match_pattern_sema(pat, &mut saved);
                    if let Some(g) = guard {
                        let gty = self.check_expr(g);
                        if let InferredType::Known(t) = gty {
                            if t != TypeExpr::B {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::TypeError,
                                    format!(
                                        "match guard condition must be boolean 'b', found '{}'",
                                        t
                                    ),
                                    Some(g.span),
                                ));
                            }
                        }
                    }
                    for s in body {
                        self.check_stmt(s);
                    }
                    self.restore_bindings_sema(saved);
                }
            }
            StmtKind::AugAssign { name, op, value } => {
                let val_type = self.check_expr(value);
                let Some(binding) = self.lookup_var_in_current_frame(name).cloned() else {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::NameError,
                        format!(
                            "cannot apply augmented assignment to undefined local variable '{}'",
                            name
                        ),
                        Some(stmt.span),
                    ));
                    return;
                };
                if binding.is_const {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        format!("cannot reassign constant '{}'", name),
                        Some(stmt.span),
                    ));
                    return;
                }
                if let Some(ref st) = binding.static_type {
                    let (fwd, rev): (&[&str], &[&str]) = match op {
                        AugOp::Add => (&["add"], &["radd"]),
                        AugOp::Sub => (&["sub"], &["rsub"]),
                        AugOp::Mul => (&["mul"], &["rmul"]),
                        AugOp::Div => (&["div"], &["rdiv"]),
                        AugOp::FloorDiv => (&["floordiv"], &[]),
                        AugOp::Mod => (&["mod"], &[]),
                    };
                    let lhs_ty = InferredType::Known(st.clone());
                    if st.is_optional() {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::TypeError,
                            format!(
                                "cannot mutate optional variable '{}' without a null check",
                                name
                            ),
                            Some(stmt.span),
                        ));
                    } else if self
                        .lookup_operator_return(&lhs_ty, Some(&val_type), fwd, rev)
                        .is_some()
                    {
                        // Overloaded operator method exists on target or rhs type
                    } else if matches!(op, AugOp::Div) && *st == TypeExpr::Ig {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::TypeError,
                            format!("'/=' produces float 'f', which cannot be assigned to 'ig' variable '{}'; use '//='", name),
                            Some(stmt.span),
                        ));
                    } else if !st.is_numeric() {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::TypeError,
                            format!("augmented numeric assignment is invalid for type '{}'", st),
                            Some(stmt.span),
                        ));
                    } else if let InferredType::Known(rhs_ty) = val_type {
                        if !rhs_ty.is_numeric() {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::TypeError,
                                format!(
                                    "expected numeric value on right-hand side, found '{}'",
                                    rhs_ty
                                ),
                                Some(value.span),
                            ));
                        }
                    }
                }
            }
            StmtKind::If {
                branches,
                else_body,
            } => {
                for (cond, body) in branches {
                    let cond_ty = self.check_expr(cond);
                    if let InferredType::Known(t) = &cond_ty {
                        if *t != TypeExpr::B {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::TypeError,
                                format!("if condition must be boolean 'b', found '{}'", t),
                                Some(cond.span),
                            ));
                        }
                    }
                    let narrowed = extract_not_null_var(cond);
                    let saved = narrowed
                        .as_ref()
                        .and_then(|v| self.apply_non_null_narrowing(v));
                    for s in body {
                        self.check_stmt(s);
                    }
                    if let Some((var, prev)) = saved {
                        self.restore_narrowing(&var, prev);
                    }
                }
                if let Some(eb) = else_body {
                    for s in eb {
                        self.check_stmt(s);
                    }
                }
            }
            StmtKind::While { cond, body } => {
                let cond_ty = self.check_expr(cond);
                if let InferredType::Known(t) = &cond_ty {
                    if *t != TypeExpr::B {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::TypeError,
                            format!("while condition must be boolean 'b', found '{}'", t),
                            Some(cond.span),
                        ));
                    }
                }
                self.loop_depth += 1;
                for s in body {
                    self.check_stmt(s);
                }
                self.loop_depth -= 1;
            }
            StmtKind::For {
                var,
                var_pattern,
                iter,
                filter,
                body,
            } => {
                if let Some(pat) = var_pattern {
                    let _ = self.check_expr(iter);
                    let mut saved = Vec::new();
                    self.bind_destruct_pattern_sema(pat, false, stmt.span, Some(&mut saved));
                    if let Some(f_expr) = filter {
                        let ft = self.check_expr(f_expr);
                        if let InferredType::Known(t) = ft {
                            if t != TypeExpr::B {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::TypeError,
                                    format!(
                                        "for filter condition must be boolean 'b', found '{}'",
                                        t
                                    ),
                                    Some(f_expr.span),
                                ));
                            }
                        }
                    }
                    self.loop_depth += 1;
                    for s in body {
                        self.check_stmt(s);
                    }
                    self.loop_depth -= 1;
                    self.restore_bindings_sema(saved);
                } else {
                    self.check_for_common(var, iter, filter.as_ref(), body);
                }
            }
            StmtKind::ParallelFor {
                var,
                iter,
                filter,
                body,
            } => {
                let mut outer_vars: HashSet<String> = self
                    .frames
                    .iter()
                    .flat_map(|f| f.vars.keys().cloned())
                    .collect();
                outer_vars.remove(var);
                self.check_for_common(var, iter, filter.as_ref(), body);
                let mut aliases = HashMap::new();
                self.check_parallel_block(body, &outer_vars, &mut aliases);
            }
            StmtKind::FnDecl {
                name: _,
                params,
                return_type,
                body,
                is_async,
                decorators,
                ..
            } => {
                for dec in decorators {
                    if let Decorator::Custom(dec_expr) = dec {
                        let _ = self.check_expr(dec_expr);
                    }
                }
                let mut frame = FrameScope::new();
                for p in params {
                    if let Some(def) = &p.default {
                        let def_ty = self.check_expr(def);
                        if let Some(ann) = &p.type_ann {
                            if let Err(msg) = self.check_assignable(ann, &def_ty) {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::TypeError,
                                    format!("default value for parameter '{}': {}", p.name, msg),
                                    Some(p.span),
                                ));
                            }
                        }
                    }
                    frame.vars.insert(
                        p.name.clone(),
                        VarBinding {
                            is_const: false,
                            static_type: p.type_ann.clone(),
                            current_narrowed: None,
                        },
                    );
                }
                self.frames.push(frame);
                self.predeclare_functions(body);
                self.fn_return_stack.push(return_type.clone());
                self.fn_is_async_stack.push(*is_async);
                self.in_init_stack.push(false);
                let saved_loop_depth = self.loop_depth;
                self.loop_depth = 0;

                for s in body {
                    self.check_stmt(s);
                }

                if let Some(ret) = return_type {
                    if *ret != TypeExpr::Void
                        && !stmts_contain_yield(body)
                        && !guarantees_return(body)
                    {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::SemanticError,
                            format!(
                                "non-void function with return type '{}' must return a value on every reachable path",
                                ret
                            ),
                            Some(stmt.span),
                        ));
                    }
                }

                self.loop_depth = saved_loop_depth;
                self.in_init_stack.pop();
                self.fn_is_async_stack.pop();
                self.fn_return_stack.pop();
                self.frames.pop();
            }
            StmtKind::InterfaceDecl { .. } | StmtKind::Pass => {}
            StmtKind::ClassDecl {
                name,
                type_params,
                parent: _,
                decorators,
                body,
                ..
            } => {
                for dec in decorators {
                    if let Decorator::Custom(dec_expr) = dec {
                        let _ = self.check_expr(dec_expr);
                    }
                }
                self.current_class_stack.push(name.clone());
                let self_ty = if type_params.is_empty() {
                    TypeExpr::Custom(name.clone())
                } else {
                    TypeExpr::Generic {
                        name: name.clone(),
                        args: type_params
                            .iter()
                            .map(|tp| TypeExpr::Custom(tp.clone()))
                            .collect(),
                    }
                };
                for item in body {
                    match &item.kind {
                        StmtKind::Assign { value, .. } => {
                            self.check_expr(value);
                        }
                        StmtKind::Import(item) => {
                            self.apply_import_to_current_frame(item, stmt.span, true);
                        }
                        StmtKind::ClassDecl { .. } => {
                            // Nested class checked in enclosing class namespace
                            self.predeclare_functions(std::slice::from_ref(item));
                            self.check_stmt(item);
                        }
                        StmtKind::FnDecl {
                            name: mname,
                            params,
                            return_type,
                            body: mbody,
                            is_async,
                            decorators,
                            ..
                        } => {
                            for dec in decorators {
                                if let Decorator::Custom(dec_expr) = dec {
                                    let _ = self.check_expr(dec_expr);
                                }
                            }
                            let is_static = decorators.contains(&Decorator::StaticMethod);
                            let is_clsmethod = decorators.contains(&Decorator::ClassMethod);
                            let mut frame = FrameScope::new();
                            if !is_static && !is_clsmethod {
                                frame.vars.insert(
                                    "self".to_string(),
                                    VarBinding {
                                        is_const: true,
                                        static_type: Some(self_ty.clone()),
                                        current_narrowed: None,
                                    },
                                );
                            }
                            for p in params {
                                if p.name == "self" && !is_static && !is_clsmethod {
                                    continue;
                                }
                                if let Some(def) = &p.default {
                                    let _ = self.check_expr(def);
                                }
                                frame.vars.insert(
                                    p.name.clone(),
                                    VarBinding {
                                        is_const: false,
                                        static_type: p.type_ann.clone(),
                                        current_narrowed: None,
                                    },
                                );
                            }
                            self.frames.push(frame);
                            self.predeclare_functions(mbody);
                            self.fn_return_stack.push(return_type.clone());
                            self.fn_is_async_stack.push(*is_async);
                            self.in_init_stack.push(mname == "init");
                            let saved_loop_depth = self.loop_depth;
                            self.loop_depth = 0;
                            for s in mbody {
                                self.check_stmt(s);
                            }
                            self.loop_depth = saved_loop_depth;
                            self.in_init_stack.pop();
                            self.fn_is_async_stack.pop();
                            self.fn_return_stack.pop();
                            self.frames.pop();
                        }
                        _ => self.check_stmt(item),
                    }
                }
                self.current_class_stack.pop();
            }
            StmtKind::EnumDecl {
                name,
                type_params,
                variants,
                methods,
            } => {
                let mut seen_variants = HashSet::new();
                for v in variants {
                    if !seen_variants.insert(v.name.clone()) {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::SemanticError,
                            format!("duplicate variant '{}' in enum '{}'", v.name, name),
                            Some(v.span),
                        ));
                    }
                    if let Some(val_expr) = &v.value {
                        let _ = self.check_expr(val_expr);
                    }
                }
                let self_ty = if type_params.is_empty() {
                    TypeExpr::Custom(name.clone())
                } else {
                    TypeExpr::Generic {
                        name: name.clone(),
                        args: type_params
                            .iter()
                            .map(|tp| TypeExpr::Custom(tp.clone()))
                            .collect(),
                    }
                };
                self.current_class_stack.push(name.clone());
                for m in methods {
                    if let StmtKind::FnDecl {
                        params,
                        return_type,
                        body: mbody,
                        is_async,
                        decorators,
                        ..
                    } = &m.kind
                    {
                        for dec in decorators {
                            if let Decorator::Custom(dec_expr) = dec {
                                let _ = self.check_expr(dec_expr);
                            }
                        }
                        let is_static = decorators.contains(&Decorator::StaticMethod);
                        let is_clsmethod = decorators.contains(&Decorator::ClassMethod);
                        let mut frame = FrameScope::new();
                        if !is_static && !is_clsmethod {
                            frame.vars.insert(
                                "self".to_string(),
                                VarBinding {
                                    is_const: true,
                                    static_type: Some(self_ty.clone()),
                                    current_narrowed: None,
                                },
                            );
                        }
                        for p in params {
                            if p.name == "self" && !is_static && !is_clsmethod {
                                continue;
                            }
                            if let Some(def) = &p.default {
                                let _ = self.check_expr(def);
                            }
                            frame.vars.insert(
                                p.name.clone(),
                                VarBinding {
                                    is_const: false,
                                    static_type: p.type_ann.clone(),
                                    current_narrowed: None,
                                },
                            );
                        }
                        self.frames.push(frame);
                        self.predeclare_functions(mbody);
                        self.fn_return_stack.push(return_type.clone());
                        self.fn_is_async_stack.push(*is_async);
                        self.in_init_stack.push(false);
                        let saved_loop_depth = self.loop_depth;
                        self.loop_depth = 0;
                        for s in mbody {
                            self.check_stmt(s);
                        }
                        self.loop_depth = saved_loop_depth;
                        self.in_init_stack.pop();
                        self.fn_is_async_stack.pop();
                        self.fn_return_stack.pop();
                        self.frames.pop();
                    }
                }
                self.current_class_stack.pop();
            }
            StmtKind::Yield { value } => {
                if self.fn_return_stack.is_empty() {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        "'yield' cannot appear outside a function",
                        Some(stmt.span),
                    ));
                }
                if let Some(v) = value {
                    let _ = self.check_expr(v);
                }
            }
            StmtKind::Try {
                body,
                handlers,
                finally_body,
            } => {
                for s in body {
                    self.check_stmt(s);
                }
                let mut seen_generic = false;
                for h in handlers {
                    if seen_generic {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::SemanticError,
                            "generic 'handle:' clause must be the last handler",
                            Some(h.span),
                        ));
                    }
                    if let Some(ref err_ty) = h.error_type {
                        if crate::runtime::RuntimeErrorKind::from_name(err_ty).is_none()
                            && !self.lookup_class(err_ty).is_some_and(|c| c.is_error)
                        {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::NameError,
                                format!("unknown error type '{}' in handle clause", err_ty),
                                Some(h.span),
                            ));
                        }
                    } else {
                        seen_generic = true;
                    }
                    let prev_binding = h.binding.as_ref().and_then(|b| {
                        self.frames.last_mut().unwrap().vars.insert(
                            b.clone(),
                            VarBinding {
                                is_const: false,
                                static_type: None,
                                current_narrowed: None,
                            },
                        )
                    });
                    self.in_handler_depth += 1;
                    for s in &h.body {
                        self.check_stmt(s);
                    }
                    self.in_handler_depth -= 1;
                    if let Some(ref b) = h.binding {
                        if let Some(old) = prev_binding {
                            self.frames.last_mut().unwrap().vars.insert(b.clone(), old);
                        } else {
                            self.frames.last_mut().unwrap().vars.remove(b);
                        }
                    }
                }
                if let Some(fb) = finally_body {
                    for s in fb {
                        self.check_stmt(s);
                    }
                }
            }
            StmtKind::Unsafe { body } => {
                self.unsafe_depth += 1;
                for s in body {
                    self.check_stmt(s);
                }
                self.unsafe_depth -= 1;
            }
            StmtKind::Arena { binding, body } => {
                let prev = binding.as_ref().and_then(|b| {
                    self.frames.last_mut().unwrap().vars.insert(
                        b.clone(),
                        VarBinding {
                            is_const: false,
                            static_type: Some(TypeExpr::Custom("Arena".to_string())),
                            current_narrowed: None,
                        },
                    )
                });
                for s in body {
                    self.check_stmt(s);
                }
                if let Some(ref b) = binding {
                    if let Some(old) = prev {
                        self.frames.last_mut().unwrap().vars.insert(b.clone(), old);
                    } else {
                        self.frames.last_mut().unwrap().vars.remove(b);
                    }
                }
            }
            StmtKind::Throw { expr } => {
                if let Some(e) = expr {
                    self.check_expr(e);
                } else if self.in_handler_depth == 0 {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        "bare 'throw' without an expression can only be used inside a 'handle' block",
                        Some(stmt.span),
                    ));
                }
            }
            StmtKind::Import(item) => {
                if self.frames.len() > 1 {
                    self.apply_import_to_current_frame(item, stmt.span, true);
                }
            }
            StmtKind::Export(inner) => {
                if self.frames.len() != 1 {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        "'export' is only allowed at module top level",
                        Some(stmt.span),
                    ));
                }
                self.check_stmt(inner);
            }
            StmtKind::Return { values } => {
                if self.fn_return_stack.is_empty() {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        "'return' cannot appear outside a function",
                        Some(stmt.span),
                    ));
                    for v in values {
                        self.check_expr(v);
                    }
                    return;
                }

                if self.in_init_stack.last().copied() == Some(true) && !values.is_empty() {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        "constructor 'init' cannot return a value".to_string(),
                        Some(stmt.span),
                    ));
                }
                let val_types: Vec<InferredType> =
                    values.iter().map(|v| self.check_expr(v)).collect();
                let expected = self.fn_return_stack.last().unwrap().clone();
                if let Some(ret_ty) = expected {
                    match ret_ty {
                        TypeExpr::Void => {
                            if !val_types.is_empty() {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::TypeError,
                                    "void function cannot return a value",
                                    Some(stmt.span),
                                ));
                            }
                        }
                        TypeExpr::Tuple(ref expected_elems) => {
                            if val_types.len() != expected_elems.len() {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::TypeError,
                                    format!(
                                        "expected {} return values for tuple type '{}', found {}",
                                        expected_elems.len(),
                                        ret_ty,
                                        val_types.len()
                                    ),
                                    Some(stmt.span),
                                ));
                            } else {
                                for (exp, got) in expected_elems.iter().zip(val_types.iter()) {
                                    if let Err(msg) = self.check_assignable(exp, got) {
                                        self.errors.push(Diagnostic::new(
                                            DiagnosticKind::TypeError,
                                            msg,
                                            Some(stmt.span),
                                        ));
                                    }
                                }
                            }
                        }
                        ref single_ty => {
                            if val_types.is_empty() {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::TypeError,
                                    format!("expected return value of type '{}'", single_ty),
                                    Some(stmt.span),
                                ));
                            } else if val_types.len() == 1 {
                                if let Err(msg) = self.check_assignable(single_ty, &val_types[0]) {
                                    self.errors.push(Diagnostic::new(
                                        DiagnosticKind::TypeError,
                                        msg,
                                        Some(stmt.span),
                                    ));
                                }
                            } else {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::TypeError,
                                    format!(
                                        "cannot return {} values for non-tuple return type '{}'",
                                        val_types.len(),
                                        single_ty
                                    ),
                                    Some(stmt.span),
                                ));
                            }
                        }
                    }
                }
            }
            StmtKind::Skip => {
                if self.loop_depth == 0 {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        "'skip' can only be used inside a loop",
                        Some(stmt.span),
                    ));
                }
            }
            StmtKind::Stop => {
                if self.loop_depth == 0 {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        "'stop' can only be used inside a loop",
                        Some(stmt.span),
                    ));
                }
            }
            StmtKind::ExprStmt(expr) => {
                self.check_expr(expr);
            }
        }
    }

    fn check_expr(&mut self, expr: &Expr) -> InferredType {
        match &expr.kind {
            ExprKind::Int(_) => InferredType::Known(TypeExpr::Ig),
            ExprKind::BigInt(_) => InferredType::Known(TypeExpr::Big),
            ExprKind::Float(_) => InferredType::Known(TypeExpr::F),
            ExprKind::Imag(_) => InferredType::Known(TypeExpr::Cx),
            ExprKind::Bool(_) => InferredType::Known(TypeExpr::B),
            ExprKind::Str(_) => InferredType::Known(TypeExpr::S),
            ExprKind::Null => InferredType::NullLiteral,
            ExprKind::Await(inner) => {
                if self.fn_is_async_stack.last() == Some(&false) {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        "'await' cannot be used inside a synchronous function; declare it 'async fn'",
                        Some(expr.span),
                    ));
                }
                let _ = self.check_expr(inner);
                InferredType::Dynamic
            }
            ExprKind::Spawn(inner) => {
                let _ = self.check_expr(inner);
                InferredType::Dynamic
            }
            ExprKind::ChannelInit(ty) => match ty {
                Some(inner) => InferredType::Known(TypeExpr::Channel(Box::new(inner.clone()))),
                None => InferredType::Dynamic,
            },
            ExprKind::List(items) => {
                for item in items {
                    self.check_expr(item);
                }
                InferredType::Dynamic
            }
            ExprKind::Tuple(items) => {
                let mut tys = Vec::with_capacity(items.len());
                for item in items {
                    match self.check_expr(item) {
                        InferredType::Known(t) => tys.push(t),
                        _ => return InferredType::Dynamic,
                    }
                }
                InferredType::Known(TypeExpr::Tuple(tys))
            }
            ExprKind::Set(items) => {
                for item in items {
                    self.check_expr(item);
                }
                InferredType::Dynamic
            }
            ExprKind::Map(pairs) => {
                for (k, v) in pairs {
                    self.check_expr(k);
                    self.check_expr(v);
                }
                InferredType::Dynamic
            }
            ExprKind::Ident(name) => {
                if let Some(binding) = self.lookup_var_any_frame(name) {
                    if let Some(narrowed) = &binding.current_narrowed {
                        InferredType::Known(narrowed.clone())
                    } else if let Some(st) = &binding.static_type {
                        InferredType::Known(st.clone())
                    } else {
                        InferredType::Dynamic
                    }
                } else if let Some(sigs) = self.lookup_fn_overloads(name).cloned() {
                    let _ = sigs;
                    InferredType::Dynamic
                } else if self.lookup_class(name).is_some()
                    || self.lookup_interface(name).is_some()
                    || self.lookup_enum(name).is_some()
                    || self.builtins.contains(name)
                {
                    InferredType::Dynamic
                } else {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::NameError,
                        format!("undefined variable '{}'", name),
                        Some(expr.span),
                    ));
                    InferredType::Dynamic
                }
            }
            ExprKind::Super => {
                if let Some(cur_cls) = self.current_class_stack.last().cloned() {
                    if let Some(cinfo) = self.lookup_class(&cur_cls) {
                        if let Some(ref p) = cinfo.parent {
                            let st = if cinfo.parent_type_args.is_empty() {
                                TypeExpr::Custom(p.clone())
                            } else {
                                TypeExpr::Generic {
                                    name: p.clone(),
                                    args: cinfo.parent_type_args.clone(),
                                }
                            };
                            return InferredType::Known(st);
                        }
                    }
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        format!("class '{}' has no parent class for 'super'", cur_cls),
                        Some(expr.span),
                    ));
                } else {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        "'super' can only be used inside a class method",
                        Some(expr.span),
                    ));
                }
                InferredType::Dynamic
            }
            ExprKind::Unary { op, expr: inner } => {
                let t = self.check_expr(inner);
                match op {
                    UnaryOp::Neg => match t {
                        InferredType::Known(ref ty) if ty.is_optional() => {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::TypeError,
                                format!(
                                    "cannot negate optional type '{}' without a null check",
                                    ty
                                ),
                                Some(expr.span),
                            ));
                            InferredType::Dynamic
                        }
                        InferredType::Known(ref ty) if ty.is_numeric() => t,
                        InferredType::Known(_) => {
                            if let Some(op_ret) =
                                self.lookup_operator_return(&t, None, &["neg"], &[])
                            {
                                op_ret
                            } else if let InferredType::Known(ty) = t {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::TypeError,
                                    format!("unary '-' requires numeric operand, found '{}'", ty),
                                    Some(expr.span),
                                ));
                                InferredType::Dynamic
                            } else {
                                InferredType::Dynamic
                            }
                        }
                        _ => InferredType::Dynamic,
                    },
                    UnaryOp::Not => {
                        if let InferredType::Known(ty) = t {
                            if ty != TypeExpr::B {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::TypeError,
                                    format!("'not' requires boolean 'b' operand, found '{}'", ty),
                                    Some(expr.span),
                                ));
                            }
                        }
                        InferredType::Known(TypeExpr::B)
                    }
                }
            }
            ExprKind::Binary { left, op, right } => self.check_binary(left, *op, right, expr.span),
            ExprKind::GenericInst { target, .. } => {
                self.check_expr(target);
                InferredType::Dynamic
            }
            ExprKind::Call { callee, args } => {
                let arg_types: Vec<InferredType> =
                    args.iter().map(|a| self.check_expr(&a.value)).collect();

                if let ExprKind::GenericInst { target, type_args } = &callee.kind {
                    if let ExprKind::Ident(name) = &target.kind {
                        if let Some(sigs) = self.lookup_fn_overloads(name).cloned() {
                            return self.resolve_generic_fn_call(
                                name,
                                &sigs,
                                Some(type_args),
                                args,
                                &arg_types,
                                expr.span,
                            );
                        }
                        if let Some(cinfo) = self.lookup_class(name).cloned() {
                            return self.resolve_generic_class_init(
                                &cinfo,
                                Some(type_args),
                                args,
                                &arg_types,
                                expr.span,
                            );
                        }
                    } else if let ExprKind::FieldAccess {
                        target: mod_or_cls,
                        field,
                    } = &target.kind
                    {
                        if let ExprKind::Ident(ns) = &mod_or_cls.kind {
                            if let Some(mexp) = self.lookup_module_any_frame(ns).cloned() {
                                if let Some(sigs) = mexp.fns.get(field).cloned() {
                                    return self.resolve_generic_fn_call(
                                        field,
                                        &sigs,
                                        Some(type_args),
                                        args,
                                        &arg_types,
                                        expr.span,
                                    );
                                }
                                if let Some(cinfo) = mexp.classes.get(field).cloned() {
                                    return self.resolve_generic_class_init(
                                        &cinfo,
                                        Some(type_args),
                                        args,
                                        &arg_types,
                                        expr.span,
                                    );
                                }
                            }
                        }
                    }
                    self.check_expr(target);
                    return InferredType::Dynamic;
                }

                if let ExprKind::Ident(name) = &callee.kind {
                    if self.raw_mem_bindings.contains(name) && self.unsafe_depth == 0 {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::SemanticError,
                            format!(
                                "raw memory operation '{}()' requires an 'unsafe:' block",
                                name
                            ),
                            Some(expr.span),
                        ));
                    }
                    if let Some(sigs) = self.lookup_fn_overloads(name).cloned() {
                        if sigs.iter().any(|s| !s.type_params.is_empty()) {
                            return self.resolve_generic_fn_call(
                                name, &sigs, None, args, &arg_types, expr.span,
                            );
                        }
                        if sigs.len() == 1 {
                            self.check_user_fn_call(name, &sigs[0], args, &arg_types, expr.span);
                            if sigs[0]
                                .decorators
                                .iter()
                                .any(|d| matches!(d, Decorator::Custom(_)))
                                || stmts_contain_yield(&sigs[0].body)
                            {
                                return InferredType::Dynamic;
                            }
                            return match &sigs[0].return_type {
                                Some(t) => InferredType::Known(t.clone()),
                                None => InferredType::Dynamic,
                            };
                        }
                        if let Some(chosen) =
                            self.resolve_overload(name, &sigs, args, &arg_types, expr.span)
                        {
                            return match &chosen.return_type {
                                Some(t) => InferredType::Known(t.clone()),
                                None => InferredType::Dynamic,
                            };
                        }
                        return InferredType::Dynamic;
                    }
                    if self.lookup_interface(name).is_some() {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::TypeError,
                            format!("cannot instantiate interface '{}'", name),
                            Some(expr.span),
                        ));
                        return InferredType::Dynamic;
                    }
                    if let Some(cinfo) = self.lookup_class(name).cloned() {
                        return self
                            .resolve_generic_class_init(&cinfo, None, args, &arg_types, expr.span);
                    }
                    if self.builtins.contains(name) {
                        return match name.as_str() {
                            "ig" | "hash" => InferredType::Known(TypeExpr::Ig),
                            "big" => InferredType::Known(TypeExpr::Big),
                            "cx" => InferredType::Known(TypeExpr::Cx),
                            "c" => InferredType::Known(TypeExpr::C),
                            "f" => InferredType::Known(TypeExpr::F),
                            "s" | "str" | "repr" | "input" => InferredType::Known(TypeExpr::S),
                            "b" | "isinstance" | "issubclass" | "hasattr" => {
                                InferredType::Known(TypeExpr::B)
                            }
                            "len" | "grapheme_len" => InferredType::Known(TypeExpr::Ig),
                            "print" => InferredType::Known(TypeExpr::Void),
                            "assert" => {
                                if args.is_empty() || args.len() > 2 {
                                    self.errors.push(Diagnostic::new(
                                        DiagnosticKind::SemanticError,
                                        "assert() takes 1 or 2 arguments (condition, [message])",
                                        Some(expr.span),
                                    ));
                                } else if let InferredType::Known(ref ty) = arg_types[0] {
                                    if *ty != TypeExpr::B {
                                        self.errors.push(Diagnostic::new(
                                            DiagnosticKind::TypeError,
                                            format!(
                                                "assert() condition must be boolean 'b', found '{}'",
                                                ty
                                            ),
                                            Some(args[0].value.span),
                                        ));
                                    }
                                }
                                InferredType::Known(TypeExpr::Void)
                            }
                            "assert_eq" => {
                                if args.len() != 2 && args.len() != 3 {
                                    self.errors.push(Diagnostic::new(
                                        DiagnosticKind::SemanticError,
                                        "assert_eq() takes 2 or 3 arguments (actual, expected, [message])",
                                        Some(expr.span),
                                    ));
                                }
                                InferredType::Known(TypeExpr::Void)
                            }
                            "await_all" => InferredType::Known(TypeExpr::List(Box::new(
                                TypeExpr::Custom("dynamic".to_string()),
                            ))),
                            _ => InferredType::Dynamic,
                        };
                    }
                    if self.lookup_var_any_frame(name).is_some() {
                        return InferredType::Dynamic;
                    }
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::NameError,
                        format!("undefined function '{}'", name),
                        Some(callee.span),
                    ));
                    return InferredType::Dynamic;
                }
                if let ExprKind::FieldAccess { target, field } = &callee.kind {
                    if let ExprKind::Ident(outer) = &target.kind {
                        if let Some(outer_cls) = self.lookup_class(outer).cloned() {
                            if let Some(nested) = outer_cls.nested_classes.get(field) {
                                if nested.is_abstract {
                                    self.errors.push(Diagnostic::new(
                                        DiagnosticKind::TypeError,
                                        format!(
                                            "cannot instantiate abstract class '{}.{}'",
                                            outer, field
                                        ),
                                        Some(expr.span),
                                    ));
                                }
                                return InferredType::Known(TypeExpr::Custom(format!(
                                    "{}.{}",
                                    outer, field
                                )));
                            }
                        }
                        if let Some(mexp) = self.lookup_module_any_frame(outer).cloned() {
                            if mexp.name == "mem" && is_raw_mem_op(field) && self.unsafe_depth == 0
                            {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::SemanticError,
                                    format!(
                                        "raw memory operation 'mem.{}()' requires an 'unsafe:' block",
                                        field
                                    ),
                                    Some(expr.span),
                                ));
                            }
                            if let Some(sigs) = mexp.fns.get(field).cloned() {
                                return self.resolve_generic_fn_call(
                                    field, &sigs, None, args, &arg_types, expr.span,
                                );
                            }
                            if let Some(cinfo) = mexp.classes.get(field).cloned() {
                                return self.resolve_generic_class_init(
                                    &cinfo, None, args, &arg_types, expr.span,
                                );
                            }
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::NameError,
                                format!("module '{}' has no callable '{}'", outer, field),
                                Some(expr.span),
                            ));
                            return InferredType::Dynamic;
                        }
                    }
                }
                let callee_ty = self.check_expr(callee);
                if let Some(op_ret) = self.lookup_operator_return(&callee_ty, None, &["call"], &[])
                {
                    return op_ret;
                }
                InferredType::Dynamic
            }
            ExprKind::MethodCall {
                target,
                method,
                args,
            } => {
                let target_ty = self.check_expr(target);
                let arg_types: Vec<InferredType> =
                    args.iter().map(|a| self.check_expr(&a.value)).collect();
                if let InferredType::Known(ref concrete_ty) = target_ty {
                    if let Some((cls_name, type_map)) = self.resolve_type_subst(concrete_ty) {
                        if let Some(cinfo) = self.lookup_class(&cls_name).cloned() {
                            self.check_member_visibility(&cinfo, method, expr.span);
                            if let Some(ms) = cinfo.methods.get(method) {
                                if let Some(sig) = ms.first() {
                                    let mut subst_sig = sig.clone();
                                    subst_sig.params = subst_sig
                                        .params
                                        .iter()
                                        .map(|p| Param {
                                            name: p.name.clone(),
                                            type_ann: p
                                                .type_ann
                                                .as_ref()
                                                .map(|t| t.substitute(&type_map)),
                                            default: p.default.clone(),
                                            span: p.span,
                                        })
                                        .collect();
                                    subst_sig.return_type = subst_sig
                                        .return_type
                                        .as_ref()
                                        .map(|t| t.substitute(&type_map));
                                    let skip_first = !subst_sig.is_static;
                                    self.check_method_call_arity_and_types(
                                        method, &subst_sig, args, &arg_types, skip_first, expr.span,
                                    );
                                    return match &subst_sig.return_type {
                                        Some(t) => InferredType::Known(t.clone()),
                                        None => InferredType::Dynamic,
                                    };
                                }
                            }
                        } else if let Some(einfo) = self.lookup_enum(&cls_name).cloned() {
                            if let Some(ms) = einfo.methods.get(method) {
                                if let Some(sig) = ms.first() {
                                    return match &sig.return_type {
                                        Some(t) => InferredType::Known(t.substitute(&type_map)),
                                        None => InferredType::Dynamic,
                                    };
                                }
                            }
                        } else if let Some(iinfo) = self.lookup_interface(&cls_name).cloned() {
                            if let Some(im) = iinfo.methods.iter().find(|m| m.name == *method) {
                                return match im
                                    .return_type
                                    .as_ref()
                                    .map(|t| t.substitute(&type_map))
                                {
                                    Some(t) => InferredType::Known(t),
                                    None => InferredType::Dynamic,
                                };
                            } else {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::NameError,
                                    format!("interface '{}' has no method '{}'", cls_name, method),
                                    Some(expr.span),
                                ));
                            }
                        }
                    }
                }
                if let ExprKind::Ident(ns) = &target.kind {
                    if let Some(mexp) = self.lookup_module_any_frame(ns).cloned() {
                        if mexp.name == "mem" && is_raw_mem_op(method) && self.unsafe_depth == 0 {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::SemanticError,
                                format!(
                                    "raw memory operation 'mem.{}()' requires an 'unsafe:' block",
                                    method
                                ),
                                Some(expr.span),
                            ));
                        }
                        if let Some(sigs) = mexp.fns.get(method).cloned() {
                            return self.resolve_generic_fn_call(
                                method, &sigs, None, args, &arg_types, expr.span,
                            );
                        }
                        if let Some(cinfo) = mexp.classes.get(method).cloned() {
                            return self.resolve_generic_class_init(
                                &cinfo, None, args, &arg_types, expr.span,
                            );
                        }
                        if mexp.interfaces.contains_key(method) {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::TypeError,
                                format!("cannot instantiate interface '{}.{}'", ns, method),
                                Some(expr.span),
                            ));
                            return InferredType::Dynamic;
                        }
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::NameError,
                            format!("module '{}' has no attribute '{}'", ns, method),
                            Some(expr.span),
                        ));
                        return InferredType::Dynamic;
                    }
                    if let Some(cinfo) = self.lookup_class(ns).cloned() {
                        self.check_member_visibility(&cinfo, method, expr.span);
                        if let Some(nested) = cinfo.nested_classes.get(method) {
                            if nested.is_abstract {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::TypeError,
                                    format!(
                                        "cannot instantiate abstract class '{}.{}'",
                                        ns, method
                                    ),
                                    Some(expr.span),
                                ));
                            }
                            return InferredType::Known(TypeExpr::Custom(format!(
                                "{}.{}",
                                ns, method
                            )));
                        }
                        if let Some(ms) = cinfo.methods.get(method) {
                            if let Some(sig) = ms.first() {
                                return match &sig.return_type {
                                    Some(t) => InferredType::Known(t.clone()),
                                    None => InferredType::Dynamic,
                                };
                            }
                        }
                    }
                    if let Some(einfo) = self.lookup_enum(ns).cloned() {
                        if let Some(vfields) = einfo.variants.get(method) {
                            if vfields.len() != args.len() {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::SemanticError,
                                    format!(
                                        "enum variant '{}.{}' expects {} argument(s), got {}",
                                        ns,
                                        method,
                                        vfields.len(),
                                        args.len()
                                    ),
                                    Some(expr.span),
                                ));
                            }
                            return InferredType::Known(TypeExpr::Custom(ns.clone()));
                        }
                        return match method.as_str() {
                            "from_name" | "from_value" => {
                                InferredType::Known(TypeExpr::Custom(ns.clone()))
                            }
                            "values" => InferredType::Known(TypeExpr::List(Box::new(
                                TypeExpr::Custom(ns.clone()),
                            ))),
                            "names" => InferredType::Known(TypeExpr::List(Box::new(TypeExpr::S))),
                            "await_all" => InferredType::Known(TypeExpr::List(Box::new(
                                TypeExpr::Custom("dynamic".to_string()),
                            ))),
                            _ => InferredType::Dynamic,
                        };
                    }
                    if ns == "parallel" {
                        match method.as_str() {
                            "sum" => {
                                if args.len() != 1 {
                                    self.errors.push(Diagnostic::new(
                                        DiagnosticKind::SemanticError,
                                        "parallel.sum() takes 1 collection argument",
                                        Some(expr.span),
                                    ));
                                }
                            }
                            "min" | "max" => {
                                if args.len() != 1 {
                                    self.errors.push(Diagnostic::new(
                                        DiagnosticKind::SemanticError,
                                        format!(
                                            "parallel.{}() takes 1 collection argument",
                                            method
                                        ),
                                        Some(expr.span),
                                    ));
                                }
                            }
                            "count" => {
                                if args.len() != 2 {
                                    self.errors.push(Diagnostic::new(
                                        DiagnosticKind::SemanticError,
                                        "parallel.count() takes 2 arguments (items, predicate)",
                                        Some(expr.span),
                                    ));
                                } else {
                                    self.check_predicate_purity(&args[1].value, expr.span);
                                }
                                return InferredType::Known(TypeExpr::Ig);
                            }
                            other => {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::NameError,
                                    format!("unknown parallel reduction 'parallel.{}'", other),
                                    Some(expr.span),
                                ));
                            }
                        }
                    }
                }
                InferredType::Dynamic
            }
            ExprKind::FieldAccess { target, field } => {
                let tty = self.check_expr(target);
                if let InferredType::Known(ref concrete_ty) = tty {
                    if let Some((cls_name, type_map)) = self.resolve_type_subst(concrete_ty) {
                        if let Some(cinfo) = self.lookup_class(&cls_name).cloned() {
                            self.check_member_visibility(&cinfo, field, expr.span);
                            if let Some(ft) = cinfo.field_types.get(field) {
                                return InferredType::Known(ft.substitute(&type_map));
                            }
                        } else if let Some(einfo) = self.lookup_enum(&cls_name).cloned() {
                            match field.as_str() {
                                "name" => return InferredType::Known(TypeExpr::S),
                                "tag" | "ordinal" => return InferredType::Known(TypeExpr::Ig),
                                _ => {
                                    for vfields in einfo.variants.values() {
                                        for (fname_opt, fty_opt) in vfields {
                                            if fname_opt.as_deref() == Some(field.as_str()) {
                                                if let Some(ft) = fty_opt {
                                                    return InferredType::Known(
                                                        ft.substitute(&type_map),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    return InferredType::Dynamic;
                                }
                            }
                        }
                    }
                } else if let ExprKind::Ident(cls_name) = &target.kind {
                    if let Some(einfo) = self.lookup_enum(cls_name).cloned() {
                        if einfo.variants.contains_key(field) {
                            return InferredType::Known(TypeExpr::Custom(cls_name.clone()));
                        }
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::NameError,
                            format!("enum '{}' has no variant '{}'", cls_name, field),
                            Some(expr.span),
                        ));
                        return InferredType::Dynamic;
                    }
                    if let Some(mexp) = self.lookup_module_any_frame(cls_name).cloned() {
                        if let Some(vb) = mexp.vars.get(field) {
                            return match &vb.static_type {
                                Some(t) => InferredType::Known(t.clone()),
                                None => InferredType::Dynamic,
                            };
                        }
                        if mexp.classes.contains_key(field) || mexp.fns.contains_key(field) {
                            return InferredType::Dynamic;
                        }
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::NameError,
                            format!("module '{}' has no attribute '{}'", cls_name, field),
                            Some(expr.span),
                        ));
                        return InferredType::Dynamic;
                    }
                    if let Some(cinfo) = self.lookup_class(cls_name).cloned() {
                        self.check_member_visibility(&cinfo, field, expr.span);
                        if cinfo.nested_classes.contains_key(field) {
                            return InferredType::Known(TypeExpr::Custom(format!(
                                "{}.{}",
                                cls_name, field
                            )));
                        }
                        if let Some(ft) = cinfo.field_types.get(field) {
                            return InferredType::Known(ft.clone());
                        }
                    }
                }
                InferredType::Dynamic
            }
            ExprKind::Lambda { params, body } => {
                if let Err(msg) = validate_params(params) {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        msg,
                        Some(expr.span),
                    ));
                }
                let mut frame = FrameScope::new();
                for p in params {
                    frame.vars.insert(
                        p.name.clone(),
                        VarBinding {
                            is_const: false,
                            static_type: p.type_ann.clone(),
                            current_narrowed: None,
                        },
                    );
                }
                self.frames.push(frame);
                let _ = self.check_expr(body);
                self.frames.pop();
                InferredType::Dynamic
            }
            ExprKind::Take {
                expr: body_expr,
                var,
                iter,
                extra_clauses,
                filter,
            } => {
                let _ = self.check_expr(iter);
                let mut saved = Vec::new();
                saved.push((
                    var.clone(),
                    self.frames.last_mut().unwrap().vars.insert(
                        var.clone(),
                        VarBinding {
                            is_const: false,
                            static_type: None,
                            current_narrowed: None,
                        },
                    ),
                ));
                for (cv, citer) in extra_clauses {
                    let _ = self.check_expr(citer);
                    let old = self.frames.last_mut().unwrap().vars.insert(
                        cv.clone(),
                        VarBinding {
                            is_const: false,
                            static_type: None,
                            current_narrowed: None,
                        },
                    );
                    saved.push((cv.clone(), old));
                }
                if let Some(f_expr) = filter {
                    if let InferredType::Known(ty) = self.check_expr(f_expr) {
                        if ty != TypeExpr::B {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::TypeError,
                                format!("comprehension filter must be boolean 'b', found '{}'", ty),
                                Some(f_expr.span),
                            ));
                        }
                    }
                }
                let _ = self.check_expr(body_expr);
                for (vname, old) in saved.into_iter().rev() {
                    if let Some(prev) = old {
                        self.frames.last_mut().unwrap().vars.insert(vname, prev);
                    } else {
                        self.frames.last_mut().unwrap().vars.remove(&vname);
                    }
                }
                InferredType::Dynamic
            }
            ExprKind::Index { target, index } => {
                let tty = self.check_expr(target);
                let idx_ty = self.check_expr(index);
                if let InferredType::Known(ty) = idx_ty {
                    if ty != TypeExpr::Ig && ty != TypeExpr::S {
                        // Index can be ig (lists/strings/tuples) or s/key (maps)
                    }
                }
                if let Some(op_ret) = self.lookup_operator_return(&tty, None, &["getitem"], &[]) {
                    return op_ret;
                }
                InferredType::Dynamic
            }
            ExprKind::Slice {
                target,
                start,
                stop,
                step,
            } => {
                let _ = self.check_expr(target);
                for bound in [start, stop, step].into_iter().flatten() {
                    if let InferredType::Known(ty) = self.check_expr(bound) {
                        if ty != TypeExpr::Ig {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::TypeError,
                                format!("slice bound must be integer 'ig', found '{}'", ty),
                                Some(bound.span),
                            ));
                        }
                    }
                }
                InferredType::Dynamic
            }
            ExprKind::Range { start, stop, step } => {
                if let Some(s) = start {
                    self.check_expr(s);
                }
                self.check_expr(stop);
                if let Some(st) = step {
                    self.check_expr(st);
                }
                InferredType::Dynamic
            }
        }
    }

    fn check_binary(
        &mut self,
        left: &Expr,
        op: BinaryOp,
        right: &Expr,
        span: Span,
    ) -> InferredType {
        let lt = self.check_expr(left);
        let rt = self.check_expr(right);

        match op {
            BinaryOp::Eq | BinaryOp::NotEq => InferredType::Known(TypeExpr::B),
            BinaryOp::And | BinaryOp::Or => {
                for (side, expr) in [(&lt, left), (&rt, right)] {
                    if let InferredType::Known(ty) = side {
                        if *ty != TypeExpr::B {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::TypeError,
                                format!(
                                    "logical operators require boolean 'b' operands, found '{}'",
                                    ty
                                ),
                                Some(expr.span),
                            ));
                        }
                    }
                }
                InferredType::Known(TypeExpr::B)
            }
            BinaryOp::In | BinaryOp::Is => InferredType::Known(TypeExpr::B),
            BinaryOp::BitOr | BinaryOp::BitAnd | BinaryOp::BitXor => {
                self.reject_optional(&lt, left.span);
                self.reject_optional(&rt, right.span);
                let op_name = match op {
                    BinaryOp::BitOr => "bitor",
                    BinaryOp::BitAnd => "bitand",
                    BinaryOp::BitXor => "bitxor",
                    _ => unreachable!(),
                };
                if let Some(op_ret) = self.lookup_operator_return(&lt, Some(&rt), &[op_name], &[]) {
                    return op_ret;
                }
                InferredType::Dynamic
            }
            BinaryOp::Lt | BinaryOp::LtEq | BinaryOp::Gt | BinaryOp::GtEq => {
                self.reject_optional(&lt, left.span);
                self.reject_optional(&rt, right.span);
                InferredType::Known(TypeExpr::B)
            }
            BinaryOp::Add => {
                self.reject_optional(&lt, left.span);
                self.reject_optional(&rt, right.span);
                if let Some(op_ret) =
                    self.lookup_operator_return(&lt, Some(&rt), &["add"], &["radd"])
                {
                    return op_ret;
                }
                match (&lt, &rt) {
                    (
                        InferredType::Known(TypeExpr::S | TypeExpr::C),
                        InferredType::Known(TypeExpr::S | TypeExpr::C),
                    ) => InferredType::Known(TypeExpr::S),
                    (InferredType::Known(a), InferredType::Known(b))
                        if a.is_numeric() && b.is_numeric() =>
                    {
                        InferredType::Known(widen_numeric(a, b))
                    }
                    (InferredType::Known(a), InferredType::Known(b)) => {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::TypeError,
                            format!("operator '+' cannot be applied to '{}' and '{}'", a, b),
                            Some(span),
                        ));
                        InferredType::Dynamic
                    }
                    _ => InferredType::Dynamic,
                }
            }
            BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Mod | BinaryOp::Pow | BinaryOp::FloorDiv => {
                self.reject_optional(&lt, left.span);
                self.reject_optional(&rt, right.span);
                let (fwd, rev): (&[&str], &[&str]) = match op {
                    BinaryOp::Sub => (&["sub"], &["rsub"]),
                    BinaryOp::Mul => (&["mul"], &["rmul"]),
                    BinaryOp::Mod => (&["mod"], &[]),
                    BinaryOp::Pow => (&["pow"], &[]),
                    BinaryOp::FloorDiv => (&["floordiv"], &[]),
                    _ => (&[], &[]),
                };
                if let Some(op_ret) = self.lookup_operator_return(&lt, Some(&rt), fwd, rev) {
                    return op_ret;
                }
                match (&lt, &rt) {
                    (InferredType::Known(a), InferredType::Known(b))
                        if a.is_numeric() && b.is_numeric() =>
                    {
                        if matches!(op, BinaryOp::FloorDiv | BinaryOp::Mod)
                            && (*a == TypeExpr::Cx || *b == TypeExpr::Cx)
                        {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::TypeError,
                                "operator cannot be applied to complex type 'cx'".to_string(),
                                Some(span),
                            ));
                            InferredType::Dynamic
                        } else if op == BinaryOp::FloorDiv
                            && *a == TypeExpr::Ig
                            && *b == TypeExpr::Ig
                        {
                            InferredType::Known(TypeExpr::Ig)
                        } else if op == BinaryOp::FloorDiv
                            && (*a == TypeExpr::Big || *b == TypeExpr::Big)
                            && *a != TypeExpr::F
                            && *b != TypeExpr::F
                        {
                            InferredType::Known(TypeExpr::Big)
                        } else {
                            InferredType::Known(widen_numeric(a, b))
                        }
                    }
                    (InferredType::Known(a), InferredType::Known(b)) => {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::TypeError,
                            format!("numeric operator cannot be applied to '{}' and '{}'", a, b),
                            Some(span),
                        ));
                        InferredType::Dynamic
                    }
                    _ => InferredType::Dynamic,
                }
            }
            BinaryOp::Div => {
                self.reject_optional(&lt, left.span);
                self.reject_optional(&rt, right.span);
                if let Some(op_ret) =
                    self.lookup_operator_return(&lt, Some(&rt), &["div"], &["rdiv"])
                {
                    return op_ret;
                }
                match (&lt, &rt) {
                    (InferredType::Known(a), InferredType::Known(b))
                        if a.is_numeric() && b.is_numeric() =>
                    {
                        if *a == TypeExpr::Cx || *b == TypeExpr::Cx {
                            InferredType::Known(TypeExpr::Cx)
                        } else {
                            InferredType::Known(TypeExpr::F)
                        }
                    }
                    (InferredType::Known(a), InferredType::Known(b)) => {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::TypeError,
                            format!("division '/' cannot be applied to '{}' and '{}'", a, b),
                            Some(span),
                        ));
                        InferredType::Known(TypeExpr::F)
                    }
                    _ => InferredType::Known(TypeExpr::F),
                }
            }
        }
    }

    fn reject_optional(&mut self, ty: &InferredType, span: Span) {
        match ty {
            InferredType::Known(t) if t.is_optional() => {
                self.errors.push(Diagnostic::new(
                    DiagnosticKind::TypeError,
                    format!(
                        "optional value of type '{}' requires a null check before use",
                        t
                    ),
                    Some(span),
                ));
            }
            InferredType::NullLiteral => {
                self.errors.push(Diagnostic::new(
                    DiagnosticKind::TypeError,
                    "cannot use 'null' in this operation",
                    Some(span),
                ));
            }
            _ => {}
        }
    }

    fn check_for_common(&mut self, var: &str, iter: &Expr, filter: Option<&Expr>, body: &[Stmt]) {
        let _ = self.check_expr(iter);
        let prev = self.frames.last_mut().unwrap().vars.insert(
            var.to_string(),
            VarBinding {
                is_const: false,
                static_type: None,
                current_narrowed: None,
            },
        );
        if let Some(f_expr) = filter {
            let ft = self.check_expr(f_expr);
            if let InferredType::Known(t) = ft {
                if t != TypeExpr::B {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::TypeError,
                        format!("for filter condition must be boolean 'b', found '{}'", t),
                        Some(f_expr.span),
                    ));
                }
            }
        }
        self.loop_depth += 1;
        for s in body {
            self.check_stmt(s);
        }
        self.loop_depth -= 1;
        if let Some(old) = prev {
            self.frames
                .last_mut()
                .unwrap()
                .vars
                .insert(var.to_string(), old);
        } else {
            self.frames.last_mut().unwrap().vars.remove(var);
        }
    }

    fn resolve_shared_root(
        name: &str,
        outer_vars: &HashSet<String>,
        aliases: &HashMap<String, String>,
    ) -> Option<String> {
        if outer_vars.contains(name) {
            return Some(name.to_string());
        }
        aliases.get(name).cloned()
    }

    fn check_parallel_block(
        &mut self,
        stmts: &[Stmt],
        outer_vars: &HashSet<String>,
        aliases: &mut HashMap<String, String>,
    ) {
        for stmt in stmts {
            match &stmt.kind {
                StmtKind::Assign { name, value, .. } => {
                    self.check_parallel_expr(value, outer_vars, aliases);
                    if outer_vars.contains(name) {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::ParallelSafetyError,
                            format!(
                                "cannot mutate shared outer variable '{}' inside 'par for'",
                                name
                            ),
                            Some(stmt.span),
                        ));
                    } else if let ExprKind::Ident(rhs_name) = &value.kind {
                        if let Some(root) = Self::resolve_shared_root(rhs_name, outer_vars, aliases)
                        {
                            aliases.insert(name.clone(), root);
                        } else {
                            aliases.remove(name);
                        }
                    } else {
                        aliases.remove(name);
                    }
                }
                StmtKind::AugAssign { name, value, .. } => {
                    self.check_parallel_expr(value, outer_vars, aliases);
                    if outer_vars.contains(name) {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::ParallelSafetyError,
                            format!(
                                "cannot mutate shared outer variable '{}' inside 'par for'",
                                name
                            ),
                            Some(stmt.span),
                        ));
                    }
                }
                StmtKind::TupleUnpack { names, value } => {
                    self.check_parallel_expr(value, outer_vars, aliases);
                    for n in names {
                        if outer_vars.contains(n) {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::ParallelSafetyError,
                                format!(
                                    "cannot unpack into shared outer variable '{}' inside 'par for'",
                                    n
                                ),
                                Some(stmt.span),
                            ));
                        }
                    }
                }
                StmtKind::IndexAssign {
                    target,
                    index,
                    value,
                } => {
                    self.check_parallel_expr(target, outer_vars, aliases);
                    self.check_parallel_expr(index, outer_vars, aliases);
                    self.check_parallel_expr(value, outer_vars, aliases);
                    if let Some(root) = extract_root_ident(target)
                        .and_then(|n| Self::resolve_shared_root(&n, outer_vars, aliases))
                    {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::ParallelSafetyError,
                            format!(
                                "cannot mutate shared collection '{}' via index assignment inside 'par for'",
                                root
                            ),
                            Some(stmt.span),
                        ));
                    }
                }
                StmtKind::If {
                    branches,
                    else_body,
                }
                | StmtKind::Check {
                    branches,
                    else_body,
                } => {
                    for (c, b) in branches {
                        self.check_parallel_expr(c, outer_vars, aliases);
                        self.check_parallel_block(b, outer_vars, aliases);
                    }
                    if let Some(eb) = else_body {
                        self.check_parallel_block(eb, outer_vars, aliases);
                    }
                }
                StmtKind::Match { subject, arms } => {
                    self.check_parallel_expr(subject, outer_vars, aliases);
                    for (_, g, _, b) in arms {
                        if let Some(guard) = g {
                            self.check_parallel_expr(guard, outer_vars, aliases);
                        }
                        self.check_parallel_block(b, outer_vars, aliases);
                    }
                }
                StmtKind::DestructAssign { pattern, value, .. } => {
                    self.check_parallel_expr(value, outer_vars, aliases);
                    let mut names = Vec::new();
                    collect_destruct_names(pattern, &mut names);
                    for n in names {
                        if outer_vars.contains(&n) {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::ParallelSafetyError,
                                format!(
                                    "cannot destructure into shared outer variable '{}' inside 'par for'",
                                    n
                                ),
                                Some(stmt.span),
                            ));
                        }
                    }
                }
                StmtKind::Yield { .. } => {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::ParallelSafetyError,
                        "'yield' is not permitted inside 'par for'",
                        Some(stmt.span),
                    ));
                }
                StmtKind::While { cond, body } => {
                    self.check_parallel_expr(cond, outer_vars, aliases);
                    self.check_parallel_block(body, outer_vars, aliases);
                }
                StmtKind::For {
                    iter, filter, body, ..
                }
                | StmtKind::ParallelFor {
                    iter, filter, body, ..
                } => {
                    self.check_parallel_expr(iter, outer_vars, aliases);
                    if let Some(f) = filter {
                        self.check_parallel_expr(f, outer_vars, aliases);
                    }
                    self.check_parallel_block(body, outer_vars, aliases);
                }
                StmtKind::Try {
                    body,
                    handlers,
                    finally_body,
                } => {
                    self.check_parallel_block(body, outer_vars, aliases);
                    for h in handlers {
                        self.check_parallel_block(&h.body, outer_vars, aliases);
                    }
                    if let Some(fb) = finally_body {
                        self.check_parallel_block(fb, outer_vars, aliases);
                    }
                }
                StmtKind::Return { values } => {
                    for v in values {
                        self.check_parallel_expr(v, outer_vars, aliases);
                    }
                }
                StmtKind::Throw { expr: Some(e) } | StmtKind::ExprStmt(e) => {
                    self.check_parallel_expr(e, outer_vars, aliases);
                }
                _ => {}
            }
        }
    }

    fn check_parallel_expr(
        &mut self,
        expr: &Expr,
        outer_vars: &HashSet<String>,
        aliases: &HashMap<String, String>,
    ) {
        match &expr.kind {
            ExprKind::Unary { expr: inner, .. } => {
                self.check_parallel_expr(inner, outer_vars, aliases);
            }
            ExprKind::Binary { left, right, .. } => {
                self.check_parallel_expr(left, outer_vars, aliases);
                self.check_parallel_expr(right, outer_vars, aliases);
            }
            ExprKind::List(items) | ExprKind::Tuple(items) | ExprKind::Set(items) => {
                for i in items {
                    self.check_parallel_expr(i, outer_vars, aliases);
                }
            }
            ExprKind::Map(pairs) => {
                for (k, v) in pairs {
                    self.check_parallel_expr(k, outer_vars, aliases);
                    self.check_parallel_expr(v, outer_vars, aliases);
                }
            }
            ExprKind::Index { target, index } => {
                self.check_parallel_expr(target, outer_vars, aliases);
                self.check_parallel_expr(index, outer_vars, aliases);
            }
            ExprKind::Slice {
                target,
                start,
                stop,
                step,
            } => {
                self.check_parallel_expr(target, outer_vars, aliases);
                for b in [start, stop, step].into_iter().flatten() {
                    self.check_parallel_expr(b, outer_vars, aliases);
                }
            }
            ExprKind::Range { start, stop, step } => {
                for b in [start, step].into_iter().flatten() {
                    self.check_parallel_expr(b, outer_vars, aliases);
                }
                self.check_parallel_expr(stop, outer_vars, aliases);
            }
            ExprKind::FieldAccess { target, .. } => {
                self.check_parallel_expr(target, outer_vars, aliases);
            }
            ExprKind::MethodCall {
                target,
                method,
                args,
            } => {
                self.check_parallel_expr(target, outer_vars, aliases);
                for a in args {
                    self.check_parallel_expr(&a.value, outer_vars, aliases);
                }
                if is_mutating_method(method) {
                    if let Some(root) = extract_root_ident(target)
                        .and_then(|n| Self::resolve_shared_root(&n, outer_vars, aliases))
                    {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::ParallelSafetyError,
                            format!(
                                "cannot call mutating method '.{}()' on shared collection '{}' inside 'par for'",
                                method, root
                            ),
                            Some(expr.span),
                        ));
                    }
                }
            }
            ExprKind::Call { callee, args } => {
                self.check_parallel_expr(callee, outer_vars, aliases);
                for a in args {
                    self.check_parallel_expr(&a.value, outer_vars, aliases);
                }
                if let ExprKind::Ident(fn_name) = &callee.kind {
                    if fn_name == "input" {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::ParallelSafetyError,
                            "cannot call side-effecting 'input()' inside 'par for'",
                            Some(expr.span),
                        ));
                    } else if let Some(sigs) = self.lookup_fn_overloads(fn_name).cloned() {
                        if let Some(sig) = sigs.first() {
                            let mutated_params = find_mutated_params(&sig.params, &sig.body);
                            for (idx, arg) in args.iter().enumerate() {
                                if mutated_params.contains(&idx) {
                                    if let Some(root) =
                                        extract_root_ident(&arg.value).and_then(|n| {
                                            Self::resolve_shared_root(&n, outer_vars, aliases)
                                        })
                                    {
                                        self.errors.push(Diagnostic::new(
                                            DiagnosticKind::ParallelSafetyError,
                                            format!(
                                                "function '{}' mutates shared collection '{}' inside 'par for'",
                                                fn_name, root
                                            ),
                                            Some(expr.span),
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            ExprKind::Take {
                expr: body_expr,
                iter,
                extra_clauses,
                filter,
                ..
            } => {
                self.check_parallel_expr(iter, outer_vars, aliases);
                for (_, citer) in extra_clauses {
                    self.check_parallel_expr(citer, outer_vars, aliases);
                }
                if let Some(f) = filter {
                    self.check_parallel_expr(f, outer_vars, aliases);
                }
                self.check_parallel_expr(body_expr, outer_vars, aliases);
            }
            _ => {}
        }
    }

    fn check_predicate_purity(&mut self, pred_expr: &Expr, span: Span) {
        match &pred_expr.kind {
            ExprKind::Lambda { params: _, body } => {
                if let Some(reason) = expr_impurity_reason(body) {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::ParallelSafetyError,
                        format!("parallel.count() predicate must be pure: {}", reason),
                        Some(span),
                    ));
                }
            }
            ExprKind::Ident(fn_name) => {
                if let Some(sigs) = self.lookup_fn_overloads(fn_name).cloned() {
                    if let Some(sig) = sigs.first() {
                        let param_names: HashSet<String> =
                            sig.params.iter().map(|p| p.name.clone()).collect();
                        if let Some(reason) = block_impurity_reason(&sig.body, &param_names) {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::ParallelSafetyError,
                                format!(
                                    "parallel.count() predicate '{}' must be pure: {}",
                                    fn_name, reason
                                ),
                                Some(span),
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn resolve_overload(
        &mut self,
        fn_name: &str,
        sigs: &[FnSig],
        args: &[CallArg],
        arg_types: &[InferredType],
        span: Span,
    ) -> Option<FnSig> {
        let mut compatible: Vec<(usize, &FnSig)> = Vec::new();
        for sig in sigs {
            if let Some(exact_score) = self.score_overload_match(sig, args, arg_types) {
                compatible.push((exact_score, sig));
            }
        }
        if compatible.is_empty() {
            self.errors.push(Diagnostic::new(
                DiagnosticKind::TypeError,
                format!("no matching overload found for call to '{}'", fn_name),
                Some(span),
            ));
            return None;
        }
        let max_score = compatible.iter().map(|(s, _)| *s).max().unwrap_or(0);
        let best: Vec<&FnSig> = compatible
            .into_iter()
            .filter(|(s, _)| *s == max_score)
            .map(|(_, sig)| sig)
            .collect();
        if best.len() > 1 {
            self.errors.push(Diagnostic::new(
                DiagnosticKind::TypeError,
                format!(
                    "ambiguous call to overloaded function '{}': {} overloads match equally well",
                    fn_name,
                    best.len()
                ),
                Some(span),
            ));
            return None;
        }
        Some(best[0].clone())
    }

    fn check_user_fn_call(
        &mut self,
        fn_name: &str,
        sig: &FnSig,
        args: &[CallArg],
        arg_types: &[InferredType],
        span: Span,
    ) {
        let mut bound = vec![false; sig.params.len()];
        let mut pos_idx = 0usize;

        for (arg_i, arg) in args.iter().enumerate() {
            let arg_ty = &arg_types[arg_i];
            if let Some(arg_name) = &arg.name {
                let Some(idx) = sig.params.iter().position(|p| p.name == *arg_name) else {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        format!(
                            "unknown named argument '{}' in call to '{}'",
                            arg_name, fn_name
                        ),
                        Some(arg.value.span),
                    ));
                    continue;
                };
                if bound[idx] {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        format!(
                            "parameter '{}' received multiple values in call to '{}'",
                            arg_name, fn_name
                        ),
                        Some(arg.value.span),
                    ));
                    continue;
                }
                bound[idx] = true;
                if let Some(ref p_ty) = sig.params[idx].type_ann {
                    if let Err(msg) = self.check_assignable(p_ty, arg_ty) {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::TypeError,
                            format!("argument '{}': {}", arg_name, msg),
                            Some(arg.value.span),
                        ));
                    }
                }
            } else {
                if pos_idx >= sig.params.len() {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        format!(
                            "too many arguments in call to '{}': expected at most {}, got {}",
                            fn_name,
                            sig.params.len(),
                            args.len()
                        ),
                        Some(span),
                    ));
                    continue;
                }
                bound[pos_idx] = true;
                if let Some(ref p_ty) = sig.params[pos_idx].type_ann {
                    if let Err(msg) = self.check_assignable(p_ty, arg_ty) {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::TypeError,
                            format!("argument '{}': {}", sig.params[pos_idx].name, msg),
                            Some(arg.value.span),
                        ));
                    }
                }
                pos_idx += 1;
            }
        }

        for (i, param) in sig.params.iter().enumerate() {
            if !bound[i] && param.default.is_none() {
                self.errors.push(Diagnostic::new(
                    DiagnosticKind::SemanticError,
                    format!(
                        "missing required argument '{}' in call to '{}'",
                        param.name, fn_name
                    ),
                    Some(span),
                ));
            }
        }
    }

    fn lookup_var_in_current_frame(&self, name: &str) -> Option<&VarBinding> {
        self.frames.last().and_then(|f| f.vars.get(name))
    }

    fn lookup_var_any_frame(&self, name: &str) -> Option<&VarBinding> {
        self.frames.iter().rev().find_map(|f| f.vars.get(name))
    }

    fn lookup_fn_overloads(&self, name: &str) -> Option<&Vec<FnSig>> {
        self.frames.iter().rev().find_map(|f| f.fns.get(name))
    }

    fn lookup_class(&self, name: &str) -> Option<&ClassInfo> {
        self.frames.iter().rev().find_map(|f| f.classes.get(name))
    }

    fn lookup_interface(&self, name: &str) -> Option<&InterfaceInfo> {
        self.frames
            .iter()
            .rev()
            .find_map(|f| f.interfaces.get(name))
    }

    fn lookup_enum(&self, name: &str) -> Option<&EnumInfo> {
        self.frames.iter().rev().find_map(|f| f.enums.get(name))
    }

    fn build_enum_info_sema(
        &self,
        name: &str,
        type_params: &[String],
        variants: &[EnumVariantDef],
        method_stmts: &[Stmt],
        _span: Span,
    ) -> EnumInfo {
        let mut vmap = HashMap::new();
        for v in variants {
            vmap.insert(v.name.clone(), v.fields.clone());
        }
        let mut methods: HashMap<String, Vec<FnSig>> = HashMap::new();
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
                methods.entry(mname.clone()).or_default().push(FnSig {
                    type_params: mtp.clone(),
                    params: params.clone(),
                    return_type: return_type.clone(),
                    body: mbody.clone(),
                    is_async: *is_async,
                    visibility: *visibility,
                    is_final: *is_final,
                    is_abstract: decorators.contains(&Decorator::Abstract),
                    is_static: decorators.contains(&Decorator::StaticMethod),
                    is_classmethod: decorators.contains(&Decorator::ClassMethod),
                    decorators: decorators.clone(),
                });
            }
        }
        EnumInfo {
            name: name.to_string(),
            type_params: type_params.to_vec(),
            variants: vmap,
            methods,
        }
    }

    fn lookup_operator_return(
        &self,
        lhs: &InferredType,
        rhs: Option<&InferredType>,
        fwd_methods: &[&str],
        rev_methods: &[&str],
    ) -> Option<InferredType> {
        if let InferredType::Known(lty) = lhs {
            if let Some((cls_name, type_map)) = self.resolve_type_subst(lty) {
                if let Some(cinfo) = self.lookup_class(&cls_name) {
                    for m in fwd_methods {
                        if let Some(sigs) = cinfo.methods.get(*m) {
                            let ret = sigs
                                .first()
                                .and_then(|s| s.return_type.as_ref())
                                .map(|t| t.substitute(&type_map));
                            return Some(match ret {
                                Some(t) => InferredType::Known(t),
                                None => InferredType::Dynamic,
                            });
                        }
                    }
                }
                if let Some(einfo) = self.lookup_enum(&cls_name) {
                    for m in fwd_methods {
                        if let Some(sigs) = einfo.methods.get(*m) {
                            let ret = sigs
                                .first()
                                .and_then(|s| s.return_type.as_ref())
                                .map(|t| t.substitute(&type_map));
                            return Some(match ret {
                                Some(t) => InferredType::Known(t),
                                None => InferredType::Dynamic,
                            });
                        }
                    }
                }
            }
        }
        if let Some(InferredType::Known(rty)) = rhs {
            if let Some((cls_name, type_map)) = self.resolve_type_subst(rty) {
                if let Some(cinfo) = self.lookup_class(&cls_name) {
                    for m in rev_methods {
                        if let Some(sigs) = cinfo.methods.get(*m) {
                            let ret = sigs
                                .first()
                                .and_then(|s| s.return_type.as_ref())
                                .map(|t| t.substitute(&type_map));
                            return Some(match ret {
                                Some(t) => InferredType::Known(t),
                                None => InferredType::Dynamic,
                            });
                        }
                    }
                }
            }
        }
        None
    }

    fn bind_destruct_pattern_sema(
        &mut self,
        pat: &DestructPattern,
        is_const: bool,
        span: Span,
        mut saved: Option<&mut Vec<(String, Option<VarBinding>)>>,
    ) {
        let mut names = Vec::new();
        collect_destruct_names(pat, &mut names);
        let frame = self.frames.last_mut().unwrap();
        for name in names {
            if name == "_" {
                continue;
            }
            if saved.is_none() {
                if let Some(existing) = frame.vars.get(&name) {
                    if existing.is_const {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::SemanticError,
                            format!("cannot reassign constant '{}'", name),
                            Some(span),
                        ));
                        continue;
                    }
                }
            }
            let prev = frame.vars.insert(
                name.clone(),
                VarBinding {
                    is_const,
                    static_type: None,
                    current_narrowed: None,
                },
            );
            if let Some(ref mut buf) = saved {
                buf.push((name, prev));
            }
        }
    }

    fn bind_match_pattern_sema(
        &mut self,
        pat: &MatchPattern,
        saved: &mut Vec<(String, Option<VarBinding>)>,
    ) {
        let mut typed_vars: Vec<(String, Option<TypeExpr>)> = Vec::new();
        collect_match_pattern_bindings(pat, &mut typed_vars);
        let frame = self.frames.last_mut().unwrap();
        for (name, ty) in typed_vars {
            if name == "_" {
                continue;
            }
            let prev = frame.vars.insert(
                name.clone(),
                VarBinding {
                    is_const: false,
                    static_type: ty,
                    current_narrowed: None,
                },
            );
            saved.push((name, prev));
        }
    }

    fn restore_bindings_sema(&mut self, saved: Vec<(String, Option<VarBinding>)>) {
        let frame = self.frames.last_mut().unwrap();
        for (name, old) in saved.into_iter().rev() {
            if let Some(b) = old {
                frame.vars.insert(name, b);
            } else {
                frame.vars.remove(&name);
            }
        }
    }

    fn lookup_module_any_frame(&self, name: &str) -> Option<&ModuleExportsSema> {
        self.frames.iter().rev().find_map(|f| f.modules.get(name))
    }

    fn resolve_type_subst(&self, ty: &TypeExpr) -> Option<(String, HashMap<String, TypeExpr>)> {
        match ty {
            TypeExpr::Custom(name) => Some((name.clone(), HashMap::new())),
            TypeExpr::Generic { name, args } => {
                let mut map = HashMap::new();
                if let Some(cinfo) = self.lookup_class(name) {
                    for (tp, arg) in cinfo.type_params.iter().zip(args.iter()) {
                        map.insert(tp.clone(), arg.clone());
                    }
                } else if let Some(iinfo) = self.lookup_interface(name) {
                    for (tp, arg) in iinfo.type_params.iter().zip(args.iter()) {
                        map.insert(tp.clone(), arg.clone());
                    }
                }
                Some((name.clone(), map))
            }
            _ => None,
        }
    }

    fn resolve_generic_fn_call(
        &mut self,
        name: &str,
        sigs: &[FnSig],
        explicit_type_args: Option<&[TypeExpr]>,
        args: &[CallArg],
        arg_types: &[InferredType],
        span: Span,
    ) -> InferredType {
        let sig = if sigs.len() == 1 {
            &sigs[0]
        } else if explicit_type_args.is_none() && sigs.iter().all(|s| s.type_params.is_empty()) {
            if let Some(chosen) = self.resolve_overload(name, sigs, args, arg_types, span) {
                return match &chosen.return_type {
                    Some(t) => InferredType::Known(t.clone()),
                    None => InferredType::Dynamic,
                };
            }
            return InferredType::Dynamic;
        } else {
            &sigs[0]
        };

        let mut type_map = HashMap::new();
        if let Some(targs) = explicit_type_args {
            if targs.len() != sig.type_params.len() {
                self.errors.push(Diagnostic::new(
                    DiagnosticKind::SemanticError,
                    format!(
                        "function '{}' expects {} type argument(s), got {}",
                        name,
                        sig.type_params.len(),
                        targs.len()
                    ),
                    Some(span),
                ));
            }
            for (tp, arg) in sig.type_params.iter().zip(targs.iter()) {
                type_map.insert(tp.clone(), arg.clone());
            }
        } else if !sig.type_params.is_empty() {
            type_map =
                infer_type_params_from_args(&sig.type_params, &sig.params, args, arg_types, false);
        }

        let mut subst_sig = sig.clone();
        subst_sig.params = subst_sig
            .params
            .iter()
            .map(|p| Param {
                name: p.name.clone(),
                type_ann: p.type_ann.as_ref().map(|t| t.substitute(&type_map)),
                default: p.default.clone(),
                span: p.span,
            })
            .collect();
        subst_sig.return_type = subst_sig
            .return_type
            .as_ref()
            .map(|t| t.substitute(&type_map));

        self.check_user_fn_call(name, &subst_sig, args, arg_types, span);
        match &subst_sig.return_type {
            Some(t) => InferredType::Known(t.clone()),
            None => InferredType::Dynamic,
        }
    }

    fn resolve_generic_class_init(
        &mut self,
        cinfo: &ClassInfo,
        explicit_type_args: Option<&[TypeExpr]>,
        args: &[CallArg],
        arg_types: &[InferredType],
        span: Span,
    ) -> InferredType {
        if cinfo.is_abstract {
            self.errors.push(Diagnostic::new(
                DiagnosticKind::TypeError,
                format!("cannot instantiate abstract class '{}'", cinfo.name),
                Some(span),
            ));
        }

        let mut type_map = HashMap::new();
        let mut resolved_args: Vec<TypeExpr> = Vec::new();
        if let Some(targs) = explicit_type_args {
            if targs.len() != cinfo.type_params.len() {
                self.errors.push(Diagnostic::new(
                    DiagnosticKind::SemanticError,
                    format!(
                        "class '{}' expects {} type argument(s), got {}",
                        cinfo.name,
                        cinfo.type_params.len(),
                        targs.len()
                    ),
                    Some(span),
                ));
            }
            for (tp, arg) in cinfo.type_params.iter().zip(targs.iter()) {
                type_map.insert(tp.clone(), arg.clone());
                resolved_args.push(arg.clone());
            }
        } else if !cinfo.type_params.is_empty() {
            if let Some(init_sig) = cinfo.methods.get("init").and_then(|v| v.first()) {
                type_map = infer_type_params_from_args(
                    &cinfo.type_params,
                    &init_sig.params,
                    args,
                    arg_types,
                    true,
                );
            }
            for tp in &cinfo.type_params {
                if let Some(inferred) = type_map.get(tp) {
                    resolved_args.push(inferred.clone());
                } else {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        format!(
                            "cannot infer generic type argument '{}' for class '{}'; specify {}[...]",
                            tp, cinfo.name, cinfo.name
                        ),
                        Some(span),
                    ));
                }
            }
        }

        if let Some(inits) = cinfo.methods.get("init") {
            if let Some(init_sig) = inits.first() {
                let mut subst_init = init_sig.clone();
                subst_init.params = subst_init
                    .params
                    .iter()
                    .map(|p| Param {
                        name: p.name.clone(),
                        type_ann: p.type_ann.as_ref().map(|t| t.substitute(&type_map)),
                        default: p.default.clone(),
                        span: p.span,
                    })
                    .collect();
                self.check_method_call_arity_and_types(
                    &format!("{}.init", cinfo.name),
                    &subst_init,
                    args,
                    arg_types,
                    true,
                    span,
                );
            }
        }

        if cinfo.type_params.is_empty() {
            InferredType::Known(TypeExpr::Custom(cinfo.name.clone()))
        } else if resolved_args.len() == cinfo.type_params.len() {
            InferredType::Known(TypeExpr::Generic {
                name: cinfo.name.clone(),
                args: resolved_args,
            })
        } else {
            InferredType::Dynamic
        }
    }

    fn resolve_and_check_module(
        &mut self,
        path: &[String],
        span: Span,
    ) -> Option<ModuleExportsSema> {
        if path.len() == 1 {
            match path[0].as_str() {
                "math" => return Some(builtin_math_module_sema()),
                "fs" => return Some(builtin_fs_module_sema()),
                "json" => return Some(builtin_json_module_sema()),
                "random" => return Some(builtin_random_module_sema()),
                "time" => return Some(builtin_time_module_sema()),
                "path" => return Some(builtin_path_module_sema()),
                "regex" => return Some(builtin_regex_module_sema()),
                "sys" => return Some(builtin_sys_module_sema()),
                "net" => return Some(builtin_net_module_sema()),
                "mem" => return Some(builtin_mem_module_sema()),
                "hash" => return Some(builtin_hash_module_sema()),
                "encoding" => return Some(builtin_encoding_module_sema()),
                "datetime" => return Some(builtin_datetime_module_sema()),
                "csv" => return Some(builtin_csv_module_sema()),
                "xml" => return Some(builtin_xml_module_sema()),
                "compression" => return Some(builtin_compression_module_sema()),
                "process" => return Some(builtin_process_module_sema()),
                "env" => return Some(builtin_env_module_sema()),
                "testing" => return Some(builtin_testing_module_sema()),
                _ => {}
            }
        }
        let base_dir = self.base_dir.clone()?;
        let file_path = ModuleRegistry::resolve_file(&base_dir, path)?;
        let cache_key = file_path.display().to_string();
        if let Some(cached) = self.checked_modules.get(&cache_key) {
            return Some(cached.clone());
        }
        if self.loading_modules.contains(&cache_key) {
            self.errors.push(Diagnostic::new(
                DiagnosticKind::ImportError,
                format!("circular import detected involving '{}'", path.join(".")),
                Some(span),
            ));
            return None;
        }
        let Ok(src) = fs::read_to_string(&file_path) else {
            return None;
        };
        let tokens = match Lexer::new(&src).tokenize() {
            Ok(t) => t,
            Err(e) => {
                self.checked_modules.insert(
                    cache_key.clone(),
                    ModuleExportsSema {
                        name: path.join("."),
                        ..Default::default()
                    },
                );
                self.errors.push(e.with_file(cache_key));
                return None;
            }
        };
        let program = match Parser::new(tokens).parse_program() {
            Ok(p) => p,
            Err(e) => {
                self.checked_modules.insert(
                    cache_key.clone(),
                    ModuleExportsSema {
                        name: path.join("."),
                        ..Default::default()
                    },
                );
                self.errors.push(e.with_file(cache_key));
                return None;
            }
        };

        self.loading_modules.insert(cache_key.clone());
        let mod_dir = file_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .unwrap_or(base_dir);
        let mut sub = SemanticAnalyzer::new_in_dir(mod_dir);
        sub.loading_modules = std::mem::take(&mut self.loading_modules);
        sub.checked_modules = std::mem::take(&mut self.checked_modules);

        let sub_res = sub.check_incremental(&program);
        self.loading_modules = std::mem::take(&mut sub.loading_modules);
        self.checked_modules = std::mem::take(&mut sub.checked_modules);
        self.loading_modules.remove(&cache_key);

        if let Err(diags) = sub_res {
            for d in diags {
                let d_with_file = if d.file.is_some() {
                    d
                } else {
                    d.with_file(cache_key.clone())
                };
                self.errors.push(d_with_file);
            }
        }

        let mut mod_exports = ModuleExportsSema {
            name: path.join("."),
            ..Default::default()
        };
        if let Some(root) = sub.frames.first() {
            for stmt in &program.statements {
                if let StmtKind::Export(inner) = &stmt.kind {
                    match &inner.kind {
                        StmtKind::Assign { name, .. } => {
                            if let Some(vb) = root.vars.get(name) {
                                mod_exports.vars.insert(name.clone(), vb.clone());
                            }
                        }
                        StmtKind::FnDecl { name, .. } => {
                            if let Some(sigs) = root.fns.get(name) {
                                mod_exports.fns.insert(name.clone(), sigs.clone());
                            }
                        }
                        StmtKind::ClassDecl { name, .. } => {
                            if let Some(ci) = root.classes.get(name) {
                                mod_exports.classes.insert(name.clone(), ci.clone());
                            }
                        }
                        StmtKind::InterfaceDecl { name, .. } => {
                            if let Some(ii) = root.interfaces.get(name) {
                                mod_exports.interfaces.insert(name.clone(), ii.clone());
                            }
                        }
                        StmtKind::EnumDecl { name, .. } => {
                            if let Some(ei) = root.enums.get(name) {
                                mod_exports.enums.insert(name.clone(), ei.clone());
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        self.checked_modules.insert(cache_key, mod_exports.clone());
        Some(mod_exports)
    }

    fn apply_import_to_current_frame(
        &mut self,
        item: &ImportItem,
        span: Span,
        report_missing: bool,
    ) {
        match item {
            ImportItem::Module { path, alias } => {
                let local_name = alias
                    .clone()
                    .unwrap_or_else(|| path.last().cloned().unwrap_or_default());
                let resolved = self.resolve_and_check_module(path, span);
                let frame = self.frames.last_mut().unwrap();
                frame.vars.insert(
                    local_name.clone(),
                    VarBinding {
                        is_const: false,
                        static_type: None,
                        current_narrowed: None,
                    },
                );
                if let Some(mexp) = resolved {
                    frame.modules.insert(local_name, mexp);
                }
            }
            ImportItem::From { path, names } => {
                let resolved = self.resolve_and_check_module(path, span);
                for (orig, alias) in names {
                    let local_name = alias.clone().unwrap_or_else(|| orig.clone());
                    let mut found_symbol = false;
                    if let Some(ref mexp) = resolved {
                        let frame = self.frames.last_mut().unwrap();
                        if let Some(vb) = mexp.vars.get(orig) {
                            frame.vars.insert(local_name.clone(), vb.clone());
                            found_symbol = true;
                        }
                        if let Some(sigs) = mexp.fns.get(orig) {
                            frame.fns.insert(local_name.clone(), sigs.clone());
                            if mexp.name == "mem" && is_raw_mem_op(orig) {
                                self.raw_mem_bindings.insert(local_name.clone());
                            }
                            found_symbol = true;
                        }
                        if let Some(ci) = mexp.classes.get(orig) {
                            frame.classes.insert(local_name.clone(), ci.clone());
                            found_symbol = true;
                        }
                        if let Some(ii) = mexp.interfaces.get(orig) {
                            frame.interfaces.insert(local_name.clone(), ii.clone());
                            found_symbol = true;
                        }
                        if let Some(ei) = mexp.enums.get(orig) {
                            frame.enums.insert(local_name.clone(), ei.clone());
                            found_symbol = true;
                        }
                        if !found_symbol && report_missing {
                            self.errors.push(Diagnostic::new(
                                DiagnosticKind::ImportError,
                                format!("module '{}' does not export '{}'", mexp.name, orig),
                                Some(span),
                            ));
                        }
                    }
                    if !found_symbol {
                        self.frames.last_mut().unwrap().vars.insert(
                            local_name,
                            VarBinding {
                                is_const: false,
                                static_type: None,
                                current_narrowed: None,
                            },
                        );
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_class_info_sema(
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
        span: Span,
    ) -> ClassInfo {
        let mut is_error = false;
        let mut inherited_abstract: HashSet<String> = HashSet::new();
        let mut inherited_final: HashSet<String> = HashSet::new();
        let mut methods: HashMap<String, Vec<FnSig>> = HashMap::new();
        let mut fields: HashSet<String> = HashSet::new();
        let mut field_types: HashMap<String, TypeExpr> = HashMap::new();
        let mut member_visibilities: HashMap<String, (Visibility, String)> = HashMap::new();
        let mut properties_getter: HashSet<String> = HashSet::new();
        let mut properties_setter: HashSet<String> = HashSet::new();
        let mut nested_classes: HashMap<String, ClassInfo> = HashMap::new();

        if let Some(p) = parent {
            if p == name {
                self.errors.push(Diagnostic::new(
                    DiagnosticKind::SemanticError,
                    format!(
                        "class '{}' cannot extend itself (circular inheritance)",
                        name
                    ),
                    Some(span),
                ));
            } else if crate::runtime::RuntimeErrorKind::from_name(p).is_some() {
                is_error = true;
            } else if let Some(pinfo) = self.lookup_class(p).cloned() {
                if pinfo.is_final {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        format!("class '{}' cannot extend final class '{}'", name, p),
                        Some(span),
                    ));
                }
                let mut parent_sub = HashMap::new();
                for (tp, arg) in pinfo.type_params.iter().zip(parent_type_args.iter()) {
                    parent_sub.insert(tp.clone(), arg.clone());
                }
                // Walk parent chain for cycle detection
                let mut cur = pinfo.parent.clone();
                while let Some(anc) = cur {
                    if anc == name {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::SemanticError,
                            format!("circular inheritance detected involving '{}'", name),
                            Some(span),
                        ));
                        break;
                    }
                    cur = self.lookup_class(&anc).and_then(|c| c.parent.clone());
                }
                is_error = pinfo.is_error;
                inherited_abstract.extend(pinfo.abstract_methods.clone());
                inherited_final.extend(pinfo.final_methods.clone());
                fields.extend(pinfo.fields.clone());
                for (fk, ft) in &pinfo.field_types {
                    field_types.insert(fk.clone(), ft.substitute(&parent_sub));
                }
                for (mname, msigs) in &pinfo.methods {
                    let subst_sigs = msigs
                        .iter()
                        .map(|s| {
                            let mut sc = s.clone();
                            sc.params = sc
                                .params
                                .iter()
                                .map(|param| Param {
                                    name: param.name.clone(),
                                    type_ann: param
                                        .type_ann
                                        .as_ref()
                                        .map(|t| t.substitute(&parent_sub)),
                                    default: param.default.clone(),
                                    span: param.span,
                                })
                                .collect();
                            sc.return_type =
                                sc.return_type.as_ref().map(|t| t.substitute(&parent_sub));
                            sc
                        })
                        .collect();
                    methods.insert(mname.clone(), subst_sigs);
                }
                member_visibilities.extend(pinfo.member_visibilities.clone());
                properties_getter.extend(pinfo.properties_getter.clone());
                properties_setter.extend(pinfo.properties_setter.clone());
            } else if self.lookup_var_any_frame(p).is_none() {
                self.errors.push(Diagnostic::new(
                    DiagnosticKind::NameError,
                    format!("unknown parent class '{}' for class '{}'", p, name),
                    Some(span),
                ));
            }
        }

        let mut own_abstract: HashSet<String> = HashSet::new();
        let mut own_final: HashSet<String> = HashSet::new();
        let mut seen_own_methods: HashSet<String> = HashSet::new();

        for item in body {
            match &item.kind {
                StmtKind::Assign {
                    name: fname,
                    type_ann,
                    visibility,
                    ..
                } => {
                    fields.insert(fname.clone());
                    if let Some(ty) = type_ann {
                        field_types.insert(fname.clone(), ty.clone());
                    }
                    member_visibilities.insert(fname.clone(), (*visibility, name.to_string()));
                }
                StmtKind::ClassDecl {
                    name: nested_name,
                    type_params: ntp,
                    parent: nparent,
                    parent_type_args: npta,
                    interfaces: nifaces,
                    is_abstract: nabs,
                    is_final: nfin,
                    is_frozen: nfrz,
                    decorators: _,
                    body: nbody,
                } => {
                    let ninfo = self.build_class_info_sema(
                        nested_name,
                        ntp,
                        nparent.as_deref(),
                        npta,
                        nifaces,
                        *nabs,
                        *nfin,
                        *nfrz,
                        nbody,
                        item.span,
                    );
                    nested_classes.insert(nested_name.clone(), ninfo);
                }
                StmtKind::FnDecl {
                    name: mname,
                    type_params: mtp,
                    params,
                    return_type,
                    body: mbody,
                    is_async,
                    visibility,
                    is_final: m_final,
                    decorators,
                } => {
                    let is_abs = decorators.contains(&Decorator::Abstract);
                    let is_prop = decorators.contains(&Decorator::Property);
                    let is_set = decorators.contains(&Decorator::Setter);
                    let is_stat = decorators.contains(&Decorator::StaticMethod);
                    let is_cls_m = decorators.contains(&Decorator::ClassMethod);

                    if inherited_final.contains(mname) {
                        self.errors.push(Diagnostic::new(
                            DiagnosticKind::SemanticError,
                            format!("cannot override final method '{}'", mname),
                            Some(item.span),
                        ));
                    }
                    if is_abs {
                        own_abstract.insert(mname.clone());
                    } else {
                        inherited_abstract.remove(mname);
                    }
                    if *m_final {
                        own_final.insert(mname.clone());
                    }
                    if is_prop {
                        properties_getter.insert(mname.clone());
                    }
                    if is_set {
                        properties_setter.insert(mname.clone());
                    }
                    member_visibilities.insert(mname.clone(), (*visibility, name.to_string()));

                    // Record private/protected visibility and static field types from `self.[vis] field[: T] = ...`
                    collect_self_attr_meta(mbody, name, &mut member_visibilities, &mut field_types);

                    let sig = FnSig {
                        type_params: mtp.clone(),
                        params: params.clone(),
                        return_type: return_type.clone(),
                        body: mbody.clone(),
                        is_async: *is_async,
                        visibility: *visibility,
                        is_final: *m_final,
                        is_abstract: is_abs,
                        is_static: is_stat,
                        is_classmethod: is_cls_m,
                        decorators: decorators.clone(),
                    };
                    if let Some(parent_sigs) = parent
                        .and_then(|pn| self.lookup_class(pn))
                        .and_then(|pc| pc.methods.get(mname))
                    {
                        if let Some(ps) = parent_sigs.first() {
                            if let Some(ref rt) = sig.return_type {
                                if ps.return_type.as_ref() != Some(rt)
                                    && parent_type_args.is_empty()
                                {
                                    self.errors.push(Diagnostic::new(
                                        DiagnosticKind::TypeError,
                                        format!(
                                            "overridden method '{}.{}' return type '{}' is incompatible with parent method",
                                            name, mname, rt
                                        ),
                                        Some(item.span),
                                    ));
                                }
                            }
                        }
                    }
                    if seen_own_methods.insert(mname.clone()) {
                        methods.insert(mname.clone(), vec![sig]);
                    } else {
                        methods.entry(mname.clone()).or_default().push(sig);
                    }
                }
                _ => {}
            }
        }

        let mut remaining_abstract = inherited_abstract;
        remaining_abstract.extend(own_abstract.iter().cloned());
        let final_is_abstract = is_abstract_explicit || !own_abstract.is_empty();

        if !final_is_abstract && !remaining_abstract.is_empty() {
            let mut missing: Vec<String> = remaining_abstract.iter().cloned().collect();
            missing.sort();
            self.errors.push(Diagnostic::new(
                DiagnosticKind::SemanticError,
                format!(
                    "concrete class '{}' must implement abstract method(s): {}",
                    name,
                    missing.join(", ")
                ),
                Some(span),
            ));
        }

        // Check interface compliance
        for iface in interfaces {
            if let Some(iinfo) = self.lookup_interface(iface).cloned() {
                if !final_is_abstract {
                    for req in &iinfo.methods {
                        let impl_opt = methods.get(&req.name).and_then(|v| v.first());
                        match impl_opt {
                            None => {
                                self.errors.push(Diagnostic::new(
                                    DiagnosticKind::SemanticError,
                                    format!(
                                        "class '{}' must implement interface method '{}.{}'",
                                        name, iface, req.name
                                    ),
                                    Some(span),
                                ));
                            }
                            Some(impl_sig) => {
                                if impl_sig.params.len() != req.params.len()
                                    || (req.return_type.is_some()
                                        && impl_sig.return_type != req.return_type)
                                {
                                    self.errors.push(Diagnostic::new(
                                        DiagnosticKind::TypeError,
                                        format!(
                                            "method '{}.{}' has incompatible signature with interface '{}'",
                                            name, req.name, iface
                                        ),
                                        Some(span),
                                    ));
                                }
                            }
                        }
                    }
                }
            } else if self.lookup_var_any_frame(iface).is_none() {
                self.errors.push(Diagnostic::new(
                    DiagnosticKind::NameError,
                    format!("unknown interface '{}' implemented by '{}'", iface, name),
                    Some(span),
                ));
            }
        }

        let mut all_final = inherited_final;
        all_final.extend(own_final);

        ClassInfo {
            name: name.to_string(),
            type_params: type_params.to_vec(),
            parent: parent.map(String::from),
            parent_type_args: parent_type_args.to_vec(),
            interfaces: interfaces.to_vec(),
            is_abstract: final_is_abstract,
            is_final,
            is_frozen,
            is_error,
            fields,
            field_types,
            methods,
            abstract_methods: remaining_abstract,
            final_methods: all_final,
            member_visibilities,
            properties_getter,
            properties_setter,
            nested_classes,
        }
    }

    fn check_member_visibility(&mut self, cinfo: &ClassInfo, member: &str, span: Span) {
        let Some((vis, declaring)) = cinfo.member_visibilities.get(member) else {
            return;
        };
        let caller = self.current_class_stack.last().map(String::as_str);
        match vis {
            Visibility::Public => {}
            Visibility::Private => {
                if caller != Some(declaring.as_str()) {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        format!(
                            "cannot access private member '{}.{}' from outside declaring class",
                            declaring, member
                        ),
                        Some(span),
                    ));
                }
            }
            Visibility::Protected => {
                let allowed =
                    caller.is_some_and(|c| c == declaring || self.is_subclass(c, declaring));
                if !allowed {
                    self.errors.push(Diagnostic::new(
                        DiagnosticKind::SemanticError,
                        format!(
                            "cannot access protected member '{}.{}' from outside class hierarchy",
                            declaring, member
                        ),
                        Some(span),
                    ));
                }
            }
        }
    }

    fn is_subclass(&self, sub: &str, base: &str) -> bool {
        if sub == base {
            return true;
        }
        let mut cur = self.lookup_class(sub).and_then(|c| c.parent.clone());
        let mut guard = 0;
        while let Some(p) = cur {
            if p == base {
                return true;
            }
            guard += 1;
            if guard > 64 {
                break;
            }
            cur = self.lookup_class(&p).and_then(|c| c.parent.clone());
        }
        false
    }

    fn implements_interface(&self, cls: &str, iface: &str) -> bool {
        let mut cur = Some(cls.to_string());
        let mut guard = 0;
        while let Some(cname) = cur {
            if let Some(cinfo) = self.lookup_class(&cname) {
                if cinfo.interfaces.iter().any(|i| i == iface) {
                    return true;
                }
                cur = cinfo.parent.clone();
            } else {
                break;
            }
            guard += 1;
            if guard > 64 {
                break;
            }
        }
        false
    }

    fn check_method_call_arity_and_types(
        &mut self,
        fn_name: &str,
        sig: &FnSig,
        args: &[CallArg],
        arg_types: &[InferredType],
        skip_first_self: bool,
        span: Span,
    ) {
        let offset = if skip_first_self
            && sig
                .params
                .first()
                .is_some_and(|p| p.name == "self" || p.name == "cls")
        {
            1
        } else {
            0
        };
        let eff_params = &sig.params[offset..];
        let mut eff_sig = sig.clone();
        eff_sig.params = eff_params.to_vec();
        self.check_user_fn_call(fn_name, &eff_sig, args, arg_types, span);
    }

    fn check_assignable(&self, expected: &TypeExpr, got: &InferredType) -> Result<(), String> {
        match got {
            InferredType::Dynamic => Ok(()),
            InferredType::NullLiteral => {
                if expected.is_optional() {
                    Ok(())
                } else {
                    Err(format!(
                        "cannot assign 'null' to non-null type '{}'; use '{}?' if null is allowed",
                        expected, expected
                    ))
                }
            }
            InferredType::Known(actual) => {
                if expected == actual {
                    return Ok(());
                }
                if let TypeExpr::Optional(inner) = expected {
                    if self.check_assignable(inner, got).is_ok() {
                        return Ok(());
                    }
                }
                if *expected == TypeExpr::F && *actual == TypeExpr::Ig {
                    return Ok(());
                }
                if *expected == TypeExpr::Big && *actual == TypeExpr::Ig {
                    return Ok(());
                }
                if *expected == TypeExpr::Cx
                    && matches!(actual, TypeExpr::Ig | TypeExpr::F | TypeExpr::Big)
                {
                    return Ok(());
                }
                if *expected == TypeExpr::C && *actual == TypeExpr::S {
                    return Ok(());
                }
                if let (TypeExpr::Custom(exp_cls), TypeExpr::Custom(act_cls)) = (expected, actual) {
                    if self.is_subclass(act_cls, exp_cls)
                        || self.implements_interface(act_cls, exp_cls)
                    {
                        return Ok(());
                    }
                }
                if let (
                    TypeExpr::Generic {
                        name: exp_cls,
                        args: exp_args,
                    },
                    TypeExpr::Generic {
                        name: act_cls,
                        args: act_args,
                    },
                ) = (expected, actual)
                {
                    if (exp_cls == act_cls
                        || self.is_subclass(act_cls, exp_cls)
                        || self.implements_interface(act_cls, exp_cls))
                        && exp_args.len() == act_args.len()
                        && exp_args.iter().zip(act_args.iter()).all(|(e, a)| e == a)
                    {
                        return Ok(());
                    }
                }
                Err(format!(
                    "type mismatch: expected '{}', found '{}'",
                    expected, actual
                ))
            }
        }
    }

    fn score_overload_match(
        &self,
        sig: &FnSig,
        args: &[CallArg],
        arg_types: &[InferredType],
    ) -> Option<usize> {
        let mut bound: Vec<Option<usize>> = vec![None; sig.params.len()];
        let mut pos_idx = 0usize;
        for (arg_i, arg) in args.iter().enumerate() {
            if let Some(ref arg_name) = arg.name {
                let idx = sig.params.iter().position(|p| p.name == *arg_name)?;
                if bound[idx].is_some() {
                    return None;
                }
                bound[idx] = Some(arg_i);
            } else {
                if pos_idx >= sig.params.len() {
                    return None;
                }
                bound[pos_idx] = Some(arg_i);
                pos_idx += 1;
            }
        }
        let mut score = 0usize;
        for (p_idx, param) in sig.params.iter().enumerate() {
            if let Some(arg_i) = bound[p_idx] {
                let got = &arg_types[arg_i];
                if let Some(ref expected) = param.type_ann {
                    self.check_assignable(expected, got).ok()?;
                    match got {
                        InferredType::Known(actual) if actual == expected => score += 4,
                        InferredType::Known(_) => score += 2,
                        _ => score += 1,
                    }
                } else {
                    score += 1;
                }
            } else if param.default.is_none() {
                return None;
            }
        }
        Some(score)
    }

    fn apply_non_null_narrowing(&mut self, var: &str) -> Option<(String, Option<TypeExpr>)> {
        let frame = self.frames.last_mut()?;
        let binding = frame.vars.get_mut(var)?;
        if let Some(TypeExpr::Optional(inner)) = &binding.static_type {
            let prev = binding.current_narrowed.clone();
            binding.current_narrowed = Some((**inner).clone());
            return Some((var.to_string(), prev));
        }
        None
    }

    fn restore_narrowing(&mut self, var: &str, prev: Option<TypeExpr>) {
        if let Some(binding) = self.frames.last_mut().and_then(|f| f.vars.get_mut(var)) {
            binding.current_narrowed = prev;
        }
    }
}

fn validate_params(params: &[Param]) -> Result<(), String> {
    let mut seen_default = false;
    let mut names = HashSet::new();
    for p in params {
        if !names.insert(&p.name) {
            return Err(format!("duplicate parameter name '{}'", p.name));
        }
        if p.default.is_some() {
            seen_default = true;
        } else if seen_default {
            return Err(format!(
                "required parameter '{}' cannot follow an optional parameter with a default value",
                p.name
            ));
        }
    }
    Ok(())
}

fn collect_self_attr_meta(
    stmts: &[Stmt],
    declaring_class: &str,
    vis_map: &mut HashMap<String, (Visibility, String)>,
    type_map: &mut HashMap<String, TypeExpr>,
) {
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::FieldAssign {
                target,
                field,
                visibility,
                type_ann,
                ..
            } if matches!(target.kind, ExprKind::Ident(ref id) if id == "self") => {
                if let Some(vis) = visibility {
                    vis_map.insert(field.clone(), (*vis, declaring_class.to_string()));
                }
                if let Some(ty) = type_ann {
                    type_map.insert(field.clone(), ty.clone());
                }
            }
            StmtKind::If {
                branches,
                else_body,
            }
            | StmtKind::Check {
                branches,
                else_body,
            } => {
                for (_, b) in branches {
                    collect_self_attr_meta(b, declaring_class, vis_map, type_map);
                }
                if let Some(eb) = else_body {
                    collect_self_attr_meta(eb, declaring_class, vis_map, type_map);
                }
            }
            _ => {}
        }
    }
}

fn infer_type_params_from_args(
    type_params: &[String],
    params: &[Param],
    args: &[CallArg],
    arg_types: &[InferredType],
    skip_self: bool,
) -> HashMap<String, TypeExpr> {
    let mut inferred = HashMap::new();
    let offset = if skip_self
        && params
            .first()
            .is_some_and(|p| p.name == "self" || p.name == "cls")
    {
        1
    } else {
        0
    };
    let eff_params = &params[offset..];
    let mut pos_idx = 0usize;
    for (i, arg) in args.iter().enumerate() {
        let p_opt = if let Some(ref arg_name) = arg.name {
            eff_params.iter().find(|p| p.name == *arg_name)
        } else {
            let p = eff_params.get(pos_idx);
            pos_idx += 1;
            p
        };
        if let (Some(param), InferredType::Known(actual)) = (p_opt, &arg_types[i]) {
            if let Some(ref pattern) = param.type_ann {
                unify_type_pattern(type_params, pattern, actual, &mut inferred);
            }
        }
    }
    inferred
}

fn unify_type_pattern(
    type_params: &[String],
    pattern: &TypeExpr,
    actual: &TypeExpr,
    out: &mut HashMap<String, TypeExpr>,
) {
    match (pattern, actual) {
        (TypeExpr::Custom(name), _) if type_params.contains(name) => {
            out.entry(name.clone()).or_insert_with(|| actual.clone());
        }
        (TypeExpr::List(p), TypeExpr::List(a))
        | (TypeExpr::Set(p), TypeExpr::Set(a))
        | (TypeExpr::Channel(p), TypeExpr::Channel(a))
        | (TypeExpr::Optional(p), TypeExpr::Optional(a)) => {
            unify_type_pattern(type_params, p, a, out);
        }
        (TypeExpr::Map(pk, pv), TypeExpr::Map(ak, av)) => {
            unify_type_pattern(type_params, pk, ak, out);
            unify_type_pattern(type_params, pv, av, out);
        }
        (TypeExpr::Tuple(ps), TypeExpr::Tuple(as_)) if ps.len() == as_.len() => {
            for (p, a) in ps.iter().zip(as_.iter()) {
                unify_type_pattern(type_params, p, a, out);
            }
        }
        (TypeExpr::Generic { name: pn, args: pa }, TypeExpr::Generic { name: an, args: aa })
            if pn == an && pa.len() == aa.len() =>
        {
            for (p, a) in pa.iter().zip(aa.iter()) {
                unify_type_pattern(type_params, p, a, out);
            }
        }
        _ => {}
    }
}

fn builtin_math_module_sema() -> ModuleExportsSema {
    let sp = Span::default();
    let f_param = |name: &str| Param {
        name: name.to_string(),
        type_ann: Some(TypeExpr::F),
        default: None,
        span: sp,
    };
    let make_sig = |params: Vec<Param>, ret: TypeExpr| {
        vec![FnSig {
            type_params: Vec::new(),
            params,
            return_type: Some(ret),
            body: Vec::new(),
            is_async: false,
            visibility: Visibility::Public,
            is_final: false,
            is_abstract: false,
            is_static: false,
            is_classmethod: false,
            decorators: Vec::new(),
        }]
    };
    let mut vars = HashMap::new();
    for c in ["pi", "e", "tau", "inf", "nan"] {
        vars.insert(
            c.to_string(),
            VarBinding {
                is_const: true,
                static_type: Some(TypeExpr::F),
                current_narrowed: None,
            },
        );
    }
    let mut fns = HashMap::new();
    for unary_f in [
        "sqrt", "sin", "cos", "tan", "asin", "acos", "atan", "log", "log10", "exp", "radians",
        "degrees", "abs",
    ] {
        fns.insert(
            unary_f.to_string(),
            make_sig(vec![f_param("x")], TypeExpr::F),
        );
    }
    fns.insert(
        "power".to_string(),
        make_sig(vec![f_param("base"), f_param("exp")], TypeExpr::F),
    );
    fns.insert(
        "atan2".to_string(),
        make_sig(vec![f_param("y"), f_param("x")], TypeExpr::F),
    );
    for to_int in ["floor", "ceil", "round"] {
        fns.insert(
            to_int.to_string(),
            make_sig(vec![f_param("x")], TypeExpr::Ig),
        );
    }
    let ig_param = |name: &str| Param {
        name: name.to_string(),
        type_ann: Some(TypeExpr::Ig),
        default: None,
        span: sp,
    };
    for int_pair in ["gcd", "lcm"] {
        fns.insert(
            int_pair.to_string(),
            make_sig(vec![ig_param("a"), ig_param("b")], TypeExpr::Ig),
        );
    }

    ModuleExportsSema {
        name: "math".to_string(),
        vars,
        fns,
        classes: HashMap::new(),
        interfaces: HashMap::new(),
        enums: HashMap::new(),
    }
}

fn builtin_fs_module_sema() -> ModuleExportsSema {
    let sp = Span::default();
    let s_param = |name: &str| Param {
        name: name.to_string(),
        type_ann: Some(TypeExpr::S),
        default: None,
        span: sp,
    };
    let make_sig = |params: Vec<Param>, ret: TypeExpr| {
        vec![FnSig {
            type_params: Vec::new(),
            params,
            return_type: Some(ret),
            body: Vec::new(),
            is_async: false,
            visibility: Visibility::Public,
            is_final: false,
            is_abstract: false,
            is_static: false,
            is_classmethod: false,
            decorators: Vec::new(),
        }]
    };
    let mut fns = HashMap::new();
    for r in ["read_file", "read_text"] {
        fns.insert(r.to_string(), make_sig(vec![s_param("path")], TypeExpr::S));
    }
    for w in ["write_file", "write_text", "append_file", "append_text"] {
        fns.insert(
            w.to_string(),
            make_sig(vec![s_param("path"), s_param("content")], TypeExpr::Void),
        );
    }
    for b in ["exists", "is_file", "is_dir"] {
        fns.insert(b.to_string(), make_sig(vec![s_param("path")], TypeExpr::B));
    }
    fns.insert(
        "list_dir".to_string(),
        make_sig(vec![s_param("path")], TypeExpr::List(Box::new(TypeExpr::S))),
    );
    for v in ["mkdir", "remove_file"] {
        fns.insert(
            v.to_string(),
            make_sig(vec![s_param("path")], TypeExpr::Void),
        );
    }

    ModuleExportsSema {
        name: "fs".to_string(),
        vars: HashMap::new(),
        fns,
        classes: HashMap::new(),
        interfaces: HashMap::new(),
        enums: HashMap::new(),
    }
}

fn builtin_json_module_sema() -> ModuleExportsSema {
    let sp = Span::default();
    let mut fns = HashMap::new();
    let parse_sig = vec![FnSig {
        type_params: Vec::new(),
        params: vec![Param {
            name: "text".to_string(),
            type_ann: Some(TypeExpr::S),
            default: None,
            span: sp,
        }],
        return_type: None,
        body: Vec::new(),
        is_async: false,
        visibility: Visibility::Public,
        is_final: false,
        is_abstract: false,
        is_static: false,
        is_classmethod: false,
        decorators: Vec::new(),
    }];
    fns.insert("parse".to_string(), parse_sig.clone());
    fns.insert("loads".to_string(), parse_sig);

    let stringify_sig = vec![FnSig {
        type_params: Vec::new(),
        params: vec![Param {
            name: "value".to_string(),
            type_ann: None,
            default: None,
            span: sp,
        }],
        return_type: Some(TypeExpr::S),
        body: Vec::new(),
        is_async: false,
        visibility: Visibility::Public,
        is_final: false,
        is_abstract: false,
        is_static: false,
        is_classmethod: false,
        decorators: Vec::new(),
    }];
    fns.insert("stringify".to_string(), stringify_sig.clone());
    fns.insert("dumps".to_string(), stringify_sig);

    ModuleExportsSema {
        name: "json".to_string(),
        vars: HashMap::new(),
        fns,
        classes: HashMap::new(),
        interfaces: HashMap::new(),
        enums: HashMap::new(),
    }
}

fn native_fn_sig(params: Vec<Param>, return_type: Option<TypeExpr>) -> Vec<FnSig> {
    vec![FnSig {
        type_params: Vec::new(),
        params,
        return_type,
        body: Vec::new(),
        is_async: false,
        visibility: Visibility::Public,
        is_final: false,
        is_abstract: false,
        is_static: false,
        is_classmethod: false,
        decorators: Vec::new(),
    }]
}

fn req_param(name: &str, ty: Option<TypeExpr>) -> Param {
    Param {
        name: name.to_string(),
        type_ann: ty,
        default: None,
        span: Span::default(),
    }
}

fn opt_param(name: &str, ty: Option<TypeExpr>) -> Param {
    Param {
        name: name.to_string(),
        type_ann: ty,
        default: Some(Expr::new(ExprKind::Null, Span::default())),
        span: Span::default(),
    }
}

fn builtin_random_module_sema() -> ModuleExportsSema {
    let mut fns = HashMap::new();
    fns.insert(
        "seed".to_string(),
        native_fn_sig(
            vec![req_param("n", Some(TypeExpr::Ig))],
            Some(TypeExpr::Void),
        ),
    );
    fns.insert(
        "random".to_string(),
        native_fn_sig(Vec::new(), Some(TypeExpr::F)),
    );
    fns.insert(
        "uniform".to_string(),
        native_fn_sig(
            vec![
                req_param("a", Some(TypeExpr::F)),
                req_param("b", Some(TypeExpr::F)),
            ],
            Some(TypeExpr::F),
        ),
    );
    fns.insert(
        "randint".to_string(),
        native_fn_sig(
            vec![
                req_param("a", Some(TypeExpr::Ig)),
                req_param("b", Some(TypeExpr::Ig)),
            ],
            Some(TypeExpr::Ig),
        ),
    );
    fns.insert(
        "randrange".to_string(),
        native_fn_sig(
            vec![
                req_param("start", Some(TypeExpr::Ig)),
                req_param("stop", Some(TypeExpr::Ig)),
                opt_param("step", Some(TypeExpr::Ig)),
            ],
            Some(TypeExpr::Ig),
        ),
    );
    fns.insert(
        "choice".to_string(),
        native_fn_sig(vec![req_param("seq", None)], None),
    );
    fns.insert(
        "shuffle".to_string(),
        native_fn_sig(vec![req_param("list", None)], Some(TypeExpr::Void)),
    );
    fns.insert(
        "sample".to_string(),
        native_fn_sig(
            vec![req_param("seq", None), req_param("k", Some(TypeExpr::Ig))],
            None,
        ),
    );
    ModuleExportsSema {
        name: "random".to_string(),
        vars: HashMap::new(),
        fns,
        classes: HashMap::new(),
        interfaces: HashMap::new(),
        enums: HashMap::new(),
    }
}

fn builtin_time_module_sema() -> ModuleExportsSema {
    let mut fns = HashMap::new();
    for f in ["now", "time", "monotonic"] {
        fns.insert(f.to_string(), native_fn_sig(Vec::new(), Some(TypeExpr::F)));
    }
    for i in ["time_ms", "time_ns"] {
        fns.insert(i.to_string(), native_fn_sig(Vec::new(), Some(TypeExpr::Ig)));
    }
    fns.insert(
        "sleep".to_string(),
        native_fn_sig(
            vec![req_param("secs", Some(TypeExpr::F))],
            Some(TypeExpr::Void),
        ),
    );
    fns.insert(
        "sleep_ms".to_string(),
        native_fn_sig(
            vec![req_param("ms", Some(TypeExpr::Ig))],
            Some(TypeExpr::Void),
        ),
    );
    fns.insert(
        "elapsed_ms".to_string(),
        native_fn_sig(
            vec![req_param("start", Some(TypeExpr::F))],
            Some(TypeExpr::F),
        ),
    );
    fns.insert(
        "format_utc".to_string(),
        native_fn_sig(vec![opt_param("secs", None)], Some(TypeExpr::S)),
    );
    ModuleExportsSema {
        name: "time".to_string(),
        vars: HashMap::new(),
        fns,
        classes: HashMap::new(),
        interfaces: HashMap::new(),
        enums: HashMap::new(),
    }
}

fn builtin_path_module_sema() -> ModuleExportsSema {
    let mut fns = HashMap::new();
    fns.insert(
        "join".to_string(),
        native_fn_sig(
            vec![
                req_param("a", Some(TypeExpr::S)),
                opt_param("b", Some(TypeExpr::S)),
                opt_param("c", Some(TypeExpr::S)),
                opt_param("d", Some(TypeExpr::S)),
                opt_param("e", Some(TypeExpr::S)),
                opt_param("f", Some(TypeExpr::S)),
            ],
            Some(TypeExpr::S),
        ),
    );
    for sfn in ["basename", "dirname", "ext", "stem", "normalize", "abs"] {
        fns.insert(
            sfn.to_string(),
            native_fn_sig(vec![req_param("p", Some(TypeExpr::S))], Some(TypeExpr::S)),
        );
    }
    fns.insert(
        "is_abs".to_string(),
        native_fn_sig(vec![req_param("p", Some(TypeExpr::S))], Some(TypeExpr::B)),
    );
    fns.insert(
        "split".to_string(),
        native_fn_sig(
            vec![req_param("p", Some(TypeExpr::S))],
            Some(TypeExpr::Tuple(vec![TypeExpr::S, TypeExpr::S])),
        ),
    );
    fns.insert(
        "sep".to_string(),
        native_fn_sig(Vec::new(), Some(TypeExpr::S)),
    );
    ModuleExportsSema {
        name: "path".to_string(),
        vars: HashMap::new(),
        fns,
        classes: HashMap::new(),
        interfaces: HashMap::new(),
        enums: HashMap::new(),
    }
}

fn builtin_regex_module_sema() -> ModuleExportsSema {
    let mut fns = HashMap::new();
    fns.insert(
        "is_match".to_string(),
        native_fn_sig(
            vec![
                req_param("pattern", Some(TypeExpr::S)),
                req_param("text", Some(TypeExpr::S)),
            ],
            Some(TypeExpr::B),
        ),
    );
    fns.insert(
        "search".to_string(),
        native_fn_sig(
            vec![
                req_param("pattern", Some(TypeExpr::S)),
                req_param("text", Some(TypeExpr::S)),
            ],
            Some(TypeExpr::Optional(Box::new(TypeExpr::S))),
        ),
    );
    for lfn in ["find_all", "groups", "split"] {
        fns.insert(
            lfn.to_string(),
            native_fn_sig(
                vec![
                    req_param("pattern", Some(TypeExpr::S)),
                    req_param("text", Some(TypeExpr::S)),
                ],
                Some(TypeExpr::List(Box::new(TypeExpr::S))),
            ),
        );
    }
    fns.insert(
        "replace".to_string(),
        native_fn_sig(
            vec![
                req_param("pattern", Some(TypeExpr::S)),
                req_param("text", Some(TypeExpr::S)),
                req_param("repl", Some(TypeExpr::S)),
            ],
            Some(TypeExpr::S),
        ),
    );
    ModuleExportsSema {
        name: "regex".to_string(),
        vars: HashMap::new(),
        fns,
        classes: HashMap::new(),
        interfaces: HashMap::new(),
        enums: HashMap::new(),
    }
}

fn builtin_sys_module_sema() -> ModuleExportsSema {
    let mut fns = HashMap::new();
    for sfn in ["platform", "arch", "version", "cwd"] {
        fns.insert(
            sfn.to_string(),
            native_fn_sig(Vec::new(), Some(TypeExpr::S)),
        );
    }
    fns.insert(
        "pid".to_string(),
        native_fn_sig(Vec::new(), Some(TypeExpr::Ig)),
    );
    fns.insert(
        "args".to_string(),
        native_fn_sig(Vec::new(), Some(TypeExpr::List(Box::new(TypeExpr::S)))),
    );
    fns.insert(
        "env_get".to_string(),
        native_fn_sig(
            vec![
                req_param("key", Some(TypeExpr::S)),
                opt_param("default", None),
            ],
            None,
        ),
    );
    fns.insert(
        "env_set".to_string(),
        native_fn_sig(
            vec![
                req_param("key", Some(TypeExpr::S)),
                req_param("val", Some(TypeExpr::S)),
            ],
            Some(TypeExpr::Void),
        ),
    );
    fns.insert(
        "env_has".to_string(),
        native_fn_sig(vec![req_param("key", Some(TypeExpr::S))], Some(TypeExpr::B)),
    );
    fns.insert(
        "exec".to_string(),
        native_fn_sig(
            vec![
                req_param("program", Some(TypeExpr::S)),
                opt_param("args", None),
            ],
            None,
        ),
    );
    ModuleExportsSema {
        name: "sys".to_string(),
        vars: HashMap::new(),
        fns,
        classes: HashMap::new(),
        interfaces: HashMap::new(),
        enums: HashMap::new(),
    }
}

fn builtin_net_module_sema() -> ModuleExportsSema {
    let mut fns = HashMap::new();
    fns.insert(
        "tcp_listen".to_string(),
        native_fn_sig(
            vec![
                req_param("host", Some(TypeExpr::S)),
                req_param("port", Some(TypeExpr::Ig)),
            ],
            Some(TypeExpr::Ig),
        ),
    );
    fns.insert(
        "tcp_connect".to_string(),
        native_fn_sig(
            vec![
                req_param("host", Some(TypeExpr::S)),
                req_param("port", Some(TypeExpr::Ig)),
            ],
            Some(TypeExpr::Ig),
        ),
    );
    fns.insert(
        "listener_port".to_string(),
        native_fn_sig(
            vec![req_param("id", Some(TypeExpr::Ig))],
            Some(TypeExpr::Ig),
        ),
    );
    fns.insert(
        "tcp_accept".to_string(),
        native_fn_sig(
            vec![req_param("listener_id", Some(TypeExpr::Ig))],
            Some(TypeExpr::Ig),
        ),
    );
    fns.insert(
        "tcp_send".to_string(),
        native_fn_sig(
            vec![
                req_param("sock_id", Some(TypeExpr::Ig)),
                req_param("data", Some(TypeExpr::S)),
            ],
            Some(TypeExpr::Ig),
        ),
    );
    fns.insert(
        "tcp_recv".to_string(),
        native_fn_sig(
            vec![
                req_param("sock_id", Some(TypeExpr::Ig)),
                opt_param("max_bytes", Some(TypeExpr::Ig)),
            ],
            Some(TypeExpr::S),
        ),
    );
    fns.insert(
        "close".to_string(),
        native_fn_sig(vec![req_param("id", Some(TypeExpr::Ig))], Some(TypeExpr::B)),
    );
    fns.insert(
        "parse_url".to_string(),
        native_fn_sig(vec![req_param("url", Some(TypeExpr::S))], None),
    );
    fns.insert(
        "http_get".to_string(),
        native_fn_sig(vec![req_param("url", Some(TypeExpr::S))], None),
    );
    fns.insert(
        "http_post".to_string(),
        native_fn_sig(
            vec![
                req_param("url", Some(TypeExpr::S)),
                req_param("body", Some(TypeExpr::S)),
                opt_param("content_type", Some(TypeExpr::S)),
            ],
            None,
        ),
    );
    ModuleExportsSema {
        name: "net".to_string(),
        vars: HashMap::new(),
        fns,
        classes: HashMap::new(),
        interfaces: HashMap::new(),
        enums: HashMap::new(),
    }
}

fn is_raw_mem_op(name: &str) -> bool {
    matches!(
        name,
        "alloc"
            | "realloc"
            | "free"
            | "read_byte"
            | "read_u8"
            | "write_byte"
            | "write_u8"
            | "read_ig"
            | "write_ig"
            | "read_f"
            | "write_f"
            | "copy"
            | "addr"
    )
}

fn builtin_mem_module_sema() -> ModuleExportsSema {
    let mut fns = HashMap::new();
    fns.insert(
        "weak".to_string(),
        native_fn_sig(vec![req_param("obj", None)], None),
    );
    fns.insert(
        "drop".to_string(),
        native_fn_sig(vec![req_param("obj", None)], Some(TypeExpr::Void)),
    );
    fns.insert(
        "is_alive".to_string(),
        native_fn_sig(vec![req_param("obj", None)], Some(TypeExpr::B)),
    );
    fns.insert(
        "buffer".to_string(),
        native_fn_sig(vec![req_param("bytes", Some(TypeExpr::Ig))], None),
    );
    fns.insert(
        "alloc".to_string(),
        native_fn_sig(vec![req_param("bytes", Some(TypeExpr::Ig))], None),
    );
    fns.insert(
        "realloc".to_string(),
        native_fn_sig(
            vec![
                req_param("ptr", None),
                req_param("new_bytes", Some(TypeExpr::Ig)),
            ],
            None,
        ),
    );
    fns.insert(
        "free".to_string(),
        native_fn_sig(vec![req_param("ptr", None)], Some(TypeExpr::Void)),
    );
    for rb in ["read_byte", "read_u8", "read_ig"] {
        fns.insert(
            rb.to_string(),
            native_fn_sig(
                vec![
                    req_param("ptr", None),
                    req_param("offset", Some(TypeExpr::Ig)),
                ],
                Some(TypeExpr::Ig),
            ),
        );
    }
    fns.insert(
        "read_f".to_string(),
        native_fn_sig(
            vec![
                req_param("ptr", None),
                req_param("offset", Some(TypeExpr::Ig)),
            ],
            Some(TypeExpr::F),
        ),
    );
    for wb in ["write_byte", "write_u8", "write_ig"] {
        fns.insert(
            wb.to_string(),
            native_fn_sig(
                vec![
                    req_param("ptr", None),
                    req_param("offset", Some(TypeExpr::Ig)),
                    req_param("val", Some(TypeExpr::Ig)),
                ],
                Some(TypeExpr::Void),
            ),
        );
    }
    fns.insert(
        "write_f".to_string(),
        native_fn_sig(
            vec![
                req_param("ptr", None),
                req_param("offset", Some(TypeExpr::Ig)),
                req_param("val", None),
            ],
            Some(TypeExpr::Void),
        ),
    );
    fns.insert(
        "copy".to_string(),
        native_fn_sig(
            vec![
                req_param("dst", None),
                req_param("src", None),
                req_param("bytes", Some(TypeExpr::Ig)),
            ],
            Some(TypeExpr::Void),
        ),
    );
    fns.insert(
        "is_valid".to_string(),
        native_fn_sig(vec![req_param("ptr", None)], Some(TypeExpr::B)),
    );
    fns.insert(
        "addr".to_string(),
        native_fn_sig(vec![req_param("ptr", None)], Some(TypeExpr::Ig)),
    );
    fns.insert(
        "collect".to_string(),
        native_fn_sig(Vec::new(), Some(TypeExpr::Ig)),
    );
    fns.insert("stats".to_string(), native_fn_sig(Vec::new(), None));
    ModuleExportsSema {
        name: "mem".to_string(),
        vars: HashMap::new(),
        fns,
        classes: HashMap::new(),
        interfaces: HashMap::new(),
        enums: HashMap::new(),
    }
}

fn sema_module(name: &str, fns: HashMap<String, Vec<FnSig>>) -> ModuleExportsSema {
    ModuleExportsSema {
        name: name.to_string(),
        vars: HashMap::new(),
        fns,
        classes: HashMap::new(),
        interfaces: HashMap::new(),
        enums: HashMap::new(),
    }
}

fn builtin_hash_module_sema() -> ModuleExportsSema {
    let mut fns = HashMap::new();
    fns.insert(
        "sha256".to_string(),
        native_fn_sig(
            vec![req_param("data", Some(TypeExpr::S))],
            Some(TypeExpr::S),
        ),
    );
    fns.insert(
        "hmac_sha256".to_string(),
        native_fn_sig(
            vec![
                req_param("key", Some(TypeExpr::S)),
                req_param("data", Some(TypeExpr::S)),
            ],
            Some(TypeExpr::S),
        ),
    );
    for f in ["crc32", "fnv1a"] {
        fns.insert(
            f.to_string(),
            native_fn_sig(
                vec![req_param("data", Some(TypeExpr::S))],
                Some(TypeExpr::Ig),
            ),
        );
    }
    sema_module("hash", fns)
}

fn builtin_encoding_module_sema() -> ModuleExportsSema {
    let mut fns = HashMap::new();
    for f in [
        "base64_encode",
        "base64_decode",
        "hex_encode",
        "hex_decode",
        "url_encode",
        "url_decode",
    ] {
        fns.insert(
            f.to_string(),
            native_fn_sig(
                vec![req_param("text", Some(TypeExpr::S))],
                Some(TypeExpr::S),
            ),
        );
    }
    sema_module("encoding", fns)
}

fn builtin_datetime_module_sema() -> ModuleExportsSema {
    let mut fns = HashMap::new();
    fns.insert("now_utc".to_string(), native_fn_sig(Vec::new(), None));
    fns.insert(
        "from_timestamp".to_string(),
        native_fn_sig(vec![req_param("ts", None)], None),
    );
    fns.insert(
        "make_date".to_string(),
        native_fn_sig(
            vec![
                req_param("year", Some(TypeExpr::Ig)),
                req_param("month", Some(TypeExpr::Ig)),
                req_param("day", Some(TypeExpr::Ig)),
            ],
            None,
        ),
    );
    fns.insert(
        "make_datetime".to_string(),
        native_fn_sig(
            vec![
                req_param("year", Some(TypeExpr::Ig)),
                req_param("month", Some(TypeExpr::Ig)),
                req_param("day", Some(TypeExpr::Ig)),
                req_param("hour", Some(TypeExpr::Ig)),
                req_param("minute", Some(TypeExpr::Ig)),
                req_param("second", Some(TypeExpr::Ig)),
            ],
            None,
        ),
    );
    fns.insert(
        "parse_iso".to_string(),
        native_fn_sig(vec![req_param("text", Some(TypeExpr::S))], None),
    );
    fns.insert(
        "format_iso".to_string(),
        native_fn_sig(vec![req_param("dt_or_ts", None)], Some(TypeExpr::S)),
    );
    fns.insert(
        "add_days".to_string(),
        native_fn_sig(
            vec![
                req_param("dt_or_ts", None),
                req_param("days", Some(TypeExpr::Ig)),
            ],
            None,
        ),
    );
    fns.insert(
        "add_seconds".to_string(),
        native_fn_sig(
            vec![
                req_param("dt_or_ts", None),
                req_param("seconds", Some(TypeExpr::Ig)),
            ],
            None,
        ),
    );
    fns.insert(
        "diff_seconds".to_string(),
        native_fn_sig(
            vec![req_param("a", None), req_param("b", None)],
            Some(TypeExpr::Ig),
        ),
    );
    fns.insert(
        "is_leap_year".to_string(),
        native_fn_sig(
            vec![req_param("year", Some(TypeExpr::Ig))],
            Some(TypeExpr::B),
        ),
    );
    fns.insert(
        "days_in_month".to_string(),
        native_fn_sig(
            vec![
                req_param("year", Some(TypeExpr::Ig)),
                req_param("month", Some(TypeExpr::Ig)),
            ],
            Some(TypeExpr::Ig),
        ),
    );
    sema_module("datetime", fns)
}

fn builtin_csv_module_sema() -> ModuleExportsSema {
    let mut fns = HashMap::new();
    fns.insert(
        "parse".to_string(),
        native_fn_sig(vec![req_param("text", Some(TypeExpr::S))], None),
    );
    fns.insert(
        "parse_maps".to_string(),
        native_fn_sig(vec![req_param("text", Some(TypeExpr::S))], None),
    );
    fns.insert(
        "stringify".to_string(),
        native_fn_sig(vec![req_param("rows", None)], Some(TypeExpr::S)),
    );
    fns.insert(
        "stringify_maps".to_string(),
        native_fn_sig(
            vec![req_param("records", None), opt_param("headers", None)],
            Some(TypeExpr::S),
        ),
    );
    sema_module("csv", fns)
}

fn builtin_xml_module_sema() -> ModuleExportsSema {
    let mut fns = HashMap::new();
    fns.insert(
        "parse".to_string(),
        native_fn_sig(vec![req_param("text", Some(TypeExpr::S))], None),
    );
    fns.insert(
        "stringify".to_string(),
        native_fn_sig(vec![req_param("node", None)], Some(TypeExpr::S)),
    );
    fns.insert(
        "escape".to_string(),
        native_fn_sig(
            vec![req_param("text", Some(TypeExpr::S))],
            Some(TypeExpr::S),
        ),
    );
    fns.insert(
        "unescape".to_string(),
        native_fn_sig(
            vec![req_param("text", Some(TypeExpr::S))],
            Some(TypeExpr::S),
        ),
    );
    sema_module("xml", fns)
}

fn builtin_compression_module_sema() -> ModuleExportsSema {
    let mut fns = HashMap::new();
    fns.insert(
        "crc32".to_string(),
        native_fn_sig(
            vec![req_param("text", Some(TypeExpr::S))],
            Some(TypeExpr::Ig),
        ),
    );
    for f in [
        "gzip_compress",
        "gzip_decompress",
        "deflate_b64",
        "inflate_b64",
    ] {
        fns.insert(
            f.to_string(),
            native_fn_sig(
                vec![req_param("data", Some(TypeExpr::S))],
                Some(TypeExpr::S),
            ),
        );
    }
    fns.insert(
        "zip_write".to_string(),
        native_fn_sig(
            vec![
                req_param("path", Some(TypeExpr::S)),
                req_param("files", None),
            ],
            Some(TypeExpr::Void),
        ),
    );
    fns.insert(
        "zip_read".to_string(),
        native_fn_sig(vec![req_param("path", Some(TypeExpr::S))], None),
    );
    sema_module("compression", fns)
}

fn builtin_process_module_sema() -> ModuleExportsSema {
    let mut fns = HashMap::new();
    fns.insert(
        "run".to_string(),
        native_fn_sig(
            vec![
                req_param("program", Some(TypeExpr::S)),
                opt_param("args", None),
                opt_param("cwd", Some(TypeExpr::S)),
                opt_param("env", None),
            ],
            None,
        ),
    );
    fns.insert(
        "shell".to_string(),
        native_fn_sig(vec![req_param("command", Some(TypeExpr::S))], None),
    );
    fns.insert(
        "pid".to_string(),
        native_fn_sig(Vec::new(), Some(TypeExpr::Ig)),
    );
    sema_module("process", fns)
}

fn builtin_env_module_sema() -> ModuleExportsSema {
    let mut fns = HashMap::new();
    fns.insert(
        "get".to_string(),
        native_fn_sig(
            vec![
                req_param("key", Some(TypeExpr::S)),
                opt_param("default", None),
            ],
            None,
        ),
    );
    fns.insert(
        "set".to_string(),
        native_fn_sig(
            vec![
                req_param("key", Some(TypeExpr::S)),
                req_param("val", Some(TypeExpr::S)),
            ],
            Some(TypeExpr::Void),
        ),
    );
    fns.insert(
        "has".to_string(),
        native_fn_sig(vec![req_param("key", Some(TypeExpr::S))], Some(TypeExpr::B)),
    );
    fns.insert(
        "remove".to_string(),
        native_fn_sig(
            vec![req_param("key", Some(TypeExpr::S))],
            Some(TypeExpr::Void),
        ),
    );
    fns.insert("all".to_string(), native_fn_sig(Vec::new(), None));
    fns.insert(
        "get_ig".to_string(),
        native_fn_sig(
            vec![
                req_param("key", Some(TypeExpr::S)),
                req_param("default", Some(TypeExpr::Ig)),
            ],
            Some(TypeExpr::Ig),
        ),
    );
    fns.insert(
        "get_b".to_string(),
        native_fn_sig(
            vec![
                req_param("key", Some(TypeExpr::S)),
                req_param("default", Some(TypeExpr::B)),
            ],
            Some(TypeExpr::B),
        ),
    );
    fns.insert(
        "load_dotenv".to_string(),
        native_fn_sig(vec![opt_param("path", Some(TypeExpr::S))], None),
    );
    sema_module("env", fns)
}

fn builtin_testing_module_sema() -> ModuleExportsSema {
    let mut fns = HashMap::new();
    fns.insert(
        "assert_ne".to_string(),
        native_fn_sig(
            vec![
                req_param("a", None),
                req_param("b", None),
                opt_param("msg", None),
            ],
            Some(TypeExpr::Void),
        ),
    );
    fns.insert(
        "assert_true".to_string(),
        native_fn_sig(
            vec![req_param("cond", Some(TypeExpr::B)), opt_param("msg", None)],
            Some(TypeExpr::Void),
        ),
    );
    fns.insert(
        "assert_false".to_string(),
        native_fn_sig(
            vec![req_param("cond", Some(TypeExpr::B)), opt_param("msg", None)],
            Some(TypeExpr::Void),
        ),
    );
    fns.insert(
        "assert_approx".to_string(),
        native_fn_sig(
            vec![
                req_param("a", None),
                req_param("b", None),
                opt_param("tol", None),
                opt_param("msg", None),
            ],
            Some(TypeExpr::Void),
        ),
    );
    fns.insert(
        "assert_throws".to_string(),
        native_fn_sig(
            vec![
                req_param("fn_val", None),
                opt_param("expected_msg", Some(TypeExpr::S)),
            ],
            Some(TypeExpr::S),
        ),
    );
    fns.insert(
        "fail".to_string(),
        native_fn_sig(vec![opt_param("msg", None)], Some(TypeExpr::Void)),
    );
    sema_module("testing", fns)
}

fn widen_numeric(a: &TypeExpr, b: &TypeExpr) -> TypeExpr {
    if *a == TypeExpr::Cx || *b == TypeExpr::Cx {
        TypeExpr::Cx
    } else if *a == TypeExpr::F || *b == TypeExpr::F {
        TypeExpr::F
    } else if *a == TypeExpr::Big || *b == TypeExpr::Big {
        TypeExpr::Big
    } else {
        TypeExpr::Ig
    }
}

fn extract_not_null_var(cond: &Expr) -> Option<String> {
    if let ExprKind::Binary {
        left,
        op: BinaryOp::NotEq,
        right,
    } = &cond.kind
    {
        if matches!(right.kind, ExprKind::Null) {
            if let ExprKind::Ident(name) = &left.kind {
                return Some(name.clone());
            }
        }
        if matches!(left.kind, ExprKind::Null) {
            if let ExprKind::Ident(name) = &right.kind {
                return Some(name.clone());
            }
        }
    }
    None
}

fn guarantees_return(stmts: &[Stmt]) -> bool {
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::Return { .. } => return true,
            StmtKind::If {
                branches,
                else_body: Some(eb),
            }
            | StmtKind::Check {
                branches,
                else_body: Some(eb),
            } if branches.iter().all(|(_, b)| guarantees_return(b)) && guarantees_return(eb) => {
                return true;
            }
            StmtKind::Match { arms, .. }
                if arms.iter().any(|(p, g, _, _)| {
                    g.is_none() && matches!(p, MatchPattern::Wildcard | MatchPattern::Binding(_))
                }) && arms.iter().all(|(_, _, _, b)| guarantees_return(b)) =>
            {
                return true;
            }
            StmtKind::Unsafe { body } | StmtKind::Arena { body, .. } if guarantees_return(body) => {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn is_mutating_method(method: &str) -> bool {
    matches!(
        method,
        "add" | "expand" | "remove" | "delete" | "pop" | "clear" | "sort" | "dsort" | "update"
    )
}

fn extract_root_ident(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Ident(n) => Some(n.clone()),
        ExprKind::Index { target, .. } | ExprKind::FieldAccess { target, .. } => {
            extract_root_ident(target)
        }
        _ => None,
    }
}

fn find_mutated_params(params: &[Param], stmts: &[Stmt]) -> HashSet<usize> {
    let mut mutated = HashSet::new();
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::IndexAssign { target, .. } => {
                if let Some(root) = extract_root_ident(target) {
                    if let Some(idx) = params.iter().position(|p| p.name == root) {
                        mutated.insert(idx);
                    }
                }
            }
            StmtKind::ExprStmt(e) => collect_mutated_param_expr(e, params, &mut mutated),
            StmtKind::If {
                branches,
                else_body,
            }
            | StmtKind::Check {
                branches,
                else_body,
            } => {
                for (_, b) in branches {
                    mutated.extend(find_mutated_params(params, b));
                }
                if let Some(eb) = else_body {
                    mutated.extend(find_mutated_params(params, eb));
                }
            }
            StmtKind::For { body, .. }
            | StmtKind::While { body, .. }
            | StmtKind::ParallelFor { body, .. } => {
                mutated.extend(find_mutated_params(params, body));
            }
            _ => {}
        }
    }
    mutated
}

fn collect_mutated_param_expr(expr: &Expr, params: &[Param], mutated: &mut HashSet<usize>) {
    match &expr.kind {
        ExprKind::MethodCall {
            target,
            method,
            args,
        } => {
            if is_mutating_method(method) {
                if let Some(root) = extract_root_ident(target) {
                    if let Some(idx) = params.iter().position(|p| p.name == root) {
                        mutated.insert(idx);
                    }
                }
            }
            for a in args {
                collect_mutated_param_expr(&a.value, params, mutated);
            }
        }
        ExprKind::Binary { left, right, .. } => {
            collect_mutated_param_expr(left, params, mutated);
            collect_mutated_param_expr(right, params, mutated);
        }
        _ => {}
    }
}

fn block_impurity_reason(stmts: &[Stmt], locals: &HashSet<String>) -> Option<String> {
    let mut scope_locals = locals.clone();
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::Assign { name, value, .. } => {
                if let Some(r) = expr_impurity_reason(value) {
                    return Some(r);
                }
                scope_locals.insert(name.clone());
            }
            StmtKind::AugAssign { name, value, .. } => {
                if !scope_locals.contains(name) {
                    return Some(format!("cannot mutate outer variable '{}'", name));
                }
                if let Some(r) = expr_impurity_reason(value) {
                    return Some(r);
                }
            }
            StmtKind::IndexAssign { target, .. } => {
                return Some(format!(
                    "cannot mutate collection '{}' inside pure predicate",
                    extract_root_ident(target).unwrap_or_else(|| "<expr>".into())
                ));
            }
            StmtKind::Return { values } => {
                for v in values {
                    if let Some(r) = expr_impurity_reason(v) {
                        return Some(r);
                    }
                }
            }
            StmtKind::ExprStmt(e) => {
                if let Some(r) = expr_impurity_reason(e) {
                    return Some(r);
                }
            }
            StmtKind::If {
                branches,
                else_body,
            }
            | StmtKind::Check {
                branches,
                else_body,
            } => {
                for (c, b) in branches {
                    if let Some(r) = expr_impurity_reason(c) {
                        return Some(r);
                    }
                    if let Some(r) = block_impurity_reason(b, &scope_locals) {
                        return Some(r);
                    }
                }
                if let Some(eb) = else_body {
                    if let Some(r) = block_impurity_reason(eb, &scope_locals) {
                        return Some(r);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn expr_impurity_reason(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Unary { expr: inner, .. } => expr_impurity_reason(inner),
        ExprKind::Binary { left, right, .. } => {
            expr_impurity_reason(left).or_else(|| expr_impurity_reason(right))
        }
        ExprKind::Call { callee, args } => {
            if let ExprKind::Ident(n) = &callee.kind {
                if n == "print" || n == "input" {
                    return Some(format!("side-effecting call '{}()'", n));
                }
            }
            for a in args {
                if let Some(r) = expr_impurity_reason(&a.value) {
                    return Some(r);
                }
            }
            None
        }
        ExprKind::MethodCall {
            target,
            method,
            args,
        } => {
            if is_mutating_method(method) {
                return Some(format!("mutating method '.{}()'", method));
            }
            expr_impurity_reason(target)
                .or_else(|| args.iter().find_map(|a| expr_impurity_reason(&a.value)))
        }
        ExprKind::List(items) | ExprKind::Tuple(items) | ExprKind::Set(items) => {
            items.iter().find_map(expr_impurity_reason)
        }
        _ => None,
    }
}

fn collect_destruct_names(pat: &DestructPattern, out: &mut Vec<String>) {
    match pat {
        DestructPattern::Ident(n) => out.push(n.clone()),
        DestructPattern::Rest(Some(n)) => out.push(n.clone()),
        DestructPattern::Rest(None) => {}
        DestructPattern::Tuple(elems) | DestructPattern::List(elems) => {
            for e in elems {
                collect_destruct_names(e, out);
            }
        }
    }
}

fn collect_match_pattern_bindings(pat: &MatchPattern, out: &mut Vec<(String, Option<TypeExpr>)>) {
    match pat {
        MatchPattern::Binding(n) => out.push((n.clone(), None)),
        MatchPattern::Rest(Some(n)) => out.push((n.clone(), None)),
        MatchPattern::TypePattern {
            binding: Some(n),
            ty,
        } => out.push((n.clone(), Some(ty.clone()))),
        MatchPattern::Or(alts) => {
            for a in alts {
                collect_match_pattern_bindings(a, out);
            }
        }
        MatchPattern::Tuple(elems) | MatchPattern::List(elems) => {
            for e in elems {
                collect_match_pattern_bindings(e, out);
            }
        }
        MatchPattern::Enum { args, .. } => {
            for a in args {
                collect_match_pattern_bindings(a, out);
            }
        }
        _ => {}
    }
}

fn stmts_contain_yield(stmts: &[Stmt]) -> bool {
    stmts.iter().any(stmt_contains_yield)
}

fn stmt_contains_yield(stmt: &Stmt) -> bool {
    match &stmt.kind {
        StmtKind::Yield { .. } => true,
        StmtKind::If {
            branches,
            else_body,
        }
        | StmtKind::Check {
            branches,
            else_body,
        } => {
            branches.iter().any(|(_, b)| stmts_contain_yield(b))
                || else_body.as_deref().is_some_and(stmts_contain_yield)
        }
        StmtKind::Match { arms, .. } => arms.iter().any(|(_, _, _, b)| stmts_contain_yield(b)),
        StmtKind::While { body, .. }
        | StmtKind::For { body, .. }
        | StmtKind::Unsafe { body }
        | StmtKind::Arena { body, .. } => stmts_contain_yield(body),
        StmtKind::Try {
            body,
            handlers,
            finally_body,
        } => {
            stmts_contain_yield(body)
                || handlers.iter().any(|h| stmts_contain_yield(&h.body))
                || finally_body.as_deref().is_some_and(stmts_contain_yield)
        }
        _ => false,
    }
}
