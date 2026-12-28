use core::ffi::{c_char, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::handles::{
    OpExpr, SegGOrdHead, SiftAggStarRun, SiftColPred, SiftColSegment, SiftColValue,
    SiftMetaPageData,
};
use sift_abi::{SiftErrBuf, SiftStatus};
use std::sync::OnceLock;
#[cfg(feature = "host-pg")]
use {
    sift_abi::{HostMemCtx, HostRel, ffi::CSiftExtent},
    sift_col_am::cluster::SiftClusterZone,
    sift_pg_agg_exec::{
        CSiftVec,
        abi::spec::{CSiftAggExt, CSiftAggSpec, CSiftAggXElem},
        expr_str::CSiftAggCol,
        unnest::plan::CSiftUnEmit,
    },
    sift_pg_base::abi::{
        engine::*,
        sift_types::{CSiftCatalog, SiftColDef},
    },
    sift_pg_col::host::types::*,
    sift_pg_core::sys::common::CFullTransactionId,
};
static HOST: OnceLock<&'static F1Host> = OnceLock::new();
pub fn register_host(table: &'static F1Host) {
    HOST.get_or_init(|| table);
}
#[inline]
fn host() -> &'static F1Host {
    match HOST.get() {
        Some(table) => table,
        None => unreachable!("F1Host is registered at load, before any Format 1 entry point runs"),
    }
}
macro_rules! host_type {
    (c_unsafe, ($($t:ty),*), $r:ty) => { unsafe extern "C" fn($($t),*) -> $r };
    (c_safe, ($($t:ty),*), $r:ty) => { extern "C" fn($($t),*) -> $r };
    (rs_unsafe, ($($t:ty),*), $r:ty) => { unsafe fn($($t),*) -> $r };
    (rs_safe, ($($t:ty),*), $r:ty) => { fn($($t),*) -> $r };
}
macro_rules! host_call {
    (@unsafe [$($abi:tt)*] [$($m:tt)*] $n:ident ($($a:ident: $t:ty),*) $($r:ty)?) => {
        $($m)*
        #[inline]
        pub unsafe $($abi)* fn $n($($a: $t),*) $(-> $r)? {
            unsafe { (host().$n)($($a),*) }
        }
    };
    (@safe [$($abi:tt)*] [$($m:tt)*] $n:ident ($($a:ident: $t:ty),*) $($r:ty)?) => {
        $($m)*
        #[inline]
        pub $($abi)* fn $n($($a: $t),*) $(-> $r)? {
            (host().$n)($($a),*)
        }
    };
    (c_unsafe $($rest:tt)*) => { host_call!(@unsafe [extern "C"] $($rest)*); };
    (rs_unsafe $($rest:tt)*) => { host_call!(@unsafe [] $($rest)*); };
    (c_safe $($rest:tt)*) => { host_call!(@safe [extern "C"] $($rest)*); };
    (rs_safe $($rest:tt)*) => { host_call!(@safe [] $($rest)*); };
}
macro_rules! host_table {
    ($($(#[$m:meta])* $kind:ident fn $n:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)?;)*) => {
        #[derive(Debug)]
        pub struct F1Host {
            $($(#[$m])* pub $n: host_type!($kind, ($($t),*), host_table!(@ret $($r)?)),)*
        }
        $(host_call!($kind [$(#[$m])*] $n ($($a: $t),*) $($r)?);)*
    };
    (@ret) => { () };
    (@ret $r:ty) => { $r };
}
host_table! {
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_agg_class(typid: u32) -> i32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_scope_key_code(typid: u32, km: *mut CSiftKeyMap, d: usize) -> i64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_scope_key_datum(typid: u32, km: *mut CSiftKeyMap, code: i64) -> usize;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_agg_spec_cubeable(spec: *const CSiftAggSpec, sketches: bool, paths: bool, sets: bool) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_agg_bq_text(bq: *const sift_abi::handles::SiftAggBq, next: *mut i32, attno: *mut i16) -> *const sift_abi::handles::SiftTextQual;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_unnest_count_bits(bits: *const u64, lo: u32, hi: u32) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_un_month_column(em: *mut CSiftUnEmit, i: i32, src: *const CSiftVec, n: i32, mask: *const u64, cx: *mut sift_abi::HostMemCtx) -> CSiftVec;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_agg_unnest_path_recheck_rows(held: *mut u64, nrows: u32, values: *const f64, valid: *const u64, offsets: *const u32, bound: f64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_agg_elem_col_vec(e: *const CSiftAggXElem, c: i32, vtype: u32, data: *const u8, valid: *const u64, n: u32, cx: *mut sift_abi::HostMemCtx) -> CSiftVec;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_agg_elem_null_cast_raises(e: *const CSiftAggXElem, c: i32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_agg_elem_leaf_pred(el: *const CSiftAggXElem, eq: *const OpExpr, p: *mut SiftColPred, v: *mut SiftColValue) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_agg_ext_required_elems(x: *const CSiftAggExt, s: i32, calls: *mut bool) -> *mut sift_abi::PgList;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_agg_star_joins_none(star: *const SiftAggStarRun) -> bool;
#[cfg(feature = "host-pg")]
c_safe fn sift_col_key_numeric(scale: i32, key: i64) -> usize;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_agg_spec_vatt_col(spec: *const CSiftAggSpec, attno: i32, typid: u32, scale: i32) -> CSiftAggCol;
rs_unsafe fn sift_agg_refusal_row(i: i32, slug: *mut *const c_char, text: *mut *const c_char, action: *mut *const c_char, limit: *mut bool) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_col_is_scope_journal(rk: *const c_char, conn: *const c_char) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn promote_locked(ops: *const sift_abi::HostMaintOps, index: *mut HostRel, seal_active: bool, propagate: bool) -> i32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_index_quarantined(index: *mut HostRel) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_inputs(index: *mut HostRel, segs: *const CSiftSegEntry, n: i32) -> CSiftMaintInputs;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_mops_of(index: *mut HostRel) -> *const c_void;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_mops_rewrite_ex(ops: *const sift_abi::HostMaintOps, index: *mut HostRel, promoted: *mut i32) -> i32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_agg_json_float_int(ty: u32, f: f64, o: *mut u64) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_index_known_out(index: *mut HostRel) -> bool;
#[cfg(feature = "host-pg")]
c_safe fn sift_keymap_type(typid: u32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_agg_scope_upper_paths(
    scope: *const sift_abi::handles::SiftScopeOps,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut sift_abi::PgGroupPathExtra,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_member_hash_bytes(s: *const c_char, len: u32) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_keymap_column_refusal(typid: u32, collation: u32) -> *const c_char;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_keymap_hold(m: *mut CSiftKeyMap);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_keymap_member_hash(m: *mut CSiftKeyMap, code: i64) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_keymap_release(m: *mut CSiftKeyMap);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_member_hash(typid: u32, d: usize) -> u64;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_unnest_float_int(bits: i32, f: f64, out: *mut i64) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_cache_delete_context(cx: *mut HostMemCtx);
rs_unsafe fn sift_rs_cc_drop(ptr: *mut c_void);
rs_unsafe fn sift_rs_cc_get(p: *const c_void, row: u32, out_key: *mut i64, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_rs_cc_open(blob: *const u8, len: usize, verify: bool, check_nrows: bool, nrows: u32, out_cc: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_safe fn sift_cache_limit_bytes() -> usize;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_register(kind: *const CCacheKind);
#[cfg(feature = "host-pg")]
c_safe fn sift_cache_scan_bytes() -> usize;
#[cfg(feature = "host-pg")]
c_safe fn sift_cache_tick() -> u64;
#[cfg(feature = "host-pg")]
c_safe fn sift_cache_used_in_xact(tick: u64) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_cache_commit(out_ok: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_cache_room(need: usize, out_ok: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_delete_context(cx: *mut sift_abi::HostMemCtx);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_cache_adopt_in(cx: *mut sift_abi::HostMemCtx, parent_in: *mut sift_abi::HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_safe fn sift_subxact_callback(fn_ptr: Option<unsafe extern "C" fn(i32, u32, u32, *mut c_void)>, arg: *mut c_void);
#[cfg(feature = "host-pg")]
c_safe fn sift_xact_callback(fn_ptr: Option<unsafe extern "C" fn(i32, *mut c_void)>, arg: *mut c_void) -> i32;
#[cfg(feature = "host-pg")]
c_safe fn sift_xact_touch();
#[cfg(feature = "host-pg")]
c_unsafe fn sift_catalog() -> *const CSiftCatalog;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_errctx_pop(ctx: *mut CErrCtx);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_errctx_push(ctx: *mut CErrCtx, relid: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_errctx_push_diagnostic(ctx: *mut CErrCtx, relid: u32);
#[cfg(feature = "host-pg")]
c_safe fn sift_extension_any_held() -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_extension_unlock(rel: *mut HostRel);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_check_step(ck: *mut CCheck, segment: u64, step: unsafe extern "C" fn(*mut c_void), arg: *mut c_void, out_ok: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_extension_lock(rel: *mut HostRel, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_adopt(cx: *mut sift_abi::HostMemCtx);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_adopt_in(cx: *mut sift_abi::HostMemCtx, parent: *mut sift_abi::HostMemCtx);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_free(ptr: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_room(need: usize) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_abort(wt: *mut sift_abi::HostWriteTarget);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_horizon_removable(index: *mut sift_abi::HostRel, xid: CFullTransactionId) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_shm_register_before_exit(func: unsafe extern "C" fn(i32, usize), arg: usize);
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_budget_bytes(cls: i32, nparticipants: i32, noperators: i32) -> usize;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_mem_init_sub(t: *mut CMemTracker, name: *const c_char, cx: *mut sift_abi::HostMemCtx, owns_cx: bool, slice_bytes: usize);
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_maint_kb() -> i32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_mem_pressure(t: *mut CMemTracker, exact: bool) -> i32;
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_trim_os();
#[cfg(feature = "host-pg")]
c_unsafe fn sift_mem_used(t: *mut CMemTracker) -> usize;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_meta_resolve_major(rel: *mut HostRel, out_major: *mut u16, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_log_maint(index: *mut HostRel, what: *const c_char, start: i64, docs: i64, bytes: i64);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_warn_due(index: *mut sift_abi::HostRel, kind: i32) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_sr_get(sr_ptr: *mut CStreamReader, off: u64, len: usize, scratch: *mut sift_abi::HostMemCtx, out_ptr: *mut *const c_void, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_sr_init(sr_ptr: *mut CStreamReader, index: *mut HostRel, extents: *const CSiftExtent, nextents: i32, gen_id: u64, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_sr_read_ranges(sr: *const CStreamReader, r: *const CSrRange, n: i32, out_reads: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sr_point(sr: *mut CStreamReader);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sr_release(sr_ptr: *mut CStreamReader);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sr_unlock(sr: *mut CStreamReader);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_col_marks_note(index: *mut sift_abi::HostRel, loggen: u64, instr: u64);
#[cfg(feature = "host-pg")]
rs_safe fn sift_col_marks_take() -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cwbuf_decoded_note(index: *mut HostRel, gen_id: u64, rows: u64);
#[cfg(feature = "host-pg")]
rs_safe fn sift_reads_pending(index: u32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_scans_paid(index: *mut HostRel, meta: *const SiftMetaPageData) -> u64;
#[cfg(feature = "host-pg")]
c_safe fn sift_wait_event(w: u32) -> u32;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_srun_add(s: *mut CSortRunSet, recs: *const c_void, n: u64, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_srun_cur_chunk(c: *mut CSortRunCur, out_n: *mut u32, out_rec: *mut *const c_void, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_srun_cur_init(c: *mut CSortRunCur, run: *const CSortRun, recsz: u32, cxt: *mut sift_abi::HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_srun_cur_peek(c: *mut CSortRunCur, out_rec: *mut *const c_void, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_srun_range(s: *const CSortRunSet, lo: u64, hi: u64, out: *mut *mut c_void, n: *mut u32, cap: *mut u32, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_srun_cur_seek(c: *mut CSortRunCur, run: *const CSortRun, lo: u64);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_srun_init(s: *mut CSortRunSet, cxt: *mut sift_abi::HostMemCtx, recsz: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_srun_reset(s: *mut CSortRunSet);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_store_block_extents(set: *const c_void, out_n: *mut i32, out_ext: *mut *mut CSiftExtent, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_store_immutable_extents(index: *mut HostRel, s: *const CSegEntry, out_nextents: *mut i32, out_ext: *mut *mut CSiftExtent, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_store_orphans(index: *mut HostRel, seen: *mut *mut c_void, out_bms: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_store_segment_blocks_since(index: *mut HostRel, snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot, before: *const c_void, out_bms: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_sw_finish(sw_ptr: *mut CStreamWriter, out_nextents: *mut i32, out_ext: *mut *mut CSiftExtent, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_sw_write(sw_ptr: *mut CStreamWriter, data: *const u8, len: usize, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_dsm_unmap(name: *const c_char, size: usize);
#[cfg(feature = "host-pg")]
c_safe fn sift_dsm_why() -> *const c_char;
#[cfg(feature = "host-pg")]
c_safe fn sift_api_shrink_blocked_by(shrink_blocked: u16) -> *const c_char;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_inspect_set_busy(space: *mut CApiSpace, busy: bool);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_vis_begin(v: *mut CSiftVis, heap: *mut HostRel, snapshot: *mut sift_abi::HostSnap, index: *mut HostRel, dir_version: u32, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_vis_blocks_allvisible(v: *mut CSiftVis, blocks: *const u32, n: u32, bits: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_vis_range_allvisible(v: *mut CSiftVis, lo: u32, hi: u32, out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_unlock(index: *mut HostRel);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_maint_standby_info(lag_bytes: *mut u64, replay_floor: *mut u64) -> bool;
#[cfg(feature = "host-pg")]
rs_safe fn sift_pacer_note_lock_yield(rel: u32);
#[cfg(feature = "host-pg")]
c_safe fn sift_vacuum_rewrite_cap() -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_col_leaf_clustering(za: *mut SiftClusterZone, n: i64, nbad: i64, width: f64, o: *mut SiftLeafClust);
#[cfg(feature = "host-pg")]
c_safe fn sift_cdict_cache_budget() -> usize;
#[cfg(feature = "host-pg")]
c_safe fn sift_cdict_parsed_bytes(nbytes: usize, n: u32) -> usize;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cdict_retire(index: *const sift_abi::HostRel, snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_bisect(seg: *const sift_abi::handles::SiftColSegment, col: core::ffi::c_int) -> *mut sift_abi::handles::SiftCBisect;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_bisect_find(seg: *const sift_abi::handles::SiftColSegment, col: core::ffi::c_int) -> *mut sift_abi::handles::SiftCBisect;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_bisect_slots(seg: *const sift_abi::handles::SiftColSegment, col: core::ffi::c_int, n: u32) -> *mut sift_abi::handles::SiftCBisectSlots;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_dict_asked(seg: *const SiftColSegment, col: i32) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_dict_heavy(seg: *const SiftColSegment, col: i32, spent: u64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_dict_nokeep(seg: *const SiftColSegment, col: i32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_dict_peek(seg: *const sift_abi::handles::SiftColSegment, col: i32) -> *mut sift_abi::handles::SiftCDict;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_dict_spent(seg: *const SiftColSegment, col: i32, add: u64) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_gordh_find(seg: *const SiftColSegment, col: i32) -> *mut SegGOrdHead;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_gordh_grew(seg: *const SiftColSegment, col: i32, bytes: usize);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_gordh_keep(seg: *const SiftColSegment, col: i32, cx: *mut HostMemCtx, h: *mut SegGOrdHead);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_head_find(index: *const sift_abi::HostRel, entry: *const sift_abi::handles::SiftSegEntry, h: *const sift_abi::handles::SiftSegHeaderData, mcxt: *mut sift_abi::HostMemCtx) -> *const sift_abi::handles::SegHead;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_head_keep(index: *const sift_abi::HostRel, entry: *const sift_abi::handles::SiftSegEntry, cx: *mut sift_abi::HostMemCtx, hd: *mut sift_abi::handles::SegHead, mcxt: *mut sift_abi::HostMemCtx);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_cseg_lens_find(seg: *const sift_pg_col::host::types::SiftColSegmentC, unit: u32, col: i32, arena: *mut HostMemCtx) -> *const c_void;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_cseg_lens_keep(seg: *const sift_pg_col::host::types::SiftColSegmentC, unit: u32, col: i32, n: u32, counts: *const u32, nelems: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_pts_find(seg: *const sift_abi::handles::SiftColSegment) -> *mut sift_abi::handles::SegPts;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_pts_keep(seg: *const sift_abi::handles::SiftColSegment, cx: *mut sift_abi::HostMemCtx, p: *mut sift_abi::handles::SegPts);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_sets_find(seg: *const SiftColSegment, col: i32) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_sets_keep(seg: *const SiftColSegment, col: i32, cx: *mut HostMemCtx, sets: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_zones_find(seg: *const sift_abi::handles::SiftColSegment, col: core::ffi::c_int) -> *mut sift_abi::handles::ZoneArrays;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cseg_zones_keep(seg: *const sift_abi::handles::SiftColSegment, col: core::ffi::c_int, cx: *mut sift_abi::HostMemCtx, z: *mut sift_abi::handles::ZoneArrays);
#[cfg(feature = "host-pg")]
#[cfg(feature = "testing")]
rs_safe fn sift_stream_dict_count(delta: i32);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_col_shred_leaf(a: *const SiftColShredAdapter, attno: i32, i: i32, def: *mut SiftColDef);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_col_def_typid(desc: *const sift_abi::PgTupleDesc, def: *const SiftColDef) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_col_int_datum(typid: u32, d: usize, out: *mut i64) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_col_leaf_store(typid: u32, store: *mut i32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_col_numeric_scale(att: *const core::ffi::c_void, scale: *mut u8) -> bool;
#[cfg(feature = "host-pg")]
c_safe fn sift_col_type_of_oid(typid: u32) -> u8;
}
