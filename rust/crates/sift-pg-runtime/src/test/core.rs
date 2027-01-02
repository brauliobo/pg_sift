//! Test-only core PG leaf ops, SQL test entrypoints, and test AM handler ported from `postgres/test/core.c`.

use crate::crt::test::{
    TestMemory, TestRoot, sift_rs_core_test_am_build, sift_rs_core_test_am_buildempty, sift_rs_core_test_cb,
    sift_rs_core_test_dispatch, sift_rs_core_test_guc_assign, sift_rs_core_test_guc_check, sift_rs_core_test_worker,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use sift_abi::SiftErrBuf;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{ACCESS_SHARE_LOCK, EXCLUSIVE_LOCK, NO_LOCK, ROW_EXCLUSIVE_LOCK};
use sift_pg_base::cstr::cstr_bytes;
use sift_pg_base::pg::sql_call::IntoDatum;
use sift_pg_base::pg::{PgError, SqlCall, guard, pg_entry, pg_try_call};
use sift_pg_sys::pg as pg_sys;
use std::sync::Mutex;

const SIFT_CACHE_MAX_KINDS: u32 = 8;
const SIFT_PAR_BUDGET_MIN_SLICE: u64 = 1 << 20;
const SIFT_FMT_EMPTY: u32 = 0;
const SIFT_ROLE_VISIT: i32 = 1;
const DEPENDENCY_NORMAL: c_int = b'n' as c_int;
const RELATION_RELATION_ID: u32 = 1259;
const NAMESPACE_RELATION_ID: u32 = 2615;
const RELOID_SYSCACHE: c_int = 55;
const PR_SET_THP_DISABLE: c_int = 41;
const GUC_NOT_IN_SAMPLE: c_int = 0x0008;
const LOG_SERVER_ONLY: c_int = 16;

#[unsafe(no_mangle)]
pub static sift_test_tail_wait_gate: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_ring_test_start: AtomicU32 = AtomicU32::new(0);
#[unsafe(no_mangle)]
pub static sift_backend_visits: [AtomicU64; 4096] = [const { AtomicU64::new(0) }; 4096];
#[unsafe(no_mangle)]
pub static sift_lease_block0_x_locks: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

static CRASH_POINT_SETTING: AtomicPtr<c_char> = AtomicPtr::new(ptr::null_mut());
static CT_MEM_CHECK: AtomicBool = AtomicBool::new(true);
static CT_MEM_KINDS: AtomicBool = AtomicBool::new(false);
static CT_MEM_TRACE: AtomicBool = AtomicBool::new(false);
static CT_MEM_BUDGET_SCALE: AtomicU64 = AtomicU64::new(1.0f64.to_bits());
static LEAK_SINK: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

static RSS_RUNNING: AtomicBool = AtomicBool::new(false);
static RSS_PEAK_KB: AtomicI64 = AtomicI64::new(0);
static RSS_THREAD: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

unsafe extern "C" {
    fn prctl(option: c_int, arg2: usize, arg3: usize, arg4: usize, arg5: usize) -> c_int;
    static mut sift_test_bitmap_no_visible: bool;
    static mut sift_test_load_reap_late: bool;
    static mut sift_test_create_format1: bool;
    static mut sift_test_headered_strings: bool;
    static mut sift_test_quiet_build_notice: bool;
    static mut sift_test_lookup_reverse_dims: bool;
    static mut sift_test_no_supersede: bool;
    static mut sift_test_tombs_at_once: bool;
    static mut sift_test_no_log_reap: bool;
    static mut sift_test_no_log_hide: bool;
    static mut sift_test_no_heapfree: bool;
    static mut sift_test_hf_ignore_tombs: bool;
    static mut sift_test_hf_ignore_stamp: bool;
    static mut sift_test_supersede_scan: bool;
    static mut sift_test_no_track: bool;
    static mut sift_test_wbuf_narrow: bool;
    static mut sift_test_no_roots: bool;
    static mut sift_test_no_chain_root: bool;
    static mut sift_test_progress_off: bool;
    static mut sift_test_check_gate: bool;
    static mut sift_test_alter_gate: bool;
    static mut sift_test_step_gate: bool;
    static mut sift_test_repair_gate: bool;
    static mut sift_test_count_gate: bool;
    static mut sift_test_cleanup_gate: bool;
    static mut sift_test_stay_gate: bool;
    static mut sift_test_shrink_gate: bool;
    static mut sift_test_merge_gate: bool;
    static mut sift_test_worker_gate: bool;
    static mut sift_test_release_gate: bool;
    static mut sift_test_export_gate: bool;
    static mut sift_test_drop_gate: bool;
    static mut sift_test_build_gate: bool;
    static mut sift_test_par_gate: bool;
    static mut sift_test_rebuild_gate: bool;
    static mut sift_test_intern_gate: bool;
    static mut sift_test_ahead_cold: bool;
    static mut sift_test_space_error: bool;
    static mut sift_test_scope_fail_cold_contrib: bool;
    static mut sift_test_absorb_live_row: bool;
    static mut sift_test_scope_force_dense: bool;
    static mut sift_test_no_heap_positions: bool;
    static mut sift_test_run_gap: bool;
    static mut sift_test_crash_chain: bool;
    static mut sift_test_crash_worker: bool;
    static mut sift_test_cut_with_standby: bool;
    static mut sift_test_col_btree_gate_open: bool;
    static mut sift_cache_stress: bool;
    static mut sift_grouped_min_df: c_int;
    static mut sift_test_segfmt: c_int;
    static mut sift_prefix_gather_kb: c_int;
    static mut sift_test_rank_mode: c_int;
    static mut sift_docdir_min_sb: c_int;
    static mut sift_test_run_docs: c_int;
    static mut sift_test_compact_parallel_workers: c_int;
    static mut sift_test_par_workers: c_int;
    static mut sift_test_range_pieces: c_int;
    static mut sift_test_build_worker_postings: c_int;
    static mut sift_test_range_bytes: c_int;
    static mut sift_test_bitmap_bulk_rows: c_int;
    static mut sift_test_load_publish: c_int;
    static mut sift_test_load_unit_bytes: c_int;
    static mut sift_test_load_segment_kb: c_int;
    static mut sift_test_vacuum_batch_bytes: c_int;
    static mut sift_test_fanin: c_int;
    static mut sift_test_segment_postings: c_int;
    static mut sift_test_vis_pause: c_int;
    static mut sift_test_clog_horizon: c_int;
    static mut sift_test_mutant: c_int;
    static mut sift_test_bulkdelete_gate: c_int;
    static mut sift_test_vis_jitter_us: c_int;
    static mut sift_test_blob_max: c_int;
    static mut sift_test_dict_max: c_int;
    static mut sift_test_pool_blocks: c_int;
    static mut sift_test_page_text: c_int;
    static mut sift_test_fail_merge: c_int;
    static mut sift_test_fail_who: c_int;
    static mut sift_test_progress_gate: c_int;
    static mut sift_test_worker_lease_ms: c_int;
    static mut sift_test_space_crash: c_int;
    static mut sift_test_phase_gate: c_int;
    static mut sift_test_dead_windows: c_int;
    static mut sift_test_build_peak: c_int;
    static mut sift_test_esc_buckets: c_int;
    static mut sift_test_fail_contrib_level: c_int;
    static mut sift_test_preagg_cancel_runs: c_int;
    static mut sift_test_fail_relink_rewrite: c_int;
    static mut sift_test_fail_pages: c_int;
    static mut sift_test_disk_blocks: c_int;
    static mut sift_test_merge_max_kb: c_int;
    static mut sift_test_room_segments: c_int;
    static mut sift_test_crash_dir: c_int;
    static mut sift_test_crash_kind: c_int;
    static mut sift_test_crash_clear: c_int;
    static mut sift_test_dir_flat_max: c_int;
    static mut sift_test_dir_leaf_max: c_int;
    static mut sift_test_dir_root_max: c_int;
    static mut sift_test_max_extents: c_int;
    static mut sift_test_col_build_btree: c_int;
    static mut sift_test_col_build_source_used: c_int;
    static mut sift_test_col_build_spill_said: c_int;
    static mut sift_test_col_choose_mutant: c_int;
    static mut sift_test_col_btree_entries: c_int;
    static mut sift_test_col_btree_visible: c_int;
    static mut sift_test_col_btree_blocks: c_int;
    static mut sift_test_col_pick_cache_blocks: c_int;
    static mut sift_test_col_pick_entries: c_int;
    static mut sift_test_col_pick_blocks: c_int;
    static mut sift_test_col_pick_reads: c_int;
    static mut sift_test_col_pick_random: c_int;
    static mut sift_test_col_pick_spool_bytes: c_int;
    static mut sift_test_col_pick_walk_bytes: c_int;
    static mut sift_test_col_pick_random_us: c_int;
    static mut sift_test_col_pick_seq_us: c_int;
    static mut sift_test_dir_updates: c_int;
    static mut sift_test_clears: c_int;
    static mut sift_test_sr_demand: u64;
    static mut sift_test_sr_ahead: u64;
    static mut sift_test_overlay_cancel: c_int;
}

pub(crate) fn sift_core_test_guc_var(id: u32) -> *mut c_void {
    match id {
        0 => (&raw mut sift_test_bitmap_no_visible).cast(),
        1 => (&raw mut sift_test_load_reap_late).cast(),
        2 => (&raw mut sift_test_create_format1).cast(),
        3 => (&raw mut sift_test_headered_strings).cast(),
        4 => (&raw mut sift_test_quiet_build_notice).cast(),
        5 => (&raw mut sift_test_lookup_reverse_dims).cast(),
        6 => (&raw mut sift_test_no_supersede).cast(),
        7 => (&raw mut sift_test_tombs_at_once).cast(),
        8 => (&raw mut sift_test_no_log_reap).cast(),
        9 => (&raw mut sift_test_no_log_hide).cast(),
        10 => (&raw mut sift_test_no_heapfree).cast(),
        11 => (&raw mut sift_test_hf_ignore_tombs).cast(),
        12 => (&raw mut sift_test_hf_ignore_stamp).cast(),
        13 => (&raw mut sift_test_supersede_scan).cast(),
        14 => (&raw mut sift_test_no_track).cast(),
        15 => (&raw mut sift_test_wbuf_narrow).cast(),
        16 => (&raw mut sift_test_no_roots).cast(),
        17 => (&raw mut sift_test_no_chain_root).cast(),
        18 => (&raw mut sift_test_progress_off).cast(),
        19 => (&raw mut sift_test_check_gate).cast(),
        20 => (&raw mut sift_test_alter_gate).cast(),
        21 => (&raw mut sift_test_step_gate).cast(),
        22 => (&raw mut sift_test_repair_gate).cast(),
        23 => (&raw mut sift_test_count_gate).cast(),
        24 => (&raw mut sift_test_cleanup_gate).cast(),
        25 => (&raw mut sift_test_stay_gate).cast(),
        26 => (&raw mut sift_test_shrink_gate).cast(),
        27 => (&raw mut sift_test_merge_gate).cast(),
        28 => (&raw mut sift_test_worker_gate).cast(),
        29 => (&raw mut sift_test_release_gate).cast(),
        30 => (&raw mut sift_test_export_gate).cast(),
        31 => (&raw mut sift_test_drop_gate).cast(),
        32 => (&raw mut sift_test_build_gate).cast(),
        33 => (&raw mut sift_test_par_gate).cast(),
        34 => (&raw mut sift_test_rebuild_gate).cast(),
        35 => (&raw mut sift_test_intern_gate).cast(),
        36 => (&raw mut sift_test_ahead_cold).cast(),
        37 => (&raw mut sift_test_space_error).cast(),
        38 => (&raw mut sift_test_scope_fail_cold_contrib).cast(),
        39 => (&raw mut sift_test_absorb_live_row).cast(),
        40 => (&raw mut sift_test_scope_force_dense).cast(),
        41 => (&raw mut sift_test_no_heap_positions).cast(),
        42 => (&raw mut sift_test_run_gap).cast(),
        43 => (&raw mut sift_test_crash_chain).cast(),
        44 => (&raw mut sift_test_crash_worker).cast(),
        45 => (&raw mut sift_test_cut_with_standby).cast(),
        46 => (&raw mut sift_test_col_btree_gate_open).cast(),
        47 => CT_MEM_KINDS.as_ptr().cast(),
        48 => CT_MEM_TRACE.as_ptr().cast(),
        49 => CT_MEM_CHECK.as_ptr().cast(),
        50 => (&raw mut sift_cache_stress).cast(),
        51 => (&raw mut sift_grouped_min_df).cast(),
        52 => (&raw mut sift_test_segfmt).cast(),
        53 => (&raw mut sift_prefix_gather_kb).cast(),
        54 => (&raw mut sift_test_rank_mode).cast(),
        55 => (&raw mut sift_docdir_min_sb).cast(),
        56 => (&raw mut sift_test_run_docs).cast(),
        57 => (&raw mut sift_test_compact_parallel_workers).cast(),
        58 => (&raw mut sift_test_par_workers).cast(),
        59 => (&raw mut sift_test_range_pieces).cast(),
        60 => (&raw mut sift_test_build_worker_postings).cast(),
        61 => (&raw mut sift_test_range_bytes).cast(),
        62 => (&raw mut sift_test_bitmap_bulk_rows).cast(),
        63 => (&raw mut sift_test_load_publish).cast(),
        64 => (&raw mut sift_test_load_unit_bytes).cast(),
        65 => (&raw mut sift_test_load_segment_kb).cast(),
        66 => (&raw mut sift_test_vacuum_batch_bytes).cast(),
        67 => (&raw mut sift_test_fanin).cast(),
        68 => (&raw mut sift_test_segment_postings).cast(),
        69 => (&raw mut sift_test_vis_pause).cast(),
        70 => (&raw mut sift_test_clog_horizon).cast(),
        71 => (&raw mut sift_test_mutant).cast(),
        72 => sift_test_tail_wait_gate.as_ptr().cast(),
        73 => (&raw mut sift_test_bulkdelete_gate).cast(),
        74 => (&raw mut sift_test_vis_jitter_us).cast(),
        75 => (&raw mut sift_test_blob_max).cast(),
        76 => (&raw mut sift_test_dict_max).cast(),
        77 => (&raw mut sift_test_pool_blocks).cast(),
        78 => (&raw mut sift_test_page_text).cast(),
        79 => (&raw mut sift_test_fail_merge).cast(),
        80 => (&raw mut sift_test_fail_who).cast(),
        81 => (&raw mut sift_test_progress_gate).cast(),
        82 => (&raw mut sift_test_worker_lease_ms).cast(),
        83 => (&raw mut sift_test_space_crash).cast(),
        84 => (&raw mut sift_test_phase_gate).cast(),
        85 => (&raw mut sift_test_dead_windows).cast(),
        86 => (&raw mut sift_test_build_peak).cast(),
        87 => (&raw mut sift_test_esc_buckets).cast(),
        88 => (&raw mut sift_test_fail_contrib_level).cast(),
        89 => (&raw mut sift_test_preagg_cancel_runs).cast(),
        90 => (&raw mut sift_test_fail_relink_rewrite).cast(),
        91 => (&raw mut sift_test_fail_pages).cast(),
        92 => (&raw mut sift_test_disk_blocks).cast(),
        93 => (&raw mut sift_test_merge_max_kb).cast(),
        94 => (&raw mut sift_test_room_segments).cast(),
        95 => (&raw mut sift_test_crash_dir).cast(),
        96 => (&raw mut sift_test_crash_kind).cast(),
        97 => (&raw mut sift_test_crash_clear).cast(),
        98 => (&raw mut sift_test_dir_flat_max).cast(),
        99 => (&raw mut sift_test_dir_leaf_max).cast(),
        100 => (&raw mut sift_test_dir_root_max).cast(),
        101 => (&raw mut sift_test_max_extents).cast(),
        102 => (&raw mut sift_test_col_build_btree).cast(),
        103 => (&raw mut sift_test_col_build_source_used).cast(),
        104 => (&raw mut sift_test_col_build_spill_said).cast(),
        105 => (&raw mut sift_test_col_choose_mutant).cast(),
        106 => (&raw mut sift_test_col_btree_entries).cast(),
        107 => (&raw mut sift_test_col_btree_visible).cast(),
        108 => (&raw mut sift_test_col_btree_blocks).cast(),
        109 => (&raw mut sift_test_col_pick_cache_blocks).cast(),
        110 => (&raw mut sift_test_col_pick_entries).cast(),
        111 => (&raw mut sift_test_col_pick_blocks).cast(),
        112 => (&raw mut sift_test_col_pick_reads).cast(),
        113 => (&raw mut sift_test_col_pick_random).cast(),
        114 => (&raw mut sift_test_col_pick_spool_bytes).cast(),
        115 => (&raw mut sift_test_col_pick_walk_bytes).cast(),
        116 => (&raw mut sift_test_col_pick_random_us).cast(),
        117 => (&raw mut sift_test_col_pick_seq_us).cast(),
        118 => CT_MEM_BUDGET_SCALE.as_ptr().cast(),
        119 => CRASH_POINT_SETTING.as_ptr().cast(),
        120 => (&raw mut sift_test_dir_updates).cast(),
        121 => (&raw mut sift_test_clears).cast(),
        122 => (&raw mut sift_test_sr_demand).cast(),
        123 => (&raw mut sift_test_sr_ahead).cast(),
        124 => (&raw mut sift_test_overlay_cancel).cast(),
        _ => ptr::null_mut(),
    }
}

fn rss_anon_kb() -> i64 {
    let Ok(bytes) = std::fs::read("/proc/self/status") else { return 0 };
    // SAFETY: `bytes` is a live slice of `/proc/self/status`.
    unsafe { sift_pg_core::sys::crt::memtrack_telemetry::sift_rs_parse_rss_anon_kb(bytes.as_ptr(), bytes.len()) }
}

unsafe extern "C-unwind" fn ct_burn_inval(_arg: pg_sys::Datum, _relid: pg_sys::Oid) {}
unsafe extern "C-unwind" fn ct_crash_dir_assign(newval: c_int, extra: *mut c_void) {
    // SAFETY: forwards PG GUC assign hook to Rust handler.
    unsafe { sift_rs_core_test_guc_assign(0, newval, extra) };
}
unsafe extern "C-unwind" fn ct_crash_clear_assign(newval: c_int, extra: *mut c_void) {
    // SAFETY: forwards PG GUC assign hook to Rust handler.
    unsafe { sift_rs_core_test_guc_assign(1, newval, extra) };
}
unsafe extern "C-unwind" fn ct_cp_check(nv: *mut *mut c_char, ex: *mut *mut c_void, _src: pg_sys::GucSource) -> bool {
    // SAFETY: forwards PG GUC check hook to Rust handler.
    unsafe { sift_rs_core_test_guc_check(nv, ex) }
}
unsafe extern "C-unwind" fn ct_cp_assign(_nv: *const c_char, ex: *mut c_void) {
    // SAFETY: forwards PG GUC assign hook to Rust handler.
    unsafe { sift_rs_core_test_guc_assign(2, 0, ex) };
}
unsafe extern "C" fn ct_exit_leak(code: c_int, arg: usize) {
    // SAFETY: forwards `on_proc_exit` callback to Rust core test handler.
    unsafe { sift_rs_core_test_cb(1, ptr::null_mut(), ptr::null_mut(), i64::from(code), arg as u64) };
}
unsafe extern "C" fn ct_exit_marks(code: c_int, arg: usize) {
    // SAFETY: forwards `on_proc_exit` callback to Rust core test handler.
    unsafe { sift_rs_core_test_cb(2, ptr::null_mut(), ptr::null_mut(), i64::from(code), arg as u64) };
}
unsafe extern "C-unwind" fn ct_serial_rel(arg: *mut c_void) {
    // SAFETY: forwards `MemoryContextCallback` to Rust core test handler.
    unsafe { sift_rs_core_test_cb(4, arg, ptr::null_mut(), 0, 0) };
}
unsafe extern "C" fn ct_dummy_oldest(_c: *mut c_void) -> u64 {
    u64::MAX
}
unsafe extern "C" fn ct_dummy_evict(_c: *mut c_void) -> bool {
    false
}

#[repr(C)]
struct DummyCacheKind {
    name: *const c_char,
    oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
}
// SAFETY: `DummyCacheKind` contains only static literal and immutable function pointers.
unsafe impl Sync for DummyCacheKind {}
static CT_DUMMY_KIND: DummyCacheKind =
    DummyCacheKind { name: c"test_dummy".as_ptr(), oldest: ct_dummy_oldest, evict_one: ct_dummy_evict };

#[repr(C)]
struct McxtLinks {
    type_: u32,
    is_reset: bool,
    allow_in_crit: bool,
    mem_allocated: usize,
    methods: *const c_void,
    parent: *mut c_void,
    firstchild: *mut c_void,
    prevchild: *mut c_void,
    nextchild: *mut c_void,
    name: *const c_char,
}

#[repr(C)]
struct ParMemBudget {
    total_budget: u64,
    active_workers: AtomicU32,
    reserved_bytes: AtomicU64,
    peak_reserved: u64,
    lock: u8,
}

fn ct_set_in_vacuum(on: bool) {
    const PROC_IN_VACUUM: u8 = 0x02;
    // SAFETY: acquires `ProcArrayLock`, updates `MyProc->statusFlags` and `ProcGlobal->statusFlags`, releases lock.
    unsafe {
        let lock = &raw mut (*pg_sys::MainLWLockArray.add(pg_sys::PROC_ARRAY_LOCK_IDX)).lock;
        pg_sys::LWLockAcquire(lock, pg_sys::LWLockMode::LW_EXCLUSIVE);
        let mp = pg_sys::MyProc;
        if on {
            (*mp).statusFlags |= PROC_IN_VACUUM;
        } else {
            (*mp).statusFlags &= !PROC_IN_VACUUM;
        }
        let pg_hdr = &*pg_sys::ProcGlobal;
        sift_pg_base::guard::opt_slice_mut(pg_hdr.statusFlags, pg_hdr.allProcCount as usize)
            [(*mp).pgxactoff as usize] = (*mp).statusFlags;
        pg_sys::LWLockRelease(lock);
    }
}

const BOUND_INPUT_NAMES: [&str; 34] = [
    "active",
    "batch_grant",
    "budget",
    "bytes",
    "chunks",
    "claim_end",
    "consumers",
    "cursor",
    "deleted_rows",
    "drop_count",
    "encoded_bytes",
    "fanin",
    "feasible_readers",
    "generations",
    "granules",
    "groups",
    "initial_runs",
    "keys",
    "leader",
    "limit_rows",
    "members",
    "offset_rows",
    "pairs",
    "participants",
    "partitions",
    "pool_grant",
    "projected_bytes",
    "required_granules",
    "rows",
    "runs",
    "scanned",
    "segments",
    "shared",
    "surviving_heaps",
];

pub(crate) fn run_test_memory(a: &mut TestMemory) -> Result<(), SiftError> {
    // SAFETY: test-only memory/GUC dispatcher; caller provides valid pointers/arguments for opcode `a.n0`.
    unsafe {
        pg_try_call(|| match a.n0 {
            0 => {
                sift_pg_base::pg::externs::on_proc_exit(if a.n1 == 0 { ct_exit_leak } else { ct_exit_marks }, 0);
                Ok::<(), SiftError>(())
            }
            1 => {
                let p = if a.p0.is_null() {
                    sift_pg_base::pg::externs::TopMemoryContext.cast::<pg_sys::MemoryContextData>()
                } else {
                    a.p0.cast::<pg_sys::MemoryContextData>()
                };
                if p.is_null() {
                    a.p1 = ptr::null_mut();
                    a.p2 = ptr::null_mut();
                    a.p3 = ptr::null_mut();
                    a.b0 = false;
                    a.u0 = 0;
                    a.p4 = ptr::null_mut();
                } else {
                    let hdr = &*p.cast::<McxtLinks>();
                    a.p1 = hdr.firstchild;
                    a.p2 = hdr.nextchild;
                    a.p3 = hdr.name.cast_mut().cast();
                    a.b0 = p.cast() == sift_pg_base::pg::externs::MessageContext;
                    a.u0 = pg_sys::MemoryContextMemAllocated(p, a.b1) as u64;
                    a.p4 = hdr.parent;
                }
                Ok(())
            }
            2 => {
                let relid = a.n2;
                match a.n1 {
                    1 => {
                        let r = pg_sys::relation_open(relid, ACCESS_SHARE_LOCK);
                        let _ = pg_sys::ReadBuffer(r, 0);
                        pg_sys::relation_close(r, NO_LOCK);
                    }
                    2 => {
                        let _ = pg_sys::RelationIdGetRelation(relid);
                    }
                    3 => {
                        let td = pg_sys::tuple_desc(1, |td| {
                            pg_sys::TupleDescInitEntry(td, 1, c"leaked".as_ptr(), sift_abi::pg::INT4OID, -1, 0);
                        });
                        (*td).tdrefcount = 1;
                        pg_sys::IncrTupleDescRefCount(td);
                    }
                    4 => {
                        let _ = pg_sys::RegisterSnapshot(pg_sys::GetLatestSnapshot());
                    }
                    5 => {
                        let r = pg_sys::relation_open(relid, ACCESS_SHARE_LOCK);
                        sift_pg_base::pg::externs::UnlockPage(r.cast(), 0, EXCLUSIVE_LOCK);
                        pg_sys::relation_close(r, ACCESS_SHARE_LOCK);
                    }
                    6 => {
                        let _ = pg_sys::BufFileCreateTemp(false);
                    }
                    7 => {
                        let _ = pg_sys::dsm_create(4096, 0);
                    }
                    8 => crate::csys::dsmreg_entry::sift_dsm_test_leak_user(),
                    9 => {
                        let _ = sift_pg_base::pg::mcxt::mcxt_create_small(
                            sift_pg_base::pg::externs::TopMemoryContext,
                            c"sift leaked",
                        )?;
                    }
                    10 => {
                        let p = pg_sys::MemoryContextAlloc(sift_pg_base::pg::externs::TopMemoryContext.cast(), 100);
                        LEAK_SINK.store(p, Ordering::Relaxed);
                        LEAK_SINK.store(ptr::null_mut(), Ordering::Relaxed);
                    }
                    11 => {
                        for i in 0..256usize {
                            if let Ok(layout) = std::alloc::Layout::from_size_align(1000 + i, 8) {
                                let p = std::alloc::alloc(layout).cast::<c_void>();
                                LEAK_SINK.store(p, Ordering::Relaxed);
                            }
                        }
                        LEAK_SINK.store(ptr::null_mut(), Ordering::Relaxed);
                    }
                    _ => {}
                }
                Ok(())
            }
            3 => {
                #[cfg(all(target_os = "linux", target_env = "gnu"))]
                {
                    if a.b0 {
                        let _ = sift_pg_base::pg::externs::malloc_trim(0);
                    }
                    let mi = sift_pg_base::pg::externs::mallinfo2();
                    a.u0 = mi.arena as u64;
                    a.u1 = mi.uordblks as u64;
                    a.u2 = mi.fordblks as u64;
                    a.u3 = mi.hblkhd as u64;
                    a.b1 = true;
                }
                #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
                {
                    a.b1 = false;
                }
                Ok(())
            }
            4 => {
                #[cfg(target_os = "linux")]
                if prctl(PR_SET_THP_DISABLE, 1, 0, 0, 0) != 0 {
                    return Err(SiftError::invariant("could not disable transparent huge pages"));
                }
                Ok(())
            }
            5 => {
                if !a.b0 {
                    if RSS_RUNNING.swap(true, Ordering::AcqRel) {
                        return Err(SiftError::invariant("the memory peak is already measured"));
                    }
                    let initial = rss_anon_kb();
                    RSS_PEAK_KB.store(initial, Ordering::Relaxed);
                    let handle = std::thread::spawn(|| {
                        while RSS_RUNNING.load(Ordering::Acquire) {
                            let kb = rss_anon_kb();
                            RSS_PEAK_KB.fetch_max(kb, Ordering::Relaxed);
                            std::thread::sleep(std::time::Duration::from_micros(100));
                        }
                    });
                    if let Ok(mut slot) = RSS_THREAD.lock() {
                        *slot = Some(handle);
                    }
                    a.i0 = initial;
                } else if !RSS_RUNNING.swap(false, Ordering::AcqRel) {
                    a.i0 = 0;
                } else {
                    if let Ok(mut slot) = RSS_THREAD.lock()
                        && let Some(handle) = slot.take()
                    {
                        let _ = handle.join();
                    }
                    let kb = rss_anon_kb();
                    let peak = RSS_PEAK_KB.fetch_max(kb, Ordering::Relaxed).max(kb);
                    a.i0 = peak;
                }
                Ok(())
            }
            6 => {
                match a.n1 {
                    0 => crate::crt::host::memory_transactions::sift_mem_init(
                        a.p0.cast(),
                        a.p1.cast(),
                        sift_pg_base::pg::mcxt_current(),
                        true,
                        a.n2 as c_int,
                        a.i0 as c_int,
                        a.i1 as c_int,
                    ),
                    1 => {
                        let t = a.p0.cast::<sift_pg_base::abi::engine::CMemTracker>();
                        a.p1 = crate::crt::host::memory_transactions::sift_mem_alloc(t, (*t).root_cx, a.u0 as usize);
                    }
                    2 => {
                        let t = a.p0.cast::<sift_pg_base::abi::engine::CMemTracker>();
                        let bytes = a.u0 as usize;
                        match guard(|| {
                            let nx = crate::crt::host::memory_transactions::sift_mem_alloc(t, (*t).root_cx, bytes)
                                .cast::<u8>();
                            sift_pg_base::guard::opt_slice_mut(nx, bytes).fill(1);
                        }) {
                            Ok(()) => a.b0 = true,
                            Err(err) if err.sqlstate() == sift_host::SqlState::new(b"54000") => a.b0 = false,
                            Err(err) => return Err(err.into()),
                        }
                    }
                    3 => {
                        a.b0 = crate::crt::memtrack::sift_mem_would_exceed(a.p0.cast(), a.u0 as usize);
                    }
                    4 => {
                        let sh = &mut *a.p0.cast::<ParMemBudget>();
                        if a.u1 > a.u0 {
                            a.b0 = false;
                            a.u2 = 0;
                            a.u3 = sh.reserved_bytes.load(Ordering::Relaxed);
                        } else {
                            sh.total_budget = a.u0;
                            sh.active_workers.store(0, Ordering::Relaxed);
                            sh.reserved_bytes.store(a.u1, Ordering::Relaxed);
                            sh.peak_reserved = a.u1;
                            sh.lock = 0;
                            a.b0 = true;
                            let slice = (sh.total_budget - a.u1) / 4;
                            a.u2 = if slice >= SIFT_PAR_BUDGET_MIN_SLICE { slice } else { 0 };
                            a.u3 = sh.reserved_bytes.load(Ordering::Relaxed);
                        }
                    }
                    6 => {
                        let cb = pg_sys::MemoryContextAlloc(
                            sift_pg_base::pg::externs::TopTransactionContext.cast(),
                            core::mem::size_of::<pg_sys::MemoryContextCallback>(),
                        )
                        .cast::<pg_sys::MemoryContextCallback>();
                        (*cb).func = Some(ct_serial_rel);
                        (*cb).arg = a.p0;
                        (*cb).next = ptr::null_mut();
                        sift_pg_base::pg::externs::MemoryContextRegisterResetCallback(a.p0.cast(), cb.cast());
                    }
                    _ => {}
                }
                Ok(())
            }
            7 => {
                let name = a.p0.cast::<c_char>();
                let desc = a.p1.cast::<c_char>();
                let var = sift_core_test_guc_var(a.n2);
                match a.n1 {
                    0 => pg_sys::DefineCustomBoolVariable(
                        name,
                        desc,
                        ptr::null(),
                        var.cast(),
                        a.b0,
                        pg_sys::GucContext::PGC_USERSET,
                        GUC_NOT_IN_SAMPLE,
                        None,
                        None,
                        None,
                    ),
                    1 => pg_sys::DefineCustomIntVariable(
                        name,
                        desc,
                        ptr::null(),
                        var.cast(),
                        a.i0 as c_int,
                        a.i1 as c_int,
                        a.i2 as c_int,
                        pg_sys::GucContext::PGC_USERSET,
                        GUC_NOT_IN_SAMPLE | (a.n3 as c_int),
                        None,
                        match a.u0 {
                            1 => Some(ct_crash_dir_assign),
                            2 => Some(ct_crash_clear_assign),
                            _ => None,
                        },
                        None,
                    ),
                    2 => pg_sys::DefineCustomRealVariable(
                        name,
                        desc,
                        ptr::null(),
                        var.cast(),
                        f64::from_bits(a.u0),
                        f64::from_bits(a.u1),
                        f64::from_bits(a.u2),
                        pg_sys::GucContext::PGC_USERSET,
                        GUC_NOT_IN_SAMPLE,
                        None,
                        None,
                        None,
                    ),
                    3 => pg_sys::DefineCustomStringVariable(
                        name,
                        desc,
                        ptr::null(),
                        var.cast(),
                        c"".as_ptr(),
                        pg_sys::GucContext::PGC_USERSET,
                        GUC_NOT_IN_SAMPLE,
                        Some(ct_cp_check),
                        Some(ct_cp_assign),
                        None,
                    ),
                    _ => {}
                }
                Ok(())
            }
            _ => Ok(()),
        })?
    }
}

pub(crate) fn run_test_root(a: &mut TestRoot) -> Result<(), SiftError> {
    // SAFETY: test-only root/cache/catalog dispatcher; caller provides valid pointers for opcode `a.n0`.
    unsafe {
        pg_try_call(|| match a.n0 {
            0 => {
                a.u0 = crate::crt::host::cache_prog::sift_cache_total_bytes() as u64;
                a.u1 = crate::crt::host::shm_budget::sift_shm_backend_cache_reserved() as u64;
                a.u2 = crate::crt::host::shm_budget::sift_shm_server_memory_used() as u64;
                a.u3 = crate::crt::host::shm_budget::sift_shm_server_memory_limit() as u64;
                a.n1 = SIFT_CACHE_MAX_KINDS;
                Ok::<(), SiftError>(())
            }
            1 => {
                match a.n1 {
                    0 => a.b0 = crate::crt::host::cache_prog::sift_cache_commit(),
                    1 => a.b0 = crate::crt::host::cache_prog::sift_cache_room(a.u0 as usize),
                    2 => a.b0 = crate::crt::host::shm_budget::sift_shm_mem_admit(a.u0 as usize),
                    3 => crate::crt::host::shm_budget::sift_shm_mem_release(a.u0 as usize),
                    4 => crate::crt::cachebudget_evict::sift_cache_register((&raw const CT_DUMMY_KIND).cast()),
                    _ => {}
                }
                Ok(())
            }
            2 => {
                let tbm = pg_sys::tbm_create(64 * 1024 * 1024, ptr::null_mut());
                let ntid = a.i0 as c_int;
                let nlossy = a.i1 as usize;
                let blks = sift_pg_base::guard::opt_slice(a.p1.cast::<i64>(), nlossy);
                if ntid > 0 {
                    sift_pg_base::pg::externs::tbm_add_tuples(tbm.cast(), a.p0.cast(), ntid, false);
                }
                for &blk in blks {
                    pg_sys::tbm_add_page(tbm, blk as u32);
                }
                a.p2 = crate::crt::host::sql_inspect::sift_filter_build(
                    tbm.cast::<pg_sys::TIDBitmap>().as_mut(),
                    a.i2 as usize,
                    sift_pg_base::pg::mcxt_current().as_ref(),
                )
                .cast();
                pg_sys::tbm_free(tbm);
                Ok(())
            }
            3 => {
                let pk = crate::crt::host::io_meta::sift_meta_peek_format(a.p0.cast());
                a.i0 = if pk.status == SIFT_FMT_EMPTY { 0 } else { i64::from(pk.major) };
                Ok(())
            }
            5 => {
                let fc = a.p0.cast::<pg_sys::FunctionCallInfoBaseData>();
                let rsi = (*fc).resultinfo.cast::<pg_sys::ReturnSetInfo>();
                let inputs = a.p1.cast::<pg_sys::Jsonb>();
                let mut phase_in = core::mem::MaybeUninit::<[crate::crt::progress::CBoundValue; 41]>::zeroed();
                crate::crt::host::pg::sift_crt_pg_phase_inputs(phase_in.as_mut_ptr().cast())?;
                let in_vals = &mut *phase_in.as_mut_ptr();
                if ((*inputs).root.header & 0x2000_0000) == 0 {
                    return Err(SiftError::invalid("expected an object of phase inputs"));
                }
                for (idx, name) in BOUND_INPUT_NAMES.iter().enumerate() {
                    let mut v = core::mem::MaybeUninit::<pg_sys::JsonbValue>::zeroed();
                    if pg_sys::getKeyJsonValueFromContainer(
                        &raw mut (*inputs).root,
                        name.as_ptr().cast(),
                        name.len() as c_int,
                        v.as_mut_ptr(),
                    )
                    .is_null()
                    {
                        continue;
                    }
                    let v = &*v.as_ptr();
                    if v.type_ != pg_sys::jbvType(2) {
                        return Err(SiftError::invalid(format!("expected an unsigned integer for {name}")));
                    }
                    let d = pg_sys::DirectFunctionCall1Coll(Some(pg_sys::numeric_out), 0, v.val.numeric.addr());
                    let s = cstr_bytes(ptr::with_exposed_provenance::<c_char>(d));
                    let Ok(text) = core::str::from_utf8(s) else {
                        return Err(SiftError::invalid(format!("expected an unsigned integer for {name}")));
                    };
                    let Ok(num) = text.parse::<u64>() else {
                        return Err(SiftError::invalid(format!("expected an unsigned integer for {name}")));
                    };
                    in_vals[idx] = crate::crt::progress::CBoundValue { value: num, known: true };
                }
                sift_pg_base::pg::server::InitMaterializedSRF(fc.cast(), 0);
                let resources = sift_pg_base::pg::bounds::resources();
                for (i, res) in resources.iter().enumerate() {
                    let mut bnd = core::mem::MaybeUninit::<crate::crt::progress::CBoundValue>::zeroed();
                    crate::crt::host::pg::sift_crt_pg_resource_bound(
                        phase_in.as_mut_ptr().cast(),
                        bnd.as_mut_ptr().cast(),
                        i as i64,
                    )?;
                    let bnd = &*bnd.as_ptr();
                    let mut vals = [0usize; 10];
                    let mut nuls = [false; 10];
                    let (mut schema_v, mut ident_v) = ([0usize; 2], [0usize; 4]);
                    let p = crate::crt::host::misc::sift_resource_identity(
                        i as c_int,
                        Some(&mut schema_v),
                        Some(&mut ident_v),
                    );
                    vals[0..2].copy_from_slice(&schema_v);
                    vals[2..6].copy_from_slice(&ident_v);
                    let es = pg_sys::NewExplainState();
                    (*es).format = pg_sys::ExplainFormat(2);
                    pg_sys::ExplainBeginOutput(es);
                    pg_sys::ExplainOpenGroup(c"Sift Resource".as_ptr(), ptr::null(), true, es);
                    crate::crt::host::misc::sift_explain_resource(es.cast(), i as c_int);
                    pg_sys::ExplainCloseGroup(c"Sift Resource".as_ptr(), ptr::null(), true, es);
                    pg_sys::ExplainEndOutput(es);
                    let tid_bytes = cstr_bytes((*p).test_id.as_ptr());
                    vals[6] = sift_pg_base::pg::server::cstring_to_text_with_len(
                        (*p).test_id.as_ptr(),
                        tid_bytes.len() as c_int,
                    )
                    .addr();
                    nuls[7] = !bnd.known;
                    if bnd.known
                        && let Ok(s) = std::ffi::CString::new(bnd.value.to_string())
                    {
                        vals[7] = pg_sys::DirectFunctionCall3Coll(
                            Some(pg_sys::numeric_in),
                            0,
                            s.as_ptr().addr(),
                            0,
                            (-1i32) as usize,
                        );
                    }
                    vals[8] = pg_sys::DirectFunctionCall1Coll(Some(pg_sys::jsonb_in), 0, (*(*es).str_).data.addr());
                    nuls[9] = res.role != SIFT_ROLE_VISIT;
                    vals[9] = sift_backend_visits[i].load(Ordering::Relaxed) as usize;
                    pg_sys::tuplestore_putvalues((*rsi).setResult, (*rsi).setDesc, vals.as_ptr(), nuls.as_ptr());
                }
                Ok(())
            }
            6 => {
                let oa = a.n2;
                let ob = a.n3;
                let k = a.n1;
                let from = pg_sys::ObjectAddress { classId: RELATION_RELATION_ID, objectId: oa, objectSubId: 0 };
                let to = pg_sys::ObjectAddress { classId: RELATION_RELATION_ID, objectId: ob, objectSubId: 0 };
                if a.b0 {
                    ct_set_in_vacuum(true);
                }
                let res = guard(|| match k {
                    0 => {
                        let pgc = pg_sys::table_open(RELATION_RELATION_ID, ROW_EXCLUSIVE_LOCK);
                        let tup = pg_sys::SearchSysCacheCopy(RELOID_SYSCACHE, oa as usize, 0, 0, 0);
                        crate::crt::catalog_callbacks::sift_cat_update(pgc.cast(), tup.cast());
                        pg_sys::table_close(pgc, ROW_EXCLUSIVE_LOCK);
                    }
                    1 => crate::crt::catalog_callbacks::sift_cat_insert(ptr::null_mut(), ptr::null_mut()),
                    2 => crate::crt::catalog_callbacks::sift_cat_delete(ptr::null_mut(), ptr::null_mut()),
                    3 => crate::crt::catalog_callbacks::sift_depend(Some(&from), Some(&to), DEPENDENCY_NORMAL),
                    4 => crate::crt::catalog_callbacks::sift_undepend(
                        RELATION_RELATION_ID,
                        oa,
                        DEPENDENCY_NORMAL,
                        RELATION_RELATION_ID,
                        ob,
                    ),
                    5 => {
                        let _ = crate::crt::catalog_callbacks::sift_create_trigger(ptr::null_mut(), oa, ob);
                    }
                    _ => crate::crt::catalog_callbacks::sift_drop_object(Some(&from)),
                });
                if a.b0 {
                    ct_set_in_vacuum(false);
                }
                res?;
                Ok(())
            }
            7 => {
                match a.n1 {
                    0 => {
                        a.b0 = crate::crt::host::misc::sift_wal_snapshot_conflict(a.p0.cast(), u32::MAX, a.u0);
                    }
                    1 => crate::crt::errctx_extlock::sift_errctx_push(a.p0.cast(), a.n2),
                    2 => crate::crt::errctx_extlock::sift_errctx_pop(a.p0.cast()),
                    3 => {
                        if pg_sys::errstart(LOG_SERVER_ONLY, ptr::null()) {
                            pg_sys::errhidestmt(true);
                            pg_sys::errmsg_internal(
                                c"sift test: a report under the error context of an index".as_ptr(),
                            );
                            pg_sys::errfinish(c"core.rs".as_ptr(), line!() as c_int, c"run_test_root".as_ptr());
                        }
                    }
                    4 => {
                        pg_sys::CatalogCacheFlushCatalog(RELATION_RELATION_ID);
                        pg_sys::CatalogCacheFlushCatalog(NAMESPACE_RELATION_ID);
                    }
                    5 => crate::crt::host::memory_transactions::sift_extension_lock(
                        a.p0.cast::<sift_abi::HostRel>().as_ref(),
                    ),
                    6 => crate::crt::errctx_extlock::sift_extension_unlock(a.p0.cast()),
                    7 => crate::crt::host::memory_transactions::sift_extension_prepare(
                        a.p0.cast::<sift_abi::HostRel>().as_ref(),
                    ),
                    8 => crate::crt::errctx_extlock::sift_extension_release(a.p0.cast()),
                    9 => pg_sys::CacheRegisterRelcacheCallback(Some(ct_burn_inval), 0),
                    10 => {
                        let msg = cstr_bytes(a.p1.cast::<c_char>());
                        let text = String::from_utf8_lossy(msg).into_owned();
                        let err = match a.n2 {
                            0 => SiftError::corrupt_index(text),
                            1 => SiftError::corrupt_data(text),
                            2 => SiftError::corrupt_other_data(text),
                            _ => SiftError::new(sift_host::SiftErrorKind::CorruptOtherIndex { msg: text }),
                        };
                        sift_pg_base::pg::frame::pg_result(a.p0.cast(), || Err(err));
                    }
                    _ => {}
                }
                Ok(())
            }
            _ => Ok(()),
        })?
    }
}

#[pg_entry(export, abi = "C", entry = sift_test_maint_pg_worker_main)]
pub fn test_maint_pg_worker_main(main_arg: pg_sys::Datum) -> Result<(), PgError> {
    let mut eb = SiftErrBuf::default();
    // SAFETY: calls the Rust core test worker dispatcher for background worker main.
    let st =
        unsafe { sift_rs_core_test_worker(0, ptr::with_exposed_provenance_mut(main_arg), ptr::null_mut(), &mut eb) };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    Ok(())
}

#[pg_entry(export, abi = "C", entry = sift_morsel_test_worker)]
pub unsafe fn morsel_test_worker(seg: *mut pg_sys::dsm_segment, toc: *mut pg_sys::shm_toc) -> Result<(), PgError> {
    let mut eb = SiftErrBuf::default();
    // SAFETY: forwards parallel worker DSM/TOC pointers to Rust morsel test worker.
    let st = unsafe { sift_rs_core_test_worker(1, seg.cast(), toc.cast(), &mut eb) };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    Ok(())
}

#[pg_entry(export, abi = "C", entry = sift_test_par_barrier_worker)]
pub unsafe fn test_par_barrier_worker(seg: *mut pg_sys::dsm_segment, toc: *mut pg_sys::shm_toc) -> Result<(), PgError> {
    let mut eb = SiftErrBuf::default();
    // SAFETY: forwards parallel worker DSM/TOC pointers to Rust barrier test worker.
    let st = unsafe { sift_rs_core_test_worker(2, seg.cast(), toc.cast(), &mut eb) };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    Ok(())
}

unsafe extern "C-unwind" fn ct_ambuild(
    heap: pg_sys::Relation,
    index: pg_sys::Relation,
    info: *mut pg_sys::IndexInfo,
) -> *mut pg_sys::IndexBuildResult {
    let mut res = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    // SAFETY: forwards `ambuild` to Rust test AM build implementation.
    let st = unsafe { sift_rs_core_test_am_build(heap.cast(), index.cast(), info.cast(), &mut res, &mut eb) };
    if let Err(err) = sift_pg_base::pg::error::check_status(st, &eb) {
        // SAFETY: raises error into PostgreSQL.
        unsafe { sift_pg_base::pg::frame::pg_result(index.cast(), || Err(err)) };
    }
    res.cast()
}

unsafe extern "C-unwind" fn ct_ambuildempty(index: pg_sys::Relation) {
    let mut eb = SiftErrBuf::default();
    // SAFETY: forwards `ambuildempty` to Rust test AM buildempty implementation.
    let st = unsafe { sift_rs_core_test_am_buildempty(index.cast::<sift_abi::HostRel>().as_ref(), Some(&mut eb)) };
    if let Err(err) = sift_pg_base::pg::error::check_status(st, &eb) {
        // SAFETY: raises error into PostgreSQL.
        unsafe { sift_pg_base::pg::frame::pg_result(index.cast(), || Err(err)) };
    }
}

unsafe extern "C-unwind" fn ct_aminsert(
    _index: pg_sys::Relation,
    _values: *mut pg_sys::Datum,
    _isnull: *mut bool,
    _tid: pg_sys::ItemPointer,
    _heap: pg_sys::Relation,
    _check_unique: pg_sys::IndexUniqueCheck,
    _index_unchanged: bool,
    _index_info: *mut pg_sys::IndexInfo,
) -> bool {
    false
}

unsafe extern "C-unwind" fn ct_ambulkdelete(
    _info: *mut pg_sys::IndexVacuumInfo,
    stats: *mut pg_sys::IndexBulkDeleteResult,
    _cb: pg_sys::IndexBulkDeleteCallback,
    _cb_state: *mut c_void,
) -> *mut pg_sys::IndexBulkDeleteResult {
    if !stats.is_null() {
        return stats;
    }
    // SAFETY: allocates a zeroed `IndexBulkDeleteResult` in the current PostgreSQL context.
    unsafe {
        sift_pg_base::pg::server::MemoryContextAllocZero(
            sift_pg_base::pg::mcxt_current(),
            core::mem::size_of::<pg_sys::IndexBulkDeleteResult>(),
        )
        .cast()
    }
}

unsafe extern "C-unwind" fn ct_amvacuumcleanup(
    _info: *mut pg_sys::IndexVacuumInfo,
    stats: *mut pg_sys::IndexBulkDeleteResult,
) -> *mut pg_sys::IndexBulkDeleteResult {
    stats
}

unsafe extern "C-unwind" fn ct_amcostestimate(
    _root: *mut pg_sys::PlannerInfo,
    _path: *mut pg_sys::IndexPath,
    _loop_count: f64,
    startup: *mut pg_sys::Cost,
    total: *mut pg_sys::Cost,
    sel: *mut pg_sys::Selectivity,
    corr: *mut f64,
    pages: *mut f64,
) {
    // SAFETY: PostgreSQL planner passes valid non-null output pointers.
    unsafe {
        *startup = 1.0e10;
        *total = 1.0e10;
        *sel = 1.0;
        *corr = 0.0;
        *pages = 1.0;
    }
}

unsafe extern "C-unwind" fn ct_amoptions(_reloptions: pg_sys::Datum, _validate: bool) -> *mut pg_sys::bytea {
    ptr::null_mut()
}

unsafe extern "C-unwind" fn ct_amvalidate(_opclassoid: pg_sys::Oid) -> bool {
    true
}

unsafe extern "C-unwind" fn ct_ambeginscan(
    _index: pg_sys::Relation,
    _nkeys: c_int,
    _norderbys: c_int,
) -> pg_sys::IndexScanDesc {
    // SAFETY: raises an error because `sift_store_test` indexes cannot be scanned.
    unsafe {
        if pg_sys::errstart(pg_sys::ERROR as c_int, ptr::null()) {
            pg_sys::errmsg_internal(c"sift_store_test indexes cannot be scanned".as_ptr());
            pg_sys::errfinish(c"core.rs".as_ptr(), line!() as c_int, c"ct_ambeginscan".as_ptr());
        }
    }
    ptr::null_mut()
}

unsafe extern "C-unwind" fn ct_amrescan(
    _scan: pg_sys::IndexScanDesc,
    _keys: pg_sys::ScanKey,
    _nkeys: c_int,
    _orderbys: pg_sys::ScanKey,
    _norderbys: c_int,
) {
}

unsafe extern "C-unwind" fn ct_amendscan(_scan: pg_sys::IndexScanDesc) {}

#[derive(Clone, Copy, Debug)]
struct RawSqlDatum(Option<u64>);

impl IntoDatum for RawSqlDatum {
    #[inline]
    fn into_datum(self) -> Option<u64> {
        self.0
    }
}

#[pg_entry(sql)]
pub fn sift_test_am_handler(_call: SqlCall<'_>) -> Result<RawSqlDatum, PgError> {
    // SAFETY: allocates a zeroed `IndexAmRoutine` node in the current PostgreSQL context.
    let ptr = guard(|| unsafe {
        let am = sift_pg_base::pg::server::MemoryContextAllocZero(
            sift_pg_base::pg::mcxt_current(),
            core::mem::size_of::<pg_sys::IndexAmRoutine>(),
        )
        .cast::<pg_sys::IndexAmRoutine>();
        (*am).type_ = pg_sys::NodeTag::T_IndexAmRoutine;
        (*am).amstrategies = 1;
        (*am).amkeytype = 0;
        (*am).ambuild = Some(ct_ambuild);
        (*am).ambuildempty = Some(ct_ambuildempty);
        (*am).aminsert = Some(ct_aminsert);
        (*am).ambulkdelete = Some(ct_ambulkdelete);
        (*am).amvacuumcleanup = Some(ct_amvacuumcleanup);
        (*am).amcostestimate = Some(ct_amcostestimate);
        (*am).amoptions = Some(ct_amoptions);
        (*am).amvalidate = Some(ct_amvalidate);
        (*am).ambeginscan = Some(ct_ambeginscan);
        (*am).amrescan = Some(ct_amrescan);
        (*am).amendscan = Some(ct_amendscan);
        am.addr() as u64
    })?;
    Ok(RawSqlDatum(Some(ptr)))
}

#[pg_entry(sql)]
pub fn sift_test_pg_bindings(call: SqlCall<'_>) -> Result<RawSqlDatum, PgError> {
    // SAFETY: delegates to `sift_pg_sys::pg::selftest::sift_rs_test_pg_bindings` with active `FunctionCallInfo`.
    let d = guard(|| unsafe { pg_sys::sift_rs_test_pg_bindings(call.host().as_ptr().cast()) })?;
    Ok(RawSqlDatum(Some(d as u64)))
}

macro_rules! ct_sql_entries {
    ($($name:ident => $id:expr),* $(,)?) => {
        $(
            #[pg_entry(sql)]
            pub fn $name(call: SqlCall<'_>) -> Result<RawSqlDatum, PgError> {
                let mut res = 0u64;
                let mut is_null = false;
                let mut eb = SiftErrBuf::default();
                // SAFETY: `call.host()` is the active PG `FunctionCallInfo` for this SQL call.
                let st = unsafe {
                    sift_rs_core_test_dispatch(
                        $id,
                        call.host().as_ptr().cast(),
                        &mut res,
                        &mut is_null,
                        &mut eb,
                    )
                };
                sift_pg_base::pg::error::check_status(st, &eb)?;
                Ok(RawSqlDatum(if is_null { None } else { Some(res) }))
            }
        )*
    };
}

ct_sql_entries! {
    sift_test_dir_edit => 1,
    sift_test_dir_list => 2,
    sift_test_dir_info => 3,
    sift_test_dir_check => 4,
    sift_test_dir_read_stale => 5,
    sift_test_dir_parts => 6,
    sift_test_dir_blocks => 7,
    sift_test_dir_part_bounds => 8,
    sift_test_dir_nest => 9,
    sift_test_dir_nested => 10,
    sift_test_dir_prefix => 11,
    sift_test_live_repair => 12,
    sift_test_seg_write => 14,
    sift_test_f1_check_header => 15,
    sift_test_seg_read => 16,
    sift_test_seg_drop => 17,
    sift_test_segments => 18,
    sift_test_segment_reads => 19,
    sift_test_journal_work => 20,
    sift_test_pjdir_info => 21,
    sift_test_pjdir_corrupt_crc => 22,
    sift_test_pacer_starve => 23,
    sift_test_pacer_yield => 24,
    sift_test_pacer_foreground => 25,
    sift_test_pacer_reset => 26,
    sift_test_pacer_snapshot => 27,
    sift_test_pacer_wal_rate => 28,
    sift_test_f2_step_budget => 29,
    sift_test_maint_enqueue => 30,
    sift_test_maint_enqueue_ex => 31,
    sift_test_maint_enqueue_part => 32,
    sift_test_maint_idle_diag => 33,
    sift_test_maint_stats => 34,
    sift_test_maint_rel_stats => 35,
    sift_test_maint_part_attempts => 36,
    sift_test_maint_can_write => 37,
    sift_test_maint_budgeted_step => 38,
    sift_test_maint_step_spent => 39,
    sift_test_maint_queue_diag => 40,
    sift_test_worker_slots => 41,
    sift_test_maint_workers_hold => 42,
    sift_test_maint_workers => 43,
    sift_test_maint_rescan => 44,
    sift_test_maint_delay => 45,
    sift_test_maint_build => 46,
    sift_test_exhaust_main_shmem => 47,
    sift_test_maint_pg_worker => 48,
    sift_test_leak => 49,
    sift_test_malloc_stats => 50,
    sift_test_thp_disable => 51,
    sift_test_rss_peak_start => 52,
    sift_test_rss_peak_stop => 53,
    sift_test_errctx_report => 54,
    sift_test_mem_highwater => 55,
    sift_test_mem_kinds_fn => 56,
    sift_test_mem_trace_fn => 57,
    sift_test_mem_admitted => 58,
    sift_test_mem_admission => 59,
    sift_test_maint_rss_probe => 60,
    sift_test_morsel_par => 61,
    sift_test_morsel_weighted => 62,
    sift_test_par_group => 63,
    sift_test_par_barrier => 64,
    sift_test_dsm_deferred => 65,
    sift_test_dsm_register => 66,
    sift_test_dsm_join => 67,
    sift_test_dsm_layout => 68,
    sift_test_dsm_attach => 69,
    sift_test_dsm_magic => 70,
    sift_test_dsm_entries => 71,
    sift_test_dsm_alive => 72,
    sift_test_lease_block0_x => 73,
    sift_test_lease_maint => 74,
    sift_test_tid_lease_claiming => 75,
    sift_test_tid_lease_claims => 76,
    sift_test_cache_kinds_max => 77,
    sift_test_cache_register_dummies => 78,
    sift_test_cache_stress => 79,
    sift_test_cache_credit => 80,
    sift_test_cache_reservation => 81,
    sift_test_filter => 82,
    sift_test_index_format => 83,
    sift_test_phase => 84,
    sift_test_cache_lru_oom => 85,
    sift_test_phases => 90,
    sift_test_catalog_write => 91,
    sift_test_ring_start => 92,
    sift_test_ring_sites => 93,
    sift_test_ring_walk => 94,
    sift_test_wal_conflict => 95,
    sift_test_alloc => 96,
    sift_test_recycle => 97,
    sift_test_check => 98,
    sift_test_sweep => 99,
    sift_test_truncate => 100,
    sift_test_space => 101,
    sift_test_info => 102,
    sift_test_maint_failures => 103,
    sift_test_meta_note => 104,
    sift_test_meta_stamp => 105,
    sift_test_meta_size => 106,
    sift_test_maint_wait_us => 107,
    sift_test_freelist => 108,
    sift_test_page => 109,
    sift_test_poke => 110,
    sift_test_raise => 111,
    sift_test_raise_extending => 112,
    sift_test_release_other_extension => 113,
    sift_test_live_clear => 114,
    sift_test_live2_clear => 115,
    sift_test_spool => 116,
    sift_test_write => 117,
    sift_test_seghdr => 118,
    sift_test_churn => 119,
    sift_test_dir_updates_count => 120,
    sift_test_flush_wal => 121,
    sift_test_relcache_burn => 122,
}
