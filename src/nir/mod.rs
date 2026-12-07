pub mod opt;
pub use opt::{optimize_module, OptStats};

use std::collections::{HashMap, HashSet};

use crate::ast::{
    AugOp, BinaryOp, CallArg, Decorator, DestructPattern, EnumVariantDef, Expr, ExprKind,
    ImportItem, MatchPattern, Param, Program, Stmt, StmtKind, TypeExpr, UnaryOp,
};
use crate::diagnostics::Span;
use crate::runtime::RuntimeErrorKind;

/// Distinct SSA value identifier (each definition creates a new `ValueId`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ValueId(pub usize);

/// Basic block identifier inside a NIR function.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockId(pub usize);

#[derive(Debug, Clone)]
pub enum NirConst {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    Null,
}

#[derive(Debug, Clone)]
pub enum NirCollectionKind {
    List,
    Tuple,
    Set,
}

#[derive(Debug, Clone)]
pub enum NirParallelOp {
    Sum,
    Min,
    Max,
    Count,
}

#[derive(Debug, Clone)]
pub enum NirOp {
    Const(NirConst),
    Phi(Vec<(BlockId, ValueId)>),
    Unary {
        op: UnaryOp,
        operand: ValueId,
    },
    Binary {
        op: BinaryOp,
        left: ValueId,
        right: ValueId,
    },
    MakeCollection {
        kind: NirCollectionKind,
        items: Vec<ValueId>,
    },
    MakeMap(Vec<(ValueId, ValueId)>),
    Index {
        target: ValueId,
        index: ValueId,
    },
    Slice {
        target: ValueId,
        start: Option<ValueId>,
        stop: Option<ValueId>,
        step: Option<ValueId>,
    },
    IndexStore {
        target: ValueId,
        index: ValueId,
        value: ValueId,
    },
    FieldAccess {
        target: ValueId,
        field: String,
    },
    FieldStore {
        target: ValueId,
        field: String,
        value: ValueId,
    },
    ClassRef(String),
    NewInstance {
        class_name: String,
        args: Vec<ValueId>,
    },
    SuperMethodCall {
        class_name: String,
        receiver: ValueId,
        method: String,
        args: Vec<ValueId>,
    },
    GetCaughtError,
    ErrorMatches {
        error: ValueId,
        type_name: String,
    },
    Call {
        callee: String,
        args: Vec<ValueId>,
    },
    CallValue {
        callee: ValueId,
        args: Vec<ValueId>,
    },
    MethodCall {
        target: ValueId,
        method: String,
        args: Vec<ValueId>,
    },
    MakeClosure {
        fn_name: String,
        captures: Vec<ValueId>,
    },
    CheckType {
        value: ValueId,
        expected: TypeExpr,
    },
    CheckNonNull {
        value: ValueId,
    },
    Cast {
        value: ValueId,
        target: TypeExpr,
    },
    TryBegin {
        catch_block: BlockId,
    },
    TryEnd,
    ArenaEnter,
    ArenaExit(ValueId),
    ParallelFor {
        iter: ValueId,
        body_fn: String,
    },
    ParallelReduce {
        op: NirParallelOp,
        items: ValueId,
        predicate: Option<ValueId>,
    },
    LoadGlobal(String),
    StoreGlobal {
        name: String,
        value: ValueId,
    },
}

#[derive(Debug, Clone)]
pub struct NirInst {
    pub dest: ValueId,
    pub op: NirOp,
}

#[derive(Debug, Clone)]
pub enum Terminator {
    Jump(BlockId),
    CondBranch {
        cond: ValueId,
        then_bb: BlockId,
        else_bb: BlockId,
    },
    Return(Option<ValueId>),
    Throw(Option<ValueId>),
}

#[derive(Debug, Clone)]
pub struct BasicBlock {
    pub id: BlockId,
    pub insts: Vec<NirInst>,
    pub terminator: Option<Terminator>,
}

#[derive(Debug, Clone)]
pub struct NirFunction {
    pub name: String,
    pub params: Vec<(String, ValueId, Option<TypeExpr>)>,
    pub return_type: Option<TypeExpr>,
    pub blocks: Vec<BasicBlock>,
    pub entry: BlockId,
}

#[derive(Debug, Clone)]
pub struct NirClassMeta {
    pub name: String,
    pub parent: Option<String>,
    pub hierarchy: Vec<String>,
    pub interfaces: Vec<String>,
    pub is_abstract: bool,
    pub is_frozen: bool,
    pub base_error_kind: Option<String>,
    pub methods: HashMap<String, String>,
    pub static_methods: HashSet<String>,
    pub class_methods: HashSet<String>,
    pub properties: HashMap<String, (Option<String>, Option<String>)>,
}

#[derive(Debug, Clone)]
pub struct NirModule {
    pub functions: Vec<NirFunction>,
    pub classes: Vec<NirClassMeta>,
    pub entry_function: String,
}

/// Lower a validated Nova AST into SSA NIR.
pub fn lower_program(program: &Program) -> NirModule {
    let mut lowerer = Lowerer::new();
    let main_fn = lowerer.lower_function("__main", &[], None, &program.statements);
    let mut functions = lowerer.extra_functions;
    functions.insert(0, main_fn);
    NirModule {
        functions,
        classes: lowerer.classes,
        entry_function: "__main".to_string(),
    }
}

/// Verify SSA structural & single-definition invariants on a NIR module.
pub fn verify_module(module: &NirModule) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    for func in &module.functions {
        if func.blocks.is_empty() {
            errors.push(format!("function '{}' has no basic blocks", func.name));
            continue;
        }
        let valid_blocks: HashSet<BlockId> = func.blocks.iter().map(|b| b.id).collect();
        if !valid_blocks.contains(&func.entry) {
            errors.push(format!(
                "function '{}' entry block {:?} does not exist",
                func.name, func.entry
            ));
        }

        let mut defined: HashSet<ValueId> = HashSet::new();
        for (_, param_val, _) in &func.params {
            if !defined.insert(*param_val) {
                errors.push(format!(
                    "function '{}' has duplicate parameter SSA value {:?}",
                    func.name, param_val
                ));
            }
        }

        for bb in &func.blocks {
            for inst in &bb.insts {
                if !defined.insert(inst.dest) {
                    errors.push(format!(
                        "function '{}' redefines SSA value {:?} (SSA violation)",
                        func.name, inst.dest
                    ));
                }
            }
            if bb.terminator.is_none() {
                errors.push(format!(
                    "function '{}' block {:?} is missing a terminator",
                    func.name, bb.id
                ));
            }
        }

        for bb in &func.blocks {
            for inst in &bb.insts {
                for used in op_uses(&inst.op) {
                    if !defined.contains(&used) {
                        errors.push(format!(
                            "function '{}' block {:?} uses undefined SSA value {:?}",
                            func.name, bb.id, used
                        ));
                    }
                }
                if let NirOp::Phi(incoming) = &inst.op {
                    for (pred_bb, _) in incoming {
                        if !valid_blocks.contains(pred_bb) {
                            errors.push(format!(
                                "function '{}' Phi references invalid block {:?}",
                                func.name, pred_bb
                            ));
                        }
                    }
                }
                if let NirOp::TryBegin { catch_block } = &inst.op {
                    if !valid_blocks.contains(catch_block) {
                        errors.push(format!(
                            "function '{}' TryBegin references invalid catch block {:?}",
                            func.name, catch_block
                        ));
                    }
                }
            }
            if let Some(term) = &bb.terminator {
                match term {
                    Terminator::Jump(t) => {
                        if !valid_blocks.contains(t) {
                            errors.push(format!(
                                "function '{}' Jump target {:?} does not exist",
                                func.name, t
                            ));
                        }
                    }
                    Terminator::CondBranch {
                        cond,
                        then_bb,
                        else_bb,
                    } => {
                        if !defined.contains(cond) {
                            errors.push(format!(
                                "function '{}' CondBranch uses undefined {:?}",
                                func.name, cond
                            ));
                        }
                        if !valid_blocks.contains(then_bb) || !valid_blocks.contains(else_bb) {
                            errors.push(format!(
                                "function '{}' CondBranch references invalid block",
                                func.name
                            ));
                        }
                    }
                    Terminator::Return(Some(v)) | Terminator::Throw(Some(v)) => {
                        if !defined.contains(v) {
                            errors.push(format!(
                                "function '{}' terminator uses undefined {:?}",
                                func.name, v
                            ));
                        }
                    }
                    Terminator::Return(None) | Terminator::Throw(None) => {}
                }
            }
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

struct Lowerer {
    next_val: usize,
    next_lambda: usize,
    extra_functions: Vec<NirFunction>,
    classes: Vec<NirClassMeta>,
    class_map: HashMap<String, NirClassMeta>,
    current_class: Option<String>,
    enum_names: Vec<String>,
}

struct LoopCtx {
    continue_bb: BlockId,
    break_bb: BlockId,
    step_incoming: Vec<(BlockId, HashMap<String, ValueId>)>,
    exit_incoming: Vec<(BlockId, HashMap<String, ValueId>)>,
}

struct FnBuilder<'a> {
    lowerer: &'a mut Lowerer,
    blocks: Vec<BasicBlock>,
    current_bb: BlockId,
    env: HashMap<String, ValueId>,
    loop_targets: Vec<LoopCtx>,
    arena_stack: Vec<ValueId>,
    imported_modules: HashMap<String, String>,
    imported_natives: HashMap<String, String>,
}

impl Lowerer {
    fn new() -> Self {
        Self {
            next_val: 0,
            next_lambda: 0,
            extra_functions: Vec::new(),
            classes: Vec::new(),
            class_map: HashMap::new(),
            current_class: None,
            enum_names: Vec::new(),
        }
    }

    fn fresh_val(&mut self) -> ValueId {
        let id = ValueId(self.next_val);
        self.next_val += 1;
        id
    }

    fn lower_function(
        &mut self,
        name: &str,
        params: &[Param],
        return_type: Option<TypeExpr>,
        body: &[Stmt],
    ) -> NirFunction {
        let mut param_defs = Vec::with_capacity(params.len());
        let mut initial_env = HashMap::new();
        for p in params {
            let vid = self.fresh_val();
            param_defs.push((p.name.clone(), vid, p.type_ann.clone()));
            initial_env.insert(p.name.clone(), vid);
        }

        let entry = BlockId(0);
        let mut builder = FnBuilder {
            lowerer: self,
            blocks: vec![BasicBlock {
                id: entry,
                insts: Vec::new(),
                terminator: None,
            }],
            current_bb: entry,
            env: initial_env,
            loop_targets: Vec::new(),
            arena_stack: Vec::new(),
            imported_modules: HashMap::new(),
            imported_natives: HashMap::new(),
        };

        for stmt in body {
            builder.lower_stmt(stmt);
            if builder.is_terminated() {
                break;
            }
        }
        if !builder.is_terminated() {
            builder.terminate(Terminator::Return(None));
        }

        NirFunction {
            name: name.to_string(),
            params: param_defs,
            return_type,
            blocks: builder.blocks,
            entry,
        }
    }
}

impl<'a> FnBuilder<'a> {
    fn new_block(&mut self) -> BlockId {
        let id = BlockId(self.blocks.len());
        self.blocks.push(BasicBlock {
            id,
            insts: Vec::new(),
            terminator: None,
        });
        id
    }

    fn switch_to(&mut self, bb: BlockId) {
        self.current_bb = bb;
    }

    fn is_terminated(&self) -> bool {
        self.blocks[self.current_bb.0].terminator.is_some()
    }

    fn emit(&mut self, op: NirOp) -> ValueId {
        let dest = self.lowerer.fresh_val();
        self.blocks[self.current_bb.0]
            .insts
            .push(NirInst { dest, op });
        dest
    }

    fn terminate(&mut self, term: Terminator) {
        if !self.is_terminated() {
            self.blocks[self.current_bb.0].terminator = Some(term);
        }
    }

    fn lower_stmt(&mut self, stmt: &Stmt) {
        if self.is_terminated() {
            return;
        }
        match &stmt.kind {
            StmtKind::Assign {
                name,
                type_ann,
                value,
                ..
            } => {
                let mut val = self.lower_expr(value);
                if let Some(ty) = type_ann {
                    val = self.emit(NirOp::CheckType {
                        value: val,
                        expected: ty.clone(),
                    });
                }
                self.env.insert(name.clone(), val);
            }
            StmtKind::TupleUnpack { names, value } => {
                let tup = self.lower_expr(value);
                for (i, n) in names.iter().enumerate() {
                    let idx_v = self.emit(NirOp::Const(NirConst::Int(i as i64)));
                    let elem = self.emit(NirOp::Index {
                        target: tup,
                        index: idx_v,
                    });
                    self.env.insert(n.clone(), elem);
                }
            }
            StmtKind::DestructAssign {
                pattern,
                is_const: _,
                value,
            } => {
                let val = self.lower_expr(value);
                self.lower_destruct_pattern(val, pattern);
            }
            StmtKind::IndexAssign {
                target,
                index,
                value,
            } => {
                let t = self.lower_expr(target);
                let i = self.lower_expr(index);
                let v = self.lower_expr(value);
                self.emit(NirOp::IndexStore {
                    target: t,
                    index: i,
                    value: v,
                });
            }
            StmtKind::FieldAssign {
                target,
                field,
                value,
                ..
            } => {
                let t = self.lower_expr(target);
                let v = self.lower_expr(value);
                self.emit(NirOp::FieldStore {
                    target: t,
                    field: field.clone(),
                    value: v,
                });
            }
            StmtKind::AugAssign { name, op, value } => {
                let lhs = self.lookup_or_global(name);
                let rhs = self.lower_expr(value);
                let bin_op = match op {
                    AugOp::Add => BinaryOp::Add,
                    AugOp::Sub => BinaryOp::Sub,
                    AugOp::Mul => BinaryOp::Mul,
                    AugOp::Div => BinaryOp::Div,
                    AugOp::FloorDiv => BinaryOp::FloorDiv,
                    AugOp::Mod => BinaryOp::Mod,
                };
                let updated = self.emit(NirOp::Binary {
                    op: bin_op,
                    left: lhs,
                    right: rhs,
                });
                self.env.insert(name.clone(), updated);
            }
            StmtKind::If {
                branches,
                else_body,
            }
            | StmtKind::Check {
                branches,
                else_body,
            } => {
                let merge_bb = self.new_block();
                let env_before = self.env.clone();
                let mut incoming_envs: Vec<(BlockId, HashMap<String, ValueId>)> = Vec::new();

                for (cond, body) in branches {
                    let cond_val = self.lower_expr(cond);
                    let then_bb = self.new_block();
                    let next_bb = self.new_block();
                    self.terminate(Terminator::CondBranch {
                        cond: cond_val,
                        then_bb,
                        else_bb: next_bb,
                    });

                    self.switch_to(then_bb);
                    self.env = env_before.clone();
                    for s in body {
                        self.lower_stmt(s);
                    }
                    if !self.is_terminated() {
                        let end_bb = self.current_bb;
                        incoming_envs.push((end_bb, self.env.clone()));
                        self.terminate(Terminator::Jump(merge_bb));
                    }

                    self.switch_to(next_bb);
                    self.env = env_before.clone();
                }

                if let Some(eb) = else_body {
                    for s in eb {
                        self.lower_stmt(s);
                    }
                }
                if !self.is_terminated() {
                    let end_bb = self.current_bb;
                    incoming_envs.push((end_bb, self.env.clone()));
                    self.terminate(Terminator::Jump(merge_bb));
                }

                self.switch_to(merge_bb);
                self.env = env_before;
                if !incoming_envs.is_empty() {
                    self.insert_phis(&incoming_envs);
                }
            }
            StmtKind::Match { subject, arms } => {
                let subj = self.lower_expr(subject);
                let merge_bb = self.new_block();
                let env_before = self.env.clone();
                let mut incoming_envs = Vec::new();

                for (pat, guard, _, body) in arms {
                    let fail_bb = self.new_block();
                    self.env = env_before.clone();
                    self.lower_match_pattern(subj, pat, fail_bb);
                    if !self.is_terminated() {
                        if let Some(g_expr) = guard {
                            let g_val = self.lower_expr(g_expr);
                            let body_bb = self.new_block();
                            self.terminate(Terminator::CondBranch {
                                cond: g_val,
                                then_bb: body_bb,
                                else_bb: fail_bb,
                            });
                            self.switch_to(body_bb);
                        }
                        for s in body {
                            self.lower_stmt(s);
                        }
                        if !self.is_terminated() {
                            incoming_envs.push((self.current_bb, self.env.clone()));
                            self.terminate(Terminator::Jump(merge_bb));
                        }
                    }
                    self.switch_to(fail_bb);
                    self.env = env_before.clone();
                }
                if !self.is_terminated() {
                    incoming_envs.push((self.current_bb, self.env.clone()));
                    self.terminate(Terminator::Jump(merge_bb));
                }
                self.switch_to(merge_bb);
                self.env = env_before;
                if !incoming_envs.is_empty() {
                    self.insert_phis(&incoming_envs);
                }
            }
            StmtKind::While { cond, body } => {
                let pre_bb = self.current_bb;
                let cond_bb = self.new_block();
                let body_bb = self.new_block();
                let exit_bb = self.new_block();
                let env_before = self.env.clone();
                self.terminate(Terminator::Jump(cond_bb));

                self.switch_to(cond_bb);
                // Insert header Phis for every variable live before the loop
                let mut header_phis: Vec<(String, usize, ValueId)> = Vec::new();
                let keys: Vec<String> = env_before.keys().cloned().collect();
                for name in keys {
                    let pre_val = env_before[&name];
                    let inst_idx = self.blocks[cond_bb.0].insts.len();
                    let phi_id = self.emit(NirOp::Phi(vec![(pre_bb, pre_val)]));
                    self.env.insert(name.clone(), phi_id);
                    header_phis.push((name, inst_idx, phi_id));
                }

                let cond_val = self.lower_expr(cond);
                self.terminate(Terminator::CondBranch {
                    cond: cond_val,
                    then_bb: body_bb,
                    else_bb: exit_bb,
                });

                self.switch_to(body_bb);
                let env_at_header = self.env.clone();
                self.loop_targets.push(LoopCtx {
                    continue_bb: cond_bb,
                    break_bb: exit_bb,
                    step_incoming: Vec::new(),
                    exit_incoming: Vec::new(),
                });
                for s in body {
                    self.lower_stmt(s);
                }
                let mut lctx = self.loop_targets.pop().unwrap();
                if !self.is_terminated() {
                    let body_end_bb = self.current_bb;
                    lctx.step_incoming.push((body_end_bb, self.env.clone()));
                    self.terminate(Terminator::Jump(cond_bb));
                }
                for (pred_bb, pred_env) in &lctx.step_incoming {
                    for (name, inst_idx, _) in &header_phis {
                        let back_val = pred_env.get(name).copied().unwrap_or(env_at_header[name]);
                        if let NirOp::Phi(ref mut incoming) =
                            self.blocks[cond_bb.0].insts[*inst_idx].op
                        {
                            incoming.push((*pred_bb, back_val));
                        }
                    }
                }

                self.switch_to(exit_bb);
                self.env = env_at_header.clone();
                if !lctx.exit_incoming.is_empty() {
                    let mut all_exit = vec![(cond_bb, env_at_header)];
                    all_exit.extend(lctx.exit_incoming);
                    self.insert_phis(&all_exit);
                }
            }
            StmtKind::For {
                var,
                var_pattern,
                iter,
                filter,
                body,
            } => {
                let pre_bb = self.current_bb;
                if let ExprKind::Range { start, stop, step } = &iter.kind {
                    let start_v = match start {
                        Some(s) => self.lower_expr(s),
                        None => self.emit(NirOp::Const(NirConst::Int(0))),
                    };
                    let stop_v = self.lower_expr(stop);
                    let step_v = match step {
                        Some(st) => self.lower_expr(st),
                        None => self.emit(NirOp::Const(NirConst::Int(1))),
                    };
                    let cond_bb = self.new_block();
                    let body_bb = self.new_block();
                    let step_bb = self.new_block();
                    let exit_bb = self.new_block();
                    let env_before = self.env.clone();
                    self.terminate(Terminator::Jump(cond_bb));

                    self.switch_to(cond_bb);
                    let idx_inst = self.blocks[cond_bb.0].insts.len();
                    let idx_phi = self.emit(NirOp::Phi(vec![(pre_bb, start_v)]));
                    self.env.insert(var.clone(), idx_phi);

                    let mut header_phis: Vec<(String, usize)> = Vec::new();
                    for (name, &pre_val) in &env_before {
                        if name == var {
                            continue;
                        }
                        let inst_idx = self.blocks[cond_bb.0].insts.len();
                        let phi_id = self.emit(NirOp::Phi(vec![(pre_bb, pre_val)]));
                        self.env.insert(name.clone(), phi_id);
                        header_phis.push((name.clone(), inst_idx));
                    }

                    let zero = self.emit(NirOp::Const(NirConst::Int(0)));
                    let step_pos = self.emit(NirOp::Binary {
                        op: BinaryOp::Gt,
                        left: step_v,
                        right: zero,
                    });
                    let lt_cond = self.emit(NirOp::Binary {
                        op: BinaryOp::Lt,
                        left: idx_phi,
                        right: stop_v,
                    });
                    let gt_cond = self.emit(NirOp::Binary {
                        op: BinaryOp::Gt,
                        left: idx_phi,
                        right: stop_v,
                    });
                    let pos_branch = self.emit(NirOp::Binary {
                        op: BinaryOp::And,
                        left: step_pos,
                        right: lt_cond,
                    });
                    let not_pos = self.emit(NirOp::Unary {
                        op: UnaryOp::Not,
                        operand: step_pos,
                    });
                    let neg_branch = self.emit(NirOp::Binary {
                        op: BinaryOp::And,
                        left: not_pos,
                        right: gt_cond,
                    });
                    let loop_cond = self.emit(NirOp::Binary {
                        op: BinaryOp::Or,
                        left: pos_branch,
                        right: neg_branch,
                    });
                    self.terminate(Terminator::CondBranch {
                        cond: loop_cond,
                        then_bb: body_bb,
                        else_bb: exit_bb,
                    });

                    self.switch_to(body_bb);
                    let env_at_header = self.env.clone();
                    let mut pre_step_incoming = Vec::new();
                    if let Some(f_expr) = filter {
                        let keep = self.lower_expr(f_expr);
                        let inner_bb = self.new_block();
                        pre_step_incoming.push((self.current_bb, env_at_header.clone()));
                        self.terminate(Terminator::CondBranch {
                            cond: keep,
                            then_bb: inner_bb,
                            else_bb: step_bb,
                        });
                        self.switch_to(inner_bb);
                    }
                    self.loop_targets.push(LoopCtx {
                        continue_bb: step_bb,
                        break_bb: exit_bb,
                        step_incoming: pre_step_incoming,
                        exit_incoming: Vec::new(),
                    });
                    for s in body {
                        self.lower_stmt(s);
                    }
                    let mut lctx = self.loop_targets.pop().unwrap();
                    if !self.is_terminated() {
                        lctx.step_incoming.push((self.current_bb, self.env.clone()));
                        self.terminate(Terminator::Jump(step_bb));
                    }

                    self.switch_to(step_bb);
                    self.env = env_at_header.clone();
                    if !lctx.step_incoming.is_empty() {
                        self.insert_phis(&lctx.step_incoming);
                    }
                    let next_idx = self.emit(NirOp::Binary {
                        op: BinaryOp::Add,
                        left: idx_phi,
                        right: step_v,
                    });
                    if let NirOp::Phi(ref mut incoming) = self.blocks[cond_bb.0].insts[idx_inst].op
                    {
                        incoming.push((step_bb, next_idx));
                    }
                    for (name, inst_idx) in &header_phis {
                        let back_val = self.env[name];
                        if let NirOp::Phi(ref mut incoming) =
                            self.blocks[cond_bb.0].insts[*inst_idx].op
                        {
                            incoming.push((step_bb, back_val));
                        }
                    }
                    self.terminate(Terminator::Jump(cond_bb));

                    self.switch_to(exit_bb);
                    self.env = env_at_header.clone();
                    if !lctx.exit_incoming.is_empty() {
                        let mut all_exit = vec![(cond_bb, env_at_header)];
                        all_exit.extend(lctx.exit_incoming);
                        self.insert_phis(&all_exit);
                    }
                } else {
                    let seq_val = self.lower_expr(iter);
                    let len_val = self.emit(NirOp::Call {
                        callee: "len".to_string(),
                        args: vec![seq_val],
                    });
                    let zero = self.emit(NirOp::Const(NirConst::Int(0)));
                    let one = self.emit(NirOp::Const(NirConst::Int(1)));
                    let cond_bb = self.new_block();
                    let body_bb = self.new_block();
                    let step_bb = self.new_block();
                    let exit_bb = self.new_block();
                    let env_before = self.env.clone();
                    self.terminate(Terminator::Jump(cond_bb));

                    self.switch_to(cond_bb);
                    let idx_inst = self.blocks[cond_bb.0].insts.len();
                    let idx_phi = self.emit(NirOp::Phi(vec![(pre_bb, zero)]));
                    let mut header_phis: Vec<(String, usize)> = Vec::new();
                    for (name, &pre_val) in &env_before {
                        if name == var {
                            continue;
                        }
                        let inst_idx = self.blocks[cond_bb.0].insts.len();
                        let phi_id = self.emit(NirOp::Phi(vec![(pre_bb, pre_val)]));
                        self.env.insert(name.clone(), phi_id);
                        header_phis.push((name.clone(), inst_idx));
                    }
                    let cond_val = self.emit(NirOp::Binary {
                        op: BinaryOp::Lt,
                        left: idx_phi,
                        right: len_val,
                    });
                    self.terminate(Terminator::CondBranch {
                        cond: cond_val,
                        then_bb: body_bb,
                        else_bb: exit_bb,
                    });

                    self.switch_to(body_bb);
                    let env_at_header = self.env.clone();
                    let elem = self.emit(NirOp::Index {
                        target: seq_val,
                        index: idx_phi,
                    });
                    self.env.insert(var.clone(), elem);
                    if let Some(ref pat) = var_pattern {
                        self.lower_destruct_pattern(elem, pat);
                    }
                    let mut pre_step_incoming = Vec::new();
                    if let Some(f_expr) = filter {
                        let keep = self.lower_expr(f_expr);
                        let inner_bb = self.new_block();
                        pre_step_incoming.push((self.current_bb, env_at_header.clone()));
                        self.terminate(Terminator::CondBranch {
                            cond: keep,
                            then_bb: inner_bb,
                            else_bb: step_bb,
                        });
                        self.switch_to(inner_bb);
                    }
                    self.loop_targets.push(LoopCtx {
                        continue_bb: step_bb,
                        break_bb: exit_bb,
                        step_incoming: pre_step_incoming,
                        exit_incoming: Vec::new(),
                    });
                    for s in body {
                        self.lower_stmt(s);
                    }
                    let mut lctx = self.loop_targets.pop().unwrap();
                    if !self.is_terminated() {
                        lctx.step_incoming.push((self.current_bb, self.env.clone()));
                        self.terminate(Terminator::Jump(step_bb));
                    }

                    self.switch_to(step_bb);
                    self.env = env_at_header.clone();
                    if !lctx.step_incoming.is_empty() {
                        self.insert_phis(&lctx.step_incoming);
                    }
                    let next_idx = self.emit(NirOp::Binary {
                        op: BinaryOp::Add,
                        left: idx_phi,
                        right: one,
                    });
                    if let NirOp::Phi(ref mut incoming) = self.blocks[cond_bb.0].insts[idx_inst].op
                    {
                        incoming.push((step_bb, next_idx));
                    }
                    for (name, inst_idx) in &header_phis {
                        let back_val = self.env[name];
                        if let NirOp::Phi(ref mut incoming) =
                            self.blocks[cond_bb.0].insts[*inst_idx].op
                        {
                            incoming.push((step_bb, back_val));
                        }
                    }
                    self.terminate(Terminator::Jump(cond_bb));

                    self.switch_to(exit_bb);
                    self.env = env_at_header.clone();
                    if !lctx.exit_incoming.is_empty() {
                        let mut all_exit = vec![(cond_bb, env_at_header)];
                        all_exit.extend(lctx.exit_incoming);
                        self.insert_phis(&all_exit);
                    }
                }
            }
            StmtKind::ParallelFor {
                var, iter, body, ..
            } => {
                let iter_val = self.lower_expr(iter);
                let body_name = format!("__par_body_{}", self.lowerer.next_lambda);
                self.lowerer.next_lambda += 1;
                let param = Param {
                    name: var.clone(),
                    type_ann: None,
                    default: None,
                    span: stmt.span,
                };
                let f = self
                    .lowerer
                    .lower_function(&body_name, &[param], None, body);
                self.lowerer.extra_functions.push(f);
                self.emit(NirOp::ParallelFor {
                    iter: iter_val,
                    body_fn: body_name,
                });
            }
            StmtKind::FnDecl {
                name,
                params,
                return_type,
                body,
                ..
            } => {
                let nir_name = if self
                    .lowerer
                    .extra_functions
                    .iter()
                    .any(|ef| ef.name == *name)
                {
                    format!("{}${}", name, self.lowerer.extra_functions.len())
                } else {
                    name.clone()
                };
                let f = self
                    .lowerer
                    .lower_function(&nir_name, params, return_type.clone(), body);
                self.lowerer.extra_functions.push(f);
                let closure = self.emit(NirOp::MakeClosure {
                    fn_name: nir_name,
                    captures: Vec::new(),
                });
                self.env.insert(name.clone(), closure);
            }
            StmtKind::ClassDecl {
                name,
                parent,
                interfaces,
                is_abstract,
                is_frozen,
                body,
                ..
            } => {
                let mut hierarchy = vec![name.clone()];
                let mut base_error_kind = None;
                let mut methods = HashMap::new();
                let mut static_methods = HashSet::new();
                let mut class_methods = HashSet::new();
                let mut properties: HashMap<String, (Option<String>, Option<String>)> =
                    HashMap::new();

                if let Some(ref pname) = parent {
                    if let Some(pmeta) = self.lowerer.class_map.get(pname).cloned() {
                        hierarchy.extend(pmeta.hierarchy);
                        base_error_kind = pmeta.base_error_kind;
                        methods.extend(pmeta.methods);
                        static_methods.extend(pmeta.static_methods);
                        class_methods.extend(pmeta.class_methods);
                        properties.extend(pmeta.properties);
                    } else if RuntimeErrorKind::from_name(pname).is_some() {
                        base_error_kind = Some(pname.clone());
                        hierarchy.push(pname.clone());
                        if pname != "Error" {
                            hierarchy.push("Error".to_string());
                        }
                    }
                }

                let mut class_attr_stmts = Vec::new();
                let prev_cls = self.lowerer.current_class.take();
                self.lowerer.current_class = Some(name.clone());

                for item in body {
                    match &item.kind {
                        StmtKind::FnDecl {
                            name: mname,
                            params,
                            return_type,
                            body: mbody,
                            decorators,
                            ..
                        } => {
                            let full = if decorators.contains(&Decorator::Property) {
                                format!("{}.{}__prop_get", name, mname)
                            } else if decorators.contains(&Decorator::Setter) {
                                format!("{}.{}__prop_set", name, mname)
                            } else {
                                format!("{}.{}", name, mname)
                            };
                            let f = self.lowerer.lower_function(
                                &full,
                                params,
                                return_type.clone(),
                                mbody,
                            );
                            self.lowerer.extra_functions.push(f);

                            if decorators.contains(&Decorator::StaticMethod) {
                                static_methods.insert(mname.clone());
                                methods.insert(mname.clone(), full);
                            } else if decorators.contains(&Decorator::ClassMethod) {
                                class_methods.insert(mname.clone());
                                methods.insert(mname.clone(), full);
                            } else if decorators.contains(&Decorator::Property) {
                                let entry = properties.entry(mname.clone()).or_insert((None, None));
                                entry.0 = Some(full);
                            } else if decorators.contains(&Decorator::Setter) {
                                let entry = properties.entry(mname.clone()).or_insert((None, None));
                                entry.1 = Some(full);
                            } else {
                                methods.insert(mname.clone(), full);
                            }
                        }
                        StmtKind::Assign {
                            name: attr_name,
                            value: attr_val,
                            ..
                        } => {
                            class_attr_stmts.push((attr_name.clone(), attr_val.clone()));
                        }
                        _ => {}
                    }
                }
                self.lowerer.current_class = prev_cls;

                let meta = NirClassMeta {
                    name: name.clone(),
                    parent: parent.clone(),
                    hierarchy,
                    interfaces: interfaces.clone(),
                    is_abstract: *is_abstract,
                    is_frozen: *is_frozen,
                    base_error_kind,
                    methods,
                    static_methods,
                    class_methods,
                    properties,
                };
                self.lowerer.classes.retain(|c| c.name != *name);
                self.lowerer.classes.push(meta.clone());
                self.lowerer.class_map.insert(name.clone(), meta);

                let cls_ref = self.emit(NirOp::ClassRef(name.clone()));
                self.env.insert(name.clone(), cls_ref);

                for (attr_name, attr_val) in class_attr_stmts {
                    let av = self.lower_expr(&attr_val);
                    self.emit(NirOp::FieldStore {
                        target: cls_ref,
                        field: attr_name,
                        value: av,
                    });
                }
            }
            StmtKind::EnumDecl {
                name,
                variants,
                methods,
                ..
            } => {
                self.lower_enum_decl(name, variants, methods);
            }
            StmtKind::Try {
                body,
                handlers,
                finally_body,
            } => {
                let catch_bb = self.new_block();
                let finally_bb = self.new_block();
                let env_before = self.env.clone();
                let mut incoming_envs = Vec::new();

                self.emit(NirOp::TryBegin {
                    catch_block: catch_bb,
                });
                for s in body {
                    self.lower_stmt(s);
                }
                if !self.is_terminated() {
                    self.emit(NirOp::TryEnd);
                    incoming_envs.push((self.current_bb, self.env.clone()));
                    self.terminate(Terminator::Jump(finally_bb));
                }

                self.switch_to(catch_bb);
                self.env = env_before.clone();
                let err_val = self.emit(NirOp::GetCaughtError);

                if handlers.is_empty() {
                    if let Some(fb) = finally_body {
                        for s in fb {
                            self.lower_stmt(s);
                        }
                    }
                    self.terminate(Terminator::Throw(Some(err_val)));
                } else {
                    for h in handlers {
                        if let Some(ref err_ty) = h.error_type {
                            let h_bb = self.new_block();
                            let next_bb = self.new_block();
                            let cond = self.emit(NirOp::ErrorMatches {
                                error: err_val,
                                type_name: err_ty.clone(),
                            });
                            self.terminate(Terminator::CondBranch {
                                cond,
                                then_bb: h_bb,
                                else_bb: next_bb,
                            });

                            self.switch_to(h_bb);
                            self.env = env_before.clone();
                            if let Some(ref b) = h.binding {
                                self.env.insert(b.clone(), err_val);
                            }
                            for s in &h.body {
                                self.lower_stmt(s);
                            }
                            if !self.is_terminated() {
                                incoming_envs.push((self.current_bb, self.env.clone()));
                                self.terminate(Terminator::Jump(finally_bb));
                            }

                            self.switch_to(next_bb);
                            self.env = env_before.clone();
                        } else {
                            self.env = env_before.clone();
                            if let Some(ref b) = h.binding {
                                self.env.insert(b.clone(), err_val);
                            }
                            for s in &h.body {
                                self.lower_stmt(s);
                            }
                            if !self.is_terminated() {
                                incoming_envs.push((self.current_bb, self.env.clone()));
                                self.terminate(Terminator::Jump(finally_bb));
                            }
                        }
                    }
                    if !self.is_terminated() {
                        if let Some(fb) = finally_body {
                            for s in fb {
                                self.lower_stmt(s);
                            }
                        }
                        self.terminate(Terminator::Throw(Some(err_val)));
                    }
                }

                self.switch_to(finally_bb);
                self.env = env_before;
                if !incoming_envs.is_empty() {
                    self.insert_phis(&incoming_envs);
                }
                if let Some(fb) = finally_body {
                    for s in fb {
                        self.lower_stmt(s);
                    }
                }
            }
            StmtKind::Throw { expr } => {
                let v = expr.as_ref().map(|e| self.lower_expr(e));
                let active: Vec<ValueId> = self.arena_stack.iter().copied().rev().collect();
                for aid in active {
                    self.emit(NirOp::ArenaExit(aid));
                }
                self.terminate(Terminator::Throw(v));
            }
            StmtKind::Unsafe { body } => {
                for s in body {
                    self.lower_stmt(s);
                }
            }
            StmtKind::Arena { binding, body } => {
                let aid = self.emit(NirOp::ArenaEnter);
                self.arena_stack.push(aid);
                let prev = binding
                    .as_ref()
                    .and_then(|b| self.env.insert(b.clone(), aid));
                for s in body {
                    self.lower_stmt(s);
                }
                self.arena_stack.pop();
                if let Some(ref b) = binding {
                    if let Some(old) = prev {
                        self.env.insert(b.clone(), old);
                    } else {
                        self.env.remove(b);
                    }
                }
                if !self.is_terminated() {
                    self.emit(NirOp::ArenaExit(aid));
                }
            }
            StmtKind::Return { values } => {
                let ret = if values.is_empty() {
                    None
                } else if values.len() == 1 {
                    Some(self.lower_expr(&values[0]))
                } else {
                    let vs: Vec<ValueId> = values.iter().map(|v| self.lower_expr(v)).collect();
                    Some(self.emit(NirOp::MakeCollection {
                        kind: NirCollectionKind::Tuple,
                        items: vs,
                    }))
                };
                let active: Vec<ValueId> = self.arena_stack.iter().copied().rev().collect();
                for aid in active {
                    self.emit(NirOp::ArenaExit(aid));
                }
                self.terminate(Terminator::Return(ret));
            }
            StmtKind::Skip => {
                if let Some(ctx) = self.loop_targets.last_mut() {
                    let bb = self.current_bb;
                    let cont = ctx.continue_bb;
                    ctx.step_incoming.push((bb, self.env.clone()));
                    self.terminate(Terminator::Jump(cont));
                }
            }
            StmtKind::Stop => {
                if let Some(ctx) = self.loop_targets.last_mut() {
                    let bb = self.current_bb;
                    let brk = ctx.break_bb;
                    ctx.exit_incoming.push((bb, self.env.clone()));
                    self.terminate(Terminator::Jump(brk));
                }
            }
            StmtKind::InterfaceDecl { .. } | StmtKind::Pass => {}
            StmtKind::Export(inner) => self.lower_stmt(inner),
            StmtKind::Import(item) => match item {
                ImportItem::Module { path, alias } if path.len() == 1 => {
                    let mod_name = &path[0];
                    let local = alias.as_ref().unwrap_or(mod_name).clone();
                    self.imported_modules.insert(local, mod_name.clone());
                }
                ImportItem::From { path, names } if path.len() == 1 => {
                    let mod_name = &path[0];
                    for (orig, alias) in names {
                        let local = alias.as_ref().unwrap_or(orig).clone();
                        self.imported_natives
                            .insert(local, format!("{}.{}", mod_name, orig));
                    }
                }
                _ => {}
            },
            StmtKind::ExprStmt(e) => {
                self.lower_expr(e);
            }
            _ => {}
        }
    }

    fn lower_expr(&mut self, expr: &Expr) -> ValueId {
        match &expr.kind {
            ExprKind::Int(n) => self.emit(NirOp::Const(NirConst::Int(*n))),
            ExprKind::BigInt(raw) => {
                let s = self.emit(NirOp::Const(NirConst::Str(raw.clone())));
                self.emit(NirOp::Call {
                    callee: "big".to_string(),
                    args: vec![s],
                })
            }
            ExprKind::Float(x) => self.emit(NirOp::Const(NirConst::Float(*x))),
            ExprKind::Imag(im) => {
                let zero = self.emit(NirOp::Const(NirConst::Float(0.0)));
                let imag = self.emit(NirOp::Const(NirConst::Float(*im)));
                self.emit(NirOp::Call {
                    callee: "cx".to_string(),
                    args: vec![zero, imag],
                })
            }
            ExprKind::Bool(b) => self.emit(NirOp::Const(NirConst::Bool(*b))),
            ExprKind::Str(s) => self.emit(NirOp::Const(NirConst::Str(s.clone()))),
            ExprKind::Null => self.emit(NirOp::Const(NirConst::Null)),
            ExprKind::Await(inner) => {
                let v = self.lower_expr(inner);
                self.emit(NirOp::Call {
                    callee: "__await".to_string(),
                    args: vec![v],
                })
            }
            ExprKind::Spawn(inner) => {
                let v = self.lower_expr(inner);
                self.emit(NirOp::Call {
                    callee: "__spawn".to_string(),
                    args: vec![v],
                })
            }
            ExprKind::ChannelInit(_) => self.emit(NirOp::Call {
                callee: "Channel".to_string(),
                args: Vec::new(),
            }),
            ExprKind::Ident(n) => self.lookup_or_global(n),
            ExprKind::Super => self.emit(NirOp::LoadGlobal("super".to_string())),
            ExprKind::Unary { op, expr: inner } => {
                let v = self.lower_expr(inner);
                self.emit(NirOp::Unary {
                    op: *op,
                    operand: v,
                })
            }
            ExprKind::Binary { left, op, right } => {
                let l = self.lower_expr(left);
                let r = self.lower_expr(right);
                self.emit(NirOp::Binary {
                    op: *op,
                    left: l,
                    right: r,
                })
            }
            ExprKind::List(items) => {
                let vs = items.iter().map(|i| self.lower_expr(i)).collect();
                self.emit(NirOp::MakeCollection {
                    kind: NirCollectionKind::List,
                    items: vs,
                })
            }
            ExprKind::Tuple(items) => {
                let vs = items.iter().map(|i| self.lower_expr(i)).collect();
                self.emit(NirOp::MakeCollection {
                    kind: NirCollectionKind::Tuple,
                    items: vs,
                })
            }
            ExprKind::Set(items) => {
                let vs = items.iter().map(|i| self.lower_expr(i)).collect();
                self.emit(NirOp::MakeCollection {
                    kind: NirCollectionKind::Set,
                    items: vs,
                })
            }
            ExprKind::Map(pairs) => {
                let ps = pairs
                    .iter()
                    .map(|(k, v)| (self.lower_expr(k), self.lower_expr(v)))
                    .collect();
                self.emit(NirOp::MakeMap(ps))
            }
            ExprKind::Index { target, index } => {
                let t = self.lower_expr(target);
                let i = self.lower_expr(index);
                self.emit(NirOp::Index {
                    target: t,
                    index: i,
                })
            }
            ExprKind::Slice {
                target,
                start,
                stop,
                step,
            } => {
                let t = self.lower_expr(target);
                let s = start.as_ref().map(|e| self.lower_expr(e));
                let e = stop.as_ref().map(|e| self.lower_expr(e));
                let st = step.as_ref().map(|e| self.lower_expr(e));
                self.emit(NirOp::Slice {
                    target: t,
                    start: s,
                    stop: e,
                    step: st,
                })
            }
            ExprKind::FieldAccess { target, field } => {
                let t = self.lower_expr(target);
                self.emit(NirOp::FieldAccess {
                    target: t,
                    field: field.clone(),
                })
            }
            ExprKind::MethodCall {
                target,
                method,
                args,
            } => {
                if matches!(target.kind, ExprKind::Super) {
                    if let Some(cur_cls) = self.lowerer.current_class.clone() {
                        let recv = self.lookup_or_global("self");
                        let arg_vs = args.iter().map(|a| self.lower_expr(&a.value)).collect();
                        return self.emit(NirOp::SuperMethodCall {
                            class_name: cur_cls,
                            receiver: recv,
                            method: method.clone(),
                            args: arg_vs,
                        });
                    }
                }
                if let ExprKind::Ident(ns) = &target.kind {
                    if ns == "parallel" {
                        let op = match method.as_str() {
                            "sum" => Some(NirParallelOp::Sum),
                            "min" => Some(NirParallelOp::Min),
                            "max" => Some(NirParallelOp::Max),
                            "count" => Some(NirParallelOp::Count),
                            _ => None,
                        };
                        if let Some(pop) = op {
                            let items_v = self.lower_expr(&args[0].value);
                            let pred_v = args.get(1).map(|a| self.lower_expr(&a.value));
                            return self.emit(NirOp::ParallelReduce {
                                op: pop,
                                items: items_v,
                                predicate: pred_v,
                            });
                        }
                    }
                    if let Some(mod_name) = self.imported_modules.get(ns).cloned() {
                        let arg_vs = args.iter().map(|a| self.lower_expr(&a.value)).collect();
                        return self.emit(NirOp::Call {
                            callee: format!("{}.{}", mod_name, method),
                            args: arg_vs,
                        });
                    }
                }
                let t = self.lower_expr(target);
                let arg_vs = args.iter().map(|a| self.lower_expr(&a.value)).collect();
                self.emit(NirOp::MethodCall {
                    target: t,
                    method: method.clone(),
                    args: arg_vs,
                })
            }
            ExprKind::Call { callee, args } => {
                let arg_vs: Vec<ValueId> = args.iter().map(|a| self.lower_expr(&a.value)).collect();
                if let ExprKind::Ident(n) = &callee.kind {
                    match n.as_str() {
                        "ig" => {
                            return self.emit(NirOp::Cast {
                                value: arg_vs[0],
                                target: TypeExpr::Ig,
                            });
                        }
                        "f" => {
                            return self.emit(NirOp::Cast {
                                value: arg_vs[0],
                                target: TypeExpr::F,
                            });
                        }
                        "s" => {
                            return self.emit(NirOp::Cast {
                                value: arg_vs[0],
                                target: TypeExpr::S,
                            });
                        }
                        "b" => {
                            return self.emit(NirOp::Cast {
                                value: arg_vs[0],
                                target: TypeExpr::B,
                            });
                        }
                        _ => {
                            if self.lowerer.class_map.contains_key(n)
                                || self.lowerer.current_class.as_deref() == Some(n.as_str())
                            {
                                return self.emit(NirOp::NewInstance {
                                    class_name: n.clone(),
                                    args: arg_vs,
                                });
                            }
                            if let Some(nat) = self.imported_natives.get(n).cloned() {
                                return self.emit(NirOp::Call {
                                    callee: nat,
                                    args: arg_vs,
                                });
                            }
                            if let Some(&val) = self.env.get(n) {
                                return self.emit(NirOp::CallValue {
                                    callee: val,
                                    args: arg_vs,
                                });
                            }
                            return self.emit(NirOp::Call {
                                callee: n.clone(),
                                args: arg_vs,
                            });
                        }
                    }
                }
                let c = self.lower_expr(callee);
                self.emit(NirOp::CallValue {
                    callee: c,
                    args: arg_vs,
                })
            }
            ExprKind::Lambda { params, body } => {
                let lname = format!("__lambda_{}", self.lowerer.next_lambda);
                self.lowerer.next_lambda += 1;
                let ret_stmt = Stmt::new(
                    StmtKind::Return {
                        values: vec![(**body).clone()],
                    },
                    expr.span,
                );
                let f = self
                    .lowerer
                    .lower_function(&lname, params, None, &[ret_stmt]);
                self.lowerer.extra_functions.push(f);
                self.emit(NirOp::MakeClosure {
                    fn_name: lname,
                    captures: Vec::new(),
                })
            }
            ExprKind::Range { start, stop, step } => {
                let mut items = Vec::new();
                if let Some(s) = start {
                    items.push(self.lower_expr(s));
                }
                items.push(self.lower_expr(stop));
                if let Some(st) = step {
                    items.push(self.lower_expr(st));
                }
                self.emit(NirOp::Call {
                    callee: "range".to_string(),
                    args: items,
                })
            }
            ExprKind::Take { iter, .. } => {
                let it = self.lower_expr(iter);
                self.emit(NirOp::Call {
                    callee: "__take".to_string(),
                    args: vec![it],
                })
            }
            ExprKind::GenericInst { target, .. } => self.lower_expr(target),
        }
    }

    fn lookup_or_global(&mut self, name: &str) -> ValueId {
        if let Some(&v) = self.env.get(name) {
            v
        } else if self.lowerer.class_map.contains_key(name)
            || self.lowerer.current_class.as_deref() == Some(name)
        {
            self.emit(NirOp::ClassRef(name.to_string()))
        } else {
            let v = self.emit(NirOp::LoadGlobal(name.to_string()));
            self.env.insert(name.to_string(), v);
            v
        }
    }

    fn insert_phis(&mut self, incoming_envs: &[(BlockId, HashMap<String, ValueId>)]) {
        let mut keys: HashSet<String> = self.env.keys().cloned().collect();
        if let Some((_, first_map)) = incoming_envs.first() {
            for k in first_map.keys() {
                if incoming_envs.iter().all(|(_, m)| m.contains_key(k)) {
                    keys.insert(k.clone());
                }
            }
        }
        let mut sorted_keys: Vec<String> = keys.into_iter().collect();
        sorted_keys.sort();
        for name in sorted_keys {
            let mut pairs = Vec::new();
            let mut all_same = true;
            let mut first: Option<ValueId> = None;
            for (bb, map) in incoming_envs {
                if let Some(&vid) = map.get(&name) {
                    if let Some(f) = first {
                        if f != vid {
                            all_same = false;
                        }
                    } else {
                        first = Some(vid);
                    }
                    pairs.push((*bb, vid));
                }
            }
            if !all_same && pairs.len() > 1 {
                let merged = self.emit(NirOp::Phi(pairs));
                self.env.insert(name, merged);
            } else if let Some(vid) = first {
                self.env.insert(name, vid);
            }
        }
    }

    fn lower_destruct_pattern(&mut self, val: ValueId, pat: &DestructPattern) {
        match pat {
            DestructPattern::Ident(name) => {
                self.env.insert(name.clone(), val);
            }
            DestructPattern::Rest(Some(name)) => {
                self.env.insert(name.clone(), val);
            }
            DestructPattern::Rest(None) => {}
            DestructPattern::Tuple(elems) | DestructPattern::List(elems) => {
                let rest_pos = elems
                    .iter()
                    .position(|e| matches!(e, DestructPattern::Rest(_)));
                match rest_pos {
                    None => {
                        for (i, sub) in elems.iter().enumerate() {
                            let idx_v = self.emit(NirOp::Const(NirConst::Int(i as i64)));
                            let item = self.emit(NirOp::Index {
                                target: val,
                                index: idx_v,
                            });
                            self.lower_destruct_pattern(item, sub);
                        }
                    }
                    Some(rp) => {
                        for (i, sub) in elems.iter().take(rp).enumerate() {
                            let idx_v = self.emit(NirOp::Const(NirConst::Int(i as i64)));
                            let item = self.emit(NirOp::Index {
                                target: val,
                                index: idx_v,
                            });
                            self.lower_destruct_pattern(item, sub);
                        }
                        let len_val = self.emit(NirOp::Call {
                            callee: "len".to_string(),
                            args: vec![val],
                        });
                        let tail_count = elems.len() - 1 - rp;
                        if let DestructPattern::Rest(Some(rname)) = &elems[rp] {
                            let start_v = self.emit(NirOp::Const(NirConst::Int(rp as i64)));
                            let stop_opt = if tail_count == 0 {
                                None
                            } else {
                                let tc = self.emit(NirOp::Const(NirConst::Int(tail_count as i64)));
                                Some(self.emit(NirOp::Binary {
                                    op: BinaryOp::Sub,
                                    left: len_val,
                                    right: tc,
                                }))
                            };
                            let sliced = self.emit(NirOp::Slice {
                                target: val,
                                start: Some(start_v),
                                stop: stop_opt,
                                step: None,
                            });
                            self.env.insert(rname.clone(), sliced);
                        }
                        for (offset_idx, sub) in elems.iter().skip(rp + 1).enumerate() {
                            let back = (tail_count - offset_idx) as i64;
                            let back_v = self.emit(NirOp::Const(NirConst::Int(back)));
                            let idx_v = self.emit(NirOp::Binary {
                                op: BinaryOp::Sub,
                                left: len_val,
                                right: back_v,
                            });
                            let item = self.emit(NirOp::Index {
                                target: val,
                                index: idx_v,
                            });
                            self.lower_destruct_pattern(item, sub);
                        }
                    }
                }
            }
        }
    }

    fn emit_cond_guard(&mut self, cond: ValueId, fail_bb: BlockId) {
        let ok_bb = self.new_block();
        self.terminate(Terminator::CondBranch {
            cond,
            then_bb: ok_bb,
            else_bb: fail_bb,
        });
        self.switch_to(ok_bb);
    }

    fn lower_match_pattern(&mut self, subj: ValueId, pat: &MatchPattern, fail_bb: BlockId) {
        if self.is_terminated() {
            return;
        }
        match pat {
            MatchPattern::Wildcard => {}
            MatchPattern::Binding(name) => {
                self.env.insert(name.clone(), subj);
            }
            MatchPattern::Int(_)
            | MatchPattern::Float(_)
            | MatchPattern::Bool(_)
            | MatchPattern::Str(_)
            | MatchPattern::Null => {
                let pat_val = match pat {
                    MatchPattern::Int(n) => self.emit(NirOp::Const(NirConst::Int(*n))),
                    MatchPattern::Float(x) => self.emit(NirOp::Const(NirConst::Float(*x))),
                    MatchPattern::Bool(b) => self.emit(NirOp::Const(NirConst::Bool(*b))),
                    MatchPattern::Str(s) => self.emit(NirOp::Const(NirConst::Str(s.clone()))),
                    MatchPattern::Null => self.emit(NirOp::Const(NirConst::Null)),
                    _ => unreachable!(),
                };
                let eq = self.emit(NirOp::Binary {
                    op: BinaryOp::Eq,
                    left: subj,
                    right: pat_val,
                });
                self.emit_cond_guard(eq, fail_bb);
            }
            MatchPattern::Range {
                start,
                end,
                inclusive,
            } => {
                let ty_s = self.emit(NirOp::Call {
                    callee: "type".to_string(),
                    args: vec![subj],
                });
                let ig_s = self.emit(NirOp::Const(NirConst::Str("ig".to_string())));
                let is_ig = self.emit(NirOp::Binary {
                    op: BinaryOp::Eq,
                    left: ty_s,
                    right: ig_s,
                });
                self.emit_cond_guard(is_ig, fail_bb);
                let lo = self.emit(NirOp::Const(NirConst::Int(*start)));
                let hi = self.emit(NirOp::Const(NirConst::Int(*end)));
                let ge_lo = self.emit(NirOp::Binary {
                    op: BinaryOp::GtEq,
                    left: subj,
                    right: lo,
                });
                self.emit_cond_guard(ge_lo, fail_bb);
                let cmp_hi = self.emit(NirOp::Binary {
                    op: if *inclusive {
                        BinaryOp::LtEq
                    } else {
                        BinaryOp::Lt
                    },
                    left: subj,
                    right: hi,
                });
                self.emit_cond_guard(cmp_hi, fail_bb);
            }
            MatchPattern::Or(alts) => {
                let saved = self.env.clone();
                let ok_bb = self.new_block();
                let mut or_incoming = Vec::new();
                for alt in alts {
                    self.env = saved.clone();
                    let next_alt_bb = self.new_block();
                    self.lower_match_pattern(subj, alt, next_alt_bb);
                    if !self.is_terminated() {
                        or_incoming.push((self.current_bb, self.env.clone()));
                        self.terminate(Terminator::Jump(ok_bb));
                    }
                    self.switch_to(next_alt_bb);
                }
                self.terminate(Terminator::Jump(fail_bb));
                self.switch_to(ok_bb);
                self.env = saved;
                if !or_incoming.is_empty() {
                    self.insert_phis(&or_incoming);
                }
            }
            MatchPattern::Tuple(elems) | MatchPattern::List(elems) => {
                let expected_kind = if matches!(pat, MatchPattern::Tuple(_)) {
                    "tuple"
                } else {
                    "list"
                };
                let ty_s = self.emit(NirOp::Call {
                    callee: "type".to_string(),
                    args: vec![subj],
                });
                let exp_s = self.emit(NirOp::Const(NirConst::Str(expected_kind.to_string())));
                let is_seq = self.emit(NirOp::Binary {
                    op: BinaryOp::Eq,
                    left: ty_s,
                    right: exp_s,
                });
                self.emit_cond_guard(is_seq, fail_bb);

                let len_val = self.emit(NirOp::Call {
                    callee: "len".to_string(),
                    args: vec![subj],
                });
                let rest_pos = elems
                    .iter()
                    .position(|e| matches!(e, MatchPattern::Rest(_)));
                match rest_pos {
                    None => {
                        let exp_len = self.emit(NirOp::Const(NirConst::Int(elems.len() as i64)));
                        let len_ok = self.emit(NirOp::Binary {
                            op: BinaryOp::Eq,
                            left: len_val,
                            right: exp_len,
                        });
                        self.emit_cond_guard(len_ok, fail_bb);
                        for (i, sub) in elems.iter().enumerate() {
                            let idx_v = self.emit(NirOp::Const(NirConst::Int(i as i64)));
                            let item = self.emit(NirOp::Index {
                                target: subj,
                                index: idx_v,
                            });
                            self.lower_match_pattern(item, sub, fail_bb);
                        }
                    }
                    Some(rp) => {
                        let min_len = elems.len() - 1;
                        let tail_count = elems.len() - 1 - rp;
                        let min_v = self.emit(NirOp::Const(NirConst::Int(min_len as i64)));
                        let len_ok = self.emit(NirOp::Binary {
                            op: BinaryOp::GtEq,
                            left: len_val,
                            right: min_v,
                        });
                        self.emit_cond_guard(len_ok, fail_bb);
                        for (i, sub) in elems.iter().take(rp).enumerate() {
                            let idx_v = self.emit(NirOp::Const(NirConst::Int(i as i64)));
                            let item = self.emit(NirOp::Index {
                                target: subj,
                                index: idx_v,
                            });
                            self.lower_match_pattern(item, sub, fail_bb);
                        }
                        if let MatchPattern::Rest(Some(rname)) = &elems[rp] {
                            let start_v = self.emit(NirOp::Const(NirConst::Int(rp as i64)));
                            let stop_opt = if tail_count == 0 {
                                None
                            } else {
                                let tc = self.emit(NirOp::Const(NirConst::Int(tail_count as i64)));
                                Some(self.emit(NirOp::Binary {
                                    op: BinaryOp::Sub,
                                    left: len_val,
                                    right: tc,
                                }))
                            };
                            let sliced = self.emit(NirOp::Slice {
                                target: subj,
                                start: Some(start_v),
                                stop: stop_opt,
                                step: None,
                            });
                            self.env.insert(rname.clone(), sliced);
                        }
                        for (offset_idx, sub) in elems.iter().skip(rp + 1).enumerate() {
                            let back = (tail_count - offset_idx) as i64;
                            let back_v = self.emit(NirOp::Const(NirConst::Int(back)));
                            let idx_v = self.emit(NirOp::Binary {
                                op: BinaryOp::Sub,
                                left: len_val,
                                right: back_v,
                            });
                            let item = self.emit(NirOp::Index {
                                target: subj,
                                index: idx_v,
                            });
                            self.lower_match_pattern(item, sub, fail_bb);
                        }
                    }
                }
            }
            MatchPattern::Rest(Some(n)) => {
                self.env.insert(n.clone(), subj);
            }
            MatchPattern::Rest(None) => {}
            MatchPattern::TypePattern { binding, ty } => {
                let cond = match ty {
                    TypeExpr::Custom(cname) => {
                        let cls = self.emit(NirOp::ClassRef(cname.clone()));
                        self.emit(NirOp::Call {
                            callee: "isinstance".to_string(),
                            args: vec![subj, cls],
                        })
                    }
                    other => {
                        let ty_name = match other {
                            TypeExpr::Ig => "ig".to_string(),
                            TypeExpr::F => "f".to_string(),
                            TypeExpr::B => "b".to_string(),
                            TypeExpr::S => "s".to_string(),
                            TypeExpr::C => "c".to_string(),
                            TypeExpr::Big => "big".to_string(),
                            TypeExpr::Cx => "cx".to_string(),
                            TypeExpr::List(_) => "list".to_string(),
                            TypeExpr::Tuple(_) => "tuple".to_string(),
                            TypeExpr::Set(_) => "set".to_string(),
                            TypeExpr::Map(_, _) => "map".to_string(),
                            _ => other.to_string(),
                        };
                        let actual = self.emit(NirOp::Call {
                            callee: "type".to_string(),
                            args: vec![subj],
                        });
                        let exp = self.emit(NirOp::Const(NirConst::Str(ty_name)));
                        self.emit(NirOp::Binary {
                            op: BinaryOp::Eq,
                            left: actual,
                            right: exp,
                        })
                    }
                };
                self.emit_cond_guard(cond, fail_bb);
                if let Some(bname) = binding {
                    self.env.insert(bname.clone(), subj);
                }
            }
            MatchPattern::Enum {
                enum_name,
                variant,
                args,
            } => {
                let candidate_enums: Vec<String> = match enum_name {
                    Some(en) => vec![en.clone()],
                    None => self.lowerer.enum_names.clone(),
                };
                if candidate_enums.is_empty() {
                    self.terminate(Terminator::Jump(fail_bb));
                    return;
                }
                let mut any_enum: Option<ValueId> = None;
                for en in &candidate_enums {
                    let cls = self.emit(NirOp::ClassRef(en.clone()));
                    let is_e = self.emit(NirOp::Call {
                        callee: "isinstance".to_string(),
                        args: vec![subj, cls],
                    });
                    any_enum = Some(match any_enum {
                        None => is_e,
                        Some(prev) => self.emit(NirOp::Binary {
                            op: BinaryOp::Or,
                            left: prev,
                            right: is_e,
                        }),
                    });
                }
                if let Some(cond) = any_enum {
                    self.emit_cond_guard(cond, fail_bb);
                }
                let vname_actual = self.emit(NirOp::FieldAccess {
                    target: subj,
                    field: "name".to_string(),
                });
                let vname_exp = self.emit(NirOp::Const(NirConst::Str(variant.clone())));
                let same_var = self.emit(NirOp::Binary {
                    op: BinaryOp::Eq,
                    left: vname_actual,
                    right: vname_exp,
                });
                self.emit_cond_guard(same_var, fail_bb);

                let arity_actual = self.emit(NirOp::FieldAccess {
                    target: subj,
                    field: "__arity".to_string(),
                });
                let arity_exp = self.emit(NirOp::Const(NirConst::Int(args.len() as i64)));
                let same_arity = self.emit(NirOp::Binary {
                    op: BinaryOp::Eq,
                    left: arity_actual,
                    right: arity_exp,
                });
                self.emit_cond_guard(same_arity, fail_bb);

                for (i, arg_pat) in args.iter().enumerate() {
                    let pv = self.emit(NirOp::FieldAccess {
                        target: subj,
                        field: format!("__p{}", i),
                    });
                    self.lower_match_pattern(pv, arg_pat, fail_bb);
                }
            }
        }
    }

    fn lower_enum_decl(&mut self, name: &str, variants: &[EnumVariantDef], user_methods: &[Stmt]) {
        self.lowerer.enum_names.push(name.to_string());
        let mut method_map = HashMap::new();
        let mut static_methods = HashSet::new();
        let max_arity = variants.iter().map(|v| v.fields.len()).max().unwrap_or(0);

        let initial_meta = NirClassMeta {
            name: name.to_string(),
            parent: None,
            hierarchy: vec![name.to_string()],
            interfaces: Vec::new(),
            is_abstract: false,
            is_frozen: false,
            base_error_kind: None,
            methods: HashMap::new(),
            static_methods: HashSet::new(),
            class_methods: HashSet::new(),
            properties: HashMap::new(),
        };
        self.lowerer
            .class_map
            .insert(name.to_string(), initial_meta);

        // Lower user methods declared on the enum
        let mut has_str = false;
        let mut has_repr = false;
        let mut has_eq = false;
        let prev_cls = self.lowerer.current_class.take();
        self.lowerer.current_class = Some(name.to_string());
        for m in user_methods {
            if let StmtKind::FnDecl {
                name: mname,
                params,
                return_type,
                body,
                decorators,
                ..
            } = &m.kind
            {
                if mname == "str" {
                    has_str = true;
                } else if mname == "repr" {
                    has_repr = true;
                } else if mname == "eq" {
                    has_eq = true;
                }
                let full = format!("{}.{}", name, mname);
                let f = self
                    .lowerer
                    .lower_function(&full, params, return_type.clone(), body);
                self.lowerer.extra_functions.push(f);
                if decorators.contains(&Decorator::StaticMethod) {
                    static_methods.insert(mname.clone());
                }
                method_map.insert(mname.clone(), full);
            }
        }
        self.lowerer.current_class = prev_cls;

        // Synthesize @staticmethod constructors for payload variants
        for (ord, v) in variants.iter().enumerate() {
            if !v.fields.is_empty() {
                let mut ctor_params = Vec::with_capacity(v.fields.len());
                for i in 0..v.fields.len() {
                    ctor_params.push(Param {
                        name: format!("__arg{}", i),
                        type_ann: None,
                        default: None,
                        span: Span::default(),
                    });
                }
                let mut ctor_stmts = vec![
                    syn_assign(
                        "__inst",
                        Expr::new(
                            ExprKind::Call {
                                callee: Box::new(syn_ident(name)),
                                args: Vec::new(),
                            },
                            Span::default(),
                        ),
                    ),
                    syn_field_set("__inst", "__enum_name", syn_str(name)),
                    syn_field_set("__inst", "name", syn_str(&v.name)),
                    syn_field_set("__inst", "tag", syn_str(&v.name)),
                    syn_field_set("__inst", "ordinal", syn_ig(ord as i64)),
                    syn_field_set("__inst", "value", syn_ig(ord as i64)),
                    syn_field_set("__inst", "__arity", syn_ig(v.fields.len() as i64)),
                ];
                for (i, (fname_opt, _)) in v.fields.iter().enumerate() {
                    let arg_ref = syn_ident(&format!("__arg{}", i));
                    ctor_stmts.push(syn_field_set(
                        "__inst",
                        &format!("__p{}", i),
                        arg_ref.clone(),
                    ));
                    if let Some(fname) = fname_opt {
                        ctor_stmts.push(syn_field_set("__inst", fname, arg_ref));
                    }
                }
                ctor_stmts.push(Stmt::new(
                    StmtKind::Return {
                        values: vec![syn_ident("__inst")],
                    },
                    Span::default(),
                ));
                let full = format!("{}.{}", name, v.name);
                let f = self
                    .lowerer
                    .lower_function(&full, &ctor_params, None, &ctor_stmts);
                self.lowerer.extra_functions.push(f);
                static_methods.insert(v.name.clone());
                method_map.insert(v.name.clone(), full);
            }
        }

        // Synthesize `str` / `repr` / `eq` / `names` / `values` / `from_name` / `from_value`
        if !has_str {
            let full = format!("{}.str", name);
            let mut stmts = vec![syn_assign(
                "__out",
                syn_bin(
                    BinaryOp::Add,
                    syn_str(&format!("{}.", name)),
                    syn_field("self", "name"),
                ),
            )];
            if max_arity > 0 {
                let mut inner_stmts = vec![
                    syn_assign(
                        "__out",
                        syn_bin(BinaryOp::Add, syn_ident("__out"), syn_str("(")),
                    ),
                    syn_assign(
                        "__out",
                        syn_bin(
                            BinaryOp::Add,
                            syn_ident("__out"),
                            syn_call("str", vec![syn_field("self", "__p0")]),
                        ),
                    ),
                ];
                for k in 1..max_arity {
                    let p_expr = syn_field("self", &format!("__p{}", k));
                    let add_comma = syn_assign(
                        "__out",
                        syn_bin(
                            BinaryOp::Add,
                            syn_ident("__out"),
                            syn_bin(BinaryOp::Add, syn_str(", "), syn_call("str", vec![p_expr])),
                        ),
                    );
                    inner_stmts.push(Stmt::new(
                        StmtKind::If {
                            branches: vec![(
                                syn_bin(
                                    BinaryOp::Gt,
                                    syn_field("self", "__arity"),
                                    syn_ig(k as i64),
                                ),
                                vec![add_comma],
                            )],
                            else_body: None,
                        },
                        Span::default(),
                    ));
                }
                inner_stmts.push(syn_assign(
                    "__out",
                    syn_bin(BinaryOp::Add, syn_ident("__out"), syn_str(")")),
                ));
                stmts.push(Stmt::new(
                    StmtKind::If {
                        branches: vec![(
                            syn_bin(BinaryOp::Gt, syn_field("self", "__arity"), syn_ig(0)),
                            inner_stmts,
                        )],
                        else_body: None,
                    },
                    Span::default(),
                ));
            }
            stmts.push(Stmt::new(
                StmtKind::Return {
                    values: vec![syn_ident("__out")],
                },
                Span::default(),
            ));
            let self_p = Param {
                name: "self".to_string(),
                type_ann: None,
                default: None,
                span: Span::default(),
            };
            let f = self.lowerer.lower_function(&full, &[self_p], None, &stmts);
            self.lowerer.extra_functions.push(f);
            method_map.insert("str".to_string(), full.clone());
            if !has_repr {
                method_map.insert("repr".to_string(), full);
            }
        }
        if !has_eq {
            let full = format!("{}.eq", name);
            let mut stmts = vec![
                Stmt::new(
                    StmtKind::If {
                        branches: vec![(
                            Expr::new(
                                ExprKind::Unary {
                                    op: UnaryOp::Not,
                                    expr: Box::new(syn_call(
                                        "isinstance",
                                        vec![syn_ident("other"), syn_ident(name)],
                                    )),
                                },
                                Span::default(),
                            ),
                            vec![Stmt::new(
                                StmtKind::Return {
                                    values: vec![syn_bool(false)],
                                },
                                Span::default(),
                            )],
                        )],
                        else_body: None,
                    },
                    Span::default(),
                ),
                Stmt::new(
                    StmtKind::If {
                        branches: vec![(
                            syn_bin(
                                BinaryOp::NotEq,
                                syn_field("self", "ordinal"),
                                syn_field("other", "ordinal"),
                            ),
                            vec![Stmt::new(
                                StmtKind::Return {
                                    values: vec![syn_bool(false)],
                                },
                                Span::default(),
                            )],
                        )],
                        else_body: None,
                    },
                    Span::default(),
                ),
            ];
            for k in 0..max_arity {
                let p_name = format!("__p{}", k);
                let arity_cond =
                    syn_bin(BinaryOp::Gt, syn_field("self", "__arity"), syn_ig(k as i64));
                let val_cond = syn_bin(
                    BinaryOp::NotEq,
                    syn_field("self", &p_name),
                    syn_field("other", &p_name),
                );
                let inner_if = Stmt::new(
                    StmtKind::If {
                        branches: vec![(
                            val_cond,
                            vec![Stmt::new(
                                StmtKind::Return {
                                    values: vec![syn_bool(false)],
                                },
                                Span::default(),
                            )],
                        )],
                        else_body: None,
                    },
                    Span::default(),
                );
                stmts.push(Stmt::new(
                    StmtKind::If {
                        branches: vec![(arity_cond, vec![inner_if])],
                        else_body: None,
                    },
                    Span::default(),
                ));
            }
            stmts.push(Stmt::new(
                StmtKind::Return {
                    values: vec![syn_bool(true)],
                },
                Span::default(),
            ));
            let eq_params = vec![
                Param {
                    name: "self".to_string(),
                    type_ann: None,
                    default: None,
                    span: Span::default(),
                },
                Param {
                    name: "other".to_string(),
                    type_ann: None,
                    default: None,
                    span: Span::default(),
                },
            ];
            let f = self.lowerer.lower_function(&full, &eq_params, None, &stmts);
            self.lowerer.extra_functions.push(f);
            method_map.insert("eq".to_string(), full);
        }

        // Static reflection: names(), values(), from_name(), from_value()
        let names_list = Expr::new(
            ExprKind::List(variants.iter().map(|v| syn_str(&v.name)).collect()),
            Span::default(),
        );
        let names_fn = format!("{}.names", name);
        let nf = self.lowerer.lower_function(
            &names_fn,
            &[],
            None,
            &[Stmt::new(
                StmtKind::Return {
                    values: vec![names_list],
                },
                Span::default(),
            )],
        );
        self.lowerer.extra_functions.push(nf);
        static_methods.insert("names".to_string());
        method_map.insert("names".to_string(), names_fn);

        let unit_vars: Vec<&EnumVariantDef> =
            variants.iter().filter(|v| v.fields.is_empty()).collect();
        let values_list = Expr::new(
            ExprKind::List(unit_vars.iter().map(|v| syn_field(name, &v.name)).collect()),
            Span::default(),
        );
        let values_fn = format!("{}.values", name);
        let vf = self.lowerer.lower_function(
            &values_fn,
            &[],
            None,
            &[Stmt::new(
                StmtKind::Return {
                    values: vec![values_list],
                },
                Span::default(),
            )],
        );
        self.lowerer.extra_functions.push(vf);
        static_methods.insert("values".to_string());
        method_map.insert("values".to_string(), values_fn);

        // from_name(target_name)
        let mut fn_stmts = Vec::new();
        for v in &unit_vars {
            fn_stmts.push(Stmt::new(
                StmtKind::If {
                    branches: vec![(
                        syn_bin(BinaryOp::Eq, syn_ident("target_name"), syn_str(&v.name)),
                        vec![Stmt::new(
                            StmtKind::Return {
                                values: vec![syn_field(name, &v.name)],
                            },
                            Span::default(),
                        )],
                    )],
                    else_body: None,
                },
                Span::default(),
            ));
        }
        fn_stmts.push(Stmt::new(
            StmtKind::Throw {
                expr: Some(syn_call(
                    "ValueError",
                    vec![syn_str("unknown enum variant name")],
                )),
            },
            Span::default(),
        ));
        let from_name_fn = format!("{}.from_name", name);
        let fn_p = Param {
            name: "target_name".to_string(),
            type_ann: None,
            default: None,
            span: Span::default(),
        };
        let f_fn = self
            .lowerer
            .lower_function(&from_name_fn, &[fn_p], None, &fn_stmts);
        self.lowerer.extra_functions.push(f_fn);
        static_methods.insert("from_name".to_string());
        method_map.insert("from_name".to_string(), from_name_fn);

        // from_value(target_val)
        let mut fv_stmts = Vec::new();
        for v in &unit_vars {
            let field_val = Expr::new(
                ExprKind::FieldAccess {
                    target: Box::new(syn_field(name, &v.name)),
                    field: "value".to_string(),
                },
                Span::default(),
            );
            fv_stmts.push(Stmt::new(
                StmtKind::If {
                    branches: vec![(
                        syn_bin(BinaryOp::Eq, field_val, syn_ident("target_val")),
                        vec![Stmt::new(
                            StmtKind::Return {
                                values: vec![syn_field(name, &v.name)],
                            },
                            Span::default(),
                        )],
                    )],
                    else_body: None,
                },
                Span::default(),
            ));
        }
        fv_stmts.push(Stmt::new(
            StmtKind::Throw {
                expr: Some(syn_call(
                    "ValueError",
                    vec![syn_str("no enum variant with value")],
                )),
            },
            Span::default(),
        ));
        let from_val_fn = format!("{}.from_value", name);
        let fv_p = Param {
            name: "target_val".to_string(),
            type_ann: None,
            default: None,
            span: Span::default(),
        };
        let f_fv = self
            .lowerer
            .lower_function(&from_val_fn, &[fv_p], None, &fv_stmts);
        self.lowerer.extra_functions.push(f_fv);
        static_methods.insert("from_value".to_string());
        method_map.insert("from_value".to_string(), from_val_fn);

        let final_meta = NirClassMeta {
            name: name.to_string(),
            parent: None,
            hierarchy: vec![name.to_string()],
            interfaces: Vec::new(),
            is_abstract: false,
            is_frozen: false,
            base_error_kind: None,
            methods: method_map,
            static_methods,
            class_methods: HashSet::new(),
            properties: HashMap::new(),
        };
        self.lowerer.classes.retain(|c| c.name != name);
        self.lowerer.classes.push(final_meta.clone());
        self.lowerer.class_map.insert(name.to_string(), final_meta);

        let cls_ref = self.emit(NirOp::ClassRef(name.to_string()));
        self.env.insert(name.to_string(), cls_ref);

        // Initialize unit variant singletons onto ClassRef attributes
        for (ord, v) in variants.iter().enumerate() {
            if v.fields.is_empty() {
                let inst = self.emit(NirOp::NewInstance {
                    class_name: name.to_string(),
                    args: Vec::new(),
                });
                let en_s = self.emit(NirOp::Const(NirConst::Str(name.to_string())));
                let vn_s = self.emit(NirOp::Const(NirConst::Str(v.name.clone())));
                let ord_v = self.emit(NirOp::Const(NirConst::Int(ord as i64)));
                let arity_v = self.emit(NirOp::Const(NirConst::Int(0)));
                let val_v = match &v.value {
                    Some(ve) => self.lower_expr(ve),
                    None => ord_v,
                };
                for (fname, fval) in [
                    ("__enum_name", en_s),
                    ("name", vn_s),
                    ("tag", vn_s),
                    ("ordinal", ord_v),
                    ("value", val_v),
                    ("__arity", arity_v),
                ] {
                    self.emit(NirOp::FieldStore {
                        target: inst,
                        field: fname.to_string(),
                        value: fval,
                    });
                }
                self.emit(NirOp::FieldStore {
                    target: cls_ref,
                    field: v.name.clone(),
                    value: inst,
                });
            }
        }
    }
}

fn syn_ident(n: &str) -> Expr {
    Expr::new(ExprKind::Ident(n.to_string()), Span::default())
}

fn syn_str(s: &str) -> Expr {
    Expr::new(ExprKind::Str(s.to_string()), Span::default())
}

fn syn_ig(n: i64) -> Expr {
    Expr::new(ExprKind::Int(n), Span::default())
}

fn syn_bool(b: bool) -> Expr {
    Expr::new(ExprKind::Bool(b), Span::default())
}

fn syn_field(target: &str, field: &str) -> Expr {
    Expr::new(
        ExprKind::FieldAccess {
            target: Box::new(syn_ident(target)),
            field: field.to_string(),
        },
        Span::default(),
    )
}

fn syn_bin(op: BinaryOp, left: Expr, right: Expr) -> Expr {
    Expr::new(
        ExprKind::Binary {
            left: Box::new(left),
            op,
            right: Box::new(right),
        },
        Span::default(),
    )
}

fn syn_call(callee: &str, args: Vec<Expr>) -> Expr {
    Expr::new(
        ExprKind::Call {
            callee: Box::new(syn_ident(callee)),
            args: args
                .into_iter()
                .map(|value| CallArg { name: None, value })
                .collect(),
        },
        Span::default(),
    )
}

fn syn_assign(name: &str, value: Expr) -> Stmt {
    Stmt::new(
        StmtKind::Assign {
            name: name.to_string(),
            is_const: false,
            visibility: crate::ast::Visibility::Public,
            type_ann: None,
            value,
        },
        Span::default(),
    )
}

fn syn_field_set(target: &str, field: &str, value: Expr) -> Stmt {
    Stmt::new(
        StmtKind::FieldAssign {
            target: syn_ident(target),
            field: field.to_string(),
            visibility: None,
            type_ann: None,
            value,
        },
        Span::default(),
    )
}

fn op_uses(op: &NirOp) -> Vec<ValueId> {
    match op {
        NirOp::Const(_)
        | NirOp::ClassRef(_)
        | NirOp::TryBegin { .. }
        | NirOp::TryEnd
        | NirOp::ArenaEnter
        | NirOp::GetCaughtError
        | NirOp::LoadGlobal(_) => Vec::new(),
        NirOp::Phi(pairs) => pairs.iter().map(|(_, v)| *v).collect(),
        NirOp::Unary { operand, .. }
        | NirOp::ArenaExit(operand)
        | NirOp::FieldAccess {
            target: operand, ..
        }
        | NirOp::ErrorMatches { error: operand, .. }
        | NirOp::CheckType { value: operand, .. }
        | NirOp::CheckNonNull { value: operand }
        | NirOp::Cast { value: operand, .. }
        | NirOp::StoreGlobal { value: operand, .. }
        | NirOp::ParallelFor { iter: operand, .. } => vec![*operand],
        NirOp::Binary { left, right, .. }
        | NirOp::FieldStore {
            target: left,
            value: right,
            ..
        }
        | NirOp::Index {
            target: left,
            index: right,
        } => vec![*left, *right],
        NirOp::MakeCollection { items, .. }
        | NirOp::NewInstance { args: items, .. }
        | NirOp::Call { args: items, .. }
        | NirOp::MakeClosure {
            captures: items, ..
        } => items.clone(),
        NirOp::SuperMethodCall { receiver, args, .. } => {
            let mut v = vec![*receiver];
            v.extend(args.iter().copied());
            v
        }
        NirOp::MakeMap(pairs) => pairs.iter().flat_map(|(k, v)| [*k, *v]).collect(),
        NirOp::Slice {
            target,
            start,
            stop,
            step,
        } => {
            let mut v = vec![*target];
            v.extend([start, stop, step].into_iter().flatten().copied());
            v
        }
        NirOp::IndexStore {
            target,
            index,
            value,
        } => vec![*target, *index, *value],
        NirOp::CallValue { callee, args }
        | NirOp::MethodCall {
            target: callee,
            args,
            ..
        } => {
            let mut v = vec![*callee];
            v.extend(args.iter().copied());
            v
        }
        NirOp::ParallelReduce {
            items, predicate, ..
        } => {
            let mut v = vec![*items];
            if let Some(p) = predicate {
                v.push(*p);
            }
            v
        }
    }
}
