/*
 * src/host_pg/f1_pg_parallel_build.c - Thin SIFT_HOST_TRY-guarded PG C-API leaf functions,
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
#include "agg/ffi.h"
#include "agg/engine.h"
#include "agg/expr/pg.h"
#include "agg/fuse/ffi.h"
#include "agg/group/ffi.h"
#include "agg/hybrid/hybrid.h"
#include "agg/qual/bqual.h"
#include "agg/qual/ffi.h"
#include "agg/scope/ffi.h"
#include "agg/topn/ffi.h"
#include "agg/unnest/ffi.h"
#include "agg/unnest/cells_two.h"
#include "agg/planning.h"
#include "agg/ext.h"
#include "agg/win/ffi.h"
#include "col/am/ffi.h"
#include "col/f1/ffi.h"
#include "col/f1/build/choices_gen.h"
#include "col/f1/conn/conn.h"
#include "col/f1/store_ops.h"
#include "col/f1_engine/store_ops_unnest.h"
#include "col/ffi.h"
#include "core/ffi.h"
#include "core/filter.h"
#include "core/scan_types.h"
#include "core/store/ops.h"
#include "core/tidbridge.h"
#include "table/f1/ffi.h"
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
extern int sift_rs_f1_scp_member_col(Relation rel, int ord);

static bool
f1_scope_layout(Relation rel, int ord, SiftScopeLayout *out)
{
	*out = (SiftScopeLayout) {.member_col = sift_rs_f1_scp_member_col(rel, ord)};
	return out->member_col > 0;
}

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
	.readable = sift_rs_f1_scp_readable, .nscopes = sift_rs_f1_scp_count, .layout = f1_scope_layout,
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
SIFT_PG_LEAF(sift_parallel_pg_worker, (int32 arg_i320, int32 arg_i321, void **arg_p0, bool *arg_b0, void **arg_p2, void **arg_p1, int32 *arg_i322, uint64 *arg_u640, uint64 *arg_u641, bool arg_b1, void **arg_p3, void **arg_p4, void **arg_p5, int32 *arg_i323, void **arg_p6, void **arg_p7, double *arg_f640, double *arg_f641, uint32 *arg_u320, uint64 *arg_u642, uint64 *arg_u643, uint64 *arg_u644, uint64 *arg_u645, uint32 *arg_u321, uint32 *arg_u322, uint32 *arg_u323, int32 *arg_i324, bool arg_b2, bool *arg_b3, int32 *arg_i325, SiftErrBuf *err)) {
	int32 k = arg_i320;
	int32 m = arg_i321;
	if (k == 0)
	{
		if (m == 0)
			(*arg_p0) = sift_par_enter((*arg_b0));
		else if (m == 1)
		{
			SiftParLeader *ldr = (*arg_p0);
			if ((*arg_p2) != NULL)
				ldr->snapshot = (*arg_p2);
			(*arg_b0) = sift_par_setup(ldr, (*arg_p1), (*arg_i322), (Size) (*arg_u640), (Size) (*arg_u641), arg_b1 ? ldr->snapshot : NULL);
			(*arg_p3) = ldr->shared;
			(*arg_p4) = ldr->parts;
			(*arg_p5) = ldr->snapshot;
		}
		else if (m == 2)
		{
			SiftParLeader *ldr = (*arg_p0);
			(*arg_b0) = sift_par_launch(ldr, "sift_col", (*arg_p1), (*arg_i322), NULL);
			(*arg_i323) = (*arg_b0) ? ldr->pcxt->nworkers_launched : 0;
		}
		else if (m == 3)
			((*arg_b0) ? sift_par_wait((*arg_p0)) : sift_par_end((*arg_p0)));
		else if (m == 4)
		{
			SiftParWorker *w = (*arg_p0);
			if ((*arg_b0))
			{
				sift_par_worker_begin(w, (*arg_p1));
				(*arg_p2) = w->shared;
				(*arg_p3) = w->parts;
				(*arg_p4) = w->heap;
				(*arg_p5) = w->index;
				(*arg_p6) = w->info;
				(*arg_p7) = w->snapshot;
				(*arg_i322) = ParallelWorkerNumber;
			}
			else
				sift_par_worker_end(w);
		}
		else if (m == 5)
		{
			SiftColParGate *g = (*arg_p0);
			if ((*arg_i322) == 0)
			{
				pg_atomic_init_u32(&g->ready, 0);
				ConditionVariableInit(&g->readycv);
				SpinLockInit(&g->mutex);
				g->reltuples = g->indexed = 0;
			}
			else if ((*arg_i322) == 1)
			{
				pg_atomic_write_membarrier_u32(&g->ready, 1);
				ConditionVariableBroadcast(&g->readycv);
			}
			else if ((*arg_i322) == 2)
			{
				ConditionVariablePrepareToSleep(&g->readycv);
				while (pg_atomic_read_membarrier_u32(&g->ready) == 0)
					ConditionVariableSleep(&g->readycv, sift_wait_event(SIFT_WAIT_BUILD_GATE));
				ConditionVariableCancelSleep();
			}
			else if ((*arg_i322) == 3)
			{
				SpinLockAcquire(&g->mutex);
				g->reltuples += (*arg_f640);
				g->indexed += (*arg_f641);
				SpinLockRelease(&g->mutex);
			}
			else
			{
				(*arg_f640) = g->reltuples;
				(*arg_f641) = g->indexed;
			}
		}
		else if (m == 6)
		{
			if ((*arg_i322) == 3)
				SpinLockInit((slock_t *) (*arg_p0));
			else
				((*arg_i322) == 0 ? pg_atomic_init_u32((*arg_p0), (*arg_u320)) : (*arg_i322) == 1 ? pg_atomic_write_u32((*arg_p0), (*arg_u320)) : (*arg_i322) == 2 ? (void) ((*arg_u320) = pg_atomic_fetch_add_u32((*arg_p0), 1)) : (void) ((*arg_i323) = RelationGetParallelWorkers((Relation) (*arg_p0), -1)));
		}
		else if (m == 7)
		{
			(*arg_u640) = offsetof(F1A2BtShared, keys);
			(*arg_u641) = sizeof(F1A2ColShared);
			(*arg_u642) = offsetof(F1A2MergeShared, in);
			(*arg_u643) = sizeof(SiftParWorker);
			(*arg_u644) = sizeof(ColScanAcc);
			(*arg_u645) = sizeof(F1A2BtRun);
			(*arg_p0) = NULL;
		}
		else if ((*arg_i322) == 0)
		{
			F1A2ColShared *s = (*arg_p0);
			if ((*arg_b0))
			{
				*s = (F1A2ColShared) {.common = {(*arg_u320), (*arg_u321), arg_b1}, .nblocks = (*arg_u322), .nsbs = (*arg_u323), .nslots = (*arg_i323), .budget = (Size) (*arg_u640), .segcap = (*arg_i324)};
				SpinLockInit(&s->scan.mutex);
			}
			else if (arg_b2)
			{
				s->gap = (*arg_u322);
				s->gapn = (*arg_u323);
				s->nlaunched = (*arg_i323);
				s->budget = (Size) (*arg_u640);
			}
			(*arg_u320) = s->nblocks;
			(*arg_u321) = s->nsbs;
			(*arg_u322) = s->gap;
			(*arg_u323) = s->gapn;
			(*arg_u640) = (uint64) s->budget;
			(*arg_i323) = s->segcap;
			(*arg_i324) = s->nlaunched;
			(*arg_b3) = s->common.isconcurrent;
			(*arg_p1) = &s->next;
			(*arg_p2) = &s->scan;
			(*arg_p3) = &s->gate;
		}
		else if ((*arg_i322) == 1)
		{
			F1A2MergeShared *s = (*arg_p0);
			if ((*arg_b0))
				*s = (F1A2MergeShared) {.common = {InvalidOid, (*arg_u320), false}, .n = (*arg_i323), .nslices = (*arg_i324), .nparticipants = (*arg_i325), .nmax = (int) (*arg_u640)};
			(*arg_i323) = s->n;
			(*arg_i324) = s->nslices;
			(*arg_i325) = s->nparticipants;
			(*arg_u640) = (uint64) s->nmax;
			(*arg_p1) = &s->next;
			(*arg_p2) = s->in;
		}
		else
		{
			F1A2BtShared *s = (*arg_p0);
			if ((*arg_b0))
			{
				*s = (F1A2BtShared) {.common = {(*arg_u320), (*arg_u321), arg_b1}, .btree = (*arg_u322), .budget = (Size) (*arg_u640), .segcap = (*arg_i323), .nslots = (*arg_i324), .nranges = (*arg_i325), .nbound = (int) (*arg_u641)};
				SpinLockInit(&s->scan.mutex);
			}
			else if (arg_b2)
				s->nlaunched = (*arg_i323);
			(*arg_u322) = s->btree;
			(*arg_u640) = (uint64) s->budget;
			(*arg_i323) = s->segcap;
			(*arg_i324) = s->nslots;
			(*arg_i325) = s->nlaunched;
			(*arg_u641) = (uint64) s->nranges;
			(*arg_u642) = (uint64) s->nbound;
			(*arg_p1) = &s->next;
			(*arg_p2) = &s->scan;
			(*arg_p3) = &s->gate;
			(*arg_p4) = s->unit_base;
			(*arg_p5) = s->keys;
		}
	}
	else
	{
		if (m == 0)
			(*arg_p1) = (void *) ((*arg_i322) == 0 ? sift_rel_name((*arg_u320)) : (*arg_i322) == 1 ? quote_identifier((*arg_p0)) : (*arg_i322) == 2 ? quote_literal_cstr((*arg_p0)) : (*arg_i322) == 3 ? sift_col_options_paths_raw((*arg_p0)) : (*arg_i322) == 4 ? sift_col_options_paths((*arg_p0)) : (*arg_i322) == 5 ? replace_percent_placeholders((*arg_p0), "off", "s", (*arg_p2)) : sift_col_options_connect((*arg_p0)));
		else if (m == 1)
		{
			(*arg_p1) = (void *) sift_msg_rows;
			(*arg_i323) = lengthof(sift_msg_rows);
			if ((*arg_b0))
				sift_col_caps((*arg_p0), (SiftChoiceFn) (*arg_p2), (*arg_p3));
		}
		else if (m == 2)
		{
			FunctionCallInfo fcinfo = (*arg_p0);
			(*arg_p2) = fcinfo->resultinfo;
			if (!arg_b1)
			{
				(*arg_b0) = PG_ARGISNULL(0);
				if (!(*arg_b0))
					(*arg_p1) = text_to_cstring(PG_GETARG_TEXT_PP(0));
			}
			else if (arg_b2)
				(*arg_u640) = (uint64) PG_GETARG_DATUM((*arg_i322));
		}
		else if (m == 3)
		{
			ReturnSetInfo *rsi = (*arg_p0);
			const char *const *cells = (*arg_p1);
			Datum		v[10];
			bool		nl[10];
			for (int c = 0; c < (*arg_i322); c++)
			{
				nl[c] = cells[c] == NULL || cells[c][0] == '\0';
				v[c] = nl[c] ? (Datum) 0 : CStringGetTextDatum(cells[c]);
			}
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nl);
		}
		else if (m == 4)
		{
			(*arg_b0) = false;
			if (ActivePortal != NULL)
			{
				foreach_node(PlannedStmt, s, ActivePortal->stmts)
				{
					if (s->utilityStmt != NULL && IsA(s->utilityStmt, ReindexStmt))
						(*arg_b0) = true;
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
			ScanKeyInit(&key, Anum_pg_constraint_conrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((*arg_u320)));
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
			(*arg_p1) = fk;
		}
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_parallel_pg_build, (int32 arg_i320, int32 arg_i321, void *arg_p0, bool *arg_b0, uint64 *arg_u640, int32 arg_i322, bool *arg_b1, uint64 *arg_u641, int32 *arg_i323, int32 *arg_i324, void **arg_p1, bool *arg_b2, int32 *arg_i325, uint32 *arg_u320, uint32 *arg_u321, void **arg_p2, int64 arg_i640, int64 arg_i641, void *arg_p3, SiftErrBuf *err)) {
	int32 k = arg_i320;
	int32 m = arg_i321;
	if (k == 0)
	{
		if (m == 0)
		{
			SiftColRel *cr = arg_p0 != NULL ? sift_col_rel(arg_p0) : NULL;	/* check-memory: allow no lock or catalog read before last use */
			if (cr != NULL && (*arg_b0))
			{
				cr->journal_known = true;
				cr->journal_lineage = (*arg_u640);
				if (cr->f1 != NULL)
					cr->f1->journal_tagatt = (AttrNumber) arg_i322;
			}
			(*arg_b1) = cr != NULL && cr->journal_known;
			(*arg_u641) = cr != NULL ? cr->journal_lineage : 0;
			(*arg_i323) = cr != NULL && cr->f1 != NULL ? cr->f1->journal_tagatt : 0;
			(*arg_i324) = cr != NULL && cr->f1 != NULL ? cr->f1->nconn : 0;
			(*arg_p1) = cr != NULL && cr->f1 != NULL ? cr->f1->conn_found : NULL;
			(*arg_b2) = sift_col_auto_connect;
			(*arg_i325) = sift_col_connect_refresh_pct;
		}
		else if (m == 1)
			(arg_i322 == 0 ? (void) ((*arg_u640) = (uint64) heap_getattr(arg_p0, (AttrNumber) (*arg_i323), RelationGetDescr((Relation) (*arg_p1)), &(*arg_b0))) : arg_i322 == 1 ? (void) ((*arg_b0) = pg_strong_random(&(*arg_u640), sizeof((*arg_u640)))) : arg_i322 == 2 ? (void) sift_tomb_rewrite(arg_p0, (*arg_p1), f1a2_keep_all, NULL) : arg_i322 == 3 ? CacheInvalidateRelcache(arg_p0) : arg_i322 == 4 ? (void) ((*arg_u320) = sift_col_format_major(arg_p0)) : arg_i322 == 5 ? (void) ((*arg_i323) = sift_agg_attno_found((*arg_i323))) : sift_tomb_set_keys(arg_p0, (*arg_p1), &(SiftTombKeys) {.lineage = (*arg_u640), .trim = (*arg_u320), .flags = (*arg_u321)}));
		else if (m == 2)
		{
			if (arg_i322 == 3)
			{
				ObjectAddress ch, pr;
				ObjectAddressSet(ch, RelationRelationId, (*arg_u320));
				ObjectAddressSet(pr, RelationRelationId, (*arg_u321));
				sift_depend(&ch, &pr, DEPENDENCY_NORMAL);
			}
			else
				(arg_i322 == 0 ? sift_depend_scan_begin(arg_p0, RelationRelationId, (*arg_u320), (*arg_b0)) : arg_i322 == 1 ? (void) ((*arg_b0) = sift_depend_scan_next(arg_p0, (*arg_p1))) : arg_i322 == 2 ? sift_depend_scan_end(arg_p0) : sift_undepend(RelationRelationId, (*arg_u320), DEPENDENCY_NORMAL, RelationRelationId, (*arg_u321)));
		}
		else
		{
			(*arg_u321) = arg_i322 == 0 ? IndexGetRelation((*arg_u320), true) : arg_i322 == 1 ? get_rel_relam((*arg_u320)) : arg_i322 == 2 ? (uint32) get_rel_relkind((*arg_u320)) : get_rel_namespace((*arg_u320));
			if (arg_i322 == 4)
				(*arg_b0) = (*arg_b1) ? sift_col_is_index_oid((*arg_u320)) : (*arg_b2) ? sift_scope_is_journal((*arg_u320)) : get_rel_relispartition((*arg_u320));
			else if (arg_i322 == 5)
				(*arg_p1) = (*arg_b0) ? (void *) get_namespace_name((*arg_u320)) : (*arg_b1) ? (void *) get_partition_ancestors((*arg_u320)) : (void *) RelationGetFKeyList(arg_p0);
		}
	}
	else
	{
		if (m == 0)
		{
			RangeVar   *rv = makeRangeVar(arg_p0, (*arg_p1), -1);
			(*arg_u320) = RangeVarGetRelid(rv, arg_i322, (*arg_b0));
			pfree(rv);
		}
		else if (m == 1)
		{
			const ForeignKeyCacheInfo *fk = arg_p0;
			HeapTuple	tp = SearchSysCache1(CONSTROID, ObjectIdGetDatum(fk->conoid));
			(*arg_b0) = HeapTupleIsValid(tp);
			(*arg_u320) = fk->conoid;
			(*arg_u321) = fk->confrelid;
			(*arg_i323) = fk->nkeys;
			(*arg_i324) = fk->conkey[0];
			(*arg_i325) = fk->confkey[0];
			(*arg_p2) = (void *) fk->conkey;
			if ((*arg_b0))
			{
				Form_pg_constraint con = (Form_pg_constraint) GETSTRUCT(tp);
				(*arg_p1) = pstrdup(NameStr(con->conname));
				(*arg_b1) = con->convalidated;
				ReleaseSysCache(tp);
			}
		}
		else if (m == 2)
		{
			if (arg_i322 == 0)
				LockRelationOid((*arg_u320), ShareLock);
			else if (arg_i322 == 1)
			{
				ReturnSetInfo *rsi = (ReturnSetInfo *) ((FunctionCallInfo) arg_p0)->resultinfo;
				Datum		v[3] = {Int32GetDatum((*arg_i323)), Int64GetDatum(arg_i640), Int64GetDatum(arg_i641)};
				bool		nl[3] = {false, false, false};
				tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nl);
			}
			else if (arg_i322 == 2)
				sift_conn_stamp_set_horizon(arg_p0, (*arg_u320));
			else if (arg_i322 == 3)
				(*arg_b0) = sift_conn_stamp_inserted_since(arg_p0, (*arg_u320), &(*arg_u640));
			else if (arg_i322 == 4)
			{
				TransactionId xs = InvalidTransactionId;
				(*arg_b0) = sift_seg_xstamp(arg_p0, &xs);
				(*arg_u321) = xs;
			}
			else if (arg_i322 == 5)
			{
				Snapshot	sn = arg_p0;
				(*arg_u320) = sn->xmin;
				(*arg_b0) = sn->snapshot_type == SNAPSHOT_MVCC;
				(*arg_b1) = IsolationIsSerializable();
			}
			else if (arg_i322 == 6)
				sift_conn_scan_pairs(arg_p0, InvalidOid, (AttrNumber) (*arg_i323), NULL, InvalidAttrNumber, NULL, (*arg_p1), (SiftConnKeyFn) (*arg_p2), arg_p3);
			else
			{
				SiftConnTags *tags = arg_p0;
				void		(*fill) (SiftConnTags *, void *) = tags->fill;
				tags->fill = NULL;
				fill(tags, tags->arg);
			}
		}
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_parallel_pg_planner, (int32 arg_i320, int32 arg_i321, uint32 *arg_u320, bool *arg_b0, int32 *arg_i322, void *arg_p0, void **arg_p1, uint32 *arg_u321, uint32 arg_u322, void **arg_p2, uint64 *arg_u640, void **arg_p3, uint64 *arg_u641, double *arg_f640, double *arg_f641, int32 *arg_i323, double *arg_f642, double *arg_f643, bool *arg_b1, bool *arg_b4, bool *arg_b2, bool *arg_b3, void *arg_p4, int32 arg_i324, void **arg_p5, int64 arg_i640, SiftErrBuf *err)) {
	int32 k = arg_i320;
	int32 m = arg_i321;
	if (k == 0)
	{
		if (m == 0)
		{
			Index		relid = (*arg_u320);
			(*arg_b0) = (*arg_i322) == 0 ? f1a2_not_heap_row(arg_p0, &relid) : (*arg_i322) == 1 ? f1a2_cal_param_walker(arg_p0, NULL) : (*arg_i322) == 2 ? f1a2_cube_on_expr(arg_p0, (*arg_p1)) : f1a2_un_reads_virtual(arg_p0, (*arg_p1));
		}
		else if (m == 1)
		{
			Oid			opf, opc;
			SiftCmpStrategy ct;
			get_ordering_op_properties((*arg_u320), &opf, &opc, &ct);
			(*arg_i322) = (int32) ct;
			(*arg_u321) = arg_u322 != InvalidOid ? lookup_type_cache(arg_u322, TYPECACHE_BTREE_OPFAMILY)->btree_opf : InvalidOid;
		}
		else if (m == 2)
		{
			if ((*arg_i322) == 0)
			{
				fix_opfuncids(arg_p0);
				(*arg_p1) = ExecInitQual(arg_p0, NULL);
				(*arg_p2) = CreateStandaloneExprContext();
			}
			else if ((*arg_i322) == 1)
			{
				ExprContext *ec = (*arg_p1);
				ec->ecxt_scantuple = (*arg_p2);
				ResetExprContext(ec);
				(*arg_b0) = ExecQual(arg_p0, ec);
			}
			else if ((*arg_i322) == 2)
				FreeExprContext(arg_p0, true);
			else if ((*arg_i322) == 3)
				(*arg_p2) = ExecPrepareExpr(arg_p0, (*arg_p1));
			else if ((*arg_i322) == 4)
			{
				if ((*arg_p2) != NULL)
					((ExprContext *) (*arg_p1))->ecxt_scantuple = (*arg_p2);
				(*arg_u640) = (uint64) ExecEvalExprSwitchContext(arg_p0, (*arg_p1), &(*arg_b0));
			}
			else
			{
				EState	   *es = arg_p0;
				(*arg_p1) = es->es_query_cxt;
				(*arg_p2) = es->es_snapshot;
				(*arg_p3) = GetPerTupleExprContext(es);
			}
		}
		else if (m == 3)
		{
			Oid			outfn;
			bool		isvar;
			getTypeOutputInfo((*arg_u320), &outfn, &isvar);
			(*arg_p1) = OidOutputFunctionCall(outfn, (Datum) (*arg_u640));
			(*arg_u641) = (*arg_b0) ? (uint64) CStringGetTextDatum((*arg_p1)) : 0;
		}
		else if (m == 4)
		{
			(*arg_b0) = keycols_col_stats(arg_p0, (AttrNumber) (*arg_i322), &(*arg_f640), &(*arg_f641), &(*arg_i323));
			(*arg_f642) = (double) ((Relation) arg_p0)->rd_rel->relpages;
			(*arg_f643) = (double) ((Relation) arg_p0)->rd_rel->relallvisible;
		}
		else if (m == 5)
		{
			TupleTableSlot *s = arg_p0;
			if ((*arg_b0))
				(*arg_p1) = MakeSingleTupleTableSlot(CreateTupleDescCopy(RelationGetDescr((Relation) arg_p0)), &TTSOpsVirtual);
			else if ((*arg_b1))
			{
				TupleTableSlot *ns = MakeSingleTupleTableSlot(RelationGetDescr((Relation) arg_p0), &TTSOpsVirtual);
				ns->tts_tableOid = RelationGetRelid((Relation) arg_p0);
				(*arg_p1) = ns;
			}
			else if ((*arg_b4))
			{
				(*arg_u320) = ItemPointerGetBlockNumberNoCheck(&s->tts_tid);
				(*arg_u321) = ItemPointerGetOffsetNumberNoCheck(&s->tts_tid);
			}
			else
			{
				ExecClearTuple(s);
				(*arg_p1) = s->tts_values;
				(*arg_p2) = s->tts_isnull;
				(*arg_i322) = s->tts_tupleDescriptor->natts;
				if ((*arg_b2))
					ExecStoreVirtualTuple(s);
				if ((*arg_b3))
					ItemPointerSet(&s->tts_tid, (*arg_u320), (OffsetNumber) (*arg_u321));
			}
		}
		else
			(*arg_i322) = varstr_cmp(arg_p0, (*arg_i322), (*arg_p1), (*arg_i323), (*arg_u320));
	}
	else
	{
		if (m == 0)
		{
			const SiftF1ReaderOps *rd = sift_f1_reader_of((*arg_b0));
			void	   *p2 = (*arg_p2);
			(*arg_p1) = (void *) rd;
			(*arg_p2) = (void *) &sift_f1_idx_reader;
			if ((*arg_i322) >= 1)
				((*arg_i322) == 1 ? (void) ((*arg_p3) = (void *) rd->layout(arg_p0)) : (*arg_i322) == 2 ? rd->stats(arg_p0, (*arg_p3)) : (*arg_i322) == 3 ? rd->preagg(arg_p0, (*arg_p3)) : (*arg_i322) == 4 ? (void) ((*arg_i323) = rd->key_leaf(arg_p0)) : (*arg_i322) == 5 ? (void) ((*arg_p3) = sift_f1_idx_reader.open(arg_p0, p2, (*arg_p3), arg_p4, NULL)) : (*arg_i322) == 6 ? sift_f1_idx_reader.close(arg_p0) : (*arg_i322) == 7 ? (void) ((*arg_p3) = sift_f1_idx_colsource(arg_p0)) : (void) ((*arg_b1) = sift_col_rescan(arg_p0)));
		}
		else if (m == 1)
		{
			const SiftF1ReaderOps *rd = arg_p0;
			int32		w = (*arg_i322);
			if (w <= 4)
				(*arg_b0) = w == 0 ? ((*arg_i323) = rd->unit_rows((*arg_p1), (*arg_p2)), true) : w == 1 ? rd->unit_agg((*arg_p1), (*arg_p2), (*arg_i323), (*arg_p3)) : w == 2 ? rd->unit_hist((*arg_p1), (*arg_p2), (*arg_i323), (*arg_p3), arg_p4) : w == 3 ? rd->unit_rollup((*arg_p1), (*arg_p2), (*arg_i323), (*arg_p3), arg_p4) : (rd->unit_presence != NULL && rd->unit_presence((*arg_p1), (*arg_p2), (*arg_i323), (*arg_p3)));
			else if (w <= 9)
				(*arg_b0) = w == 5 ? (rd->unit_hll != NULL && rd->unit_hll((*arg_p1), (*arg_p2), (*arg_i323), (const uint8 **) &(*arg_p3))) : w == 6 ? (rd->unit_except != NULL && rd->unit_except((*arg_p1), (*arg_p2), (*arg_i323))) : w == 7 ? (rd->unit_keeps_except != NULL && rd->unit_keeps_except((*arg_p1), (*arg_p2), (*arg_i323))) : w == 8 ? ((*arg_p3) = (void *) rd->unit_seg((*arg_p1), (*arg_p2)), true) : (rd->seg_hist != NULL && rd->seg_hist((*arg_p1), (*arg_p2), (*arg_i323), (*arg_p3)));
			else if (w <= 13)
				(*arg_b0) = w == 10 ? (rd->seg_count != NULL && rd->seg_count((*arg_p1), (*arg_p2), (*arg_i323), (SiftColOp) arg_i324, &(SiftColValue) {.v.s = (*arg_p3), .len = (*arg_u320)}, &(*arg_u640))) : w == 11 ? (rd->seg_range_count != NULL && rd->seg_range_count((*arg_p1), (*arg_p2), (*arg_i323), (*arg_p3), arg_p4, &(*arg_u640), (Bitmapset **) &(*arg_p5))) : w == 12 ? (rd->seg_elem_count != NULL && rd->seg_elem_count((*arg_p1), (*arg_p2), (*arg_p3), &(*arg_u640))) : rd->unit_head((*arg_p1), (*arg_p2), (*arg_i323), (*arg_b1), (*arg_u320), (*arg_p3));
			else if (w <= 18)
				(*arg_b0) = w == 14 ? ((*arg_b1) = rd->seg_hist != NULL, (*arg_b2) = rd->seg_count != NULL, (*arg_b3) = rd->seg_range_count != NULL, (*arg_b4) = rd->unit_hll != NULL, rd->unit_rollup != NULL) : w == 15 ? (rd->tids((*arg_p1), (*arg_p2), (*arg_p3), (*arg_i323), arg_p4), true) : w == 16 ? rd->filter_types((*arg_p1), (*arg_p2), (*arg_i323), (*arg_u320), (*arg_p3), &(*arg_b1)) : w == 17 ? (rd->read((*arg_p1), (*arg_p2), (*arg_i323), (*arg_p3)), true) : (rd->filter_text != NULL && rd->filter_text((*arg_p1), (*arg_p2), (*arg_i323), (SiftColOp) arg_i324, &(SiftColValue) {.v.s = (*arg_p3), .len = (*arg_u320)}, (*arg_b1), arg_p4, &(*arg_b2)));
			else if (w == 19)
				(*arg_b0) = rd->dict_match((*arg_p1), (*arg_p2), (*arg_i323), (SiftColOp) arg_i324, &(SiftColValue) {.v.s = (*arg_p3), .len = (*arg_u320)}, arg_p4);
			else if (w == 20)
				(*arg_u320) = rd->nsb((*arg_p1));
			else if (w == 21)
			{
				if ((*arg_b0))
					sift_agg_json_exception_raise((*arg_u320), (*arg_b1), (*arg_p1), (*arg_u321), (*arg_p2));
				else
					(*arg_i323) = (int32) sift_agg_json_exception_read((*arg_u320), (*arg_b1), (*arg_p1), (*arg_u321), (*arg_p2), (*arg_p3));
			}
			else if (w == 22)
				(*arg_p2) = (*arg_b0) ? (void *) sift_tbl_chains(arg_p0) : (*arg_b1) ? (void *) sift_tomb_hot_roots(arg_p0, (*arg_p1), (*arg_i323), (*arg_p3)) : (void *) sift_srcdict_str(arg_p0, (*arg_u320), &(*arg_u321), (*arg_p1));
			else
			{
				const SiftStoreOps *ops = arg_p0;
				(*arg_b0) = (*arg_b1) ? ops->leaf_holds((*arg_u320), (*arg_b2), (*arg_i323), (SiftAggClass) arg_i324) : ((*arg_p2) = (void *) ops->zone->compile_quals((*arg_p1), (*arg_p3), arg_p4, CurrentMemoryContext), true);
			}
		}
		else if (m == 2)
		{
			SiftF1Rel  *rp = arg_p0;
			if ((*arg_b0))
			{
				*rp = sift_f1_rel_open((*arg_u320), (*arg_b1));
				(*arg_p1) = rp->rel;
				(*arg_p2) = rp->heap;
			}
			else
				sift_f1_rel_close(rp);
		}
		else if (m == 3)
		{
			const SiftF1UnitSink *s = arg_p0;
			(*arg_b0) = s->offer(s->arg, (*arg_p1), (*arg_p2), (*arg_p3));
		}
		else
			(*arg_u640) = (uint64) sift_col_w128_numeric((((sift_w128) arg_i640 << 64) | (sift_w128) (*arg_u640)), (*arg_i322));
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_parallel_pg_json, (int32 arg_i320, int32 arg_i321, uint64 *arg_u640, void *arg_p0, int32 *arg_i322, bool *arg_b0, uint64 *arg_u641, void **arg_p1, void **arg_p2, uint32 *arg_u320, void **arg_p3, void **arg_p4, bool *arg_b1, bool *arg_b2, bool *arg_b3, int32 *arg_i323, uint32 *arg_u321, int64 arg_i640, void **arg_p5, bool arg_b4, void *arg_p6, SiftErrBuf *err)) {
	int32 k = arg_i320;
	int32 m = arg_i321;
	if (k == 0)
	{
		if (m == 0)
		{
			JsonbContainer *c = &DatumGetJsonbP((Datum) (*arg_u640))->root;
			JsonbValue	v = {0};
			uint8		tag = 5;
			foreach_node(String, key, (const List *) arg_p0)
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
			(*arg_i322) = tag;
		}
		else if (m == 1)
		{
			if ((*arg_i322) == 0)
				(*arg_b0) = DatumGetBool(DirectFunctionCall2(jsonb_exists, (Datum) (*arg_u640), (Datum) (*arg_u641)));
			else if ((*arg_i322) == 1)
				(*arg_u641) = (uint64) PointerGetDatum(PG_DETOAST_DATUM_COPY((Datum) (*arg_u640)));
			else if ((*arg_i322) == 2)
				(*arg_p1) = (void *) sift_f1_json_member((Datum) (*arg_u640), strVal(linitial((const List *) arg_p0)));
			else if ((*arg_i322) == 3)
			{
				Jsonb	   *jb = DatumGetJsonbP((Datum) (*arg_u640));
				(*arg_b0) = sift_agg_json_payload_member((const char *) jb, VARSIZE(jb), arg_p0, (*arg_p1), (const char **) &(*arg_p2), &(*arg_u320));
			}
			else if ((*arg_i322) == 4)
				(*arg_p2) = (void *) sift_f1_source_open(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3), (*arg_p4));
			else if ((*arg_i322) == 5)
			{
				SiftAggSource *src = arg_p0;
				if ((*arg_b0))
					(*arg_b1) = src->next(src, (*arg_p1));
				else if ((*arg_b1))
					src->close(src);
				else if ((*arg_b2))
					src->granules(src, (*arg_p1));
				else
					(*arg_b3) = src->fetch(src, (*arg_u640), (*arg_p1), (*arg_i323), (*arg_p2), (*arg_p3));
			}
			else if ((*arg_i322) == 6)
				(*arg_p2) = (void *) sift_f1_source_elems(arg_p0);
			else
			{
				ItemPointerData tid;
				ItemPointerSet(&tid, (*arg_u320), (OffsetNumber) (*arg_u321));
				(*arg_b0) = table_tuple_fetch_row_version(arg_p0, &tid, (*arg_p1), (*arg_p2));
			}
		}
		else if (m == 2)
		{
			TIDBitmap  *tbm = tbm_create(work_mem * (Size) 1024, NULL);
			uint64		np = (*arg_u640) <= (*arg_u641) ? (*arg_u641) - (*arg_u640) + 1 : 0;
			for (uint64 i = 0; i < np; i++)
				tbm_add_page(tbm, (BlockNumber) ((*arg_u640) + i));
			(*arg_p1) = (void *) sift_filter_build(tbm, work_mem * (Size) 1024, arg_p0);
			tbm_free(tbm);
		}
		else if (m == 3)
			((*arg_i322) == 0 ? (void) ((*arg_p2) = sift_srcfold_new(arg_p0, (*arg_p1))) : (*arg_i322) == 1 ? sift_srcfold_run(arg_p0, (SiftSrcOpen) (*arg_p2), (*arg_p1)) : (*arg_i322) == 2 ? ((*arg_b0) ? sift_srcfold_finish(arg_p0) : sift_srcfold_batch(arg_p0, (*arg_p1))) : (*arg_i322) == 3 ? (void) ((*arg_p2) = (*arg_b0) ? (void *) sift_srcfold_scankey_quals(arg_p0, (*arg_p1), (*arg_i323)) : (*arg_b1) ? (void *) sift_srcfold_heap_quals(arg_p0, (*arg_p1)) : (void *) sift_srcfold_input(arg_p0)) : (*arg_i322) == 4 ? (void) ((*arg_p1) = (void *) sift_srcfold_tags(arg_p0)) : (*arg_i322) == 5 ? sift_srcfold_count_chunk(arg_p0, (*arg_p1)) : (*arg_i322) == 6 ? ((void (*)(void *, const SiftHybridBatch *)) arg_p0)((*arg_p1), (*arg_p2)) : (void) ((*arg_b0) = ((SiftAggChunkFn) arg_p0)((*arg_p1), (const struct SiftTidBridge **) &(*arg_p2))));
		else
		{
			if ((*arg_i322) == 0)
				(*arg_p2) = (void *) sift_store_ops_for_oid((*arg_u320), (*arg_b0));
			else if ((*arg_i322) == 1)
				(*arg_p1) = (*arg_b0) ? (void *) sift_agg_rows_new(arg_p0, (*arg_p1)) : (void *) sift_agg_group_new(arg_p0, (*arg_p1), (*arg_p2));
			else if ((*arg_i322) == 2)
				((*arg_b0) ? sift_agg_rows_finish(arg_p0) : (*arg_b1) ? sift_agg_group_finish(arg_p0) : (void) ((*arg_b2) = (*arg_b3) ? sift_agg_rows_next(arg_p0, &(*arg_u320), &(*arg_u640)) : sift_agg_group_next(arg_p0, (*arg_p1), (*arg_p2))));
			else if ((*arg_i322) == 3)
				((*arg_b0) ? sift_agg_rows_put(arg_p0, (*arg_p1), (*arg_p2), (*arg_u640)) : (*arg_b1) ? sift_agg_rows_put_raw(arg_p0, (*arg_p1), NULL, NULL, (*arg_p2), (*arg_u640)) : (*arg_b2) ? sift_agg_rows_update(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3)) : sift_agg_group_update(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3)));
			else if ((*arg_i322) == 4)
				((*arg_b0) ? sift_tourn_push(arg_p0, STOK_GRANULE, 0, 0, 0, &(SiftTournBound) {0}, NULL) : sift_tourn_offer(arg_p0, (*arg_p1)));
			else if ((*arg_i322) == 5)
			{
				Oid			tp = (*arg_u320);
				Oid			opid = OpernameGetOprid(list_make1(makeString(arg_p0)), tp, tp);
				(*arg_u321) = opid;
				if ((*arg_b0))
				{
					Var		   *v = makeVar(INDEX_VAR, (AttrNumber) (*arg_i323), tp, -1, InvalidOid, 0);
					Const	   *c = makeConst(tp, -1, InvalidOid, tp == INT4OID ? 4 : 8, tp == INT4OID ? Int32GetDatum((int32) arg_i640) : Int64GetDatum(arg_i640), false, true);
					OpExpr	   *oe = (OpExpr *) make_opclause(opid, BOOLOID, false, (Expr *) v, (Expr *) c, InvalidOid, InvalidOid);
					set_opfuncid(oe);
					(*arg_p1) = list_make1(oe);
				}
				else if ((*arg_b1))
					ScanKeyEntryInitialize((*arg_p1), 0, (AttrNumber) (*arg_i323), BTGreaterStrategyNumber, tp, InvalidOid, get_opcode(opid), tp == INT4OID ? Int32GetDatum((int32) arg_i640) : Int64GetDatum(arg_i640));
			}
			else if ((*arg_i322) == 6)
			{
				TupleDesc	td = CreateTemplateTupleDesc((*arg_i323));
				const Oid  *tps = arg_p0;
				for (int i = 0; i < (*arg_i323); i++)
					TupleDescInitEntry(td, i + 1, NULL, tps[i], -1, 0);
				sift_tupdesc_finalize(td);
				BlessTupleDesc(td);
				(*arg_p1) = td;
			}
			else if ((*arg_i322) == 7)
			{
				PlanState  *node = (PlanState *) makeNode(CustomScanState);
				node->state = CreateExecutorState();
				sift_agg_exec_begin(arg_p0, node);
				(*arg_p1) = node->state;
			}
			else
			{
				LockRelationOid((*arg_u320), AccessShareLock);
				(*arg_p1) = (void *) sift_store_ops_for_oid((*arg_u320), (*arg_b0));
			}
		}
	}
	else
	{
		if (m == 0)
		{
			if ((*arg_i322) == 0)
				(*arg_b0) = sift_agg_group_takes_cells(arg_p0);
			else if ((*arg_i322) == 1)
				sift_agg_group_merge_cells(arg_p0, (*arg_p1), (*arg_p2), (uint16) (*arg_u320));
			else if ((*arg_i322) == 2)
			{
				SiftVec	   *v = (*arg_p1);
				SiftVec	   *ks[1] = {v};
				v->len = (uint16) (*arg_u320);
				sift_agg_group_merge_dist(arg_p0, (*arg_i323), ks, v, (uint16) (*arg_u320));
			}
			else if ((*arg_i322) == 3)
				sift_agg_sketch_acc(arg_p0, (*arg_p1), (*arg_p2));
			else if ((*arg_i322) == 4)
				(*arg_b0) = sift_agg_vexpr_quals(arg_p0, (*arg_p1), 1, (*arg_p2) ? ((EState *) (*arg_p2))->es_param_list_info : NULL, (*arg_p3), (*arg_p4));
			else if ((*arg_i322) == 5)
				((*arg_b0) ? sift_agg_input_init_table(arg_p0, (*arg_p1)) : (*arg_b1) ? sift_agg_input_init_rel(arg_p0, (*arg_p1)) : sift_agg_input_bind(arg_p0, (*arg_p1)));
			else if ((*arg_i322) == 6)
				(*arg_u640) = (uint64) sift_agg_scaled_numeric((SiftI128) {.lo = (uint64) arg_i640, .hi = arg_i640 < 0 ? -1 : 0}, (*arg_i323));
			else
			{
				(*arg_p1) = (*arg_b0) ? (void *) sift_filter_create(arg_p0) : (sift_filter_add_page(arg_p0, (*arg_u320), (*arg_p1)), NULL);
				if ((*arg_b1))
					(*arg_p2) = list_make1(makeString((*arg_p3)));
				else if ((*arg_b2))
					(*arg_p2) = list_make2(makeString((*arg_p3)), makeString((*arg_p4)));
			}
		}
		else if (m == 1)
		{
			if ((*arg_i322) == 0)
				sift_agg_pgexpr_item(arg_p0, (*arg_p1), (*arg_p2));
			else if ((*arg_i322) == 1)
				(*arg_i323) = sift_agg_calendar_grains(arg_p0, SIFT_AGG_PGX_RELID);
			else if ((*arg_i322) == 2)
				(*arg_p4) = sift_agg_pgexpr_of(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3), &(SiftAggPgIn) {.typid = (*arg_u320), .scale = (*arg_i323)});
			else if ((*arg_i322) == 3)
				(*arg_p3) = sift_agg_pgexpr_open(arg_p0, NULL, (*arg_p1), 1, &(SiftAggPgIn) {.typid = (*arg_u320)});
			else if ((*arg_i322) == 4)
				(*arg_p2) = sift_agg_pgexpr_renumber(arg_p0, 1, 0, (*arg_p1));
			else if ((*arg_i322) == 5)
				(*arg_b0) = sift_agg_pgexpr_vars(arg_p0, 1, 0, (List **) &(*arg_p1));
			else if ((*arg_i322) == 6)
				((*arg_b0) ? sift_agg_pgexpr_derive(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3)) : sift_agg_pgexpr_eval(arg_p0, (*arg_p1), (*arg_p2)));
			else if ((*arg_i322) == 7)
			{
				uint32		erow = 0;
				if ((*arg_b0))
					*(SiftDateBin *) (*arg_p1) = sift_agg_datebin(arg_p0);
				else if ((*arg_b1))
					sift_datebin_raise(sift_datebin_batch(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3), &erow));
				else
					sift_vx_out_init(arg_p0, (*arg_p1));
			}
			else
			{
				SiftAggPgExpr *x = arg_p0;
				(*arg_b0) = !x->isnull[0] && DatumGetBool(x->vals[0]);
			}
		}
		else
		{
			int32		w = (*arg_i322);
			if (w == 0)
				(*arg_p1) = pull_var_clause(arg_p0, 0);
			else if (w == 1)
			{
				(*arg_p2) = (*arg_b0) ? (void *) sift_agg_recfn_new(arg_p0, (*arg_p1), (*arg_p2)) : (*arg_b1) ? (void *) sift_agg_late_probe_open(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3)) : (*arg_b2) ? (void *) sift_agg_elem_eval_open(arg_p0, (*arg_p1)) : (void *) sift_agg_bq_open(arg_p0, (*arg_p1), (*arg_p2), (SiftAggBqCol) (*arg_p5), (*arg_p3), (*arg_p4), (*arg_b3));
				if ((*arg_b0) && (*arg_p2) != NULL && arg_b4)
					((SiftAggRecFn *) (*arg_p2))->need_val = true;
			}
			else if (w == 2)
				(*arg_u320) = sift_agg_recfn_call(arg_p0, (Datum) (*arg_u640), (*arg_p1), (*arg_p2), (*arg_p3));
			else if (w == 3)
				sift_agg_recfn_values(arg_p0, NULL, (*arg_p1), (*arg_p2), (*arg_u320), (*arg_p3));
			else if (w == 4)
				(*arg_p5) = (void *) sift_agg_late_keep(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3), (*arg_p4), (*arg_p5), (*arg_u320), arg_p6);
			else if (w == 5)
				((*arg_b0) ? sift_un_emit_late_row(arg_p0, (*arg_p1), (*arg_p2), (*arg_u320), NULL, (*arg_p3), (SiftUnFnAt) (*arg_i323)) : (*arg_b1) ? sift_un_emit_pairs(arg_p0, (*arg_p1), (*arg_p2), (*arg_u320)) : (*arg_b2) ? (void) sift_un_emit_chunk(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3), (*arg_u320), (*arg_u321), (*arg_p4)) : sift_un_emit_cells(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3), (*arg_u320)));
			else if (w == 6)
				((*arg_b0) ? sift_un_setup(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3)) : (*arg_b1) ? sift_agg_elem_eval(arg_p0, (*arg_p1), 0, (*arg_u320), (*arg_p2), (*arg_p3)) : (*arg_b2) ? sift_agg_bq_filter(arg_p0, (*arg_p1)) : sift_clause_eval(arg_p0, (*arg_p1), (*arg_i323), NULL, (*arg_p2)));
			else if (w == 7)
				((*arg_b0) ? sift_agg_row_tests_eval(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3), (*arg_p4), (*arg_p5), arg_p6) : (*arg_b1) ? sift_agg_row_tests_bind_dims(arg_p0, (*arg_p1), (SiftAggTestColumnSlot) (*arg_p3), (*arg_p2)) : (void) ((*arg_b2) = sift_agg_row_test_one(arg_p0, (*arg_i323), (*arg_p1), (*arg_u320), (*arg_p2), (*arg_p3), (*arg_u321), (*arg_p4), (*arg_p5))));
			else if (w == 8)
				(*arg_p1) = (*arg_b0) ? (void *) sift_agg_row_tests_open_exec(arg_p0, (*arg_p1)) : (*arg_b1) ? (void *) sift_agg_exec_context(arg_p0) : (void *) sift_agg_unnest_path_bounds(arg_p0);
			else if (w == 9)
				((*arg_b0) ? sift_agg_star_scan_end(arg_p0, (*arg_p1)) : (*arg_b1) ? sift_agg_pipe_finish(arg_p0) : (*arg_b2) ? sift_agg_pipe_semi_reset(arg_p0) : sift_f1_par_plan(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3), (*arg_p4)));
			else
				(*arg_b0) = (*arg_b1) ? sift_agg_clause_bind(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3)) : sift_agg_elem_cells_ok(arg_p0, (*arg_p1), &(*arg_u640));
		}
	}
} SIFT_PG_END
