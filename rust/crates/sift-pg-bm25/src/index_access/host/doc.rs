use crate::index_access::build::progress::extract_tsort_begin_rs;
use crate::index_access::host::system::{Bm25aDirMeta, Bm25aDocTextState, Bm25aProbeRowOut};
use crate::index_access::requests::Request;
use crate::index_access::{guarded_call, requests};
use crate::{SiftSegEntry, SiftTermFreq};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSlot, PgExecutorState};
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
        keys: crate::host::ffi_input(keys),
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
) -> Result<Option<(*const u8, usize)>, SiftError> {
    // SAFETY: `c` is a live `CDocCursor` whose `sort` field is a live `Tuplesortstate`.
    unsafe {
        let sort = (*c.cast::<CDocCursor>()).sort;
        crate::index_access::host::ranges::bm25a_extract_tsort_bytea_get_try(sort)
    }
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
        state: crate::host::ffi_input(dt),
        heap: out.cast(),
        ..Default::default()
    };
    unsafe { a.invoke_infallible() };
}
pub(crate) unsafe fn bm25a_doctext_set_state(dt: *mut c_void, st: *const Bm25aDocTextState) {
    let a = requests::SetTextState {
        state: dt.cast(),
        info: crate::host::ffi_input(st),
    };
    unsafe { a.invoke_infallible() };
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
        state: crate::host::ffi_input(dt),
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
    unsafe { r.keys.cast::<u64>().add(idx as usize).write_unaligned(key) };
}
pub(crate) unsafe fn bm25a_doctext_window_get_key(dt: *const c_void, idx: u32) -> u64 {
    let a = requests::TextState {
        state: crate::host::ffi_input(dt),
        ..Default::default()
    };
    let r = unsafe { a.invoke_infallible() };
    unsafe { r.keys.cast::<u64>().add(idx as usize).read_unaligned() }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_doctext_window_store_try(
    dt: *mut c_void,
    idx: u32,
    unread: bool,
    text_ptr: *mut c_void,
    ukey: u64,
    has_ukey: bool,
) -> Result<usize, SiftError> {
    let a = unsafe {
        requests::StoreText::run_ok(|a| {
            a.state = dt.cast();
            a.text = text_ptr.cast();
            a.position = u64::from(idx);
            a.key = ukey;
            a.unread = unread;
            a.has_key = has_ukey;
        })
    }?;
    Ok(a.size as usize)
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
        *ukey_out = r.unique_keys.cast::<u64>().add(i).read_unaligned();
        *has_ukey_out = *r.has_keys.cast::<bool>().add(i);
        *an_out = core::ptr::with_exposed_provenance_mut(r.value as usize);
    }
}
/* ---- Unique leaves ---- */
pub(crate) type ProberOpenTuple = (
    *mut sift_abi::PgIndexInfo,
    *mut PgExecutorState,
    *mut HostSlot,
    *mut c_void,
    *mut c_void,
);
pub(crate) unsafe fn bm25a_unique_prober_open_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    has_segcx: bool,
) -> Result<ProberOpenTuple, SiftError> {
    let a = unsafe {
        requests::ProbeBegin::run_ok(|a| {
            a.heap = heap.cast();
            a.index = index.cast();
            a.copy_slot = has_segcx;
        })
    }?;
    Ok((
        a.info.cast(),
        a.estate.cast(),
        a.slot.cast(),
        a.fetch,
        a.keys.cast(),
    ))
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_unique_probe_row_try(
    index: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    estate: *mut PgExecutorState,
    slot: *mut HostSlot,
    fetch: *mut c_void,
    pred: *mut c_void,
    blk: u32,
    off: u16,
    values: *const u64,
    isnull: *const bool,
) -> Result<Bm25aProbeRowOut, SiftError> {
    let a = unsafe {
        requests::ProbeRow::run_ok(|a| {
            a.heap = index.cast();
            a.index = info.cast();
            a.info = estate.cast();
            a.estate = slot.cast();
            a.slot = fetch.cast();
            a.fetch = pred.cast();
            a.keys = crate::host::ffi_input(values);
            a.output = crate::host::ffi_input(isnull);
            a.block = u64::from(blk);
            a.offset = u64::from(off);
        })
    }?;
    Ok(Bm25aProbeRowOut {
        status: a.count as c_int,
        xwait: a.xid as u32,
        token: a.token as u32,
    })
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

    *dir_out = a.directory;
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
) -> Result<(*mut c_void, *mut HostMemCtx), SiftError> {
    let cx = if once {
        parent_cx
    } else {
        unsafe { crate::host::mcxt_create(parent_cx, c"sift unique reader", false)? }
    };
    crate::index_access::guarded_call(|| unsafe {
        let seg = if once {
            crate::seg_api::sift_seg_open_once(index, entry, cx)
        } else {
            crate::seg_api::sift_seg_open(index, entry, cx)
        };
        (seg.cast(), (*seg).mcxt)
    })
}
pub(crate) unsafe fn bm25a_unique_seg_close(seg: *mut c_void) {
    if !seg.is_null() {
        unsafe { crate::segment::sift_seg_close(seg.cast()) };
    }
}
pub(crate) unsafe fn bm25a_unique_tsort_begin_try(
    work_kb: c_int,
) -> Result<*mut sift_abi::handles::Tuplesortstate, SiftError> {
    unsafe { extract_tsort_begin_rs(work_kb, false) }
}
pub(crate) unsafe fn bm25a_unique_tsort_put_try(
    sort: *mut sift_abi::handles::Tuplesortstate,
    key: i64,
    blk: u32,
    off: u16,
) -> Result<(), SiftError> {
    let mut raw = [0u8; 14];
    raw[..8].copy_from_slice(&(key as u64).to_be_bytes());
    raw[8..12].copy_from_slice(&blk.to_be_bytes());
    raw[12..14].copy_from_slice(&off.to_be_bytes());
    unsafe {
        crate::index_access::host::ranges::bm25a_extract_tsort_bytea_put_try(
            sort,
            raw.as_ptr(),
            raw.len(),
        )
    }
}
pub(crate) unsafe fn bm25a_unique_tsort_perform_try(
    sort: *mut sift_abi::handles::Tuplesortstate,
) -> Result<(), SiftError> {
    unsafe { crate::index_access::host::ranges::bm25a_extract_tsort_bytea_perform_try(sort, false) }
}
pub(crate) unsafe fn bm25a_unique_tsort_next_try(
    sort: *mut sift_abi::handles::Tuplesortstate,
) -> Result<Option<(i64, u32, u16)>, SiftError> {
    let Some((ptr, len)) =
        (unsafe { crate::index_access::host::ranges::bm25a_extract_tsort_bytea_get_try(sort)? })
    else {
        return Ok(None);
    };
    if len >= 14 && !ptr.is_null() {
        let raw = unsafe { sift_pg_base::guard::opt_slice(ptr, 14) };
        let key = u64::from_be_bytes(raw[..8].try_into().unwrap_or([0; 8])) as i64;
        let blk = u32::from_be_bytes(raw[8..12].try_into().unwrap_or([0; 4]));
        let off = u16::from_be_bytes(raw[12..14].try_into().unwrap_or([0; 2]));
        Ok(Some((key, blk, off)))
    } else {
        Ok(Some((0, 0, 0)))
    }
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_unique_fetch_row_values_try(
    info: *mut sift_abi::PgIndexInfo,
    estate: *mut PgExecutorState,
    slot: *mut HostSlot,
    fetch: *mut c_void,
    blk: u32,
    off: u16,
    values: *mut u64,
    isnull: *mut bool,
) -> Result<bool, SiftError> {
    let a = unsafe {
        requests::ProbeRow::run_ok(|a| {
            a.heap = info.cast();
            a.index = estate.cast();
            a.info = slot.cast();
            a.estate = fetch.cast();
            a.slot = values.cast();
            a.fetch = isnull.cast();
            a.check_existing = true;
            a.block = u64::from(blk);
            a.offset = u64::from(off);
        })
    }?;
    Ok(a.found)
}
