//! Thin Rust leaf wrappers backed by `sift_f2s_pg_query`, `sift_f2s_pg_op_a`,
//! `sift_f2s_phase_visit`, `pl_cte_leaf`, `c_host`, and Rust-owned statics.

#![allow(unused_imports)]
use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_abi::ffi::{CRelFileLocator, CSiftColDef, CSiftExtent, CSiftManifestScopeRef};
use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::c_host::{sift_host_stringinfo_append, sift_host_zstd_decompress};
use crate::f2::cube::abi::{SiftScopeSectionC, StringInfoDataC};
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry};
use crate::planner_ir_ffi::pl_cte_leaf::{p_bms_add, p_list_len, p_list_nth, p_list_nth_int};

use super::super::caches::{CProbeEnv, CSiftScopeSpan};
use super::super::cfg_structs::{CColDef, CF2Store, CScopeSpec};
#[cfg(feature = "testing")]
use super::super::chunk_tree_types::sift_f2_scope_chunk_stats;
use super::super::misc_utils::{CParBgPolicyEnv, sift_scope_xs, xs_on};
use super::super::scan_storage::CSiftScopeStorage;
use super::super::store_structs::{CManifestRead, CSiftSecInput};
use super::super::structs::CScopeParts;
use super::super::w6_structs::{CScopeOptions, with_refreshes};
use super::{F2ScopeArgs, pg_a, pg_err_a, pg_q, pg_q_p, pg_q0, sift_f2s_phase_visit};

/* ---- Unified Phase Visit Shims ---- */

pub(crate) unsafe fn sift_pg_phase_visit_cow(kind: i32) {
    unsafe { sift_f2s_phase_visit(if kind == 0 { 0 } else { 1 }) };
}
pub(crate) unsafe fn sift_pg_phase_visit_abs(kind: i32) {
    if (1..=28).contains(&kind) {
        unsafe { sift_f2s_phase_visit(2 + (kind - 1) as u32) };
    }
}
pub(crate) unsafe fn sift_pg_phase_visit_cfg(kind: i32) {
    if (1..=4).contains(&kind) {
        unsafe { sift_f2s_phase_visit(30 + (kind - 1) as u32) };
    }
}
pub(crate) unsafe fn sift_pg_phase_visit_lin(kind: i32) {
    if (1..=4).contains(&kind) {
        unsafe { sift_f2s_phase_visit(34 + (kind - 1) as u32) };
    }
}
pub(crate) unsafe fn sift_pg_phase_visit_store(kind: i32) {
    if (1..=9).contains(&kind) {
        unsafe { sift_f2s_phase_visit(38 + (kind - 1) as u32) };
    }
}
pub(crate) unsafe fn sift_pg_phase_visit_v3(kind: i32) {
    if (1..=18).contains(&kind) {
        unsafe { sift_f2s_phase_visit(47 + (kind - 1) as u32) };
    }
}
pub(crate) unsafe fn sift_pg_phase_visit_w4(kind: i32) {
    if (1..=11).contains(&kind) {
        unsafe { sift_f2s_phase_visit(65 + (kind - 1) as u32) };
    }
}
pub(crate) unsafe fn sift_pg_phase_visit_w5a(kind: i32) {
    if (1..=12).contains(&kind) {
        unsafe { sift_f2s_phase_visit(76 + (kind - 1) as u32) };
    }
}
pub(crate) unsafe fn sift_pg_phase_visit_w5b(kind: i32) {
    if (1..=7).contains(&kind) {
        unsafe { sift_f2s_phase_visit(88 + (kind - 1) as u32) };
    }
}
pub(crate) unsafe fn sift_pg_w6a_phase_visit(kind: i32) {
    if (0..7).contains(&kind) {
        unsafe { sift_f2s_phase_visit(95 + kind as u32) };
    }
}
pub(crate) unsafe fn sift_pg_w6b_phase_visit(kind: i32) {
    if (0..14).contains(&kind) {
        unsafe { sift_f2s_phase_visit(102 + kind as u32) };
    }
}

/* ---- Direct Rust Stats / XS / Telemetry Helpers ---- */

pub(crate) unsafe fn sift_pg_chunk_stats_add(kind: u32, val: u64) {
    #[cfg(feature = "testing")]
    unsafe {
        let s = &mut *sift_f2_scope_chunk_stats.as_ptr();
        match kind {
            1 => s.em_spans_reused_early += val as i64,
            2 => s.em_spans_rebuilt += val as i64,
            3 => s.em_cubes_reencoded += val as i64,
            4 => {
                s.reused_bytes_written += val as i64;
                s.clean_payload_bytes_reencoded += val as i64;
            }
            5 => s.cow_spans_reused_early += val as i64,
            6 => s.cow_spans_deduped_late += val as i64,
            7 => s.cow_bytes_written += val as i64,
            8 => s.extent_writes += val as i64,
            9 => s.extent_reuses += val as i64,
            10 => s.extent_payload_written += val as i64,
            11 => s.extent_bytes_written += val as i64,
            12 => s.root_payload_written += val as i64,
            13 => s.packed_temp_bytes = val as i64,
            _ => {}
        }
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = (kind, val);
    }
}

pub(crate) unsafe fn sift_pg_opt_stats_set(dset_bytes: i64, lazy_bytes: i64) {
    #[cfg(feature = "testing")]
    unsafe {
        let s = &mut *crate::f2::cube::opt_stream::sift_f2_scope_opt_stats.as_ptr();
        s.dset_packed_bytes = dset_bytes;
        s.lazy_group_packed_bytes = lazy_bytes;
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = (dset_bytes, lazy_bytes);
    }
}

pub(crate) unsafe fn sift_pg_meta_probe_step() {
    #[cfg(feature = "testing")]
    unsafe {
        *super::super::slot_rt::sift_f2s_meta_probe_steps.as_ptr() += 1;
    }
}

pub(crate) unsafe fn sift_pg_refreshes_inc(kind: i32) {
    with_refreshes(|r| match kind {
        1 => r.prebuilt_flipped += 1,
        2 => r.prebuilt_patched += 1,
        3 => r.prebuilt_rebuilt += 1,
        _ => {}
    });
}

pub(crate) unsafe fn sift_pg_xs_add_gone(rows: u64, grans: u64) {
    if xs_on() {
        let xs = unsafe { &mut *sift_scope_xs.as_ptr() };
        xs.gone_rows += rows;
        xs.gone_grans += grans;
    }
}

pub(crate) unsafe fn sift_pg_w4_xs_fallback(reason: *const c_char) {
    if xs_on() {
        let xs = unsafe { &mut *sift_scope_xs.as_ptr() };
        if xs.fallback.is_null() {
            xs.fallback = reason;
        }
    }
}

pub(crate) unsafe fn sift_pg_w5a_xs_add(kind: i32, v: u64) {
    if kind == 1 && xs_on() {
        unsafe { (*sift_scope_xs.as_ptr()).added_parts += v };
    }
}

pub(crate) unsafe fn sift_pg_w5a_xs_bypass(why: *const c_char) {
    if xs_on() {
        let xs = unsafe { &mut *sift_scope_xs.as_ptr() };
        if xs.bypass.is_null() {
            xs.bypass = why;
        }
    }
}

pub(crate) unsafe fn sift_pg_w5b_xs_mask(kept: u64) {
    if xs_on() {
        let xs = unsafe { &mut *sift_scope_xs.as_ptr() };
        xs.l1_mask_scans += 1;
        xs.l1_mask_granules += kept;
    }
}

pub(crate) unsafe fn sift_pg_w5b_xs_add_added(rows: u64, slabs: u64) {
    if xs_on() {
        let xs = unsafe { &mut *sift_scope_xs.as_ptr() };
        xs.added_rows += rows;
        xs.added_slabs += slabs;
    }
}

pub(crate) unsafe fn sift_pg_replace_xs_fb(
    kind: i32,
    val: u64,
    slug: *const c_char,
    msg: *const c_char,
) {
    if !xs_on() {
        return;
    }
    let xs = unsafe { &mut *sift_scope_xs.as_ptr() };
    match kind {
        0 if xs.fallback.is_null() => {
            xs.fallback = msg;
            let d = unsafe { &mut *(&raw mut xs.delta).cast::<[u64; 16]>() };
            if !slug.is_null() {
                let bytes = unsafe { CStr::from_ptr(slug) }.to_bytes();
                let dst = d.as_mut_ptr().cast::<u8>().wrapping_add(11 * 8);
                let n = bytes.len().min(39);
                unsafe {
                    ptr::copy_nonoverlapping(bytes.as_ptr(), dst, n);
                    *dst.add(n) = 0;
                }
            }
        }
        // SiftDeltaStats u64 indices: 4=updates, 8=peak, 9=partitions
        1 => xs.delta[9] += val,
        2 => xs.delta[4] += val,
        3 => xs.delta[8] = xs.delta[8].max(val),
        _ => {}
    }
}

pub(crate) unsafe fn sift_pg_w5a_note_decoded(part_id: u64, n: u32) {
    #[cfg(feature = "testing")]
    super::super::stats_test::sift_f2_scope_note_decoded(part_id, u64::from(n));
    #[cfg(not(feature = "testing"))]
    {
        let _ = (part_id, n);
    }
}

pub(crate) unsafe fn sift_pg_w5a_note_window(scan: *mut c_void) {
    let _ = unsafe { pg_q_p(1, 20, scan) };
}

pub(crate) unsafe fn sift_pg_w5a_inc_gdir_loads() {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 18;
    a.u[1] = 1;
    let _ = unsafe { pg_q(1, &mut a) };
}

pub(crate) unsafe fn sift_pg_w5a_proj_em_inc(kind: i32) {
    #[cfg(feature = "testing")]
    unsafe {
        let s = &mut *super::test_sql::sift_f2_scope_proj_em_stats.as_ptr();
        match kind {
            1 => s.member_first_skips += 1,
            2 => s.non_member_payload_decodes += 1,
            3 => s.em_post_sparse_cube_reads += 1,
            _ => {}
        }
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = kind;
    }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_pg_scan_pair_fold(pm: *const c_void, begin: bool) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 21;
    a.p[0] = pm.cast_mut();
    a.u[1] = u64::from(begin);
    let _ = unsafe { pg_q(1, &mut a) };
}

pub(crate) unsafe fn sift_pg_w6b_note_stat(kind: i32, a_val: u64, b_val: u64, s: *const c_char) {
    #[cfg(feature = "testing")]
    unsafe {
        use super::super::stats_test::*;
        match kind {
            0 => super::test_sql::sift_rs_f2b_scope_note(s, a_val != 0),
            1 => sift_f2_scope_note_fallback_reason(s),
            2 => sift_f2_scope_note_dirty(a_val as u32 as u64, b_val as u32 as u64),
            3 => sift_f2_scope_note_rebuilt_partitions(a_val),
            4 => sift_f2_scope_note_folded_rows(a_val),
            5 => sift_f2_scope_note_granule_visits(a_val),
            6 => sift_f2_scope_note_par_workers(a_val as i32),
            7 => {
                (*super::test_sql::sift_f2_scope_last_build.as_ptr()).internal_rebuild_reason =
                    ptr::null()
            }
            8 => {
                sift_f2_scope_note_full_build(s);
                let n = if a_val > 0 {
                    a_val
                } else {
                    sift_f2_scope_decoded_partition_count()
                };
                sift_f2_scope_note_rebuilt_partitions(n);
            }
            9 => sift_f2_scope_note_lineage_replay(a_val),
            _ => {}
        }
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = (kind, a_val, b_val, s);
    }
}

pub(crate) unsafe fn sift_pg_w6b_build_stats_ptr() -> *mut c_void {
    #[cfg(feature = "testing")]
    {
        super::test_sql::sift_f2_scope_last_build.as_ptr().cast()
    }
    #[cfg(not(feature = "testing"))]
    {
        ptr::null_mut()
    }
}

/* ---- Pure Rust CRC32C / UTF8 / List / BMS Helpers ---- */

pub(crate) unsafe fn sift_pg_w6b_crc32c_step(
    crc: u32,
    data: *const c_void,
    len: usize,
    init: bool,
    fin: bool,
) -> u32 {
    let mut c = if init { !0u32 } else { crc };
    if len > 0 && !data.is_null() {
        let bytes = unsafe { core::slice::from_raw_parts(data.cast::<u8>(), len) };
        c = sift_abi::hash::crc32c_update(c, bytes);
    }
    if fin { c ^ !0u32 } else { c }
}

pub(crate) unsafe fn sift_pg_utf8_valid(s: *const c_char, len: u32) -> bool {
    if len == 0 {
        return true;
    }
    if s.is_null() {
        return false;
    }
    let bytes = unsafe { core::slice::from_raw_parts(s.cast::<u8>(), len as usize) };
    !bytes.contains(&0) && core::str::from_utf8(bytes).is_ok()
}

pub(crate) unsafe fn sift_pg_list_len(list: *const c_void) -> i32 {
    p_list_len(list as usize as u64) as i32
}

pub(crate) unsafe fn sift_pg_list_nth_int(list: *const c_void, idx: i32) -> i32 {
    p_list_nth_int(list as usize as u64, idx as usize)
}

pub(crate) unsafe fn sift_pg_list_nth_ptr(list: *const c_void, idx: i32) -> *mut c_void {
    p_list_nth(list as usize as u64, idx as usize) as usize as *mut c_void
}

pub(crate) unsafe fn sift_pg_list_has_int(list: *const c_void, val: i32) -> bool {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 0;
    a.p[0] = list.cast_mut();
    a.i[0] = i64::from(val);
    unsafe { pg_q(29, &mut a) != 0 }
}

pub(crate) unsafe fn sift_pg_bms_add_member(
    bms: *mut c_void,
    x: i32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let v = p_bms_add(bms as usize as u64, x)?;
            *out = v as usize as *mut c_void;
            Ok(())
        })
    }
}

/* ---- Fast Non-Throwing Query Leaves ---- */

pub(crate) unsafe fn sift_pg_debug1(msg: *const c_char) {
    let _ = unsafe { pg_q_p(0, 0, msg.cast_mut().cast()) };
}
pub(crate) unsafe fn sift_pg_f24_ext_write_allowed() -> bool {
    unsafe { pg_q0(1, 0) != 0 }
}
pub(crate) unsafe fn sift_pg_w6b_opt_stream_v2_allowed() -> bool {
    unsafe { pg_q0(1, 1) != 0 }
}
pub(crate) unsafe fn sift_pg_temp_file_limit() -> i32 {
    unsafe { pg_q0(1, 2) as i32 }
}
pub(crate) unsafe fn sift_pg_limit_or_refresh_members(val: u64) -> u64 {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.u[1] = val;
    unsafe { pg_q(1, &mut a) }
}
pub(crate) unsafe fn sift_pg_w6b_max_par_maint_workers() -> i32 {
    unsafe { pg_q0(1, 4) as i32 }
}
pub(crate) unsafe fn sift_pg_w6b_limit_granule_rows() -> u64 {
    unsafe { pg_q0(1, 5) }
}
pub(crate) unsafe fn sift_pg_w6b_limit_build_mem_min() -> u64 {
    unsafe { pg_q0(1, 6) }
}
pub(crate) unsafe fn sift_pg_w6b_is_in_parallel_mode() -> bool {
    unsafe { pg_q0(1, 7) != 0 }
}
pub(crate) unsafe fn sift_pg_w6b_is_autovacuum() -> bool {
    unsafe { pg_q0(1, 8) != 0 }
}
pub(crate) unsafe fn sift_pg_frozen_fxid() -> u64 {
    unsafe { pg_q0(1, 9) }
}
pub(crate) unsafe fn sift_pg_read_next_fxid() -> u64 {
    unsafe { pg_q0(1, 10) }
}
pub(crate) unsafe fn sift_pg_w5a_in_xact_xid() -> bool {
    unsafe { pg_q0(1, 11) != 0 }
}
pub(crate) unsafe fn sift_pg_w6a_top_fxid() -> u64 {
    unsafe { pg_q0(1, 12) }
}
pub(crate) unsafe fn sift_pg_w6a_cur_subxid() -> u32 {
    unsafe { pg_q0(1, 13) as u32 }
}
pub(crate) unsafe fn sift_pg_w6b_par_worker_num() -> i32 {
    unsafe { pg_q0(1, 14) as i32 }
}
pub(crate) unsafe fn sift_pg_w6b_current_resowner() -> *mut c_void {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 15;
    unsafe {
        pg_q(1, &mut a);
        a.p[0]
    }
}
pub(crate) unsafe fn sift_pg_w6b_top_xact_mcxt() -> *mut c_void {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 16;
    unsafe {
        pg_q(1, &mut a);
        a.p[0]
    }
}
pub(crate) unsafe fn sift_pg_hold_interrupts(hold: bool) {
    let _ = unsafe { pg_q0(2, u64::from(hold)) };
}
pub(crate) unsafe fn sift_pg_pack_threads(nsub: u32) -> i32 {
    unsafe { pg_q0(3, u64::from(nsub)) as i32 }
}
pub(crate) unsafe fn sift_pg_w6b_par_barrier_event() -> u32 {
    unsafe { pg_q0(4, 0) as u32 }
}
pub(crate) unsafe fn sift_pg_w6a_proc_self(pid_out: *mut i32, procno_out: *mut i32) {
    let mut a = F2ScopeArgs::default();
    unsafe {
        pg_q(7, &mut a);
        *pid_out = a.i[0] as i32;
        *procno_out = a.i[1] as i32;
    }
}
pub(crate) unsafe fn sift_pg_w6a_proc_alive(pid: i32, procno: i32) -> bool {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.i[0] = i64::from(pid);
    a.i[1] = i64::from(procno);
    unsafe { pg_q(7, &mut a) != 0 }
}
pub(crate) unsafe fn sift_pg_w6b_log_refresh_fallback(summary: *mut c_void, reason: *const c_char) {
    let mut a = F2ScopeArgs::default();
    a.p[0] = summary;
    a.p[1] = reason.cast_mut().cast();
    let _ = unsafe { pg_q(8, &mut a) };
}
pub(crate) unsafe fn sift_pg_call_write_stop(f: *const c_void) -> bool {
    unsafe { pg_q_p(9, 0, f.cast_mut()) != 0 }
}
pub(crate) unsafe fn sift_pg_mcxt_switch(cx: *mut c_void) -> *mut c_void {
    let mut a = F2ScopeArgs::default();
    a.p[0] = cx;
    unsafe {
        pg_q(10, &mut a);
        a.p[0]
    }
}
pub(crate) unsafe fn sift_pg_mcxt_allocated(cx: *mut c_void) -> u64 {
    unsafe { pg_q_p(10, 1, cx) }
}
pub(crate) unsafe fn sift_pg_mcxt_of(ptr: *const c_void) -> *mut c_void {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = ptr.cast_mut();
    unsafe {
        pg_q(10, &mut a);
        a.p[0]
    }
}
pub(crate) unsafe fn sift_pg_mcxt_parent(cx: *mut c_void) -> *mut c_void {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.p[0] = cx;
    unsafe {
        pg_q(10, &mut a);
        a.p[0]
    }
}
pub(crate) unsafe fn sift_pg_w6b_mcxt_set_parent(cx: *mut c_void, parent: *mut c_void) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 4;
    a.p[0] = cx;
    a.p[1] = parent;
    let _ = unsafe { pg_q(10, &mut a) };
}
pub(crate) unsafe fn sift_pg_snap_unregister(snap: *mut c_void) {
    let _ = unsafe { pg_q_p(10, 5, snap) };
}
pub(crate) unsafe fn sift_pg_w6b_unreg_snap_owner(snap: *mut c_void, owner: *mut c_void) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 6;
    a.p[0] = snap;
    a.p[1] = owner;
    let _ = unsafe { pg_q(10, &mut a) };
}
pub(crate) unsafe fn sift_pg_w5a_snap_is_mvcc(snap: *mut c_void) -> bool {
    unsafe { pg_q_p(10, 7, snap) != 0 }
}
pub(crate) unsafe fn sift_pg_w5b_snap_fields(
    snap: *mut c_void,
    xmin: *mut u32,
    xmax: *mut u32,
    curcid: *mut u32,
    xcnt: *mut u32,
    subxcnt: *mut i32,
    subovf: *mut bool,
    xip: *mut *const u32,
    subxip: *mut *const u32,
) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 8;
    a.p[0] = snap;
    unsafe {
        pg_q(10, &mut a);
        *xmin = a.u[1] as u32;
        *xmax = a.u[2] as u32;
        *curcid = a.u[3] as u32;
        *xcnt = a.u[4] as u32;
        *subovf = a.u[5] != 0;
        *subxcnt = a.i[0] as i32;
        *xip = a.p[1].cast();
        *subxip = a.p[2].cast();
    }
}
pub(crate) unsafe fn sift_pg_w5a_batch_room(p: *mut CScopeParts, base_room: usize) -> usize {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 9;
    a.p[0] = p.cast();
    a.u[1] = base_room as u64;
    unsafe { pg_q(10, &mut a) as usize }
}
pub(crate) unsafe fn sift_pg_w5a_rowbuf_reparent(
    rb: *mut super::super::cfg_structs::CRowBuf,
    cx: *mut c_void,
) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 10;
    a.p[0] = rb.cast();
    a.p[1] = cx;
    let _ = unsafe { pg_q(10, &mut a) };
}
pub(crate) unsafe fn sift_pg_dsa_get_addr(dsa: *mut c_void, dp: u64) -> *mut c_void {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 11;
    a.p[0] = dsa;
    a.u[1] = dp;
    unsafe {
        pg_q(10, &mut a);
        a.p[0]
    }
}

/* ---- Relation / Meta / Store / Part Non-Throwing Queries ---- */

pub(crate) unsafe fn sift_pg_rel_is_index(rel: *mut c_void) -> bool {
    unsafe { pg_q_p(20, 0, rel) != 0 }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_pg_rel_name(rel: *mut c_void) -> *const c_char {
    unsafe { pg_q_p(20, 1, rel) as usize as *const c_char }
}
pub(crate) unsafe fn sift_pg_rel_nblocks(rel: *mut c_void) -> u32 {
    unsafe { pg_q_p(20, 2, rel) as u32 }
}
pub(crate) unsafe fn sift_pg_rel_oid(rel: *mut c_void) -> u32 {
    unsafe { pg_q_p(20, 3, rel) as u32 }
}
pub(crate) unsafe fn sift_pg_w6b_rel_uses_local_bufs(rel: *mut c_void) -> bool {
    unsafe { pg_q_p(20, 4, rel) != 0 }
}
pub(crate) unsafe fn sift_pg_w5b_rel_is_scope_am(rel: *mut c_void) -> bool {
    unsafe { pg_q_p(20, 5, rel) != 0 }
}
pub(crate) unsafe fn sift_pg_w6a_rel_is_tbl_am(rel: *mut c_void) -> bool {
    unsafe { pg_q_p(20, 6, rel) != 0 }
}
pub(crate) unsafe fn sift_pg_rel_locator_copy(rel: *mut c_void, loc_out: *mut CRelFileLocator) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 8;
    a.p[0] = rel;
    a.p[1] = loc_out.cast();
    let _ = unsafe { pg_q(20, &mut a) };
}
pub(crate) unsafe fn sift_pg_rel_locator(rel: *mut c_void) -> CRelFileLocator {
    let mut loc: CRelFileLocator = unsafe { core::mem::zeroed() };
    unsafe { sift_pg_rel_locator_copy(rel, &mut loc) };
    loc
}
pub(crate) unsafe fn sift_pg_index_ready_ok(rel: *mut c_void) -> bool {
    unsafe { pg_q_p(20, 9, rel) != 0 }
}
pub(crate) unsafe fn sift_pg_bulk_run_eligible(rel: *mut c_void) -> bool {
    unsafe { pg_q_p(20, 10, rel) != 0 }
}
pub(crate) unsafe fn sift_pg_w5b_scope_ops_readable(rel: *mut c_void) -> bool {
    unsafe { pg_q_p(20, 11, rel) != 0 }
}
pub(crate) unsafe fn sift_pg_w5b_scope_stamp_key_of(rel: *mut c_void, ord: i32) -> bool {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 12;
    a.p[0] = rel;
    a.i[0] = i64::from(ord);
    unsafe { pg_q(20, &mut a) != 0 }
}
pub(crate) unsafe fn sift_pg_scope_spec_at(rel: *mut c_void, ord: i32) -> *const CScopeSpec {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 13;
    a.p[0] = rel;
    a.i[0] = i64::from(ord);
    unsafe {
        pg_q(20, &mut a);
        a.p[1].cast()
    }
}
pub(crate) unsafe fn sift_pg_w5b_f2_rel_time_info(
    rel: *mut c_void,
    slot_out: *mut i32,
    unit_out: *mut i64,
) -> bool {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 21;
    a.p[0] = rel;
    let ok = unsafe { pg_q(20, &mut a) != 0 };
    if ok {
        unsafe {
            *slot_out = a.i[0] as i32;
            *unit_out = a.i[1];
        }
    }
    ok
}
pub(crate) unsafe fn sift_pg_col_meta_caps(
    rel: *mut c_void,
    is_scope_am: *mut bool,
    minor_out: *mut u16,
    ext_write_ok: *mut bool,
    f25_ok: *mut bool,
) {
    let mut a = F2ScopeArgs::default();
    a.p[0] = rel;
    unsafe {
        pg_q(21, &mut a);
        *is_scope_am = a.u[1] != 0;
        *minor_out = a.u[2] as u16;
        *ext_write_ok = a.u[3] != 0;
        *f25_ok = a.u[4] != 0;
    }
}
pub(crate) unsafe fn sift_pg_syn_page_meta_ok(page: *const c_void) -> bool {
    unsafe { pg_q_p(21, 1, page.cast_mut()) != 0 }
}
pub(crate) unsafe fn sift_pg_page_col_meta(page: *const c_void) -> *const SiftColMetaPageData {
    unsafe { pg_q_p(21, 2, page.cast_mut()) as usize as *const SiftColMetaPageData }
}
pub(crate) unsafe fn sift_pg_col_meta_manifest_version(rel: *mut c_void) -> u64 {
    unsafe { pg_q_p(21, 3, rel) }
}
pub(crate) unsafe fn sift_pg_col_meta_compat_flags(rel: *mut c_void) -> u64 {
    unsafe { pg_q_p(21, 4, rel) }
}
pub(crate) unsafe fn sift_pg_col_meta_high_water(rel: *mut c_void) -> u32 {
    unsafe { pg_q_p(21, 5, rel) as u32 }
}
pub(crate) unsafe fn sift_pg_rel_and_store_meta(
    rel: *mut c_void,
    store: *const c_void,
    loc_out: *mut CRelFileLocator,
    schema_hash_out: *mut u64,
    tbl_schema_hash_out: *mut u32,
    is_table_out: *mut bool,
    ncols_out: *mut i32,
    cols_out: *mut *const CSiftColDef,
) {
    let mut a = F2ScopeArgs::default();
    a.p[0] = rel;
    a.p[1] = store.cast_mut();
    a.p[2] = loc_out.cast();
    unsafe {
        pg_q(22, &mut a);
        *schema_hash_out = a.u[1];
        *tbl_schema_hash_out = a.u[2] as u32;
        *is_table_out = a.u[3] != 0;
        *ncols_out = a.i[0] as i32;
        *cols_out = a.p[3].cast();
    }
}
pub(crate) unsafe fn sift_pg_w5a_store_time_cols(
    store: *const CF2Store,
    tc0: *mut i32,
    tc1: *mut i32,
    time_col_out: *mut i32,
) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.p[0] = store.cast_mut().cast();
    unsafe {
        pg_q(22, &mut a);
        *tc0 = a.i[0] as i32;
        *tc1 = a.i[1] as i32;
        *time_col_out = a.i[2] as i32;
    }
}
pub(crate) unsafe fn sift_pg_w5a_store_f2_rel(store: *const CF2Store, out: *mut c_void) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = store.cast_mut().cast();
    a.p[1] = out;
    let _ = unsafe { pg_q(22, &mut a) };
}
pub(crate) unsafe fn sift_pg_f2_rel_key_info(
    f: *const c_void,
    nkey_out: *mut i32,
    key_col0_out: *mut i32,
) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.p[0] = f.cast_mut();
    unsafe {
        pg_q(22, &mut a);
        *nkey_out = a.i[0] as i32;
        *key_col0_out = a.i[1] as i32;
    }
}
pub(crate) unsafe fn sift_pg_part_header_blk(part: *const c_void) -> u32 {
    unsafe { pg_q_p(23, 0, part.cast_mut()) as u32 }
}
pub(crate) unsafe fn sift_pg_part_set_read_page_if_unset(
    part: *mut c_void,
    rp: *mut c_void,
    mask: u8,
) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.p[0] = part;
    a.p[1] = rp;
    a.u[1] = u64::from(mask);
    let _ = unsafe { pg_q(23, &mut a) };
}

#[allow(unused_imports)]
pub(crate) use super::leaves_a_2::*;
#[allow(unused_imports)]
pub(crate) use super::leaves_a_3::*;
#[allow(unused_imports)]
pub(crate) use super::leaves_a_4::*;
