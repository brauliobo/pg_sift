//! Live Rust C-ABI cutover for `src/agg/two/fold.c` — two-level aggregate cell
//! folding, direct-input fast path, spine evaluation, batch flushing into
//! `SiftAggGroup`, outer-spec rewriting, and raw pass execution.
//!
//! All potentially-throwing PG operations (`ExecEvalExpr`, `datumCopy`,
//! `sift_agg_group_*`, `ExecProcNode`, `MemoryContext*`) run behind
//! `SIFT_HOST_TRY` trampolines in `src/agg/exec/r3_aex_shells_w7b.c`.

use crate::r3_aex_ffi::group_rows_abi::G_FROZEN;
use crate::r3_aex_ffi::group_rows_abi::G_MERGE_CELLS;
use crate::r3_aex_ffi::group_rows_abi::G_NSETS;
use crate::r3_aex_ffi::group_rows_abi::G_ROWS;
use crate::r3_aex_ffi::group_rows_abi::G_SET;
use crate::r3_aex_ffi::group_rows_abi::G_SPEC;
use crate::r3_aex_ffi::group_rows_abi::G_SPILLED;
use crate::r3_aex_ffi::group_rows_abi::HT_COUNT;
use crate::r3_aex_ffi::group_rows_abi::SET_HT;
use crate::r3_aex_ffi::group_rows_abi::SET_NK;
use crate::r3_aex_ffi::group_rows_abi::SET_TLHT;
use crate::r3_aex_ffi::group_rows_abi::SIZEOF_AGG_CALL;
use crate::r3_aex_ffi::group_rows_abi::SIZEOF_AGG_SET;
use crate::r3_aex_ffi::group_rows_abi::SPEC_AGG;
use crate::r3_aex_ffi::group_rows_abi::SPEC_NAGGS;
use crate::r3_aex_ffi::group_spill_abi::SET_CMP;
use crate::r3_aex_ffi::group_spill_abi::SET_DSTATE_DIST;
use crate::r3_aex_ffi::group_spill_abi::SET_DSTATE_GFLAT;
use crate::r3_aex_ffi::group_spill_abi::SET_PLAIN_ROW;
use crate::r3_aex_ffi::group_spill_abi::SET_SPILL;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::agg::{
    SAGG_COUNT, SAGG_COUNT_STAR, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_STRVIEW,
};
use sift_abi::float::f8_cmp;
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::INT2OID;

use sift_abi::{SiftErrBuf, SiftStatus};

const SIFT_TWO_BIN_MAX_CLAUSES: usize = 4;

const STWO_BOP_IS_NULL: i32 = 0;
const STWO_BOP_NOT_NULL: i32 = 1;
const STWO_BOP_LT: i32 = 2;
const STWO_BOP_LE: i32 = 3;
const STWO_BOP_EQ: i32 = 4;
const STWO_BOP_GE: i32 = 5;
const STWO_BOP_GT: i32 = 6;

const STWO_AGG_FACT_COUNT: i32 = 1;
const OUTER_VAR: i32 = -2;

const SIZEOF_TWO_PLAN_AGG: usize = 64;

// SiftAggGroup offsets
const G_DIST_COUNT_PIECES: usize = 104;
const G_DIST_DONE: usize = 112;
const G_BULK: usize = 71184;

// AggSet offsets
const SET_DSTATE_DPAIRS: usize = 488;
const SET_DSTATE_TIERED: usize = 496;
const SET_DSTATE_FUSED: usize = 504;

// SiftAggSpec offsets
const SPEC_CONSTANT_GROUPS: usize = 26480;

// SiftTwoExtPlan offsets
const PLAN_REWRITE_DIST_ID: usize = 152;
const PLAN_AGG: usize = 168;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftVec {
    data: *mut c_void,
    valid: *mut u64,
    sel: *mut u16,
    len: u16,
    all_valid: bool,
    dense: bool,
    vtype: i32,
    scale: i16,
    _pad0: [u8; 6],
    dict: *const c_void,
    nan: *const u64,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    _pad1: u8,
}

impl Default for SiftVec {
    fn default() -> Self {
        // SAFETY: All-zero SiftVec is valid.
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct TwoIn {
    pub expr: *mut c_void,
    pub typid: u32,
    pub vtype: i32,
    pub typlen: i16,
    pub typbyval: bool,
    pub data: *mut c_void,
    pub valid: [u64; SIFT_VEC_WORDS],
    pub all_valid: bool,
}

#[repr(C)]
#[derive(Debug)]
pub struct TwoFold {
    pub group: *mut c_void,
    pub econtext: *mut c_void,
    pub bcx: *mut c_void,
    pub ninputs: i32,
    pub inp: *mut TwoIn,
    pub vec: *mut SiftVec,
    pub keyvec: *mut *mut c_void,
    pub argvec: *mut *mut c_void,
    pub bs: *mut c_void,
    pub n: u16,
    pub cells: u64,
    pub stream_parallel_batches: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct TwoDirectTest {
    pub varno: i32,
    pub varattno: i32,
    pub cutoff: f64,
    pub op: i32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct TwoDirectInput {
    pub has_var: bool,
    pub varno: i32,
    pub varattno: i32,
    pub otherwise_node: *const c_void,
    pub otherwise_val: usize,
    pub otherwise_null: bool,
    pub tests: [TwoDirectTest; SIFT_TWO_BIN_MAX_CLAUSES],
    pub ntests: i32,
    pub any: bool,
    pub spine_expr: bool,
}

#[inline]
fn sift_r3_tf_f4_wide(d: usize) -> f64 {
    f64::from(f32::from_bits(d as u32))
}

use super::leaf::{
    sift_r3_tf_alloc_outer_spec, sift_r3_tf_datum_copy, sift_r3_tf_eval_expr,
    sift_r3_tf_exec_arm_next, sift_r3_tf_flush, sift_r3_tf_group_finish, sift_r3_tf_hash_next,
    sift_r3_tf_hash_probe, sift_r3_tf_merge_cells, sift_r3_tf_merge_dist, sift_r3_tf_put_strview,
    sift_r3_tf_run_raw, sift_r3_tf_set_outer_tuple, sift_r3_tf_slot_getattr,
};

#[inline]
unsafe fn rd<T: Copy>(base: *const c_void, off: usize) -> T {
    // SAFETY: Caller supplies valid pointer and measured field offset.
    unsafe { ptr::read(base.cast::<u8>().add(off).cast::<T>()) }
}

#[inline]
unsafe fn wr<T>(base: *mut c_void, off: usize, val: T) {
    // SAFETY: Caller supplies valid mutable pointer and measured field offset.
    unsafe { ptr::write(base.cast::<u8>().add(off).cast::<T>(), val) }
}

fn direct_compare(t: &TwoDirectTest, values: *const usize, nulls: *const bool) -> bool {
    let k = (t.varattno - 1) as usize;
    // SAFETY: Caller supplies valid values/nulls arrays when non-null.
    let isnull = values.is_null() || unsafe { *nulls.add(k) };
    if t.op == STWO_BOP_IS_NULL {
        return isnull;
    }
    if t.op == STWO_BOP_NOT_NULL {
        return !isnull;
    }
    if isnull {
        return false;
    }
    // SAFETY: values is non-null and k < natts.
    let bits = unsafe { *values.add(k) } as u64;
    let cmp = f8_cmp(f64::from_bits(bits), t.cutoff);
    match t.op {
        STWO_BOP_LT => cmp < 0,
        STWO_BOP_LE => cmp <= 0,
        STWO_BOP_GT => cmp > 0,
        STWO_BOP_GE => cmp >= 0,
        STWO_BOP_EQ => cmp == 0,
        _ => cmp != 0,
    }
}

fn direct_keeps(inp: &TwoDirectInput, values: *const usize, nulls: *const bool) -> bool {
    for i in 0..inp.ntests as usize {
        if direct_compare(&inp.tests[i], values, nulls) == inp.any {
            return inp.any;
        }
    }
    !inp.any
}

/// # Safety
/// `inputs` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_fold_direct_attno(
    inputs: *const TwoDirectInput,
    input: c_int,
    key: bool,
) -> c_int {
    // SAFETY: Caller supplies valid inputs array and index.
    unsafe {
        let inp = &*inputs.add(input as usize);
        if (inp.has_var && (inp.varno == OUTER_VAR || !inp.otherwise_node.is_null()))
            || (key && (inp.ntests != 0 || !inp.has_var))
        {
            return -1;
        }
        if inp.has_var { inp.varattno } else { 0 }
    }
}

/// # Safety
/// `inputs`, `values`, `nulls`, `out` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_fold_direct_value(
    inputs: *const TwoDirectInput,
    input: c_int,
    values: *const usize,
    nulls: *const bool,
    out: *mut usize,
) -> bool {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let inp = &*inputs.add(input as usize);
        if inp.has_var {
            let k = (inp.varattno - 1) as usize;
            if *nulls.add(k) || !direct_keeps(inp, values, nulls) {
                return false;
            }
            *out = *values.add(k);
            return true;
        }
        if inp.otherwise_null || !direct_keeps(inp, values, nulls) {
            return false;
        }
        *out = inp.otherwise_val;
        true
    }
}

/// # Safety
/// `inputs` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_fold_direct_spine(
    inputs: *const TwoDirectInput,
    input: c_int,
) -> bool {
    // SAFETY: Caller supplies valid inputs array and index.
    unsafe {
        let inp = &*inputs.add(input as usize);
        inp.has_var && inp.varno == OUTER_VAR && inp.ntests == 0
    }
}

/// # Safety
/// `inputs` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_fold_direct_const(
    inputs: *const TwoDirectInput,
    input: c_int,
) -> *const c_void {
    // SAFETY: Caller supplies valid inputs array and index.
    unsafe {
        let inp = &*inputs.add(input as usize);
        if !inp.has_var && inp.ntests == 0 {
            inp.otherwise_node
        } else {
            ptr::null()
        }
    }
}

unsafe fn put_val(inp: &TwoIn, r: u16, d: usize, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: inp.data is valid for r < SIFT_VEC_LEN.
    unsafe {
        match inp.vtype as u32 {
            SVEC_I32 => {
                let v = if inp.typid == INT2OID {
                    (d as i16) as i32
                } else {
                    d as i32
                };
                *inp.data.cast::<i32>().add(r as usize) = v;
                SiftStatus::Ok
            }
            SVEC_F64 => {
                let v = if inp.typid == FLOAT4OID {
                    sift_r3_tf_f4_wide(d)
                } else {
                    f64::from_bits(d as u64)
                };
                *inp.data.cast::<f64>().add(r as usize) = v;
                SiftStatus::Ok
            }
            SVEC_BOOL => {
                *inp.data.cast::<u8>().add(r as usize) = u8::from((d & 0xff) != 0);
                SiftStatus::Ok
            }
            SVEC_STRVIEW => sift_r3_tf_put_strview(inp.data, r, d, err),
            SVEC_DATUM => {
                let mut copied: usize = 0;
                let st = sift_r3_tf_datum_copy(d, inp.typbyval, inp.typlen, &mut copied, err);
                if st != SiftStatus::Ok {
                    return st;
                }
                *inp.data.cast::<usize>().add(r as usize) = copied;
                SiftStatus::Ok
            }
            _ => {
                *inp.data.cast::<i64>().add(r as usize) = d as i64;
                SiftStatus::Ok
            }
        }
    }
}

unsafe fn put_input(
    inp: &mut TwoIn,
    row: u16,
    d: usize,
    isnull: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if row == 0 {
        inp.valid = [0; SIFT_VEC_WORDS];
        inp.all_valid = true;
    }
    inp.all_valid &= !isnull;
    if isnull {
        return SiftStatus::Ok;
    }
    inp.valid[(row >> 6) as usize] |= 1u64 << (row & 63);
    // SAFETY: inp is valid.
    unsafe { put_val(inp, row, d, err) }
}

unsafe fn flush_fold(f: *mut TwoFold, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: f points to a valid TwoFold.
    unsafe {
        let n = (*f).n;
        if n == 0 {
            return SiftStatus::Ok;
        }
        for i in 0..(*f).ninputs as usize {
            let inp = &mut *(*f).inp.add(i);
            let datum = inp.vtype == (SVEC_DATUM as i32);
            *(*f).vec.add(i) = SiftVec {
                data: inp.data,
                valid: if inp.all_valid {
                    ptr::null_mut()
                } else {
                    inp.valid.as_mut_ptr()
                },
                len: n,
                all_valid: inp.all_valid,
                dense: true,
                vtype: inp.vtype,
                typid: if datum { inp.typid } else { 0 },
                typlen: if datum { inp.typlen } else { 0 },
                typbyval: datum && inp.typbyval,
                ..SiftVec::default()
            };
        }
        let st = sift_r3_tf_flush(
            (*f).group,
            (*f).bs,
            n,
            (*f).keyvec,
            (*f).argvec,
            (*f).bcx,
            (*f).econtext,
            err,
        );
        if st != SiftStatus::Ok {
            return st;
        }
        (*f).n = 0;
        SiftStatus::Ok
    }
}

/// # Safety
/// `f` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_fold_empty(f: *const TwoFold) -> bool {
    // SAFETY: f is null or a valid TwoFold.
    unsafe {
        if f.is_null() || (*f).cells != 0 || (*f).n != 0 {
            return false;
        }
        let g = (*f).group.cast::<c_void>();
        if rd::<u64>(g, G_DIST_COUNT_PIECES) != 0
            || rd::<bool>(g, G_MERGE_CELLS)
            || rd::<bool>(g, G_SPILLED)
            || rd::<bool>(g, G_FROZEN)
            || rd::<bool>(g, G_DIST_DONE)
            || !rd::<*const c_void>(g, G_BULK).is_null()
            || !rd::<*const c_void>(g, G_ROWS).is_null()
        {
            return false;
        }
        let nsets: i32 = rd(g, G_NSETS);
        let sets_base: *const u8 = rd(g, G_SET);
        let spec: *const c_void = rd(g, G_SPEC);
        let const_groups: bool = rd(spec, SPEC_CONSTANT_GROUPS);
        for s in 0..nsets {
            let set = sets_base
                .add((s as usize) * SIZEOF_AGG_SET)
                .cast::<c_void>();
            if rd::<i32>(set, SET_NK) == 0 {
                if rd::<bool>(set, SET_PLAIN_ROW) && const_groups {
                    return false;
                }
            } else if rd::<u32>(set.cast::<u8>().add(SET_HT).cast(), HT_COUNT) != 0
                || !rd::<*const c_void>(set, SET_CMP).is_null()
                || !rd::<*const c_void>(set, SET_TLHT).is_null()
                || !rd::<*const c_void>(set, SET_SPILL).is_null()
            {
                return false;
            }
            if !rd::<*const c_void>(set, SET_DSTATE_DIST).is_null()
                || !rd::<*const c_void>(set, SET_DSTATE_GFLAT).is_null()
                || !rd::<*const c_void>(set, SET_DSTATE_TIERED).is_null()
                || !rd::<*const c_void>(set, SET_DSTATE_FUSED).is_null()
                || !rd::<*const c_void>(set, SET_DSTATE_DPAIRS).is_null()
            {
                return false;
            }
        }
        true
    }
}

/// # Safety
/// `f` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_fold_partials(f: *mut TwoFold, disjoint: u32) {
    // SAFETY: f points to an empty TwoFold.
    unsafe {
        let g = (*f).group;
        wr::<bool>(g, G_MERGE_CELLS, true);
        wr::<u64>(g, G_DIST_COUNT_PIECES, disjoint as u64);
    }
}

unsafe fn eval_spine_slot(
    f: *mut TwoFold,
    inp: &TwoDirectInput,
    idx: usize,
    spine: *mut c_void,
    reset_ecxt: bool,
    d_out: *mut usize,
    nonnull_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        *d_out = 0;
        if spine.is_null() {
            *nonnull_out = false;
            return SiftStatus::Ok;
        }
        let mut isnull = true;
        if inp.spine_expr {
            let st = sift_r3_tf_eval_expr(
                (*f).econtext,
                ptr::null_mut(),
                if reset_ecxt { spine } else { ptr::null_mut() },
                (*(*f).inp.add(idx)).expr,
                reset_ecxt,
                d_out,
                &mut isnull,
                err,
            );
            if st != SiftStatus::Ok {
                return st;
            }
        } else if inp.has_var && inp.varno == OUTER_VAR {
            let st = sift_r3_tf_slot_getattr(spine, inp.varattno, d_out, &mut isnull, err);
            if st != SiftStatus::Ok {
                return st;
            }
        }
        *nonnull_out = !isnull;
        SiftStatus::Ok
    }
}

/// # Safety
/// `f`, `inputs`, `spine`, `out`, `out_nonnull`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_fold_eval_spine(
    f: *mut TwoFold,
    inputs: *const TwoDirectInput,
    input: c_int,
    spine: *mut c_void,
    out: *mut usize,
    out_nonnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let inp = &*inputs.add(input as usize);
        let mut nonnull = false;
        let st = eval_spine_slot(f, inp, input as usize, spine, true, out, &mut nonnull, err);
        if st != SiftStatus::Ok {
            return st;
        }
        if !nonnull && !inp.otherwise_node.is_null() {
            *out = inp.otherwise_val;
            nonnull = !inp.otherwise_null;
        }
        *out_nonnull = nonnull;
        SiftStatus::Ok
    }
}

/// # Safety
/// `f`, `keyvec`, `acc`, `dist_arg`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_fold_merge_vecs(
    f: *mut TwoFold,
    keyvec: *const *mut c_void,
    acc: *const c_void,
    n: u16,
    distinct: c_int,
    dist_arg: *mut c_void,
    cells: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        if n == 0 {
            return SiftStatus::Ok;
        }
        let st = flush_fold(f, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let st = if distinct >= 0 {
            sift_r3_tf_merge_dist((*f).group, distinct, keyvec, dist_arg, n, err)
        } else {
            sift_r3_tf_merge_cells((*f).group, keyvec, acc, n, err)
        };
        if st != SiftStatus::Ok {
            return st;
        }
        (*f).cells += cells;
        SiftStatus::Ok
    }
}

unsafe fn fold_row_in_bcx(
    f: *mut TwoFold,
    err: *mut SiftErrBuf,
    eval_input: impl Fn(usize, &mut usize, &mut bool) -> SiftStatus,
) -> SiftStatus {
    // SAFETY: caller guarantees `f` and `err` are valid.
    unsafe {
        let old = super::sift_r3_mcxt_switch((*f).bcx.cast());
        let st = (|| {
            for i in 0..(*f).ninputs as usize {
                let (mut d, mut isnull) = (0usize, false);
                let st = eval_input(i, &mut d, &mut isnull);
                if st != SiftStatus::Ok {
                    return st;
                }
                let st = put_input(&mut *(*f).inp.add(i), (*f).n, d, isnull, err);
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            SiftStatus::Ok
        })();
        super::sift_r3_mcxt_switch(old);
        if st != SiftStatus::Ok {
            return st;
        }
        (*f).cells += 1;
        (*f).n += 1;
        if (*f).n as usize == SIFT_VEC_LEN {
            return flush_fold(f, err);
        }
        SiftStatus::Ok
    }
}

/// # Safety
/// `f`, `inputs`, `values`, `nulls`, `spine`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_fold_values(
    f: *mut TwoFold,
    inputs: *const TwoDirectInput,
    values: *const usize,
    nulls: *const bool,
    spine: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        sift_r3_tf_set_outer_tuple((*f).econtext, spine);
        fold_row_in_bcx(f, err, |i, d_out, isnull_out| {
            let inp = &*inputs.add(i);
            let mut nonnull = false;
            let st = eval_spine_slot(f, inp, i, spine, false, d_out, &mut nonnull, err);
            if st != SiftStatus::Ok {
                return st;
            }
            let mut isnull = !nonnull;
            if isnull
                && inp.has_var
                && inp.varno != OUTER_VAR
                && !values.is_null()
                && direct_keeps(inp, values, nulls)
            {
                let k = (inp.varattno - 1) as usize;
                *d_out = *values.add(k);
                isnull = *nulls.add(k);
            }
            if isnull
                && !inp.otherwise_node.is_null()
                && (inp.has_var || direct_keeps(inp, values, nulls))
            {
                *d_out = inp.otherwise_val;
                isnull = inp.otherwise_null;
            }
            *isnull_out = isnull;
            SiftStatus::Ok
        })
    }
}

/// # Safety
/// `f`, `cell`, `spine`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_fold_cell(
    f: *mut TwoFold,
    cell: *mut c_void,
    spine: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        fold_row_in_bcx(f, err, |i, d_out, isnull_out| {
            sift_r3_tf_eval_expr(
                (*f).econtext,
                cell,
                spine,
                (*(*f).inp.add(i)).expr,
                false,
                d_out,
                isnull_out,
                err,
            )
        })
    }
}

/// # Safety
/// `f`, `out_group`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_fold_finish(
    f: *mut TwoFold,
    out_group: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: f points to a valid TwoFold.
    unsafe {
        let st = flush_fold(f, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let st = sift_r3_tf_group_finish((*f).group, err);
        if st != SiftStatus::Ok {
            return st;
        }
        *out_group = (*f).group;
        SiftStatus::Ok
    }
}

/// # Safety
/// `f` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_fold_group(f: *mut TwoFold) -> *mut c_void {
    // SAFETY: f points to a valid TwoFold.
    unsafe { (*f).group }
}

/// # Safety
/// `f` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_fold_cells(f: *const TwoFold) -> u64 {
    // SAFETY: f points to a valid TwoFold.
    unsafe { (*f).cells }
}

/// # Safety
/// `f` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_fold_set_stream_parallel_batches(f: *mut TwoFold, batches: u64) {
    // SAFETY: f points to a valid TwoFold.
    unsafe {
        (*f).stream_parallel_batches = batches;
    }
}

/// # Safety
/// `f` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_fold_stream_parallel_batches(f: *const TwoFold) -> u64 {
    // SAFETY: f points to a valid TwoFold.
    unsafe { (*f).stream_parallel_batches }
}

/// # Safety
/// `spec`, `plan`, `cx`, `out_spec`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_fold_outer_spec(
    spec: *const c_void,
    plan: *const c_void,
    left_spine: bool,
    cx: *mut c_void,
    out_spec: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let mut outer_spec: *mut c_void = ptr::null_mut();
        let mut outer_aggs: *mut c_void = ptr::null_mut();
        let st = sift_r3_tf_alloc_outer_spec(spec, cx, &mut outer_spec, &mut outer_aggs, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let naggs: i32 = rd(outer_spec, SPEC_NAGGS);
        let rewrite_dist_id: u64 = rd(plan, PLAN_REWRITE_DIST_ID);
        let plan_aggs = plan.cast::<u8>().add(PLAN_AGG);
        for j in 0..naggs {
            if ((rewrite_dist_id >> j) & 1) != 0 {
                let src: i32 = rd(plan_aggs.add((j as usize) * SIZEOF_TWO_PLAN_AGG).cast(), 0);
                let kind = if src == STWO_AGG_FACT_COUNT && !left_spine {
                    SAGG_COUNT_STAR
                } else {
                    SAGG_COUNT
                };
                wr::<i32>(
                    outer_aggs
                        .cast::<u8>()
                        .add((j as usize) * SIZEOF_AGG_CALL)
                        .cast(),
                    0,
                    kind as i32,
                );
            }
        }
        wr(outer_spec, SPEC_AGG, outer_aggs);
        *out_spec = outer_spec;
        SiftStatus::Ok
    }
}

/// # Safety
/// `fold`, `arm`, `hash`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_fold_arm(
    fold: *mut TwoFold,
    arm: *mut c_void,
    hash: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        loop {
            let mut cell: *mut c_void = ptr::null_mut();
            let st = sift_r3_tf_exec_arm_next(arm, &mut cell, err);
            if st != SiftStatus::Ok {
                return st;
            }
            if cell.is_null() {
                return SiftStatus::Ok;
            }
            if hash.is_null() {
                let st = sift_rs_two_fold_cell(fold, cell, ptr::null_mut(), err);
                if st != SiftStatus::Ok {
                    return st;
                }
            } else {
                let st = sift_r3_tf_hash_probe(hash, cell, err);
                if st != SiftStatus::Ok {
                    return st;
                }
                loop {
                    let mut spine: *mut c_void = ptr::null_mut();
                    let st = sift_r3_tf_hash_next(hash, &mut spine, err);
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    if spine.is_null() {
                        break;
                    }
                    let st = sift_rs_two_fold_cell(fold, cell, spine, err);
                    if st != SiftStatus::Ok {
                        return st;
                    }
                }
            }
        }
    }
}

/// # Safety
/// `f` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_fold_add_dist_pieces(f: *mut TwoFold, rewrite_ids: u64) {
    // SAFETY: f is null or points to a valid TwoFold.
    unsafe {
        if !f.is_null() && rewrite_ids != 0 {
            let g = (*f).group;
            let prev: u64 = rd(g, G_DIST_COUNT_PIECES);
            wr::<u64>(g, G_DIST_COUNT_PIECES, prev | rewrite_ids);
        }
    }
}

/// # Safety
/// `ist`, `src`, `group`, `keys`, `snap`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_run_raw(
    ist: *mut c_void,
    src: *mut c_void,
    group: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe { sift_r3_tf_run_raw(ist, src, group, keys, nkeys, snap, err) }
}

pub use sift_two_fold_direct_attno as sift_rs_two_fold_direct_attno;
pub use sift_two_fold_direct_const as sift_rs_two_fold_direct_const;
pub use sift_two_fold_direct_spine as sift_rs_two_fold_direct_spine;
pub use sift_two_fold_direct_value as sift_rs_two_fold_direct_value;
pub use sift_two_fold_empty as sift_rs_two_fold_empty;
pub use sift_two_fold_group as sift_rs_two_fold_group;
pub use sift_two_fold_partials as sift_rs_two_fold_partials;
pub use sift_two_fold_set_stream_parallel_batches as sift_rs_two_fold_set_stream_parallel_batches;
