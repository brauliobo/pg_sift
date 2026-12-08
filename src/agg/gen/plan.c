#include "postgres.h"

#include "access/htup_details.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_proc.h"
#include "executor/nodeAgg.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/clauses.h"
#include "optimizer/planmain.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"

#include "agg/gen/gen.h"
#include "agg/group/nan.h"
#include "agg/ht/ht.h"
#include "agg/osa/osa.h"
#include "agg/plan/int.h"
#include "agg/plan/qual.h"

bool
sift_agg_spec_has_gen(const SiftAggSpec *spec)
{
	for (int j = 0; j < spec->naggs; j++)
		if (group_is_gen(&spec->agg[j]))
			return true;
	return false;
}
bool
sift_agg_vec_of_gen(const SiftAggSpec *spec, int v)
{
	for (int j = 0; j < spec->naggs; j++)
		if (group_is_gen(&spec->agg[j]) &&
			(v == j || v == spec->naggs + j || (v >= sift_agg_agg_xvec(spec, j) && v < sift_agg_agg_xvec(spec, j) + spec->agg[j].nxcols)))
			return true;
	return false;
}
/* the bytes of a group: its slot, the states of its aggregates and what a sort or a state of a typical aggregate keeps beside them */
#define AGGGEN_GROUP_BYTES	128
bool
sift_agg_gen_fits(const SiftAggSpec *spec, double groups)
{
	return !sift_agg_spec_has_gen(spec) ||
		(groups > 0 && groups * (sizeof(SiftAggSlot64) + 1 + (double) spec->naggs * sizeof(AggAcc) + AGGGEN_GROUP_BYTES) <= (double) get_hash_memory_limit());
}
/* does the aggregate show a transition or final function that is volatile */
static bool
volatile_fns(Oid agg)
{
	HeapTuple	tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(agg));
	Form_pg_aggregate ag;
	bool		vol;

	SIFT_INVARIANT(HeapTupleIsValid(tup), "cache lookup failed for aggregate %u", agg);
	ag = (Form_pg_aggregate) GETSTRUCT(tup);
	vol = func_volatile(ag->aggtransfn) == PROVOLATILE_VOLATILE || (OidIsValid(ag->aggfinalfn) && func_volatile(ag->aggfinalfn) == PROVOLATILE_VOLATILE);
	ReleaseSysCache(tup);
	return vol;
}
static bool
has_tag(Node *n, void *tag)
{
	return n != NULL && (nodeTag(n) == *(const NodeTag *) tag || expression_tree_walker(n, has_tag, tag));
}
/* an expression the executor evaluates by itself: of the columns of the row or of none (then once), stable, and reading nothing the scan cannot give it */
static bool
stable_arg(const Expr *e)
{
	NodeTag		param = T_Param;

	return !contain_volatile_functions((Node *) e) && !contain_subplans((Node *) e) && !contain_agg_clause((Node *) e) && !contain_window_function((Node *) e) &&
		!expression_returns_set((Node *) e) && !has_tag((Node *) e, &param);
}
static int
var_position(const List *vars, const Var *v)
{
	foreach_node(Var, w, vars)
		if (w->varno == v->varno && w->varattno == v->varattno)
			return foreach_current_index(w);
	return -1;
}
/* the distinct columns the arguments read, in the order they first appear: the order of the columns of the aggregate in the spec */
static List *
argument_vars(Aggref *a)
{
	List	   *vars = NIL;

	foreach_node(TargetEntry, te, a->args)
		foreach_node(Var, v, pull_var_clause((Node *) te->expr, PVC_RECURSE_PLACEHOLDERS))
			if (var_position(vars, v) < 0)
				vars = lappend(vars, v);
	return vars;
}
/* a column of any relation of the statement as the attribute the expressions of the aggregates read: its position among the columns that the generic aggregates of the statement read */
static Node *
attribute_of(Node *n, List **vars)
{
	if (n != NULL && IsA(n, Var))
	{
		Var		   *v = (Var *) n;
		int			at = var_position(*vars, v);

		if (at < 0)
		{
			*vars = lappend(*vars, copyObject(v));
			at = list_length(*vars) - 1;
		}
		return (Node *) makeVar(1, at + 1, v->vartype, v->vartypmod, v->varcollid, 0);
	}
	return expression_tree_mutator(n, attribute_of, vars);
}
Aggref *
sift_agg_gen_compile(AggPlan *p, Aggref *a, SiftAggCall *out)
{
	Aggref	   *ref;
	int			col = 0;
	NodeTag		phv = T_PlaceHolderVar;

	if (a->agglevelsup != 0 || a->aggsplit != AGGSPLIT_SIMPLE || list_length(a->args) > FUNC_MAX_ARGS || volatile_fns(a->aggfnoid) || sift_agg_float_factor_sum(a) ||
		(a->aggkind != AGGKIND_NORMAL && !sift_agg_osa_eligible(a)) || (a->aggdistinct != NIL && a->aggkind != AGGKIND_NORMAL) ||
		(a->aggdistinct != NIL && list_length(a->aggdistinct) != list_length(a->args)))
		return NULL;
	foreach_ptr(Node, d, a->aggdirectargs)
		if (contain_var_clause(d) || !stable_arg((Expr *) d) || has_tag(d, &phv))
			return NULL;
	*out = (SiftAggCall) {.kind = a->aggkind == AGGKIND_NORMAL ? SAGG_GEN_PG : SAGG_OSA,.restype = a->aggtype};
	ref = copyObject(a);
	foreach_node(TargetEntry, te, ref->args)
	{
		if (!stable_arg(te->expr) || (te->expr = (Expr *) sift_agg_placeholder_strip_strict((Node *) sift_agg_plan_json_vars(p, te->expr, true))) == NULL ||
			has_tag((Node *) te->expr, &phv))
			return NULL;
	}
	foreach_node(Var, v, argument_vars(ref))
	{
		if (col == AGGGEN_MAX_COLS || !sift_agg_plan_read_column(p, (Expr *) v, true, col == 0 ? &out->arg : col == 1 ? &out->arg2 : &out->xcol[col - 2]))
			return NULL;
		col++;
	}
	out->nxcols = Max(col - 2, 0);
	foreach_node(TargetEntry, te, ref->args)
		te->expr = (Expr *) attribute_of((Node *) te->expr, &p->gen_vars);
	record_plan_function_dependency(p->root, a->aggfnoid);
	return ref;
}
