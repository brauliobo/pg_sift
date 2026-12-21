/*
 * agg/cost/range_join.c - the rows of a join of a column with the ranges of a list: `event_date <@ periods.range`.
 *
 * PostgreSQL estimates `elem <@ range` and `range @> elem` between two relations with contjoinsel, a constant 0.001 whatever the ranges hold, so a join of a table with
 * the two ranges of a VALUES list that cover a quarter of its dates is estimated at 60 rows where it returns thousands, and everything above it (nested loops that
 * rescan an aggregate, the price of the normal plan the scan is compared with) is priced for those rows. When the ranges are constants the statistics of the column say
 * how many rows each of them takes: the selectivity of the join clause, which the planner caches in the clause (norm_selec, outer_selec), is the mean over the ranges
 * of the share of the table's rows (those its own conditions keep) that the range takes.
 */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_type.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/array.h"
#include "utils/date.h"
#include "utils/datetime.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rangetypes.h"
#include "utils/selfuncs.h"
#include "utils/typcache.h"

#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cost/derived_preagg.h"
#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/safety.h"
#include "agg/settings.h"
#include "core/steps.h"

/* the constants of column `resno` of the VALUES list a CTE or a VALUES entry reads, false when it is anything else; skips NULLs only when allow_null */
static bool
list_column_vals(PlannerInfo *root, RangeTblEntry *rte, int resno, bool allow_null, List **out)
{
	RangeTblEntry *values = rte;

	*out = NIL;
	if (rte->rtekind == RTE_CTE)
	{
		PlannerInfo *body = sift_agg_cte_root(root, rte);
		Query	   *q;
		TargetEntry *te = NULL;
		Var		   *v;

		if (body == NULL)
			return false;
		q = body->parse;
		if (q->hasAggs || q->hasWindowFuncs || q->hasTargetSRFs || q->setOperations || q->limitCount ||
			q->jointree == NULL || q->jointree->quals != NULL || list_length(q->jointree->fromlist) != 1)
			return false;
		foreach_node(TargetEntry, t, q->targetList)
			if (t->resno == resno && !t->resjunk)
				te = t;
		if (te == NULL || !IsA(te->expr, Var))
			return false;
		v = (Var *) te->expr;
		values = rt_fetch(v->varno, q->rtable);
		resno = v->varattno;
	}
	if (values->rtekind != RTE_VALUES || values->values_lists == NIL)
		return false;
	foreach_ptr(List, row, values->values_lists)
	{
		Node	   *e = list_nth(row, resno - 1);

		if (!IsA(e, Const))
			return false;
		if (((Const *) e)->constisnull)
		{
			if (!allow_null)
				return false;
			continue;
		}
		*out = lappend(*out, e);
	}
	return true;
}

static List *
list_column(PlannerInfo *root, RangeTblEntry *rte, int resno)
{
	List	   *out;

	return list_column_vals(root, rte, resno, false, &out) ? out : NIL;
}

/* the btree operator of the strategy for the type, 0 when it has none */
static Oid
elem_operator(Oid typid, int strategy)
{
	TypeCacheEntry *tc = lookup_type_cache(typid, TYPECACHE_BTREE_OPFAMILY);

	if (!OidIsValid(tc->btree_opf))
		return InvalidOid;
	return get_opfamily_member(tc->btree_opf, tc->btree_opintype, tc->btree_opintype, strategy);
}

/* the conditions of the range on the column, as the planner would see them as restrictions of the table; false when the range is not one of the type the column has */
static bool
range_conds(Var *col, Const *range, List **conds, bool *empty)
{
	TypeCacheEntry *rt = lookup_type_cache(range->consttype, TYPECACHE_RANGE_INFO);
	RangeBound	lower,
				upper;

	if (rt->rngelemtype == NULL || rt->rngelemtype->type_id != exprType((Node *) col))
		return false;
	range_deserialize(rt, DatumGetRangeTypeP(range->constvalue), &lower, &upper, empty);
	if (*empty)
		return true;
	for (int side = 0; side < 2; side++)
	{
		RangeBound *b = side == 0 ? &lower : &upper;
		int			strategy = side == 0 ? (b->inclusive ? BTGreaterEqualStrategyNumber : BTGreaterStrategyNumber) :
			(b->inclusive ? BTLessEqualStrategyNumber : BTLessStrategyNumber);
		Oid			op;
		Const	   *k;

		if (b->infinite)
			continue;
		if (!OidIsValid(op = elem_operator(rt->rngelemtype->type_id, strategy)))
			return false;
		k = makeConst(rt->rngelemtype->type_id, exprTypmod((Node *) col), exprCollation((Node *) col), rt->rngelemtype->typlen, b->val, false, rt->rngelemtype->typbyval);
		*conds = lappend(*conds, make_opclause(op, BOOLOID, false, (Expr *) copyObject(col), (Expr *) k, InvalidOid, exprCollation((Node *) col)));
	}
	return true;
}

/*
 * The one condition of the table when it is the union of the ranges itself, NULL otherwise. PostgreSQL already estimated it and each of its arms when it sized the
 * table and keeps those selectivities in the condition, so the share of the union and of each range read from it cost no new look at the statistics (with a btree
 * on the column each look descends the index for the column's current bounds).
 */
static const RestrictInfo *
restr_as_union(List *restr, List *union_conds)
{
	const RestrictInfo *rinfo = linitial_node(RestrictInfo, restr);
	Node	   *one = (Node *) make_orclause(union_conds);

	if (list_length(restr) != 1 || rinfo->orclause == NULL)
		return NULL;
	fix_opfuncids(one);
	if (!equal(rinfo->clause, one))
		return NULL;
	const List *arms = ((BoolExpr *) rinfo->orclause)->args;

	SIFT_LINEAR_WALK(arm_w, list_length(arms));
	foreach_ptr(Node, arm, arms)
	{
		SIFT_WALK_STEP(arm_w);
		if (!is_andclause(arm))
			return NULL;
	}
	return rinfo;
}

/*
 * The rows a join clause `col <@ range` (or `range @> col`) between the table `rel` and a list of constant ranges keeps: the selectivity of the clause is the mean over
 * the ranges of the share of the table's rows that its own conditions keep and the range takes. Set in the clause for the planner to read when it counts the join.
 */
static void
range_join_clause(PlannerInfo *root, RelOptInfo *rel, RestrictInfo *rinfo)
{
	OpExpr	   *op;
	Node	   *a,
			   *b;
	Var		   *col,
			   *rng;
	RangeTblEntry *other;
	List	   *ranges;
	List	   *restr = rel->baserestrictinfo;
	double		sum,
				alone = 0,
				together = -1,
				base;
	List	   *union_conds = NIL,
			   *cond_lists = NIL;

	if (rinfo->norm_selec >= 0 || !IsA(rinfo->clause, OpExpr))
		return;
	op = (OpExpr *) rinfo->clause;
	if (list_length(op->args) != 2 || (op->opfuncid != F_ELEM_CONTAINED_BY_RANGE && op->opfuncid != F_RANGE_CONTAINS_ELEM))
		return;
	a = linitial(op->args);
	b = lsecond(op->args);
	if (op->opfuncid == F_RANGE_CONTAINS_ELEM)
	{
		Node	   *t = a;

		a = b;
		b = t;
	}
	if (!IsA(a, Var) || !IsA(b, Var))
		return;
	col = (Var *) a;
	rng = (Var *) b;
	if (col->varno != rel->relid || col->varlevelsup != 0 || rng->varlevelsup != 0 || rng->varno == rel->relid || col->varattno <= 0 || rng->varattno <= 0)
		return;
	other = planner_rt_fetch(rng->varno, root);
	if ((ranges = list_column(root, other, rng->varattno)) == NIL)
		return;
	base = restr == NIL ? 1.0 : clauselist_selectivity(root, restr, rel->relid, JOIN_INNER, NULL);
	if (base <= 0)
		return;
	foreach_node(Const, r, ranges)
	{
		List	   *conds = NIL;
		bool		empty = false;

		if (r->consttype != exprType((Node *) rng) || !range_conds(col, r, &conds, &empty))
			return;
		if (empty)
			continue;
		cond_lists = lappend(cond_lists, conds);
		union_conds = lappend(union_conds, conds == NIL ? (Node *) makeBoolConst(true, false) : (Node *) make_andclause(conds));
	}
	/*
	 * The conditions of the table are no independent evidence when they already keep the rows of the ranges (the statement says the same ranges twice, as a filter
	 * and as the join): every row it keeps is in a range, and the join returns the rows it keeps times the ranges each is in, the sum of the shares of the ranges
	 * over the share of their union. Those rows need no estimate of the table's conditions together with each range, which is the dear one (the statistics of
	 * several columns are read for each).
	 */
	if (restr != NIL && union_conds != NIL && predicate_implied_by(list_make1(make_orclause(union_conds)), restr, false))
	{
		const RestrictInfo *same = restr_as_union(restr, union_conds);
		double		one = clauselist_selectivity(root, same != NULL ? restr : list_make1(make_orclause(union_conds)), rel->relid, JOIN_INNER, NULL);

		if (one > 0)
		{
			if (same != NULL)
				foreach_node(BoolExpr, arm, ((BoolExpr *) same->orclause)->args)
					alone += clauselist_selectivity(root, arm->args, rel->relid, JOIN_INNER, NULL);
			else
				foreach_ptr(List, conds, cond_lists)
					alone += clauselist_selectivity(root, conds, rel->relid, JOIN_INNER, NULL);
			together = Max(alone / one, 1.0);
		}
	}
	if (together < 0)
	{
		together = 0;
		foreach_ptr(List, conds, cond_lists)
			together += Min(clauselist_selectivity(root, list_concat(list_copy(restr), conds), rel->relid, JOIN_INNER, NULL) / base, 1.0);
	}
	sum = together;
	rinfo->norm_selec = rinfo->outer_selec = Max(sum / list_length(ranges), 0.0);
}

void
sift_agg_range_join_rows(PlannerInfo *root, RelOptInfo *rel)
{
	if (!sift_enable_agg || sift_planning_without_sift_agg)
		return;
	foreach_node(RestrictInfo, rinfo, rel->joininfo)
		range_join_clause(root, rel, rinfo);
}

static const Var *
strip_var(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n != NULL && IsA(n, Var) && ((const Var *) n)->varlevelsup == 0 ? (const Var *) n : NULL;
}

static bool
dim_range_consts(PlannerInfo *root, const Var *rng, List **out)
{
	RangeTblEntry *rte = planner_rt_fetch(rng->varno, root);
	RelOptInfo *dim = rng->varno < (Index) root->simple_rel_array_size ? root->simple_rel_array[rng->varno] : NULL;

	if (list_column_vals(root, rte, rng->varattno, true, out))
		return true;
	if (dim != NULL && dim->rtekind == RTE_SUBQUERY && dim->subroot != NULL)
	{
		const Query *q = dim->subroot->parse;
		const TargetEntry *te = NULL;
		const Var  *v;

		if (!q->hasAggs && !q->hasWindowFuncs && !q->hasTargetSRFs && !q->setOperations && !q->limitCount &&
			q->jointree != NULL && q->jointree->quals == NULL && list_length(q->jointree->fromlist) == 1)
		{
			foreach_node(TargetEntry, t, q->targetList)
				if (t->resno == rng->varattno && !t->resjunk)
					te = t;
			v = te != NULL ? strip_var((const Node *) te->expr) : NULL;
			if (v != NULL && list_column_vals(dim->subroot, rt_fetch(v->varno, q->rtable), v->varattno, true, out))
				return true;
		}
	}
	if (dim != NULL && dim->rtekind == RTE_RELATION)
	{
		foreach_node(RestrictInfo, ri, dim->baserestrictinfo)
		{
			const Node *cl = (const Node *) ri->clause;

			if (IsA(cl, OpExpr) && list_length(((const OpExpr *) cl)->args) == 2)
			{
				const OpExpr *op = (const OpExpr *) cl;
				const Node *a = linitial(op->args),
						   *b = lsecond(op->args);
				const Var  *v = strip_var(a);
				const Const *c = IsA(b, Const) ? (const Const *) b : NULL;
				const bool	eq = get_oprrest(op->opno) == F_EQSEL;
				bool		sub = op->opfuncid == F_RANGE_CONTAINED_BY;

				if (v == NULL && IsA(a, Const))
				{
					v = strip_var(b);
					c = (const Const *) a;
					sub = op->opfuncid == F_RANGE_CONTAINS;
				}
				if (v != NULL && c != NULL && v->varno == rng->varno && v->varattno == rng->varattno && (eq || sub))
				{
					*out = c->constisnull ? NIL : list_make1((Const *) c);
					return true;
				}
			}
			else if (IsA(cl, ScalarArrayOpExpr))
			{
				const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) cl;
				const Var  *v = list_length(sa->args) == 2 ? strip_var(linitial(sa->args)) : NULL;
				const Node *arr = list_length(sa->args) == 2 ? lsecond(sa->args) : NULL;

				if (sa->useOr && v != NULL && v->varno == rng->varno && v->varattno == rng->varattno &&
					get_oprrest(sa->opno) == F_EQSEL && IsA(arr, Const) && !((const Const *) arr)->constisnull)
				{
					ArrayType  *a = DatumGetArrayTypeP(((const Const *) arr)->constvalue);
					Oid			et = ARR_ELEMTYPE(a);
					int16		len;
					bool		byval;
					char		align;
					Datum	   *el;
					bool	   *nl;
					int			n;

					*out = NIL;
					get_typlenbyvalalign(et, &len, &byval, &align);
					deconstruct_array(a, et, len, byval, align, &el, &nl, &n);
					for (int i = 0; i < n; i++)
						if (!nl[i])
							*out = lappend(*out, makeConst(et, -1, InvalidOid, len, el[i], false, byval));
					return true;
				}
			}
		}
	}
	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		bool		has_rng = false;
		Const	   *c = NULL;

		if (!ec->ec_has_const || ec->ec_broken)
			continue;
		foreach_node(EquivalenceMember, em, ec->ec_members)
		{
			const Var  *v = strip_var((const Node *) em->em_expr);

			if (v != NULL && v->varno == rng->varno && v->varattno == rng->varattno)
				has_rng = true;
			else if (em->em_is_const && IsA(em->em_expr, Const))
				c = (Const *) em->em_expr;
		}
		if (has_rng && c != NULL)
		{
			*out = c->constisnull ? NIL : list_make1(c);
			return true;
		}
	}
	return false;
}

static bool
interval_from_const(const Const *r, Oid ftype, int64 *lo_out, int64 *hi_out, bool *empty_out)
{
	TypeCacheEntry *rt = lookup_type_cache(r->consttype, TYPECACHE_RANGE_INFO);
	RangeBound	lower,
				upper;
	bool		empty = r->constisnull;
	int64		lo,
				hi;

	if (rt->rngelemtype == NULL || rt->rngelemtype->type_id != ftype)
		return false;
	if (!empty)
		range_deserialize(rt, DatumGetRangeTypeP(r->constvalue), &lower, &upper, &empty);
	if (empty)
	{
		*empty_out = true;
		return true;
	}
	lo = lower.infinite ? PG_INT64_MIN : ftype == INT2OID ? DatumGetInt16(lower.val) : (ftype == INT4OID || ftype == DATEOID) ? DatumGetInt32(lower.val) : DatumGetInt64(lower.val);
	hi = upper.infinite ? PG_INT64_MAX : ftype == INT2OID ? DatumGetInt16(upper.val) : (ftype == INT4OID || ftype == DATEOID) ? DatumGetInt32(upper.val) : DatumGetInt64(upper.val);
	if ((!lower.infinite && !lower.inclusive && lo == PG_INT64_MAX) || (!upper.infinite && !upper.inclusive && hi == PG_INT64_MIN))
	{
		*empty_out = true;
		return true;
	}
	lo += !lower.infinite && !lower.inclusive;
	hi -= !upper.infinite && !upper.inclusive;
	*empty_out = lo > hi;
	*lo_out = lo;
	*hi_out = hi;
	return true;
}

static int
star_range_cmp(const void *a, const void *b)
{
	const SiftStarRange *x = a,
			   *y = b;

	if (x->lo != y->lo)
		return x->lo < y->lo ? -1 : 1;
	return (x->hi > y->hi) - (x->hi < y->hi);
}

static bool
merge_const_ranges(const List *ranges, Oid ftype, SiftStarRange **out, int *nr_out, bool *all_empty)
{
	const int	cap = Max(list_length(ranges), 1);
	SiftStarRange *raw = palloc((Size) cap * sizeof(SiftStarRange));
	int			n = 0,
				nr = 0;

	*out = NULL;
	foreach_node(Const, r, ranges)
	{
		int64		lo,
					hi;
		bool		empty = false;

		if (!interval_from_const(r, ftype, &lo, &hi, &empty))
		{
			pfree(raw);
			return false;
		}
		if (!empty)
			raw[n++] = (SiftStarRange) {lo, hi};
	}
	if (n == 0)
	{
		pfree(raw);
		*all_empty = true;
		*nr_out = 0;
		return true;
	}
	qsort(raw, n, sizeof(SiftStarRange), star_range_cmp);
	for (int i = 0; i < n; i++)
	{
		if (nr == 0)
			raw[nr++] = raw[i];
		else if (raw[i].lo <= raw[nr - 1].hi || (raw[nr - 1].hi < PG_INT64_MAX && raw[i].lo == raw[nr - 1].hi + 1))
			raw[nr - 1].hi = Max(raw[nr - 1].hi, raw[i].hi);
		else
			raw[nr++] = raw[i];
	}
	nr = sift_star_coalesce_ranges(raw, nr, sift_star_range_list_max((uint64) work_mem * 1024 / 2));
	*out = raw;
	*all_empty = false;
	*nr_out = nr;
	return true;
}

static double
prune_ranges_share(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view, double granules, Var *col, const List *ranges)
{
	SiftStarRange *merged = NULL;
	int			nr = 0,
				leaf = -1;
	bool		all_empty = false;
	const double floor_share = 1.0 / Max(granules, 1.0);
	double		res = 1.0;

	if (!merge_const_ranges(ranges, col->vartype, &merged, &nr, &all_empty))
		return 1.0;
	if (all_empty)
		return floor_share;
	if (ix != NULL && view != NULL && view->n_sample > 0)
	{
		const int	icol = agg_index_col(ix, col->varattno);

		if (icol >= 0)
			leaf = sift_agg_card_leaf(ix, icol);
		if (leaf >= 0 && (uint32) leaf < view->ncols)
		{
			uint32		keep = 0;

			for (uint32 g = 0; g < view->n_sample; g++)
			{
				const SiftCardZone z = sift_card_zone(view, (uint32) leaf, g);
				const uint32 nonnull = view->sample[g].nrows > z.nnull ? view->sample[g].nrows - z.nnull : 0;
				bool		hit = false;

				if (nonnull > 0)
					for (int i = 0; i < nr && !hit; i++)
						hit = z.max >= merged[i].lo && z.min <= merged[i].hi;
				keep += hit;
			}
			pfree(merged);
			return Min(Max((double) Max(keep, 1) / view->n_sample, floor_share), 1.0);
		}
	}
	{
		List	   *union_conds = NIL;
		const Oid	ge = elem_operator(col->vartype, BTGreaterEqualStrategyNumber),
					le = elem_operator(col->vartype, BTLessEqualStrategyNumber);
		int16		len;
		bool		byval;

		if (!OidIsValid(ge) || !OidIsValid(le))
		{
			pfree(merged);
			return 1.0;
		}
		get_typlenbyval(col->vartype, &len, &byval);
		for (int i = 0; i < nr; i++)
		{
			List	   *conds = NIL;
			const Datum lo_d = col->vartype == INT2OID ? Int16GetDatum((int16) merged[i].lo) : (col->vartype == INT4OID || col->vartype == DATEOID) ? Int32GetDatum((int32) merged[i].lo) : Int64GetDatum(merged[i].lo),
						hi_d = col->vartype == INT2OID ? Int16GetDatum((int16) merged[i].hi) : (col->vartype == INT4OID || col->vartype == DATEOID) ? Int32GetDatum((int32) merged[i].hi) : Int64GetDatum(merged[i].hi);

			if (merged[i].lo > PG_INT64_MIN)
				conds = lappend(conds, make_opclause(ge, BOOLOID, false, (Expr *) copyObject(col), (Expr *) makeConst(col->vartype, col->vartypmod, col->varcollid, len, lo_d, false, byval), InvalidOid, col->varcollid));
			if (merged[i].hi < PG_INT64_MAX)
				conds = lappend(conds, make_opclause(le, BOOLOID, false, (Expr *) copyObject(col), (Expr *) makeConst(col->vartype, col->vartypmod, col->varcollid, len, hi_d, false, byval), InvalidOid, col->varcollid));
			union_conds = lappend(union_conds, conds == NIL ? (Node *) makeBoolConst(true, false) : list_length(conds) == 1 ? linitial(conds) : (Node *) make_andclause(conds));
		}
		if (union_conds != NIL)
		{
			Expr	   *expr = list_length(union_conds) == 1 ? linitial(union_conds) : make_orclause(union_conds);
			List	   *rinfos = NIL;
			double		share;

			foreach_ptr(Expr, clause, make_ands_implicit(expr))
				rinfos = lappend(rinfos, make_simple_restrictinfo(root, clause));
			share = sift_agg_clause_prune(root, rinfos, ix != NULL ? sift_agg_lead_heap_att(ix) : 0);

			res = Min(Max(share, floor_share), 1.0);
		}
	}
	pfree(merged);
	return res;
}

static bool
const_range_qual(const Node *q, Index relid, Var **col_out, List **ranges_out)
{
	if (IsA(q, OpExpr) && list_length(((const OpExpr *) q)->args) == 2)
	{
		const OpExpr *op = (const OpExpr *) q;
		const Node *a = linitial(op->args),
				   *b = lsecond(op->args);

		if (op->opfuncid == F_RANGE_CONTAINS_ELEM)
		{
			const Node *t = a;

			a = b;
			b = t;
		}
		else if (op->opfuncid != F_ELEM_CONTAINED_BY_RANGE)
			return false;
		if (strip_var(a) != NULL && strip_var(a)->varno == relid && strip_var(a)->varattno > 0 && IsA(b, Const))
		{
			*col_out = (Var *) strip_var(a);
			*ranges_out = ((const Const *) b)->constisnull ? NIL : list_make1((Const *) b);
			return true;
		}
		return false;
	}
	if (is_orclause(q))
	{
		Var		   *col = NULL;
		List	   *all = NIL;

		foreach_ptr(Node, arm, ((const BoolExpr *) q)->args)
		{
			Var		   *ac = NULL;
			List	   *ar = NIL;

			if (!const_range_qual(arm, relid, &ac, &ar) || (col != NULL && ac->varattno != col->varattno))
				return false;
			col = ac;
			all = list_concat(all, ar);
		}
		if (col != NULL)
		{
			*col_out = col;
			*ranges_out = all;
			return true;
		}
	}
	return false;
}

static bool
const_int64_val(const Node *n, int64 *out)
{
	const Const *c;

	if (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	if (n == NULL || !IsA(n, Const))
		return false;
	c = (const Const *) n;
	if (c->constisnull)
		return false;
	switch (c->consttype)
	{
		case INT2OID:
			*out = (int64) DatumGetInt16(c->constvalue);
			return true;
		case INT4OID:
			*out = (int64) DatumGetInt32(c->constvalue);
			return true;
		case INT8OID:
			*out = DatumGetInt64(c->constvalue);
			return true;
		default:
			return false;
	}
}

static void
collect_int_bound_clause(const Node *clause, Index relid, AttrNumber attno, bool *has_lo, int64 *lo, bool *has_hi, int64 *hi)
{
	const OpExpr *op;
	const Var  *v;
	int64		cval;
	StrategyNumber strat;
	Oid			opno;

	if (!IsA(clause, OpExpr) || list_length(((const OpExpr *) clause)->args) != 2)
		return;
	op = (const OpExpr *) clause;
	opno = op->opno;
	v = strip_var(linitial(op->args));
	if (v != NULL && v->varno == relid && v->varattno == attno && const_int64_val(lsecond(op->args), &cval))
	{
		/* opno as-is */
	}
	else
	{
		v = strip_var(lsecond(op->args));
		if (v == NULL || v->varno != relid || v->varattno != attno || !const_int64_val(linitial(op->args), &cval))
			return;
		opno = get_commutator(opno);
	}
	if (!OidIsValid(opno))
		return;
	if (opno == elem_operator(v->vartype, BTEqualStrategyNumber))
		strat = BTEqualStrategyNumber;
	else if (opno == elem_operator(v->vartype, BTGreaterEqualStrategyNumber))
		strat = BTGreaterEqualStrategyNumber;
	else if (opno == elem_operator(v->vartype, BTGreaterStrategyNumber))
		strat = BTGreaterStrategyNumber;
	else if (opno == elem_operator(v->vartype, BTLessEqualStrategyNumber))
		strat = BTLessEqualStrategyNumber;
	else if (opno == elem_operator(v->vartype, BTLessStrategyNumber))
		strat = BTLessStrategyNumber;
	else
		return;
	if (strat == BTEqualStrategyNumber)
	{
		*has_lo = *has_hi = true;
		*lo = *hi = cval;
	}
	else if (strat == BTGreaterEqualStrategyNumber || strat == BTGreaterStrategyNumber)
	{
		int64 b = strat == BTGreaterStrategyNumber ? cval + 1 : cval;
		if (!*has_lo || b > *lo)
		{
			*has_lo = true;
			*lo = b;
		}
	}
	else if (strat == BTLessEqualStrategyNumber || strat == BTLessStrategyNumber)
	{
		int64 b = strat == BTLessStrategyNumber ? cval - 1 : cval;
		if (!*has_hi || b < *hi)
		{
			*has_hi = true;
			*hi = b;
		}
	}
}

static void
collect_int_bounds(const List *quals, Index relid, AttrNumber attno, bool *has_lo, int64 *lo, bool *has_hi, int64 *hi)
{
	foreach_ptr(Node, n, quals)
	{
		const Node *clause = IsA(n, RestrictInfo) ? (const Node *) ((const RestrictInfo *) n)->clause : n;

		if (IsA(clause, BoolExpr) && ((const BoolExpr *) clause)->boolop == AND_EXPR)
		{
			foreach_ptr(Node, arm, ((const BoolExpr *) clause)->args)
				collect_int_bound_clause(arm, relid, attno, has_lo, lo, has_hi, hi);
			continue;
		}
		collect_int_bound_clause(clause, relid, attno, has_lo, lo, has_hi, hi);
	}
}

static bool
inner_int_bounds(PlannerInfo *root, const Var *other, int64 *lo_out, int64 *hi_out)
{
	RangeTblEntry *rte;
	bool		has_lo = false,
				has_hi = false;
	int64		lo = 0,
				hi = 0;

	if (other->varno <= 0 || other->varno >= root->simple_rel_array_size)
		return false;
	rte = root->simple_rte_array[other->varno];
	if (rte == NULL)
		return false;
	if (rte->rtekind == RTE_RELATION)
	{
		RelOptInfo *orel = other->varno < root->simple_rel_array_size ? root->simple_rel_array[other->varno] : NULL;

		if (orel != NULL && orel->baserestrictinfo != NIL)
			collect_int_bounds(orel->baserestrictinfo, other->varno, other->varattno, &has_lo, &lo, &has_hi, &hi);
	}
	else if (rte->rtekind == RTE_CTE)
	{
		PlannerInfo *body = sift_agg_cte_root(root, rte);

		if (body != NULL && body->parse != NULL && body->parse->jointree != NULL &&
			body->parse->jointree->quals != NULL && other->varattno >= 1 &&
			other->varattno <= list_length(body->parse->targetList))
		{
			const TargetEntry *tle = (const TargetEntry *) list_nth(body->parse->targetList, other->varattno - 1);
			const Var  *cv = strip_var((const Node *) tle->expr);

			if (cv != NULL)
			{
				List	   *quals = IsA(body->parse->jointree->quals, List)
					? (List *) body->parse->jointree->quals
					: list_make1(body->parse->jointree->quals);

				collect_int_bounds(quals, cv->varno, cv->varattno, &has_lo, &lo, &has_hi, &hi);
			}
		}
	}
	if (!has_lo && !has_hi)
		return false;
	*lo_out = has_lo ? lo : PG_INT64_MIN;
	*hi_out = has_hi ? hi : PG_INT64_MAX;
	return true;
}

static double
equi_lead_prune_share(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view, double granules,
					  const SiftAggXDim *xd)
{
	AttrNumber	lead_att;
	double		share = 1.0;

	if (ix == NULL || granules <= 1.0)
		return 1.0;
	lead_att = sift_agg_lead_heap_att(ix);
	if (lead_att <= 0)
		return 1.0;
	for (int k = 0; k < xd->nkeys; k++)
	{
		AttrNumber	att;
		int			eci = -1;

		if (xd->fsrc[k] != SAGG_SRC_ATTR || xd->kx[k] != 0 || xd->fatt[k] <= 0 || xd->fatt[k] > ix->ncolumns)
			continue;
		att = ix->indexkeys[xd->fatt[k] - 1];
		if (att != lead_att)
			continue;
		while ((eci = bms_next_member(rel->eclass_indexes, eci)) >= 0)
		{
			EquivalenceClass *ec = (EquivalenceClass *) list_nth(root->eq_classes, eci);
			const Var  *col = NULL;
			int			leaf = sift_agg_card_leaf(ix, xd->fatt[k] - 1);

			foreach_node(EquivalenceMember, em, ec->ec_members)
			{
				const Var  *v = strip_var((const Node *) em->em_expr);

				if (v != NULL && v->varno == rel->relid && v->varattno == att)
				{
					col = v;
					break;
				}
			}
			if (col == NULL)
				continue;
			if (view == NULL || view->n_sample == 0 || leaf < 0 || (uint32) leaf >= view->ncols)
				continue;
			foreach_node(EquivalenceMember, em, ec->ec_members)
			{
				const Var  *other = strip_var((const Node *) em->em_expr);
				int64		lo,
							hi;
				uint32		keep = 0;

				if (other == NULL || other->varno == rel->relid || other->varno <= 0 ||
					other->varno >= root->simple_rel_array_size)
					continue;
				if (!inner_int_bounds(root, other, &lo, &hi))
					continue;
				for (uint32 g = 0; g < view->n_sample; g++)
				{
					const SiftCardZone z = sift_card_zone(view, (uint32) leaf, g);
					const uint32 nonnull = view->sample[g].nrows > z.nnull ? view->sample[g].nrows - z.nnull : 0;

					if (nonnull > 0 && z.max >= lo && z.min <= hi)
						keep++;
				}
				share = Min(share, Min(Max((double) Max(keep, 1) / view->n_sample, 1.0 / Max(granules, 1.0)), 1.0));
			}
		}
	}
	return share;
}

double
sift_agg_range_join_prune(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftAggSpec *spec, const SiftCardStatsView *view, double granules)
{
	double		share = 1.0;

	if (root == NULL || rel == NULL || spec == NULL)
		return 1.0;
	for (int d = 0; spec->ext != NULL && d < spec->ext->ndims; d++)
	{
		const SiftAggXDim *xd = &spec->ext->dim[d];
		AttrNumber	att;

		if (sift_star_preserves_dim(xd->mode))
			break;
		if (xd->mode == SAGG_J_INNER_EQUI || xd->mode == SAGG_J_SEMI_EQUI)
		{
			share = Min(share, equi_lead_prune_share(root, rel, ix, view, granules, xd));
			continue;
		}
		if ((xd->mode != SAGG_J_RANGE_SMALL && xd->mode != SAGG_J_RANGE_SEMI) || xd->fsrc[0] != SAGG_SRC_ATTR || xd->kx[0] != 0 || xd->fatt[0] <= 0)
			continue;
		att = ix != NULL ? (xd->fatt[0] <= ix->ncolumns ? ix->indexkeys[xd->fatt[0] - 1] : 0) : (AttrNumber) xd->fatt[0];
		if (att <= 0)
			continue;
		SIFT_LINEAR_WALK(ji_w, list_length(rel->joininfo));
		foreach_node(RestrictInfo, rinfo, rel->joininfo)
		{
			SIFT_WALK_STEP(ji_w);
			const OpExpr *op = (const OpExpr *) rinfo->clause;
			const Node *a,
					   *b;
			const Var  *col,
					   *rng;
			List	   *ranges = NIL;

			if (!IsA(rinfo->clause, OpExpr) || list_length(op->args) != 2 ||
				(op->opfuncid != F_ELEM_CONTAINED_BY_RANGE && op->opfuncid != F_RANGE_CONTAINS_ELEM))
				continue;
			a = op->opfuncid == F_RANGE_CONTAINS_ELEM ? lsecond(op->args) : linitial(op->args);
			b = op->opfuncid == F_RANGE_CONTAINS_ELEM ? linitial(op->args) : lsecond(op->args);
			col = strip_var(a);
			rng = strip_var(b);
			if (col == NULL || rng == NULL || col->varno != rel->relid || col->varattno != att || rng->varno == rel->relid || rng->varattno <= 0)
				continue;
			if (dim_range_consts(root, rng, &ranges))
				share = Min(share, prune_ranges_share(root, rel, ix, view, granules, (Var *) col, ranges));
		}
	}
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
	{
		Var		   *col = NULL;
		List	   *ranges = NIL;

		if (const_range_qual((const Node *) ri->clause, rel->relid, &col, &ranges) && (ix == NULL || agg_index_col(ix, col->varattno) >= 0))
			share = Min(share, prune_ranges_share(root, rel, ix, view, granules, col, ranges));
	}
	return share;
}

static bool
period_datum_day(Oid type, Datum value, double *day)
{
	if (type == DATEOID)
		*day = (double) DatumGetDateADT(value);
	else if (type == TIMESTAMPOID || type == TIMESTAMPTZOID)
		*day = floor((double) DatumGetTimestamp(value) / (double) USECS_PER_DAY);
	else
		return false;
	return true;
}

static int
op_date_strategy(Oid opno, Oid col_type)
{
	TypeCacheEntry *tc = lookup_type_cache(col_type, TYPECACHE_BTREE_OPFAMILY);

	if (!OidIsValid(tc->btree_opf))
		return 0;
	return get_op_opfamily_strategy(opno, tc->btree_opf);
}

/*
 * Accumulate window_days and cb(lo, hi, ctx) across constant periods from a
 * VALUES/CTE range-dim join (SAGG_J_RANGE_SMALL) on `rel`. Handles both
 * `col <@ rng` / `rng @> col` (daterange) and `(col >= lo AND col <= hi)`
 * column pairs from the same VALUES/CTE relation.
 */
bool
sift_agg_range_join_periods(PlannerInfo *root, RelOptInfo *rel,
							const SiftAggSpec *spec,
							AttrNumber *att_out,
							double (*cb)(double lo, double hi, void *ctx),
							void *ctx,
							double *window_days_out,
							double *cb_sum_out)
{
	double		window_days = 0.0;
	double		cb_sum = 0.0;
	AttrNumber	found_att = InvalidAttrNumber;

	if (root == NULL || rel == NULL || spec == NULL || spec->ext == NULL)
		return false;
	for (int d = 0; d < spec->ext->ndims; d++)
	{
		const SiftAggXDim *xd = &spec->ext->dim[d];
		const Var  *lo_var = NULL,
				   *hi_var = NULL;
		AttrNumber	pair_att = InvalidAttrNumber;
		bool		lo_strict = false,
					hi_strict = false;

		if (xd->mode != SAGG_J_RANGE_SMALL || xd->fsrc[0] != SAGG_SRC_ATTR || xd->kx[0] != 0)
			continue;
		SIFT_LINEAR_WALK(ji_w, list_length(rel->joininfo));
		foreach_node(RestrictInfo, rinfo, rel->joininfo)
		{
			SIFT_WALK_STEP(ji_w);
			const OpExpr *op = (const OpExpr *) rinfo->clause;
			const Node *a,
					   *b;
			const Var  *col,
					   *other;
			List	   *ranges = NIL;
			int			strat;

			if (!IsA(rinfo->clause, OpExpr) || list_length(op->args) != 2)
				continue;
			if (op->opfuncid == F_ELEM_CONTAINED_BY_RANGE || op->opfuncid == F_RANGE_CONTAINS_ELEM)
			{
				a = op->opfuncid == F_RANGE_CONTAINS_ELEM ? lsecond(op->args) : linitial(op->args);
				b = op->opfuncid == F_RANGE_CONTAINS_ELEM ? linitial(op->args) : lsecond(op->args);
				col = strip_var(a);
				other = strip_var(b);
				if (col == NULL || other == NULL || col->varno != rel->relid || other->varno == rel->relid || other->varattno <= 0)
					continue;
				if (!dim_range_consts(root, other, &ranges))
					continue;
				SIFT_LINEAR_WALK(rng_w, list_length(ranges));
				foreach_ptr(Const, c, ranges)
				{
					SIFT_WALK_STEP(rng_w);
					TypeCacheEntry *rt = lookup_type_cache(c->consttype, TYPECACHE_RANGE_INFO);
					RangeBound	lower,
								upper;
					bool		empty = false;
					double		lo,
								hi;

					if (c->constisnull || rt->rngelemtype == NULL)
						continue;
					range_deserialize(rt, DatumGetRangeTypeP(c->constvalue), &lower, &upper, &empty);
					if (empty || lower.infinite || upper.infinite)
						continue;
					if (!period_datum_day(rt->rngelemtype->type_id, lower.val, &lo) ||
						!period_datum_day(rt->rngelemtype->type_id, upper.val, &hi))
						continue;
					if (!lower.inclusive)
						lo += 1.0;
					if (!upper.inclusive)
						hi -= 1.0;
					if (hi < lo)
						continue;
					window_days += hi - lo + 1.0;
					cb_sum += cb(lo, hi, ctx);
					found_att = col->varattno;
				}
				continue;
			}
			a = linitial(op->args);
			b = lsecond(op->args);
			col = strip_var(a);
			other = strip_var(b);
			if (col == NULL || other == NULL || col->varno != rel->relid || other->varno == rel->relid || other->varattno <= 0)
				continue;
			strat = op_date_strategy(op->opno, exprType((Node *) col));
			if (strat == BTGreaterEqualStrategyNumber || strat == BTGreaterStrategyNumber)
			{
				lo_var = other;
				lo_strict = (strat == BTGreaterStrategyNumber);
				pair_att = col->varattno;
			}
			else if (strat == BTLessEqualStrategyNumber || strat == BTLessStrategyNumber)
			{
				hi_var = other;
				hi_strict = (strat == BTLessStrategyNumber);
				pair_att = col->varattno;
			}
		}
		if (lo_var != NULL && hi_var != NULL && lo_var->varno == hi_var->varno &&
			lo_var->varno > 0 && lo_var->varno < (Index) root->simple_rel_array_size)
		{
			RangeTblEntry *rte = planner_rt_fetch(lo_var->varno, root);
			List	   *los = NIL,
					   *his = NIL;

			if (list_column_vals(root, rte, lo_var->varattno, false, &los) &&
				list_column_vals(root, rte, hi_var->varattno, false, &his) &&
				list_length(los) > 0 && list_length(los) == list_length(his))
			{
				ListCell   *lc,
						   *hc;

				forboth(lc, los, hc, his)
				{
					const Const *cl = (const Const *) lfirst(lc);
					const Const *ch = (const Const *) lfirst(hc);
					double		lo,
								hi;

					if (!period_datum_day(cl->consttype, cl->constvalue, &lo) ||
						!period_datum_day(ch->consttype, ch->constvalue, &hi))
						continue;
					if (lo_strict)
						lo += 1.0;
					if (hi_strict)
						hi -= 1.0;
					if (hi < lo)
						continue;
					window_days += hi - lo + 1.0;
					cb_sum += cb(lo, hi, ctx);
					found_att = pair_att;
				}
			}
		}
	}
	if (window_days <= 0.0 || !AttributeNumberIsValid(found_att))
		return false;
	*att_out = found_att;
	*window_days_out = window_days;
	*cb_sum_out = cb_sum;
	return true;
}
