/*
 * agg/scope/dim_expr.c - planner matching and rewriting for pure, non-volatile,
 * non-raising derived GROUP BY expressions over one or more scope dimension columns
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
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/safety.h"
#include "agg/scope/dim_expr.h"
#include "agg/scope/ext.h"

typedef struct DerivedDimRef
{
	int			dim;
	Oid			in_typid;
	int32		in_typmod;
	Oid			in_collid;
} DerivedDimRef;

typedef struct DerivedDimCtx
{
	const ScopePlan *p;
	DerivedDimRef refs[32];
	int			nrefs;
	uint32		dim_mask;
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
	if (!agg_node_colls_det(n))
		return ctx->bad = true;
	if (match_dim_ref(ctx->p, n, &d, &typid, &typmod, &collid))
	{
		if (d < 0 || d >= 32)
			return ctx->bad = true;
		for (int i = 0; i < ctx->nrefs; i++)
		{
			if (ctx->refs[i].dim == d)
			{
				if (ctx->refs[i].in_typid != typid ||
					ctx->refs[i].in_typmod != typmod ||
					ctx->refs[i].in_collid != collid)
					return ctx->bad = true;
				return false;
			}
		}
		if (ctx->nrefs >= lengthof(ctx->refs))
			return ctx->bad = true;
		ctx->refs[ctx->nrefs++] = (DerivedDimRef) {
			.dim = d,
			.in_typid = typid,
			.in_typmod = typmod,
			.in_collid = collid
		};
		ctx->dim_mask |= UINT32_C(1) << d;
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
sift_agg_scope_derived_dim_match(const ScopePlan *p, const Node *g, int *dim_out, uint32 *dim_mask_out)
{
	DerivedDimCtx ctx = {.p = p};

	if (g == NULL || expression_returns_set((Node *) g) ||
		contain_volatile_functions((Node *) g) || agg_planned_expr_may_raise(p->root, (Node *) g))
		return false;
	derived_dim_walk((Node *) g, &ctx);
	list_free(ctx.subparams);
	if (ctx.bad || ctx.nrefs == 0)
		return false;
	*dim_out = ctx.refs[0].dim;
	*dim_mask_out = ctx.dim_mask;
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
		Var		   *v = makeVar(INDEX_VAR, (AttrNumber) (d + 1), typid, typmod, collid, 0);

		v->varnosyn = INDEX_VAR;
		v->varattnosyn = (AttrNumber) (d + 1);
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

static bool
map_path_key_ok(const char *ks, bool object_only)
{
	return strpbrk(ks, ".[]*#") == NULL &&
		(!object_only || strchr(" +-0123456789", ks[strspn(ks, " \t\n\r\v\f")]) == NULL);
}

static const char *
map_text_const(const Node *n, bool object_only)
{
	const char *ks;

	n = sift_strip_relabel((Node *) n);
	if (!IsA(n, Const) || ((const Const *) n)->constisnull || ((const Const *) n)->consttype != TEXTOID)
		return NULL;
	ks = TextDatumGetCString(((const Const *) n)->constvalue);
	return map_path_key_ok(ks, object_only) ? ks : NULL;
}

static bool
extract_path_array(const Node *a, List **seg_out)
{
	List	   *seg = NIL;

	a = sift_strip_relabel((Node *) a);
	if (IsA(a, ArrayExpr))
	{
		foreach_ptr(Node, elem, ((const ArrayExpr *) a)->elements)
		{
			const char *ks = map_text_const(elem, true);

			if (ks == NULL)
				return false;
			seg = lappend(seg, makeString(pstrdup(ks)));
		}
		return (*seg_out = seg), true;
	}
	if (!IsA(a, Const) || ((const Const *) a)->constisnull || ((const Const *) a)->consttype != TEXTARRAYOID)
		return false;
	{
		ArrayType  *arr = DatumGetArrayTypeP(((const Const *) a)->constvalue);
		Datum	   *el;
		bool	   *nl;
		int			n;

		if (ARR_NDIM(arr) > 1)
			return false;
		if (ARR_NDIM(arr) == 1)
		{
			deconstruct_array_builtin(arr, TEXTOID, &el, &nl, &n);
			for (int i = 0; i < n; i++)
			{
				const char *ks;

				if (nl[i] || !map_path_key_ok((ks = TextDatumGetCString(el[i])), true))
					return false;
				seg = lappend(seg, makeString(pstrdup(ks)));
			}
		}
	}
	return (*seg_out = seg), true;
}

const Var *
sift_agg_scope_map_arg_chain(const Node *e, List **path_out)
{
	List	   *path = NIL;

	for (e = sift_strip_relabel((Node *) e); e != NULL; e = sift_strip_relabel((Node *) e))
	{
		if (IsA(e, OpExpr) || IsA(e, FuncExpr))
		{
			const Oid	fn = IsA(e, OpExpr) ? get_opcode(((const OpExpr *) e)->opno) : ((const FuncExpr *) e)->funcid;
			const List *args = IsA(e, OpExpr) ? ((const OpExpr *) e)->args : ((const FuncExpr *) e)->args;
			List	   *seg = NIL;
			const char *ks;

			if (list_length(args) != 2)
				return NULL;
			if (fn == F_JSONB_OBJECT_FIELD && (ks = map_text_const(lsecond(args), false)) != NULL)
				path = lcons(makeString(pstrdup(ks)), path);
			else if (fn == F_JSONB_EXTRACT_PATH && extract_path_array(lsecond(args), &seg))
				path = list_concat(seg, path);
			else
				return NULL;
			e = linitial(args);
			continue;
		}
		if (IsA(e, SubscriptingRef))
		{
			List	   *sub = NIL;
			const Var  *v = sift_agg_doc_chain((const Expr *) e, &sub);

			if (v == NULL || v->varlevelsup != 0)
				return NULL;
			foreach_node(String, s, sub)
				if (!map_path_key_ok(strVal(s), true))
					return NULL;
			if (path_out != NULL)
				*path_out = list_concat(sub, path);
			return v;
		}
		break;
	}
	if (e == NULL || !IsA(e, Var) || ((const Var *) e)->varlevelsup != 0)
		return NULL;
	if (path_out != NULL)
		*path_out = path;
	return (const Var *) e;
}
