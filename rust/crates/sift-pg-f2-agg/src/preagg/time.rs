use crate::common::host_alloc_in;
use crate::consts::{PQ_AND, PQ_PRED, PREAGG_QUAL_MAX_LEAVES};
pub(crate) use crate::leaf::ops::{sift_f2e_pg_partbind_quals_exc, sift_f2e_pg_time_bound_of};
use crate::preagg::elem_month::CSiftF2GranOffer;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{SIFT_COL_CMP_GE, SIFT_COL_CMP_IN, SIFT_COL_CMP_LT};
use sift_abi::format::{SIFT_ZONE_FLOAT, SIFT_ZONE_NONE};
use sift_host::SiftError;
pub use sift_pg_f2_storage::host::CSiftPreaggQual;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftColValUnion, SiftColValue, SiftZone};
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
#[derive(Copy, Clone, Debug, Default)]
pub struct CTimeBoundOut {
    pub vartype: u32,
    pub attno: c_int,
    pub exact: bool,
    pub empty: bool,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub may_raise: bool,
    pub safe_allow_inf: bool,
    pub safe_lo: i64,
    pub safe_hi: i64,
}
const _: () = {
    assert!(size_of::<CSiftPreaggQual>() == 144);
};
use crate::preagg::core::pred::sift_agg_preagg_qual_col;
unsafe fn init_bound_pred(
    q: *mut CSiftPreaggQual,
    leaf_id: c_int,
    tb: &CTimeBoundOut,
    op: u32,
    val: i64,
    nvals: c_int,
) {
    let qr = unsafe { &mut *q };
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
pub(crate) unsafe fn sift_agg_preagg_time_bound_qual(
    clause: *const sift_abi::PgNode,
    q: *mut CSiftPreaggQual,
    nleaves: *mut c_int,
) -> Result<bool, SiftError> {
    unsafe {
        if clause.is_null() || q.is_null() || nleaves.is_null() {
            return Ok(false);
        }
        let Some(tb) = sift_f2e_pg_time_bound_of(clause)?.filter(|tb| tb.exact) else {
            return Ok(false);
        };
        let nl = &mut *nleaves;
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
            let kids =
                host_alloc_in(ptr::null_mut(), 2 * size_of::<CSiftPreaggQual>(), 8, true).cast::<CSiftPreaggQual>();
            if kids.is_null() {
                return Ok(false);
            }
            (*q).kind = PQ_AND;
            (*q).nkids = 2;
            (*q).kids = kids;
            let l0 = *nl;
            let l1 = *nl + 1;
            *nl += 2;
            init_bound_pred(kids, l0, &tb, SIFT_COL_CMP_GE, tb.lo, 1);
            init_bound_pred(kids.add(1), l1, &tb, SIFT_COL_CMP_LT, tb.hi, 1);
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
unsafe fn qual_pred_safe(
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
    q: *const CSiftPreaggQual,
    exc: *const c_void,
    nexc: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let qr = &*q;
        if !qr.may_raise {
            return Ok(true);
        }
        let or = &*o;
        if or.gd.is_null() || or.part.is_null() {
            return Ok(false);
        }
        let col = if qr.attno <= 0 { -1 } else { sift_agg_preagg_qual_col(pb.cast(), o, q)? };
        if col < 0 {
            return Ok(false);
        }
        let phys = or.offer_leaf(col);
        if phys < 0 || sift_f2_exc_has(exc.cast(), nexc, or.g, phys) {
            return Ok(false);
        }
        let mut zv = SiftZone::default();
        if !crate::abi_readers::part_read_gran_zone(&*o, phys, &mut zv)? {
            return Ok(false);
        }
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
pub(crate) unsafe fn sift_agg_preagg_quals_safe(
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
) -> Result<bool, SiftError> {
    unsafe {
        if pb.is_null() || o.is_null() {
            return Ok(false);
        }
        let (mut quals, mut nquals, mut exc, mut nexc) = (ptr::null(), 0i32, ptr::null(), 0i32);
        sift_f2e_pg_partbind_quals_exc(pb, &mut quals, &mut nquals, &mut exc, &mut nexc);
        for k in 0..nquals.max(0) as usize {
            let q = quals.add(k);
            let qr = &*q;
            if qr.kind == PQ_PRED {
                if !qual_pred_safe(pb, o, q, exc, nexc)? {
                    return Ok(false);
                }
            } else {
                for i in 0..qr.nkids.max(0) as usize {
                    let kid = qr.kids.add(i);
                    if (*kid).kind == PQ_PRED {
                        if !qual_pred_safe(pb, o, kid, exc, nexc)? {
                            return Ok(false);
                        }
                    }
                }
            }
        }
        Ok(true)
    }
}
