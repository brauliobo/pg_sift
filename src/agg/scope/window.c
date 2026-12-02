/*
 * agg/scope/window.c - time window predicates and date_trunc('month', ...) group expressions for the scope aggregate planner (agg/scope/plan.c).
 */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/scope/scope.h"
#include "core/catname.h"
#include "core/opclass.h"

static bool
time_type_ok(Oid typid)
{
	return typid == TIMESTAMPTZOID || typid == TIMESTAMPOID || typid == DATEOID;
}

/*
 * time >= lo / time > lo and time < hi / time <= hi (and commuted expr OP time), across date/timestamp/timestamptz,
 * with any runtime-stable bound expression: the window the months of the cubes answer
 */
bool
sift_agg_scope_compile_window_qual(ScopePlan *p, OpExpr *op)
{
	Node	   *l = list_length(op->args) == 2 ? sift_agg_strip_relabel(linitial(op->args)) : NULL;
	Node	   *r = l ? sift_agg_strip_relabel(lsecond(op->args)) : NULL;
	Oid			opno = op->opno;
	int			strat;

	if (l == NULL || p->layout.time_col == 0)
		return false;
	if (!IsA(l, Var) && IsA(r, Var))
	{
		Node	   *t = l;

		l = r;
		r = t;
		opno = get_commutator(opno);
	}
	if (!OidIsValid(opno) || !IsA(l, Var) || !time_type_ok(((Var *) l)->vartype) ||
		sift_agg_scope_index_col(p, (Var *) l) != p->layout.time_col ||
		!time_type_ok(exprType(r)) || !sift_agg_scope_runtime_stable_expr(r))
		return false;
	strat = get_op_opfamily_strategy(opno, sift_agg_scope_opfamily(p, p->layout.time_col));
	if (strat == 0)
		strat = get_op_opfamily_strategy(opno, sift_default_btree_opfamily(((Var *) l)->vartype));
	if (strat != BTGreaterEqualStrategyNumber && strat != BTGreaterStrategyNumber &&
		strat != BTLessStrategyNumber && strat != BTLessEqualStrategyNumber)
		return false;
	p->spec.time_type = ((Var *) l)->vartype;
	if (strat == BTGreaterEqualStrategyNumber || strat == BTGreaterStrategyNumber)
	{
		p->lo_exprs = lappend(p->lo_exprs, r);
		p->lo_strats = lappend_int(p->lo_strats, strat);
	}
	else
	{
		p->hi_exprs = lappend(p->hi_exprs, r);
		p->hi_strats = lappend_int(p->hi_strats, strat);
	}
	return true;
}

/* date_trunc('month', time leaf)[::date]: the leaf a timestamp or a timestamptz, or a date the way PostgreSQL casts it to one of them */
bool
sift_agg_scope_month_group(ScopePlan *p, Node *g)
{
	const Node *inner = g;
	Oid			outer_type = InvalidOid;
	const FuncExpr *fe;
	const Node *arg;
	const Const *unit;
	const Const *zone;
	int			nargs;
	bool		cast_tz = false;

	if (p->layout.time_col == 0 || p->month_expr != NULL)
		return false;
	inner = sift_agg_strip_relabel((Node *) inner);
	if (IsA(inner, FuncExpr) && list_length(((const FuncExpr *) inner)->args) == 1 &&
		(((const FuncExpr *) inner)->funcid == F_DATE_TIMESTAMP || ((const FuncExpr *) inner)->funcid == F_DATE_TIMESTAMPTZ))
	{
		outer_type = DATEOID;
		inner = linitial(((const FuncExpr *) inner)->args);
	}
	fe = IsA(inner, FuncExpr) ? (const FuncExpr *) inner : NULL;
	nargs = fe == NULL ? 0 : list_length(fe->args);
	if (fe == NULL || get_func_namespace(fe->funcid) != PG_CATALOG_NAMESPACE || strcmp(sift_func_name(fe->funcid), "date_trunc") != 0 ||
		(nargs != 2 && nargs != 3) || (fe->funcresulttype != TIMESTAMPTZOID && fe->funcresulttype != TIMESTAMPOID))
		return false;
	unit = linitial(fe->args);
	arg = lsecond(fe->args);
	if (!IsA(unit, Const) || unit->constisnull || pg_strcasecmp(TextDatumGetCString(unit->constvalue), "month") != 0)
		return false;
	zone = nargs == 3 ? lthird(fe->args) : NULL;
	if (nargs == 3 && (!IsA(zone, Const) || zone->constisnull || pg_strcasecmp(TextDatumGetCString(zone->constvalue), "UTC") != 0))
		return false;
	p->spec.month_utc = nargs == 3 && IsA(arg, Var) && outer_type == InvalidOid;
	if (IsA(arg, FuncExpr) && list_length(((const FuncExpr *) arg)->args) == 1 &&
		(((const FuncExpr *) arg)->funcid == F_TIMESTAMP_DATE || ((const FuncExpr *) arg)->funcid == F_TIMESTAMPTZ_DATE))
	{
		cast_tz = ((const FuncExpr *) arg)->funcid == F_TIMESTAMPTZ_DATE;
		arg = linitial(((const FuncExpr *) arg)->args);
	}
	if (!IsA(arg, Var) || sift_agg_scope_index_col(p, (const Var *) arg) != p->layout.time_col || !time_type_ok(((const Var *) arg)->vartype))
		return false;
	p->month_expr = (Expr *) g;
	p->spec.by_month = true;
	p->spec.month_type = outer_type != InvalidOid ? outer_type : fe->funcresulttype;
	p->spec.month_zoned = (fe->funcresulttype == TIMESTAMPTZOID) || cast_tz;
	p->spec.time_type = ((const Var *) arg)->vartype;
	return true;
}
