//! Facet, RLS, Reduce, and F2 leaf wrappers split from `host_ext_a`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_simd::SiftGrp;
use crate::r3_bm25_ffi::pg_a::host_a::{Bm25aCall, leaf_try};
use crate::r3_bm25_ffi::pg_a::host_ext_a::bm25a_leaf_facet;

#[inline]
unsafe fn fct_nf(op: c_int, mut a: Bm25aCall) -> Bm25aCall {
    let _ = unsafe { bm25a_leaf_facet(op, &mut a, ptr::null_mut()) };
    a
}

/* ---- Facet / RLS / Reduce / F2 leaves (bm25a_leaf_facet) ---- */

pub(crate) unsafe fn bm25a_facet_stat_inc(kind: c_int, val: u64) {
    let mut a = Bm25aCall::default();
    a.i[0] = i64::from(kind);
    a.u[0] = val;
    unsafe { fct_nf(0, a) };
}
pub(crate) unsafe fn bm25a_facet_open_check_try(
    _fcinfo: *mut c_void,
    index_oid: u32,
    findex_oid: u32,
    index_out: *mut *mut c_void,
    findex_out: *mut *mut c_void,
    heap_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec_b::facet_open_check_rs(
            index_oid, findex_oid, index_out, findex_out, heap_out, err,
        )
    }
}
pub(crate) unsafe fn bm25a_facet_srf_init_try(
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::r3_bm25_ffi::pg_a::facet_exec_b::facet_srf_init_rs(fcinfo, err) }
}
pub(crate) unsafe fn bm25a_facet_rls_open_try(
    heap: *mut c_void,
    snap: *mut c_void,
    mcxt: *mut c_void,
    rls_ctx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = heap;
    a.p[1] = snap;
    a.p[2] = mcxt;
    let st = unsafe { bm25a_leaf_facet(3, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *rls_ctx_out = a.p[3] };
    }
    st
}
pub(crate) unsafe fn bm25a_facet_rls_version_try(
    rls_ctx: *mut c_void,
    blk: u32,
    off: u16,
    ver_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = rls_ctx;
    a.u[0] = u64::from(blk);
    a.u[1] = u64::from(off);
    let st = unsafe { bm25a_leaf_facet(4, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *ver_out = a.u[2] };
    }
    st
}
pub(crate) unsafe fn bm25a_facet_rls_spi_try(
    rls_ctx: *mut c_void,
    versions: *mut u64,
    n: usize,
    out_n: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec_b::facet_rls_spi_rs(rls_ctx, versions, n, out_n, err)
    }
}
pub(crate) unsafe fn bm25a_facet_rls_close(rls_ctx: *mut c_void) {
    unsafe { crate::r3_bm25_ffi::pg_a::facet_exec_b::facet_rls_close_rs(rls_ctx) };
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_facet_state_bind_try(
    index: *mut c_void,
    heap: *mut c_void,
    mcxt: *mut c_void,
    query: *const u8,
    qlen: c_int,
    st_out: *mut *mut c_void,
    plan_out: *mut *mut c_void,
    snap_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust facet state bind helper.
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec::facet_state_bind_rs(
            index, heap, mcxt, query, qlen, st_out, plan_out, snap_out, err,
        )
    }
}
pub(crate) unsafe fn bm25a_facet_state_open_try(
    findex: *mut c_void,
    mcxt: *mut c_void,
    st_out: *mut *mut c_void,
    nsegs_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust facet state open helper.
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec::facet_state_open_rs(
            findex, mcxt, st_out, nsegs_out, err,
        )
    }
}
pub(crate) unsafe fn bm25a_facet_state_close(st: *mut c_void) {
    if !st.is_null() {
        unsafe { crate::r3_bm25_ffi::eval::sift_state_close(st.cast()) };
    }
}
pub(crate) unsafe fn bm25a_facet_dict_terms_try(
    findex: *mut c_void,
    fst: *mut c_void,
    cap: u64,
    terms_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust dict term counter.
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec::facet_dict_terms_rs(findex, fst, cap, terms_out, err)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_facet_fseg_open_all_try(
    findex: *mut c_void,
    fst: *mut c_void,
    chunkcx: *mut c_void,
    fsegs_out: *mut *mut c_void,
    dirty_out: *mut bool,
    cap: c_int,
    nseg_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust `FctSeg` opener.
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec::facet_fseg_open_all_rs(
            findex, fst, chunkcx, fsegs_out, dirty_out, cap, nseg_out, err,
        )
    }
}
pub(crate) unsafe fn bm25a_facet_fseg_close_all(fsegs: *mut c_void, nseg: c_int) {
    // SAFETY: delegates to Rust `FctSeg` closer.
    unsafe { crate::r3_bm25_ffi::pg_a::facet_exec::facet_fseg_close_all_rs(fsegs, nseg) };
}
pub(crate) unsafe fn bm25a_facet_fseg_probe_sb_try(
    fsegs: *mut c_void,
    seg_idx: c_int,
    sb: u32,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust `FctSeg` SB prober.
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec::facet_fseg_probe_sb_rs(fsegs, seg_idx, sb, rc_out, err)
    }
}
pub(crate) unsafe fn bm25a_facet_fseg_page_live_try(
    fsegs: *mut c_void,
    seg_idx: c_int,
    page: c_int,
    live_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust `FctSeg` live reader.
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec::facet_fseg_page_live_rs(
            fsegs, seg_idx, page, live_out, err,
        )
    }
}
pub(crate) unsafe fn bm25a_facet_fseg_probe_end(fsegs: *mut c_void, seg_idx: c_int) {
    // SAFETY: delegates to Rust `FctSeg` SR release.
    unsafe { crate::r3_bm25_ffi::pg_a::facet_exec::facet_fseg_probe_end_rs(fsegs, seg_idx) };
}
pub(crate) unsafe fn bm25a_facet_fseg_dict_begin_try(
    fsegs: *mut c_void,
    nseg: c_int,
    chunkcx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust `FctSeg` dict iterator init.
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec::facet_fseg_dict_begin_rs(fsegs, nseg, chunkcx, err)
    }
}
pub(crate) unsafe fn bm25a_facet_fseg_dict_next_try(
    fsegs: *mut c_void,
    seg_idx: c_int,
    term_out: *mut *const c_char,
    len_out: *mut c_int,
    more_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust `FctSeg` dict advance.
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec::facet_fseg_dict_next_rs(
            fsegs, seg_idx, term_out, len_out, more_out, err,
        )
    }
}
pub(crate) unsafe fn bm25a_facet_fseg_term_info(
    fsegs: *mut c_void,
    seg_idx: c_int,
    is_inline_out: *mut bool,
    keys_out: *mut *const u64,
    df_out: *mut u32,
) {
    // SAFETY: delegates to Rust `FctSeg` term info accessor.
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec::facet_fseg_term_info_rs(
            fsegs,
            seg_idx,
            is_inline_out,
            keys_out,
            df_out,
        );
    }
}
pub(crate) unsafe fn bm25a_facet_fseg_post_open_try(
    fsegs: *mut c_void,
    seg_idx: c_int,
    tmpcx: *mut c_void,
    cur_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust `FctSeg` posting opener.
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec::facet_fseg_post_open_rs(
            fsegs, seg_idx, tmpcx, cur_out, err,
        )
    }
}
pub(crate) unsafe fn bm25a_facet_fseg_post_seek_try(
    cur: *mut c_void,
    sb: u32,
    grp_out: *mut *const SiftGrp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            let c = cur.cast::<crate::flip1_bm25::SiftCur>();
            *grp_out = (*c).seek.map_or(ptr::null(), |f| f(c, sb));
        })
    }
}
pub(crate) unsafe fn bm25a_facet_fseg_post_close(
    fsegs: *mut c_void,
    seg_idx: c_int,
    tmpcx: *mut c_void,
) {
    // SAFETY: delegates to Rust `FctSeg` posting closer.
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec::facet_fseg_post_close_rs(fsegs, seg_idx, tmpcx);
    }
}
pub(crate) unsafe fn bm25a_facet_fwd_open_try(
    heap: *mut c_void,
    findex: *mut c_void,
    out_fwd: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec_b::facet_fwd_open_rs(heap, findex, out_fwd, err)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_facet_fwd_visit_try(
    fwd: *mut c_void,
    fst: *mut c_void,
    tmpcx: *mut c_void,
    blk: u32,
    off: u16,
    term_buf: *mut u8,
    term_len_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec_b::facet_fwd_visit_rs(
            fwd,
            fst,
            tmpcx,
            blk,
            off,
            term_buf,
            term_len_out,
            err,
        )
    }
}
pub(crate) unsafe fn bm25a_facet_fwd_close(fwd: *mut c_void) {
    unsafe { crate::r3_bm25_ffi::pg_a::facet_exec_b::facet_fwd_close_rs(fwd) };
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_facet_buf_tsort_op_try(
    op: c_int,
    kb: c_int,
    rec: *const u8,
    rec_len: c_int,
    state_slot: *mut *mut c_void,
    out_buf: *mut u8,
    out_cap: c_int,
    out_len: *mut c_int,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec_b::facet_buf_tsort_op_rs(
            op, kb, rec, rec_len, state_slot, out_buf, out_cap, out_len, ok_out, err,
        )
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
    out_len: *mut c_int,
    out_count: *mut i64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if op >= 6 {
        return unsafe {
            crate::r3_bm25_ffi::pg_a::facet_exec::facet_reduce_spool_op_rs(
                op, kb, term, term_len, count, state_slot, out_buf, out_len, out_count, err,
            )
        };
    }
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec_b::facet_reduce_op_rs(
            op, rsinfo, partial, kb, lim, term, term_len, count, state_slot, out_buf, out_cap,
            out_len, out_count, ok_out, err,
        )
    }
}
pub(crate) unsafe fn bm25a_facet_sort_kb(kb: c_int) -> c_int {
    unsafe { crate::r3_bm25_ffi::pg_a::facet_exec_b::facet_sort_kb_rs(kb) }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_facet_f2_find_store_try(
    heap: *mut c_void,
    findex: *mut c_void,
    mcxt: *mut c_void,
    ok_out: *mut bool,
    attno_out: *mut i16,
    leaf_out: *mut c_int,
    col_idx_out: *mut *mut c_void,
    ops_out: *mut *const c_void,
    tquals_out: *mut *mut c_void,
    fan_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        leaf_try(
            bm25a_leaf_facet,
            28,
            err,
            |a| {
                a.set_p(&[heap, findex, mcxt]);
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
pub(crate) unsafe fn bm25a_facet_f2_tidbridge_add_try(
    br: *mut c_void,
    blk: u32,
    offmask: *const u64,
    bytes_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust TidBridge helper.
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec::facet_f2_tidbridge_add_rs(
            br, blk, offmask, bytes_out, err,
        )
    }
}
pub(crate) unsafe fn bm25a_facet_f2_tidbridge_probe(
    br: *mut c_void,
    tid: *const u64,
    live: *const u64,
    n: c_int,
    probed_out: *mut u64,
) -> c_int {
    // SAFETY: delegates to Rust TidBridge probe.
    unsafe {
        crate::r3_bm25_ffi::pg_a::facet_exec::facet_f2_tidbridge_probe_rs(
            br, tid, live, n, probed_out,
        )
    }
}
pub(crate) unsafe fn bm25a_facet_f2_fetch_tag_try(
    rc: *mut c_void,
    attno: i16,
    packed_tid: u64,
    out_text: *mut *mut c_void,
    must_free_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = rc;
    a.i[0] = i64::from(attno);
    a.u[0] = packed_tid;
    let st = unsafe { bm25a_leaf_facet(31, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_text = a.p[1];
            *must_free_out = a.b[0];
        }
    }
    st
}
