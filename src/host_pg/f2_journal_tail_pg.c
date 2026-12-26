/* host_pg/f2_journal_tail_pg.c - Thin SIFT_HOST_TRY PG leaf dispatcher for check/journal/tail. */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "postgres.h"
#include "executor/instrument.h"
#include "access/heapam.h"
#include "pgstat.h"
#include "utils/datum.h"
#include "agg/stats.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/connect.h"
#include "col/f2/derived/derived.h"
#include "col/f2/journal.h"
#include "col/f2/key_sig.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/tail_int.h"
#include "core/maint/sched.h"
#include "col/f2/vacuum/run.h"
#include "col/track_hear.h"
#include "core/catalog.h"
#include "core/catmemo.h"
#include "core/catname.h"
#include "core/depend.h"
#include "core/f2/gate.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/page_io.h"
#include "core/parbuild.h"
#include "core/quarantine/quarantine.h"
#include "core/restrict.h"
#include "core/shm/dsmreg.h"
#include "core/shm/struct_epoch.h"
#include "core/tempfile.h"

#define SIFT_KJ_SHM_NAME "sift_kj_summary_1"

typedef struct F2rCall
{
	void	   *p[8];
	int64		i[6];
	uint64		u[6];
	bool		b[4];
} F2rCall;
typedef struct ChkKeyCounts
{
	uint64		parts, granules, rows;
} ChkKeyCounts;
typedef struct ChkKeyShared
{
	SiftParCommon common;
	pg_atomic_uint32 next;
	uint32		nunits;
	uint8		units[FLEXIBLE_ARRAY_MEMBER];
} ChkKeyShared;
typedef struct TailPrefArg
{
	Relation	rel;
	const SiftF2Store *store;
	uint32		kind;
	uint64		part_id;
	const uint8 *key_lo;
	uint64		gen;
	int			scope_ord;
	FullTransactionId horizon;
	bool		keep_dead, rewritten;
} TailPrefArg;

static inline uint64 su4(uint64 *o, uint64 a, uint64 b, uint64 d, uint64 e) { return (o[0] = a, o[1] = b, o[2] = d, o[3] = e, a); }
static inline int64 si4(int64 *o, int64 a, int64 b, int64 d, int64 e) { return (o[0] = a, o[1] = b, o[2] = d, o[3] = e, a); }
static inline bool sb4(bool *o, bool a, bool b, bool d, bool e) { return (o[0] = a, o[1] = b, o[2] = d, o[3] = e, a); }
static inline void *sp4(void **o, void *a, void *b, void *d, void *e) { return (o[0] = a, o[1] = b, o[2] = d, o[3] = e, a); }

#ifdef SIFT_TESTING
int			sift_test_check_index_passes = 0, sift_test_check_heap_passes = 0, sift_test_check_rechecks = 0, sift_test_check_owner_walks = 0;
extern int64 sift_f2s3_jrnl_test_read_rs(int32 which, bool reset);
PG_FUNCTION_INFO_V1(sift_test_journal_slot_probes);
PG_FUNCTION_INFO_V1(sift_test_journal_lookup_stats);
Datum sift_test_journal_slot_probes(PG_FUNCTION_ARGS) { PG_RETURN_INT64(sift_f2s3_jrnl_test_read_rs(0, PG_GETARG_BOOL(0))); }
Datum sift_test_journal_lookup_stats(PG_FUNCTION_ARGS) { PG_RETURN_INT64(sift_f2s3_jrnl_test_read_rs(PG_GETARG_INT32(0) == 0 ? 1 : 2, PG_GETARG_BOOL(1))); }
#endif

SiftRehomeStats sift_rehome_stats;
static SiftCatMemo track_memo_ring, map_spec_ring;

extern SiftStatus sift_f2s3_chk_run_units_rs(Relation rel, const void *units, uint32 nunits, void *next_atomic, void *counts_out, SiftErrBuf *err);
extern void sift_f2s3_chk_heap_mark_rs(void *tracker, const uint64 *tids, const uint64 *live, int n);
extern uint8 sift_f2s3_chk_heap_tid_step_rs(void *tracker, uint64 tid);
extern void sift_f2s3_chk_heap_recheck_slice_rs(void *tracker, const uint64 **tids_out, int *n_out);
extern void sift_f2s3_chk_heap_recheck_clear_rs(void *tracker);
extern SiftConnWhy sift_f2s3_jrnl_ops_take(Relation heap, Relation index, Snapshot snap, SiftConnStamp *stamp);
extern SiftConnWhy sift_f2s3_jrnl_ops_vouches(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap);
extern uint64 sift_f2s3_jrnl_ops_inserted_rows(Relation heap, Relation index, const SiftConnStamp *stamp);
extern SiftConnWhy sift_f2s3_jrnl_ops_changed(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool heap_rows, SiftConnKeys *out);
extern bool sift_f2s3_jrnl_ops_unchanged(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap);
extern bool sift_f2s3_jrnl_ops_state(Relation index, uint64 *lineage, uint64 *records);
extern void sift_f2s3_jrnl_xact_cb_rs(int event);
extern void sift_f2s3_jrnl_subxact_cb_rs(int event, SubTransactionId mysubid, SubTransactionId parentsubid);
extern void sift_f2s3_jrnl_shm_init_rs(void *ptr);
extern void sift_rs_opt_plan_dir(uint32 dm, uint32 dnf, uint32 dnr, uint32 gm, uint32 gnf, uint32 gnr, SiftScopeOptDirHdr *out);

void
sift_scope_meta_fit(const SiftScopeMeta *m, SiftScopeCubeAcc *a)
{
	const SiftScopeMapMeasures *maps = &m->map_meas;
	SiftScopeShape to = a->shape;
	if (!maps->n || m->list_meas.n || !a->shape.nmeas || a->shape.nmeas >= maps->entry[0].slot + maps->n)
		return;
	to.nmeas = maps->entry[0].slot + maps->n;
	for (int i = 0; i < maps->n; i++)
	{
		const SiftScopeMapMeasure *e = &maps->entry[i];
		int			first = 0;
		while (maps->entry[first].val_leaf != e->val_leaf)
			first++;
		if (e->slot >= a->shape.nmeas)
			(sift_mm_test(a->shape.float_meas, maps->entry[first].slot) ? (sift_mm_set(&to.float_meas, e->slot), 0) : 0, sift_mm_test(a->shape.bin_meas, maps->entry[first].slot) ? (sift_mm_set(&to.bin_meas, e->slot), 0) : 0);
	}
	sift_scube_widen(a, &to);
}

static void
opt_v2_emit(SiftOptStreamWriter *w, SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint16 tag, bool is_dir)
{
	if (!is_dir && ((!w->active && !w->base_nframes) || !w->nframes))
	{
		if (w->active && !(w->active = false))
			(sift_scpool_close(&w->payload), sift_scpool_close(&w->restarts), sift_scpool_close(&w->lengths));
	}
	else if (!is_dir)
	{
		uint64		s = sift_emit_begin_section(out, dir, nsec, tag);
		(w->base_pay_len > 0 ? (sift_scope_stream_range(out, &w->base_sec, 0, w->base_pay_len), 0) : 0, w->active ? (sift_scpool_stream_and_close(out, &w->payload), 0) : 0, sift_emit_end_section(out, dir, nsec, s));
	}
	else if (w->nframes > 0)
		(w->base_nrestarts > 0 ? (sift_scope_stream_range(out, &w->base_dir_sec, w->base_restarts_off, (uint64) w->base_nrestarts * sizeof(uint64)), 0) : 0, w->active ? (sift_scpool_stream_and_close(out, &w->restarts), 0) : 0, w->base_nframes > 0 ? (sift_scope_stream_range(out, &w->base_dir_sec, w->base_lengths_off, (uint64) w->base_nframes * sizeof(uint32)), 0) : 0, w->active ? (sift_scpool_stream_and_close(out, &w->lengths), 0) : 0, w->active = false);
}

void
sift_opt_writers_emit_v2(SiftOptWriters *w, SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec)
{
	SiftScopeOptDirHdr dh = {0};
	bool		hd = w->dset.nframes > 0, hg = w->group.nframes > 0;
	uint64		s;
	(opt_v2_emit(&w->dset, out, dir, nsec, SEC_SCOPE_DSET_STREAMS, false), opt_v2_emit(&w->group, out, dir, nsec, SEC_SCOPE_LAZY_GROUPS, false));
	if (!hd && !hg)
		return;
	(s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_OPT_DIR), sift_rs_opt_plan_dir(w->dset.magic, w->dset.nframes, w->dset.nrestarts, w->group.magic, w->group.nframes, w->group.nrestarts, &dh), sift_scope_write(out, &dh, sizeof(dh)), opt_v2_emit(&w->dset, out, NULL, NULL, 0, true), (hd && hg) ? (sift_scope_write_pad(out), 0) : 0, opt_v2_emit(&w->group, out, NULL, NULL, 0, true), sift_emit_end_section(out, dir, nsec, s));
}

const SiftColJournalOps sift_f2_journal_ops = {.accepts_auto_key = true, .ready = sift_f2_journal_ready, .on = sift_f2_journal_on, .take = sift_f2s3_jrnl_ops_take, .vouches = sift_f2s3_jrnl_ops_vouches, .inserted_rows = sift_f2s3_jrnl_ops_inserted_rows, .changed = sift_f2s3_jrnl_ops_changed, .unchanged = sift_f2s3_jrnl_ops_unchanged, .state = sift_f2s3_jrnl_ops_state, .alter = sift_f2_connect_alter, .fill = sift_conn_fill_none};

static bool
chk_wide_cb(const SiftGranuleView *v pg_attribute_unused(), int col pg_attribute_unused(), uint16 row pg_attribute_unused(), const char *ref, uint32 len, void *arg)
{
	F2rCall    *c = arg;
	CHECK_FOR_INTERRUPTS();
	return (pfree(DatumGetPointer(((Datum (*)(Relation, const char *, uint32, Oid, int16, MemoryContext)) c->p[1])((Relation) c->p[0], ref, len, InvalidOid, -1, CurrentMemoryContext))), false);
}

static void chk_mark_live_cb(void *arg, const SiftF2Batch *b) { sift_f2s3_chk_heap_mark_rs(arg, b->tid, b->live, b->n); }

static void
chk_heap_flush_recheck(F2rCall *c)
{
	const uint64 *tids = NULL;
	int			n = 0;
	sift_f2s3_chk_heap_recheck_slice_rs(c->p[3], &tids, &n);
	for (int i = 0; i < n; i++)
	{
		CHECK_FOR_INTERRUPTS();
		if (!sift_cdi_validation_holds((Relation) c->p[1], c->p[4], tids[i]))
			SIFT_CORRUPT((Relation) c->p[1], "The heap tuple (%u,%u) is visible to the snapshot and is not in the index.", (BlockNumber) (tids[i] >> 16), (unsigned) (tids[i] & 0xFFFF));
	}
#ifdef SIFT_TESTING
	sift_test_check_rechecks += n;
#endif
	sift_f2s3_chk_heap_recheck_clear_rs(c->p[3]);
}

static void
chk_heap_tid_cb(Relation index, ItemPointer tid, Datum *values pg_attribute_unused(), bool *isnull pg_attribute_unused(), bool alive, void *state)
{
	uint64		addr = alive ? sift_f2_tid(tid) : 0;
	uint8		act = alive ? sift_f2s3_chk_heap_tid_step_rs(((F2rCall *) state)->p[3], addr) : 0;
	if (act == 1)
		SIFT_CORRUPT(index, "The heap tuple (%u,%u) is visible to the snapshot and is not in the index.", (BlockNumber) (addr >> 16), (unsigned) (addr & 0xFFFF));
	else if (act == 3)
		chk_heap_flush_recheck(state);
}

PGDLLEXPORT void
sift_f2_check_keys_worker(dsm_segment *seg pg_attribute_unused(), shm_toc *toc)
{
	SiftParWorker w;
	SiftErrCtx	err;
	ChkKeyShared *sh;
	(sift_par_worker_begin(&w, toc), sh = w.shared, sift_errctx_push_diagnostic(&err, RelationGetRelid(w.index)));
	SIFT_RS_CALL(w.index, sift_f2s3_chk_run_units_rs(w.index, sh->units, sh->nunits, &sh->next, &((ChkKeyCounts *) w.parts)[ParallelWorkerNumber], &_sift_eb));
	(sift_errctx_pop(&err), sift_par_worker_end(&w));
}

static void jrnl_shm_init_cb(SIFT_DSM_INIT_ARGS) { sift_f2s3_jrnl_shm_init_rs(ptr); }
static void jrnl_xact_cb(XactEvent e, void *arg pg_attribute_unused()) { sift_f2s3_jrnl_xact_cb_rs((int) e); }
static void jrnl_subxact_cb(SubXactEvent e, SubTransactionId my, SubTransactionId par, void *arg pg_attribute_unused()) { sift_f2s3_jrnl_subxact_cb_rs((int) e, my, par); }

static int
jrnl_find_indkey(Relation idx, AttrNumber att, bool key_only)
{
	for (int j = 0, n = key_only ? IndexRelationGetNumberOfKeyAttributes(idx) : IndexRelationGetNumberOfAttributes(idx); j < n; j++)
		if (idx->rd_index->indkey.values[j] == att)
			return j;
	return -1;
}

void
sift_tail_write_preferred(Relation rel, const SiftExtent *ext, int n, void (*write_fn) (void *arg), void *arg)
{
	MemoryContext old_cx = CurrentMemoryContext;
	if (n <= 0)
		return write_fn(arg);
	PG_TRY();
	{
		(sift_part_prefer_extents(rel, ext, n), write_fn(arg));
	}
	PG_CATCH();
	{
		ErrorData  *edata = sift_error_take(old_cx);
		HOLD_INTERRUPTS();
		(sift_fsm_note_orphans(&rel->rd_locator), sift_part_release_preferred(rel));
		RESUME_INTERRUPTS();
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	sift_part_release_preferred(rel);
}

static void
tail_pref_compact_cb(void *arg)
{
	TailPrefArg *a = arg;
	SiftCompactResult res;
	if (a->kind == TAIL_PART)
	{
		uint64		gen = a->gen;
		a->rewritten = sift_partition_compact_opts(a->rel, a->part_id, a->key_lo, &gen, 1, &a->store->spec, sift_f2_store_cut(a->store), a->horizon, SIFT_COMPACT_TRY_JOIN, false, a->keep_dead, sift_f2s_bridge_needed(a->rel), &res);
	}
	else if (a->kind == TAIL_SCOPE)
		sift_f2_scope_move(a->rel, a->scope_ord);
}

static int
f2jt_chk_exec(int32 op, F2rCall *c)
{
	Relation	rel = (Relation) c->p[0];
	switch (op)
	{
		case 1:
#ifdef SIFT_TESTING
			if (c->i[0] >= 1 && c->i[0] <= 4)
				*(int *[4]){&sift_test_check_index_passes, &sift_test_check_heap_passes, &sift_test_check_rechecks, &sift_test_check_owner_walks}[c->i[0] - 1] += (int) c->i[1];
#endif
			return 0;
		case 2: return (c->p[1] = sift_mem_allocset_create(CurrentMemoryContext, (const char *) c->p[0]), 0);
		case 5:
			{
				const SiftF2Store *store = sift_f2_store_open(rel);
				return (sp4(c->p + 1, unconstify(SiftPartSpec *, &store->spec), sift_am_oid_is_derived(rel->rd_rel->relam) ? NULL : (void *) store->host->read_wide_blob, NULL, NULL), 0);
			}
		case 12: return ((void) sift_granule_visit_wide(c->p[2], (int) c->i[0], (int) c->i[0] + 1, NULL, 0, (int) c->i[1], chk_wide_cb, c), 0);
		case 18: return (c->i[0] = max_parallel_maintenance_workers, c->b[0] = max_parallel_maintenance_workers > 0 && !RELATION_IS_LOCAL(rel) && !IsInParallelMode(), c->u[0] = (uint32) sift_limit_or(check_key_units, 32768), 0);
		case 19:
			{
				Size		bytes = (Size) c->u[0] * (Size) c->u[1];
				SiftParLeader *leader = sift_par_enter(false);
				if (sift_par_setup(leader, "sift_f2_check_keys_worker", (int) c->i[0], offsetof(ChkKeyShared, units) + bytes, (Size) c->i[0] * sizeof(ChkKeyCounts), NULL))
				{
					ChkKeyShared *sh = leader->shared;
					ChkKeyCounts *tot = c->p[2];
					(sh->common = (SiftParCommon) {.indexrelid = RelationGetRelid(rel)}, sh->nunits = (uint32) c->u[0], pg_atomic_init_u32(&sh->next, 0), memcpy(sh->units, c->p[1], bytes));
					PG_TRY();
					{
						int			launched = sift_par_launch_workers(leader);
						ChkKeyCounts self = {0};
						SIFT_RS_CALL(rel, sift_f2s3_chk_run_units_rs(rel, sh->units, (uint32) c->u[0], &sh->next, &self, &_sift_eb));
						(tot->parts += self.parts, tot->granules += self.granules, tot->rows += self.rows, sift_par_wait(leader));
						for (int i = 0; i < launched; i++)
							(tot->parts += ((ChkKeyCounts *) leader->parts)[i].parts, tot->granules += ((ChkKeyCounts *) leader->parts)[i].granules, tot->rows += ((ChkKeyCounts *) leader->parts)[i].rows);
					}
					PG_FINALLY();
					{
						sift_par_end(leader);
					}
					PG_END_TRY();
					c->b[0] = true;
				}
				return 0;
			}
		case 20:
			{
				Snapshot	snap = GetTransactionSnapshot();
				Size		bytes = Min(Max(sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, 1, 2), (Size) (64 * 1024)), (Size) 256 << 20);
				if (rel->rd_index->indcheckxmin && !TransactionIdPrecedes(HeapTupleHeaderGetXmin(rel->rd_indextuple->t_data), snap->xmin))
					snap = GetLatestSnapshot();
				snap = RegisterSnapshot(snap);
				return (sp4(c->p + 1, table_open(rel->rd_index->indrelid, AccessShareLock), snap, sift_cdi_validation_begin(snap), NULL), c->i[0] = Max(sift_limit_or(check_heap_tids, bytes / sizeof(uint64)), 2 * SIFT_MAX_OFFSET), 0);
			}
		case 21: return (c->p[2] ? (sift_cdi_validation_end(c->p[2]), 0) : 0, c->p[1] ? (UnregisterSnapshot(c->p[1]), 0) : 0, rel ? (table_close(rel, AccessShareLock), 0) : 0);
		case 22:
			{
				IndexScanDesc scan = sift_index_beginscan(rel, c->p[1], c->p[2], 0);
				index_rescan(scan, NULL, 0, NULL, 0);
				pgstat_count_index_scan((Relation) c->p[1]);
				return (sift_f2_scan_sink(scan, chk_mark_live_cb, c->p[3], NULL, 0), index_endscan(scan), 0);
			}
		case 23:
			{
				IndexInfo  *info = BuildIndexInfo(c->p[1]);
				ItemPointerData lo, hi;
				(info->ii_Concurrent = true, ItemPointerSet(&lo, 0, FirstOffsetNumber), ItemPointerSet(&hi, MaxBlockNumber, MaxOffsetNumber), table_index_build_range_scan(rel, c->p[1], info, true, false, false, 0, InvalidBlockNumber, chk_heap_tid_cb, c, sift_table_beginscan_tidrange(rel, c->p[2], &lo, &hi)), chk_heap_flush_recheck(c));
				return 0;
			}
		case 24:
			{
				bool		held = c->b[0] = CheckRelationLockedByMe(rel, ShareLock, true);
				return (c->i[0] = RecoveryInProgress() ? 1 : (!held && !ConditionalLockRelation(rel, ShareLock)) ? 2 : (!sift_f2_maint_lock_try(rel)) ? (held ? 3 : (UnlockRelation(rel, ShareLock), 3)) : 0, 0);
			}
		case 25: return (sift_f2_maint_lock_release(rel), !c->b[0] ? (UnlockRelation(rel, ShareLock), 0) : 0);
		case 26:
			sift_stat_add(SIFT_STAT_CHECKS_INCOMPLETE, 1);
			ereport(NOTICE, (errmsg("sift relation \"%s\": %s were not checked, as %s", RelationGetRelationName(rel), (const char *) c->p[1], (const char *) c->p[2]), errhint("Run sift.check on the primary in a read-write transaction to check them.")));
			return 0;
		case 27: return (sb4(c->b, XactReadOnly, sift_xid_unassignable(), false, false), 0);
		default: return 0;
	}
}

static int
f2jt_jrnl_exec(int32 op, F2rCall *c)
{
	Relation	rel = (Relation) c->p[0];
	switch (op)
	{
		case 40:
#ifdef SIFT_TESTING
			if (c->i[0] >= 1 && c->i[0] <= 25)
			{
				static const SiftResourceId ids[25] = {
					sift_resource_id(col_journal_update, write_into_slot_visits, count), sift_resource_id(col_journal_update, changed_attrs_visits, count), sift_resource_id(col_journal_update, f2_journal_unaffected_visits, count), sift_resource_id(col_journal_lookup_mvcc, f2_unchanged_visits, count), sift_resource_id(col_journal_update, journal_subxact_visits, count),
					sift_resource_id(col_journal_update, hold_visits, count), sift_resource_id(col_journal_update, resolve_changes_visits, count), sift_resource_id(col_journal_update, already_changed_visits, count), sift_resource_id(col_journal_update, trim_slot_visits, count), sift_resource_id(col_journal_lookup_mvcc, restore_empty_header_visits, count),
					sift_resource_id(col_journal_connect, peek_bound_att_visits, count), sift_resource_id(col_journal_connect, explicit_key_att_visits, count), sift_resource_id(col_journal_connect, journal_consumer_key_visits, count), sift_resource_id(col_journal_connect, journal_check_drop_notnull_visits, count), sift_resource_id(col_lookup_deps, add_spec_visits, count),
					sift_resource_id(col_lookup_deps, discover_specs_visits, count), sift_resource_id(col_lookup_deps, map_specs_visits, count), sift_resource_id(col_lookup_deps, tuple_map_hash_visits, count), sift_resource_id(col_lookup_deps, journal_capture_maps_visits, count), sift_resource_id(col_lookup_deps, journal_added_visits, count),
					sift_resource_id(col_lookup_deps, i64_vec_push_visits, count), sift_resource_id(col_lookup_deps, i64_vec_unique_visits, count), sift_resource_id(col_lookup_deps, all_xids_covered_visits, count), sift_resource_id(col_journal_update, jrnl_shm_init_visits, count), sift_resource_id(col_journal_update, jrnl_shm_invalidate_visits, count),
				};
				for (uint32 i = 0; i < (uint32) c->u[0]; i++)
					sift_phase_visit(ids[c->i[0] - 1]);
			}
#endif
			return 0;
		case 42: return (c->b[0] = !sift_shm_is_exiting()) ? (c->p[0] = sift_dsm_try(SIFT_KJ_SHM_NAME, (Size) c->u[0], jrnl_shm_init_cb), 0) : 0;
		case 47:
#ifdef SIFT_TESTING
			if (sift_test_dsm_fail != NULL && strcmp(sift_test_dsm_fail, "journal_make") == 0)
				ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: journal anchor was not published (journal_make)")));	/* check-errors: allow */
#endif
			return 0;
		case 51: return (su4(c->u, c->b[0] ? GetCurrentTransactionId() : InvalidTransactionId, GetCurrentSubTransactionId(), c->b[1] ? GetTopTransactionId() : GetTopTransactionIdIfAny(), ReadNextTransactionId()), c->u[4] = c->b[2] ? GetLatestSnapshot()->xmin : InvalidTransactionId, sb4(c->b, RecoveryInProgress(), IsolationIsSerializable(), IsParallelWorker(), false), 0);
		case 52: return (c->b[1] = TransactionIdDidCommit((TransactionId) c->u[0]), c->b[0] = !TransactionIdIsCurrentTransactionId((TransactionId) c->u[0]) && !TransactionIdIsInProgress((TransactionId) c->u[0]) && !c->b[1], 0);
		case 53: return (c->u[1] = ((Snapshot) c->p[0])->xmin, sb4(c->b, ((Snapshot) c->p[0])->snapshot_type == SNAPSHOT_MVCC, TransactionIdIsNormal((TransactionId) c->u[0]) && (TransactionIdIsCurrentTransactionId((TransactionId) c->u[0]) || XidInMVCCSnapshot((TransactionId) c->u[0], c->p[0])), false, false), 0);
		case 54:
			{
				Relation	idx = c->p[1];
				bool		need_minor = c->b[0];
				sb4(c->b, idx && sift_index_quarantined(idx), idx && sift_quarantine_skips(idx, SIFT_SKIP_WRITE), idx && sift_col_track_on(idx), rel && AfterTriggerPendingOnRel(RelationGetRelid(rel)));
				return idx ? (su4(c->u, RelationGetRelid(idx), idx->rd_locator.spcOid, idx->rd_locator.dbOid, idx->rd_locator.relNumber), c->u[4] = RelationGetNumberOfBlocks(idx), c->u[5] = need_minor ? sift_meta_resolve_minor(idx) : 0, 0) : rel ? (c->u[0] = RelationGetRelid(rel), 0) : 0;
			}
		case 55:
			{
				const SiftColRel *r = c->b[0] ? sift_col_rel_built(rel) : sift_col_rel(rel);
				sb4(c->b, r && r->journal_known, r != NULL, false, false);
				return r ? (su4(c->u, r->journal_lineage, r->journal_hint_lineage, r->journal_full_mask, 0), c->i[0] = r->journal_key_att, 0) : 0;
			}
		case 56:
			{
				/* check-memory: allow no lock or catalog read between fetch and field writes */
				SiftColRel *r = sift_col_rel(rel);
				return c->i[0] == 0 ? (r->journal_lineage = c->u[0], r->journal_key_att = (AttrNumber) c->i[1], r->journal_known = true, 0) : c->i[0] == 1 ? (r->journal_known = false, 0) : (c->i[0] == 2 ? (r->journal_hint_lineage = c->u[0]) : 0, r->journal_full_mask = (uint16) c->u[1], 0);
			}
		case 57:
			{
				static bool hooked = false;
				return (sift_xact_touch(), (!hooked && (hooked = true)) ? (sift_xact_callback(jrnl_xact_cb, NULL), sift_subxact_callback(jrnl_subxact_cb, NULL), 0) : 0);
			}
		case 58: return !c->b[0] ? (c->p[0] = try_index_open((Oid) c->u[0], RowExclusiveLock), 0) : rel ? (c->b[1] ? (sift_derived_queue_change(rel, SIFT_BASE_L0_ROWS, GetCurrentSubTransactionId(), 0, true), 0) : 0, index_close(rel, NoLock), c->p[0] = NULL, 0) : 0;
		case 59: return c->b[0] ? (UnlockRelation(rel, ShareLock), 0) : (c->b[1] = ConditionalLockRelation(rel, ShareLock), 0);
		case 60: return !c->b[0] ? (c->u[1] = sift_catmemo_begin(c->i[0] == 0 ? &track_memo_ring : &map_spec_ring), 0) : (c->b[1] = sift_catmemo_valid(c->i[0] == 0 ? &track_memo_ring : &map_spec_ring, c->u[0]), 0);
		case 61:
			{
				uint32	   *w = c->p[2];
				bool		do_swap = c->b[2];
				if (c->b[0])
					c->b[0] = sift_col_track_deaf(rel) != NULL;
				if (c->b[1])
				{
					Hear		h[2];
					(sift_col_hear_read(RelationGetRelid(rel), c->p[1], sift_col_hear_find(c->p[1], true), h), c->b[1] = h[0].ok, c->b[2] = h[1].ok, w[0] = h[0].witness, w[1] = h[1].witness);
				}
				return do_swap ? (c->b[3] = sift_f2_track_swap_witness(rel, c->p[1], w), 0) : 0;
			}
		case 63:
			{
				SiftDependScan scan;
				SiftDependEdge e, *arr = NULL;
				int			n = 0, cap = 0;
				sift_depend_scan_begin(&scan, RelationRelationId, (Oid) c->u[0], c->b[0]);
				while (sift_depend_scan_next(&scan, &e))
				{
					if (n == cap)
					{
						cap = Max(8, cap * 2);
						arr = arr ? repalloc_array(arr, SiftDependEdge, cap) : palloc_array(SiftDependEdge, cap);
					}
					arr[n++] = e;
				}
				return (sift_depend_scan_end(&scan), c->p[0] = arr, c->i[0] = n, 0);
			}
		case 64:
			{
				List	   *oids = RelationGetIndexList(rel);
				int			n = list_length(oids), k = 0;
				Oid		   *arr = n > 0 ? palloc_array(Oid, n) : NULL;
				foreach_oid(ioid, oids)
					arr[k++] = ioid;
				return (list_free(oids), c->p[1] = arr, c->i[0] = n, 0);
			}
		case 65:
			{
				Relation	idx = c->p[1];
				AttrNumber	att = (AttrNumber) c->i[1];
				if (c->i[0] == 0)
				{
					if (sift_col_row_key_on(idx))
						for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(idx); i++)
							if (strcmp(NameStr(TupleDescAttr(RelationGetDescr(idx), i)->attname), sift_col_options_row_key(idx)) == 0)
								return (c->i[2] = idx->rd_index->indkey.values[i], 0);
					return 0;
				}
				if (c->i[0] == 1 || c->i[0] == 2 || c->i[0] == 5)
				{
					TupleDesc	d = RelationGetDescr(rel);
					bool		b0, b1, b2;
					if (c->i[0] == 5)
						att = (AttrNumber) (c->i[2] = sift_col_unique_key_att((Oid) c->u[0], NULL));
					(b0 = att > 0 && att <= d->natts && !TupleDescAttr(d, att - 1)->attisdropped, b1 = b0 && sift_conn_integer_type(TupleDescAttr(d, att - 1)->atttypid), b2 = b1 && sift_col_row_key_notnull(rel, att), sb4(c->b, c->i[0] == 5 ? b2 : b0, b1, b2, false));
					return c->i[0] != 5 ? (c->u[0] = (b1 && (c->i[0] == 2 || b2)) ? sift_col_row_key_unique(rel, att) : InvalidOid, 0) : 0;
				}
				if (c->i[0] == 3)
				{
					AttrNumber	a = InvalidAttrNumber;
					return (c->u[0] = sift_col_primary_key(rel, &a), c->i[2] = a, 0);
				}
				if (c->i[0] == 10)
				{
					if ((sift_col_is_index_oid((Oid) c->u[0]) || sift_relid_relam((Oid) c->u[0]) == sift_catalog()->preagg_am || sift_relid_relam((Oid) c->u[0]) == sift_catalog()->scope_am) && IndexGetRelation((Oid) c->u[0], true) != (Oid) c->u[1])
						ereport(ERROR, (errcode(ERRCODE_DEPENDENT_OBJECTS_STILL_EXIST), errmsg("cannot drop NOT NULL on column \"%s\" used as a journal key", NameStr(TupleDescAttr(RelationGetDescr(rel), att - 1)->attname)), errdetail("Index \"%s\" depends on this journal key.", get_rel_name((Oid) c->u[0]))));
					return 0;
				}
				if (c->i[0] == 12 && (sift_col_is_index_oid((Oid) c->u[0]) || sift_derived_kind(sift_relid_relam((Oid) c->u[0])) == SIFT_AM_PREAGG))
				{
					Relation	dep = NULL;
					const char *list;
					if (!sift_list_lookup_open_index((Oid) c->u[0], false, &dep))
						return (c->b[1] = true, 0);
					if (dep)
					{
						Oid			hoid = RelationGetRelid(rel);
						if (dep->rd_index && dep->rd_index->indrelid != hoid && (list = sift_list_lookup_option(dep)))
						{
							SiftListLookupDecl *d = sift_list_lookup_parse(list, "");
							if (sift_conn_relation_oid(dep->rd_index->indrelid, d->schema[1], d->relation[1], NoLock, true) == hoid)
								(si4(c->i + 1, get_attnum(hoid, d->lk_attr), get_attnum(hoid, d->key[0]), d->key[1] ? get_attnum(hoid, d->key[1]) : InvalidAttrNumber, 0), c->b[0] = AttributeNumberIsValid(c->i[1]) && AttributeNumberIsValid(c->i[2]) && (!d->key[1] || AttributeNumberIsValid(c->i[3])));
						}
						index_close(dep, AccessShareLock);
					}
					return 0;
				}
				return c->i[0] == 4 ? (LockRelationOid((Oid) c->u[0], AccessShareLock), 0) : c->i[0] == 6 ? (c->u[0] = RelationGetRelid(rel), 0) : c->i[0] == 7 ? (c->b[0] = sift_conn_is_consumer_edge(c->p[0], (Oid) c->u[0]), 0) : c->i[0] == 8 ? (c->i[1] = get_rel_relkind((Oid) c->u[0]), c->b[0] = IndexGetRelation((Oid) c->u[0], true) == (Oid) c->u[1], c->i[2] = sift_col_unique_key_att((Oid) c->u[0], NULL), 0) : c->i[0] == 9 ? (c->p[0] = table_open(sift_rel_must_exist((Oid) c->u[0]), NoLock), 0) : c->i[0] == 11 ? (table_close(rel, NoLock), 0) : 0;
			}
		case 67: return !c->b[0] ? (CacheInvalidateRelcache(rel), 0) : (SendSharedInvalidMessages(&(SharedInvalidationMessage) {.rc = {SHAREDINVALRELCACHE_ID, MyDatabaseId, RelationGetRelid(rel)}}, 1), 0);
		case 68:
			{
				TupleDesc	desc = RelationGetDescr(rel);
				for (int i = 0; i < desc->natts; i++)
				{
					Form_pg_attribute a = TupleDescAttr(desc, i);
					bool		n1, n2;
					Datum		v1, v2;
					if (!a->attisdropped && ((v1 = heap_getattr(c->p[1], i + 1, desc, &n1), v2 = heap_getattr(c->p[2], i + 1, desc, &n2), n1 != n2) || (!n1 && !datumIsEqual(v1, v2, a->attbyval, a->attlen))))
						c->u[0] |= sift_journal_attr(i + 1);
				}
				return 0;
			}
		case 69:
			{
				TupleDesc	desc = RelationGetDescr(rel);
				AttrNumber	att = (AttrNumber) c->i[0];
				bool		att_null = true;
				Datum		d = 0;
				text	   *t;
				c->b[1] = true;
				if (att <= 0 || att > desc->natts || TupleDescAttr(desc, att - 1)->attisdropped)
					return 0;
				if (c->p[2])
					d = heap_getattr(c->p[2], att, desc, &att_null);
				else
				{
					int			ia = jrnl_find_indkey(c->p[1], att, false);
					if (ia < 0 && !(c->b[1] = false))
						return 0;
					d = (att_null = ((const bool *) c->p[4])[ia], ((const Datum *) c->p[3])[ia]);
				}
				return !att_null ? (t = DatumGetTextPP(d), c->b[0] = true, c->p[5] = VARDATA_ANY(t), c->u[0] = VARSIZE_ANY_EXHDR(t), c->p[6] = ((Pointer) t != DatumGetPointer(d)) ? t : NULL, 0) : 0;
			}
		case 70:
			if (c->b[0])
				return (ReleaseBuffer((Buffer) c->i[0]), 0);
			{
				HeapTuple	tup = memset(c->p[2], 0, sizeof(HeapTupleData));
				Buffer		buf = InvalidBuffer;
				return (tup->t_self = *(ItemPointer) c->p[1], c->b[0] = heap_fetch(rel, SnapshotAny, tup, &buf, false), c->i[0] = buf, 0);
			}
		case 71:
			{
				HeapTuple	repl = c->p[2];
				AttrNumber	att = (AttrNumber) c->i[0];
				TupleDesc	desc = RelationGetDescr(rel);
				Oid			typid = TupleDescAttr(desc, att - 1)->atttypid;
				bool		chk = c->b[0];
				Datum		key = heap_getattr(c->p[1], att, desc, &c->b[0]);
				(c->u[0] = repl ? sift_f2_tid(&repl->t_self) : 0, c->b[1] = !c->b[0] && sift_col_int_datum(typid, key, &c->i[1]));
				return chk ? (c->b[3] = (key = heap_getattr(repl, att, desc, &c->b[2]), !c->b[2] && sift_col_int_datum(typid, key, &c->i[2])), 0) : 0;
			}
		case 72: return (c->u[0] = sift_f2_tid(c->p[4]), (c->i[2] = AttributeNumberIsValid((AttrNumber) c->i[0]) ? jrnl_find_indkey(c->p[1], (AttrNumber) c->i[0], true) : -1) >= 0 ? (c->b[0] = !((const bool *) c->p[3])[c->i[2]] && sift_col_int_datum(TupleDescAttr(RelationGetDescr(rel), (AttrNumber) c->i[0] - 1)->atttypid, ((const Datum *) c->p[2])[c->i[2]], &c->i[1]), 0) : 0);
		case 74:
			do
			{
				SIFT_INVARIANT(pg_strong_random(&c->u[0], sizeof(c->u[0])), "sift: could not generate a journal id");
			} while (c->u[0] == 0);
			return 0;
		case 75: return (strlcpy(c->p[1], c->i[0] == 0 ? RelationGetRelationName(rel) : NameStr(TupleDescAttr(RelationGetDescr(rel), (int) c->i[0] - 1)->attname), (Size) c->u[0]), 0);
		default: return 0;
	}
}

static int
f2jt_tail_exec(int32 op, F2rCall *c)
{
	Relation	rel = (Relation) c->p[0];
	switch (op)
	{
		case 80: return (c->p[0] = &sift_rehome_stats, 0);
		case 81:
#ifdef SIFT_TESTING
			if (c->i[0] >= 1 && c->i[0] <= 8)
				sift_phase_visit(((const SiftResourceId[8]){sift_resource_id(col_tail_rehome, tail_slab_run_start_visits, count), sift_resource_id(col_tail_rehome, tail_collect_visits, count), sift_resource_id(col_tail_rehome, admit_list_visits, count), sift_resource_id(col_tail_rehome, tail_relist_visits, count), sift_resource_id(col_tail_rehome, tail_rehome_manifest_visits, count), sift_resource_id(col_tail_rehome, rehome_begin_visits, count), sift_resource_id(col_tail_rehome, rehome_run_visits, count), sift_resource_id(col_tail_rehome, fsm_rehome_cut_visits, count)})[c->i[0] - 1]);
#endif
			return 0;
		case 86:
			{
				const SiftF2Store *store = c->p[1];
				(su4(c->u, RelationGetNumberOfBlocks(rel), RelationGetRelid(rel), rel->rd_locator.spcOid, rel->rd_locator.dbOid), c->u[4] = rel->rd_locator.relNumber, sb4(c->b, rel->rd_rel->relhasindex, sift_maint_standby_blocks_tail(), sift_xid_unassignable(), sift_maint_step_active()));
				return (c->i[0] = (sift_fsm_scanned_here(rel) ? 1 : 0) | (store && sift_worker_paced() && store->host->host_kind != SIFT_F2_HOST_INDEX && rel->rd_rel->relhasindex ? 2 : 0) | (store && sift_f2_scoped(rel) ? 4 : 0) | (sift_maint_step_spent(sift_f2_step_budget()) ? 8 : 0), 0);
			}
		case 87: return (si4(c->i, pgBufferUsage.shared_blks_hit, pgBufferUsage.shared_blks_read, pgBufferUsage.shared_blks_dirtied, pgBufferUsage.shared_blks_written), c->i[4] = pgBufferUsage.temp_blks_read, c->i[5] = pgBufferUsage.temp_blks_written, c->u[0] = pgWalUsage.wal_bytes, c->u[1] = sift_xlog_pages_written, 0);
		case 89: return (*(SiftTailCursor *) c->p[1] = sift_maint_tail_cursor(RelationGetRelid(rel)), 0);
		case 90: return (sift_maint_tail_cursor_set(RelationGetRelid(rel), c->p[1]), 0);
		case 96: return (UnlockRelation(rel, AccessExclusiveLock), 0);
		case 102: return c->i[0] == 0 ? (sift_horizon_vacuum_read_begin(rel), c->b[0] = sift_struct_epoch_enter(rel), c->u[0] = sift_f2_spec_key_sig(&sift_f2_store_open(rel)->spec), 0) : (c->b[0] ? (sift_struct_epoch_leave(rel), 0) : 0, sift_horizon_vacuum_read_end(rel), 0);
		case 106:
#ifdef SIFT_TESTING
			if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "tail_move") != NULL)
				ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the pieces were written below the cut and their move failed (tail_move)")));	/* check-errors: allow */
#endif
			return 0;
		case 108:
			{
				ScopeChunkExtent *chunks = NULL;
				uint32		cnt = 0;
				return ((void) sift_scope_root_read(rel, c->p[1], c->p[2], &chunks, &cnt), c->p[3] = chunks, c->u[0] = cnt, 0);
			}
		case 109: return (c->p[2] = sift_scope_extent_open(rel, c->p[1]), 0);
		case 111: return (c->b[0] = c->i[0] == 0 ? sift_transform_move_event(rel, (uint32) c->u[0], c->u[1], (BlockNumber) c->u[2], (BlockNumber) c->u[3], c->p[1], (int) c->i[2]) : c->i[0] == 1 ? sift_f2_scope_move_chunk(rel, (int) c->i[1], (uint32) c->u[0], c->u[1], (BlockNumber) c->u[2], (BlockNumber) c->u[3], c->p[1], (int) c->i[2], c->p[2], (int) c->i[3]) : sift_f2_scope_move_tail(rel, (int) c->i[1], c->u[1], (BlockNumber) c->u[2], (BlockNumber) c->u[3], c->p[1], (int) c->i[2]), 0);
		case 112:
			{
				TailPrefArg a = {rel, c->p[1], (uint32) c->u[0], c->u[1], c->p[2], c->u[2], (int) c->i[0], FullTransactionIdFromU64(c->u[3]), c->b[0], false};
				return (sift_tail_write_preferred(rel, c->p[3], (int) c->i[1], tail_pref_compact_cb, &a), c->b[1] = a.rewritten, 0);
			}
		case 114:
			if (c->i[0] == 6)
			{
				SIFT_F2_GATE(c->u[0] ? SIFT_F2_GATE_REHOME_FINISH : SIFT_F2_GATE_REHOME_WINDOW);
				return 0;
			}
			return c->i[0] == 1 ? (sift_f2_invalidate_now(rel), 0) : c->i[0] == 2 ? (sift_derived_request_for_base_part(rel, c->u[0] ? SIFT_BASE_COMPRESSED : SIFT_BASE_L0_PUBLISHED, 0), 0) : c->i[0] == 4 ? (sift_maint_stage(SIFT_PHASE_RELOCATE, c->u[0], c->u[1]), 0) : c->i[0] == 5 ? (sift_pacer_note_lock_yield(RelationGetRelid(rel)), 0) : c->i[0] == 7 ? ((void) sift_f2_scope_request_refresh(rel), 0) : 0;
		case 115: return (c->b[0] = sift_part_lock_acquire(rel, c->u[0], SIFT_PART_COMPACT, ExclusiveLock, true), 0);
		case 116: return ((c->i[0] > 0 && c->p[2]) ? (sift_uncommitted_guard_track_extents(c->p[2], c->p[1], (int) c->i[0]), 0) : 0, sift_tail_write_preferred(rel, c->p[1], (int) c->i[0], (void (*)(void *)) c->p[3], c->p[4]), 0);
		default: return 0;
	}
}

SiftStatus
f2jt_host_call(int32 op, F2rCall *c, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st)
	{
		(void) (op < 40 ? f2jt_chk_exec : op < 80 ? f2jt_jrnl_exec : f2jt_tail_exec)(op, c);
	}
	SIFT_HOST_CATCH();
	return st;
}
