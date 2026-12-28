use super::*;
use crate::preagg::elem_month::CSiftF2GranOffer;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf};
use sift_pg_f2_storage::storage::l0::zone_verdict::{
    SiftColDef, SiftColPred, SiftColValUnion, SiftColValue, SiftZone, ZoneVerdict,
    sift_f2_zone_verdict,
};
pub unsafe fn sift_agg_filter_pred_zone_leaf(
    spec: *const sift_abi::handles::SiftAggSpec,
    first: *const c_int,
    defs: *const SiftColDef,
    ndefs: c_int,
    pred: *const c_void,
    leaf_out: &mut c_int,
) -> bool {
    unsafe {
        let mut nfcols: c_int = 0;
        let mut nfilters: c_int = 0;
        let mut ndims: c_int = 0;
        let mut pi = CFilterPredInfo::default();
        crate::abi_readers::fcol_spec_counts(spec.cast(), &mut nfcols, &mut nfilters, &mut ndims);
        sift_f2e_pg_pred_info(pred, &mut pi);
        if pi.vec < 0 || pi.vec >= nfcols {
            return false;
        }
        let mut fc = CFcolInfo::default();
        crate::abi_readers::fcol_at(spec.cast(), pi.vec, &mut fc);
        if fc.src != SAGG_SRC_ATTR || fc.jleaf != 0 || fc.derive != 0 || fc.attno <= 0 {
            return false;
        }
        let leaf = *first.offset(fc.attno as isize);
        if leaf < 0 || (ndefs >= 0 && leaf >= ndefs) {
            return false;
        }
        let d = &*defs.add(leaf as usize);
        let (mut is_wide, mut has_path) = (false, false);
        sift_f2e_pg_col_def_flags(d, &mut is_wide, &mut has_path);
        if d.parent >= 0 || d.lane != 0 || is_wide || (d.flags & SIFT_COLD_LOSSY) != 0 || has_path {
            return false;
        }
        match pi.op {
            SPO_IS_NULL | SPO_NOT_NULL => {
                *leaf_out = leaf;
                true
            }
            SPO_EQ | SPO_NE | SPO_LT | SPO_LE | SPO_GT | SPO_GE | SPO_IN => {
                if pi.kind == SPK_INT && d.store == SIFT_COLS_INT {
                    *leaf_out = leaf;
                    return true;
                }
                if pi.kind == SPK_F64
                    && (d.store == SIFT_COLS_F4 || d.store == SIFT_COLS_F8)
                    && (pi.op == SPO_IN || !pi.f.is_nan())
                {
                    *leaf_out = leaf;
                    return true;
                }
                false
            }
            _ => false,
        }
    }
}
pub unsafe fn sift_agg_filter_pred_zone_match(
    def: *const SiftColDef,
    leaf: c_int,
    pred: *const c_void,
    z: *const SiftZone,
    nrows: u32,
    want_all: bool,
) -> bool {
    unsafe {
        let mut pi = CFilterPredInfo::default();
        sift_f2e_pg_pred_info(pred, &mut pi);
        let want = if want_all {
            ZoneVerdict::ZAll
        } else {
            ZoneVerdict::ZNone
        };
        let colop = match pi.op {
            SPO_EQ => SIFT_COL_CMP_EQ,
            SPO_NE => SIFT_COL_CMP_NE,
            SPO_LT => SIFT_COL_CMP_LT,
            SPO_LE => SIFT_COL_CMP_LE,
            SPO_GT => SIFT_COL_CMP_GT,
            SPO_GE => SIFT_COL_CMP_GE,
            SPO_IS_NULL => SIFT_COL_CMP_ISNULL,
            SPO_NOT_NULL => SIFT_COL_CMP_NOTNULL,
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
                    sift_f2e_pg_pred_set_val(pred, idx as u32, is_int, dst);
                }
                let cp = SiftColPred {
                    col: leaf,
                    op: SIFT_COL_CMP_IN,
                    vals: vals.as_ptr(),
                    nvals: pi.set_n as i32,
                    collid: 0,
                    exc_pass: false,
                };
                let v = sift_f2_zone_verdict(def, &cp, z, nrows, false, ptr::null_mut());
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
        sift_f2_zone_verdict(def, &cp, z, nrows, false, ptr::null_mut()) == want
    }
}
unsafe fn clause_any_group_empty(
    clauses: *const sift_abi::PgList,
    fidx: c_int,
    npred: c_int,
    pred_empty: impl Fn(*const c_void) -> bool,
) -> bool {
    let mut checked_groups = 0u32;
    let pred_at = |idx: c_int| -> (*const c_void, c_int) {
        let (mut ptr_p, mut grp, mut _vec) = (ptr::null(), 0, 0);
        unsafe {
            sift_f2e_pg_clause_pred_at(clauses.cast(), fidx, idx, &mut ptr_p, &mut grp, &mut _vec)
        };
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
pub unsafe fn sift_agg_preagg_clause_zone_provable(
    f: *const SiftPreaggFcols,
    first: *const c_int,
    schema: *const sift_abi::handles::SiftColSchema,
    fclause: c_int,
) -> bool {
    unsafe {
        let Some((fr, fidx)) = super::checked_fclause(f, fclause) else {
            return false;
        };
        let mut defs = ptr::null();
        let mut ndefs: c_int = 0;
        sift_f2e_pg_schema_defs(schema.cast(), &mut defs, &mut ndefs);
        let npred = sift_f2e_pg_clause_npred(fr.clauses, fidx);
        let mut fleaf: c_int = 0;
        for p in 0..npred {
            let mut pred_ptr = ptr::null();
            let mut grp: c_int = 0;
            let mut _vec: c_int = 0;
            sift_f2e_pg_clause_pred_at(fr.clauses, fidx, p, &mut pred_ptr, &mut grp, &mut _vec);
            if grp == 0 {
                if sift_agg_filter_pred_zone_leaf(
                    fr.spec.cast(),
                    first,
                    defs,
                    ndefs,
                    pred_ptr,
                    &mut fleaf,
                ) {
                    return true;
                }
            }
        }
        for p in 0..npred {
            let mut pred_ptr = ptr::null();
            let mut grp: c_int = 0;
            let mut _vec: c_int = 0;
            sift_f2e_pg_clause_pred_at(fr.clauses, fidx, p, &mut pred_ptr, &mut grp, &mut _vec);
            if grp == 0 {
                continue;
            }
            let mut all_ok = true;
            for q in 0..npred {
                let mut qpred = ptr::null();
                let mut qgrp: c_int = 0;
                let mut _qvec: c_int = 0;
                sift_f2e_pg_clause_pred_at(fr.clauses, fidx, q, &mut qpred, &mut qgrp, &mut _qvec);
                if qgrp == grp {
                    if !sift_agg_filter_pred_zone_leaf(
                        fr.spec.cast(),
                        first,
                        defs,
                        ndefs,
                        qpred,
                        &mut fleaf,
                    ) {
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
}
unsafe fn pred_zone_empty_offer(
    spec: *const sift_abi::handles::SiftAggSpec,
    first: *const c_int,
    o: &CSiftF2GranOffer,
    pred: *const c_void,
) -> bool {
    unsafe {
        let mut defs = ptr::null();
        let mut ndefs: c_int = 0;
        sift_f2e_pg_schema_defs(o.schema.cast(), &mut defs, &mut ndefs);
        let mut fleaf: c_int = 0;
        if !sift_agg_filter_pred_zone_leaf(spec.cast(), first, defs, ndefs, pred, &mut fleaf) {
            return false;
        }
        let phys_leaf = offer_leaf(o, fleaf);
        let mut z = SiftZone {
            min_bits: 0,
            max_bits: 0,
            nnull: 0,
            flags: 0,
        };
        let (mut nrows, mut bloom) = (0u32, 0u64);
        if !sift_f2e_pg_residual_part_zone_check(
            o,
            phys_leaf,
            &mut z,
            &mut nrows,
            &mut bloom,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        ) {
            return false;
        }
        if !o.patch.is_null() {
            if o.patch_attno.is_null() {
                return false;
            }
            let att = *o.patch_attno.add(fleaf as usize);
            if (bloom & sift_cd_att_bit(att)) != 0 {
                return false;
            }
        }
        sift_agg_filter_pred_zone_match(defs.add(fleaf as usize), fleaf, pred, &z, nrows, false)
    }
}
unsafe fn clause_zone_empty_offer(
    f: &SiftPreaggFcols,
    first: *const c_int,
    o: &CSiftF2GranOffer,
    fidx: c_int,
) -> bool {
    unsafe {
        if !*f.clause_ok.add(fidx as usize) {
            return false;
        }
        let npred = sift_f2e_pg_clause_npred(f.clauses, fidx);
        clause_any_group_empty(f.clauses.cast(), fidx, npred, |pred_ptr| {
            pred_zone_empty_offer(f.spec.cast(), first, o, pred_ptr)
        })
    }
}
pub(crate) struct ClauseZoneEmptySampleCbArgs {
    pub(crate) f: *const SiftPreaggFcols,
    pub(crate) first: *const c_int,
    pub(crate) schema: *const c_void,
    pub(crate) rel: *mut HostRel,
    pub(crate) part: *const c_void,
    pub(crate) zs: *const c_void,
    pub(crate) g: u32,
    pub(crate) nrows: u32,
    pub(crate) fidx: c_int,
}
unsafe fn clause_zone_empty_sample_cb(
    ClauseZoneEmptySampleCbArgs {
        f,
        first,
        schema,
        rel,
        part,
        zs,
        g,
        nrows,
        fidx,
    }: ClauseZoneEmptySampleCbArgs,
) -> bool {
    unsafe {
        let fr = &*f;
        if !*fr.clause_ok.add(fidx as usize) {
            return false;
        }
        let mut defs = ptr::null();
        let mut ndefs: c_int = 0;
        sift_f2e_pg_schema_defs(schema.cast(), &mut defs, &mut ndefs);
        let npred = sift_f2e_pg_clause_npred(fr.clauses, fidx);
        let pred_empty = |pred_ptr: *const c_void| -> bool {
            let mut fleaf: c_int = 0;
            if !sift_agg_filter_pred_zone_leaf(
                fr.spec.cast(),
                first,
                defs,
                ndefs,
                pred_ptr,
                &mut fleaf,
            ) {
                return false;
            }
            let mut z = SiftZone {
                min_bits: 0,
                max_bits: 0,
                nnull: 0,
                flags: 0,
            };
            if !crate::abi_readers::read_zone_at(rel, part.cast(), zs, fleaf, g, &mut z) {
                return false;
            }
            sift_agg_filter_pred_zone_match(
                defs.add(fleaf as usize),
                fleaf,
                pred_ptr,
                &z,
                nrows,
                false,
            )
        };
        clause_any_group_empty(fr.clauses.cast(), fidx, npred, pred_empty)
    }
}
pub(crate) unsafe fn sift_agg_preagg_residual_empty(
    pa: *const c_void,
    pb: *const sift_abi::HostPreaggBlock,
    o: *const CSiftF2GranOffer,
) -> bool {
    unsafe {
        let mut info = CFilterAggBindInfo::default();
        let (mut cd, mut fcol_dim, mut dict, mut eval_mask) =
            (ptr::null(), ptr::null(), ptr::null(), 0u64);
        let (mut mask, mut agg_mode) = (0u64, ptr::null());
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
        if mask == 0 {
            return true;
        }
        let oref = &*o;
        if info.fc.is_null() || oref.part.is_null() || oref.gd.is_null() {
            return false;
        }
        if !crate::abi_readers::residual_has_zones_sec(&*o) {
            return false;
        }
        let fr = &*info.fc;
        while mask != 0 {
            let fidx = mask.trailing_zeros() as i32;
            mask &= mask - 1;
            if !clause_zone_empty_offer(fr, info.first, oref, fidx) {
                return false;
            }
        }
        true
    }
}
pub(crate) unsafe fn sift_agg_preagg_residual_frac(
    pa: *const c_void,
    heap: *mut HostRel,
    base: *mut u8,
    store: *const sift_pg_table::types::CSiftF2Store,
    residual_fclause_mask: u64,
) -> f64 {
    unsafe {
        if residual_fclause_mask == 0 {
            return 0.0;
        }
        let mut info = CFilterAggBindInfo::default();
        sift_f2e_pg_filter_agg_info(pa, ptr::null(), -1, &mut info);
        if info.fc.is_null() || base.is_null() || store.is_null() {
            return 1.0;
        }
        sift_f2e_pg_residual_sample_frac(SiftF2ePgResidualSampleFracArgs {
            f: info.fc,
            first: info.first,
            heap,
            base,
            store,
            res_mask: residual_fclause_mask,
            check_fn: clause_zone_empty_sample_cb,
            err: SiftErrBuf::uninit_header().as_mut_ptr(),
        })
    }
}
