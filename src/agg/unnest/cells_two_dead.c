/*
 * agg/unnest/cells_two_dead.c - dead-LEFT JOIN mapped-granule recognition for two-level pre-aggregate planning (agg/unnest/cells_two.h).
 */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_type_d.h"
#include "nodes/execnodes.h"
#include "nodes/makefuncs.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/typcache.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "port/pg_bitutils.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"

#include "agg/cost/card.h"
#include "agg/first/node.h"
#include "agg/ht/ht.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/unnest/cells_int.h"
#include "agg/unnest/cells_two.h"
#include "agg/unnest/jsonb.h"
#include "core/opclass.h"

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
	n = sift_strip_relabel_const(n);
	while (n != NULL && IsA(n, BooleanTest) && ((const BooleanTest *) n)->booltesttype == IS_TRUE)
		n = sift_strip_relabel_const((const Node *) ((const BooleanTest *) n)->arg);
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
expr_false_when_mapped(const Node *n, const SiftAggExt *x, int *mapped_rcol_io, bool exact)
{
	n = strip_bool_is_true(n);
	if (n == NULL)
		return false;
	if (is_notclause(n))
		return expr_true_when_mapped((const Node *) get_notclausearg((Expr *) n), x, mapped_rcol_io);
	if (IsA(n, BooleanTest) && ((const BooleanTest *) n)->booltesttype == IS_FALSE)
		return expr_true_when_mapped((const Node *) ((const BooleanTest *) n)->arg, x, mapped_rcol_io);
	if (!exact && is_andclause(n))
	{
		const BoolExpr *be = (const BoolExpr *) n;

		if (agg_node_may_raise((Node *) n) || contain_volatile_functions((Node *) n))
			return false;
		foreach_ptr(Node, arg, be->args)
			if (expr_false_when_mapped(arg, x, mapped_rcol_io, false))
				return true;
	}
	return false;
}

static const SiftAggCol *
direct_col(const SiftAggExt *x, const Node *expr)
{
	const Var *v = (const Var *) sift_strip_relabel_const(expr);

	if (v == NULL || !IsA(v, Var) || v->varno != SIFT_AGG_PGX_RELID || v->varlevelsup != 0 ||
		v->varattno < 1 || v->varattno > x->nrcol || x->rcol[v->varattno - 1].derive != 0)
		return NULL;
	return &x->rcol[v->varattno - 1];
}

static const Node *
gated_key(const Node *expr, const SiftAggExt *x, int *mapped_rcol, bool exact)
{
	const CaseExpr *ce = (const CaseExpr *) sift_strip_relabel_const(expr);
	const Const *def;
	const CaseWhen *w;

	if (ce == NULL || !IsA(ce, CaseExpr) || ce->arg != NULL || list_length(ce->args) != 1)
		return NULL;
	def = (const Const *) sift_strip_relabel_const((const Node *) ce->defresult);
	if (def == NULL || !IsA(def, Const) || !def->constisnull)
		return NULL;
	w = linitial_node(CaseWhen, ce->args);
	return expr_false_when_mapped((const Node *) w->expr, x, mapped_rcol, exact) ? (const Node *) w->result : NULL;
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
		if (expr_false_when_mapped(q, x, mapped_rcol_io, false))
			return true;
	for (int k = 0; k < xd->nkeys; k++)
		if (!((xd->null_safe >> k) & 1) && xd->kx[k] > 0 && xd->kx[k] <= list_length(x->kexpr) &&
			gated_key(list_nth(x->kexpr, xd->kx[k] - 1), x, mapped_rcol_io, false) != NULL)
			return true;
	return false;
}

int
sift_agg_two_dead_left_dim(const SiftAggExt *x)
{
	if (x == NULL || !x->unnest)
		return -1;
	for (int d = 0; d < x->ndims; d++)
	{
		int			mapped_rcol = -1;

		if (sift_agg_two_dead_left_ok(x, d, &mapped_rcol) && mapped_rcol >= 0)
		{
			bool		guarded = false;

			for (int g = 0; g < x->ndims; g++)
				if ((x->dim[g].guard_dims >> d) & 1)
					guarded = true;
			if (!guarded)
				return d;
		}
	}
	return -1;
}

int
sift_two_unused_left_dim(const SiftAggExt *x, const List *states)
{
	uint32 guards = 0;

	if (x->key_raises)
		return -1;
	for (int d = 0; d < x->ndims; d++)
		guards |= x->dim[d].guard_dims;
	for (int d = 0; d < x->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];
		/* Every read by the join, an expression or another dimension uses a payload slot. */
		if (xd->at_most_one && xd->npay == 0 && !(guards & (UINT32_C(1) << d)) && x->on[d] == NIL &&
			!agg_lookup_skip_unsafe(list_nth(states, d), xd->probed, NULL))
			return d;
	}
	return -1;
}

int
sift_agg_two_dim_deferred(const SiftAggSpec *spec, int nsources)
{
	if (spec == NULL || spec->ext == NULL || !spec->ext->unnest ||
		!OidIsValid(spec->derived_list_preagg) || nsources != 1 || spec->rows)
		return -1;
	return sift_agg_two_dead_left_dim(spec->ext);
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

static bool sift_agg_two_dead_resid_ok(const SiftAggExt *x, int mapped_rcol, SiftTwoExtPlan *ext);
static void build_dead_lookup(const SiftAggExt *x, int d, int mapped_rcol, SiftTwoExtPlan *ext);

static int
mapping_entity_dim(const SiftTwoDeadLookup *lookup, uint32 dims)
{
	uint32		entity_dims = 0;

	for (uint32 m = lookup->key_mask; m != 0; m &= m - 1)
	{
		const SiftAggCol *key = &lookup->key[pg_rightmost_one_pos32(m)];

		if (key->src == SAGG_SRC_DIM && key->dim < SIFT_STAR_MAX_DIMS)
			entity_dims |= dims & (UINT32_C(1) << key->dim);
	}
	return pg_popcount32(entity_dims) == 1 ? pg_rightmost_one_pos32(entity_dims) : -1;
}

void
sift_agg_two_classify_mapping_dim(SiftTwoExtPlan *ext, uint32 key_lookup_dims)
{
	if (ext->mapping_entity_dim < 0 && key_lookup_dims == 0 && pg_popcount32(ext->lookup_dims) == 1)
	{
		ext->mapping_entity_dim = mapping_entity_dim(&ext->dead_lookup, ext->lookup_dims);
		if (ext->mapping_entity_dim >= 0)
			ext->lookup_dims = 0;
	}
}

bool
sift_agg_two_filter_dims_ok(const SiftAggSpec *inner, int unused_left_dim, SiftTwoExtPlan *ext, uint32 *lookup_dims_out,
							int *dead_left_out, int *mapped_rcol_out)
{
	const SiftAggExt *x = inner->ext;
	const SiftAggScopeRoute *route = inner->route;
	bool		has_range = false;
	uint32		lookup_dims = 0;

	*dead_left_out = -1;
	*mapped_rcol_out = -1;
	for (int d = 0; d < x->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];
		const bool const_inner = (xd->mode == SAGG_J_INNER_EQUI || xd->mode == SAGG_J_SEMI_EQUI) && xd->nkeys == 0;
		const bool lookup = xd->mode == SAGG_J_INNER_EQUI && xd->npay > 0 &&
			(const_inner || sift_agg_class(xd->ftype[0]) == SAGG_C_I32 || sift_agg_class(xd->ftype[0]) == SAGG_C_I64);
		const bool routed = route != NULL && route->joined && route->dim == d && xd->npay == 0;

		if (*dead_left_out < 0 && (d == unused_left_dim || sift_agg_two_dead_left_ok(x, d, mapped_rcol_out)))
		{
			*dead_left_out = d;
			continue;
		}
		if (xd->first_row || xd->probed || (!const_inner && !sift_agg_two_fact_probe(xd, lookup || routed)) || x->on[d] != NIL)
			return false;
		if (xd->mode == SAGG_J_RANGE_SMALL)
		{
			if (has_range || xd->fatt[0] <= 0)
				return false;
			has_range = true;
		}
		else if ((xd->mode == SAGG_J_INNER_EQUI || xd->mode == SAGG_J_SEMI_EQUI) && xd->npay == 0)
			continue;
		else if (lookup)
			lookup_dims |= UINT32_C(1) << d;
		else
			return false;
	}
	if (x->resid != NIL && (*dead_left_out < 0 || *mapped_rcol_out < 0 || !sift_agg_two_dead_resid_ok(x, *mapped_rcol_out, ext)))
		return false;
	build_dead_lookup(x, *dead_left_out, *mapped_rcol_out, ext);
	if (pg_popcount32(lookup_dims) > 1)
	{
		ext->mapping_entity_dim = mapping_entity_dim(&ext->dead_lookup, lookup_dims);
		if (ext->mapping_entity_dim >= 0)
			lookup_dims &= ~(UINT32_C(1) << ext->mapping_entity_dim);
	}
	*lookup_dims_out = lookup_dims;
	return true;
}

static const SiftAggCol *
mapped_elem(const SiftAggExt *x, int mapped_rcol, const Node *expr, const Node **other, bool exact)
{
	const CaseExpr *ce = (const CaseExpr *) sift_strip_relabel_const(expr);
	const CaseWhen *w;
	const SiftAggCol *col;
	const Node *branch;

	if (ce == NULL || !IsA(ce, CaseExpr) || ce->arg != NULL || list_length(ce->args) != 1)
		return NULL;
	w = linitial_node(CaseWhen, ce->args);
	if (expr_true_when_mapped((const Node *) w->expr, x, &mapped_rcol))
	{
		branch = (const Node *) w->result;
		*other = (const Node *) ce->defresult;
	}
	else if (expr_false_when_mapped((const Node *) w->expr, x, &mapped_rcol, exact))
	{
		branch = (const Node *) ce->defresult;
		*other = (const Node *) w->result;
	}
	else
		return NULL;
	col = direct_col(x, branch);
	return col != NULL && col->src == SAGG_SRC_ELEM ? col : NULL;
}

bool
sift_agg_two_dead_jexpr_elem(const SiftAggExt *x, int mapped_rcol, const Node *expr, int *elem_slot_out)
{
	const Node *other;
	const SiftAggCol *col = mapped_elem(x, mapped_rcol, expr, &other, false);

	if (col == NULL)
		return false;
	*elem_slot_out = col->slot;
	return true;
}

static const Node *
resid_arg(const Node *q)
{
	q = sift_strip_relabel_const(q);
	if (IsA(q, NullTest) && !((const NullTest *) q)->argisrow &&
		(((const NullTest *) q)->nulltesttype == IS_NOT_NULL ||
		 ((const NullTest *) q)->nulltesttype == IS_NULL))
		return (const Node *) ((const NullTest *) q)->arg;
	if (IsA(q, OpExpr))
	{
		const OpExpr *op = (const OpExpr *) q;

		if (list_length(op->args) == 2 && get_opcode(op->opno) == F_TEXTEQ &&
			OidIsValid(op->inputcollid) && get_collation_isdeterministic(op->inputcollid) && IsA(lsecond(op->args), Const))
			return linitial(op->args);
	}
	if (IsA(q, ScalarArrayOpExpr))
	{
		const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) q;

		if (sa->useOr && list_length(sa->args) == 2 && get_opcode(sa->opno) == F_TEXTEQ &&
			OidIsValid(sa->inputcollid) && get_collation_isdeterministic(sa->inputcollid) && IsA(lsecond(sa->args), Const))
			return linitial(sa->args);
	}
	return NULL;
}

static void
build_dead_lookup(const SiftAggExt *x, int d, int mapped_rcol, SiftTwoExtPlan *ext)
{
	SiftTwoDeadLookup *out = &ext->dead_lookup;
	const SiftAggXDim *dim;

	const int njexpr = list_length(x->jexpr);

	ext->dead_left_dim = d;
	ext->njexpr = njexpr;

	out->jexpr_dead_pay = palloc_array(int8, njexpr);
	memset(out->jexpr_dead_pay, -1, njexpr * sizeof(*out->jexpr_dead_pay));
	memset(out->resid_dead_pay, -1, sizeof(out->resid_dead_pay));
	if (d < 0 || mapped_rcol < 0)
		return;
	foreach_ptr(Node, q, x->on[d])
		if (!expr_false_when_mapped(q, x, &mapped_rcol, true))
			return;
	dim = &x->dim[d];
	for (int k = 0; k < dim->nkeys; k++)
	{
		const SiftAggCol *col;
		const Node *expr;
		const Node *key;
		int mr = mapped_rcol;

		if (dim->kx[k] == 0)
		{
			out->key[k] = sift_agg_xdim_key_col(dim, k);
			out->key_mask |= UINT32_C(1) << k;
			continue;
		}
		expr = list_nth(x->kexpr, dim->kx[k] - 1);
		key = gated_key(expr, x, &mr, true);
		col = direct_col(x, key != NULL ? key : expr);
		if (col != NULL)
		{
			out->key[k] = *col;
			out->key_mask |= UINT32_C(1) << k;
		}
	}
	foreach_ptr(Node, expr, x->jexpr)
	{
		const int s = foreach_current_index(expr);
		const Node *other;
		const SiftAggCol *col;

		if (mapped_elem(x, mapped_rcol, expr, &other, true) == NULL)
			continue;
		col = direct_col(x, other);
		if (col != NULL && col->src == SAGG_SRC_DIM && col->dim == d)
			out->jexpr_dead_pay[s] = col->slot;
	}
	foreach_ptr(Node, q, x->resid)
	{
		const Node *expr = resid_arg(q);
		const Node *other;
		const SiftAggCol *raw = mapped_elem(x, mapped_rcol, expr, &other, true);
		const SiftAggCol *mapped = raw != NULL ? direct_col(x, other) : NULL;

		if (mapped != NULL && mapped->src == SAGG_SRC_DIM && mapped->dim == d)
		{
			int8 *pay = &out->resid_dead_pay[raw->slot];

			if (*pay >= 0 && *pay != mapped->slot)
			{
				out->key_mask = 0;
				return;
			}
			*pay = mapped->slot;
		}
		else
		{
			raw = direct_col(x, expr);
			if (raw == NULL)
			{
				out->key_mask = 0;
				return;
			}
			out->raw_elem_cols |= UINT64CONST(1) << raw->slot;
		}
	}
}

static bool
sift_agg_two_dead_resid_ok(const SiftAggExt *x, int mapped_rcol, SiftTwoExtPlan *ext)
{
	foreach_ptr(Node, original, x->resid)
	{
		const Node *q = sift_strip_relabel_const(original);
		const Node *arg = resid_arg(q);
		int slot = -1;

		if (arg == NULL)
			return false;
		if (!sift_agg_two_dead_jexpr_elem(x, mapped_rcol, arg, &slot))
		{
			const SiftAggCol *col = direct_col(x, arg);

			if (!IsA(q, NullTest) || col == NULL || col->src != SAGG_SRC_ELEM)
				return false;
			slot = col->slot;
		}
		if (IsA(q, NullTest))
		{
			if (((const NullTest *) q)->nulltesttype == IS_NOT_NULL)
				ext->mapped_notnull_elem_mask |= UINT64CONST(1) << slot;
			else
				ext->mapped_null_elem_mask |= UINT64CONST(1) << slot;
		}
		else if (IsA(q, OpExpr))
		{
			OpExpr *op = copyObject((OpExpr *) q);
			Var *v = makeVar(INDEX_VAR, SIFT_AGG_ELEM_VATT + slot, TEXTOID, -1, exprCollation(arg), 0);

			linitial(op->args) = v;
			ext->mapped_elem_quals = lappend(ext->mapped_elem_quals, op);
			ext->mapped_elem_where_cols |= UINT64CONST(1) << slot;
		}
		else
		{
			ScalarArrayOpExpr *sa = copyObject((ScalarArrayOpExpr *) q);
			Var *v = makeVar(INDEX_VAR, SIFT_AGG_ELEM_VATT + slot, TEXTOID, -1, exprCollation(arg), 0);

			linitial(sa->args) = v;
			ext->mapped_elem_quals = lappend(ext->mapped_elem_quals, sa);
			ext->mapped_elem_where_cols |= UINT64CONST(1) << slot;
			if (sa->useOr && sift_agg_const_array_len(lsecond(sa->args)) > 1)
				ext->mapped_elem_multi_in_cols |= UINT64CONST(1) << slot;
		}
	}
	return true;
}

static const Var *
target_var(const Plan *plan, AttrNumber slot)
{
	const TargetEntry *te = get_tle_by_resno(plan->targetlist, slot);
	const Node *expr = te != NULL ? sift_strip_relabel_const((const Node *) te->expr) : NULL;

	return expr != NULL && IsA(expr, Var) ? (const Var *) expr : NULL;
}

static PlanState *
lookup_child(PlanState *ps)
{
	if (IsA(ps, SubqueryScanState))
		return ((SubqueryScanState *) ps)->subplan;
	return IsA(ps, CustomScanState) ? linitial(((CustomScanState *) ps)->custom_ps) : outerPlanState(ps);
}

static const Var *
lookup_var(PlanState *ps, const PlanState *target, AttrNumber slot)
{
	const Var *v = target_var(ps->plan, slot);

	for (; ps != target && v != NULL; v = target_var(ps->plan, v->varattno))
	{
		if (IsA(ps->plan, SubqueryScan))
		{
			if (v->varno != ((SubqueryScan *) ps->plan)->scan.scanrelid)
				return NULL;
		}
		else if (v->varno != (IsA(ps->plan, CustomScan) ? INDEX_VAR : OUTER_VAR))
			return NULL;
		ps = lookup_child(ps);
	}
	if (ps == target && v != NULL && IsA(target->plan, IndexOnlyScan) && v->varno == INDEX_VAR)
	{
		const IndexOnlyScan *ios = (const IndexOnlyScan *) target->plan;
		const TargetEntry *te = get_tle_by_resno(ios->indextlist, v->varattno);
		const Node *expr = te != NULL ? sift_strip_relabel_const((const Node *) te->expr) : NULL;

		v = expr != NULL && IsA(expr, Var) ? (const Var *) expr : NULL;
	}
	return v;
}

static bool
foreign_qual(Node *expr, Index *rel)
{
	if (expr == NULL)
		return false;
	if (IsA(expr, Var))
		return ((Var *) expr)->varno != *rel || ((Var *) expr)->varlevelsup != 0;
	if (IsA(expr, Param) || IsA(expr, SubPlan) || IsA(expr, AlternativeSubPlan))
		return true;
	return expression_tree_walker(expr, foreign_qual, rel);
}

static bool
collect_static_qual(SiftTwoDeadLookupPlan *out, Node *qual, Index rti)
{
	Node *copy;

	if (foreign_qual(qual, &rti) || !agg_node_quiet(qual))
		return false;
	copy = copyObject(qual);
	ChangeVarNodes(copy, rti, 1, 0);
	fix_opfuncids(copy);
	if (!list_member(out->static_quals, copy))
		out->static_quals = lappend(out->static_quals, copy);
	return true;
}

static const NestLoopParam *
key_param(const NestLoop *loop, const Node *expr)
{
	const Param *param = (const Param *) sift_strip_relabel_const(expr);

	if (loop == NULL || param == NULL || !IsA(param, Param) || param->paramkind != PARAM_EXEC)
		return NULL;
	foreach_node(NestLoopParam, p, loop->nestParams)
		if (p->paramno == param->paramid)
			return p;
	return NULL;
}

static bool
collect_key_qual(SiftTwoDeadLookupPlan *out, PlanState *root, PlanState *join, const Node *qual, Index rti)
{
	const OpExpr *op = (const OpExpr *) qual;
	const NestLoop *loop = join != NULL ? (const NestLoop *) join->plan : NULL;

	if (!IsA(op, OpExpr) || list_length(op->args) != 2 || !agg_coll_det(op->inputcollid))
		return false;
	for (int side = 0; side < 2; side++)
	{
		const Var *v = (const Var *) sift_strip_relabel_const(list_nth(op->args, side));
		const NestLoopParam *param = key_param(loop, list_nth(op->args, 1 - side));

		if (param == NULL || v == NULL || !IsA(v, Var) || v->varno != rti || v->varattno <= 0 ||
			op->inputcollid != v->varcollid || param->paramval->vartype != v->vartype ||
			op->opno != lookup_type_cache(v->vartype, TYPECACHE_EQ_OPR)->eq_opr)
			continue;
		foreach_node(TargetEntry, te, root->plan->targetlist)
		{
			const Var *key = lookup_var(root, join, te->resno);

			if (key == NULL || key->varno != OUTER_VAR || key->varattno != param->paramval->varattno)
				continue;
			for (int k = 0; k < SIFT_STAR_MAX_KEYS; k++)
				if (out->key_slot[k] == te->resno || out->key_slot[k] == 0)
				{
					if (out->key_attnum[k] != 0 && out->key_attnum[k] != v->varattno)
						return false;
					out->key_slot[k] = te->resno;
					out->key_attnum[k] = v->varattno;
					return true;
				}
		}
	}
	return false;
}

static bool
is_dead_lookup_scan(const Plan *p)
{
	return IsA(p, IndexScan) || IsA(p, IndexOnlyScan) || IsA(p, BitmapHeapScan) || IsA(p, SeqScan);
}

static bool
inspect_dead_dim_plan(PlanState *dim_ps, const struct SiftAggScanSrc *fact, SiftTwoDeadLookupPlan *out)
{
	PlanState *join = NULL;
	PlanState *distinct_ps = NULL;
	PlanState *inner = dim_ps;
	SiftAggDistinctOn distinct;
	const Scan *scan;
	List *index_quals = NIL;
	List *index_pred = NIL;
	int npay = 0;

	*out = (SiftTwoDeadLookupPlan) {0};
	if (inner == NULL)
		return false;
	while (!is_dead_lookup_scan(inner->plan))
	{
		const Plan *plan = inner->plan;

		if (plan->qual != NIL)
			return false;
		if (IsA(plan, NestLoop))
		{
			const NestLoop *loop = (const NestLoop *) plan;

			if (join != NULL || loop->join.jointype != JOIN_INNER || loop->join.joinqual != NIL)
				return false;
			join = inner;
			inner = innerPlanState(inner);
			continue;
		}
		if (IsA(plan, Limit))
		{
			const Limit *limit = (const Limit *) plan;
			const Const *count = (const Const *) limit->limitCount;

			if (join == NULL || out->has_limit_one || limit->limitOffset != NULL || limit->limitOption != LIMIT_OPTION_COUNT ||
				count == NULL || !IsA(count, Const) || count->consttype != INT8OID || count->constisnull ||
				DatumGetInt64(count->constvalue) != 1)
				return false;
			out->has_limit_one = true;
		}
		else if (IsA(plan, Result))
		{
			if (((const Result *) plan)->resconstantqual != NULL)
				return false;
		}
		else if (sift_agg_distinct_on(plan, &distinct))
		{
			if (distinct_ps != NULL)
				return false;
			distinct_ps = inner;
		}
		else if (!IsA(plan, SubqueryScan) && !(IsA(plan, Sort) && !out->has_limit_one))
			return false;
		inner = lookup_child(inner);
		if (inner == NULL)
			return false;
	}
	out->parameterized = join != NULL;
	if (agg_lookup_skip_unsafe(dim_ps, out->parameterized, fact))
		return false;
	if (IsA(inner->plan, IndexScan))
	{
		index_quals = ((IndexScan *) inner->plan)->indexqualorig;
		index_pred = RelationGetIndexPredicate(((IndexScanState *) inner)->iss_RelationDesc);
	}
	else if (IsA(inner->plan, IndexOnlyScan))
	{
		index_quals = ((IndexOnlyScan *) inner->plan)->recheckqual;
		index_pred = RelationGetIndexPredicate(((IndexOnlyScanState *) inner)->ioss_RelationDesc);
	}
	else if (IsA(inner->plan, BitmapHeapScan))
	{
		PlanState *outer = outerPlanState(inner);

		if (outer == NULL || !IsA(outer, BitmapIndexScanState))
			return false;
		index_quals = ((BitmapHeapScan *) inner->plan)->bitmapqualorig;
		index_pred = RelationGetIndexPredicate(((BitmapIndexScanState *) outer)->biss_RelationDesc);
	}
	else if (!IsA(inner->plan, SeqScan))
		return false;
	scan = (const Scan *) inner->plan;
	if (distinct_ps != NULL)
	{
		if (join != NULL)
			return false;
		for (int k = 0; k < distinct.nkey; k++)
		{
			const Var *v = lookup_var(lookup_child(distinct_ps), inner, distinct.key_att[k]);

			if (v == NULL || v->varno != scan->scanrelid || v->varattno <= 0 ||
				distinct.key_eqop[k] != lookup_type_cache(v->vartype, TYPECACHE_EQ_OPR)->eq_opr ||
				distinct.key_coll[k] != v->varcollid || !agg_coll_det(distinct.key_coll[k]))
				return false;
			out->unique_keys = lappend_int(out->unique_keys, v->varattno);
		}
	}
	foreach_ptr(Node, qual, scan->plan.qual)
		if (!collect_key_qual(out, dim_ps, join, qual, scan->scanrelid) && !collect_static_qual(out, qual, scan->scanrelid))
			return false;
	foreach_ptr(Node, qual, index_quals)
		if (!collect_key_qual(out, dim_ps, join, qual, scan->scanrelid) && !collect_static_qual(out, qual, scan->scanrelid))
			return false;
	foreach_ptr(Node, qual, index_pred)
		if (!collect_static_qual(out, qual, 1))
			return false;
	foreach_node(TargetEntry, te, dim_ps->plan->targetlist)
	{
		const Var *v = lookup_var(dim_ps, join != NULL ? join : inner, te->resno);

		if (join != NULL && v != NULL && v->varno == INNER_VAR)
			v = lookup_var(innerPlanState(join), inner, v->varattno);
		else if (join != NULL)
			continue;
		if (v == NULL || v->varno != scan->scanrelid || v->varattno <= 0)
			continue;
		if (npay == SIFT_STAR_MAX_PAY)
			return false;
		out->out_slot[npay] = te->resno;
		out->out_attnum[npay++] = v->varattno;
	}
	out->lookup_relid = RelationGetRelid(((ScanState *) inner)->ss_currentRelation);
	return true;
}

static AttrNumber
lookup_attnum(AttrNumber slot, const AttrNumber *slots, const AttrNumber *attnums, int n)
{
	for (int i = 0; i < n; i++)
		if (slots[i] == slot)
			return attnums[i];
	return InvalidAttrNumber;
}

void
sift_two_bind_dead_lookup_plan(const SiftAggXDim *dim, PlanState *ps, const struct SiftAggScanSrc *fact,
						   SiftTwoDeadLookup *lookup, MemoryContext cx)
{
	SiftTwoDeadLookupPlan scan;
	SiftTwoDeadLookupPlan bound = {0};
	MemoryContext old;
	bool ok;

	if (lookup->key_mask != (UINT32_C(1) << dim->nkeys) - 1)
		return;
	old = MemoryContextSwitchTo(cx);
	ok = inspect_dead_dim_plan(ps, fact, &scan);
	MemoryContextSwitchTo(old);
	if (!ok || scan.parameterized != dim->probed || (scan.parameterized && !scan.has_limit_one))
		return;
	for (int k = 0; k < dim->nkeys; k++)
	{
		AttrNumber slot = dim->kcol[k];

		bound.key_attnum[k] = scan.parameterized
			? lookup_attnum(slot, scan.key_slot, scan.key_attnum, SIFT_STAR_MAX_KEYS)
			: lookup_attnum(slot, scan.out_slot, scan.out_attnum, SIFT_STAR_MAX_PAY);
		if (bound.key_attnum[k] == InvalidAttrNumber ||
			(scan.unique_keys != NIL && !list_member_int(scan.unique_keys, bound.key_attnum[k])))
			return;
	}
	for (int p = 0; p < dim->npay; p++)
	{
		bound.out_attnum[p] = lookup_attnum(dim->pcol[p], scan.out_slot, scan.out_attnum, SIFT_STAR_MAX_PAY);
		if (bound.out_attnum[p] == InvalidAttrNumber)
			return;
	}
	bound.lookup_relid = scan.lookup_relid;
	bound.static_quals = scan.static_quals;
	bound.has_limit_one = scan.has_limit_one;
	bound.parameterized = scan.parameterized;
	lookup->plan = bound;
}

static int
jexpr_build_obj_rcol(const SiftAggExt *x, const Node *n)
{
	const FuncExpr *f;
	const Node *k, *v;
	const Var *var;

	n = sift_strip_relabel_const(n);
	if (n == NULL || !IsA(n, FuncExpr))
		return -1;
	f = (const FuncExpr *) n;
	if (f->funcid != F_JSONB_BUILD_OBJECT_ANY || f->funcvariadic || list_length(f->args) != 2)
		return -1;
	k = sift_strip_relabel_const((const Node *) linitial(f->args));
	if (k == NULL || !IsA(k, Const) || ((const Const *) k)->constisnull)
		return -1;
	v = sift_strip_relabel_const((const Node *) lsecond(f->args));
	if (v == NULL || !IsA(v, Var))
		return -1;
	var = (const Var *) v;
	if (var->varlevelsup != 0 || var->varattno < 1 || var->varattno > x->nrcol)
		return -1;
	return var->varattno - 1;
}

static bool
is_null_const(const Node *n)
{
	n = sift_strip_relabel_const(n);
	return n != NULL && IsA(n, Const) && ((const Const *) n)->constisnull;
}

bool
sift_two_jexpr_injective_dim_pay(const SiftAggExt *x, int jslot, uint32 lookup_dims, int *dim_out, int *pay_out)
{
	const Node *expr;
	const SiftAggCol *rc;
	int			rcol = -1;

	if (x == NULL || jslot < 0 || jslot >= list_length(x->jexpr))
		return false;
	expr = sift_strip_relabel_const((const Node *) list_nth(x->jexpr, jslot));
	if (expr == NULL)
		return false;
	if (IsA(expr, CaseExpr))
	{
		const CaseExpr *c = (const CaseExpr *) expr;
		const CaseWhen *w;
		const Node *cond, *arg;
		const NullTest *nt;
		const Var *var;
		int			cond_rcol;

		if (c->arg != NULL || list_length(c->args) != 1)
			return false;
		w = linitial_node(CaseWhen, c->args);
		cond = sift_strip_relabel_const((const Node *) w->expr);
		if (cond == NULL || !IsA(cond, NullTest) || ((const NullTest *) cond)->argisrow)
			return false;
		nt = (const NullTest *) cond;
		arg = sift_strip_relabel_const((const Node *) nt->arg);
		if (arg == NULL || !IsA(arg, Var))
			return false;
		var = (const Var *) arg;
		if (var->varlevelsup != 0 || var->varattno < 1 || var->varattno > x->nrcol)
			return false;
		cond_rcol = var->varattno - 1;
		if (nt->nulltesttype == IS_NULL)
		{
			if (!is_null_const((const Node *) w->result) ||
				jexpr_build_obj_rcol(x, (const Node *) c->defresult) != cond_rcol)
				return false;
		}
		else if (nt->nulltesttype == IS_NOT_NULL)
		{
			if ((c->defresult != NULL && !is_null_const((const Node *) c->defresult)) ||
				jexpr_build_obj_rcol(x, (const Node *) w->result) != cond_rcol)
				return false;
		}
		else
			return false;
		rcol = cond_rcol;
	}
	else
		rcol = jexpr_build_obj_rcol(x, expr);
	if (rcol < 0 || rcol >= x->nrcol)
		return false;
	rc = &x->rcol[rcol];
	if (rc->derive != 0 || rc->src != SAGG_SRC_DIM || !((lookup_dims >> rc->dim) & 1) ||
		rc->slot < 0 || rc->slot >= SIFT_STAR_MAX_PAY)
		return false;
	switch (rc->typid)
	{
		case TEXTOID:
		case VARCHAROID:
		case BPCHAROID:
		case INT2OID:
		case INT4OID:
		case INT8OID:
		case BOOLOID:
		case DATEOID:
		case UUIDOID:
			*dim_out = rc->dim;
			*pay_out = rc->slot;
			return true;
		default:
			return false;
	}
}

static int
elem_var_slot(const Node *n, Oid *vt)
{
	const Var  *v = (n = sift_strip_relabel_const(n)) != NULL && IsA(n, Var) ? (const Var *) n : NULL;

	if (v == NULL || v->varno != INDEX_VAR || v->varattno < SIFT_AGG_ELEM_VATT || v->varattno >= SIFT_AGG_ELEM_VATT + SIFT_AGG_XELEM_COLS)
		return -1;
	if (vt != NULL)
		*vt = v->vartype;
	return v->varattno - SIFT_AGG_ELEM_VATT;
}

int
sift_agg_two_elem_single_eq_slot(const Node *s)
{
	Oid			vt = InvalidOid, opno = InvalidOid, coll = InvalidOid, opf;
	int			slot = -1;

	if (s != NULL && IsA(s, OpExpr) && list_length(((const OpExpr *) s)->args) == 2)
	{
		const OpExpr *op = (const OpExpr *) s;
		const Node *l = sift_strip_relabel_const(linitial(op->args)), *r = sift_strip_relabel_const(lsecond(op->args));
		bool		lc = l != NULL && (IsA(l, Const) || (IsA(l, Param) && ((const Param *) l)->paramkind == PARAM_EXTERN));
		bool		rc = r != NULL && (IsA(r, Const) || (IsA(r, Param) && ((const Param *) r)->paramkind == PARAM_EXTERN));

		if ((rc && (slot = elem_var_slot(l, &vt)) >= 0) || (lc && (slot = elem_var_slot(r, &vt)) >= 0))
		{ opno = op->opno; coll = op->inputcollid; }
	}
	else if (s != NULL && IsA(s, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) s)->useOr &&
			 list_length(((const ScalarArrayOpExpr *) s)->args) == 2 &&
			 sift_agg_const_array_len(lsecond(((const ScalarArrayOpExpr *) s)->args)) == 1 &&
			 (slot = elem_var_slot(linitial(((const ScalarArrayOpExpr *) s)->args), &vt)) >= 0)
	{ opno = ((const ScalarArrayOpExpr *) s)->opno; coll = ((const ScalarArrayOpExpr *) s)->inputcollid; }
	if (slot < 0 || !OidIsValid(opf = sift_default_btree_opfamily(vt)) ||
		get_op_opfamily_strategy(opno, opf) != BTEqualStrategyNumber ||
		((vt == TEXTOID || vt == VARCHAROID || vt == BPCHAROID) && !sift_text_bytes_equal(coll)))
		return -1;
	return slot;
}
