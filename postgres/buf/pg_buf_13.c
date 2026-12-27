#include "postgres.h"
#include "postgres/ffi.h"
#include "executor/instrument.h"
#include "access/heapam.h"
#include "pgstat.h"
#include "agg/ffi.h"
#include "col/granule/filter.h"
#include "col/f2/journal.h"
#include "col/f2/cube/int.h"
#include "col/f2/ffi.h"
#include "col/f2/preagg/ffi.h"
#include "col/skip/skip.h"
#include "core/maint/ffi.h"
#include "col/ffi.h"
#include "core/runtime.h"
#include "core/scan_types.h"
#include "core/ffi.h"
#include "core/f2/ffi.h"
#include "core/sift.h"
#include "core/pg.h"
#include "core/store/ops.h"
#include "postgres/pg_storage.h"
#include "datatype/timestamp.h"
#include "utils/timestamp.h"

extern const struct {
	SiftStatus (*sift_f2s3_chk_run_units_rs)(Relation rel, const void *units, uint32 nunits, void *next_atomic, void *counts_out, SiftErrBuf *err);
	void (*sift_f2s3_chk_heap_mark_rs)(void *tracker, const uint64 *tids, const uint64 *live, int n);
	uint8 (*sift_f2s3_chk_heap_tid_step_rs)(void *tracker, uint64 tid);
	void (*sift_f2s3_chk_heap_recheck_slice_rs)(void *tracker, const uint64 **tids_out, int *n_out);
	void (*sift_f2s3_chk_heap_recheck_clear_rs)(void *tracker);
} sift_fn_tbl_22_heap;
#define sift_f2s3_chk_run_units_rs (sift_fn_tbl_22_heap.sift_f2s3_chk_run_units_rs)
#define sift_f2s3_chk_heap_mark_rs (sift_fn_tbl_22_heap.sift_f2s3_chk_heap_mark_rs)
#define sift_f2s3_chk_heap_tid_step_rs (sift_fn_tbl_22_heap.sift_f2s3_chk_heap_tid_step_rs)
#define sift_f2s3_chk_heap_recheck_slice_rs (sift_fn_tbl_22_heap.sift_f2s3_chk_heap_recheck_slice_rs)
#define sift_f2s3_chk_heap_recheck_clear_rs (sift_fn_tbl_22_heap.sift_f2s3_chk_heap_recheck_clear_rs)

static inline bool sift_mm_test(SiftMeasMask m, uint32_t i) { return ((m.w[i >> 6] >> (i & 63U)) & 1U) != 0; }
static inline void sift_mm_set(SiftMeasMask *m, uint32_t i) { m->w[i >> 6] |= UINT64_C(1) << (i & 63U); }

typedef struct ChkKeyCounts {
	uint64 parts;
	uint64 granules;
	uint64 rows;
} ChkKeyCounts;

typedef struct ChkKeyShared {
	SiftParCommon	 common;
	pg_atomic_uint32 next;
	uint32			 nunits;
	uint8			 units[FLEXIBLE_ARRAY_MEMBER];
} ChkKeyShared;

typedef struct TailPrefArg {
	Relation		   rel;
	const SiftF2Store *store;
	uint32			   kind;
	uint64			   part_id;
	const uint8		  *key_lo;
	uint64			   gen;
	int				   scope_ord;
	FullTransactionId  horizon;
	bool			   keep_dead, rewritten;
} TailPrefArg;

#ifdef SIFT_TESTING
int sift_test_check_index_passes = 0, sift_test_check_heap_passes = 0, sift_test_check_rechecks = 0,
	sift_test_check_owner_walks = 0;
extern int64 sift_f2s3_jrnl_test_read_rs(int32 which, bool reset);
PG_FUNCTION_INFO_V1(sift_test_journal_slot_probes);
PG_FUNCTION_INFO_V1(sift_test_journal_lookup_stats);
Datum sift_test_journal_slot_probes(PG_FUNCTION_ARGS) { PG_RETURN_INT64(sift_f2s3_jrnl_test_read_rs(0, PG_GETARG_BOOL(0))); }
Datum sift_test_journal_lookup_stats(PG_FUNCTION_ARGS) { PG_RETURN_INT64(sift_f2s3_jrnl_test_read_rs(PG_GETARG_INT32(0) == 0 ? 1 : 2, PG_GETARG_BOOL(1))); }
#endif

SiftRehomeStats	  sift_rehome_stats;
extern SiftConnWhy sift_f2s3_jrnl_ops_take(Relation heap, Relation index, Snapshot snap,
										   SiftConnStamp *stamp);
extern SiftConnWhy sift_f2s3_jrnl_ops_vouches(Relation heap, Relation index, const SiftConnStamp *stamp,
											  Snapshot snap);
extern uint64	   sift_f2s3_jrnl_ops_inserted_rows(Relation heap, Relation index,
													const SiftConnStamp *stamp);
extern SiftConnWhy sift_f2s3_jrnl_ops_changed(Relation heap, Relation index, const SiftConnStamp *stamp,
											  Snapshot snap, uint32 cap, bool heap_rows,
											  SiftConnKeys *out);
extern bool sift_f2s3_jrnl_ops_unchanged(Relation heap, Relation index, const SiftConnStamp *stamp,
										 Snapshot snap);
extern bool sift_f2s3_jrnl_ops_state(Relation index, uint64 *lineage, uint64 *records);
extern void sift_rs_opt_plan_dir(uint32 dm, uint32 dnf, uint32 dnr, uint32 gm, uint32 gnf, uint32 gnr,
								 SiftScopeOptDirHdr *out);

void
sift_scope_meta_fit(const SiftScopeMeta *m, SiftScopeCubeAcc *a)
{
	const SiftScopeMapMeasures *maps = &m->map_meas;
	SiftScopeShape				to = a->shape;
	if (!maps->n || m->list_meas.n || !a->shape.nmeas || a->shape.nmeas >= maps->entry[0].slot + maps->n)
		return;
	to.nmeas = maps->entry[0].slot + maps->n;
	for (int i = 0; i < maps->n; i++) {
		const SiftScopeMapMeasure *e = &maps->entry[i];
		int						   first = 0;
		while (maps->entry[first].val_leaf != e->val_leaf)
			first++;
		if (e->slot >= a->shape.nmeas) {
			if (sift_mm_test(a->shape.float_meas, maps->entry[first].slot))
				sift_mm_set(&to.float_meas, e->slot);
			if (sift_mm_test(a->shape.bin_meas, maps->entry[first].slot))
				sift_mm_set(&to.bin_meas, e->slot);
		}
	}
	sift_scube_widen(a, &to);
}
static void opt_v2_emit(SiftOptStreamWriter *w, SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint16 tag, bool is_dir) {
	if (!is_dir && ((!w->active && !w->base_nframes) || !w->nframes)) {
		if (w->active) {
			w->active = false;
			sift_scpool_close(&w->payload);
			sift_scpool_close(&w->restarts);
			sift_scpool_close(&w->lengths);
		}
	}
	else if (!is_dir) {
		uint64 start = sift_emit_begin_section(out, dir, nsec, tag);

		if (w->base_pay_len > 0)
			sift_scope_stream_range(out, &w->base_sec, 0, w->base_pay_len);
		if (w->active)
			sift_scpool_stream_and_close(out, &w->payload);
		sift_emit_end_section(out, dir, nsec, start);
	}
	else if (w->nframes > 0) {
		if (w->base_nrestarts > 0)
			sift_scope_stream_range(out, &w->base_dir_sec, w->base_restarts_off,
									(uint64) w->base_nrestarts * sizeof(uint64));
		if (w->active)
			sift_scpool_stream_and_close(out, &w->restarts);
		if (w->base_nframes > 0)
			sift_scope_stream_range(out, &w->base_dir_sec, w->base_lengths_off,
									(uint64) w->base_nframes * sizeof(uint32));
		if (w->active)
			sift_scpool_stream_and_close(out, &w->lengths);
		w->active = false;
	}
}
void sift_opt_writers_emit_v2(SiftOptWriters *w, SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec) {
	SiftScopeOptDirHdr dh = {0};
	bool			   hd = w->dset.nframes > 0, hg = w->group.nframes > 0;
	uint64			   s;

	opt_v2_emit(&w->dset, out, dir, nsec, SEC_SCOPE_DSET_STREAMS, false);
	opt_v2_emit(&w->group, out, dir, nsec, SEC_SCOPE_LAZY_GROUPS, false);
	if (!hd && !hg)
		return;
	s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_OPT_DIR);
	sift_rs_opt_plan_dir(w->dset.magic, w->dset.nframes, w->dset.nrestarts, w->group.magic,
						 w->group.nframes, w->group.nrestarts, &dh);
	sift_scope_write(out, &dh, sizeof(dh));
	opt_v2_emit(&w->dset, out, NULL, NULL, 0, true);
	if (hd && hg)
		sift_scope_write_pad(out);
	opt_v2_emit(&w->group, out, NULL, NULL, 0, true);
	sift_emit_end_section(out, dir, nsec, s);
}

typedef Datum (*ReadWideBlob)(Relation, const char *, uint32, Oid, int16, MemoryContext);

typedef struct WideCheck {
	Relation	 rel;
	ReadWideBlob read_blob;
} WideCheck;

typedef struct HeapCheck {
	Relation		   index;
	void			  *tracker;
	SiftCdiValidation *moves;
} HeapCheck;

static bool chk_wide_cb(const SiftGranuleView *v pg_attribute_unused(), int col pg_attribute_unused(), uint16 row pg_attribute_unused(), const char *ref, uint32 len, void *arg) {
	WideCheck *check = arg;
	Datum	   blob;

	CHECK_FOR_INTERRUPTS();
	blob = check->read_blob(check->rel, ref, len, InvalidOid, -1, CurrentMemoryContext);
	pfree(DatumGetPointer(blob));
	return false;
}
static void chk_mark_live_cb(void *arg, const SiftF2Batch *b) { sift_f2s3_chk_heap_mark_rs(arg, b->tid, b->live, b->n); }

static void
chk_heap_flush_recheck(HeapCheck *check)
{
	const uint64 *tids = NULL;
	int			  n = 0;
	sift_f2s3_chk_heap_recheck_slice_rs(check->tracker, &tids, &n);
	for (int i = 0; i < n; i++) {
		CHECK_FOR_INTERRUPTS();
		if (!sift_cdi_validation_holds(check->index, check->moves, tids[i]))
			SIFT_CORRUPT(check->index,
						 "The heap tuple (%u,%u) is visible to the snapshot and is not in the index.",
						 (BlockNumber) (tids[i] >> 16), (unsigned) (tids[i] & 0xFFFF));
	}
#ifdef SIFT_TESTING
	sift_test_check_rechecks += n;
#endif
	sift_f2s3_chk_heap_recheck_clear_rs(check->tracker);
}
static void chk_heap_tid_cb(Relation index, ItemPointer tid, Datum *values pg_attribute_unused(), bool *isnull pg_attribute_unused(), bool alive, void *state) {
	uint64 addr = alive ? sift_f2_tid(tid) : 0;
	uint8  act = alive ? sift_f2s3_chk_heap_tid_step_rs(((HeapCheck *) state)->tracker, addr) : 0;
	if (act == 1)
		SIFT_CORRUPT(index, "The heap tuple (%u,%u) is visible to the snapshot and is not in the index.",
					 (BlockNumber) (addr >> 16), (unsigned) (addr & 0xFFFF));
	else if (act == 3)
		chk_heap_flush_recheck(state);
}
PGDLLEXPORT void sift_f2_check_keys_worker(dsm_segment *seg pg_attribute_unused(), shm_toc *toc) {
	SiftParWorker w;
	SiftErrCtx	  err;
	ChkKeyShared *sh;

	sift_par_worker_begin(&w, toc);
	sh = w.shared;
	sift_errctx_push_diagnostic(&err, RelationGetRelid(w.index));
	SIFT_RS_CALL(w.index, sift_f2s3_chk_run_units_rs(w.index, sh->units, sh->nunits, &sh->next,
													 &((ChkKeyCounts *) w.parts)[ParallelWorkerNumber],
													 &_sift_eb));
	sift_errctx_pop(&err);
	sift_par_worker_end(&w);
}
void sift_tail_write_preferred(Relation rel, const SiftExtent *ext, int n, void (*write_fn)(void *arg), void *arg) {
	MemoryContext old_cx = CurrentMemoryContext;
	if (n <= 0)
		return write_fn(arg);
	PG_TRY();
	{
		sift_part_prefer_extents(rel, ext, n);
		write_fn(arg);
	}
	PG_CATCH();
	{
		ErrorData *edata = sift_error_take(old_cx);
		HOLD_INTERRUPTS();
		sift_fsm_note_orphans(&rel->rd_locator);
		sift_part_release_preferred(rel);
		RESUME_INTERRUPTS();
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	sift_part_release_preferred(rel);
}
static void tail_pref_compact_cb(void *arg) {
	TailPrefArg		 *a = arg;
	SiftCompactResult res;
	if (a->kind == TAIL_PART) {
		uint64 gen = a->gen;
		a->rewritten =
			sift_partition_compact_opts(a->rel, a->part_id, a->key_lo, &gen, 1, &a->store->spec,
										sift_f2_store_cut(a->store), a->horizon, SIFT_COMPACT_TRY_JOIN,
										false, a->keep_dead, sift_f2s_bridge_needed(a->rel), &res);
	}
	else if (a->kind == TAIL_SCOPE)
		sift_f2_scope_move(a->rel, a->scope_ord);
}
void sift_f2s3_chk_test_bump(int tag, int delta) {
#ifdef SIFT_TESTING
	int *counters[] = {&sift_test_check_index_passes, &sift_test_check_heap_passes,
					   &sift_test_check_rechecks, &sift_test_check_owner_walks};

	if (tag >= 1 && tag <= lengthof(counters))
		*counters[tag - 1] += delta;
#endif
}
SiftStatus sift_f2s3_chk_mcxt_create_try(const char *name, MemoryContext *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_mem_allocset_create(CurrentMemoryContext, name)); }
SiftStatus sift_f2s3_chk_store_info_try(Relation rel, const SiftPartSpec **spec_out, ReadWideBlob *read_wide_out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftF2Store *store = sift_f2_store_open(rel);

		if (spec_out)
			*spec_out = &store->spec;
		if (read_wide_out)
			*read_wide_out =
				sift_am_oid_is_derived(rel->rd_rel->relam) ? NULL : store->host->read_wide_blob;
	); }

SiftStatus sift_f2s3_chk_visit_wide_try(Relation rel, ReadWideBlob read_wide_fn, const SiftGranuleView *v, int col, int nrows, SiftErrBuf *err) { SIFT_LEAF_TRY(
		WideCheck check = {rel, read_wide_fn};

		(void) sift_granule_visit_wide(v, col, col + 1, NULL, 0, nrows, chk_wide_cb, &check);
	); }

void sift_f2s3_chk_par_env(Relation rel, int *max_workers, bool *can_par, uint32 *limit_out) {
	*max_workers = max_parallel_maintenance_workers;
	*can_par = *max_workers > 0 && !RELATION_IS_LOCAL(rel) && !IsInParallelMode();
	*limit_out = sift_limit_or(check_key_units, 32768);
}
static void chk_add_counts(ChkKeyCounts *total, const ChkKeyCounts *counts) {
	total->parts += counts->parts;
	total->granules += counts->granules;
	total->rows += counts->rows;
}

SiftStatus
sift_f2s3_chk_par_run_try(Relation rel, const void *units, uint32 nunits, Size unit_sz, int nworkers,
						  ChkKeyCounts *counts_out, bool *ran_out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Size		   bytes = nunits * unit_sz;
		SiftParLeader *leader = sift_par_enter(false);

		*ran_out = false;
		if (sift_par_setup(leader, "sift_f2_check_keys_worker", nworkers,
						   offsetof(ChkKeyShared, units) + bytes, nworkers * sizeof(ChkKeyCounts), NULL))
		{
			ChkKeyShared *sh = leader->shared;

			sh->common = (SiftParCommon){.indexrelid = RelationGetRelid(rel)};
			sh->nunits = nunits;
			pg_atomic_init_u32(&sh->next, 0);
			memcpy(sh->units, units, bytes);
			PG_TRY();
			{
				int			 launched = sift_par_launch_workers(leader);
				ChkKeyCounts self = {0};

				SIFT_RS_CALL(rel, sift_f2s3_chk_run_units_rs(rel, sh->units, nunits, &sh->next, &self,
															 &_sift_eb));
				chk_add_counts(counts_out, &self);
				sift_par_wait(leader);
				for (int i = 0; i < launched; i++)
					chk_add_counts(counts_out, &((ChkKeyCounts *) leader->parts)[i]);
			}
			PG_FINALLY();
			{
				sift_par_end(leader);
			}
			PG_END_TRY();
			*ran_out = true;
		}
	); }

SiftStatus sift_f2s3_chk_heap_open_try(Relation index, Relation *heap_out, Snapshot *snap_out, int64 *cap_out, SiftCdiValidation **moves_out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Snapshot snap = GetTransactionSnapshot();
		Size	 bytes = Min(Max(sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, 1, 2), (Size) (64 * 1024)),
							 (Size) 256 << 20);

		if (index->rd_index->indcheckxmin &&
			!TransactionIdPrecedes(HeapTupleHeaderGetXmin(index->rd_indextuple->t_data), snap->xmin))
			snap = GetLatestSnapshot();
		*snap_out = RegisterSnapshot(snap);
		*heap_out = table_open(index->rd_index->indrelid, AccessShareLock);
		*moves_out = sift_cdi_validation_begin(*snap_out);
		*cap_out = Max(sift_limit_or(check_heap_tids, bytes / sizeof(uint64)), 2 * SIFT_MAX_OFFSET);
	); }

void sift_f2s3_chk_heap_close(Relation heap, Snapshot snap, SiftCdiValidation *moves) {
	if (moves)
		sift_cdi_validation_end(moves);
	if (snap)
		UnregisterSnapshot(snap);
	if (heap)
		table_close(heap, AccessShareLock);
}
SiftStatus sift_f2s3_chk_index_scan_try(Relation heap, Relation index, Snapshot snap, void *tracker, SiftErrBuf *err) { SIFT_LEAF_TRY(
		IndexScanDesc scan = sift_index_beginscan(heap, index, snap, 0);

		index_rescan(scan, NULL, 0, NULL, 0);
		pgstat_count_index_scan(index);
		sift_f2_scan_sink(scan, chk_mark_live_cb, tracker, NULL, 0);
		index_endscan(scan);
	); }

SiftStatus sift_f2s3_chk_heap_range_scan_try(Relation heap, Relation index, Snapshot snap, void *tracker, SiftCdiValidation *moves, SiftErrBuf *err) { SIFT_LEAF_TRY(
		IndexInfo	   *info = BuildIndexInfo(index);
		ItemPointerData lo, hi;
		HeapCheck		check = {index, tracker, moves};

		info->ii_Concurrent = true;
		ItemPointerSet(&lo, 0, FirstOffsetNumber);
		ItemPointerSet(&hi, MaxBlockNumber, MaxOffsetNumber);
		table_index_build_range_scan(heap, index, info, true, false, false, 0, InvalidBlockNumber,
									 chk_heap_tid_cb, &check,
									 sift_table_beginscan_tidrange(heap, snap, &lo, &hi));
		chk_heap_flush_recheck(&check);
	); }

SiftStatus
sift_f2s3_chk_blocks_lock_try(Relation rel, bool *held_out, int *skip_out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		bool held = CheckRelationLockedByMe(rel, ShareLock, true);

		*held_out = held;
		if (RecoveryInProgress())
			*skip_out = 1;
		else if (!held && !ConditionalLockRelation(rel, ShareLock))
			*skip_out = 2;
		else if (!sift_f2_maint_lock_try(rel)) {
			if (!held)
				UnlockRelation(rel, ShareLock);
			*skip_out = 3;
		}
		else
			*skip_out = 0;
	); }

void sift_f2s3_chk_blocks_unlock(Relation rel, bool held) {
	sift_f2_maint_lock_release(rel);
	if (!held)
		UnlockRelation(rel, ShareLock);
}
void sift_f2s3_chk_blocks_notice(Relation rel, const char *what, const char *why) {
	sift_stat_add(SIFT_STAT_CHECKS_INCOMPLETE, 1);
	ereport(NOTICE,
			(errmsg("sift relation \"%s\": %s were not checked, as %s", RelationGetRelationName(rel),
					what, why),
			 errhint("Run sift.check on the primary in a read-write transaction to check them.")));
}
bool sift_chk_read_only(bool *xid_unassignable) {
	*xid_unassignable = sift_xid_unassignable();
	return XactReadOnly;
}
typedef struct TailRelSnap {
	uint32		   high_water;
	uint32		   partdir_level;
	int			   nscopes;
	uint64		   manifest_version;
	uint64		   next_gen;
	uint32		   nblocks;
	uint64		   reusable;
	uint64		   quarantine;
	uint64		   struct_pending;
	uint64		   meta_free;
	uint32		   relid;
	RelFileLocator locator;
	bool		   relhasindex;
	bool		   standby_blocks_tail;
	bool		   xid_unassignable;
	bool		   step_active;
	bool		   step_spent;
	bool		   scoped;
	bool		   scanned_here;
	bool		   paced_keeps_dead;
} TailRelSnap;

typedef struct TailIoSnap {
	int64  hits;
	int64  reads;
	int64  dirtied;
	int64  written;
	uint64 wal;
	int64  temp_read;
	int64  temp_written;
} TailIoSnap;

SiftRehomeStats * sift_f2s3_tail_stats_ptr(void) { return &sift_rehome_stats; }

void
sift_f2s3_tail_visit(int tag)
{
#ifdef SIFT_TESTING
	static const SiftResourceId ids[] = {
		sift_resource_id(col_tail_rehome, tail_slab_run_start_visits, count),
		sift_resource_id(col_tail_rehome, tail_collect_visits, count),
		sift_resource_id(col_tail_rehome, admit_list_visits, count),
		sift_resource_id(col_tail_rehome, tail_relist_visits, count),
		sift_resource_id(col_tail_rehome, tail_rehome_manifest_visits, count),
		sift_resource_id(col_tail_rehome, rehome_begin_visits, count),
		sift_resource_id(col_tail_rehome, rehome_run_visits, count),
		sift_resource_id(col_tail_rehome, fsm_rehome_cut_visits, count),
	};

	if (tag >= 1 && tag <= lengthof(ids))
		sift_phase_visit(ids[tag - 1]);
#endif
}
SiftStatus sift_tail_rel_info(Relation rel, const SiftF2Store *store, bool derived, TailRelSnap *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out->nblocks = RelationGetNumberOfBlocks(rel);
		out->relid = RelationGetRelid(rel);
		out->locator = rel->rd_locator;
		out->relhasindex = rel->rd_rel->relhasindex;
		out->standby_blocks_tail = sift_maint_standby_blocks_tail();
		out->xid_unassignable = sift_xid_unassignable();
		out->step_active = sift_maint_step_active();
		out->scanned_here = sift_fsm_scanned_here(rel);
		out->paced_keeps_dead = store && sift_worker_paced() &&
								store->host->host_kind != SIFT_F2_HOST_INDEX && out->relhasindex;
		out->scoped = store && !derived && sift_f2_scoped(rel);
		out->step_spent = sift_maint_step_spent(sift_f2_step_budget());
	); }

void sift_f2s3_tail_io_snap(TailIoSnap *out) {
	out->hits = pgBufferUsage.shared_blks_hit;
	out->reads = pgBufferUsage.shared_blks_read;
	out->dirtied = pgBufferUsage.shared_blks_dirtied;
	out->written = pgBufferUsage.shared_blks_written;
	out->wal = pgWalUsage.wal_bytes;
	out->temp_read = pgBufferUsage.temp_blks_read;
	out->temp_written = pgBufferUsage.temp_blks_written;
}
void sift_tail_cursor_get(Relation rel, SiftTailCursor *out) { *out = sift_maint_tail_cursor(RelationGetRelid(rel)); }
void sift_tail_cursor_set(Relation rel, const SiftTailCursor *out) { sift_maint_tail_cursor_set(RelationGetRelid(rel), out); }
void sift_f2s3_tail_unlock_rel(Relation rel) { UnlockRelation(rel, AccessExclusiveLock); }

#ifdef SIFT_TESTING

SiftStatus sift_tail_test_move(SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "tail_move") != NULL)
			ereport(ERROR, (errcode(ERRCODE_DISK_FULL),
							errmsg("sift test: the pieces were written below the cut and their move "
								   "failed (tail_move)"))); /* check-errors: allow */
	); }
#endif

SiftStatus sift_f2s3_tail_scope_root_read_try(Relation rel, const SiftPart *part, const SiftSecDirEntry *root_sec, ScopeChunkExtent **chunks_out, uint32 *count_out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*chunks_out = NULL;
		*count_out = 0;
		(void) sift_scope_root_read(rel, part, root_sec, chunks_out, count_out);
	); }

SiftStatus sift_tail_relist_begin(Relation rel, bool *epoch, uint32 *key_sig, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_horizon_vacuum_read_begin(rel);
		*epoch = sift_struct_epoch_enter(rel);
		*key_sig = sift_f2_spec_key_sig(&sift_f2_store_open(rel)->spec);
	); }

void sift_tail_relist_end(Relation rel, bool epoch) {
	if (epoch)
		sift_struct_epoch_leave(rel);
	sift_horizon_vacuum_read_end(rel);
}
SiftStatus sift_f2s3_tail_scope_extent_open_try(Relation rel, const ScopeChunkExtent *ce, SiftPart **out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_scope_extent_open(rel, ce)); }

SiftStatus
sift_f2s3_tail_compact_pref_try(Relation rel, const SiftF2Store *store, uint32 kind, uint64 part_id,
								const uint8 *key_lo, uint64 gen, int scope_ord, uint64 horizon,
								bool keep_dead, const SiftExtent *ext, int next, bool *rewritten_out,
								SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		TailPrefArg a = {
			.rel = rel,
			.store = store,
			.kind = kind,
			.part_id = part_id,
			.key_lo = key_lo,
			.gen = gen,
			.scope_ord = scope_ord,
			.horizon = FullTransactionIdFromU64(horizon),
			.keep_dead = keep_dead,
		};

		sift_tail_write_preferred(rel, ext, next, tail_pref_compact_cb, &a);
		*rewritten_out = a.rewritten;
	); }

SiftStatus
sift_f2s3_tail_compact_lock_try(Relation rel, uint64 part_id, bool *got_out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*got_out = sift_part_lock_acquire(rel, part_id, SIFT_PART_COMPACT, ExclusiveLock, true));
}
SiftStatus sift_f2s3_tail_write_pref_cb_try(Relation rel, const SiftExtent *ext, int n, SiftUncommittedGuard *guard, void (*write_fn)(void *), void *arg, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (n > 0 && guard)
			sift_uncommitted_guard_track_extents(guard, ext, n);
		sift_tail_write_preferred(rel, ext, n, write_fn, arg);
	); }

SiftStatus sift_tail_invalidate(Relation rel, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_invalidate_now(rel)); }
SiftStatus sift_tail_request_derived(Relation rel, bool compressed, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_derived_request_for_base_part(
			rel, compressed ? SIFT_BASE_COMPRESSED : SIFT_BASE_L0_PUBLISHED, 0);
	); }

SiftStatus sift_tail_refresh(Relation rel, SiftErrBuf *err) { SIFT_LEAF_TRY((void) sift_f2_scope_request_refresh(rel)); }

#ifdef SIFT_TESTING

SiftStatus sift_tail_gate(bool finishing, SiftErrBuf *err) { SIFT_LEAF_TRY(SIFT_F2_GATE(finishing ? SIFT_F2_GATE_REHOME_FINISH : SIFT_F2_GATE_REHOME_WINDOW)); }
#endif

SiftStatus sift_tail_transform_move_event(Relation rel, uint32 slot, uint64 generation, BlockNumber header, BlockNumber cut, const SiftExtent *to, int nto, bool *ok, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*ok = sift_transform_move_event(rel, slot, generation, header, cut, to, nto));
}

SiftStatus
sift_tail_f2_scope_move_chunk(Relation rel, int ord, uint32 slot, uint64 generation, BlockNumber header,
							  BlockNumber cut, const SiftExtent *to, int nto, const SiftExtent *root_to,
							  int nroot_to, bool *ok, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		*ok = sift_f2_scope_move_chunk(rel, ord, slot, generation, header, cut, to, nto, root_to,
									   nroot_to);
	); }

SiftStatus sift_tail_f2_scope_move_tail(Relation rel, int ord, uint64 generation, BlockNumber header, BlockNumber cut, const SiftExtent *to, int nto, bool *ok, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*ok = sift_f2_scope_move_tail(rel, ord, generation, header, cut, to, nto));
}

extern const struct {
	void (*sift_col_hear_create)(Relation heap, Relation index);
	void (*sift_col_hear_drop_all)(Relation index);
	HearPlan (*sift_col_hear_plan)(Relation heap, Relation index, List *trigs);
	bool (*sift_col_hear_apply)(Relation heap, Relation index, const HearPlan *plan);
	bool (*sift_col_hear_may_make)(Relation heap, Relation index, bool concurrent);
	void (*sift_col_hear_remove)(Relation index);
	bool (*sift_col_swap_origin_evidence)(Relation heap, Relation index, bool row, SiftSwapOrigin *out);
} sift_fn_tbl_8_host;
#define sift_col_hear_create (sift_fn_tbl_8_host.sift_col_hear_create)
#define sift_col_hear_drop_all (sift_fn_tbl_8_host.sift_col_hear_drop_all)
#define sift_col_hear_plan (sift_fn_tbl_8_host.sift_col_hear_plan)
#define sift_col_hear_apply (sift_fn_tbl_8_host.sift_col_hear_apply)
#define sift_col_hear_may_make (sift_fn_tbl_8_host.sift_col_hear_may_make)
#define sift_col_hear_remove (sift_fn_tbl_8_host.sift_col_hear_remove)
#define sift_col_swap_origin_evidence (sift_fn_tbl_8_host.sift_col_swap_origin_evidence)

#ifdef SIFT_TESTING
#define F2R_HOLD(g) sift_test_hold(g)
#else
#define F2R_HOLD(g) ((void) 0)
#endif

typedef struct RootHearInfo {
	bool		  whole;
	bool		  deaf;
	bool		  tracking;
	uint32		  witness;
	TransactionId xmin;
} RootHearInfo;

SiftStatus f2r_hear_info(Relation rel, Relation idx, RootHearInfo *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Hear h[2];
		sift_col_hear_read(RelationGetRelid(rel), idx, sift_col_hear_find(idx, true), h);
		out->whole = h[0].ok && h[1].ok && h[0].witness == h[1].witness;
		out->deaf = sift_col_track_deaf(rel) != NULL;
		out->tracking = sift_col_track_on(idx);
		out->witness = h[0].witness;
		out->xmin = (h[0].frozen && h[1].frozen) ? FrozenTransactionId : h[0].witness;
	); }

typedef struct RootOriginEvidence {
	bool   found;
	bool   in_service;
	bool   ok;
	bool   ric;
	uint32 first;
	uint32 second;
	Oid	   trigger;
	bool   whole_address;
} RootOriginEvidence;

SiftStatus f2r_origin_evidence(Relation rel, Relation idx, bool check, bool concurrent, RootOriginEvidence *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftSwapOrigin orig;
		if (check) {
			F2R_HOLD(sift_test_col_track_gate);
			sift_col_track_check(rel, idx);
		}
		if ((!check || concurrent) && sift_col_swap_origin_evidence(rel, idx, true, &orig)) {
			out->found = true;
			out->in_service = orig.in_service;
			out->ok = orig.h[0].ok && orig.h[1].ok;
			out->ric = orig.ric;
			out->first = orig.h[0].witness;
			out->second = orig.h[1].witness;
			out->trigger = orig.first_trigger;
			out->whole_address = orig.whole && orig.tracks_addresses;
		}
	); }

SiftStatus
f2r_hear_step(Relation rel, Relation idx, int *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		HearPlan plan = sift_col_hear_plan(rel, idx, sift_col_hear_find(idx, true));
		if (plan.bad || sift_col_hear_plan_empty(&plan))
			*out = SIFT_MSTEP_DONE;
		else if (!ConditionalLockRelationOid(RelationGetRelid(rel), ShareRowExclusiveLock) ||
				 !sift_col_hear_apply(rel, idx, &plan))
			*out = SIFT_MSTEP_BUSY;
		else {
			CommandCounterIncrement();
			*out = SIFT_MSTEP_MORE;
		}
	); }

SiftStatus f2r_install_hear(Relation rel, Relation idx, bool concurrent, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		HearPlan plan = sift_col_hear_plan(rel, idx, sift_col_hear_find(idx, true));
		if (plan.bad || !sift_col_hear_plan_empty(&plan)) {
			bool may = sift_col_hear_may_make(rel, idx, concurrent);
			F2R_HOLD(sift_test_col_track_decided_gate);
			if (!may)
				ereport(NOTICE, (errmsg("sift_col index \"%s\": its track_changes triggers were "
										"not made, so deletes are checked in the heap",
										sift_col_final_name(idx)),
								 errdetail("Another statement holds the table, or a table above "
										   "it, and a REINDEX does not wait for it."),
								 errhint("ALTER INDEX %s SET (track_changes = 'off'), then SET "
										 "(track_changes = %s)",
										 sift_col_index_ref(idx),
										 quote_literal_cstr(sift_col_options_row_key(idx)))));
			else if (plan.bad) {
				sift_col_hear_drop_all(idx);
				sift_col_hear_create(rel, idx);
				CommandCounterIncrement();
			}
			else if (!sift_col_hear_apply(rel, idx, &plan))
				*out = true;
			else
				CommandCounterIncrement();
		}
	); }

typedef struct RootHearState {
	bool init;
	bool track_on;
	bool has_hear;
} RootHearState;

SiftStatus f2r_hear_state(Relation idx, RootHearState *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out->init = RelationGetNumberOfBlocks(idx) != 0;
		out->track_on = sift_col_track_on(idx);
		out->has_hear = sift_col_hear_find(idx, false) != NIL;
	); }

SiftStatus f2r_remove_hear(Relation idx, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation heap = sift_col_open_heap_briefly(idx, AccessExclusiveLock,
												   "change its track_changes triggers");
		sift_col_hear_remove(idx);
		table_close(heap, NoLock);
	); }

SiftStatus f2r_open_hear(Relation idx, Relation *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*out = sift_col_open_heap_briefly(idx, ShareRowExclusiveLock,
										  "change its track_changes triggers");
	); }

void f2r_close_hear(Relation rel) { table_close(rel, NoLock); }
typedef struct RootSealState {
	bool		ready;
	bool		unassignable;
	bool		valid;
	bool		busy;
	TimestampTz now;
	Relation	heap;
} RootSealState;

SiftStatus
f2r_seal_state(Relation rel, RootSealState *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		out->ready = rel->rd_rel->relkind == RELKIND_INDEX && sift_col_track_on(rel) &&
					 rel->rd_index->indisready;
		out->unassignable = out->ready && sift_xid_unassignable();
		out->valid = out->ready && !out->unassignable && rel->rd_index->indisvalid;
		if (out->ready && !out->unassignable && !out->valid) {
			Oid ids[2] = { RelationGetRelid(rel), rel->rd_index->indrelid };
			for (int k = 0; k < 2 && !out->busy; k++)
				if (OidIsValid(ids[k])) {
					LOCKTAG				  tag;
					int					  nh = 0;
					VirtualTransactionId *v;
					SET_LOCKTAG_RELATION(tag, MyDatabaseId, ids[k]);
					v = GetLockConflicts(&tag, ShareUpdateExclusiveLock, &nh);
					if (v)
						pfree(v);
					out->busy = nh > 0;
				}
		}
		out->now = GetCurrentTimestamp();
		if (out->valid)
			out->heap = try_table_open(rel->rd_index->indrelid, NoLock);
	); }

typedef struct RootXidBounds {
	TransactionId oldest;
	uint64		  next;
} RootXidBounds;

SiftStatus f2r_xid_bounds(Relation heap, RootXidBounds *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out->oldest = GetOldestNonRemovableTransactionId(heap);
		out->next = U64FromFullTransactionId(ReadNextFullTransactionId());
	); }

SiftStatus f2r_snapshot_conflict(Relation rel, uint64 xid, SiftErrBuf *err) { SIFT_LEAF_TRY((void) sift_wal_snapshot_conflict(rel, InvalidBlockNumber, FullTransactionIdFromU64(xid))); }
typedef struct RootSnapshotInfo {
	bool serializable;
	bool mvcc;
	bool inline_seal;
} RootSnapshotInfo;

void f2r_snapshot_info(Snapshot snap, RootSnapshotInfo *out) {
	out->serializable = IsolationIsSerializable();
	out->mvcc = snap && snap->snapshot_type == SNAPSHOT_MVCC;
	out->inline_seal = sift_maint_workers_disabled();
}
SiftStatus f2r_removable(Relation heap, TransactionId xmin, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = xmin == FrozenTransactionId || GlobalVisCheckRemovableXid(heap, xmin)); }
SiftStatus f2r_enqueue_seal(Relation rel, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftMaintReq req = { .db = MyDatabaseId,
							 .rel = RelationGetRelid(rel),
							 .kind = SIFT_MK_TRACK_SEAL,
							 .tier = SIFT_MAINT_TIER_DEFAULT };
		(void) sift_maint_enqueue_here(&req);
	); }

typedef struct RootSealEligibility {
	bool		eligible;
	Oid			oid;
	TimestampTz now;
	int64		nap_us;
} RootSealEligibility;

SiftStatus f2r_seal_eligibility(Relation rel, Relation heap, RootSealEligibility *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out->eligible =
			sift_async_maintenance && IsUnderPostmaster && !IsParallelWorker() &&
			!RecoveryInProgress() && rel->rd_rel->relpersistence != RELPERSISTENCE_TEMP &&
			rel->rd_index->indisvalid && sift_maint_options(rel)->enabled &&
			sift_col_track_on(rel) && sift_maint_here_available() && !sift_col_track_deaf(heap);
		if (out->eligible) {
			out->oid = RelationGetRelid(rel);
			out->now = GetCurrentTimestamp();
			out->nap_us = (int64) sift_maintenance_naptime * 1000;
		}
	); }

typedef struct RootOpenHeap {
	Relation heap;
	bool	 valid;
} RootOpenHeap;

SiftStatus f2r_open_heap(Relation rel, RootOpenHeap *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out->heap = table_open(rel->rd_index->indrelid, AccessShareLock);
		out->valid = rel->rd_index->indisvalid;
	); }

void f2r_close_heap(Relation rel) { table_close(rel, AccessShareLock); }
typedef struct RootReadiness {
	bool valid;
	bool can_inline;
	bool index_out;
	bool ended;
	bool pending;
} RootReadiness;

SiftStatus f2r_readiness(Relation rel, Relation heap, Snapshot snap, uint32 flags, TransactionId xid, RootReadiness *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out->valid = rel->rd_index->indisvalid;
		out->can_inline = TransactionIdIsNormal(xid) && !XactReadOnly && !RecoveryInProgress() &&
						  !IsParallelWorker() && !IsInParallelMode();
		out->index_out =
			sift_index_out(rel, (flags & SIFT_META_FLAG_QUARANTINED) ? SIFT_META_QUARANTINED : 0);
		out->ended = xid == FrozenTransactionId ||
					 (TransactionIdIsNormal(xid) &&
					  (TransactionIdPrecedes(xid, snap->xmin) ||
					   (!XidInMVCCSnapshot(xid, snap) && TransactionIdDidCommit(xid))));
		out->pending = AfterTriggerPendingOnRel(RelationGetRelid(heap));
	); }
