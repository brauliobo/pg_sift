/*
 * host_pg/agg_exec_pg_pwt.c - irreducible flat PG C-API macro/struct leaf primitives &
 * CustomScan/worker trampolines for `rust/crates/sift-ffi/src/agg_pwt_ffi/`.
 */
#include "postgres.h"

#include "access/heapam.h"
#include "access/htup_details.h"
#include "access/parallel.h"
#include "access/tableam.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_index.h"
#include "catalog/pg_statistic.h"
#include "catalog/pg_type_d.h"
#include "executor/instrument.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parse_agg.h"
#include "parser/parsetree.h"
#include "storage/bufmgr.h"
#include "storage/spin.h"
#include "utils/builtins.h"
#include "utils/selfuncs.h"
#include "utils/syscache.h"
#include "utils/typcache.h"
#include "utils/varlena.h"

#include "agg/cscan.h"
#include "agg/par/pg.h"
#include "agg/plan/ast.h"
#include "agg/plan_id.h"
#include "agg/source_rel.h"
#include "agg/topn/topn.h"
#include "agg/win/window.h"
#include "core/bounds.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/phase.h"
#include "core/progress.h"
#include "core/shm/budget.h"
#include "core/steps.h"
#include "host_pg/ffi_pg.h"

extern SiftStatus sift_rs_pwt_scope_worker(void *seg, void *toc, SiftErrBuf *err);
extern SiftStatus sift_rs_pwt_win_plan_path(void *r, void *rel, void *b, void *tl, void *cl, void *cp, void **out, SiftErrBuf *err);
extern SiftStatus sift_rs_pwt_win_begin(void *n, void *es, int fl, SiftErrBuf *err);
extern SiftStatus sift_rs_pwt_win_next(void *ss, void **sl, SiftErrBuf *err);
extern SiftStatus sift_rs_pwt_win_end(void *n, SiftErrBuf *err);
extern SiftStatus sift_rs_pwt_win_rescan(void *n, SiftErrBuf *err);
extern SiftStatus sift_rs_pwt_win_explain(void *n, void *anc, void *es, SiftErrBuf *err);
extern SiftStatus sift_rs_pwt_topn_plan_path(void *r, void *rel, void *b, void *tl, void *cl, void *cp, void **out, SiftErrBuf *err);
extern SiftStatus sift_rs_pwt_topn_begin(void *n, void *es, int fl, SiftErrBuf *err);
extern SiftStatus sift_rs_pwt_topn_next(void *ss, void **sl, SiftErrBuf *err);
extern SiftStatus sift_rs_pwt_topn_end(void *n, SiftErrBuf *err);
extern SiftStatus sift_rs_pwt_topn_rescan(void *n, SiftErrBuf *err);
extern SiftStatus sift_rs_pwt_topn_explain(void *n, void *anc, void *es, SiftErrBuf *err);
void sift_pwt_guard_hook(void (*fn)(void));
SiftStatus sift_pwt_try_call(void (*fn)(void *), void *arg, SiftErrBuf *err);
uint64 sift_pwt_fast(uint32 op, uint64 a0, uint64 a1, uint64 a2);
SiftStatus sift_pwt_pg_op(uint32 op, const uint64 *a, uint64 *r, SiftErrBuf *err);
SiftStatus sift_pwt_plan_op(uint32 op, const uint64 *a, uint64 *r, SiftErrBuf *err);
/* ---- 1. PGDLLEXPORT Worker & CustomScanMethods Trampolines ---- */
PGDLLEXPORT void sift_agg_scope_worker(dsm_segment *seg, shm_toc *toc);
void
sift_agg_scope_worker(dsm_segment *seg, shm_toc *toc)
{
	SIFT_RS_CALL(NULL, sift_rs_pwt_scope_worker(seg, toc, &_sift_eb));
}

typedef struct SiftPwtScanState
{
	CustomScanState css;
	void	   *rs;
} SiftPwtScanState;

static bool
pwt_recheck(ScanState *ss, TupleTableSlot *slot)
{
	(void) ss;
	(void) slot;
	return true;
}

#define PWT_CSCAN_TRAMP(prefix, rs_prefix) \
static Plan *prefix##_plan_path(PlannerInfo *r, RelOptInfo *rel, CustomPath *b, List *tl, List *cl, List *cp) \
{ \
	void *out = NULL; \
	SIFT_RS_CALL(NULL, rs_prefix##_plan_path(r, rel, b, tl, cl, cp, &out, &_sift_eb)); \
	return (Plan *) out; \
} \
static void prefix##_begin(CustomScanState *n, EState *es, int fl) \
{ \
	SIFT_RS_CALL(NULL, rs_prefix##_begin(n, es, fl, &_sift_eb)); \
} \
static TupleTableSlot *prefix##_next(ScanState *ss) \
{ \
	void *sl = NULL; \
	SIFT_RS_CALL(NULL, rs_prefix##_next(ss, &sl, &_sift_eb)); \
	return (TupleTableSlot *) sl; \
} \
static TupleTableSlot *prefix##_exec(CustomScanState *n) \
{ \
	return ExecScan(&n->ss, prefix##_next, pwt_recheck); \
} \
static void prefix##_end(CustomScanState *n) \
{ \
	SIFT_RS_CALL(NULL, rs_prefix##_end(n, &_sift_eb)); \
} \
static void prefix##_rescan(CustomScanState *n) \
{ \
	SIFT_RS_CALL(NULL, rs_prefix##_rescan(n, &_sift_eb)); \
} \
static void prefix##_explain(CustomScanState *n, List *anc, ExplainState *es) \
{ \
	SIFT_RS_CALL(NULL, rs_prefix##_explain(n, anc, es, &_sift_eb)); \
}

PWT_CSCAN_TRAMP(pwt_win, sift_rs_pwt_win)
PWT_CSCAN_TRAMP(pwt_topn, sift_rs_pwt_topn)

static const CustomExecMethods pwt_win_exec_methods = {
	.CustomName = "Sift Window", .BeginCustomScan = pwt_win_begin, .ExecCustomScan = pwt_win_exec,
	.EndCustomScan = pwt_win_end, .ReScanCustomScan = pwt_win_rescan, .ExplainCustomScan = pwt_win_explain,
};
SIFT_CSCAN_CREATE_STATE(pwt_win_create_state, SiftPwtScanState, pwt_win_exec_methods, &TTSOpsVirtual)
const CustomPathMethods sift_agg_window_path_methods = {"Sift Window", pwt_win_plan_path, NULL};
const CustomScanMethods sift_agg_window_plan_methods = {"Sift Window", pwt_win_create_state};

static const CustomExecMethods pwt_topn_exec_methods = {
	.CustomName = "Sift Top-N", .BeginCustomScan = pwt_topn_begin, .ExecCustomScan = pwt_topn_exec,
	.EndCustomScan = pwt_topn_end, .ReScanCustomScan = pwt_topn_rescan, .ExplainCustomScan = pwt_topn_explain,
};
SIFT_CSCAN_CREATE_STATE(pwt_topn_create_state, SiftPwtScanState, pwt_topn_exec_methods, NULL)
const CustomPathMethods sift_agg_topn_path_methods = {"Sift Top-N", pwt_topn_plan_path, NULL};
const CustomScanMethods sift_agg_topn_plan_methods = {"Sift Top-N", pwt_topn_create_state};

/* ---- 2. Generic SIFT_HOST_TRY Trampoline & Guard Hooks ---- */

static void (*pwt_guard_abort_fn)(void);
static bool pwt_guard_hooked;

static void pwt_guard_xact(XactEvent ev, void *a pg_attribute_unused())
{
	if (sift_xact_is_end(ev) && pwt_guard_abort_fn != NULL)
		pwt_guard_abort_fn();
}
static void pwt_guard_exit(int c, Datum a)
{
	(void) c;
	(void) a;
	if (pwt_guard_abort_fn != NULL)
		pwt_guard_abort_fn();
}
void sift_pwt_guard_hook(void (*fn)(void))
{
	pwt_guard_abort_fn = fn;
	if (!pwt_guard_hooked)
	{
		sift_shm_register_before_exit(pwt_guard_exit, 0);
		sift_xact_callback(pwt_guard_xact, NULL);
		pwt_guard_hooked = true;
	}
	sift_xact_touch();
}
SiftStatus sift_pwt_try_call(void (*fn)(void *), void *arg, SiftErrBuf *err)
{
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		fn(arg);
	}
	SIFT_HOST_CATCH();
	return st;
}

/* ---- 3. Infallible PG Macro/Inline & Struct-Read Leaves ---- */

static const SiftResourceId pwt_phase_res[18] = {
	sift_resource_id(agg_parallel_fold, batch_growth_visits, count),
	sift_resource_id(agg_parallel_fold, batch_to_local_visits, count),
	sift_resource_id(agg_parallel_fold, scan_into_visits, count),
	sift_resource_id(agg_parallel_fold, par_scan_morsel_visits, count),
	sift_resource_id(agg_parallel_stream, node_begin_visits, count),
	sift_resource_id(agg_parallel_rows, scan_reserved_rows_visits, count),
	sift_resource_id(agg_parallel_stream, write_page_visits, count),
	sift_resource_id(agg_parallel_stream, delete_units_visits, count),
	sift_resource_id(agg_parallel_stream, stream_units_visits, count),
	sift_resource_id(agg_parallel_stream, reader_visits, count),
	sift_resource_id(table_delta_coverage, par_read_cdview_visits, count),
	sift_resource_id(agg_parallel_stream, contains_dead_visits, count),
	sift_resource_id(agg_parallel_stream, begin_unit_visits, count),
	sift_resource_id(agg_parallel_stream, locate_visits, count),
	sift_resource_id(agg_parallel_distinct, dist_out_new_visits, count),
	sift_resource_id(agg_parallel_distinct, dist_export_visits, count),
	sift_resource_id(agg_topn_execute, topn_run_visits, count),
	SIFT_RESOURCE_agg_topn_f2_expand_frontier_tokens,
};

#define PWT_P(x) ((uint64) (uintptr_t) (x))

static inline void
pwt_r2(uint64 *r, uint64 v0, uint64 v1)
{
	r[0] = v0;
	r[1] = v1;
}

static inline void
pwt_r3(uint64 *r, uint64 v0, uint64 v1, uint64 v2)
{
	r[0] = v0;
	r[1] = v1;
	r[2] = v2;
}

static inline void
pwt_r4(uint64 *r, uint64 v0, uint64 v1, uint64 v2, uint64 v3)
{
	r[0] = v0;
	r[1] = v1;
	r[2] = v2;
	r[3] = v3;
}

static inline uint64
pwt_f64_bits(double v)
{
	uint64		b = 0;
	memcpy(&b, &v, sizeof(b));
	return b;
}

static inline double
pwt_bits_f64(uint64 b)
{
	double		v = 0.0;
	memcpy(&v, &b, sizeof(v));
	return v;
}

uint64
sift_pwt_fast(uint32 op, uint64 a0, uint64 a1, uint64 a2)
{
	if (op == 0)
		return PWT_P(MemoryContextSwitchTo((MemoryContext) (uintptr_t) a0));
	if (op == 1)
		return PWT_P(MemoryContextGetParent((MemoryContext) (uintptr_t) a0));
	if (op == 2)
		return PWT_P(GetMemoryChunkContext((void *) (uintptr_t) a0));
	if (op == 3)
	{
		if (a0 == 0)
			SpinLockInit((slock_t *) (uintptr_t) a1);
		else if (a0 == 1)
			SpinLockAcquire((slock_t *) (uintptr_t) a1);
		else
			SpinLockRelease((slock_t *) (uintptr_t) a1);
		return 0;
	}
	if (op == 4)
	{
		pg_read_barrier();
		return 0;
	}
	if (op == 5)
	{
		if (a0 < 17)
			sift_phase_visit(pwt_phase_res[a0]);
		return a0 < 18 ? (uint64) pwt_phase_res[a0] : (uint64) SIFT_PHASE_agg_topn_f2_expand;
	}
	if (op == 6)
	{
		if (a1 == 0)
			ExecClearTuple((TupleTableSlot *) (uintptr_t) a0);
		else
			ExecStoreVirtualTuple((TupleTableSlot *) (uintptr_t) a0);
		return 0;
	}
	if (op == 7)
		return (uint64) (int64) list_length((const List *) (uintptr_t) a0);
	if (op == 8)
		return PWT_P(list_nth((const List *) (uintptr_t) a0, (int) a1));
	if (op == 9)
		return (uint64) (int64) list_nth_int((const List *) (uintptr_t) a0, (int) a1);
	if (op == 10)
	{
		const Node *n = (const Node *) (uintptr_t) a0;
		if (a1 == 1)
			return a0 != 0 ? (uint64) T_WindowFunc : (uint64) T_Invalid;
		return n == NULL ? 0
			: IsA(n, Var) ? 1 : IsA(n, Const) ? 2 : IsA(n, Param) ? 3 : IsA(n, OpExpr) ? 4
			: IsA(n, FuncExpr) ? 5 : IsA(n, NullTest) ? 6 : IsA(n, ScalarArrayOpExpr) ? 7
			: IsA(n, CaseExpr) ? 8 : IsA(n, RelabelType) ? 9 : IsA(n, CoerceViaIO) ? 10
			: IsA(n, PlaceHolderVar) ? 11 : IsA(n, TargetEntry) ? 12 : IsA(n, WindowFunc) ? 13
			: IsA(n, Aggref) ? 14 : IsA(n, CustomPath) ? 15 : IsA(n, SubqueryScanPath) ? 16
			: IsA(n, ProjectionPath) ? 17 : IsA(n, MemoizePath) ? 18 : IsA(n, LimitPath) ? 19
			: IsA(n, SortPath) ? 20 : IsA(n, IncrementalSortPath) ? 21 : IsA(n, GatherPath) ? 22
			: IsA(n, GatherMergePath) ? 23 : IsA(n, NestPath) ? 24 : IsA(n, IndexPath) ? 25 : 255;
	}
	if (op == 11)
		return a1 == 0 ? (uint64) IsMVCCSnapshot((Snapshot) (uintptr_t) a0)
			: (uint64) sift_path_disabled((const Path *) (uintptr_t) a0);
	if (op == 12)
		return (uint64) VARSIZE((const void *) (uintptr_t) a0);
	if (op == 13)
		return PWT_P(strVal((void *) (uintptr_t) a0));
	if (op == 14)
		return (uint64) (int64) RelationGetNumberOfAttributes((Relation) (uintptr_t) a0);
	if (op == 15)
		return a0 == 0 ? PWT_P(&sift_agg_window_path_methods)
			: a0 == 1 ? PWT_P(&sift_agg_window_plan_methods)
			: a0 == 2 ? PWT_P(&sift_agg_topn_path_methods)
			: a0 == 3 ? PWT_P(&sift_agg_topn_plan_methods)
			: PWT_P(&((CustomScanState *) (uintptr_t) a1)->ss.ps);
	if (op == 16)
	{
		SiftPwtScanState *st = (SiftPwtScanState *) (uintptr_t) a0;
		if (a1 == 0)
			return PWT_P(st->rs);
		st->rs = (void *) (uintptr_t) a2;
		return 0;
	}
	if (op == 17)
	{
		const TupleTableSlot *sl = (const TupleTableSlot *) (uintptr_t) a0;
		pwt_r4((uint64 *) (uintptr_t) a1, PWT_P(sl->tts_values), PWT_P(sl->tts_isnull),
			   PWT_P(sl->tts_tupleDescriptor), (uint64) (int64) sl->tts_tupleDescriptor->natts);
		return 0;
	}
	if (op == 18)
	{
		const CustomScanState *node = (const CustomScanState *) (uintptr_t) a0;
		const EState *es = node->ss.ps.state;
		uint64	   *o = (uint64 *) (uintptr_t) a1;
		pwt_r4(o, PWT_P(((const CustomScan *) node->ss.ps.plan)->custom_private),
			   PWT_P(node->ss.ss_ScanTupleSlot), PWT_P(es), PWT_P(node->ss.ps.ps_ExprContext));
		o[4] = PWT_P(node->ss.ps.chgParam);
		pwt_r4(o + 5, es != NULL ? PWT_P(es->es_query_cxt) : 0, es != NULL ? PWT_P(es->es_snapshot) : 0,
			   es != NULL ? PWT_P(es->es_param_list_info) : 0, es != NULL ? (uint64) (es->es_instrument != 0) : 0);
		return 0;
	}
	if (op == 19)
		return (uint64) ((((const ExplainState *) (uintptr_t) a0)->verbose ? 1U : 0U) |
						 (((const ExplainState *) (uintptr_t) a0)->analyze ? 2U : 0U));
	if (op == 20)
	{
		SiftParMemBudget *b = (SiftParMemBudget *) (uintptr_t) a0;
		if (a1 == 1)
			return (uint64) sift_par_budget_join(b, (uint32) a2);
		if (a1 == 2)
			return (uint64) sift_par_budget_leave(b, (uint32) a2);
		if (a1 == 3)
			return (uint64) sift_par_budget_close(b, (uint32) a2);
		uint64		fixed = pg_atomic_read_u64((pg_atomic_uint64 *) &b->reserved_bytes);
		SiftPhaseInputs in = sift_phase_inputs();
		SiftBoundValue gr;
		in.budget = sift_bound_value(b->total_budget);
		in.shared = sift_bound_value(fixed - b->leader_bytes);
		in.leader = sift_bound_value(b->leader_bytes);
		in.active = sift_bound_value(0);
		in.consumers = sift_bound_value(b->slots);
		gr = sift_resource_bound(SIFT_RESOURCE_agg_group_hash_admit_grant_bytes, &in);
		return (sift_resources[SIFT_RESOURCE_agg_group_hash_admit_grant_bytes].phase == SIFT_PHASE_agg_group_hash_admit &&
				gr.known && gr.value >= SIFT_PAR_MIN_SHARE_BYTES) ? gr.value : 0;
	}
	if (op == 21)
	{
		const Relation rel = (const Relation) (uintptr_t) a0;
		pwt_r4((uint64 *) (uintptr_t) a1, rel->rd_index != NULL ? (uint64) rel->rd_index->indrelid : 0,
			   pwt_f64_bits((double) rel->rd_rel->reltuples),
			   (uint64) (int64) RelationGetNumberOfAttributes(rel),
			   (uint64) (rel->rd_tableam == GetHeapamTableAmRoutine()));
		return 0;
	}
	if (op == 22)
	{
		const ParallelContext *pcxt = (const ParallelContext *) (uintptr_t) a0;
		pwt_r4((uint64 *) (uintptr_t) a1, (uint64) (int64) pcxt->nworkers,
			   (uint64) (int64) pcxt->nworkers_launched, PWT_P(pcxt->seg), PWT_P(pcxt->toc));
		return 0;
	}
	if (op == 23)
		return PWT_P(((const ParallelContext *) (uintptr_t) a0)->worker[(int) a1].bgwhandle);
	if (op == 24)
	{
		const EState *es = (const EState *) (uintptr_t) a0;
		pwt_r2((uint64 *) (uintptr_t) a1, PWT_P(es->es_snapshot), PWT_P(es->es_param_list_info));
		return 0;
	}
	return 0;
}

/* ---- 4. SIFT_HOST_TRY-Guarded PG Macro / Struct / Version-Dependent Leaves ---- */

static void
pwt_pg_dispatch(uint32 op, const uint64 *a, uint64 *r)
{
	if (op == 0)
		elog((int) a[0], "%s", (const char *) (uintptr_t) a[1]);
	else if (op == 1)
	{
		int			ec = a[0] == 1 ? ERRCODE_IO_ERROR : a[0] == 2 ? ERRCODE_CONNECTION_FAILURE
						: a[0] == 3 ? ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE : ERRCODE_PROGRAM_LIMIT_EXCEEDED;
		const char *msg = (const char *) (uintptr_t) a[1];
		const char *det = (const char *) (uintptr_t) a[2];
		const char *hnt = (const char *) (uintptr_t) a[3];
		ereport(ERROR, (errcode(ec), errmsg("%s", msg),
						det != NULL ? errdetail("%s", det) : 0,
						hnt != NULL ? errhint("%s", hnt) : 0));
	}
	else if (op == 2)
		SIFT_INVARIANT(false, "%s", (const char *) (uintptr_t) a[0]);
	else if (op == 3)
	{
		if (a[0] == 0)
			shm_toc_estimate_chunk(&((ParallelContext *) (uintptr_t) a[1])->estimator, (Size) a[2]);
		else if (a[0] == 1)
			shm_toc_estimate_keys(&((ParallelContext *) (uintptr_t) a[1])->estimator, (int) a[2]);
		else
		{
			typedef struct PwtScopeUsage
			{
				BufferUsage buffer;
				WalUsage	wal;
			} PwtScopeUsage;
			PwtScopeUsage *us = (PwtScopeUsage *) (uintptr_t) a[1];
			if (a[0] == 2)
				r[0] = sizeof(PwtScopeUsage);
			else if (a[0] == 3)
				InstrEndParallelQuery(&us[ParallelWorkerNumber].buffer, &us[ParallelWorkerNumber].wal);
			else
				InstrAccumParallelQuery(&us[a[2]].buffer, &us[a[2]].wal);
		}
	}
	else if (op == 4)
	{
		TypeCacheEntry *te = lookup_type_cache((Oid) a[0], (int) a[1]);
		pwt_r4(r, te->cmp_proc, te->eq_opr, te->lt_opr, te->gt_opr);
		pwt_r2(r + 4, PWT_P(&te->cmp_proc_finfo), PWT_P(&te->hash_proc_finfo));
		if (a[2] != 0)
			fmgr_info_copy((FmgrInfo *) (uintptr_t) a[2], a[4] == 0 ? &te->cmp_proc_finfo : &te->eq_opr_finfo,
						   (MemoryContext) (uintptr_t) a[3]);
	}
	else if (op == 5)
	{
		if (a[0] == 0)
		{
			size_t		len = (size_t) a[2];
			bytea	   *b = palloc(VARHDRSZ + len);
			SET_VARSIZE(b, VARHDRSZ + len);
			if (len > 0)
				memcpy(VARDATA(b), (const void *) (uintptr_t) a[1], len);
			r[0] = (uint64) PointerGetDatum(b);
		}
		else
		{
			const bytea *b = DatumGetByteaPP((Datum) a[1]);
			r[0] = PWT_P(VARDATA_ANY(b));
			r[1] = (uint64) VARSIZE_ANY_EXHDR(b);
		}
	}
	else if (op == 6)
	{
		if (a[0] == 0)
			ExecCopySlot((TupleTableSlot *) (uintptr_t) a[1], (TupleTableSlot *) (uintptr_t) a[2]);
		else if (a[0] == 1)
			r[0] = PWT_P(ExecCopySlotMinimalTuple((TupleTableSlot *) (uintptr_t) a[1]));
		else if (a[0] == 2)
		{
			bool		nl = false;
			r[0] = (uint64) slot_getattr((TupleTableSlot *) (uintptr_t) a[1], (int) a[2], &nl);
			r[1] = nl;
		}
		else
			slot_getallattrs((TupleTableSlot *) (uintptr_t) a[1]);
	}
	else if (op == 7)
	{
		Relation	heap = (Relation) (uintptr_t) a[0];
		TupleTableSlot *sl = (TupleTableSlot *) (uintptr_t) a[1];
		Snapshot	snap = (Snapshot) (uintptr_t) a[3];
		Buffer	   *bufp = (Buffer *) (uintptr_t) a[4];
		BlockNumber *blkp = (BlockNumber *) (uintptr_t) a[5];
		ItemPointerData tid;
		sift_f2_tid_set(&tid, a[2]);
		if (a[6] == 2)
		{
			bool		ag = false;
			bool		dd = false;
			r[0] = table_index_fetch_tuple((IndexFetchTableData *) (uintptr_t) a[0], &tid, snap, sl, &ag, &dd);
		}
		else if (a[6] == 3)
		{
			if (BufferIsValid(*bufp))
			{
				ExecClearTuple(sl);
				ReleaseBuffer(*bufp);
				*bufp = InvalidBuffer;
			}
		}
		else if (a[6] != 0)
		{
			BlockNumber blk = ItemPointerGetBlockNumber(&tid);
			OffsetNumber off = ItemPointerGetOffsetNumber(&tid);
			Page		page;
			HeapTupleData htup;
			bool		valid = false;
			if (blk != *blkp)
			{
				ExecClearTuple(sl);
				*bufp = ReleaseAndReadBuffer(*bufp, heap, blk);
				*blkp = blk;
			}
			LockBuffer(*bufp, BUFFER_LOCK_SHARE);
			page = BufferGetPage(*bufp);
			if (off >= FirstOffsetNumber && off <= PageGetMaxOffsetNumber(page))
			{
				ItemId		lp = PageGetItemId(page, off);

				if (ItemIdIsNormal(lp))
				{
					htup.t_self = tid;
					htup.t_tableOid = RelationGetRelid(heap);
					htup.t_data = (HeapTupleHeader) PageGetItem(page, lp);
					htup.t_len = ItemIdGetLength(lp);
					valid = HeapTupleSatisfiesVisibility(&htup, snap, *bufp);
				}
			}
			LockBuffer(*bufp, BUFFER_LOCK_UNLOCK);
			if (valid)
				ExecStoreBufferHeapTuple(&htup, sl, *bufp);
			r[0] = valid;
		}
		else
			r[0] = table_tuple_fetch_row_version(heap, &tid, snap, sl);
	}
	else if (op == 8)
	{
		if (a[0] == 0)
		{
			HeapTuple	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum((Oid) a[1]),
											 Int16GetDatum((AttrNumber) a[2]), BoolGetDatum(false));

			r[0] = HeapTupleIsValid(tp);
			if (r[0])
			{
				r[1] = pwt_f64_bits((double) ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct);
				ReleaseSysCache(tp);
			}
		}
		else if (a[0] == 1)
		{
			HeapTuple	tp = SearchSysCache1(INDEXRELID, ObjectIdGetDatum((Oid) a[1]));
			AttrNumber	res = 0;

			if (HeapTupleIsValid(tp))
			{
				Form_pg_index ix = (Form_pg_index) GETSTRUCT(tp);

				if ((int) a[2] >= 1 && (int) a[2] <= ix->indnatts)
					res = ix->indkey.values[(int) a[2] - 1];
				ReleaseSysCache(tp);
			}
			r[0] = (uint64) (int64) res;
		}
		else
		{
			const Aggref *ar = (const Aggref *) (uintptr_t) a[1];
			HeapTuple	tp = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(ar->aggfnoid));
			Form_pg_aggregate ag;
			Oid			itys[FUNC_MAX_ARGS];
			Oid			tt;

			SIFT_INVARIANT(HeapTupleIsValid(tp), "cache lookup failed for aggregate %u", ar->aggfnoid);
			ag = (Form_pg_aggregate) GETSTRUCT(tp);
			tt = resolve_aggregate_transtype(ar->aggfnoid, ag->aggtranstype, itys, get_aggregate_argtypes((Aggref *) ar, itys));
			r[0] = OidIsValid(ag->aggcombinefn) &&
				(tt != INTERNALOID || (OidIsValid(ag->aggserialfn) && OidIsValid(ag->aggdeserialfn)));
			ReleaseSysCache(tp);
		}
	}
	else if (op == 9)
		*(ScanKey) (uintptr_t) a[0] = (ScanKeyData) {
			.sk_flags = SK_SEARCHARRAY, .sk_attno = (AttrNumber) a[1],
			.sk_strategy = BTEqualStrategyNumber, .sk_argument = PointerGetDatum((ArrayType *) (uintptr_t) a[2]),
		};
	else if (op == 10)
	{
		IndexRuntimeKeyInfo *rt = (IndexRuntimeKeyInfo *) (uintptr_t) a[0];
		ScanKey		sk = rt[(int) a[1]].scan_key;

		if (a[2] == 0)
		{
			int16		tl = 0;
			bool		bv = false;

			get_typlenbyval(exprType((Node *) rt[(int) a[1]].key_expr->expr), &tl, &bv);
			pwt_r4(r, (uint64) sk->sk_argument, (sk->sk_flags & SK_ISNULL) != 0, bv, (uint64) (int64) tl);
		}
		else
		{
			sk->sk_argument = (Datum) a[3];
			sk->sk_flags = a[4] != 0 ? (sk->sk_flags | SK_ISNULL) : (sk->sk_flags & ~SK_ISNULL);
		}
	}
	else if (op == 11)
		sift_cscan_rescan((CustomScanState *) (uintptr_t) a[0]);
	else if (op == 12)
	{
		SiftPhaseInputs inputs = sift_phase_inputs();
		inputs.limit_rows = sift_bound_value(a[1]);
		inputs.offset_rows = sift_bound_value(0);
		sift_progress_enter((Relation) (uintptr_t) a[0], SIFT_PHASE_agg_topn_f2_expand, &inputs);
	}
	else if (op == 13)
	{
		if (a[0] == 0)
			sift_tupdesc_finalize((TupleDesc) (uintptr_t) a[1]);
		else if (a[0] == 1)
			r[0] = (uint64) sift_collate_is_c((Oid) a[1]);
		else
			r[0] = (uint64) sift_collation_deterministic((Oid) a[1]);
	}
}

SiftStatus
sift_pwt_pg_op(uint32 op, const uint64 *a, uint64 *r, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		pwt_pg_dispatch(op, a, r);
	}
	SIFT_HOST_CATCH();
	return st;
}

/* ---- 5. SIFT_HOST_TRY-Guarded Planner / Node / Path / Expr Leaves ---- */

static Node *
pwt_initplan_mut(Node *n, PlannerInfo *root)
{
	if (n != NULL && IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXEC)
	{
		SIFT_LINEAR_WALK(w, list_length(root->init_plans));
		foreach_node(SubPlan, sp, root->init_plans)
		{
			SIFT_WALK_STEP(w);
			if (list_member_int(sp->setParam, ((const Param *) n)->paramid))
				return copyObject((Node *) sp);
		}
	}
	return expression_tree_mutator(n, pwt_initplan_mut, root);
}

typedef struct PwtRowMutCtx
{
	int			(*place_fn)(void *, const Var *);
	void	   *ctx;
} PwtRowMutCtx;

static Node *
pwt_row_var_mut(Node *n, PwtRowMutCtx *mc)
{
	if (n != NULL && IsA(n, Var))
	{
		Var		   *v = (Var *) copyObject(n);

		v->varattno = (AttrNumber) (mc->place_fn(mc->ctx, v) + 1);
		return (Node *) v;
	}
	return expression_tree_mutator(n, pwt_row_var_mut, mc);
}

static void
pwt_node_fields(uint32 k, const void *p, uint64 *r)
{
	if (k == 0)
	{
		const Var  *v = p;

		pwt_r4(r, v->varno, (uint64) (int64) v->varattno, v->varlevelsup, v->vartype);
		pwt_r2(r + 4, (uint64) (int64) v->vartypmod, v->varcollid);
	}
	else if (k == 1)
		pwt_r3(r, ((const Const *) p)->consttype, ((const Const *) p)->constisnull, ((const Const *) p)->constvalue);
	else if (k == 2)
		pwt_r3(r, ((const Param *) p)->paramkind, (uint64) (int64) ((const Param *) p)->paramid, ((const Param *) p)->paramtype);
	else if (k == 3)
		pwt_r2(r, ((const OpExpr *) p)->opno, PWT_P(((const OpExpr *) p)->args));
	else if (k == 4)
		pwt_r3(r, ((const FuncExpr *) p)->funcid, ((const FuncExpr *) p)->funcformat, PWT_P(((const FuncExpr *) p)->args));
	else if (k == 5)
	{
		const NullTest *nt = p;
		r[0] = nt->argisrow;
		r[1] = PWT_P(nt->arg);
	}
	else if (k == 6)
		pwt_r3(r, ((const ScalarArrayOpExpr *) p)->opno, ((const ScalarArrayOpExpr *) p)->useOr, PWT_P(((const ScalarArrayOpExpr *) p)->args));
	else if (k == 7)
		pwt_r3(r, PWT_P(((const CaseExpr *) p)->arg), PWT_P(((const CaseExpr *) p)->args), PWT_P(((const CaseExpr *) p)->defresult));
	else if (k == 8)
		pwt_r3(r, PWT_P(((const TargetEntry *) p)->expr), (uint64) (int64) ((const TargetEntry *) p)->resno, ((const TargetEntry *) p)->ressortgroupref);
	else if (k == 9)
	{
		const WindowFunc *wf = p;
		pwt_r4(r, wf->winfnoid, wf->wintype, wf->winref, wf->winstar);
		pwt_r3(r + 4, PWT_P(wf->args), PWT_P(wf->aggfilter), PWT_P(wf->runCondition));
	}
	else if (k == 10)
		pwt_r3(r, ((const WindowFuncRunCondition *) p)->opno, ((const WindowFuncRunCondition *) p)->wfunc_left, PWT_P(((const WindowFuncRunCondition *) p)->arg));
	else if (k == 11)
		pwt_r3(r, ((const WindowClause *) p)->winref, PWT_P(((const WindowClause *) p)->partitionClause), PWT_P(((const WindowClause *) p)->orderClause));
	else if (k == 12)
		pwt_r2(r, ((const SortGroupClause *) p)->sortop, ((const SortGroupClause *) p)->nulls_first);
	else if (k == 13)
		pwt_r2(r, ((const RestrictInfo *) p)->pseudoconstant, PWT_P(((const RestrictInfo *) p)->clause));
	else if (k == 14)
	{
		const Aggref *ar = p;
		pwt_r4(r, ar->aggfnoid, ar->aggstar, ar->aggkind, PWT_P(ar->args));
		pwt_r2(r + 4, PWT_P(ar->aggdistinct), PWT_P(ar->aggorder));
	}
	else if (k == 15)
	{
		const Path *pt = p;
		pwt_r4(r, nodeTag(pt), PWT_P(pt->parent), PWT_P(pt->pathtarget), PWT_P(pt->param_info));
		pwt_r4(r + 4, pt->parallel_safe, pwt_f64_bits(pt->rows), pwt_f64_bits(pt->startup_cost), pwt_f64_bits(pt->total_cost));
	}
	else if (k == 16)
	{
		const Path *pt = p;
		pwt_r3(r, PWT_P(pt->pathkeys), pt->pathtarget != NULL ? (uint64) (int64) pt->pathtarget->width : 0,
			   pt->pathtarget != NULL ? PWT_P(pt->pathtarget->exprs) : 0);
		r[3] = IsA(pt, CustomPath) ? PWT_P(((const CustomPath *) pt)->methods)
			: IsA(pt, SubqueryScanPath) ? PWT_P(((const SubqueryScanPath *) pt)->subpath)
			: IsA(pt, ProjectionPath) ? PWT_P(((const ProjectionPath *) pt)->subpath)
			: IsA(pt, MemoizePath) ? PWT_P(((const MemoizePath *) pt)->subpath)
			: IsA(pt, LimitPath) ? PWT_P(((const LimitPath *) pt)->subpath)
			: IsA(pt, SortPath) ? PWT_P(((const SortPath *) pt)->subpath)
			: IsA(pt, IncrementalSortPath) ? PWT_P(((const IncrementalSortPath *) pt)->spath.subpath)
			: IsA(pt, GatherMergePath) ? PWT_P(((const GatherMergePath *) pt)->subpath)
			: IsA(pt, NestPath) ? PWT_P(((const NestPath *) pt)->jpath.outerjoinpath) : 0;
		r[4] = IsA(pt, CustomPath) ? PWT_P(((const CustomPath *) pt)->custom_paths)
			: IsA(pt, LimitPath) ? PWT_P(((const LimitPath *) pt)->limitOffset)
			: IsA(pt, NestPath) ? PWT_P(((const NestPath *) pt)->jpath.innerjoinpath) : 0;
		r[5] = IsA(pt, CustomPath) ? PWT_P(((const CustomPath *) pt)->custom_private) : 0;
	}
	else if (k == 17)
	{
		const RelOptInfo *rel = p;

		pwt_r4(r, rel->relid, rel->reloptkind, rel->rtekind, rel->consider_parallel);
		pwt_r4(r + 4, (uint64) (int64) rel->rel_parallel_workers, pwt_f64_bits(rel->rows),
			   pwt_f64_bits(rel->tuples), PWT_P(rel->baserestrictinfo));
	}
	else if (k == 18)
	{
		const RelOptInfo *rel = p;

		pwt_r4(r, PWT_P(rel->reltarget), rel->reltarget != NULL ? PWT_P(rel->reltarget->exprs) : 0,
			   PWT_P(rel->pathlist), PWT_P(rel->lateral_relids));
	}
	else if (k == 19)
	{
		const PlannerInfo *rt = p;

		pwt_r4(r, PWT_P(rt->parse), rt->glob->parallelModeOK, rt->glob->boundParams != NULL, rt->parent_root != NULL);
		pwt_r4(r + 4, rt->query_level, PWT_P(rt->sort_pathkeys), PWT_P(rt->window_pathkeys), PWT_P(rt->distinct_pathkeys));
	}
	else if (k == 20)
	{
		const Query *q = p;

		pwt_r4(r, q->commandType,
			   (q->hasAggs ? 1U : 0U) | (q->hasWindowFuncs ? 2U : 0U) | (q->hasTargetSRFs ? 4U : 0U) |
			   (q->hasDistinctOn ? 8U : 0U) | (q->groupClause != NIL ? 16U : 0U) | (q->groupingSets != NIL ? 32U : 0U) |
			   (q->distinctClause != NIL ? 64U : 0U) | (q->setOperations != NULL ? 128U : 0U) |
			   (q->rowMarks != NIL ? 256U : 0U) | ((uint32) q->limitOption << 16),
			   PWT_P(q->targetList), PWT_P(q->sortClause));
		pwt_r4(r + 4, PWT_P(q->distinctClause), PWT_P(q->windowClause), PWT_P(q->limitCount), PWT_P(q->limitOffset));
	}
	else if (k == 21)
		pwt_r3(r, PWT_P(((const PlannerInfo *) p)->processed_groupClause),
			   PWT_P(((const PlannerInfo *) p)->processed_tlist), PWT_P(((const PlannerInfo *) p)->parse->groupClause));
	else if (k == 22)
	{
		const Node *n = p;

		pwt_r2(r,
			   IsA(n, RelabelType) ? PWT_P(((const RelabelType *) n)->arg)
			   : IsA(n, PlaceHolderVar) ? PWT_P(((const PlaceHolderVar *) n)->phexpr)
			   : IsA(n, CoerceViaIO) ? PWT_P(((const CoerceViaIO *) n)->arg)
			   : IsA(n, CaseWhen) ? PWT_P(((const CaseWhen *) n)->result)
			   : IsA(n, RangeTblFunction) ? PWT_P(((const RangeTblFunction *) n)->funcexpr) : 0,
			   IsA(n, RelabelType) ? ((const RelabelType *) n)->resulttype : 0);
	}
}

static void
pwt_plan_dispatch(uint32 op, const uint64 *a, uint64 *r)
{
	if (op == 0)
		pwt_node_fields((uint32) a[0], (const void *) (uintptr_t) a[1], r);
	else if (op == 1)
	{
		ParamListInfo pl = (ParamListInfo) (uintptr_t) a[0];
		ParamExternData work;
		const ParamExternData *prm = pl->paramFetch != NULL ? pl->paramFetch(pl, (int) a[1], false, &work)
									 : &pl->params[(int) a[1] - 1];

		pwt_r3(r, (uint64) prm->value, prm->isnull, prm->ptype);
	}
	else if (op == 2)
	{
		RangeTblEntry *rte = a[0] != 0 ? planner_rt_fetch((Index) a[2], (PlannerInfo *) (uintptr_t) a[0])
							 : exec_rt_fetch((Index) a[2], (EState *) (uintptr_t) a[1]);
		int			att = (int) a[3];

		pwt_r4(r, rte->relid, rte->rtekind, rte->eref != NULL ? PWT_P(rte->eref->aliasname) : 0,
			   att > 0 ? PWT_P(get_rte_attribute_name(rte, (AttrNumber) att)) : 0);
		pwt_r2(r + 4, (att > 0 && rte->eref != NULL && att <= list_length(rte->eref->colnames))
			   ? PWT_P(strVal(list_nth(rte->eref->colnames, att - 1))) : 0, PWT_P(rte->functions));
	}
	else if (op == 3)
	{
		VariableStatData vd;
		bool		isdef = false;
		double		nd;

		examine_variable((PlannerInfo *) (uintptr_t) a[0], (Node *) (uintptr_t) a[1], 0, &vd);
		nd = get_variable_numdistinct(&vd, &isdef);
		ReleaseVariableStats(vd);
		pwt_r2(r, isdef, pwt_f64_bits(nd));
	}
	else if (op == 4)
	{
		QualCost	qc = {0};

		cost_qual_eval_node(&qc, (Node *) (uintptr_t) a[0], (PlannerInfo *) (uintptr_t) a[1]);
		r[0] = pwt_f64_bits(qc.per_tuple);
	}
	else if (op == 5)
	{
		Path	   *pt = (Path *) (uintptr_t) a[1];

		if (a[0] == 0)
		{
			pt->startup_cost = pwt_bits_f64(a[2]);
			pt->total_cost = pwt_bits_f64(a[3]);
		}
		else if (a[0] == 1)
			r[0] = PWT_P(sift_agg_copy_custom_path((const CustomPath *) pt));
		else if (a[0] == 2)
		{
			CustomPath *cp = (CustomPath *) pt;

			cp->path.parallel_aware = cp->path.parallel_safe = true;
			cp->path.parallel_workers = (int) a[2];
			cp->path.startup_cost = pwt_bits_f64(a[3]);
			cp->path.total_cost = pwt_bits_f64(a[4]);
			cp->custom_paths = (List *) (uintptr_t) a[5];
			cp->custom_private = (List *) (uintptr_t) a[6];
		}
		else if (a[0] == 3)
			pt->pathkeys = (List *) (uintptr_t) a[2];
		else if (a[0] == 4)
		{
			LimitPath  *lp = (LimitPath *) pt;
			CustomPath *pushed = (CustomPath *) (uintptr_t) a[2];

			pushed->custom_private = (List *) (uintptr_t) a[3];
			if (IsA(lp->subpath, ProjectionPath))
			{
				ProjectionPath *pp = makeNode(ProjectionPath);

				memcpy(pp, lp->subpath, sizeof(ProjectionPath));
				pp->subpath = &pushed->path;
				lp->subpath = &pp->path;
			}
			else
				lp->subpath = &pushed->path;
			lp->limitOffset = (Node *) (uintptr_t) a[4];
		}
	}
	else if (op == 6)
	{
		const PlannerInfo *rt = (const PlannerInfo *) (uintptr_t) a[0];
		Index		vno = (Index) a[1];
		AttrNumber	att = (AttrNumber) a[2];
		int32		fb = (int32) a[3];
		const RelOptInfo *rel = (vno > 0 && (int) vno < rt->simple_rel_array_size) ? rt->simple_rel_array[vno] : NULL;

		r[0] = (rel != NULL && att >= rel->min_attr && att <= rel->max_attr && rel->attr_widths[att - rel->min_attr] > 0)
			? (uint64) (int64) Max(fb, rel->attr_widths[att - rel->min_attr]) : (uint64) (int64) fb;
	}
	else if (op == 7)
	{
		IndexPath  *ip = (IndexPath *) (uintptr_t) a[1];
		Cost		st = 0.0;
		Cost		tot = 0.0;
		Selectivity sel = 0.0;
		double		corr = 0.0;
		double		pgs = 0.0;

		if (ip->indexinfo != NULL && ip->indexinfo->amcostestimate != NULL)
			ip->indexinfo->amcostestimate((PlannerInfo *) (uintptr_t) a[0], ip, 1.0, &st, &tot, &sel, &corr, &pgs);
		r[0] = pwt_f64_bits(tot);
	}
	else if (op == 8)
		r[0] = PWT_P(pwt_initplan_mut((Node *) (uintptr_t) a[0], (PlannerInfo *) (uintptr_t) a[1]));
	else if (op == 9)
	{
		Var		   *v = copyObject((Var *) (uintptr_t) a[2]);

		v->varno = INDEX_VAR;
		if (a[0] == 0)
		{
			NullTest   *q = copyObject((NullTest *) (uintptr_t) a[1]);

			q->arg = (Expr *) v;
			r[0] = PWT_P(q);
		}
		else if (a[0] == 1)
		{
			OpExpr	   *q = copyObject((OpExpr *) (uintptr_t) a[1]);

			q->opno = (Oid) a[3];
			q->opfuncid = get_opcode((Oid) a[3]);
			q->args = list_make2(v, copyObject((void *) (uintptr_t) a[4]));
			r[0] = PWT_P(q);
		}
		else
		{
			ScalarArrayOpExpr *q = copyObject((ScalarArrayOpExpr *) (uintptr_t) a[1]);

			q->args = list_make2(v, copyObject((void *) (uintptr_t) a[4]));
			r[0] = PWT_P(q);
		}
	}
	else if (op == 10)
	{
		bool		nl = false;

		r[0] = (uint64) ExecEvalExprSwitchContext((ExprState *) (uintptr_t) a[0], (ExprContext *) (uintptr_t) a[1], &nl);
		r[1] = nl;
	}
	else if (op == 11)
	{
		if (a[0] == 0)
			ResetExprContext((ExprContext *) (uintptr_t) a[1]);
		else if (a[0] == 1)
			((ExprContext *) (uintptr_t) a[1])->ecxt_scantuple = (TupleTableSlot *) (uintptr_t) a[2];
		else
		{
			PwtRowMutCtx mc = {(int (*)(void *, const Var *)) (uintptr_t) a[2], (void *) (uintptr_t) a[3]};

			r[0] = PWT_P(pwt_row_var_mut((Node *) (uintptr_t) a[1], &mc));
		}
	}
	else if (op == 12)
	{
		if (a[0] == 0)
		{
			PathTarget	tgt = {.exprs = (List *) (uintptr_t) a[3]};
			RelOptInfo	sr = *(const RelOptInfo *) (uintptr_t) a[2];
			Cost		opn = 0.0, scn = 0.0;

			sr.reltarget = &tgt;
			sift_agg_source_scan_price((PlannerInfo *) (uintptr_t) a[1], &sr,
									   (const SiftAggRelSource *) (uintptr_t) a[4], 0, &opn, &scn);
			pwt_r2(r, pwt_f64_bits(opn), pwt_f64_bits(scn));
		}
		else
		{
			Path		s = {0};

			sift_cost_internal_sort(&s, (PlannerInfo *) (uintptr_t) a[1], pwt_bits_f64(a[2]),
									pwt_bits_f64(a[3]), (int) a[4], 0, (int) a[5], pwt_bits_f64(a[6]));
			pwt_r2(r, pwt_f64_bits(s.startup_cost), pwt_f64_bits(s.total_cost));
		}
	}
}

SiftStatus
sift_pwt_plan_op(uint32 op, const uint64 *a, uint64 *r, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		pwt_plan_dispatch(op, a, r);
	}
	SIFT_HOST_CATCH();
	return st;
}
