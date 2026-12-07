/*
 * agg/unnest/cells_two_dead.c - dead-LEFT JOIN mapped-granule recognition for two-level pre-aggregate planning (agg/unnest/cells_two.h).
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"

#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/unnest/cells_int.h"
#include "agg/unnest/cells_two.h"

static bool
is_mapped_pres_rcol(const SiftAggExt *x, int rcol)
{
	const SiftAggCol *c;

	if (rcol < 0 || rcol >= x->nrcol)
		return false;
	c = &x->rcol[rcol];
	return c->src == SAGG_SRC_ATTR && c->derive == 0 && c->jtype && c->typid == BOOLOID &&
		c->jleaf > 0 && !c->jmember && !c->jint && !sift_agg_col_is_flag(c);
}

static const Node *
strip_bool_is_true(const Node *n)
{
	n = sift_agg_cells_strip_relabel(n);
	while (n != NULL && IsA(n, BooleanTest) && ((const BooleanTest *) n)->booltesttype == IS_TRUE)
		n = sift_agg_cells_strip_relabel((const Node *) ((const BooleanTest *) n)->arg);
	return n;
}

static bool
expr_true_when_mapped(const Node *n, const SiftAggExt *x, int *mapped_rcol_io)
{
	const Var  *v;

	n = strip_bool_is_true(n);
	if (n == NULL)
		return false;
	if (IsA(n, Var))
	{
		v = (const Var *) n;
		if (v->varno != SIFT_AGG_PGX_RELID || v->varlevelsup != 0 ||
			v->varattno < 1 || v->varattno > x->nrcol ||
			!is_mapped_pres_rcol(x, v->varattno - 1))
			return false;
		if (*mapped_rcol_io >= 0 && *mapped_rcol_io != v->varattno - 1)
			return false;
		*mapped_rcol_io = v->varattno - 1;
		return true;
	}
	if (is_andclause(n))
	{
		const BoolExpr *be = (const BoolExpr *) n;

		foreach_ptr(Node, arg, be->args)
			if (!expr_true_when_mapped(arg, x, mapped_rcol_io))
				return false;
		return be->args != NIL;
	}
	return false;
}

static bool
expr_false_when_mapped(const Node *n, const SiftAggExt *x, int *mapped_rcol_io)
{
	n = strip_bool_is_true(n);
	if (n == NULL)
		return false;
	if (is_notclause(n))
		return expr_true_when_mapped((const Node *) get_notclausearg((Expr *) n), x, mapped_rcol_io);
	if (IsA(n, BooleanTest) && ((const BooleanTest *) n)->booltesttype == IS_FALSE)
		return expr_true_when_mapped((const Node *) ((const BooleanTest *) n)->arg, x, mapped_rcol_io);
	if (is_andclause(n))
	{
		const BoolExpr *be = (const BoolExpr *) n;

		if (agg_node_may_raise((Node *) n) || contain_volatile_functions((Node *) n))
			return false;
		foreach_ptr(Node, arg, be->args)
			if (expr_false_when_mapped(arg, x, mapped_rcol_io))
				return true;
	}
	return false;
}

static bool
sift_agg_two_dead_left_ok(const SiftAggExt *x, int d, int *mapped_rcol_io)
{
	const SiftAggXDim *xd = &x->dim[d];

	if (xd->mode != SAGG_J_LEFT_EQUI || xd->nkeys < 1)
		return false;
	if (agg_node_may_raise((Node *) x->on[d]) || contain_volatile_functions((Node *) x->on[d]))
		return false;
	for (int k = 0; k < xd->nkeys; k++)
		if (xd->kx[k] > 0 && xd->kx[k] <= list_length(x->kexpr))
		{
			const Expr *ke = (const Expr *) list_nth(x->kexpr, xd->kx[k] - 1);

			if (agg_node_may_raise((Node *) ke) || contain_volatile_functions((Node *) ke))
				return false;
		}
	foreach_ptr(Node, q, x->on[d])
		if (expr_false_when_mapped(q, x, mapped_rcol_io))
			return true;
	for (int k = 0; k < xd->nkeys; k++)
	{
		const Expr *ke;
		const CaseExpr *ce;
		const CaseWhen *w;
		const Const *def;

		if (((xd->null_safe >> k) & 1) || xd->kx[k] <= 0 || xd->kx[k] > list_length(x->kexpr))
			continue;
		ke = (const Expr *) list_nth(x->kexpr, xd->kx[k] - 1);
		ce = (const CaseExpr *) sift_agg_cells_strip_relabel((const Node *) ke);
		if (ce == NULL || !IsA(ce, CaseExpr) || list_length(ce->args) != 1)
			continue;
		def = (const Const *) sift_agg_cells_strip_relabel((const Node *) ce->defresult);
		if (def == NULL || !IsA(def, Const) || !def->constisnull)
			continue;
		w = linitial_node(CaseWhen, ce->args);
		if (expr_false_when_mapped((const Node *) w->expr, x, mapped_rcol_io))
			return true;
	}
	return false;
}

bool
sift_agg_two_fact_probe(const SiftAggXDim *xd, bool repeated)
{
	if (xd->nkeys == 0 || (!repeated && xd->nkeys != 1))
		return false;
	for (int k = 0; k < xd->nkeys; k++)
		if (xd->fsrc[k] != SAGG_SRC_ATTR || xd->kx[k] != 0 || xd->fatt[k] != xd->fatt[0] ||
			xd->ftype[k] != xd->ftype[0])
			return false;
	return true;
}

bool
sift_agg_two_filter_dims_ok(const SiftAggSpec *inner, bool allow_lookup, int *lookup_dim_out,
							int *dead_left_out, int *mapped_rcol_out)
{
	const SiftAggExt *x = inner->ext;
	const SiftAggScopeRoute *route = inner->route;
	bool		has_range = false;

	*lookup_dim_out = -1;
	*dead_left_out = -1;
	*mapped_rcol_out = -1;
	for (int d = 0; d < x->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];

		if (allow_lookup && *dead_left_out < 0 && xd->mode == SAGG_J_LEFT_EQUI &&
			sift_agg_two_dead_left_ok(x, d, mapped_rcol_out))
		{
			*dead_left_out = d;
			continue;
		}
		const bool repeated = route != NULL && route->joined && route->dim == d && xd->npay == 0;

		if (xd->first_row || xd->probed || !sift_agg_two_fact_probe(xd, repeated) || x->on[d] != NIL)
			return false;
		if (xd->mode == SAGG_J_RANGE_SMALL)
		{
			if (has_range || xd->fatt[0] <= 0)
				return false;
			has_range = true;
		}
		else if ((xd->mode == SAGG_J_INNER_EQUI || xd->mode == SAGG_J_SEMI_EQUI) && xd->npay == 0)
			continue;
		else if (allow_lookup && xd->mode == SAGG_J_INNER_EQUI && *lookup_dim_out < 0 &&
				 xd->npay > 0 && (sift_agg_class(xd->ftype[0]) == SAGG_C_I32 || sift_agg_class(xd->ftype[0]) == SAGG_C_I64))
			*lookup_dim_out = d;
		else
			return false;
	}
	return true;
}

bool
sift_agg_two_dead_jexpr_elem(const SiftAggExt *x, int mapped_rcol, const Node *expr, int *elem_slot_out)
{
	const CaseExpr *ce;
	const CaseWhen *w;
	const Node *branch;
	const Var  *v;
	int			mr = mapped_rcol;

	ce = (const CaseExpr *) sift_agg_cells_strip_relabel(expr);
	if (ce == NULL || !IsA(ce, CaseExpr) || list_length(ce->args) != 1)
		return false;
	w = linitial_node(CaseWhen, ce->args);
	if (expr_true_when_mapped((const Node *) w->expr, x, &mr))
		branch = (const Node *) w->result;
	else if (expr_false_when_mapped((const Node *) w->expr, x, &mr))
		branch = (const Node *) ce->defresult;
	else
		return false;
	v = (const Var *) sift_agg_cells_strip_relabel(branch);
	if (v == NULL || !IsA(v, Var) || v->varno != SIFT_AGG_PGX_RELID || v->varlevelsup != 0 ||
		v->varattno < 1 || v->varattno > x->nrcol ||
		x->rcol[v->varattno - 1].src != SAGG_SRC_ELEM || x->rcol[v->varattno - 1].derive != 0)
		return false;
	*elem_slot_out = x->rcol[v->varattno - 1].slot;
	return true;
}

bool
sift_agg_two_dead_resid_ok(const SiftAggExt *x, int mapped_rcol, uint64 *notnull_elem_mask_out)
{
	*notnull_elem_mask_out = 0;
	foreach_ptr(Node, q, x->resid)
	{
		const NullTest *nt = (const NullTest *) sift_agg_cells_strip_relabel(q);
		int			slot = -1;

		if (nt == NULL || !IsA(nt, NullTest) || nt->argisrow || nt->nulltesttype != IS_NOT_NULL)
			return false;
		if (!sift_agg_two_dead_jexpr_elem(x, mapped_rcol, (const Node *) nt->arg, &slot))
		{
			const Var  *v = (const Var *) sift_agg_cells_strip_relabel((const Node *) nt->arg);

			if (v == NULL || !IsA(v, Var) || v->varno != SIFT_AGG_PGX_RELID || v->varlevelsup != 0 ||
				v->varattno < 1 || v->varattno > x->nrcol ||
				x->rcol[v->varattno - 1].src != SAGG_SRC_ELEM || x->rcol[v->varattno - 1].derive != 0)
				return false;
			slot = x->rcol[v->varattno - 1].slot;
		}
		*notnull_elem_mask_out |= UINT64CONST(1) << slot;
	}
	return true;
}
