/* check-memory: allow-allocs statement/planner/scan leaf primitives only */
#include "postgres.h"
#include "access/table.h"
#include "catalog/pg_aggregate_d.h"
#include "executor/nodeIndexscan.h"
#include "optimizer/appendinfo.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/planmain.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "partitioning/partdesc.h"
#include "partitioning/partprune.h"
#include "rewrite/rewriteManip.h"
#include "utils/datum.h"
#include "utils/partcache.h"
#include "utils/selfuncs.h"
#include "utils/spccache.h"
#include "utils/typcache.h"

#include "agg/ffi.h"
#include "agg/cost/ffi.h"
#include "agg/exec/int.h"
#include "agg/join/ffi.h"
#include "agg/plan/ffi.h"
#include "agg/scope/ffi.h"
#include "agg/two/ffi.h"
#include "agg/unnest/cells_two.h"
#include "agg/unnest/ffi.h"
#include "core/sift.h"
#include "host_pg/ffi_pg.h"

static inline void
sift_agg_release_src_cx(SiftAggSource **src, MemoryContext *cx)
{
	if (*src != NULL)
	{
		(*src)->close(*src);
		*src = NULL;
	}
	if (*cx != NULL)
	{
		MemoryContextDelete(*cx);
		*cx = NULL;
	}
}


typedef struct SipEmitReq
{
	AttrNumber *attnos;
	Datum *fvals;
	bool *fnull;
	int *slots;
	SiftAggInCol *cols;
	uint64 *fetches;
	int nattrs;
} SipEmitReq;
typedef struct RsCScanState
{
	CustomScanState css;
	void *rs;
} RsCScanState;

static bool
has_exec_param_w(Node *n, void *ctx)
{
	return n != NULL && ((IsA(n, Param) && ((const Param *)n)->paramkind != PARAM_EXTERN) ||
						 expression_tree_walker(n, has_exec_param_w, ctx));
}

extern void sift_scan_pg_fallback(SiftAggState *state);
void
sift_scan_pg_fallback(SiftAggState *state)
{
	const CustomScan *plan = (const CustomScan *)state->css.ss.ps.plan;
	if (state->par != NULL || state->spec->ext != NULL)
	{
		if (state->pg_fallback == NULL)
			state->pg_fallback =
				ExecInitNode(llast(plan->custom_plans), state->css.ss.ps.state, state->eflags);
		state->fallback = state->pg_fallback;
	}
	else
	{
		if (state->css.custom_ps == NIL)
			state->css.custom_ps =
				list_make1(ExecInitNode(llast(plan->custom_plans), state->css.ss.ps.state, state->eflags));
		state->fallback = linitial(state->css.custom_ps);
	}
}

extern void sift_scan_pg_detach(PlanState *ps);
void
sift_scan_pg_detach(PlanState *ps)
{
	while (ps != NULL && IsA(ps, SubqueryScanState))
		ps = ((SubqueryScanState *)ps)->subplan;
	if (ps != NULL && IsA(ps, NestLoopState) && outerPlanState(ps) != NULL &&
		IsA(outerPlanState(ps), CustomScanState) &&
		sift_has_agg_spec((const CustomScan *)outerPlanState(ps)->plan))
		((SiftAggState *)outerPlanState(ps))->arm.detached = true;
}

extern uint64 sift_scan_pg_relation(PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte, Index *id,
									List **quals);
uint64
sift_scan_pg_relation(PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte, Index *id, List **quals)
{
	Bitmapset *attrs = NULL;
	int first;
	foreach_node (RestrictInfo, r, rel->baserestrictinfo)
	{
		pull_varattnos((Node *)r->clause, rel->relid, &attrs);
	}
	pull_varattnos((Node *)rel->reltarget->exprs, rel->relid, &attrs);
	first = bms_next_member(attrs, -1);
	*id = rel->relid;
	*quals = rel->baserestrictinfo;
	return (uint64)sift_enable_agg | ((uint64)sift_enable_col_scan << 1) | ((uint64)enable_indexscan << 2) |
		   ((uint64)sift_planning_without_sift_agg << 3) | ((uint64)(rte->rtekind == RTE_RELATION) << 4) |
		   ((uint64)(rel->reloptkind == RELOPT_BASEREL) << 5) |
		   ((uint64)(rel->baserestrictinfo != NIL) << 6) |
		   ((uint64)(root->rowMarks != NIL || root->parse->rowMarks != NIL) << 7) |
		   ((uint64)(root->parse->resultRelation == rel->relid) << 8) |
		   ((uint64)(root->parse->hasAggs || root->parse->groupClause != NIL ||
					 root->parse->groupingSets != NIL || root->parse->distinctClause != NIL)
			<< 9) |
		   ((uint64)sift_agg_base_rel_ok(root, rel) << 10) |
		   ((uint64)(first >= 0 && first < -FirstLowInvalidHeapAttributeNumber) << 11);
}

extern bool sift_scan_pg_clause(PlannerInfo *root, RestrictInfo *ri, SiftAggInput *input,
								const SiftAggInput *source, Index id, Expr **clause, Node **batch);
bool
sift_scan_pg_clause(PlannerInfo *root, RestrictInfo *ri, SiftAggInput *input, const SiftAggInput *source,
					Index id, Expr **clause, Node **batch)
{
	SiftAggVexpr vx;
	SiftAggInput probe = *input;
	if (ri->pseudoconstant || ri->security_level || contain_volatile_functions((Node *)ri->clause) ||
		contain_subplans((Node *)ri->clause) || has_exec_param_w((Node *)ri->clause, NULL) ||
		agg_node_may_raise((Node *)ri->clause))
		return false;
	*clause = ri->clause;
	if (sift_agg_vexpr_quals(CurrentMemoryContext, list_make1(ri->clause), id, NULL, &probe, &vx))
	{
		*input = probe;
		return true;
	}
	*batch = copyObject((Node *)ri->clause);
	ChangeVarNodes(*batch, id, SIFT_AGG_BQ_RELID, 0);
	return sift_agg_bq_plan_ok(root, source, (Expr *)*batch);
}

extern int sift_scan_pg_value(SiftAggInput *input, Index relid, AttrNumber att, Oid typid, int typmod,
							  Oid collid);
int
sift_scan_pg_value(SiftAggInput *input, Index relid, AttrNumber att, Oid typid, int typmod, Oid collid)
{
	return sift_agg_input_add_value(input, makeVar(relid, att, typid, typmod, collid, 0));
}

extern AttrNumber *sift_scan_pg_attrs(RelOptInfo *rel, Oid heapoid, int *count);
AttrNumber *
sift_scan_pg_attrs(RelOptInfo *rel, Oid heapoid, int *count)
{
	Relation heap = table_open(heapoid, NoLock);
	AttrNumber *atts = palloc_array(AttrNumber, Max(RelationGetNumberOfAttributes(heap), 1));
	*count = sift_agg_sip_read_attrs(
		heap, list_make2(rel->reltarget->exprs, extract_actual_clauses(rel->baserestrictinfo, false)),
		rel->relid, atts);
	table_close(heap, NoLock);
	return atts;
}

extern void sift_scan_pg_price(PlannerInfo *root, RelOptInfo *rel, const SiftAggRelSource *src, List *quals,
							   List *pushed, bool cover, double *c);
void
sift_scan_pg_price(PlannerInfo *root, RelOptInfo *rel, const SiftAggRelSource *src, List *quals, List *pushed,
				   bool cover, double *c)
{
	if (cover)
		sift_agg_scan_price(root, rel, src->ix, 0, quals, &c[0], &c[1]);
	else
	{
		PathTarget empty = {.exprs = NIL};
		RelOptInfo filt = *rel;
		filt.reltarget = &empty;
		c[10] = list_length(pushed) == list_length(rel->baserestrictinfo)
					? rel->rows
					: clamp_row_est(rel->tuples *
									clauselist_selectivity(root, pushed, rel->relid, JOIN_INNER, NULL));
		sift_agg_scan_price(root, &filt, src->ix, 0, quals, &c[0], &c[1]);
		get_tablespace_page_costs(rel->reltablespace, &c[13], NULL);
		c[11] = sift_agg_fetch_cost(false);
		c[12] = sift_agg_cold_share(rel->pages);
	}
	c[2] = rel->reltarget->cost.startup;
	c[3] = rel->reltarget->cost.per_tuple;
	c[4] = rel->baserestrictcost.startup;
	c[5] = rel->baserestrictcost.per_tuple;
	c[6] = cpu_tuple_cost;
	c[7] = cpu_operator_cost;
	c[8] = rel->rows;
	c[9] = (double)rel->pages;
}

extern void sift_scan_pg_add(RelOptInfo *rel, Oid oid, Index id, bool cover, List *vector, List *batch,
							 double startup, double total);
void
sift_scan_pg_add(RelOptInfo *rel, Oid oid, Index id, bool cover, List *vector, List *batch, double startup,
				 double total)
{
	sift_agg_add_path(rel, &sift_agg_col_scan_path_methods, startup, total, rel->rows, NIL,
					  list_make3(list_make3_int((int)oid, (int)id, (int)cover), vector, batch), NIL);
}

extern Plan *sift_scan_pg_plan(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist,
							   List *clauses);
Plan *
sift_scan_pg_plan(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses)
{
	CustomScan *scan =
		sift_agg_sip_plan_init(rel, best, tlist, clauses, &sift_agg_col_scan_plan_methods, 1, 2);
	if (best->custom_private != NIL && linitial(best->custom_private) != NIL)
		root->glob->relationOids =
			lappend_oid(root->glob->relationOids, (Oid)linitial_int(linitial(best->custom_private)));
	return &scan->scan.plan;
}

extern MemoryContext sift_scan_pg_begin(RsCScanState *cs, EState *estate, List **priv, AttrNumber **atts,
										int *count, Datum **values, bool **nulls);
MemoryContext
sift_scan_pg_begin(RsCScanState *cs, EState *estate, List **priv, AttrNumber **atts, int *count,
				   Datum **values, bool **nulls)
{
	const CustomScan *plan = (const CustomScan *)cs->css.ss.ps.plan;
	sift_agg_sip_begin_attrs(cs->css.ss.ss_currentRelation, plan, atts, count, values, nulls);
	*priv = plan->custom_private;
	return estate->es_query_cxt;
}

extern MemoryContext sift_scan_pg_open(RsCScanState *cs, SiftAggInput *input, List *vector, Node *raw,
									   Oid indexoid, Index relid, List **batch, SiftAggVexpr **expr,
									   Oid *heapoid);
MemoryContext
sift_scan_pg_open(RsCScanState *cs, SiftAggInput *input, List *vector, Node *raw, Oid indexoid, Index relid,
				  List **batch, SiftAggVexpr **expr, Oid *heapoid)
{
	EState *estate = cs->css.ss.ps.state;
	Relation source = sift_agg_source_open(indexoid, false, AccessShareLock, input);
	MemoryContext cx = sift_mem_allocset_create(estate->es_query_cxt, "sift col scan");
	sift_agg_source_enter(source, false, estate->es_snapshot);
	sift_agg_source_close(source, false, NoLock);
	if (raw)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);
		*batch = (List *)sift_agg_bind_param_node(raw, estate->es_param_list_info);
		MemoryContextSwitchTo(old);
	}
	if (vector)
	{
		*expr = MemoryContextAllocZero(cx, sizeof(SiftAggVexpr));
		SIFT_INVARIANT(sift_agg_vexpr_quals(cx, vector, relid, estate->es_param_list_info, input, *expr),
					   "columnar scan vexpr quals of index %u failed to compile", indexoid);
	}
	*heapoid = RelationGetRelid(cs->css.ss.ss_currentRelation);
	sift_agg_input_bind(input, estate);
	return cx;
}

extern TupleTableSlot *sift_scan_pg_emit(RsCScanState *cs, SipEmitReq *req, SiftAggSource *src,
										 SiftAggBatch *batch, uint16 *pos);
TupleTableSlot *
sift_scan_pg_emit(RsCScanState *cs, SipEmitReq *req, SiftAggSource *src, SiftAggBatch *batch, uint16 *pos)
{
	return sift_agg_sip_emit_row(cs->css.ss.ss_ScanTupleSlot, src, batch, pos, req->attnos, req->nattrs,
								 req->fvals, req->fnull, req->slots, req->cols,
								 cs->css.ss.ps.ps_ExprContext->ecxt_per_tuple_memory, req->fetches);
}

extern void sift_scan_pg_release(SiftAggSource **src, MemoryContext *ctx, CustomScanState *node, bool rescan);
void
sift_scan_pg_release(SiftAggSource **src, MemoryContext *ctx, CustomScanState *node, bool rescan)
{
	sift_agg_release_src_cx(src, ctx);
	if (rescan)
		sift_cscan_rescan(node);
}
