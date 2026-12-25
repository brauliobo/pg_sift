use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;

use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred, ZoneVerdict};
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::preagg_elem::{
    CSiftPreaggPredBind, sift_agg_preagg_pred_on_dim, sift_agg_preagg_pred_partial_month_dim,
};
use crate::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_DATEBIN_DAY, SIFT_DATEBIN_MONTH,
    SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN, SIFT_PDIM_DATE_DAY, SIFT_PDIM_DATE_MONTH,
    SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_MONTH, SIFT_PREAGG_MAX_DIMS, cal_start_date_inner,
    pag_date_month, pag_floor_div, pag_month_first_day,
};
use crate::f2e_f2agg_ffi::preagg_scope::CSiftPreaggGroupHdr;

use super::*;

/// Initializes a `SiftPreaggElemBind` for an element/list preagg scan (`sift_agg_preagg_elem_bind_init`).
///
/// # Safety
/// `eb`, `spec`, and `o` must be valid pointers; `rdim` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_elem_bind_init(
    eb: *mut CSiftPreaggElemBind,
    spec: *const c_void,
    o: *const CSiftF2GranOffer,
    rdim: *const c_void,
    range_leaf: c_int,
    npred: c_int,
) -> bool {
    if eb.is_null() || o.is_null() {
        return false;
    }
    // SAFETY: zeroes `eb` and sets sentinel dims to `-1`.
    unsafe {
        ptr::write_bytes(eb, 0, 1);
        (*eb).vq_month_dim = -1;
        (*eb).range_month_dim = -1;
        (*eb).month_key_dim = -1;
    }
    // SAFETY: `eb` is valid.
    let ebr = unsafe { &mut *eb };
    // SAFETY: allocates `npred.max(1)` ints in `CurrentMemoryContext`.
    ebr.pred_dim = unsafe {
        host_alloc_in(
            ptr::null_mut(),
            (npred.max(1) as usize) * size_of::<c_int>(),
            4,
            false,
        )
    }
    .cast::<c_int>();
    // SAFETY: compiles vqual.
    ebr.vq = unsafe { sift_agg_preagg_vqual_compile(spec.cast(), o) };
    if ebr.vq.is_null() {
        return false;
    }
    // SAFETY: `ebr.vq` is non-null.
    let vqr = unsafe { &*ebr.vq };
    if vqr.nexcl > 0 {
        // SAFETY: allocates pred sets for exclusion predicates.
        ebr.excl_psets = unsafe {
            crate::f2e_f2agg_ffi::pred::sift_f2_pred_sets_new(ptr::null_mut(), vqr.nexcl)
        };
    }
    if !rdim.is_null() && !vqr.always_true {
        // SAFETY: `o` is valid.
        let rphys = unsafe { (*o).offer_leaf(range_leaf) };
        ebr.vq_implied = if rphys >= 0 {
            // SAFETY: `ebr.vq` and `rdim` are non-null.
            unsafe { sift_agg_preagg_vqual_implied(ebr.vq, rdim, rphys) }
        } else {
            false
        };
    }
    true
}

/// Extracts the calendar month id from cell `grp`'s dimension `dim` (`sift_agg_preagg_cell_month`).
///
/// # Safety
/// `cd` and `grp` must be valid pointers with `0 <= dim < SIFT_PREAGG_MAX_DIMS`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_cell_month(
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    dim: c_int,
) -> i32 {
    let d = dim as usize;
    // SAFETY: `cd` and `grp` are valid.
    let key = unsafe { (*grp).keys[d] };
    // SAFETY: `cd` is valid.
    let kind = unsafe { (*cd).dim_kind[d] };
    if kind == SIFT_PDIM_MONTH {
        key as i32
    } else if kind == SIFT_PDIM_INT64 {
        pag_date_month(key as i32)
    } else {
        pag_date_month(pag_floor_div(key, SIFT_DATEBIN_DAY) as i32)
    }
}

const CAL_VAL_CACHE_LEN: usize = 32;

#[derive(Copy, Clone)]
struct CalValCacheEntry {
    key: i64,
    stride: i64,
    trunc_ts: i64,
    d0: i32,
    kind_ds: u8,
    state: u8, // 0 = empty, 1 = None, 2 = non-finite, 3 = finite (`d0` valid)
}

impl CalValCacheEntry {
    const EMPTY: Self = Self {
        key: 0,
        stride: 0,
        trunc_ts: 0,
        d0: 0,
        kind_ds: 0,
        state: 0,
    };
}

thread_local! {
    /// Direct-mapped pure-math cache for `(key, stride, kind, date_source) -> (trunc_ts, d0)`.
    static CAL_VAL_CACHE: RefCell<[CalValCacheEntry; CAL_VAL_CACHE_LEN]> =
        const { RefCell::new([CalValCacheEntry::EMPTY; CAL_VAL_CACHE_LEN]) };
}

#[inline(never)]
fn cal_value_compute_and_cache(
    slot: usize,
    kind: u8,
    kind_ds: u8,
    key: i64,
    stride: i64,
    date_source: bool,
) -> (u8, i64, i32) {
    let ts_opt = if kind == SIFT_PDIM_MONTH {
        calendar_date_ts(i64::from(pag_month_first_day(key as i32)))
    } else if kind == SIFT_PDIM_INT64 && date_source {
        calendar_date_ts(key)
    } else {
        Some(key)
    };
    let (state, trunc_ts, d0) =
        match ts_opt.and_then(|ts| sift_f2_preagg::spec::calendar_trunc_cached(ts, stride)) {
            None => (1u8, 0i64, 0i32),
            Some(t) if ts_finite(t) => (3u8, t, pag_floor_div(t, SIFT_DATEBIN_DAY) as i32),
            Some(t) => (2u8, t, 0i32),
        };
    CAL_VAL_CACHE.with(|c| {
        c.borrow_mut()[slot] = CalValCacheEntry {
            key,
            stride,
            trunc_ts,
            d0,
            kind_ds,
            state,
        };
    });
    (state, trunc_ts, d0)
}

/// Fast inline helper for `sift_agg_preagg_cal_value`.
///
/// # Safety
/// `cd`, `grp`, and `out` must be valid pointers.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cal_value_inner(
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    dim: c_int,
    mut stride: i64,
    mut typid: u32,
    date_source: bool,
    check_tz: bool,
    out: *mut i64,
) -> bool {
    if cd.is_null() || grp.is_null() || out.is_null() || dim < 0 {
        return false;
    }
    let d = dim as usize;
    // SAFETY: `cd` and `grp` are valid.
    let kind = unsafe { (*cd).dim_kind[d] };
    // SAFETY: `grp` is valid.
    let key = unsafe { (*grp).keys[d] };
    if stride == 0 {
        stride = SIFT_DATEBIN_MONTH;
    }
    if typid == 0 {
        typid = DATEOID;
    }
    let kind_ds = kind | (u8::from(date_source) << 7);
    let slot =
        (((key as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (stride as u64) ^ u64::from(kind_ds))
            >> 59) as usize;
    let cached = CAL_VAL_CACHE.with(|c| {
        let e = c.borrow()[slot];
        (e.state != 0 && e.key == key && e.stride == stride && e.kind_ds == kind_ds)
            .then_some((e.state, e.trunc_ts, e.d0))
    });
    let (state, trunc_ts, mut d0) = match cached {
        Some(hit) => hit,
        None => cal_value_compute_and_cache(slot, kind, kind_ds, key, stride, date_source),
    };
    if state == 1 {
        return false;
    }
    if typid == DATEOID {
        if state != 3 {
            return false;
        }
        if check_tz {
            // SAFETY: validates timezone alignment on the backend thread.
            let Some(checked) = (unsafe { cal_start_date_inner(d0, stride) }) else {
                return false;
            };
            d0 = checked;
        }
        // SAFETY: `out` is valid.
        unsafe { *out = i64::from(d0) };
        return true;
    }
    // SAFETY: `out` is valid.
    unsafe { *out = trunc_ts };
    true
}

/// Computes the truncated calendar value for cell `grp` on dimension `dim`
/// (`sift_agg_preagg_cal_value`).
///
/// # Safety
/// `cd`, `grp`, and `out` must be valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_cal_value(
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    dim: c_int,
    stride: i64,
    typid: u32,
    date_source: bool,
    check_tz: bool,
    out: *mut i64,
) -> bool {
    // SAFETY: forwards to `cal_value_inner`.
    unsafe { cal_value_inner(cd, grp, dim, stride, typid, date_source, check_tz, out) }
}

/// Evaluates a date comparison predicate against whole calendar month `month_id`
/// (`sift_agg_preagg_month_pred_verdict`).
///
/// # Safety
/// `p` must be a valid `SiftColPred` pointer.
pub(crate) unsafe fn sift_agg_preagg_month_pred_verdict(
    p: *const SiftColPred,
    month_id: i32,
) -> ZoneVerdict {
    if p.is_null() {
        return ZoneVerdict::ZMaybe;
    }
    let lo = i64::from(pag_month_first_day(month_id));
    let hi = i64::from(pag_month_first_day(month_id + 1)) - 1;
    // SAFETY: `p` is non-null.
    let pr = unsafe { &*p };
    let c = if pr.nvals > 0 && !pr.vals.is_null() {
        // SAFETY: `pr.vals[0]` holds integer date value.
        unsafe { (*pr.vals).v.i }
    } else {
        0
    };
    match pr.op {
        SIFT_COLOP_LT => {
            if hi < c {
                ZoneVerdict::ZAll
            } else if lo >= c {
                ZoneVerdict::ZNone
            } else {
                ZoneVerdict::ZMaybe
            }
        }
        SIFT_COLOP_LE => {
            if hi <= c {
                ZoneVerdict::ZAll
            } else if lo > c {
                ZoneVerdict::ZNone
            } else {
                ZoneVerdict::ZMaybe
            }
        }
        SIFT_COLOP_GT => {
            if lo > c {
                ZoneVerdict::ZAll
            } else if hi <= c {
                ZoneVerdict::ZNone
            } else {
                ZoneVerdict::ZMaybe
            }
        }
        SIFT_COLOP_GE => {
            if lo >= c {
                ZoneVerdict::ZAll
            } else if hi < c {
                ZoneVerdict::ZNone
            } else {
                ZoneVerdict::ZMaybe
            }
        }
        _ => ZoneVerdict::ZMaybe,
    }
}

/// Finds the finest refining calendar dimension for `phys_leaf` (`sift_agg_preagg_find_cal_dim`).
///
/// # Safety
/// `o` and `cd` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_find_cal_dim(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    raw_leaf: c_int,
    phys_leaf: c_int,
    target_stride: i64,
    origin: i64,
    date_source: bool,
) -> c_int {
    if cd.is_null() || phys_leaf < 0 {
        return -1;
    }
    // SAFETY: `cd` is non-null.
    let cdr = unsafe { &*cd };
    let mut best = -1i32;
    let mut best_rank = 99i32;

    for d in 0..usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS) {
        let kind = cdr.dim_kind[d];
        let rank = cal_dim_rank(kind);
        if c_int::from(cdr.dim_leaf[d]) != phys_leaf || rank >= best_rank {
            continue;
        }
        let ok = if kind == SIFT_PDIM_INT64 {
            if raw_leaf >= 0 && !o.is_null() {
                // SAFETY: `o.schema.cols[raw_leaf]` is valid.
                let t = unsafe {
                    (*(*(*o).schema)
                        .cols
                        .cast::<SiftColDef>()
                        .add(raw_leaf as usize))
                    .col_type
                };
                if date_source {
                    t == SIFT_COLT_DATE
                } else {
                    t == SIFT_COLT_TIMESTAMP || t == SIFT_COLT_TIMESTAMPTZ
                }
            } else {
                date_source
            }
        } else if kind == SIFT_PDIM_MONTH {
            date_source && origin == 0 && trunc_refines(SIFT_DATEBIN_MONTH, target_stride)
        } else {
            let stride = trunc_stride(kind);
            stride != 0
                && trunc_is_date(kind) == date_source
                && trunc_refines(stride, target_stride)
                && (origin == 0 || (stride > 0 && target_stride > 0 && origin % stride == 0))
        };
        if ok {
            best = d as i32;
            best_rank = rank;
        }
    }
    best
}

pub(super) unsafe fn vqual_cell_verdict(
    vq: &CSiftPreaggVqual,
    cd: &CSiftPreaggCubeDesc,
    grp: &CSiftPreaggGroupHdr,
    dim: c_int,
) -> ZoneVerdict {
    let d = dim as usize;
    let kind = cd.dim_kind[d];
    if is_date_day_dim(kind) {
        if kind == SIFT_PDIM_DATE_DAY && !ts_finite(grp.keys[d]) {
            return ZoneVerdict::ZMaybe;
        }
        let day = cell_day(cd, grp, d);
        if day == i32::MIN || day == i32::MAX {
            return ZoneVerdict::ZMaybe;
        }
        let day64 = i64::from(day);
        for s in 0..vq.nspans.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as c_int) as usize {
            if day64 >= vq.lo[s] && day64 <= vq.hi[s] {
                return ZoneVerdict::ZAll;
            }
        }
        return ZoneVerdict::ZNone;
    }
    if kind == SIFT_PDIM_DATE_MONTH && !ts_finite(grp.keys[d]) {
        return ZoneVerdict::ZMaybe;
    }
    // SAFETY: `cd` and `grp` are valid references.
    let mid = unsafe { sift_agg_preagg_cell_month(cd, grp, dim) };
    // SAFETY: `vq` is valid.
    unsafe { sift_agg_preagg_vqual_month(ptr::from_ref(vq).cast::<c_void>(), mid) }
}

/// Binds predicates, calendar keys, range dim, and vqual dims onto cube `cd`
/// (`sift_agg_preagg_elem_bind_cube`).
///
/// # Safety
/// All pointers must match `sift_agg_preagg_elem_bind_cube`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_elem_bind_cube(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    preds: *const SiftColPred,
    npred: c_int,
    pbind: *const CSiftPreaggPredBind,
    range_leaf: c_int,
    month_leaf: c_int,
    eb: *mut CSiftPreaggElemBind,
    score_io: *mut c_int,
) {
    if o.is_null() || cd.is_null() || pbind.is_null() || eb.is_null() || score_io.is_null() {
        return;
    }
    // SAFETY: pointers are non-null.
    let or = unsafe { &*o };
    // SAFETY: `cd` is valid.
    let cdr = unsafe { &*cd };
    // SAFETY: `pbind` is valid.
    let pbr = unsafe { &*pbind };
    // SAFETY: `eb` is valid.
    let ebr = unsafe { &mut *eb };
    // SAFETY: `score_io` is valid.
    let score = unsafe { &mut *score_io };

    let target_stride = if ebr.cal_stride != 0 {
        ebr.cal_stride
    } else {
        SIFT_DATEBIN_MONTH
    };
    let date_source = if ebr.cal_stride != 0 {
        ebr.cal_date_source
    } else {
        true
    };
    let ndims = usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS);
    // SAFETY: `or.schema` is valid.
    let cols = unsafe { (*or.schema).cols }.cast::<SiftColDef>();

    for k in 0..npred.max(0) as usize {
        // SAFETY: `k < npred`.
        unsafe { *ebr.pred_dim.add(k) = -1 };
        // SAFETY: `k < npred` and `pbr.implied` is valid.
        let nf_set = unsafe { *pbr.pred_nf_dim.add(k) >= 0 };
        // SAFETY: non-throwing bitmapset check.
        let implied = unsafe { sift_f2e_pg_bms_is_member(k as c_int, pbr.implied) };
        if nf_set || implied {
            continue;
        }
        // SAFETY: `k < npred`.
        let pk = unsafe { preds.add(k) };
        // SAFETY: `pk` is valid.
        let pcol = unsafe { (*pk).col };
        // SAFETY: `pcol` indexes `or.phys`.
        let leaf = unsafe { or.offer_leaf(pcol) };
        let mut best_rank = 99i32;
        if leaf >= 0 {
            // SAFETY: `pcol` indexes `cols`.
            let def = unsafe { cols.add(pcol as usize) };
            for d in 0..ndims {
                if c_int::from(cdr.dim_leaf[d]) == leaf {
                    // SAFETY: `def` and `pk` are valid.
                    if unsafe { sift_agg_preagg_pred_on_dim(def, pk, u32::from(cdr.dim_kind[d])) } {
                        let rank = cal_dim_rank(cdr.dim_kind[d]);
                        // SAFETY: `k < npred`.
                        let cur = unsafe { *ebr.pred_dim.add(k) };
                        if cur < 0 || rank < best_rank {
                            // SAFETY: `k < npred`.
                            unsafe { *ebr.pred_dim.add(k) = d as c_int };
                            best_rank = rank;
                        }
                    }
                }
            }
        }
        // SAFETY: `k < npred`.
        if unsafe { *ebr.pred_dim.add(k) } < 0 {
            let mut partial_month = false;
            if leaf >= 0 {
                // SAFETY: `pcol` indexes `cols`.
                let def = unsafe { cols.add(pcol as usize) };
                for d in 0..ndims {
                    if c_int::from(cdr.dim_leaf[d]) == leaf {
                        // SAFETY: `def` and `pk` are valid.
                        if unsafe {
                            sift_agg_preagg_pred_partial_month_dim(
                                def,
                                pk,
                                u32::from(cdr.dim_kind[d]),
                            )
                        } {
                            partial_month = true;
                            break;
                        }
                    }
                }
            }
            // SAFETY: `pk` is valid.
            let op = unsafe { (*pk).op };
            *score += if partial_month {
                50
            } else if op == SIFT_COLOP_ISNULL || op == SIFT_COLOP_NOTNULL {
                200
            } else {
                1000
            };
        }
    }

    ebr.range_month_dim = if range_leaf >= 0 {
        // SAFETY: `range_leaf` indexes `or.phys`.
        let rphys = unsafe { or.offer_leaf(range_leaf) };
        // SAFETY: finds calendar dim.
        unsafe {
            sift_agg_preagg_find_cal_dim(o, cd, range_leaf, rphys, SIFT_DATEBIN_MONTH, 0, true)
        }
    } else {
        -1
    };
    if range_leaf >= 0
        && (ebr.range_month_dim < 0
            || (ebr.range_day_only && !is_date_day_dim(cdr.dim_kind[ebr.range_month_dim as usize])))
    {
        *score += 50;
    }

    ebr.month_key_dim = if month_leaf >= 0 {
        // SAFETY: `month_leaf` indexes `or.phys`.
        let mphys = unsafe { or.offer_leaf(month_leaf) };
        // SAFETY: finds calendar dim.
        unsafe {
            sift_agg_preagg_find_cal_dim(o, cd, month_leaf, mphys, target_stride, 0, date_source)
        }
    } else {
        -1
    };
    if month_leaf >= 0 && ebr.month_key_dim < 0 {
        *score += 50;
    }

    if !ebr.vq.is_null() {
        // SAFETY: `ebr.vq` is non-null.
        let vqr = unsafe { &*ebr.vq };
        ebr.vq_month_dim = if !vqr.always_true && !ebr.vq_implied && vqr.vartype == DATEOID {
            // SAFETY: finds calendar dim for `vqr.leaf`.
            unsafe {
                sift_agg_preagg_find_cal_dim(o, cd, -1, vqr.leaf, SIFT_DATEBIN_MONTH, 0, true)
            }
        } else {
            -1
        };
        if !vqr.always_true && !ebr.vq_implied && ebr.vq_month_dim < 0 {
            *score += 50;
        }
        for k in 0..vqr.nexcl.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as c_int) as usize {
            let ep = &vqr.excl[k];
            // SAFETY: `ep.col` indexes `or.phys`.
            let leaf = unsafe { or.offer_leaf(ep.col) };
            let mut best_rank = 99i32;
            ebr.excl_dim[k] = -1;
            if leaf >= 0 {
                // SAFETY: `ep.col` indexes `cols`.
                let def = unsafe { cols.add(ep.col as usize) };
                for d in 0..ndims {
                    if c_int::from(cdr.dim_leaf[d]) == leaf {
                        // SAFETY: `def` and `ep` are valid.
                        if unsafe {
                            sift_agg_preagg_pred_on_dim(def, ep, u32::from(cdr.dim_kind[d]))
                        } {
                            let rank = cal_dim_rank(cdr.dim_kind[d]);
                            if ebr.excl_dim[k] < 0 || rank < best_rank {
                                ebr.excl_dim[k] = d as c_int;
                                best_rank = rank;
                            }
                        }
                    }
                }
            }
            if ebr.excl_dim[k] < 0 {
                *score += 1000;
            }
        }
        for k in 0..vqr.ndpred.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as c_int) as usize {
            let dp = &vqr.dpred[k];
            // SAFETY: `dp.col` indexes `or.phys`.
            let leaf = unsafe { or.offer_leaf(dp.col) };
            ebr.dpred_dim[k] = if leaf >= 0 {
                // SAFETY: finds `SIFT_PDIM_DICT32` dim.
                unsafe { sift_agg_preagg_find_dim_kind(cd, leaf, u32::from(SIFT_PDIM_DICT32)) }
            } else {
                -1
            };
            if ebr.dpred_dim[k] < 0 {
                *score += 1000;
            }
        }
    } else {
        ebr.vq_month_dim = -1;
    }
}

/// Checks whether a missing calendar key dimension is constant over the granule's zone
/// (`sift_agg_preagg_elem_cal_ok`).
///
/// # Safety
/// All pointers must match `sift_agg_preagg_elem_cal_ok`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_elem_cal_ok(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    month_leaf: c_int,
    pbind: *const CSiftPreaggPredBind,
    eb: *mut CSiftPreaggElemBind,
    has_const_month: *mut bool,
    const_month: *mut i64,
) -> bool {
    if o.is_null() || pbind.is_null() || eb.is_null() {
        return false;
    }
    // SAFETY: pointers are non-null.
    let or = unsafe { &*o };
    // SAFETY: `pbind` is valid.
    let pbr = unsafe { &*pbind };
    // SAFETY: `eb` is valid.
    let ebr = unsafe { &mut *eb };

    if month_leaf < 0 || ebr.month_key_dim >= 0 {
        return true;
    }
    if or.gd.is_null() {
        return false;
    }
    // SAFETY: `month_leaf` indexes `or.phys`.
    let phys = unsafe { or.offer_leaf(month_leaf) };
    if !ebr.month_zones_done {
        // SAFETY: reads/caches zones.
        ebr.month_zones = unsafe { sift_agg_preagg_read_zones(o, pcx, phys) };
        ebr.month_zones_done = true;
    }
    if phys < 0 || ebr.month_zones.is_null() {
        return false;
    }
    // SAFETY: checks exceptions.
    if unsafe { sift_f2_exc_has(pbr.exc.cast(), pbr.nexc, or.g, phys) } {
        return false;
    }
    // SAFETY: `or.g` indexes `ebr.month_zones`.
    let z = unsafe { &*ebr.month_zones.add(or.g as usize) };
    if z.nnull != 0 || !zone_has_int_range(z) {
        return false;
    }
    let stride = if ebr.cal_stride != 0 {
        ebr.cal_stride
    } else {
        SIFT_DATEBIN_MONTH
    };
    let typid = if ebr.cal_typid != 0 {
        ebr.cal_typid
    } else {
        DATEOID
    };
    let date_source = if ebr.cal_stride != 0 {
        ebr.cal_date_source
    } else {
        true
    };
    let zmin = z.min_bits as i64;
    let zmax = z.max_bits as i64;
    let (ts0, ts1) = if date_source {
        if zmin < SIFT_PAG_MONTH_DAY_MIN || zmax > SIFT_PAG_MONTH_DAY_MAX {
            return false;
        }
        let (Some(a), Some(b)) = (calendar_date_ts(zmin), calendar_date_ts(zmax)) else {
            return false;
        };
        (a, b)
    } else {
        (zmin, zmax)
    };
    let (Some(t0), Some(t1)) = (calendar_trunc(ts0, stride), calendar_trunc(ts1, stride)) else {
        return false;
    };
    if t0 != t1 {
        return false;
    }
    let val = if typid == DATEOID {
        if !ts_finite(t0) {
            return false;
        }
        // SAFETY: validates calendar start date on the backend thread.
        let Some(d0) =
            (unsafe { cal_start_date_inner(pag_floor_div(t0, SIFT_DATEBIN_DAY) as i32, stride) })
        else {
            return false;
        };
        i64::from(d0)
    } else {
        t0
    };
    if !const_month.is_null() {
        // SAFETY: `const_month` is valid.
        unsafe { *const_month = val };
    }
    if !has_const_month.is_null() {
        // SAFETY: `has_const_month` is valid.
        unsafe { *has_const_month = true };
    }
    true
}
