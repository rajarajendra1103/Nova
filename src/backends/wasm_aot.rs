use std::collections::HashMap;

use crate::ast::{BinaryOp, UnaryOp};
use crate::nir::{
    BasicBlock, BlockId, NirConst, NirFunction, NirModule, NirOp, Terminator, ValueId,
};

const WASM_I32: u8 = 0x7F;
const WASM_I64: u8 = 0x7E;
#[allow(dead_code)]
const WASM_F64: u8 = 0x7C;

/// Lower SSA NIR into a standalone WebAssembly (WASI preview1) binary `.wasm`.
pub fn emit_wasm(module: &NirModule) -> Result<Vec<u8>, String> {
    let mut str_pool = StringPool::new();
    // Collect string constants across all functions first so linear memory layout is fixed.
    for func in &module.functions {
        for bb in &func.blocks {
            for inst in &bb.insts {
                if let NirOp::Const(NirConst::Str(ref s)) = inst.op {
                    str_pool.intern(s);
                }
            }
        }
    }

    let mut fn_index_map: HashMap<String, u32> = HashMap::new();
    // Function indices 0 and 1 are WASI imports:
    // 0: fd_write(i32, i32, i32, i32) -> i32
    // 1: proc_exit(i32) -> ()
    // 2: __rt_print_i64(i64) -> i64 (internal runtime helper)
    // 3: __rt_print_str(i32 ptr, i32 len) -> i64 (internal runtime helper)
    // 4..: user & __main functions
    // last: _start() -> () (WASI entry calling __main + proc_exit(0))
    let first_user_fn_idx = 4u32;
    for (i, func) in module.functions.iter().enumerate() {
        fn_index_map.insert(func.name.clone(), first_user_fn_idx + i as u32);
    }
    let main_fn_idx = *fn_index_map
        .get(&module.entry_function)
        .ok_or_else(|| "missing entry function in NIR".to_string())?;
    let start_fn_idx = first_user_fn_idx + module.functions.len() as u32;

    // Type section entries:
    // 0: (i32, i32, i32, i32) -> i32  [wasi fd_write]
    // 1: (i32) -> ()                  [wasi proc_exit]
    // 2: (i64) -> i64                 [__rt_print_i64]
    // 3: (i32, i32) -> i64            [__rt_print_str]
    // 4: () -> ()                     [_start]
    // 5..: user functions ((i64 x params) -> i64)
    let mut types_sec = Vec::new();
    let total_types = 5 + module.functions.len();
    encode_u32(&mut types_sec, total_types as u32);
    encode_fn_type(
        &mut types_sec,
        &[WASM_I32, WASM_I32, WASM_I32, WASM_I32],
        &[WASM_I32],
    );
    encode_fn_type(&mut types_sec, &[WASM_I32], &[]);
    encode_fn_type(&mut types_sec, &[WASM_I64], &[WASM_I64]);
    encode_fn_type(&mut types_sec, &[WASM_I32, WASM_I32], &[WASM_I64]);
    encode_fn_type(&mut types_sec, &[], &[]);
    for func in &module.functions {
        let params = vec![WASM_I64; func.params.len()];
        encode_fn_type(&mut types_sec, &params, &[WASM_I64]);
    }

    // Import section (Section 2)
    let mut import_sec = Vec::new();
    encode_u32(&mut import_sec, 2);
    encode_str(&mut import_sec, "wasi_snapshot_preview1");
    encode_str(&mut import_sec, "fd_write");
    import_sec.push(0x00); // func import
    encode_u32(&mut import_sec, 0); // type 0
    encode_str(&mut import_sec, "wasi_snapshot_preview1");
    encode_str(&mut import_sec, "proc_exit");
    import_sec.push(0x00); // func import
    encode_u32(&mut import_sec, 1); // type 1

    // Function section (Section 3) - defines non-imported functions in index order (indices 2..)
    let mut func_sec = Vec::new();
    let defined_count = 2 + module.functions.len() + 1;
    encode_u32(&mut func_sec, defined_count as u32);
    encode_u32(&mut func_sec, 2); // __rt_print_i64
    encode_u32(&mut func_sec, 3); // __rt_print_str
    for i in 0..module.functions.len() {
        encode_u32(&mut func_sec, (5 + i) as u32);
    }
    encode_u32(&mut func_sec, 4); // _start

    // Memory section (Section 5): 1 linear memory with initial=1 page (64 KiB)
    let mut mem_sec = Vec::new();
    encode_u32(&mut mem_sec, 1);
    mem_sec.push(0x00); // min only
    encode_u32(&mut mem_sec, 1);

    // Export section (Section 7)
    let mut export_sec = Vec::new();
    let mut exports: Vec<(String, u8, u32)> = vec![
        ("memory".to_string(), 0x02, 0),
        ("_start".to_string(), 0x00, start_fn_idx),
    ];
    for func in &module.functions {
        if !func.name.starts_with("__") {
            let idx = fn_index_map[&func.name];
            exports.push((func.name.clone(), 0x00, idx));
        }
    }
    encode_u32(&mut export_sec, exports.len() as u32);
    for (name, kind, idx) in &exports {
        encode_str(&mut export_sec, name);
        export_sec.push(*kind);
        encode_u32(&mut export_sec, *idx);
    }

    // Code section (Section 10)
    let mut code_sec = Vec::new();
    encode_u32(&mut code_sec, defined_count as u32);
    emit_body_bytes(&mut code_sec, build_rt_print_i64_body());
    emit_body_bytes(&mut code_sec, build_rt_print_str_body());
    for func in &module.functions {
        let body = compile_nir_function(func, &fn_index_map, &str_pool)?;
        emit_body_bytes(&mut code_sec, body);
    }
    emit_body_bytes(&mut code_sec, build_start_body(main_fn_idx));

    // Data section (Section 11): write interned strings if non-empty
    let mut data_sec = Vec::new();
    if !str_pool.bytes.is_empty() {
        encode_u32(&mut data_sec, 1);
        data_sec.push(0x00); // active segment, mem 0
        data_sec.push(0x41); // i32.const
        encode_i32(&mut data_sec, str_pool.base_offset as i32);
        data_sec.push(0x0B); // end
        encode_u32(&mut data_sec, str_pool.bytes.len() as u32);
        data_sec.extend_from_slice(&str_pool.bytes);
    }

    // Assemble final .wasm module
    let mut wasm = Vec::new();
    wasm.extend_from_slice(&[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]);
    append_section(&mut wasm, 1, &types_sec);
    append_section(&mut wasm, 2, &import_sec);
    append_section(&mut wasm, 3, &func_sec);
    append_section(&mut wasm, 5, &mem_sec);
    append_section(&mut wasm, 7, &export_sec);
    append_section(&mut wasm, 10, &code_sec);
    if !str_pool.bytes.is_empty() {
        append_section(&mut wasm, 11, &data_sec);
    }

    Ok(wasm)
}

struct StringPool {
    base_offset: u32,
    bytes: Vec<u8>,
    offsets: HashMap<String, (u32, u32)>,
}

impl StringPool {
    fn new() -> Self {
        Self {
            base_offset: 1024,
            bytes: Vec::new(),
            offsets: HashMap::new(),
        }
    }

    fn intern(&mut self, s: &str) -> (u32, u32) {
        if let Some(&entry) = self.offsets.get(s) {
            return entry;
        }
        let off = self.base_offset + self.bytes.len() as u32;
        let len = s.len() as u32;
        self.bytes.extend_from_slice(s.as_bytes());
        self.offsets.insert(s.to_string(), (off, len));
        (off, len)
    }
}

fn compile_nir_function(
    func: &NirFunction,
    fn_index_map: &HashMap<String, u32>,
    str_pool: &StringPool,
) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    let mut max_vid = func.params.len();
    let mut local_map: HashMap<ValueId, u32> = HashMap::new();
    for (i, (_, vid, _)) in func.params.iter().enumerate() {
        local_map.insert(*vid, i as u32);
        max_vid = max_vid.max(vid.0 + 1);
    }
    for bb in &func.blocks {
        for inst in &bb.insts {
            if let std::collections::hash_map::Entry::Vacant(e) = local_map.entry(inst.dest) {
                let idx = max_vid as u32;
                max_vid += 1;
                e.insert(idx);
            }
        }
    }
    // Extra locals: pc (i32), tmp_f64 (f64)
    let pc_local = max_vid as u32;
    let extra_i64_locals = max_vid - func.params.len();

    // Locals header: (extra_i64_locals x i64), (1 x i32 for pc)
    let mut local_groups = Vec::new();
    if extra_i64_locals > 0 {
        local_groups.push((extra_i64_locals as u32, WASM_I64));
    }
    local_groups.push((1, WASM_I32));
    encode_u32(&mut body, local_groups.len() as u32);
    for (cnt, ty) in local_groups {
        encode_u32(&mut body, cnt);
        body.push(ty);
    }

    // Map (from_bb, to_bb) -> phi copies
    let mut phi_copies: HashMap<(BlockId, BlockId), Vec<(u32, u32)>> = HashMap::new();
    for bb in &func.blocks {
        for inst in &bb.insts {
            if let NirOp::Phi(pairs) = &inst.op {
                let dst = local_map[&inst.dest];
                for (pred, src_vid) in pairs {
                    if let Some(&src) = local_map.get(src_vid) {
                        phi_copies
                            .entry((*pred, bb.id))
                            .or_default()
                            .push((dst, src));
                    }
                }
            }
        }
    }

    // Track string constants directly mapped from ValueId for print("hello")
    let mut str_consts: HashMap<ValueId, (u32, u32)> = HashMap::new();
    let mut float_consts: HashMap<ValueId, f64> = HashMap::new();
    for bb in &func.blocks {
        for inst in &bb.insts {
            match &inst.op {
                NirOp::Const(NirConst::Str(s)) => {
                    if let Some(&pair) = str_pool.offsets.get(s) {
                        str_consts.insert(inst.dest, pair);
                    }
                }
                NirOp::Const(NirConst::Float(x)) => {
                    float_consts.insert(inst.dest, *x);
                }
                _ => {}
            }
        }
    }

    // Initialize pc = entry block
    emit_i32_const(&mut body, func.entry.0 as i32);
    emit_local_set(&mut body, pc_local);

    // State-machine CFG dispatcher:
    // block $exit
    //   loop $dispatch
    //     block $bb_N ... block $bb_0
    //       local.get $pc
    //       br_table 0 1 ... N exit
    //     end ($bb_0) -> emit block 0; br $dispatch
    //     ...
    //   end ($dispatch)
    // end ($exit)
    let n_blocks = func.blocks.len();
    body.push(0x02); // block $exit (void)
    body.push(0x40);
    body.push(0x03); // loop $dispatch (void)
    body.push(0x40);
    for _ in 0..n_blocks {
        body.push(0x02); // nested blocks (void)
        body.push(0x40);
    }

    emit_local_get(&mut body, pc_local);
    body.push(0x0E); // br_table
    encode_u32(&mut body, n_blocks as u32);
    for idx in 0..n_blocks {
        encode_u32(&mut body, idx as u32);
    }
    encode_u32(&mut body, (n_blocks + 1) as u32); // default -> $exit

    for (bi, bb) in func.blocks.iter().enumerate() {
        body.push(0x0B); // end block for bb_bi
        emit_wasm_block(
            &mut body,
            bb,
            &local_map,
            &phi_copies,
            &str_consts,
            &float_consts,
            fn_index_map,
            pc_local,
            (n_blocks - 1 - bi) as u32, // depth to $dispatch
            (n_blocks - bi) as u32,     // depth to $exit
        )?;
    }

    body.push(0x0B); // end $dispatch
    body.push(0x0B); // end $exit
    emit_i64_const(&mut body, 0); // fallback return 0
    body.push(0x0B); // end function

    Ok(body)
}

#[allow(clippy::too_many_arguments)]
fn emit_wasm_block(
    code: &mut Vec<u8>,
    bb: &BasicBlock,
    locals: &HashMap<ValueId, u32>,
    phi_copies: &HashMap<(BlockId, BlockId), Vec<(u32, u32)>>,
    str_consts: &HashMap<ValueId, (u32, u32)>,
    float_consts: &HashMap<ValueId, f64>,
    fn_index_map: &HashMap<String, u32>,
    pc_local: u32,
    loop_depth: u32,
    _exit_depth: u32,
) -> Result<(), String> {
    for inst in &bb.insts {
        let dst = locals[&inst.dest];
        match &inst.op {
            NirOp::Phi(_) => {}
            NirOp::Const(c) => match c {
                NirConst::Int(n) => {
                    emit_i64_const(code, *n);
                    emit_local_set(code, dst);
                }
                NirConst::Float(x) => {
                    emit_i64_const(code, x.to_bits() as i64);
                    emit_local_set(code, dst);
                }
                NirConst::Bool(b) => {
                    emit_i64_const(code, if *b { 1 } else { 0 });
                    emit_local_set(code, dst);
                }
                NirConst::Str(_) | NirConst::Null => {
                    emit_i64_const(code, 0);
                    emit_local_set(code, dst);
                }
            },
            NirOp::Unary { op, operand } => {
                let src = locals[operand];
                match op {
                    UnaryOp::Neg => {
                        emit_i64_const(code, 0);
                        emit_local_get(code, src);
                        code.push(0x7D); // i64.sub
                        emit_local_set(code, dst);
                    }
                    UnaryOp::Not => {
                        emit_local_get(code, src);
                        code.push(0x50); // i64.eqz
                        code.push(0xAD); // i64.extend_i32_u
                        emit_local_set(code, dst);
                    }
                }
            }
            NirOp::Binary { op, left, right } => {
                let l = locals[left];
                let r = locals[right];
                let is_float = float_consts.contains_key(left) || float_consts.contains_key(right);
                if is_float
                    && matches!(
                        op,
                        BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div
                    )
                {
                    emit_local_get(code, l);
                    if !float_consts.contains_key(left) {
                        code.push(0xB9); // f64.convert_i64_s
                    } else {
                        code.push(0xBF); // f64.reinterpret_i64
                    }
                    emit_local_get(code, r);
                    if !float_consts.contains_key(right) {
                        code.push(0xB9);
                    } else {
                        code.push(0xBF);
                    }
                    match op {
                        BinaryOp::Add => code.push(0xA0),
                        BinaryOp::Sub => code.push(0xA1),
                        BinaryOp::Mul => code.push(0xA2),
                        BinaryOp::Div => code.push(0xA3),
                        _ => unreachable!(),
                    }
                    code.push(0xBD); // i64.reinterpret_f64
                    emit_local_set(code, dst);
                } else {
                    emit_local_get(code, l);
                    emit_local_get(code, r);
                    match op {
                        BinaryOp::Add => code.push(0x7C),                      // i64.add
                        BinaryOp::Sub => code.push(0x7D),                      // i64.sub
                        BinaryOp::Mul => code.push(0x7E),                      // i64.mul
                        BinaryOp::FloorDiv | BinaryOp::Div => code.push(0x7F), // i64.div_s
                        BinaryOp::Mod => code.push(0x81),                      // i64.rem_s
                        BinaryOp::And => code.push(0x83),                      // i64.and
                        BinaryOp::Or => code.push(0x84),                       // i64.or
                        BinaryOp::BitAnd => code.push(0x83),                   // i64.and
                        BinaryOp::BitOr => code.push(0x84),                    // i64.or
                        BinaryOp::BitXor => code.push(0x85),                   // i64.xor
                        BinaryOp::Eq | BinaryOp::Is => {
                            code.push(0x51); // i64.eq
                            code.push(0xAD); // i64.extend_i32_u
                        }
                        BinaryOp::NotEq => {
                            code.push(0x52);
                            code.push(0xAD);
                        }
                        BinaryOp::Lt => {
                            code.push(0x53);
                            code.push(0xAD);
                        }
                        BinaryOp::Gt => {
                            code.push(0x55);
                            code.push(0xAD);
                        }
                        BinaryOp::LtEq => {
                            code.push(0x57);
                            code.push(0xAD);
                        }
                        BinaryOp::GtEq => {
                            code.push(0x59);
                            code.push(0xAD);
                        }
                        _ => {
                            code.push(0x1A); // drop r
                            code.push(0x1A); // drop l
                            emit_i64_const(code, 0);
                        }
                    }
                    emit_local_set(code, dst);
                }
            }
            NirOp::Call { callee, args } => {
                if callee == "print" {
                    for arg in args {
                        if let Some(&(ptr, len)) = str_consts.get(arg) {
                            emit_i32_const(code, ptr as i32);
                            emit_i32_const(code, len as i32);
                            code.push(0x10); // call
                            encode_u32(code, 3); // __rt_print_str
                            code.push(0x1A); // drop
                        } else {
                            emit_local_get(code, locals[arg]);
                            code.push(0x10); // call
                            encode_u32(code, 2); // __rt_print_i64
                            code.push(0x1A); // drop
                        }
                    }
                    emit_i64_const(code, 0);
                    emit_local_set(code, dst);
                } else if let Some(&target_idx) = fn_index_map.get(callee) {
                    for arg in args {
                        emit_local_get(code, locals[arg]);
                    }
                    code.push(0x10); // call
                    encode_u32(code, target_idx);
                    emit_local_set(code, dst);
                } else {
                    emit_i64_const(code, 0);
                    emit_local_set(code, dst);
                }
            }
            _ => {
                emit_i64_const(code, 0);
                emit_local_set(code, dst);
            }
        }
    }

    match &bb.terminator {
        Some(Terminator::Jump(target)) => {
            if let Some(copies) = phi_copies.get(&(bb.id, *target)) {
                for (dst, src) in copies {
                    emit_local_get(code, *src);
                    emit_local_set(code, *dst);
                }
            }
            emit_i32_const(code, target.0 as i32);
            emit_local_set(code, pc_local);
            code.push(0x0C); // br $dispatch
            encode_u32(code, loop_depth);
        }
        Some(Terminator::CondBranch {
            cond,
            then_bb,
            else_bb,
        }) => {
            emit_local_get(code, locals[cond]);
            emit_i64_const(code, 0);
            code.push(0x52); // i64.ne -> i32
            code.push(0x04); // if (void)
            code.push(0x40);
            if let Some(copies) = phi_copies.get(&(bb.id, *then_bb)) {
                for (dst, src) in copies {
                    emit_local_get(code, *src);
                    emit_local_set(code, *dst);
                }
            }
            emit_i32_const(code, then_bb.0 as i32);
            emit_local_set(code, pc_local);
            code.push(0x05); // else
            if let Some(copies) = phi_copies.get(&(bb.id, *else_bb)) {
                for (dst, src) in copies {
                    emit_local_get(code, *src);
                    emit_local_set(code, *dst);
                }
            }
            emit_i32_const(code, else_bb.0 as i32);
            emit_local_set(code, pc_local);
            code.push(0x0B); // end if
            code.push(0x0C); // br $dispatch
            encode_u32(code, loop_depth);
        }
        Some(Terminator::Return(Some(v))) => {
            emit_local_get(code, locals[v]);
            code.push(0x0F); // return
        }
        Some(Terminator::Return(None)) | Some(Terminator::Throw(_)) | None => {
            emit_i64_const(code, 0);
            code.push(0x0F); // return
        }
    }

    Ok(())
}

/// Internal runtime helper: write string + '\n' via WASI `fd_write` (scratch mem: 0..16).
fn build_rt_print_str_body() -> Vec<u8> {
    let mut b = Vec::new();
    b.push(0x00); // 0 local groups
                  // iovec[0] at offset 0: ptr (param 0), len (param 1)
    emit_i32_const(&mut b, 0);
    emit_local_get(&mut b, 0);
    emit_i32_store(&mut b, 0);
    emit_i32_const(&mut b, 4);
    emit_local_get(&mut b, 1);
    emit_i32_store(&mut b, 0);
    // newline byte '\n' at offset 16, iovec[1] at offset 8
    emit_i32_const(&mut b, 16);
    emit_i32_const(&mut b, 10);
    b.push(0x3A); // i32.store8
    b.push(0x00);
    b.push(0x00);
    emit_i32_const(&mut b, 8);
    emit_i32_const(&mut b, 16);
    emit_i32_store(&mut b, 0);
    emit_i32_const(&mut b, 12);
    emit_i32_const(&mut b, 1);
    emit_i32_store(&mut b, 0);
    // fd_write(1, 0, 2, 20)
    emit_i32_const(&mut b, 1);
    emit_i32_const(&mut b, 0);
    emit_i32_const(&mut b, 2);
    emit_i32_const(&mut b, 20);
    b.push(0x10);
    encode_u32(&mut b, 0); // fd_write
    b.push(0x1A); // drop
    emit_i64_const(&mut b, 0);
    b.push(0x0B); // end
    b
}

/// Internal runtime helper: format decimal `i64` + '\n' via WASI `fd_write`.
fn build_rt_print_i64_body() -> Vec<u8> {
    // param 0: i64 val
    // local 1: i64 n, local 2: i32 pos, local 3: i32 neg
    let mut b = Vec::new();
    encode_u32(&mut b, 2);
    encode_u32(&mut b, 1);
    b.push(WASM_I64);
    encode_u32(&mut b, 2);
    b.push(WASM_I32);

    // pos = 64, write '\n' at mem[63], pos = 63
    emit_i32_const(&mut b, 63);
    emit_i32_const(&mut b, 10);
    b.push(0x3A); // i32.store8
    b.push(0x00);
    b.push(0x00);
    emit_i32_const(&mut b, 63);
    emit_local_set(&mut b, 2);

    // check negative
    emit_local_get(&mut b, 0);
    emit_i64_const(&mut b, 0);
    b.push(0x53); // i64.lt_s
    emit_local_set(&mut b, 3);

    emit_local_get(&mut b, 3);
    b.push(0x04); // if
    b.push(0x40);
    emit_i64_const(&mut b, 0);
    emit_local_get(&mut b, 0);
    b.push(0x7D); // sub
    emit_local_set(&mut b, 1);
    b.push(0x05); // else
    emit_local_get(&mut b, 0);
    emit_local_set(&mut b, 1);
    b.push(0x0B);

    // loop digits
    b.push(0x03); // loop
    b.push(0x40);
    emit_local_get(&mut b, 2);
    emit_i32_const(&mut b, 1);
    b.push(0x6B); // i32.sub
    emit_local_tee(&mut b, 2);
    emit_local_get(&mut b, 1);
    emit_i64_const(&mut b, 10);
    b.push(0x82); // i64.rem_u
    b.push(0xA7); // i32.wrap_i64
    emit_i32_const(&mut b, 48);
    b.push(0x6A); // i32.add
    b.push(0x3A); // i32.store8
    b.push(0x00);
    b.push(0x00);
    emit_local_get(&mut b, 1);
    emit_i64_const(&mut b, 10);
    b.push(0x80); // i64.div_u
    emit_local_tee(&mut b, 1);
    emit_i64_const(&mut b, 0);
    b.push(0x52); // ne
    b.push(0x0D); // br_if 0
    encode_u32(&mut b, 0);
    b.push(0x0B); // end loop

    // if neg, store '-'
    emit_local_get(&mut b, 3);
    b.push(0x04);
    b.push(0x40);
    emit_local_get(&mut b, 2);
    emit_i32_const(&mut b, 1);
    b.push(0x6B);
    emit_local_tee(&mut b, 2);
    emit_i32_const(&mut b, 45); // '-'
    b.push(0x3A);
    b.push(0x00);
    b.push(0x00);
    b.push(0x0B);

    // iovec[0] = (pos, 64 - pos)
    emit_i32_const(&mut b, 0);
    emit_local_get(&mut b, 2);
    emit_i32_store(&mut b, 0);
    emit_i32_const(&mut b, 4);
    emit_i32_const(&mut b, 64);
    emit_local_get(&mut b, 2);
    b.push(0x6B);
    emit_i32_store(&mut b, 0);
    // fd_write(1, 0, 1, 80)
    emit_i32_const(&mut b, 1);
    emit_i32_const(&mut b, 0);
    emit_i32_const(&mut b, 1);
    emit_i32_const(&mut b, 80);
    b.push(0x10);
    encode_u32(&mut b, 0);
    b.push(0x1A);
    emit_i64_const(&mut b, 0);
    b.push(0x0B);
    b
}

fn build_start_body(main_fn_idx: u32) -> Vec<u8> {
    let mut b = Vec::new();
    b.push(0x00); // 0 locals
    b.push(0x10); // call __main
    encode_u32(&mut b, main_fn_idx);
    b.push(0x1A); // drop
    emit_i32_const(&mut b, 0);
    b.push(0x10); // call proc_exit(0)
    encode_u32(&mut b, 1);
    b.push(0x0B); // end
    b
}

fn encode_fn_type(out: &mut Vec<u8>, params: &[u8], results: &[u8]) {
    out.push(0x60);
    encode_u32(out, params.len() as u32);
    out.extend_from_slice(params);
    encode_u32(out, results.len() as u32);
    out.extend_from_slice(results);
}

fn append_section(out: &mut Vec<u8>, id: u8, payload: &[u8]) {
    out.push(id);
    encode_u32(out, payload.len() as u32);
    out.extend_from_slice(payload);
}

fn emit_body_bytes(out: &mut Vec<u8>, body: Vec<u8>) {
    encode_u32(out, body.len() as u32);
    out.extend_from_slice(&body);
}

fn encode_str(out: &mut Vec<u8>, s: &str) {
    encode_u32(out, s.len() as u32);
    out.extend_from_slice(s.as_bytes());
}

fn encode_u32(out: &mut Vec<u8>, mut val: u32) {
    loop {
        let mut byte = (val & 0x7F) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

fn encode_i32(out: &mut Vec<u8>, mut val: i32) {
    loop {
        let byte = (val & 0x7F) as u8;
        val >>= 7;
        let done = (val == 0 && (byte & 0x40) == 0) || (val == -1 && (byte & 0x40) != 0);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            break;
        }
    }
}

fn encode_i64(out: &mut Vec<u8>, mut val: i64) {
    loop {
        let byte = (val & 0x7F) as u8;
        val >>= 7;
        let done = (val == 0 && (byte & 0x40) == 0) || (val == -1 && (byte & 0x40) != 0);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            break;
        }
    }
}

fn emit_i32_const(out: &mut Vec<u8>, v: i32) {
    out.push(0x41);
    encode_i32(out, v);
}

fn emit_i64_const(out: &mut Vec<u8>, v: i64) {
    out.push(0x42);
    encode_i64(out, v);
}

fn emit_local_get(out: &mut Vec<u8>, idx: u32) {
    out.push(0x20);
    encode_u32(out, idx);
}

fn emit_local_set(out: &mut Vec<u8>, idx: u32) {
    out.push(0x21);
    encode_u32(out, idx);
}

fn emit_local_tee(out: &mut Vec<u8>, idx: u32) {
    out.push(0x22);
    encode_u32(out, idx);
}

fn emit_i32_store(out: &mut Vec<u8>, offset: u32) {
    out.push(0x36);
    encode_u32(out, 2); // align 4
    encode_u32(out, offset);
}
