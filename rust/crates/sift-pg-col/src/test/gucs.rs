use crate::settings::{
    SIFT_COL_AUTO_MERGE_BUFFER_PCT, SIFT_COL_AUTO_MERGE_FRAGMENTATION, SIFT_COL_AUTO_MERGE_WAL_PCT,
    SIFT_COL_UNIT_FLOOR, sift_col_format_minor,
};
use core::ffi::{CStr, c_char, c_double, c_int};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicPtr, AtomicU64};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{GUC_NOT_IN_SAMPLE, GUC_UNIT_KB, PGC_SIGHUP, PGC_USERSET};
use sift_pg_base::pg::{externs as pg_externs, pg_try_call};
pub static SIFT_CSEG_DICT_BLOCKS: AtomicU64 = AtomicU64::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_workers: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_del_fold_gate: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_SPOOL_LAYER: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_SPOOL_CHUNK_ROWS: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_SPOOL_SHARE_KB: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_SPOOL_UNBOUNDED: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_SPOOL_USED_ROWS: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_SPOOL_EST_BYTES: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_SPOOL_RANGES: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_eq_sel_cnt: AtomicI64 = AtomicI64::new(0);
pub static SIFT_TEST_COL_BUILD_PEAK_KB: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_BUILD_PEAK_LOG: AtomicBool = AtomicBool::new(false);
pub static SIFT_TEST_COL_BUILD_RUNS: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_BUILD_RUNS_OVERLAP: AtomicBool = AtomicBool::new(false);
pub static SIFT_TEST_COL_BUILD_TABLE_BUFFERS: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_FAIL_SB: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_FROM_INDEX_FORCED: AtomicBool = AtomicBool::new(false);
pub static SIFT_TEST_COL_FROM_INDEX_MUTANT: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_FROM_INDEX_OFF: AtomicBool = AtomicBool::new(false);
pub static SIFT_TEST_COL_FROM_INDEX_USED: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_GAP_BLOCKS: AtomicI32 = AtomicI32::new(-1);
pub static SIFT_TEST_COL_MERGE_PAR_KB: AtomicI32 = AtomicI32::new(12288);
pub static SIFT_TEST_COL_MERGE_SLICES: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_merge_workers: AtomicI32 = AtomicI32::new(-1);
pub static SIFT_TEST_COL_OPEN: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_OPEN_KB: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_OPEN_MUTANT: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_OPEN_SINGLE: AtomicI32 = AtomicI32::new(-1);
pub static SIFT_TEST_COL_PARALLEL_ALWAYS: AtomicBool = AtomicBool::new(true);
pub static SIFT_TEST_COL_SEGMENT_KB: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_SPILL_BYTES: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_SPILL_ROWS: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_SPILL_RUN_KB: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_TEMP_FREE_KB: AtomicI32 = AtomicI32::new(-1);
pub static SIFT_TEST_COL_DICT_UNPACKED: AtomicBool = AtomicBool::new(false);
pub static SIFT_TEST_COL_GORDER_STRINGS: AtomicBool = AtomicBool::new(false);
pub static SIFT_TEST_COL_GORDER_UNPACKED: AtomicBool = AtomicBool::new(false);
pub static SIFT_TEST_COL_POINT_UNPACKED: AtomicBool = AtomicBool::new(false);
pub static SIFT_TEST_COL_POINT_UNROOTED: AtomicBool = AtomicBool::new(false);
pub static SIFT_TEST_COL_FLOOR_SBS: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_merge_error: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_merge_panic: AtomicBool = AtomicBool::new(false);
pub static SIFT_TEST_STREAM_WORKER_FAIL: AtomicBool = AtomicBool::new(false);
pub static SIFT_TEST_COL_PARTITION_KB: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_PASS_KB: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_record_partitions: AtomicBool = AtomicBool::new(true);
pub static SIFT_TEST_COL_SCOPE_MERGE_LIMIT: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_SCOPE_MERGES: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_member_hash_bits: AtomicI32 = AtomicI32::new(0);
pub static SIFT_TEST_COL_NO_PRESENT: AtomicBool = AtomicBool::new(false);
unsafe extern "C" {
    static mut sift_col_wbuf_ref: bool;
    static mut sift_col_wbuf_key_range: bool;
    static mut sift_col_auto_connect: bool;
    static mut sift_test_legacy_part_tail: bool;
    static mut sift_test_io_read_stream: bool;
    static mut sift_test_col_open_all: bool;
    static mut sift_test_col_gorder_seek: bool;
    static mut sift_test_conn_no_horizon: bool;
    static mut sift_test_col_gkept_fail: bool;
    static mut sift_test_col_verify_inval: bool;
    static mut sift_test_col_rel_inval: bool;
    static mut sift_test_col_net: bool;
    static mut sift_test_col_paranoid: bool;
    static mut sift_test_col_loose_inputs: bool;
    static mut sift_test_col_merge_eager: bool;
    static mut sift_test_col_gorder_noskip: bool;
    static mut sift_test_derived_change_audit: bool;
    static mut sift_test_scope_no_dsets: bool;
    static mut sift_test_scope_no_checkpoint_diff: bool;
    static mut sift_test_col_rollup_panic: c_int;
    static mut sift_test_col_gorder_rows: c_int;
    static mut sift_test_conn_fill: c_int;
    static mut sift_test_scope_sample_blocks: c_int;
    static mut sift_test_col_refresh_sleep_ms: c_int;
    static mut sift_test_col_jitter_us: c_int;
    static mut sift_test_col_read_fail: c_int;
    static mut sift_test_col_open_gate: c_int;
    static mut sift_test_col_track_gate: c_int;
    static mut sift_test_col_track_decided_gate: c_int;
    static mut sift_test_col_cut_record: c_int;
    static mut sift_test_col_gorder_ends: c_int;
    static mut sift_test_col_gorder_choice: c_int;
    static mut sift_test_col_log_max_read: c_int;
    static mut sift_col_unit_rows: c_int;
    static mut sift_col_connect_refresh_pct: c_int;
    static mut sift_col_scope_refresh_pct: c_int;
    static mut sift_test_check_owner_walks: c_int;
    static mut sift_test_check_base_walks: c_int;
    static mut sift_test_check_base_dirs: c_int;
    static mut sift_test_check_index_passes: c_int;
    static mut sift_test_check_heap_passes: c_int;
    static mut sift_test_check_rechecks: c_int;
    static mut sift_test_dsm_fail: *mut c_char;
    static mut sift_test_maint_crash: *mut c_char;
    static sift_test_col_open_stats: [c_char; 256];
    fn DefineCustomRealVariable(
        name: *const c_char,
        short_desc: *const c_char,
        long_desc: *const c_char,
        value_addr: *mut c_double,
        boot_value: c_double,
        min_value: c_double,
        max_value: c_double,
        context: c_int,
        flags: c_int,
        check_hook: Option<unsafe extern "C" fn()>,
        assign_hook: Option<unsafe extern "C" fn()>,
        show_hook: Option<unsafe extern "C" fn()>,
    );
}
static OPEN_STATS_UNUSED: AtomicPtr<c_char> = AtomicPtr::new(ptr::null_mut());
unsafe extern "C" fn show_open_stats() -> *const c_char {
    (&raw const sift_test_col_open_stats).cast()
}
fn reg_bool(name: &CStr, desc: &'static CStr, var: *mut bool, boot: bool) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            pg_externs::DefineCustomBoolVariable(
                name.as_ptr(),
                desc.as_ptr(),
                ptr::null(),
                var,
                boot,
                PGC_USERSET,
                GUC_NOT_IN_SAMPLE,
                None,
                None,
                None,
            )
        })
    }
}
fn reg_int(
    name: &CStr,
    desc: &'static CStr,
    var: *mut c_int,
    bounds: (i64, i64, i64),
    flags: (bool, bool),
) -> Result<(), SiftError> {
    let (boot, min, max) = bounds;
    let (unit_kb, sighup) = flags;
    unsafe {
        pg_try_call(|| {
            pg_externs::DefineCustomIntVariable(
                name.as_ptr(),
                desc.as_ptr(),
                ptr::null(),
                var,
                boot as c_int,
                min as c_int,
                if max != 0 { max as c_int } else { c_int::MAX },
                if sighup { PGC_SIGHUP } else { PGC_USERSET },
                (if unit_kb { GUC_UNIT_KB } else { 0 }) | GUC_NOT_IN_SAMPLE,
                None,
                None,
                None,
            )
        })
    }
}
fn reg_real(
    name: &CStr,
    desc: &'static CStr,
    var: *mut c_double,
    boot: f64,
    min: f64,
    max: f64,
) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            DefineCustomRealVariable(
                name.as_ptr(),
                desc.as_ptr(),
                ptr::null(),
                var,
                boot,
                min,
                max,
                PGC_USERSET,
                GUC_NOT_IN_SAMPLE,
                None,
                None,
                None,
            )
        })
    }
}
fn reg_str(name: &CStr, desc: &'static CStr, var: *mut *mut c_char, show_id: i64) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            pg_externs::DefineCustomStringVariable(
                name.as_ptr(),
                desc.as_ptr(),
                ptr::null(),
                if show_id == 1 { OPEN_STATS_UNUSED.as_ptr() } else { var },
                c"".as_ptr(),
                PGC_USERSET,
                GUC_NOT_IN_SAMPLE,
                None,
                None,
                if show_id == 1 { Some(show_open_stats) } else { None },
            )
        })
    }
}
fn register_bool_gucs() -> Result<(), SiftError> {
    let bools: &[(&CStr, &CStr, *mut bool, bool)] = &[
        (c"sift.test_legacy_part_tail", c"Testing: new Format 2 relations store tail pointers in the manifest instead of in PartTail pages.", &raw mut sift_test_legacy_part_tail, false),
        (c"sift.test_io_read_stream", c"Testing: off, the blocks of a part are read one ReadBuffer after another in the order a ReadStream would ask for them (the answers are the same).", &raw mut sift_test_io_read_stream, true),
        (c"sift.test_col_open_all", c"Testing: a scan opens every segment of the index, not only those of the partitions that may hold the keys its conditions confine it to (the answer is the same).", &raw mut sift_test_col_open_all, false),
        (c"sift.test_col_merge_panic", c"Testing: a column merge (promotion excepted) PANICs after it wrote the new segment, before it replaces the old ones.", sift_test_col_merge_panic.as_ptr(), false),
        (c"sift.test_stream_worker_fail", c"Testing: a worker thread of a parallel streamed fold panics at its first batch.", SIFT_TEST_STREAM_WORKER_FAIL.as_ptr(), false),
        (c"sift.test_col_record_partitions", c"Testing: a merge of a key-cut index records no partitions in the directory (an index as 5.0 wrote it); sift_col_adopt_partitions records them.", sift_test_col_record_partitions.as_ptr(), true),
        (c"sift.test_col_gorder_seek", c"Testing: every chunk of an order array is written seekable (a fence key every 32 entries), whatever its bytes.", &raw mut sift_test_col_gorder_seek, false),
        (c"sift.test_conn_no_horizon", c"Testing: the fill of the found flags of a connected index writes stamps without the insert horizon of the parent, as the segments written before it have.", &raw mut sift_test_conn_no_horizon, false),
        (c"sift.test_col_gkept_fail", c"Testing: extending the kept order of the write buffer's rows fails after its new arrays are made and before the order takes them.", &raw mut sift_test_col_gkept_fail, false),
        (c"sift.test_col_verify_inval", c"Testing: the heap check of sift.col_verify invalidates the index's relcache entry (what another session's VACUUM or ANALYZE does) at every tuple.", &raw mut sift_test_col_verify_inval, false),
        (c"sift.test_col_rel_inval", c"Testing: a sift_col build and the recheck of the rows a leaf cannot store invalidate the index's relcache entry (what a lock taken while they run may do) at every tuple.", &raw mut sift_test_col_rel_inval, false),
        (c"sift.test_col_net", c"Testing: VACUUM writes the pre-aggregates net of their dead rows for the dirty units of a sift_col index (off: the units are read net of the dead rows by sift.agg_dead_delta).", &raw mut sift_test_col_net, true),
        (c"sift.test_col_paranoid", c"Testing: a column scan checks the rows on all-visible pages against the heap too and logs the ones the snapshot does not see.", &raw mut sift_test_col_paranoid, false),
        (c"sift.test_col_point_unpacked", c"Testing: the point directories are written as tables of slots (column format minor 33), not as packed tables (minor 35).", SIFT_TEST_COL_POINT_UNPACKED.as_ptr(), false),
        (c"sift.test_col_loose_inputs", c"Testing: a merge reads every keyed input as cut another way: its rows are loaded and sorted, or sorted by the sort that spills, and none is a stream.", &raw mut sift_test_col_loose_inputs, false),
        (c"sift.test_col_merge_eager", c"Testing: a merge of streams reads the first unit of every input before its first row, as before an input waited for the key range of its rows.", &raw mut sift_test_col_merge_eager, false),
        (c"sift.test_col_gorder_strings", c"Testing: the global order of a text leaf keeps a copy of its strings (as before column format minor 42), not the dictionary codes of them.", SIFT_TEST_COL_GORDER_STRINGS.as_ptr(), false),
        (c"sift.test_col_gorder_unpacked", c"Testing: the chunks of a global order code their addresses with 9 bits of offset (as before column format minor 38), not the bits of the largest offset of the chunk.", SIFT_TEST_COL_GORDER_UNPACKED.as_ptr(), false),
        (c"sift.test_col_gorder_noskip", c"Testing: an OFFSET over a global order walks the entries it throws away.", &raw mut sift_test_col_gorder_noskip, false),
        (c"sift.test_col_dict_unpacked", c"Testing: the order of a dictionary searched in place takes 32 bits a code (as before column format minor 39), not the bits of a code.", SIFT_TEST_COL_DICT_UNPACKED.as_ptr(), false),
        (c"sift.test_col_point_unrooted", c"Testing: the header and records of the point directories precede the tables (as before column format minor 37), not follow them.", SIFT_TEST_COL_POINT_UNROOTED.as_ptr(), false),
        (c"sift.test_col_from_index_off", c"Testing: REINDEX reads the heap even when the index they replace could give the rows.", SIFT_TEST_COL_FROM_INDEX_OFF.as_ptr(), false),
        (c"sift.test_col_from_index_forced", c"Testing: REINDEX takes the rows from the index it replaces whenever it can, whatever the choice of the build prices.", SIFT_TEST_COL_FROM_INDEX_FORCED.as_ptr(), false),
        (c"sift.test_col_build_peak_log", c"Testing: a sift_col build logs its largest memory contexts each time its peak grows by a MB.", SIFT_TEST_COL_BUILD_PEAK_LOG.as_ptr(), false),
        (c"sift.test_col_parallel_always", c"Testing: a parallel sift_col build with key_cut launches its workers whatever its merge costs (off: only when the merge is made in slices).", SIFT_TEST_COL_PARALLEL_ALWAYS.as_ptr(), true),
        (c"sift.test_col_build_runs_overlap", c"Testing: a sift_col build with key_cut writes the runs of the table's order, which overlap in the key, to leave a rewrite to do.", SIFT_TEST_COL_BUILD_RUNS_OVERLAP.as_ptr(), false),
        (c"sift.test_col_no_present", c"Testing: a sift_col build writes no presence leaf for the jsonb documents (the layout of an index made before 4.2).", SIFT_TEST_COL_NO_PRESENT.as_ptr(), false),
        (c"sift.test_col_wbuf_ref", c"Testing: a row goes to the write buffer as a reference to its heap tuple, not as its values.", &raw mut sift_col_wbuf_ref, true),
        (c"sift.test_col_wbuf_key_range", c"Testing: the pages of the write buffers of an integer key_cut index hold the range of their keys.", &raw mut sift_col_wbuf_key_range, true),
        (c"sift.test_col_auto_connect", c"Testing: CREATE INDEX connects an index to the sift_col indexes its foreign keys reference.", &raw mut sift_col_auto_connect, true),
        (c"sift.test_derived_change_audit", c"Testing: a derived refresh checks again each source it took for unchanged since the last complete refresh, and fails if one changed.", &raw mut sift_test_derived_change_audit, false),
        (c"sift.test_scope_no_dsets", c"Testing: build scope summaries without SIFT_SMETA_DSETS (legacy summary without distinct sets).", &raw mut sift_test_scope_no_dsets, false),
        (c"sift.test_scope_no_checkpoint_diff", c"Testing: a scope refresh whose journals cannot name the pair changes does not compare the pair checkpoint of the summary with the live pairs, and rebuilds the summary.", &raw mut sift_test_scope_no_checkpoint_diff, false),
    ];
    for &(name, desc, var, boot) in bools {
        reg_bool(name, desc, var, boot)?;
    }
    Ok(())
}
fn register_int_gucs() -> Result<(), SiftError> {
    const IMAX: i64 = i32::MAX as i64;
    let ints: &[(&CStr, &CStr, *mut c_int, i64, i64, i64, bool, bool)] = &[
        (c"sift.test_col_rollup_panic", c"Testing: the rollup refresh worker PANICs after it wrote the new segment, before it replaces the old one (1 = yes). Set it in postgresql.conf: the worker reads no session setting.", &raw mut sift_test_col_rollup_panic, 0, 0, 1, false, true),
        (c"sift.test_col_merge_error", c"Testing: a column merge (promotion excepted) fails after it wrote the new segment, before it replaces the old ones: 1 = with an error, 2 = as a worker that the operator shut down.", sift_test_col_merge_error.as_ptr(), 0, 0, 2, false, false),
        (c"sift.test_col_gorder_rows", c"Testing: 1024 writes the global order with the chunks of column format minor 21 (1,024 entries), 0 the current ones (512).", &raw mut sift_test_col_gorder_rows, 0, 0, 1024, false, false),
        (c"sift.test_conn_fill", c"Testing: how the fill of the found flags of a connected index knows the keys of the parent: 1 reads the parent, 2 probes its btree, 0 takes the cheaper.", &raw mut sift_test_conn_fill, 0, 0, 2, false, false),
        (c"sift.test_scope_sample_blocks", c"Testing: the blocks a table needs for the build of a scope index to estimate the multiplicity of its scopes from a sample first (0 = 2,048).", &raw mut sift_test_scope_sample_blocks, 0, 0, 1_048_576, false, false),
        (c"sift.test_member_hash_bits", c"Testing: the low bits kept of the word the journal of a scope relation records for a text, varchar or uuid member (0 = all 64), to make members collide.", sift_test_member_hash_bits.as_ptr(), 0, 0, 64, false, false),
        (c"sift.test_col_floor_sbs", c"Testing: the superblocks a promotion or merge must reach for sift.col_unit_floor to apply (0 = 16).", SIFT_TEST_COL_FLOOR_SBS.as_ptr(), 0, 0, 1000, false, false),
        (c"sift.test_col_refresh_sleep_ms", c"Testing: the refresh of a segment (sift.col_refresh, the rollup worker) sleeps this long after the new segment is written and before it replaces the old one (0 = no).", &raw mut sift_test_col_refresh_sleep_ms, 0, 0, 60000, false, false),
        (c"sift.test_col_scan_jitter_us", c"Testing: a column scan sleeps up to this many microseconds at the points where VACUUM or DML can interleave (0 = no).", &raw mut sift_test_col_jitter_us, 0, 0, 1_000_000, false, false),
        (c"sift.test_col_read_fail", c"Testing: the read of the values of a Format 1 column leaf this many reads from now fails once it began (0 = none).", &raw mut sift_test_col_read_fail, 0, 0, 0, false, false),
        (c"sift.test_col_open_gate", c"Testing: a column scan waits, right after it read the directory, for the advisory lock of this number (0 = no gate).", &raw mut sift_test_col_open_gate, 0, 0, 0, false, false),
        (c"sift.test_col_track_gate", c"Testing: the install of the change-tracking triggers of a log waits for the advisory lock of this number before it asks for anything of the table (0 = no gate).", &raw mut sift_test_col_track_gate, 0, 0, 0, false, false),
        (c"sift.test_col_track_decided_gate", c"Testing: the install of the change-tracking triggers of a log waits for the advisory lock of this number after it decided whether the table may be asked for the stronger lock, and before it acts on that (0 = no gate).", &raw mut sift_test_col_track_decided_gate, 0, 0, 0, false, false),
        (c"sift.test_col_del_fold_gate", c"Testing: a locked fold of the pending deletes of a sift_col index waits for the advisory lock of this number after it located their rows, before it decides which deletes found none wait (0 = no gate).", sift_test_col_del_fold_gate.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_cut_record", c"Testing: a segment cut by a key is written without the record of its cut (1: with the flag of the cut, as before SIFT_SEG_CUTREC; 2: without it, as 4.3 and older).", &raw mut sift_test_col_cut_record, 0, 0, 2, false, false),
        (c"sift.test_col_gorder_ends", c"Testing: the entries a block of the ends only keeps at each end (0: 4096).", &raw mut sift_test_col_gorder_ends, 0, 0, 4096, false, false),
        (c"sift.test_col_gorder_choice", c"Testing: the global orders of the build's own choice of leaves keep the ends of the segment (1) or all of it (2), whatever the zones say (0: sift_cgord_pay decides).", &raw mut sift_test_col_gorder_choice, 0, 0, 2, false, false),
        (c"sift.test_col_workers", c"Testing: parallel workers the last sift_col build of this session launched.", sift_test_col_workers.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_from_index_mutant", c"Testing: a defect in the build from the replaced index (1: the write buffers are left out).", SIFT_TEST_COL_FROM_INDEX_MUTANT.as_ptr(), 0, 0, 1, false, false),
        (c"sift.test_col_from_index_used", c"Testing: 1 when the last sift_col build of this session took its rows from the index it replaces, 0 when it read the heap.", SIFT_TEST_COL_FROM_INDEX_USED.as_ptr(), 0, 0, 1, false, false),
        (c"sift.test_col_build_table_buffers", c"Testing: the buffers of the table (any fork) the last sift_col build of this session accessed, as the statistics count them, from its start to its end.", SIFT_TEST_COL_BUILD_TABLE_BUFFERS.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_build_peak_kb", c"Testing: kB of memory the last sift_col build of this session held above what the backend started it with, at its peak.", SIFT_TEST_COL_BUILD_PEAK_KB.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_fail_sb", c"Testing: the participant of a sift_col build that takes this superblock (1 = the first) fails (0 = none).", SIFT_TEST_COL_FAIL_SB.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_merge_par_kb", c"Testing: kB of segments from which a merge outside a build is made by the workers of the backend.", SIFT_TEST_COL_MERGE_PAR_KB.as_ptr(), 12288, 0, 0, false, false),
        (c"sift.test_col_merge_workers", c"Testing: workers that merge the segments of a parallel sift_col build (-1 = those that built them, 0 = the leader alone).", sift_test_col_merge_workers.as_ptr(), -1, -1, 0, false, false),
        (c"sift.test_col_merge_slices", c"Testing: slices the participants of the last parallel sift_col build merged in (0 = one process merged).", SIFT_TEST_COL_MERGE_SLICES.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_scope_merges", c"Testing: merges of scope segments this session has written.", SIFT_TEST_COL_SCOPE_MERGES.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_scope_merge_limit", c"Testing: the merge of scope segments after this many of them (sift.test_col_scope_merges) stops with an error (0 = no limit).", SIFT_TEST_COL_SCOPE_MERGE_LIMIT.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_temp_free_kb", c"Testing: kB of disk the temporary files of a sift_col build by key ranges may use, instead of what the temporary tablespaces have free (-1 = the disk).", SIFT_TEST_COL_TEMP_FREE_KB.as_ptr(), -1, -1, IMAX, true, false),
        (c"sift.test_col_gap_blocks", c"Testing: blocks a parallel sift_col build reserves in front of its segments for the merge (-1 = by the statistics, 0 = none).", SIFT_TEST_COL_GAP_BLOCKS.as_ptr(), -1, -1, 0, false, false),
        (c"sift.test_col_segment_kb", c"Testing: kB of memory a sift_col build's segment writer holds before the segment is cut (0 = by maintenance_work_mem; a merge honors it too, but the one that ends a parallel build).", SIFT_TEST_COL_SEGMENT_KB.as_ptr(), 0, 0, IMAX, true, false),
        (c"sift.test_col_partition_kb", c"Testing: kB a partition of the rewrite and the merge of a sift_col index is cut at (0 = by maintenance_work_mem and sift.vacuum_rewrite_limit).", SIFT_TEST_COL_PARTITION_KB.as_ptr(), 0, 0, IMAX, true, false),
        (c"sift.test_col_pass_kb", c"Testing: kB of overlapping runs a pass of their rewrite takes (0 = sixteen times maintenance_work_mem).", SIFT_TEST_COL_PASS_KB.as_ptr(), 0, 0, IMAX, true, false),
        (c"sift.test_col_spill_run_kb", c"Testing: kB of memory a run of a sift_col build by key ranges may take (0 = its share of maintenance_work_mem).", SIFT_TEST_COL_SPILL_RUN_KB.as_ptr(), 0, 0, IMAX, true, false),
        (c"sift.test_col_spill_bytes", c"Testing: bytes the temporary files of the last sift_col build by key ranges of this session took.", SIFT_TEST_COL_SPILL_BYTES.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_open", c"Testing: open units of a sift_col build (-1 none, 0 as the build decides, 1 every range of the key is an open unit whatever room the temporary files have).", SIFT_TEST_COL_OPEN.as_ptr(), 0, -1, 1, false, false),
        (c"sift.test_col_open_mutant", c"Testing: a defect in the open units of a sift_col build (1 a value joins the unit of another, 2 the rows left when the scan ends are lost, 3 a unit is written twice, 4 the cap of the open units is not looked at).", SIFT_TEST_COL_OPEN_MUTANT.as_ptr(), 0, 0, 4, false, false),
        (c"sift.test_col_open_kb", c"Testing: kB the open units of a sift_col build may hold (0 = the memory of the first run).", SIFT_TEST_COL_OPEN_KB.as_ptr(), 0, 0, IMAX, true, false),
        (c"sift.test_col_open_single", c"Testing: the most values of the key that have an open unit of their own (-1 = half the ranges).", SIFT_TEST_COL_OPEN_SINGLE.as_ptr(), -1, -1, 1_000_000, false, false),
        (c"sift.test_col_spill_rows", c"Testing: rows the temporary files of the last sift_col build by key ranges of this session hold.", SIFT_TEST_COL_SPILL_ROWS.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_spool_layer", c"Testing: the layer over the cascade codecs of the chunks of a sift_col build by key ranges (0 = chosen from a sample, 1 cascade alone, 2 lz4, 3 zstd, 4 no compression).", SIFT_TEST_COL_SPOOL_LAYER.as_ptr(), 0, 0, 4, false, false),
        (c"sift.test_col_spool_chunk_rows", c"Testing: rows of a chunk of the temporary files of a sift_col build by key ranges (0 = from the memory the build gives them).", SIFT_TEST_COL_SPOOL_CHUNK_ROWS.as_ptr(), 0, 0, 1 << 20, false, false),
        (c"sift.test_col_spool_share_kb", c"Testing: kB of memory the chunks of all the key ranges of a sift_col build may hold, instead of the build's budget (0 = the budget).", SIFT_TEST_COL_SPOOL_SHARE_KB.as_ptr(), 0, 0, IMAX, true, false),
        (c"sift.test_col_spool_unbounded", c"Testing: the chunks of a sift_col build by key ranges are as large as they can be and no memory limit writes them (a build that ignores its share).", SIFT_TEST_COL_SPOOL_UNBOUNDED.as_ptr(), 0, 0, 1, false, false),
        (c"sift.test_col_spool_used_rows", c"Testing: rows of a chunk of the last sift_col build by key ranges of this session (0 = its rows went to packed files).", SIFT_TEST_COL_SPOOL_USED_ROWS.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_spool_ranges", c"Testing: key ranges of the last sift_col build by key ranges of this session (each has a spool of chunks).", SIFT_TEST_COL_SPOOL_RANGES.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_spool_est_bytes", c"Testing: bytes the last sift_col build by key ranges of this session priced its chunks at.", SIFT_TEST_COL_SPOOL_EST_BYTES.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_log_max_read", c"Testing: the newest column format whose tombstone log a sift_col index opens (0 = the build's own); a log of a newer format is refused.", &raw mut sift_test_col_log_max_read, 0, 0, 0, false, false),
        (c"sift.test_col_build_runs", c"Testing: runs a sift_col build with key_cut keeps before it merges some (0 = the default).", SIFT_TEST_COL_BUILD_RUNS.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_format_minor", c"Testing: the column format minor of the segments written (the default is the newest).", sift_col_format_minor.as_ptr(), 15, 3, 15, false, false),
        (c"sift.test_col_unit_rows", c"Testing: the rows a key-cut unit aims at (0 = the rows of 256 average heap pages).", &raw mut sift_col_unit_rows, 0, 0, 1 << 20, false, false),
        (c"sift.test_col_unit_floor", c"Testing: rows per unit below which a promotion or overlay merge cuts by TID range (0 = a unit per superblock).", SIFT_COL_UNIT_FLOOR.as_ptr(), 2048, 0, 1 << 20, false, false),
        (c"sift.test_col_conn_refresh_pct", c"Testing: percent of the parent rows whose keys changed from which a connection is stale.", &raw mut sift_col_connect_refresh_pct, 10, 0, 100, false, false),
        (c"sift.test_col_scope_refresh_pct", c"Testing: percent of the scope pairs changed from which the scope segments are stale.", &raw mut sift_col_scope_refresh_pct, 10, 0, 100, false, false),
        (c"sift.test_check_owner_walks", c"Testing: walks of the blocks of a relation of format major 2 the sift.check calls of this session made (set 0 before).", &raw mut sift_test_check_owner_walks, 0, 0, 0, false, false),
        (c"sift.test_check_base_walks", c"Testing: walks of the manifest of a base the sift.check calls of this session made for the deletion vectors of packed pre-aggregates (set 0 before).", &raw mut sift_test_check_base_walks, 0, 0, 0, false, false),
        (c"sift.test_check_base_dirs", c"Testing: granule directories of base parts the sift.check calls of this session read for the deletion vectors of packed pre-aggregates (set 0 before).", &raw mut sift_test_check_base_dirs, 0, 0, 0, false, false),
        (c"sift.test_check_index_passes", c"Testing: passes over the index the heap checks of sift.check of this session made (set 0 before).", &raw mut sift_test_check_index_passes, 0, 0, 0, false, false),
        (c"sift.test_check_heap_passes", c"Testing: passes over the heap the heap checks of sift.check of this session made (set 0 before).", &raw mut sift_test_check_heap_passes, 0, 0, 0, false, false),
        (c"sift.test_check_rechecks", c"Testing: heap addresses above the kept set that the heap checks of sift.check of this session found in the index by address (set 0 before).", &raw mut sift_test_check_rechecks, 0, 0, 0, false, false),
    ];
    for &(name, desc, var, boot, min, max, ukb, sighup) in ints {
        reg_int(name, desc, var, (boot, min, max), (ukb, sighup))?;
    }
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_test_gucs(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            register_bool_gucs()?;
            register_int_gucs()?;
            reg_real(
                c"sift.test_col_merge_frag",
                c"Testing: units listed per superblock from which a sift_col index is fragmented.",
                SIFT_COL_AUTO_MERGE_FRAGMENTATION.as_ptr().cast(),
                2.0,
                1.0,
                1000.0,
            )?;
            reg_real(
                c"sift.test_col_merge_wal_pct",
                c"Testing: percent of max_wal_size one pass of the merge of the overlays may write (0 = no share).",
                SIFT_COL_AUTO_MERGE_WAL_PCT.as_ptr().cast(),
                5.0,
                0.0,
                100.0,
            )?;
            reg_real(
                c"sift.test_col_merge_buf_pct",
                c"Testing: percent of its rows the write buffer holds above which it is due.",
                SIFT_COL_AUTO_MERGE_BUFFER_PCT.as_ptr().cast(),
                1.0,
                0.0,
                100.0,
            )?;
            reg_str(
            c"sift.test_dsm_fail",
            c"Testing: the shared tables whose name has one of these parts (comma separated; bgworker: before a part: background workers only) cannot be made, as when /dev/shm is full.",
            &raw mut sift_test_dsm_fail,
            0,
        )?;
            reg_str(
            c"sift.test_maint_crash",
            c"Testing: index relation name whose background maintenance step calls abort() to simulate a server crash.",
            &raw mut sift_test_maint_crash,
            0,
        )?;
            reg_str(
                c"sift.test_col_open_stats",
                c"Testing: what the last sift_col build by open units did.",
                ptr::null_mut(),
                1,
            )?;
            Ok(())
        })
    }
}
