/*
 * agg/scope/plan_ext.c - extended JSONB/map measure matching for the scope aggregate planner:
 * accepts numeric/float8 casts over both SIFT_COLS_INT and SIFT_COLS_F8 leaves.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/tlist.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/plan/int.h"
#include "agg/safety.h"
#include "agg/scope/ext.h"
#include "col/api/rel.h"

static bool
match_json_expr(const SiftAggRel *rel, const Expr *arg, SiftAggCol *measure, List **keys)
{
	*keys = NIL;
	if (sift_agg_json_read(rel, arg, measure) || sift_agg_json_map_member(rel, arg, measure, keys))
		return true;
	/* Retry numeric <-> float8 / int8 casts so numeric over F8 and float8 over INT map to their stored leaf */
	{
		const Node *bare = sift_agg_strip_relabel((Node *) arg);

		if (bare != NULL && IsA(bare, CoerceViaIO))
		{
			CoerceViaIO alt = *(const CoerceViaIO *) bare;

			if (alt.resulttype == NUMERICOID)
				alt.resulttype = FLOAT8OID;
			else if (alt.resulttype == FLOAT8OID)
				alt.resulttype = INT8OID;
			else
				return false;
			*keys = NIL;
			if (sift_agg_json_read(rel, (const Expr *) &alt, measure) ||
				sift_agg_json_map_member(rel, (const Expr *) &alt, measure, keys))
			{
				measure->typid = ((const CoerceViaIO *) bare)->resulttype;
				return true;
			}
		}
		else if (bare != NULL && IsA(bare, FuncExpr) && list_length(((const FuncExpr *) bare)->args) == 1)
		{
			FuncExpr	alt = *(const FuncExpr *) bare;

			if (alt.funcid == F_NUMERIC_JSONB)
			{
				alt.funcid = F_FLOAT8_JSONB;
				alt.funcresulttype = FLOAT8OID;
			}
			else if (alt.funcid == F_FLOAT8_JSONB)
			{
				alt.funcid = F_INT8_JSONB;
				alt.funcresulttype = INT8OID;
			}
			else
				return false;
			*keys = NIL;
			if (sift_agg_json_read(rel, (const Expr *) &alt, measure) ||
				sift_agg_json_map_member(rel, (const Expr *) &alt, measure, keys))
			{
				measure->typid = ((const FuncExpr *) bare)->funcresulttype;
				return true;
			}
		}
	}
	return false;
}

int
sift_agg_scope_measure_json(ScopePlan *p, const Expr *arg, bool *is_f8_leaf)
{
	SiftStoreSchema sch;
	SiftAggCol	measure;
	List	   *keys = NIL;
	SiftAggRel	rel = {.relid = p->fact->relid,.reloid = p->spec.relid,.index = p->index,.ops = p->ops,.numeric_paths = true};
	SiftColStore store;
	int			col,
				path;
	const char *key = NULL;

	if (is_f8_leaf != NULL)
		*is_f8_leaf = false;
	if (p->ops->jsonb == NULL || !p->ops->jsonb->exact_values)
		return -1;
	rel.int_casts = p->ops->jsonb->int_casts;
	if (p->index != NULL)
		rel.colrel = sift_col_rel(p->irel);
	else if (p->ops->schema(p->spec.relid, true, &sch))
		rel.table = &sch;
	else
		return -1;
	if (!match_json_expr(&rel, arg, &measure, &keys))
		return -1;
	store = sift_agg_rel_leaves(&rel)->cols[measure.jleaf - 1].store;
	if (measure.typid == FLOAT4OID)
	{
		if (store != SIFT_COLS_F4)
			return -1;
	}
	else if (measure.typid == NUMERICOID || measure.typid == FLOAT8OID)
	{
		if (store != SIFT_COLS_INT && store != SIFT_COLS_F8)
			return -1;
	}
	else if (store != SIFT_COLS_INT)
		return -1;
	if (is_f8_leaf != NULL)
		*is_f8_leaf = (store == SIFT_COLS_F8 || store == SIFT_COLS_F4);
	col = measure.attno;
	path = measure.jleaf;
	if (keys != NIL && sift_agg_rel_leaves(&rel)->cols[path - 1].parent >= 0)
		key = strVal(llast(keys));
	for (int m = 0; col > 0 && m < p->layout.nmeas; m++)
		if (p->layout.meas_col[m] == col && p->layout.meas_path[m] == path &&
			strcmp(p->layout.meas_key[m], key != NULL ? key : "") == 0)
		{
			if (key != NULL)
				p->spec.map_meas = lappend(p->spec.map_meas, list_make3(makeInteger(m), makeInteger(path), makeString(pstrdup(key))));
			return m;
		}
	return -1;
}

typedef struct DimOutCheck
{
	Index		relid;
	AttrNumber	attno;
	bool		seen;
	bool		bad;
	const Var  *var;
} DimOutCheck;

static bool
dim_out_walk(Node *n, DimOutCheck *ctx)
{
	if (n == NULL || ctx->bad)
		return ctx->bad;
	if (IsA(n, Aggref))
	{
		const Aggref *a = (const Aggref *) n;

		if (bms_is_member(ctx->relid, pull_varnos(NULL, (Node *) a->args)) ||
			bms_is_member(ctx->relid, pull_varnos(NULL, (Node *) a->aggorder)) ||
			bms_is_member(ctx->relid, pull_varnos(NULL, (Node *) a->aggdistinct)))
		{
			ctx->bad = true;
			return true;
		}
		if (a->aggfilter != NULL && bms_is_member(ctx->relid, pull_varnos(NULL, (Node *) a->aggfilter)))
		{
			Relids		frels = pull_varnos(NULL, (Node *) a->aggfilter);

			if (bms_num_members(frels) != 1 || contain_volatile_functions((Node *) a->aggfilter) ||
				contain_subplans((Node *) a->aggfilter) || agg_node_may_raise((Node *) a->aggfilter))
			{
				ctx->bad = true;
				return true;
			}
		}
		return false;
	}
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varno == ctx->relid)
		{
			if (v->varlevelsup != 0 || (ctx->seen && v->varattno != ctx->attno))
			{
				ctx->bad = true;
				return true;
			}
			ctx->seen = true;
			ctx->attno = v->varattno;
			ctx->var = v;
		}
		return false;
	}
	return expression_tree_walker(n, dim_out_walk, ctx);
}

/* Check whether drel is unused in output, or used solely as a single hashable GROUP BY column */
bool
sift_agg_scope_check_dim_output_usage(PlannerInfo *root, Index relid, RelOptInfo *out, GroupPathExtraData *extra, bool *used_out)
{
	DimOutCheck ctx = {.relid = relid};
	bool		in_group = false;

	*used_out = false;
	dim_out_walk((Node *) out->reltarget->exprs, &ctx);
	if (extra != NULL && extra->havingQual != NULL)
		dim_out_walk(extra->havingQual, &ctx);
	foreach_node(SortGroupClause, sgc, root->processed_groupClause)
	{
		Node	   *g = get_sortgroupclause_expr(sgc, root->parse->targetList);
		const Node *bare = sift_agg_strip_relabel(g);

		if (IsA(bare, Var) && ((const Var *) bare)->varno == relid && !agg_coll_det(exprCollation(g)))
			return false;
		in_group |= IsA(bare, Var) && ((const Var *) bare)->varno == relid;
		dim_out_walk(g, &ctx);
	}
	if (ctx.bad)
		return false;
	if (!ctx.seen)
		return true;
	if (!in_group || ctx.var == NULL)
		return false;
	if (OidIsValid(ctx.var->varcollid) && !get_collation_isdeterministic(ctx.var->varcollid))
		return false;
	{
		TypeCacheEntry *tc = lookup_type_cache(ctx.var->vartype, TYPECACHE_EQ_OPR | TYPECACHE_HASH_PROC);

		if (!OidIsValid(tc->eq_opr) || !OidIsValid(tc->hash_proc))
			return false;
	}
	*used_out = true;
	return true;
}

/* Compile FILTER (WHERE <predicate on joined dim rel>) into SCOPE_FCLAUSE_DIM_JOIN_FLT */
bool
sift_agg_scope_compile_dim_join_filter(ScopePlan *p, const Node *filter, int *fclause_out)
{
	Relids		frels;
	Index		rid;

	if (p->ndim_rels == 0 || filter == NULL || exprType(filter) != BOOLOID)
		return false;
	frels = pull_varnos(NULL, (Node *) filter);
	if (bms_num_members(frels) != 1 || contain_volatile_functions((Node *) filter) ||
		contain_subplans((Node *) filter) || agg_node_may_raise((Node *) filter))
		return false;
	rid = bms_singleton_member(frels);
	for (int k = 0; k < p->ndim_rels; k++)
	{
		if (p->dim_rels[k]->relid == rid)
		{
			Var			fv = {.xpr.type = T_Var,.varno = p->fact->relid,.varattno = p->dim_fk_att[k]};
			const int	col = sift_agg_scope_index_col(p, &fv);
			int			d = -1,
						slot = 0;

			for (int i = 0; col > 0 && i < p->layout.ndims; i++)
				if (p->layout.dims[i].col == col && p->layout.dims[i].path == 0 && p->layout.dims[i].kind == SIFT_SLDIM_INT)
				{
					d = i;
					break;
				}
			if (d < 0)
				return false;
			foreach_ptr(Expr, e, p->dim_filter_exprs[k])
			{
				if (equal(e, filter))
				{
					p->spec.dim_mask |= UINT32_C(1) << d;
					*fclause_out = SCOPE_FCLAUSE_DIM_MAKE(SCOPE_FCLAUSE_DIM_JOIN_FLT, d, k, slot);
					return true;
				}
				slot++;
			}
			if (slot >= 0x7FFF)
				return false;
			p->dim_filter_exprs[k] = lappend(p->dim_filter_exprs[k], copyObjectImpl(filter));
			p->spec.dim_mask |= UINT32_C(1) << d;
			*fclause_out = SCOPE_FCLAUSE_DIM_MAKE(SCOPE_FCLAUSE_DIM_JOIN_FLT, d, k, slot);
			return true;
		}
	}
	return false;
}
