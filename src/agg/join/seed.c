/*
 * agg/join/seed.c - the Ext of the scan of a join of the fact table, its dimensions and their keys as the pipe probes them (sift_agg_join_seed_dims, agg/join/pairs.h).
 */
#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/tlist.h"
#include "catalog/pg_collation_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "parser/parsetree.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rangetypes.h"
#include "utils/typcache.h"

#include "agg/agg.h"
#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan/unnest.h"
#include "agg/cost/card.h"
#include "agg/dim_keys.h"
#include "agg/ext.h"
#include "agg/exists_plan.h"
#include "agg/jsonb_check.h"
#include "agg/join/pairs.h"
#include "agg/join/plan.h"
#include "agg/join/push.h"
#include "agg/join/series_plan.h"
#include "agg/source_rel.h"
#include "agg/join/shape.h"
#include "agg/lateral_plan.h"
#include "agg/expr/pg.h"
#include "agg/unnest/exists.h"
#include "agg/unnest/jsonb.h"
#include "agg/unnest/late.h"
#include "agg/safety.h"
#include "agg/star/run.h"
#include "agg/unique_key.h"

static bool
rel_outputs(const RelOptInfo *rel, const Var *v)
{
	foreach_ptr(Node, n, rel->reltarget->exprs)
	{
		const Var  *out = sift_agg_plain_var(n);

		if (out != NULL && out->varattno == v->varattno && out->varno == v->varno)
			return true;
	}
	return false;
}

/* Are the pairs of dimension d, an earlier inner, left or range join, joined with their payload before dimension dim probes */
static bool
payload_before(const SiftAggJoinShape *sh, int d, int dim)
{
	return d == SIFT_AGG_SERIES_DIM || (d < dim && (sh->dim[d].mode == SAGG_J_INNER_EQUI || sh->dim[d].mode == SAGG_J_LEFT_EQUI || sh->dim[d].mode == SAGG_J_RANGE_SMALL || sh->dim[d].mode == SAGG_J_RANGE_LEFT));
}

static bool
d_is_test_elem(const AggPlan *p, const Var *v, int dim, SiftAggCol *out)
{
	foreach_ptr(SiftAggExistsTestDim, td, p->test_dims)
		if (dim >= td->dim && dim < td->dim + td->ndims && td->elem_rel != NULL && v->varno == td->elem_rel->relid)
			return sift_agg_unnest_test_elem_col(p, dim, v, out);
	return false;
}

/* the column of the probing side a key is: of the index, of the unnest's element, or a payload column of an earlier dimension */
static bool
probe_col(AggPlan *p, const SiftAggJoinShape *sh, const Var *v, int dim, SiftAggCol *out)
{
	bool		ok;

	if (v->varno == p->rel->relid)
		ok = sift_agg_plan_read_column(p, (const Expr *) v, false, out);
	else if (p->elem_rel != NULL && v->varno == p->elem_rel->relid)
		ok = sift_agg_unnest_column(p, (const Expr *) v, out);
	else if (sh->test_dims != NIL && d_is_test_elem(p, v, dim, out))
		ok = true;
	else
		ok = sift_agg_star_column(p, (const Expr *) v, out) && (out->src != SAGG_SRC_DIM || payload_before(sh, out->dim, dim));
	return ok && sift_agg_key_type_ok(out->typid);
}

/* a key probed by an expression: the expression over the virtual attributes of the columns of the pairs, each one a column the join can give before the dimension is probed */
static bool
seed_key_expr(AggPlan *p, const SiftAggJoinShape *sh, int dim, const Node *probe, SiftAggXDim *xd, int k)
{
	RelOptInfo *elem = p->elem_rel;
	const int  *map = p->elem_map;
	const int	stream = p->elem_stream;
	Node	   *e;

	if (sh->test_dims != NIL && dim >= sh->nmain &&
		!sift_agg_unnest_test_info(p, dim, true, &p->elem_rel, &p->elem_map, &p->elem_stream, NULL, NULL))
		return false;
	e = sift_agg_pair_expr(p, (Node *) probe);
	p->elem_rel = elem;
	p->elem_map = map;
	p->elem_stream = stream;
	if (e == NULL)
		return false;
	foreach_node(Var, v, pull_var_clause(e, PVC_RECURSE_PLACEHOLDERS))
	{
		const SiftAggCol *col = &p->xseed->rcol[v->varattno - 1];

		if (col->src == SAGG_SRC_DIM ? !payload_before(sh, col->dim, dim) : sift_agg_class(col->typid) == SAGG_C_NONE)
			return false;
	}
	p->xseed->kexpr = lappend(p->xseed->kexpr, e);
	if (p->root != NULL)
	{
		List	   *q = p->root->parse->jointree != NULL && p->root->parse->jointree->quals != NULL
			? list_copy(make_ands_implicit((Expr *) p->root->parse->jointree->quals)) : NIL;

		if (sh->fact->baserestrictinfo != NIL)
			q = list_concat(q, extract_actual_clauses(sh->fact->baserestrictinfo, false));
		p->kexpr_raises |= agg_planned_expr_may_raise_after(p->root, unconstify(Node *, probe),
															q != NIL ? (Node *) make_ands_explicit(q) : NULL);
	}
	else
		p->kexpr_raises |= agg_node_may_raise((Node *) e);
	xd->kx[k] = list_length(p->xseed->kexpr);
	xd->ftype[k] = exprType(probe);
	return true;
}

typedef struct ValuesSubstCtx
{
	Index		rti;
	const List *row;
	bool		ok;
} ValuesSubstCtx;

static const Const *
values_cell_const(const List *row, int att)
{
	const Node *cell;

	if (att < 1 || att > list_length(row))
		return NULL;
	cell = list_nth(row, att - 1);
	while (IsA(cell, RelabelType))
		cell = (const Node *) ((const RelabelType *) cell)->arg;
	return IsA(cell, Const) ? (const Const *) cell : NULL;
}

static Node *
subst_values_vars(Node *n, ValuesSubstCtx *c)
{
	if (n == NULL || !c->ok)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;
		const Const *cell;

		if (v->varlevelsup != 0 || v->varno != c->rti ||
			(cell = values_cell_const(c->row, v->varattno)) == NULL)
		{
			c->ok = false;
			return NULL;
		}
		return (Node *) copyObject(unconstify(Const *, cell));
	}
	return expression_tree_mutator(n, subst_values_vars, c);
}

static int
cmp_range_lower(const void *a, const void *b, void *arg)
{
	TypeCacheEntry *tc = (TypeCacheEntry *) arg;
	RangeBound	la,
				ua,
				lb,
				ub;
	bool		ea,
				eb;

	range_deserialize(tc, *(RangeType *const *) a, &la, &ua, &ea);
	range_deserialize(tc, *(RangeType *const *) b, &lb, &ub, &eb);
	return range_cmp_bounds(tc, &la, &lb);
}

/* Singleton RTE_VALUES for jd with at most max_rows rows, or NULL. */
static const RangeTblEntry *
values_rte_of(PlannerInfo *root, const SiftAggJoinDim *jd, int max_rows, Index *rti_out, int *nrows_out)
{
	const RangeTblEntry *rte;
	Index		rti;
	int			nrows;

	if (jd->lateral || jd->nkeys != 1 || bms_membership(jd->rels) != BMS_SINGLETON)
		return NULL;
	rti = bms_singleton_member(jd->rels);
	rte = planner_rt_fetch(rti, root);
	if (rte->rtekind != RTE_VALUES)
		return NULL;
	nrows = list_length(rte->values_lists);
	if (nrows > max_rows)
		return NULL;
	*rti_out = rti;
	*nrows_out = nrows;
	return rte;
}

/* True when a VALUES period join has constant pairwise-disjoint ranges (at most one match per fact row). */
static bool
values_period_disjoint(PlannerInfo *root, const SiftAggJoinDim *jd)
{
	const RangeTblEntry *rte;
	Index		rti;
	int			nrows,
				nr = 0;
	TypeCacheEntry *tc;
	RangeType  *ranges[256];
	bool		ok = true;

	if ((jd->mode != SAGG_J_RANGE_SMALL && jd->mode != SAGG_J_RANGE_LEFT) ||
		(rte = values_rte_of(root, jd, (int) lengthof(ranges), &rti, &nrows)) == NULL)
		return false;
	if (nrows <= 1)
		return true;
	tc = lookup_type_cache(jd->key[0]->vartype, TYPECACHE_RANGE_INFO);
	if (tc->rngelemtype == NULL)
		return false;
	if (jd->kexpr[0] != NULL &&
		(contain_volatile_functions((Node *) jd->kexpr[0]) || !sift_agg_pgexpr_plan_ok(NULL, (const Expr *) jd->kexpr[0])))
		return false;
	foreach_ptr(List, row, rte->values_lists)
	{
		const Const *c;
		RangeType  *r;

		if (jd->kexpr[0] == NULL)
			c = values_cell_const(row, jd->key[0]->varattno);
		else
		{
			ValuesSubstCtx sc = {.rti = rti,.row = row,.ok = true};
			Node	   *sub = subst_values_vars(copyObject(unconstify(Node *, jd->kexpr[0])), &sc);
			Node	   *ev = sc.ok ? eval_const_expressions(root, sub) : NULL;

			while (ev != NULL && IsA(ev, RelabelType))
				ev = (Node *) ((const RelabelType *) ev)->arg;
			c = ev != NULL && IsA(ev, Const) ? (const Const *) ev : NULL;
		}
		if (c == NULL)
		{
			ok = false;
			break;
		}
		if (c->constisnull)
			continue;
		r = DatumGetRangeTypeP(c->constvalue);
		if (!RangeIsEmpty(r))
		{
			if (nr >= (int) lengthof(ranges))
			{
				ok = false;
				break;
			}
			ranges[nr++] = r;
		}
	}
	if (ok && nr > 1)
	{
		qsort_arg(ranges, nr, sizeof(RangeType *), cmp_range_lower, tc);
		for (int i = 0; i + 1 < nr && ok; i++)
			if (range_overlaps_internal(tc, ranges[i], ranges[i + 1]))
				ok = false;
	}
	return ok;
}

/* True when a VALUES equi-join has constant pairwise-distinct keys (e.g. union_collapse all_eq). */
static bool
values_equi_unique(PlannerInfo *root, const SiftAggJoinDim *jd)
{
	const RangeTblEntry *rte;
	Index		rti;
	int			nrows,
				att,
				n = 0;
	Oid			eq_fn;
	Datum		vals[64];

	if ((jd->mode != SAGG_J_INNER_EQUI && jd->mode != SAGG_J_LEFT_EQUI) ||
		jd->kexpr[0] != NULL || jd->null_safe[0] ||
		!OidIsValid(jd->kopno[0]) || !agg_coll_det(jd->kcoll[0]) ||
		(rte = values_rte_of(root, jd, (int) lengthof(vals), &rti, &nrows)) == NULL)
		return false;
	if (nrows <= 1)
		return true;
	att = jd->key[0]->varattno;
	eq_fn = get_opcode(jd->kopno[0]);
	if (!OidIsValid(eq_fn))
		return false;
	foreach_ptr(List, row, rte->values_lists)
	{
		const Const *c = values_cell_const(row, att);

		if (c == NULL)
			return false;
		if (c->constisnull)
			continue;
		for (int i = 0; i < n; i++)
			if (DatumGetBool(OidFunctionCall2Coll(eq_fn, jd->kcoll[0], vals[i], c->constvalue)))
				return false;
		if (n >= (int) lengthof(vals))
			return false;
		vals[n++] = c->constvalue;
	}
	return true;
}

bool
sift_agg_join_seed_dims(AggPlan *p, const SiftAggJoinShape *sh, GroupPathExtraData *extra, bool allow_tests)
{
	SiftAggExt  *x;

	if (sh->series != NULL)
	{
		if (!sift_agg_series_seed(p, sh->elem, sh->series, sh->elem_left))
			return false;
		x = p->xseed;
	}
	else if (sh->elem != NULL)
	{
		if (!sift_agg_unnest_seed(p, sh->elem, &sh->rte, sh->elem_left))
			return false;
		p->test_dims = sh->test_dims;
		if (allow_tests)
			sift_agg_unnest_tests_beside(p, &sh->rte, p->out, extra, sh->splits);
		x = p->xseed;
		x->elem.semi = sh->semi;
	}
	else if (allow_tests && sh->splits != NIL && !sift_agg_unnest_tests_seed(p, extra, sh->splits))
		return false;
	else
	{
		p->test_dims = sh->test_dims;
		if (allow_tests && sh->splits == NIL)
			sift_agg_unnest_exists_seed(p, extra);
		if ((x = p->xseed) == NULL)
		{
			if (sh->test_dims != NIL)
				return false;
			p->xseed = x = sift_agg_ext_new();
		}
	}
	p->spec.ext = x;
	x->nmain = (sh->semi || sh->test_dims != NIL) ? sh->nmain : sh->nd;
	x->td_after = sh->td_split ? sh->td_after : x->nmain;
	x->td_empty_none = sh->td_split ? sh->td_empty_none : 0;
	x->td_empty_any_row = sh->td_split ? sh->td_empty_any_row : 0;
	p->ext_no_fanout = true;
	for (int d = 0; d < sh->nd; d++)
	{
		const SiftAggJoinDim *jd = &sh->dim[d];
		SiftAggXDim *xd = &x->dim[d];
		const bool	dim_at_most_one = sift_star_filters(jd->mode) ||
			values_period_disjoint(p->root, jd) ||
			((jd->mode == SAGG_J_INNER_EQUI || jd->mode == SAGG_J_LEFT_EQUI) &&
			 (jd->lateral ? !jd->ranked :
			  (jd->key_relid != 0 && bms_membership(jd->rels) == BMS_SINGLETON &&
			   sift_agg_join_unique_on_keys(p->root, jd)) ||
			  values_equi_unique(p->root, jd)));

		xd->mode = jd->mode;
		xd->first_row = jd->lateral && !jd->probed;
		xd->probed = jd->probed;
		xd->at_most_one = jd->mode == SAGG_J_LEFT_EQUI &&
			(jd->lateral ? !jd->ranked : jd->key_relid != 0 && sift_agg_join_unique_on_keys(p->root, jd));
		p->ext_no_fanout &= dim_at_most_one;
		xd->nkeys = jd->nkeys;
		p->ext_on_keeps_fact |= jd->on != NIL && sift_star_keeps_fact(jd->mode);
		for (int k = 0; k < jd->nkeys; k++)
		{
			SiftAggCol	col;

			if ((!sift_star_period(jd->mode) && !sift_agg_key_type_ok(jd->key[k]->vartype)) || (jd->kexpr[k] == NULL && !rel_outputs(jd->rel, jd->key[k])))
				return false;
			if (!IsA(jd->probe[k], Var))
			{
				if (!seed_key_expr(p, sh, d, jd->probe[k], xd, k))
					return false;
			}
			else if (probe_col(p, sh, (const Var *) jd->probe[k], d, &col))
			{
				xd->fatt[k] = col.attno;
				xd->ftype[k] = col.typid;
				xd->fsrc[k] = col.src;
				xd->fdim[k] = col.dim;
				xd->fslot[k] = col.slot;
			}
			else
				return false;
			xd->ktype[k] = jd->key[k]->vartype;
			xd->kres[k] = jd->kexpr[k] != NULL ? jd->kpos[k] : 0;
			xd->kcol[k] = jd->key[k]->varattno;
			xd->kvarno[k] = bms_membership(jd->rels) == BMS_SINGLETON ? 0 : jd->key[k]->varno;
			if (jd->null_safe[k])
				xd->null_safe |= UINT32_C(1) << k;
		}
		xd->plan_rows = jd->rel->rows;
		if (jd->nkeys == 1 && jd->kexpr[0] == NULL && !jd->null_safe[0] && !jd->lateral)
			(void) sift_agg_dim_dense_bytes(p->root, jd->rel, jd->mode, jd->nkeys, jd->key[0],
											xd->ftype[0], sift_agg_star_budget(sh->nd), &xd->span, &xd->sparse);
		p->dim_rels = lappend(p->dim_rels, jd->rel);
		x->ndims = d + 1;
	}
	x->dim_null_skips_fact = sift_agg_join_dim_null_skip_mask(p->root, p->out, sh);
	if (p->test_dims != NIL && !sift_agg_unnest_seed_test_dims(p, sh))
		return false;
	return true;
}

static bool
rcol_raises(const SiftAggCol *c)
{
	return (c->jleaf > 0 && !c->jtype && (c->typid == FLOAT8OID || c->typid == FLOAT4OID || c->typid == BOOLOID || c->jint)) || c->jmember > 0;
}

static bool
rcol_in_kexpr_walker(Node *n, void *attno)
{
	return n != NULL && ((IsA(n, Var) && ((const Var *) n)->varattno == *(const int *) attno) || expression_tree_walker(n, rcol_in_kexpr_walker, attno));
}

static bool
ext_key_probes_raise(const AggPlan *p, PlannerInfo *root, const SiftAggExt *x)
{
	bool		raises = p->kexpr_raises;

	const bool	skip_td_late = p->test_dims != NIL && sift_agg_test_dim_keys_exact_safe(p);

	for (int d = 0; d < x->ndims; d++)
	{
		if (skip_td_late && d >= x->nmain)
			continue;
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_late_key(x, &x->dim[d], k))
				return true;
	}

	for (int i = 0; !raises && i < x->nrcol; i++)
	{
		const SiftAggCol *c = &x->rcol[i];
		int			att = i + 1;

		raises = (rcol_raises(c) || (!skip_td_late && sift_agg_late_col(x, c->src, c->slot))) &&
			rcol_in_kexpr_walker((Node *) x->kexpr, &att);
	}
	return raises;
}

SiftAggExt *
sift_agg_spec_ext(AggPlan *p)
{
	SiftAggExt *x = p->xseed;

	if (x == NULL)
		return NULL;
	if (!x->elem.semi && p->test_dims == NIL)
		x->nmain = x->td_after = x->ndims;
	x->quals_first = agg_planned_rinfos_may_raise(p->root, p->rel->baserestrictinfo);
	if (x->elem.semi && x->nmain == 0)
		x->empty_reads = (x->quals_first || x->elem.fn != SAGG_E_UNNEST || x->elem_array != NIL) ? SAGG_EMPTY_ALL : SAGG_EMPTY_NONE;
	else
		x->empty_reads = x->quals_first && x->nmain > 0 ? sift_agg_join_empty_reads(p->root, p->out, p->rel->relid, p->elem_rel != NULL ? p->elem_rel->relids : NULL) : SAGG_EMPTY_NONE;
	x->key_raises = ext_key_probes_raise(p, p->root, x);
	x->probe_empty = x->key_raises && x->ndims > 0 ?
		sift_agg_join_probe_empty_reads(p->root, p->out, p->rel->relid, p->elem_rel != NULL ? p->elem_rel->relids : NULL, true) : SAGG_EMPTY_NONE;
	x->first_quals = x->empty_reads == SAGG_EMPTY_FIRST ? sift_agg_join_first_quals(p->root, p->rel) : NIL;
	return x;
}
