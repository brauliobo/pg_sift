/*
 * src/host_pg/f1_leaf_a2.c - Thin SIFT_HOST_TRY-guarded PG C-API leaf dispatcher,
 * callback trampolines, ops tables, and globals for Format 1 par-build, choices, conn, and engines.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "access/nbtree.h"
#include "access/parallel.h"
#include "catalog/dependency.h"
#include "catalog/partition.h"
#include "catalog/pg_constraint.h"
#include "common/percentrepl.h"
#include "nodes/bitmapset.h"
#include "nodes/makefuncs.h"
#include "nodes/parsenodes.h"
#include "nodes/tidbitmap.h"
#include "storage/condition_variable.h"
#include "tcop/pquery.h"
#include "utils/date.h"
#include "utils/datum.h"
#include "utils/fmgrprotos.h"
#include "utils/portal.h"
#include "utils/typcache.h"
#include "utils/varlena.h"
#include "utils/wait_event.h"
#include "agg/agg.h"
#include "agg/cube.h"
#include "agg/engine.h"
#include "agg/expr/pg.h"
#include "agg/fuse/fuse.h"
#include "agg/group/int.h"
#include "agg/hybrid/hybrid.h"
#include "agg/pg_exec.h"
#include "agg/qual/bqual.h"
#include "agg/qual/grain.h"
#include "agg/scope/scope.h"
#include "agg/topn/rows.h"
#include "agg/topn/topn.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/pairs.h"
#include "agg/unnest/path.h"
#include "agg/unnest/test.h"
#include "agg/vclass.h"
#include "agg/vexpr.h"
#include "agg/win/datebin_pg.h"
#include "col/am/conn_route.h"
#include "col/f1/build.h"
#include "col/f1/build/choices_gen.h"
#include "col/f1/build/int.h"
#include "col/f1/conn/conn.h"
#include "col/f1/ktab.h"
#include "col/f1/preagg/preagg.h"
#include "col/f1/reader.h"
#include "col/f1/store_ops.h"
#include "col/f1/store_src.h"
#include "col/f1_engine/gorder_walk.h"
#include "col/f1_engine/store_ops_cal.h"
#include "col/f1_engine/store_ops_preagg_ext.h"
#include "col/f1_engine/store_ops_preagg_pred.h"
#include "col/f1_engine/store_ops_unnest.h"
#include "col/source_fold.h"
#include "core/depend.h"
#include "core/filter.h"
#include "core/int_key.h"
#include "core/parbuild.h"
#include "core/store/ops.h"
#include "core/tidbridge.h"
#include "core/waits.h"
#include "table/f1/rel.h"
#include "table/f1/table.h"
extern Datum sift_rs_f1a2_col_index_choices(PG_FUNCTION_ARGS);
extern Datum sift_rs_f1a2_help(PG_FUNCTION_ARGS);
extern Datum sift_rs_f1a2_col_unit_aggs_sql(PG_FUNCTION_ARGS);
extern Datum sift_rs_f1a2_col_unit_hists_sql(PG_FUNCTION_ARGS);
extern void sift_rs_f1a2_col_btree_worker(dsm_segment *seg, shm_toc *toc);
extern void sift_rs_col_merge_worker(dsm_segment *seg, shm_toc *toc);
extern void sift_rs_col_build_worker(dsm_segment *seg, shm_toc *toc);
PG_FUNCTION_INFO_V1(sift_col_index_choices);
PGDLLEXPORT Datum sift_col_index_choices(PG_FUNCTION_ARGS) { return sift_rs_f1a2_col_index_choices(fcinfo); }
PG_FUNCTION_INFO_V1(sift_help);
PGDLLEXPORT Datum sift_help(PG_FUNCTION_ARGS) { return sift_rs_f1a2_help(fcinfo); }
PG_FUNCTION_INFO_V1(sift_col_unit_aggs_sql);
PGDLLEXPORT Datum sift_col_unit_aggs_sql(PG_FUNCTION_ARGS) { return sift_rs_f1a2_col_unit_aggs_sql(fcinfo); }
PG_FUNCTION_INFO_V1(sift_col_unit_hists_sql);
PGDLLEXPORT Datum sift_col_unit_hists_sql(PG_FUNCTION_ARGS) { return sift_rs_f1a2_col_unit_hists_sql(fcinfo); }
PGDLLEXPORT void sift_col_btree_worker(dsm_segment *seg, shm_toc *toc) { sift_rs_f1a2_col_btree_worker(seg, toc); }
PGDLLEXPORT void sift_col_merge_worker(dsm_segment *seg, shm_toc *toc) { sift_rs_col_merge_worker(seg, toc); }
PGDLLEXPORT void sift_col_build_worker(dsm_segment *seg, shm_toc *toc) { sift_rs_col_build_worker(seg, toc); }
bool		sift_col_auto_connect = true;
int			sift_col_connect_refresh_pct = 10;
#ifdef SIFT_TESTING
extern Datum sift_rs_test_f1_ops(PG_FUNCTION_ARGS);
extern Datum sift_rs_test_f1_topn(PG_FUNCTION_ARGS);
extern Datum sift_rs_test_f1_unnest(PG_FUNCTION_ARGS);
extern Datum sift_rs_test_f1_match(PG_FUNCTION_ARGS);
PG_FUNCTION_INFO_V1(sift_test_par_participants);
PGDLLEXPORT Datum sift_test_par_participants(PG_FUNCTION_ARGS) { PG_RETURN_INT32(sift_rs_col_par_participants((double) PG_GETARG_INT64(0), PG_GETARG_INT32(1), PG_GETARG_BOOL(2), PG_GETARG_INT32(3))); }
PG_FUNCTION_INFO_V1(sift_test_f1_ops);
PGDLLEXPORT Datum sift_test_f1_ops(PG_FUNCTION_ARGS) { return sift_rs_test_f1_ops(fcinfo); }
PG_FUNCTION_INFO_V1(sift_test_f1_topn);
PGDLLEXPORT Datum sift_test_f1_topn(PG_FUNCTION_ARGS) { return sift_rs_test_f1_topn(fcinfo); }
PG_FUNCTION_INFO_V1(sift_test_f1_unnest);
PGDLLEXPORT Datum sift_test_f1_unnest(PG_FUNCTION_ARGS) { return sift_rs_test_f1_unnest(fcinfo); }
PG_FUNCTION_INFO_V1(sift_test_f1_match);
PGDLLEXPORT Datum sift_test_f1_match(PG_FUNCTION_ARGS) { return sift_rs_test_f1_match(fcinfo); }
int			sift_test_conn_fill = 0;
bool		sift_test_conn_no_horizon = false;
#endif
typedef struct SiftF1APgReq
{
	void	   *p[12];
	uint64		u64[6];
	int64		i64[4];
	double		f64[4];
	uint32		u32[6];
	int32		i32[6];
	bool		b[6];
} SiftF1APgReq;
#define F1A2_MAX_RANGES ((SIFT_COL_BTREE_WORKERS + 1) * 4 + 2)
typedef struct F1A2ColShared
{
	SiftParCommon common;
	BlockNumber nblocks, gap;
	uint32		nsbs, gapn;
	Size		budget;
	int			segcap, nslots, nlaunched;
	pg_atomic_uint32 next;
	ColScanAcc	scan;
	SiftColParGate gate;
} F1A2ColShared;
typedef struct F1A2MergeShared
{
	SiftParCommon common;
	int			n, nslices, nparticipants, nmax;
	pg_atomic_uint32 next;
	SiftSegEntry in[FLEXIBLE_ARRAY_MEMBER];
} F1A2MergeShared;
typedef struct F1A2BtShared
{
	SiftParCommon common;
	Oid			btree;
	Size		budget;
	int			segcap, nslots, nlaunched, nranges, nbound;
	uint32		unit_base[F1A2_MAX_RANGES + 1];
	pg_atomic_uint32 next;
	ColScanAcc	scan;
	SiftColParGate gate;
	char		keys[FLEXIBLE_ARRAY_MEMBER];
} F1A2BtShared;
typedef struct F1A2BtRun
{
	uint16		n;
	OffsetNumber off[MaxHeapTuplesPerPage];
} F1A2BtRun;
extern SiftConnWhy sift_rs_f1_jops_take(Relation h, Relation idx, Snapshot sn, SiftConnStamp *st);
extern bool sift_rs_f1_jops_state(Relation idx, uint64 *lin, uint64 *rec);
extern void sift_rs_f1_jops_alter(Relation h, Relation idx);
extern Datum sift_rs_f1_jops_fill(Relation idx, FunctionCallInfo fcinfo);
extern int	sift_rs_f1_cops_conn(Relation h, Relation idx, AttrNumber fk, Oid p, AttrNumber k, Oid *pi);
extern const char *sift_rs_f1_cops_proof(Relation idx, int c, SiftConnStamp *old, bool *cln);
extern bool sift_rs_f1_ord_sorted_by(Oid relid, bool is_t, const int *atts, int n);
extern int	sift_rs_f1_ord_lead_att(Oid relid, bool is_t);
extern void sift_rs_f1_ord_scan_rows(const SiftAggSpec *sp, SiftAggRows *rows, SiftAggGroup *tot, struct SiftAggStarRun *st, Relation h, Relation idx, ScanKey ks, int nk, const struct SiftStoreQuals *q, Snapshot sn, const struct SiftScopeRouter *rt, SiftAggScanStats *stats, SiftAggChunkFn nc, void *ca, SiftRowsKeep *kp);
extern void sift_rs_f1_ord_rows_end(SiftRowsKeep *kp);
extern double sift_rs_f1_ord_walk_rows(const SiftAggSpec *sp, double sel);
extern bool sift_rs_f1_ord_topn_open(EState *es, const SiftAggTopNSpec *sp, const SiftAggInput *in, const SiftAggVexpr *q, List *cl, SiftAggTopNSource *dst);
extern int	sift_rs_f1_jb_key_leaf(Oid relid, bool is_t, int att, const List *path);
extern int	sift_rs_f1_jb_member_leaf(Oid relid, int att, const List *path);
extern bool sift_rs_f1_jb_path_declared(Oid relid, bool is_t, int att, const List *path);
extern void sift_rs_f1_hyb_scan_entry(const SiftHybridScan *s, void (*sink)(void *, const SiftHybridBatch *), void *arg);
extern uint64 sift_rs_f1_hyb_survey_entry(const SiftHybridScan *s);
extern bool sift_rs_f1_hyb_table_has_preds(const struct SiftStoreQuals *q);
extern struct SiftAggScan *sift_rs_f1_hyb_fold_begin_entry(const struct SiftAggSpec *sp, struct SiftAggGroup *g, Relation h, Relation idx, Snapshot sn, struct SiftAggScanStats *st, bool (*rc)(void *, uint64), void *rca);
extern const struct SiftAggFoldCol *sift_rs_f1_hyb_fold_cols(const void *f, int *n);
extern void sift_rs_f1_hyb_fold_batch_entry(struct SiftAggScan *f, const uint64 *tid, const uint64 *lv, const uint64 *mb, const void *v, const float4 *sc, int tot, bool (*vt)(void *), void *va);
extern void sift_rs_f1_hyb_fold_end_entry(struct SiftAggScan *f);
extern bool sift_rs_f1_scp_readable(Relation rel);
extern int	sift_rs_f1_scp_count(Relation rel);
extern bool sift_rs_f1_scp_layout(Relation rel, int ord, SiftScopeLayout *out);
extern bool sift_rs_f1_scp_key_codes(Oid kt, Oid t);
extern void sift_rs_f1_scp_key_members_entry(Relation h, Relation rel, int ord, Snapshot sn, Oid kt, const Datum *ks, int nk, Oid mt, const ScanKeyData *q, int nq, MemoryContext cx, bool bk, SiftScopeMembers *out, const struct SiftScopeRouter **rt);
extern bool sift_rs_f1_pa_keeps_cubes(Oid relid, bool is_t);
extern double sift_rs_f1_pa_answered(Oid relid, bool is_t, const SiftAggSpec *sp, List *q);
extern double sift_rs_f1_pa_stored_share(const SiftAggSpec *sp);
extern struct SiftAggScan *sift_rs_f1_unpar_begin(const SiftAggSpec *sp, Relation h, Relation idx, ScanKey ks, int nk, const struct SiftStoreQuals *q, Snapshot sn, SiftAggScanStats *st, struct SiftAggStarRun *star, struct SiftAggRows *rows, SiftAggBatchFn em, void *ea);
extern void sift_rs_f1_unpar_plan(struct SiftAggScan *sc, const struct SiftScopeRouter *rt, SiftParPlan *out);
extern void sift_rs_f1_unpar_morsel_begin(struct SiftAggScan *sc, const uint64 *v, uint32 nv);
extern void sift_rs_f1_unpar_morsel(struct SiftAggScan *sc, SiftAggGroup *into, const SiftParPartHdr *ref, uint32 first, uint32 n);
extern void sift_rs_f1_unpar_end(struct SiftAggScan *sc);
static void f1a2_scope_upper_paths(PlannerInfo *root, RelOptInfo *in, RelOptInfo *out, void *ex) { sift_agg_scope_upper_paths(&sift_f1_scope_ops, root, in, out, ex); }
extern const SiftColJournalOps sift_f1_journal_ops;
const SiftColJournalOps sift_f1_journal_ops = {
	.on = sift_conn_journal_on, .take = sift_rs_f1_jops_take, .vouches = sift_conn_vouches,
	.inserted_rows = sift_conn_inserted_rows, .changed = sift_conn_changed,
	.state = sift_rs_f1_jops_state, .alter = sift_rs_f1_jops_alter, .fill = sift_rs_f1_jops_fill
};
const SiftConnOps sift_f1_conn_ops = {.conn = sift_rs_f1_cops_conn, .proof = sift_rs_f1_cops_proof};
const SiftOrderOps f1_order_ops = {
	.sorted_by = sift_rs_f1_ord_sorted_by, .lead_att = sift_rs_f1_ord_lead_att,
	.scan_rows = sift_rs_f1_ord_scan_rows, .rows_end = sift_rs_f1_ord_rows_end,
	.rows_serves = SIFT_ROWS_ALL, .walk_rows = sift_rs_f1_ord_walk_rows, .topn_open = sift_rs_f1_ord_topn_open
};
const SiftJsonbOps f1_jsonb_ops = {
	.key_leaf = sift_rs_f1_jb_key_leaf, .member_leaf = sift_rs_f1_jb_member_leaf, .key_exists = true,
	.key_presence = true, .unnest_keys = true, .streams = true, .int_casts = true, .doc_presence = true,
	.path_declared = sift_rs_f1_jb_path_declared, .row_quals = true, .where_flags = true, .path_casts = true,
	.raise_after_quals = true, .raise_after_filter = true, .table_elems = true,
	.unnest_run = sift_f1_unnest_run, .unnest_arms = sift_f1_unnest_run_arms, .unnest_par = &sift_f1_unnest_par_ops
};
const SiftHybridOps f1_hybrid_ops = {
	.scan = sift_rs_f1_hyb_scan_entry, .survey = sift_rs_f1_hyb_survey_entry, .table_has_preds = sift_rs_f1_hyb_table_has_preds,
	.fold_begin = sift_rs_f1_hyb_fold_begin_entry, .fold_cols = (const struct SiftAggFoldCol *(*)(const struct SiftAggScan *, int *)) sift_rs_f1_hyb_fold_cols,
	.fold_batch_scored = sift_rs_f1_hyb_fold_batch_entry, .fold_end = sift_rs_f1_hyb_fold_end_entry
};
const SiftScopeOps sift_f1_scope_ops = {
	.readable = sift_rs_f1_scp_readable, .nscopes = sift_rs_f1_scp_count, .layout = sift_rs_f1_scp_layout,
	.key_codes = sift_rs_f1_scp_key_codes, .key_members = sift_rs_f1_scp_key_members_entry, .upper_paths = f1a2_scope_upper_paths
};
const SiftPreaggOps f1_preagg_ops = {.keeps_cubes = sift_rs_f1_pa_keeps_cubes, .answered = sift_rs_f1_pa_answered, .stored_share = sift_rs_f1_pa_stored_share};
const SiftStoreParOps sift_f1_unnest_par_ops = {
	.begin = sift_rs_f1_unpar_begin, .plan = sift_rs_f1_unpar_plan,
	.morsel_begin = sift_rs_f1_unpar_morsel_begin, .morsel = sift_rs_f1_unpar_morsel, .end = sift_rs_f1_unpar_end
};
static bool f1a2_keep_all(SiftTomb *e pg_attribute_unused(), void *a pg_attribute_unused()) { return true; }
static bool
f1a2_not_heap_row(Node *n, void *arg)
{
	const Index relid = *(Index *) arg;
	if (n == NULL)
		return false;
	if (IsA(n, Var))
		return ((Var *) n)->varno != (int) relid || ((Var *) n)->varlevelsup != 0 || ((Var *) n)->varattno <= 0;
	if (IsA(n, Param) || IsA(n, SubLink) || IsA(n, SubPlan))
		return true;
	return expression_tree_walker(n, f1a2_not_heap_row, arg);
}
static bool
f1a2_cal_param_walker(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	if (IsA(n, Param) || IsA(n, SubLink) || IsA(n, SubPlan))
		return true;
	return expression_tree_walker(n, f1a2_cal_param_walker, cx);
}
static bool
f1a2_cube_on_expr(Node *n, Relation host)
{
	if (n != NULL && IsA(n, Var))
		return ((Var *) n)->varattno < 1 || ((Var *) n)->varattno > RelationGetNumberOfAttributes(host) || (host->rd_index != NULL && host->rd_index->indkey.values[((Var *) n)->varattno - 1] == 0);
	return expression_tree_walker(n, f1a2_cube_on_expr, host);
}
static bool
f1a2_un_reads_virtual(Node *n, void *host)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var) && ((Var *) n)->varno == INDEX_VAR && ((Var *) n)->varattno > RelationGetNumberOfAttributes((Relation) host))
		return true;
	return expression_tree_walker(n, f1a2_un_reads_virtual, host);
}
SiftStatus
sift_f1a2_op(uint32 op, SiftF1APgReq *r, SiftErrBuf *err)
{
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		int32		k = r->i32[0];
		int32		m = r->i32[1];
		if (op == 0)
		{
			if (k == 0)
			{
				if (m == 0)
					r->p[0] = sift_par_enter(r->b[0]);
				else if (m == 1)
				{
					SiftParLeader *ldr = r->p[0];
					if (r->p[2] != NULL)
						ldr->snapshot = r->p[2];
					r->b[0] = sift_par_setup(ldr, r->p[1], r->i32[2], (Size) r->u64[0], (Size) r->u64[1], r->b[1] ? ldr->snapshot : NULL);
					r->p[3] = ldr->shared;
					r->p[4] = ldr->parts;
					r->p[5] = ldr->snapshot;
				}
				else if (m == 2)
				{
					SiftParLeader *ldr = r->p[0];
					r->b[0] = sift_par_launch(ldr, "sift_col", r->p[1], r->i32[2], NULL);
					r->i32[3] = r->b[0] ? ldr->pcxt->nworkers_launched : 0;
				}
				else if (m == 3)
					(r->b[0] ? sift_par_wait(r->p[0]) : sift_par_end(r->p[0]));
				else if (m == 4)
				{
					SiftParWorker *w = r->p[0];
					if (r->b[0])
					{
						sift_par_worker_begin(w, r->p[1]);
						r->p[2] = w->shared;
						r->p[3] = w->parts;
						r->p[4] = w->heap;
						r->p[5] = w->index;
						r->p[6] = w->info;
						r->p[7] = w->snapshot;
						r->i32[2] = ParallelWorkerNumber;
					}
					else
						sift_par_worker_end(w);
				}
				else if (m == 5)
				{
					SiftColParGate *g = r->p[0];
					if (r->i32[2] == 0)
					{
						pg_atomic_init_u32(&g->ready, 0);
						ConditionVariableInit(&g->readycv);
						SpinLockInit(&g->mutex);
						g->reltuples = g->indexed = 0;
					}
					else if (r->i32[2] == 1)
					{
						pg_atomic_write_membarrier_u32(&g->ready, 1);
						ConditionVariableBroadcast(&g->readycv);
					}
					else if (r->i32[2] == 2)
					{
						ConditionVariablePrepareToSleep(&g->readycv);
						while (pg_atomic_read_membarrier_u32(&g->ready) == 0)
							ConditionVariableSleep(&g->readycv, sift_wait_event(SIFT_WAIT_BUILD_GATE));
						ConditionVariableCancelSleep();
					}
					else if (r->i32[2] == 3)
					{
						SpinLockAcquire(&g->mutex);
						g->reltuples += r->f64[0];
						g->indexed += r->f64[1];
						SpinLockRelease(&g->mutex);
					}
					else
					{
						r->f64[0] = g->reltuples;
						r->f64[1] = g->indexed;
					}
				}
				else if (m == 6)
				{
					if (r->i32[2] == 3)
						SpinLockInit((slock_t *) r->p[0]);
					else
						(r->i32[2] == 0 ? pg_atomic_init_u32(r->p[0], r->u32[0]) : r->i32[2] == 1 ? pg_atomic_write_u32(r->p[0], r->u32[0]) : r->i32[2] == 2 ? (void) (r->u32[0] = pg_atomic_fetch_add_u32(r->p[0], 1)) : (void) (r->i32[3] = RelationGetParallelWorkers((Relation) r->p[0], -1)));
				}
				else if (m == 7)
				{
					r->u64[0] = offsetof(F1A2BtShared, keys);
					r->u64[1] = sizeof(F1A2ColShared);
					r->u64[2] = offsetof(F1A2MergeShared, in);
					r->u64[3] = sizeof(SiftParWorker);
					r->u64[4] = sizeof(ColScanAcc);
					r->u64[5] = sizeof(F1A2BtRun);
					r->p[0] = NULL;
				}
				else if (r->i32[2] == 0)
				{
					F1A2ColShared *s = r->p[0];
					if (r->b[0])
					{
						*s = (F1A2ColShared) {.common = {r->u32[0], r->u32[1], r->b[1]}, .nblocks = r->u32[2], .nsbs = r->u32[3], .nslots = r->i32[3], .budget = (Size) r->u64[0], .segcap = r->i32[4]};
						SpinLockInit(&s->scan.mutex);
					}
					else if (r->b[2])
					{
						s->gap = r->u32[2];
						s->gapn = r->u32[3];
						s->nlaunched = r->i32[3];
						s->budget = (Size) r->u64[0];
					}
					r->u32[0] = s->nblocks;
					r->u32[1] = s->nsbs;
					r->u32[2] = s->gap;
					r->u32[3] = s->gapn;
					r->u64[0] = (uint64) s->budget;
					r->i32[3] = s->segcap;
					r->i32[4] = s->nlaunched;
					r->b[3] = s->common.isconcurrent;
					r->p[1] = &s->next;
					r->p[2] = &s->scan;
					r->p[3] = &s->gate;
				}
				else if (r->i32[2] == 1)
				{
					F1A2MergeShared *s = r->p[0];
					if (r->b[0])
						*s = (F1A2MergeShared) {.common = {InvalidOid, r->u32[0], false}, .n = r->i32[3], .nslices = r->i32[4], .nparticipants = r->i32[5], .nmax = (int) r->u64[0]};
					r->i32[3] = s->n;
					r->i32[4] = s->nslices;
					r->i32[5] = s->nparticipants;
					r->u64[0] = (uint64) s->nmax;
					r->p[1] = &s->next;
					r->p[2] = s->in;
				}
				else
				{
					F1A2BtShared *s = r->p[0];
					if (r->b[0])
					{
						*s = (F1A2BtShared) {.common = {r->u32[0], r->u32[1], r->b[1]}, .btree = r->u32[2], .budget = (Size) r->u64[0], .segcap = r->i32[3], .nslots = r->i32[4], .nranges = r->i32[5], .nbound = (int) r->u64[1]};
						SpinLockInit(&s->scan.mutex);
					}
					else if (r->b[2])
						s->nlaunched = r->i32[3];
					r->u32[2] = s->btree;
					r->u64[0] = (uint64) s->budget;
					r->i32[3] = s->segcap;
					r->i32[4] = s->nslots;
					r->i32[5] = s->nlaunched;
					r->u64[1] = (uint64) s->nranges;
					r->u64[2] = (uint64) s->nbound;
					r->p[1] = &s->next;
					r->p[2] = &s->scan;
					r->p[3] = &s->gate;
					r->p[4] = s->unit_base;
					r->p[5] = s->keys;
				}
			}
			else
			{
				if (m == 0)
					r->p[1] = (void *) (r->i32[2] == 0 ? sift_rel_name(r->u32[0]) : r->i32[2] == 1 ? quote_identifier(r->p[0]) : r->i32[2] == 2 ? quote_literal_cstr(r->p[0]) : r->i32[2] == 3 ? sift_col_options_paths_raw(r->p[0]) : r->i32[2] == 4 ? sift_col_options_paths(r->p[0]) : r->i32[2] == 5 ? replace_percent_placeholders(r->p[0], "off", "s", r->p[2]) : sift_col_options_connect(r->p[0]));
				else if (m == 1)
				{
					r->p[1] = (void *) sift_msg_rows;
					r->i32[3] = lengthof(sift_msg_rows);
					if (r->b[0])
						sift_col_caps(r->p[0], (SiftChoiceFn) r->p[2], r->p[3]);
				}
				else if (m == 2)
				{
					FunctionCallInfo fcinfo = r->p[0];
					r->p[2] = fcinfo->resultinfo;
					if (!r->b[1])
					{
						r->b[0] = PG_ARGISNULL(0);
						if (!r->b[0])
							r->p[1] = text_to_cstring(PG_GETARG_TEXT_PP(0));
					}
					else if (r->b[2])
						r->u64[0] = (uint64) PG_GETARG_DATUM(r->i32[2]);
				}
				else if (m == 3)
				{
					ReturnSetInfo *rsi = r->p[0];
					const char *const *cells = r->p[1];
					Datum		v[10];
					bool		nl[10];
					for (int c = 0; c < r->i32[2]; c++)
					{
						nl[c] = cells[c] == NULL || cells[c][0] == '\0';
						v[c] = nl[c] ? (Datum) 0 : CStringGetTextDatum(cells[c]);
					}
					tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nl);
				}
				else if (m == 4)
				{
					r->b[0] = false;
					if (ActivePortal != NULL)
					{
						foreach_node(PlannedStmt, s, ActivePortal->stmts)
						{
							if (s->utilityStmt != NULL && IsA(s->utilityStmt, ReindexStmt))
								r->b[0] = true;
						}
					}
				}
				else
				{
					Relation	cr = table_open(ConstraintRelationId, AccessShareLock);
					ScanKeyData key;
					SysScanDesc sc;
					HeapTuple	tp;
					Bitmapset  *fk = NULL;
					ScanKeyInit(&key, Anum_pg_constraint_conrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(r->u32[0]));
					sc = systable_beginscan(cr, InvalidOid, false, NULL, 1, &key);
					while (HeapTupleIsValid(tp = systable_getnext(sc)))
					{
						Form_pg_constraint con = (Form_pg_constraint) GETSTRUCT(tp);
						bool		isn = false;
						Datum		dt;
						if (con->contype != CONSTRAINT_FOREIGN)
							continue;
						dt = heap_getattr(tp, Anum_pg_constraint_conkey, RelationGetDescr(cr), &isn);
						if (!isn)
						{
							ArrayType  *arr = DatumGetArrayTypeP(dt);
							int16	   *att = (int16 *) ARR_DATA_PTR(arr);
							for (int j = 0; j < ARR_DIMS(arr)[0]; j++)
								fk = bms_add_member(fk, att[j]);
						}
					}
					systable_endscan(sc);
					table_close(cr, AccessShareLock);
					r->p[1] = fk;
				}
			}
		}
		else if (op == 1)
		{
			if (k == 0)
			{
				if (m == 0)
				{
					SiftColRel *cr = r->p[0] != NULL ? sift_col_rel(r->p[0]) : NULL;	/* check-memory: allow no lock or catalog read before last use */
					if (cr != NULL && r->b[0])
					{
						cr->journal_known = true;
						cr->journal_lineage = r->u64[0];
						if (cr->f1 != NULL)
							cr->f1->journal_tagatt = (AttrNumber) r->i32[2];
					}
					r->b[1] = cr != NULL && cr->journal_known;
					r->u64[1] = cr != NULL ? cr->journal_lineage : 0;
					r->i32[3] = cr != NULL && cr->f1 != NULL ? cr->f1->journal_tagatt : 0;
					r->i32[4] = cr != NULL && cr->f1 != NULL ? cr->f1->nconn : 0;
					r->p[1] = cr != NULL && cr->f1 != NULL ? cr->f1->conn_found : NULL;
					r->b[2] = sift_col_auto_connect;
					r->i32[5] = sift_col_connect_refresh_pct;
				}
				else if (m == 1)
					(r->i32[2] == 0 ? (void) (r->u64[0] = (uint64) heap_getattr(r->p[0], (AttrNumber) r->i32[3], RelationGetDescr((Relation) r->p[1]), &r->b[0])) : r->i32[2] == 1 ? (void) (r->b[0] = pg_strong_random(&r->u64[0], sizeof(r->u64[0]))) : r->i32[2] == 2 ? (void) sift_tomb_rewrite(r->p[0], r->p[1], f1a2_keep_all, NULL) : r->i32[2] == 3 ? CacheInvalidateRelcache(r->p[0]) : r->i32[2] == 4 ? (void) (r->u32[0] = sift_col_format_major(r->p[0])) : r->i32[2] == 5 ? (void) (r->i32[3] = sift_agg_attno_found(r->i32[3])) : sift_tomb_set_keys(r->p[0], r->p[1], &(SiftTombKeys) {.lineage = r->u64[0], .trim = r->u32[0], .flags = r->u32[1]}));
				else if (m == 2)
				{
					if (r->i32[2] == 3)
					{
						ObjectAddress ch, pr;
						ObjectAddressSet(ch, RelationRelationId, r->u32[0]);
						ObjectAddressSet(pr, RelationRelationId, r->u32[1]);
						sift_depend(&ch, &pr, DEPENDENCY_NORMAL);
					}
					else
						(r->i32[2] == 0 ? sift_depend_scan_begin(r->p[0], RelationRelationId, r->u32[0], r->b[0]) : r->i32[2] == 1 ? (void) (r->b[0] = sift_depend_scan_next(r->p[0], r->p[1])) : r->i32[2] == 2 ? sift_depend_scan_end(r->p[0]) : sift_undepend(RelationRelationId, r->u32[0], DEPENDENCY_NORMAL, RelationRelationId, r->u32[1]));
				}
				else
				{
					r->u32[1] = r->i32[2] == 0 ? IndexGetRelation(r->u32[0], true) : r->i32[2] == 1 ? get_rel_relam(r->u32[0]) : r->i32[2] == 2 ? (uint32) get_rel_relkind(r->u32[0]) : get_rel_namespace(r->u32[0]);
					if (r->i32[2] == 4)
						r->b[0] = r->b[1] ? sift_col_is_index_oid(r->u32[0]) : r->b[2] ? sift_scope_is_journal(r->u32[0]) : get_rel_relispartition(r->u32[0]);
					else if (r->i32[2] == 5)
						r->p[1] = r->b[0] ? (void *) get_namespace_name(r->u32[0]) : r->b[1] ? (void *) get_partition_ancestors(r->u32[0]) : (void *) RelationGetFKeyList(r->p[0]);
				}
			}
			else
			{
				if (m == 0)
				{
					RangeVar   *rv = makeRangeVar(r->p[0], r->p[1], -1);
					r->u32[0] = RangeVarGetRelid(rv, r->i32[2], r->b[0]);
					pfree(rv);
				}
				else if (m == 1)
				{
					const ForeignKeyCacheInfo *fk = r->p[0];
					HeapTuple	tp = SearchSysCache1(CONSTROID, ObjectIdGetDatum(fk->conoid));
					r->b[0] = HeapTupleIsValid(tp);
					r->u32[0] = fk->conoid;
					r->u32[1] = fk->confrelid;
					r->i32[3] = fk->nkeys;
					r->i32[4] = fk->conkey[0];
					r->i32[5] = fk->confkey[0];
					r->p[2] = (void *) fk->conkey;
					if (r->b[0])
					{
						Form_pg_constraint con = (Form_pg_constraint) GETSTRUCT(tp);
						r->p[1] = pstrdup(NameStr(con->conname));
						r->b[1] = con->convalidated;
						ReleaseSysCache(tp);
					}
				}
				else if (m == 2)
				{
					if (r->i32[2] == 0)
						LockRelationOid(r->u32[0], ShareLock);
					else if (r->i32[2] == 1)
					{
						ReturnSetInfo *rsi = (ReturnSetInfo *) ((FunctionCallInfo) r->p[0])->resultinfo;
						Datum		v[3] = {Int32GetDatum(r->i32[3]), Int64GetDatum(r->i64[0]), Int64GetDatum(r->i64[1])};
						bool		nl[3] = {false, false, false};
						tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nl);
					}
					else if (r->i32[2] == 2)
						sift_conn_stamp_set_horizon(r->p[0], r->u32[0]);
					else if (r->i32[2] == 3)
						r->b[0] = sift_conn_stamp_inserted_since(r->p[0], r->u32[0], &r->u64[0]);
					else if (r->i32[2] == 4)
					{
						TransactionId xs = InvalidTransactionId;
						r->b[0] = sift_seg_xstamp(r->p[0], &xs);
						r->u32[1] = xs;
					}
					else if (r->i32[2] == 5)
					{
						Snapshot	sn = r->p[0];
						r->u32[0] = sn->xmin;
						r->b[0] = sn->snapshot_type == SNAPSHOT_MVCC;
						r->b[1] = IsolationIsSerializable();
					}
					else if (r->i32[2] == 6)
						sift_conn_scan_pairs(r->p[0], InvalidOid, (AttrNumber) r->i32[3], NULL, InvalidAttrNumber, NULL, r->p[1], (SiftConnKeyFn) r->p[2], r->p[3]);
					else
					{
						SiftConnTags *tags = r->p[0];
						void		(*fill) (SiftConnTags *, void *) = tags->fill;
						tags->fill = NULL;
						fill(tags, tags->arg);
					}
				}
			}
		}
		else if (op == 2)
		{
			if (k == 0)
			{
				if (m == 0)
				{
					Index		relid = r->u32[0];
					r->b[0] = r->i32[2] == 0 ? f1a2_not_heap_row(r->p[0], &relid) : r->i32[2] == 1 ? f1a2_cal_param_walker(r->p[0], NULL) : r->i32[2] == 2 ? f1a2_cube_on_expr(r->p[0], r->p[1]) : f1a2_un_reads_virtual(r->p[0], r->p[1]);
				}
				else if (m == 1)
				{
					Oid			opf, opc;
					SiftCmpStrategy ct;
					get_ordering_op_properties(r->u32[0], &opf, &opc, &ct);
					r->i32[2] = (int32) ct;
					r->u32[1] = r->u32[2] != InvalidOid ? lookup_type_cache(r->u32[2], TYPECACHE_BTREE_OPFAMILY)->btree_opf : InvalidOid;
				}
				else if (m == 2)
				{
					if (r->i32[2] == 0)
					{
						fix_opfuncids(r->p[0]);
						r->p[1] = ExecInitQual(r->p[0], NULL);
						r->p[2] = CreateStandaloneExprContext();
					}
					else if (r->i32[2] == 1)
					{
						ExprContext *ec = r->p[1];
						ec->ecxt_scantuple = r->p[2];
						ResetExprContext(ec);
						r->b[0] = ExecQual(r->p[0], ec);
					}
					else if (r->i32[2] == 2)
						FreeExprContext(r->p[0], true);
					else if (r->i32[2] == 3)
						r->p[2] = ExecPrepareExpr(r->p[0], r->p[1]);
					else if (r->i32[2] == 4)
					{
						if (r->p[2] != NULL)
							((ExprContext *) r->p[1])->ecxt_scantuple = r->p[2];
						r->u64[0] = (uint64) ExecEvalExprSwitchContext(r->p[0], r->p[1], &r->b[0]);
					}
					else
					{
						EState	   *es = r->p[0];
						r->p[1] = es->es_query_cxt;
						r->p[2] = es->es_snapshot;
						r->p[3] = GetPerTupleExprContext(es);
					}
				}
				else if (m == 3)
				{
					Oid			outfn;
					bool		isvar;
					getTypeOutputInfo(r->u32[0], &outfn, &isvar);
					r->p[1] = OidOutputFunctionCall(outfn, (Datum) r->u64[0]);
					r->u64[1] = r->b[0] ? (uint64) CStringGetTextDatum(r->p[1]) : 0;
				}
				else if (m == 4)
				{
					r->b[0] = keycols_col_stats(r->p[0], (AttrNumber) r->i32[2], &r->f64[0], &r->f64[1], &r->i32[3]);
					r->f64[2] = (double) ((Relation) r->p[0])->rd_rel->relpages;
					r->f64[3] = (double) ((Relation) r->p[0])->rd_rel->relallvisible;
				}
				else if (m == 5)
				{
					TupleTableSlot *s = r->p[0];
					if (r->b[0])
						r->p[1] = MakeSingleTupleTableSlot(CreateTupleDescCopy(RelationGetDescr((Relation) r->p[0])), &TTSOpsVirtual);
					else if (r->b[1])
					{
						TupleTableSlot *ns = MakeSingleTupleTableSlot(RelationGetDescr((Relation) r->p[0]), &TTSOpsVirtual);
						ns->tts_tableOid = RelationGetRelid((Relation) r->p[0]);
						r->p[1] = ns;
					}
					else if (r->b[4])
					{
						r->u32[0] = ItemPointerGetBlockNumberNoCheck(&s->tts_tid);
						r->u32[1] = ItemPointerGetOffsetNumberNoCheck(&s->tts_tid);
					}
					else
					{
						ExecClearTuple(s);
						r->p[1] = s->tts_values;
						r->p[2] = s->tts_isnull;
						r->i32[2] = s->tts_tupleDescriptor->natts;
						if (r->b[2])
							ExecStoreVirtualTuple(s);
						if (r->b[3])
							ItemPointerSet(&s->tts_tid, r->u32[0], (OffsetNumber) r->u32[1]);
					}
				}
				else
					r->i32[2] = varstr_cmp(r->p[0], r->i32[2], r->p[1], r->i32[3], r->u32[0]);
			}
			else
			{
				if (m == 0)
				{
					const SiftF1ReaderOps *rd = sift_f1_reader_of(r->b[0]);
					void	   *p2 = r->p[2];
					r->p[1] = (void *) rd;
					r->p[2] = (void *) &sift_f1_idx_reader;
					if (r->i32[2] >= 1)
						(r->i32[2] == 1 ? (void) (r->p[3] = (void *) rd->layout(r->p[0])) : r->i32[2] == 2 ? rd->stats(r->p[0], r->p[3]) : r->i32[2] == 3 ? rd->preagg(r->p[0], r->p[3]) : r->i32[2] == 4 ? (void) (r->i32[3] = rd->key_leaf(r->p[0])) : r->i32[2] == 5 ? (void) (r->p[3] = sift_f1_idx_reader.open(r->p[0], p2, r->p[3], r->p[4], NULL)) : r->i32[2] == 6 ? sift_f1_idx_reader.close(r->p[0]) : r->i32[2] == 7 ? (void) (r->p[3] = sift_f1_idx_colsource(r->p[0])) : (void) (r->b[1] = sift_col_rescan(r->p[0])));
				}
				else if (m == 1)
				{
					const SiftF1ReaderOps *rd = r->p[0];
					int32		w = r->i32[2];
					if (w <= 4)
						r->b[0] = w == 0 ? (r->i32[3] = rd->unit_rows(r->p[1], r->p[2]), true) : w == 1 ? rd->unit_agg(r->p[1], r->p[2], r->i32[3], r->p[3]) : w == 2 ? rd->unit_hist(r->p[1], r->p[2], r->i32[3], r->p[3], r->p[4]) : w == 3 ? rd->unit_rollup(r->p[1], r->p[2], r->i32[3], r->p[3], r->p[4]) : (rd->unit_presence != NULL && rd->unit_presence(r->p[1], r->p[2], r->i32[3], r->p[3]));
					else if (w <= 9)
						r->b[0] = w == 5 ? (rd->unit_hll != NULL && rd->unit_hll(r->p[1], r->p[2], r->i32[3], (const uint8 **) &r->p[3])) : w == 6 ? (rd->unit_except != NULL && rd->unit_except(r->p[1], r->p[2], r->i32[3])) : w == 7 ? (rd->unit_keeps_except != NULL && rd->unit_keeps_except(r->p[1], r->p[2], r->i32[3])) : w == 8 ? (r->p[3] = (void *) rd->unit_seg(r->p[1], r->p[2]), true) : (rd->seg_hist != NULL && rd->seg_hist(r->p[1], r->p[2], r->i32[3], r->p[3]));
					else if (w <= 13)
						r->b[0] = w == 10 ? (rd->seg_count != NULL && rd->seg_count(r->p[1], r->p[2], r->i32[3], (SiftColOp) r->i32[4], &(SiftColValue) {.v.s = r->p[3], .len = r->u32[0]}, &r->u64[0])) : w == 11 ? (rd->seg_range_count != NULL && rd->seg_range_count(r->p[1], r->p[2], r->i32[3], r->p[3], r->p[4], &r->u64[0], (Bitmapset **) &r->p[5])) : w == 12 ? (rd->seg_elem_count != NULL && rd->seg_elem_count(r->p[1], r->p[2], r->p[3], &r->u64[0])) : rd->unit_head(r->p[1], r->p[2], r->i32[3], r->b[1], r->u32[0], r->p[3]);
					else if (w <= 18)
						r->b[0] = w == 14 ? (r->b[1] = rd->seg_hist != NULL, r->b[2] = rd->seg_count != NULL, r->b[3] = rd->seg_range_count != NULL, r->b[4] = rd->unit_hll != NULL, rd->unit_rollup != NULL) : w == 15 ? (rd->tids(r->p[1], r->p[2], r->p[3], r->i32[3], r->p[4]), true) : w == 16 ? rd->filter_types(r->p[1], r->p[2], r->i32[3], r->u32[0], r->p[3], &r->b[1]) : w == 17 ? (rd->read(r->p[1], r->p[2], r->i32[3], r->p[3]), true) : (rd->filter_text != NULL && rd->filter_text(r->p[1], r->p[2], r->i32[3], (SiftColOp) r->i32[4], &(SiftColValue) {.v.s = r->p[3], .len = r->u32[0]}, r->b[1], r->p[4], &r->b[2]));
					else if (w == 19)
						r->b[0] = rd->dict_match(r->p[1], r->p[2], r->i32[3], (SiftColOp) r->i32[4], &(SiftColValue) {.v.s = r->p[3], .len = r->u32[0]}, r->p[4]);
					else if (w == 20)
						r->u32[0] = rd->nsb(r->p[1]);
					else if (w == 21)
					{
						if (r->b[0])
							sift_agg_json_exception_raise(r->u32[0], r->b[1], r->p[1], r->u32[1], r->p[2]);
						else
							r->i32[3] = (int32) sift_agg_json_exception_read(r->u32[0], r->b[1], r->p[1], r->u32[1], r->p[2], r->p[3]);
					}
					else if (w == 22)
						r->p[2] = r->b[0] ? (void *) sift_tbl_chains(r->p[0]) : r->b[1] ? (void *) sift_tomb_hot_roots(r->p[0], r->p[1], r->i32[3], r->p[3]) : (void *) sift_srcdict_str(r->p[0], r->u32[0], &r->u32[1], r->p[1]);
					else
					{
						const SiftStoreOps *ops = r->p[0];
						r->b[0] = r->b[1] ? ops->leaf_holds(r->u32[0], r->b[2], r->i32[3], (SiftAggClass) r->i32[4]) : (r->p[2] = (void *) ops->zone->compile_quals(r->p[1], r->p[3], r->p[4], CurrentMemoryContext), true);
					}
				}
				else if (m == 2)
				{
					SiftF1Rel  *rp = r->p[0];
					if (r->b[0])
					{
						*rp = sift_f1_rel_open(r->u32[0], r->b[1]);
						r->p[1] = rp->rel;
						r->p[2] = rp->heap;
					}
					else
						sift_f1_rel_close(rp);
				}
				else if (m == 3)
				{
					const SiftF1UnitSink *s = r->p[0];
					r->b[0] = s->offer(s->arg, r->p[1], r->p[2], r->p[3]);
				}
				else
					r->u64[0] = (uint64) sift_col_w128_numeric((((sift_w128) r->i64[0] << 64) | (sift_w128) r->u64[0]), r->i32[2]);
			}
		}
		else if (op == 3)
		{
			if (k == 0)
			{
				if (m == 0)
				{
					JsonbContainer *c = &DatumGetJsonbP((Datum) r->u64[0])->root;
					JsonbValue	v = {0};
					uint8		tag = 5;
					foreach_node(String, key, (const List *) r->p[0])
					{
						if (c == NULL || !JsonContainerIsObject(c) || getKeyJsonValueFromContainer(c, strVal(key), strlen(strVal(key)), &v) == NULL)
						{
							tag = 5;
							c = NULL;
							break;
						}
						tag = 6;
						c = v.type == jbvBinary ? v.val.binary.data : NULL;
					}
					if (tag != 5)
						tag = v.type == jbvString ? 0 : v.type == jbvNumeric ? 1 : v.type == jbvBool ? 2 : v.type == jbvBinary ? (JsonContainerIsObject(c) ? 3 : 4) : 6;
					r->i32[2] = tag;
				}
				else if (m == 1)
				{
					if (r->i32[2] == 0)
						r->b[0] = DatumGetBool(DirectFunctionCall2(jsonb_exists, (Datum) r->u64[0], (Datum) r->u64[1]));
					else if (r->i32[2] == 1)
						r->u64[1] = (uint64) PointerGetDatum(PG_DETOAST_DATUM_COPY((Datum) r->u64[0]));
					else if (r->i32[2] == 2)
						r->p[1] = (void *) sift_f1_json_member((Datum) r->u64[0], strVal(linitial((const List *) r->p[0])));
					else if (r->i32[2] == 3)
					{
						Jsonb	   *jb = DatumGetJsonbP((Datum) r->u64[0]);
						r->b[0] = sift_agg_json_payload_member((const char *) jb, VARSIZE(jb), r->p[0], r->p[1], (const char **) &r->p[2], &r->u32[0]);
					}
					else if (r->i32[2] == 4)
						r->p[2] = (void *) sift_f1_source_open(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4]);
					else if (r->i32[2] == 5)
					{
						SiftAggSource *src = r->p[0];
						if (r->b[0])
							r->b[1] = src->next(src, r->p[1]);
						else if (r->b[1])
							src->close(src);
						else if (r->b[2])
							src->granules(src, r->p[1]);
						else
							r->b[3] = src->fetch(src, r->u64[0], r->p[1], r->i32[3], r->p[2], r->p[3]);
					}
					else if (r->i32[2] == 6)
						r->p[2] = (void *) sift_f1_source_elems(r->p[0]);
					else
					{
						ItemPointerData tid;
						ItemPointerSet(&tid, r->u32[0], (OffsetNumber) r->u32[1]);
						r->b[0] = table_tuple_fetch_row_version(r->p[0], &tid, r->p[1], r->p[2]);
					}
				}
				else if (m == 2)
				{
					TIDBitmap  *tbm = tbm_create(work_mem * (Size) 1024, NULL);
					uint64		np = r->u64[0] <= r->u64[1] ? r->u64[1] - r->u64[0] + 1 : 0;
					for (uint64 i = 0; i < np; i++)
						tbm_add_page(tbm, (BlockNumber) (r->u64[0] + i));
					r->p[1] = (void *) sift_filter_build(tbm, work_mem * (Size) 1024, r->p[0]);
					tbm_free(tbm);
				}
				else if (m == 3)
					(r->i32[2] == 0 ? (void) (r->p[2] = sift_srcfold_new(r->p[0], r->p[1])) : r->i32[2] == 1 ? sift_srcfold_run(r->p[0], (SiftSrcOpen) r->p[2], r->p[1]) : r->i32[2] == 2 ? (r->b[0] ? sift_srcfold_finish(r->p[0]) : sift_srcfold_batch(r->p[0], r->p[1])) : r->i32[2] == 3 ? (void) (r->p[2] = r->b[0] ? (void *) sift_srcfold_scankey_quals(r->p[0], r->p[1], r->i32[3]) : r->b[1] ? (void *) sift_srcfold_heap_quals(r->p[0], r->p[1]) : (void *) sift_srcfold_input(r->p[0])) : r->i32[2] == 4 ? (void) (r->p[1] = (void *) sift_srcfold_tags(r->p[0])) : r->i32[2] == 5 ? sift_srcfold_count_chunk(r->p[0], r->p[1]) : r->i32[2] == 6 ? ((void (*)(void *, const SiftHybridBatch *)) r->p[0])(r->p[1], r->p[2]) : (void) (r->b[0] = ((SiftAggChunkFn) r->p[0])(r->p[1], (const struct SiftTidBridge **) &r->p[2])));
				else
				{
					if (r->i32[2] == 0)
						r->p[2] = (void *) sift_store_ops_for_oid(r->u32[0], r->b[0]);
					else if (r->i32[2] == 1)
						r->p[1] = r->b[0] ? (void *) sift_agg_rows_new(r->p[0], r->p[1]) : (void *) sift_agg_group_new(r->p[0], r->p[1], r->p[2]);
					else if (r->i32[2] == 2)
						(r->b[0] ? sift_agg_rows_finish(r->p[0]) : r->b[1] ? sift_agg_group_finish(r->p[0]) : (void) (r->b[2] = r->b[3] ? sift_agg_rows_next(r->p[0], &r->u32[0], &r->u64[0]) : sift_agg_group_next(r->p[0], r->p[1], r->p[2])));
					else if (r->i32[2] == 3)
						(r->b[0] ? sift_agg_rows_put(r->p[0], r->p[1], r->p[2], r->u64[0]) : r->b[1] ? sift_agg_rows_put_raw(r->p[0], r->p[1], NULL, NULL, r->p[2], r->u64[0]) : r->b[2] ? sift_agg_rows_update(r->p[0], r->p[1], r->p[2], r->p[3]) : sift_agg_group_update(r->p[0], r->p[1], r->p[2], r->p[3]));
					else if (r->i32[2] == 4)
						(r->b[0] ? sift_tourn_push(r->p[0], STOK_GRANULE, 0, 0, 0, &(SiftTournBound) {0}, NULL) : sift_tourn_offer(r->p[0], r->p[1]));
					else if (r->i32[2] == 5)
					{
						Oid			tp = r->u32[0];
						Oid			opid = OpernameGetOprid(list_make1(makeString(r->p[0])), tp, tp);
						r->u32[1] = opid;
						if (r->b[0])
						{
							Var		   *v = makeVar(INDEX_VAR, (AttrNumber) r->i32[3], tp, -1, InvalidOid, 0);
							Const	   *c = makeConst(tp, -1, InvalidOid, tp == INT4OID ? 4 : 8, tp == INT4OID ? Int32GetDatum((int32) r->i64[0]) : Int64GetDatum(r->i64[0]), false, true);
							OpExpr	   *oe = (OpExpr *) make_opclause(opid, BOOLOID, false, (Expr *) v, (Expr *) c, InvalidOid, InvalidOid);
							set_opfuncid(oe);
							r->p[1] = list_make1(oe);
						}
						else if (r->b[1])
							ScanKeyEntryInitialize(r->p[1], 0, (AttrNumber) r->i32[3], BTGreaterStrategyNumber, tp, InvalidOid, get_opcode(opid), tp == INT4OID ? Int32GetDatum((int32) r->i64[0]) : Int64GetDatum(r->i64[0]));
					}
					else if (r->i32[2] == 6)
					{
						TupleDesc	td = CreateTemplateTupleDesc(r->i32[3]);
						const Oid  *tps = r->p[0];
						for (int i = 0; i < r->i32[3]; i++)
							TupleDescInitEntry(td, i + 1, NULL, tps[i], -1, 0);
						sift_tupdesc_finalize(td);
						BlessTupleDesc(td);
						r->p[1] = td;
					}
					else if (r->i32[2] == 7)
					{
						PlanState  *node = (PlanState *) makeNode(CustomScanState);
						node->state = CreateExecutorState();
						sift_agg_exec_begin(r->p[0], node);
						r->p[1] = node->state;
					}
					else
					{
						LockRelationOid(r->u32[0], AccessShareLock);
						r->p[1] = (void *) sift_store_ops_for_oid(r->u32[0], r->b[0]);
					}
				}
			}
			else
			{
				if (m == 0)
				{
					if (r->i32[2] == 0)
						r->b[0] = sift_agg_group_takes_cells(r->p[0]);
					else if (r->i32[2] == 1)
						sift_agg_group_merge_cells(r->p[0], r->p[1], r->p[2], (uint16) r->u32[0]);
					else if (r->i32[2] == 2)
					{
						SiftVec	   *v = r->p[1];
						SiftVec	   *ks[1] = {v};
						v->len = (uint16) r->u32[0];
						sift_agg_group_merge_dist(r->p[0], r->i32[3], ks, v, (uint16) r->u32[0]);
					}
					else if (r->i32[2] == 3)
						sift_agg_sketch_acc(r->p[0], r->p[1], r->p[2]);
					else if (r->i32[2] == 4)
						r->b[0] = sift_agg_vexpr_quals(r->p[0], r->p[1], 1, r->p[2] ? ((EState *) r->p[2])->es_param_list_info : NULL, r->p[3], r->p[4]);
					else if (r->i32[2] == 5)
						(r->b[0] ? sift_agg_input_init_table(r->p[0], r->p[1]) : r->b[1] ? sift_agg_input_init_rel(r->p[0], r->p[1]) : sift_agg_input_bind(r->p[0], r->p[1]));
					else if (r->i32[2] == 6)
						r->u64[0] = (uint64) sift_agg_scaled_numeric((SiftI128) {.lo = (uint64) r->i64[0], .hi = r->i64[0] < 0 ? -1 : 0}, r->i32[3]);
					else
					{
						r->p[1] = r->b[0] ? (void *) sift_filter_create(r->p[0]) : (sift_filter_add_page(r->p[0], r->u32[0], r->p[1]), NULL);
						if (r->b[1])
							r->p[2] = list_make1(makeString(r->p[3]));
						else if (r->b[2])
							r->p[2] = list_make2(makeString(r->p[3]), makeString(r->p[4]));
					}
				}
				else if (m == 1)
				{
					if (r->i32[2] == 0)
						sift_agg_pgexpr_item(r->p[0], r->p[1], r->p[2]);
					else if (r->i32[2] == 1)
						r->i32[3] = sift_agg_calendar_grains(r->p[0], SIFT_AGG_PGX_RELID);
					else if (r->i32[2] == 2)
						r->p[4] = sift_agg_pgexpr_of(r->p[0], r->p[1], r->p[2], r->p[3], &(SiftAggPgIn) {.typid = r->u32[0], .scale = r->i32[3]});
					else if (r->i32[2] == 3)
						r->p[3] = sift_agg_pgexpr_open(r->p[0], NULL, r->p[1], 1, &(SiftAggPgIn) {.typid = r->u32[0]});
					else if (r->i32[2] == 4)
						r->p[2] = sift_agg_pgexpr_renumber(r->p[0], 1, 0, r->p[1]);
					else if (r->i32[2] == 5)
						r->b[0] = sift_agg_pgexpr_vars(r->p[0], 1, 0, (List **) &r->p[1]);
					else if (r->i32[2] == 6)
						(r->b[0] ? sift_agg_pgexpr_derive(r->p[0], r->p[1], r->p[2], r->p[3]) : sift_agg_pgexpr_eval(r->p[0], r->p[1], r->p[2]));
					else if (r->i32[2] == 7)
					{
						uint32		erow = 0;
						if (r->b[0])
							*(SiftDateBin *) r->p[1] = sift_agg_datebin(r->p[0]);
						else if (r->b[1])
							sift_datebin_raise(sift_datebin_batch(r->p[0], r->p[1], r->p[2], r->p[3], &erow));
						else
							sift_vx_out_init(r->p[0], r->p[1]);
					}
					else
					{
						SiftAggPgExpr *x = r->p[0];
						r->b[0] = !x->isnull[0] && DatumGetBool(x->vals[0]);
					}
				}
				else
				{
					int32		w = r->i32[2];
					if (w == 0)
						r->p[1] = pull_var_clause(r->p[0], 0);
					else if (w == 1)
					{
						r->p[2] = r->b[0] ? (void *) sift_agg_recfn_new(r->p[0], r->p[1], r->p[2]) : r->b[1] ? (void *) sift_agg_late_probe_open(r->p[0], r->p[1], r->p[2], r->p[3]) : r->b[2] ? (void *) sift_agg_elem_eval_open(r->p[0], r->p[1]) : (void *) sift_agg_bq_open(r->p[0], r->p[1], r->p[2], (SiftAggBqCol) r->p[5], r->p[3], r->p[4], r->b[3]);
						if (r->b[0] && r->p[2] != NULL && r->b[4])
							((SiftAggRecFn *) r->p[2])->need_val = true;
					}
					else if (w == 2)
						r->u32[0] = sift_agg_recfn_call(r->p[0], (Datum) r->u64[0], r->p[1], r->p[2], r->p[3]);
					else if (w == 3)
						sift_agg_recfn_values(r->p[0], NULL, r->p[1], r->p[2], r->u32[0], r->p[3]);
					else if (w == 4)
						r->p[5] = (void *) sift_agg_late_keep(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], r->p[5], r->u32[0], r->p[6]);
					else if (w == 5)
						(r->b[0] ? sift_un_emit_late_row(r->p[0], r->p[1], r->p[2], r->u32[0], NULL, r->p[3], (SiftUnFnAt) r->i32[3]) : r->b[1] ? sift_un_emit_pairs(r->p[0], r->p[1], r->p[2], r->u32[0]) : r->b[2] ? (void) sift_un_emit_chunk(r->p[0], r->p[1], r->p[2], r->p[3], r->u32[0], r->u32[1], r->p[4]) : sift_un_emit_cells(r->p[0], r->p[1], r->p[2], r->p[3], r->u32[0]));
					else if (w == 6)
						(r->b[0] ? sift_un_setup(r->p[0], r->p[1], r->p[2], r->p[3]) : r->b[1] ? sift_agg_elem_eval(r->p[0], r->p[1], 0, r->u32[0], r->p[2], r->p[3]) : r->b[2] ? sift_agg_bq_filter(r->p[0], r->p[1]) : sift_clause_eval(r->p[0], r->p[1], r->i32[3], NULL, r->p[2]));
					else if (w == 7)
						(r->b[0] ? sift_agg_row_tests_eval(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], r->p[5], r->p[6]) : r->b[1] ? sift_agg_row_tests_bind_dims(r->p[0], r->p[1], (SiftAggTestColumnSlot) r->p[3], r->p[2]) : (void) (r->b[2] = sift_agg_row_test_one(r->p[0], r->i32[3], r->p[1], r->u32[0], r->p[2], r->p[3], r->u32[1], r->p[4], r->p[5])));
					else if (w == 8)
						r->p[1] = r->b[0] ? (void *) sift_agg_row_tests_open_exec(r->p[0], r->p[1]) : r->b[1] ? (void *) sift_agg_exec_context(r->p[0]) : (void *) sift_agg_unnest_path_bounds(r->p[0]);
					else if (w == 9)
						(r->b[0] ? sift_agg_star_scan_end(r->p[0], r->p[1]) : r->b[1] ? sift_agg_pipe_finish(r->p[0]) : r->b[2] ? sift_agg_pipe_semi_reset(r->p[0]) : sift_f1_par_plan(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4]));
					else
						r->b[0] = r->b[1] ? sift_agg_clause_bind(r->p[0], r->p[1], r->p[2], r->p[3]) : sift_agg_elem_cells_ok(r->p[0], r->p[1], &r->u64[0]);
				}
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
