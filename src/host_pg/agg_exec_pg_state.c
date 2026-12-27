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
#include "agg/group/ffi.h"
#include "agg/join/ffi.h"
#include "agg/gen/gen.h"
#include "agg/plan/ffi.h"
#include "agg/qual/ffi.h"
#include "agg/scope/ffi.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#include "agg/win/ffi.h"
#include "col/am/ffi.h"
#include "core/ffi.h"
#include "col/hll.h"
#include "core/maint/pacer.h"
#include "core/maint/maint.h"
#include "core/shm/ffi.h"
#include "host_pg/agg_exec_pg_group.h"

static inline bool
sift_agg_spec_rows_fetch(const SiftAggSpec *s)
{
	for (int i = 0; i < s->nout; i++)
		if (s->out[i].from == SAGG_OUT_HEAP)
			return true;
	return false;
}

static inline bool
sift_agg_spec_rows_dim_fetch(const SiftAggSpec *s)
{
	for (int i = 0; i < s->nout; i++)
		if (s->out[i].from == SAGG_OUT_DIM_HEAP)
			return true;
	return false;
}

static inline void
sift_agg_budget_init(SiftAggBudget *b, uint64 total)
{
	memset(b, 0, sizeof(*b));
	b->total = total;
}

static int probed_dim_init_depth = 0;
extern bool sift_ca_agg_batch_next(void *c, SiftPipeBatch *o);
extern bool sift_ca_agg_group_next(void *a, TupleTableSlot *s);

extern SiftStatus sift_ca_state(bool *flag0, void **arg0, void **arg1, void **arg2, void **arg3, void **arg4,
								void **arg5, void **arg6);
SiftStatus
sift_ca_state(bool *flag0, void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, void **arg5,
			  void **arg6)
{
	SiftAggState *st = (SiftAggState *)(*arg0);
	ExprContext *ecx = st->css.ss.ps.ps_ExprContext;
	((*arg0) = NULL, (*arg1) = st->css.ss.ps.plan, (*arg2) = st->css.ss.ps.state,
	 (*arg3) = st->css.ss.ss_ScanTupleSlot, (*arg4) = ecx, (*arg5) = st->css.custom_ps,
	 (*arg6) = st->css.ss.ps.qual, (*flag0) = probed_dim_init_depth == 0);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_init(SiftAggState *arg0, EState *arg1, void **arg2, void **arg3, int32 index0,
							   uint64 value0, uint64 value1, uint64 value2, SiftErrBuf *err);
SiftStatus
sift_ca_init(SiftAggState *arg0, EState *arg1, void **arg2, void **arg3, int32 index0, uint64 value0,
			 uint64 value1, uint64 value2, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		SIFT_TEST_GATE(sift_test_par_gate && IsParallelWorker(), 10);
		st->eflags = index0, sift_agg_budget_init(&st->budget, value0), st->exec_budget = &st->budget,
		st->dict_shared0[0] = (int64)value1, st->dict_shared0[1] = (int64)value2,
		(*arg2) = st->spec = sift_agg_spec_unpack(((const CustomScan *)st->css.ss.ps.plan)->custom_private,
												  ((EState *)arg1)->es_param_list_info),
		(*arg3) = st->skip = ExecInitExpr((Expr *)st->spec->skip, &st->css.ss.ps),
		sift_agg_part_prune_exec(st->spec, &st->css.ss.ps, index0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_source(bool flag0, SiftAggState *arg0, int32 index0, uint32 oid1, SiftErrBuf *err);
SiftStatus
sift_ca_source(bool flag0, SiftAggState *arg0, int32 index0, uint32 oid1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		SiftAggScanSrc *src = &st->sources[index0];
		src->index = flag0 ? NULL : index_open(oid1, AccessShareLock),
		src->heap = table_open(flag0 ? oid1 : src->index->rd_index->indrelid, AccessShareLock),
		src->ops = flag0 ? sift_store_ops_require(oid1, true) : sift_store_ops_for_oid(oid1, false);
		if (!src->ops)
		{
			sift_quarantine_net(src->index, sift_meta_peek_format(src->index).flags);
			ereport(ERROR,
					(errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
					 errmsg("sift index \"%s\" left service after the statement was planned; the statement must be planned again",
							RelationGetRelationName(src->index)),
					 errhint("Run the statement again: it is planned without the index.")));
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_child(bool flag0, EState *arg1, Plan *arg2, void **arg3, int32 index0,
								SiftErrBuf *err);
SiftStatus
sift_ca_child(bool flag0, EState *arg1, Plan *arg2, void **arg3, int32 index0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Plan *pl = (Plan *)arg2;
		if (flag0 && !pl->parallel_aware)
		{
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
		}
		else
			(*arg3) = ExecInitNode(pl, (EState *)arg1, index0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_runtime(bool flag0, bool flag1, bool *flag2, bool flag3, SiftAggState *arg0,
								  EState *arg1, int32 index0, SiftErrBuf *err);
SiftStatus
sift_ca_runtime(bool flag0, bool flag1, bool *flag2, bool flag3, SiftAggState *arg0, EState *arg1,
				int32 index0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		ExprContext *ecx = st->css.ss.ps.ps_ExprContext;
		SiftAggScanSrc *src = &st->sources[index0];
		if (flag1)
		{
			ExecIndexEvalRuntimeKeys(ecx, src->rtkeys, src->nrt);
			for (int i = 0; i < src->nrt; i++)
			{
				ScanKey sk = src->rtkeys[i].scan_key;
				int16 tl;
				bool bv;
				if (!(sk->sk_flags & SK_ISNULL))
					get_typlenbyval(exprType((Node *)src->rtkeys[i].key_expr->expr), &tl, &bv),
						sk->sk_argument = bv ? sk->sk_argument : datumCopy(sk->sk_argument, false, tl);
			}
		}
		else
		{
			flag0	? (src->spec = sift_agg_spec_of_source(st->spec, index0),
					   (*flag2) = sift_agg_qual_specialize_optional(unconstify(SiftAggSpec *, src->spec),
																	src->index, src->spec == st->spec),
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
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_scan_rows(SiftAggState *arg0, EState *arg1, SiftAggStarRun *arg2, int32 index0,
									SiftErrBuf *err);
SiftStatus
sift_ca_scan_rows(SiftAggState *arg0, EState *arg1, SiftAggStarRun *arg2, int32 index0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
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
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_scan_arms(SiftAggState *arg0, EState *arg1, SiftAggFuseCohort *arg2,
									SiftAggScanArm *arg3, int32 index0, SiftErrBuf *err);
SiftStatus
sift_ca_scan_arms(SiftAggState *arg0, EState *arg1, SiftAggFuseCohort *arg2, SiftAggScanArm *arg3,
				  int32 index0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		SiftAggScanSrc *src = &st->sources[index0];
		int nk;
		ScanKey ks = sift_agg_fuse_prep_pass(
			(SiftAggFuseCohort *)arg2, (SiftAggScanArm *)arg3, &st->css.ss.ps,
			st->spec->nparts > 0 ? ((EState *)arg1)->es_query_cxt : st->rcx, src, st->spec->nparts > 0, &nk);
		src->ops->zone->scan_arms((SiftAggFuseCohort *)arg2, (SiftAggScanArm *)arg3, src->heap, src->index,
								  ks, nk, ((EState *)arg1)->es_snapshot);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_fetch(bool flag0, SiftAggState *arg0, int32 index0, SiftErrBuf *err);
SiftStatus
sift_ca_fetch(bool flag0, SiftAggState *arg0, int32 index0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		SiftAggScanSrc *src = &st->sources[index0];
		(src->fetch = flag0 ? (src->fetch ? table_index_fetch_end(src->fetch) : (void)0,
							   src->fetch_slot ? ExecDropSingleTupleTableSlot(src->fetch_slot) : (void)0,
							   (IndexFetchTableData *)NULL)
							: sift_table_index_fetch_begin(src->heap),
		 (void)(src->fetch_slot = flag0 ? NULL : table_slot_create(src->heap, NULL)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_close(SiftAggState *arg0, int32 index0, SiftErrBuf *err);
SiftStatus
sift_ca_close(SiftAggState *arg0, int32 index0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		SiftAggScanSrc *src = &st->sources[index0];
		(src->keep.state ? src->ops->order->rows_end(&src->keep) : (void)0,
		 src->heap ? table_close(src->heap, AccessShareLock) : (void)0,
		 src->index ? index_close(src->index, AccessShareLock) : (void)0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_unnest(SiftAggState *arg0, EState *arg1, SiftAggFuseCohort *arg2,
								 SiftAggScanArm *arg3, bool *arg4, int32 index0, SiftErrBuf *err);
SiftStatus
sift_ca_unnest(SiftAggState *arg0, EState *arg1, SiftAggFuseCohort *arg2, SiftAggScanArm *arg3, bool *arg4,
			   int32 index0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		SiftAggScanSrc *src = &st->sources[index0];
		src->ops->jsonb->unnest_arms((SiftAggFuseCohort *)arg2, (SiftAggScanArm *)arg3, src->heap, src->index,
									 ((EState *)arg1)->es_snapshot, (bool *)arg4);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_exact(bool *flag0, SiftAggState *arg0, const Bitmapset *arg1, int32 index0,
								SiftErrBuf *err);
SiftStatus
sift_ca_exact(bool *flag0, SiftAggState *arg0, const Bitmapset *arg1, int32 index0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		SiftAggScanSrc *src = &st->sources[index0];
		(void)((*flag0) = src->ops->jsonb->paths_exact(src->index ? src->index : src->heap, !src->index,
													   (const Bitmapset *)arg1));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_enter(bool flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err);
SiftStatus
sift_ca_enter(bool flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(flag0 ? exec_agg_use_postgres(st) : exec_agg_enter_sources(st, (EState *)arg1));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_route(bool flag0, SiftAggState *arg0, EState *arg1, int32 index1, SiftErrBuf *err);
SiftStatus
sift_ca_route(bool flag0, SiftAggState *arg0, EState *arg1, int32 index1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(flag0 ? sift_agg_scope_route_begin(st->spec, &st->css.ss.ps, index1)
			   : sift_agg_marker_begin(st->spec, (EState *)arg1, index1));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_star(bool flag0, SiftAggState *arg0, EState *arg1, PlanState **arg2,
							   SiftErrBuf *err);
SiftStatus
sift_ca_star(bool flag0, SiftAggState *arg0, EState *arg1, PlanState **arg2, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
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
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_batch(bool flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err);
SiftStatus
sift_ca_batch(bool flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		ExprContext *ecx = st->css.ss.ps.ps_ExprContext;
		(flag0 ? (void)(st->par = sift_agg_par_node_begin(
							st->spec, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, st->sources,
							st->nsources, st->star, ((EState *)arg1)->es_snapshot,
							((EState *)arg1)->es_query_cxt, ecx->ecxt_per_tuple_memory))
			   : (void)0,
		 sift_batch_register((EState *)arg1, &st->css.ss.ps, "SiftAgg", sift_ca_agg_batch_next, NULL, st));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_allowed(bool *flag0, SiftAggState *arg0, uint32 *oid1, SiftErrBuf *err);
SiftStatus
sift_ca_allowed(bool *flag0, SiftAggState *arg0, uint32 *oid1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(void)((*flag0) = sift_agg_fuse_arm_ok(st->spec, st->sources, st->nsources, &st->css.ss.ps,
											   st->eflags, (uint8 *)&(*oid1)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_describe(SiftAggState *arg0, EState *arg1, SiftErrBuf *err);
SiftStatus
sift_ca_describe(SiftAggState *arg0, EState *arg1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(sift_agg_fuse_describe(&st->arm, st->sources[0].index ? st->sources[0].index : st->sources[0].heap,
								!st->sources[0].index, st->sources[0].spec),
		 sift_agg_fuse_arm_add((EState *)arg1, &st->arm));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_retain(bool *flag0, bool flag1, SiftAggState *arg0, SiftAggFuseCohort *arg1,
								 Bitmapset *arg2, SiftErrBuf *err);
SiftStatus
sift_ca_retain(bool *flag0, bool flag1, SiftAggState *arg0, SiftAggFuseCohort *arg1, Bitmapset *arg2,
			   SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(void)((*flag0) = flag1 ? sift_agg_fuse_keep((SiftAggFuseCohort *)arg1, (Bitmapset *)arg2)
								: exec_agg_path_avgs_ok(st, ((EState *)arg1)->es_snapshot));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_lead(SiftAggState *arg0, EState *arg1, void **arg2, SiftErrBuf *err);
SiftStatus
sift_ca_lead(SiftAggState *arg0, EState *arg1, void **arg2, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(void)((*arg2) = sift_agg_fuse_lead((EState *)arg1, &st->arm, false, st->explain_only));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_bounds(int64 *num0, SiftAggState *arg0, uint32 *oid1, SiftErrBuf *err);
SiftStatus
sift_ca_bounds(int64 *num0, SiftAggState *arg0, uint32 *oid1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		ExprContext *ecx = st->css.ss.ps.ps_ExprContext;
		(void)((*oid1) = st->spec->topk_count ? sift_agg_rows_given_k(st->spec->topk_count, ecx) : 0,
			   (*num0) = st->spec->rows ? sift_agg_offset_value(st->skip, ecx) : 0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_rows(bool flag0, bool flag1, SiftAggState *arg0, SiftErrBuf *err);
SiftStatus
sift_ca_rows(bool flag0, bool flag1, SiftAggState *arg0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(flag0	 ? (void)(st->group = sift_agg_rows_totals_new(st->gcx, st->spec))
		 : flag1 ? sift_agg_par_node_rows(st->par, st->rows, &st->stats)
				 : (void)(st->rows = sift_agg_rows_new(st->gcx, st->spec)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_row_batch(SiftAggState *arg0, EState *arg1, SiftErrBuf *err);
SiftStatus
sift_ca_row_batch(SiftAggState *arg0, EState *arg1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(void)(st->row_batch = sift_agg_row_batch_new(
				   st->gcx, st->spec, ((CustomScan *)st->css.ss.ps.plan)->custom_scan_tlist, (EState *)arg1));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_star_open(SiftAggState *arg0, int32 *index1, uint32 oid1, SiftErrBuf *err);
SiftStatus
sift_ca_star_open(SiftAggState *arg0, int32 *index1, uint32 oid1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(void)((*index1) = (int32)sift_agg_star_open(st->star, oid1, 1));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_bind_star(bool flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err);
SiftStatus
sift_ca_bind_star(bool flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(flag0 ? sift_agg_scope_route_bind_star(st->spec, st->sources, st->nsources, st->star,
												((EState *)arg1)->es_snapshot, ((EState *)arg1)->es_query_cxt)
			   : sift_agg_scope_route_clear_star(st->spec, st->sources, st->nsources));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_finish(bool flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err);
SiftStatus
sift_ca_finish(bool flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(flag0 ? exec_star_finish(st) : exec_agg_scan(st, ((EState *)arg1)->es_snapshot));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_topk(bool flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err);
SiftStatus
sift_ca_topk(bool flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		ExprContext *ecx = st->css.ss.ps.ps_ExprContext;
		(flag0 ? (st->topk = sift_agg_topk_run_new(st->gcx, st->spec,
												   st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor),
				  sift_agg_topk_run_groups(st->topk, st->group, st->css.ss.ps.qual, ecx,
										   st->css.ss.ss_ScanTupleSlot))
			   : (void)(st->sweep = sift_agg_order_sweep(st->spec, st->sources, st->nsources,
														 ((EState *)arg1)->es_snapshot, &st->stats,
														 st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_estimate(SiftAggState *arg0, ParallelContext *arg1, uint64 *value0,
								   SiftErrBuf *err);
SiftStatus
sift_ca_estimate(SiftAggState *arg0, ParallelContext *arg1, uint64 *value0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(void)((*value0) = (uint64)sift_agg_par_node_estimate(st->par, (ParallelContext *)arg1));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_next(bool *flag0, bool flag1, bool flag2, SiftAggState *arg0, TupleTableSlot *arg1,
							   SiftErrBuf *err);
SiftStatus
sift_ca_next(bool *flag0, bool flag1, bool flag2, SiftAggState *arg0, TupleTableSlot *arg1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(void)((*flag0) = flag1 ? sift_agg_par_node_next(st->par, ((TupleTableSlot *)arg1)->tts_values,
														 ((TupleTableSlot *)arg1)->tts_isnull)
						  : flag2
							  ? exec_next_part(st)
							  : sift_agg_row_batch_next(
									st->row_batch, st->rows, st->spec, st->sources, st->totals,
									st->totals_null, ((CustomScan *)st->css.ss.ps.plan)->custom_scan_tlist,
									st->css.ss.ps.state->es_snapshot, &st->stats, (TupleTableSlot *)arg1));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_order(bool *flag0, bool flag1, bool flag2, SiftAggState *arg0, TupleTableSlot *arg1,
								SiftErrBuf *err);
SiftStatus
sift_ca_order(bool *flag0, bool flag1, bool flag2, SiftAggState *arg0, TupleTableSlot *arg1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(void)((*flag0) = flag1	  ? (st->order = sift_agg_order_run(st->gcx, st->spec, (TupleTableSlot *)arg1,
																	st->sweep, sift_ca_agg_group_next, st),
									 true)
						  : flag2 ? sift_agg_topk_run_next(st->topk, ((TupleTableSlot *)arg1)->tts_values,
														   ((TupleTableSlot *)arg1)->tts_isnull)
								  : sift_agg_order_next(st->order, (TupleTableSlot *)arg1));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_fallback(SiftAggState *arg0, void **arg2, void **arg3, SiftErrBuf *err);
SiftStatus
sift_ca_fallback(SiftAggState *arg0, void **arg2, void **arg3, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(void)((*arg2) = ((*arg3) = ExecProcNode(st->fallback)) && !TupIsNull((TupleTableSlot *)(*arg3))
							 ? ExecCopySlot(st->css.ss.ps.ps_ProjInfo
												? st->css.ss.ps.ps_ProjInfo->pi_state.resultslot
												: st->css.ss.ss_ScanTupleSlot,
											(TupleTableSlot *)(*arg3))
							 : NULL);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_rescan_node(bool flag0, bool flag1, bool flag2, SiftAggState *arg0, PlanState *arg1,
									  void **arg2, SiftErrBuf *err);
SiftStatus
sift_ca_rescan_node(bool flag0, bool flag1, bool flag2, SiftAggState *arg0, PlanState *arg1, void **arg2,
					SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(flag0	 ? sift_agg_rescan_child(&st->css.ss.ps, st->pg_fallback)
		 : flag1 ? ExecEndNode((PlanState *)arg1)
		 : flag2 ? (void)((*arg2) = ExecProcNode((PlanState *)arg1))
				 : sift_pipe_batch_append_slot((SiftPipeBatch *)arg1, (TupleTableSlot *)(*arg2)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_end(bool flag0, bool flag1, SiftAggState *arg0, SiftErrBuf *err);
SiftStatus
sift_ca_end(bool flag0, bool flag1, SiftAggState *arg0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(flag0	 ? sift_agg_par_node_end(st->par)
		 : flag1 ? sift_agg_order_end(st->order)
				 : sift_agg_row_batch_end(st->row_batch));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_fuse_params(bool *flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err);
SiftStatus
sift_ca_fuse_params(bool *flag0, SiftAggState *arg0, EState *arg1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(*flag0) = sift_agg_fuse_const_params((EState *)arg1, st->css.ss.ps.plan);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_explain_info(bool *flag0, bool *flag1, bool *flag2, bool *flag3, void **arg0,
									   void **arg1, int32 *index0, int32 *index1);
SiftStatus
sift_ca_explain_info(bool *flag0, bool *flag1, bool *flag2, bool *flag3, void **arg0, void **arg1,
					 int32 *index0, int32 *index1)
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

extern SiftStatus sift_ca_explain_only(bool flag0, SiftAggState *arg0, EState *arg1, int32 index1,
									   uint64 value0, uint64 value1, uint32 oid1);
SiftStatus
sift_ca_explain_only(bool flag0, SiftAggState *arg0, EState *arg1, int32 index1, uint64 value0, uint64 value1,
					 uint32 oid1)
{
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

extern SiftStatus sift_ca_clear(SiftAggState *arg0);
SiftStatus
sift_ca_clear(SiftAggState *arg0)
{
	SiftAggState *st = (SiftAggState *)arg0;
	st->path_avgs ? (st->fallback = NULL, st->path_avgs_checked = false) : false,
		st->rows = NULL, st->gpu = (SiftAggGpu){0}, st->part_at = 0, st->ran = false, st->star_passes = 0,
		st->star_shared = 0, st->star_multipass = false, st->topk = NULL, st->order = NULL, st->sweep = NULL,
		st->stats = (SiftAggScanStats){0}, st->arm.cohort = NULL, st->arm.detached = true;
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_execution(bool *flag0, bool *flag1, bool *flag2, bool *flag3, bool *flag4,
									void **arg0, void **arg1, void **arg2, void **arg3, void **arg4,
									void **arg5, void **arg6, void **arg7, int32 *index0, int32 *index1,
									int32 *index2);
SiftStatus
sift_ca_execution(bool *flag0, bool *flag1, bool *flag2, bool *flag3, bool *flag4, void **arg0, void **arg1,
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

extern SiftStatus sift_ca_outputs(void **arg0, void **arg1, void **arg2, void **arg3, void **arg4,
								  void **arg5, void **arg6, int32 *index0, int32 *index1);
SiftStatus
sift_ca_outputs(void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, void **arg5, void **arg6,
				int32 *index0, int32 *index1)
{
	SiftAggState *st = (SiftAggState *)(*arg0);
	(void)(((*arg0) = NULL, (*arg1) = st->par, (*arg2) = st->topk, (*arg3) = st->rows, (*arg4) = st->order,
			(*arg5) = st->row_batch, (*arg6) = st->group, (*index0) = 0, (*index1) = st->nsources));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_release(SiftAggState *arg0, void **arg1, void **arg2);
SiftStatus
sift_ca_release(SiftAggState *arg0, void **arg1, void **arg2)
{
	SiftAggState *st = (SiftAggState *)arg0;
	((*arg1) = st->gcx, (*arg2) = st->rcx, st->gcx = st->rcx = NULL, st->group = NULL,
	 (void)(st->row_batch = NULL));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_keys(void **arg0, void **arg1, void **arg2, void **arg3, int32 *index0,
							   int32 *index1);
SiftStatus
sift_ca_keys(void **arg0, void **arg1, void **arg2, void **arg3, int32 *index0, int32 *index1)
{
	SiftAggState *st = (SiftAggState *)(*arg0);
	(void)(((*arg0) = NULL, (*arg1) = st->spec, (*arg2) = st->rtkeys_cx,
			(*arg3) = st->css.ss.ps.state->es_query_cxt, (*index0) = 0, (*index1) = st->nsources));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_source_info(void **arg0, void **arg1, int32 *index0, int32 *index1, int32 *index2,
									  int32 input_s1);
SiftStatus
sift_ca_source_info(void **arg0, void **arg1, int32 *index0, int32 *index1, int32 *index2, int32 input_s1)
{
	SiftAggState *st = (SiftAggState *)(*arg0);
	(void)(((*arg0) = NULL, (*arg1) = (void *)st->sources[input_s1].spec, (*index0) = 0, (*index1) = 0,
			(*index2) = st->sources[input_s1].nrt));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_set_keys(SiftAggState *arg0, void *arg1);
SiftStatus
sift_ca_set_keys(SiftAggState *arg0, void *arg1)
{
	SiftAggState *st = (SiftAggState *)arg0;
	(void)(st->rtkeys_cx = (MemoryContext)arg1);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_sources(SiftAggState *arg0, void **arg1, int32 index1, SiftErrBuf *err);
SiftStatus
sift_ca_sources(SiftAggState *arg0, void **arg1, int32 index1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftAggState *st = (SiftAggState *)arg0;
		(st->nsources = index1, st->sources = palloc0(sizeof(SiftAggScanSrc) * Max(st->nsources, 1)),
		 (void)((*arg1) = st->spec));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_entered(SiftAggState *arg0);
SiftStatus
sift_ca_entered(SiftAggState *arg0)
{
	SiftAggState *st = (SiftAggState *)arg0;
	(void)(st->source_entered = true);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_scan_route(bool enabled, bool *deferred, SiftAggState *state);
SiftStatus
sift_ca_scan_route(bool enabled, bool *deferred, SiftAggState *state)
{
	*deferred = enabled && state->spec->route && state->spec->route->keys;
	if (*deferred)
		state->route_deferred = true;
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_avgs(SiftAggState *arg0, int32 index1);
SiftStatus
sift_ca_avgs(SiftAggState *arg0, int32 index1)
{
	SiftAggState *st = (SiftAggState *)arg0;
	(void)(st->path_avgs = index1);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_ran(SiftAggState *arg0, void *arg1, void *arg2);
SiftStatus
sift_ca_ran(SiftAggState *arg0, void *arg1, void *arg2)
{
	SiftAggState *st = (SiftAggState *)arg0;
	(st->ran = true, st->rcx = (MemoryContext)arg1, (void)(st->gcx = (MemoryContext)arg2));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_keep_ctx(bool *flag0, SiftAggState *arg0, EState *arg1, int32 index1);
SiftStatus
sift_ca_keep_ctx(bool *flag0, SiftAggState *arg0, EState *arg1, int32 index1)
{
	SiftAggState *st = (SiftAggState *)arg0;
	(st->sources[index1].keep.cx = ((EState *)arg1)->es_query_cxt,
	 (void)((*flag0) = sift_agg_spec_rows_fetch(st->spec)));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_skipped(bool *flag0, void **arg0, void **arg1, void **arg2, void **arg3,
								  uint64 *value0);
SiftStatus
sift_ca_skipped(bool *flag0, void **arg0, void **arg1, void **arg2, void **arg3, uint64 *value0)
{
	SiftAggState *st = (SiftAggState *)(*arg0);
	(void)(((*arg0) = NULL, (*arg1) = st->group, (*arg2) = st->spec, (*arg3) = st->gcx,
			(*value0) = st->stats.rows_skipped,
			(*flag0) = sift_agg_spec_rows_fetch(st->spec) || sift_agg_spec_rows_dim_fetch(st->spec)));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_totals(SiftAggState *arg0, Datum *arg1, bool *arg2);
SiftStatus
sift_ca_totals(SiftAggState *arg0, Datum *arg1, bool *arg2)
{
	SiftAggState *st = (SiftAggState *)arg0;
	(st->totals = (Datum *)arg1, (void)(st->totals_null = (bool *)arg2));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_values(void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, void **arg5,
								 void **arg6, void *input_p1);
SiftStatus
sift_ca_values(void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, void **arg5, void **arg6,
			   void *input_p1)
{
	SiftAggState *st = (SiftAggState *)(*arg0);
	(void)(((*arg0) = NULL, (*arg1) = NULL, (*arg2) = ((TupleTableSlot *)input_p1)->tts_values,
			(*arg3) = ((TupleTableSlot *)input_p1)->tts_isnull, (*arg4) = st->group, (*arg5) = st->totals,
			(*arg6) = st->totals_null));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_deferred(SiftAggState *arg0);
SiftStatus
sift_ca_deferred(SiftAggState *arg0)
{
	SiftAggState *st = (SiftAggState *)arg0;
	(void)(st->route_deferred = false);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_done(bool *flag0, void **arg0, void **arg1);
SiftStatus
sift_ca_done(bool *flag0, void **arg0, void **arg1)
{
	SiftAggState *st = (SiftAggState *)(*arg0);
	(void)(((*arg0) = NULL, (*arg1) = &st->stats, (*flag0) = st->ran));
	return SIFT_STATUS_OK;
}
