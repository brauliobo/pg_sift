/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
/* check-memory: allow-allocs statement-scoped leaf primitives only */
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
#include "agg/ext.h"
#include "agg/par/ffi.h"
#include "agg/expr/pg.h"
#include "agg/accumulator.h"
#include "agg/gen/gen.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#include "col/ffi.h"
#include "core/ffi.h"
#include "col/hll.h"
#include "core/runtime.h"
#include "core/pg.h"
#include "core/store/ops.h"
#include "postgres/pg_exec_group.h"
#include "postgres/ffi.h"
#include "postgres/callbacks/exec.h"
extern const struct {
	SiftAggText * (*exec_text_begin)(const SiftAggState *st);
	void (*exec_text_end)(SiftAggText *text);
	void (*exec_star_finish)(SiftAggState *st);
	bool (*exec_agg_path_avgs_ok)(SiftAggState *st, Snapshot snap);
	void (*exec_agg_scan)(SiftAggState *st, Snapshot snap);
	bool (*exec_next_part)(SiftAggState *st);
	void (*exec_agg_enter_sources)(SiftAggState *st, EState *estate);
} sift_fn_tbl_10_exec;
#define exec_text_begin (sift_fn_tbl_10_exec.exec_text_begin)
#define exec_text_end (sift_fn_tbl_10_exec.exec_text_end)
#define exec_star_finish (sift_fn_tbl_10_exec.exec_star_finish)
#define exec_agg_path_avgs_ok (sift_fn_tbl_10_exec.exec_agg_path_avgs_ok)
#define exec_agg_scan (sift_fn_tbl_10_exec.exec_agg_scan)
#define exec_next_part (sift_fn_tbl_10_exec.exec_next_part)
#define exec_agg_enter_sources (sift_fn_tbl_10_exec.exec_agg_enter_sources)
static inline bool sift_agg_spec_rows_fetch(const SiftAggSpec *s)
{
	for (int i = 0; i < s->nout; i++)
		if (s->out[i].from == SAGG_OUT_HEAP)
			return true;
	return false;
}
static inline bool sift_agg_spec_rows_dim_fetch(const SiftAggSpec *s)
{
	for (int i = 0; i < s->nout; i++)
		if (s->out[i].from == SAGG_OUT_DIM_HEAP)
			return true;
	return false;
}
static inline void sift_agg_budget_init(SiftAggBudget *b, uint64 total) {
	memset(b, 0, sizeof(*b));
	b->total = total;
}
static int probed_dim_init_depth = 0;
#define sift_ca_agg_batch_next ((bool (*)(void *c, SiftPipeBatch *o)) sift_vtbl_agg_plan_host_pg[329])
#define sift_ca_agg_group_next ((bool (*)(void *a, TupleTableSlot *s)) sift_vtbl_agg_plan_host_pg[330])
SiftStatus sift_ca_state(bool *flag0, void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, void **arg5, void **arg6) {
	SiftAggState *st = (SiftAggState *)(*arg0);
	ExprContext *ecx = st->css.ss.ps.ps_ExprContext;
	((*arg0) = NULL, (*arg1) = st->css.ss.ps.plan, (*arg2) = st->css.ss.ps.state,
	 (*arg3) = st->css.ss.ss_ScanTupleSlot, (*arg4) = ecx, (*arg5) = st->css.custom_ps,
	 (*arg6) = st->css.ss.ps.qual, (*flag0) = probed_dim_init_depth == 0);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_init(SiftAggState *arg0, EState *arg1, void **arg2, void **arg3, int32 index0, uint64 value0, uint64 value1, uint64 value2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		SIFT_TEST_GATE(sift_test_par_gate && IsParallelWorker(), 10);
		st->eflags = index0, sift_agg_budget_init(&st->budget, value0), st->exec_budget = &st->budget,
		st->dict_shared0[0] = (int64)value1, st->dict_shared0[1] = (int64)value2,
		(*arg2) = st->spec = sift_agg_spec_unpack(((const CustomScan *)st->css.ss.ps.plan)->custom_private, ((EState *)arg1)->es_param_list_info),
		(*arg3) = st->skip = ExecInitExpr((Expr *)st->spec->skip, &st->css.ss.ps),
		sift_agg_part_prune_exec(st->spec, &st->css.ss.ps, index0);
	); }
SiftStatus sift_ca_source(bool flag0, SiftAggState *arg0, int32 index0, uint32 oid1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		SiftAggScanSrc *src = &st->sources[index0];
		src->index = flag0 ? NULL : index_open(oid1, AccessShareLock),
		src->heap = table_open(flag0 ? oid1 : src->index->rd_index->indrelid, AccessShareLock),
		src->ops = flag0 ? sift_store_ops_require(oid1, true) : sift_store_ops_for_oid(oid1, false);
		if (!src->ops) {
			sift_quarantine_net(src->index, sift_meta_peek_format(src->index).flags);
			ereport(ERROR,
					(errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
					 errmsg("sift index \"%s\" left service after the statement was planned; the statement must be planned again", RelationGetRelationName(src->index)),
					 errhint("Run the statement again: it is planned without the index.")));
		}
	); }
SiftStatus sift_ca_child(bool flag0, EState *arg1, Plan *arg2, void **arg3, int32 index0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Plan *pl = (Plan *)arg2;
		if (flag0 && !pl->parallel_aware) {
			probed_dim_init_depth++;
			PG_TRY();
			{
				(*arg3) = ExecInitNode(pl, (EState *)arg1, index0);
			}
			PG_FINALLY();
			{
				probed_dim_init_depth--;
			}
			PG_END_TRY();
		} else
			(*arg3) = ExecInitNode(pl, (EState *)arg1, index0);
	); }
SiftStatus sift_ca_runtime(bool flag0, bool flag1, bool *flag2, bool flag3, SiftAggState *arg0, EState *arg1, int32 index0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		ExprContext *ecx = st->css.ss.ps.ps_ExprContext;
		SiftAggScanSrc *src = &st->sources[index0];
		if (flag1) {
			ExecIndexEvalRuntimeKeys(ecx, src->rtkeys, src->nrt);
			for (int i = 0; i < src->nrt; i++) {
				ScanKey sk = src->rtkeys[i].scan_key;
				int16 tl;
				bool bv;
				if (!(sk->sk_flags & SK_ISNULL))
					get_typlenbyval(exprType((Node *)src->rtkeys[i].key_expr->expr), &tl, &bv),
						sk->sk_argument = bv ? sk->sk_argument : datumCopy(sk->sk_argument, false, tl);
			}
		} else {
			flag0	? (src->spec = sift_agg_spec_of_source(st->spec, index0),
					   (*flag2) = sift_agg_qual_specialize_optional(unconstify(SiftAggSpec *, src->spec), src->index, src->spec == st->spec),
					   src->index ? (sift_agg_qual_scankeys(&st->css.ss.ps, src->spec->jsonqual, src->index,
															src->spec->indexqual, 0, &src->keys, &src->nkeys,
															&src->rtkeys, &src->nrt),
									 (void)(src->router = sift_agg_scope_router(src->spec)))
					   : src->ops->zone ? (void)(src->quals = src->ops->zone->compile_quals(
													 src->heap, src->spec->indexqual, src->spec->jsonqual,
													 ((EState *)arg1)->es_query_cxt))
										: (void)0)
			: flag3 ? (void)(src->router = sift_agg_scope_router(src->spec))
			: (!src->index && src->ops->zone) ? src->ops->zone->bind_quals(src->heap, src->quals, ecx)
											  : (void)0;
		}
	); }
SiftStatus sift_ca_scan_rows(SiftAggState *arg0, EState *arg1, SiftAggStarRun *arg2, int32 index0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		SiftAggScanSrc *src = &st->sources[index0];
		SiftAggText *tx = exec_text_begin(st);
		ScanKey ks = src->keys;
		int nk = (src->spec->ext && src->spec->ext->unnest) ? 0 : src->nkeys;
		ks = arg2 && src->index ? sift_agg_star_scan_keys((SiftAggStarRun *)arg2, src->index, ks, nk,
														  src->ops->zone->in_keys_max, &nk)
								: ks;
		src->ops->order->scan_rows(src->spec, st->rows, st->group, (SiftAggStarRun *)arg2, src->heap,
								   src->index, ks, nk, src->quals, ((EState *)arg1)->es_snapshot, src->router,
								   &st->stats, tx ? sift_agg_text_chunk : NULL, tx, &src->keep);
		exec_text_end(tx);
	); }
SiftStatus sift_ca_scan_arms(SiftAggState *arg0, EState *arg1, SiftAggFuseCohort *arg2, SiftAggScanArm *arg3, int32 index0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		SiftAggScanSrc *src = &st->sources[index0];
		int nk;
		ScanKey ks = sift_agg_fuse_prep_pass(
			(SiftAggFuseCohort *)arg2, (SiftAggScanArm *)arg3, &st->css.ss.ps,
			st->spec->nparts > 0 ? ((EState *)arg1)->es_query_cxt : st->rcx, src, st->spec->nparts > 0, &nk);
		src->ops->zone->scan_arms((SiftAggFuseCohort *)arg2, (SiftAggScanArm *)arg3, src->heap, src->index,
								  ks, nk, ((EState *)arg1)->es_snapshot);
	); }
SiftStatus sift_ca_fetch(bool flag0, SiftAggState *arg0, int32 index0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		SiftAggScanSrc *src = &st->sources[index0];
		(src->fetch = flag0 ? (src->fetch ? table_index_fetch_end(src->fetch) : (void)0,
							   src->fetch_slot ? ExecDropSingleTupleTableSlot(src->fetch_slot) : (void)0,
							   (IndexFetchTableData *)NULL)
							: sift_table_index_fetch_begin(src->heap),
		 (void)(src->fetch_slot = flag0 ? NULL : table_slot_create(src->heap, NULL)));
	); }
SiftStatus sift_ca_close(SiftAggState *arg0, int32 index0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		SiftAggScanSrc *src = &st->sources[index0];
		(src->keep.state ? src->ops->order->rows_end(&src->keep) : (void)0,
		 src->heap ? table_close(src->heap, AccessShareLock) : (void)0,
		 src->index ? index_close(src->index, AccessShareLock) : (void)0);
	); }
SiftStatus sift_ca_unnest(SiftAggState *arg0, EState *arg1, SiftAggFuseCohort *arg2, SiftAggScanArm *arg3, bool *arg4, int32 index0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		SiftAggScanSrc *src = &st->sources[index0];
		src->ops->jsonb->unnest_arms((SiftAggFuseCohort *)arg2, (SiftAggScanArm *)arg3, src->heap, src->index,
									 ((EState *)arg1)->es_snapshot, (bool *)arg4);
	); }
SiftStatus sift_ca_exact(bool *flag0, SiftAggState *arg0, const Bitmapset *arg1, int32 index0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		SiftAggScanSrc *src = &st->sources[index0];
		(void)((*flag0) = src->ops->jsonb->paths_exact(src->index ? src->index : src->heap, !src->index,
													   (const Bitmapset *)arg1));
	); }
SiftStatus sift_ca_enter(bool flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(flag0 ? exec_agg_use_postgres(st) : exec_agg_enter_sources(st, (EState *)arg1));
	); }
SiftStatus sift_ca_route(bool flag0, SiftAggState *arg0, EState *arg1, int32 index1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(flag0 ? sift_agg_scope_route_begin(st->spec, &st->css.ss.ps, index1)
			   : sift_agg_marker_begin(st->spec, (EState *)arg1, index1));
	); }
SiftStatus sift_ca_star(bool flag0, SiftAggState *arg0, EState *arg1, PlanState **arg2, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(void)(st->star = sift_agg_star_begin(
				   st->spec->ext, (PlanState **)arg2, &st->css,
				   flag0 ? (SiftAggFirstRow *)memcpy(
							   palloc0(sizeof(SiftAggFirstRow)),
							   &(SiftAggFirstRow){.ps = &st->css.ss.ps, .heap = st->sources[0].heap},
							   sizeof(SiftAggFirstRow))
						 : NULL,
				   ((EState *)arg1)->es_query_cxt),
			   st->nsources == 1
				   ? sift_agg_star_fact(st->star, st->spec,
										&(SiftAggFoundFact){st->sources[0].ops, st->sources[0].heap,
															st->sources[0].index,
															((EState *)arg1)->es_snapshot},
										&st->sources[0])
				   : (void)0);
	); }
SiftStatus sift_ca_batch(bool flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		ExprContext *ecx = st->css.ss.ps.ps_ExprContext;
		(flag0 ? (void)(st->par = sift_agg_par_node_begin(
							st->spec, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, st->sources,
							st->nsources, st->star, ((EState *)arg1)->es_snapshot,
							((EState *)arg1)->es_query_cxt, ecx->ecxt_per_tuple_memory))
			   : (void)0,
		 sift_batch_register((EState *)arg1, &st->css.ss.ps, "SiftAgg", sift_ca_agg_batch_next, NULL, st));
	); }
SiftStatus sift_ca_allowed(bool *flag0, SiftAggState *arg0, uint32 *oid1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(void)((*flag0) = sift_agg_fuse_arm_ok(st->spec, st->sources, st->nsources, &st->css.ss.ps,
											   st->eflags, (uint8 *)&(*oid1)));
	); }
SiftStatus sift_ca_describe(SiftAggState *arg0, EState *arg1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(sift_agg_fuse_describe(&st->arm, st->sources[0].index ? st->sources[0].index : st->sources[0].heap,
								!st->sources[0].index, st->sources[0].spec),
		 sift_agg_fuse_arm_add((EState *)arg1, &st->arm));
	); }
SiftStatus sift_ca_retain(bool *flag0, bool flag1, SiftAggState *arg0, SiftAggFuseCohort *arg1, Bitmapset *arg2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(void)((*flag0) = flag1 ? sift_agg_fuse_keep((SiftAggFuseCohort *)arg1, (Bitmapset *)arg2)
								: exec_agg_path_avgs_ok(st, ((EState *)arg1)->es_snapshot));
	); }
SiftStatus sift_ca_lead(SiftAggState *arg0, EState *arg1, void **arg2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(void)((*arg2) = sift_agg_fuse_lead((EState *)arg1, &st->arm, false, st->explain_only));
	); }
SiftStatus sift_ca_bounds(int64 *num0, SiftAggState *arg0, uint32 *oid1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		ExprContext *ecx = st->css.ss.ps.ps_ExprContext;
		(void)((*oid1) = st->spec->topk_count ? sift_agg_rows_given_k(st->spec->topk_count, ecx) : 0,
			   (*num0) = st->spec->rows ? sift_agg_offset_value(st->skip, ecx) : 0);
	); }
SiftStatus sift_ca_rows(bool flag0, bool flag1, SiftAggState *arg0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(flag0	 ? (void)(st->group = sift_agg_rows_totals_new(st->gcx, st->spec))
		 : flag1 ? sift_agg_par_node_rows(st->par, st->rows, &st->stats)
				 : (void)(st->rows = sift_agg_rows_new(st->gcx, st->spec)));
	); }
SiftStatus sift_ca_row_batch(SiftAggState *arg0, EState *arg1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(void)(st->row_batch = sift_agg_row_batch_new(
				   st->gcx, st->spec, ((CustomScan *)st->css.ss.ps.plan)->custom_scan_tlist, (EState *)arg1));
	); }
SiftStatus sift_ca_star_open(SiftAggState *arg0, int32 *index1, uint32 oid1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(void)((*index1) = (int32)sift_agg_star_open(st->star, oid1, 1));
	); }
SiftStatus sift_ca_bind_star(bool flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(flag0 ? sift_agg_scope_route_bind_star(st->spec, st->sources, st->nsources, st->star,
												((EState *)arg1)->es_snapshot, ((EState *)arg1)->es_query_cxt)
			   : sift_agg_scope_route_clear_star(st->spec, st->sources, st->nsources));
	); }
SiftStatus sift_ca_finish(bool flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(flag0 ? exec_star_finish(st) : exec_agg_scan(st, ((EState *)arg1)->es_snapshot));
	); }
SiftStatus sift_ca_topk(bool flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		ExprContext *ecx = st->css.ss.ps.ps_ExprContext;
		(flag0 ? (st->topk = sift_agg_topk_run_new(st->gcx, st->spec,
												   st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor),
				  sift_agg_topk_run_groups(st->topk, st->group, st->css.ss.ps.qual, ecx,
										   st->css.ss.ss_ScanTupleSlot))
			   : (void)(st->sweep = sift_agg_order_sweep(st->spec, st->sources, st->nsources,
														 ((EState *)arg1)->es_snapshot, &st->stats,
														 st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor)));
	); }
SiftStatus sift_ca_estimate(SiftAggState *arg0, ParallelContext *arg1, uint64 *value0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(void)((*value0) = (uint64)sift_agg_par_node_estimate(st->par, (ParallelContext *)arg1));
	); }
SiftStatus sift_ca_next(bool *flag0, bool flag1, bool flag2, SiftAggState *arg0, TupleTableSlot *arg1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(void)((*flag0) = flag1 ? sift_agg_par_node_next(st->par, ((TupleTableSlot *)arg1)->tts_values,
														 ((TupleTableSlot *)arg1)->tts_isnull)
						  : flag2
							  ? exec_next_part(st)
							  : sift_agg_row_batch_next(
									st->row_batch, st->rows, st->spec, st->sources, st->totals,
									st->totals_null, ((CustomScan *)st->css.ss.ps.plan)->custom_scan_tlist,
									st->css.ss.ps.state->es_snapshot, &st->stats, (TupleTableSlot *)arg1));
	); }
SiftStatus sift_ca_order(bool *flag0, bool flag1, bool flag2, SiftAggState *arg0, TupleTableSlot *arg1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(void)((*flag0) = flag1	  ? (st->order = sift_agg_order_run(st->gcx, st->spec, (TupleTableSlot *)arg1,
																	st->sweep, sift_ca_agg_group_next, st),
									 true)
						  : flag2 ? sift_agg_topk_run_next(st->topk, ((TupleTableSlot *)arg1)->tts_values,
														   ((TupleTableSlot *)arg1)->tts_isnull)
								  : sift_agg_order_next(st->order, (TupleTableSlot *)arg1));
	); }
SiftStatus sift_ca_fallback(SiftAggState *arg0, void **arg2, void **arg3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(void)((*arg2) = ((*arg3) = ExecProcNode(st->fallback)) && !TupIsNull((TupleTableSlot *)(*arg3))
							 ? ExecCopySlot(st->css.ss.ps.ps_ProjInfo
												? st->css.ss.ps.ps_ProjInfo->pi_state.resultslot
												: st->css.ss.ss_ScanTupleSlot,
											(TupleTableSlot *)(*arg3))
							 : NULL);
	); }
SiftStatus sift_ca_rescan_node(bool flag0, bool flag1, bool flag2, SiftAggState *arg0, PlanState *arg1, void **arg2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(flag0	 ? sift_agg_rescan_child(&st->css.ss.ps, st->pg_fallback)
		 : flag1 ? ExecEndNode((PlanState *)arg1)
		 : flag2 ? (void)((*arg2) = ExecProcNode((PlanState *)arg1))
				 : sift_pipe_batch_append_slot((SiftPipeBatch *)arg1, (TupleTableSlot *)(*arg2)));
	); }
SiftStatus sift_ca_end(bool flag0, bool flag1, SiftAggState *arg0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(flag0	 ? sift_agg_par_node_end(st->par)
		 : flag1 ? sift_agg_order_end(st->order)
				 : sift_agg_row_batch_end(st->row_batch));
	); }
SiftStatus sift_ca_fuse_params(bool *flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(*flag0) = sift_agg_fuse_const_params((EState *)arg1, st->css.ss.ps.plan);
	); }
SiftStatus sift_ca_explain_info(bool *flag0, bool *flag1, bool *flag2, bool *flag3, void **arg0, void **arg1, int32 *index0, int32 *index1)
{
	SiftAggState *st = (SiftAggState *)(*arg0);
	const Plan *pl = st->css.ss.ps.plan;
	const PlannedStmt *ps = st->css.ss.ps.state ? st->css.ss.ps.state->es_plannedstmt : NULL;
	bool ok = true;
	for (int k = 0; ok && k < st->nsources; k++)
		ok = st->sources[k].ops->zone && st->sources[k].ops->zone->scan_arms &&
			 (st->sources[k].index || st->sources[k].ops->zone->table_json ||
			  !agg_node_has_extern_param((Node *)st->sources[k].spec->indexqual));
	((*arg0) = NULL, (*arg1) = st->spec, (*index0) = 0, (*index1) = st->nsources,
	 (*flag0) = ps && ps->planTree == pl && !ps->subplans && !pl->initPlan && !pl->lefttree &&
				!pl->righttree && !((const CustomScan *)pl)->custom_plans,
	 (*flag1) = st->nsources > 0 && st->sources[0].ops->jsonb && st->sources[0].ops->jsonb->unnest_arms,
	 (*flag2) = st->star != NULL, (*flag3) = ok);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_explain_only(bool flag0, SiftAggState *arg0, EState *arg1, int32 index1, uint64 value0, uint64 value1, uint32 oid1) {
	SiftAggState *st = (SiftAggState *)arg0;
	st->explain_only = (index1 & EXEC_FLAG_EXPLAIN_ONLY) != 0,
	st->arm = (SiftAggFuseArm){.owner = st,
							   .indexoid = st->spec->relid,
							   .is_table = sift_agg_spec_part_is_table(st->spec, 0),
							   .nparts = st->spec->nparts,
							   .parts_sig = value0,
							   .snap = ((EState *)arg1)->es_snapshot,
							   .scan_sig = value1,
							   .parallel = st->css.ss.ps.plan->parallel_aware,
							   .param_exec = st->css.ss.ps.plan->extParam && flag0,
							   .unnest = st->spec->ext && st->spec->ext->unnest,
							   .raise_mask = (uint8)oid1};
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_clear(SiftAggState *arg0) {
	SiftAggState *st = (SiftAggState *)arg0;
	st->path_avgs ? (st->fallback = NULL, st->path_avgs_checked = false) : false,
		st->rows = NULL, st->gpu = (SiftAggGpu){0}, st->part_at = 0, st->ran = false, st->star_passes = 0,
		st->star_shared = 0, st->star_multipass = false, st->topk = NULL, st->order = NULL, st->sweep = NULL,
		st->stats = (SiftAggScanStats){0}, st->arm.cohort = NULL, st->arm.detached = true;
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_execution(bool *flag0, bool *flag1, bool *flag2, bool *flag3, bool *flag4, void **arg0, void **arg1,
				  void **arg2, void **arg3, void **arg4, void **arg5, void **arg6, void **arg7, int32 *index0,
				  int32 *index1, int32 *index2)
{
	SiftAggState *st = (SiftAggState *)(*arg0);
	(void)(((*arg0) = NULL, (*arg1) = st->spec, (*arg2) = st->fallback, (*arg3) = st->par,
			(*arg4) = st->exec_budget, (*arg5) = st->star, (*arg6) = st->sweep, (*arg7) = st->pg_fallback,
			(*index0) = st->nsources, (*index1) = st->eflags, (*index2) = st->path_avgs, (*flag0) = st->ran,
			(*flag1) = st->route_deferred, (*flag2) = st->arm.detached,
			(*flag3) = st->css.ss.ps.plan->parallel_aware, (*flag4) = st->arm.owner != NULL));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_outputs(void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, void **arg5, void **arg6, int32 *index0, int32 *index1) {
	SiftAggState *st = (SiftAggState *)(*arg0);
	(void)(((*arg0) = NULL, (*arg1) = st->par, (*arg2) = st->topk, (*arg3) = st->rows, (*arg4) = st->order,
			(*arg5) = st->row_batch, (*arg6) = st->group, (*index0) = 0, (*index1) = st->nsources));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_release(SiftAggState *arg0, void **arg1, void **arg2) {
	SiftAggState *st = (SiftAggState *)arg0;
	((*arg1) = st->gcx, (*arg2) = st->rcx, st->gcx = st->rcx = NULL, st->group = NULL,
	 (void)(st->row_batch = NULL));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_keys(void **arg0, void **arg1, void **arg2, void **arg3, int32 *index0, int32 *index1) {
	SiftAggState *st = (SiftAggState *)(*arg0);
	(void)(((*arg0) = NULL, (*arg1) = st->spec, (*arg2) = st->rtkeys_cx,
			(*arg3) = st->css.ss.ps.state->es_query_cxt, (*index0) = 0, (*index1) = st->nsources));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_source_info(void **arg0, void **arg1, int32 *index0, int32 *index1, int32 *index2, int32 input_s1) {
	SiftAggState *st = (SiftAggState *)(*arg0);
	(void)(((*arg0) = NULL, (*arg1) = (void *)st->sources[input_s1].spec, (*index0) = 0, (*index1) = 0,
			(*index2) = st->sources[input_s1].nrt));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_set_keys(SiftAggState *arg0, void *arg1) {
	SiftAggState *st = (SiftAggState *)arg0;
	(void)(st->rtkeys_cx = (MemoryContext)arg1);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_sources(SiftAggState *arg0, void **arg1, int32 index1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftAggState *st = (SiftAggState *)arg0;
		(st->nsources = index1, st->sources = palloc0(sizeof(SiftAggScanSrc) * Max(st->nsources, 1)),
		 (void)((*arg1) = st->spec));
	); }
SiftStatus sift_ca_entered(SiftAggState *arg0) {
	SiftAggState *st = (SiftAggState *)arg0;
	(void)(st->source_entered = true);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_scan_route(bool enabled, bool *deferred, SiftAggState *state) {
	*deferred = enabled && state->spec->route && state->spec->route->keys;
	if (*deferred)
		state->route_deferred = true;
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_avgs(SiftAggState *arg0, int32 index1) {
	SiftAggState *st = (SiftAggState *)arg0;
	(void)(st->path_avgs = index1);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_ran(SiftAggState *arg0, void *arg1, void *arg2) {
	SiftAggState *st = (SiftAggState *)arg0;
	(st->ran = true, st->rcx = (MemoryContext)arg1, (void)(st->gcx = (MemoryContext)arg2));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_keep_ctx(bool *flag0, SiftAggState *arg0, EState *arg1, int32 index1) {
	SiftAggState *st = (SiftAggState *)arg0;
	(st->sources[index1].keep.cx = ((EState *)arg1)->es_query_cxt,
	 (void)((*flag0) = sift_agg_spec_rows_fetch(st->spec)));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_skipped(bool *flag0, void **arg0, void **arg1, void **arg2, void **arg3, uint64 *value0) {
	SiftAggState *st = (SiftAggState *)(*arg0);
	(void)(((*arg0) = NULL, (*arg1) = st->group, (*arg2) = st->spec, (*arg3) = st->gcx,
			(*value0) = st->stats.rows_skipped,
			(*flag0) = sift_agg_spec_rows_fetch(st->spec) || sift_agg_spec_rows_dim_fetch(st->spec)));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_totals(SiftAggState *arg0, Datum *arg1, bool *arg2) {
	SiftAggState *st = (SiftAggState *)arg0;
	(st->totals = (Datum *)arg1, (void)(st->totals_null = (bool *)arg2));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_values(void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, void **arg5, void **arg6, void *input_p1) {
	SiftAggState *st = (SiftAggState *)(*arg0);
	(void)(((*arg0) = NULL, (*arg1) = NULL, (*arg2) = ((TupleTableSlot *)input_p1)->tts_values,
			(*arg3) = ((TupleTableSlot *)input_p1)->tts_isnull, (*arg4) = st->group, (*arg5) = st->totals,
			(*arg6) = st->totals_null));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_deferred(SiftAggState *arg0) {
	SiftAggState *st = (SiftAggState *)arg0;
	(void)(st->route_deferred = false);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_done(bool *flag0, void **arg0, void **arg1) {
	SiftAggState *st = (SiftAggState *)(*arg0);
	(void)(((*arg0) = NULL, (*arg1) = &st->stats, (*flag0) = st->ran));
	return SIFT_STATUS_OK;
}
typedef struct ExprRewrite {
	uint32 mode;
	Index relid;
	void *source;
} ExprRewrite;
typedef struct PlanWalk {
	uint32 mode;
	void *nodes;
	uint64 loops;
} PlanWalk;
static Node * ca_mut_m(Node *n, ExprRewrite *c) {
	if (!n)
		return NULL;
	if ((c->mode == 0 && IsA(n, Var)) || (c->mode == 1 && IsA(n, Var) && ((Var *)n)->varno == INDEX_VAR)) {
		Var *v = copyObject((Var *)n);
		if (c->mode == 0 && v->varlevelsup == 0 && v->varno == c->relid)
			v->varno = v->varnosyn = 1;
		else if (c->mode == 1) {
			Relation src = (Relation) c->source;
			v->varno = v->varnosyn = 1;
			v->varattnosyn = v->varattno =
				(src && v->varattno > 0 && v->varattno <= src->rd_index->indnatts)
					? src->rd_index->indkey.values[v->varattno - 1]
					: v->varattno;
		}
		return (Node *)v;
	}
	if ((c->mode == 1 && IsA(n, Param)) || (c->mode == 2 && IsA(n, Param) && ((const Param *)n)->paramkind == PARAM_EXEC)) {
		Param *p = copyObject((Param *)n);
		return p->paramkind = PARAM_EXTERN, p->paramid += c->mode == 2, (Node *)p;
	}
	if (c->mode == 2 && IsA(n, PlaceHolderVar))
		return ca_mut_m((Node *)((PlaceHolderVar *)n)->phexpr, c);
	if (c->mode == 3 && (IsA(n, IntList) || IsA(n, OidList) || IsA(n, XidList)))
		return copyObject(n);
	if (c->mode == 3 && IsA(n, Param) && ((const Param *)n)->paramkind == PARAM_EXTERN) {
		const Param *p = (const Param *)n;
		Datum val;
		bool isnull, byval;
		int16 tl;
		if (!sift_agg_param_value((ParamListInfo)c->source, p, &val, &isnull))
			return copyObject(n);
		get_typlenbyval(p->paramtype, &tl, &byval);
		return (Node *)makeConst(p->paramtype, p->paramtypmod, p->paramcollid, tl,
								 isnull ? (Datum)0 : datumCopy(val, byval, tl), isnull, byval);
	}
	return expression_tree_mutator(n, ca_mut_m, c);
}
static bool ca_ps_walk_w(PlanState *ps, PlanWalk *c) {
	const Plan *pl = ps->plan;
	if (c->mode == 0)
		return ((IsA(pl, SeqScan) || IsA(pl, IndexScan) || IsA(pl, IndexOnlyScan) ||
				 IsA(pl, BitmapHeapScan) || IsA(pl, CustomScan) || IsA(pl, FunctionScan) ||
				 IsA(pl, SubqueryScan)) &&
						((Scan *)pl)->scanrelid > 0
					? (void)(c->nodes = bms_add_member((Bitmapset *)c->nodes, ((Scan *)pl)->scanrelid))
					: (void)0),
			   !IsA(pl, SubqueryScan) && planstate_tree_walker(ps, ca_ps_walk_w, c);
	if (c->mode == 1 && IsA(pl, Limit) && ps->instrument)
		return InstrEndLoop(ps->instrument), c->loops += (uint64)ps->instrument->nloops, true;
	return c->mode == 1 ? planstate_tree_walker(ps, ca_ps_walk_w, c)
						: ((c->nodes = lappend((List *)c->nodes, ps)), false);
}
SiftStatus sift_ca_explain(bool *flag0, bool *flag1, bool *flag2, bool *flag3, void **arg0, void **arg1, void **arg2) {
	ExplainState *es = (ExplainState *)(*arg0);
	((*arg0) = NULL, (*arg1) = es->deparse_cxt, (*arg2) = es->rtable,
	 (*flag0) = es->format == EXPLAIN_FORMAT_TEXT, (*flag1) = es->verbose, (*flag2) = es->analyze,
	 (*flag3) = sift_explain_wanted(es));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_deparse(bool flag0, PlannerInfo *arg0, Node *arg1, void **arg2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		PlannerInfo *r = (PlannerInfo *)arg0;
		PlannedStmt st = {.type = T_PlannedStmt,
						  .rtable = r->parse->rtable,
						  .subplans = r->glob ? r->glob->subplans : NIL,
						  .paramExecTypes = r->glob ? r->glob->paramExecTypes : NIL};
		ExprRewrite m = {.mode = 2};
		(*arg2) = deparse_expression(ca_mut_m((Node *)arg1, &m),
									 deparse_context_for_plan_tree( &st, select_rtable_names_for_explain( st.rtable, bms_add_range(NULL, 1, list_length(st.rtable)))),
									 flag0, false);
	); }
SiftStatus sift_ca_context(bool flag0, ExplainState *arg0, CustomScanState *arg1, void **arg2, uint32 oid1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*arg2) =
			flag0 ? (void *)set_deparse_context_plan(((ExplainState *)arg0)->deparse_cxt,
													 ((CustomScanState *)arg1)->ss.ps.plan, (List *)(*arg2))
				  : (void *)deparse_context_for(arg0 ? RelationGetRelationName((Relation)arg0)
													 : get_rel_name(oid1),
												arg0 ? RelationGetRelid((Relation)arg0) : oid1);
	); }
SiftStatus sift_ca_rewrite(bool flag0, bool flag1, bool flag2, bool flag3, Node *arg0, List *arg1, void *arg2, void **arg3, uint32 oid1, uint32 oid2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ExprRewrite m = {oid1, oid2, arg2};
		Node *n = flag1 ? ca_mut_m((Node *)arg0, &m) : (Node *)arg0;
		(*arg3) = flag2	  ? (void *)n
				  : flag3 ? (void *)nodeToString(n)
						  : (void *)deparse_expression(n, (List *)arg1, flag0, false);
	); }
SiftStatus sift_ca_cut(Node *arg0, List *arg1, void **arg2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		StringInfoData b;
		initStringInfo(&b);
		appendStringInfoString(&b, deparse_expression((Node *)arg0, (List *)arg1, true, false));
		sift_agg_cut_desc(&b, (const Aggref *)arg0);
		(*arg2) = b.data;
	); }
SiftStatus sift_ca_step(bool flag0, int64 *num0, void **arg0, void **arg1, void **arg2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const Var *col = NULL;
		bool loc = false;
		List *vs = flag0 ? NIL : pull_var_clause((Node *)(*arg0), 0);
		int64 st = flag0 ? sift_agg_bq_step((const Expr *)(*arg0))
				   : vs	 ? sift_agg_calendar_step((const Node *)(*arg0), ((const Var *)linitial(vs))->varno,
												  &col, &loc)
						 : 0;
		((*arg0) = NULL, (*arg1) = vs ? linitial(vs) : NULL,
		 (*arg2) = st > 0 ? (void *)sift_agg_step_text(st) : NULL, (*num0) = st);
	); }
SiftStatus sift_ca_walk(void **arg0, void **arg1, void **arg2, uint64 *value0, uint32 oid1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		PlanWalk w = {oid1, (*arg1), 0};
		(void)(oid1 == 2 ? planstate_tree_walker((PlanState *)(*arg0), ca_ps_walk_w, &w)
						 : ca_ps_walk_w((PlanState *)(*arg0), &w));
		((*arg0) = NULL, (*arg1) = NULL, (*arg2) = w.nodes, (*value0) = w.loops);
	); }
SiftStatus sift_ca_alias(void **arg0, void **arg1, void **arg2, int32 index0, uint32 *oid0, uint32 *oid1) {
	const RangeTblEntry *rte = rt_fetch(index0, ((ExplainState *)(*arg1))->rtable);
	((*arg0) = NULL, (*arg1) = NULL, (*arg2) = rte->eref->aliasname, (*oid0) = 0,
	 (*oid1) = (uint32)rte->rtekind);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_reads(PlanState *arg0, uint64 *value0, uint64 *value1, uint64 *value2, uint64 *value3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftLookupReads r = {0};
		sift_lookup_reads((PlanState *)arg0, &r);
		((*value0) = r.read, (*value1) = r.loaded, (*value2) = r.index_scans, (*value3) = r.probes);
	); }
SiftStatus sift_ca_param(bool *flag0, bool *flag1, void *arg0, const Param *arg1, uint64 *value0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ParamListInfo pl = (ParamListInfo)arg0;
		const Param *p = (const Param *)arg1;
		ParamExternData ws;
		const ParamExternData *prm =
			(pl && p->paramkind == PARAM_EXTERN && p->paramid >= 1 && p->paramid <= pl->numParams)
				? (pl->paramFetch ? pl->paramFetch(pl, p->paramid, false, &ws) : &pl->params[p->paramid - 1])
				: NULL;
		bool ok = prm && prm->ptype == p->paramtype;
		((*value0) = ok ? (uint64)prm->value : 0, (*flag0) = ok, (*flag1) = ok && prm->isnull);
	); }
SiftStatus sift_ca_array(bool *flag0, void **arg0, void **arg1, void **arg2, void **arg3, int32 *index0, uint32 oid1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const int64 *vals = NULL;
		int n = 0;
		bool ok =
			sift_agg_array_ints(CurrentMemoryContext, (const Node *)(*arg0), oid1, (ParamListInfo)(*arg1),
								(*arg2) ? ((SiftAggInput *)(*arg2))->estate : NULL, false, &vals, &n);
		((*arg0) = NULL, (*arg1) = NULL, (*arg2) = NULL, (*arg3) = (void *)vals, (*index0) = n,
		 (*flag0) = ok);
	); }
SiftStatus sift_ca_restriction(bool *flag0, bool *flag1, bool *flag2, void **arg0, void **arg1, void **arg2, uint64 *value0, bool input_b0) {
	const Node *n = (const Node *)(*arg0);
	((*arg0) = NULL,
	 (*arg1) = n && IsA(n, RestrictInfo) ? (void *)((const RestrictInfo *)n)->clause : (void *)n,
	 (*arg2) = n && input_b0 ? nodeToString(n) : NULL,
	 (*value0) = n && IsA(n, Const) ? (uint64)((const Const *)n)->constvalue : 0, (*flag0) = false,
	 (*flag1) = n && (IsA(n, CaseWhen) || IsA(n, ArrayExpr)), (*flag2) = n && IsA(n, CaseWhen));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_integer(int64 *num0, uint64 value0, uint32 oid1, SiftErrBuf *err) { SIFT_LEAF_TRY((void)((*num0) = sift_int_key(oid1, (Datum)value0))); }
SiftStatus sift_ca_add_var(SiftAggInput *arg0, const Var *arg1, int32 *index0, int32 *index1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void)((*index0) = sift_agg_input_add_var((SiftAggInput *)arg0, (const Var *)arg1),
			   (*index1) = (*index0) >= 0 ? ((SiftAggInput *)arg0)->col[(*index0)].scale : 0);
	); }
SiftStatus sift_ca_ranges(bool *flag0, void *arg0, const Node *arg1, void *arg2, SiftAggInput *arg3, SiftAggRangeSet *arg4, uint32 oid1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void)((*flag0) = sift_agg_periodic_ranges((MemoryContext)arg0, (const Node *)arg1, (Index)oid1,
												   (ParamListInfo)arg2, (SiftAggInput *)arg3,
												   (SiftAggRangeSet *)arg4));
	); }
SiftStatus sift_ca_session(bool *flag0, bool *flag1, bool *flag2, bool *flag3, bool *flag4, bool *flag5, void *input_p0, int32 input_s0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		((*flag0) = input_s0 == 0 ? sift_agg_session_dependent((Node *)input_p0) : false,
		 (*flag1) =
			 input_s0 == 1 ? sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *)input_p0) : false,
		 (*flag2) = input_s0 == 2 ? sift_agg_fuse_expr_may_raise(NULL, (const Node *)input_p0) : false,
		 (*flag3) = false, (*flag4) = false,
		 (*flag5) = input_s0 == 3	? (!agg_node_quiet((Node *)input_p0) ||
									   agg_node_has_extern_param((const Node *)input_p0))
					: input_s0 == 4 ? !agg_node_quiet((Node *)input_p0)
									: false);
	); }
SiftStatus sift_ca_planstate(bool *flag0, bool *flag1, bool *flag2, bool *flag3, bool *flag4, double *cost0, void **arg0,
				  void **arg1, void **arg2, void **arg3, void **arg4, void **arg5, void **arg6, void **arg7,
				  int32 *index0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		PlanState *ps = (PlanState *)(*arg0);
		const Plan *p = 0 <= 1 ? ps->plan : NULL;
		List *fl = NIL, *pr = NIL;
		bool qok = (*flag3) && !ps->initPlan && !ps->subPlan && sift_agg_plan_scan_quals(ps, &fl, &pr);
		((*arg0) = NULL, (*arg1) = ps->state ? ps->state->es_snapshot : NULL, (*arg2) = outerPlanState(ps),
		 (*arg3) = innerPlanState(ps), (*arg4) = (void *)p,
		 (*arg5) = ps->state ? ps->state->es_plannedstmt : NULL,
		 (*arg6) = qok ? list_concat_copy(fl, pr) : NIL,
		 (*arg7) = qok ? (void *)((ScanState *)ps)->ss_currentRelation : NULL, (*index0) = (int32)nodeTag(p),
		 (*cost0) = p->plan_rows, (*flag0) = sift_enable_dim_cache, (*flag1) = ps->initPlan || ps->subPlan,
		 (*flag2) = IsA(p, Gather) && !p->qual, (*flag3) = false, (*flag4) = qok);
	); }
SiftStatus sift_ca_children(bool *flag0, bool *flag1, bool *flag2, bool *flag3, void **arg0, void **arg1, void **arg2,
				 void **arg3, void **arg4, void **arg5, int32 *index0, uint32 *oid0, uint32 *oid1,
				 uint32 *oid2, void *input_p6, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		PlanState *ps = (PlanState *)(*arg0);
		const Plan *p = 1 <= 1 ? ps->plan : NULL;
		void *bis_q = NULL;
		if (IsA(p, BitmapIndexScan)) {
			Relation ix = index_open(((const BitmapIndexScan *)p)->indexid, AccessShareLock);
			bis_q =
				list_concat_copy(((const BitmapIndexScan *)p)->indexqualorig, RelationGetIndexPredicate(ix));
			index_close(ix, AccessShareLock);
		}
		((*arg0) = NULL,
		 (*arg1) = IsA(ps, SubqueryScanState)	 ? (void *)((SubqueryScanState *)ps)->subplan
				   : IsA(ps, CteScanState)		 ? (void *)((CteScanState *)ps)->cteplanstate
				   : IsA(ps, AppendState)		 ? (void *)((AppendState *)ps)->appendplans
				   : IsA(ps, MergeAppendState)	 ? (void *)((MergeAppendState *)ps)->mergeplans
				   : IsA(ps, BitmapAndState)	 ? (void *)((BitmapAndState *)ps)->bitmapplans
				   : IsA(ps, BitmapOrState)		 ? (void *)((BitmapOrState *)ps)->bitmapplans
				   : IsA(ps, IndexScanState)	 ? (void *)((IndexScanState *)ps)->iss_RelationDesc
				   : IsA(ps, IndexOnlyScanState) ? (void *)((IndexOnlyScanState *)ps)->ioss_RelationDesc
												 : NULL,
		 (*arg2) = (IsA(ps, ScanState) || IsA(ps, SeqScanState) || IsA(ps, IndexScanState) || IsA(ps, IndexOnlyScanState) || IsA(ps, BitmapHeapScanState))
					   ? (void *)((ScanState *)ps)->ss_currentRelation
					   : NULL,
		 (*arg3) = IsA(p, CustomScan) && ((const CustomScan *)p)->methods == &sift_agg_two_plan_methods
					   ? sift_agg_two_input_states((const CustomScanState *)ps)
					   : NIL,
		 (*arg4) = bis_q,
		 (*arg5) = input_p6 ? sift_dimcache_keyed_identity(ps, (const List *)input_p6) : NULL, (*oid0) = 0,
		 (*oid1) = IsA(ps, SubqueryScanState)								  ? 3U
				   : IsA(p, BitmapHeapScan)									  ? 4U
				   : IsA(ps, AppendState)									  ? 5U
				   : IsA(ps, MergeAppendState)								  ? 6U
				   : (IsA(p, HashJoin) || IsA(p, MergeJoin))				  ? 7U
				   : IsA(ps, NestLoopState)									  ? 8U
				   : IsA(ps, LimitState)									  ? 9U
				   : (IsA(ps, IndexScanState) || IsA(ps, IndexOnlyScanState)) ? 10U
				   : IsA(ps, CteScanState)									  ? 11U
				   : (IsA(p, Gather) || IsA(p, GatherMerge) || IsA(p, Agg) || IsA(p, Unique) || IsA(p, Sort) || IsA(p, IncrementalSort) || IsA(p, Material) || IsA(p, Memoize) || IsA(p, Result) || IsA(p, Hash))
					   ? 2U
					   : 0U,
		 (*oid2) = IsA(p, BitmapAnd)  ? 2U
				   : IsA(p, BitmapOr) ? 3U
									  : 0U,
		 (*index0) = IsA(ps, AppendState)		 ? ((AppendState *)ps)->as_nplans
					 : IsA(ps, MergeAppendState) ? ((MergeAppendState *)ps)->ms_nplans
					 : IsA(ps, BitmapAndState)	 ? ((BitmapAndState *)ps)->nplans
					 : IsA(ps, BitmapOrState)	 ? ((BitmapOrState *)ps)->nplans
												 : 0,
		 (*flag0) = !p->qual && !p->initPlan && !ps->subPlan && !p->parallel_aware && !ps->chgParam,
		 (*flag1) = IsA(ps, SubqueryScanState) && expression_returns_set((Node *)p->targetlist),
		 (*flag2) =
			 ps->state && (ps->state->es_epq_active || !ScanDirectionIsForward(ps->state->es_direction)),
		 (*flag3) = p->parallel_aware);
	); }
SiftStatus sift_ca_predicate(bool *flag0, void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, void **arg5, int32 *index0, int32 *index1, uint32 *oid0, uint32 *oid1, uint32 *oid2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation h = (Relation)(*arg0), bt = (Relation)(*arg1);
		TupleDesc d = RelationGetDescr(h);
		*(RelFileLocator *)(*arg4) = h->rd_locator;
		*(RelFileLocator *)(*arg5) = bt->rd_locator;
		((*arg0) = NULL, (*arg1) = NULL, (*arg2) = RelationGetIndexPredicate(bt), (*arg3) = d, (*oid0) = 0,
		 (*oid1) = d->tdtypeid, (*oid2) = (uint32)(d->constr ? d->constr->num_defval : 0),
		 (*index0) = d->natts, (*index1) = d->tdtypmod,
		 (*flag0) = h->rd_rel->relkind == RELKIND_RELATION && h->rd_rel->relam == HEAP_TABLE_AM_OID &&
					bt->rd_rel->relam == BTREE_AM_OID && bt->rd_index->indisvalid);
	); }
SiftStatus sift_ca_attr(bool *flag0, bool *flag1, bool *flag2, bool *flag3, void *arg0, int32 *index0, int32 *index1, uint32 *oid0, uint32 *oid1, uint32 *oid2, uint32 *oid3, uint32 *oid4) {
	Form_pg_attribute fa = TupleDescAttr((TupleDesc)arg0, (*index0));
	((*oid0) = 0, (*oid1) = fa->atttypid, (*oid2) = fa->attcollation, (*oid3) = (uint8)fa->attgenerated,
	 (*oid4) = (uint8)fa->attidentity, (*index0) = 0, (*index1) = fa->atttypmod, (*flag0) = fa->attnotnull,
	 (*flag1) = fa->attisdropped, (*flag2) = fa->atthasdef, (*flag3) = fa->atthasmissing);
	return SIFT_STATUS_OK;
}
