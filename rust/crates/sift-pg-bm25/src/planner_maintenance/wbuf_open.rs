use super::host;
use super::wread::wbuf_walk_totals;
use crate::SiftSegEntry;
use crate::consts::{
    SIFT_PT_WBUFHEADER, SIFT_SEG_WBUF_OPEN, SIFT_WBUF_SUMMARY_MAGIC, SIFT_WBUF_SUMMARY_OFF,
};
use crate::planner_maintenance::write_buffer;
use core::cell::Cell;
use sift_abi::ffi::CRelFileLocator;
use sift_bm25::wbuf_open_table::{
    SIFT_WBUF_HEADER_SIZE, SIFT_WBUF_SUMMARY_SEALED, WBUF_OPEN_SLOTS, WbufOpenSlot,
    WbufSummaryData, decode_wbuf_summary, init_open_slots, wbuf_open_add_with,
    wbuf_open_clear_with, wbuf_open_tag as pure_wbuf_open_tag, wbuf_open_totals_with,
};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE};
const _: () = assert!(SIFT_WBUF_HEADER_SIZE == 104);
const _: () = assert!(SIFT_WBUF_SUMMARY_OFF == 104);
const _: () = assert!(core::mem::size_of::<WbufSummaryData>() == 24);
#[derive(Copy, Clone)]
struct OpenTablePtr {
    base: *mut u8,
    stride: usize,
}
sift_pg_base::pg_backend_local! {
    static WBUF_OPEN_SHM: Cell<Option<OpenTablePtr>> = const { Cell::new(None) };
}
fn open_table() -> Result<OpenTablePtr, SiftError> {
    if let Some(t) = WBUF_OPEN_SHM.with(Cell::get) {
        return Ok(t);
    }
    let c = host::join_wbuf()?;
    let t = OpenTablePtr {
        base: c.base.cast::<u8>(),
        stride: c.stride as usize,
    };
    WBUF_OPEN_SHM.with(|cell| cell.set(Some(t)));
    Ok(t)
}
#[inline]
fn slot_ref(t: OpenTablePtr, idx: usize) -> &'static WbufOpenSlot {
    unsafe {
        &*(t.base
            .add((idx & (WBUF_OPEN_SLOTS - 1)) * t.stride)
            .cast::<WbufOpenSlot>())
    }
}
pub(crate) unsafe fn init_open_table_raw(base: *mut u8, stride: usize) {
    let t = OpenTablePtr { base, stride };
    init_open_slots(|i| slot_ref(t, i));
}
#[inline]
fn wbuf_open_tag(loc: &CRelFileLocator, seg_gen: u64) -> u64 {
    pure_wbuf_open_tag(loc.spc_oid, loc.db_oid, loc.rel_number, seg_gen)
}
pub(crate) fn wbuf_open_add(
    loc: &CRelFileLocator,
    seg_gen: u64,
    ndocs: u64,
    sum_dl: u64,
) -> Result<(), SiftError> {
    if seg_gen == 0 || (ndocs == 0 && sum_dl == 0) {
        return Ok(());
    }
    let t = open_table()?;
    wbuf_open_add_with(wbuf_open_tag(loc, seg_gen), ndocs, sum_dl, |i| {
        slot_ref(t, i)
    });
    Ok(())
}
pub(crate) fn wbuf_open_clear(loc: &CRelFileLocator, seg_gen: u64) -> Result<(), SiftError> {
    if seg_gen == 0 {
        return Ok(());
    }
    let t = open_table()?;
    wbuf_open_clear_with(wbuf_open_tag(loc, seg_gen), |i| slot_ref(t, i));
    Ok(())
}
pub(crate) fn wbuf_open_totals(
    loc: &CRelFileLocator,
    seg_gen: u64,
) -> Result<Option<(u64, u64)>, SiftError> {
    if seg_gen == 0 {
        return Ok(None);
    }
    let t = open_table()?;
    Ok(wbuf_open_totals_with(wbuf_open_tag(loc, seg_gen), |i| {
        slot_ref(t, i)
    }))
}
#[inline]
pub(super) unsafe fn read_summary_from_page(
    page_data: *const u8,
    used: usize,
) -> Option<WbufSummaryData> {
    let slice = unsafe { sift_pg_base::guard::opt_slice(page_data, used) };
    decode_wbuf_summary(slice, SIFT_WBUF_SUMMARY_OFF, SIFT_WBUF_SUMMARY_MAGIC)
}
pub(crate) fn wbuf_stamp_summary(
    index: *mut sift_abi::HostRel,
    entry: &SiftSegEntry,
) -> Result<(), SiftError> {
    let loc = unsafe { *crate::dispatch::io::pg_rel_locator(index) };
    let r1 = host::read_lane(
        index,
        u64::from(entry.header_blk),
        i64::from(BUFFER_LOCK_SHARE),
    )?;
    let already = if r1.valid
        && r1.page_type == u64::from(SIFT_PT_WBUFHEADER)
        && r1.generation == entry.seg_gen
    {
        unsafe { read_summary_from_page(r1.data.cast(), r1.used as usize) }
    } else {
        None
    };
    write_buffer::unlock(r1.buffer)?;
    if let Some(ex) = already
        && (ex.flags & SIFT_WBUF_SUMMARY_SEALED) != 0
    {
        return wbuf_open_clear(&loc, entry.seg_gen);
    }
    let (ndocs, sum_dl) = wbuf_walk_totals(index, entry)?;
    let r2 = host::read_lane(
        index,
        u64::from(entry.header_blk),
        i64::from(BUFFER_LOCK_EXCLUSIVE),
    )?;
    let write_res = (|| -> Result<(), SiftError> {
        if r2.valid
            && r2.page_type == u64::from(SIFT_PT_WBUFHEADER)
            && r2.generation == entry.seg_gen
        {
            let used = r2.used as usize;
            let cur = unsafe { read_summary_from_page(r2.data.cast(), used) };
            let update = cur.is_some_and(|s| (s.flags & SIFT_WBUF_SUMMARY_SEALED) == 0);
            let append = cur.is_none() && used == SIFT_WBUF_HEADER_SIZE;
            if update || append {
                let sum = WbufSummaryData {
                    magic: SIFT_WBUF_SUMMARY_MAGIC,
                    flags: SIFT_WBUF_SUMMARY_SEALED,
                    ndocs,
                    sum_dl,
                };
                host::write_summary(
                    index,
                    crate::host::ffi_input(&raw const sum),
                    r2.buffer,
                    append,
                )?;
            }
        }
        Ok(())
    })();
    let _ = write_buffer::unlock(r2.buffer);
    write_res?;
    wbuf_open_clear(&loc, entry.seg_gen)
}
pub(crate) fn wbuf_summary(
    index: *mut sift_abi::HostRel,
    entry: &SiftSegEntry,
) -> Result<(u64, u64, u64), SiftError> {
    let r = host::read_header(index, u64::from(entry.header_blk), entry.seg_gen)?;
    let npages = r.pages;
    let have = unsafe { read_summary_from_page(r.data.cast(), r.used as usize) };
    write_buffer::unlock(r.buffer)?;
    if entry.kind == SIFT_SEG_WBUF_OPEN {
        let loc = unsafe { *crate::dispatch::io::pg_rel_locator(index) };
        if let Some((ond, odl)) = wbuf_open_totals(&loc, entry.seg_gen)? {
            let (base_d, base_dl) = have.map_or((0, 0), |s| (s.ndocs, s.sum_dl));
            return Ok((base_d + ond, base_dl + odl, npages));
        }
        if let Some(s) = have
            && (s.ndocs > 0 || s.sum_dl > 0)
        {
            return Ok((s.ndocs, s.sum_dl, npages));
        }
    } else if let Some(s) = have
        && ((s.flags & SIFT_WBUF_SUMMARY_SEALED) != 0 || s.ndocs > 0 || s.sum_dl > 0)
    {
        return Ok((s.ndocs, s.sum_dl, npages));
    }
    let (nd, dl) = wbuf_walk_totals(index, entry)?;
    Ok((nd, dl, npages))
}
