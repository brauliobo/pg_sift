/*
 * col/am/options_test.c - SIFT_TESTING GUCs for the column access method
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "col/am/int.h"
#include "core/shm/dsmreg.h"
#include "col/f1/am.h"
#include "col/f1/build.h"
#include "col/f1/colspool.h"
#include "col/f1/conn/conn.h"
#include "col/f1/gorder/gorder.h"
#include "col/f1/point.h"
#include "col/f1/seg/seg.h"
#include "col/f2/del/delete.h"
#include "col/f2/derived/derived.h"
#include "col/f2/f2.h"
#include "col/f2/scope/scope.h"
#include "col/scope/scope.h"
#include "core/f1/lane.h"
#include "core/f2/io_stream.h"
#include "core/f2/meta.h"
#include "core/ops.h"
#include "core/test_guc.h"

static char *open_stats_unused;

static const char *
show_open_stats(void)
{
	return sift_test_col_open_stats;
}

static const SiftTestBoolGuc col_bool_gucs[] = {
	{"sift.test_legacy_part_tail", "Testing: new Format 2 relations store tail pointers in the manifest instead of in PartTail pages.", &sift_test_legacy_part_tail},
	{"sift.test_io_read_stream", "Testing: off, the blocks of a part are read one ReadBuffer after another in the order a ReadStream would ask for them (the answers are the same).", &sift_test_io_read_stream, true},
	{"sift.test_col_open_all", "Testing: a scan opens every segment of the index, not only those of the partitions that may hold the keys its conditions confine it to (the answer is the same).", &sift_test_col_open_all},
	{"sift.test_col_merge_panic", "Testing: a column merge (promotion excepted) PANICs after it wrote the new segment, before it replaces the old ones.", &sift_test_col_merge_panic},
	{"sift.test_col_record_partitions", "Testing: a merge of a key-cut index records no partitions in the directory (an index as 5.0 wrote it); sift_col_adopt_partitions records them.", &sift_test_col_record_partitions, true},
	{"sift.test_col_gorder_seek", "Testing: every chunk of an order array is written seekable (a fence key every 32 entries), whatever its bytes.", &sift_test_col_gorder_seek},
	{"sift.test_conn_no_horizon", "Testing: the fill of the found flags of a connected index writes stamps without the insert horizon of the parent, as the segments written before it have.", &sift_test_conn_no_horizon},
	{"sift.test_col_gkept_fail", "Testing: extending the kept order of the write buffer's rows fails after its new arrays are made and before the order takes them.", &sift_test_col_gkept_fail},
	{"sift.test_col_verify_inval", "Testing: the heap check of sift.col_verify invalidates the index's relcache entry (what another session's VACUUM or ANALYZE does) at every tuple.", &sift_test_col_verify_inval},
	{"sift.test_col_rel_inval", "Testing: a sift_col build and the recheck of the rows a leaf cannot store invalidate the index's relcache entry (what a lock taken while they run may do) at every tuple.", &sift_test_col_rel_inval},
	{"sift.test_col_net", "Testing: VACUUM writes the pre-aggregates net of their dead rows for the dirty units of a sift_col index (off: the units are read net of the dead rows by sift.agg_dead_delta).", &sift_test_col_net, true},
	{"sift.test_col_paranoid", "Testing: a column scan checks the rows on all-visible pages against the heap too and logs the ones the snapshot does not see.", &sift_test_col_paranoid},
	{"sift.test_col_point_unpacked", "Testing: the point directories are written as tables of slots (column format minor 33), not as packed tables (minor 35).", &sift_test_col_point_unpacked},
	{"sift.test_col_loose_inputs", "Testing: a merge reads every keyed input as cut another way: its rows are loaded and sorted, or sorted by the sort that spills, and none is a stream.", &sift_test_col_loose_inputs},
	{"sift.test_col_merge_eager", "Testing: a merge of streams reads the first unit of every input before its first row, as before an input waited for the key range of its rows.", &sift_test_col_merge_eager},
	{"sift.test_col_gorder_strings", "Testing: the global order of a text leaf keeps a copy of its strings (as before column format minor 42), not the dictionary codes of them.", &sift_test_col_gorder_strings},
	{"sift.test_col_gorder_unpacked", "Testing: the chunks of a global order code their addresses with 9 bits of offset (as before column format minor 38), not the bits of the largest offset of the chunk.", &sift_test_col_gorder_unpacked},
	{"sift.test_col_gorder_noskip", "Testing: an OFFSET over a global order walks the entries it throws away.", &sift_test_col_gorder_noskip},
	{"sift.test_col_dict_unpacked", "Testing: the order of a dictionary searched in place takes 32 bits a code (as before column format minor 39), not the bits of a code.", &sift_test_col_dict_unpacked},
	{"sift.test_col_point_unrooted", "Testing: the header and records of the point directories precede the tables (as before column format minor 37), not follow them.", &sift_test_col_point_unrooted},
	{"sift.test_col_from_index_off", "Testing: REINDEX reads the heap even when the index they replace could give the rows.", &sift_test_col_from_index_off},
	{"sift.test_col_from_index_forced", "Testing: REINDEX takes the rows from the index it replaces whenever it can, whatever the choice of the build prices.", &sift_test_col_from_index_forced},
	{"sift.test_col_build_peak_log", "Testing: a sift_col build logs its largest memory contexts each time its peak grows by a MB.", &sift_test_col_build_peak_log},
	{"sift.test_col_parallel_always", "Testing: a parallel sift_col build with key_cut launches its workers whatever its merge costs (off: only when the merge is made in slices).", &sift_test_col_parallel_always, true},
	{"sift.test_col_build_runs_overlap", "Testing: a sift_col build with key_cut writes the runs of the table's order, which overlap in the key, to leave a rewrite to do.", &sift_test_col_build_runs_overlap},
	{"sift.test_col_no_present", "Testing: a sift_col build writes no presence leaf for the jsonb documents (the layout of an index made before 4.2).", &sift_test_col_no_present},
	{"sift.test_col_wbuf_ref", "Testing: a row goes to the write buffer as a reference to its heap tuple, not as its values.", &sift_col_wbuf_ref, true},
	{"sift.test_col_wbuf_key_range", "Testing: the pages of the write buffers of an integer key_cut index hold the range of their keys.", &sift_col_wbuf_key_range, true},
	{"sift.test_col_auto_connect", "Testing: CREATE INDEX connects an index to the sift_col indexes its foreign keys reference.", &sift_col_auto_connect, true},
	{"sift.test_derived_change_audit", "Testing: a derived refresh checks again each source it took for unchanged since the last complete refresh, and fails if one changed.", &sift_test_derived_change_audit},
	{"sift.test_scope_no_dsets", "Testing: build scope summaries without SIFT_SMETA_DSETS (legacy summary without distinct sets).", &sift_test_scope_no_dsets},
	{"sift.test_scope_no_checkpoint_diff", "Testing: a scope refresh whose journals cannot name the pair changes does not compare the pair checkpoint of the summary with the live pairs, and rebuilds the summary.", &sift_test_scope_no_checkpoint_diff},
};

int			sift_test_col_del_fold_gate = 0;

static const SiftTestIntGuc col_int_gucs[] = {
	{"sift.test_col_rollup_panic", "Testing: the rollup refresh worker PANICs after it wrote the new segment, before it replaces the old one (1 = yes). Set it in postgresql.conf: the worker reads no session setting.", &sift_test_col_rollup_panic, 0, 0, 1, 0, NULL, true},
	{"sift.test_col_merge_error", "Testing: a column merge (promotion excepted) fails after it wrote the new segment, before it replaces the old ones: 1 = with an error, 2 = as a worker that the operator shut down.", &sift_test_col_merge_error, 0, 0, 2},
	{"sift.test_col_gorder_rows", "Testing: 1024 writes the global order with the chunks of column format minor 21 (1,024 entries), 0 the current ones (512).", &sift_test_col_gorder_rows, 0, 0, 1024},
	{"sift.test_conn_fill", "Testing: how the fill of the found flags of a connected index knows the keys of the parent: 1 reads the parent, 2 probes its btree, 0 takes the cheaper.", &sift_test_conn_fill, 0, 0, 2},
	{"sift.test_scope_sample_blocks", "Testing: the blocks a table needs for the build of a scope index to estimate the multiplicity of its scopes from a sample first (0 = 2,048).", &sift_test_scope_sample_blocks, 0, 0, 1048576},
	{"sift.test_member_hash_bits", "Testing: the low bits kept of the word the journal of a scope relation records for a text, varchar or uuid member (0 = all 64), to make members collide.", &sift_test_member_hash_bits, 0, 0, 64},
	{"sift.test_col_floor_sbs", "Testing: the superblocks a promotion or merge must reach for sift.col_unit_floor to apply (0 = 16).", &sift_test_col_floor_sbs, 0, 0, 1000},
	{"sift.test_col_refresh_sleep_ms", "Testing: the refresh of a segment (sift.col_refresh, the rollup worker) sleeps this long after the new segment is written and before it replaces the old one (0 = no).", &sift_test_col_refresh_sleep_ms, 0, 0, 60000},
	{"sift.test_col_scan_jitter_us", "Testing: a column scan sleeps up to this many microseconds at the points where VACUUM or DML can interleave (0 = no).", &sift_test_col_jitter_us, 0, 0, 1000000},
	{"sift.test_col_read_fail", "Testing: the read of the values of a Format 1 column leaf this many reads from now fails once it began (0 = none).", &sift_test_col_read_fail},
	{"sift.test_col_open_gate", "Testing: a column scan waits, right after it read the directory, for the advisory lock of this number (0 = no gate).", &sift_test_col_open_gate},
	{"sift.test_col_track_gate", "Testing: the install of the change-tracking triggers of a log waits for the advisory lock of this number before it asks for anything of the table (0 = no gate).", &sift_test_col_track_gate},
	{"sift.test_col_track_decided_gate", "Testing: the install of the change-tracking triggers of a log waits for the advisory lock of this number after it decided whether the table may be asked for the stronger lock, and before it acts on that (0 = no gate).", &sift_test_col_track_decided_gate},
	{"sift.test_col_del_fold_gate", "Testing: a locked fold of the pending deletes of a sift_col index waits for the advisory lock of this number after it located their rows, before it decides which deletes found none wait (0 = no gate).", &sift_test_col_del_fold_gate},
	{"sift.test_col_cut_record", "Testing: a segment cut by a key is written without the record of its cut (1: with the flag of the cut, as before SIFT_SEG_CUTREC; 2: without it, as 4.3 and older).", &sift_test_col_cut_record, 0, 0, 2},
	{"sift.test_col_gorder_ends", "Testing: the entries a block of the ends only keeps at each end (0: 4096).", &sift_test_col_gorder_ends, 0, 0, SIFT_CGORD_ENDS},
	{"sift.test_col_gorder_choice", "Testing: the global orders of the build's own choice of leaves keep the ends of the segment (1) or all of it (2), whatever the zones say (0: sift_cgord_pay decides).", &sift_test_col_gorder_choice, 0, 0, 2},
	{"sift.test_col_workers", "Testing: parallel workers the last sift_col build of this session launched.", &sift_test_col_workers},
	{"sift.test_col_from_index_mutant", "Testing: a defect in the build from the replaced index (1: the write buffers are left out).", &sift_test_col_from_index_mutant, 0, 0, 1},
	{"sift.test_col_from_index_used", "Testing: 1 when the last sift_col build of this session took its rows from the index it replaces, 0 when it read the heap.", &sift_test_col_from_index_used, 0, 0, 1},
	{"sift.test_col_build_table_buffers", "Testing: the buffers of the table (any fork) the last sift_col build of this session accessed, as the statistics count them, from its start to its end.", &sift_test_col_build_table_buffers},
	{"sift.test_col_build_peak_kb", "Testing: kB of memory the last sift_col build of this session held above what the backend started it with, at its peak.", &sift_test_col_build_peak_kb},
	{"sift.test_col_fail_sb", "Testing: the participant of a sift_col build that takes this superblock (1 = the first) fails (0 = none).", &sift_test_col_fail_sb},
	{"sift.test_col_merge_par_kb", "Testing: kB of segments from which a merge outside a build is made by the workers of the backend.", &sift_test_col_merge_par_kb, 12288, 0},
	{"sift.test_col_merge_workers", "Testing: workers that merge the segments of a parallel sift_col build (-1 = those that built them, 0 = the leader alone).", &sift_test_col_merge_workers, -1, -1},
	{"sift.test_col_merge_slices", "Testing: slices the participants of the last parallel sift_col build merged in (0 = one process merged).", &sift_test_col_merge_slices},
	{"sift.test_col_scope_merges", "Testing: merges of scope segments this session has written.", &sift_test_col_scope_merges},
	{"sift.test_col_scope_merge_limit", "Testing: the merge of scope segments after this many of them (sift.test_col_scope_merges) stops with an error (0 = no limit).", &sift_test_col_scope_merge_limit},
	{"sift.test_col_temp_free_kb", "Testing: kB of disk the temporary files of a sift_col build by key ranges may use, instead of what the temporary tablespaces have free (-1 = the disk).", &sift_test_col_temp_free_kb, -1, -1, INT_MAX, GUC_UNIT_KB},
	{"sift.test_col_gap_blocks", "Testing: blocks a parallel sift_col build reserves in front of its segments for the merge (-1 = by the statistics, 0 = none).", &sift_test_col_gap_blocks, -1, -1},
	{"sift.test_col_segment_kb", "Testing: kB of memory a sift_col build's segment writer holds before the segment is cut (0 = by maintenance_work_mem; a merge honors it too, but the one that ends a parallel build).", &sift_test_col_segment_kb, 0, 0, INT_MAX, GUC_UNIT_KB},
	{"sift.test_col_partition_kb", "Testing: kB a partition of the rewrite and the merge of a sift_col index is cut at (0 = by maintenance_work_mem and sift.vacuum_rewrite_limit).", &sift_test_col_partition_kb, 0, 0, INT_MAX, GUC_UNIT_KB},
	{"sift.test_col_pass_kb", "Testing: kB of overlapping runs a pass of their rewrite takes (0 = sixteen times maintenance_work_mem).", &sift_test_col_pass_kb, 0, 0, INT_MAX, GUC_UNIT_KB},
	{"sift.test_col_spill_run_kb", "Testing: kB of memory a run of a sift_col build by key ranges may take (0 = its share of maintenance_work_mem).", &sift_test_col_spill_run_kb, 0, 0, INT_MAX, GUC_UNIT_KB},
	{"sift.test_col_spill_bytes", "Testing: bytes the temporary files of the last sift_col build by key ranges of this session took.", &sift_test_col_spill_bytes},
	{"sift.test_col_open", "Testing: open units of a sift_col build (-1 none, 0 as the build decides, 1 every range of the key is an open unit whatever room the temporary files have).", &sift_test_col_open, 0, -1, 1},
	{"sift.test_col_open_mutant", "Testing: a defect in the open units of a sift_col build (1 a value joins the unit of another, 2 the rows left when the scan ends are lost, 3 a unit is written twice, 4 the cap of the open units is not looked at).", &sift_test_col_open_mutant, 0, 0, 4},
	{"sift.test_col_open_kb", "Testing: kB the open units of a sift_col build may hold (0 = the memory of the first run).", &sift_test_col_open_kb, 0, 0, INT_MAX, GUC_UNIT_KB},
	{"sift.test_col_open_single", "Testing: the most values of the key that have an open unit of their own (-1 = half the ranges).", &sift_test_col_open_single, -1, -1, 1000000},
	{"sift.test_col_spill_rows", "Testing: rows the temporary files of the last sift_col build by key ranges of this session hold.", &sift_test_col_spill_rows},
	{"sift.test_col_spool_layer", "Testing: the layer over the cascade codecs of the chunks of a sift_col build by key ranges (0 = chosen from a sample, 1 cascade alone, 2 lz4, 3 zstd, 4 no compression).", &sift_test_col_spool_layer, 0, 0, 4},
	{"sift.test_col_spool_chunk_rows", "Testing: rows of a chunk of the temporary files of a sift_col build by key ranges (0 = from the memory the build gives them).", &sift_test_col_spool_chunk_rows, 0, 0, 1 << 20},
	{"sift.test_col_spool_share_kb", "Testing: kB of memory the chunks of all the key ranges of a sift_col build may hold, instead of the build's budget (0 = the budget).", &sift_test_col_spool_share_kb, 0, 0, INT_MAX, GUC_UNIT_KB},
	{"sift.test_col_spool_unbounded", "Testing: the chunks of a sift_col build by key ranges are as large as they can be and no memory limit writes them (a build that ignores its share).", &sift_test_col_spool_unbounded, 0, 0, 1},
	{"sift.test_col_spool_used_rows", "Testing: rows of a chunk of the last sift_col build by key ranges of this session (0 = its rows went to packed files).", &sift_test_col_spool_used_rows},
	{"sift.test_col_spool_ranges", "Testing: key ranges of the last sift_col build by key ranges of this session (each has a spool of chunks).", &sift_test_col_spool_ranges},
	{"sift.test_col_spool_est_bytes", "Testing: bytes the last sift_col build by key ranges of this session priced its chunks at.", &sift_test_col_spool_est_bytes},
	{"sift.test_col_log_max_read", "Testing: the newest column format whose tombstone log a sift_col index opens (0 = the build's own); a log of a newer format is refused.", &sift_test_col_log_max_read},
	{"sift.test_col_build_runs", "Testing: runs a sift_col build with key_cut keeps before it merges some (0 = the default).", &sift_test_col_build_runs},
	{"sift.test_col_format_minor", "Testing: the column format minor of the segments written (the default is the newest).", &sift_col_format_minor, SIFT_COL_FORMAT_MINOR, SIFT_COL_FORMAT_MIN_READ, SIFT_COL_FORMAT_MINOR},
	{"sift.test_col_unit_rows", "Testing: the rows a key-cut unit aims at (0 = the rows of 256 average heap pages).", &sift_col_unit_rows, 0, 0, 1 << 20},
	{"sift.test_col_unit_floor", "Testing: rows per unit below which a promotion or overlay merge cuts by TID range (0 = a unit per superblock).", &sift_col_unit_floor, 2048, 0, 1 << 20},
	{"sift.test_col_conn_refresh_pct", "Testing: percent of the parent rows whose keys changed from which a connection is stale.", &sift_col_connect_refresh_pct, 10, 0, 100},
	{"sift.test_col_scope_refresh_pct", "Testing: percent of the scope pairs changed from which the scope segments are stale.", &sift_col_scope_refresh_pct, 10, 0, 100},
	{"sift.test_check_owner_walks", "Testing: walks of the blocks of a relation of format major 2 the sift.check calls of this session made (set 0 before).", &sift_test_check_owner_walks},
	{"sift.test_check_base_walks", "Testing: walks of the manifest of a base the sift.check calls of this session made for the deletion vectors of packed pre-aggregates (set 0 before).", &sift_test_check_base_walks},
	{"sift.test_check_base_dirs", "Testing: granule directories of base parts the sift.check calls of this session read for the deletion vectors of packed pre-aggregates (set 0 before).", &sift_test_check_base_dirs},
	{"sift.test_check_index_passes", "Testing: passes over the index the heap checks of sift.check of this session made (set 0 before).", &sift_test_check_index_passes},
	{"sift.test_check_heap_passes", "Testing: passes over the heap the heap checks of sift.check of this session made (set 0 before).", &sift_test_check_heap_passes},
	{"sift.test_check_rechecks", "Testing: heap addresses above the kept set that the heap checks of sift.check of this session found in the index by address (set 0 before).", &sift_test_check_rechecks},
};

static const SiftTestRealGuc col_real_gucs[] = {
	{"sift.test_col_merge_frag", "Testing: units listed per superblock from which a sift_col index is fragmented.", &sift_col_auto_merge_fragmentation, 2.0, 1.0, 1000.0},
	{"sift.test_col_merge_wal_pct", "Testing: percent of max_wal_size one pass of the merge of the overlays may write (0 = no share).", &sift_col_auto_merge_wal_pct, 5.0, 0.0, 100.0},
	{"sift.test_col_merge_buf_pct", "Testing: percent of its rows the write buffer holds above which it is due.", &sift_col_auto_merge_buffer_pct, 1.0, 0.0, 100.0},
};

#ifdef SIFT_TESTING
extern char *sift_test_maint_crash;
#endif
static const SiftTestStringGuc col_string_gucs[] = {
	{"sift.test_dsm_fail", "Testing: the shared tables whose name has one of these parts (comma separated; bgworker: before a part: background workers only) cannot be made, as when /dev/shm is full.", &sift_test_dsm_fail, ""},
#ifdef SIFT_TESTING
	{"sift.test_maint_crash", "Testing: index relation name whose background maintenance step calls abort() to simulate a server crash.", &sift_test_maint_crash, ""},
#endif
	{"sift.test_col_open_stats", "Testing: what the last sift_col build by open units did.", &open_stats_unused, "", NULL, NULL, show_open_stats},
};

void
sift_col_test_gucs(void)
{
	sift_col_btree_test_gucs();
	SIFT_TEST_REG_BOOLS(col_bool_gucs);
	SIFT_TEST_REG_INTS(col_int_gucs);
	SIFT_TEST_REG_REALS(col_real_gucs);
	SIFT_TEST_REG_STRINGS(col_string_gucs);
}

#endif							/* SIFT_TESTING */
