/*
 * agg/unnest/test_dim.c - element column resolution and residual predicate compilation for EXISTS (LATERAL recordset LEFT JOIN LATERAL ... LIMIT 1) evaluated beside an outer unnest.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/cost/card.h"
#include "agg/exists_plan.h"
#include "agg/expr/pg.h"
#include "agg/join/pairs.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan/qual.h"
#include "agg/plan/unnest.h"
#include "agg/unique_key.h"
#include "agg/unnest/exists.h"
#include "agg/vclass.h"

typedef struct TestResCtx
{
	AggPlan	   *p;
	const SiftAggExistsTestDim *td;
	SiftAggCol	cols[SIFT_AGG_MAX_COLS];
	Node	   *src[SIFT_AGG_MAX_COLS];
	int			ncols;
	bool		ok;
} TestResCtx;

static bool test_dim_outer_ok(AggPlan *p, int md);

static int
res_col(TestResCtx *c, Node *n)
{
	SiftAggCol	col = {0};
	Var		   *v;

	for (int i = 0; i < c->ncols; i++)
		if (equal(c->src[i], n))
			return i;
	if (c->ncols == SIFT_AGG_MAX_COLS)
		return -1;
	if (sift_agg_unnest_column(c->p, (const Expr *) n, &col))
	{
		c->src[c->ncols] = n;
		c->cols[c->ncols] = col;
		return c->ncols++;
	}
	if (!IsA(n, Var) || ((Var *) n)->varlevelsup != 0)
		return -1;
	v = (Var *) n;
	if (v->varno == c->td->elem_rel->relid)
		return -1;
	if (v->varno == c->p->rel->relid)
	{
		if ((!sift_agg_plan_read_column(c->p, (const Expr *) v, true, &col) &&
			 !sift_agg_plan_doc_column(c->p, (const Expr *) v, &col)) ||
			col.src != SAGG_SRC_ATTR || col.derive != 0 || col.jmember > 0 ||
			!((col.jleaf == 0 && !col.jtype) || (col.jtype && col.typid == BOOLOID) || sift_agg_vatt_is_held(v->varattno)))
			return -1;
	}
	else if (!sift_agg_star_column(c->p, (const Expr *) v, &col) ||
			 (col.src == SAGG_SRC_DIM &&
			  !(col.dim >= c->td->dim && col.dim < c->td->dim + c->td->ndims) &&
			  !(col.dim < c->p->xseed->nmain && test_dim_outer_ok(c->p, col.dim))) ||
			 (col.src != SAGG_SRC_ATTR && col.src != SAGG_SRC_DIM) ||
			 col.derive != 0 || col.jleaf > 0 || col.jmember > 0 || col.jtype)
		return -1;
	c->src[c->ncols] = n;
	c->cols[c->ncols] = col;
	return c->ncols++;
}

static Node *
res_mutator(Node *n, TestResCtx *c)
{
	if (n == NULL || !c->ok)
		return n;
	if (IsA(n, PlaceHolderVar) && sift_agg_placeholder_is_expr(c->p->root, (PlaceHolderVar *) n))
		return res_mutator((Node *) ((PlaceHolderVar *) n)->phexpr, c);
	if (IsA(n, PlaceHolderVar) || IsA(n, Param) || IsA(n, SubLink) || IsA(n, SubPlan) || IsA(n, Aggref) || IsA(n, WindowFunc))
	{
		if (!IsA(n, Param) || ((const Param *) n)->paramkind != PARAM_EXTERN)
			c->ok = false;
		return n;
	}
	if (IsA(n, NullTest) && !((const NullTest *) n)->argisrow)
	{
		int			att;
		Var		   *present = sift_agg_doc_present_var(c->p, ((const NullTest *) n)->arg, &att);

		if (present != NULL)
		{
			NullTest   *nt = copyObject((NullTest *) n);

			nt->arg = (Expr *) present;
			return res_mutator((Node *) nt, c);
		}
	}
	if (IsA(n, Var))
	{
		Var		   *v = copyObject(castNode(Var, n));

		v->varnullingrels = NULL;
		n = (Node *) v;
	}
	{
		const int	i = res_col(c, n);

		if (i >= 0)
			return (Node *) makeVar(SIFT_AGG_PGX_RELID, i + 1, c->cols[i].typid, exprTypmod(n), exprCollation(n), 0);
	}
	if (IsA(n, Var))
		c->ok = false;
	return expression_tree_mutator(n, res_mutator, c);
}

bool
sift_agg_unnest_test_elem_col(const AggPlan *p, int dim, const Var *v, SiftAggCol *out)
{
	AggPlan	   *mp = unconstify(AggPlan *, p);
	RelOptInfo *own = mp->elem_rel;
	const int  *own_map = mp->elem_map;
	int			own_stream = mp->elem_stream;
	bool		ok = false;

	if (sift_agg_unnest_test_info(p, dim, true, &mp->elem_rel, &mp->elem_map, &mp->elem_stream, NULL, NULL))
		ok = sift_agg_unnest_column(mp, (const Expr *) v, out);
	mp->elem_rel = own;
	mp->elem_map = own_map;
	mp->elem_stream = own_stream;
	return ok;
}

static Index
semi_chained_key_rel(PlannerInfo *root, Relids relids)
{
	Index		krelid = 0;
	int			r = -1;

	if (bms_overlap(relids, root->outer_join_rels))
		return 0;
	while ((r = bms_next_member(relids, r)) >= 0)
	{
		bool		semi = false;

		foreach_node(SpecialJoinInfo, sj, root->join_info_list)
			if (sj->jointype == JOIN_SEMI && bms_is_member(r, sj->min_righthand))
				semi = true;
		if (!semi)
		{
			if (krelid != 0)
				return 0;
			krelid = (Index) r;
		}
	}
	return krelid;
}

static Index
cte_semi_key_rtr(const Node *n)
{
	check_stack_depth();
	if (IsA(n, RangeTblRef))
		return ((const RangeTblRef *) n)->rtindex;
	if (IsA(n, FromExpr))
	{
		const FromExpr *fe = (const FromExpr *) n;

		return list_length(fe->fromlist) == 1 ? cte_semi_key_rtr(linitial(fe->fromlist)) : 0;
	}
	if (IsA(n, JoinExpr) && ((const JoinExpr *) n)->jointype == JOIN_SEMI)
		return cte_semi_key_rtr(((const JoinExpr *) n)->larg);
	return 0;
}

static PlannerInfo *
test_dim_cte_source(PlannerInfo *root, RangeTblEntry *rte)
{
	PlannerInfo *source = sift_agg_cte_root(root, rte);
	const Query *q = source != NULL ? source->parse : NULL;

	return q != NULL && q->setOperations == NULL && !q->hasAggs && q->groupingSets == NIL && !q->hasTargetSRFs &&
		list_length(q->jointree->fromlist) == 1 && cte_semi_key_rtr(linitial(q->jointree->fromlist)) > 0 ? source : NULL;
}

static bool
test_dim_outer_ok(AggPlan *p, int md)
{
	const SiftAggExt *x = p->xseed;
	const SiftAggXDim *mxd;
	const RelOptInfo *drel,
			   *brel;
	const RangeTblEntry *rte;
	PlannerInfo *source = NULL;
	SiftAggKey	keys[SIFT_STAR_MAX_KEYS];
	Index		krelid;
	int			nk = 0;

	if (md < 0 || md >= x->nmain || list_length(p->dim_rels) <= md)
		return false;
	mxd = &x->dim[md];
	if ((mxd->mode != SAGG_J_INNER_EQUI && mxd->mode != SAGG_J_LEFT_EQUI) ||
		mxd->first_row || mxd->probed || x->on[md] != NIL || mxd->nkeys <= 0)
		return false;
	drel = (const RelOptInfo *) list_nth(p->dim_rels, md);
	if (drel->relid != 0)
	{
		brel = drel;
		krelid = drel->relid;
		if (drel->rtekind == RTE_CTE)
		{
			source = test_dim_cte_source(p->root, planner_rt_fetch(krelid, p->root));
			if (source == NULL)
				return false;
			krelid = cte_semi_key_rtr(linitial(source->parse->jointree->fromlist));
			brel = find_base_rel(source, krelid);
		}
	}
	else if (drel->reloptkind == RELOPT_JOINREL)
	{
		krelid = semi_chained_key_rel(p->root, drel->relids);
		brel = krelid != 0 ? find_base_rel(p->root, krelid) : NULL;
	}
	else
		return false;
	if (brel == NULL || brel->rtekind != RTE_RELATION)
		return false;
	rte = planner_rt_fetch(krelid, source != NULL ? source : p->root);
	for (int k = 0; k < mxd->nkeys; k++)
	{
		Oid			atttype,
					coll;
		int32		typmod;
		const TypeCacheEntry *tc;
		AttrNumber	attno = mxd->kcol[k];

		if (mxd->kx[k] != 0 || mxd->kres[k] != 0 || mxd->fsrc[k] != SAGG_SRC_ATTR ||
			mxd->fatt[k] <= 0 || sift_agg_vatt_is_json(mxd->fatt[k]) || mxd->ftype[k] == JSONBOID ||
			(drel->relid != 0 ? mxd->kvarno[k] != 0 : !bms_is_member(mxd->kvarno[k], drel->relids)))
			return false;
		if (drel->relid == 0 && mxd->kvarno[k] != krelid)
			continue;
		if (source != NULL)
		{
			const TargetEntry *te = get_tle_by_resno(source->parse->targetList, attno);
			const Var  *v = IsA(te->expr, Var) ? castNode(Var, te->expr) : NULL;

			if (v == NULL || v->varlevelsup != 0 || v->varno != krelid || v->varattno <= 0)
				return false;
			attno = v->varattno;
		}
		get_atttypetypmodcoll(rte->relid, attno, &atttype, &typmod, &coll);
		tc = lookup_type_cache(mxd->ktype[k], TYPECACHE_EQ_OPR);
		if (!OidIsValid(tc->eq_opr))
			return false;
		keys[nk++] = (SiftAggKey) {.expr = (const Node *) makeVar(krelid, attno, mxd->ktype[k], -1, coll, 0),
			.opno = tc->eq_opr,.collid = coll,.null_safe = (mxd->null_safe >> k) & 1};
	}
	return nk > 0 && sift_agg_rel_unique_on(unconstify(RelOptInfo *, brel), nk, keys);
}

static bool
test_dim_keys_ok(AggPlan *p, const SiftAggExistsTestDim *td)
{
	const SiftAggExt *x = p->xseed;

	for (int d = td->dim; d < td->dim + td->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];

		for (int c = 0; c < xd->nkeys; c++)
		{
			if (xd->kx[c] == 0)
			{
				const bool	attr_ok = xd->fsrc[c] == SAGG_SRC_ATTR && xd->fatt[c] > 0 &&
					!sift_agg_vatt_is_json(xd->fatt[c]) && xd->ftype[c] != JSONBOID;

				if (xd->fsrc[c] != SAGG_SRC_ELEM && !attr_ok &&
					!(xd->fsrc[c] == SAGG_SRC_DIM &&
					  ((xd->fdim[c] >= td->dim && xd->fdim[c] < d) || test_dim_outer_ok(p, xd->fdim[c]))))
					return false;
				continue;
			}
			{
				List	   *vars = NIL;

				if (xd->kx[c] > list_length(x->kexpr) ||
					!sift_agg_pgexpr_vars(list_nth(x->kexpr, xd->kx[c] - 1), 1, 0, &vars))
					return false;
				foreach_node(Var, v, vars)
				{
					const SiftAggCol *rc;
					bool		attr_ok;

					if (v->varattno < 1 || v->varattno > x->nrcol)
						return false;
					rc = &x->rcol[v->varattno - 1];
					attr_ok = rc->src == SAGG_SRC_ATTR && rc->jmember == 0 && !rc->jint &&
						((rc->jleaf == 0 && !rc->jtype && !sift_agg_vatt_is_json(rc->attno)) ||
						 (rc->jtype && rc->typid == BOOLOID) ||
						 (rc->jleaf > 0 && !rc->jtype && rc->typid == INT8OID));
					if (rc->derive != 0 || sift_agg_col_is_flag(rc) ||
						!(attr_ok || rc->src == SAGG_SRC_ELEM ||
						  (rc->src == SAGG_SRC_DIM &&
						   ((rc->dim >= td->dim && rc->dim < d) || test_dim_outer_ok(p, rc->dim)))))
						return false;
				}
			}
		}
	}
	return true;
}

static List *
compile_test_clauses(AggPlan *p, const SiftAggExistsTestDim *td, List *rinfos)
{
	TestResCtx	ctx = {.p = p,.td = td,.ok = true};
	List	   *clauses = NIL;
	Expr	   *expr;
	bytea	   *bytes;
	Const	   *ccols;

	foreach_node(RestrictInfo, ri, sift_agg_quals_in_order(p->root, rinfos))
	{
		Expr	   *jc = sift_agg_plan_json_test(p, ri->clause, false);
		Node	   *e = res_mutator((Node *) jc, &ctx);

		if (!ctx.ok)
			return NIL;
		clauses = lappend(clauses, e);
	}
	expr = clauses != NIL ? make_ands_explicit(clauses) : (Expr *) makeBoolConst(true, false);
	if (!ctx.ok || !sift_agg_pgexpr_plan_ok(p->root, expr))
		return NIL;
	bytes = palloc(VARHDRSZ + (Size) ctx.ncols * sizeof(SiftAggCol));
	SET_VARSIZE(bytes, VARHDRSZ + (Size) ctx.ncols * sizeof(SiftAggCol));
	if (ctx.ncols > 0)
		memcpy(VARDATA(bytes), ctx.cols, (Size) ctx.ncols * sizeof(SiftAggCol));
	ccols = makeConst(BYTEAOID, -1, InvalidOid, -1, PointerGetDatum(bytes), false, false);
	return list_make2(expr, ccols);
}

bool
sift_agg_unnest_seed_test_dims(AggPlan *p, const SiftAggJoinShape *sh)
{
	RelOptInfo *own = p->elem_rel;
	const int  *own_map = p->elem_map;
	int			own_stream = p->elem_stream;
	int			seeded = 0;
	bool		ok = true;

	for (int k = 0; ok && k < list_length(p->tests); k++)
	{
		const void *td_ptr = NULL;
		List	  **tqp = NULL;
		const SiftAggExistsTestDim *td;
		List	   *res, *on_list = NIL;
		bool		has_on = false;

		if (!sift_agg_unnest_test_info(p, k, false, &p->elem_rel, &p->elem_map, &p->elem_stream, &td_ptr, &tqp))
			return false;
		if (td_ptr == NULL)
			continue;
		seeded++;
		td = (const SiftAggExistsTestDim *) td_ptr;
		if (!test_dim_keys_ok(p, td) || (res = compile_test_clauses(p, td, td->resid)) == NIL)
		{
			ok = false;
			break;
		}
		for (int li = 0; sh != NULL && li < td->ndims; li++)
			has_on |= sh->dim[td->dim + li].on != NIL;
		if (has_on)
		{
			for (int li = 0; li < td->ndims; li++)
			{
				List	   *on_rinfos = sh->dim[td->dim + li].on;
				List	   *compiled = on_rinfos != NIL ? compile_test_clauses(p, td, on_rinfos) : NIL;

				if (on_rinfos != NIL && compiled == NIL)
				{
					ok = false;
					break;
				}
				on_list = lappend(on_list, compiled);
			}
			if (!ok)
				break;
		}
		*tqp = lappend(*tqp, res);
		if (has_on)
			*tqp = lappend(*tqp, on_list);
	}
	p->elem_rel = own;
	p->elem_map = own_map;
	p->elem_stream = own_stream;
	return ok && seeded == list_length(p->test_dims);
}
