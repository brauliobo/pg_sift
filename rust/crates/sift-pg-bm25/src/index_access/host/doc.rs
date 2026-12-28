use crate::index_access::build::progress::extract_tsort_begin_rs;
use crate::index_access::guarded_call;
use crate::index_access::host::system::{
    Bm25aCall, Bm25aDirMeta, Bm25aDocTextState, Bm25aProbeRowOut, leaf_try,
};
use crate::{SiftSegEntry, SiftTermFreq};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSlot, PgExecutorState, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[repr(C)]
pub(crate) struct CDocCursor {
    pub(crate) sort: *mut c_void,
    pub(crate) key: u64,
    pub(crate) dl: u16,
    pub(crate) nterms: u32,
    pub(crate) terms: *mut SiftTermFreq,
    pub(crate) maxterms: u32,
    pub(crate) any: bool,
}
use crate::pg::externs::GetTopTransactionIdIfAny;
#[inline]
pub(crate) fn bm25a_attr_datum(typid: u32, d: u64) -> i64 {
    unsafe { crate::planner_maintenance::pg_syms::sift_attr_datum(typid, d as usize) }
}
unsafe extern "C" {
    pub(crate) fn bm25a_leaf_doc(op: c_int, a: *mut Bm25aCall, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn bm25a_leaf_uniq(op: c_int, a: *mut Bm25aCall, err: *mut SiftErrBuf)
    -> SiftStatus;
    fn tuplesort_markpos(state: *mut c_void);
    fn tuplesort_restorepos(state: *mut c_void);
}
pub(crate) unsafe fn bm25a_doc_keys_init_try(
    index: *mut HostRel,
    keys: *mut c_void,
    cx: *mut HostMemCtx,
    with_hash: bool,
) -> Result<(), SiftError> {
    unsafe {
        Bm25aCall::new((index, keys, cx))
            .flags([with_hash])
            .invoke(bm25a_leaf_doc, 0)
    }?;
    Ok(())
}
pub(crate) unsafe fn bm25a_doc_keys_index(keys: *const c_void) -> *mut HostRel {
    let a = Bm25aCall::new((keys.cast_mut(),));
    unsafe { a.invoke_infallible(bm25a_leaf_doc, 1).p[1].cast() }
}
pub(crate) unsafe fn bm25a_doc_slot_values_try(
    heap: *mut HostRel,
    info: *mut c_void,
    slot: *mut HostSlot,
    estate: *mut PgExecutorState,
    values: *mut u64,
    isnull: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        Bm25aCall::new((heap, info, slot, estate, values, isnull)).invoke(bm25a_leaf_doc, 3)
    }?;
    Ok(())
}
pub(crate) unsafe fn bm25a_doc_hash_col_try(
    keys: *mut c_void,
    k: c_int,
    val: u64,
    seed: u64,
) -> Result<u64, SiftError> {
    let a = unsafe {
        Bm25aCall::new((keys,))
            .ints([i64::from(k)])
            .uints([val, seed])
            .invoke(bm25a_leaf_doc, 4)
    }?;
    Ok(a.u[2])
}
pub(crate) unsafe fn bm25a_attr_index_inc_types(
    index: *mut HostRel,
    types_out: *mut u32,
    attnos_out: *mut i16,
    nkey_out: &mut c_int,
    ncols_out: &mut c_int,
) {
    let a = Bm25aCall::new((index, types_out, attnos_out));
    let r = unsafe { a.invoke_infallible(bm25a_leaf_doc, 7) };
    *nkey_out = r.i[0] as i32;
    *ncols_out = r.i[1] as i32;
}
pub(crate) struct Bm25aAttrFetchHeapTryArgs<'a0> {
    pub(crate) types: *const u32,
    pub(crate) intlike: *const bool,
    pub(crate) vals: *mut i64,
    pub(crate) state: *mut u8,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn bm25a_attr_fetch_heap_try(
    heap: *mut HostRel,
    blk: u32,
    offs: *const u16,
    n: c_int,
    ncols: c_int,
    attnos: *const i16,
    Bm25aAttrFetchHeapTryArgs {
        types,
        intlike,
        vals,
        state,
        err,
    }: Bm25aAttrFetchHeapTryArgs<'_>,
) -> SiftStatus {
    let mut a = Bm25aCall::new((
        heap,
        offs.cast_mut(),
        attnos.cast_mut(),
        types.cast_mut(),
        intlike.cast_mut(),
        vals,
        state,
    ));
    a.u[0] = u64::from(blk);
    a.i[0] = i64::from(n);
    a.i[1] = i64::from(ncols);
    unsafe { bm25a_leaf_doc(9, &mut a, err) }
}
pub(crate) struct Bm25aAttrFetchTableTryArgs<'a0> {
    pub(crate) heap: *mut HostRel,
    pub(crate) slot: *mut HostSlot,
    pub(crate) blk: u32,
    pub(crate) offs: *const u16,
    pub(crate) n: c_int,
    pub(crate) ncols: c_int,
    pub(crate) attnos: *const i16,
    pub(crate) types: *const u32,
    pub(crate) intlike: *const bool,
    pub(crate) vals: *mut i64,
    pub(crate) state: *mut u8,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn bm25a_attr_fetch_table_try(
    Bm25aAttrFetchTableTryArgs {
        heap,
        slot,
        blk,
        offs,
        n,
        ncols,
        attnos,
        types,
        intlike,
        vals,
        state,
        err,
    }: Bm25aAttrFetchTableTryArgs<'_>,
) -> SiftStatus {
    let mut a = Bm25aCall::new((
        heap,
        offs.cast_mut(),
        attnos.cast_mut(),
        types.cast_mut(),
        intlike.cast_mut(),
        vals,
        state,
        slot,
    ));
    a.u[0] = u64::from(blk);
    a.i[0] = i64::from(n);
    a.i[1] = i64::from(ncols);
    unsafe { bm25a_leaf_doc(10, &mut a, err) }
}
pub(crate) unsafe fn bm25a_doccursor_next_datum_try(
    c: *mut c_void,
    payload_out: &mut *const u8,
    plen_out: &mut usize,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = c;
    a.b[1] = true;
    let st = unsafe { crate::index_access::host::build::bm25a_leaf_extract(15, &mut a, err) };
    if st == SiftStatus::Ok {
        *payload_out = a.p[1].cast();
        *plen_out = a.u[0] as usize;
        *ok_out = a.b[0];
    }
    st
}
pub(crate) unsafe fn bm25a_doccursor_meta(
    c: *mut c_void,
    key_out: &mut u64,
    any_out: &mut bool,
    maxterms_out: &mut u32,
    terms_out: &mut *mut SiftTermFreq,
) {
    let dc = unsafe { &*(c.cast::<CDocCursor>()) };
    *key_out = dc.key;
    *any_out = dc.any;
    *maxterms_out = dc.maxterms;
    *terms_out = dc.terms;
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
) -> Result<(), SiftError> {
    unsafe {
        let sort = (*(c.cast::<CDocCursor>())).sort;
        guarded_call(|| {
            if restore {
                tuplesort_restorepos(sort);
            } else {
                tuplesort_markpos(sort);
            }
        })
    }
}
pub(crate) fn bm25a_doctext_top_xid_valid() -> bool {
    unsafe { GetTopTransactionIdIfAny() != 0 }
}
pub(crate) unsafe fn bm25a_doctext_stages_rows(heap: *mut HostRel) -> bool {
    let a = Bm25aCall::new((heap,));
    unsafe { a.invoke_infallible(bm25a_leaf_doc, 17).b[0] }
}
pub(crate) fn bm25a_doctext_other_writers_try(relid: u32, wait: bool) -> Result<bool, SiftError> {
    let a = unsafe {
        Bm25aCall::new(())
            .uints([u64::from(relid)])
            .flags([wait])
            .invoke(bm25a_leaf_doc, 18)
    }?;
    Ok(a.b[1])
}
pub(crate) unsafe fn bm25a_doctext_get_state(dt: *const c_void, out: *mut Bm25aDocTextState) {
    let a = Bm25aCall::new((dt.cast_mut(), out));
    unsafe { a.invoke_infallible(bm25a_leaf_doc, 21) };
}
pub(crate) unsafe fn bm25a_doctext_set_state(dt: *mut c_void, st: *const Bm25aDocTextState) {
    let a = Bm25aCall::new((dt, st.cast_mut()));
    unsafe { a.invoke_infallible(bm25a_leaf_doc, 22) };
}
pub(crate) unsafe fn bm25a_doctext_snapshot_push_try(
    _dt: *mut c_void,
    pop_first: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::index_access::build::progress::doctext_snap_swap_rs(pop_first, err) }
}
pub(crate) unsafe fn bm25a_doctext_fetch_any_try(
    dt: *mut c_void,
    blk: u32,
    off: u16,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    let a = unsafe {
        Bm25aCall::new((dt,))
            .uints([u64::from(blk), u64::from(off)])
            .invoke(bm25a_leaf_doc, 24)
    }?;
    *ok_out = a.b[0];
    Ok(())
}
pub(crate) unsafe fn bm25a_doctext_heap(dt: *const c_void) -> *mut HostRel {
    let a = Bm25aCall::new((dt.cast_mut(),));
    unsafe { a.invoke_infallible(bm25a_leaf_doc, 21).p[1].cast() }
}
pub(crate) unsafe fn bm25a_doctext_form_datum_try(
    dt: *mut c_void,
    values: *mut u64,
    isnull: *mut bool,
    pertuple_cx_out: &mut *mut HostMemCtx,
    keys_out: &mut *mut c_void,
    an_out: &mut *mut c_void,
) -> Result<(), SiftError> {
    let a = unsafe { Bm25aCall::new((dt, values, isnull)).invoke(bm25a_leaf_doc, 26) }?;
    *pertuple_cx_out = a.p[3].cast();
    *keys_out = a.p[4];
    *an_out = a.p[5];
    Ok(())
}
pub(crate) unsafe fn bm25a_doctext_fetch_order_try(
    dt: *mut c_void,
    blk: u32,
    off: u16,
) -> Result<u64, SiftError> {
    let a = unsafe {
        Bm25aCall::new((dt,))
            .uints([u64::from(blk), u64::from(off)])
            .invoke(bm25a_leaf_doc, 28)
    }?;
    Ok(a.u[2])
}
pub(crate) unsafe fn bm25a_doctext_window_set_key(dt: *mut c_void, idx: u32, key: u64) {
    unsafe {
        let a = Bm25aCall::new((dt,));
        let r = a.invoke_infallible(bm25a_leaf_doc, 21);
        *r.p[3].cast::<u64>().add(idx as usize) = key;
    }
}
pub(crate) unsafe fn bm25a_doctext_window_get_key(dt: *const c_void, idx: u32) -> u64 {
    unsafe {
        let a = Bm25aCall::new((dt.cast_mut(),));
        let r = a.invoke_infallible(bm25a_leaf_doc, 21);
        *r.p[3].cast::<u64>().add(idx as usize)
    }
}
pub(crate) struct Bm25aDoctextWindowStoreTryArgs<'a0, 'a1> {
    pub(crate) dt: *mut c_void,
    pub(crate) idx: u32,
    pub(crate) unread: bool,
    pub(crate) text_ptr: *mut c_void,
    pub(crate) ukey: u64,
    pub(crate) has_ukey: bool,
    pub(crate) bytes_out: &'a0 mut usize,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn bm25a_doctext_window_store_try(
    Bm25aDoctextWindowStoreTryArgs {
        dt,
        idx,
        unread,
        text_ptr,
        ukey,
        has_ukey,
        bytes_out,
        err,
    }: Bm25aDoctextWindowStoreTryArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        leaf_try(
            bm25a_leaf_doc,
            31,
            err,
            |a| {
                a.p[0] = dt;
                a.p[1] = text_ptr;
                a.u[0] = u64::from(idx);
                a.u[1] = ukey;
                a.b[0] = unread;
                a.b[1] = has_ukey;
            },
            |a| *bytes_out = a.u[2] as usize,
        )
    }
}
pub(crate) unsafe fn bm25a_doctext_window_take(
    dt: *mut c_void,
    idx: u32,
    unread_out: &mut bool,
    text_out: &mut *mut c_void,
    ukey_out: &mut u64,
    has_ukey_out: &mut bool,
    an_out: &mut *mut c_void,
) {
    unsafe {
        let a = Bm25aCall::new((dt,));
        let r = a.invoke_infallible(bm25a_leaf_doc, 21);
        let i = idx as usize;
        {
            let t = *r.p[4].cast::<*mut c_void>().add(i);
            let ur = t == r.p[7];
            *unread_out = ur;
            *text_out = if ur { ptr::null_mut() } else { t };
            *ukey_out = *r.p[5].cast::<u64>().add(i);
            *has_ukey_out = *r.p[6].cast::<bool>().add(i);
            *an_out = r.u[0] as usize as *mut c_void;
        }
    }
}
/* ---- Unique leaves ---- */
pub(crate) struct Bm25aUniqueProberOpenTryArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) has_segcx: bool,
    pub(crate) info_out: &'a0 mut *mut c_void,
    pub(crate) estate_out: &'a1 mut *mut c_void,
    pub(crate) slot_out: &'a2 mut *mut HostSlot,
    pub(crate) fetch_out: &'a3 mut *mut c_void,
    pub(crate) pred_out: &'a4 mut *mut c_void,
    pub(crate) err: &'a5 mut SiftErrBuf,
}
pub(crate) unsafe fn bm25a_unique_prober_open_try(
    Bm25aUniqueProberOpenTryArgs {
        heap,
        index,
        has_segcx,
        info_out,
        estate_out,
        slot_out,
        fetch_out,
        pred_out,
        err,
    }: Bm25aUniqueProberOpenTryArgs<'_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        leaf_try(
            bm25a_leaf_uniq,
            0,
            err,
            |a| {
                a.p[0] = heap.cast();
                a.p[1] = index.cast();
                a.b[0] = has_segcx;
            },
            |a| {
                *info_out = a.p[2];
                *estate_out = a.p[3];
                *slot_out = a.p[4].cast();
                *fetch_out = a.p[5];
                *pred_out = a.p[6];
            },
        )
    }
}
pub(crate) unsafe fn bm25a_unique_fetch_begin_try(
    heap: *mut HostRel,
) -> Result<*mut c_void, SiftError> {
    let a = unsafe { Bm25aCall::new((heap,)).invoke(bm25a_leaf_uniq, 2) }?;
    Ok(a.p[1])
}
pub(crate) unsafe fn bm25a_unique_fetch_end(slot: *mut HostSlot, fetch: *mut c_void) {
    let a = Bm25aCall::new((slot, fetch));
    unsafe { a.invoke_infallible(bm25a_leaf_uniq, 3) };
}
pub(crate) struct Bm25aUniqueProbeRowTryArgs<'a0, 'a1> {
    pub(crate) index: *mut HostRel,
    pub(crate) info: *mut c_void,
    pub(crate) estate: *mut PgExecutorState,
    pub(crate) slot: *mut HostSlot,
    pub(crate) fetch: *mut c_void,
    pub(crate) pred: *mut c_void,
    pub(crate) blk: u32,
    pub(crate) off: u16,
    pub(crate) values: *const u64,
    pub(crate) isnull: *const bool,
    pub(crate) out: &'a0 mut Bm25aProbeRowOut,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn bm25a_unique_probe_row_try(
    Bm25aUniqueProbeRowTryArgs {
        index,
        info,
        estate,
        slot,
        fetch,
        pred,
        blk,
        off,
        values,
        isnull,
        out,
        err,
    }: Bm25aUniqueProbeRowTryArgs<'_, '_>,
) -> SiftStatus {
    let mut a = Bm25aCall::new((
        index,
        info,
        estate,
        slot,
        fetch,
        pred,
        values.cast_mut(),
        isnull.cast_mut(),
    ));
    a.u[0] = u64::from(blk);
    a.u[1] = u64::from(off);
    let st = unsafe { bm25a_leaf_uniq(4, &mut a, err) };
    if st == SiftStatus::Ok {
        out.status = a.i[0] as i32;
        out.xwait = a.u[2] as u32;
        out.token = a.u[3] as u32;
    }
    st
}
pub(crate) unsafe fn bm25a_unique_dir_read_try(
    index: *mut HostRel,
    layout: u32,
    dir_out: &mut *mut c_void,
    meta_out: *mut Bm25aDirMeta,
) -> Result<(), SiftError> {
    unsafe {
        let a = Bm25aCall::new((index, meta_out))
            .uints([u64::from(layout)])
            .invoke(bm25a_leaf_uniq, 8)?;
        *dir_out = a.p[2];
        Ok(())
    }
}
pub(crate) unsafe fn bm25a_unique_dir_entry(
    dir: *const c_void,
    idx: c_int,
    entry_out: &mut SiftSegEntry,
) {
    let mut n: c_int = 0;
    let segs = unsafe { crate::dispatch::live::pg_dir_segs(dir.cast(), &mut n) };
    if idx >= 0 && idx < n && !segs.is_null() {
        unsafe { *entry_out = *segs.add(idx as usize) };
    }
}
pub(crate) unsafe fn bm25a_unique_seg_open_try(
    index: *mut HostRel,
    entry: &SiftSegEntry,
    once: bool,
    parent_cx: *mut HostMemCtx,
    seg_out: &mut *mut c_void,
    seg_mcxt_out: &mut *mut HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cx = if once {
            parent_cx
        } else {
            let mut c = ptr::null_mut();
            crate::try_status!(crate::index_access::host::system::bm25a_mcxt_create_try(
                parent_cx,
                c"sift unique reader".as_ptr(),
                false,
                &mut c,
                err,
            ));
            c
        };
        crate::index_access::guarded_status(err, || {
            let seg = if once {
                crate::seg_api::sift_seg_open_once(index, entry, cx)
            } else {
                crate::seg_api::sift_seg_open(index, entry, cx)
            };
            *seg_out = seg.cast();
            *seg_mcxt_out = (*seg).mcxt;
        })
    }
}
pub(crate) unsafe fn bm25a_unique_seg_close(seg: *mut c_void) {
    if !seg.is_null() {
        unsafe { crate::segment::sift_seg_close(seg.cast()) };
    }
}
pub(crate) unsafe fn bm25a_unique_tsort_begin_try(
    work_kb: c_int,
    desc_out: &mut *mut c_void,
    sort_out: &mut *mut c_void,
    put_out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *desc_out = ptr::null_mut();
        *put_out = ptr::null_mut();
        extract_tsort_begin_rs(work_kb, false, sort_out, err)
    }
}
pub(crate) unsafe fn bm25a_unique_tsort_put_try(
    sort: *mut c_void,
    _put: *mut c_void,
    key: i64,
    blk: u32,
    off: u16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut raw = [0u8; 14];
    raw[..8].copy_from_slice(&(key as u64).to_be_bytes());
    raw[8..12].copy_from_slice(&blk.to_be_bytes());
    raw[12..14].copy_from_slice(&off.to_be_bytes());
    unsafe {
        crate::index_access::host::ranges::bm25a_extract_tsort_bytea_put_try(
            sort,
            raw.as_ptr(),
            raw.len(),
            err,
        )
    }
}
pub(crate) unsafe fn bm25a_unique_tsort_perform_try(
    _desc: *mut c_void,
    sort: *mut c_void,
    got_out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *got_out = ptr::null_mut();
        crate::index_access::host::ranges::bm25a_extract_tsort_bytea_perform_try(sort, false, err)
    }
}
pub(crate) unsafe fn bm25a_unique_tsort_next_try(
    sort: *mut c_void,
    _got: *mut c_void,
    key_out: &mut i64,
    blk_out: &mut u32,
    off_out: &mut u16,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut ptr = ptr::null();
    let mut len: usize = 0;
    let st = unsafe {
        crate::index_access::host::ranges::bm25a_extract_tsort_bytea_get_try(
            sort, &mut ptr, &mut len, ok_out, err,
        )
    };
    if st == SiftStatus::Ok && (*ok_out) && len >= 14 && !ptr.is_null() {
        let raw = unsafe { core::slice::from_raw_parts(ptr, 14) };
        *key_out = u64::from_be_bytes(raw[..8].try_into().unwrap_or([0; 8])) as i64;
        *blk_out = u32::from_be_bytes(raw[8..12].try_into().unwrap_or([0; 4]));
        *off_out = u16::from_be_bytes(raw[12..14].try_into().unwrap_or([0; 2]));
    }
    st
}
pub(crate) unsafe fn bm25a_unique_tsort_end(
    sort: *mut c_void,
    _put: *mut c_void,
    _got: *mut c_void,
) {
    if !sort.is_null() {
        unsafe { crate::index_access::host::ranges::bm25a_extract_tsort_end(sort) };
    }
}
pub(crate) struct Bm25aUniqueFetchRowValuesTryArgs<'a0, 'a1> {
    pub(crate) info: *mut c_void,
    pub(crate) estate: *mut PgExecutorState,
    pub(crate) slot: *mut HostSlot,
    pub(crate) fetch: *mut c_void,
    pub(crate) blk: u32,
    pub(crate) off: u16,
    pub(crate) values: *mut u64,
    pub(crate) isnull: *mut bool,
    pub(crate) found_out: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn bm25a_unique_fetch_row_values_try(
    Bm25aUniqueFetchRowValuesTryArgs {
        info,
        estate,
        slot,
        fetch,
        blk,
        off,
        values,
        isnull,
        found_out,
        err,
    }: Bm25aUniqueFetchRowValuesTryArgs<'_, '_>,
) -> SiftStatus {
    let mut a = Bm25aCall::new((info, estate, slot, fetch, values, isnull));
    a.u[0] = u64::from(blk);
    a.u[1] = u64::from(off);
    let st = unsafe { bm25a_leaf_uniq(17, &mut a, err) };
    if st == SiftStatus::Ok {
        *found_out = a.b[0];
    }
    st
}
