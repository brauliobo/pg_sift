//! Rust orchestration for Format 1 LATERAL unnest bitmask prep, test-flag materialization,
//! rollup cube binding, and fused cohort arm merging (`f1_engine/store_ops_unnest*.c`).

use core::ffi::{c_int, c_void};

use sift_abi::agg::{
    SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SVEC_I64, SVEC_STRVIEW,
};

use crate::r3_f1_bm_ffi::f1_engine::preagg_orch::{AggAccC, SiftSrcRollupC, extreme_acc};
use crate::r3_f1_bm_ffi::f1_engine::unnest::sift_rs_eng_unnest_apply_need;

const SAGG_SRC_ELEM: c_int = 2;
const UN_ROWS_ONLY: c_int = -1;
const SIFT_F1_MAX_ELEM_COLS: usize = 16;

unsafe extern "C" {
    fn sift_f1_sum_acc(is_float: bool, n: i64, isum: i128, fsum: f64, out: *mut AggAccC);
}

/// C-ABI mirror of `SiftF1ElemSpec` (`src/col/f1/store_ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1ElemSpecC {
    pub objects: bool,
    pub _pad0: [u8; 3],
    pub image: c_int,
    pub null_arrays: bool,
    pub none_is_null: bool,
    pub _pad1: [u8; 2],
    pub group_leaf: c_int,
    pub nchild: c_int,
    pub child_leaf: [c_int; SIFT_F1_MAX_ELEM_COLS],
    pub child_type: [c_int; SIFT_F1_MAX_ELEM_COLS],
    pub child_kind: [bool; SIFT_F1_MAX_ELEM_COLS],
    pub child_null_raises: [bool; SIFT_F1_MAX_ELEM_COLS],
    pub child_int_bits: [u8; SIFT_F1_MAX_ELEM_COLS],
}

/// C-ABI mirror of `SiftAggInCol` (`src/agg/batch_source.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAggInColC {
    pub attno: i16,
    pub _pad0: u16,
    pub typid: u32,
    pub vtype: c_int,
    pub scale: i16,
    pub prec: u8,
    pub _pad1: u8,
    pub path: *const c_void,
    pub numeric_match: *const c_void,
    pub jsonb_cast: bool,
    pub jint: bool,
    pub _pad2: [u8; 6],
}

/// Initializes batch active bitmask and unions stream/raises poison words.
///
/// # Safety
/// All non-null pointers must have at least `words = (n + 63) / 64` elements.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_unnest_prep_mask(
    n: c_int,
    src_mask: *const u64,
    dst_mask: *mut u64,
    poison_out: *mut u64,
    has_eb: bool,
    stream_poisons: *const *const u64,
    nst: c_int,
    raises: *const *const u64,
    bqcol: *const c_int,
    nbq: c_int,
) {
    let nu = n.max(0) as usize;
    let words = (nu + 63) / 64;
    for w in 0..words {
        let mut m = if !src_mask.is_null() {
            unsafe { *src_mask.add(w) }
        } else {
            u64::MAX
        };
        if w + 1 == words && (nu & 63) != 0 {
            m &= (1u64 << (nu & 63)) - 1;
        }
        unsafe { *dst_mask.add(w) = m };
    }
    if has_eb {
        for w in 0..words {
            let mut p = 0u64;
            for s in 0..(nst.max(0) as usize) {
                p |= unsafe { *(*stream_poisons.add(s)).add(w) };
            }
            if !raises.is_null() {
                for c in 0..(nbq.max(0) as usize) {
                    let col = unsafe { *bqcol.add(c) };
                    if col >= 0 {
                        let rp = unsafe { *raises.add(col as usize) };
                        if !rp.is_null() {
                            p |= unsafe { *rp.add(w) };
                        }
                    }
                }
            }
            unsafe { *poison_out.add(w) = p };
        }
    }
}

/// Applies all `ntests` row-test needs and populates `flag_data`/`flag_valid` arrays.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_unnest_apply_tests(
    n: u32,
    ntests: c_int,
    needs: *const c_int,
    nullables: *const bool,
    flag_needed: *const bool,
    held: *const u64,
    yes_arr: *const *const u64,
    known_arr: *const *const u64,
    mask: *mut u64,
    flag_data: *const *mut i64,
    flag_valid: *const *mut u64,
) {
    let words = (n + 63) / 64;
    for k in 0..(ntests.max(0) as usize) {
        let need = unsafe { *needs.add(k) };
        let nullable = unsafe { *nullables.add(k) };
        let yes = unsafe { *yes_arr.add(k) };
        let known = unsafe { *known_arr.add(k) };
        unsafe { sift_rs_eng_unnest_apply_need(need, nullable, words, held, yes, known, mask) };
        if !unsafe { *flag_needed.add(k) } {
            continue;
        }
        let fd = unsafe { *flag_data.add(k) };
        let fv = unsafe { *flag_valid.add(k) };
        for r in 0..(n as usize) {
            let bit = (unsafe { *yes.add(r >> 6) } >> (r & 63)) & 1;
            unsafe { *fd.add(r) = bit as i64 };
        }
        for w in 0..(words as usize) {
            let hv = unsafe { *held.add(w) };
            let kv = if nullable {
                unsafe { *known.add(w) }
            } else {
                u64::MAX
            };
            unsafe { *fv.add(w) = hv & kv };
        }
    }
}

/// Emits all held rows in `SIFT_UN_BATCH` chunks and invokes `heap_cb` for unheld rows.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_unnest_emit_tested(
    n: u32,
    batch_max: u32,
    gather_none: u32,
    mask: *const u64,
    held: *const u64,
    pidx: *mut u32,
    eidx: *mut u32,
    emit_cb: unsafe extern "C" fn(ctx: *mut c_void, m: u32),
    heap_cb: unsafe extern "C" fn(ctx: *mut c_void, row: u32),
    ctx: *mut c_void,
) {
    let words = ((n + 63) / 64) as usize;
    let mut m = 0u32;
    for w in 0..words {
        let mut bits = unsafe { *mask.add(w) & *held.add(w) };
        while bits != 0 {
            let b = bits.trailing_zeros();
            bits &= bits - 1;
            unsafe {
                *pidx.add(m as usize) = (w as u32) * 64 + b;
                *eidx.add(m as usize) = gather_none;
            }
            m += 1;
            if m == batch_max {
                unsafe { emit_cb(ctx, m) };
                m = 0;
            }
        }
    }
    if m > 0 {
        unsafe { emit_cb(ctx, m) };
    }
    for w in 0..words {
        let mut bits = unsafe { *mask.add(w) & !*held.add(w) };
        while bits != 0 {
            let b = bits.trailing_zeros();
            bits &= bits - 1;
            unsafe { heap_cb(ctx, (w as u32) * 64 + b) };
        }
    }
}

/// Pure-Rust `un_cube_bind` (binds element rollup dims & measures).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_un_cube_bind(
    r: *const SiftSrcRollupC,
    nel: c_int,
    dims_mask: u64,
    elem_leaf: *const c_int,
    elem_vtype: *const c_int,
    cdim_out: *mut c_int,
    naggs: c_int,
    agg_kind: *const c_int,
    agg_src: *const c_int,
    agg_slot: *const c_int,
    agg_is_f64: *const bool,
    meas_out: *mut c_int,
) -> bool {
    let rr = unsafe { &*r };
    let ndims = rr.ndims.max(0) as usize;
    let nmeas = rr.nmeas.max(0) as usize;
    let find_dim = |leaf: c_int| -> c_int {
        for d in 0..ndims {
            if rr.dim[d] == leaf {
                return d as c_int;
            }
        }
        -1
    };
    let find_meas = |leaf: c_int| -> c_int {
        for m in 0..nmeas {
            if rr.meas[m] == leaf {
                return m as c_int;
            }
        }
        -1
    };
    for e in 0..(nel.max(0) as usize) {
        if ((dims_mask >> e) & 1) == 0 {
            continue;
        }
        let t = unsafe { *elem_vtype.add(e) } as u32;
        let d = find_dim(unsafe { *elem_leaf.add(e) });
        unsafe { *cdim_out.add(e) = d };
        if d < 0
            || (t != SVEC_STRVIEW && t != SVEC_I64)
            || (!rr.dict[d as usize].is_null()) != (t == SVEC_STRVIEW)
        {
            return false;
        }
    }
    for j in 0..(naggs.max(0) as usize) {
        let kind = unsafe { *agg_kind.add(j) } as u32;
        let src = unsafe { *agg_src.add(j) };
        if kind == SAGG_COUNT_DISTINCT || (kind != SAGG_COUNT_STAR && src != SAGG_SRC_ELEM) {
            return false;
        }
        let leaf = if kind == SAGG_COUNT_STAR {
            -1
        } else {
            unsafe { *elem_leaf.add(*agg_slot.add(j) as usize) }
        };
        let flt = unsafe { *agg_is_f64.add(j) };
        let d = if leaf >= 0 { find_dim(leaf) } else { -1 };
        let m = if leaf >= 0 { find_meas(leaf) } else { -1 };
        let slot = if kind == SAGG_COUNT_STAR {
            UN_ROWS_ONLY
        } else if kind == SAGG_COUNT && d >= 0 {
            -2 - d
        } else {
            m
        };
        unsafe { *meas_out.add(j) = slot };
        if slot < 0 || kind == SAGG_COUNT {
            if slot == -1 && kind != SAGG_COUNT_STAR {
                return false;
            }
        } else {
            let mu = m as usize;
            if kind == SAGG_MIN || kind == SAGG_MAX {
                let ok = if flt {
                    !rr.minf[mu].is_null() && !rr.maxf[mu].is_null()
                } else {
                    !rr.min[mu].is_null() && !rr.max[mu].is_null()
                };
                if !ok {
                    return false;
                }
            } else {
                let ok = if flt {
                    !rr.sumf[mu].is_null()
                } else {
                    !rr.sum[mu].is_null()
                };
                if !ok {
                    return false;
                }
            }
        }
    }
    true
}

/// Splits `mask` into `heap = mask & poison` and `mask &= !heap`, returning popcount of `mask`.
///
/// # Safety
/// All pointers must have at least `(n + 63) / 64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_unnest_bq_split(
    n: u32,
    mask: *mut u64,
    poison: *const u64,
    heap_out: *mut u64,
) -> u32 {
    let words = ((n + 63) / 64) as usize;
    let mut active = 0u32;
    for w in 0..words {
        let m = unsafe { *mask.add(w) };
        let h = m & unsafe { *poison.add(w) };
        let keep = m & !h;
        unsafe {
            *heap_out.add(w) = h;
            *mask.add(w) = keep;
        }
        active += keep.count_ones();
    }
    active
}

/// Walks every set bit in `bits[0..(n+63)/64)` and invokes `cb(ctx, row)`.
///
/// # Safety
/// `bits` must have at least `(n + 63) / 64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_unnest_walk_bits(
    n: u32,
    bits: *const u64,
    cb: unsafe extern "C" fn(ctx: *mut c_void, row: u32),
    ctx: *mut c_void,
) {
    let words = ((n + 63) / 64) as usize;
    for w in 0..words {
        let mut b = unsafe { *bits.add(w) };
        while b != 0 {
            let bit = b.trailing_zeros();
            b &= b - 1;
            unsafe { cb(ctx, (w as u32) * 64 + bit) };
        }
    }
}

/// Merges one unnest arm's input columns and optional element spec into the shared cohort scan.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_unnest_union_arm(
    in_cols: *mut SiftAggInColC,
    in_ncols: *mut c_int,
    max_cols: c_int,
    arm_cols: *const SiftAggInColC,
    arm_ncols: c_int,
    col_map: *mut c_int,
    has_elems: bool,
    elems_io: *mut bool,
    es_io: *mut SiftF1ElemSpecC,
    arm_es: *const SiftF1ElemSpecC,
    child_map: *mut c_int,
    path_eq: unsafe extern "C" fn(*const c_void, *const c_void) -> bool,
) -> bool {
    let mut nc = unsafe { *in_ncols };
    let mut cols_tmp = Vec::with_capacity(max_cols.max(0) as usize);
    for j in 0..(nc.max(0) as usize) {
        cols_tmp.push(unsafe { *in_cols.add(j) });
    }
    for i in 0..(arm_ncols.max(0) as usize) {
        let c = unsafe { *arm_cols.add(i) };
        let mut idx = -1;
        for (j, a) in cols_tmp.iter().enumerate() {
            if a.attno == c.attno
                && a.typid == c.typid
                && a.vtype == c.vtype
                && a.scale == c.scale
                && a.prec == c.prec
                && a.jsonb_cast == c.jsonb_cast
                && unsafe { path_eq(a.path, c.path) }
            {
                idx = j as c_int;
                break;
            }
        }
        if idx < 0 {
            if nc >= max_cols {
                return false;
            }
            idx = nc;
            nc += 1;
            cols_tmp.push(c);
        }
        unsafe { *col_map.add(i) = idx };
    }
    let mut enext = unsafe { *es_io };
    let mut elems = unsafe { *elems_io };
    if has_elems {
        let ae = unsafe { &*arm_es };
        if elems
            && (enext.group_leaf != ae.group_leaf
                || enext.objects != ae.objects
                || enext.image != ae.image
                || enext.null_arrays != ae.null_arrays
                || enext.none_is_null != ae.none_is_null)
        {
            return false;
        }
        if !elems {
            enext = SiftF1ElemSpecC {
                objects: ae.objects,
                _pad0: [0; 3],
                image: ae.image,
                null_arrays: ae.null_arrays,
                none_is_null: ae.none_is_null,
                _pad1: [0; 2],
                group_leaf: ae.group_leaf,
                nchild: 0,
                child_leaf: [0; SIFT_F1_MAX_ELEM_COLS],
                child_type: [0; SIFT_F1_MAX_ELEM_COLS],
                child_kind: [false; SIFT_F1_MAX_ELEM_COLS],
                child_null_raises: [false; SIFT_F1_MAX_ELEM_COLS],
                child_int_bits: [0; SIFT_F1_MAX_ELEM_COLS],
            };
        }
        for c in 0..(ae.nchild.max(0) as usize) {
            let mut idx = -1;
            for j in 0..(enext.nchild.max(0) as usize) {
                if enext.child_leaf[j] == ae.child_leaf[c]
                    && enext.child_type[j] == ae.child_type[c]
                    && enext.child_kind[j] == ae.child_kind[c]
                    && enext.child_int_bits[j] == ae.child_int_bits[c]
                    && enext.child_null_raises[j] == ae.child_null_raises[c]
                {
                    idx = j as c_int;
                    break;
                }
            }
            if idx < 0 {
                if enext.nchild >= SIFT_F1_MAX_ELEM_COLS as c_int {
                    return false;
                }
                idx = enext.nchild;
                let u = idx as usize;
                enext.nchild += 1;
                enext.child_leaf[u] = ae.child_leaf[c];
                enext.child_type[u] = ae.child_type[c];
                enext.child_kind[u] = ae.child_kind[c];
                enext.child_int_bits[u] = ae.child_int_bits[c];
                enext.child_null_raises[u] = ae.child_null_raises[c];
            }
            unsafe { *child_map.add(c) = idx };
        }
        elems = true;
    }
    for (j, col) in cols_tmp.iter().enumerate() {
        unsafe { *in_cols.add(j) = *col };
    }
    unsafe {
        *in_ncols = nc;
        *es_io = enext;
        *elems_io = elems;
    }
    true
}

/// Runs the tuple-packing and cell-emission loop for `un_cube_offer`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_un_cube_run_tuples(
    r: *const SiftSrcRollupC,
    nel: c_int,
    dims_mask: u64,
    cdim: *const c_int,
    ev_data: *const *mut c_void,
    ev_valid: *const *mut u64,
    vec_len: u32,
    vec_words: usize,
    naggs: c_int,
    agg_kind: *const c_int,
    agg_is_f64: *const bool,
    meas: *const c_int,
    acc: *mut AggAccC,
    strview_cb: unsafe extern "C" fn(
        ctx: *mut c_void,
        e: c_int,
        row: u32,
        dict: *const c_void,
        code: u32,
    ),
    emit_cb: unsafe extern "C" fn(ctx: *mut c_void, n: u32),
    ctx: *mut c_void,
) {
    let rr = unsafe { &*r };
    let nel_u = nel.max(0) as usize;
    let naggs_u = naggs.max(0) as usize;
    let zero_valid = || {
        for e in 0..nel_u {
            let vp = unsafe { *ev_valid.add(e) };
            for w in 0..vec_words {
                unsafe { *vp.add(w) = 0 };
            }
        }
    };
    zero_valid();
    let mut n = 0u32;
    for t in 0..rr.ntuples {
        let tu = t as usize;
        let cnt = unsafe { *rr.count.add(tu) };
        if cnt == 0 {
            continue;
        }
        for e in 0..nel_u {
            if ((dims_mask >> e) & 1) == 0 {
                continue;
            }
            let d = unsafe { *cdim.add(e) } as usize;
            if !rr.isnull[d].is_null() && unsafe { *rr.isnull[d].add(tu) } != 0 {
                continue;
            }
            let k = unsafe { *rr.key[d].add(tu) };
            if !rr.dict[d].is_null() {
                unsafe { strview_cb(ctx, e as c_int, n, rr.dict[d].cast(), k as u32) };
            } else {
                let dp = unsafe { (*ev_data.add(e)).cast::<i64>() };
                unsafe { *dp.add(n as usize) = k };
            }
            let vp = unsafe { *ev_valid.add(e) };
            unsafe { *vp.add((n >> 6) as usize) |= 1u64 << (n & 63) };
        }
        for j in 0..naggs_u {
            let kind = unsafe { *agg_kind.add(j) } as u32;
            let m = unsafe { *meas.add(j) };
            let flt = unsafe { *agg_is_f64.add(j) };
            let out = unsafe { acc.add((n as usize) * naggs_u + j) };
            unsafe { *out = AggAccC::default() };
            if m == UN_ROWS_ONLY {
                unsafe { (*out).n = i64::from(cnt) };
            } else if m < UN_ROWS_ONLY {
                let dd = (-2 - m) as usize;
                let is_n = !rr.isnull[dd].is_null() && unsafe { *rr.isnull[dd].add(tu) } != 0;
                unsafe { (*out).n = if is_n { 0 } else { i64::from(cnt) } };
            } else {
                let mu = m as usize;
                let nn = i64::from(unsafe { *rr.nn[mu].add(tu) });
                if kind == SAGG_COUNT {
                    unsafe { (*out).n = nn };
                } else if kind == SAGG_MIN || kind == SAGG_MAX {
                    let imin = if flt {
                        0
                    } else {
                        unsafe { *rr.min[mu].add(tu) }
                    };
                    let imax = if flt {
                        0
                    } else {
                        unsafe { *rr.max[mu].add(tu) }
                    };
                    let fmin = if flt {
                        unsafe { *rr.minf[mu].add(tu) }
                    } else {
                        0.0
                    };
                    let fmax = if flt {
                        unsafe { *rr.maxf[mu].add(tu) }
                    } else {
                        0.0
                    };
                    extreme_acc(flt, kind == SAGG_MIN, nn, imin, imax, fmin, fmax, unsafe {
                        &mut *out
                    });
                } else {
                    let isum = if flt {
                        0
                    } else {
                        unsafe { *rr.sum[mu].add(tu) }
                    };
                    let fsum = if flt {
                        unsafe { *rr.sumf[mu].add(tu) }
                    } else {
                        0.0
                    };
                    unsafe { sift_f1_sum_acc(flt, nn, isum, fsum, out) };
                }
            }
        }
        n += 1;
        if n == vec_len {
            unsafe { emit_cb(ctx, n) };
            zero_valid();
            n = 0;
        }
    }
    if n > 0 {
        unsafe { emit_cb(ctx, n) };
    }
}
