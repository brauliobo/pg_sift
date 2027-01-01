//! Programs of the expression machine, as the kernels read them.
use sift_gpu::job::JobSpec;
use sift_gpu::vk_consts::*;
use sift_gpu::vk_types::SIFT_VK_ACT_WORDS;

pub mod op {
    pub const LOAD_COL: u32 = 0;
    pub const LOAD_CONST: u32 = 1;
    pub const LOAD_NULL: u32 = 2;
    pub const CAST: u32 = 3;
    pub const ADD: u32 = 4;
    pub const SUB: u32 = 5;
    pub const MUL: u32 = 6;
    pub const DIV: u32 = 7;
    pub const NEG: u32 = 8;
    pub const ABS: u32 = 9;
    pub const CMP: u32 = 10;
    pub const IS_NULL: u32 = 11;
    pub const MASK_AND: u32 = 12;
    pub const MASK_OR: u32 = 13;
    pub const MASK_NOT: u32 = 14;
    pub const MASK_COL: u32 = 15;
    pub const MASK_CONST: u32 = 16;
    pub const COPY: u32 = 18;
    pub const BLEND: u32 = 19;
    pub const ACT_COPY: u32 = 20;
    pub const ACT_AND: u32 = 21;
    pub const ACT_ANDN: u32 = 22;
    pub const ACT_NOTFALSE: u32 = 23;
    pub const ACT_NOTVALID: u32 = 24;
    pub const RESCALE: u32 = 26;
    pub const DATE_TRUNC: u32 = 27;
    pub const EXTRACT: u32 = 28;
    pub const MASK_BLEND: u32 = 29;
    pub const MASK_UNKNOWN: u32 = 30;
    pub const MASK_ISNULL: u32 = 31;
    pub const ACT_UNKNOWN: u32 = 32;
    pub const IN_SET: u32 = 40;
}
pub const I32: u32 = 0;
pub const I64: u32 = 1;
pub const NUM: u32 = 2;
pub const F64: u32 = 3;
pub const EQ: u32 = 0;
pub const NE: u32 = 1;
pub const LT: u32 = 2;
pub const GE: u32 = 5;
pub const GT: u32 = 4;
/// The errors of a program.
pub const INT4: u32 = 1;
pub const INT8: u32 = 2;
pub const DIVISION_BY_ZERO: u32 = 3;
pub const FLOAT_OVERFLOW: u32 = 4;
pub const FLOAT_UNDERFLOW: u32 = 5;
pub const KEY_RANGE: u32 = 7;
pub const TIMESTAMP_RANGE: u32 = 8;
pub const DATE_RANGE: u32 = 9;
/// No register of a value, or no mask.
pub const NONE: u8 = 255;

/// One operation; what a field means depends on it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Op {
    pub op: u32,
    pub ty: u32,
    pub to_ty: u32,
    pub flags: u32,
    pub dst: u32,
    pub a: u32,
    pub b: u32,
    pub c: u32,
    /// The mask of the rows on which an error counts.
    pub act: u32,
    pub scale: i32,
    pub aux: i32,
    pub imm: i64,
}
pub const fn load(dst: u32, column: usize, ty: u32) -> Op {
    Op { op: op::LOAD_COL, ty, dst, a: column as u32, ..ZERO }
}
const ZERO: Op = Op { op: 0, ty: 0, to_ty: 0, flags: 0, dst: 0, a: 0, b: 0, c: 0, act: 0, scale: 0, aux: 0, imm: 0 };
pub const fn constant(dst: u32, imm: i64) -> Op {
    Op { op: op::LOAD_CONST, dst, imm, ..ZERO }
}
pub const fn unary(op: u32, ty: u32, dst: u32, a: u32) -> Op {
    Op { op, ty, dst, a, ..ZERO }
}
pub const fn binary(op: u32, ty: u32, dst: u32, a: u32, b: u32) -> Op {
    Op { op, ty, dst, a, b, ..ZERO }
}
pub const fn with_constant(op: u32, ty: u32, dst: u32, a: u32, imm: i64) -> Op {
    Op { op, ty, flags: 1, dst, a, imm, ..ZERO }
}
pub const fn compare(ty: u32, slot: u32, a: u32, b: u32, how: u32) -> Op {
    Op { aux: how as i32, ..binary(op::CMP, ty, slot, a, b) }
}
pub const fn compare_constant(ty: u32, slot: u32, a: u32, imm: i64, how: u32) -> Op {
    Op { aux: how as i32, ..with_constant(op::CMP, ty, slot, a, imm) }
}
pub const fn mask(op: u32, dst: u32, a: u32, b: u32) -> Op {
    Op { op, dst, a, b, ..ZERO }
}

/// A job without its data.
#[derive(Clone, Debug, Default)]
pub struct Case {
    pub spec: JobSpec,
    pub ops: Vec<u32>,
    pub pool: Vec<u32>,
}
impl Case {
    pub fn new(mode: u32, columns: usize, ops: &[Op]) -> Self {
        let spec = JobSpec { mode, ncols: columns as u32, where_slot: NONE.into(), ..JobSpec::default() };
        let mut case = Self { spec, ..Self::default() };
        ops.iter().for_each(|op| case.push(*op));
        case
    }
    pub fn push(&mut self, op: Op) {
        self.ops.extend([
            op.op | op.ty << 8 | op.to_ty << 16 | op.flags << 24,
            op.dst | op.a << 8 | op.b << 16 | op.c << 24,
            op.act | (op.scale as u32 & 0xFFFF) << 8,
            op.aux as u32,
            op.imm as u32,
            (op.imm >> 32) as u32,
            0,
            0,
        ]);
    }
    /// Whether register `a` is one of `values`: a bitmap when they are close to each other, else a sorted list.
    pub fn push_in_set(&mut self, slot: u32, a: u32, values: &[i64]) {
        let mut values = values.to_vec();
        values.sort_unstable();
        values.dedup();
        let (low, high) = (values[0], values[values.len() - 1]);
        let is_near = high - low < 4096;
        self.push(Op { flags: is_near.into(), imm: if is_near { low } else { 0 }, ..unary(op::IN_SET, 0, slot, a) });
        let words = if is_near {
            let mut words = vec![0; (high - low) as usize / 32 + 1];
            values.iter().map(|value| (value - low) as usize).for_each(|bit| words[bit / 32] |= 1 << (bit % 32));
            words
        } else {
            values.iter().flat_map(|&value| [value as u32, (value >> 32) as u32]).collect()
        };
        let items = if is_near { words.len() } else { values.len() };
        let at = self.ops.len() - 2;
        self.ops[at..].copy_from_slice(&[self.pool.len() as u32, items as u32]);
        self.pool.extend(words);
    }
    pub fn filter(mut self, slot: u32) -> Self {
        self.spec.where_slot = slot;
        self
    }
    /// Groups by these registers.
    pub fn keys(mut self, registers: &[u8]) -> Self {
        self.spec.nkeys = registers.len() as u32;
        self.spec.key_reg[..registers.len()].copy_from_slice(registers);
        self
    }
    /// The least value and the values of each key of a dense job, one more for NULL.
    pub fn dense(mut self, keys: &[(i64, u32)]) -> Self {
        for (at, &(low, span)) in keys.iter().enumerate() {
            (self.spec.dense_kmin[at], self.spec.dense_span[at]) = (low, span);
        }
        self
    }
    pub fn groups(mut self, estimate: u64) -> Self {
        self.spec.est_groups = estimate;
        self
    }
    /// Aggregates `register`, over the rows of the mask `filter`.
    pub fn agg(mut self, kind: u8, register: u8, filter: u8) -> Self {
        self.spec.agg[self.spec.naggs as usize] = SiftVkAgg { kind, vreg: register, freg: filter };
        self.spec.naggs += 1;
        self
    }
    pub fn count_rows(self) -> Self {
        self.agg(SIFT_VK_AK_COUNT_STAR, NONE, NONE)
    }
    pub fn aggs(self, kinds: &[(u8, u8)]) -> Self {
        kinds.iter().fold(self, |case, &(kind, register)| case.agg(kind, register, NONE))
    }
    /// The rows, and the sum and the bounds of `register`.
    pub fn summary(self, register: u8, is_float: bool) -> Self {
        self.summary_where(register, is_float, NONE)
    }
    pub fn summary_where(self, register: u8, is_float: bool, filter: u8) -> Self {
        let kinds = if is_float {
            [SIFT_VK_AK_SUM_F, SIFT_VK_AK_MIN_F, SIFT_VK_AK_MAX_F]
        } else {
            [SIFT_VK_AK_SUM_I, SIFT_VK_AK_MIN, SIFT_VK_AK_MAX]
        };
        kinds.iter().fold(self.count_rows(), |case, &kind| case.agg(kind, register, filter))
    }
    pub fn op(&self, at: usize) -> [u32; SIFT_VK_ACT_WORDS] {
        self.ops.as_chunks().0[at]
    }
    pub fn op_count(&self) -> usize {
        self.ops.len() / SIFT_VK_ACT_WORDS
    }
}
