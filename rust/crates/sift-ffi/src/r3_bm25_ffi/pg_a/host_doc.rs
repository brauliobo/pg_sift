//! Doc, Attr, DocText, and Unique leaf wrappers over `bm25a_leaf_doc` and `bm25a_leaf_uniq`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::{SiftAnalyzerConfig, SiftTermFreq};
use crate::flip1_bm25::SiftSegEntry;
use crate::r3_bm25_ffi::pg_a::host_a::{
    Bm25aCall, Bm25aDirMeta, Bm25aDocTextState, Bm25aProbeRowOut, leaf_try,
};

#[repr(C)]
struct CDocCursor {
    sort: *mut c_void,
    key: u64,
    dl: u16,
    nterms: u32,
    terms: *mut SiftTermFreq,
    maxterms: u32,
    any: bool,
}

unsafe extern "C" {
    pub(crate) fn bm25a_leaf_doc(op: c_int, a: *mut Bm25aCall, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn bm25a_leaf_uniq(op: c_int, a: *mut Bm25aCall, err: *mut SiftErrBuf)
    -> SiftStatus;
    fn sift_attr_datum(typid: u32, d: u64) -> i64;
    fn GetTopTransactionIdIfAny() -> u32;
    fn tuplesort_markpos(state: *mut c_void);
    fn tuplesort_restorepos(state: *mut c_void);
    fn r3_pg_tsort_begin_bytea(
        work_kb: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn r3_pg_tsort_put_bytes(
        sort: *mut c_void,
        raw: *const u8,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn r3_pg_tsort_perform(sort: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn r3_pg_tsort_get_bytes(
        sort: *mut c_void,
        dst: *mut u8,
        len: usize,
        ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn r3_pg_tsort_end(sort: *mut c_void);
}

#[inline]
unsafe fn doc_nf(op: c_int, mut a: Bm25aCall) -> Bm25aCall {
    let _ = unsafe { bm25a_leaf_doc(op, &mut a, ptr::null_mut()) };
    a
}

#[inline]
unsafe fn uniq_nf(op: c_int, mut a: Bm25aCall) -> Bm25aCall {
    let _ = unsafe { bm25a_leaf_uniq(op, &mut a, ptr::null_mut()) };
    a
}

pub(crate) unsafe fn bm25a_doc_keys_init_try(
    index: *mut c_void,
    keys: *mut c_void,
    cx: *mut c_void,
    with_hash: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = index;
    a.p[1] = keys;
    a.p[2] = cx;
    a.b[0] = with_hash;
    unsafe { bm25a_leaf_doc(0, &mut a, err) }
}
pub(crate) unsafe fn bm25a_doc_keys_index(keys: *const c_void) -> *mut c_void {
    let mut a = Bm25aCall::default();
    a.p[0] = keys.cast_mut();
    unsafe { doc_nf(1, a).p[1] }
}
pub(crate) unsafe fn bm25a_doc_col_text_try(
    keys: *mut c_void,
    k: c_int,
    val: u64,
    out_text: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = keys;
    a.i[0] = i64::from(k);
    a.u[0] = val;
    let st = unsafe { bm25a_leaf_doc(2, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_text = a.p[1] };
    }
    st
}
pub(crate) unsafe fn bm25a_doc_slot_values_try(
    heap: *mut c_void,
    info: *mut c_void,
    slot: *mut c_void,
    estate: *mut c_void,
    values: *mut u64,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p = [
        heap,
        info,
        slot,
        estate,
        values.cast(),
        isnull.cast(),
        ptr::null_mut(),
        ptr::null_mut(),
    ];
    unsafe { bm25a_leaf_doc(3, &mut a, err) }
}
pub(crate) unsafe fn bm25a_doc_hash_col_try(
    keys: *mut c_void,
    k: c_int,
    val: u64,
    seed: u64,
    out_hash: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = keys;
    a.i[0] = i64::from(k);
    a.u[0] = val;
    a.u[1] = seed;
    let st = unsafe { bm25a_leaf_doc(4, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_hash = a.u[2] };
    }
    st
}
pub(crate) unsafe fn bm25a_attr_datum(typid: u32, d: u64) -> i64 {
    unsafe { sift_attr_datum(typid, d) }
}
pub(crate) unsafe fn bm25a_attr_deconstruct_array_try(
    d: u64,
    elem_type_out: *mut u32,
    elems_out: *mut *mut u64,
    nulls_out: *mut *mut bool,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.u[0] = d;
    let st = unsafe { bm25a_leaf_doc(6, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *elem_type_out = a.u[1] as u32;
            *elems_out = a.p[0].cast();
            *nulls_out = a.p[1].cast();
            *n_out = a.i[0] as c_int;
        }
    }
    st
}
pub(crate) unsafe fn bm25a_attr_index_inc_types(
    index: *mut c_void,
    types_out: *mut u32,
    attnos_out: *mut i16,
    nkey_out: *mut c_int,
    ncols_out: *mut c_int,
) {
    let mut a = Bm25aCall::default();
    a.p[0] = index;
    a.p[1] = types_out.cast();
    a.p[2] = attnos_out.cast();
    let r = unsafe { doc_nf(7, a) };
    unsafe {
        *nkey_out = r.i[0] as c_int;
        *ncols_out = r.i[1] as c_int;
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_attr_src_alloc_try(
    wt: *mut c_void,
    mcxt: *mut c_void,
    heap_out: *mut *mut c_void,
    slot_out: *mut *mut c_void,
    attnos_out: *mut i16,
    types_out: *mut u32,
    ncols_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = wt;
    a.p[1] = mcxt;
    a.p[2] = attnos_out.cast();
    a.p[3] = types_out.cast();
    let st = unsafe { bm25a_leaf_doc(8, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *heap_out = a.p[4];
            *slot_out = a.p[5];
            *ncols_out = a.i[0] as c_int;
        }
    }
    st
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_attr_fetch_heap_try(
    heap: *mut c_void,
    blk: u32,
    offs: *const u16,
    n: c_int,
    ncols: c_int,
    attnos: *const i16,
    types: *const u32,
    intlike: *const bool,
    vals: *mut i64,
    state: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p = [
        heap,
        offs.cast_mut().cast(),
        attnos.cast_mut().cast(),
        types.cast_mut().cast(),
        intlike.cast_mut().cast(),
        vals.cast(),
        state.cast(),
        ptr::null_mut(),
    ];
    a.u[0] = u64::from(blk);
    a.i[0] = i64::from(n);
    a.i[1] = i64::from(ncols);
    unsafe { bm25a_leaf_doc(9, &mut a, err) }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_attr_fetch_table_try(
    heap: *mut c_void,
    slot: *mut c_void,
    blk: u32,
    offs: *const u16,
    n: c_int,
    ncols: c_int,
    attnos: *const i16,
    types: *const u32,
    intlike: *const bool,
    vals: *mut i64,
    state: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p = [
        heap,
        offs.cast_mut().cast(),
        attnos.cast_mut().cast(),
        types.cast_mut().cast(),
        intlike.cast_mut().cast(),
        vals.cast(),
        state.cast(),
        slot,
    ];
    a.u[0] = u64::from(blk);
    a.i[0] = i64::from(n);
    a.i[1] = i64::from(ncols);
    unsafe { bm25a_leaf_doc(10, &mut a, err) }
}
pub(crate) unsafe fn bm25a_attr_src_close_leaf(heap: *mut c_void, slot: *mut c_void) {
    let mut a = Bm25aCall::default();
    a.p[0] = heap;
    a.p[1] = slot;
    unsafe { doc_nf(11, a) };
}
pub(crate) unsafe fn bm25a_doccursor_next_datum_try(
    c: *mut c_void,
    payload_out: *mut *const u8,
    plen_out: *mut usize,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = c;
    let st = unsafe { bm25a_leaf_doc(12, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *payload_out = a.p[1].cast();
            *plen_out = a.u[0] as usize;
            *ok_out = a.b[0];
        }
    }
    st
}
pub(crate) unsafe fn bm25a_doccursor_meta(
    c: *mut c_void,
    key_out: *mut u64,
    any_out: *mut bool,
    maxterms_out: *mut u32,
    terms_out: *mut *mut SiftTermFreq,
) {
    let dc = unsafe { &*(c.cast::<CDocCursor>()) };
    unsafe {
        *key_out = dc.key;
        *any_out = dc.any;
        *maxterms_out = dc.maxterms;
        *terms_out = dc.terms;
    }
}
pub(crate) unsafe fn bm25a_doccursor_set(
    c: *mut c_void,
    any: bool,
    key: u64,
    dl: u16,
    nterms: u32,
    terms: *mut SiftTermFreq,
    maxterms: u32,
) {
    let dc = unsafe { &mut *(c.cast::<CDocCursor>()) };
    dc.any = any;
    dc.key = key;
    dc.dl = dl;
    dc.nterms = nterms;
    dc.terms = terms;
    dc.maxterms = maxterms;
}
pub(crate) unsafe fn bm25a_doccursor_mark_restore_try(
    c: *mut c_void,
    restore: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sort = unsafe { (*(c.cast::<CDocCursor>())).sort };
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            if restore {
                tuplesort_restorepos(sort);
            } else {
                tuplesort_markpos(sort);
            }
        })
    }
}
pub(crate) unsafe fn bm25a_doctext_top_xid_valid() -> bool {
    unsafe { GetTopTransactionIdIfAny() != 0 }
}
pub(crate) unsafe fn bm25a_doctext_stages_rows(heap: *mut c_void) -> bool {
    let mut a = Bm25aCall::default();
    a.p[0] = heap;
    unsafe { doc_nf(17, a).b[0] }
}
pub(crate) unsafe fn bm25a_doctext_other_writers_try(
    relid: u32,
    wait: bool,
    any_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.u[0] = u64::from(relid);
    a.b[0] = wait;
    let st = unsafe { bm25a_leaf_doc(18, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *any_out = a.b[1] };
    }
    st
}
pub(crate) unsafe fn bm25a_doctext_open_leaf_try(
    index: *mut c_void,
    cfg: *const SiftAnalyzerConfig,
    settle: bool,
    windowed: bool,
    out_dt: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = index;
    a.p[1] = cfg.cast_mut().cast();
    a.b[0] = settle;
    a.b[1] = windowed;
    let st = unsafe { bm25a_leaf_doc(19, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_dt = a.p[2] };
    }
    st
}
pub(crate) unsafe fn bm25a_doctext_close_leaf_try(
    dt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = dt;
    unsafe { bm25a_leaf_doc(20, &mut a, err) }
}
pub(crate) unsafe fn bm25a_doctext_get_state(dt: *const c_void, out: *mut Bm25aDocTextState) {
    let mut a = Bm25aCall::default();
    a.p[0] = dt.cast_mut();
    a.p[1] = out.cast();
    unsafe { doc_nf(21, a) };
}
pub(crate) unsafe fn bm25a_doctext_set_state(dt: *mut c_void, st: *const Bm25aDocTextState) {
    let mut a = Bm25aCall::default();
    a.p[0] = dt;
    a.p[1] = st.cast_mut().cast();
    unsafe { doc_nf(22, a) };
}
pub(crate) unsafe fn bm25a_doctext_snapshot_push_try(
    dt: *mut c_void,
    pop_first: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = dt;
    a.b[0] = pop_first;
    unsafe { bm25a_leaf_doc(23, &mut a, err) }
}
pub(crate) unsafe fn bm25a_doctext_fetch_any_try(
    dt: *mut c_void,
    blk: u32,
    off: u16,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = dt;
    a.u[0] = u64::from(blk);
    a.u[1] = u64::from(off);
    let st = unsafe { bm25a_leaf_doc(24, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = a.b[0] };
    }
    st
}
pub(crate) unsafe fn bm25a_doctext_heap(dt: *const c_void) -> *mut c_void {
    let mut a = Bm25aCall::default();
    a.p[0] = dt.cast_mut();
    unsafe { doc_nf(25, a).p[1] }
}
pub(crate) unsafe fn bm25a_doctext_form_datum_try(
    dt: *mut c_void,
    values: *mut u64,
    isnull: *mut bool,
    pertuple_cx_out: *mut *mut c_void,
    keys_out: *mut *mut c_void,
    an_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = dt;
    a.p[1] = values.cast();
    a.p[2] = isnull.cast();
    let st = unsafe { bm25a_leaf_doc(26, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *pertuple_cx_out = a.p[3];
            *keys_out = a.p[4];
            *an_out = a.p[5];
        }
    }
    st
}
pub(crate) unsafe fn bm25a_doctext_window_reset_try(
    dt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = dt;
    unsafe { bm25a_leaf_doc(27, &mut a, err) }
}
pub(crate) unsafe fn bm25a_doctext_fetch_order_try(
    dt: *mut c_void,
    blk: u32,
    off: u16,
    loc_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = dt;
    a.u[0] = u64::from(blk);
    a.u[1] = u64::from(off);
    let st = unsafe { bm25a_leaf_doc(28, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *loc_out = a.u[2] };
    }
    st
}
pub(crate) unsafe fn bm25a_doctext_window_set_key(dt: *mut c_void, idx: u32, key: u64) {
    let mut a = Bm25aCall::default();
    a.p[0] = dt;
    a.u[0] = u64::from(idx);
    a.u[1] = key;
    unsafe { doc_nf(29, a) };
}
pub(crate) unsafe fn bm25a_doctext_window_get_key(dt: *const c_void, idx: u32) -> u64 {
    let mut a = Bm25aCall::default();
    a.p[0] = dt.cast_mut();
    a.u[0] = u64::from(idx);
    unsafe { doc_nf(30, a).u[1] }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_doctext_window_store_try(
    dt: *mut c_void,
    idx: u32,
    unread: bool,
    text_ptr: *mut c_void,
    ukey: u64,
    has_ukey: bool,
    bytes_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = dt;
    a.p[1] = text_ptr;
    a.u[0] = u64::from(idx);
    a.u[1] = ukey;
    a.b[0] = unread;
    a.b[1] = has_ukey;
    let st = unsafe { bm25a_leaf_doc(31, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *bytes_out = a.u[2] as usize };
    }
    st
}
pub(crate) unsafe fn bm25a_doctext_window_take(
    dt: *mut c_void,
    idx: u32,
    unread_out: *mut bool,
    text_out: *mut *mut c_void,
    ukey_out: *mut u64,
    has_ukey_out: *mut bool,
    an_out: *mut *mut c_void,
) {
    let mut a = Bm25aCall::default();
    a.p[0] = dt;
    a.u[0] = u64::from(idx);
    let r = unsafe { doc_nf(32, a) };
    unsafe {
        *unread_out = r.b[0];
        *text_out = r.p[1];
        *ukey_out = r.u[1];
        *has_ukey_out = r.b[1];
        *an_out = r.p[2];
    }
}

/* ---- Unique leaves ---- */

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_unique_prober_open_try(
    heap: *mut c_void,
    index: *mut c_void,
    has_segcx: bool,
    info_out: *mut *mut c_void,
    estate_out: *mut *mut c_void,
    slot_out: *mut *mut c_void,
    fetch_out: *mut *mut c_void,
    pred_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        leaf_try(
            bm25a_leaf_uniq,
            0,
            err,
            |a| {
                a.p[0] = heap;
                a.p[1] = index;
                a.b[0] = has_segcx;
            },
            |a| {
                *info_out = a.p[2];
                *estate_out = a.p[3];
                *slot_out = a.p[4];
                *fetch_out = a.p[5];
                *pred_out = a.p[6];
            },
        )
    }
}
pub(crate) unsafe fn bm25a_unique_prober_close(
    fetch: *mut c_void,
    slot: *mut c_void,
    estate: *mut c_void,
) {
    let mut a = Bm25aCall::default();
    a.p[0] = fetch;
    a.p[1] = slot;
    a.p[2] = estate;
    unsafe { uniq_nf(1, a) };
}
pub(crate) unsafe fn bm25a_unique_fetch_begin_try(
    heap: *mut c_void,
    fetch_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = heap;
    let st = unsafe { bm25a_leaf_uniq(2, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *fetch_out = a.p[1] };
    }
    st
}
pub(crate) unsafe fn bm25a_unique_fetch_end(slot: *mut c_void, fetch: *mut c_void) {
    let mut a = Bm25aCall::default();
    a.p[0] = slot;
    a.p[1] = fetch;
    unsafe { uniq_nf(3, a) };
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_unique_probe_row_try(
    index: *mut c_void,
    info: *mut c_void,
    estate: *mut c_void,
    slot: *mut c_void,
    fetch: *mut c_void,
    pred: *mut c_void,
    blk: u32,
    off: u16,
    values: *const u64,
    isnull: *const bool,
    out: *mut Bm25aProbeRowOut,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p = [
        index,
        info,
        estate,
        slot,
        fetch,
        pred,
        values.cast_mut().cast(),
        isnull.cast_mut().cast(),
    ];
    a.u[0] = u64::from(blk);
    a.u[1] = u64::from(off);
    let st = unsafe { bm25a_leaf_uniq(4, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            (*out).status = a.i[0] as c_int;
            (*out).xwait = a.u[2] as u32;
            (*out).token = a.u[3] as u32;
        }
    }
    st
}
pub(crate) unsafe fn bm25a_unique_lock_try(
    index: *mut c_void,
    blk: u32,
    off: u16,
    unlock: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = index;
    a.u[0] = u64::from(blk);
    a.u[1] = u64::from(off);
    a.b[0] = unlock;
    unsafe { bm25a_leaf_uniq(5, &mut a, err) }
}
pub(crate) unsafe fn bm25a_unique_wait_try(
    heap: *mut c_void,
    xwait: u32,
    token: u32,
    blk: u32,
    off: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = heap;
    a.u = [
        u64::from(xwait),
        u64::from(token),
        u64::from(blk),
        u64::from(off),
        0,
        0,
    ];
    unsafe { bm25a_leaf_uniq(6, &mut a, err) }
}
pub(crate) unsafe fn bm25a_unique_duplicate_try(
    heap: *mut c_void,
    index: *mut c_void,
    values: *const u64,
    isnull: *const bool,
    building: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = heap;
    a.p[1] = index;
    a.p[2] = values.cast_mut().cast();
    a.p[3] = isnull.cast_mut().cast();
    a.b[0] = building;
    unsafe { bm25a_leaf_uniq(7, &mut a, err) }
}
pub(crate) unsafe fn bm25a_unique_dir_read_try(
    index: *mut c_void,
    layout: u32,
    dir_out: *mut *mut c_void,
    meta_out: *mut Bm25aDirMeta,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = index;
    a.p[1] = meta_out.cast();
    a.u[0] = u64::from(layout);
    let st = unsafe { bm25a_leaf_uniq(8, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *dir_out = a.p[2] };
    }
    st
}
pub(crate) unsafe fn bm25a_unique_dir_entry(
    dir: *const c_void,
    idx: c_int,
    entry_out: *mut SiftSegEntry,
) {
    let mut a = Bm25aCall::default();
    a.p[0] = dir.cast_mut();
    a.p[1] = entry_out.cast();
    a.i[0] = i64::from(idx);
    unsafe { uniq_nf(9, a) };
}
pub(crate) unsafe fn bm25a_unique_seg_open_try(
    index: *mut c_void,
    entry: *const SiftSegEntry,
    once: bool,
    parent_cx: *mut c_void,
    seg_out: *mut *mut c_void,
    seg_mcxt_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cx = if once {
        parent_cx
    } else {
        let mut c = ptr::null_mut();
        let st = unsafe {
            crate::r3_bm25_ffi::pg_a::host_a::bm25a_mcxt_create_try(
                parent_cx,
                c"sift unique reader".as_ptr(),
                false,
                &mut c,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        c
    };
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            let seg = if once {
                crate::r3_bm25_ffi::seg_api::sift_seg_open_once(index, entry, cx)
            } else {
                crate::r3_bm25_ffi::seg_api::sift_seg_open(index, entry, cx)
            };
            *seg_out = seg.cast();
            *seg_mcxt_out = (*seg).mcxt;
        })
    }
}
pub(crate) unsafe fn bm25a_unique_seg_close(seg: *mut c_void) {
    if !seg.is_null() {
        unsafe { crate::r3_bm25_ffi::segment::sift_seg_close(seg.cast()) };
    }
}
pub(crate) unsafe fn bm25a_unique_tsort_begin_try(
    work_kb: c_int,
    desc_out: *mut *mut c_void,
    sort_out: *mut *mut c_void,
    put_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *desc_out = ptr::null_mut();
        *put_out = ptr::null_mut();
        r3_pg_tsort_begin_bytea(work_kb, sort_out, err)
    }
}
pub(crate) unsafe fn bm25a_unique_tsort_put_try(
    sort: *mut c_void,
    _put: *mut c_void,
    key: i64,
    blk: u32,
    off: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut raw = [0u8; 14];
    raw[..8].copy_from_slice(&(key as u64).to_be_bytes());
    raw[8..12].copy_from_slice(&blk.to_be_bytes());
    raw[12..14].copy_from_slice(&off.to_be_bytes());
    unsafe { r3_pg_tsort_put_bytes(sort, raw.as_ptr(), raw.len(), err) }
}
pub(crate) unsafe fn bm25a_unique_tsort_perform_try(
    _desc: *mut c_void,
    sort: *mut c_void,
    got_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *got_out = ptr::null_mut();
        r3_pg_tsort_perform(sort, err)
    }
}
pub(crate) unsafe fn bm25a_unique_tsort_next_try(
    sort: *mut c_void,
    _got: *mut c_void,
    key_out: *mut i64,
    blk_out: *mut u32,
    off_out: *mut u16,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut raw = [0u8; 14];
    let st = unsafe { r3_pg_tsort_get_bytes(sort, raw.as_mut_ptr(), raw.len(), ok_out, err) };
    if st == SiftStatus::Ok && unsafe { *ok_out } {
        unsafe {
            *key_out = u64::from_be_bytes(raw[..8].try_into().unwrap_or([0; 8])) as i64;
            *blk_out = u32::from_be_bytes(raw[8..12].try_into().unwrap_or([0; 4]));
            *off_out = u16::from_be_bytes(raw[12..14].try_into().unwrap_or([0; 2]));
        }
    }
    st
}
pub(crate) unsafe fn bm25a_unique_tsort_end(
    sort: *mut c_void,
    _put: *mut c_void,
    _got: *mut c_void,
) {
    if !sort.is_null() {
        unsafe { r3_pg_tsort_end(sort) };
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_unique_fetch_row_values_try(
    info: *mut c_void,
    estate: *mut c_void,
    slot: *mut c_void,
    fetch: *mut c_void,
    blk: u32,
    off: u16,
    values: *mut u64,
    isnull: *mut bool,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p = [
        info,
        estate,
        slot,
        fetch,
        values.cast(),
        isnull.cast(),
        ptr::null_mut(),
        ptr::null_mut(),
    ];
    a.u[0] = u64::from(blk);
    a.u[1] = u64::from(off);
    let st = unsafe { bm25a_leaf_uniq(17, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *found_out = a.b[0] };
    }
    st
}
pub(crate) unsafe fn bm25a_tids_to_pg_list_try(
    tids: *const u64,
    n: usize,
    out_list: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = tids.cast_mut().cast();
    a.u[0] = n as u64;
    let st = unsafe { bm25a_leaf_uniq(18, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_list = a.p[1] };
    }
    st
}
