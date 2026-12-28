use crate::index_access::build::progress::extract_tsort_begin_rs;
use crate::index_access::host::system::{Bm25aDirMeta, Bm25aDocTextState, Bm25aProbeRowOut};
use crate::index_access::requests::Request;
use crate::index_access::{guarded_call, requests};
use crate::{SiftSegEntry, SiftTermFreq};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSlot, PgExecutorState, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[repr(C)]
pub(crate) struct CDocCursor {
    pub(crate) sort: *mut sift_abi::handles::Tuplesortstate,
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
    fn tuplesort_markpos(state: *mut sift_abi::handles::Tuplesortstate);
    fn tuplesort_restorepos(state: *mut sift_abi::handles::Tuplesortstate);
}
pub(crate) unsafe fn bm25a_doc_keys_init_try(
    index: *mut HostRel,
    keys: *mut c_void,
    cx: *mut HostMemCtx,
    with_hash: bool,
) -> Result<(), SiftError> {
    unsafe {
        requests::InitKeys {
            valid: with_hash,
            index: index.cast(),
            keys: keys.cast(),
            analyzer: cx.cast(),
        }
        .invoke()
    }?;
    Ok(())
}
pub(crate) unsafe fn bm25a_doc_keys_index(keys: *const c_void) -> *mut HostRel {
    let a = requests::KeyIndex {
        keys: keys.cast_mut().cast(),
        ..Default::default()
    };
    unsafe { a.invoke_infallible().index.cast() }
}
pub(crate) unsafe fn bm25a_doc_slot_values_try(
    heap: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    slot: *mut HostSlot,
    estate: *mut PgExecutorState,
    values: *mut u64,
    isnull: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        requests::FormKeys {
            slot: heap.cast(),
            info: info.cast(),
            heap: slot.cast(),
            estate: estate.cast(),
            values: values.cast(),
            nulls: isnull.cast(),
        }
        .invoke()
    }?;
    Ok(())
}
pub(crate) unsafe fn bm25a_doc_hash_col_try(
    keys: *mut c_void,
    k: c_int,
    val: u64,
    seed: u64,
) -> Result<u64, SiftError> {
    let request = requests::HashKey {
        value: val,
        hash: seed,
        column: i64::from(k),
        keys: keys.cast(),
        ..Default::default()
    };
    let a = unsafe { request.invoke() }?;
    Ok(a.seed)
}
pub(crate) unsafe fn bm25a_attr_index_inc_types(
    index: *mut HostRel,
    types_out: *mut u32,
    attnos_out: *mut i16,
    nkey_out: &mut c_int,
    ncols_out: &mut c_int,
) {
    let a = requests::IncludedColumns {
        index: index.cast(),
        types: types_out.cast(),
        attributes: attnos_out.cast(),
        ..Default::default()
    };
    let r = unsafe { a.invoke_infallible() };
    *nkey_out = r.keys as c_int;
    *ncols_out = r.count as c_int;
}
pub(crate) unsafe fn bm25a_doccursor_next_datum_try(
    c: *mut c_void,
    payload_out: &mut *const u8,
    plen_out: &mut usize,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = requests::SortGet {
        ..Default::default()
    };
    a.sort = c.cast();
    a.cursor = true;
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *payload_out = a.data.cast();
        *plen_out = a.length as usize;
        *ok_out = a.found;
    }
    st
}
pub(crate) unsafe fn bm25a_doccursor_meta(
    c: *mut CDocCursor,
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
    c: *mut CDocCursor,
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
    c: *mut CDocCursor,
    restore: bool,
) -> Result<(), SiftError> {
    let sort = unsafe { (*(c.cast::<CDocCursor>())).sort };
    unsafe {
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
    let a = requests::StagesRows {
        heap: heap.cast(),
        ..Default::default()
    };
    unsafe { a.invoke_infallible().enabled }
}
pub(crate) fn bm25a_doctext_other_writers_try(relid: u32, wait: bool) -> Result<bool, SiftError> {
    let request = requests::LockConflicts {
        wait,
        relation: u64::from(relid),
        ..Default::default()
    };
    let a = unsafe { request.invoke() }?;
    Ok(a.conflict)
}
pub(crate) unsafe fn bm25a_doctext_get_state(dt: *const c_void, out: *mut Bm25aDocTextState) {
    let a = requests::TextState {
        state: dt.cast_mut().cast(),
        heap: out.cast(),
        ..Default::default()
    };
    unsafe { a.invoke_infallible() };
}
pub(crate) unsafe fn bm25a_doctext_set_state(dt: *mut c_void, st: *const Bm25aDocTextState) {
    let a = requests::SetTextState {
        state: dt.cast(),
        info: st.cast_mut().cast(),
    };
    unsafe { a.invoke_infallible() };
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
    let request = requests::FetchText {
        block: u64::from(blk),
        offset: u64::from(off),
        state: dt.cast(),
        ..Default::default()
    };
    let a = unsafe { request.invoke() }?;
    *ok_out = a.found;
    Ok(())
}
pub(crate) unsafe fn bm25a_doctext_heap(dt: *const c_void) -> *mut HostRel {
    let a = requests::TextState {
        state: dt.cast_mut().cast(),
        ..Default::default()
    };
    unsafe { a.invoke_infallible().heap.cast() }
}
pub(crate) unsafe fn bm25a_doctext_form_datum_try(
    dt: *mut c_void,
    values: *mut u64,
    isnull: *mut bool,
    pertuple_cx_out: &mut *mut HostMemCtx,
    keys_out: &mut *mut c_void,
    an_out: &mut *mut c_void,
) -> Result<(), SiftError> {
    let request = requests::TextKeys {
        state: dt.cast(),
        values: values.cast(),
        nulls: isnull.cast(),
        ..Default::default()
    };
    let a = unsafe { request.invoke() }?;
    *pertuple_cx_out = a.context.cast();
    *keys_out = a.keys.cast();
    *an_out = a.analyzer;
    Ok(())
}
pub(crate) unsafe fn bm25a_doctext_fetch_order_try(
    dt: *mut c_void,
    blk: u32,
    off: u16,
) -> Result<u64, SiftError> {
    let request = requests::FetchOrder {
        block: u64::from(blk),
        offset: u64::from(off),
        state: dt.cast(),
        ..Default::default()
    };
    let a = unsafe { request.invoke() }?;
    Ok(a.order)
}
pub(crate) unsafe fn bm25a_doctext_window_set_key(dt: *mut c_void, idx: u32, key: u64) {
    let a = requests::TextState {
        state: dt.cast(),
        ..Default::default()
    };
    let r = unsafe { a.invoke_infallible() };
    unsafe { *r.keys.cast::<u64>().add(idx as usize) = key };
}
pub(crate) unsafe fn bm25a_doctext_window_get_key(dt: *const c_void, idx: u32) -> u64 {
    let a = requests::TextState {
        state: dt.cast_mut().cast(),
        ..Default::default()
    };
    let r = unsafe { a.invoke_infallible() };
    unsafe { *r.keys.cast::<u64>().add(idx as usize) }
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
        requests::StoreText::run(
            err,
            |a| {
                a.state = dt.cast();
                a.text = text_ptr.cast();
                a.position = u64::from(idx);
                a.key = ukey;
                a.unread = unread;
                a.has_key = has_ukey;
            },
            |a| *bytes_out = a.size as usize,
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
    let a = requests::TextState {
        state: dt.cast(),
        ..Default::default()
    };
    let r = unsafe { a.invoke_infallible() };
    let i = idx as usize;
    unsafe {
        let t = *r.texts.cast::<*mut c_void>().add(i);
        let ur = t == r.order.cast();
        *unread_out = ur;
        *text_out = if ur { ptr::null_mut() } else { t };
        *ukey_out = *r.unique_keys.cast::<u64>().add(i);
        *has_ukey_out = *r.has_keys.cast::<bool>().add(i);
        *an_out = core::ptr::with_exposed_provenance_mut(r.value as usize);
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
        requests::ProbeBegin::run(
            err,
            |a| {
                a.heap = heap.cast();
                a.index = index.cast();
                a.copy_slot = has_segcx;
            },
            |a| {
                *info_out = a.info.cast();
                *estate_out = a.estate;
                *slot_out = a.slot.cast();
                *fetch_out = a.fetch;
                *pred_out = a.keys.cast();
            },
        )
    }
}
pub(crate) unsafe fn bm25a_unique_fetch_begin_try(
    heap: *mut HostRel,
) -> Result<*mut c_void, SiftError> {
    let request = requests::ProbeFetch {
        heap: heap.cast(),
        ..Default::default()
    };
    let a = unsafe { request.invoke() }?;
    Ok(a.fetch)
}
pub(crate) unsafe fn bm25a_unique_fetch_end(slot: *mut HostSlot, fetch: *mut c_void) {
    let a = requests::ProbeClear {
        slot: slot.cast(),
        fetch: fetch.cast(),
    };
    unsafe { a.invoke_infallible() };
}
pub(crate) struct Bm25aUniqueProbeRowTryArgs<'a0, 'a1> {
    pub(crate) index: *mut HostRel,
    pub(crate) info: *mut sift_abi::PgIndexInfo,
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
    let mut a = requests::ProbeRow {
        heap: index.cast(),
        index: info.cast(),
        info: estate.cast(),
        estate: slot.cast(),
        slot: fetch.cast(),
        fetch: pred.cast(),
        keys: values.cast_mut().cast(),
        output: isnull.cast_mut().cast(),
        ..Default::default()
    };
    a.block = u64::from(blk);
    a.offset = u64::from(off);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        out.status = a.count as c_int;
        out.xwait = a.xid as u32;
        out.token = a.token as u32;
    }
    st
}
pub(crate) unsafe fn bm25a_unique_dir_read_try(
    index: *mut HostRel,
    layout: u32,
    dir_out: &mut *mut c_void,
    meta_out: *mut Bm25aDirMeta,
) -> Result<(), SiftError> {
    let request = requests::Directory {
        flags: u64::from(layout),
        index: index.cast(),
        meta: meta_out.cast(),
        ..Default::default()
    };
    let a = unsafe { request.invoke() }?;
    {
        *dir_out = a.directory
    };
    Ok(())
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
    let cx = if once {
        parent_cx
    } else {
        let mut c = ptr::null_mut();
        crate::try_status!(unsafe {
            crate::index_access::host::system::bm25a_mcxt_create_try(
                parent_cx,
                c"sift unique reader".as_ptr(),
                false,
                &mut c,
                err,
            )
        });
        c
    };
    unsafe {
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
    sort_out: &mut *mut sift_abi::handles::Tuplesortstate,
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
    sort: *mut sift_abi::handles::Tuplesortstate,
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
    sort: *mut sift_abi::handles::Tuplesortstate,
    got_out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *got_out = ptr::null_mut();
        crate::index_access::host::ranges::bm25a_extract_tsort_bytea_perform_try(sort, false, err)
    }
}
pub(crate) unsafe fn bm25a_unique_tsort_next_try(
    sort: *mut sift_abi::handles::Tuplesortstate,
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
    sort: *mut sift_abi::handles::Tuplesortstate,
    _put: *mut c_void,
    _got: *mut c_void,
) {
    if !sort.is_null() {
        unsafe { crate::index_access::host::ranges::bm25a_extract_tsort_end(sort) };
    }
}
pub(crate) struct Bm25aUniqueFetchRowValuesTryArgs<'a0, 'a1> {
    pub(crate) info: *mut sift_abi::PgIndexInfo,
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
    let mut a = requests::ProbeRow {
        heap: info.cast(),
        index: estate.cast(),
        info: slot.cast(),
        estate: fetch.cast(),
        slot: values.cast(),
        fetch: isnull.cast(),
        check_existing: true,
        ..Default::default()
    };
    a.block = u64::from(blk);
    a.offset = u64::from(off);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *found_out = a.found;
    }
    st
}
