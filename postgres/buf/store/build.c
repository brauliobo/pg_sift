#include "postgres/pg_storage.h"
#include "postgres/pg_exec_group.h"
#include "utils/timestamp.h"
#include "datatype/timestamp.h"
#include "utils/wait_event.h"
#include "storage/proc.h"
#include "postgres/callbacks/buf.h"

static inline uint32
sift_l0_shard_of(int procno, uint32 nshards)
{
	return (uint32) procno & (nshards - 1);
}

void
sift_f2_progress_row(SiftF2RowTicker *t)
{
	if (++t->pending >= Min(sift_f2_granule_rows(), SIFT_PROGRESS_UNITS))
		sift_f2_progress_rows_flush(t);
}

PGDLLEXPORT void sift_f2_build_worker(dsm_segment *seg, shm_toc *toc);
PGDLLEXPORT void sift_f2_validate_worker(dsm_segment *seg, shm_toc *toc);
void sift_f2_build_worker(dsm_segment *seg, shm_toc *toc) { sift_rs_f2_build_worker(seg, toc); }
void sift_f2_validate_worker(dsm_segment *seg, shm_toc *toc) { sift_rs_f2_validate_worker(seg, toc); }

#ifdef SIFT_TESTING
static Size bl_last_sample_bytes;
static XLogRecPtr bl_last_build_init_lsn;
static bool bl_last_cic_tail_held_sre;
uint64		sift_stage_sub_scans = 0;
uint64		sift_stage_flushes = 0;
PG_FUNCTION_INFO_V1(sift_test_build_sample_bytes);
PG_FUNCTION_INFO_V1(sift_test_build_init_lsn);
PG_FUNCTION_INFO_V1(sift_test_f2_build_tail_held_sre);
PG_FUNCTION_INFO_V1(sift_test_col_building);
Datum sift_test_build_sample_bytes(PG_FUNCTION_ARGS) { PG_RETURN_INT64(bl_last_sample_bytes); }
Datum sift_test_build_init_lsn(PG_FUNCTION_ARGS) { PG_RETURN_LSN(bl_last_build_init_lsn); }
Datum sift_test_f2_build_tail_held_sre(PG_FUNCTION_ARGS) { PG_RETURN_BOOL(bl_last_cic_tail_held_sre); }
Datum sift_test_col_building(PG_FUNCTION_ARGS) { PG_RETURN_OID(sift_col_building); }
#endif

static SiftL0Table *bl_hot_table;

/* ---- C callback trampolines ---- */
static void bl_hot_exit_cb(int c pg_attribute_unused(), Datum a pg_attribute_unused()) { sift_r3_l0_hot_release_held_on_exit(); }
static void
bl_table_init(SIFT_DSM_INIT_ARGS) {
	SiftL0Table *t = (SiftL0Table *) TYPEALIGN(PG_CACHE_LINE_SIZE, ptr);
	memset(t, 0, sizeof(*t));
	sift_l0_gc_init(&t->gc);
	sift_l0_hot_init(&t->hot, sift_tranche_new(TRANCHE_NAME));
}

SiftStatus sift_bl_build_gate_try(SiftErrBuf *err)
{
	SIFT_LEAF_TRY({
		SIFT_TEST_GATE(sift_test_build_gate, 8);
		SIFT_F2_GATE(SIFT_TEST_PHASE_COL_TAIL);
	});
}

void sift_bl_note_build_start(void)
{
#ifdef SIFT_TESTING
	sift_f2_build_stats_reset();
	bl_last_sample_bytes = 0;
#endif
}

void sift_bl_note_init_lsn(XLogRecPtr lsn)
{
#ifdef SIFT_TESTING
	bl_last_build_init_lsn = lsn;
#else
	(void) lsn;
#endif
}

void sift_bl_note_cic_tail(bool held)
{
#ifdef SIFT_TESTING
	bl_last_cic_tail_held_sre = held;
#else
	(void) held;
#endif
}

void sift_bl_note_sample_bytes(MemoryContext cx)
{
#ifdef SIFT_TESTING
	bl_last_sample_bytes = MemoryContextMemAllocated(cx, true);
#else
	(void) cx;
#endif
}

/* ---- What the row buffer asks of C ---- */
/* Counts one of `SiftL0Event`. */
void sift_l0_note(int event) { SIFT_L0_NOTE(event); }

/* Counts a step that a test looks for: of the deletes and updates a stage holds back, of its flush, or of derived data. */
void
sift_l0_phase_visit(int group, int which)
{
	if (group == 1)
		sift_phase_visit(which == 0	  ? sift_resource_id(col_stage_delete, index_deletes_visits, count)
						 : which == 1 ? sift_resource_id(col_stage_delete, stage_del_index_reset_visits, count)
						 : which == 2 ? sift_resource_id(col_stage_delete, stage_del_stream_visits, count)
						 : which == 3 ? sift_resource_id(col_stage_update, queue_update_visits, count)
						 : which == 4 ? sift_resource_id(col_stage_update, take_update_visits, count)
						 : which == 5 ? sift_resource_id(col_stage_update, drain_updates_visits, count)
								  : sift_resource_id(col_stage_update, updates_end_sub_visits, count));
	else if (group == 2)
		sift_phase_visit(which == 0	  ? sift_resource_id(col_stage_flush, flush_parts_visits, count)
						 : which == 1 ? sift_resource_id(col_stage_flush, delete_run_visits, count)
						 : which == 2 ? sift_resource_id(col_stage_flush, write_stage_visits, count)
						 : which == 3 ? sift_resource_id(col_stage_flush, drop_done_deletes_visits, count)
						 : which == 4 ? sift_resource_id(col_stage_flush, reroute_visits, count)
								  : sift_resource_id(col_stage_flush, write_deletes_visits, count));
	else
		sift_phase_visit(sift_resource_id(col_derived_demand, flushed_rows_visits, count));
}

/* The shard of a slab that this backend writes to. */
uint32 sift_l0_my_shard(void) { return sift_l0_shard_of(sift_shm_my_procno(), SIFT_L0_SHARD_ABS_MAX); }

void
sift_stage_note_flush(void)
{
#ifdef SIFT_TESTING
	sift_stage_flushes++;
#endif
}

void
sift_stage_note_sub_scan(void)
{
#ifdef SIFT_TESTING
	sift_stage_sub_scans++;
#endif
}

/* The shared table of slabs that several writers fill, or NULL without shared memory. */
static SiftL0Table *
bl_attach_hot_table(void)
{
	if (!bl_hot_table) {
		void	   *raw = sift_dsm_try(TABLE_NAME, sizeof(SiftL0Table) + PG_CACHE_LINE_SIZE, bl_table_init);

		if (raw) {
			sift_shm_register_before_exit(bl_hot_exit_cb, 0);
			bl_hot_table = (SiftL0Table *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
			sift_tranche_register(bl_hot_table->hot.claim_lock.tranche, TRANCHE_NAME);
		}
	}
	return bl_hot_table;
}
SiftStatus sift_l0_hot_table(SiftL0Table **out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = bl_attach_hot_table()); }

/* How busy the writers of a partition are. */
SiftStatus sift_l0_part_queue(Relation rel, uint64 part_id, pg_atomic_uint32 **streak, pg_atomic_uint32 **epochs, SiftErrBuf *err)
{
	SiftCombQueue *queue;
	SIFT_LEAF_TRY(queue = &sift_part_stripes()[sift_part_shard_stripe(&rel->rd_locator, part_id, 0)];
				*streak = &queue->contend_streak;
				*epochs = &queue->hot_epoch);
}

/* Whether a test wants the step `tag` to fail. */
bool
sift_test_dsm_fails(const char *tag)
{
#ifdef SIFT_TESTING
	return sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, tag) != NULL;
#else
	return false;
#endif
}

/* ---- Typed infallible build helpers ---- */
Oid sift_bl_set_col_building(Oid oid) {
	Oid			prev = sift_col_building;

	sift_col_building = oid;
	return prev;
}
SiftStatus sift_bl_tuplesort_est(int np, Size *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = tuplesort_estimate_shared(np)); }
void sift_bl_spin_init(void *lock) { SpinLockInit((slock_t *) lock); }
void sift_bl_spin_acquire(void *lock) { SpinLockAcquire((slock_t *) lock); }
void sift_bl_spin_release(void *lock) { SpinLockRelease((slock_t *) lock); }
static uint64 bl_heap_blocks(Relation heap) {
#ifdef SIFT_TESTING
	return pgstat_should_count_relation(heap) ? heap->pgstat_info->counts.blocks_fetched : 0;
#else
	(void) heap;
	return 0;
#endif
}
SiftStatus sift_bl_val_heap_blocks(Relation heap, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = bl_heap_blocks(heap)); }
Size sift_bl_debug_query_len(void) { return debug_query_string ? strlen(debug_query_string) + 1 : 0; }
SiftStatus sift_bl_log_debug1(const char *msg, SiftErrBuf *err) { SIFT_LEAF_TRY(elog(DEBUG1, "%s", msg)); }
void sift_bl_stats_monotonic(void) {
#ifdef SIFT_TESTING
	sift_f2_build_stats_monotonic();
#endif
}
void sift_bl_stats_set(const struct SiftF2StageStats *stats, int32 ranges, int32 parts_written, int32 workers) {
#ifdef SIFT_TESTING
	sift_f2_build_set_stats(stats, ranges, parts_written, workers);
#else
	(void) stats;
	(void) ranges;
	(void) parts_written;
	(void) workers;
#endif
}
void sift_bl_stats_on_error(void) {
#ifdef SIFT_TESTING
	if (sift_f2_stage_stats_cur)
		sift_f2_build_unique_stats_error(sift_f2_stage_stats_cur);
#endif
}
void sift_bl_par_add_worker_batches(int *slot) {
#ifdef SIFT_TESTING
	*slot = Max(*slot, sift_test_derived_entity_batches);
#else
	(void) slot;
#endif
}
void sift_bl_par_merge_worker_batches(int val) {
#ifdef SIFT_TESTING
	sift_test_derived_entity_batches = Max(sift_test_derived_entity_batches, val);
#else
	(void) val;
#endif
}
void sift_bl_par_set_col_workers(int n) {
#ifdef SIFT_TESTING
	sift_test_col_workers = n;
#else
	(void) n;
#endif
}
void sift_bl_stage_stats_set_cur(struct SiftF2StageStats *stats) {
#ifdef SIFT_TESTING
	sift_f2_stage_stats_cur = stats;
#else
	(void) stats;
#endif
}
SiftStatus sift_bl_count_stream_part(SiftErrBuf *err) { SIFT_LEAF_TRY(SIFT_STAGE_COUNT(stream_parts_written)); }
static void bl_workers_info(Relation heap, const IndexInfo *info, int *req_out, BlockNumber *blocks_out, double *tuples_out) {
	BlockNumber pg = 0;
	double av = 0;
	*req_out = info->ii_ParallelWorkers;
	*blocks_out = RelationGetNumberOfBlocks(heap);
	if (*req_out >= 1 && *blocks_out > 0)
		table_relation_estimate_size(heap, NULL, &pg, tuples_out, &av);
}
SiftStatus sift_bl_par_workers_info(Relation heap, const IndexInfo *info, int *req_out, BlockNumber *blocks_out, double *tuples_out, SiftErrBuf *err) { SIFT_LEAF_TRY(bl_workers_info(heap, info, req_out, blocks_out, tuples_out)); }
SiftStatus sift_bl_par_scan_est(Relation heap, Snapshot snap, Size *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = table_parallelscan_estimate(heap, snap)); }
static void bl_init_scan(Relation heap, void *pscan, Snapshot snap) {
	int nest = NewGUCNestLevel();
	set_config_option("synchronize_seqscans", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
	table_parallelscan_initialize(heap, (ParallelTableScanDesc) pscan, snap);
	AtEOXact_GUC(false, nest);
}
SiftStatus sift_bl_par_init_scan(Relation heap, void *pscan, Snapshot snap, SiftErrBuf *err) { SIFT_LEAF_TRY(bl_init_scan(heap, pscan, snap)); }
SiftStatus sift_bl_par_beginscan(Relation heap, void *pscan, void **out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_table_beginscan_parallel(heap, (ParallelTableScanDesc) pscan)); }
uint32 sift_bl_wait_event_par_build(void) { return WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN; }
SiftStatus sift_bl_par_tuplesort_init(void *ss, int np, void *seg, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_initialize_shared((Sharedsort *) ss, np, (dsm_segment *) seg)); }
SiftStatus sift_bl_par_tuplesort_attach(void *ss, void *seg, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_attach_shared((Sharedsort *) ss, (dsm_segment *) seg)); }
void *sift_bl_shared_fileset_fs(void *sfs) { return &((SharedFileSet *) sfs)->fs; }
void sift_bl_shred_reset_keys(Relation rel) { sift_col_shred_reset_keys(sift_col_rel(rel)->shred); }
