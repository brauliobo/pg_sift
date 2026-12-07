/*
 * agg/scope/dim_expr.c - planner matching and rewriting for pure, non-volatile,
 * non-raising derived GROUP BY expressions over a single scope dimension column
 * (plain Var or shredded doc ->> 'key', including hashed ANY_SUBLINK SubPlans).
 */
/* check-memory: allow-allocs planner-context allocations bounded by query expression tree */
#include "postgres.h"

#include "catalog/pg_collation_d.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"

#include "agg/safety.h"
#include "agg/scope/dim_expr.h"
#include "agg/scope/ext.h"

typedef struct DerivedDimCtx
{
	const ScopePlan *p;
	int			dim;
	Oid			in_typid;
	int32		in_typmod;
	Oid			in_collid;
	List	   *subparams;
	bool		bad;
} DerivedDimCtx;

static bool
match_dim_ref(const ScopePlan *p, const Node *n, int *dim_out, Oid *typid_out, int32 *typmod_out, Oid *collid_out)
{
	SiftScopeLayoutDimKind kind;
	int			d;

	if (n == NULL || (!IsA(n, Var) && !IsA(n, OpExpr) && !IsA(n, FuncExpr)))
		return false;
	d = sift_agg_scope_scalar_dim(p, n, &kind);
	if (d < 0)
		return false;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (!agg_coll_det(v->varcollid))
			return false;
		*typid_out = v->vartype;
		*typmod_out = v->vartypmod;
		*collid_out = v->varcollid;
	}
	else
	{
		const Oid	coll = exprCollation(n);

		if (!agg_coll_det(coll))
			return false;
		*typid_out = exprType(n);
		*typmod_out = exprTypmod(n);
		*collid_out = coll;
	}
	*dim_out = d;
	return true;
}

static bool
derived_subplan_ok(PlannerInfo *root, SubPlan *sp)
{
	return lut_subplan_ok(root, sp);
}

static bool
derived_dim_walk(Node *n, DerivedDimCtx *ctx)
{
	int			d;
	Oid			typid;
	int32		typmod;
	Oid			collid;

	if (n == NULL || ctx->bad)
		return ctx->bad;
	CHECK_FOR_INTERRUPTS();
	if (IsA(n, IntList) || IsA(n, OidList) || IsA(n, XidList))
		return false;
	if (!IsA(n, List) && !IsA(n, CaseWhen) && !IsA(n, TargetEntry) && !agg_coll_det(exprCollation(n)))
		return ctx->bad = true;
	if (IsA(n, OpExpr) && !agg_coll_det(((const OpExpr *) n)->inputcollid))
		return ctx->bad = true;
	if (IsA(n, FuncExpr) && !agg_coll_det(((const FuncExpr *) n)->inputcollid))
		return ctx->bad = true;
	if (IsA(n, ScalarArrayOpExpr) && !agg_coll_det(((const ScalarArrayOpExpr *) n)->inputcollid))
		return ctx->bad = true;
	if (IsA(n, NullIfExpr) && !agg_coll_det(((const NullIfExpr *) n)->inputcollid))
		return ctx->bad = true;
	if (IsA(n, DistinctExpr) && !agg_coll_det(((const DistinctExpr *) n)->inputcollid))
		return ctx->bad = true;
	if (IsA(n, CaseExpr) && !agg_coll_det(((const CaseExpr *) n)->casecollid))
		return ctx->bad = true;
	if (match_dim_ref(ctx->p, n, &d, &typid, &typmod, &collid))
	{
		if (ctx->dim < 0)
		{
			ctx->dim = d;
			ctx->in_typid = typid;
			ctx->in_typmod = typmod;
			ctx->in_collid = collid;
		}
		else if (ctx->dim != d || ctx->in_typid != typid || ctx->in_typmod != typmod || ctx->in_collid != collid)
			return ctx->bad = true;
		return false;
	}
	switch (nodeTag(n))
	{
		case T_Var:
			return ctx->bad = true;
		case T_Param:
			{
				const Param *prm = (const Param *) n;

				if (prm->paramkind == PARAM_EXTERN)
					return false;
				if (prm->paramkind != PARAM_EXEC || !list_member_int(ctx->subparams, prm->paramid))
					return ctx->bad = true;
				return false;
			}
		case T_SubPlan:
			{
				SubPlan    *sp = (SubPlan *) n;
				List	   *saved = list_copy(ctx->subparams);
				bool		r;

				if (!derived_subplan_ok(ctx->p->root, sp))
				{
					list_free(saved);
					return ctx->bad = true;
				}
				ctx->subparams = list_concat(ctx->subparams, sp->paramIds);
				r = expression_tree_walker(n, derived_dim_walk, ctx);
				list_free(ctx->subparams);
				ctx->subparams = saved;
				return r;
			}
		case T_AlternativeSubPlan:
			{
				const AlternativeSubPlan *asp = (const AlternativeSubPlan *) n;
				const SubPlan *hashed = NULL;

				foreach_node(SubPlan, sp, asp->subplans)
					if (derived_subplan_ok(ctx->p->root, sp))
					{
						hashed = sp;
						break;
					}
				if (hashed == NULL)
					return ctx->bad = true;
				return derived_dim_walk((Node *) hashed, ctx);
			}
		case T_Aggref:
		case T_WindowFunc:
		case T_GroupingFunc:
		case T_PlaceHolderVar:
		case T_SubLink:
		case T_CurrentOfExpr:
		case T_NextValueExpr:
		case T_Query:
			return ctx->bad = true;
		default:
			return expression_tree_walker(n, derived_dim_walk, ctx);
	}
}

bool
sift_agg_scope_derived_dim_match(const ScopePlan *p, const Node *g, int *dim_out)
{
	DerivedDimCtx ctx = {.p = p,.dim = -1};

	if (p->spec.map_each || g == NULL || expression_returns_set((Node *) g) ||
		contain_volatile_functions((Node *) g) || agg_planned_expr_may_raise(p->root, (Node *) g))
		return false;
	derived_dim_walk((Node *) g, &ctx);
	list_free(ctx.subparams);
	if (ctx.bad || ctx.dim < 0)
		return false;
	*dim_out = ctx.dim;
	return true;
}

typedef struct DerivedRewriteCtx
{
	const ScopePlan *p;
} DerivedRewriteCtx;

static Node *
derived_dim_mutator(Node *n, DerivedRewriteCtx *ctx)
{
	int			d;
	Oid			typid;
	int32		typmod;
	Oid			collid;

	if (n == NULL)
		return NULL;
	if (IsA(n, AlternativeSubPlan))
	{
		const AlternativeSubPlan *asp = (const AlternativeSubPlan *) n;

		foreach_node(SubPlan, sp, asp->subplans)
			if (derived_subplan_ok(ctx->p->root, sp))
				return derived_dim_mutator((Node *) copyObject(sp), ctx);
		return NULL;
	}
	if (match_dim_ref(ctx->p, n, &d, &typid, &typmod, &collid))
	{
		Var		   *v = makeVar(INDEX_VAR, 1, typid, typmod, collid, 0);

		v->varnosyn = INDEX_VAR;
		v->varattnosyn = 1;
		return (Node *) v;
	}
	return expression_tree_mutator(n, derived_dim_mutator, ctx);
}

Expr *
sift_agg_scope_derived_dim_rewrite(const ScopePlan *p, const Expr *g)
{
	DerivedRewriteCtx ctx = {.p = p};
	Node	   *out = derived_dim_mutator(copyObject((Node *) g), &ctx);

	if (out == NULL)
		return NULL;
	fix_opfuncids(out);
	return (Expr *) out;
}
