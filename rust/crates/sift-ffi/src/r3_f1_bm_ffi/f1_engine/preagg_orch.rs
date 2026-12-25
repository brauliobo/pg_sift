//! Rust orchestration for Format 1 pre-aggregate predicate evaluation, rollup filtering,
//! histogram distinct merging, and cube folding (`f1_engine/store_ops_{preagg*,rollup,ktab}.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::agg::{
    SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM,
};
use sift_abi::pg::{DATEOID, USECS_PER_DAY};

use crate::r3_f1_bm_ffi::f1_engine::preagg_eval_ffi::{
    sift_rs_eng_leaf_passes_int, sift_rs_eng_leaf_passes_str_eq, sift_rs_eng_leaf_verdict,
};
use crate::r3_f1_bm_ffi::f1_engine::{
    SF1O_EQ, SF1O_NE, SF1V_ALL, SF1V_NONE, SIFT_CAL_DAY, SIFT_CAL_MONTH, sift_rs_eng_cmp_holds,
};

const SF1P_NULL: c_int = 0;
const SF1P_AND: c_int = 4;
const SF1P_OR: c_int = 5;
const SF1P_CAL: c_int = 6;
const SF1P_ANY: c_int = 3;
const SIFT_SRC_MAX_MEAS: usize = 8;
const SIFT_SRC_MAX_RDIMS: usize = 6;
const SF1V_SOME: c_int = 1;

/// C-ABI mirror of `AggAcc` (`src/agg/acc_type.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct AggAccC {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
    pub aux: i64,
}

/// C-ABI mirror of `SiftStrView` (`src/agg/vec.h`, 16 bytes).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftStrViewC {
    pub len: u32,
    pub prefix: [u8; 4],
    pub u: u64,
}

impl SiftStrViewC {
    /// Constructs a `SiftStrView` matching C's `sift_vstr_make`.
    ///
    /// # Safety
    /// `ptr` must be valid for `len` bytes when `len > 0`.
    #[inline]
    pub unsafe fn make(ptr: *const u8, len: u32) -> Self {
        let mut sv = Self {
            len,
            prefix: [0; 4],
            u: 0,
        };
        if len == 0 || ptr.is_null() {
            return sv;
        }
        let n = len as usize;
        let p = n.min(4);
        for i in 0..p {
            sv.prefix[i] = unsafe { *ptr.add(i) };
        }
        if n <= 12 {
            let mut tail = [0u8; 8];
            for i in 4..n {
                tail[i - 4] = unsafe { *ptr.add(i) };
            }
            sv.u = u64::from_ne_bytes(tail);
        } else {
            sv.u = ptr as usize as u64;
        }
        sv
    }
}

/// Flat descriptor for one `CubeAgg` entry passed from C to Rust cube folding.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CubeAggFlatC {
    pub kind: c_int,
    pub slot: c_int,
    pub leaf: c_int,
    pub is_float: bool,
    pub linear: bool,
    pub sketch: bool,
    pub _pad0: u8,
    pub nf: c_int,
    pub f: *const SiftF1PredC,
    pub lin: *const c_void,
}

unsafe extern "C" {
    fn sift_f1_line_acc(
        lin: *const c_void,
        n: i64,
        sum: i128,
        lo: i64,
        hi: i64,
        out: *mut AggAccC,
    ) -> bool;
    fn sift_f1_sum_acc(is_float: bool, n: i64, isum: i128, fsum: f64, out: *mut AggAccC);
}

/// Pure-Rust `sift_f1_extreme_acc`: sets `out` for MIN/MAX of `n` values.
#[inline]
pub fn extreme_acc(
    is_float: bool,
    min: bool,
    n: i64,
    imin: i64,
    imax: i64,
    fmin: f64,
    fmax: f64,
    out: &mut AggAccC,
) {
    out.n = n;
    if n == 0 {
        return;
    }
    out.v0 = if is_float {
        (if min { fmin } else { fmax }).to_bits()
    } else {
        (if min { imin } else { imax }) as u64
    };
}

/// C-ABI mirror of `SiftF1Pred` (`src/col/f1_engine/store_ops_preagg_pred.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1PredC {
    pub kind: c_int,
    pub leaf: c_int,
    pub op: c_int,
    pub _pad0: c_int,
    pub val: i64,
    pub n: c_int,
    pub _pad1: c_int,
    pub set: *const i64,
    pub str_arr: *const *const c_void,
    pub collid: u32,
    pub _pad2: u32,
    pub kid: *const SiftF1PredC,
    pub cal: *mut c_void,
}

/// C-ABI mirror of `SiftSrcDict` (`src/col/f1/src_exec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcDictHeadC {
    pub id: *const c_void,
    pub n: u32,
    pub _pad: u32,
    pub off: *const u32,
    pub bytes: *const u8,
}

/// C-ABI mirror of `SiftSrcUnitAgg` (`src/col/f1/src_exec.h`, 112 bytes, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcUnitAggC {
    pub nvals: i64,
    pub nnull: i64,
    pub has_minmax: bool,
    pub _pad0: [u8; 7],
    pub min: i64,
    pub max: i64,
    pub min_f: f64,
    pub max_f: f64,
    pub has_sums: bool,
    pub _pad1: [u8; 7],
    pub sum: [u64; 2],
    pub sumsq: [u64; 2],
    pub sum_f: f64,
    pub has_nan: bool,
    pub overflow: bool,
    pub is_const: bool,
    pub loose: bool,
    pub _pad2: [u8; 4],
}

#[inline]
fn i128_from_words(w: [u64; 2]) -> i128 {
    ((w[1] as i128) << 64) | (w[0] as u128 as i128)
}

/// C-ABI mirror of `SiftSrcHist` (`src/col/f1/src_exec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcHistC {
    pub ngroups: u32,
    pub has_null: bool,
    pub _pad0: [u8; 3],
    pub key: *const i64,
    pub dict: *const SiftSrcDictHeadC,
    pub count: *const u32,
    pub nmeas: c_int,
    pub meas: [c_int; SIFT_SRC_MAX_MEAS],
    pub _pad1: u32,
    pub nn: [*const u32; SIFT_SRC_MAX_MEAS],
    pub sum: [*const i128; SIFT_SRC_MAX_MEAS],
    pub sumf: [*const f64; SIFT_SRC_MAX_MEAS],
    pub min: [*const i64; SIFT_SRC_MAX_MEAS],
    pub max: [*const i64; SIFT_SRC_MAX_MEAS],
    pub grain: c_int,
    pub _pad2: u32,
}

/// C-ABI mirror of `SiftSrcRollup` (`src/col/f1/src_exec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcRollupC {
    pub ntuples: u32,
    pub ndims: c_int,
    pub dim: [c_int; SIFT_SRC_MAX_RDIMS],
    pub key: [*const i64; SIFT_SRC_MAX_RDIMS],
    pub isnull: [*const u8; SIFT_SRC_MAX_RDIMS],
    pub dict: [*const SiftSrcDictHeadC; SIFT_SRC_MAX_RDIMS],
    pub count: *const u32,
    pub nmeas: c_int,
    pub meas: [c_int; SIFT_SRC_MAX_MEAS],
    pub _pad0: u32,
    pub nn: [*const u32; SIFT_SRC_MAX_MEAS],
    pub sum: [*const i128; SIFT_SRC_MAX_MEAS],
    pub sumf: [*const f64; SIFT_SRC_MAX_MEAS],
    pub min: [*const i64; SIFT_SRC_MAX_MEAS],
    pub max: [*const i64; SIFT_SRC_MAX_MEAS],
    pub minf: [*const f64; SIFT_SRC_MAX_MEAS],
    pub maxf: [*const f64; SIFT_SRC_MAX_MEAS],
}

/// Host callbacks for PG `text*` unpack, `varstr_cmp`, and calendar test evaluation.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct PredHostCbs {
    pub cal_passes: unsafe extern "C" fn(cal: *mut c_void, h: *const SiftSrcHistC, r: u32) -> bool,
    pub cal_cell: unsafe extern "C" fn(cal: *mut c_void, h: *const SiftSrcHistC, r: u32) -> c_int,
    pub cal_next_cell: unsafe extern "C" fn(grain: c_int, day: i64) -> i64,
    pub text_bytes:
        unsafe extern "C" fn(t: *const c_void, ptr_out: *mut *const u8, len_out: *mut u32),
    pub varstr_cmp: unsafe extern "C" fn(
        a: *const u8,
        alen: c_int,
        b: *const u8,
        blen: c_int,
        collid: u32,
    ) -> c_int,
}

/// Rust implementation of `sift_f1_pred_verdict` (including recursive AND/OR).
///
/// # Safety
/// `p` and `z` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_pred_verdict(
    p: *const SiftF1PredC,
    z: *const SiftSrcUnitAggC,
) -> c_int {
    let pr = unsafe { &*p };
    if pr.kind == SF1P_AND || pr.kind == SF1P_OR {
        let mut v = if pr.kind == SF1P_AND {
            SF1V_ALL
        } else {
            SF1V_NONE
        };
        for i in 0..(pr.n.max(0) as usize) {
            let k = unsafe { sift_rs_f1_pred_verdict(pr.kid.add(i), z) };
            v = if pr.kind == SF1P_AND {
                v.min(k)
            } else {
                v.max(k)
            };
        }
        return v;
    }
    let zr = unsafe { &*z };
    unsafe {
        sift_rs_eng_leaf_verdict(
            pr.kind,
            pr.op,
            pr.val,
            pr.set,
            pr.n,
            !pr.str_arr.is_null(),
            zr.nvals,
            zr.nnull,
            zr.has_minmax,
            zr.min,
            zr.max,
            zr.overflow,
        )
    }
}

/// Rust implementation of `sift_f1_pred_passes` (including recursive AND/OR).
///
/// # Safety
/// `p`, `h`, and `cbs` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_pred_passes(
    p: *const SiftF1PredC,
    h: *const SiftSrcHistC,
    r: u32,
    cbs: *const PredHostCbs,
) -> bool {
    let pr = unsafe { &*p };
    let cb = unsafe { &*cbs };
    if pr.kind == SF1P_AND || pr.kind == SF1P_OR {
        let want_or = pr.kind == SF1P_OR;
        for i in 0..(pr.n.max(0) as usize) {
            if unsafe { sift_rs_f1_pred_passes(pr.kid.add(i), h, r, cbs) } == want_or {
                return want_or;
            }
        }
        return !want_or;
    }
    if pr.kind == SF1P_CAL {
        return unsafe { (cb.cal_passes)(pr.cal, h, r) };
    }
    let hr = unsafe { &*h };
    if hr.has_null && r == hr.ngroups.saturating_sub(1) {
        return pr.kind == SF1P_NULL;
    }
    let key_r = unsafe { *hr.key.add(r as usize) };
    if !pr.str_arr.is_null() {
        let d = unsafe { &*hr.dict };
        let code = key_r as usize;
        let off0 = unsafe { *d.off.add(code) };
        let off1 = unsafe { *d.off.add(code + 1) };
        let val_p = unsafe { d.bytes.add(off0 as usize) };
        let val_len = off1 - off0;
        if pr.kind == SF1P_ANY || pr.op == SF1O_EQ || pr.op == SF1O_NE {
            let n = pr.n.max(0) as usize;
            let mut ptrs = Vec::with_capacity(n);
            let mut lens = Vec::with_capacity(n);
            for i in 0..n {
                let mut sp = ptr::null();
                let mut sl = 0u32;
                unsafe { (cb.text_bytes)(*pr.str_arr.add(i), &mut sp, &mut sl) };
                ptrs.push(sp);
                lens.push(sl);
            }
            return unsafe {
                sift_rs_eng_leaf_passes_str_eq(
                    pr.kind,
                    pr.op,
                    ptrs.as_ptr(),
                    lens.as_ptr(),
                    pr.n,
                    val_p,
                    val_len,
                )
            };
        }
        let mut sp = ptr::null();
        let mut sl = 0u32;
        unsafe { (cb.text_bytes)(*pr.str_arr, &mut sp, &mut sl) };
        let cmp = unsafe { (cb.varstr_cmp)(val_p, val_len as c_int, sp, sl as c_int, pr.collid) };
        return unsafe { sift_rs_eng_cmp_holds(pr.op, cmp) };
    }
    unsafe { sift_rs_eng_leaf_passes_int(pr.kind, pr.op, pr.val, pr.set, pr.n, false, key_r) }
}

/// Rust implementation of `sift_f1_pred_cell`.
///
/// # Safety
/// `p`, `h`, and `cbs` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_pred_cell(
    p: *const SiftF1PredC,
    typid: u32,
    h: *const SiftSrcHistC,
    r: u32,
    cbs: *const PredHostCbs,
) -> c_int {
    let pr = unsafe { &*p };
    let cb = unsafe { &*cbs };
    if pr.kind == SF1P_CAL {
        return unsafe { (cb.cal_cell)(pr.cal, h, r) };
    }
    let hr = unsafe { &*h };
    let unit = if typid == DATEOID { 1 } else { USECS_PER_DAY };
    let kr = unsafe { *hr.key.add(r as usize) };
    let nxt = if hr.grain == SIFT_CAL_DAY {
        kr + 1
    } else {
        let step = if hr.grain == SIFT_CAL_MONTH { 31 } else { 366 };
        unsafe { (cb.cal_next_cell)(hr.grain, kr + step) }
    };
    let mut z = crate::r3_f1_bm_ffi::f1_engine::cube_abi::zero_unit_agg();
    z.nvals = i64::from(unsafe { *hr.count.add(r as usize) });
    z.has_minmax = true;
    z.min = kr * unit;
    z.max = nxt * unit - 1;
    unsafe { sift_rs_f1_pred_verdict(p, &z) }
}

/// Rust implementation of `sift_f1_rollup_kept`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rollup_kept(
    r: *const SiftSrcRollupC,
    pred: *const SiftF1PredC,
    pdim: *const c_int,
    npred: c_int,
    t: u32,
    cbs: *const PredHostCbs,
) -> bool {
    let rr = unsafe { &*r };
    let mut null_group = crate::r3_f1_bm_ffi::f1_engine::cube_abi::zero_hist();
    null_group.ngroups = 1;
    null_group.has_null = true;
    for i in 0..(npred.max(0) as usize) {
        let j = unsafe { *pdim.add(i) } as usize;
        let isnull = !rr.isnull[j].is_null() && unsafe { *rr.isnull[j].add(t as usize) } != 0;
        let ok = if isnull {
            unsafe { sift_rs_f1_pred_passes(pred.add(i), &null_group, 0, cbs) }
        } else {
            let values = SiftSrcHistC {
                ngroups: rr.ntuples,
                has_null: false,
                _pad0: [0; 3],
                key: rr.key[j],
                dict: rr.dict[j],
                count: ptr::null(),
                nmeas: 0,
                meas: [0; SIFT_SRC_MAX_MEAS],
                _pad1: 0,
                nn: [ptr::null(); SIFT_SRC_MAX_MEAS],
                sum: [ptr::null(); SIFT_SRC_MAX_MEAS],
                sumf: [ptr::null(); SIFT_SRC_MAX_MEAS],
                min: [ptr::null(); SIFT_SRC_MAX_MEAS],
                max: [ptr::null(); SIFT_SRC_MAX_MEAS],
                grain: 0,
                _pad2: 0,
            };
            unsafe { sift_rs_f1_pred_passes(pred.add(i), &values, t, cbs) }
        };
        if !ok {
            return false;
        }
    }
    true
}

/// Rust implementation of `sift_f1_hist_merge_dist` batching loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_hist_merge_dist(
    h: *const SiftSrcHistC,
    text: bool,
    vec_len: u32,
    keep_cb: Option<
        unsafe extern "C" fn(arg: *const c_void, h: *const SiftSrcHistC, r: u32) -> bool,
    >,
    keep_arg: *const c_void,
    put_i64_cb: unsafe extern "C" fn(ctx: *mut c_void, pos: u32, val: i64),
    put_str_cb: unsafe extern "C" fn(ctx: *mut c_void, pos: u32, bytes: *const u8, len: u32),
    flush_cb: unsafe extern "C" fn(ctx: *mut c_void, n: u16),
    ctx: *mut c_void,
) {
    let hr = unsafe { &*h };
    let mut n = 0u32;
    for r in 0..hr.ngroups {
        if unsafe { *hr.count.add(r as usize) } == 0
            || (hr.has_null && r == hr.ngroups - 1)
            || keep_cb.is_some_and(|f| !unsafe { f(keep_arg, h, r) })
        {
            continue;
        }
        let k = unsafe { *hr.key.add(r as usize) };
        if text {
            let d = unsafe { &*hr.dict };
            let off0 = unsafe { *d.off.add(k as usize) };
            let off1 = unsafe { *d.off.add((k as usize) + 1) };
            unsafe { put_str_cb(ctx, n, d.bytes.add(off0 as usize), off1 - off0) };
        } else {
            unsafe { put_i64_cb(ctx, n, k) };
        }
        n += 1;
        if n == vec_len {
            unsafe { flush_cb(ctx, n as u16) };
            n = 0;
        }
    }
    if n > 0 {
        unsafe { flush_cb(ctx, n as u16) };
    }
}

/// Computes `cube_group_acc` for group `r` of histogram `h`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_cube_group_acc(
    aggs: *const CubeAggFlatC,
    naggs: c_int,
    h: *const SiftSrcHistC,
    r: u32,
    cbs: *const PredHostCbs,
    out: *mut AggAccC,
) -> bool {
    let hr = unsafe { &*h };
    let ru = r as usize;
    let null_group = hr.has_null && r == hr.ngroups.saturating_sub(1);
    let cnt = i64::from(unsafe { *hr.count.add(ru) });
    for j in 0..(naggs.max(0) as usize) {
        let g = unsafe { &*aggs.add(j) };
        let o = unsafe { out.add(j) };
        unsafe { *o = AggAccC::default() };
        let mut passes = true;
        for fi in 0..(g.nf.max(0) as usize) {
            if !unsafe { sift_rs_f1_pred_passes(g.f.add(fi), h, r, cbs) } {
                passes = false;
                break;
            }
        }
        if !passes {
            continue;
        }
        let gkind = g.kind as u32;
        if gkind == SAGG_COUNT_STAR {
            unsafe { (*o).n = cnt };
        } else if gkind == SAGG_COUNT_DISTINCT {
            continue;
        } else if g.linear {
            let m = g.slot as usize;
            let nn = i64::from(unsafe { *hr.nn[m].add(ru) });
            let sum = unsafe { *hr.sum[m].add(ru) };
            let lo = unsafe { *hr.min[m].add(ru) };
            let hi = unsafe { *hr.max[m].add(ru) };
            if !unsafe { sift_f1_line_acc(g.lin, nn, sum, lo, hi, o) } {
                return false;
            }
        } else if g.slot < 0 {
            unsafe { (*o).n = if null_group { 0 } else { cnt } };
        } else {
            let m = g.slot as usize;
            let nn = i64::from(unsafe { *hr.nn[m].add(ru) });
            if gkind == SAGG_COUNT {
                unsafe { (*o).n = nn };
            } else if gkind == SAGG_MIN || gkind == SAGG_MAX {
                let imin = unsafe { *hr.min[m].add(ru) };
                let imax = unsafe { *hr.max[m].add(ru) };
                extreme_acc(
                    g.is_float,
                    gkind == SAGG_MIN,
                    nn,
                    imin,
                    imax,
                    0.0,
                    0.0,
                    unsafe { &mut *o },
                );
            } else {
                let isum = if g.is_float {
                    0
                } else {
                    unsafe { *hr.sum[m].add(ru) }
                };
                let fsum = if g.is_float {
                    unsafe { *hr.sumf[m].add(ru) }
                } else {
                    0.0
                };
                unsafe { sift_f1_sum_acc(g.is_float, nn, isum, fsum, o) };
            }
        }
    }
    true
}

/// Evaluates `cube_global_acc` for a non-sketch, non-COUNT(*)/DISTINCT aggregate from `SiftSrcUnitAggC`.
///
/// # Safety
/// `g`, `z`, `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_cube_global_acc(
    g: *const CubeAggFlatC,
    z: *const SiftSrcUnitAggC,
    nrow: i64,
    out: *mut AggAccC,
) -> bool {
    let gr = unsafe { &*g };
    let zr = unsafe { &*z };
    if zr.nvals != nrow || zr.loose {
        return false;
    }
    let n = zr.nvals - zr.nnull;
    if gr.linear {
        return (n == 0 || (zr.has_sums && zr.has_minmax))
            && unsafe {
                sift_f1_line_acc(gr.lin, n, i128_from_words(zr.sum), zr.min, zr.max, out)
            };
    }
    let gkind = gr.kind as u32;
    if gkind == SAGG_COUNT {
        unsafe { (*out).n = n };
        return true;
    }
    if gkind == SAGG_SUM || gkind == SAGG_AVG {
        if n > 0 && !gr.is_float && !zr.has_sums {
            return false;
        }
        unsafe { sift_f1_sum_acc(gr.is_float, n, i128_from_words(zr.sum), zr.sum_f, out) };
        return true;
    }
    if n > 0 && !zr.has_minmax {
        return false;
    }
    extreme_acc(
        gr.is_float,
        gkind == SAGG_MIN,
        n,
        zr.min,
        zr.max,
        zr.min_f,
        zr.max_f,
        unsafe { &mut *out },
    );
    true
}

/// Computes `cell_keep[0..h.ngroups]` for calendar histogram cells in `cube_fold_hist`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_cube_cal_keep(
    h: *const SiftSrcHistC,
    pred: *const SiftF1PredC,
    npred: c_int,
    hist_leaf: c_int,
    cal_type: u32,
    cbs: *const PredHostCbs,
    cell_keep: *mut bool,
) -> bool {
    let hr = unsafe { &*h };
    for r in 0..hr.ngroups {
        let is_null = hr.has_null && r == hr.ngroups.saturating_sub(1);
        let mut v = SF1V_ALL;
        for i in 0..(npred.max(0) as usize) {
            let p = unsafe { pred.add(i) };
            if unsafe { (*p).leaf } == hist_leaf {
                let pv = if is_null {
                    if unsafe { sift_rs_f1_pred_passes(p, h, r, cbs) } {
                        SF1V_ALL
                    } else {
                        SF1V_NONE
                    }
                } else {
                    unsafe { sift_rs_f1_pred_cell(p, cal_type, h, r, cbs) }
                };
                v = v.min(pv);
            }
        }
        if v == SF1V_SOME && unsafe { *hr.count.add(r as usize) } > 0 {
            return false;
        }
        unsafe { *cell_keep.add(r as usize) = v == SF1V_ALL };
    }
    true
}

/// Runs the dry-run check + batched group emission loop for both `cube_fold_groups` and `cube_fold_rollup`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_cube_fold_loop(
    aggs: *const CubeAggFlatC,
    naggs: c_int,
    h: *const SiftSrcHistC,
    cbs: *const PredHostCbs,
    acc: *mut AggAccC,
    vec_len: u32,
    kept_cb: Option<unsafe extern "C" fn(ctx: *mut c_void, r: u32) -> bool>,
    put_key_cb: Option<unsafe extern "C" fn(ctx: *mut c_void, r: u32, row: c_int)>,
    flush_cb: unsafe extern "C" fn(ctx: *mut c_void, n: u16),
    ctx: *mut c_void,
) -> bool {
    let hr = unsafe { &*h };
    let naggs_u = naggs.max(0) as usize;
    for r in 0..hr.ngroups {
        if unsafe { *hr.count.add(r as usize) } > 0
            && !unsafe { sift_rs_eng_cube_group_acc(aggs, naggs, h, r, cbs, acc) }
        {
            return false;
        }
    }
    let mut n = 0u32;
    for r in 0..hr.ngroups {
        if unsafe { *hr.count.add(r as usize) } == 0
            || kept_cb.is_some_and(|f| !unsafe { f(ctx, r) })
        {
            continue;
        }
        if let Some(put) = put_key_cb {
            unsafe { put(ctx, r, n as c_int) };
        }
        unsafe {
            sift_rs_eng_cube_group_acc(aggs, naggs, h, r, cbs, acc.add((n as usize) * naggs_u))
        };
        n += 1;
        if n == vec_len {
            unsafe { flush_cb(ctx, n as u16) };
            n = 0;
        }
    }
    if n > 0 {
        unsafe { flush_cb(ctx, n as u16) };
    }
    true
}

/// Packs one tuple's key columns from `SiftSrcRollupC` into `kdata`/`kvalid` (`sift_f1_rollup_put`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_rollup_put(
    r: *const SiftSrcRollupC,
    nkeys: c_int,
    kdim: *const c_int,
    key_text: *const bool,
    kdata: *const *mut c_void,
    kvalid: *mut u64,
    vec_words: usize,
    t: u32,
    row: c_int,
) {
    let rr = unsafe { &*r };
    let nkeys_u = nkeys.max(0) as usize;
    let ru = row as usize;
    let tu = t as usize;
    if row == 0 {
        for i in 0..(nkeys_u * vec_words) {
            unsafe { *kvalid.add(i) = 0 };
        }
    }
    for k in 0..nkeys_u {
        let j = unsafe { *kdim.add(k) } as usize;
        if !rr.isnull[j].is_null() && unsafe { *rr.isnull[j].add(tu) } != 0 {
            continue;
        }
        let v = unsafe { *rr.key[j].add(tu) };
        unsafe { *kvalid.add(k * vec_words + (ru >> 6)) |= 1u64 << (ru & 63) };
        if unsafe { *key_text.add(k) } {
            let d = unsafe { &*rr.dict[j] };
            let vu = v as usize;
            let off0 = unsafe { *d.off.add(vu) };
            let off1 = unsafe { *d.off.add(vu + 1) };
            let sv = unsafe { SiftStrViewC::make(d.bytes.add(off0 as usize), off1 - off0) };
            let dst = unsafe { (*kdata.add(k)).cast::<SiftStrViewC>() };
            unsafe { *dst.add(ru) = sv };
        } else {
            let dst = unsafe { (*kdata.add(k)).cast::<i64>() };
            unsafe { *dst.add(ru) = v };
        }
    }
}
