/*
 * core/handler_test.c - the GUCs of the test build: the knobs a test turns to make a build, a merge, a scan or a space move stop, wait, fail or run in small steps
 * compiled only with SIFT_TESTING; sift_handler_test_gucs runs from define_gucs (core/handler.c) in the place the definitions stood
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "access/genam.h"
#include "fmgr.h"

#include "bm25/build/build.h"
#include "bm25/eval/eval.h"
#include "bm25/prefix.h"
#include "core/catname.h"
#include "core/crash_point.h"
#include "core/format_ux.h"
#include "core/meta_peek.h"
#include "core/progress.h"
#include "core/f1/tomb/tomb.h"
#include "core/f2/fsm/fsm.h"
#include "core/worker.h"
#include "core/visibility/visibility.h"
#include "core/parbuild.h"
#include "col/am.h"
#include "col/f2/compact/par.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/part_contrib.h"
#include "col/f2/lookup/build.h"
#include "col/f2/preagg/build_stream.h"
#include "col/f2/preagg/contrib_tree.h"
#include "col/f2/scope/scope.h"
#include "table/f2/lock/esc.h"
#include "table/f2/tbl.h"
#include "table/f1/table.h"
#include "core/test_guc.h"
#include "core/test_phase.h"
#include "utils/builtins.h"

static const SiftTestBoolGuc handler_bool_gucs[] = {
	{"sift.test_bitmap_no_visible", "Testing: a bitmap heap scan of a sift_table returns the rows of its column groups without testing them against the snapshot (a mutant of the lazy bitmap rows).", &sift_test_bitmap_no_visible},
	{"sift.test_load_reap_late", "Testing: the backend of a COPY's ring waits, after it handed a group over, until the workers have written every group handed over (the workers of a loaded host finish before the backend looks).", &sift_test_load_reap_late},
	{"sift.test_create_format1", "Testing: the relations made while it is on take Format 1, whatever format a new relation takes by default.", &sift_test_create_format1},
	{"sift.test_headered_strings", "Testing: the Format 2.0 sift_tables made while it is on keep their strings as datum images, as a table of the first builds did (no SIFT_COMPAT_NATIVE_STRINGS).", &sift_test_headered_strings},
	{"sift.test_quiet_build_notice", "Testing: the summaries of a build and of a maintenance ignore how long it took (they speak for 10,000 rows, a choice or a format change only).", &sift_test_quiet_build_notice},
	{"sift.test_lookup_reverse_dims", "Testing: the lookup preaggregates written while it is on store the dimensions of their cubes in reverse order (a mutant of the plan of a stored record).", &sift_test_lookup_reverse_dims},
	{"sift.test_no_supersede", "Testing: an index with track_changes writes no tombstone for the entries an UPDATE replaces (a mutant of the supersede).", &sift_test_no_supersede},
	{"sift.test_tombs_at_once", "Testing: the tombstones of the entries an UPDATE replaces are written one at a time as they are found, not held back to the end of the statement's transaction.", &sift_test_tombs_at_once},
	{"sift.test_no_log_reap", "Testing: a backend keeps the tombstone log cache of an index that is gone (a mutant of the reclaim).", &sift_test_no_log_reap},
	{"sift.test_no_log_hide", "Testing: the scans of an index with track_changes do not read its tombstone log (the log hides no entry).", &sift_test_no_log_hide},
	{"sift.test_no_heapfree", "Testing: the scans of an index with track_changes check the heap for every page, as without the option.", &sift_test_no_heapfree},
	{"sift.test_hf_ignore_tombs", "Testing: a mutant of the heap-free read that takes every page of a stamped segment for visible, tombstones or not.", &sift_test_hf_ignore_tombs},
	{"sift.test_hf_ignore_stamp", "Testing: a mutant of the heap-free read that takes every segment for stamped.", &sift_test_hf_ignore_stamp},
	{"sift.test_supersede_scan", "Testing: the entries a new row version replaces are found by a scan of the index itself, as when the table has no unique index on the key.", &sift_test_supersede_scan},
	{"sift.test_no_track", "Testing: the statement triggers of track_changes write no tombstone (a mutant of the tracking).", &sift_test_no_track},
	{"sift.test_wbuf_narrow", "Testing: the write buffers of a BM25 index are opened in format 0, with the 256-bit bloom in the page header, as before SIFT_WBUF_FORMAT_WIDE.", &sift_test_wbuf_narrow},
	{"sift.test_no_roots", "Testing: sift_col writes as before the string roots were flagged: a document that is a string is a missing key in every column and no segment says otherwise (SIFT_SEG_ROOTS).", &sift_test_no_roots},
	{"sift.test_no_chain_root", "Testing: the row triggers of track_changes = ctid write the address of the version a HOT update chain ends in, not the one of its root (a mutant of the tracking).", &sift_test_no_chain_root},
	{"sift.test_progress_off", "Testing: disable operation reporting for paired measurements.", &sift_test_progress_off},
	{"sift.test_check_gate", "Testing: sift.check of a sift_col index waits for advisory lock (0x51F7, 18) after each segment, outside the maintenance lock.", &sift_test_check_gate},
	{"sift.test_alter_gate", "Testing: the validation of the options of a sift_col index (ALTER INDEX .. SET) waits for advisory lock (0x51F7, 14).", &sift_test_alter_gate},
	{"sift.test_step_gate", "Testing: a background worker waits for advisory lock (0x51F7, 17) when it begins a step of a BM25 index (a promotion or a merge), inside the subtransaction of the step.", &sift_test_step_gate},
	{"sift.test_repair_gate", "Testing: sift.col_repair waits for advisory lock (0x51F7, 15) before it repairs a segment and (0x51F7, 16) after it did.", &sift_test_repair_gate},
	{"sift.test_count_gate", "Testing: a count waits for advisory lock (0x51F7, 1) once its plan is made.", &sift_test_count_gate},
	{"sift.test_cleanup_gate", "Testing: a VACUUM waits for advisory lock (0x51F7, 2) before its cleanup refreshes the dead-posting tables.", &sift_test_cleanup_gate},
	{"sift.test_stay_gate", "Testing: a maintenance worker that decided to leave waits for advisory lock (0x51F7, 12) before it lets go of its index and looks one last time.", &sift_test_stay_gate},
	{"sift.test_shrink_gate", "Testing: the online shrink waits for advisory lock (0x51F7, 3) once it reserved the header page of a segment, before it reserves the runs of its data.", &sift_test_shrink_gate},
	{"sift.test_merge_gate", "Testing: a merge of the maintenance worker waits for advisory lock (0x51F7, 4) once its segments are claimed.", &sift_test_merge_gate},
	{"sift.test_worker_gate", "Testing: a merge of the maintenance worker waits for advisory lock (0x51F7, 7) before it opens the table for the text of the documents.", &sift_test_worker_gate},
	{"sift.test_release_gate", "Testing: a directory change that releases extents waits for advisory lock (0x51F7, 6) once its xid is taken, before it locks the directory.", &sift_test_release_gate},
	{"sift.test_export_gate", "Testing: the leader of a parallel Sift BM25 Search waits for advisory lock (0x51F7, 5) once it exported the directory its participants bind on, before the workers start.", &sift_test_export_gate},
	{"sift.test_drop_gate", "Testing: the transaction that deletes a tracked index waits for advisory lock (0x51F7, 9) just before it removes the triggers of the index.", &sift_test_drop_gate},
	{"sift.test_build_gate", "Testing: a bulk build waits for advisory lock (0x51F7, 8) before it writes its metapage, the last page of the file.", &sift_test_build_gate},
	{"sift.test_par_gate", "Testing: a worker of a parallel aggregate waits for advisory lock (0x51F7, 10) before it opens anything of the leader's statement.", &sift_test_par_gate},
	{"sift.test_rebuild_gate", "Testing: the reader that owns the rebuild of an arena slot of a write buffer waits for advisory lock (0x51F7, 11) once it owns it.", &sift_test_rebuild_gate},
	{"sift.test_intern_gate", "Testing: a session that interned strings into a shared value store waits for advisory lock (0x51F7, 12) before it merges the runs of the store.", &sift_test_intern_gate},
	{"sift.test_ahead_cold", "Testing: a segment reader reads ahead from its first read, as one whose pages are not in shared buffers does.", &sift_test_ahead_cold},
	{"sift.test_space_error", "Testing: error after publishing an open write buffer relocation.", &sift_test_space_error},
	{"sift.test_scope_fail_cold_contrib", "Testing: fail loading cold partition contributions during scope refresh repair planning.", &sift_test_scope_fail_cold_contrib},
	{"sift.test_absorb_live_row", "Testing: the refresh that takes settled deletes out of a scope summary also takes out the first live row of each granule it changes (a mutant of the absorb).", &sift_test_absorb_live_row},
	{"sift.test_scope_force_dense", "Testing: force legacy dense dayblock and L1 day/month encoding instead of sparse packing.", &sift_test_scope_force_dense},
};

int			sift_test_tail_wait_gate = 0;

static const SiftTestIntGuc handler_int_gucs[] = {
	{"sift.test_segfmt", "Testing: segment format a build, promotion or merge writes (0 = the newest).", &sift_test_segfmt, 0, 0, SIFT_SEGFMT_FMT11},
	{"sift.test_prefix_gather", "Testing: kB of postings one pass of a wide prefix gathers (the rest is built in windows).", &sift_prefix_gather_kb, 131072, 1, INT_MAX, GUC_UNIT_KB},
	{"sift.test_rank_mode", "Testing: how a ranked search walks its units (-1 = by the query, 0 = best bounds first in ordered batches, 1 = seeded sweep, 2 = seeded sweep of a conjunction).", &sift_test_rank_mode, -1, -1, 2},
	{"sift.test_docdir_min_sb", "Testing: superblocks from which a segment's docmap directory is kept for the next query.", &sift_docdir_min_sb, 128, 1},
	{"sift.test_run_docs", "Testing: documents a CREATE INDEX run holds before it is spilled (0 = by memory).", &sift_test_run_docs},
	{"sift.test_compact_parallel_workers", "Testing: minimum participants requested for a Format 2 compaction.", &sift_test_compact_parallel_workers, 0, 0, 16},
	{"sift.test_par_workers", "Testing: parallel workers the last CREATE INDEX of this session launched (a test sets it to 0 before the build).", &sift_test_par_workers},
	{"sift.test_range_pieces", "Testing: ranges of terms the participants of the last parallel CREATE INDEX of this session wrote (a test sets it to 0 before the build).", &sift_test_range_pieces},
	{"sift.test_build_worker_postings", "Testing: postings encoded by parallel BM25 build workers since this setting was reset.", &sift_test_build_worker_postings},
	{"sift.test_range_bytes", "Testing: bytes of runs under which a range of terms of a parallel CREATE INDEX is not cut (0 = the default).", &sift_test_range_bytes},
	{"sift.test_bitmap_bulk_rows", "Testing: rows of a superblock a bitmap heap scan of a sift_table selects before it reads its pages through the group scan, not by TID (0: always the group scan; a big number: always by TID).", &sift_test_bitmap_bulk_rows, 50, 0},
	{"sift.test_load_publish", "Testing: segments of a COPY's ring the backend takes before it publishes them (0 = the default of 8).", &sift_test_load_publish},
	{"sift.test_load_unit_bytes", "Testing: kB of rows a unit of a COPY into a sift_table holds, and the start of its workers at eight times that (0 = the write buffer limit and 16 MB).", &sift_test_load_unit_bytes},
	{"sift.test_load_segment_kb", "Testing: kB of memory the writer of a segment of a serial COPY into a sift_table holds before the segment ends (0 = half of maintenance_work_mem).", &sift_test_load_segment_kb},
	{"sift.test_vacuum_batch_bytes", "Testing: bytes of dead rows a VACUUM of a sift_table holds before it tells the indexes (0 = half of maintenance_work_mem).", &sift_test_vacuum_batch_bytes},
	{"sift.test_merge_fanin", "Testing: runs one CREATE INDEX merge reads at a time (0 = by memory).", &sift_test_fanin, 0, 0, 256},
	{"sift.test_segment_postings", "Testing: postings of the largest term of a CREATE INDEX segment (0 = by memory).", &sift_test_segment_postings},
	{"sift.test_vis_pause", "Testing: the Nth visibility-map read of a scan waits for advisory lock (0x51F7, 1) first (0 = none).", &sift_test_vis_pause},
	{"sift.test_clog_horizon", "Testing: transactions older than this xid (not 0) are taken for older than the commit log keeps, as after its truncation.", &sift_test_clog_horizon},
	{"sift.test_mutant", "Testing: a deliberate defect of the fault matrix: 1 a job keeps its progress slot, 2 the orphan triggers of a dropped index stay, 3 the VACUUM of a sift_col index clears no row, 4 the walk of the blocks of an index takes no maintenance lock (0 = none).", &sift_test_mutant, 0, 0, 4},
	{"sift.test_tail_wait_gate", "Testing: a cut of the end of a sift_col file whose lock was busy waits for the advisory lock of this number before it sleeps to try again (0 = no gate).", &sift_test_tail_wait_gate},
	{"sift.test_bulkdelete_gate", "Testing: the VACUUM of an index waits, before it reads each segment, for the advisory lock of this number (0 = no gate).", &sift_test_bulkdelete_gate},
	{"sift.test_vis_jitter_us", "Testing: a scan sleeps up to this many microseconds before each visibility-map read (0 = no).", &sift_test_vis_jitter_us, 0, 0, 1000000},
	{"sift.test_blob_max", "Testing: bytes the postings of one term may take (0 = 4 GB).", &sift_test_blob_max},
	{"sift.test_dict_max", "Testing: bytes a segment's dictionary may take before its last block (0 = 4 GB).", &sift_test_dict_max},
	{"sift.test_pool_blocks", "Testing: 64 kB blocks of the CREATE INDEX buffer's pool (0 = 60000).", &sift_test_pool_blocks, 0, 0, 60000},
	{"sift.test_page_text", "Testing: bytes of the text of a heap page CREATE INDEX buffers (0 = by memory).", &sift_test_page_text},
	{"sift.test_fail_merge", "Testing: the nth merge of a CREATE INDEX is cancelled after a few terms (0 = never).", &sift_test_fail_merge},
	{"sift.test_fail_who", "Testing: sift.test_fail_merge in the leader or a serial build (1), the workers (2), any (0).", &sift_test_fail_who, 0, 0, 2},
	{"sift.test_progress_gate", "Testing: 1 to 9 hold a maintenance phase on key 12, 10 holds build setup, first claim and phase boundaries on keys 30 to 35.", &sift_test_progress_gate, 0, 0, 10},
	{"sift.test_worker_lease_ms", "Testing: how long a registered background worker that is not up keeps its slot, in ms (0 = 30 seconds).", &sift_test_worker_lease_ms},
	{"sift.test_space_crash", "Testing: kill the backend after recycling (1), relocation publication (2), lowering high_water (3), the publication of a shift (4), the pages of an online shrink copied (5), or its publication (6).", &sift_test_space_crash, 0, 0, 6},
	{"sift.test_phase_gate", "Testing: a CREATE INDEX waits to enter each phase for the advisory lock this number plus the phase (0 = no gate).", &sift_test_phase_gate},
	{"sift.test_dead_windows", "Testing: windows of superblocks the dead postings of the segments of this session were counted in (set 0 before).", &sift_test_dead_windows},
	{"sift.test_build_peak", "Testing: kB of memory the CREATE INDEX of this session allocated at most (set 0 before).", &sift_test_build_peak, 0, 0, INT_MAX, GUC_UNIT_KB},
	{"sift.test_esc_buckets", "Testing: coarse row-lock directory entries per stripe before heavyweight fallback (0 = dynamic size).", &sift_test_esc_buckets},
	{"sift.test_fail_contrib_level", "Testing: fail contribution-tree node construction at or above this level (0 = never).", &sift_test_fail_contrib_level, 0, 0, SIFT_CONTRIB_MAX_LEVELS + 1},
	{"sift.test_preagg_cancel_runs", "Testing: a part summary build is cancelled as by a user request once its stream has spilled this many runs (0 = never).", &sift_test_preagg_cancel_runs},
	{"sift.test_fail_relink_rewrite", "Testing: fail granule-relink rewrite for runs with out_gran + 1 >= this value (0 = never).", &sift_test_fail_relink_rewrite},
};

void
sift_handler_test_gucs(void)
{
	DefineCustomIntVariable("sift.grouped_min_df",
							"Testing: df from which a term's postings are GROUPED rather than LIST.",
							NULL, &sift_grouped_min_df, SIFT_GROUPED_MIN_DF, SIFT_INLINE_MAX + 1, INT_MAX,
							PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, NULL);
	sift_store_test_init();
	sift_crash_point_gucs();
	SIFT_TEST_REG_BOOLS(handler_bool_gucs);
	SIFT_TEST_REG_INTS(handler_int_gucs);
}

PG_FUNCTION_INFO_V1(sift_test_index_format);

/* The format major of the index, as its block 0 says (0: no block yet): the one answer for an index of either format */
Datum
sift_test_index_format(PG_FUNCTION_ARGS)
{
	Relation	index = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	SiftMetaPeek peek = sift_meta_peek_format(index);

	index_close(index, AccessShareLock);
	PG_RETURN_INT32(peek.status == SIFT_FMT_EMPTY ? 0 : peek.major);
}

PG_FUNCTION_INFO_V1(sift_test_phase);

/* The ID of the entry of the registry of phase gates (core/test_phase.h) this name names: a test holds the gate sift.test_phase_gate plus it */
Datum
sift_test_phase(PG_FUNCTION_ARGS)
{
#define SIFT_PHASE_ROW(name, id) {#name, name},
	static const struct
	{
		const char *name;
		int			id;
	}			phases[] = {SIFT_PHASES(SIFT_PHASE_ROW) SIFT_PHASE_ALIASES(SIFT_PHASE_ROW)};
#undef SIFT_PHASE_ROW
	char	   *name = text_to_cstring(PG_GETARG_TEXT_PP(0));

	for (int i = 0; i < lengthof(phases); i++)
		if (strcmp(phases[i].name, name) == 0)
			PG_RETURN_INT32(phases[i].id);
	ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("no phase gate \"%s\" in the registry core/test_phase.h", name)));
}

#endif							/* SIFT_TESTING */
