/* host_pg/agg_exec_pg_core.c - PG C-API leaf primitives & CustomScan trampolines. */
/* check-memory: allow-allocs statement-scoped leaf primitives only */
#include "postgres.h"
#include "access/detoast.h"
#include "access/hash.h"
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_authid.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_proc.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "executor/nodeIndexscan.h"
#include "funcapi.h"
#include "libpq/pqformat.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "parser/parse_oper.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "storage/lmgr.h"
#include "utils/acl.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/ruleutils.h"
#include "utils/selfuncs.h"
#include "storage/proc.h"
#include "utils/sortsupport.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "agg/ffi.h"
#include "agg/cost/ffi.h"
#include "agg/exec/int.h"
#include "agg/expr/pg.h"
#include "agg/fuse/ffi.h"
#include "agg/gen/gen.h"
#include "agg/group/ffi.h"
#include "agg/join/ffi.h"
#include "agg/plan/ffi.h"
#include "agg/qual/ffi.h"
#include "agg/scope/ffi.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#ifdef SIFT_VULKAN
#include "agg/vk/vk.h"
#endif
#include "agg/win/ffi.h"
#include "col/am/ffi.h"
#include "core/scan_types.h"
#include "core/ffi.h"
#include "col/hll.h"
#include "core/maint/pacer.h"
#include "core/shm/ffi.h"
#include "host_pg/agg_exec_pg_group.h"

static inline void
sift_rec_table_init(SiftSaltedHT *ht, uint32 slots, const SiftRadixShape *shape)
{
	SIFT_INVARIANT(shape->ext_dist_off == SIFT_HT_NO_EXT || (!shape->inline_ext && shape->flush == NULL),
				   "a group table keeps its count(DISTINCT) sets in an inline state or flushes them as the caller's records");
	sift_ht_init_ex(ht, slots, shape->wide_key, shape->ext_stride, shape->ext_dist_off);
	ht->inline_ext = shape->inline_ext;
}

typedef struct FirstWrapState
{
	CustomScanState css;
	void *rs;
} FirstWrapState;
bool sift_agg_defer_route_init = false;
extern void sift_ca_agg_begin(CustomScanState *n, EState *e, int f);
extern void sift_ca_agg_end(CustomScanState *n);
extern void sift_ca_agg_rescan(CustomScanState *n);
extern void sift_ca_first_begin(CustomScanState *n, EState *e, int f);
extern void sift_ca_first_end(CustomScanState *n);
extern void sift_ca_first_rescan(CustomScanState *n);
extern void sift_ca_first_explain(CustomScanState *n, List *a, ExplainState *e);
extern void sift_ca_shape_merge(const SiftRadixShape *sh, SiftAggSlot64 *d, uint8 *de, const SiftAggSlot64 *s,
								const uint8 *se);
extern void sift_ca_osa_hold_pair(void *a, uint32 sid, Datum v, int64 cnt);
extern TupleTableSlot *sift_ca_agg_exec(CustomScanState *n), *sift_ca_agg_next(ScanState *s),
	*sift_ca_first_exec(CustomScanState *n), *sift_ca_first_next(ScanState *s);
extern Size sift_ca_agg_par_estimate(CustomScanState *n, ParallelContext *p);
extern bool sift_ca_agg_batch_next(void *c, SiftPipeBatch *o);
extern bool sift_ca_agg_group_next(void *a, TupleTableSlot *s);
extern Plan *sift_ca_first_plan_path(PlannerInfo *r, RelOptInfo *l, CustomPath *b, List *t, List *c, List *p);
extern const uint32_t *sift_vk_spv_shader(int idx, size_t *bytes_out);
extern void *sift_agg_state_tail(void *st);
void *
sift_agg_state_tail(void *st)
{
	return (void *)&((SiftAggState *)st)->spec;
}
StaticAssertDecl(offsetof(SiftAggState, sources) - offsetof(SiftAggState, spec) == 48 &&
					 offsetof(SiftAggState, group) - offsetof(SiftAggState, spec) == 96 &&
					 offsetof(SiftAggState, par) - offsetof(SiftAggState, spec) > 500,
				 "SiftAggState tail ABI");
static bool
ca_recheck(ScanState *s, TupleTableSlot *t)
{
	return true;
}
static void
ca_shape_init(const SiftRadixShape *sh, SiftAggSlot64 *s, uint8 *e)
{
}
static const CustomExecMethods agg_exec_methods = {.CustomName = "Sift Aggregate",
												   .BeginCustomScan = sift_ca_agg_begin,
												   .ExecCustomScan = sift_ca_agg_exec,
												   .EndCustomScan = sift_ca_agg_end,
												   .ReScanCustomScan = sift_ca_agg_rescan,
												   .ExplainCustomScan = exec_agg_explain,
												   .EstimateDSMCustomScan = sift_ca_agg_par_estimate,
												   .InitializeDSMCustomScan = exec_agg_par_initialize,
												   .ReInitializeDSMCustomScan = exec_agg_par_reinitialize,
												   .InitializeWorkerCustomScan = exec_agg_par_worker,
												   .ShutdownCustomScan = exec_agg_shutdown};
SIFT_CSCAN_CREATE_STATE(agg_create_state, SiftAggState, agg_exec_methods, NULL)
const CustomScanMethods sift_agg_plan_methods = {"Sift Aggregate", agg_create_state},
						sift_agg_ordered_plan_methods = {"Sift Ordered Scan", agg_create_state};
static const CustomExecMethods first_exec_methods = {.CustomName = "Sift Distinct On",
													 .BeginCustomScan = sift_ca_first_begin,
													 .ExecCustomScan = sift_ca_first_exec,
													 .EndCustomScan = sift_ca_first_end,
													 .ReScanCustomScan = sift_ca_first_rescan,
													 .ExplainCustomScan = sift_ca_first_explain};
SIFT_CSCAN_CREATE_STATE(first_create_state, FirstWrapState, first_exec_methods, &TTSOpsMinimalTuple)
const CustomScanMethods sift_agg_first_plan_methods = {"Sift Distinct On", first_create_state};
const CustomPathMethods sift_agg_first_path_methods = {"Sift Distinct On", sift_ca_first_plan_path, NULL};
const uint32_t *
sift_vk_spv_shader(int idx, size_t *bytes_out)
{
#ifdef SIFT_VULKAN
	static const uint32_t *codes[11] = {
		sift_vk_spv_lz4,		sift_vk_spv_decode,	  sift_vk_spv_ungrouped,
		sift_vk_spv_dense,		sift_vk_spv_hash,	  sift_vk_spv_ht_compact,
		sift_vk_spv_ht_topk,	sift_vk_spv_topn,	  sift_vk_spv_fast_ungrouped,
		sift_vk_spv_fast_dense, sift_vk_spv_fast_hash};
	static const size_t szs[11] = {
		sizeof(sift_vk_spv_lz4),		sizeof(sift_vk_spv_decode),	  sizeof(sift_vk_spv_ungrouped),
		sizeof(sift_vk_spv_dense),		sizeof(sift_vk_spv_hash),	  sizeof(sift_vk_spv_ht_compact),
		sizeof(sift_vk_spv_ht_topk),	sizeof(sift_vk_spv_topn),	  sizeof(sift_vk_spv_fast_ungrouped),
		sizeof(sift_vk_spv_fast_dense), sizeof(sift_vk_spv_fast_hash)};
	if (idx >= 0 && idx < 11)
		return (bytes_out ? (void)(*bytes_out = szs[idx]) : (void)0), codes[idx];
#endif
	(void)idx;
	return (bytes_out ? (void)(*bytes_out = 0) : (void)0), (const uint32_t *)NULL;
}
extern SiftStatus sift_rs_pwt_scope_worker(void *seg, void *toc, SiftErrBuf *err),
	sift_rs_sql_stats_rows(void *fc, bool local, SiftErrBuf *err), sift_rs_sql_stats_reset(SiftErrBuf *err),
	sift_rs_sql_col_rollup_misses(void *fc, SiftErrBuf *err),
	sift_rs_sql_suggest_indexes(void *fc, SiftErrBuf *err),
	sift_rs_sql_approx_combine(void *fc, uint64 *o, bool *nl, SiftErrBuf *err),
	sift_rs_sql_approx_final(void *fc, int64 *o, SiftErrBuf *err),
	sift_pwt_try_call(void (*fn)(void *), void *arg, SiftErrBuf *err);
extern void sift_ile_sip_begin(CustomScanState *n, EState *e, int f), sift_ile_sip_end(CustomScanState *n),
	sift_ile_sip_rescan(CustomScanState *n),
	sift_ile_sip_par_init(CustomScanState *n, ParallelContext *p, void *c),
	sift_ile_sip_par_reinit(CustomScanState *n, ParallelContext *p, void *c),
	sift_ile_sip_par_worker(CustomScanState *n, shm_toc *t, void *c),
	sift_ile_sip_par_shutdown(CustomScanState *n),
	sift_ile_sip_explain(CustomScanState *n, List *a, ExplainState *e),
	sift_col_scan_begin_rs(CustomScanState *n, EState *e, int f), sift_col_scan_end_rs(CustomScanState *n),
	sift_col_scan_rescan_rs(CustomScanState *n),
	sift_col_scan_explain_rs(CustomScanState *n, List *a, ExplainState *e),
	sift_stream_begin_rs(CustomScanState *n, EState *e, int f), sift_stream_end_rs(CustomScanState *n),
	sift_stream_rescan_rs(CustomScanState *n),
	sift_stream_explain_rs(CustomScanState *n, List *a, ExplainState *e),
	sift_tgv_rank_begin(CustomScanState *n, EState *e, int f), sift_tgv_rank_end(CustomScanState *n),
	sift_tgv_rank_rescan(CustomScanState *n), sift_tgv_rank_mark(CustomScanState *n),
	sift_tgv_rank_restore(CustomScanState *n),
	sift_tgv_rank_explain(CustomScanState *n, List *a, ExplainState *e),
	sift_tgv_two_begin(CustomScanState *n, EState *e, int f), sift_tgv_two_end(CustomScanState *n),
	sift_tgv_two_rescan(CustomScanState *n),
	sift_tgv_two_explain(CustomScanState *n, List *a, ExplainState *e),
	sift_tgv_two_shutdown(CustomScanState *n), sift_tgv_gpu_worker_main(void),
	sift_agg_explain_count(ExplainState *es, const char *l, int64 n);
extern TupleTableSlot *sift_ile_sip_next(ScanState *s), *sift_col_scan_next_rs(ScanState *s),
	*sift_stream_next_rs(ScanState *s), *sift_tgv_rank_exec(CustomScanState *n),
	*sift_tgv_two_exec(CustomScanState *n);
extern Plan *sift_col_scan_plan_path_rs(PlannerInfo *r, RelOptInfo *l, CustomPath *b, List *t, List *c,
										List *p),
	*sift_agg_stream_plan_path_rs(PlannerInfo *r, RelOptInfo *l, CustomPath *b, List *t, List *c, List *p),
	*sift_tgv_two_plan_path(PlannerInfo *r, RelOptInfo *l, CustomPath *b, List *t, List *c, List *p);
extern Size sift_ile_sip_par_estimate(CustomScanState *n, ParallelContext *p);
extern Datum sift_approx_trans(PG_FUNCTION_ARGS);
extern const CustomScanMethods sift_agg_rank_plan_methods, sift_agg_two_plan_methods,
	sift_agg_sip_plan_methods, sift_agg_col_scan_plan_methods, sift_agg_stream_plan_methods,
	sift_agg_topn_plan_methods, sift_agg_window_plan_methods;
extern PGDLLEXPORT void sift_agg_scope_worker(dsm_segment *seg, shm_toc *toc),
	sift_gpu_worker_main(Datum main_arg);
typedef struct RankPgState
{
	CustomScanState css;
	void *rs;
	SiftRsOwned *owned;
	MemoryContext cxt, tupcxt, rowcxt;
	SortSupportData *ssup;
	int nkeys;
} RankPgState;
PGDLLEXPORT void
sift_agg_scope_worker(dsm_segment *seg, shm_toc *toc)
{
	SIFT_RS_CALL(NULL, sift_rs_pwt_scope_worker(seg, toc, &_sift_eb));
}
PGDLLEXPORT void
sift_gpu_worker_main(pg_attribute_unused() Datum main_arg)
{
	sift_tgv_gpu_worker_main();
}
#define AE_PWT_CSCAN(p, rs, nm, ops, path_sym, plan_sym)                                                     \
	extern SiftStatus rs##_plan_path(void *r, void *rel, void *b, void *tl, void *cl, void *cp, void **out,  \
									 SiftErrBuf *err),                                                       \
		rs##_begin(void *n, void *es, int fl, SiftErrBuf *err),                                              \
		rs##_next(void *ss, void **sl, SiftErrBuf *err), rs##_end(void *n, SiftErrBuf *err),                 \
		rs##_rescan(void *n, SiftErrBuf *err), rs##_explain(void *n, void *anc, void *es, SiftErrBuf *err);  \
	static Plan *p##_plan(PlannerInfo *r, RelOptInfo *l, CustomPath *b, List *tl, List *cl, List *cp)        \
	{                                                                                                        \
		void *o = NULL;                                                                                      \
		SIFT_RS_CALL(NULL, rs##_plan_path(r, l, b, tl, cl, cp, &o, &_sift_eb));                              \
		return (Plan *)o;                                                                                    \
	}                                                                                                        \
	static void p##_beg(CustomScanState *n, EState *e, int f)                                                \
	{                                                                                                        \
		SIFT_RS_CALL(NULL, rs##_begin(n, e, f, &_sift_eb));                                                  \
	}                                                                                                        \
	static TupleTableSlot *p##_nxt(ScanState *ss)                                                            \
	{                                                                                                        \
		void *s = NULL;                                                                                      \
		SIFT_RS_CALL(NULL, rs##_next(ss, &s, &_sift_eb));                                                    \
		return (TupleTableSlot *)s;                                                                          \
	}                                                                                                        \
	static TupleTableSlot *p##_ex(CustomScanState *n)                                                        \
	{                                                                                                        \
		return ExecScan(&n->ss, p##_nxt, ca_recheck);                                                        \
	}                                                                                                        \
	static void p##_end(CustomScanState *n)                                                                  \
	{                                                                                                        \
		SIFT_RS_CALL(NULL, rs##_end(n, &_sift_eb));                                                          \
	}                                                                                                        \
	static void p##_res(CustomScanState *n)                                                                  \
	{                                                                                                        \
		SIFT_RS_CALL(NULL, rs##_rescan(n, &_sift_eb));                                                       \
	}                                                                                                        \
	static void p##_exp(CustomScanState *n, List *a, ExplainState *e)                                        \
	{                                                                                                        \
		SIFT_RS_CALL(NULL, rs##_explain(n, a, e, &_sift_eb));                                                \
	}                                                                                                        \
	static const CustomExecMethods p##_em = {.CustomName = nm,                                               \
											 .BeginCustomScan = p##_beg,                                     \
											 .ExecCustomScan = p##_ex,                                       \
											 .EndCustomScan = p##_end,                                       \
											 .ReScanCustomScan = p##_res,                                    \
											 .ExplainCustomScan = p##_exp};                                  \
	SIFT_CSCAN_CREATE_STATE(p##_cs, FirstWrapState, p##_em, ops)                                             \
	const CustomPathMethods path_sym = {nm, p##_plan, NULL};                                                 \
	const CustomScanMethods plan_sym = {nm, p##_cs};
AE_PWT_CSCAN(pwt_win, sift_rs_pwt_win, "Sift Window", &TTSOpsVirtual, sift_agg_window_path_methods,
			 sift_agg_window_plan_methods)
AE_PWT_CSCAN(pwt_topn, sift_rs_pwt_topn, "Sift Top-N", NULL, sift_agg_topn_path_methods,
			 sift_agg_topn_plan_methods)
static TupleTableSlot *
sip_exec(CustomScanState *n)
{
	return ExecScan(&n->ss, sift_ile_sip_next, ca_recheck);
}
static TupleTableSlot *
col_scan_exec(CustomScanState *n)
{
	return ExecScan(&n->ss, sift_col_scan_next_rs, ca_recheck);
}
static TupleTableSlot *
stream_exec(CustomScanState *n)
{
	return ExecScan(&n->ss, sift_stream_next_rs, ca_recheck);
}
static const CustomExecMethods sip_em = {.CustomName = "Sift Join Filter",
										 .BeginCustomScan = sift_ile_sip_begin,
										 .ExecCustomScan = sip_exec,
										 .EndCustomScan = sift_ile_sip_end,
										 .ReScanCustomScan = sift_ile_sip_rescan,
										 .ExplainCustomScan = sift_ile_sip_explain,
										 .EstimateDSMCustomScan = sift_ile_sip_par_estimate,
										 .InitializeDSMCustomScan = sift_ile_sip_par_init,
										 .ReInitializeDSMCustomScan = sift_ile_sip_par_reinit,
										 .InitializeWorkerCustomScan = sift_ile_sip_par_worker,
										 .ShutdownCustomScan = sift_ile_sip_par_shutdown};
static const CustomExecMethods col_scan_em = {"Sift Scan",
											  sift_col_scan_begin_rs,
											  col_scan_exec,
											  sift_col_scan_end_rs,
											  sift_col_scan_rescan_rs,
											  NULL,
											  NULL,
											  NULL,
											  NULL,
											  NULL,
											  NULL,
											  NULL,
											  sift_col_scan_explain_rs};
static const CustomExecMethods stream_em = {"Sift Streaming Aggregate",
											sift_stream_begin_rs,
											stream_exec,
											sift_stream_end_rs,
											sift_stream_rescan_rs,
											NULL,
											NULL,
											NULL,
											NULL,
											NULL,
											NULL,
											NULL,
											sift_stream_explain_rs};
static const CustomExecMethods rank_em = {.CustomName = "Sift Sort",
										  .BeginCustomScan = sift_tgv_rank_begin,
										  .ExecCustomScan = sift_tgv_rank_exec,
										  .EndCustomScan = sift_tgv_rank_end,
										  .ReScanCustomScan = sift_tgv_rank_rescan,
										  .MarkPosCustomScan = sift_tgv_rank_mark,
										  .RestrPosCustomScan = sift_tgv_rank_restore,
										  .ExplainCustomScan = sift_tgv_rank_explain};
static const CustomExecMethods two_em = {.CustomName = "Sift Two-Level Aggregate",
										 .BeginCustomScan = sift_tgv_two_begin,
										 .ExecCustomScan = sift_tgv_two_exec,
										 .EndCustomScan = sift_tgv_two_end,
										 .ReScanCustomScan = sift_tgv_two_rescan,
										 .ExplainCustomScan = sift_tgv_two_explain,
										 .ShutdownCustomScan = sift_tgv_two_shutdown};
SIFT_CSCAN_CREATE_STATE(sip_cs, FirstWrapState, sip_em, &TTSOpsVirtual)
SIFT_CSCAN_CREATE_STATE(col_scan_cs, FirstWrapState, col_scan_em, &TTSOpsVirtual)
SIFT_CSCAN_CREATE_STATE(stream_cs, FirstWrapState, stream_em, &TTSOpsMinimalTuple)
SIFT_CSCAN_CREATE_STATE(rank_cs, RankPgState, rank_em, &TTSOpsMinimalTuple)
SIFT_CSCAN_CREATE_STATE(two_cs, TwoState, two_em, NULL)
const CustomScanMethods sift_agg_sip_plan_methods = {"Sift Join Filter", sip_cs},
						sift_agg_col_scan_plan_methods = {"Sift Scan", col_scan_cs},
						sift_agg_stream_plan_methods = {"Sift Streaming Aggregate", stream_cs},
						sift_agg_rank_plan_methods = {"Sift Sort", rank_cs},
						sift_agg_two_plan_methods = {"Sift Two-Level Aggregate", two_cs};
const CustomPathMethods sift_agg_sip_path_methods = {"Sift Join Filter", sift_agg_sip_plan_path, NULL},
						sift_agg_col_scan_path_methods = {"Sift Scan", sift_col_scan_plan_path_rs, NULL},
						sift_agg_stream_path_methods = {"Sift Streaming Aggregate",
														sift_agg_stream_plan_path_rs, NULL},
						sift_agg_two_path_methods = {"Sift Two-Level Aggregate", sift_tgv_two_plan_path,
													 NULL};
SiftStatus
sift_pwt_try_call(void (*fn)(void *), void *arg, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		fn(arg);
	}
	SIFT_HOST_CATCH();
	return st;
}
#define CB_SQL_D(fn, rs)                                                                                     \
	extern SiftStatus rs(void *fc, uint64 *o, SiftErrBuf *err);                                              \
	PG_FUNCTION_INFO_V1(fn);                                                                                 \
	Datum fn(PG_FUNCTION_ARGS)                                                                               \
	{                                                                                                        \
		uint64 o = 0;                                                                                        \
		SIFT_RS_CALL(NULL, rs(fcinfo, &o, &_sift_eb));                                                       \
		PG_RETURN_DATUM((Datum)o);                                                                           \
	}
#define CB_SQL_V(fn, call, ret)                                                                              \
	PG_FUNCTION_INFO_V1(fn);                                                                                 \
	Datum fn(PG_FUNCTION_ARGS)                                                                               \
	{                                                                                                        \
		SIFT_RS_CALL(NULL, call);                                                                            \
		ret;                                                                                                 \
	}
CB_SQL_V(sift_stats, sift_rs_sql_stats_rows(fcinfo, false, &_sift_eb), return (Datum)0)
CB_SQL_V(sift_stats_read, sift_rs_sql_stats_rows(fcinfo, PG_GETARG_BOOL(0), &_sift_eb), return (Datum)0)
CB_SQL_V(sift_stats_reset, sift_rs_sql_stats_reset(&_sift_eb), PG_RETURN_VOID())
CB_SQL_V(sift_col_rollup_misses, sift_rs_sql_col_rollup_misses(fcinfo, &_sift_eb), return (Datum)0)
CB_SQL_V(sift_suggest_indexes, sift_rs_sql_suggest_indexes(fcinfo, &_sift_eb), PG_RETURN_NULL())
PG_FUNCTION_INFO_V1(sift_approx_combine);
Datum
sift_approx_combine(PG_FUNCTION_ARGS)
{
	uint64 o = 0;
	bool nl = false;
	SIFT_RS_CALL(NULL, sift_rs_sql_approx_combine(fcinfo, &o, &nl, &_sift_eb));
	return nl ? (fcinfo->isnull = true, (Datum)0) : (Datum)o;
}
PG_FUNCTION_INFO_V1(sift_approx_final);
Datum
sift_approx_final(PG_FUNCTION_ARGS)
{
	int64 o = 0;
	SIFT_RS_CALL(NULL, sift_rs_sql_approx_final(fcinfo, &o, &_sift_eb));
	PG_RETURN_INT64(o);
}
CB_SQL_D(sift_approx_trans, sift_rs_sql_approx_trans)
CB_SQL_D(sift_approx_serial, sift_rs_sql_approx_serial)
	CB_SQL_D(sift_approx_deserial, sift_rs_sql_approx_deserial)

		extern SiftStatus sift_ca_quals(void **arg0, void **arg1, void **arg2, void **arg3, void **arg4,
										void **arg5, void **arg6, bool input_b0, SiftErrBuf *err);
SiftStatus
sift_ca_quals(void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, void **arg5, void **arg6,
			  bool input_b0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggSpec *spec = (SiftAggSpec *)(*arg0);
		PlanState *ps = (PlanState *)(*arg1);
		MemoryContext cx = (*arg2) ? (MemoryContext)(*arg2) : ps->state->es_query_cxt,
					  old = MemoryContextSwitchTo(cx);
		List *unc = sift_agg_bq_uncast(spec->vqual);
		((*arg0) = NULL, (*arg1) = NULL, (*arg2) = NULL,
		 (*arg3) = sift_agg_pgqual_prepare(cx, ps, spec->vqual, spec->vqual_ordered),
		 (*arg4) = sift_agg_pgqual_prepare(cx, ps, unc, spec->vqual_ordered),
		 (*arg5) = input_b0 && spec->ext ? ExecInitQual(spec->ext->heap_where, ps) : NULL, (*arg6) = cx);
		list_free(unc);
		MemoryContextSwitchTo(old);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_expression(const SiftAggSpec *arg0, void *arg1, PlanState *arg2, void **arg3,
									 int32 index0, SiftErrBuf *err);
SiftStatus
sift_ca_expression(const SiftAggSpec *arg0, void *arg1, PlanState *arg2, void **arg3, int32 index0,
				   SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggPgItem it;
		SiftAggPgIn pin[SIFT_AGG_MAX_COLS];
		sift_agg_pgexpr_item_at((const SiftAggSpec *)arg0, index0, &it);
		for (int c = 0; c < it.nin; c++)
			pin[c] = (SiftAggPgIn){.typid = it.col[c].typid, .scale = it.col[c].scale};
		((SiftAggPgExpr *)((*arg3) = sift_agg_pgexpr_open((MemoryContext)arg1, (PlanState *)arg2, it.expr,
														  it.nin, pin)))
			->restype = it.restype;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_eval(bool *flag0, const SiftAggSpec *arg0, PlanState *arg1, const SiftAggExt *arg2,
							   Expr *arg3, void **arg4, int32 index0, SiftErrBuf *err);
SiftStatus
sift_ca_eval(bool *flag0, const SiftAggSpec *arg0, PlanState *arg1, const SiftAggExt *arg2, Expr *arg3,
			 void **arg4, int32 index0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		index0 == 0
			? (void)((*arg4) = (*flag0)
								   ? (void *)CreateExprContext(((const SiftAggSpec *)arg0)->exec->ps->state)
								   : (void *)sift_agg_key_expr_new((MemoryContext)arg0, (PlanState *)arg1,
																   (const SiftAggExt *)arg2, (Expr *)arg3))
			: (void)((*flag0) = ((const Aggref *)arg0)->aggkind == AGGKIND_ORDERED_SET &&
								((const Aggref *)arg0)->aggdistinct == NIL &&
								sift_agg_osa_eligible((const Aggref *)arg0));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_gen_info(bool *flag0, bool flag1, void **arg0, void **arg1, void **arg2,
								   void **arg3, int32 *index0, int32 *index1, uint32 *oid0, uint32 *oid1,
								   uint32 *oid2, uint32 *oid3, uint32 *oid4, uint32 *oid5, void *input_p0);
SiftStatus
sift_ca_gen_info(bool *flag0, bool flag1, void **arg0, void **arg1, void **arg2, void **arg3, int32 *index0,
				 int32 *index1, uint32 *oid0, uint32 *oid1, uint32 *oid2, uint32 *oid3, uint32 *oid4,
				 uint32 *oid5, void *input_p0)
{
	AggGenAgg *ga = flag1			 ? NULL
					: (*index0) == 0 ? ((AggGen *)(*arg0))->agg[(*index1)]
									 : (AggGenAgg *)(*arg0);
	flag1 ? (void)(((*arg0) = NULL, (*arg1) = ((AggGen *)input_p0)->cx, (*arg2) = ((AggGen *)input_p0)->tmp,
					(*arg3) =
						((AggGen *)input_p0)->tmp ? ((AggGen *)input_p0)->tmp->ecxt_per_tuple_memory : NULL))
	: (*index0) == 0
		? (void)(((*arg0) = NULL, (*arg1) = ga, (*index0) = 0,
				  (*index1) = ga->hll_vec ? ga->col[ga->arg[0].col].vec : 0, (*flag0) = ga->hll_vec))
	: (*index0) == 1
		? (void)(((*arg0) = NULL, (*arg1) = ga->mode, (*arg2) = ga->held, (*oid0) = 0,
				  (*oid1) = ga->ref ? ga->ref->aggfnoid : 0, (*oid2) = ga->nargs > 0 ? ga->arg[0].typid : 0,
				  (*oid3) = ga->ref ? ga->ref->inputcollid : 0,
				  (*oid4) = ga->ref && ga->ref->aggorder
								? ((SortGroupClause *)linitial(ga->ref->aggorder))->sortop
								: 0,
				  (*oid5) = ga->nsid, (*index0) = 0, (*index1) = ga->nargs,
				  (*flag0) = ga->nargs > 0 && ga->arg[0].varies))
	: (*index0) == 2 ? (void)(ga->mode = (struct AggMode *)(*arg1))
	: (*index0) == 3 ? (void)(ga->held = (struct AggOsaHeld *)(*arg1))
					 : (void)(ga->nsid = (*oid5));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_weighted(const Datum *values, const bool *nulls, int64 num0, AggGenAgg *arg0,
								   uint32 oid1, SiftErrBuf *err);
SiftStatus
sift_ca_weighted(const Datum *values, const bool *nulls, int64 num0, AggGenAgg *arg0, uint32 oid1,
				 SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		agg_gen_sort_put_weighted(((AggGenAgg *)arg0)->sort, oid1, (const Datum *)values, (const bool *)nulls,
								  num0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_keep(AggGen *arg0, AggGenAgg *arg1, AggAcc *arg2, uint64 value0, SiftErrBuf *err);
SiftStatus
sift_ca_keep(AggGen *arg0, AggGenAgg *arg1, AggAcc *arg2, uint64 value0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		agg_gen_keep_result((AggGen *)arg0, (AggGenAgg *)arg1, (AggAcc *)arg2, (Datum)value0, false);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_each(AggGenAgg *arg0, void *arg1, SiftErrBuf *err);
SiftStatus
sift_ca_each(AggGenAgg *arg0, void *arg1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		agg_gen_sort_each(((AggGenAgg *)arg0)->sort, sift_ca_osa_hold_pair, arg1);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_paths(void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, void **arg5,
								void **arg6, void **arg7, int32 *index0);
SiftStatus
sift_ca_paths(void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, void **arg5, void **arg6,
			  void **arg7, int32 *index0)
{
	PlannerInfo *r = (PlannerInfo *)(*arg0);
	RelOptInfo *in = (RelOptInfo *)(*arg4);
	((*arg0) = NULL, (*arg1) = r->parse, (*arg2) = in->cheapest_total_path,
	 (*arg3) = in->consider_parallel && in->partial_pathlist ? linitial(in->partial_pathlist) : NULL,
	 (*arg4) = NULL, (*arg5) = sift_agg_rows_store_path(r, in), (*arg6) = r->parse->limitCount,
	 (*arg7) = r->parse->limitOffset, (*index0) = r->simple_rel_array_size);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_ownership(bool *flag0, bool *flag1, PlannerInfo *arg0, int32 index0, int32 input_s0,
									SiftErrBuf *err);
SiftStatus
sift_ca_ownership(bool *flag0, bool *flag1, PlannerInfo *arg0, int32 index0, int32 input_s0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		PlannerInfo *r = (PlannerInfo *)arg0;
		const RelOptInfo *rel = r->simple_rel_array[index0];
		AggPlan p = {0};
		bool ok = rel && (rel->reloptkind == RELOPT_BASEREL || rel->reloptkind == RELOPT_OTHER_MEMBER_REL) &&
				  planner_rt_fetch(index0, r)->rtekind == RTE_RELATION,
			 owned = false;
		if (ok)
			foreach_ptr (IndexOptInfo, ix, rel->indexlist)
				owned |= sift_agg_index_owned(ix);
		((*flag0) = ok,
		 (*flag1) = ok && (owned || sift_agg_plan_table(&p, planner_rt_fetch(input_s0, r)->relid)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_path_target(bool *flag0, bool *flag1, double *cost0, double *cost1, int64 *num0,
									  void **arg0, void **arg1, void **arg2, int32 *index0, int32 *index1,
									  void *input_p3, void *input_p4, SiftErrBuf *err);
SiftStatus
sift_ca_path_target(bool *flag0, bool *flag1, double *cost0, double *cost1, int64 *num0, void **arg0,
					void **arg1, void **arg2, int32 *index0, int32 *index1, void *input_p3, void *input_p4,
					SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		const Path *ch = (const Path *)(*arg0);
		((*arg0) = NULL, (*arg1) = ch ? ch->pathtarget : NULL, (*arg2) = ch ? ch->pathtarget->exprs : NIL,
		 (*num0) = input_p3 ? sift_agg_topn_bound((Node *)input_p3, (Node *)input_p4) : 0,
		 (*index0) = ch ? ch->pathtarget->width : 0, (*index1) = ch ? ch->parallel_workers : 0,
		 (*cost0) = ch ? ch->rows : 0, (*cost1) = ch ? ch->total_cost : 0,
		 (*flag0) = ch && !ch->param_info && !contain_volatile_functions((Node *)ch->pathtarget->exprs),
		 (*flag1) = ch && ch->parallel_safe);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_first_path(bool flag0, bool flag1, double cost0, double cost1, PlannerInfo *arg0,
									 RelOptInfo *arg1, Path *arg2, void **arg3, void *arg4, int32 index1,
									 SiftErrBuf *err);
SiftStatus
sift_ca_first_path(bool flag0, bool flag1, double cost0, double cost1, PlannerInfo *arg0, RelOptInfo *arg1,
				   Path *arg2, void **arg3, void *arg4, int32 index1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		CustomPath *cp = (CustomPath *)sift_agg_make_path(
			(RelOptInfo *)arg1, &sift_agg_first_path_methods, cost0, cost0, cost1,
			((PlannerInfo *)arg0)->sort_pathkeys, list_make2(arg4, makeInteger(index1)), list_make1(arg2));
		cp->path.pathtarget = ((Path *)arg2)->pathtarget,
		cp->path.parallel_safe = ((Path *)arg2)->parallel_safe,
		cp->path.parallel_workers = flag0 ? ((Path *)arg2)->parallel_workers : 0;
		sift_path_copy_disabled(&cp->path, (const Path *)arg2);
		flag1 ? (sift_agg_force_price(&cp->path), add_path((RelOptInfo *)arg1, &cp->path)) : (void)0;
		(*arg3) = cp;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_first_plan(CustomPath *arg0, List *arg1, List *arg2, void **arg3, SiftErrBuf *err);
SiftStatus
sift_ca_first_plan(CustomPath *arg0, List *arg1, List *arg2, void **arg3, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		CustomScan *cs = makeNode(CustomScan);
		cs->scan.plan.targetlist = (List *)arg1, cs->flags = ((CustomPath *)arg0)->flags,
		cs->custom_plans = (List *)arg2,
		cs->custom_scan_tlist = copyObject(((Plan *)linitial((List *)arg2))->targetlist),
		cs->custom_private = ((CustomPath *)arg0)->custom_private, cs->methods = &sift_agg_first_plan_methods,
		(*arg3) = &cs->scan.plan;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_sortref(bool *flag0, int32 *index0, int32 *index1, uint32 *oid0, uint32 *oid1,
								  uint32 *oid2, uint32 *oid3, uint32 *oid4, void *input_p0, void *input_p1,
								  void *input_p2, int32 input_s0);
SiftStatus
sift_ca_sortref(bool *flag0, int32 *index0, int32 *index1, uint32 *oid0, uint32 *oid1, uint32 *oid2,
				uint32 *oid3, uint32 *oid4, void *input_p0, void *input_p1, void *input_p2, int32 input_s0)
{
	(void)(((*oid0) = 0,
			(*oid1) = input_p0 ? get_pathtarget_sortgroupref((PathTarget *)input_p0, input_s0) : 0,
			(*oid2) = input_p1 ? ((const SortGroupClause *)input_p1)->tleSortGroupRef : 0,
			(*oid3) = input_p1 ? ((const SortGroupClause *)input_p1)->eqop : 0,
			(*oid4) = input_p1 ? ((const SortGroupClause *)input_p1)->sortop : 0, (*index0) = 0,
			(*index1) = input_p2 ? intVal(input_p2) : 0,
			(*flag0) = input_p1 && ((const SortGroupClause *)input_p1)->nulls_first));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_gather(bool flag0, double *cost0, PlannerInfo *arg0, RelOptInfo *arg1, Path *arg2,
								 void **arg3, SiftErrBuf *err);
SiftStatus
sift_ca_gather(bool flag0, double *cost0, PlannerInfo *arg0, RelOptInfo *arg1, Path *arg2, void **arg3,
			   SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		(void)((*arg3) = create_gather_path((PlannerInfo *)arg0, (RelOptInfo *)arg1, (Path *)arg2,
											((Path *)arg2)->pathtarget, NULL, flag0 ? &(*cost0) : NULL));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_slot(void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, void **arg5,
							   void **arg6, void *input_p1, void *input_p2, void *input_p3);
SiftStatus
sift_ca_slot(void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, void **arg5, void **arg6,
			 void *input_p1, void *input_p2, void *input_p3)
{
	(void)(((*arg0) = NULL, (*arg1) = NULL, (*arg2) = NULL, (*arg3) = NULL,
			(*arg4) = ((EState *)input_p1)->es_query_cxt,
			(*arg5) = ((TupleTableSlot *)input_p2)->tts_tupleDescriptor,
			(*arg6) = ((ExprContext *)input_p3)->ecxt_per_tuple_memory));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_scan(bool flag0, ScanState *arg0, void **arg1, int32 index0, SiftErrBuf *err);
SiftStatus
sift_ca_scan(bool flag0, ScanState *arg0, void **arg1, int32 index0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		(void)((*arg1) = index0 == 0
							 ? (void *)MakeSingleTupleTableSlot((TupleDesc)arg0, &TTSOpsMinimalTuple)
							 : (void *)ExecScan((ScanState *)arg0,
												flag0 ? sift_ca_first_next : sift_ca_agg_next, ca_recheck));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_rescan(bool *flag0, int64 num0, CustomScanState *arg0, void *arg1,
								 const SiftAggFirstKeys *arg2, void **arg3, int32 index0, uint64 value0,
								 SiftErrBuf *err);
SiftStatus
sift_ca_rescan(bool *flag0, int64 num0, CustomScanState *arg0, void *arg1, const SiftAggFirstKeys *arg2,
			   void **arg3, int32 index0, uint64 value0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		(*flag0) =
			index0 == 0
				? (sift_cscan_rescan((CustomScanState *)arg0), true)
				: (((*arg3) = sift_bsort_begin_tuple(
						(MemoryContext)arg0, (TupleDesc)arg1, ((const SiftAggFirstKeys *)arg2)->nsort,
						(AttrNumber *)((const SiftAggFirstKeys *)arg2)->sort_att,
						(Oid *)((const SiftAggFirstKeys *)arg2)->sort_op,
						(Oid *)((const SiftAggFirstKeys *)arg2)->sort_coll,
						(bool *)((const SiftAggFirstKeys *)arg2)->sort_nulls_first, value0, num0, false)),
				   true);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_fold(SiftAggGroup *arg0, AggAcc *arg1, void *arg2, const uint64 *arg3, int32 index0,
							   uint32 oid1, SiftErrBuf *err);
SiftStatus
sift_ca_fold(SiftAggGroup *arg0, AggAcc *arg1, void *arg2, const uint64 *arg3, int32 index0, uint32 oid1,
			 SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggGroup *g = (SiftAggGroup *)arg0;
		uint32 r;
		AGG_FOR_EACH_ROW((const uint64 *)arg3, (uint16)oid1, r)
		agg_gen_fold(g->gen, index0, (AggAcc *)arg1, (SiftVec *const *)arg2, (uint16)r);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_overflow(bool flag0, bool *flag1, bool flag2, SiftAggGroup *arg0, AggSet *arg1,
								   void *arg2, SiftErrBuf *err);
SiftStatus
sift_ca_overflow(bool flag0, bool *flag1, bool flag2, SiftAggGroup *arg0, AggSet *arg1, void *arg2,
				 SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggGroup *g = (SiftAggGroup *)arg0;
		AggSet *set = (AggSet *)arg1;
		GroupAccFn fn = flag0 ? group_raise_overflow : group_acc_may_overflow;
		(*flag1) = flag2		  ? group_bulk_any(g, fn)
				   : set->nk == 0 ? (set->plain_row && fn(g, set->mask, set->plain))
				   : set->cmp
					   ? group_compact_any(g, set, fn)
					   : group_ht_any(g, set->mask, (const SiftSaltedHT *)(arg2 ? arg2 : &set->ht), fn);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_shape(SiftAggGroup *arg0, AggSet *arg1, SiftErrBuf *err);
SiftStatus
sift_ca_shape(SiftAggGroup *arg0, AggSet *arg1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggGroup *g = (SiftAggGroup *)arg0;
		AggSet *set = (AggSet *)arg1;
		set->shape = (SiftRadixShape){.wide_key = set->wide,
									  .inline_ext = g->spec->naggs <= 1,
									  .ext_stride = g->stride,
									  .ext_dist_off = g->dist_off,
									  .ctx = g,
									  .init = ca_shape_init,
									  .merge = sift_ca_shape_merge},
		set->nk == 0 ? (void)(set->plain = palloc0(Max(g->spec->naggs, 1) * sizeof(AggAcc)))
					 : sift_rec_table_init(&set->ht, 64, &set->shape);
	}
	SIFT_HOST_CATCH();
	return status;
}
