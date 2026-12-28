use crate::abi::consts::GUC_UNIT_KB;
use crate::abi::consts::{SIFT_DIR_FLAT_MAX, SIFT_DIR_POLICY_MAX};
use crate::crt::test::TestMemory;
use crate::crt::test::sift_core_test_guc_var;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::sync::atomic::{AtomicI32, Ordering};
use sift_abi::SiftErrBuf;
use sift_pg_base::pg_leaf;
use std::ffi::CString;
const SIFT_GROUPED_MIN_DF: i32 = 8192;
const SIFT_INLINE_MAX: i32 = 2;
const SIFT_SEGFMT_FMT11_INT: i32 = sift_pg_base::abi::consts_shared::SIFT_SEGFMT_FMT11 as i32;
const SIFT_CONTRIB_MAX_LEVELS: i32 = 5;
pub(crate) const CRASH_POINT_NAMES: &[&str] = &[
    "f2_col_delta_post_append_pre_commit",
    "f2_col_delta_fold_pre_p2",
    "f2_col_delta_fold_post_p2",
    "f2_derived_tail_move_post_p1_pre_p2",
    "f2_derived_tail_move_post_p2",
    "f2_proj_refresh_post_p1_pre_p2",
    "f2_tier_upload_post_remote_pre_commit",
    "f2_tier_evict_post_p2",
    "f2_ttl_drop_pre_p2",
    "f2_ttl_drop_post_p2",
];
static ARMED_CRASH_POINT: AtomicI32 = AtomicI32::new(-1);
#[inline]
pub(crate) fn crash_point_armed() -> i32 {
    ARMED_CRASH_POINT.load(Ordering::Relaxed)
}
unsafe extern "C" {
    fn guc_malloc(elevel: c_int, size: usize) -> *mut c_void;
}
pub(crate) unsafe fn crash_point_check_cb(
    newval: *mut *mut c_char,
    extra: *mut *mut c_void,
) -> bool {
    unsafe {
        let val = (CStr::from_ptr(*newval)).to_str().unwrap_or("");
        let id = if val.is_empty() {
            -1i32
        } else {
            match CRASH_POINT_NAMES.iter().position(|&t| t == val) {
                Some(i) => i as i32,
                None => return false,
            }
        };
        let p = guc_malloc(15, 4).cast::<i32>();
        if p.is_null() {
            return false;
        }
        *p = id;
        *extra = p.cast();
        true
    }
}
pub(crate) unsafe fn guc_assign_cb(which: u32, extra: *const c_void) {
    unsafe {
        match which {
            0 => *sift_core_test_guc_var(120).cast::<i32>() = 0,
            1 => *sift_core_test_guc_var(121).cast::<i32>() = 0,
            2 => {
                if !extra.is_null() {
                    ARMED_CRASH_POINT.store(*(extra.cast::<i32>()), Ordering::Relaxed);
                }
            }
            _ => {}
        }
    }
}
fn reg_guc(kind: u32, var_id: u32, name: &str, desc: &'static CStr, mut a: TestMemory) {
    let cn = CString::new(name).unwrap_or_default();
    let mut eb = SiftErrBuf::default();
    a.n0 = 7;
    a.n1 = kind;
    a.n2 = var_id;
    a.p0 = cn.as_ptr().cast_mut().cast();
    a.p1 = desc.as_ptr().cast_mut().cast();
    let _ = crate::crt::test::checked(unsafe { a.call(&mut eb) });
}
fn reg_bool(var_id: u32, name: &str, desc: &'static CStr, boot: bool) {
    let a = pg_leaf!(TestMemory; b0: boot);
    reg_guc(0, var_id, name, desc, a);
}
struct RegIntArgs<'a0> {
    var_id: u32,
    name: &'a0 str,
    desc: &'static CStr,
    boot: i32,
    lo: i32,
    hi: i32,
    flags: u32,
    assign: u64,
}
fn reg_int(
    RegIntArgs {
        var_id,
        name,
        desc,
        boot,
        lo,
        hi,
        flags,
        assign,
    }: RegIntArgs<'_>,
) {
    let a = pg_leaf!(TestMemory; n3: flags, n2: 0, n1: 0, n0: 0, u0: assign, i2: i64::from(hi), i1: i64::from(lo), i0: i64::from(boot));
    reg_guc(1, var_id, name, desc, a);
}
fn reg_real(var_id: u32, name: &str, desc: &'static CStr, boot: f64, lo: f64, hi: f64) {
    let a = pg_leaf!(TestMemory; u2: hi.to_bits(), u1: lo.to_bits(), u0: boot.to_bits());
    reg_guc(2, var_id, name, desc, a);
}
fn reg_string(var_id: u32, name: &str, desc: &'static CStr) {
    reg_guc(3, var_id, name, desc, TestMemory::default());
}
pub fn sift_crash_point_gucs() {
    reg_string(
        119,
        "sift.test_crash_point",
        c"Testing: SIGKILL, the WAL flushed, at the first pass of the crash point of this tag (empty = none).",
    );
}
pub fn sift_store_test_init() {
    let bools: &[(u32, &str, &CStr)] = &[
        (
            41,
            "sift.test_no_heap_positions",
            c"Testing: promotions and merges take no positions from the heap, as 3.7.0 did.",
        ),
        (
            42,
            "sift.test_run_gap",
            c"Testing: every run a segment stream takes is followed by a page taken by another writer.",
        ),
        (
            43,
            "sift.test_crash_chain",
            c"Testing: the fault before the nth directory update comes after writing new chain pages.",
        ),
        (
            44,
            "sift.test_crash_worker",
            c"Testing: sift.test_crash_dir applies to background workers (on) or other processes (off).",
        ),
        (
            45,
            "sift.test_cut_with_standby",
            c"Testing: VACUUM cuts the file even while a standby streams.",
        ),
    ];
    for &(id, n, d) in bools {
        reg_bool(id, n, d, false);
    }
    let ints: &[(u32, &str, &CStr, i32, i32, i32, u64)] = &[
        (
            91,
            "sift.test_fail_pages",
            c"Testing: pages a promotion or merge writes before it fails (0 = never).",
            0,
            0,
            i32::MAX,
            0,
        ),
        (
            92,
            "sift.test_disk_blocks",
            c"Testing: blocks a relation file may grow to before extension fails (0 = never).",
            0,
            0,
            i32::MAX,
            0,
        ),
        (
            93,
            "sift.test_merge_max_kb",
            c"Testing: kB of segments one merge may read (0 = 16 GB).",
            0,
            0,
            i32::MAX,
            0,
        ),
        (
            94,
            "sift.test_room_segments",
            c"Testing: directory entries from which inserters merge (0 = 112).",
            0,
            0,
            SIFT_DIR_POLICY_MAX,
            0,
        ),
        (
            95,
            "sift.test_crash_dir",
            c"Testing: SIGKILL before (n) or after (-n) the nth directory update (0 = never).",
            0,
            i32::MIN,
            i32::MAX,
            1,
        ),
        (
            96,
            "sift.test_crash_kind",
            c"Testing: the fault of sift.test_crash_dir: 0 SIGKILL, 1 ERROR, 2 wait lock.",
            0,
            0,
            2,
            0,
        ),
        (
            97,
            "sift.test_crash_clear",
            c"Testing: SIGKILL after the nth segment cleared by VACUUM/fold (0 = never).",
            0,
            0,
            i32::MAX,
            2,
        ),
        (
            98,
            "sift.test_dir_flat_max",
            c"Testing: entries from which a directory is chained (0 = page capacity).",
            0,
            0,
            SIFT_DIR_FLAT_MAX,
            0,
        ),
        (
            99,
            "sift.test_dir_leaf_max",
            c"Testing: entries per leaf of a chained directory (0 = page capacity).",
            0,
            0,
            i32::MAX,
            0,
        ),
        (
            100,
            "sift.test_dir_root_max",
            c"Testing: leaves per root of a chained directory (0 = page capacity).",
            0,
            0,
            i32::MAX,
            0,
        ),
        (
            101,
            "sift.test_max_extents",
            c"Testing: extents a segment may use (0 = header page capacity).",
            0,
            0,
            i32::MAX,
            0,
        ),
    ];
    for &(id, n, d, b, lo, hi, asg) in ints {
        reg_int(RegIntArgs {
            var_id: id,
            name: n,
            desc: d,
            boot: b,
            lo,
            hi,
            flags: 0,
            assign: asg,
        });
    }
}
pub fn sift_handler_test_gucs() {
    reg_int(RegIntArgs {
        var_id: 51,
        name: "sift.grouped_min_df",
        desc: c"Testing: df from which a term's postings are GROUPED rather than LIST.",
        boot: SIFT_GROUPED_MIN_DF,
        lo: SIFT_INLINE_MAX + 1,
        hi: i32::MAX,
        flags: 0,
        assign: 0,
    });
    sift_store_test_init();
    sift_crash_point_gucs();
    let hbools_a: &[(u32, &str)] = &[
        (0, "sift.test_bitmap_no_visible"),
        (1, "sift.test_load_reap_late"),
        (2, "sift.test_create_format1"),
        (3, "sift.test_headered_strings"),
        (4, "sift.test_quiet_build_notice"),
        (5, "sift.test_lookup_reverse_dims"),
        (6, "sift.test_no_supersede"),
        (7, "sift.test_tombs_at_once"),
        (8, "sift.test_no_log_reap"),
        (9, "sift.test_no_log_hide"),
        (10, "sift.test_no_heapfree"),
        (11, "sift.test_hf_ignore_tombs"),
        (12, "sift.test_hf_ignore_stamp"),
        (13, "sift.test_supersede_scan"),
        (14, "sift.test_no_track"),
        (15, "sift.test_wbuf_narrow"),
        (16, "sift.test_no_roots"),
        (17, "sift.test_no_chain_root"),
        (18, "sift.test_progress_off"),
        (19, "sift.test_check_gate"),
        (20, "sift.test_alter_gate"),
        (21, "sift.test_step_gate"),
        (22, "sift.test_repair_gate"),
        (23, "sift.test_count_gate"),
        (24, "sift.test_cleanup_gate"),
    ];
    for &(id, n) in hbools_a {
        reg_bool(id, n, c"Testing GUC.", false);
    }
    let hbools_b = "25:stay_gate,26:shrink_gate,27:merge_gate,28:worker_gate,29:release_gate,30:export_gate,31:drop_gate,32:build_gate,33:par_gate,34:rebuild_gate,35:intern_gate,36:ahead_cold,37:space_error,38:scope_fail_cold_contrib,39:absorb_live_row,40:scope_force_dense";
    for item in hbools_b.split(',') {
        let (id_s, suf) = item.split_once(':').unwrap();
        reg_bool(
            id_s.parse().unwrap(),
            &format!("sift.test_{suf}"),
            c"Testing GUC.",
            false,
        );
    }
    let hints_unbounded = "56:run_docs,58:par_workers,59:range_pieces,60:build_worker_postings,61:range_bytes,63:load_publish,64:load_unit_bytes,65:load_segment_kb,66:vacuum_batch_bytes,68:segment_postings,69:vis_pause,70:clog_horizon,72:tail_wait_gate,73:bulkdelete_gate,75:blob_max,76:dict_max,78:page_text,79:fail_merge,82:worker_lease_ms,84:phase_gate,85:dead_windows,87:esc_buckets,89:preagg_cancel_runs,90:fail_relink_rewrite";
    for item in hints_unbounded.split(',') {
        let (id_s, suf) = item.split_once(':').unwrap();
        reg_int(RegIntArgs {
            var_id: id_s.parse().unwrap(),
            name: &format!("sift.test_{suf}"),
            desc: c"Testing GUC.",
            boot: 0,
            lo: 0,
            hi: i32::MAX,
            flags: 0,
            assign: 0,
        });
    }
    let hints_bounded: &[(u32, &str, i32, i32, i32, u32)] = &[
        (52, "sift.test_segfmt", 0, 0, SIFT_SEGFMT_FMT11_INT, 0),
        (
            53,
            "sift.test_prefix_gather",
            131_072,
            1,
            i32::MAX,
            GUC_UNIT_KB as u32,
        ),
        (54, "sift.test_rank_mode", -1, -1, 2, 0),
        (55, "sift.test_docdir_min_sb", 128, 1, i32::MAX, 0),
        (57, "sift.test_compact_parallel_workers", 0, 0, 16, 0),
        (62, "sift.test_bitmap_bulk_rows", 50, 0, i32::MAX, 0),
        (67, "sift.test_merge_fanin", 0, 0, 256, 0),
        (71, "sift.test_mutant", 0, 0, 4, 0),
        (74, "sift.test_vis_jitter_us", 0, 0, 1_000_000, 0),
        (77, "sift.test_pool_blocks", 0, 0, 60000, 0),
        (80, "sift.test_fail_who", 0, 0, 2, 0),
        (81, "sift.test_progress_gate", 0, 0, 10, 0),
        (83, "sift.test_space_crash", 0, 0, 6, 0),
        (
            86,
            "sift.test_build_peak",
            0,
            0,
            i32::MAX,
            GUC_UNIT_KB as u32,
        ),
        (
            88,
            "sift.test_fail_contrib_level",
            0,
            0,
            SIFT_CONTRIB_MAX_LEVELS + 1,
            0,
        ),
    ];
    for &(id, n, b, lo, hi, fl) in hints_bounded {
        reg_int(RegIntArgs {
            var_id: id,
            name: n,
            desc: c"Testing GUC.",
            boot: b,
            lo,
            hi,
            flags: fl,
            assign: 0,
        });
    }
}
pub fn sift_memtrack_define_test_gucs() {
    reg_real(
        118,
        "sift.test_mem_budget_scale",
        c"Testing: memory tracker budget scale factor.",
        1.0,
        0.0001,
        1000.0,
    );
    reg_bool(
        47,
        "sift.test_mem_kinds",
        c"Testing: keep kinds of context of largest tree.",
        false,
    );
    reg_bool(
        48,
        "sift.test_mem_trace",
        c"Testing: keep up to 256 samples per tracker.",
        false,
    );
    reg_bool(
        49,
        "sift.test_mem_check",
        c"Testing: enforce memory tracker budgets.",
        true,
    );
}
pub extern "C" fn sift_col_btree_test_gucs() {
    let ints: &[(u32, &str, i32, i32)] = &[
        (102, "sift.test_col_build_btree", 0, -1),
        (103, "sift.test_col_build_source_used", 0, 0),
        (104, "sift.test_col_build_spill_said", 0, 0),
        (105, "sift.test_col_choose_mutant", 0, 0),
        (106, "sift.test_col_btree_entries", 0, 0),
        (107, "sift.test_col_btree_visible", 0, 0),
        (108, "sift.test_col_btree_blocks", 0, 0),
        (109, "sift.test_col_pick_cache_blocks", -1, -1),
        (110, "sift.test_col_pick_entries", 0, 0),
        (111, "sift.test_col_pick_blocks", 0, 0),
        (112, "sift.test_col_pick_reads", 0, 0),
        (113, "sift.test_col_pick_random", 0, 0),
        (114, "sift.test_col_pick_spool_bytes", 0, 0),
        (115, "sift.test_col_pick_walk_bytes", 0, 0),
    ];
    for &(id, n, b, lo) in ints {
        reg_int(RegIntArgs {
            var_id: id,
            name: n,
            desc: c"Testing GUC.",
            boot: b,
            lo,
            hi: i32::MAX,
            flags: 0,
            assign: 0,
        });
    }
    reg_bool(
        46,
        "sift.test_col_btree_gate_open",
        c"Testing: btree gate mutant.",
        false,
    );
    reg_real(
        116,
        "sift.test_col_pick_random_us",
        c"Testing: random heap read cost (us).",
        80.0,
        -1.0,
        1e6,
    );
    reg_real(
        117,
        "sift.test_col_pick_seq_us",
        c"Testing: sequential heap read cost (us).",
        10.0,
        -1.0,
        1e6,
    );
}
