/*
 * agg/unnest/test_dim.c - element column resolution and residual predicate compilation for EXISTS (LATERAL recordset LEFT JOIN LATERAL ... LIMIT 1) evaluated beside an outer unnest.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"

#include "agg/exists_plan.h"
#include "agg/expr/pg.h"
#include "agg/join/pairs.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan/qual.h"
#include "agg/plan/unnest.h"
#include "agg/unnest/exists.h"

typedef struct TestResCtx
{
	AggPlan	   *p;
	const SiftAggExistsTestDim *td;
	SiftAggCol	cols[SIFT_AGG_MAX_COLS];
	Node	   *src[SIFT_AGG_MAX_COLS];
	int			ncols;
	bool		ok;
} TestResCtx;

static int
res_col(TestResCtx *c, Node *n)
{
	SiftAggCol	col = {0};
	Var		   *v;

	for (int i = 0; i < c->ncols; i++)
		if (equal(c->src[i], n))
			return i;
	if (c->ncols == SIFT_AGG_MAX_COLS || !IsA(n, Var) || ((Var *) n)->varlevelsup != 0)
		return -1;
	v = (Var *) n;
	if (v->varno == c->td->elem_rel->relid)
	{
		if (!sift_agg_unnest_column(c->p, (const Expr *) v, &col))
			return -1;
	}
	else if (v->varno == c->p->rel->relid)
	{
		if ((!sift_agg_plan_read_column(c->p, (const Expr *) v, true, &col) &&
			 !sift_agg_plan_doc_column(c->p, (const Expr *) v, &col)) ||
			col.src != SAGG_SRC_ATTR || col.derive != 0 || col.jleaf > 0 || col.jmember > 0 || col.jtype)
			return -1;
	}
	else if (!sift_agg_star_column(c->p, (const Expr *) v, &col) ||
			 (col.src == SAGG_SRC_DIM && col.dim != c->td->dim) ||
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
	if (IsA(n, Var))
	{
		Var		   *orig = copyObject((Var *) n);
		Var		   *nv;
		int			i;

		orig->varnullingrels = NULL;
		if ((i = res_col(c, (Node *) orig)) < 0)
		{
			c->ok = false;
			return n;
		}
		nv = makeVar(SIFT_AGG_PGX_RELID, (AttrNumber) (i + 1), c->cols[i].typid, exprTypmod(n), exprCollation(n), 0);
		return (Node *) nv;
	}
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

bool
sift_agg_unnest_seed_test_dims(AggPlan *p)
{
	RelOptInfo *own = p->elem_rel;
	const int  *own_map = p->elem_map;
	int			own_stream = p->elem_stream;
	bool		ok = true;

	for (int k = 0; ok && k < list_length(p->tests); k++)
	{
		const void *td_ptr = NULL;
		List	  **tqp = NULL;
		TestResCtx	ctx = {.p = p,.ok = true};
		List	   *clauses = NIL;
		Expr	   *expr;
		bytea	   *bytes;
		Const	   *ccols;

		if (!sift_agg_unnest_test_info(p, k, false, &p->elem_rel, &p->elem_map, &p->elem_stream, &td_ptr, &tqp))
			return false;
		if (td_ptr == NULL)
			continue;
		ctx.td = (const SiftAggExistsTestDim *) td_ptr;
		foreach_node(RestrictInfo, ri, sift_agg_quals_in_order(p->root, ctx.td->resid))
		{
			Node	   *e = res_mutator((Node *) ri->clause, &ctx);

			if (!ctx.ok)
				break;
			clauses = lappend(clauses, e);
		}
		expr = clauses != NIL ? make_ands_explicit(clauses) : NULL;
		ok = ctx.ok && expr != NULL && sift_agg_pgexpr_plan_ok(p->root, expr);
		if (!ok)
			break;
		bytes = palloc(VARHDRSZ + (Size) ctx.ncols * sizeof(SiftAggCol));
		SET_VARSIZE(bytes, VARHDRSZ + (Size) ctx.ncols * sizeof(SiftAggCol));
		if (ctx.ncols > 0)
			memcpy(VARDATA(bytes), ctx.cols, (Size) ctx.ncols * sizeof(SiftAggCol));
		ccols = makeConst(BYTEAOID, -1, InvalidOid, -1, PointerGetDatum(bytes), false, false);
		*tqp = lappend(*tqp, list_make2(expr, ccols));
	}
	p->elem_rel = own;
	p->elem_map = own_map;
	p->elem_stream = own_stream;
	return ok;
}
