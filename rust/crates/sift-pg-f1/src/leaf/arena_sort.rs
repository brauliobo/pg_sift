use crate::bm25::bm25::DeadRows;
use crate::col::pg_prim::sift_cpg_mcxt_create;
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::lane::lane::{blocks_to_extents, lane_block_list, sift_lane_verify};
use crate::lane::ops::sift_lane_bulkdelete;
use crate::leaf::pg;
use crate::leaf::write_buffer_hooks::*;
use crate::store::ops::Directory;
use crate::table::col::api::SiftColSchema;
use crate::wbuf::SiftSegEntryC;
use crate::wbuf::arena::{ARENA_PAGE, ARENA_SEG_PAGES, sift_rs_wbuf_arena_full};
use crate::wbuf::lookup::{sift_rs_wbuf_collect_rows, sift_rs_wbuf_flag_row, wbuf_verify_page_ref};
use core::ffi::{CStr, c_int};
use core::ptr;
use core::ptr::NonNull;
use sift_abi::bytes::PageBytes;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::{LockMode, OpenRel};
use sift_pg_sys::pg::TimestampDifferenceExceeds;

#[derive(Debug)]
pub(crate) struct OwnedTuplesort(NonNull<sift_pg_base::sys::pg::Tuplesortstate>);
impl OwnedTuplesort {
    /// # Safety
    /// Keep the sort context live through teardown and each record’s allocation context live through its drop.
    pub(crate) fn begin(budget_kb: c_int) -> Result<Self, SiftError> {
        let sort = pg::tuplesort_begin_datum(i64::from(budget_kb))?;
        Ok(Self(unsafe { NonNull::new_unchecked(sort) }))
    }
    pub(crate) fn put(&mut self, rec: &[u8]) -> Result<(), SiftError> {
        unsafe { pg::sort_datum_put(rec.len() as u64, rec.as_ptr().cast(), self.0.as_ptr()) }
    }
    pub(crate) fn sort(&mut self) -> Result<(), SiftError> {
        unsafe { pg::tuplesort_performsort(self.0.as_ptr()) }
    }
    pub(crate) fn next(&mut self) -> Result<Option<OwnedSortRec>, SiftError> {
        let (found, ptr, len) = unsafe { pg::tuplesort_getdatum(self.0.as_ptr())? };
        Ok((found != 0).then(|| {
            let bytes = NonNull::slice_from_raw_parts(unsafe { NonNull::new_unchecked(ptr) }, len as usize);
            OwnedSortRec(bytes)
        }))
    }
    pub(crate) fn rewind(&mut self) -> Result<(), SiftError> {
        unsafe { pg::tuplesort_rescan(self.0.as_ptr()) }
    }
    pub(crate) fn end(self) -> Result<(), SiftError> {
        let ts = core::mem::ManuallyDrop::new(self).0;
        unsafe { pg::tuplesort_end(ts.as_ptr()) }
    }
}
impl Drop for OwnedTuplesort {
    fn drop(&mut self) {
        let _ = unsafe { pg::tuplesort_end(self.0.as_ptr()) };
    }
}
/// Owned PG-allocated record buffer freed on drop.
#[derive(Debug)]
pub(crate) struct OwnedSortRec(NonNull<[u8]>);
impl OwnedSortRec {
    pub(crate) fn bytes(&self) -> &[u8] {
        unsafe { self.0.as_ref() }
    }
}
impl Drop for OwnedSortRec {
    fn drop(&mut self) {
        unsafe { sift_pg_base::guard::free_opt(self.0.cast::<u8>().as_ptr()) };
    }
}
/// # Safety
/// The schema and its column definitions must outlive the batch.
pub(crate) unsafe fn cbatch_create_try<'a>(
    cx: sift_pg_base::pg::McxtRef<'a>,
    schema: &SiftColSchema,
) -> Result<&'a mut SiftColBatchC, SiftError> {
    let raw = unsafe { pg::cbatch_create(cx, ptr::from_ref(schema).cast())? };
    unsafe { raw.cast::<SiftColBatchC>().as_mut() }
        .ok_or_else(|| SiftError::invariant("no memory for the rows of a batch"))
}
pub(crate) unsafe fn cbatch_reset_try(b: &mut SiftColBatchC, sb: u32) -> Result<(), SiftError> {
    // SAFETY: caller passes valid batch pointer.
    unsafe { pg::cbatch_reset(ptr::from_mut(b).cast(), u64::from(sb)) }
}
pub(crate) unsafe fn cbatch_add_try(b: &mut SiftColBatchC, row: &SiftColRowC) -> Result<(), SiftError> {
    // SAFETY: caller passes valid batch and row pointers.
    unsafe { pg::cbatch_add(ptr::from_mut(b).cast(), ptr::from_ref(row).cast()) }
}
pub(crate) unsafe fn cbatch_mark_dead_try(b: &mut SiftColBatchC, keys: &[u64]) -> Result<(), SiftError> {
    // SAFETY: caller passes valid batch and `n` keys.
    unsafe { pg::cbatch_mark_dead(ptr::from_mut(b).cast(), keys.as_ptr().cast(), keys.len() as i64) }
}
pub(crate) fn cache_create_context_try(name: &'static CStr) -> Result<McxtRef<'static>, SiftError> {
    // SAFETY: a cache context lives until the cache drops it.
    Ok(unsafe { sift_pg_base::pg::context(pg::cache_create_context(name.as_ptr().cast())? as *mut HostMemCtx) })
}
#[inline]
pub(crate) fn cache_register_lookup() {
    pg::register_lookup();
}
#[inline]
pub(crate) fn cache_register_sets() {
    pg::register_sets();
}
pub(crate) fn cache_commit_try() -> Result<bool, SiftError> {
    // SAFETY: queries PG cache commit state.
    Ok(pg::cache_commit()? != 0)
}
pub(crate) fn allocset_cache_try<'a>(parent: McxtRef<'a>, name: &'static CStr) -> Result<McxtRef<'a>, SiftError> {
    // SAFETY: caller passes valid parent context and C string name.
    let cx = sift_pg_base::guard::host_out(ptr::null_mut(), |out, err| unsafe {
        sift_cpg_mcxt_create(Some(&*parent), name.as_ptr(), true, out, err)
    })?;
    // SAFETY: the child lives as long as its parent.
    Ok(unsafe { sift_pg_base::pg::context(cx) })
}
pub(crate) fn gen_context_create_try() -> Result<sift_pg_base::pg::PgMemCtx<'static>, sift_host::SiftError> {
    unsafe { sift_pg_base::pg::PgMemCtx::from_owned(pg::generation_context_create()? as *mut HostMemCtx) }
        .ok_or_else(|| sift_host::SiftError::invariant("missing generation context"))
}
#[inline]
pub(crate) fn mcxt_mem_allocated(cx: &HostMemCtx) -> i64 {
    unsafe { MemoryContextMemAllocated(cx.as_ptr(), true) as i64 }
}
/// # Safety
/// The arguments of [`sift_lane_bulkdelete`], and `entry` is valid.
pub(crate) unsafe fn lane_bulkdelete_try(
    index: &HostRel,
    entry: &SiftSegEntryC,
    hs: usize,
    dead: DeadRows,
    stats: Option<NonNull<sift_abi::handles::SiftAggScanStats>>,
) -> Result<i64, SiftError> {
    // SAFETY: the caller's.
    unsafe {
        let mut records = |page: &PageBytes, rows: &mut Vec<_>| sift_rs_wbuf_collect_rows(hs, page, rows);
        sift_lane_bulkdelete(
            index,
            &*ptr::from_ref(entry).cast(),
            hs,
            &mut records,
            sift_rs_wbuf_flag_row,
            dead,
            stats.map(|mut p| p.as_mut()),
        )
    }
}
pub(crate) fn lane_extents_try(
    index: &HostRel,
    entry: &SiftSegEntryC,
) -> Result<Vec<crate::store::types::CSiftExtent>, SiftError> {
    let entry = unsafe { &*ptr::from_ref(entry).cast::<crate::store::types::CSiftSegEntry>() };
    Ok(blocks_to_extents(lane_block_list(index, entry)?, entry.header_blk))
}
pub(crate) unsafe fn lane_npages_try(index: &HostRel, entry: &SiftSegEntryC) -> Result<u64, SiftError> {
    // SAFETY: caller passes valid index and entry pointers.
    unsafe {
        let hdr = crate::lane::ops::lane_read_header_rs(index, &*ptr::from_ref(entry).cast())?;
        Ok(u64::from(hdr.npages()))
    }
}
pub(crate) unsafe fn lane_verify_try(
    index: &HostRel,
    entry: &SiftSegEntryC,
    hs: usize,
    schema: &SiftColSchema,
) -> Result<(), SiftError> {
    // SAFETY: caller passes valid index, entry, and schema pointers.
    unsafe {
        let mut check = |page: &PageBytes, blk| wbuf_verify_page_ref(hs, schema, page, blk);
        sift_lane_verify(index, &*ptr::from_ref(entry).cast(), hs, &mut check)
    }
}
pub(crate) fn relid_by_filenumber_try(spc: u32, relnum: u32) -> Result<u32, sift_host::SiftError> {
    let c = pg::relid_by_number(u64::from(spc), u64::from(relnum))?;
    Ok(c as u32)
}
pub(crate) fn reloid_exists_try(oid: u32) -> Result<bool, sift_host::SiftError> {
    let c = pg::search_sys_cache_exists1(u64::from(oid))?;
    Ok(c != 0)
}
pub(crate) unsafe fn pend_check_slots_try(index: &HostRel, rows: &[u8]) -> Result<(), sift_host::SiftError> {
    unsafe { pg::check_pending_slots(index.as_ptr().cast(), rows.as_ptr().cast(), rows.len() as u64) }
}
pub(crate) fn seal_limit_try(index: &HostRel, limit_pages: u32) -> Result<u32, SiftError> {
    let dir = Directory::read(index)?;
    let mut limit = limit_pages;
    for e in dir.columns() {
        if e.kind == SIFT_SEG_WBUF_OPEN {
            let mut full = false;
            sift_rs_wbuf_arena_full(index, e.seg_gen, (limit as usize) * BLCKSZ, &mut full)?;
            if full {
                limit = 0;
            }
        }
    }
    Ok(limit)
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn lane_seal_try(
    index: &HostRel,
    force: bool,
    hs: usize,
    format: u16,
    limit: u32,
    quarter: bool,
) -> Result<u64, SiftError> {
    // SAFETY: caller passes valid index relation.
    unsafe { pg::lane_seal(index, force, hs as u64, u64::from(format), u64::from(limit), quarter) }
}
pub(crate) unsafe fn lane_rotate_try(index: &HostRel, hs: usize, format: u16) -> Result<u64, SiftError> {
    // SAFETY: caller passes valid index relation.
    unsafe { pg::lane_rotate(index, hs as u64, u64::from(format)) }
}
pub(crate) unsafe fn lane_flag_sealed_try(index: &HostRel, entry: &SiftSegEntryC) -> Result<(), SiftError> {
    // SAFETY: caller passes valid index and entry pointers.
    unsafe { crate::lane::ops::f1lt_flag_chains_rs(index, &*ptr::from_ref(entry).cast(), false) }
}
#[inline]
pub(crate) unsafe fn page_lsn(page: &PageBytes) -> u64 {
    unsafe { sift_pg_base::pg::buf::page_lsn(page.as_ptr().cast()) }
}
pub(crate) unsafe fn read_wbuf_page_try(
    index: &HostRel,
    blk: u32,
    seg_gen: u64,
    page_copy: &mut PageBytes,
) -> Result<u64, sift_host::SiftError> {
    let c = unsafe { pg::lane_read_locked(index, u64::from(blk), seg_gen, page_copy.as_mut_ptr().cast()) }?;
    Ok(c)
}
pub(crate) fn arena_seg_map_try(
    idx: c_int,
) -> Result<Option<NonNull<[u8; ARENA_SEG_PAGES * ARENA_PAGE]>>, sift_host::SiftError> {
    let c = unsafe { pg::arena_segment(i64::from(idx), (ARENA_SEG_PAGES * ARENA_PAGE) as u64) }?;
    Ok(NonNull::new(core::ptr::with_exposed_provenance_mut(c as usize)))
}
pub(crate) fn arena_seg_unmap(idx: c_int) {
    let name = format!("sift_col_wbuf_arena_4_seg{idx}\0");
    if let Ok(name) = core::ffi::CStr::from_bytes_with_nul(name.as_bytes()) {
        unsafe { sift_dsm_unmap(name, ARENA_SEG_PAGES * ARENA_PAGE) };
    }
}
#[inline]
pub(crate) fn arena_register_exit() {
    pg::reader_shm_register_before_exit();
}
#[inline]
pub(crate) fn my_proc_number() -> c_int {
    let env = pg::worker_env();
    env.2 as c_int
}
#[inline]
pub(crate) fn my_database_id() -> u32 {
    pg::worker_env().0 as u32
}
#[inline]
pub(crate) fn ts_diff_exceeds(start: i64, stop: i64, ms: i64) -> bool {
    TimestampDifferenceExceeds(start, stop, ms as i32)
}
pub(crate) fn shm_log_grow_refused() {
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { pg::raw::arena_failure(&mut eb).0 };
}
pub(crate) fn arena_slot_alive_try(indexoid: u32, relnum: u32, seg_gen: u64) -> Result<bool, SiftError> {
    // SAFETY: opens index relation if still present and scans its directory snapshot.
    let c = pg::arena_relation(u64::from(indexoid), u64::from(relnum))?;
    let raw = core::ptr::with_exposed_provenance_mut(c as usize);
    let Some(index) = (unsafe { OpenRel::from_raw(raw, LockMode::ACCESS_SHARE) }) else {
        return Ok(false);
    };
    let dir = Directory::read(&index)?;
    Ok(dir
        .columns()
        .iter()
        .any(|e| e.seg_gen == seg_gen && matches!(e.kind, SIFT_SEG_WBUF_OPEN | SIFT_SEG_WBUF_SEALED)))
}
pub(crate) fn db_exists_try(db: u32) -> Result<bool, SiftError> {
    // SAFETY: checks whether database `db` exists in syscache.
    Ok(pg::reader_search_sys_cache_exists1(u64::from(db))? != 0)
}
pub(crate) fn arena_gc_seal_try(indexoid: u32) -> Result<(), sift_host::SiftError> {
    pg::arena_try_open(u64::from(indexoid))
}
#[inline]
pub(crate) fn written_ring_slot() -> u32 {
    pg::ring_slot() as u32
}
