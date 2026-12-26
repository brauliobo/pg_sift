//! C-ABI FFI cutover for `src/col/f2/agg/preagg_time.c` (`col/f2/agg/preagg_internal.h`):
//! - `sift_agg_preagg_time_bound_qual`
//! - `sift_agg_preagg_quals_safe`

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_partbind_quals_exc, sift_f2e_pg_time_bound_of,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use crate::f2_part_l0_ffi::zone_verdict::{SiftColPred, SiftColValUnion, SiftColValue, SiftZone};
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use sift_abi::SiftErrBuf;
use sift_abi::col::{SIFT_COLOP_GE, SIFT_COLOP_IN, SIFT_COLOP_LT};
use sift_abi::format::{SIFT_ZONE_FLOAT, SIFT_ZONE_NONE};

use crate::f2::agg::consts::PREAGG_QUAL_MAX_LEAVES;

use crate::f2::agg::consts::PQ_AND;
use crate::f2::agg::consts::PQ_PRED;

/// C-ABI mirror of `SiftPreaggQual` (`src/col/f2/agg/preagg_internal.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggQual {
    pub kind: u32,
    pub pred: SiftColPred,
    pub val: SiftColValue,
    pub vals: *mut SiftColValue,
    pub r#type: u32,
    pub attno: c_int,
    pub is_jint: bool,
    pub leaf_id: c_int,
    pub kids: *mut CSiftPreaggQual,
    pub nkids: c_int,
    pub may_raise: bool,
    pub safe_allow_inf: bool,
    pub safe_lo: i64,
    pub safe_hi: i64,
}

/// Extracted `SiftTimeBound` fields from `sift_agg_time_bound_of`.
#[repr(C)]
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

use crate::f2e_f2agg_ffi::preagg_core_ffi::pred::sift_agg_preagg_qual_col;

unsafe fn init_bound_pred(
    q: *mut CSiftPreaggQual,
    leaf_id: c_int,
    tb: &CTimeBoundOut,
    op: u32,
    val: i64,
    nvals: c_int,
) {
    // SAFETY: `q` is valid writable memory.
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
        vals: if nvals > 0 {
            &raw const qr.val
        } else {
            ptr::null()
        },
        collid: 0,
        exc_pass: false,
    };
    qr.may_raise = tb.may_raise;
    qr.safe_allow_inf = tb.safe_allow_inf;
    qr.safe_lo = tb.safe_lo;
    qr.safe_hi = tb.safe_hi;
}

/// Compiles an inverse half-open time-expression qual into `SiftPreaggQual`
/// (`sift_agg_preagg_time_bound_qual`).
///
/// # Safety
/// `clause`, `q`, and `nleaves` must be valid pointers.
pub(crate) unsafe fn sift_agg_preagg_time_bound_qual(
    clause: *const c_void,
    q: *mut CSiftPreaggQual,
    nleaves: *mut c_int,
) -> bool {
    if clause.is_null() || q.is_null() || nleaves.is_null() {
        return false;
    }
    let mut tb = CTimeBoundOut::default();
    // SAFETY: PG_TRY-guarded C hook invokes `sift_agg_time_bound_of`.
    if !unsafe {
        sift_f2e_pg_time_bound_of(clause, &mut tb, SiftErrBuf::uninit_header().as_mut_ptr())
    } || !tb.exact
    {
        return false;
    }
    // SAFETY: `nleaves` is valid.
    let nl = unsafe { &mut *nleaves };
    if tb.empty {
        if *nl >= PREAGG_QUAL_MAX_LEAVES {
            return false;
        }
        let lid = *nl;
        *nl += 1;
        // SAFETY: `q` is valid.
        unsafe { init_bound_pred(q, lid, &tb, SIFT_COLOP_IN, 0, 0) };
        return true;
    }
    if tb.has_lo && tb.has_hi {
        if *nl + 2 > PREAGG_QUAL_MAX_LEAVES {
            return false;
        }
        // SAFETY: allocates 2 zeroed `CSiftPreaggQual`s in `CurrentMemoryContext`.
        let kids =
            unsafe { host_alloc_in(ptr::null_mut(), 2 * size_of::<CSiftPreaggQual>(), 8, true) }
                .cast::<CSiftPreaggQual>();
        if kids.is_null() {
            return false;
        }
        // SAFETY: `q` is valid.
        unsafe {
            (*q).kind = PQ_AND;
            (*q).nkids = 2;
            (*q).kids = kids;
        }
        let l0 = *nl;
        let l1 = *nl + 1;
        *nl += 2;
        // SAFETY: `kids[0]` and `kids[1]` are valid.
        unsafe {
            init_bound_pred(kids, l0, &tb, SIFT_COLOP_GE, tb.lo, 1);
            init_bound_pred(kids.add(1), l1, &tb, SIFT_COLOP_LT, tb.hi, 1);
        }
        return true;
    }
    if tb.has_lo || tb.has_hi {
        if *nl >= PREAGG_QUAL_MAX_LEAVES {
            return false;
        }
        let lid = *nl;
        *nl += 1;
        let op = if tb.has_lo {
            SIFT_COLOP_GE
        } else {
            SIFT_COLOP_LT
        };
        let val = if tb.has_lo { tb.lo } else { tb.hi };
        // SAFETY: `q` is valid.
        unsafe { init_bound_pred(q, lid, &tb, op, val, 1) };
        return true;
    }
    false
}

unsafe fn qual_pred_safe(
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
    q: *const CSiftPreaggQual,
    exc: *const c_void,
    nexc: c_int,
) -> bool {
    // SAFETY: `q` is valid.
    let qr = unsafe { &*q };
    if !qr.may_raise {
        return true;
    }
    // SAFETY: `o` is valid.
    let or = unsafe { &*o };
    if or.gd.is_null() || or.part.is_null() {
        return false;
    }
    let col = if qr.attno <= 0 {
        -1
    } else {
        // SAFETY: calls `sift_agg_preagg_qual_col`.
        unsafe { sift_agg_preagg_qual_col(pb, o, q) }
    };
    if col < 0 {
        return false;
    }
    // SAFETY: `col` indexes `or.phys`.
    let phys = unsafe { or.offer_leaf(col) };
    if phys < 0 {
        return false;
    }
    // SAFETY: checks exceptions.
    if unsafe { sift_f2_exc_has(exc.cast(), nexc, or.g, phys) } {
        return false;
    }
    let mut zv = SiftZone::default();
    // SAFETY: PG_TRY-guarded C hook reads granule zone `(phys, or.g)`.
    if !unsafe { crate::f2e_f2agg_ffi::part_read_gran_zone(o, phys, &mut zv) } {
        return false;
    }
    if (zv.flags & SIFT_ZONE_NONE) != 0 {
        return true;
    }
    if (zv.flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT)) != 0 {
        return false;
    }
    // SAFETY: checks domain safety against granule zone.
    crate::f2e_f2agg_ffi::time_bound_zone_safe(
        qr.r#type,
        qr.safe_allow_inf,
        qr.safe_lo,
        qr.safe_hi,
        zv.min_bits as i64,
        zv.max_bits as i64,
    )
}

/// Checks domain safety of all `pb->quals` on offered granule `o` (`sift_agg_preagg_quals_safe`).
///
/// # Safety
/// `pb` and `o` must be valid pointers.
pub(crate) unsafe fn sift_agg_preagg_quals_safe(
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
) -> bool {
    if pb.is_null() || o.is_null() {
        return false;
    }
    let mut quals: *const CSiftPreaggQual = ptr::null();
    let mut nquals = 0i32;
    let mut exc: *const c_void = ptr::null();
    let mut nexc = 0i32;
    // SAFETY: non-throwing accessor.
    unsafe {
        sift_f2e_pg_partbind_quals_exc(pb, &mut quals, &mut nquals, &mut exc, &mut nexc);
    }
    for k in 0..nquals.max(0) as usize {
        // SAFETY: `k < nquals`.
        let q = unsafe { quals.add(k) };
        // SAFETY: `q` is valid.
        let qr = unsafe { &*q };
        if qr.kind == PQ_PRED {
            // SAFETY: checks predicate safety.
            if !unsafe { qual_pred_safe(pb, o, q, exc, nexc) } {
                return false;
            }
        } else {
            for i in 0..qr.nkids.max(0) as usize {
                // SAFETY: `i < qr.nkids`.
                let kid = unsafe { qr.kids.add(i) };
                // SAFETY: `kid` is valid.
                if unsafe { (*kid).kind } == PQ_PRED {
                    // SAFETY: checks kid safety.
                    if !unsafe { qual_pred_safe(pb, o, kid, exc, nexc) } {
                        return false;
                    }
                }
            }
        }
    }
    true
}
