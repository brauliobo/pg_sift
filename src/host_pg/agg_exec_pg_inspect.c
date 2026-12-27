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
#include "agg/first/ffi.h"
#include "agg/fuse/ffi.h"
#include "agg/group/ffi.h"
#include "agg/join/ffi.h"
#include "agg/order/ffi.h"
#include "agg/osa/ffi.h"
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
#include "core/shm/ffi.h"
#include "host_pg/plan_bridge.h"
typedef struct ExprRewrite
{
	uint32 mode;
	Index relid;
	void *source;
} ExprRewrite;
typedef struct PlanWalk
{
	uint32 mode;
	void *nodes;
	uint64 loops;
} PlanWalk;
static Node *
ca_mut_m(Node *n, ExprRewrite *c)
{
	if (!n)
		return NULL;
	if ((c->mode == 0 && IsA(n, Var)) || (c->mode == 1 && IsA(n, Var) && ((Var *)n)->varno == INDEX_VAR))
	{
		Var *v = copyObject((Var *)n);
		if (c->mode == 0 && v->varlevelsup == 0 && v->varno == c->relid)
			v->varno = v->varnosyn = 1;
		else if (c->mode == 1)
			v->varno = v->varnosyn = 1,
			v->varattnosyn = v->varattno =
				c->source ? ((Relation)c->source)->rd_index->indkey.values[v->varattno - 1] : v->varattno;
		return (Node *)v;
	}
	if ((c->mode == 1 && IsA(n, Param)) ||
		(c->mode == 2 && IsA(n, Param) && ((const Param *)n)->paramkind == PARAM_EXEC))
	{
		Param *p = copyObject((Param *)n);
		return p->paramkind = PARAM_EXTERN, p->paramid += c->mode == 2, (Node *)p;
	}
	if (c->mode == 2 && IsA(n, PlaceHolderVar))
		return ca_mut_m((Node *)((PlaceHolderVar *)n)->phexpr, c);
	if (c->mode == 3 && (IsA(n, IntList) || IsA(n, OidList) || IsA(n, XidList)))
		return copyObject(n);
	if (c->mode == 3 && IsA(n, Param) && ((const Param *)n)->paramkind == PARAM_EXTERN)
	{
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
static bool
ca_ps_walk_w(PlanState *ps, PlanWalk *c)
{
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

extern SiftStatus sift_ca_explain(bool *flag0, bool *flag1, bool *flag2, bool *flag3, void **arg0,
								  void **arg1, void **arg2);
SiftStatus
sift_ca_explain(bool *flag0, bool *flag1, bool *flag2, bool *flag3, void **arg0, void **arg1, void **arg2)
{
	ExplainState *es = (ExplainState *)(*arg0);
	((*arg0) = NULL, (*arg1) = es->deparse_cxt, (*arg2) = es->rtable,
	 (*flag0) = es->format == EXPLAIN_FORMAT_TEXT, (*flag1) = es->verbose, (*flag2) = es->analyze,
	 (*flag3) = sift_explain_wanted(es));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_deparse(bool flag0, PlannerInfo *arg0, Node *arg1, void **arg2, SiftErrBuf *err);
SiftStatus
sift_ca_deparse(bool flag0, PlannerInfo *arg0, Node *arg1, void **arg2, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		PlannerInfo *r = (PlannerInfo *)arg0;
		PlannedStmt st = {.type = T_PlannedStmt,
						  .rtable = r->parse->rtable,
						  .subplans = r->glob ? r->glob->subplans : NIL,
						  .paramExecTypes = r->glob ? r->glob->paramExecTypes : NIL};
		ExprRewrite m = {.mode = 2};
		(*arg2) = deparse_expression(ca_mut_m((Node *)arg1, &m),
									 deparse_context_for_plan_tree(
										 &st, select_rtable_names_for_explain(
												  st.rtable, bms_add_range(NULL, 1, list_length(st.rtable)))),
									 flag0, false);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_context(bool flag0, ExplainState *arg0, CustomScanState *arg1, void **arg2,
								  uint32 oid1, SiftErrBuf *err);
SiftStatus
sift_ca_context(bool flag0, ExplainState *arg0, CustomScanState *arg1, void **arg2, uint32 oid1,
				SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		(*arg2) =
			flag0 ? (void *)set_deparse_context_plan(((ExplainState *)arg0)->deparse_cxt,
													 ((CustomScanState *)arg1)->ss.ps.plan, (List *)(*arg2))
				  : (void *)deparse_context_for(arg0 ? RelationGetRelationName((Relation)arg0)
													 : get_rel_name(oid1),
												arg0 ? RelationGetRelid((Relation)arg0) : oid1);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_rewrite(bool flag0, bool flag1, bool flag2, bool flag3, Node *arg0, List *arg1,
								  void *arg2, void **arg3, uint32 oid1, uint32 oid2, SiftErrBuf *err);
SiftStatus
sift_ca_rewrite(bool flag0, bool flag1, bool flag2, bool flag3, Node *arg0, List *arg1, void *arg2,
				void **arg3, uint32 oid1, uint32 oid2, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		ExprRewrite m = {oid1, oid2, arg2};
		Node *n = flag1 ? ca_mut_m((Node *)arg0, &m) : (Node *)arg0;
		(*arg3) = flag2	  ? (void *)n
				  : flag3 ? (void *)nodeToString(n)
						  : (void *)deparse_expression(n, (List *)arg1, flag0, false);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_cut(Node *arg0, List *arg1, void **arg2, SiftErrBuf *err);
SiftStatus
sift_ca_cut(Node *arg0, List *arg1, void **arg2, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		StringInfoData b;
		initStringInfo(&b);
		appendStringInfoString(&b, deparse_expression((Node *)arg0, (List *)arg1, true, false));
		sift_agg_cut_desc(&b, (const Aggref *)arg0);
		(*arg2) = b.data;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_step(bool flag0, int64 *num0, void **arg0, void **arg1, void **arg2,
							   SiftErrBuf *err);
SiftStatus
sift_ca_step(bool flag0, int64 *num0, void **arg0, void **arg1, void **arg2, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		const Var *col = NULL;
		bool loc = false;
		List *vs = flag0 ? NIL : pull_var_clause((Node *)(*arg0), 0);
		int64 st = flag0 ? sift_agg_bq_step((const Expr *)(*arg0))
				   : vs	 ? sift_agg_calendar_step((const Node *)(*arg0), ((const Var *)linitial(vs))->varno,
												  &col, &loc)
						 : 0;
		((*arg0) = NULL, (*arg1) = vs ? linitial(vs) : NULL,
		 (*arg2) = st > 0 ? (void *)sift_agg_step_text(st) : NULL, (*num0) = st);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_walk(void **arg0, void **arg1, void **arg2, uint64 *value0, uint32 oid1,
							   SiftErrBuf *err);
SiftStatus
sift_ca_walk(void **arg0, void **arg1, void **arg2, uint64 *value0, uint32 oid1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		PlanWalk w = {oid1, (*arg1), 0};
		(void)(oid1 == 2 ? planstate_tree_walker((PlanState *)(*arg0), ca_ps_walk_w, &w)
						 : ca_ps_walk_w((PlanState *)(*arg0), &w));
		((*arg0) = NULL, (*arg1) = NULL, (*arg2) = w.nodes, (*value0) = w.loops);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_alias(void **arg0, void **arg1, void **arg2, int32 index0, uint32 *oid0,
								uint32 *oid1);
SiftStatus
sift_ca_alias(void **arg0, void **arg1, void **arg2, int32 index0, uint32 *oid0, uint32 *oid1)
{
	const RangeTblEntry *rte = rt_fetch(index0, ((ExplainState *)(*arg1))->rtable);
	((*arg0) = NULL, (*arg1) = NULL, (*arg2) = rte->eref->aliasname, (*oid0) = 0,
	 (*oid1) = (uint32)rte->rtekind);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_reads(PlanState *arg0, uint64 *value0, uint64 *value1, uint64 *value2,
								uint64 *value3, SiftErrBuf *err);
SiftStatus
sift_ca_reads(PlanState *arg0, uint64 *value0, uint64 *value1, uint64 *value2, uint64 *value3,
			  SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftLookupReads r = {0};
		sift_lookup_reads((PlanState *)arg0, &r);
		((*value0) = r.read, (*value1) = r.loaded, (*value2) = r.index_scans, (*value3) = r.probes);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_param(bool *flag0, bool *flag1, void *arg0, const Param *arg1, uint64 *value0,
								SiftErrBuf *err);
SiftStatus
sift_ca_param(bool *flag0, bool *flag1, void *arg0, const Param *arg1, uint64 *value0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		ParamListInfo pl = (ParamListInfo)arg0;
		const Param *p = (const Param *)arg1;
		ParamExternData ws;
		const ParamExternData *prm =
			(pl && p->paramkind == PARAM_EXTERN && p->paramid >= 1 && p->paramid <= pl->numParams)
				? (pl->paramFetch ? pl->paramFetch(pl, p->paramid, false, &ws) : &pl->params[p->paramid - 1])
				: NULL;
		bool ok = prm && prm->ptype == p->paramtype;
		((*value0) = ok ? (uint64)prm->value : 0, (*flag0) = ok, (*flag1) = ok && prm->isnull);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_array(bool *flag0, void **arg0, void **arg1, void **arg2, void **arg3,
								int32 *index0, uint32 oid1, SiftErrBuf *err);
SiftStatus
sift_ca_array(bool *flag0, void **arg0, void **arg1, void **arg2, void **arg3, int32 *index0, uint32 oid1,
			  SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		const int64 *vals = NULL;
		int n = 0;
		bool ok =
			sift_agg_array_ints(CurrentMemoryContext, (const Node *)(*arg0), oid1, (ParamListInfo)(*arg1),
								(*arg2) ? ((SiftAggInput *)(*arg2))->estate : NULL, false, &vals, &n);
		((*arg0) = NULL, (*arg1) = NULL, (*arg2) = NULL, (*arg3) = (void *)vals, (*index0) = n,
		 (*flag0) = ok);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_restriction(bool *flag0, bool *flag1, bool *flag2, void **arg0, void **arg1,
									  void **arg2, uint64 *value0, bool input_b0);
SiftStatus
sift_ca_restriction(bool *flag0, bool *flag1, bool *flag2, void **arg0, void **arg1, void **arg2,
					uint64 *value0, bool input_b0)
{
	const Node *n = (const Node *)(*arg0);
	((*arg0) = NULL,
	 (*arg1) = n && IsA(n, RestrictInfo) ? (void *)((const RestrictInfo *)n)->clause : (void *)n,
	 (*arg2) = n && input_b0 ? nodeToString(n) : NULL,
	 (*value0) = n && IsA(n, Const) ? (uint64)((const Const *)n)->constvalue : 0, (*flag0) = false,
	 (*flag1) = n && (IsA(n, CaseWhen) || IsA(n, ArrayExpr)), (*flag2) = n && IsA(n, CaseWhen));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_integer(int64 *num0, uint64 value0, uint32 oid1, SiftErrBuf *err);
SiftStatus
sift_ca_integer(int64 *num0, uint64 value0, uint32 oid1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		(void)((*num0) = sift_int_key(oid1, (Datum)value0));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_add_var(SiftAggInput *arg0, const Var *arg1, int32 *index0, int32 *index1,
								  SiftErrBuf *err);
SiftStatus
sift_ca_add_var(SiftAggInput *arg0, const Var *arg1, int32 *index0, int32 *index1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		(void)((*index0) = sift_agg_input_add_var((SiftAggInput *)arg0, (const Var *)arg1),
			   (*index1) = (*index0) >= 0 ? ((SiftAggInput *)arg0)->col[(*index0)].scale : 0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_ranges(bool *flag0, void *arg0, const Node *arg1, void *arg2, SiftAggInput *arg3,
								 SiftAggRangeSet *arg4, uint32 oid1, SiftErrBuf *err);
SiftStatus
sift_ca_ranges(bool *flag0, void *arg0, const Node *arg1, void *arg2, SiftAggInput *arg3,
			   SiftAggRangeSet *arg4, uint32 oid1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		(void)((*flag0) = sift_agg_periodic_ranges((MemoryContext)arg0, (const Node *)arg1, (Index)oid1,
												   (ParamListInfo)arg2, (SiftAggInput *)arg3,
												   (SiftAggRangeSet *)arg4));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_session(bool *flag0, bool *flag1, bool *flag2, bool *flag3, bool *flag4,
								  bool *flag5, void *input_p0, int32 input_s0, SiftErrBuf *err);
SiftStatus
sift_ca_session(bool *flag0, bool *flag1, bool *flag2, bool *flag3, bool *flag4, bool *flag5, void *input_p0,
				int32 input_s0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		((*flag0) = input_s0 == 0 ? sift_agg_session_dependent((Node *)input_p0) : false,
		 (*flag1) =
			 input_s0 == 1 ? sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *)input_p0) : false,
		 (*flag2) = input_s0 == 2 ? sift_agg_fuse_expr_may_raise(NULL, (const Node *)input_p0) : false,
		 (*flag3) = false, (*flag4) = false,
		 (*flag5) = input_s0 == 3	? (!agg_node_quiet((Node *)input_p0) ||
									   agg_node_has_extern_param((const Node *)input_p0))
					: input_s0 == 4 ? !agg_node_quiet((Node *)input_p0)
									: false);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_planstate(bool *flag0, bool *flag1, bool *flag2, bool *flag3, bool *flag4,
									double *cost0, void **arg0, void **arg1, void **arg2, void **arg3,
									void **arg4, void **arg5, void **arg6, void **arg7, int32 *index0,
									SiftErrBuf *err);
SiftStatus
sift_ca_planstate(bool *flag0, bool *flag1, bool *flag2, bool *flag3, bool *flag4, double *cost0, void **arg0,
				  void **arg1, void **arg2, void **arg3, void **arg4, void **arg5, void **arg6, void **arg7,
				  int32 *index0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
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
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_children(bool *flag0, bool *flag1, bool *flag2, bool *flag3, void **arg0,
								   void **arg1, void **arg2, void **arg3, void **arg4, void **arg5,
								   int32 *index0, uint32 *oid0, uint32 *oid1, uint32 *oid2, void *input_p6,
								   SiftErrBuf *err);
SiftStatus
sift_ca_children(bool *flag0, bool *flag1, bool *flag2, bool *flag3, void **arg0, void **arg1, void **arg2,
				 void **arg3, void **arg4, void **arg5, int32 *index0, uint32 *oid0, uint32 *oid1,
				 uint32 *oid2, void *input_p6, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		PlanState *ps = (PlanState *)(*arg0);
		const Plan *p = 1 <= 1 ? ps->plan : NULL;
		void *bis_q = NULL;
		if (IsA(p, BitmapIndexScan))
		{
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
		 (*arg2) = (IsA(ps, ScanState) || IsA(ps, SeqScanState) || IsA(ps, IndexScanState) ||
					IsA(ps, IndexOnlyScanState) || IsA(ps, BitmapHeapScanState))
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
				   : (IsA(p, Gather) || IsA(p, GatherMerge) || IsA(p, Agg) || IsA(p, Unique) ||
					  IsA(p, Sort) || IsA(p, IncrementalSort) || IsA(p, Material) || IsA(p, Memoize) ||
					  IsA(p, Result) || IsA(p, Hash))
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
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_predicate(bool *flag0, void **arg0, void **arg1, void **arg2, void **arg3,
									void **arg4, void **arg5, int32 *index0, int32 *index1, uint32 *oid0,
									uint32 *oid1, uint32 *oid2, SiftErrBuf *err);
SiftStatus
sift_ca_predicate(bool *flag0, void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, void **arg5,
				  int32 *index0, int32 *index1, uint32 *oid0, uint32 *oid1, uint32 *oid2, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Relation h = (Relation)(*arg0), bt = (Relation)(*arg1);
		TupleDesc d = RelationGetDescr(h);
		*(RelFileLocator *)(*arg4) = h->rd_locator;
		*(RelFileLocator *)(*arg5) = bt->rd_locator;
		((*arg0) = NULL, (*arg1) = NULL, (*arg2) = RelationGetIndexPredicate(bt), (*arg3) = d, (*oid0) = 0,
		 (*oid1) = d->tdtypeid, (*oid2) = (uint32)(d->constr ? d->constr->num_defval : 0),
		 (*index0) = d->natts, (*index1) = d->tdtypmod,
		 (*flag0) = h->rd_rel->relkind == RELKIND_RELATION && h->rd_rel->relam == HEAP_TABLE_AM_OID &&
					bt->rd_rel->relam == BTREE_AM_OID && bt->rd_index->indisvalid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_attr(bool *flag0, bool *flag1, bool *flag2, bool *flag3, void *arg0, int32 *index0,
							   int32 *index1, uint32 *oid0, uint32 *oid1, uint32 *oid2, uint32 *oid3,
							   uint32 *oid4);
SiftStatus
sift_ca_attr(bool *flag0, bool *flag1, bool *flag2, bool *flag3, void *arg0, int32 *index0, int32 *index1,
			 uint32 *oid0, uint32 *oid1, uint32 *oid2, uint32 *oid3, uint32 *oid4)
{
	Form_pg_attribute fa = TupleDescAttr((TupleDesc)arg0, (*index0));
	((*oid0) = 0, (*oid1) = fa->atttypid, (*oid2) = fa->attcollation, (*oid3) = (uint8)fa->attgenerated,
	 (*oid4) = (uint8)fa->attidentity, (*index0) = 0, (*index1) = fa->atttypmod, (*flag0) = fa->attnotnull,
	 (*flag1) = fa->attisdropped, (*flag2) = fa->atthasdef, (*flag3) = fa->atthasmissing);
	return SIFT_STATUS_OK;
}
