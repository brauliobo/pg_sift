use crate::SiftSegEntry;
use crate::index_access::host::system::{Bm25aDirMeta, Bm25aProbeRowOut};
use crate::index_access::requests;
use crate::index_access::requests::Request;
use core::ffi::{c_int, c_void};
use sift_abi::{HostMemCtx, HostRel, HostSlot, PgExecutorState};
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
#[inline]
pub(crate) fn bm25a_attr_datum(typid: u32, d: u64) -> i64 {
    unsafe { crate::planner_maintenance::pg_syms::sift_attr_datum(typid, d as usize) }
}
pub(crate) unsafe fn bm25a_doc_slot_values_try(
    heap: &HostRel,
    info: *mut sift_abi::PgIndexInfo,
    slot: &HostSlot,
    estate: &PgExecutorState,
    values: &mut [u64],
    isnull: &mut [bool],
) -> Result<(), SiftError> {
    unsafe {
        requests::FormKeys {
            slot: heap.as_ptr().cast(),
            info: info.cast(),
            heap: slot.as_ptr().cast(),
            estate: estate.as_ptr().cast(),
            values: values.as_mut_ptr().cast(),
            nulls: isnull.as_mut_ptr().cast(),
        }
        .invoke()
    }?;
    Ok(())
}
/* ---- Unique leaves ---- */
pub(crate) type ProberOpenTuple =
    (*mut sift_abi::PgIndexInfo, *mut PgExecutorState, *mut HostSlot, *mut c_void, *mut c_void);
pub(crate) fn bm25a_unique_prober_open_try(
    heap: &HostRel,
    index: &HostRel,
    has_segcx: bool,
) -> Result<ProberOpenTuple, SiftError> {
    // SAFETY: `heap` and `index` are open relations.
    let a = unsafe {
        requests::ProbeBegin::run_ok(|a| {
            a.heap = heap.as_ptr().cast();
            a.index = index.as_ptr().cast();
            a.copy_slot = has_segcx;
        })
    }?;
    Ok((a.info.cast(), a.estate.cast(), a.slot.cast(), a.fetch, a.keys.cast()))
}
pub(crate) fn bm25a_unique_fetch_begin_try(heap: &HostRel) -> Result<*mut c_void, SiftError> {
    let request = requests::ProbeFetch { heap: heap.as_ptr().cast(), ..Default::default() };
    // SAFETY: `heap` is open.
    let a = unsafe { request.invoke() }?;
    Ok(a.fetch)
}
pub(crate) unsafe fn bm25a_unique_fetch_end(slot: &HostSlot, fetch: *mut c_void) {
    let a = requests::ProbeClear { slot: slot.as_ptr().cast(), fetch: fetch.cast() };
    unsafe { a.invoke_infallible() };
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_unique_probe_row_try(
    index: &HostRel,
    info: *mut sift_abi::PgIndexInfo,
    estate: &PgExecutorState,
    slot: &HostSlot,
    fetch: *mut c_void,
    pred: *mut c_void,
    blk: u32,
    off: u16,
    values: &[u64],
    isnull: &[bool],
) -> Result<Bm25aProbeRowOut, SiftError> {
    let a = unsafe {
        requests::ProbeRow::run_ok(|a| {
            a.heap = index.as_ptr().cast();
            a.index = info.cast();
            a.info = estate.as_ptr().cast();
            a.estate = slot.as_ptr().cast();
            a.slot = fetch.cast();
            a.fetch = pred.cast();
            a.keys = crate::host::ffi_input(values.as_ptr());
            a.output = crate::host::ffi_input(isnull.as_ptr());
            a.block = u64::from(blk);
            a.offset = u64::from(off);
        })
    }?;
    Ok(Bm25aProbeRowOut { status: a.count as c_int, xwait: a.xid as u32, token: a.token as u32 })
}
pub(crate) fn bm25a_unique_dir_read_try(
    index: &HostRel,
    layout: u32,
    meta_out: &mut Bm25aDirMeta,
) -> Result<*mut c_void, SiftError> {
    let request = requests::Directory {
        flags: u64::from(layout),
        index: index.as_ptr().cast(),
        meta: core::ptr::from_mut(meta_out).cast(),
        ..Default::default()
    };
    // SAFETY: `index` is open and `meta_out` is a writable `Bm25aDirMeta`.
    let a = unsafe { request.invoke() }?;
    Ok(a.directory)
}
/// # Safety
/// `dir` must be a live directory snapshot returned by `bm25a_unique_dir_read_try`.
pub(crate) unsafe fn bm25a_unique_dir_entries<'a>(dir: *const c_void) -> &'a [SiftSegEntry] {
    let mut n: c_int = 0;
    // SAFETY: `dir` is a live directory snapshot whose segment array has `n` entries.
    unsafe {
        let segs = crate::dispatch::live::pg_dir_segs(dir.cast(), &mut n);
        sift_pg_base::guard::opt_slice(segs, n.max(0) as usize)
    }
}
pub(crate) fn bm25a_unique_seg_open_try(
    index: &HostRel,
    entry: &SiftSegEntry,
    once: bool,
    parent_cx: McxtRef<'_>,
) -> Result<(*mut c_void, *mut HostMemCtx), SiftError> {
    let cx = if once {
        parent_cx.as_ptr()
    } else {
        // SAFETY: `parent_cx` is a live memory context.
        unsafe { crate::host::mcxt_create(Some(parent_cx), c"sift unique reader", false)? }
    };
    // SAFETY: `index` is open and `cx` is a live memory context.
    crate::index_access::guarded_call(|| unsafe {
        let seg = if once {
            crate::seg_api::sift_seg_open_once(&*index.as_ptr(), entry, cx.as_ref())
        } else {
            crate::seg_api::sift_seg_open(&*index.as_ptr(), entry, cx)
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
    estate: &PgExecutorState,
    slot: &HostSlot,
    fetch: *mut c_void,
    blk: u32,
    off: u16,
    values: &mut [u64],
    isnull: &mut [bool],
) -> Result<bool, SiftError> {
    let a = unsafe {
        requests::ProbeRow::run_ok(|a| {
            a.heap = info.cast();
            a.index = estate.as_ptr().cast();
            a.info = slot.as_ptr().cast();
            a.estate = fetch.cast();
            a.slot = values.as_mut_ptr().cast();
            a.fetch = isnull.as_mut_ptr().cast();
            a.check_existing = true;
            a.block = u64::from(blk);
            a.offset = u64::from(off);
        })
    }?;
    Ok(a.found)
}
