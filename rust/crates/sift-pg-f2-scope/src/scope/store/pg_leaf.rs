//! Irreducible thin PG C-API leaf bindings (`src/host_pg/f2_scope_pg_leaf.c`)
//! plus pure-Rust struct accessors and direct Rust-to-Rust dispatch replacing
//! the C hooks of `f2_scope_pg_io.c` (and shared across `f2b_scope_ffi`).

pub(crate) use crate::scope::store::pg::sift_pg_bms_add_member;
pub(crate) use crate::scope::store::pg::sift_pg_call_sec_read;
pub(crate) use crate::scope::store::pg::sift_pg_call_sec_read_raw;
pub(crate) use crate::scope::store::pg::sift_pg_call_write_append;
pub(crate) use crate::scope::store::pg::sift_pg_call_write_at;
pub(crate) use crate::scope::store::pg::sift_pg_call_write_mark;
pub(crate) use crate::scope::store::pg::sift_pg_call_write_mark_reused;
pub(crate) use crate::scope::store::pg::sift_pg_call_write_stop;
pub(crate) use crate::scope::store::pg::sift_pg_chunk_stats_add;
pub(crate) use crate::scope::store::pg::sift_pg_col_meta_caps;
pub(crate) use crate::scope::store::pg::sift_pg_col_meta_read_tail;
pub(crate) use crate::scope::store::pg::sift_pg_col_meta_tail_apply;
pub(crate) use crate::scope::store::pg::sift_pg_colz_require;
pub(crate) use crate::scope::store::pg::sift_pg_corrupt;
pub(crate) use crate::scope::store::pg::sift_pg_damage_other_data;
pub(crate) use crate::scope::store::pg::sift_pg_debug1;
pub(crate) use crate::scope::store::pg::sift_pg_derived_append;
pub(crate) use crate::scope::store::pg::sift_pg_frozen_fxid;
pub(crate) use crate::scope::store::pg::sift_pg_fs_create;
pub(crate) use crate::scope::store::pg::sift_pg_fs_open;
pub(crate) use crate::scope::store::pg::sift_pg_invariant_fail;
pub(crate) use crate::scope::store::pg::sift_pg_manifest_new_gen;
pub(crate) use crate::scope::store::pg::sift_pg_mcxt_allocated;
pub(crate) use crate::scope::store::pg::sift_pg_mcxt_create;
pub(crate) use crate::scope::store::pg::sift_pg_mcxt_switch;
pub(crate) use crate::scope::store::pg::sift_pg_opt_stats_set;
pub(crate) use crate::scope::store::pg::sift_pg_opt_stream_verify_v2;
pub(crate) use crate::scope::store::pg::sift_pg_pack_threads;
pub(crate) use crate::scope::store::pg::sift_pg_page_col_meta;
pub(crate) use crate::scope::store::pg::sift_pg_par_pool_run;
pub(crate) use crate::scope::store::pg::sift_pg_part_header_blk;
pub(crate) use crate::scope::store::pg::sift_pg_part_open;
pub(crate) use crate::scope::store::pg::sift_pg_part_open_desc;
pub(crate) use crate::scope::store::pg::sift_pg_part_read_sec;
pub(crate) use crate::scope::store::pg::sift_pg_part_read_sec_bytes;
pub(crate) use crate::scope::store::pg::sift_pg_part_set_read_page_if_unset;
pub(crate) use crate::scope::store::pg::sift_pg_part_write_one;
pub(crate) use crate::scope::store::pg::sift_pg_plan_scopes;
pub(crate) use crate::scope::store::pg::sift_pg_rel_and_store_meta;
pub(crate) use crate::scope::store::pg::sift_pg_seg_corrupt;
pub(crate) use crate::scope::store::pg::sift_pg_spill_op;
pub(crate) use crate::scope::store::pg::sift_pg_spool_new_file;
pub(crate) use crate::scope::store::pg::sift_pg_stringinfo_init;
pub(crate) use crate::scope::store::pg::sift_pg_stringinfo_init_set;
pub(crate) use crate::scope::store::pg::sift_pg_syn_page_meta_ok;
pub(crate) use crate::scope::store::pg::sift_pg_uncommitted_track_part;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_pg_base::host_result;
use std::ffi::CString;

use sift_abi::ffi::{CRelFileLocator, CSiftSecDirEntry};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::f2::cube::abi::{SiftScopePoolC, SiftScopeWriteC, StringInfoDataC};

use super::impact_members::CScopeKeyRangeChunk;
use super::{CScopeEmSpan, CSiftScopeSection, SIFT_SCOPE_EXTENT_BIT};
use crate::scope::store::chunk::cow::CScopeCowDir;
use crate::scope::store::chunk::cow::sift_rs_f2b_cow_read;
use crate::scope::store::chunk::cow::sift_scope_cow_has_range;
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use crate::scope::store::cow::root::sift_rs_f2b_scope_extent_read;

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
pub(crate) unsafe fn sift_pg_col_meta_tail_check_hdr(
    meta: *const c_void,
    flag: u64,
    tail: *const c_void,
    tail_len: usize,
    hdr_size: usize,
    hdr_out: *mut c_void,
) -> bool {
    unsafe {
        crate::host::sift_col_meta_tail_check_hdr(
            meta.cast(),
            flag,
            tail.cast(),
            tail_len,
            hdr_size,
            hdr_out.cast(),
        )
    }
}

#[inline]
pub(crate) fn sift_pg_pack_budget() -> usize {
    let b = crate::host::sift_mem_par_budget(2, 1, 1);
    let cap = (b / 8)
        .min((super::MAX_ALLOC_SIZE / 2) - 1)
        .max(sift_abi::pg::BLCKSZ);
    cap.min(64 << 20)
}

#[inline]
pub(crate) unsafe fn sift_pg_mem_used(mem: *mut c_void) {
    let _ = unsafe { crate::host::sift_mem_used(mem.cast()) };
}

#[inline]
pub(crate) fn sift_pg_mem_sort_kb(default_kb: i32) -> i32 {
    crate::host::sift_mem_sort_kb(default_kb)
}

#[inline]
pub(crate) fn sift_pg_maint_can_write_since(cost: u64, count_write: bool, started: u64) -> bool {
    sift_maint_step_can_write_since(sift_f2_step_budget(), cost, count_write, started)
}

#[inline]
pub(crate) unsafe fn sift_pg_rel_locator_hash(
    rel: *mut HostRel,
    loc_out: *mut CRelFileLocator,
    hash_out: &mut u32,
) {
    unsafe {
        crate::scope::store::types::sift_pg_rel_locator_copy(rel, loc_out);
        *hash_out = sift_f2_rel_hash(rel);
    }
}

#[inline]
pub(crate) unsafe fn sift_pg_handoff_gate(kind: i32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::scope::store::types::sift_pg_f2_gate(if kind == 0 { 3 } else { 4 }, err) }
}

pub(crate) use sift_maint_objects as sift_pg_maint_objects;
pub(crate) use sift_part_write_cost as sift_pg_part_write_cost;

pub(crate) use crate::host::sift_host_current_mcxt;
pub(crate) use crate::pg::externs::sift_host_pg_mcxt_delete;

use crate::f2::scope::common::sift_f2_rel_hash;

#[inline]
pub(crate) fn sift_f2_step_budget() -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::host::sift_f2_step_budget()
}

#[inline]
fn sift_maint_step_can_write_since(
    budget: u64,
    cost: u64,
    count_write: bool,
    started: u64,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::host::sift_maint_step_can_write_since(budget, cost, count_write, started)
}

pub(crate) use crate::host::sift_part_write_cost;

#[inline]
pub(crate) fn sift_maint_objects(nbytes: u64) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::host::sift_maint_objects(nbytes)
}

#[cfg(feature = "testing")]
pub(crate) fn reset_directory_loads() {
    unsafe extern "C" {
        fn sift_pdl_reset_loads() -> u64;
    }
    unsafe { sift_pdl_reset_loads() };
}

#[cfg(feature = "testing")]
pub(crate) fn report_participant(
    label: &str,
    granules: u64,
    mem: &sift_pg_base::abi::engine::CMemTracker,
) {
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

pub fn debug1_str(msg: &str) {
    if cfg!(feature = "testing")
        && let Ok(c) = CString::new(msg)
    {
        // SAFETY: `c` is a valid NUL-terminated string.
        unsafe { sift_pg_debug1(c.as_ptr()) };
    }
}

pub fn debug2_str(msg: &str) {
    if cfg!(feature = "testing")
        && let Ok(c) = CString::new(msg)
    {
        // SAFETY: `c` is a valid NUL-terminated string.
        unsafe { crate::scope::store::pg::sift_pg_debug2(c.as_ptr()) };
    }
}

pub fn debug2_enabled() -> bool {
    cfg!(feature = "testing") && crate::scope::store::pg::sift_pg_debug2_enabled()
}

pub fn usage_snap() -> [i64; 7] {
    crate::scope::store::pg::sift_pg_usage_snap()
}

/* ---- Pure-Rust replacements for SiftScopeSection / SiftScopeWrite / CScopeChunkReader / SiftScopeSpill ---- */

pub(crate) unsafe fn sift_f2b_hook_bytes_read(
    obj: *const CSiftScopeSection,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if len == 0 {
            return SiftStatus::Ok;
        }
        let s = &*obj;
        if !s.p.is_null() {
            ptr::copy_nonoverlapping(s.p.add(off as usize), dst.cast::<u8>(), len as usize);

            return SiftStatus::Ok;
        }
        sift_pg_call_sec_read(s.read, s.arg, s.off + off, len, dst, err)
    }
}

pub(crate) unsafe fn sift_f2b_hook_bytes_view(
    s_ptr: *const CSiftScopeSection,
    off: u64,
    len: u64,
    owned_out: &mut *mut u8,
    view_out: &mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s_ptr`, `owned_out`, and `view_out` are valid.
    unsafe {
        *owned_out = ptr::null_mut();
        let s = &*s_ptr;
        if !s.p.is_null() {
            *view_out = s.p.add(off as usize);
            return SiftStatus::Ok;
        }
        if len == 0 {
            *view_out = ptr::null();
            return SiftStatus::Ok;
        }
        let buf = crate::f2::scope::store::common::host_alloc_cur(len as usize, false, err);
        if buf.is_null() {
            return SiftStatus::ErrOom;
        }
        crate::try_status!(sift_pg_call_sec_read(
            s.read,
            s.arg,
            s.off + off,
            len,
            buf,
            err
        ));
        *owned_out = buf.cast::<u8>();
        *view_out = buf.cast::<u8>();
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_f2b_hook_scope_write(
    out: *mut SiftScopeWriteC,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if len == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: `out` is a valid `SiftScopeWriteC`.
    let w = unsafe { &mut *out };
    // SAFETY: invokes `w.append(w.arg, data, len)` inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_pg_call_write_append(w.append, w.arg, data, len, err) };
    if st == SiftStatus::Ok {
        w.len += len;
    }
    st
}

pub(crate) unsafe fn sift_f2b_hook_write_meta(
    out: *const SiftScopeWriteC,
    len_out: &mut u64,
    has_mark: &mut bool,
    has_mark_reused: &mut bool,
    reference_reused: &mut bool,
) {
    // SAFETY: `out` is a valid `SiftScopeWriteC` and out pointers are writable.
    unsafe {
        let w = &*out;
        *len_out = w.len;
        *has_mark = !w.mark.is_null();
        *has_mark_reused = !w.mark_reused.is_null();
        *reference_reused = w.reference_reused;
    }
}

pub(crate) unsafe fn sift_f2b_hook_write_add_len(out: *mut SiftScopeWriteC, delta: u64) {
    // SAFETY: `out` is a valid `SiftScopeWriteC`.
    unsafe { (*out).len += delta };
}

pub(crate) unsafe fn sift_f2b_hook_write_stopped(out: *const SiftScopeWriteC) -> bool {
    // SAFETY: `out` is a valid `SiftScopeWriteC`.
    unsafe { sift_pg_call_write_stop((*out).stop) }
}

pub(crate) unsafe fn sift_f2b_hook_write_mark(
    out: *mut SiftScopeWriteC,
    off: u64,
    len: u64,
    tag: u16,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `out` is a valid `SiftScopeWriteC`.
    let w = unsafe { &*out };
    if w.mark.is_null() {
        return Ok(());
    }
    // SAFETY: invokes `w.mark` inside `SIFT_HOST_TRY`.
    crate::pg::pg_try(|err| unsafe { sift_pg_call_write_mark(w.mark, w.arg, off, len, tag, err) })
}

pub(crate) unsafe fn sift_f2b_hook_write_mark_reused(
    out: *mut SiftScopeWriteC,
    old_off: u64,
    len: u64,
    tag: u16,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `out` and `ok_out` are valid.
    unsafe {
        *ok_out = false;
        let w = &*out;
        if w.mark_reused.is_null() {
            return SiftStatus::Ok;
        }
        sift_pg_call_write_mark_reused(w.mark_reused, w.arg, old_off, len, tag, ok_out, err)
    }
}

pub(crate) unsafe fn sift_f2b_hook_write_at_or_si(
    out: *mut SiftScopeWriteC,
    off: u64,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let w = &*out;
        if !w.write_at.is_null() {
            return sift_pg_call_write_at(w.write_at, w.arg, off, data, len, err);
        }
        if w.read.is_null() {
            let si = &*w.arg.cast::<StringInfoDataC>();
            ptr::copy_nonoverlapping(
                data.cast::<u8>(),
                si.data.cast::<u8>().add(off as usize),
                len as usize,
            );
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn ctree_packed_read(
    reader: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { host_result!(sift_f2b_hook_ctree_packed_read(reader, off, len, dst)) }
}

pub(crate) unsafe fn sift_f2b_hook_ctree_packed_read(
    r_ptr: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &*r_ptr.cast::<CScopeChunkReader>();
        #[cfg(feature = "testing")]
        if len > 0 {
            let lo = if off & SIFT_SCOPE_EXTENT_BIT != 0 {
                u64::from(off as u32)
            } else {
                off + u64::from(r.root_prefix)
            };
            let block = sift_abi::pg::BLCKSZ as u64;
            let blocks = (lo + len - 1) / block - lo / block + 1;

            (*crate::scope::store::chunk::tree_types::sift_f2_scope_chunk_stats.as_ptr())
                .packed_read_blocks += blocks as i64;
        }
        if !r.cow.is_null() {
            return sift_rs_f2b_cow_read(r_ptr.cast(), off, len, dst, err);
        }
        if (off & SIFT_SCOPE_EXTENT_BIT) != 0 {
            return sift_rs_f2b_scope_extent_read(r_ptr.cast(), off, len, dst, err);
        }

        sift_pg_part_read_sec_bytes(
            r.rel,
            r.part,
            r.sec.cast::<CSiftSecDirEntry>(),
            u64::from(r.root_prefix) + off,
            len,
            dst,
            err,
        )
    }
}

pub(crate) unsafe fn sift_f2b_hook_ctree_has_cow(r: *const CScopeChunkReader) -> bool {
    // SAFETY: `r` is null or a valid `CScopeChunkReader`.
    !r.is_null() && unsafe { !(*r).cow.is_null() }
}

pub(crate) unsafe fn sift_f2b_hook_ctree_em_info(
    r: *const CScopeChunkReader,
    em_start: &mut u64,
    em_off: &mut u64,
    spans_out: &mut *const CScopeEmSpan,
    nspans_out: &mut u32,
) {
    // SAFETY: `r` and out pointers are valid.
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
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r` is a valid `CScopeChunkReader` and `ok_out` is writable.
    unsafe {
        let cow = (*r).cow;
        *ok_out = !cow.is_null() && sift_scope_cow_has_range(cow, off, len, tag);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_part_gen(part: *const PartHdrPrefix) -> u64 {
    // SAFETY: `SiftPart` begins with `SiftPartHeaderData hdr`.
    unsafe { (*part).part_gen }
}

pub(crate) unsafe fn sift_f2b_hook_mem_info(
    mem: *mut MemTrackerPrefix,
    root_cx_out: &mut *mut sift_abi::HostMemCtx,
    budget_out: &mut usize,
) {
    // SAFETY: `mem` is a valid `SiftMemTracker`.
    unsafe {
        let m = &*mem;
        *root_cx_out = m.root_cx;
        *budget_out = m.budget;
    }
}

pub(crate) unsafe fn sift_f2b_hook_pool_refs(
    obj: *const CSiftScopeSection,
    refs_out: &mut *const u8,
    nrefs_out: &mut u32,
) {
    // SAFETY: `obj->arg` is a valid `SiftScopePoolC`.
    unsafe {
        let p = &*(*obj).arg.cast::<SiftScopePoolC>();
        *refs_out = p.refs.cast::<u8>();
        *nrefs_out = p.nrefs;
    }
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
    // SAFETY: `old` is a valid `CScopeChunkReader`.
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
    // SAFETY: `old` is a valid `CScopeChunkReader`.
    unsafe {
        let cr = &*old;
        *route_start_out = cr.route_start;
        *res0_out = cr.hdr.reserved[0];
        *res1_out = cr.hdr.reserved[1];
        *opt_blob_off_out = cr.opt_dir.blob_off;
        *opt_blob_len_out = cr.opt_dir.blob_len;
    }
}

pub(crate) unsafe fn create_temp_mcxt(
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> Result<*mut sift_abi::HostMemCtx, SiftStatus> {
    let cur = sift_host_current_mcxt();
    let mut cx = ptr::null_mut();
    crate::check_status(unsafe { sift_pg_mcxt_create(cur, name, false, &mut cx, err) })?;
    Ok(cx)
}

pub(crate) unsafe fn enter_temp_mcxt(
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, *mut c_void), SiftStatus> {
    let cx = unsafe { create_temp_mcxt(name, err)? };
    let old = unsafe { sift_pg_mcxt_switch(cx) };
    Ok((cx.cast(), old.cast()))
}

pub(crate) unsafe fn sift_f2b_hook_ctree_cow_ptr(
    old: *const CScopeChunkReader,
) -> *const CScopeCowDir {
    // SAFETY: `old` is a valid `CScopeChunkReader`.
    unsafe { (*old).cow }
}

pub(crate) use super::pg_spill_rt::{
    sift_f2b_hook_handoff_has_offsets, sift_f2b_hook_handoff_log_consumed,
    sift_f2b_hook_handoff_log_read, sift_f2b_hook_handoff_log_write,
    sift_f2b_hook_log_dirty_chunks, sift_f2b_hook_log_pair_sort, sift_f2b_hook_log_pub_live,
    sift_f2b_hook_spill_append, sift_f2b_hook_spill_finish_lz4, sift_f2b_hook_spill_free,
    sift_f2b_hook_spill_init, sift_f2b_hook_spill_open_lz4, sift_f2b_hook_spill_raw_len,
    sift_f2b_hook_spill_read, sift_f2b_hook_spill_set_prefix,
};
