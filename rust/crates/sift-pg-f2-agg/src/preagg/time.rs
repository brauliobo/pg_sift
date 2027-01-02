use sift_pg_base::pg::mem::alloc_typed;

use crate::consts::{PQ_AND, PQ_PRED, PREAGG_QUAL_MAX_LEAVES};
use crate::preagg::core::abi::CPartBind;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{SIFT_COL_CMP_GE, SIFT_COL_CMP_IN, SIFT_COL_CMP_LT};
use sift_abi::format::{SIFT_ZONE_FLOAT, SIFT_ZONE_NONE};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::par::SIFT_AGG_BQ_RELID;
use sift_pg_agg_plan::plan::qual::scan_bounds::time_bound_of;
use sift_pg_agg_plan::plan::qual::time_bounds::CSiftTimeBound;
pub use sift_pg_f2_storage::host::CSiftPreaggQual;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftColValUnion, SiftColValue};
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
const _: () = {
    assert!(size_of::<CSiftPreaggQual>() == 144);
};
use crate::preagg::core::pred::sift_agg_preagg_qual_col;
fn init_bound_pred(qr: &mut CSiftPreaggQual, leaf_id: c_int, tb: &CSiftTimeBound, op: u32, val: i64, nvals: c_int) {
    qr.kind = PQ_PRED;
    qr.leaf_id = leaf_id;
    qr.r#type = tb.vartype;
    qr.attno = tb.attno;
    qr.val = SiftColValue {
        v: SiftColValUnion { i: val },
        len: 0,
        lo: 0,
        isnull: false,
        overflow: false,
        xp: ptr::null(),
        xplen: 0,
        tag: 0,
    };
    qr.pred = SiftColPred {
        col: 0,
        op,
        nvals,
        vals: if nvals > 0 { &raw const qr.val } else { ptr::null() },
        collid: 0,
        exc_pass: false,
    };
    qr.may_raise = tb.may_raise;
    qr.safe_allow_inf = tb.safe_allow_inf;
    qr.safe_lo = tb.safe_lo;
    qr.safe_hi = tb.safe_hi;
}
pub(crate) fn sift_agg_preagg_time_bound_qual(
    clause: &sift_abi::PgNode,
    q: &mut CSiftPreaggQual,
    nl: &mut c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(clause) = sift_pg_base::pg::borrow::PgRef::from_raw(ptr::from_ref(clause).cast()) else {
            return Ok(false);
        };
        let Some(tb) = time_bound_of(clause, SIFT_AGG_BQ_RELID, None)?.filter(|tb| tb.exact) else {
            return Ok(false);
        };
        if tb.empty {
            if *nl >= PREAGG_QUAL_MAX_LEAVES {
                return Ok(false);
            }
            let lid = *nl;
            *nl += 1;
            init_bound_pred(q, lid, &tb, SIFT_COL_CMP_IN, 0, 0);
            return Ok(true);
        }
        if tb.has_lo && tb.has_hi {
            if *nl + 2 > PREAGG_QUAL_MAX_LEAVES {
                return Ok(false);
            }
            let kids = alloc_typed::<CSiftPreaggQual>(2, true)?;

            q.kind = PQ_AND;
            q.nkids = 2;
            q.kids = kids;
            let l0 = *nl;
            let l1 = *nl + 1;
            *nl += 2;
            init_bound_pred(&mut *kids, l0, &tb, SIFT_COL_CMP_GE, tb.lo, 1);
            init_bound_pred(&mut sift_pg_base::guard::opt_slice_mut(kids, 2)[1], l1, &tb, SIFT_COL_CMP_LT, tb.hi, 1);
            return Ok(true);
        }
        if tb.has_lo || tb.has_hi {
            if *nl >= PREAGG_QUAL_MAX_LEAVES {
                return Ok(false);
            }
            let lid = *nl;
            *nl += 1;
            let op = if tb.has_lo { SIFT_COL_CMP_GE } else { SIFT_COL_CMP_LT };
            let val = if tb.has_lo { tb.lo } else { tb.hi };
            init_bound_pred(q, lid, &tb, op, val, 1);
            return Ok(true);
        }
        Ok(false)
    }
}
fn qual_pred_safe(pb: &CPartBind, o: &GranuleOffer<'_>, qr: &CSiftPreaggQual) -> Result<bool, SiftError> {
    unsafe {
        if !qr.may_raise {
            return Ok(true);
        }
        if o.gd().is_none() || o.record().part.is_null() {
            return Ok(false);
        }
        let col = if qr.attno <= 0 { -1 } else { sift_agg_preagg_qual_col(pb, o, qr)? };
        if col < 0 {
            return Ok(false);
        }
        let phys = o.leaf(col);
        if phys < 0 || sift_f2_exc_has(pb.exc.cast(), pb.nexc, o.g(), phys) {
            return Ok(false);
        }
        let Some(section) = core::ptr::NonNull::new((o.record().part).cast_mut())
            .map(sift_pg_col::host::types::OpenPart::from_non_null)
            .map(sift_pg_f2_storage::storage::abi::PartViewRef::from)
            .and_then(crate::abi_readers::zone_section)
        else {
            return Ok(false);
        };
        let Some(zv) = crate::abi_readers::read_zone_at(&*o.record().rel, section, phys, o.g())? else {
            return Ok(false);
        };
        if (zv.flags & SIFT_ZONE_NONE) != 0 {
            return Ok(true);
        }
        if (zv.flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT)) != 0 {
            return Ok(false);
        }
        Ok(crate::abi_readers::time_bound_zone_safe(
            qr.r#type,
            qr.safe_allow_inf,
            qr.safe_lo,
            qr.safe_hi,
            zv.min_bits as i64,
            zv.max_bits as i64,
        ))
    }
}
pub(crate) fn sift_agg_preagg_quals_safe(pb: &CPartBind, o: &GranuleOffer<'_>) -> Result<bool, SiftError> {
    pb.all_qual_leaves(&mut |q| qual_pred_safe(pb, o, q))
}
