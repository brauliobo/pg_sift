//! Facet, RLS, Reduce, and F2 leaf wrappers.

use crate::index_access::guarded_call;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::index_access::host::scan::bm25a_leaf_facet;
use crate::index_access::host::system::Bm25aCall;
use crate::index_access::host::system::leaf_try;
use sift_pg_core::bm25::simd::SiftGrp;

/* ---- Facet / RLS / Reduce / F2 leaves (bm25a_leaf_facet) ---- */

pub(crate) fn bm25a_facet_stat_inc(kind: c_int, val: u64) {
    let a = Bm25aCall::new(()).ints([i64::from(kind)]).uints([val]);
    unsafe { a.invoke_infallible(bm25a_leaf_facet, 0) };
}
pub(crate) unsafe fn bm25a_facet_open_check_try(
    _fcinfo: *mut sift_abi::HostCallInfo,
    index_oid: u32,
    findex_oid: u32,
    index_out: &mut *mut HostRel,
    findex_out: &mut *mut c_void,
    heap_out: &mut *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::index_access::facet_access::facet_open_check_rs(
            index_oid, findex_oid, index_out, findex_out, heap_out, err,
        )
    }
}
pub(crate) unsafe fn bm25a_facet_rls_open_try(
    heap: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    mcxt: *mut HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    let a = unsafe { Bm25aCall::new((heap, snap, mcxt)).invoke(bm25a_leaf_facet, 3) }?;
    Ok(a.p[3])
}
pub(crate) unsafe fn bm25a_facet_rls_version_try(
    rls_ctx: *mut c_void,
    blk: u32,
    off: u16,
) -> Result<u64, SiftError> {
    let a = unsafe {
        Bm25aCall::new((rls_ctx,))
            .uints([u64::from(blk), u64::from(off)])
            .invoke(bm25a_leaf_facet, 4)
    }?;
    Ok(a.u[2])
}
pub(crate) unsafe fn bm25a_facet_state_close(st: *mut c_void) {
    if !st.is_null() {
        unsafe { crate::eval::sift_state_close(st.cast()) };
    }
}
pub(crate) unsafe fn bm25a_facet_fseg_post_seek_try(
    cur: *mut c_void,
    sb: u32,
) -> Result<*const SiftGrp, SiftError> {
    unsafe {
        guarded_call(|| {
            let c = cur.cast::<crate::SiftCur>();
            (*c).seek.map_or(ptr::null(), |f| f(c, sb))
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_facet_reduce_op_try(
    op: c_int,
    rsinfo: *mut c_void,
    partial: bool,
    kb: c_int,
    lim: i64,
    term: *const u8,
    term_len: c_int,
    count: i64,
    state_slot: *mut *mut c_void,
    out_buf: *mut u8,
    out_cap: c_int,
    out_len: &mut c_int,
    out_count: &mut i64,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if op >= 6 {
            return crate::index_access::facet_exec::facet_reduce_spool_op_rs(
                op, kb, term, term_len, count, state_slot, out_buf, out_len, out_count, err,
            );
        }

        crate::index_access::facet_access::facet_reduce_op_rs(
            op, rsinfo, partial, kb, lim, term, term_len, count, state_slot, out_buf, out_cap,
            out_len, out_count, ok_out, err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_facet_f2_find_store_try(
    heap: *mut HostRel,
    findex: *mut c_void,
    mcxt: *mut HostMemCtx,
    ok_out: &mut bool,
    attno_out: &mut i16,
    leaf_out: &mut c_int,
    col_idx_out: &mut *mut c_void,
    ops_out: &mut *const c_void,
    tquals_out: &mut *mut c_void,
    fan_out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        leaf_try(
            bm25a_leaf_facet,
            28,
            err,
            |a| {
                *a = Bm25aCall::new((heap, findex, mcxt));
            },
            |a| {
                *ok_out = a.b[0];
                *attno_out = a.i[0] as i16;
                *leaf_out = a.i[1] as c_int;
                *col_idx_out = a.p[3];
                *ops_out = a.p[4];
                *tquals_out = a.p[5];
                *fan_out = a.p[6];
            },
        )
    }
}
pub(crate) unsafe fn bm25a_facet_f2_fetch_tag_try(
    rc: *mut c_void,
    attno: i16,
    packed_tid: u64,
    out_text: &mut *mut c_void,
    must_free_out: &mut bool,
) -> Result<(), SiftError> {
    let a = unsafe {
        Bm25aCall::new((rc,))
            .ints([i64::from(attno)])
            .uints([packed_tid])
            .invoke(bm25a_leaf_facet, 31)
    }?;
    *out_text = a.p[1];
    *must_free_out = a.b[0];
    Ok(())
}
