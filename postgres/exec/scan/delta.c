/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
/* check-memory: allow-allocs bounded per-query/per-granule */
#include "postgres.h"
#include "col/f2/journal.h"
#include "utils/tuplesort.h"
#include "utils/wait_event.h"
#include "core/cachebudget.h"
#include "access/subtrans.h"
#include "access/twophase.h"
#include "commands/tablespace.h"
#include "optimizer/optimizer.h"
#include "pgstat.h"
#include "utils/syscache.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/meta.h"
#include "col/f2/ffi.h"
#include "col/f2/l0/shard_dir.h"
#include "col/col.h"
#include "col/f2/portable.h"
#include "col/granule/filter.h"
#include "col/f2/scan/int.h"
#include "col/f2/tier/ffi.h"
#include "col/f2/cube/int.h"
#include "col/f2/part/ffi.h"
#include "core/ffi.h"
#include "core/f2/ffi.h"
#include "core/sift.h"
#include "postgres/ffi.h"
#include "postgres/callbacks/exec.h"
static inline bool sift_f2_bridge_needs_tix(bool pending_deletes, const SiftTidBridge *br, bool tid_range) { return pending_deletes || br != NULL || tid_range; }
typedef struct SiftCdRestoreCtx {
	Relation index, heap;
	SiftF2Rel *f;
	IndexInfo *info;
	EState *estate;
	ExprContext *econtext;
	TupleTableSlot *slot;
	SiftCell *cells;
} SiftCdRestoreCtx;
typedef struct SiftCdScanInfo {
	SiftCdiScan *cd;
	MemoryContext cx;
	const SiftColPred *preds;
	int npreds;
	bool has_bound;
	int bound_leaf;
	bool has_union_keys;
} SiftCdScanInfo;
typedef struct SiftScanPgInfo {
	void *p[32];
	int n[7];
	uint64 tid_lo, tid_hi;
	uint16 rowwin_hi;
	bool rowwin_fwd;
	uint32 flags;
} SiftScanPgInfo;
typedef struct SiftScanOp {
	void *p[22];
	uint64 u0, u1, u2;
	uint32 g, g0;
	int k, n;
	bool b0, b1, b2;
} SiftScanOp;
void sift_cd_pg_xid_status(TransactionId xid, bool *cur, bool *progress, bool *commit, TransactionId *top, int *open_max) {
	SIFT_POINT("sift-cd-xid-status");
	bool current = TransactionIdIsCurrentTransactionId(xid);
	bool active = !current && TransactionIdIsInProgress(xid);
	if (cur)
		*cur = current;
	if (progress)
		*progress = active;
	if (commit)
		*commit = !current && !active && TransactionIdDidCommit(xid);
	if (top)
		*top = active ? SubTransGetTopmostTransaction(xid) : xid;
	if (open_max)
		*open_max = MaxBackends + max_prepared_xacts;
}
SiftStatus sift_cd_pg_restore_open_try(Relation index, SiftCdRestoreCtx **out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftCdRestoreCtx *rc = palloc0(sizeof(*rc));
		rc->index = index;
		rc->f = sift_f2_rel(rc->index);
		rc->heap = table_open(rc->index->rd_index->indrelid, AccessShareLock);
		rc->info = BuildIndexInfo(rc->index);
		rc->estate = CreateExecutorState();
		rc->econtext = GetPerTupleExprContext(rc->estate);
		rc->slot = table_slot_create(rc->heap, NULL);
		rc->cells = palloc_array(SiftCell, Max(rc->f->ncols, 1));
		rc->econtext->ecxt_scantuple = rc->slot;
		*out = rc;
	); }
SiftStatus sift_cd_pg_restore_step_try(SiftCdRestoreCtx *rc, SiftTxnStage *stage, uint64 new_tid, uint64 old_tid, bool has_old, SiftStageBy by, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ItemPointerData new_ip, old_ip;
		Datum values[INDEX_MAX_KEYS];
		bool isnull[INDEX_MAX_KEYS];
		uint8 old_key[SIFT_BOUND_BYTES];
		sift_tbl_tid_unpack(&new_ip, new_tid);
		SIFT_INVARIANT(table_tuple_fetch_row_version(rc->heap, &new_ip, SnapshotAny, rc->slot), "the new version of a row the transaction updated is in the heap of \"%s\"", RelationGetRelationName(rc->index));
		FormIndexDatum(rc->info, rc->slot, rc->estate, values, isnull);
		sift_f2_stage_row(rc->index, values, isnull, &new_ip, by);
		if (has_old) {
			sift_tbl_tid_unpack(&old_ip, old_tid);
			sift_f2_key_of(sift_col_rel(rc->index), rc->f, rc->cells, &old_ip, values, isnull, old_key);
			sift_stage_delete(stage, old_key, old_tid, by);
		}
		ExecClearTuple(rc->slot);
		ResetExprContext(rc->econtext);
	); }
SiftStatus sift_cd_pg_restore_close_try(SiftCdRestoreCtx *rc, SiftErrBuf *err) { SIFT_LEAF_TRY(
		pfree(rc->cells);
		ExecDropSingleTupleTableSlot(rc->slot);
		FreeExecutorState(rc->estate);
		table_close(rc->heap, AccessShareLock);
		pfree(rc);
	); }
void sift_cd_pg_scan_info(F2Scan *s, SiftCdScanInfo *out) {
	*out = (SiftCdScanInfo){.cd = s->cd,
							.cx = s->cx,
							.preds = s->preds,
							.npreds = s->npreds,
							.has_bound = s->bound != NULL,
							.bound_leaf = s->bound != NULL ? s->sink_leaves[s->bound_sink_leaf] : -1,
							.has_union_keys = s->union_keys != NULL};
}
void sift_cd_pg_scan_set_cd(F2Scan *s, SiftCdiScan *cd) { s->cd = cd; }
static void tbm_flush(F2TbmSink *k) {
	tbm_add_tuples(k->tbm, k->exact, k->ne, false);
	tbm_add_tuples(k->tbm, k->maybe, k->nm, true);
	k->ne = k->nm = 0;
}
void sift_scan_pg_set(F2Scan *s, int field, uintptr_t val) {
	if (field == 0)
		s->collected = val != 0;
	else if (field == 1)
		s->tids_unneeded = val != 0;
	else if (field == 2)
		s->part = (const SiftPartDesc *) val;
	else if (field == 3)
		s->cands = (const struct SiftPointCands *) val;
	else if (field == 4)
		s->caller_cx = (MemoryContext) val;
	else if (field == 5)
		s->pinned_plan = (const struct SiftPlanSnapshot *) val;
	else if (field == 6)
		s->part_cx = (MemoryContext) val;
	else if (field == 7)
		s->ntids += (int64) val;
	else if (field == 8)
		s->compiled = val != 0;
	else if (field == 9)
		s->last_manifest_ver = (uint64) val;
}
void sift_scan_pg_info(F2Scan *s, SiftScanPgInfo *out) {
	uint32 f = ((s->sink != NULL) << 0) | ((s->part_sink != NULL) << 1) | ((s->part_dict_sink != NULL) << 2) |
			   ((s->zone_sink != NULL) << 3) | ((s->gran_sink != NULL) << 4) | ((s->tbm != NULL) << 5) |
			   ((s->stream != NULL) << 6) | ((s->sort != NULL) << 7) | ((s->pinwin != NULL) << 8) |
			   ((s->row_mask != NULL) << 9) | ((s->cd != NULL) << 10) | ((s->sink_maybe) << 11) |
			   ((s->sink_deferred) << 12) | ((s->heap_decide) << 13) | ((s->tids_unneeded) << 14) |
			   ((s->recheck_all) << 15) | ((s->survey) << 16) | ((s->possible) << 17) | ((s->compiled) << 18) |
			   ((s->tid_range) << 19) | (sift_f2_scan_whole_parts(s) << 20) |
			   ((s->keys.n_in_vals > 0 || s->keys.n > 1 || s->keys.hull.has_lo || s->keys.hull.has_hi) << 21) |
			   ((s->bound != NULL && s->bound->active) << 22) | ((s->order.granules_seen > 0) << 23) |
			   (sift_f2_frontier_ready(s) << 24);
	*out = (SiftScanPgInfo){
		.p = {s->cx,
			  s->part_cx,
			  s->caller_cx,
			  (void *) s->preds,
			  s->psets,
			  s->cf,
			  s->cf_ok,
			  (void *) s->ret_leaf,
			  (void *) s->sink_leaves,
			  (void *) s->sink_dict,
			  (void *) s->skip_gens,
			  (void *) s->part,
			  (void *) s->pinned_plan,
			  (void *) s->router,
			  (void *) s->bridge,
			  (void *) s->cands,
			  (void *) s->bound,
			  (void *) s->preloaded,
			  (void *) s->zones,
			  (void *) s->dyn_preds,
			  s->grans,
			  s->bscores,
			  s->bridge_seen,
			  s->bridge_skipped,
			  (void *) (s->keys.hull.has_lo ? s->keys.hull.lo : NULL),
			  (void *) (s->keys.hull.has_hi ? s->keys.hull.hi : NULL),
			  &s->keys,
			  &s->time,
			  &s->keyplan,
			  &s->order,
			  (void *) s->gran_sink,
			  s->gran_arg},
		.n = {s->npreds, s->nret, s->nsink_leaves, s->nskip_gens, s->nzones, s->ndyn_preds, s->bound_sink_leaf},
		.tid_lo = s->tid_lo,
		.tid_hi = s->tid_hi,
		.rowwin_hi = s->rowwin.hi,
		.rowwin_fwd = s->rowwin.fwd,
		.flags = f};
}
void sift_scan_pg_misc_cb(int op, SiftScanOp *a) {
	F2Scan *s = (F2Scan *) a->p[1];
	if (op == 0)
		sift_cache_stats_pop((SiftScanCacheStats *) a->p[16]);
	else if (op == 2)
		a->p[16] = s->grans != NULL ? (void *) sift_cache_stats_push(&s->grans->cache) : NULL;
	else if (op == 4) {
		IndexScanDesc scan = (IndexScanDesc) a->p[16];
		a->p[0] = scan->indexRelation;
		a->p[3] = sift_f2_rel(scan->indexRelation);
		a->p[2] = sift_col_rel(scan->indexRelation)->schema;
		a->p[14] = scan->xs_snapshot != NULL ? scan->xs_snapshot : GetActiveSnapshot();
		a->b0 = RecoveryInProgress();
		if (s->pinned_plan == NULL && scan->xs_snapshot != NULL && IsMVCCSnapshot(scan->xs_snapshot)) {
			s->last_snap = scan->xs_snapshot;
			s->last_curcid = scan->xs_snapshot->curcid;
			s->last_cmdid = GetCurrentCommandId(false);
			s->has_rescan_snap = true;
		}
	} else if (op == 6)
		a->b0 = sift_f2_bridge_needs_tix(a->p[13] != NULL, s->bridge, s->tid_range);
	else if (op == 10)
		a->p[16] = s->row_mask != NULL ? (void *) s->row_mask->rows(s->row_mask->arg, s->part->part_gen, a->g) : NULL;
	else if (op == 13)
		a->k = ((PartPreds *) a->p[9])->daymask != NULL ? ((PartPreds *) a->p[9])->daymask->col : -1;
	else if (op == 14)
		f2_note_dirty_granule(s, (uint32) a->u0);
	else if (op == 15)
		s->survey_granules += a->u0;
}
SiftStatus sift_scan_put(F2Scan *s, const SiftColSchema *schema, uint64 tid, bool maybe, const ColView *views, int row, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		if (s->tbm != NULL) {
			F2TbmSink *k = s->tbm;
			sift_f2_tid_set(maybe ? &k->maybe[k->nm++] : &k->exact[k->ne++], tid);
			if (k->ne == F2_TID_BATCH || k->nm == F2_TID_BATCH)
				tbm_flush(k);
		} else
			sift_f2_scan_sort_put(s, schema, tid, maybe, views, row);
	);
}
SiftStatus sift_scan_bind_filter(F2Scan *s, SiftCfiltPred *preds, bool *valid, const SiftAdaptiveFilter *order, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		s->cf = preds;
		s->cf_ok = valid;
		s->psets = sift_f2_pred_sets_new(s->cx, s->npreds);
		s->order = *order;
		s->compiled = true;
	);
}
SiftStatus sift_scan_load(F2Scan *s, Relation rel, SiftLazyGranule *lg, const int *chunks, int n, const uint16 *rows, int nrows, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_lazy_granule_load_framed(rel, lg, chunks, n, rows, nrows, s->grans ? &s->grans->sparse_decodes : NULL));
}
SiftStatus sift_scan_take(F2Scan *s, Relation rel, const SiftColSchema *schema, SiftF2PartPin *pin, const PartPreds *pp,
						  uint32 g, const bool *decided, const SiftPendDelIndex *px, Snapshot snap, bool *taken, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*taken = sift_pin_win_take(s->pinwin, rel, s, schema, pin, pp, g, decided, px, snap));
}
SiftStatus sift_scan_finish(F2Scan *s, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		if (s->tbm != NULL)
			tbm_flush(s->tbm);
		else if (s->stream != NULL)
			sift_f2_stream_finish(s);
		else if (s->sort != NULL)
			tuplesort_performsort(s->sort);
	);
}
SiftStatus sift_pg_f2scan_preagg_record_unit(void *p_0, void *p_1, int32 *i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*i32_1) = (int32) sift_preagg_record_unit(p_0, sift_preagg_stored_part(p_0, p_1), p_1)); }
typedef struct PreparedScan {
	Relation irel;
	Snapshot snap;
	F2Scan *scan_s;
	SiftF2Rel *f;
	const struct SiftScopeRouter *router;
	SiftF2KeySet *keys;
	SiftF2TimeWin *time;
	bool possible;
	bool union_keys;
	bool survey;
	bool recovery;
	int npreds;
	uint64 heard_xmin;
} PreparedScan;
SiftStatus f2e_parallel_prepare(IndexScanDesc scan, PreparedScan *prepared, SiftErrBuf *err) { SIFT_LEAF_TRY(
		F2Scan *s = scan->opaque;
		Relation rel = scan->indexRelation;
		Snapshot snap = scan->xs_snapshot ? scan->xs_snapshot : GetActiveSnapshot();
		if (!s->prepared)
			sift_f2_scan_prepare(scan, s);
		if (s->possible && !s->compiled)
			compile_preds(s, sift_col_rel(rel)->schema);
		prepared->irel = rel;
		prepared->snap = snap;
		prepared->scan_s = s;
		prepared->f = sift_f2_rel(rel);
		prepared->router = s->router;
		prepared->keys = &s->keys;
		prepared->time = &s->time;
		prepared->possible = s->possible;
		prepared->union_keys = s->union_keys != NULL;
		prepared->survey = s->survey;
		prepared->recovery = RecoveryInProgress();
		prepared->npreds = s->npreds;
		prepared->heard_xmin = sift_f2_deletes_heard(rel, scan->heapRelation, snap)
								   ? U64FromFullTransactionId(sift_vis_snap_xmin(snap))
								   : 0;
	); }
SiftStatus f2e_parallel_spans(Relation rel, F2Scan *scan, const SiftF2Rel *metadata, const SiftPartDesc *desc, uint32 part_id, int *count, uint32 **items, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftF2Spans sp;
		*count = sift_f2_granule_spans(rel, sift_part_open_desc(rel, desc, part_id), metadata,
									   &scan->keys, &scan->keyplan, &sp, CurrentMemoryContext);
		if (*count > 0) {
			Size size = *count * sizeof(sp.items[0]);
			*items = memcpy(palloc(size), sp.items, size);
		}
		sift_f2_spans_release(&sp);
	); }
SiftStatus f2e_parallel_units(Relation rel, F2Scan *scan, Snapshot snapshot, const uint64 *staged, int n, F2UnitFn collect, void *arg, uint64 magic, StringInfo *shared, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftPlanSnapshot *plan = sift_f2_scan_plan_get(rel, scan);
		StringInfo sh = makeStringInfo();
		uint64 hdr[2] = {magic, (uint64) n};
		sift_plan_ensure_hydrated(rel, &plan, scan->cx);
		appendBinaryStringInfo(sh, (const char *) hdr, sizeof(hdr));
		if (n > 0)
			appendBinaryStringInfo(sh, (const char *) staged, n * sizeof(uint64));
		walk_units(rel, scan, plan, snapshot, staged, n, false, collect, arg);
		*shared = sh;
	); }
SiftStatus f2e_morsel_init(IndexScanDesc scan, SiftF2Sink sink, void *arg, const int *leaves, int n, void *morsel, MemoryContextCallbackFunction drop_cb, bool *recheck, MemoryContext *part_cx, PartCx **part, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		F2Scan *s = scan->opaque;
		MemoryContext old = MemoryContextSwitchTo(s->cx);
		sift_standby_recycled_attach();
		s->sink = sink;
		s->sink_arg = arg;
		s->sink_leaves = leaves;
		s->nsink_leaves = n;
		sift_f2_scan_prepare(scan, s);
		*recheck = s->recheck_all;
		if (!*recheck) {
			if (!s->compiled)
				compile_preds(s, sift_col_rel(scan->indexRelation)->schema);
			sift_on_reset(s->cx, drop_cb, morsel);
			s->morsel = morsel;
			*part_cx = sift_mem_allocset_exact_create(s->cx, "sift f2 morsel part");
			*part = palloc0(sizeof(PartCx));
		}
		MemoryContextSwitchTo(old);
	); }
void f2e_morsel_get(IndexScanDesc scan, void **morsel) {
	F2Scan *s = scan->opaque;
	*morsel = s->morsel;
}
typedef struct MorselContext {
	MemoryContext previous;
	SiftErrCtx error;
	SiftScanCacheStats *cache;
	Snapshot snap;
	const SiftColSchema *schema;
} MorselContext;
static void morsel_begin(IndexScanDesc scan, MorselContext *ctx) {
	F2Scan *s = scan->opaque;
	ctx->schema = sift_col_rel(scan->indexRelation)->schema;
	ctx->snap = scan->xs_snapshot ? scan->xs_snapshot : GetActiveSnapshot();
	ctx->previous = MemoryContextSwitchTo(s->cx);
	ctx->cache = s->grans ? sift_cache_stats_push(&s->grans->cache) : NULL;
}
#define MORSEL_TRY(scan, err)                                                                      \
	SiftStatus status;                                                                             \
	SIFT_HOST_TRY(err, status)                                                                     \
	{                                                                                              \
		F2Scan *s = scan->opaque;                                                                  \
		Relation rel = scan->indexRelation;                                                        \
		MorselContext ctx;                                                                         \
		morsel_begin(scan, &ctx);                                                                  \
		PG_TRY();                                                                                  \
		{                                                                                          \
			sift_errctx_push(&ctx.error, RelationGetRelid(rel));
#define MORSEL_END()                                                                               \
	sift_errctx_pop(&ctx.error);                                                                   \
	}                                                                                              \
	PG_FINALLY();                                                                                  \
	{                                                                                              \
		if (s->grans)                                                                              \
			sift_cache_stats_pop(ctx.cache);                                                       \
		MemoryContextSwitchTo(ctx.previous);                                                       \
	}                                                                                              \
	PG_END_TRY();                                                                                  \
	}                                                                                              \
	SIFT_HOST_CATCH();                                                                             \
	return status
SiftStatus f2e_morsel_pending(IndexScanDesc scan, uint64 part_id, BlockNumber head, const SiftPendDelIndex *staged, SiftPendDelIndex **pending, SiftErrBuf *err) {
	MORSEL_TRY(scan, err) {
		*pending = sift_f2_pending_index_head(rel, part_id, head, ctx.snap, staged);
	}
	MORSEL_END();
}
SiftStatus f2e_morsel_slab(IndexScanDesc scan, const SiftPartitionEntry *entry, const SiftPendDelIndex *pending, BlockNumber head, SiftErrBuf *err) {
	MORSEL_TRY(scan, err) {
		scan_slab(rel, s, sift_f2_rel(rel), ctx.schema, entry, head, pending, ctx.snap);
	}
	MORSEL_END();
}
SiftStatus f2e_morsel_open(IndexScanDesc scan, const SiftPartDesc *desc, SiftF2PinSlot *slot, MemoryContext cx,
				const SiftPartitionEntry *entry, const SiftPartTailView *tail, PartCx *part,
				uint32 part_id, uint64 version, SiftF2PartPin **held, bool *opened, SiftErrBuf *err)
{
	MORSEL_TRY(scan, err) {
		sift_f2_pin_slot_attach(sift_f2_scan_pin(rel, desc, part_id), slot, held);
		(*held)->ext_holds++;
		s->part = desc;
		s->tids_unneeded = false;
		s->cands = NULL;
		F2_STAT(parts_read);
		MemoryContextSwitchTo(cx);
		*opened = part_open(rel, s, ctx.schema, entry, tail, version, *held, ctx.snap,
							PG_UINT32_MAX, part);
		MemoryContextSwitchTo(s->cx);
	}
	MORSEL_END();
}
SiftStatus f2e_morsel_span(IndexScanDesc scan, SiftF2PartPin *pin, const PartCx *part, const SiftPendDelIndex *pending, uint32 first, uint32 count, bool opened, bool tids_unneeded, SiftErrBuf *err) {
	MORSEL_TRY(scan, err) {
		s->tids_unneeded = tids_unneeded;
		if (opened)
			scan_span(rel, s, ctx.schema, pin, &part->pp, first, first + count, pending, ctx.snap);
		else if (s->grans)
			s->grans->pruned_dict += count;
	}
	MORSEL_END();
}
