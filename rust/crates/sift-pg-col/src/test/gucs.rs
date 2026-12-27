use crate::leaves::{pg_leaf, testing};
use crate::settings::{
    sift_col_auto_merge_buffer_pct, sift_col_auto_merge_fragmentation, sift_col_auto_merge_wal_pct,
    sift_col_format_minor, sift_col_unit_floor,
};
use core::ffi::{CStr, c_char, c_double, c_int};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU64};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[unsafe(no_mangle)]
pub static sift_cseg_dict_blocks: AtomicU64 = AtomicU64::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_workers: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_del_fold_gate: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_spool_layer: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_spool_chunk_rows: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_spool_share_kb: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_spool_unbounded: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_spool_used_rows: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_spool_est_bytes: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_spool_ranges: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_eq_sel_cnt: AtomicI64 = AtomicI64::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_build_peak_kb: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_build_peak_log: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static sift_test_col_build_runs: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_build_runs_overlap: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static sift_test_col_build_table_buffers: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_fail_sb: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_from_index_forced: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static sift_test_col_from_index_mutant: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_from_index_off: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static sift_test_col_from_index_used: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_gap_blocks: AtomicI32 = AtomicI32::new(-1);
#[unsafe(no_mangle)]
pub static sift_test_col_merge_par_kb: AtomicI32 = AtomicI32::new(12288);
#[unsafe(no_mangle)]
pub static sift_test_col_merge_slices: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_merge_workers: AtomicI32 = AtomicI32::new(-1);
#[unsafe(no_mangle)]
pub static sift_test_col_open: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_open_kb: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_open_mutant: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_open_single: AtomicI32 = AtomicI32::new(-1);
#[unsafe(no_mangle)]
pub static sift_test_col_parallel_always: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_test_col_segment_kb: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_spill_bytes: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_spill_rows: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_spill_run_kb: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_temp_free_kb: AtomicI32 = AtomicI32::new(-1);
#[unsafe(no_mangle)]
pub static sift_test_col_dict_unpacked: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static sift_test_col_gorder_strings: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static sift_test_col_gorder_unpacked: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static sift_test_col_point_unpacked: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static sift_test_col_point_unrooted: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static sift_test_col_floor_sbs: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_merge_error: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_merge_panic: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static sift_test_col_partition_kb: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_pass_kb: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_record_partitions: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_test_col_scope_merge_limit: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_scope_merges: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_member_hash_bits: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_col_no_present: AtomicBool = AtomicBool::new(false);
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
}
fn reg_bool(name: &CStr, desc: &'static CStr, var: *mut bool, boot: bool) -> Result<(), SiftError> {
    unsafe {
        pg_leaf!(
            testing::sift_cm_test_reg_bool,
            name.as_ptr(),
            desc.as_ptr(),
            var,
            boot
        )
    }
}
fn reg_int(
    name: &CStr,
    desc: &'static CStr,
    var: *mut c_int,
    boot: i64,
    min: i64,
    max: i64,
    unit_kb: bool,
    sighup: bool,
) -> Result<(), SiftError> {
    unsafe {
        pg_leaf!(
            testing::sift_cm_test_reg_int,
            name.as_ptr(),
            desc.as_ptr(),
            var,
            boot,
            min,
            max,
            sighup,
            unit_kb
        )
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
        pg_leaf!(
            testing::sift_cm_test_reg_real,
            name.as_ptr(),
            desc.as_ptr(),
            var,
            boot,
            min,
            max
        )
    }
}
fn reg_str(
    name: &CStr,
    desc: &'static CStr,
    var: *mut *mut c_char,
    show_id: i64,
) -> Result<(), SiftError> {
    unsafe {
        pg_leaf!(
            testing::sift_cm_test_reg_str,
            name.as_ptr(),
            desc.as_ptr(),
            show_id,
            var
        )
    }
}
fn register_bool_gucs() -> Result<(), SiftError> {
    let bools: &[(&CStr, &CStr, *mut bool, bool)] = &[
        (c"sift.test_legacy_part_tail", c"Testing: new Format 2 relations store tail pointers in the manifest instead of in PartTail pages.", &raw mut sift_test_legacy_part_tail, false),
        (c"sift.test_io_read_stream", c"Testing: off, the blocks of a part are read one ReadBuffer after another in the order a ReadStream would ask for them (the answers are the same).", &raw mut sift_test_io_read_stream, true),
        (c"sift.test_col_open_all", c"Testing: a scan opens every segment of the index, not only those of the partitions that may hold the keys its conditions confine it to (the answer is the same).", &raw mut sift_test_col_open_all, false),
        (c"sift.test_col_merge_panic", c"Testing: a column merge (promotion excepted) PANICs after it wrote the new segment, before it replaces the old ones.", sift_test_col_merge_panic.as_ptr(), false),
        (c"sift.test_col_record_partitions", c"Testing: a merge of a key-cut index records no partitions in the directory (an index as 5.0 wrote it); sift_col_adopt_partitions records them.", sift_test_col_record_partitions.as_ptr(), true),
        (c"sift.test_col_gorder_seek", c"Testing: every chunk of an order array is written seekable (a fence key every 32 entries), whatever its bytes.", &raw mut sift_test_col_gorder_seek, false),
        (c"sift.test_conn_no_horizon", c"Testing: the fill of the found flags of a connected index writes stamps without the insert horizon of the parent, as the segments written before it have.", &raw mut sift_test_conn_no_horizon, false),
        (c"sift.test_col_gkept_fail", c"Testing: extending the kept order of the write buffer's rows fails after its new arrays are made and before the order takes them.", &raw mut sift_test_col_gkept_fail, false),
        (c"sift.test_col_verify_inval", c"Testing: the heap check of sift.col_verify invalidates the index's relcache entry (what another session's VACUUM or ANALYZE does) at every tuple.", &raw mut sift_test_col_verify_inval, false),
        (c"sift.test_col_rel_inval", c"Testing: a sift_col build and the recheck of the rows a leaf cannot store invalidate the index's relcache entry (what a lock taken while they run may do) at every tuple.", &raw mut sift_test_col_rel_inval, false),
        (c"sift.test_col_net", c"Testing: VACUUM writes the pre-aggregates net of their dead rows for the dirty units of a sift_col index (off: the units are read net of the dead rows by sift.agg_dead_delta).", &raw mut sift_test_col_net, true),
        (c"sift.test_col_paranoid", c"Testing: a column scan checks the rows on all-visible pages against the heap too and logs the ones the snapshot does not see.", &raw mut sift_test_col_paranoid, false),
        (c"sift.test_col_point_unpacked", c"Testing: the point directories are written as tables of slots (column format minor 33), not as packed tables (minor 35).", sift_test_col_point_unpacked.as_ptr(), false),
        (c"sift.test_col_loose_inputs", c"Testing: a merge reads every keyed input as cut another way: its rows are loaded and sorted, or sorted by the sort that spills, and none is a stream.", &raw mut sift_test_col_loose_inputs, false),
        (c"sift.test_col_merge_eager", c"Testing: a merge of streams reads the first unit of every input before its first row, as before an input waited for the key range of its rows.", &raw mut sift_test_col_merge_eager, false),
        (c"sift.test_col_gorder_strings", c"Testing: the global order of a text leaf keeps a copy of its strings (as before column format minor 42), not the dictionary codes of them.", sift_test_col_gorder_strings.as_ptr(), false),
        (c"sift.test_col_gorder_unpacked", c"Testing: the chunks of a global order code their addresses with 9 bits of offset (as before column format minor 38), not the bits of the largest offset of the chunk.", sift_test_col_gorder_unpacked.as_ptr(), false),
        (c"sift.test_col_gorder_noskip", c"Testing: an OFFSET over a global order walks the entries it throws away.", &raw mut sift_test_col_gorder_noskip, false),
        (c"sift.test_col_dict_unpacked", c"Testing: the order of a dictionary searched in place takes 32 bits a code (as before column format minor 39), not the bits of a code.", sift_test_col_dict_unpacked.as_ptr(), false),
        (c"sift.test_col_point_unrooted", c"Testing: the header and records of the point directories precede the tables (as before column format minor 37), not follow them.", sift_test_col_point_unrooted.as_ptr(), false),
        (c"sift.test_col_from_index_off", c"Testing: REINDEX reads the heap even when the index they replace could give the rows.", sift_test_col_from_index_off.as_ptr(), false),
        (c"sift.test_col_from_index_forced", c"Testing: REINDEX takes the rows from the index it replaces whenever it can, whatever the choice of the build prices.", sift_test_col_from_index_forced.as_ptr(), false),
        (c"sift.test_col_build_peak_log", c"Testing: a sift_col build logs its largest memory contexts each time its peak grows by a MB.", sift_test_col_build_peak_log.as_ptr(), false),
        (c"sift.test_col_parallel_always", c"Testing: a parallel sift_col build with key_cut launches its workers whatever its merge costs (off: only when the merge is made in slices).", sift_test_col_parallel_always.as_ptr(), true),
        (c"sift.test_col_build_runs_overlap", c"Testing: a sift_col build with key_cut writes the runs of the table's order, which overlap in the key, to leave a rewrite to do.", sift_test_col_build_runs_overlap.as_ptr(), false),
        (c"sift.test_col_no_present", c"Testing: a sift_col build writes no presence leaf for the jsonb documents (the layout of an index made before 4.2).", sift_test_col_no_present.as_ptr(), false),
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
        (c"sift.test_col_floor_sbs", c"Testing: the superblocks a promotion or merge must reach for sift.col_unit_floor to apply (0 = 16).", sift_test_col_floor_sbs.as_ptr(), 0, 0, 1000, false, false),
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
        (c"sift.test_col_from_index_mutant", c"Testing: a defect in the build from the replaced index (1: the write buffers are left out).", sift_test_col_from_index_mutant.as_ptr(), 0, 0, 1, false, false),
        (c"sift.test_col_from_index_used", c"Testing: 1 when the last sift_col build of this session took its rows from the index it replaces, 0 when it read the heap.", sift_test_col_from_index_used.as_ptr(), 0, 0, 1, false, false),
        (c"sift.test_col_build_table_buffers", c"Testing: the buffers of the table (any fork) the last sift_col build of this session accessed, as the statistics count them, from its start to its end.", sift_test_col_build_table_buffers.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_build_peak_kb", c"Testing: kB of memory the last sift_col build of this session held above what the backend started it with, at its peak.", sift_test_col_build_peak_kb.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_fail_sb", c"Testing: the participant of a sift_col build that takes this superblock (1 = the first) fails (0 = none).", sift_test_col_fail_sb.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_merge_par_kb", c"Testing: kB of segments from which a merge outside a build is made by the workers of the backend.", sift_test_col_merge_par_kb.as_ptr(), 12288, 0, 0, false, false),
        (c"sift.test_col_merge_workers", c"Testing: workers that merge the segments of a parallel sift_col build (-1 = those that built them, 0 = the leader alone).", sift_test_col_merge_workers.as_ptr(), -1, -1, 0, false, false),
        (c"sift.test_col_merge_slices", c"Testing: slices the participants of the last parallel sift_col build merged in (0 = one process merged).", sift_test_col_merge_slices.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_scope_merges", c"Testing: merges of scope segments this session has written.", sift_test_col_scope_merges.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_scope_merge_limit", c"Testing: the merge of scope segments after this many of them (sift.test_col_scope_merges) stops with an error (0 = no limit).", sift_test_col_scope_merge_limit.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_temp_free_kb", c"Testing: kB of disk the temporary files of a sift_col build by key ranges may use, instead of what the temporary tablespaces have free (-1 = the disk).", sift_test_col_temp_free_kb.as_ptr(), -1, -1, IMAX, true, false),
        (c"sift.test_col_gap_blocks", c"Testing: blocks a parallel sift_col build reserves in front of its segments for the merge (-1 = by the statistics, 0 = none).", sift_test_col_gap_blocks.as_ptr(), -1, -1, 0, false, false),
        (c"sift.test_col_segment_kb", c"Testing: kB of memory a sift_col build's segment writer holds before the segment is cut (0 = by maintenance_work_mem; a merge honors it too, but the one that ends a parallel build).", sift_test_col_segment_kb.as_ptr(), 0, 0, IMAX, true, false),
        (c"sift.test_col_partition_kb", c"Testing: kB a partition of the rewrite and the merge of a sift_col index is cut at (0 = by maintenance_work_mem and sift.vacuum_rewrite_limit).", sift_test_col_partition_kb.as_ptr(), 0, 0, IMAX, true, false),
        (c"sift.test_col_pass_kb", c"Testing: kB of overlapping runs a pass of their rewrite takes (0 = sixteen times maintenance_work_mem).", sift_test_col_pass_kb.as_ptr(), 0, 0, IMAX, true, false),
        (c"sift.test_col_spill_run_kb", c"Testing: kB of memory a run of a sift_col build by key ranges may take (0 = its share of maintenance_work_mem).", sift_test_col_spill_run_kb.as_ptr(), 0, 0, IMAX, true, false),
        (c"sift.test_col_spill_bytes", c"Testing: bytes the temporary files of the last sift_col build by key ranges of this session took.", sift_test_col_spill_bytes.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_open", c"Testing: open units of a sift_col build (-1 none, 0 as the build decides, 1 every range of the key is an open unit whatever room the temporary files have).", sift_test_col_open.as_ptr(), 0, -1, 1, false, false),
        (c"sift.test_col_open_mutant", c"Testing: a defect in the open units of a sift_col build (1 a value joins the unit of another, 2 the rows left when the scan ends are lost, 3 a unit is written twice, 4 the cap of the open units is not looked at).", sift_test_col_open_mutant.as_ptr(), 0, 0, 4, false, false),
        (c"sift.test_col_open_kb", c"Testing: kB the open units of a sift_col build may hold (0 = the memory of the first run).", sift_test_col_open_kb.as_ptr(), 0, 0, IMAX, true, false),
        (c"sift.test_col_open_single", c"Testing: the most values of the key that have an open unit of their own (-1 = half the ranges).", sift_test_col_open_single.as_ptr(), -1, -1, 1_000_000, false, false),
        (c"sift.test_col_spill_rows", c"Testing: rows the temporary files of the last sift_col build by key ranges of this session hold.", sift_test_col_spill_rows.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_spool_layer", c"Testing: the layer over the cascade codecs of the chunks of a sift_col build by key ranges (0 = chosen from a sample, 1 cascade alone, 2 lz4, 3 zstd, 4 no compression).", sift_test_col_spool_layer.as_ptr(), 0, 0, 4, false, false),
        (c"sift.test_col_spool_chunk_rows", c"Testing: rows of a chunk of the temporary files of a sift_col build by key ranges (0 = from the memory the build gives them).", sift_test_col_spool_chunk_rows.as_ptr(), 0, 0, 1 << 20, false, false),
        (c"sift.test_col_spool_share_kb", c"Testing: kB of memory the chunks of all the key ranges of a sift_col build may hold, instead of the build's budget (0 = the budget).", sift_test_col_spool_share_kb.as_ptr(), 0, 0, IMAX, true, false),
        (c"sift.test_col_spool_unbounded", c"Testing: the chunks of a sift_col build by key ranges are as large as they can be and no memory limit writes them (a build that ignores its share).", sift_test_col_spool_unbounded.as_ptr(), 0, 0, 1, false, false),
        (c"sift.test_col_spool_used_rows", c"Testing: rows of a chunk of the last sift_col build by key ranges of this session (0 = its rows went to packed files).", sift_test_col_spool_used_rows.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_spool_ranges", c"Testing: key ranges of the last sift_col build by key ranges of this session (each has a spool of chunks).", sift_test_col_spool_ranges.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_spool_est_bytes", c"Testing: bytes the last sift_col build by key ranges of this session priced its chunks at.", sift_test_col_spool_est_bytes.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_log_max_read", c"Testing: the newest column format whose tombstone log a sift_col index opens (0 = the build's own); a log of a newer format is refused.", &raw mut sift_test_col_log_max_read, 0, 0, 0, false, false),
        (c"sift.test_col_build_runs", c"Testing: runs a sift_col build with key_cut keeps before it merges some (0 = the default).", sift_test_col_build_runs.as_ptr(), 0, 0, 0, false, false),
        (c"sift.test_col_format_minor", c"Testing: the column format minor of the segments written (the default is the newest).", sift_col_format_minor.as_ptr(), 15, 3, 15, false, false),
        (c"sift.test_col_unit_rows", c"Testing: the rows a key-cut unit aims at (0 = the rows of 256 average heap pages).", &raw mut sift_col_unit_rows, 0, 0, 1 << 20, false, false),
        (c"sift.test_col_unit_floor", c"Testing: rows per unit below which a promotion or overlay merge cuts by TID range (0 = a unit per superblock).", sift_col_unit_floor.as_ptr(), 2048, 0, 1 << 20, false, false),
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
        reg_int(name, desc, var, boot, min, max, ukb, sighup)?;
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
                sift_col_auto_merge_fragmentation.as_ptr().cast(),
                2.0,
                1.0,
                1000.0,
            )?;
            reg_real(
            c"sift.test_col_merge_wal_pct",
            c"Testing: percent of max_wal_size one pass of the merge of the overlays may write (0 = no share).",
            sift_col_auto_merge_wal_pct.as_ptr().cast(),
            5.0,
            0.0,
            100.0,
        )?;
            reg_real(
                c"sift.test_col_merge_buf_pct",
                c"Testing: percent of its rows the write buffer holds above which it is due.",
                sift_col_auto_merge_buffer_pct.as_ptr().cast(),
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
