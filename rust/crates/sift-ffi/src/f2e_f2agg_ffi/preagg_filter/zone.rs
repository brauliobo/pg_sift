use core::ffi::{c_int, c_void};
use core::ptr;

use crate::f2_part_l0_ffi::zone_verdict::{
    SiftColDef, SiftColPred, SiftColValUnion, SiftColValue, SiftZone, ZoneVerdict,
    sift_f2_zone_verdict,
};
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::preagg_scope::CSiftKeyDict;

use super::*;
use sift_abi::SiftErrBuf;

/// Resolve the schema leaf index for a zone-testable FILTER predicate.
///
/// # Safety
/// `spec`, `first`, `defs`, `pred`, and `leaf_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_filter_pred_zone_leaf(
    spec: *const c_void,
    first: *const c_int,
    defs: *const SiftColDef,
    ndefs: c_int,
    pred: *const c_void,
    leaf_out: *mut c_int,
) -> bool {
    let mut nfcols: c_int = 0;
    let mut nfilters: c_int = 0;
    let mut ndims: c_int = 0;
    let mut pi = CFilterPredInfo::default();
    // SAFETY: valid pointers.
    unsafe {
        crate::f2e_f2agg_ffi::fcol_spec_counts(spec, &mut nfcols, &mut nfilters, &mut ndims);
        sift_f2e_pg_pred_info(pred, &mut pi);
    }
    if pi.vec < 0 || pi.vec >= nfcols {
        return false;
    }
    let mut fc = CFcolInfo::default();
    // SAFETY: `pi.vec < nfcols`.
    unsafe { crate::f2e_f2agg_ffi::fcol_at(spec, pi.vec, &mut fc) };
    if fc.src != SAGG_SRC_ATTR || fc.jleaf != 0 || fc.derive != 0 || fc.attno <= 0 {
        return false;
    }
    // SAFETY: `fc.attno` indexes `first`.
    let leaf = unsafe { *first.offset(fc.attno as isize) };
    if leaf < 0 || (ndefs >= 0 && leaf >= ndefs) {
        return false;
    }
    // SAFETY: `leaf < ndefs`.
    let d = unsafe { &*defs.add(leaf as usize) };
    let mut is_wide = false;
    let mut has_path = false;
    // SAFETY: `d` is valid.
    unsafe { sift_f2e_pg_col_def_flags(d, &mut is_wide, &mut has_path) };
    if d.parent >= 0 || d.lane != 0 || is_wide || (d.flags & SIFT_COLD_LOSSY) != 0 || has_path {
        return false;
    }
    match pi.op {
        SPO_IS_NULL | SPO_NOT_NULL => {
            // SAFETY: `leaf_out` is valid.
            unsafe { *leaf_out = leaf };
            true
        }
        SPO_EQ | SPO_NE | SPO_LT | SPO_LE | SPO_GT | SPO_GE | SPO_IN => {
            if pi.kind == SPK_INT && d.store == SIFT_COLS_INT {
                // SAFETY: `leaf_out` is valid.
                unsafe { *leaf_out = leaf };
                return true;
            }
            if pi.kind == SPK_F64
                && (d.store == SIFT_COLS_F4 || d.store == SIFT_COLS_F8)
                && (pi.op == SPO_IN || !pi.f.is_nan())
            {
                // SAFETY: `leaf_out` is valid.
                unsafe { *leaf_out = leaf };
                return true;
            }
            false
        }
        _ => false,
    }
}

/// Evaluate whether a granule zone proves `pred` is all-true (`want_all`) or all-false (`!want_all`).
///
/// # Safety
/// `def`, `pred`, and `z` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_filter_pred_zone_match(
    def: *const SiftColDef,
    leaf: c_int,
    pred: *const c_void,
    z: *const SiftZone,
    nrows: u32,
    want_all: bool,
) -> bool {
    let mut pi = CFilterPredInfo::default();
    // SAFETY: `pred` is valid.
    unsafe { sift_f2e_pg_pred_info(pred, &mut pi) };
    let want = if want_all {
        ZoneVerdict::ZAll
    } else {
        ZoneVerdict::ZNone
    };

    let colop = match pi.op {
        SPO_EQ => SIFT_COLOP_EQ,
        SPO_NE => SIFT_COLOP_NE,
        SPO_LT => SIFT_COLOP_LT,
        SPO_LE => SIFT_COLOP_LE,
        SPO_GT => SIFT_COLOP_GT,
        SPO_GE => SIFT_COLOP_GE,
        SPO_IS_NULL => SIFT_COLOP_ISNULL,
        SPO_NOT_NULL => SIFT_COLOP_NOTNULL,
        SPO_IN => {
            if pi.empty_array || pi.set_empty || pi.set_n == 0 {
                return !want_all;
            }
            if pi.set_has_nan {
                return false;
            }
            let n = pi.set_n as usize;
            let mut vals = vec![
                SiftColValue {
                    v: SiftColValUnion { i: 0 },
                    len: 0,
                    lo: 0,
                    isnull: false,
                    overflow: false,
                    xp: ptr::null(),
                    xplen: 0,
                    tag: 0,
                };
                n
            ];
            let is_int = pi.kind == SPK_INT;
            for (idx, dst) in vals.iter_mut().enumerate() {
                // SAFETY: `idx < pi.set_n`.
                unsafe { sift_f2e_pg_pred_set_val(pred, idx as u32, is_int, dst) };
            }
            let cp = SiftColPred {
                col: leaf,
                op: SIFT_COLOP_IN,
                vals: vals.as_ptr(),
                nvals: pi.set_n as c_int,
                collid: 0,
                exc_pass: false,
            };
            // SAFETY: `def`, `cp`, `z` are valid.
            let v = unsafe { sift_f2_zone_verdict(def, &cp, z, nrows, false, ptr::null_mut()) };
            return v == want;
        }
        _ => return false,
    };

    let mut val = SiftColValue {
        v: SiftColValUnion { i: 0 },
        len: 0,
        lo: 0,
        isnull: false,
        overflow: false,
        xp: ptr::null(),
        xplen: 0,
        tag: 0,
    };
    let mut cp = SiftColPred {
        col: leaf,
        op: colop,
        vals: ptr::null(),
        nvals: 0,
        collid: 0,
        exc_pass: false,
    };
    if pi.op != SPO_IS_NULL && pi.op != SPO_NOT_NULL {
        if pi.kind == SPK_INT {
            val.v = SiftColValUnion { i: pi.i };
        } else {
            val.v = SiftColValUnion { f: pi.f };
        }
        cp.nvals = 1;
        cp.vals = &val;
    }
    // SAFETY: `def`, `cp`, `z` are valid.
    unsafe { sift_f2_zone_verdict(def, &cp, z, nrows, false, ptr::null_mut()) == want }
}

/// Return true if 1-based FILTER clause `fclause` has a zone-testable conjunct or complete OR group.
unsafe fn clause_any_group_empty(
    clauses: *const c_void,
    fidx: c_int,
    npred: c_int,
    pred_empty: impl Fn(*const c_void) -> bool,
) -> bool {
    let mut checked_groups = 0u32;
    let pred_at = |idx: c_int| -> (*const c_void, c_int) {
        let (mut ptr_p, mut grp, mut _vec) = (ptr::null(), 0, 0);
        // SAFETY: `idx < npred`.
        unsafe { sift_f2e_pg_clause_pred_at(clauses, fidx, idx, &mut ptr_p, &mut grp, &mut _vec) };
        (ptr_p, grp)
    };
    for p in 0..npred {
        let (pred_ptr, grp) = pred_at(p);
        if grp == 0 && pred_empty(pred_ptr) {
            return true;
        }
    }
    for p in 0..npred {
        let (_, grp) = pred_at(p);
        if grp <= 0 || grp >= 32 || ((checked_groups >> (grp as u32)) & 1) != 0 {
            continue;
        }
        checked_groups |= 1u32 << (grp as u32);
        let mut all_empty = true;
        for q in 0..npred {
            let (qpred, qgrp) = pred_at(q);
            if qgrp == grp && !pred_empty(qpred) {
                all_empty = false;
                break;
            }
        }
        if all_empty {
            return true;
        }
    }
    false
}

/// # Safety
/// `f` (may be null), `first`, and `schema` must be valid pointers.
pub unsafe fn sift_agg_preagg_clause_zone_provable(
    f: *const SiftPreaggFcols,
    first: *const c_int,
    schema: *const c_void,
    fclause: c_int,
) -> bool {
    // SAFETY: validates `f` and `fclause`.
    let Some((fr, fidx)) = (unsafe { super::checked_fclause(f, fclause) }) else {
        return false;
    };
    let mut defs: *const SiftColDef = ptr::null();
    let mut ndefs: c_int = 0;
    // SAFETY: `schema` is valid.
    unsafe { sift_f2e_pg_schema_defs(schema, &mut defs, &mut ndefs) };
    // SAFETY: `fidx < fr.nfilters`.
    let npred = unsafe { sift_f2e_pg_clause_npred(fr.clauses, fidx) };
    let mut fleaf: c_int = 0;

    for p in 0..npred {
        let mut pred_ptr: *const c_void = ptr::null();
        let mut grp: c_int = 0;
        let mut _vec: c_int = 0;
        // SAFETY: `p < npred`.
        unsafe {
            sift_f2e_pg_clause_pred_at(fr.clauses, fidx, p, &mut pred_ptr, &mut grp, &mut _vec)
        };
        if grp == 0 {
            // SAFETY: `pred_ptr` is valid.
            if unsafe {
                sift_agg_filter_pred_zone_leaf(fr.spec, first, defs, ndefs, pred_ptr, &mut fleaf)
            } {
                return true;
            }
        }
    }
    for p in 0..npred {
        let mut pred_ptr: *const c_void = ptr::null();
        let mut grp: c_int = 0;
        let mut _vec: c_int = 0;
        // SAFETY: `p < npred`.
        unsafe {
            sift_f2e_pg_clause_pred_at(fr.clauses, fidx, p, &mut pred_ptr, &mut grp, &mut _vec)
        };
        if grp == 0 {
            continue;
        }
        let mut all_ok = true;
        for q in 0..npred {
            let mut qpred: *const c_void = ptr::null();
            let mut qgrp: c_int = 0;
            let mut _qvec: c_int = 0;
            // SAFETY: `q < npred`.
            unsafe {
                sift_f2e_pg_clause_pred_at(fr.clauses, fidx, q, &mut qpred, &mut qgrp, &mut _qvec)
            };
            if qgrp == grp {
                // SAFETY: `qpred` is valid.
                if !unsafe {
                    sift_agg_filter_pred_zone_leaf(fr.spec, first, defs, ndefs, qpred, &mut fleaf)
                } {
                    all_ok = false;
                    break;
                }
            }
        }
        if all_ok {
            return true;
        }
    }
    false
}

unsafe fn pred_zone_empty_offer(
    spec: *const c_void,
    first: *const c_int,
    o: &CSiftF2GranOffer,
    pred: *const c_void,
) -> bool {
    let mut defs: *const SiftColDef = ptr::null();
    let mut ndefs: c_int = 0;
    // SAFETY: `o.schema` is valid.
    unsafe { sift_f2e_pg_schema_defs(o.schema.cast::<c_void>(), &mut defs, &mut ndefs) };
    let mut fleaf: c_int = 0;
    // SAFETY: validates leaf.
    if !unsafe { sift_agg_filter_pred_zone_leaf(spec, first, defs, ndefs, pred, &mut fleaf) } {
        return false;
    }
    // SAFETY: `fleaf` is valid.
    let phys_leaf = unsafe { offer_leaf(o, fleaf) };
    let mut z = SiftZone {
        min_bits: 0,
        max_bits: 0,
        nnull: 0,
        flags: 0,
    };
    let mut nrows = 0u32;
    let mut bloom = 0u64;
    // SAFETY: reads zone and patch bloom.
    if !unsafe {
        sift_f2e_pg_residual_part_zone_check(
            o,
            phys_leaf,
            &mut z,
            &mut nrows,
            &mut bloom,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    } {
        return false;
    }
    if !o.patch.is_null() {
        if o.patch_attno.is_null() {
            return false;
        }
        // SAFETY: `fleaf` is a valid scan leaf.
        let att = unsafe { *o.patch_attno.add(fleaf as usize) };
        if (bloom & sift_cd_att_bit(att)) != 0 {
            return false;
        }
    }
    // SAFETY: `fleaf < ndefs`.
    unsafe {
        sift_agg_filter_pred_zone_match(defs.add(fleaf as usize), fleaf, pred, &z, nrows, false)
    }
}

unsafe fn clause_zone_empty_offer(
    f: &SiftPreaggFcols,
    first: *const c_int,
    o: &CSiftF2GranOffer,
    fidx: c_int,
) -> bool {
    // SAFETY: `fidx < f.nfilters`.
    if unsafe { !*f.clause_ok.add(fidx as usize) } {
        return false;
    }
    // SAFETY: `fidx < f.nfilters`.
    let npred = unsafe { sift_f2e_pg_clause_npred(f.clauses, fidx) };
    // SAFETY: checks singletons and OR-groups for zone emptiness.
    unsafe {
        clause_any_group_empty(f.clauses, fidx, npred, |pred_ptr| {
            pred_zone_empty_offer(f.spec, first, o, pred_ptr)
        })
    }
}

unsafe extern "C" fn clause_zone_empty_sample_cb(
    f: *const SiftPreaggFcols,
    first: *const c_int,
    schema: *const c_void,
    rel: *mut c_void,
    part: *const c_void,
    zs: *const c_void,
    g: u32,
    nrows: u32,
    fidx: c_int,
) -> bool {
    // SAFETY: `f` is valid.
    let fr = unsafe { &*f };
    // SAFETY: `fidx < fr.nfilters`.
    if unsafe { !*fr.clause_ok.add(fidx as usize) } {
        return false;
    }
    let mut defs: *const SiftColDef = ptr::null();
    let mut ndefs: c_int = 0;
    // SAFETY: `schema` is valid.
    unsafe { sift_f2e_pg_schema_defs(schema, &mut defs, &mut ndefs) };
    // SAFETY: `fidx < fr.nfilters`.
    let npred = unsafe { sift_f2e_pg_clause_npred(fr.clauses, fidx) };

    let pred_empty = |pred_ptr: *const c_void| -> bool {
        let mut fleaf: c_int = 0;
        // SAFETY: valid pointers.
        if !unsafe {
            sift_agg_filter_pred_zone_leaf(fr.spec, first, defs, ndefs, pred_ptr, &mut fleaf)
        } {
            return false;
        }
        let mut z = SiftZone {
            min_bits: 0,
            max_bits: 0,
            nnull: 0,
            flags: 0,
        };
        // SAFETY: reads zone from section.
        if !unsafe { crate::f2e_f2agg_ffi::read_zone_at(rel, part, zs, fleaf, g, &mut z) } {
            return false;
        }
        // SAFETY: `fleaf < ndefs`.
        unsafe {
            sift_agg_filter_pred_zone_match(
                defs.add(fleaf as usize),
                fleaf,
                pred_ptr,
                &z,
                nrows,
                false,
            )
        }
    };

    // SAFETY: checks singletons and OR-groups for zone emptiness.
    unsafe { clause_any_group_empty(fr.clauses, fidx, npred, pred_empty) }
}

/// Return true if every residual FILTER clause in `pb->residual_fclause_mask` is zone-proven empty.
///
/// # Safety
/// `pa`, `pb`, and `o` must be valid pointers.
pub(crate) unsafe fn sift_agg_preagg_residual_empty(
    pa: *const c_void,
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
) -> bool {
    let mut info = CFilterAggBindInfo::default();
    let mut cd: *const CSiftPreaggCubeDesc = ptr::null();
    let mut fcol_dim: *const c_int = ptr::null();
    let mut dict: *const CSiftKeyDict = ptr::null();
    let mut eval_mask = 0u64;
    let mut mask = 0u64;
    let mut agg_mode: *const u8 = ptr::null();
    // SAFETY: extracts `pa` and `pb` fields.
    unsafe {
        sift_f2e_pg_filter_agg_info(pa, pb, 0, &mut info);
        sift_f2e_pg_pb_fcols_info(
            pb,
            &mut cd,
            &mut fcol_dim,
            &mut dict,
            &mut eval_mask,
            &mut mask,
            &mut agg_mode,
        );
    }
    if mask == 0 {
        return true;
    }
    // SAFETY: `o` is valid.
    let oref = unsafe { &*o };
    if info.fc.is_null() || oref.part.is_null() || oref.gd.is_null() {
        return false;
    }
    // SAFETY: checks SEC_ZONES presence and length.
    if !unsafe { crate::f2e_f2agg_ffi::residual_has_zones_sec(o) } {
        return false;
    }
    // SAFETY: `info.fc` is non-null.
    let fr = unsafe { &*info.fc };
    while mask != 0 {
        let fidx = mask.trailing_zeros() as c_int;
        mask &= mask - 1;
        // SAFETY: checks clause emptiness against granule zones.
        if !unsafe { clause_zone_empty_offer(fr, info.first, oref, fidx) } {
            return false;
        }
    }
    true
}

/// Sample granules to estimate the fraction where at least one residual FILTER clause is non-empty.
///
/// # Safety
/// `pa`, `heap`, `base`, and `store` must be valid (or null where handled).
pub(crate) unsafe fn sift_agg_preagg_residual_frac(
    pa: *const c_void,
    heap: *mut c_void,
    base: *mut c_void,
    store: *const c_void,
    residual_fclause_mask: u64,
) -> f64 {
    if residual_fclause_mask == 0 {
        return 0.0;
    }
    let mut info = CFilterAggBindInfo::default();
    // SAFETY: extracts `pa->fc` and `pa->first`.
    unsafe { sift_f2e_pg_filter_agg_info(pa, ptr::null(), -1, &mut info) };
    if info.fc.is_null() || base.is_null() || store.is_null() {
        return 1.0;
    }
    // SAFETY: delegates plan/part sampling to C hook invoking `clause_zone_empty_sample_cb`.
    unsafe {
        sift_f2e_pg_residual_sample_frac(
            info.fc,
            info.first,
            heap,
            base,
            store,
            residual_fclause_mask,
            clause_zone_empty_sample_cb,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    }
}
