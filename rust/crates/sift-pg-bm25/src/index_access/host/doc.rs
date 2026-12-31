use crate::SiftSegEntry;
use crate::index_access::host::system::{Bm25aDirMeta, Bm25aProbeRowOut};
use crate::index_access::requests;
use crate::index_access::requests::Request;
use core::ffi::{c_int, c_void};
use sift_abi::{HostMemCtx, HostRel, HostSlot, PgExecutorState};
use sift_host::SiftError;
#[inline]
pub(crate) fn bm25a_attr_datum(typid: u32, d: u64) -> i64 {
    unsafe { crate::planner_maintenance::pg_syms::sift_attr_datum(typid, d as usize) }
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
/* ---- Unique leaves ---- */
pub(crate) type ProberOpenTuple =
    (*mut sift_abi::PgIndexInfo, *mut PgExecutorState, *mut HostSlot, *mut c_void, *mut c_void);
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
    Ok((a.info.cast(), a.estate.cast(), a.slot.cast(), a.fetch, a.keys.cast()))
}
pub(crate) unsafe fn bm25a_unique_fetch_begin_try(heap: *mut HostRel) -> Result<*mut c_void, SiftError> {
    let request = requests::ProbeFetch { heap: heap.cast(), ..Default::default() };
    let a = unsafe { request.invoke() }?;
    Ok(a.fetch)
}
pub(crate) unsafe fn bm25a_unique_fetch_end(slot: *mut HostSlot, fetch: *mut c_void) {
    let a = requests::ProbeClear { slot: slot.cast(), fetch: fetch.cast() };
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
    Ok(Bm25aProbeRowOut { status: a.count as c_int, xwait: a.xid as u32, token: a.token as u32 })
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
pub(crate) unsafe fn bm25a_unique_dir_entry(dir: *const c_void, idx: c_int, entry_out: &mut SiftSegEntry) {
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
    let cx =
        if once { parent_cx } else { unsafe { crate::host::mcxt_create(parent_cx, c"sift unique reader", false)? } };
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
