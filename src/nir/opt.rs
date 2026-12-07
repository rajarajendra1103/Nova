use std::collections::{HashMap, HashSet};

use crate::ast::{BinaryOp, UnaryOp};
use crate::nir::{op_uses, BlockId, NirConst, NirFunction, NirModule, NirOp, Terminator, ValueId};

/// Summary metrics reported by the SSA NIR optimizer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OptStats {
    pub folded_consts: usize,
    pub simplified_branches: usize,
    pub propagated_copies: usize,
    pub removed_dead_insts: usize,
    pub removed_dead_blocks: usize,
}

/// Optimize a NIR module in place while preserving SSA and trap semantics.
pub fn optimize_module(module: &mut NirModule) -> OptStats {
    let mut stats = OptStats::default();
    for func in &mut module.functions {
        optimize_function(func, &mut stats);
    }
    stats
}

fn optimize_function(func: &mut NirFunction, stats: &mut OptStats) {
    // Run fixed-point iterations (bounded) so folding exposes dead branches -> dead phis -> DCE.
    for _ in 0..8 {
        let before = stats.clone();
        fold_and_simplify_branches(func, stats);
        prune_unreachable_blocks(func, stats);
        propagate_copies_and_phis(func, stats);
        eliminate_dead_insts(func, stats);
        if *stats == before {
            break;
        }
    }
}

fn fold_and_simplify_branches(func: &mut NirFunction, stats: &mut OptStats) {
    let mut consts: HashMap<ValueId, NirConst> = HashMap::new();
    for bb in &func.blocks {
        for inst in &bb.insts {
            if let NirOp::Const(c) = &inst.op {
                consts.insert(inst.dest, c.clone());
            }
        }
    }

    for bb in &mut func.blocks {
        for inst in &mut bb.insts {
            let folded = match &inst.op {
                NirOp::Unary { op, operand } => {
                    consts.get(operand).and_then(|c| eval_unary(*op, c))
                }
                NirOp::Binary { op, left, right } => match (consts.get(left), consts.get(right)) {
                    (Some(lc), Some(rc)) => eval_binary(*op, lc, rc),
                    _ => None,
                },
                _ => None,
            };
            if let Some(c) = folded {
                consts.insert(inst.dest, c.clone());
                inst.op = NirOp::Const(c);
                stats.folded_consts += 1;
            }
        }

        if let Some(Terminator::CondBranch {
            cond,
            then_bb,
            else_bb,
        }) = &bb.terminator
        {
            if then_bb == else_bb {
                bb.terminator = Some(Terminator::Jump(*then_bb));
                stats.simplified_branches += 1;
            } else if let Some(NirConst::Bool(b)) = consts.get(cond) {
                let target = if *b { *then_bb } else { *else_bb };
                bb.terminator = Some(Terminator::Jump(target));
                stats.simplified_branches += 1;
            }
        }
    }
}

fn prune_unreachable_blocks(func: &mut NirFunction, stats: &mut OptStats) {
    let block_map: HashMap<BlockId, usize> = func
        .blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.id, i))
        .collect();

    let mut visited: HashSet<BlockId> = HashSet::new();
    let mut post_order: Vec<BlockId> = Vec::new();
    fn dfs_rpo(
        bid: BlockId,
        blocks: &[crate::nir::BasicBlock],
        block_map: &HashMap<BlockId, usize>,
        visited: &mut HashSet<BlockId>,
        post_order: &mut Vec<BlockId>,
    ) {
        if !visited.insert(bid) {
            return;
        }
        let Some(&idx) = block_map.get(&bid) else {
            return;
        };
        let bb = &blocks[idx];
        for inst in &bb.insts {
            if let NirOp::TryBegin { catch_block } = &inst.op {
                dfs_rpo(*catch_block, blocks, block_map, visited, post_order);
            }
        }
        if let Some(ref term) = bb.terminator {
            match term {
                Terminator::Jump(t) => dfs_rpo(*t, blocks, block_map, visited, post_order),
                Terminator::CondBranch {
                    then_bb, else_bb, ..
                } => {
                    // Visit else_bb first so then_bb pops earlier in RPO
                    dfs_rpo(*else_bb, blocks, block_map, visited, post_order);
                    dfs_rpo(*then_bb, blocks, block_map, visited, post_order);
                }
                Terminator::Return(_) | Terminator::Throw(_) => {}
            }
        }
        post_order.push(bid);
    }

    if block_map.contains_key(&func.entry) {
        dfs_rpo(
            func.entry,
            &func.blocks,
            &block_map,
            &mut visited,
            &mut post_order,
        );
    }

    let before_len = func.blocks.len();
    post_order.reverse();
    let mut by_id: HashMap<BlockId, crate::nir::BasicBlock> =
        func.blocks.drain(..).map(|b| (b.id, b)).collect();
    for bid in post_order {
        if let Some(bb) = by_id.remove(&bid) {
            func.blocks.push(bb);
        }
    }
    let removed = before_len.saturating_sub(func.blocks.len());
    stats.removed_dead_blocks += removed;

    // Clean Phi edges referencing pruned blocks
    for bb in &mut func.blocks {
        for inst in &mut bb.insts {
            if let NirOp::Phi(ref mut incoming) = inst.op {
                incoming.retain(|(pred, _)| visited.contains(pred));
            }
        }
    }
}

fn propagate_copies_and_phis(func: &mut NirFunction, stats: &mut OptStats) {
    let mut alias: HashMap<ValueId, ValueId> = HashMap::new();
    for bb in &func.blocks {
        for inst in &bb.insts {
            if let NirOp::Phi(incoming) = &inst.op {
                if incoming.len() == 1 {
                    let only = incoming[0].1;
                    if only != inst.dest {
                        alias.insert(inst.dest, only);
                    }
                } else if !incoming.is_empty() {
                    let first = incoming[0].1;
                    if first != inst.dest && incoming.iter().all(|(_, v)| *v == first) {
                        alias.insert(inst.dest, first);
                    }
                }
            }
        }
    }

    if alias.is_empty() {
        return;
    }

    let resolve = |mut v: ValueId| -> ValueId {
        let mut hops = 0;
        while let Some(&next) = alias.get(&v) {
            if next == v || hops > 64 {
                break;
            }
            v = next;
            hops += 1;
        }
        v
    };

    for bb in &mut func.blocks {
        for inst in &mut bb.insts {
            if let NirOp::Phi(incoming) = &inst.op {
                if incoming.len() == 1 || alias.contains_key(&inst.dest) {
                    continue;
                }
            }
            stats.propagated_copies += rewrite_op_uses(&mut inst.op, &resolve);
        }
        if let Some(ref mut term) = bb.terminator {
            match term {
                Terminator::CondBranch { cond, .. } => {
                    let r = resolve(*cond);
                    if r != *cond {
                        *cond = r;
                        stats.propagated_copies += 1;
                    }
                }
                Terminator::Return(Some(v)) | Terminator::Throw(Some(v)) => {
                    let r = resolve(*v);
                    if r != *v {
                        *v = r;
                        stats.propagated_copies += 1;
                    }
                }
                Terminator::Jump(_) | Terminator::Return(None) | Terminator::Throw(None) => {}
            }
        }
    }
}

fn eliminate_dead_insts(func: &mut NirFunction, stats: &mut OptStats) {
    let mut used: HashSet<ValueId> = HashSet::new();
    for bb in &func.blocks {
        for inst in &bb.insts {
            for u in op_uses(&inst.op) {
                used.insert(u);
            }
        }
        if let Some(ref term) = bb.terminator {
            match term {
                Terminator::CondBranch { cond, .. } => {
                    used.insert(*cond);
                }
                Terminator::Return(Some(v)) | Terminator::Throw(Some(v)) => {
                    used.insert(*v);
                }
                Terminator::Jump(_) | Terminator::Return(None) | Terminator::Throw(None) => {}
            }
        }
    }

    for bb in &mut func.blocks {
        let before = bb.insts.len();
        bb.insts
            .retain(|inst| used.contains(&inst.dest) || !is_pure_removable(&inst.op));
        stats.removed_dead_insts += before.saturating_sub(bb.insts.len());
    }
}

fn is_pure_removable(op: &NirOp) -> bool {
    matches!(
        op,
        NirOp::Const(_) | NirOp::Phi(_) | NirOp::ClassRef(_) | NirOp::MakeClosure { .. }
    )
}

fn rewrite_op_uses<F>(op: &mut NirOp, resolve: &F) -> usize
where
    F: Fn(ValueId) -> ValueId,
{
    let mut count = 0;
    let mut upd = |v: &mut ValueId| {
        let r = resolve(*v);
        if r != *v {
            *v = r;
            count += 1;
        }
    };

    match op {
        NirOp::Const(_)
        | NirOp::ClassRef(_)
        | NirOp::TryBegin { .. }
        | NirOp::TryEnd
        | NirOp::ArenaEnter
        | NirOp::GetCaughtError
        | NirOp::LoadGlobal(_) => {}
        NirOp::Phi(pairs) => {
            for (_, v) in pairs {
                upd(v);
            }
        }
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
        | NirOp::ParallelFor { iter: operand, .. } => upd(operand),
        NirOp::Binary { left, right, .. }
        | NirOp::FieldStore {
            target: left,
            value: right,
            ..
        }
        | NirOp::Index {
            target: left,
            index: right,
        } => {
            upd(left);
            upd(right);
        }
        NirOp::MakeCollection { items, .. }
        | NirOp::NewInstance { args: items, .. }
        | NirOp::Call { args: items, .. }
        | NirOp::MakeClosure {
            captures: items, ..
        } => {
            for it in items {
                upd(it);
            }
        }
        NirOp::SuperMethodCall { receiver, args, .. } => {
            upd(receiver);
            for a in args {
                upd(a);
            }
        }
        NirOp::MakeMap(pairs) => {
            for (k, v) in pairs {
                upd(k);
                upd(v);
            }
        }
        NirOp::Slice {
            target,
            start,
            stop,
            step,
        } => {
            upd(target);
            if let Some(s) = start {
                upd(s);
            }
            if let Some(s) = stop {
                upd(s);
            }
            if let Some(s) = step {
                upd(s);
            }
        }
        NirOp::IndexStore {
            target,
            index,
            value,
        } => {
            upd(target);
            upd(index);
            upd(value);
        }
        NirOp::CallValue { callee, args }
        | NirOp::MethodCall {
            target: callee,
            args,
            ..
        } => {
            upd(callee);
            for a in args {
                upd(a);
            }
        }
        NirOp::ParallelReduce {
            items, predicate, ..
        } => {
            upd(items);
            if let Some(p) = predicate {
                upd(p);
            }
        }
    }
    count
}

fn eval_unary(op: UnaryOp, c: &NirConst) -> Option<NirConst> {
    match (op, c) {
        (UnaryOp::Neg, NirConst::Int(n)) => n.checked_neg().map(NirConst::Int),
        (UnaryOp::Neg, NirConst::Float(x)) => Some(NirConst::Float(-*x)),
        (UnaryOp::Not, NirConst::Bool(b)) => Some(NirConst::Bool(!*b)),
        _ => None,
    }
}

fn eval_binary(op: BinaryOp, l: &NirConst, r: &NirConst) -> Option<NirConst> {
    match (op, l, r) {
        (BinaryOp::Add, NirConst::Int(a), NirConst::Int(b)) => a.checked_add(*b).map(NirConst::Int),
        (BinaryOp::Sub, NirConst::Int(a), NirConst::Int(b)) => a.checked_sub(*b).map(NirConst::Int),
        (BinaryOp::Mul, NirConst::Int(a), NirConst::Int(b)) => a.checked_mul(*b).map(NirConst::Int),
        (BinaryOp::Div, NirConst::Int(a), NirConst::Int(b)) if *b != 0 => {
            Some(NirConst::Float((*a as f64) / (*b as f64)))
        }
        (BinaryOp::FloorDiv, NirConst::Int(a), NirConst::Int(b)) if *b != 0 => {
            a.checked_div_euclid(*b).map(|q| {
                // Match floor toward -inf semantics for signed division
                let rem = a % b;
                let adj = if rem != 0 && ((*a < 0) != (*b < 0)) {
                    (a / b) - 1
                } else {
                    a / b
                };
                let _ = q;
                NirConst::Int(adj)
            })
        }
        (BinaryOp::Mod, NirConst::Int(a), NirConst::Int(b)) if *b != 0 => {
            if *a == i64::MIN && *b == -1 {
                None
            } else {
                let q = if (*a % *b) != 0 && ((*a < 0) != (*b < 0)) {
                    (*a / *b) - 1
                } else {
                    *a / *b
                };
                Some(NirConst::Int(a - q * b))
            }
        }
        (BinaryOp::Pow, NirConst::Int(a), NirConst::Int(b)) if *b >= 0 && *b <= 62 => {
            a.checked_pow(*b as u32).map(NirConst::Int)
        }
        (BinaryOp::BitOr, NirConst::Int(a), NirConst::Int(b)) => Some(NirConst::Int(a | b)),
        (BinaryOp::BitAnd, NirConst::Int(a), NirConst::Int(b)) => Some(NirConst::Int(a & b)),
        (BinaryOp::BitXor, NirConst::Int(a), NirConst::Int(b)) => Some(NirConst::Int(a ^ b)),
        (BinaryOp::Add, NirConst::Float(a), NirConst::Float(b)) => Some(NirConst::Float(a + b)),
        (BinaryOp::Sub, NirConst::Float(a), NirConst::Float(b)) => Some(NirConst::Float(a - b)),
        (BinaryOp::Mul, NirConst::Float(a), NirConst::Float(b)) => Some(NirConst::Float(a * b)),
        (BinaryOp::Div, NirConst::Float(a), NirConst::Float(b)) if *b != 0.0 => {
            Some(NirConst::Float(a / b))
        }
        (BinaryOp::Add, NirConst::Str(a), NirConst::Str(b)) => {
            Some(NirConst::Str(format!("{}{}", a, b)))
        }
        (BinaryOp::And, NirConst::Bool(a), NirConst::Bool(b)) => Some(NirConst::Bool(*a && *b)),
        (BinaryOp::Or, NirConst::Bool(a), NirConst::Bool(b)) => Some(NirConst::Bool(*a || *b)),
        (BinaryOp::Eq | BinaryOp::Is, lc, rc) => match (lc, rc) {
            (NirConst::Int(a), NirConst::Int(b)) => Some(NirConst::Bool(a == b)),
            (NirConst::Float(a), NirConst::Float(b)) => Some(NirConst::Bool(a == b)),
            (NirConst::Bool(a), NirConst::Bool(b)) => Some(NirConst::Bool(a == b)),
            (NirConst::Str(a), NirConst::Str(b)) => Some(NirConst::Bool(a == b)),
            (NirConst::Null, NirConst::Null) => Some(NirConst::Bool(true)),
            (NirConst::Null, _) | (_, NirConst::Null) => Some(NirConst::Bool(false)),
            _ => None,
        },
        (BinaryOp::NotEq, lc, rc) => match (lc, rc) {
            (NirConst::Int(a), NirConst::Int(b)) => Some(NirConst::Bool(a != b)),
            (NirConst::Float(a), NirConst::Float(b)) => Some(NirConst::Bool(a != b)),
            (NirConst::Bool(a), NirConst::Bool(b)) => Some(NirConst::Bool(a != b)),
            (NirConst::Str(a), NirConst::Str(b)) => Some(NirConst::Bool(a != b)),
            (NirConst::Null, NirConst::Null) => Some(NirConst::Bool(false)),
            (NirConst::Null, _) | (_, NirConst::Null) => Some(NirConst::Bool(true)),
            _ => None,
        },
        (BinaryOp::Lt, NirConst::Int(a), NirConst::Int(b)) => Some(NirConst::Bool(a < b)),
        (BinaryOp::LtEq, NirConst::Int(a), NirConst::Int(b)) => Some(NirConst::Bool(a <= b)),
        (BinaryOp::Gt, NirConst::Int(a), NirConst::Int(b)) => Some(NirConst::Bool(a > b)),
        (BinaryOp::GtEq, NirConst::Int(a), NirConst::Int(b)) => Some(NirConst::Bool(a >= b)),
        (BinaryOp::Lt, NirConst::Float(a), NirConst::Float(b)) => Some(NirConst::Bool(a < b)),
        (BinaryOp::LtEq, NirConst::Float(a), NirConst::Float(b)) => Some(NirConst::Bool(a <= b)),
        (BinaryOp::Gt, NirConst::Float(a), NirConst::Float(b)) => Some(NirConst::Bool(a > b)),
        (BinaryOp::GtEq, NirConst::Float(a), NirConst::Float(b)) => Some(NirConst::Bool(a >= b)),
        _ => None,
    }
}
