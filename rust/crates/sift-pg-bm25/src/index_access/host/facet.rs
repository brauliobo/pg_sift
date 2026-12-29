use crate::index_access::requests::Request;
use crate::index_access::{guarded_call, requests};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_core::bm25::simd::SiftGrp;
pub(crate) fn bm25a_facet_stat_inc(kind: c_int, val: u64) {
    let a = requests::FacetStat {
        count: val,
        kind: i64::from(kind),
    };
    unsafe { a.invoke_infallible() };
}
pub(crate) unsafe fn bm25a_facet_open_check_try(
    _fcinfo: *mut sift_abi::HostCallInfo,
    index_oid: u32,
    findex_oid: u32,
    index_out: &mut *mut HostRel,
    findex_out: &mut *mut c_void,
    heap_out: &mut *mut HostRel,
    err: &mut SiftErrBuf,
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
    let request = sift_pg_base::req!(requests::RlsOpen; heap: heap.cast(), snapshot: snap.cast(), context: mcxt.cast());
    let a = unsafe { request.invoke() }?;
    Ok(a.state.cast())
}
pub(crate) unsafe fn bm25a_facet_rls_version_try(
    rls_ctx: *mut c_void,
    blk: u32,
    off: u16,
) -> Result<u64, SiftError> {
    let request = sift_pg_base::req!(requests::RlsVersion; block: u64::from(blk), offset: u64::from(off), state: rls_ctx.cast());
    let a = unsafe { request.invoke() }?;
    Ok(a.version)
}
pub(crate) unsafe fn bm25a_facet_state_close(st: *mut c_void) {
    if !st.is_null() {
        unsafe { crate::eval::sift_state_close(st.cast()) };
    }
}
pub(crate) unsafe fn bm25a_facet_fseg_post_seek_try(
    cur: *mut crate::SiftCur,
    sb: u32,
) -> Result<*const SiftGrp, SiftError> {
    unsafe {
        guarded_call(|| {
            let c = cur;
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
    state_slot: &mut *mut c_void,
    out_buf: *mut u8,
    out_cap: c_int,
    out_len: &mut c_int,
    out_count: &mut i64,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    if op >= 6 {
        return unsafe {
            crate::index_access::facet_exec::facet_reduce_spool_op_rs(
                op, kb, term, term_len, count, state_slot, out_buf, out_len, out_count, err,
            )
        };
    }
    unsafe {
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        requests::FindStore::run(
            err,
            |a| {
                *a = sift_pg_base::req!(requests::FindStore; heap: heap.cast(), index: findex.cast(), store: mcxt.cast());
            },
            |a| {
                *ok_out = a.found;
                *attno_out = a.leaf as i16;
                *leaf_out = a.column as c_int;
                *col_idx_out = a.ops.cast();
                *ops_out = a.context.cast();
                *tquals_out = a.relation.cast();
                *fan_out = a.data.cast();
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
    let request = sift_pg_base::req!(requests::FetchTag; tid: packed_tid, column: i64::from(attno), recheck: rc.cast());
    let a = unsafe { request.invoke() }?;
    *out_text = a.tag;
    *must_free_out = a.found;
    Ok(())
}
