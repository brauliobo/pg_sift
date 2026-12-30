#[cfg(feature = "testing")]
use crate::f2::cube::opt_stream;
use crate::guard;
use crate::host::{p_bms_add, p_list_nth_int};
use crate::scope::store::abi::with_refreshes;
use crate::scope::store::cfg::structs::{CF2Store, CScopeKeyDecl};
#[cfg(feature = "testing")]
use crate::scope::store::chunk::tree_types::sift_f2_scope_chunk_stats;
use crate::scope::store::pg::reads;
#[cfg(feature = "testing")]
use crate::scope::store::pg::test_sql;
#[cfg(feature = "testing")]
use crate::scope::store::slot_rt;
#[cfg(feature = "testing")]
use crate::scope::store::stats_test;
#[cfg(feature = "testing")]
use crate::scope::store::stats_test::{
    sift_f2_scope_decoded_partition_count, sift_f2_scope_note_dirty,
    sift_f2_scope_note_fallback_reason, sift_f2_scope_note_folded_rows,
    sift_f2_scope_note_full_build, sift_f2_scope_note_granule_visits,
    sift_f2_scope_note_lineage_replay, sift_f2_scope_note_par_workers,
    sift_f2_scope_note_rebuilt_partitions,
};
use crate::scope::store::structs::CScopeParts;
use crate::scope::store::unnamed::{sift_scope_xs, xs_on};
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::ffi::{CRelFileLocator, CSiftColDef};
use sift_abi::hash;
use sift_abi::{HostRel, PgList};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_pg_col::host::types;
/* ---- Direct Rust Stats / XS / Telemetry Helpers ---- */
macro_rules! test_counters {
    ($stats:path: $($(#[$attr:meta])* $name:ident($s:ident $(, $val:ident)?) $update:block)*) => {$(
        $(#[$attr])*
        #[inline]
        pub(crate) fn $name($($val: u64)?) {
            #[cfg(feature = "testing")]
            unsafe {
                let $s = &mut *$stats.as_ptr();
                $update
            }
            $(#[cfg(not(feature = "testing"))]
            let _ = $val;)?
        }
    )*};
}
test_counters! {
    sift_f2_scope_chunk_stats:
    count_member_spans_reused(s, val) { s.em_spans_reused_early += val as i64; }
#[cfg(feature = "testing")]
    count_extent_payload(s, val) { s.extent_payload_written += val as i64; }
#[cfg(feature = "testing")]
    count_extent_bytes(s, val) { s.extent_bytes_written += val as i64; }
#[cfg(feature = "testing")]
    count_root_payload(s, val) { s.root_payload_written += val as i64; }
#[cfg(feature = "testing")]
    set_packed_temp_bytes(s, val) { s.packed_temp_bytes = val as i64; }
    count_member_spans_rebuilt(s, val) { s.em_spans_rebuilt += val as i64; }
    count_member_cubes_reencoded(s, val) { s.em_cubes_reencoded += val as i64; }
    count_reused_payload(s, val) { { s.reused_bytes_written += val as i64; s.clean_payload_bytes_reencoded += val as i64; } }
    count_cow_spans_reused(s, val) { s.cow_spans_reused_early += val as i64; }
    count_cow_spans_deduplicated(s, val) { s.cow_spans_deduped_late += val as i64; }
    count_cow_bytes(s, val) { s.cow_bytes_written += val as i64; }
#[cfg(feature = "testing")]
    count_extent_writes(s, val) { s.extent_writes += val as i64; }
#[cfg(feature = "testing")]
    count_extent_reuses(s, val) { s.extent_reuses += val as i64; }
}

pub(crate) fn sift_pg_opt_stats_set(dset_bytes: i64, lazy_bytes: i64) {
    #[cfg(feature = "testing")]
    unsafe {
        let s = &mut *opt_stream::sift_f2_scope_opt_stats.as_ptr();
        s.dset_packed_bytes = dset_bytes;
        s.lazy_group_packed_bytes = lazy_bytes;
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = (dset_bytes, lazy_bytes);
    }
}
pub(crate) fn sift_pg_meta_probe_step() {
    #[cfg(feature = "testing")]
    unsafe {
        *slot_rt::SIFT_F2S_META_PROBE_STEPS.as_ptr() += 1
    };
}
pub(crate) fn count_flipped_refresh() {
    with_refreshes(|r| r.prebuilt_flipped += 1);
}
pub(crate) fn count_patched_refresh() {
    with_refreshes(|r| r.prebuilt_patched += 1);
}
pub(crate) fn count_rebuilt_refresh() {
    with_refreshes(|r| r.prebuilt_rebuilt += 1);
}

pub(crate) fn sift_pg_xs_add_gone(rows: u64, grans: u64) {
    if xs_on() {
        let xs = unsafe { &mut *sift_scope_xs.as_ptr() };
        xs.gone_rows += rows;
        xs.gone_grans += grans;
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_w4_xs_fallback(reason: *const c_char) {
    unsafe {
        if xs_on() {
            let xs = &mut *sift_scope_xs.as_ptr();
            if xs.fallback.is_null() {
                xs.fallback = reason;
            }
        }
    }
}
pub(crate) fn sift_pg_w5a_xs_add(kind: i32, v: u64) {
    if kind == 1 && xs_on() {
        unsafe { (*sift_scope_xs.as_ptr()).added_parts += v };
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_w5a_xs_bypass(why: *const c_char) {
    unsafe {
        if xs_on() {
            let xs = &mut *sift_scope_xs.as_ptr();
            if xs.bypass.is_null() {
                xs.bypass = why;
            }
        }
    }
}
pub(crate) fn sift_pg_w5b_xs_mask(kept: u64) {
    if xs_on() {
        let xs = unsafe { &mut *sift_scope_xs.as_ptr() };
        xs.l1_mask_scans += 1;
        xs.l1_mask_granules += kept;
    }
}
pub(crate) fn sift_pg_w5b_xs_add_added(rows: u64, slabs: u64) {
    if xs_on() {
        let xs = unsafe { &mut *sift_scope_xs.as_ptr() };
        xs.added_rows += rows;
        xs.added_slabs += slabs;
    }
}
pub(crate) unsafe fn record_replace_fallback(slug: *const c_char, msg: *const c_char) {
    if !xs_on() {
        return;
    }
    let xs = unsafe { &mut *sift_scope_xs.as_ptr() };
    if xs.fallback.is_null() {
        xs.fallback = msg;
        let d = unsafe { &mut *(&raw mut xs.delta) };
        if !slug.is_null() {
            let bytes = unsafe { CStr::from_ptr(slug) }.to_bytes();
            let dst = d.as_mut_ptr().cast::<u8>().wrapping_add(11 * 8);
            let n = bytes.len().min(39);
            unsafe {
                sift_pg_base::guard::copy_opt(bytes.as_ptr(), dst, n);
                *dst.add(n) = 0;
            }
        }
    }
}
#[inline]
pub(crate) unsafe fn count_replaced_partitions(val: u64) {
    unsafe {
        if !xs_on() {
            return;
        }
        let xs = &mut *sift_scope_xs.as_ptr();
        xs.delta[9] += val
    }
}
#[inline]
pub(crate) unsafe fn count_replace_updates(val: u64) {
    unsafe {
        if !xs_on() {
            return;
        }
        let xs = &mut *sift_scope_xs.as_ptr();
        xs.delta[4] += val
    }
}
#[inline]
pub(crate) unsafe fn raise_replace_peak(val: u64) {
    unsafe {
        if !xs_on() {
            return;
        }
        let xs = &mut *sift_scope_xs.as_ptr();
        xs.delta[8] = xs.delta[8].max(val)
    }
}

pub(crate) fn sift_pg_w5a_note_decoded(part_id: u64, n: u32) {
    #[cfg(feature = "testing")]
    stats_test::sift_f2_scope_note_decoded(part_id, u64::from(n));
    #[cfg(not(feature = "testing"))]
    {
        let _ = (part_id, n);
    }
}
pub(crate) unsafe fn sift_pg_w5a_note_window(scan: *mut c_void) {
    let _ = unsafe { reads::sift_f2s_pg_f2s_note_window(scan.cast()) };
}
#[cfg(feature = "testing")]
pub(crate) fn sift_pg_w5a_inc_gdir_loads() {
    unsafe { reads::sift_f2s_pg_note_dir_load() }
}
test_counters! {
    test_sql::sift_f2_scope_proj_em_stats:
    count_member_first_skip(s) { s.member_first_skips += 1; }
#[cfg(feature = "testing")]
    count_nonmember_decode(s) { s.non_member_payload_decodes += 1; }
#[cfg(feature = "testing")]
    count_sparse_cube_read(s) { s.em_post_sparse_cube_reads += 1; }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_pg_scan_pair_fold(pm: *const c_void, begin: bool) {
    let _ = unsafe { reads::sift_f2s_pg_f2s_pair_fold(pm.cast_mut().cast(), u64::from(begin)) };
}
macro_rules! test_records {
    ($($name:ident($($arg:ident: $ty:ty),*) $record:block)*) => {$(
        #[inline]
        pub(crate) unsafe fn $name($($arg: $ty),*) {
            #[cfg(feature = "testing")]
            $record
            #[cfg(not(feature = "testing"))]
            let _ = ($($arg,)*);
        }
    )*};
}
test_records! {
    record_scope_build(a_val: u64, s: *const c_char) { unsafe { test_sql::sift_rs_f2b_scope_note(s, a_val != 0) } }
    record_fallback_reason(s: *const c_char) { unsafe { sift_f2_scope_note_fallback_reason(s) } }
    record_dirty_members(a_val: u64, b_val: u64) { sift_f2_scope_note_dirty(a_val as u32 as u64, b_val as u32 as u64) }
    record_rebuilt_partitions(a_val: u64) { sift_f2_scope_note_rebuilt_partitions(a_val) }
    record_folded_rows(a_val: u64) { sift_f2_scope_note_folded_rows(a_val) }
    record_granule_visits(a_val: u64) { sift_f2_scope_note_granule_visits(a_val) }
    record_parallel_workers(a_val: u64) { sift_f2_scope_note_par_workers(a_val as i32) }
    clear_rebuild_reason() { unsafe { (*test_sql::SIFT_F2_SCOPE_LAST_BUILD.as_ptr()).internal_rebuild_reason = ptr::null() } }
    record_full_build(a_val: u64, s: *const c_char) {
        unsafe { sift_f2_scope_note_full_build(s) };
        let n = if a_val > 0 {
            a_val
        } else {
            sift_f2_scope_decoded_partition_count()
        };
        sift_f2_scope_note_rebuilt_partitions(n); }
    record_lineage_replay(a_val: u64) { sift_f2_scope_note_lineage_replay(a_val) }
}

pub(crate) fn sift_pg_w6b_build_stats_ptr() -> *mut sift_abi::HostScopeBuildStats {
    #[cfg(feature = "testing")]
    {
        test_sql::SIFT_F2_SCOPE_LAST_BUILD.as_ptr().cast()
    }
    #[cfg(not(feature = "testing"))]
    {
        ptr::null_mut()
    }
}
/* ---- Pure Rust CRC32C / UTF8 / List / BMS Helpers ---- */
#[inline]
pub(crate) unsafe fn sift_pg_w6b_crc32c_step(
    crc: u32,
    data: *const c_void,
    len: usize,
    init: bool,
    fin: bool,
) -> u32 {
    unsafe {
        let mut c = if init { !0u32 } else { crc };
        if len > 0 && !data.is_null() {
            let bytes = sift_pg_base::guard::opt_slice(data.cast::<u8>(), len);
            c = hash::crc32c_update(c, bytes);
        }
        if fin { c ^ !0u32 } else { c }
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_utf8_valid(s: *const c_char, len: u32) -> bool {
    unsafe {
        if len == 0 {
            return true;
        }
        if s.is_null() {
            return false;
        }
        let bytes = sift_pg_base::guard::opt_slice(s.cast::<u8>(), len as usize);
        !bytes.contains(&0) && core::str::from_utf8(bytes).is_ok()
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_list_len(list: *const PgList) -> i32 => sift_pg_sys::pg_list_len(list.cast()) as i32;
    pub(crate) sift_pg_list_nth_int(list: *const PgList, idx: i32) -> i32 => p_list_nth_int(list.cast_mut().cast(), idx as usize);
    pub(crate) sift_pg_list_nth_ptr(list: *const PgList, idx: i32) -> *mut c_void => sift_pg_sys::pg_list_nth_ptr(list.cast(), idx as usize).unwrap_or(ptr::null_mut());
    pub(crate) sift_pg_list_has_int(list: *const c_void, val: i32) -> bool => sift_pg_base::pg::externs::list_member_int(list.cast(), val);
}
#[inline]
pub(crate) unsafe fn sift_pg_bms_add_member(
    bms: *mut c_void,
    x: i32,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::call_host(|err| {
            guard::run_ffi(err, || {
                let v = p_bms_add(bms.cast(), x)?;
                *out = v as usize as *mut c_void;
                Ok(())
            })
        })
    }
}
/* ---- Fast Non-Throwing Query Leaves ---- */
#[inline]
pub(crate) unsafe fn sift_pg_debug1(msg: *const c_char) {
    unsafe {
        let _ = reads::sift_f2s_pg_debug1(msg.cast_mut().cast());
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_debug2(msg: *const c_char) {
    unsafe {
        let _ = reads::sift_f2s_pg_debug2(msg.cast_mut().cast());
    }
}
pub(crate) fn sift_pg_debug2_enabled() -> bool {
    unsafe { reads::sift_f2s_pg_debug2_enabled() != 0 }
}
#[cfg(feature = "testing")]
pub(crate) fn sift_pg_usage_snap() -> [i64; 7] {
    let mut out = [0i64; 7];
    unsafe { reads::sift_f2s_pg_usage_snap(out.as_mut_ptr()) };
    out
}
pub(crate) fn sift_pg_f24_ext_write_allowed() -> bool {
    unsafe { reads::sift_f2s_pg_f24_ext_write_allowed_f24_ext_write_allowed() != 0 }
}
pub(crate) fn sift_pg_w6b_opt_stream_v2_allowed() -> bool {
    unsafe { reads::sift_f2s_pg_f25_write_allowed() != 0 }
}
pub(crate) unsafe fn sift_pg_temp_file_limit() -> i32 {
    unsafe { crate::cube::abi::pg::temp_file_limit }
}
pub(crate) fn sift_pg_limit_or_refresh_members(val: u64) -> u64 {
    unsafe { reads::sift_f2s_pg_limit_or(val) }
}
pub(crate) fn sift_pg_w6b_max_par_maint_workers() -> i32 {
    unsafe { reads::sift_f2s_pg_w6b_max_par_maint_workers() as i32 }
}
pub(crate) fn sift_pg_w6b_limit_granule_rows() -> u64 {
    unsafe { reads::sift_f2s_pg_w6b_limit_granule_rows() }
}
pub(crate) fn sift_pg_w6b_limit_build_mem_min() -> u64 {
    unsafe { reads::sift_f2s_pg_w6b_limit_build_mem_min() }
}
pub(crate) fn sift_pg_w6b_is_in_parallel_mode() -> bool {
    unsafe { sift_pg_base::pg::externs::IsInParallelMode() }
}
pub(crate) fn sift_pg_w6b_is_autovacuum() -> bool {
    unsafe { reads::sift_f2s_pg_am_auto_vacuum_worker_process() != 0 }
}
pub(crate) fn sift_pg_frozen_fxid() -> u64 {
    unsafe { reads::sift_f2s_pg_frozen_fxid() }
}
pub(crate) fn sift_pg_read_next_fxid() -> u64 {
    unsafe { sift_pg_base::pg::externs::ReadNextFullTransactionId() }
}
pub(crate) fn sift_pg_w5a_in_xact_xid() -> bool {
    unsafe { sift_pg_base::pg::externs::GetTopTransactionIdIfAny() != 0 }
}
pub(crate) fn sift_pg_w6a_top_fxid() -> u64 {
    unsafe {
        let fx = sift_pg_base::pg::externs::GetTopFullTransactionIdIfAny();
        if fx != 0 {
            fx
        } else {
            sift_pg_base::pg::externs::ReadNextFullTransactionId()
        }
    }
}
pub(crate) fn sift_pg_w6a_cur_subxid() -> u32 {
    unsafe { sift_pg_base::pg::externs::GetCurrentSubTransactionId() }
}
pub(crate) fn sift_pg_w6b_par_worker_num() -> i32 {
    unsafe { sift_pg_base::pg::externs::ParallelWorkerNumber }
}
pub(crate) fn sift_pg_w6b_current_resowner() -> *mut c_void {
    unsafe { sift_pg_base::pg::externs::CurrentResourceOwner.cast() }
}
pub(crate) fn sift_pg_w6b_top_xact_mcxt() -> *mut sift_abi::HostMemCtx {
    unsafe { sift_pg_base::pg::externs::TopTransactionContext }
}
pub(crate) fn sift_pg_hold_interrupts(hold: bool) {
    unsafe {
        if hold {
            sift_pg_base::pg::externs::InterruptHoldoffCount += 1;
        } else {
            sift_pg_base::pg::externs::InterruptHoldoffCount -= 1;
        }
    }
}
pub(crate) fn sift_pg_pack_threads(nsub: u32) -> i32 {
    unsafe { reads::sift_f2s_pg_par_pool_usable(u64::from(nsub)) as i32 }
}
pub(crate) fn sift_pg_w6b_par_barrier_event() -> u32 {
    static EV: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
    let e = EV.load(core::sync::atomic::Ordering::Relaxed);
    if e != 0 {
        return e;
    }
    let e = unsafe {
        sift_pg_base::pg::externs::WaitEventExtensionNew(c"SiftScopeParBarrier".as_ptr())
    };
    EV.store(e, core::sync::atomic::Ordering::Relaxed);
    e
}
pub(crate) fn sift_pg_w6a_proc_self(pid_out: &mut i32, procno_out: &mut i32) {
    unsafe {
        *pid_out = sift_pg_base::pg::externs::MyProcPid;
        *procno_out = sift_pg_base::pg::externs::MyProcNumber;
    }
}
pub(crate) fn sift_pg_w6a_proc_alive(pid: i32, procno: i32) -> bool {
    unsafe { reads::sift_f2s_pg_get_pgproc_by_number(i64::from(pid), i64::from(procno)) != 0 }
}
#[inline]
pub(crate) unsafe fn sift_pg_w6b_log_refresh_fallback(summary: *mut c_void, reason: *const c_char) {
    unsafe {
        let _ =
            reads::sift_f2s_pg_w6b_log_refresh_fallback(summary.cast(), reason.cast_mut().cast());
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_call_write_stop(f: *const c_void) -> bool => reads::sift_f2s_pg_call_write_stop(f.cast_mut()) != 0;
}
pub(crate) use sift_pg_base::pg::mcxt::mcxt_switch as sift_pg_mcxt_switch;
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_mcxt_allocated(cx: *mut sift_abi::HostMemCtx) -> u64 => sift_pg_base::pg::mcxt::mcxt_allocated(cx, true) as u64;
    pub(crate) sift_pg_mcxt_of(ptr: *const crate::scope::store::structs::CScopeParts) -> *mut sift_abi::HostMemCtx => sift_pg_base::pg::externs::sift_r3_host_mcxt_chunk_ctx(ptr.cast_mut().cast());
}
#[inline]
pub(crate) unsafe fn sift_pg_mcxt_parent(
    cx: *mut sift_abi::HostMemCtx,
) -> *mut sift_abi::HostMemCtx {
    unsafe {
        let mut a_p0 = core::ptr::null_mut();

        reads::sift_f2s_pg_memory_context_get_parent(cx, &raw mut a_p0);
        a_p0.cast()
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_w6b_mcxt_set_parent(
    cx: *mut sift_abi::HostMemCtx,
    parent: *mut sift_abi::HostMemCtx,
) {
    unsafe {
        sift_pg_base::pg::externs::MemoryContextSetParent(cx, parent);
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_snap_unregister(snap: *mut sift_abi::HostSnap) {
    unsafe {
        sift_pg_base::pg::externs::UnregisterSnapshot(snap);
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_w6b_unreg_snap_owner(
    snap: *mut sift_abi::HostSnap,
    owner: *mut c_void,
) {
    unsafe {
        reads::sift_f2s_pg_unregister_snapshot_from_owner(snap.cast(), owner.cast());
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_w5a_snap_is_mvcc(snap: *mut sift_abi::HostSnap) -> bool {
    unsafe {
        if snap.is_null() {
            return false;
        }
        let layout = sift_pg_sys::pg_layout();

        snap.cast::<u8>()
            .byte_add(layout.snap_type)
            .cast::<i32>()
            .read()
            == sift_pg_base::abi::consts_shared::SNAPSHOT_MVCC
    }
}
pub(crate) unsafe fn sift_pg_w5b_snap_fields(
    snap: *mut sift_abi::HostSnap,
    xmin: &mut u32,
    xmax: &mut u32,
    curcid: &mut u32,
    xcnt: &mut u32,
    subxcnt: &mut i32,
    subovf: &mut bool,
    xip: &mut *const u32,
    subxip: &mut *const u32,
) {
    let layout = sift_pg_sys::pg_layout();
    let base = snap.cast::<u8>();
    unsafe {
        *xmin = sift_pg_sys::pg_snap_xmin(snap.cast());
        *xmax = sift_pg_sys::pg_snap_xmax(snap.cast());
        *curcid = sift_pg_sys::pg_snap_cid(snap.cast());
        *xcnt = base
            .byte_add(layout.snap_xcnt)
            .cast::<u32>()
            .read_unaligned();
        *subxcnt = base
            .byte_add(layout.snap_subxcnt)
            .cast::<i32>()
            .read_unaligned();
        *subovf = base.byte_add(layout.snap_overflow).cast::<bool>().read();
        *xip = base.byte_add(layout.snap_xip).cast::<*const u32>().read();
        *subxip = base
            .byte_add(layout.snap_subxip)
            .cast::<*const u32>()
            .read();
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w5a_batch_room(p: *mut CScopeParts, base_room: usize) -> usize => reads::sift_f2s_pg_mem_used_w5a_batch_room(p.cast(), base_room as u64) as usize;
}
#[inline]
pub(crate) unsafe fn sift_pg_w5a_rowbuf_reparent(
    rb: *mut crate::scope::store::cfg::structs::CRowBuf,
    cx: *mut sift_abi::HostMemCtx,
) {
    unsafe {
        reads::sift_f2s_pg_memory_context_set_parent_w5a_rowbuf_reparent(rb.cast(), cx);
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_dsa_get_addr(dsa: *mut sift_abi::PgDsaArea, dp: u64) -> *mut c_void => sift_pg_base::pg::server::dsa_get_address(dsa, dp);
}
/* ---- Relation / Meta / Store / Part Non-Throwing Queries ---- */
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_rel_is_index(rel: *mut HostRel) -> bool => !sift_pg_sys::pg_relation_index(rel.cast()).is_null();
    #[cfg_attr(not(feature = "testing"), allow(dead_code))] pub(crate) sift_pg_rel_name(rel: *mut HostRel) -> *const c_char => sift_pg_base::pg::externs::sift_r3_host_rel_name(rel);
    pub(crate) sift_pg_rel_nblocks(rel: *mut HostRel) -> u32 => sift_pg_base::pg::server::RelationGetNumberOfBlocksInFork(rel, sift_pg_sys::pg_layout().main_forknum,);
    pub(crate) sift_pg_rel_oid(rel: *mut HostRel) -> u32 => sift_pg_sys::pg_relation_id(rel.cast());
    pub(crate) sift_pg_w6b_rel_uses_local_bufs(rel: *mut HostRel) -> bool => reads::sift_f2s_pg_relation_uses_local_buffers(rel.cast()) != 0;
    pub(crate) sift_pg_w5b_rel_is_scope_am(rel: *mut HostRel) -> bool => reads::sift_f2s_pg_w5b_rel_is_scope_am(rel.cast()) != 0;
    pub(crate) sift_pg_w6a_rel_is_tbl_am(rel: *mut HostRel) -> bool => reads::sift_f2s_pg_w6a_rel_is_tbl_am(rel.cast()) != 0;
}
pub(crate) unsafe fn sift_pg_rel_locator_copy(rel: *mut HostRel, loc_out: *mut CRelFileLocator) {
    let layout = sift_pg_sys::pg_layout();
    let base = rel.cast::<u8>();
    unsafe {
        let rd = |off| base.byte_add(off).cast::<u32>().read_unaligned();
        (*loc_out).spc_oid = rd(layout.relation_spc);
        (*loc_out).db_oid = rd(layout.relation_db);
        (*loc_out).rel_number = rd(layout.relation_number);
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_rel_locator(rel: *mut HostRel) -> CRelFileLocator {
    unsafe {
        let mut loc = CRelFileLocator::default();
        sift_pg_rel_locator_copy(rel, &mut loc);
        loc
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_index_ready_ok(rel: *mut HostRel) -> bool => reads::sift_f2s_pg_index_ready_index_ready_ok(rel.cast()) != 0;
    pub(crate) sift_pg_bulk_run_eligible(rel: *mut HostRel) -> bool => reads::sift_f2s_pg_bulk_run_eligible(rel.cast()) != 0;
    pub(crate) sift_pg_w5b_scope_ops_readable(rel: *mut HostRel) -> bool => reads::sift_f2s_pg_readable(rel.cast()) != 0;
    pub(crate) sift_pg_w5b_scope_stamp_key_of(rel: *mut HostRel, ord: i32) -> bool => reads::sift_f2s_pg_scope_stamp_key_of(i64::from(ord), rel.cast()) != 0;
}
#[inline]
pub(crate) unsafe fn sift_pg_scope_spec_at(rel: *mut HostRel, ord: i32) -> *const CScopeKeyDecl {
    unsafe {
        let mut a_p1 = core::ptr::null_mut();

        reads::sift_f2s_pg_scope_specs_scope_spec_at(i64::from(ord), rel.cast(), &raw mut a_p1);
        a_p1.cast()
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_w5b_f2_rel_time_info(
    rel: *mut HostRel,
    slot_out: &mut i32,
    unit_out: &mut i64,
) -> bool {
    {
        let mut a_i0: i64 = 0;
        let mut a_i1: i64 = 0;
        let ok = unsafe {
            reads::sift_f2s_pg_w5b_f2_rel_time_info(rel.cast(), &raw mut a_i0, &raw mut a_i1) != 0
        };
        if ok {
            *slot_out = a_i0 as i32;
            *unit_out = a_i1;
        }
        ok
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_col_meta_caps(rel: *mut HostRel, is_scope_am: &mut bool, minor_out: &mut u16, ext_write_ok: &mut bool, f25_ok: &mut bool) -> () => reads::sift_f2s_pg_meta_resolve_minor(rel, is_scope_am, minor_out, ext_write_ok, f25_ok);
    pub(crate) sift_pg_syn_page_meta_ok(page: *const c_void) -> bool => reads::sift_f2s_pg_f24_ext_write_allowed_syn_page_meta_ok(page.cast_mut().cast()) != 0;
}
#[inline]
pub(crate) unsafe fn sift_pg_page_col_meta(page: *const c_void) -> *const SiftColMetaPageData {
    unsafe {
        ({
            let mut result_p1 = core::ptr::null_mut();
            reads::sift_f2s_pg_col_meta(page.cast_mut().cast(), &raw mut result_p1)
        }) as usize as *const SiftColMetaPageData
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_col_meta_manifest_version(rel: *mut HostRel) -> u64 => reads::sift_f2s_pg_col_meta_read_col_meta_manifest_version(rel.cast());
    pub(crate) sift_pg_col_meta_compat_flags(rel: *mut HostRel) -> u64 => reads::sift_f2s_pg_col_meta_read_col_meta_compat_flags(rel.cast());
    pub(crate) sift_pg_col_meta_high_water(rel: *mut HostRel) -> u32 => reads::sift_f2s_pg_col_meta_read_col_meta_high_water(rel.cast()) as u32;
}
pub(crate) unsafe fn sift_pg_rel_and_store_meta(
    rel: *mut HostRel,
    store: *const c_void,
    loc_out: *mut CRelFileLocator,
    schema_hash_out: &mut u64,
    tbl_schema_hash_out: &mut u32,
    is_table_out: &mut bool,
    ncols_out: &mut i32,
    cols_out: &mut *const CSiftColDef,
) {
    let mut a_i0: i64 = 0;
    let mut a_p3 = core::ptr::null_mut();
    let mut a_u1: u64 = 0;
    let mut a_u2: u64 = 0;
    let mut a_u3: u64 = 0;
    unsafe {
        reads::sift_f2s_pg_rel_and_store_meta(
            rel.cast(),
            store.cast_mut().cast(),
            loc_out.cast(),
            &raw mut a_i0,
            &raw mut a_p3,
            &raw mut a_u1,
            &raw mut a_u2,
            &raw mut a_u3,
        );
        *schema_hash_out = a_u1;
        *tbl_schema_hash_out = a_u2 as u32;
        *is_table_out = a_u3 != 0;
        *ncols_out = a_i0 as i32;
        *cols_out = a_p3.cast();
    }
}
pub(crate) unsafe fn sift_pg_w5a_store_time_cols(
    store: *const CF2Store,
    tc0: &mut i32,
    tc1: &mut i32,
    time_col_out: &mut i32,
) {
    let mut a_i0: i64 = 0;
    let mut a_i1: i64 = 0;
    let mut a_i2: i64 = 0;
    let mut a_p0 = core::ptr::null_mut();
    unsafe {
        reads::sift_f2s_pg_w5a_store_time_cols(
            store.cast_mut().cast(),
            &raw mut a_i0,
            &raw mut a_i1,
            &raw mut a_i2,
            &raw mut a_p0,
        );
        *tc0 = a_i0 as i32;
        *tc1 = a_i1 as i32;
        *time_col_out = a_i2 as i32;
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_w5a_store_f2_rel(store: *const CF2Store, out: *mut c_void) {
    unsafe {
        reads::sift_f2s_pg_f2_store_rel(store.cast_mut().cast(), out.cast());
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_f2_rel_key_info(
    f: *const c_void,
    nkey_out: &mut i32,
    key_col0_out: &mut i32,
) {
    unsafe {
        let mut a_i0: i64 = 0;
        let mut a_i1: i64 = 0;

        reads::sift_f2s_pg_f2_rel_key_info(f.cast_mut().cast(), &raw mut a_i0, &raw mut a_i1);
        *nkey_out = a_i0 as i32;
        *key_col0_out = a_i1 as i32;
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_part_header_blk(part: *const types::CSiftPart) -> u32 => (*part).header_blk;
}
#[inline]
pub(crate) unsafe fn sift_pg_part_set_read_page_if_unset(
    part: *mut types::CSiftPart,
    rp: *mut c_void,
    mask: u8,
) {
    unsafe {
        let mut a_p2 = core::ptr::null_mut();
        let mut a_u2: u64 = 0;
        let _ = reads::sift_f2s_pg_part_set_read_page_part_set_read_page_if_unset(
            part,
            rp.cast(),
            u64::from(mask),
            &raw mut a_p2,
            &raw mut a_u2,
        );
    }
}
pub(crate) use crate::scope::store::pg::memory_context::*;
pub(crate) use crate::scope::store::pg::reference_header::*;
pub(crate) use crate::scope::store::pg::store_metadata::*;
