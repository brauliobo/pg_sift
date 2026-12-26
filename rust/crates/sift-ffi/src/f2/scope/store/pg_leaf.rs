//! Irreducible thin PG C-API leaf bindings (`src/host_pg/f2_scope_pg_leaf.c`)
//! plus pure-Rust struct accessors and direct Rust-to-Rust dispatch replacing
//! the C hooks of `f2_scope_pg_io.c` (and shared across `f2b_scope_ffi`).

pub(crate) use super::pg_host::{
    sift_pg_bms_add_member, sift_pg_call_sec_read, sift_pg_call_sec_read_raw,
    sift_pg_call_write_append, sift_pg_call_write_at, sift_pg_call_write_mark,
    sift_pg_call_write_mark_reused, sift_pg_call_write_stop, sift_pg_chunk_stats_add,
    sift_pg_col_meta_caps, sift_pg_col_meta_read_tail, sift_pg_col_meta_tail_apply,
    sift_pg_colz_require, sift_pg_corrupt, sift_pg_damage_other_data, sift_pg_debug1,
    sift_pg_derived_append, sift_pg_frozen_fxid, sift_pg_fs_create, sift_pg_fs_open,
    sift_pg_invariant_fail, sift_pg_manifest_new_gen, sift_pg_mcxt_allocated, sift_pg_mcxt_create,
    sift_pg_mcxt_switch, sift_pg_opt_stats_set, sift_pg_opt_stream_verify_v2, sift_pg_pack_threads,
    sift_pg_page_col_meta, sift_pg_par_pool_run, sift_pg_part_header_blk, sift_pg_part_open,
    sift_pg_part_open_desc, sift_pg_part_read_sec, sift_pg_part_read_sec_bytes,
    sift_pg_part_set_read_page_if_unset, sift_pg_part_write_one, sift_pg_phase_visit_cow,
    sift_pg_plan_scopes, sift_pg_rel_and_store_meta, sift_pg_seg_corrupt, sift_pg_spill_op,
    sift_pg_spool_new_file, sift_pg_stringinfo_init, sift_pg_stringinfo_init_set,
    sift_pg_syn_page_meta_ok, sift_pg_uncommitted_track_part,
};
use core::ffi::{c_char, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::ffi::{CRelFileLocator, CSiftSecDirEntry};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::cube::abi::{SiftScopePoolC, SiftScopeSectionC, SiftScopeWriteC, StringInfoDataC};
use crate::f2::cube::pool::{sift_scpool_find_source, sift_scpool_same_source};

use super::chunk_cow::{CScopeCowDir, sift_rs_f2b_cow_read, sift_scope_cow_has_range};
use super::chunk_tree_types::CScopeChunkReader;
use super::cow_root::sift_rs_f2b_scope_extent_read;
use super::impact_members::CScopeKeyRangeChunk;
use super::{CScopeEmSpan, CSiftScopeSection, SIFT_SCOPE_EXTENT_BIT};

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
    pub root_cx: *mut c_void,
    pub cls: i32,
    pub pad: u32,
    pub budget: usize,
}

#[inline]
pub(crate) unsafe fn sift_pg_part_section(
    part: *const c_void,
    tag: u16,
) -> *const CSiftSecDirEntry {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section(part, tag).cast() }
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
        crate::f2d_storage_ffi::f2_meta_plan_ffi::sift_col_meta_tail_check_hdr(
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
    let b = crate::r3_core_ffi::memtrack::sift_mem_par_budget(2, 1, 1);
    let cap = (b / 8)
        .min((super::MAX_ALLOC_SIZE / 2) - 1)
        .max(sift_abi::pg::BLCKSZ);
    cap.min(64 << 20)
}

#[inline]
pub(crate) unsafe fn sift_pg_mem_used(mem: *mut c_void) {
    let _ = unsafe { crate::r3_core_ffi::memtrack::sift_mem_used(mem.cast()) };
}

#[inline]
pub(crate) fn sift_pg_mem_sort_kb(default_kb: i32) -> i32 {
    crate::r3_core_ffi::memtrack::sift_mem_sort_kb(default_kb)
}

#[inline]
pub(crate) unsafe fn sift_pg_maint_can_write_since(
    cost: u64,
    count_write: bool,
    started: u64,
) -> bool {
    unsafe { sift_maint_step_can_write_since(sift_f2_step_budget(), cost, count_write, started) }
}

#[inline]
pub(crate) unsafe fn sift_pg_rel_locator_hash(
    rel: *mut c_void,
    loc_out: *mut CRelFileLocator,
    hash_out: *mut u32,
) {
    unsafe {
        super::store_structs::sift_pg_rel_locator_copy(rel, loc_out);
        *hash_out = sift_f2_rel_hash(rel);
    }
}

#[inline]
pub(crate) unsafe fn sift_pg_handoff_gate(kind: i32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { super::store_structs::sift_pg_f2_gate(if kind == 0 { 3 } else { 4 }, err) }
}

pub(crate) use sift_maint_objects as sift_pg_maint_objects;
pub(crate) use sift_part_write_cost as sift_pg_part_write_cost;

#[allow(unused_imports)]
pub(crate) use crate::agg_core::exec::sift_host_current_mcxt;

#[allow(dead_code)]
unsafe extern "C" {
    pub(crate) fn sift_host_pg_mcxt_delete(
        cx: *mut sift_abi::HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

use crate::f2::scope::common::sift_f2_rel_hash;

#[allow(dead_code)]
#[inline]
unsafe fn sift_f2_step_budget() -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::maint_pg_ffi::pace_crash::sift_f2_step_budget()
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_maint_step_can_write_since(
    budget: u64,
    cost: u64,
    count_write: bool,
    started: u64,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::maint_pg_ffi::runtime_loops::sift_maint_step_can_write_since(
        budget,
        cost,
        count_write,
        started,
    )
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_part_write_cost(rel: *mut c_void, npages: u64, ninline: u32) -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_part_write_cost(rel, npages, ninline)
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_maint_objects(nbytes: u64) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::maint_pg_ffi::runtime_loops::sift_maint_objects(nbytes)
}

pub(crate) fn debug1_str(msg: &str) {
    if cfg!(feature = "testing")
        && let Ok(c) = CString::new(msg)
    {
        // SAFETY: `c` is a valid NUL-terminated string.
        unsafe { sift_pg_debug1(c.as_ptr()) };
    }
}

/* ---- Pure-Rust replacements for SiftScopeSection / SiftScopeWrite / CScopeChunkReader / SiftScopeSpill ---- */

pub(crate) unsafe fn sift_f2b_hook_bytes_read(
    obj: *const CSiftScopeSection,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if len == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: `obj` is a valid `SiftScopeSection`.
    let s = unsafe { &*obj };
    if !s.p.is_null() {
        // SAFETY: caller ensures `[off, off + len)` is within `s`.
        unsafe {
            ptr::copy_nonoverlapping(
                s.p.add((s.off + off) as usize),
                dst.cast::<u8>(),
                len as usize,
            );
        }
        return SiftStatus::Ok;
    }
    // SAFETY: invokes `s.read(s.arg, s.off + off, len, dst)` inside `SIFT_HOST_TRY`.
    unsafe { sift_pg_call_sec_read(s.read, s.arg, s.off + off, len, dst, err) }
}

pub(crate) unsafe fn sift_f2b_hook_chunk_raw_read(
    obj: *const CSiftScopeSection,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: same underlying section read semantics as `sift_scope_chunk_raw_read`.
    unsafe { sift_f2b_hook_bytes_read(obj, off, len, dst, err) }
}

pub(crate) unsafe fn sift_f2b_hook_bytes_view(
    s_ptr: *const CSiftScopeSection,
    off: u64,
    len: u64,
    owned_out: *mut *mut u8,
    view_out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s_ptr`, `owned_out`, and `view_out` are valid.
    unsafe {
        *owned_out = ptr::null_mut();
        let s = &*s_ptr;
        if !s.p.is_null() {
            *view_out = s.p.add((s.off + off) as usize);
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
        let st = sift_pg_call_sec_read(s.read, s.arg, s.off + off, len, buf, err);
        if st != SiftStatus::Ok {
            return st;
        }
        *owned_out = buf.cast::<u8>();
        *view_out = buf.cast::<u8>();
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_f2b_hook_scope_write(
    out: *mut c_void,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if len == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: `out` is a valid `SiftScopeWriteC`.
    let w = unsafe { &mut *out.cast::<SiftScopeWriteC>() };
    // SAFETY: invokes `w.append(w.arg, data, len)` inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_pg_call_write_append(w.append, w.arg, data, len, err) };
    if st == SiftStatus::Ok {
        w.len += len;
    }
    st
}

pub(crate) unsafe fn sift_f2b_hook_write_meta(
    out: *const c_void,
    len_out: *mut u64,
    has_mark: *mut bool,
    has_mark_reused: *mut bool,
    reference_reused: *mut bool,
) {
    // SAFETY: `out` is a valid `SiftScopeWriteC` and out pointers are writable.
    unsafe {
        let w = &*out.cast::<SiftScopeWriteC>();
        *len_out = w.len;
        *has_mark = !w.mark.is_null();
        *has_mark_reused = !w.mark_reused.is_null();
        *reference_reused = w.reference_reused;
    }
}

pub(crate) unsafe fn sift_f2b_hook_write_add_len(out: *mut c_void, delta: u64) {
    // SAFETY: `out` is a valid `SiftScopeWriteC`.
    unsafe {
        (*out.cast::<SiftScopeWriteC>()).len += delta;
    }
}

pub(crate) unsafe fn sift_f2b_hook_write_stopped(out: *const c_void) -> bool {
    // SAFETY: `out` is a valid `SiftScopeWriteC`.
    unsafe { sift_pg_call_write_stop((*out.cast::<SiftScopeWriteC>()).stop) }
}

pub(crate) unsafe fn sift_f2b_hook_write_mark(
    out: *mut c_void,
    off: u64,
    len: u64,
    tag: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `out` is a valid `SiftScopeWriteC`.
    let w = unsafe { &*out.cast::<SiftScopeWriteC>() };
    if w.mark.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: invokes `w.mark` inside `SIFT_HOST_TRY`.
    unsafe { sift_pg_call_write_mark(w.mark, w.arg, off, len, tag, err) }
}

pub(crate) unsafe fn sift_f2b_hook_write_mark_reused(
    out: *mut c_void,
    old_off: u64,
    len: u64,
    tag: u16,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `out` and `ok_out` are valid.
    unsafe {
        *ok_out = false;
        let w = &*out.cast::<SiftScopeWriteC>();
        if w.mark_reused.is_null() {
            return SiftStatus::Ok;
        }
        sift_pg_call_write_mark_reused(w.mark_reused, w.arg, old_off, len, tag, ok_out, err)
    }
}

pub(crate) unsafe fn sift_f2b_hook_write_at_or_si(
    out: *mut c_void,
    off: u64,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `out` is a valid `SiftScopeWriteC`.
    let w = unsafe { &*out.cast::<SiftScopeWriteC>() };
    if !w.write_at.is_null() {
        // SAFETY: invokes `w.write_at` inside `SIFT_HOST_TRY`.
        return unsafe { sift_pg_call_write_at(w.write_at, w.arg, off, data, len, err) };
    }
    if w.read.is_null() {
        // SAFETY: `w.arg` is `StringInfoDataC` with sufficient length.
        unsafe {
            let si = &*w.arg.cast::<StringInfoDataC>();
            ptr::copy_nonoverlapping(
                data.cast::<u8>(),
                si.data.cast::<u8>().add(off as usize),
                len as usize,
            );
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_ctree_packed_read(
    r_ptr: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r_ptr` is a valid `CScopeChunkReader`.
    let r = unsafe { &*r_ptr.cast::<CScopeChunkReader>() };
    if !r.cow.is_null() {
        // SAFETY: direct Rust call into `chunk_cow::sift_rs_f2b_cow_read`.
        return unsafe { sift_rs_f2b_cow_read(r_ptr, off, len, dst, err) };
    }
    if (off & SIFT_SCOPE_EXTENT_BIT) != 0 {
        // SAFETY: direct Rust call into `cow_root_ffi::sift_rs_f2b_scope_extent_read`.
        return unsafe { sift_rs_f2b_scope_extent_read(r_ptr, off, len, dst, err) };
    }
    // SAFETY: guarded `sift_part_read_section_bytes`.
    unsafe {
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

pub(crate) unsafe fn sift_f2b_hook_ctree_has_cow(r: *const c_void) -> bool {
    // SAFETY: `r` is null or a valid `CScopeChunkReader`.
    !r.is_null() && unsafe { !(*r.cast::<CScopeChunkReader>()).cow.is_null() }
}

pub(crate) unsafe fn sift_f2b_hook_ctree_em_info(
    r: *const c_void,
    em_start: *mut u64,
    em_off: *mut u64,
    spans_out: *mut *const CScopeEmSpan,
    nspans_out: *mut u32,
) {
    // SAFETY: `r` and out pointers are valid.
    unsafe {
        let cr = &*r.cast::<CScopeChunkReader>();
        *em_start = cr.em_start;
        *em_off = cr.em_off;
        *spans_out = cr.em_spans;
        *nspans_out = cr.nem_spans;
    }
}

pub(crate) unsafe fn sift_f2b_hook_cow_has_range(
    r: *const c_void,
    off: u64,
    len: u64,
    tag: u16,
    ok_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r` is a valid `CScopeChunkReader` and `ok_out` is writable.
    unsafe {
        let cow = (*r.cast::<CScopeChunkReader>()).cow;
        *ok_out = !cow.is_null() && sift_scope_cow_has_range(cow, off, len, tag);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_scpool_find_source(
    raw: *const CSiftScopeSection,
    off: u64,
    len: u64,
    old: *const c_void,
    src_off_out: *mut u64,
    found_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pure Rust call into `f2a_cube_ffi::pool::sort::sift_scpool_find_source`.
    unsafe {
        *found_out =
            sift_scpool_find_source(raw.cast::<SiftScopeSectionC>(), off, len, old, src_off_out);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_scpool_same_source(
    raw: *const CSiftScopeSection,
    off: u64,
    len: u64,
    old: *const c_void,
    old_off: u64,
    same_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pure Rust call into `f2a_cube_ffi::pool::sort::sift_scpool_same_source`.
    unsafe {
        *same_out =
            sift_scpool_same_source(raw.cast::<SiftScopeSectionC>(), off, len, old, old_off);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_part_gen(part: *const c_void) -> u64 {
    // SAFETY: `SiftPart` begins with `SiftPartHeaderData hdr`.
    unsafe { (*part.cast::<PartHdrPrefix>()).part_gen }
}

pub(crate) unsafe fn sift_f2b_hook_mem_info(
    mem: *mut c_void,
    root_cx_out: *mut *mut c_void,
    budget_out: *mut usize,
) {
    // SAFETY: `mem` is a valid `SiftMemTracker`.
    unsafe {
        let m = &*mem.cast::<MemTrackerPrefix>();
        *root_cx_out = m.root_cx;
        *budget_out = m.budget;
    }
}

#[allow(dead_code)]
pub(crate) unsafe fn sift_f2b_hook_pool_refs(
    obj: *const CSiftScopeSection,
    refs_out: *mut *const u8,
    nrefs_out: *mut u32,
) {
    // SAFETY: `obj->arg` is a valid `SiftScopePoolC`.
    unsafe {
        let p = &*(*obj).arg.cast::<SiftScopePoolC>();
        *refs_out = p.refs.cast::<u8>();
        *nrefs_out = p.nrefs;
    }
}

#[allow(dead_code)]
pub(crate) unsafe fn sift_f2b_hook_ctree_reuse_meta(
    old: *const c_void,
    hot: bool,
    start_out: *mut *const u64,
    nchunks_out: *mut u16,
    base_out: *mut u64,
    chunks_out: *mut *const CScopeKeyRangeChunk,
    cow_out: *mut *const CScopeCowDir,
) {
    // SAFETY: `old` is a valid `CScopeChunkReader`.
    unsafe {
        let cr = &*old.cast::<CScopeChunkReader>();
        *start_out = if hot { cr.hot_start } else { cr.cold_start };
        *nchunks_out = cr.hdr.nchunks;
        *base_out = if hot { cr.cold_end } else { 0 };
        *chunks_out = cr.chunks;
        *cow_out = cr.cow;
    }
}

#[allow(dead_code)]
pub(crate) unsafe fn sift_f2b_hook_ctree_route_opt_info(
    old: *const c_void,
    route_start_out: *mut u64,
    res0_out: *mut u64,
    res1_out: *mut u64,
    opt_blob_off_out: *mut u64,
    opt_blob_len_out: *mut u64,
) {
    // SAFETY: `old` is a valid `CScopeChunkReader`.
    unsafe {
        let cr = &*old.cast::<CScopeChunkReader>();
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
) -> Result<*mut c_void, SiftStatus> {
    let cur = unsafe { sift_host_current_mcxt() };
    let mut cx: *mut c_void = ptr::null_mut();
    let st = unsafe { sift_pg_mcxt_create(cur.cast(), name, false, &mut cx, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(cx)
}

pub(crate) unsafe fn enter_temp_mcxt(
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, *mut c_void), SiftStatus> {
    let cx = unsafe { create_temp_mcxt(name, err)? };
    let old = unsafe { sift_pg_mcxt_switch(cx) };
    Ok((cx, old))
}

#[allow(dead_code)]
pub(crate) unsafe fn sift_f2b_hook_ctree_cow_ptr(old: *const c_void) -> *const CScopeCowDir {
    // SAFETY: `old` is a valid `CScopeChunkReader`.
    unsafe { (*old.cast::<CScopeChunkReader>()).cow }
}

pub(crate) use super::pg_spill_rt::{
    sift_f2b_hook_handoff_has_offsets, sift_f2b_hook_handoff_log_consumed,
    sift_f2b_hook_handoff_log_read, sift_f2b_hook_handoff_log_write,
    sift_f2b_hook_log_dirty_chunks, sift_f2b_hook_log_pair_sort, sift_f2b_hook_log_pub_live,
    sift_f2b_hook_spill_append, sift_f2b_hook_spill_finish_lz4, sift_f2b_hook_spill_free,
    sift_f2b_hook_spill_init, sift_f2b_hook_spill_open_lz4, sift_f2b_hook_spill_raw_len,
    sift_f2b_hook_spill_read, sift_f2b_hook_spill_set_prefix,
};
