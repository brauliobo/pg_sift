/*
 * agg/scope/dim_set.c - `dim IN (...)`, `dim = ANY(array)` and `dim <> ALL(array)` on an INT or DICT dim of the scope summary: the array is a value of the run (a constant, a parameter),
 * evaluated when the summary is read (col/f2/agg/scope/dim_set.c), so a generic plan of a prepared statement keeps the summary read.
 */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_proc_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "utils/lsyscache.h"

#include "agg/engine.h"
#include "agg/safety.h"
#include "agg/scope/ext.h"
#include "agg/scope/scope.h"

static bool
set_elem_ok(SiftScopeLayoutDimKind kind, Oid elem, Oid collid)
{
	if (kind == SIFT_SLDIM_INT)
		return elem == INT2OID || elem == INT4OID || elem == INT8OID;
	return kind == SIFT_SLDIM_DICT && elem == TEXTOID && (!OidIsValid(collid) || get_collation_isdeterministic(collid));
}

static bool
dict_func_dim(const ScopePlan *p, const Node *l, int *dim_out, Oid *funcid_out, Oid *collid_out)
{
	const FuncExpr *fe;
	const Node *arg;
	SiftScopeLayoutDimKind kind;
	int			d;

	if (!IsA(l, FuncExpr))
		return false;
	fe = (const FuncExpr *) l;
	if (list_length(fe->args) != 1 || fe->funcretset || fe->funcresulttype != TEXTOID)
		return false;
	if (func_volatile(fe->funcid) != PROVOLATILE_IMMUTABLE || !func_strict(fe->funcid))
		return false;
	arg = sift_strip_relabel(linitial(fe->args));
	d = sift_agg_scope_scalar_dim(p, arg, &kind);
	if (d < 0 || kind != SIFT_SLDIM_DICT)
		return false;
	*dim_out = d;
	*funcid_out = fe->funcid;
	*collid_out = fe->inputcollid;
	return true;
}

bool
sift_agg_scope_compile_dim_set(ScopePlan *p, const ScalarArrayOpExpr *sa)
{
	Node	   *l, *r;
	SiftScopeLayoutDimKind kind;
	Oid			funcid = InvalidOid;
	Oid			collid = InvalidOid;
	int			d;

	if (list_length(sa->args) != 2)
		return false;
	l = sift_strip_relabel(linitial(sa->args));
	r = sift_strip_relabel(lsecond(sa->args));
	if (agg_op_strategy(sa->opno, exprType(l)) != (sa->useOr ? BTEqualStrategyNumber : AGG_OP_NE) || !sift_agg_scope_runtime_stable_expr(r))
		return false;
	d = sift_agg_scope_scalar_dim(p, l, &kind);
	if (d < 0)
	{
		if (!dict_func_dim(p, l, &d, &funcid, &collid))
			return false;
		kind = SIFT_SLDIM_DICT;
	}
	if (!set_elem_ok(kind, get_element_type(exprType(r)), sa->inputcollid))
		return false;
	p->dim_set_exprs = lappend(p->dim_set_exprs, r);
	return sift_agg_scope_add_dim_filter(p, (ScopeDimFilter) {
		.dim = d,.op = SDFLT_IN_SET,.neg = !sa->useOr,.ival = list_length(p->dim_set_exprs) - 1,
		.funcid = funcid,.collid = collid
	});
}
