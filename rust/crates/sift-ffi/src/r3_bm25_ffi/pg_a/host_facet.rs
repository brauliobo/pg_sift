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
    fcinfo: *mut c_void,
    index_oid: u32,
    findex_oid: u32,
    index_out: *mut *mut c_void,
    findex_out: *mut *mut c_void,
    heap_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.set_p(&[fcinfo]);
    a.u[0] = u64::from(index_oid);
    a.u[1] = u64::from(findex_oid);
    let st = unsafe { bm25a_leaf_facet(1, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { (*index_out, *findex_out, *heap_out) = (a.p[1], a.p[2], a.p[3]) };
    }
    st
}
pub(crate) unsafe fn bm25a_facet_srf_init_try(
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = fcinfo;
    unsafe { bm25a_leaf_facet(2, &mut a, err) }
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
    let mut a = Bm25aCall::default();
    a.p[0] = rls_ctx;
    a.p[1] = versions.cast();
    a.u[0] = n as u64;
    let st = unsafe { bm25a_leaf_facet(5, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_n = a.u[1] as usize };
    }
    st
}
pub(crate) unsafe fn bm25a_facet_rls_close(rls_ctx: *mut c_void) {
    let mut a = Bm25aCall::default();
    a.p[0] = rls_ctx;
    unsafe { fct_nf(6, a) };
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
    unsafe {
        leaf_try(
            bm25a_leaf_facet,
            7,
            err,
            |a| {
                a.set_p(&[index, heap, mcxt, query.cast_mut().cast()]);
                a.i[0] = i64::from(qlen);
            },
            |a| {
                *st_out = a.p[4];
                *plan_out = a.p[5];
                *snap_out = a.p[6];
            },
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
    unsafe {
        leaf_try(
            bm25a_leaf_facet,
            8,
            err,
            |a| {
                a.p[0] = findex;
                a.p[1] = mcxt;
            },
            |a| {
                *st_out = a.p[2];
                *nsegs_out = a.i[0] as c_int;
            },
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
    unsafe {
        leaf_try(
            bm25a_leaf_facet,
            10,
            err,
            |a| {
                a.p[0] = findex;
                a.p[1] = fst;
                a.u[0] = cap;
            },
            |a| *terms_out = a.u[1],
        )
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
    unsafe {
        leaf_try(
            bm25a_leaf_facet,
            11,
            err,
            |a| {
                a.set_p(&[findex, fst, chunkcx, dirty_out.cast()]);
                a.i[0] = i64::from(cap);
            },
            |a| {
                *fsegs_out = a.p[4];
                *nseg_out = a.i[1] as c_int;
            },
        )
    }
}
pub(crate) unsafe fn bm25a_facet_fseg_close_all(fsegs: *mut c_void, nseg: c_int) {
    let mut a = Bm25aCall::default();
    a.p[0] = fsegs;
    a.i[0] = i64::from(nseg);
    unsafe { fct_nf(12, a) };
}
pub(crate) unsafe fn bm25a_facet_fseg_probe_sb_try(
    fsegs: *mut c_void,
    seg_idx: c_int,
    sb: u32,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = fsegs;
    a.i[0] = i64::from(seg_idx);
    a.u[0] = u64::from(sb);
    let st = unsafe { bm25a_leaf_facet(13, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *rc_out = a.i[1] as c_int };
    }
    st
}
pub(crate) unsafe fn bm25a_facet_fseg_page_live_try(
    fsegs: *mut c_void,
    seg_idx: c_int,
    page: c_int,
    live_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = fsegs;
    a.p[1] = live_out.cast();
    a.i[0] = i64::from(seg_idx);
    a.i[1] = i64::from(page);
    unsafe { bm25a_leaf_facet(14, &mut a, err) }
}
pub(crate) unsafe fn bm25a_facet_fseg_probe_end(fsegs: *mut c_void, seg_idx: c_int) {
    let mut a = Bm25aCall::default();
    a.p[0] = fsegs;
    a.i[0] = i64::from(seg_idx);
    unsafe { fct_nf(15, a) };
}
pub(crate) unsafe fn bm25a_facet_fseg_dict_begin_try(
    fsegs: *mut c_void,
    nseg: c_int,
    chunkcx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = fsegs;
    a.p[1] = chunkcx;
    a.i[0] = i64::from(nseg);
    unsafe { bm25a_leaf_facet(16, &mut a, err) }
}
pub(crate) unsafe fn bm25a_facet_fseg_dict_next_try(
    fsegs: *mut c_void,
    seg_idx: c_int,
    term_out: *mut *const c_char,
    len_out: *mut c_int,
    more_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = fsegs;
    a.i[0] = i64::from(seg_idx);
    let st = unsafe { bm25a_leaf_facet(17, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *term_out = a.p[1].cast();
            *len_out = a.i[1] as c_int;
            *more_out = a.b[0];
        }
    }
    st
}
pub(crate) unsafe fn bm25a_facet_fseg_term_info(
    fsegs: *mut c_void,
    seg_idx: c_int,
    is_inline_out: *mut bool,
    keys_out: *mut *const u64,
    df_out: *mut u32,
) {
    let mut a = Bm25aCall::default();
    a.p[0] = fsegs;
    a.i[0] = i64::from(seg_idx);
    let r = unsafe { fct_nf(18, a) };
    unsafe {
        *is_inline_out = r.b[0];
        *keys_out = r.p[1].cast();
        *df_out = r.u[0] as u32;
    }
}
pub(crate) unsafe fn bm25a_facet_fseg_post_open_try(
    fsegs: *mut c_void,
    seg_idx: c_int,
    tmpcx: *mut c_void,
    cur_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = fsegs;
    a.p[1] = tmpcx;
    a.i[0] = i64::from(seg_idx);
    let st = unsafe { bm25a_leaf_facet(19, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *cur_out = a.p[2] };
    }
    st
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
    let mut a = Bm25aCall::default();
    a.p[0] = fsegs;
    a.p[1] = tmpcx;
    a.i[0] = i64::from(seg_idx);
    unsafe { fct_nf(21, a) };
}
pub(crate) unsafe fn bm25a_facet_fwd_open_try(
    heap: *mut c_void,
    findex: *mut c_void,
    out_fwd: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = heap;
    a.p[1] = findex;
    let st = unsafe { bm25a_leaf_facet(22, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_fwd = a.p[2] };
    }
    st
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
        leaf_try(
            bm25a_leaf_facet,
            23,
            err,
            |a| {
                a.set_p(&[fwd, fst, tmpcx, term_buf.cast()]);
                a.u = [u64::from(blk), u64::from(off), 0, 0, 0, 0];
            },
            |a| *term_len_out = a.i[0] as c_int,
        )
    }
}
pub(crate) unsafe fn bm25a_facet_fwd_close(fwd: *mut c_void) {
    let mut a = Bm25aCall::default();
    a.p[0] = fwd;
    unsafe { fct_nf(24, a) };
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
    let mut a = Bm25aCall::default();
    a.p[0] = rec.cast_mut().cast();
    a.p[1] = state_slot.cast();
    a.p[2] = out_buf.cast();
    a.i = [
        i64::from(op),
        i64::from(kb),
        i64::from(rec_len),
        i64::from(out_cap),
        0,
        0,
    ];
    let st = unsafe { bm25a_leaf_facet(25, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_len = a.i[4] as c_int;
            *ok_out = a.b[0];
        }
    }
    st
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
    let mut a = Bm25aCall::default();
    a.p[0] = rsinfo;
    a.p[1] = term.cast_mut().cast();
    a.p[2] = state_slot.cast();
    a.p[3] = out_buf.cast();
    a.b[0] = partial;
    a.i = [
        i64::from(op),
        i64::from(kb),
        lim,
        i64::from(term_len),
        count,
        i64::from(out_cap),
    ];
    let st = unsafe { bm25a_leaf_facet(26, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_len = a.i[3] as c_int;
            *out_count = a.i[4];
            *ok_out = a.b[1];
        }
    }
    st
}
pub(crate) unsafe fn bm25a_facet_sort_kb(kb: c_int) -> c_int {
    let mut a = Bm25aCall::default();
    a.i[0] = i64::from(kb);
    unsafe { fct_nf(27, a).i[1] as c_int }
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
    let mut a = Bm25aCall::default();
    a.p[0] = br;
    a.p[1] = offmask.cast_mut().cast();
    a.u[0] = u64::from(blk);
    let st = unsafe { bm25a_leaf_facet(29, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *bytes_out = a.u[1] as usize };
    }
    st
}
pub(crate) unsafe fn bm25a_facet_f2_tidbridge_probe(
    br: *mut c_void,
    tid: *const u64,
    live: *const u64,
    n: c_int,
    probed_out: *mut u64,
) -> c_int {
    let mut a = Bm25aCall::default();
    a.p[0] = br;
    a.p[1] = tid.cast_mut().cast();
    a.p[2] = live.cast_mut().cast();
    a.p[3] = probed_out.cast();
    a.i[0] = i64::from(n);
    unsafe { fct_nf(30, a).i[1] as c_int }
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
