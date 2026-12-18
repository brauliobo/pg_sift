/*
 * agg/refuse_exec.c - parameter evaluation for sift.explain_why('EXECUTE ...')
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "commands/prepare.h"
#include "executor/executor.h"
#include "fmgr.h"
#include "funcapi.h"
#include "nodes/nodeFuncs.h"
#include "parser/parse_coerce.h"
#include "parser/parse_collate.h"
#include "parser/parse_expr.h"
#include "parser/parse_node.h"
#include "utils/builtins.h"
#include "utils/guc.h"
#include "utils/plancache.h"
#include "utils/tuplestore.h"

#include "agg/refuse.h"
#include "core/sql/api.h"
#include "core/steps.h"

PG_FUNCTION_INFO_V1(sift_agg_refusal_slugs);

/* The values of the EXECUTE for the parameters of the prepared statement, as commands/prepare.c evaluates them (that function is not exported) */
static ParamListInfo
sift_agg_why_params(ParseState *pstate, const PreparedStatement *entry, List *given, EState *estate)
{
	const Oid  *types = entry->plansource->param_types;
	List	   *exprs = copyObject(given);
	ParamListInfo params;
	ExprContext *econtext;
	int			i = 0;
	ListCell   *lc;

	if (list_length(exprs) != entry->plansource->num_params)
		ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("wrong number of parameters for prepared statement \"%s\"", entry->stmt_name),
						errdetail("Expected %d parameters but got %d.", entry->plansource->num_params, list_length(exprs))));
	params = makeParamList(entry->plansource->num_params);
	foreach(lc, exprs)
	{
		Node	   *expr = transformExpr(pstate, lfirst(lc), EXPR_KIND_EXECUTE_PARAMETER);
		Oid			given_type = exprType(expr);

		expr = coerce_to_target_type(pstate, expr, given_type, types[i], -1, COERCION_ASSIGNMENT, COERCE_IMPLICIT_CAST, -1);
		if (expr == NULL)
			ereport(ERROR, (errcode(ERRCODE_DATATYPE_MISMATCH), errmsg("parameter $%d of type %s cannot be coerced to the expected type %s", i + 1,
							format_type_be(given_type), format_type_be(types[i])), parser_errposition(pstate, exprLocation(lfirst(lc)))));
		assign_expr_collations(pstate, expr);
		lfirst(lc) = ExecPrepareExpr((Expr *) expr, estate);
		i++;
	}
	econtext = GetPerTupleExprContext(estate);
	i = 0;
	foreach(lc, exprs)
	{
		bool		isnull;

		params->params[i].value = ExecEvalExprSwitchContext((ExprState *) lfirst(lc), econtext, &isnull);
		params->params[i].isnull = isnull;
		params->params[i].pflags = PARAM_FLAG_CONST;
		params->params[i].ptype = types[i];
		i++;
	}
	return params;
}

/*
 * EXECUTE of a prepared SELECT: planned for the values it is given (a custom plan, so that the planner runs and the reasons are recorded, whatever plan_cache_mode says), the way the
 * statement runs on its next execution. A statement without parameters is given an empty list of them: PostgreSQL reuses its generic plan when it is given none.
 */
void
sift_agg_why_execute(const ExecuteStmt *es, const char *sql, SiftAggWhySelectFn on_select)
{
	PreparedStatement *entry = FetchPreparedStatement(es->name, true);
	CachedPlanSource *psrc = entry->plansource;
	ParseState *pstate = make_parsestate(NULL);
	EState	   *estate = CreateExecutorState();
	ParamListInfo params = makeParamList(0);
	CachedPlan *cplan;
	int			nest;

	if (psrc->commandTag != CMDTAG_SELECT)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift.explain_why takes the EXECUTE of a prepared SELECT"),
						errhint("The prepared statement \"%s\" is not a SELECT.", es->name)));
	pstate->p_sourcetext = sql;
	if (psrc->num_params > 0 || es->params != NIL)
		params = sift_agg_why_params(pstate, entry, es->params, estate);
	nest = NewGUCNestLevel();
	PG_TRY();
	{
		(void) set_config_option("plan_cache_mode", "force_custom_plan", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
		sift_explain_refusals = true;
		cplan = GetCachedPlan(psrc, params, CurrentResourceOwner, NULL);
		foreach_ptr(PlannedStmt, ps, cplan->stmt_list)
			if (ps->commandType == CMD_SELECT)
				on_select(psrc->raw_parse_tree, psrc->query_string, ps, psrc->param_types, psrc->num_params, params);
		ReleaseCachedPlan(cplan, CurrentResourceOwner);
	}
	PG_FINALLY();
	{
		AtEOXact_GUC(false, nest);
	}
	PG_END_TRY();
	FreeExecutorState(estate);
}

/* sift.refusal_slugs(): the registry of refuse.h, for the tools that read sift.stats() or sift.explain_why() */
Datum
sift_agg_refusal_slugs(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	const char *slug,
			   *text,
			   *action;
	bool		limit;

	InitMaterializedSRF(fcinfo, 0);
	sift_api_check_desc(rsi->setDesc, (const Oid[4]) {TEXTOID, TEXTOID, TEXTOID, TEXTOID}, 3, 4);	/* 5.1 has no action */
	for (int i = 1; sift_agg_refusal_row(i, &slug, &text, &action, &limit); i++)
	{
		Datum		v[4] = {CStringGetTextDatum(slug), CStringGetTextDatum(limit ? "limit" : "semantic"),
							CStringGetTextDatum(text), CStringGetTextDatum(action)};
		bool		n[4] = {false, false, false, false};

		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, n);
	}
	return (Datum) 0;
}

static List *executed_preagg_oids;
static MemoryContext executed_preagg_cx;

void
sift_agg_preagg_used_reset(MemoryContext cx)
{
	executed_preagg_oids = NIL;
	executed_preagg_cx = cx;
}

void
sift_agg_note_preagg_used(Oid index_oid)
{
	MemoryContext old;

	if (executed_preagg_cx == NULL || !OidIsValid(index_oid))
		return;
	old = MemoryContextSwitchTo(executed_preagg_cx);
	executed_preagg_oids = list_append_unique_oid(executed_preagg_oids, index_oid);
	MemoryContextSwitchTo(old);
}

List *
sift_agg_preagg_used_reconcile(List *notes, MemoryContext cx)
{
	List	   *kept = NIL;
	MemoryContext old;

	if (executed_preagg_oids == NIL || notes == NIL || cx == NULL)
	{
		sift_agg_preagg_used_reset(NULL);
		return notes;
	}
	old = MemoryContextSwitchTo(cx);
	SIFT_LINEAR_WALK(w, list_length(notes));
	foreach_ptr(SiftRefusalNote, n, notes)
	{
		SIFT_WALK_STEP(w);
		if (!(n->slug != NULL && strcmp(n->slug, "cost") == 0 &&
			  OidIsValid(n->candidate_oid) && list_member_oid(executed_preagg_oids, n->candidate_oid)))
			kept = lappend(kept, n);
	}
	MemoryContextSwitchTo(old);
	sift_agg_preagg_used_reset(NULL);
	return kept;
}

const char *
sift_agg_refusal_cat_name(SiftAggRefusalCat cat)
{
	static const char *const names[] = {"shape", "eval-order", "budget", "child-unavailable"};

	return (unsigned) cat < lengthof(names) ? names[cat] : "shape";
}
