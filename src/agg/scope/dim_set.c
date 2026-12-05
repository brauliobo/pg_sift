/*
 * agg/scope/dim_set.c - `dim IN (...)`, `dim = ANY(array)` and `dim <> ALL(array)` on an INT or DICT dim of the scope summary: the array is a value of the run (a constant, a parameter),
 * evaluated when the summary is read (col/f2/agg/scope/dim_set.c), so a generic plan of a prepared statement keeps the summary read.
 */
#include "postgres.h"

#include "access/stratnum.h"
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

bool
sift_agg_scope_compile_dim_set(ScopePlan *p, const ScalarArrayOpExpr *sa)
{
	Node	   *l, *r;
	SiftScopeLayoutDimKind kind;
	int			d;

	if (list_length(sa->args) != 2)
		return false;
	l = sift_agg_strip_relabel(linitial(sa->args));
	r = sift_agg_strip_relabel(lsecond(sa->args));
	if (agg_op_strategy(sa->opno, exprType(l)) != (sa->useOr ? BTEqualStrategyNumber : AGG_OP_NE) || !sift_agg_scope_runtime_stable_expr(r) ||
		(d = sift_agg_scope_scalar_dim(p, l, &kind)) < 0 || !set_elem_ok(kind, get_element_type(exprType(r)), sa->inputcollid))
		return false;
	p->dim_set_exprs = lappend(p->dim_set_exprs, r);
	return sift_agg_scope_add_dim_filter(p, (ScopeDimFilter) {.dim = d,.op = SDFLT_IN_SET,.neg = !sa->useOr,.ival = list_length(p->dim_set_exprs) - 1});
}
