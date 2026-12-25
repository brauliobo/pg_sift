//! Live C-ABI exports for `src/agg/gpu/emit.h`, replacing `src/agg/gpu/emit.c` (428 LOC).
//!
//! Pure Vulkan compute bytecode emitter (`sift_gpu_emit_init`, `sift_gpu_emit_agg`,
//! `sift_gpu_emit_topn`) with zero PG callbacks.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;
use sift_abi::agg::{
    SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM,
    SIFT_CELL_F8, SIFT_CELL_STR,
};
use sift_abi::pg::{
    BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
    VARCHAROID,
};

use crate::agg_exec_f2_ffi::{
    SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128,
};
use crate::agg1_exec_ffi::abi::CSiftAggSpec;
use crate::c_host::sift_host_limit_get;

use super::vexpr_types::{
    CSiftVecOp, CSiftVexprProg, SIFT_VEXPR_MAX_MASKS, VOP_EXTRACT, VOP_FLAG_CONST_B,
    VOP_FLAG_DISTINCT, VOP_LOAD_COL, VOP_LOAD_CONST, VOP_MASK_CONST, VOP_MASK_IN, VOP_MOD,
    VOP_SKIP_IF_EMPTY,
};

const MAX_OPS: usize = 64;
const MAX_REGS: u32 = 16;
const MAX_SLOTS: u32 = 32;
const POOL_WORDS: usize = 16_384;
const SIFT_VK_OP_WORDS: usize = 8;
const SIFT_VK_MAXCOLS: usize = 16;
const SIFT_VK_MAXKEYS: usize = 8;
const SIFT_VK_MAXAGGS: usize = 16;
const SIFT_VK_GRANULE_ROWS: u32 = 8192;
const SIFT_VK_NONE8: u8 = 255;

const SIFT_VK_OP_LOAD_COL: u32 = 0;
const SIFT_VK_OP_MASK_AND: u32 = 12;
const SIFT_VK_OP_MASK_NOT: u32 = 14;
const SIFT_VK_OP_ACT_AND: u32 = 21;
const SIFT_VK_OP_IN_SET: u32 = 40;

const SIFT_VK_T_I32: u32 = 0;
const SIFT_VK_T_I64: u32 = 1;
const SIFT_VK_T_NUM: u32 = 2;
const SIFT_VK_T_F64: u32 = 3;

const SIFT_VK_AK_COUNT_STAR: u8 = 0;
const SIFT_VK_AK_COUNT: u8 = 1;
const SIFT_VK_AK_SUM_I: u8 = 2;
const SIFT_VK_AK_SUM_F: u8 = 3;
const SIFT_VK_AK_MIN: u8 = 4;
const SIFT_VK_AK_MAX: u8 = 5;
const SIFT_VK_AK_MIN_F: u8 = 6;
const SIFT_VK_AK_MAX_F: u8 = 7;

const SIFT_CHINT_AUTO: u8 = 0;
const SVF_EPOCH: i32 = 9;

// Standard PG built-in type OIDs for `sift_agg_class`.

unsafe extern "C" {
    static sift_agg_exact_float: bool;
}

/// C-ABI mirror of `SiftGpuEmit` (`src/agg/gpu/emit.h`, size 67776).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftGpuEmit {
    pub ops: [u32; MAX_OPS * SIFT_VK_OP_WORDS],
    pub nops: u32,
    pub pool: [u32; POOL_WORDS],
    pub npool: u32,
    pub nregs: u32,
    pub nmasks: u32,
    pub col_reg: [c_int; SIFT_VK_MAXCOLS],
    pub key_slot: [c_int; SIFT_VK_MAXKEYS],
    pub amap: [c_int; SIFT_VK_MAXAGGS],
    pub dist_slot: c_int,
    pub dist_reg: c_int,
    pub why: *const c_char,
}

/// C-ABI mirror of `SiftGpuIn` (`src/agg/gpu/scan.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CSiftGpuIn {
    col: c_int,
    negate: bool,
    n: u32,
    vals: *const i64,
}

/// C-ABI mirror of `SiftVkAgg` (`src/agg/vk/vk.h`, size 3).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CSiftVkAgg {
    kind: u8,
    vreg: u8,
    freg: u8,
}

/// C-ABI mirror of `SiftStoreSchema` (`src/core/store/ops.h`, size 64).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CSiftStoreSchema {
    _pad0: [u8; 24],
    att_first: *const i32,
    att_nleaves: *const i32,
    att_opfamily: *const u32,
    leaf_kinds: *const u32,
    leaf_hints: *const u8,
}

/// C-ABI mirror of `SiftGpuQuery` (`src/agg/gpu/scan.h`, size 736).
#[repr(C)]
struct CSiftGpuQuery {
    _pad0: [u8; 24],
    sch: CSiftStoreSchema,
    _pad1: [u8; 16],
    spec: *const CSiftAggSpec,
    ncols: i32,
    leaf: [i32; SIFT_VK_MAXCOLS],
    mask_col: [i8; SIFT_VEXPR_MAX_MASKS],
    _pad2: [u8; 4],
    r#where: *const CSiftVexprProg,
    nin: i32,
    _pad3: u32,
    r#in: *const CSiftGpuIn,
    _pad4: [u8; 136],
    key: [*const CSiftVexprProg; SIFT_VK_MAXKEYS],
    arg: [*const CSiftVexprProg; SIFT_VK_MAXAGGS],
    filter: [*const CSiftVexprProg; SIFT_VK_MAXAGGS],
    sort: *const CSiftVexprProg,
    _pad5: [u8; 48],
}

/// C-ABI mirror of `SiftVkJob` (`src/agg/vk/vk.h`, size 296).
#[repr(C)]
struct CSiftVkJob {
    mode: u32,
    ncols: u32,
    ngran: u32,
    _pad0: u32,
    gran: *const c_void,
    nops: u32,
    _pad1: u32,
    ops: *const u32,
    npool: u32,
    _pad2: u32,
    pool: *const u32,
    where_slot: u32,
    nkeys: u32,
    key_reg: [u8; SIFT_VK_MAXKEYS],
    naggs: u32,
    agg: [CSiftVkAgg; SIFT_VK_MAXAGGS],
    _pad3: [u8; 72],
    topn_k: u32,
    topn_desc: bool,
    topn_nulls: bool,
    sort_float: bool,
    _pad4: u8,
    sort_reg: u32,
    _pad5: [u8; 88],
}

#[inline]
fn query_slot(q: &CSiftGpuQuery, attno: i32) -> i32 {
    // SAFETY: `attno` is a valid attribute index into `q.sch.att_first`.
    let leaf = unsafe { *q.sch.att_first.add(attno as usize) };
    for c in 0..q.ncols {
        if q.leaf[c as usize] == leaf {
            return c;
        }
    }
    -1
}

#[inline]
fn col_is_float(q: &CSiftGpuQuery, slot: i32) -> bool {
    let leaf = q.leaf[slot as usize] as usize;
    // SAFETY: `leaf` is a valid leaf index into `q.sch.leaf_kinds`.
    unsafe { *q.sch.leaf_kinds.add(leaf) == SIFT_CELL_F8 }
}

#[inline]
fn slot_is_text(q: &CSiftGpuQuery, slot: i32) -> bool {
    if slot < 0 {
        return false;
    }
    let leaf = q.leaf[slot as usize] as usize;
    // SAFETY: `leaf` is a valid leaf index.
    unsafe {
        *q.sch.leaf_kinds.add(leaf) == SIFT_CELL_STR
            && *q.sch.leaf_hints.add(leaf) == SIFT_CHINT_AUTO
    }
}

#[inline]
fn fail(b: &mut CSiftGpuEmit, msg: &'static CStr) {
    if b.why.is_null() {
        b.why = msg.as_ptr();
    }
}

#[inline]
fn reg_new(b: &mut CSiftGpuEmit) -> u32 {
    let r = b.nregs;
    b.nregs += 1;
    if r >= MAX_REGS {
        fail(b, c"the program needs more registers than the device has");
    }
    r.min(MAX_REGS - 1)
}

#[inline]
fn slot_new(b: &mut CSiftGpuEmit) -> u32 {
    let s = b.nmasks;
    b.nmasks += 1;
    if s >= MAX_SLOTS {
        fail(b, c"the program needs more masks than the device has");
    }
    s.min(MAX_SLOTS - 1)
}

#[allow(clippy::too_many_arguments)]
fn raw_op(
    b: &mut CSiftGpuEmit,
    op: u32,
    ty: u32,
    tt: u32,
    fl: u32,
    dst: u32,
    a: u32,
    bb: u32,
    c: u32,
    act: u32,
    scale: i32,
    aux: i32,
    imm: i64,
) -> Option<usize> {
    if (b.nops as usize) >= MAX_OPS {
        fail(b, c"the program has more operations than the device runs");
        return None;
    }
    let idx = (b.nops as usize) * SIFT_VK_OP_WORDS;
    b.nops += 1;
    b.ops[idx] = op | (ty << 8) | (tt << 16) | (fl << 24);
    b.ops[idx + 1] = dst | (a << 8) | (bb << 16) | (c << 24);
    b.ops[idx + 2] = act | (((scale as u32) & 0xFFFF) << 8);
    b.ops[idx + 3] = aux as u32;
    b.ops[idx + 4] = imm as u64 as u32;
    b.ops[idx + 5] = ((imm as u64) >> 32) as u32;
    b.ops[idx + 6] = 0;
    b.ops[idx + 7] = 0;
    Some(idx)
}

fn col_reg(b: &mut CSiftGpuEmit, q: &CSiftGpuQuery, slot: i32) -> u32 {
    if slot < 0 || slot >= q.ncols {
        fail(
            b,
            c"a column of the query is not among those the device reads",
        );
        return 0;
    }
    let su = slot as usize;
    if b.col_reg[su] < 0 {
        let r = reg_new(b);
        b.col_reg[su] = r as c_int;
        let ty = if col_is_float(q, slot) {
            SIFT_VK_T_F64
        } else {
            SIFT_VK_T_I64
        };
        raw_op(
            b,
            SIFT_VK_OP_LOAD_COL,
            ty,
            0,
            0,
            r,
            slot as u32,
            0,
            0,
            0,
            0,
            0,
            0,
        );
    }
    b.col_reg[su] as u32
}

fn type_of(b: &mut CSiftGpuEmit, t: u32) -> u32 {
    match t {
        SVEC_BOOL | SVEC_I32 => SIFT_VK_T_I32,
        SVEC_I64 => SIFT_VK_T_I64,
        SVEC_NUM64 => SIFT_VK_T_NUM,
        SVEC_F64 => SIFT_VK_T_F64,
        _ => {
            fail(
                b,
                c"an expression of a type the device does not compute (a numeric of more than 18 digits, a string)",
            );
            SIFT_VK_T_I64
        }
    }
}

const OPERANDS: [&[u8; 4]; VOP_MOD as usize] = [
    b"RC--", b"R---", b"R---", b"RR--", b"RRR-", b"RRR-", b"RRR-", b"RRR-", b"RR--", b"RR--",
    b"SRR-", b"SR--", b"SSS-", b"SSS-", b"SS--", b"SC--", b"S---", b"R---", b"RR--", b"RR-S",
    b"SA--", b"SAS-", b"SAS-", b"SAS-", b"SAR-", b"A---", b"RR--", b"RR--", b"RR--", b"SS-S",
    b"S---", b"SS--", b"SAS-",
];

#[derive(Copy, Clone)]
struct Rename {
    roff: u32,
    soff: u32,
    act: u32,
}

#[inline]
const fn rename_field(kind: u8, v: u32, m: &Rename) -> u32 {
    match kind {
        b'R' => m.roff + v,
        b'S' => {
            if v == 0 {
                0
            } else {
                m.soff + v
            }
        }
        b'A' => {
            if v == 0 {
                m.act
            } else {
                m.soff + v
            }
        }
        _ => v,
    }
}

fn emit_op(b: &mut CSiftGpuEmit, q: &CSiftGpuQuery, o: &CSiftVecOp, m: &Rename) {
    let mut f = [
        u32::from(o.dst),
        u32::from(o.a),
        u32::from(o.b),
        u32::from(o.c),
    ];
    let mut fl = u32::from(o.flags & VOP_FLAG_CONST_B);
    let ty_raw = u32::from(o.r#type);
    if usize::from(o.op) >= OPERANDS.len()
        || ty_raw == SVEC_DATUM
        || (o.flags & VOP_FLAG_DISTINCT) != 0
        || (o.op == VOP_MASK_CONST && o.aux < 0)
    {
        fail(b, c"the expression operation has no device kernel");
        return;
    }
    let ty = type_of(b, ty_raw);
    let tt = type_of(b, u32::from(o.type_to));
    if !b.why.is_null() {
        return;
    }
    if o.op == VOP_EXTRACT && o.aux == SVF_EPOCH && ty_raw != SVEC_I32 {
        fail(b, c"the epoch of a timestamp past 294246 AD overflows the device kernel, which does not refuse it");
        return;
    }
    let spec = OPERANDS[usize::from(o.op)];
    for i in 0..4 {
        f[i] = rename_field(spec[i], f[i], m);
    }
    if o.op == VOP_LOAD_COL || o.op == VOP_MASK_IN {
        let lim = if o.op == VOP_LOAD_COL {
            q.ncols
        } else {
            // SAFETY: queries optional `vexpr_masks` limit.
            unsafe {
                sift_host_limit_get(c"vexpr_masks".as_ptr(), SIFT_VEXPR_MAX_MASKS as i64) as i32
            }
        };
        if o.aux < 0 || o.aux >= lim {
            fail(b, c"an input of the program is not a column of the plan");
            return;
        }
        f[1] = if o.op == VOP_LOAD_COL {
            o.aux as u32
        } else {
            i32::from(q.mask_col[o.aux as usize]) as u32
        };
    }
    if o.op == VOP_MASK_CONST {
        fl = (if o.aux != 0 { 1 } else { 0 }) | 2;
    }
    let real = ty_raw == SVEC_F64 && (o.op == VOP_LOAD_CONST || fl != 0);
    let imm = if real {
        // SAFETY: reads `imm_f64` bits for float8 constant.
        unsafe { o.imm.imm_f64 }.to_bits() as i64
    } else {
        // SAFETY: reads `imm_i64` for non-float constant.
        unsafe { o.imm.imm_i64 }
    };
    raw_op(
        b,
        u32::from(o.op),
        ty,
        tt,
        fl,
        f[0],
        f[1],
        f[2],
        f[3],
        rename_field(b'A', u32::from(o.act), m),
        i32::from(o.scale),
        o.aux,
        imm,
    );
}

fn emit_prog(b: &mut CSiftGpuEmit, q: &CSiftGpuQuery, p: &CSiftVexprProg, act: u32) -> u32 {
    let m = Rename {
        roff: b.nregs,
        soff: b.nmasks - 1,
        act,
    };
    if p.wide
        || b.nregs + u32::from(p.n_regs) > MAX_REGS
        || b.nmasks + u32::from(p.n_masks) - 1 > MAX_SLOTS
    {
        fail(
            b,
            c"the expressions need more registers or masks than the device has",
        );
        return 0;
    }
    b.nregs += u32::from(p.n_regs);
    b.nmasks += u32::from(p.n_masks) - 1;
    for i in 0..p.n_ops as usize {
        let o = &p.ops[i];
        if o.op == VOP_SKIP_IF_EMPTY {
            continue;
        }
        if !o.zone.is_null() {
            fail(
                b,
                c"an expression reads a timestamptz in the zone of the session",
            );
        }
        emit_op(b, q, o, &m);
    }
    rename_field(
        if p.out_is_bool { b'S' } else { b'R' },
        u32::from(p.out),
        &m,
    )
}

unsafe fn emit_in(b: &mut CSiftGpuEmit, q: &CSiftGpuQuery, inp: &CSiftGpuIn) -> u32 {
    let r = col_reg(b, q, inp.col);
    let slot = slot_new(b);
    let op_idx = raw_op(b, SIFT_VK_OP_IN_SET, 0, 0, 0, slot, r, 0, 0, 0, 0, 0, 0);
    if inp.n == 0 || u64::from(b.npool) + 2 * u64::from(inp.n) > POOL_WORDS as u64 {
        fail(b, c"an empty IN list, or one that does not fit the program");
    } else {
        // SAFETY: `inp.vals` has `inp.n` readable `i64`s.
        let mut s = unsafe { slice::from_raw_parts(inp.vals, inp.n as usize) }.to_vec();
        s.sort_unstable();
        s.dedup();
        let base = b.npool as usize;
        for (m, &val) in s.iter().enumerate() {
            b.pool[base + 2 * m] = val as u64 as u32;
            b.pool[base + 2 * m + 1] = ((val as u64) >> 32) as u32;
        }
        if let Some(idx) = op_idx {
            b.ops[idx + 6] = b.npool;
            b.ops[idx + 7] = s.len() as u32;
        }
        b.npool += (2 * s.len()) as u32;
    }
    if !inp.negate {
        return slot;
    }
    let neg_s = slot_new(b);
    raw_op(
        b,
        SIFT_VK_OP_MASK_NOT,
        0,
        0,
        0,
        neg_s,
        slot,
        0,
        0,
        0,
        0,
        0,
        0,
    );
    neg_s
}

unsafe fn emit_where(b: &mut CSiftGpuEmit, q: &CSiftGpuQuery) -> u8 {
    let mut w = 0u32;
    if !q.r#where.is_null() {
        // SAFETY: `q.where` is non-null and valid.
        w = emit_prog(b, q, unsafe { &*q.r#where }, 0);
    }
    for i in 0..q.nin.max(0) as usize {
        // SAFETY: `q.in[i]` is valid.
        let s = unsafe { emit_in(b, q, &*q.r#in.add(i)) };
        let both = if w == 0 { s } else { slot_new(b) };
        if w != 0 {
            raw_op(b, SIFT_VK_OP_MASK_AND, 0, 0, 0, both, w, s, 0, 0, 0, 0, 0);
        }
        w = both;
    }
    if w == 0 { SIFT_VK_NONE8 } else { w as u8 }
}

unsafe fn emit_value(
    b: &mut CSiftGpuEmit,
    q: &CSiftGpuQuery,
    p: *const CSiftVexprProg,
    attno: i32,
    act: u32,
    is_float: &mut bool,
) -> u32 {
    if p.is_null() {
        let slot = query_slot(q, attno);
        *is_float = slot >= 0 && col_is_float(q, slot);
        return col_reg(b, q, slot);
    }
    // SAFETY: `p` is valid.
    let prog = unsafe { &*p };
    if prog.out_is_bool || prog.out_type == SVEC_NUM128 {
        fail(
            b,
            c"an expression is a boolean or a numeric of more than 18 digits",
        );
    }
    *is_float = prog.out_type == SVEC_F64;
    emit_prog(b, q, prog, act)
}

fn agg_kind_of(b: &mut CSiftGpuEmit, kind: u32, is_float: bool) -> u8 {
    match kind {
        SAGG_COUNT_STAR => SIFT_VK_AK_COUNT_STAR,
        SAGG_COUNT => SIFT_VK_AK_COUNT,
        SAGG_SUM | SAGG_AVG => {
            // SAFETY: reads PG GUC boolean `sift_agg_exact_float`.
            if is_float && unsafe { sift_agg_exact_float } {
                fail(
                    b,
                    c"a float sum with sift.agg_exact_float adds in the order of the CPU",
                );
            }
            if is_float {
                SIFT_VK_AK_SUM_F
            } else {
                SIFT_VK_AK_SUM_I
            }
        }
        SAGG_MIN => {
            if is_float {
                SIFT_VK_AK_MIN_F
            } else {
                SIFT_VK_AK_MIN
            }
        }
        SAGG_MAX => {
            if is_float {
                SIFT_VK_AK_MAX_F
            } else {
                SIFT_VK_AK_MAX
            }
        }
        _ => {
            fail(b, c"an aggregate the device does not compute");
            0
        }
    }
}

/// Initializes a `SiftGpuEmit` builder (`sift_gpu_emit_init`).
///
/// # Safety
/// `e` must be a valid writable `CSiftGpuEmit` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_emit_init(e: *mut CSiftGpuEmit) {
    // SAFETY: zeroes `e` and sets sentinel defaults.
    unsafe {
        ptr::write_bytes(e, 0, 1);
        let b = &mut *e;
        b.nmasks = 1;
        b.dist_slot = -1;
        b.dist_reg = -1;
        b.col_reg.fill(-1);
    }
}

/// Emits Vulkan aggregate job program (`sift_gpu_emit_agg`).
///
/// # Safety
/// `e`, `q_raw`, and `job_raw` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_emit_agg(
    e: *mut CSiftGpuEmit,
    q_raw: *const c_void,
    job_raw: *mut c_void,
) -> *const c_char {
    // SAFETY: `e`, `q_raw`, `job_raw`, and `q.spec` are valid pointers.
    let (b, q, job, spec) = unsafe {
        let q = &*q_raw.cast::<CSiftGpuQuery>();
        (&mut *e, q, &mut *job_raw.cast::<CSiftVkJob>(), &*q.spec)
    };
    let (nkeys, naggs, nsets) = (spec.nkeys, spec.naggs, spec.nsets);
    if nsets > 0 || nkeys > SIFT_VK_MAXKEYS as i32 || naggs > SIFT_VK_MAXAGGS as i32 || naggs == 0 {
        return c"grouping sets, or more keys or aggregates than the device holds".as_ptr();
    }
    // SAFETY: emits WHERE + IN clauses.
    let where_slot = unsafe { emit_where(b, q) };
    job.where_slot = u32::from(where_slot);
    let act0 = if where_slot == SIFT_VK_NONE8 {
        0
    } else {
        u32::from(where_slot)
    };

    let mut na = 0u32;
    for a in 0..naggs as usize {
        // SAFETY: `spec.agg` covers `naggs` entries.
        let call = unsafe { &*spec.agg.add(a) };
        let (kind, attno) = (call.kind, call.arg.attno);
        let (arg_p, filt_p) = (q.arg[a], q.filter[a]);
        if kind == SAGG_COUNT_DISTINCT {
            b.amap[a] = -1;
            let slot = query_slot(q, attno);
            if !filt_p.is_null() || !arg_p.is_null() {
                fail(b, c"a COUNT(DISTINCT) with a FILTER or of an expression");
            }
            if slot_is_text(q, slot) {
                fail(b, c"a COUNT(DISTINCT) of a text");
            }
            let mut is_f = false;
            // SAFETY: emits plain column register for COUNT(DISTINCT).
            let reg = unsafe { emit_value(b, q, ptr::null(), attno, act0, &mut is_f) };
            if is_f {
                fail(b, c"a COUNT(DISTINCT) of a float");
            }
            if b.dist_slot >= 0 && b.dist_slot != slot {
                fail(b, c"COUNT(DISTINCT) of more than one column");
            }
            b.dist_slot = slot;
            b.dist_reg = reg as c_int;
            continue;
        }
        b.amap[a] = na as c_int;
        let mut va = CSiftVkAgg {
            kind: 0,
            vreg: SIFT_VK_NONE8,
            freg: SIFT_VK_NONE8,
        };
        let mut act = act0;
        let mut is_f = false;
        if !filt_p.is_null() {
            // SAFETY: `filt_p` is valid.
            let fs = emit_prog(b, q, unsafe { &*filt_p }, act0);
            act = slot_new(b);
            raw_op(b, SIFT_VK_OP_ACT_AND, 0, 0, 0, act, act0, fs, 0, 0, 0, 0, 0);
            va.freg = fs as u8;
        }
        if kind != SAGG_COUNT_STAR {
            if kind != SAGG_COUNT && slot_is_text(q, query_slot(q, attno)) {
                fail(b, c"an aggregate of a text other than a COUNT");
            }
            // SAFETY: emits aggregate argument register.
            va.vreg = unsafe { emit_value(b, q, arg_p, attno, act, &mut is_f) } as u8;
        }
        va.kind = agg_kind_of(b, kind, is_f);
        job.agg[na as usize] = va;
        na += 1;
    }
    job.naggs = na;

    for i in 0..nkeys as usize {
        // SAFETY: `spec.key` covers `nkeys` entries.
        let col = unsafe { &*spec.key.add(i) };
        let (attno, typid, kp) = (col.attno, col.typid, q.key[i]);
        let slot = if kp.is_null() {
            query_slot(q, attno)
        } else {
            -1
        };
        b.key_slot[i] = slot;
        let ok_type = matches!(
            typid,
            INT2OID
                | INT4OID
                | DATEOID
                | INT8OID
                | TIMESTAMPOID
                | TIMESTAMPTZOID
                | NUMERICOID
                | BOOLOID
        ) || (matches!(typid, TEXTOID | VARCHAROID) && slot_is_text(q, slot));
        if kp.is_null() && !ok_type {
            fail(
                b,
                c"a group key that is a string the parts do not code, a float or a numeric",
            );
        }
        let mut is_f = false;
        // SAFETY: emits group key register.
        let reg = unsafe { emit_value(b, q, kp, attno, act0, &mut is_f) };
        if is_f {
            fail(b, c"a group key that is a float");
        }
        job.key_reg[i] = reg as u8;
    }

    job.nkeys = nkeys as u32;
    job.ncols = q.ncols as u32;
    job.nops = b.nops;
    job.ops = b.ops.as_ptr();
    job.npool = b.npool;
    job.pool = b.pool.as_ptr();
    b.why
}

/// Emits Vulkan Top-N job program (`sift_gpu_emit_topn`).
///
/// # Safety
/// `e`, `q_raw`, and `job_raw` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_emit_topn(
    e: *mut CSiftGpuEmit,
    q_raw: *const c_void,
    job_raw: *mut c_void,
    k: u32,
    desc: bool,
    nulls_first: bool,
) -> *const c_char {
    // SAFETY: `e`, `q_raw`, and `job_raw` are valid pointers.
    let (b, q, job) = unsafe {
        (
            &mut *e,
            &*q_raw.cast::<CSiftGpuQuery>(),
            &mut *job_raw.cast::<CSiftVkJob>(),
        )
    };
    let sort_p = q.sort;
    if sort_p.is_null() || k == 0 || k > SIFT_VK_GRANULE_ROWS * 8 {
        return c"no sort expression, or a LIMIT the device does not keep".as_ptr();
    }
    // SAFETY: emits WHERE + IN clauses.
    let where_slot = unsafe { emit_where(b, q) };
    let act = if where_slot == SIFT_VK_NONE8 {
        0
    } else {
        u32::from(where_slot)
    };
    let mut is_f = false;
    // SAFETY: emits sort expression register.
    let sort_reg = unsafe { emit_value(b, q, sort_p, 0, act, &mut is_f) };
    job.where_slot = u32::from(where_slot);
    job.sort_reg = sort_reg;
    job.sort_float = is_f;
    job.topn_k = k;
    job.topn_desc = desc;
    job.topn_nulls = nulls_first;
    job.ncols = q.ncols as u32;
    job.nops = b.nops;
    job.ops = b.ops.as_ptr();
    job.npool = b.npool;
    job.pool = b.pool.as_ptr();
    b.why
}

const _: () = {
    assert!(size_of::<CSiftGpuEmit>() == 67776);
    assert!(offset_of!(CSiftGpuEmit, nops) == 2048);
    assert!(offset_of!(CSiftGpuEmit, pool) == 2052);
    assert!(offset_of!(CSiftGpuEmit, why) == 67768);
    assert!(size_of::<CSiftGpuIn>() == 24);
    assert!(size_of::<CSiftVkAgg>() == 3);

    assert!(size_of::<CSiftStoreSchema>() == 64);
    assert!(offset_of!(CSiftStoreSchema, att_first) == 24);
    assert!(offset_of!(CSiftStoreSchema, leaf_kinds) == 48);
    assert!(offset_of!(CSiftStoreSchema, leaf_hints) == 56);

    assert!(size_of::<CSiftGpuQuery>() == 736);
    assert!(offset_of!(CSiftGpuQuery, sch) == 24);
    assert!(offset_of!(CSiftGpuQuery, spec) == 104);
    assert!(offset_of!(CSiftGpuQuery, ncols) == 112);
    assert!(offset_of!(CSiftGpuQuery, leaf) == 116);
    assert!(offset_of!(CSiftGpuQuery, mask_col) == 180);
    assert!(offset_of!(CSiftGpuQuery, r#where) == 200);
    assert!(offset_of!(CSiftGpuQuery, nin) == 208);
    assert!(offset_of!(CSiftGpuQuery, r#in) == 216);
    assert!(offset_of!(CSiftGpuQuery, key) == 360);
    assert!(offset_of!(CSiftGpuQuery, arg) == 424);
    assert!(offset_of!(CSiftGpuQuery, filter) == 552);
    assert!(offset_of!(CSiftGpuQuery, sort) == 680);

    assert!(size_of::<CSiftVkJob>() == 296);
    assert!(offset_of!(CSiftVkJob, ncols) == 4);
    assert!(offset_of!(CSiftVkJob, nops) == 24);
    assert!(offset_of!(CSiftVkJob, ops) == 32);
    assert!(offset_of!(CSiftVkJob, npool) == 40);
    assert!(offset_of!(CSiftVkJob, pool) == 48);
    assert!(offset_of!(CSiftVkJob, where_slot) == 56);
    assert!(offset_of!(CSiftVkJob, nkeys) == 60);
    assert!(offset_of!(CSiftVkJob, key_reg) == 64);
    assert!(offset_of!(CSiftVkJob, naggs) == 72);
    assert!(offset_of!(CSiftVkJob, agg) == 76);
    assert!(offset_of!(CSiftVkJob, topn_k) == 196);
    assert!(offset_of!(CSiftVkJob, topn_desc) == 200);
    assert!(offset_of!(CSiftVkJob, topn_nulls) == 201);
    assert!(offset_of!(CSiftVkJob, sort_float) == 202);
    assert!(offset_of!(CSiftVkJob, sort_reg) == 204);
};
