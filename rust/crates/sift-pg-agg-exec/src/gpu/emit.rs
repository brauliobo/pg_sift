//! The program that the kernels of the device run for each row.
use crate::abi::misc::sift_agg_exact_float;
use crate::abi::vec::{SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128};
use crate::consts::{
    SIFT_VK_ACT_LOAD_COL, SIFT_VK_ACT_MASK_AND, SIFT_VK_ACT_WORDS, SIFT_VK_AK_COUNT_STAR, SIFT_VK_AK_MAX,
    SIFT_VK_AK_MAX_F, SIFT_VK_AK_MIN, SIFT_VK_AK_MIN_F, SIFT_VK_AK_SUM_F, SIFT_VK_GRANULE_ROWS, SIFT_VK_MAXAGGS,
    SIFT_VK_MAXKEYS, SIFT_VK_NONE8, SIFT_VK_T_F64, SIFT_VK_T_I64, SVF_EPOCH,
};
use crate::gpu::query::{DeviceCall, DeviceKey, Output, TopOrder};
use crate::vexpr::types::{
    CSiftVecOp, CSiftVexprProg, VEXPR_EXTRACT, VEXPR_FLAG_CONST_B, VEXPR_FLAG_DISTINCT, VEXPR_LOAD_COL,
    VEXPR_MASK_CONST, VEXPR_MASK_IN, VEXPR_SKIP_IF_EMPTY,
};
use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use sift_abi::pg::{
    BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};
use sift_gpu::emit_ops::{
    EMIT_OPERANDS as OPERANDS, EmitRename as Rename, GPU_EMIT_MAX_OPS as MAX_OPS, GPU_EMIT_MAX_REGS as MAX_REGS,
    GPU_EMIT_MAX_SLOTS as MAX_SLOTS, GPU_EMIT_POOL_WORDS as POOL_WORDS, SIFT_VK_ACT_ACT_AND, SIFT_VK_ACT_IN_SET,
    encode_vk_op, rename_field, svec_type_to_vk,
};
use sift_gpu::vk_consts::{SIFT_VK_AK_COUNT, SIFT_VK_AK_SUM_I, SiftVkAgg};
use sift_pg_col::f2::gpu_plan::{GpuColumn, GpuInList};
/// The program and where the job finds its values in it.
#[derive(Clone, Debug, Default)]
pub struct Program {
    pub ops: Vec<u32>,
    pub nops: u32,
    /// The values of the lists, sorted.
    pub pool: Vec<u32>,
    pub where_slot: u32,
    pub key_reg: Vec<u8>,
    pub aggs: Vec<SiftVkAgg>,
    /// For each call of the query its aggregate of the job; a `COUNT(DISTINCT)` has none.
    pub agg_of_call: Vec<Option<usize>>,
    /// The column that the `COUNT(DISTINCT)` calls count, and its register.
    pub distinct: Option<(usize, u8)>,
    pub sort: Option<Sort>,
}
#[derive(Copy, Clone, Debug)]
pub struct Sort {
    pub reg: u32,
    pub is_float: bool,
    pub order: TopOrder,
}
struct ProgramEmitter<'q> {
    columns: &'q [GpuColumn],
    out: Program,
    nregs: u32,
    nmasks: u32,
    col_reg: Vec<Option<u32>>,
    /// The first reason why the device cannot run the query.
    refused: Option<&'static str>,
}
impl ProgramEmitter<'_> {
    fn refuse(&mut self, why: &'static str) {
        self.refused.get_or_insert(why);
    }
    fn reg_new(&mut self) -> u32 {
        let reg = self.nregs;
        self.nregs += 1;
        if reg >= MAX_REGS {
            self.refuse("the program needs more registers than the device has");
        }
        reg.min(MAX_REGS - 1)
    }
    fn mask_new(&mut self) -> u32 {
        let mask = self.nmasks;
        self.nmasks += 1;
        if mask >= MAX_SLOTS {
            self.refuse("the program needs more masks than the device has");
        }
        mask.min(MAX_SLOTS - 1)
    }
    fn raw_op(
        &mut self,
        op: u32,
        [ty, type_to, flags]: [u32; 3],
        [dst, a, b, c]: [u32; 4],
        act: u32,
        [scale, aux]: [i32; 2],
        imm: i64,
    ) -> Option<usize> {
        let out = &mut self.out;
        let at = encode_vk_op(&mut out.ops, &mut out.nops, op, ty, type_to, flags, dst, a, b, c, act, scale, aux, imm);
        if at.is_none() {
            self.refuse("the program has more operations than the device runs");
        }
        at
    }
    fn mask_op(&mut self, op: u32, operands: [u32; 4]) -> Option<usize> {
        self.raw_op(op, [0; 3], operands, 0, [0; 2], 0)
    }
    fn column(&mut self, slot: usize) -> u32 {
        if let Some(reg) = self.col_reg[slot] {
            return reg;
        }
        let reg = self.reg_new();
        self.col_reg[slot] = Some(reg);
        let ty = if self.columns[slot].is_float() { SIFT_VK_T_F64 } else { SIFT_VK_T_I64 };
        self.raw_op(SIFT_VK_ACT_LOAD_COL, [ty, 0, 0], [reg, slot as u32, 0, 0], 0, [0; 2], 0);
        reg
    }
    fn type_of(&mut self, vec_type: u32) -> u32 {
        svec_type_to_vk(vec_type, SVEC_BOOL, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_F64).unwrap_or_else(|| {
            self.refuse(
                "an expression of a type the device does not compute (a numeric of more than 18 digits, a string)",
            );
            SIFT_VK_T_I64
        })
    }
    fn op(&mut self, op: &CSiftVecOp, names: &Rename) {
        let ty = u32::from(op.r#type);
        let Some(kinds) = OPERANDS.get(usize::from(op.op)).filter(|_| {
            ty != SVEC_DATUM && op.flags & VEXPR_FLAG_DISTINCT == 0 && (op.op != VEXPR_MASK_CONST || op.aux >= 0)
        }) else {
            return self.refuse("the expression operation has no device kernel");
        };
        let (vk_type, vk_type_to) = (self.type_of(ty), self.type_of(u32::from(op.type_to)));
        if self.refused.is_some() {
            return;
        }
        if op.op == VEXPR_EXTRACT && op.aux == SVF_EPOCH && ty != SVEC_I32 {
            return self.refuse(
                "the epoch of a timestamp past 294246 AD overflows the device kernel, which does not refuse it",
            );
        }
        let mut fields = [op.dst, op.a, op.b, op.c].map(u32::from);
        for (field, &kind) in fields.iter_mut().zip(*kinds) {
            *field = rename_field(kind, *field, names);
        }
        let known = usize::try_from(op.aux).is_ok_and(|slot| slot < self.columns.len());
        if op.op == VEXPR_MASK_IN || (op.op == VEXPR_LOAD_COL && !known) {
            return self.refuse("an input of the program is not a column of the plan");
        }
        if op.op == VEXPR_LOAD_COL {
            fields[1] = op.aux as u32;
        }
        let flags = match op.op {
            VEXPR_MASK_CONST => u32::from(op.aux != 0) | 2,
            _ => u32::from(op.flags & VEXPR_FLAG_CONST_B),
        };
        // SAFETY: every member of the union is 8 bytes of plain data, and the device takes the bits.
        let imm = unsafe { op.imm.imm_i64 };
        let act = rename_field(b'A', u32::from(op.act), names);
        self.raw_op(u32::from(op.op), [vk_type, vk_type_to, flags], fields, act, [i32::from(op.scale), op.aux], imm);
    }
    /// The register of the value of `prog`, or its mask, for the rows of the mask `act`.
    fn program(&mut self, prog: &CSiftVexprProg, act: u32) -> u32 {
        let names = Rename { roff: self.nregs, soff: self.nmasks - 1, act };
        let (regs, masks) = (u32::from(prog.n_regs), u32::from(prog.n_masks) - 1);
        if prog.wide || self.nregs + regs > MAX_REGS || self.nmasks + masks > MAX_SLOTS {
            self.refuse("the expressions need more registers or masks than the device has");
            return 0;
        }
        self.nregs += regs;
        self.nmasks += masks;
        for op in prog.ops[..usize::from(prog.n_ops)].iter().filter(|op| op.op != VEXPR_SKIP_IF_EMPTY) {
            if !op.zone.is_null() {
                self.refuse("an expression reads a timestamptz in the zone of the session");
            }
            self.op(op, &names);
        }
        rename_field(if prog.out_is_bool { b'S' } else { b'R' }, u32::from(prog.out), &names)
    }
    fn in_list(&mut self, list: &GpuInList) -> u32 {
        let reg = self.column(list.slot);
        let mask = self.mask_new();
        let at = self.mask_op(SIFT_VK_ACT_IN_SET, [mask, reg, 0, 0]);
        let base = self.out.pool.len();
        if list.values.is_empty() || base + 2 * list.values.len() > POOL_WORDS {
            self.refuse("an empty IN list, or one that does not fit the program");
            return mask;
        }
        let mut values = list.values.clone();
        values.sort_unstable();
        values.dedup();
        if let Some(at) = at {
            (self.out.ops[at + 6], self.out.ops[at + 7]) = (base as u32, values.len() as u32);
        }
        self.out.pool.extend(values.iter().flat_map(|&value| [value as u32, (value >> 32) as u32]));
        mask
    }
    /// The mask of the rows that pass; 0 when all do.
    fn filter(&mut self, program: Option<&CSiftVexprProg>, lists: &[GpuInList]) -> u32 {
        let mut passed = program.map_or(0, |program| self.program(program, 0));
        for list in lists {
            let listed = self.in_list(list);
            passed = if passed == 0 {
                listed
            } else {
                let both = self.mask_new();
                self.mask_op(SIFT_VK_ACT_MASK_AND, [both, passed, listed, 0]);
                both
            };
        }
        self.out.where_slot = if passed == 0 { u32::from(SIFT_VK_NONE8) } else { passed };
        passed
    }
    /// The register of an expression, and whether it holds floats.
    fn value(&mut self, prog: &CSiftVexprProg, act: u32) -> (u32, bool) {
        if prog.out_is_bool || prog.out_type == SVEC_NUM128 {
            self.refuse("an expression is a boolean or a numeric of more than 18 digits");
        }
        (self.program(prog, act), prog.out_type == SVEC_F64)
    }
    fn distinct(&mut self, call: &DeviceCall, slot: usize) {
        if call.filter.is_some() {
            self.refuse("a COUNT(DISTINCT) with a FILTER or of an expression");
        }
        if self.columns[slot].is_text() {
            self.refuse("a COUNT(DISTINCT) of a text");
        }
        let reg = self.column(slot);
        if self.columns[slot].is_float() {
            self.refuse("a COUNT(DISTINCT) of a float");
        }
        if self.out.distinct.is_some_and(|(known, _)| known != slot) {
            self.refuse("COUNT(DISTINCT) of more than one column");
        }
        self.out.distinct = Some((slot, reg as u8));
    }
    fn call(&mut self, call: &DeviceCall, passed: u32) {
        if let (SAGG_COUNT_DISTINCT, Some(slot)) = (call.kind, call.slot) {
            self.distinct(call, slot);
            self.out.agg_of_call.push(None);
            return;
        }
        let mut agg = SiftVkAgg { kind: 0, vreg: SIFT_VK_NONE8, freg: SIFT_VK_NONE8 };
        if let Some(filter) = &call.filter {
            let own = self.program(filter, passed);
            let both = self.mask_new();
            self.mask_op(SIFT_VK_ACT_ACT_AND, [both, passed, own, 0]);
            agg.freg = own as u8;
        }
        let mut is_float = false;
        if let Some(slot) = call.slot.filter(|_| call.kind != SAGG_COUNT_STAR) {
            if call.kind != SAGG_COUNT && self.columns[slot].is_text() {
                self.refuse("an aggregate of a text other than a COUNT");
            }
            is_float = self.columns[slot].is_float();
            agg.vreg = self.column(slot) as u8;
        }
        agg.kind = self.agg_kind(call.kind, is_float);
        self.out.agg_of_call.push(Some(self.out.aggs.len()));
        self.out.aggs.push(agg);
    }
    fn agg_kind(&mut self, kind: u32, is_float: bool) -> u8 {
        match (kind, is_float) {
            (SAGG_COUNT_STAR, _) => SIFT_VK_AK_COUNT_STAR,
            (SAGG_COUNT, _) => SIFT_VK_AK_COUNT,
            (SAGG_SUM | SAGG_AVG, false) => SIFT_VK_AK_SUM_I,
            (SAGG_SUM | SAGG_AVG, true) => {
                if sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed) {
                    self.refuse("a float sum with sift.agg_exact_float adds in the order of the CPU");
                }
                SIFT_VK_AK_SUM_F
            }
            (SAGG_MIN, false) => SIFT_VK_AK_MIN,
            (SAGG_MIN, true) => SIFT_VK_AK_MIN_F,
            (SAGG_MAX, false) => SIFT_VK_AK_MAX,
            (SAGG_MAX, true) => SIFT_VK_AK_MAX_F,
            _ => {
                self.refuse("an aggregate the device does not compute");
                0
            }
        }
    }
    fn key(&mut self, key: &DeviceKey, passed: u32) {
        let (reg, is_float) = match &key.program {
            Some(program) => self.value(program, passed),
            None => {
                let column = self.columns[key.slot];
                let numbered = match key.typid {
                    INT2OID | INT4OID | DATEOID | INT8OID | TIMESTAMPOID | TIMESTAMPTZOID | NUMERICOID | BOOLOID => {
                        true
                    }
                    TEXTOID | VARCHAROID => column.is_text(),
                    _ => false,
                };
                if !numbered {
                    self.refuse("a group key that is a string the parts do not code, a float or a numeric");
                }
                (self.column(key.slot), column.is_float())
            }
        };
        if is_float {
            self.refuse("a group key that is a float");
        }
        self.out.key_reg.push(reg as u8);
    }
}
/// Compiles `query` with `filter` in place of its own, or says why the device cannot run it.
/// The program for the rows that pass `filter` and are in `lists`.
pub fn emit(
    columns: &[GpuColumn],
    lists: &[GpuInList],
    filter: Option<&CSiftVexprProg>,
    output: &Output,
) -> Result<Program, &'static str> {
    let mut emitter = ProgramEmitter {
        columns,
        out: Program { ops: vec![0; MAX_OPS * SIFT_VK_ACT_WORDS], ..Program::default() },
        nregs: 0,
        nmasks: 1,
        col_reg: vec![None; columns.len()],
        refused: None,
    };
    match output {
        Output::Groups { keys, calls, has_sets, .. } => {
            if *has_sets || keys.len() > SIFT_VK_MAXKEYS || calls.len() > SIFT_VK_MAXAGGS || calls.is_empty() {
                return Err("grouping sets, or more keys or aggregates than the device holds");
            }
            let passed = emitter.filter(filter, lists);
            calls.iter().for_each(|call| emitter.call(call, passed));
            keys.iter().for_each(|key| emitter.key(key, passed));
        }
        Output::Top { sort, order } => {
            if order.rows == 0 || order.rows > SIFT_VK_GRANULE_ROWS * 8 {
                return Err("no sort expression, or a LIMIT the device does not keep");
            }
            let passed = emitter.filter(filter, lists);
            let (reg, is_float) = emitter.value(sort, passed);
            emitter.out.sort = Some(Sort { reg, is_float, order: *order });
        }
    }
    let ProgramEmitter { mut out, refused, .. } = emitter;
    out.ops.truncate(out.nops as usize * SIFT_VK_ACT_WORDS);
    refused.map_or(Ok(out), Err)
}
