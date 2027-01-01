use super::impact_members::CScopeKeyRangeChunk;
use super::{CScopeEmSpan, SIFT_SCOPE_EXTENT_BIT};
use crate::scope::store::chunk::cow::{CScopeCowDir, sift_rs_f2b_cow_read, sift_scope_cow_has_range};
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use crate::scope::store::cow::root::sift_rs_f2b_scope_extent_read;
pub(crate) use crate::scope::store::pg::{
    count_cow_bytes, count_cow_spans_deduplicated, count_cow_spans_reused, count_member_cubes_reencoded,
    count_member_spans_rebuilt, count_member_spans_reused, count_reused_payload, sift_pg_bms_add_member,
    sift_pg_col_meta_caps, sift_pg_col_meta_read_tail, sift_pg_col_meta_tail_apply, sift_pg_colz_require,
    sift_pg_corrupt, sift_pg_debug1, sift_pg_derived_append, sift_pg_frozen_fxid, sift_pg_fs_create, sift_pg_fs_open,
    sift_pg_invariant_fail, sift_pg_manifest_new_gen, sift_pg_mcxt_allocated, sift_pg_mcxt_create,
    sift_pg_opt_stats_set, sift_pg_pack_threads, sift_pg_page_col_meta, sift_pg_par_pool_run, sift_pg_part_header_blk,
    sift_pg_part_open, sift_pg_part_open_desc, sift_pg_part_read_sec, sift_pg_part_read_sec_bytes,
    sift_pg_part_set_read_page_if_unset, sift_pg_part_write_one, sift_pg_plan_scopes, sift_pg_rel_and_store_meta,
    sift_pg_seg_corrupt, sift_pg_spool_new_file, sift_pg_stringinfo_init, sift_pg_stringinfo_init_set,
    sift_pg_syn_page_meta_ok, sift_pg_uncommitted_track_part,
};
#[cfg(feature = "testing")]
pub(crate) use crate::scope::store::pg::{
    count_extent_bytes, count_extent_payload, count_extent_reuses, count_extent_writes, count_root_payload,
    set_packed_temp_bytes,
};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::{CRelFileLocator, CSiftSecDirEntry};
use std::ffi::CString;
/// Exact C ABI layout of `SiftPartHeaderData` prefix up to `nrows`.
#[repr(C)]
pub(crate) struct PartHdrPrefix {
    pub magic: u32,
    pub version: u16,
    pub nsec: u16,
    pub crc32c: u32,
    pub flags: u32,
    pub part_gen: u64,
    pub part_id: u32,
    pub level: u16,
    pub ncols: u16,
    pub nrows: u64,
}
/// Exact C ABI layout of `SiftMemTracker` prefix.
#[repr(C)]
pub(crate) struct MemTrackerPrefix {
    pub name: *const c_char,
    pub root_cx: *mut sift_abi::HostMemCtx,
    pub cls: i32,
    pub pad: u32,
    pub budget: usize,
}
#[inline]
pub(crate) unsafe fn sift_pg_part_section(
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
) -> *const CSiftSecDirEntry {
    unsafe { crate::host::sift_part_section(part, tag).cast() }
}
#[inline]
pub(crate) fn sift_pg_pack_budget() -> usize {
    let b = crate::host::sift_mem_par_budget(2, 1, 1);
    let cap = (b / 8).min((super::MAX_ALLOC_SIZE / 2) - 1).max(sift_abi::pg::BLCKSZ);
    cap.min(64 << 20)
}
pub(crate) use crate::host::sift_mem_sort_kb as sift_pg_mem_sort_kb;
#[inline]
pub(crate) fn sift_pg_maint_can_write_since(cost: u64, count_write: bool, started: u64) -> bool {
    sift_maint_step_can_write_since(sift_f2_step_budget(), cost, count_write, started)
}
#[inline]
pub(crate) unsafe fn sift_pg_rel_locator_hash(rel: *mut HostRel, loc_out: *mut CRelFileLocator, hash_out: &mut u32) {
    unsafe {
        crate::scope::store::types::sift_pg_rel_locator_copy(rel, loc_out);
        *hash_out = sift_f2_rel_hash(rel);
    }
}
use crate::f2::scope::common::sift_f2_rel_hash;
use crate::host::sift_maint_step_can_write_since;
pub(crate) use crate::host::sift_part_write_cost;
pub(crate) use crate::host::{sift_f2_step_budget, sift_host_current_mcxt, sift_maint_objects};
pub(crate) use sift_maint_objects as sift_pg_maint_objects;
pub(crate) use sift_part_write_cost as sift_pg_part_write_cost;
#[cfg(feature = "testing")]
pub(crate) fn reset_directory_loads() {
    unsafe extern "C" {
        fn sift_pdl_reset_loads() -> u64;
    }
    unsafe { sift_pdl_reset_loads() };
}
#[cfg(feature = "testing")]
pub(crate) fn report_participant(label: &str, granules: u64, mem: &sift_pg_base::abi::engine::CMemTracker) {
    unsafe extern "C" {
        static sift_test_granule_dir_loads: u64;
    }
    let loads = unsafe { sift_test_granule_dir_loads };
    debug1_str(&format!(
        "{label} build: participant granules = {granules}, directory loads = {loads}, peak bytes = {}, budget = {}",
        mem.peak_bytes, mem.budget
    ));
}
#[cfg(feature = "testing")]
pub(crate) fn span(msg: &str) {
    debug2_str(&format!("scope span {msg}"));
}
fn with_stack_cstr(msg: &str, f: unsafe fn(*const c_char)) {
    let bytes = msg.as_bytes();
    if bytes.contains(&0) {
        return;
    }
    if bytes.len() < 1024 {
        let mut buf = [0u8; 1024];
        buf[..bytes.len()].copy_from_slice(bytes);
        unsafe { f(buf.as_ptr().cast()) };
    } else if let Ok(c) = CString::new(bytes) {
        unsafe { f(c.as_ptr()) };
    }
}
pub fn debug1_str(msg: &str) {
    if cfg!(feature = "testing") {
        with_stack_cstr(msg, sift_pg_debug1);
    }
}
pub fn debug2_str(msg: &str) {
    if cfg!(feature = "testing") {
        with_stack_cstr(msg, crate::scope::store::pg::sift_pg_debug2);
    }
}
pub fn debug2_enabled() -> bool {
    cfg!(feature = "testing") && crate::scope::store::pg::sift_pg_debug2_enabled()
}
#[cfg(feature = "testing")]
pub(crate) use crate::scope::store::pg::sift_pg_usage_snap as usage_snap;
/* ---- Pure-Rust replacements for SiftScopeSection / SiftScopeWrite / CScopeChunkReader / SiftScopeSpill ---- */
pub(crate) unsafe fn ctree_packed_read(
    reader: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_f2b_hook_ctree_packed_read(reader, off, len, dst) }
}
pub(crate) unsafe fn sift_f2b_hook_ctree_packed_read(
    r_ptr: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let r = &*r_ptr.cast::<CScopeChunkReader>();
        #[cfg(feature = "testing")]
        if len > 0 {
            let lo =
                if off & SIFT_SCOPE_EXTENT_BIT != 0 { u64::from(off as u32) } else { off + u64::from(r.root_prefix) };
            let block = sift_abi::pg::BLCKSZ as u64;
            let blocks = (lo + len - 1) / block - lo / block + 1;
            (*crate::scope::store::chunk::tree_types::sift_f2_scope_chunk_stats.as_ptr()).packed_read_blocks +=
                blocks as i64;
        }
        if !r.cow.is_null() {
            return sift_rs_f2b_cow_read(r_ptr.cast(), off, len, dst);
        }
        if (off & SIFT_SCOPE_EXTENT_BIT) != 0 {
            return sift_rs_f2b_scope_extent_read(r_ptr.cast(), off, len, dst);
        }
        sift_pg_part_read_sec_bytes(
            r.rel,
            r.part,
            r.sec.cast::<CSiftSecDirEntry>(),
            u64::from(r.root_prefix) + off,
            len,
            dst,
        )
    }
}
pub(crate) unsafe fn sift_f2b_hook_ctree_has_cow(r: *const CScopeChunkReader) -> bool {
    !r.is_null() && unsafe { !(*r).cow.is_null() }
}
pub(crate) unsafe fn sift_f2b_hook_ctree_em_info(
    r: *const CScopeChunkReader,
    em_start: &mut u64,
    em_off: &mut u64,
    spans_out: &mut *const CScopeEmSpan,
    nspans_out: &mut u32,
) {
    unsafe {
        let cr = &*r;
        *em_start = cr.em_start;
        *em_off = cr.em_off;
        *spans_out = cr.em_spans;
        *nspans_out = cr.nem_spans;
    }
}
pub(crate) unsafe fn sift_f2b_hook_cow_has_range(
    r: *const CScopeChunkReader,
    off: u64,
    len: u64,
    tag: u16,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cow = (*r).cow;
        *ok_out = !cow.is_null() && sift_scope_cow_has_range(cow, off, len, tag);
    }
    Ok(())
}
pub(crate) unsafe fn sift_f2b_hook_part_gen(part: *const PartHdrPrefix) -> u64 {
    unsafe { (*part).part_gen }
}
pub(crate) unsafe fn sift_f2b_hook_ctree_reuse_meta(
    old: *const CScopeChunkReader,
    hot: bool,
    start_out: &mut *const u64,
    nchunks_out: &mut u16,
    base_out: &mut u64,
    chunks_out: &mut *const CScopeKeyRangeChunk,
    cow_out: &mut *const CScopeCowDir,
) {
    unsafe {
        let cr = &*old;
        *start_out = if hot { cr.hot_start } else { cr.cold_start };
        *nchunks_out = cr.hdr.nchunks;
        *base_out = if hot { cr.cold_end } else { 0 };
        *chunks_out = cr.chunks;
        *cow_out = cr.cow;
    }
}
pub(crate) unsafe fn sift_f2b_hook_ctree_route_opt_info(
    old: *const CScopeChunkReader,
    route_start_out: &mut u64,
    res0_out: &mut u64,
    res1_out: &mut u64,
    opt_blob_off_out: &mut u64,
    opt_blob_len_out: &mut u64,
) {
    unsafe {
        let cr = &*old;
        *route_start_out = cr.route_start;
        *res0_out = cr.hdr.reserved[0];
        *res1_out = cr.hdr.reserved[1];
        *opt_blob_off_out = cr.opt_dir.blob_off;
        *opt_blob_len_out = cr.opt_dir.blob_len;
    }
}
pub(crate) unsafe fn create_temp_mcxt(name: *const c_char) -> Result<*mut sift_abi::HostMemCtx, sift_host::SiftError> {
    let cur = sift_host_current_mcxt();
    let mut cx = ptr::null_mut();
    crate::call_host_ptr(|err| unsafe { sift_pg_mcxt_create(cur, name, false, &mut cx, err) })?;
    Ok(cx)
}
pub(crate) unsafe fn enter_temp_mcxt(
    name: *const c_char,
) -> Result<(*mut c_void, sift_pg_base::pg::PgMcxtGuard), sift_host::SiftError> {
    unsafe {
        let cx = create_temp_mcxt(name)?;
        let old = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        Ok((cx.cast(), old))
    }
}
pub(crate) unsafe fn sift_f2b_hook_ctree_cow_ptr(old: *const CScopeChunkReader) -> *const CScopeCowDir {
    unsafe { (*old).cow }
}
pub(crate) use super::pg_spill_rt::{
    sift_f2b_hook_log_dirty_chunks, sift_f2b_hook_log_pair_sort, sift_f2b_hook_log_pub_live,
};
