/*
 * agg/refuse/ - sift.explain_refusals and sift.explain_why: why a query kept the normal plan.
 *
 * sift.explain_why plans a SELECT without running it and reports, as the rows of the registry (refuse.h), whether the plan reads a sift_col index and, if not, why. With
 * sift.explain_refusals on the reasons are reported as a notice, and with sift.count_refusals they are counted in sift.stats(); EXPLAIN (SIFT) keeps them for the report of its plan.
 */
#include "postgres.h"

#include <math.h>

#include "access/tupdesc.h"
#include "access/table.h"
#include "access/xact.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "fmgr.h"
#include "funcapi.h"
#include "nodes/extensible.h"
#include "nodes/parsenodes.h"
#include "optimizer/optimizer.h"
#include "commands/defrem.h"
#include "commands/prepare.h"
#include "nodes/nodeFuncs.h"
#include "parser/parse_coerce.h"
#include "parser/parse_collate.h"
#include "parser/parse_expr.h"
#include "parser/parse_node.h"
#include "utils/plancache.h"
#include "tcop/tcopprot.h"
#include "utils/lsyscache.h"
#include "utils/builtins.h"
#include "utils/float.h"
#include "utils/guc.h"
#include "utils/memutils.h"
#include "utils/tuplestore.h"

#include "agg/plan_id.h"
#include "agg/refuse.h"
#include "agg/scope/scope.h"
#include "agg/stats.h"
#include "core/dispatch.h"
#include "core/limits.h"
#include "core/sift.h"
#include "core/steps.h"
#include "core/sql/api.h"


#include "agg/refuse/refuse_int.h"

PG_FUNCTION_INFO_V1(sift_agg_explain_why);

bool		sift_explain_refusals = false;
bool		sift_refuse_notice = false;
bool		sift_refuse_count = false;
bool		sift_refuse_explaining = false;
List	   *sift_refuse_explained = NULL;
MemoryContext sift_refuse_explain_cx = NULL;
Tuplestorestate *sift_refuse_why_store = NULL;
TupleDesc	sift_refuse_why_desc = NULL;
bool		sift_refuse_noticing = false;
MemoryContext sift_refuse_arms_cx = NULL;
MemoryContext sift_refuse_watched_cx = NULL;
List	   *sift_refuse_arms = NULL;
List	   *sift_refuse_trial_refusals = NULL;
int			sift_refuse_trial_depth = 0;
int			sift_refuse_cur_query_level = 1;

void
sift_refuse_set_explain(void)
{
	sift_explain_refusals = sift_refuse_notice || sift_refuse_count || sift_refuse_explaining;
}

void
sift_refuse_reset_arms_state(void) { sift_refuse_arms = sift_refuse_trial_refusals = NIL; sift_refuse_trial_depth = 0; sift_refuse_cur_query_level = 1; }

/* the context that holds the notes or the sift_refuse_arms is gone: whatever the end of the transaction did, nothing points into it */
static void
forget_cx(void *arg)
{
	if (arg == sift_refuse_explain_cx) { sift_refuse_explain_cx = NULL; sift_refuse_explained = NIL; sift_agg_preagg_used_reset(NULL); sift_refuse_explaining = false; }
	if (arg == sift_refuse_arms_cx) { sift_refuse_arms_cx = NULL; sift_refuse_reset_arms_state(); sift_refuse_noticing = false; }
	if (arg == sift_refuse_watched_cx) sift_refuse_watched_cx = NULL;
	sift_refuse_set_explain();
}

MemoryContext
sift_refuse_watched(void)
{
	MemoryContext cx = CurrentMemoryContext;
	MemoryContextCallback *cb;

	sift_xact_touch();
	if (cx == sift_refuse_watched_cx)
		return cx;
	cb = MemoryContextAlloc(cx, sizeof(MemoryContextCallback));
	*cb = (MemoryContextCallback) {.func = forget_cx, .arg = cx};
	MemoryContextRegisterResetCallback(cx, cb);
	return sift_refuse_watched_cx = cx;
}

/* the statement EXPLAIN (SIFT) was given to is planned: its refusals are kept until the plan is printed */
void
agg_explain_begin(void)
{
	sift_refuse_explaining = true; sift_refuse_explained = NIL; sift_refuse_reset_arms_state();
	sift_refuse_explain_cx = sift_refuse_arms_cx = sift_refuse_watched();
	sift_agg_preagg_used_reset(sift_refuse_explain_cx);
	sift_refuse_set_explain();
}

void
agg_refusals_begin(void)
{
	if (sift_refuse_explaining || sift_refuse_why_store != NULL || !(sift_refuse_notice || sift_refuse_count))
		return;
	sift_refuse_noticing = true; sift_refuse_reset_arms_state();
	sift_refuse_arms_cx = sift_refuse_watched();
}

void
agg_explain_planned(const PlannedStmt *ps)
{
	if (!sift_refuse_explaining && !sift_refuse_noticing)
		return;
	sift_refuse_why_arms(ps);
	sift_refuse_reset_arms_state(); sift_refuse_arms_cx = NULL; sift_refuse_explaining = sift_refuse_noticing = false;
	sift_refuse_set_explain();
}

/* the refusals of the plan for its report; the next statement starts with none */
List *
agg_explain_take(void)
{
	List	   *notes;

	agg_explain_planned(NULL);
	notes = sift_agg_preagg_used_reconcile(sift_refuse_explained, sift_refuse_explain_cx);
	sift_refuse_explained = NIL;
	sift_refuse_explain_cx = NULL;
	return notes;
}

/* an error in the middle of a plan leaves the list in a context that is gone */
static void
forget_arms(void)
{
	sift_refuse_explained = NIL; sift_agg_preagg_used_reset(NULL); sift_refuse_explaining = sift_refuse_noticing = false; sift_refuse_reset_arms_state();
	sift_refuse_explain_cx = sift_refuse_arms_cx = NULL;
	sift_refuse_set_explain();
}

static void
forget_arms_xact(XactEvent event, void *arg) { if (event == XACT_EVENT_ABORT) forget_arms(); }

static void
forget_arms_subxact(SubXactEvent event, SubTransactionId my_subid, SubTransactionId parent_subid, void *arg) { if (event == SUBXACT_EVENT_ABORT_SUB) forget_arms(); }

typedef bool (*PlanTest) (const Plan *p, Oid amoid);

/* an index, index-only or bitmap scan of the access method, or a node that aggregates from one */
static bool
reads_index(const Plan *p, Oid amoid)
{
	switch (nodeTag(p))
	{
		case T_IndexScan:
			return get_rel_relam(((const IndexScan *) p)->indexid) == amoid;
		case T_IndexOnlyScan:
			return get_rel_relam(((const IndexOnlyScan *) p)->indexid) == amoid;
		case T_BitmapIndexScan:
			return get_rel_relam(((const BitmapIndexScan *) p)->indexid) == amoid;
		case T_CustomScan:
			return sift_is_agg_scan((const CustomScan *) p);
		default:
			return false;
	}
}

static bool
agg_scan(const Plan *p, Oid amoid)
{
	return IsA(p, CustomScan) && sift_is_agg_scan((const CustomScan *) p);
}

static bool
aggregates(const Plan *p, Oid amoid)
{
	return IsA(p, Agg) || IsA(p, Group) || agg_scan(p, amoid);
}

/* does a node of the plan pass test anywhere, in a child, a subquery or an initplan? */
bool
plan_has(const Plan *p, const List *subplans, PlanTest test, Oid amoid)
{
	List	   *kids = NIL;

	if (p == NULL)
		return false;
	if (test(p, amoid))
		return true;
	switch (nodeTag(p))
	{
		case T_Append:
			kids = ((const Append *) p)->appendplans;
			break;
		case T_MergeAppend:
			kids = ((const MergeAppend *) p)->mergeplans;
			break;
		case T_BitmapAnd:
			kids = ((const BitmapAnd *) p)->bitmapplans;
			break;
		case T_BitmapOr:
			kids = ((const BitmapOr *) p)->bitmapplans;
			break;
		case T_SubqueryScan:
			if (plan_has(((const SubqueryScan *) p)->subplan, subplans, test, amoid))
				return true;
			break;
		case T_CustomScan:
			kids = ((const CustomScan *) p)->custom_plans;
			break;
		default:
			break;
	}
	foreach_ptr(Plan, k, kids)
		if (plan_has(k, subplans, test, amoid))
			return true;
	foreach_node(SubPlan, sp, p->initPlan)
		if (plan_has(list_nth(subplans, sp->plan_id - 1), subplans, test, amoid))
			return true;
	return plan_has(p->lefttree, subplans, test, amoid) || plan_has(p->righttree, subplans, test, amoid);
}

static bool
plan_stmt_reads_sift_index(const PlannedStmt *ps, Oid amoid)
{
	return plan_has(ps->planTree, ps->subplans, reads_index, amoid);
}

/* is a table of the statement a sift_table, or has it a sift_col index? */
static bool
tables_have_source(const PlannedStmt *ps, Oid amoid)
{
	foreach_node(RangeTblEntry, rte, ps->rtable)
	{
		Relation	rel;
		bool		found;

		if (rte->rtekind != RTE_RELATION)
			continue;
		rel = table_open(rte->relid, AccessShareLock);
		found = rel->rd_rel->relam == sift_catalog()->tbl_am;
		foreach_oid(ix, RelationGetIndexList(rel))
			found |= get_rel_relam(ix) == amoid;
		table_close(rel, AccessShareLock);
		if (found)
			return true;
	}
	return false;
}

static void
why_index_arm(RawStmt *raw, const char *sql, const PlannedStmt *ps, const Oid *ptypes, int nparams, ParamListInfo params)
{
	Oid			amoid = sift_catalog()->col_am;
	int			nest;
	PlannedStmt *again = NULL;

	if (!OidIsValid(amoid) || ps->commandType != CMD_SELECT)
		return;
	if (plan_has(ps->planTree, ps->subplans, aggregates, amoid) ? plan_has(ps->planTree, ps->subplans, agg_scan, amoid) : plan_stmt_reads_sift_index(ps, amoid))
	{
		sift_refuse_agg_report("index", AGG_REFUSE_NONE, NULL, true, ps->planTree->total_cost, -1);
		return;
	}
	if (!tables_have_source(ps, amoid))
	{
		sift_refuse_agg_report("index", AGG_REFUSE_NO_SOURCE, NULL, false, 0, -1);
		return;
	}
	if (plan_has(ps->planTree, ps->subplans, aggregates, amoid))
	{
		sift_refuse_agg_report(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_OTHER, NULL, false, 0, -1);
		return;
	}
	nest = NewGUCNestLevel();
	PG_TRY();
	{
		(void) set_config_option("enable_seqscan", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
		foreach_ptr(PlannedStmt, p2, pg_plan_queries(pg_analyze_and_rewrite_fixedparams(copyObject(raw), sql, ptypes, nparams, NULL), sql, CURSOR_OPT_PARALLEL_OK, params))
			if (p2->commandType == CMD_SELECT)
				again = p2;
	}
	PG_FINALLY();
	{
		AtEOXact_GUC(false, nest);
	}
	PG_END_TRY();
	if (again != NULL && plan_stmt_reads_sift_index(again, amoid))
		sift_refuse_agg_report("index", AGG_REFUSE_COST, NULL, false, again->planTree->total_cost, ps->planTree->total_cost);
	else
		sift_refuse_agg_report("index", AGG_REFUSE_WHERE, NULL, false, 0, -1);
}

static void
why_select(RawStmt *raw, const char *sql, const PlannedStmt *ps, const Oid *types, int ntypes, ParamListInfo params)
{
	ExecCheckPermissions(ps->rtable, ps->permInfos, true);
	why_scope_placed(ps);
	if (!sift_refuse_why_arms(ps) && tuplestore_tuple_count(sift_refuse_why_store) == 0)
		why_index_arm(raw, sql, ps, types, ntypes, params);
	why_scope_arm(ps);
}

Datum
sift_agg_explain_why(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	char	   *sql = text_to_cstring(PG_GETARG_TEXT_PP(0));
	bool		saved = sift_explain_refusals;
	List	   *trees = pg_parse_query(sql),
			   *queries;
	RawStmt    *raw,
			   *again_raw;

	if (list_length(trees) != 1 || !(IsA((raw = linitial_node(RawStmt, trees))->stmt, SelectStmt) || IsA(raw->stmt, ExecuteStmt)))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift.explain_why takes one SELECT statement or the EXECUTE of a prepared one"),
						errhint("Pass the text of a single SELECT, without a second statement; the SELECT of an INSERT, CREATE TABLE AS or a DELETE is explained by itself.")));
	InitMaterializedSRF(fcinfo, 0);
	PG_TRY();
	{
		sift_refuse_why_store = rsi->setResult;
		sift_refuse_why_desc = rsi->setDesc;
		const WhyLayout *layout = sift_refuse_why_layout_for(sift_refuse_why_desc->natts);

		sift_api_check_desc(sift_refuse_why_desc, layout->types, layout->natts, layout->natts);
		sift_refuse_arms_cx = CurrentMemoryContext;
		sift_refuse_arms = NIL;
		sift_explain_refusals = true;
		if (IsA(raw->stmt, ExecuteStmt))
			sift_agg_why_execute((const ExecuteStmt *) raw->stmt, sql, why_select);
		else
		{
			again_raw = copyObject(raw);	/* analysis rewrites the sub-selects of the tree in place */
			queries = pg_analyze_and_rewrite_fixedparams(raw, sql, NULL, 0, NULL);
			foreach_ptr(PlannedStmt, ps, pg_plan_queries(queries, sql, CURSOR_OPT_PARALLEL_OK, NULL))
				if (ps->commandType == CMD_SELECT)
					why_select(again_raw, sql, ps, NULL, 0, NULL);
		}
	}
	PG_FINALLY();
	{
		sift_explain_refusals = saved;
		sift_refuse_why_store = NULL;
		forget_arms();
	}
	PG_END_TRY();
	return (Datum) 0;
}

static void assign_notice(bool newval, void *extra) { sift_explain_refusals = newval || sift_refuse_count || sift_refuse_explaining; }
static void assign_count(bool newval, void *extra) { sift_explain_refusals = newval || sift_refuse_notice || sift_refuse_explaining; }

void
sift_agg_refuse_init(void)
{
	sift_xact_callback(forget_arms_xact, NULL);
	sift_subxact_callback(forget_arms_subxact, NULL);
	DefineCustomBoolVariable("sift.explain_refusals",
							 "Reports as a notice why a query kept the normal plan instead of Custom Scan (SiftAgg): the first reason each candidate path gave up for.",
							 NULL, &sift_refuse_notice, false, PGC_USERSET, 0, NULL, assign_notice, NULL);
	DefineCustomBoolVariable("sift.count_refusals",
							 "Counts in sift.stats() why queries kept the normal plan (refused.<slug>, limit.<id>), without the notice of sift.explain_refusals.",
							 NULL, &sift_refuse_count, false, PGC_SUSET, 0, NULL, assign_count, NULL);
}

void
sift_agg_arm_refused_cat(const char *arm, AggRefusal why, SiftAggRefusalCat cat, const char *detail)
{
	ArmPrice   *a;
	if (!sift_refuse_noting_arms())
		return;
	a = arm_of(arm);
	if (a->why != AGG_REFUSE_NONE && a->detail != NULL)
		return;
	a->why = why;
	a->detail = MemoryContextStrdup(sift_refuse_arms_cx, detail != NULL ? psprintf("%s: %s", sift_agg_refusal_cat_name(cat), detail) : sift_agg_refusal_cat_name(cat));
	a->of_shape = false;
	a->why_rows = INFINITY;
}

/* The row i (from 1) of the registry for sift.help(); false past the last */
