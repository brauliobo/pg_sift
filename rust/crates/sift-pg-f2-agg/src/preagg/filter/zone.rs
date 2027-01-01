use super::*;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::{
    SiftColDef, SiftColPred, SiftColValUnion, SiftColValue, SiftZone, ZoneVerdict, sift_f2_zone_verdict,
};
pub unsafe fn sift_agg_filter_pred_zone_leaf(
    spec: *const sift_abi::handles::SiftAggSpec,
    first: *const c_int,
    defs: &[SiftColDef],
    pred: *const c_void,
    leaf_out: &mut c_int,
) -> bool {
    unsafe { filter_pred_leaf(spec, |att| Some(*first.offset(att as isize)), defs, pred, leaf_out) }
}
pub(crate) unsafe fn filter_pred_leaf(
    spec: *const sift_abi::handles::SiftAggSpec,
    first: impl FnOnce(c_int) -> Option<c_int>,
    defs: &[SiftColDef],
    pred: *const c_void,
    leaf_out: &mut c_int,
) -> bool {
    unsafe {
        let mut pi = CFilterPredInfo::default();
        let plan = &*spec.cast::<CSiftAggSpec>();
        sift_f2e_pg_pred_info(pred, &mut pi);
        if pi.vec < 0 || pi.vec >= plan.nfcols {
            return false;
        }
        let fc = &plan.fcol[pi.vec as usize];
        if fc.src != SAGG_SRC_ATTR || fc.jleaf != 0 || fc.derive != 0 || (fc.attno as i16) <= 0 {
            return false;
        }
        let Some(leaf) = first(c_int::from(fc.attno as i16)) else { return false };
        let Some(d) = usize::try_from(leaf).ok().and_then(|leaf| defs.get(leaf)) else {
            return false;
        };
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
    def: &SiftColDef,
    leaf: c_int,
    pred: *const c_void,
    z: *const SiftZone,
    nrows: u32,
    want_all: bool,
) -> bool {
    unsafe {
        let mut pi = CFilterPredInfo::default();
        sift_f2e_pg_pred_info(pred, &mut pi);
        let want = if want_all { ZoneVerdict::ZAll } else { ZoneVerdict::ZNone };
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
        let mut cp = SiftColPred { col: leaf, op: colop, vals: ptr::null(), nvals: 0, collid: 0, exc_pass: false };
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
    pred_empty: impl Fn(*const c_void) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let mut checked_groups = 0u32;
    let pred_at = |idx: c_int| -> (*const c_void, c_int) {
        let (mut ptr_p, mut grp, mut _vec) = (ptr::null(), 0, 0);
        unsafe { sift_f2e_pg_clause_pred_at(clauses.cast(), fidx, idx, &mut ptr_p, &mut grp, &mut _vec) };
        (ptr_p, grp)
    };
    for p in 0..npred {
        let (pred_ptr, grp) = pred_at(p);
        if grp == 0 && pred_empty(pred_ptr)? {
            return Ok(true);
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
            if qgrp == grp && !pred_empty(qpred)? {
                all_empty = false;
                break;
            }
        }
        if all_empty {
            return Ok(true);
        }
    }
    Ok(false)
}
pub unsafe fn sift_agg_preagg_clause_zone_provable(
    f: *const SiftPreaggFcols,
    first: *const c_int,
    defs: &[SiftColDef],
    fclause: c_int,
) -> bool {
    unsafe {
        let Some((fr, fidx)) = super::checked_fclause(f, fclause) else {
            return false;
        };

        let npred = sift_f2e_pg_clause_npred(fr.clauses, fidx);
        let mut fleaf: c_int = 0;
        for p in 0..npred {
            let mut pred_ptr = ptr::null();
            let mut grp: c_int = 0;
            let mut _vec: c_int = 0;
            sift_f2e_pg_clause_pred_at(fr.clauses, fidx, p, &mut pred_ptr, &mut grp, &mut _vec);
            if grp == 0 {
                if sift_agg_filter_pred_zone_leaf(fr.spec.cast(), first, defs, pred_ptr, &mut fleaf) {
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
                    if !sift_agg_filter_pred_zone_leaf(fr.spec.cast(), first, defs, qpred, &mut fleaf) {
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
    o: &GranuleOffer<'_>,
    pred: *const c_void,
) -> Result<bool, SiftError> {
    unsafe {
        let defs = o.columns();
        let mut fleaf: c_int = 0;
        if !sift_agg_filter_pred_zone_leaf(spec.cast(), first, defs, pred, &mut fleaf) {
            return Ok(false);
        }
        let phys_leaf = o.leaf(fleaf);
        let mut z = SiftZone { min_bits: 0, max_bits: 0, nnull: 0, flags: 0 };
        let (mut nrows, mut bloom) = (0u32, 0u64);
        if !sift_f2e_pg_residual_part_zone_check(o, phys_leaf, &mut z, &mut nrows, &mut bloom)? {
            return Ok(false);
        }
        if o.has_patch() && o.attno(fleaf).is_none_or(|att| (bloom & sift_cd_att_bit(att)) != 0) {
            return Ok(false);
        }
        Ok(sift_agg_filter_pred_zone_match(&defs[fleaf as usize], fleaf, pred, &z, nrows, false))
    }
}
unsafe fn clause_zone_empty_offer(
    f: &SiftPreaggFcols,
    first: *const c_int,
    o: &GranuleOffer<'_>,
    fidx: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        if !*f.clause_ok.add(fidx as usize) {
            return Ok(false);
        }
        let npred = sift_f2e_pg_clause_npred(f.clauses, fidx);
        clause_any_group_empty(f.clauses.cast(), fidx, npred, |pred_ptr| {
            pred_zone_empty_offer(f.spec.cast(), first, o, pred_ptr)
        })
    }
}
unsafe fn clause_zone_empty_sample_cb(
    f: *const SiftPreaggFcols,
    first: *const c_int,
    schema: *const c_void,
    rel: &HostRel,
    part: *const c_void,
    zs: *const c_void,
    g: u32,
    nrows: u32,
    fidx: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let fr = &*f;
        if !*fr.clause_ok.add(fidx as usize) {
            return Ok(false);
        }
        let section = if zs.is_null() {
            None
        } else {
            sift_pg_f2_storage::storage::abi::PartViewRef::from_ptr(part.cast())
                .and_then(crate::abi_readers::zone_section)
        };
        let defs = schema_defs(schema.cast());
        let npred = sift_f2e_pg_clause_npred(fr.clauses, fidx);
        let pred_empty = |pred_ptr: *const c_void| -> Result<bool, SiftError> {
            let mut fleaf: c_int = 0;
            if !sift_agg_filter_pred_zone_leaf(fr.spec.cast(), first, defs, pred_ptr, &mut fleaf) {
                return Ok(false);
            }
            let Some(section) = section else { return Ok(false) };
            let Some(z) = crate::abi_readers::read_zone_at(rel, section, fleaf, g)? else { return Ok(false) };
            Ok(sift_agg_filter_pred_zone_match(&defs[fleaf as usize], fleaf, pred_ptr, &z, nrows, false))
        };
        clause_any_group_empty(fr.clauses.cast(), fidx, npred, pred_empty)
    }
}
pub(crate) unsafe fn sift_agg_preagg_residual_empty(
    pa: *const c_void,
    pb: &sift_abi::HostPreaggBlock,
    o: &GranuleOffer<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut info = CFilterAggBindInfo::default();
        let (mut cd, mut fcol_dim, mut dict, mut eval_mask) = (ptr::null(), ptr::null(), ptr::null(), 0u64);
        let (mut mask, mut agg_mode) = (0u64, ptr::null());
        sift_f2e_pg_filter_agg_info(pa, pb.as_ptr(), 0, &mut info);
        sift_f2e_pg_pb_fcols_info(
            pb.as_ptr(),
            &mut cd,
            &mut fcol_dim,
            &mut dict,
            &mut eval_mask,
            &mut mask,
            &mut agg_mode,
        );
        if mask == 0 {
            return Ok(true);
        }
        let oref = o;
        if info.fc.is_null() || oref.part().is_null() || oref.gd().is_none() {
            return Ok(false);
        }
        if !crate::abi_readers::residual_has_zones_sec(o) {
            return Ok(false);
        }
        let fr = &*info.fc;
        while mask != 0 {
            let fidx = mask.trailing_zeros() as i32;
            mask &= mask - 1;
            if !clause_zone_empty_offer(fr, info.first, oref, fidx)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub(crate) unsafe fn sift_agg_preagg_residual_frac(
    pa: *const c_void,
    heap: &HostRel,
    base: *mut u8,
    store: *const sift_pg_table::types::CSiftF2Store,
    residual_fclause_mask: u64,
) -> Result<f64, SiftError> {
    unsafe {
        if residual_fclause_mask == 0 {
            return Ok(0.0);
        }
        let mut info = CFilterAggBindInfo::default();
        sift_f2e_pg_filter_agg_info(pa, ptr::null(), -1, &mut info);
        if info.fc.is_null() || base.is_null() || store.is_null() {
            return Ok(1.0);
        }
        sift_f2e_pg_residual_sample_frac(
            info.fc,
            info.first,
            heap.as_ptr(),
            base,
            store,
            residual_fclause_mask,
            clause_zone_empty_sample_cb,
        )
    }
}
