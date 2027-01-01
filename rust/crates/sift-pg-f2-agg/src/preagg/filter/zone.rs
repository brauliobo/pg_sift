use super::*;
use crate::preagg::core::abi::CSiftAggPreagg;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::{
    SiftColDef, SiftColPred, SiftColValUnion, SiftColValue, SiftZone, ZoneVerdict, sift_f2_zone_verdict,
};
pub(crate) unsafe fn filter_pred_leaf(
    plan: &CSiftAggSpec,
    first: impl FnOnce(c_int) -> Option<c_int>,
    defs: &[SiftColDef],
    pi: &CSiftPred,
) -> Option<c_int> {
    unsafe {
        if pi.vec < 0 || pi.vec >= plan.nfcols {
            return None;
        }
        let fc = &plan.fcol[pi.vec as usize];
        if fc.src != SAGG_SRC_ATTR || fc.jleaf != 0 || fc.derive != 0 || (fc.attno as i16) <= 0 {
            return None;
        }
        let Some(leaf) = first(c_int::from(fc.attno as i16)) else { return None };
        let Some(d) = usize::try_from(leaf).ok().and_then(|leaf| defs.get(leaf)) else {
            return None;
        };
        let (mut is_wide, mut has_path) = (false, false);
        sift_f2e_pg_col_def_flags(d, &mut is_wide, &mut has_path);
        if d.parent >= 0 || d.lane != 0 || is_wide || (d.flags & SIFT_COLD_LOSSY) != 0 || has_path {
            return None;
        }
        match pi.op {
            SPO_IS_NULL | SPO_NOT_NULL => Some(leaf),
            SPO_EQ | SPO_NE | SPO_LT | SPO_LE | SPO_GT | SPO_GE | SPO_IN => {
                let int = pi.kind == SPK_INT && d.store == SIFT_COLS_INT;
                let float = pi.kind == SPK_F64
                    && matches!(d.store, SIFT_COLS_F4 | SIFT_COLS_F8)
                    && (pi.op == SPO_IN || !pi.f.is_nan());
                (int || float).then_some(leaf)
            }
            _ => None,
        }
    }
}
pub unsafe fn sift_agg_filter_pred_zone_match(
    def: &SiftColDef,
    leaf: c_int,
    pi: &CSiftPred,
    z: &SiftZone,
    nrows: u32,
    want_all: bool,
) -> bool {
    unsafe {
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
                if pi.empty_array || pi.set.empty || pi.set.n == 0 {
                    return !want_all;
                }
                if pi.set.has_nan {
                    return false;
                }
                let n = pi.set.n as usize;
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
                for (dst, src) in vals.iter_mut().zip(sift_pg_base::guard::opt_slice(pi.set.values, n)) {
                    dst.v =
                        if pi.kind == SPK_INT { SiftColValUnion { i: src.i } } else { SiftColValUnion { f: src.f } };
                }
                let cp = SiftColPred {
                    col: leaf,
                    op: SIFT_COL_CMP_IN,
                    vals: vals.as_ptr(),
                    nvals: pi.set.n as i32,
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
fn any_group(preds: &[CSiftPred], check: impl Fn(&CSiftPred) -> Result<bool, SiftError>) -> Result<bool, SiftError> {
    for pred in preds.iter().filter(|p| p.group == 0) {
        if check(pred)? {
            return Ok(true);
        }
    }
    for (i, p) in preds.iter().enumerate() {
        if p.group == 0 || preds[..i].iter().any(|q| q.group == p.group) {
            continue;
        }
        let mut all = true;
        for pred in preds[i..].iter().filter(|q| q.group == p.group) {
            if !check(pred)? {
                all = false;
                break;
            }
        }
        if all {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(super) unsafe fn clause_provable(
    plan: &CSiftAggSpec,
    first: impl Fn(c_int) -> Option<c_int>,
    defs: &[SiftColDef],
    preds: &[CSiftPred],
) -> Result<bool, SiftError> {
    any_group(preds, |p| Ok(unsafe { filter_pred_leaf(plan, &first, defs, p) }.is_some()))
}
unsafe fn clause_empty(
    pa: &CSiftAggPreagg,
    f: &SiftPreaggFcols,
    defs: &[SiftColDef],
    idx: i32,
    zone: impl Fn(i32) -> Result<Option<(SiftZone, u32)>, SiftError>,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(preds) = f.clause(idx) else { return Ok(false) };
        let first = |att: i32| pa.first.as_ref().map(|_| *pa.first.offset(att as isize));
        any_group(preds, |p| {
            let Some(leaf) = filter_pred_leaf(&*f.spec, first, defs, p) else { return Ok(false) };
            let Some((z, nrows)) = zone(leaf)? else { return Ok(false) };
            Ok(sift_agg_filter_pred_zone_match(&defs[leaf as usize], leaf, p, &z, nrows, false))
        })
    }
}
pub(crate) unsafe fn sift_agg_preagg_residual_empty(
    pa: &CSiftAggPreagg,
    o: &GranuleOffer<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut mask = pa.pb.residual_fclause_mask;
        if mask == 0 {
            return Ok(true);
        }
        let Some(f) = pa.fc.cast::<SiftPreaggFcols>().as_ref() else { return Ok(false) };
        if o.record().part.is_null() || o.gd().is_none() || !crate::abi_readers::residual_has_zones_sec(o) {
            return Ok(false);
        }
        while mask != 0 {
            let idx = mask.trailing_zeros() as i32;
            mask &= mask - 1;
            if !clause_empty(pa, f, o.columns(), idx, |leaf| {
                let mut z = SiftZone::default();
                let (mut nrows, mut bloom) = (0, 0);
                if !sift_f2e_pg_residual_part_zone_check(o, o.leaf(leaf), &mut z, &mut nrows, &mut bloom)?
                    || (o.has_patch() && o.attno(leaf).is_none_or(|att| bloom & sift_cd_att_bit(att) != 0))
                {
                    return Ok(None);
                }
                Ok(Some((z, nrows)))
            })? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub(crate) unsafe fn sift_agg_preagg_residual_frac(
    pa: &CSiftAggPreagg,
    heap: &HostRel,
    base: Option<&HostRel>,
    store: Option<&sift_pg_table::types::CSiftF2Store>,
    mask: u64,
) -> Result<f64, SiftError> {
    if mask == 0 {
        return Ok(0.0);
    }
    unsafe {
        let (Some(f), Some(base), Some(store)) = (pa.fc.cast::<SiftPreaggFcols>().as_ref(), base, store) else {
            return Ok(1.0);
        };
        sift_f2e_pg_residual_sample_frac(heap, base, store, mask, |defs, section, g, nrows, idx| {
            clause_empty(pa, f, defs, idx, |leaf| {
                Ok(crate::abi_readers::read_zone_at(base, section, leaf, g)?.map(|z| (z, nrows)))
            })
        })
    }
}
