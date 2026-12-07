/*
 * agg/scope/map_each.c - planner support for CROSS JOIN LATERAL jsonb_each(map)
 * queries answered in O(1) from complete SiftScopeMapMeasures scope summaries.
 */
/* check-memory: allow-allocs planner-context allocations bounded by map slots and query clauses */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_collation_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "parser/parsetree.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/agg.h"
#include "agg/safety.h"
#include "agg/scope/ext.h"
#include "col/api/rel.h"
#include "core/compat.h"
#include "core/limits.h"

static bool
is_int_oid(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID;
}

static bool
map_rel_fn(PlannerInfo *root, const RelOptInfo *rel, const ScopePlan *p, int *col_out, bool *is_text_out)
{
	const RangeTblEntry *rte;
	const RangeTblFunction *rtf;
	const FuncExpr *fe;
	const Node *arg;
	int			col = 0;

	if (rel == NULL || rel->reloptkind != RELOPT_BASEREL || rel->joininfo != NIL ||
		rel->has_eclass_joins || bms_is_empty(rel->lateral_relids) || bms_num_members(rel->lateral_relids) != 1)
		return false;
	rte = planner_rt_fetch(rel->relid, root);
	if (rte->rtekind != RTE_FUNCTION || rte->funcordinality ||
		rte->securityQuals != NIL || list_length(rte->functions) != 1)
		return false;
	rtf = linitial_node(RangeTblFunction, rte->functions);
	if (rtf->funcexpr == NULL || !IsA(rtf->funcexpr, FuncExpr) || rtf->funccoltypes != NIL)
		return false;
	fe = (const FuncExpr *) rtf->funcexpr;
	if ((fe->funcid != F_JSONB_EACH && fe->funcid != F_JSONB_EACH_TEXT) || list_length(fe->args) != 1)
		return false;
	arg = sift_agg_strip_relabel(linitial(fe->args));
	if (!IsA(arg, Var) || ((const Var *) arg)->varlevelsup != 0)
		return false;
	if (!bms_is_member(((const Var *) arg)->varno, rel->lateral_relids))
		return false;
	if (p != NULL)
	{
		col = sift_agg_scope_index_col(p, (const Var *) arg);
		if (col < 1)
			return false;
	}
	if (col_out != NULL)
		*col_out = col;
	if (is_text_out != NULL)
		*is_text_out = (fe->funcid == F_JSONB_EACH_TEXT);
	return true;
}

static bool
relids_mention_walker(Node *n, const Index *relid)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var))
		return ((const Var *) n)->varno == *relid && ((const Var *) n)->varlevelsup == 0;
	return expression_tree_walker(n, relids_mention_walker, (void *) relid);
}

static bool
map_rel_isolated(PlannerInfo *root, const RelOptInfo *map_rel, Relids all_rels)
{
	const Index mid = map_rel->relid;
	int			r = -1;

	foreach_node(PlaceHolderInfo, ph, root->placeholder_list)
		if (bms_is_member(mid, ph->ph_eval_at) || bms_is_member(mid, ph->ph_var->phrels))
			return false;
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
	{
		if (bms_is_member(mid, sj->min_righthand) || bms_is_member(mid, sj->syn_righthand))
			return false;
		if ((sj->jointype != JOIN_SEMI && sj->jointype != JOIN_LEFT) &&
			(bms_is_member(mid, sj->min_lefthand) || bms_is_member(mid, sj->syn_lefthand)))
			return false;
	}
	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		if (!bms_is_member(mid, ec->ec_relids))
			continue;
		if (ec->ec_broken || ec->ec_has_volatile || bms_num_members(ec->ec_relids) != 1)
			return false;
	}
	while ((r = bms_next_member(all_rels, r)) >= 0)
	{
		const RelOptInfo *other = root->simple_rel_array[r];

		if (other == NULL || other == map_rel)
			continue;
		foreach_node(RestrictInfo, ri, other->baserestrictinfo)
			if (relids_mention_walker((Node *) ri->clause, &mid))
				return false;
		foreach_node(RestrictInfo, ri, other->joininfo)
			if (relids_mention_walker((Node *) ri->clause, &mid))
				return false;
	}
	return true;
}

bool
sift_agg_scope_try_map_each(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel,
							RelOptInfo *out, GroupPathExtraData *extra)
{
	Relids		rels = bms_intersect(input_rel->relids, root->all_baserels);
	Index		folded = sift_agg_scope_folded_semi(root, rels);
	RelOptInfo *map_rel = NULL;
	RelOptInfo *period_rel = NULL;
	Relids		no_mp;
	int			rtis[2 + SCOPE_DIM_JOINS_MAX];
	int			nr = 0,
				r = -1;
	const int	max_joins = (int) sift_limit(scope_dim_joins, SCOPE_DIM_JOINS_MAX);

	rels = bms_del_member(bms_copy(rels), folded);
	if (bms_num_members(rels) < 3)
		return false;
	while ((r = bms_next_member(rels, r)) >= 0)
	{
		RelOptInfo *rel = root->simple_rel_array[r];

		if (map_rel_fn(root, rel, NULL, NULL, NULL))
		{
			if (map_rel != NULL)
				return false;
			map_rel = rel;
		}
		else if (planner_rt_fetch(r, root)->rtekind == RTE_VALUES)
		{
			if (period_rel != NULL || rel->baserestrictinfo != NIL || rel->has_eclass_joins ||
				rel->lateral_relids != NULL ||
				list_length(planner_rt_fetch(r, root)->values_lists) > sift_limit(scope_periods, SCOPE_PERIODS_MAX))
				return false;
			period_rel = rel;
		}
	}
	if (map_rel == NULL || !map_rel_isolated(root, map_rel, rels))
		return false;
	no_mp = bms_del_member(bms_copy(rels), map_rel->relid);
	if (period_rel != NULL)
		no_mp = bms_del_member(no_mp, period_rel->relid);
	if (bms_num_members(no_mp) < 2 || bms_num_members(no_mp) > 2 + max_joins)
		return false;
	if (period_rel != NULL && bms_num_members(no_mp) != 2)
		return false;
	if (list_length(root->join_info_list) > 1 + (period_rel == NULL ? max_joins : 0))
		return false;
	r = -1;
	while ((r = bms_next_member(no_mp, r)) >= 0)
		rtis[nr++] = r;
	for (int fi = 0; fi < nr; fi++)
	{
		RelOptInfo *fact = root->simple_rel_array[rtis[fi]];

		if (fact == NULL || !sift_agg_scope_fact_ok(root, fact) ||
			!bms_is_member(fact->relid, map_rel->lateral_relids))
			continue;
		for (int pi = 0; pi < nr; pi++)
		{
			ScopePlan	p = {.scope = scope,.root = root,.fact = fact,.pairs = root->simple_rel_array[rtis[pi]],
				.folded = folded,.period_rel = period_rel,.map_rel = map_rel};
			bool		dims_ok = true;
			Relids		dim_relids = NULL;

			if (pi == fi || p.pairs == NULL || p.pairs->joininfo != NIL ||
				!sift_agg_scope_pairs_ok(&p) || !sift_agg_scope_pairs_joined(&p) || p.outer)
				continue;
			if (period_rel != NULL)
			{
				const Relids two = bms_add_member(bms_make_singleton(period_rel->relid), fact->relid);
				const Relids fp = bms_add_member(bms_make_singleton(p.pairs->relid), fact->relid);
				bool		joined = false;
				bool		ok_ji = true;

				foreach_node(RestrictInfo, ri, fact->joininfo)
				{
					Relids		req = bms_intersect(ri->required_relids, root->all_baserels);

					if (bms_is_member(period_rel->relid, req) && bms_is_subset(req, two))
						joined = true;
					else if (!bms_is_subset(req, fp))
						ok_ji = false;
					bms_free(req);
				}
				if (!joined || !ok_ji)
					continue;
			}
			else if (nr > 2)
			{
				for (int di = 0; di < nr && dims_ok; di++)
				{
					RelOptInfo *dr;
					AttrNumber	pk_att = InvalidAttrNumber,
								fk_att = InvalidAttrNumber;
					Oid			pk_type = InvalidOid;
					bool		is_left = false,
								check_dup = false,
								used_out = false;

					if (di == fi || di == pi)
						continue;
					dr = root->simple_rel_array[rtis[di]];
					if (dr == NULL || !sift_agg_scope_check_dim_rel(root, fact, p.pairs, dr, out, extra,
																	&pk_att, &fk_att, &pk_type,
																	&is_left, &check_dup, &used_out))
						dims_ok = false;
					else
					{
						const int	k = p.ndim_rels++;

						p.dim_rels[k] = dr;
						p.dim_pk_att[k] = pk_att;
						p.dim_fk_att[k] = fk_att;
						p.dim_pk_type[k] = pk_type;
						p.dim_join_left[k] = is_left;
						p.dim_join_check_dup[k] = check_dup;
						dim_relids = bms_add_member(dim_relids, dr->relid);
					}
				}
				if (!dims_ok || !sift_agg_scope_facts_joininfo_ok(root, fact, dim_relids))
				{
					bms_free(dim_relids);
					continue;
				}
				bms_free(dim_relids);
			}
			else
			{
				const Relids fp = bms_add_member(bms_make_singleton(p.pairs->relid), fact->relid);
				bool		ok_ji = true;

				foreach_node(RestrictInfo, ri, fact->joininfo)
				{
					Relids		req = bms_intersect(ri->required_relids, root->all_baserels);

					if (!bms_is_subset(req, fp))
						ok_ji = false;
					bms_free(req);
				}
				if (!ok_ji)
					continue;
			}
			if (sift_agg_scope_compile_summary_rel(&p, extra, out))
			{
				sift_agg_scope_add_path(list_make1(&p), input_rel, out, extra);
				return true;
			}
		}
	}
	return false;
}

typedef struct MapKeyCheckCtx
{
	Index		map_relid;
	bool		bad;
	bool		saw_var;
} MapKeyCheckCtx;

static bool
map_key_walk(Node *n, MapKeyCheckCtx *ctx)
{
	if (n == NULL || ctx->bad)
		return ctx->bad;
	if (!agg_coll_det(exprCollation(n)))
	{
		ctx->bad = true;
		return true;
	}
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varno != ctx->map_relid || v->varattno != 1 || v->varlevelsup != 0 ||
			!agg_coll_det(v->varcollid))
		{
			ctx->bad = true;
			return true;
		}
		ctx->saw_var = true;
		return false;
	}
	if (IsA(n, Aggref) || IsA(n, WindowFunc) || IsA(n, GroupingFunc) || IsA(n, Param) ||
		IsA(n, SubPlan) || IsA(n, SubLink))
	{
		ctx->bad = true;
		return true;
	}
	if (IsA(n, OpExpr) && !agg_coll_det(((const OpExpr *) n)->inputcollid))
	{
		ctx->bad = true;
		return true;
	}
	if (IsA(n, FuncExpr) && !agg_coll_det(((const FuncExpr *) n)->inputcollid))
	{
		ctx->bad = true;
		return true;
	}
	if (IsA(n, ScalarArrayOpExpr) && !agg_coll_det(((const ScalarArrayOpExpr *) n)->inputcollid))
	{
		ctx->bad = true;
		return true;
	}
	if (IsA(n, NullIfExpr) && !agg_coll_det(((const NullIfExpr *) n)->inputcollid))
	{
		ctx->bad = true;
		return true;
	}
	if (IsA(n, DistinctExpr) && !agg_coll_det(((const DistinctExpr *) n)->inputcollid))
	{
		ctx->bad = true;
		return true;
	}
	return expression_tree_walker(n, map_key_walk, ctx);
}

static bool
map_key_expr_safe(PlannerInfo *root, Index map_relid, Node *n, bool require_var)
{
	MapKeyCheckCtx ctx = {.map_relid = map_relid};

	if (n == NULL || contain_volatile_functions(n) || contain_subplans(n) ||
		agg_node_has_param(n) || agg_planned_expr_may_raise(root, n))
		return false;
	map_key_walk(n, &ctx);
	return !ctx.bad && (!require_var || ctx.saw_var);
}

typedef struct MapKeySubCtx
{
	Index		map_relid;
	Datum		key_datum;
} MapKeySubCtx;

static Node *
map_key_subst_mutator(Node *n, MapKeySubCtx *ctx)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varno == ctx->map_relid && v->varattno == 1 && v->varlevelsup == 0)
			return (Node *) makeConst(v->vartype, v->vartypmod, v->varcollid, -1, ctx->key_datum, false, false);
	}
	return expression_tree_mutator(n, map_key_subst_mutator, ctx);
}

static Const *
eval_map_key_expr(Index map_relid, const char *key_str, Node *expr)
{
	MapKeySubCtx sub = {.map_relid = map_relid,.key_datum = CStringGetTextDatum(key_str)};
	Node	   *node = map_key_subst_mutator(copyObject(expr), &sub);
	Oid			typid = exprType(expr);
	int32		typmod = exprTypmod(expr);
	Oid			collid = exprCollation(expr);
	int16		typlen;
	bool		typbyval;
	ExprState  *es;
	ExprContext *ec;
	Datum		res;
	bool		isnull = false;

	fix_opfuncids(node);
	es = ExecInitExpr((Expr *) node, NULL);
	ec = CreateStandaloneExprContext();
	res = ExecEvalExpr(es, ec, &isnull);
	get_typlenbyval(typid, &typlen, &typbyval);
	if (!isnull && !typbyval)
		res = datumCopy(res, false, typlen);
	FreeExprContext(ec, true);
	return makeConst(typid, typmod, collid, typlen, res, isnull, typbyval);
}

bool
sift_agg_scope_map_each_prepare(ScopePlan *p)
{
	int			cands[SIFT_SCOPE_LAYOUT_MEAS];
	int			ncands = 0;
	int			path0 = -1;
	uint8		scale0 = 0;
	bool		flt0 = false;
	bool		all_bins = true;

	if (p->map_rel == NULL || !map_rel_fn(p->root, p->map_rel, p, &p->map_col, &p->map_is_text))
		return false;
	for (int m = 0; m < p->layout.nmeas; m++)
	{
		if (((p->layout.complete_map_meas >> m) & 1) == 0 ||
			p->layout.meas_col[m] != p->map_col || p->layout.meas_path[m] <= 0 ||
			p->layout.meas_key[m][0] == '\0')
			continue;
		if (ncands == 0)
		{
			path0 = p->layout.meas_path[m];
			scale0 = p->layout.meas_scale[m];
			flt0 = ((p->layout.float_meas >> m) & 1) != 0;
		}
		else if (p->layout.meas_path[m] != path0 || p->layout.meas_scale[m] != scale0 ||
				 (((p->layout.float_meas >> m) & 1) != 0) != flt0)
			return false;
		cands[ncands++] = m;
	}
	if (ncands == 0)
		return false;
	for (int i = 0; i < ncands; i++)
	{
		const int	m = cands[i];

		if (((p->layout.bin_meas >> m) & 1) == 0)
		{
			all_bins = false;
			break;
		}
		if (i == 0)
		{
			p->map_cuts[0] = p->layout.bin_cut[m][0];
			p->map_cuts[1] = p->layout.bin_cut[m][1];
		}
		else if (p->layout.bin_cut[m][0] != p->map_cuts[0] || p->layout.bin_cut[m][1] != p->map_cuts[1])
		{
			all_bins = false;
			break;
		}
	}
	p->map_has_cuts = all_bins;
	foreach_node(RestrictInfo, ri, p->map_rel->baserestrictinfo)
		if (ri->pseudoconstant || !map_key_expr_safe(p->root, p->map_rel->relid, (Node *) ri->clause, false))
			return false;
	p->spec.nmap_active = 0;
	for (int i = 0; i < ncands; i++)
	{
		const int	m = cands[i];
		bool		keep = true;

		foreach_node(RestrictInfo, ri, p->map_rel->baserestrictinfo)
		{
			Const	   *res = eval_map_key_expr(p->map_rel->relid, p->layout.meas_key[m], (Node *) ri->clause);

			if (res->constisnull || !DatumGetBool(res->constvalue))
			{
				keep = false;
				break;
			}
		}
		if (keep)
		{
			p->spec.map_slots[p->spec.nmap_active++] = (uint8) m;
			p->spec.map_meas = lappend(p->spec.map_meas,
									   list_make3(makeInteger(m), makeInteger(p->layout.meas_path[m]),
												  makeString(pstrdup(p->layout.meas_key[m]))));
		}
	}
	if (p->spec.nmap_active == 0)
	{
		const int	rep = cands[0];

		p->spec.map_slots[0] = (uint8) rep;
		p->spec.map_meas = list_make1(list_make3(makeInteger(rep), makeInteger(p->layout.meas_path[rep]),
												 makeString(pstrdup(p->layout.meas_key[rep]))));
	}
	p->spec.map_each = true;
	return true;
}

bool
sift_agg_scope_map_each_group(ScopePlan *p, Node *g)
{
	if (!p->spec.map_each || !sift_agg_scope_expr_hashable_det(g) ||
		!map_key_expr_safe(p->root, p->map_rel->relid, g, true))
		return false;
	foreach_ptr(Node, e, p->map_out_exprs)
		if (equal(e, g))
			return true;
	if (p->spec.nmap_groups >= SCOPE_DIM_GROUPS_MAX)
		return false;
	p->map_out_exprs = lappend(p->map_out_exprs, g);
	p->spec.nmap_groups++;
	return true;
}

int
sift_agg_scope_map_each_out_col(ScopePlan *p, Node *n)
{
	if (!p->spec.map_each || n == NULL)
		return -1;
	foreach_ptr(Node, e, p->map_out_exprs)
		if (equal(e, n))
			return foreach_current_index(e);
	if (p->spec.nmap_active == 1 && !IsA(n, List) && !IsA(n, TargetEntry) &&
		map_key_expr_safe(p->root, p->map_rel->relid, n, true) &&
		p->spec.nmap_groups < SCOPE_DIM_GROUPS_MAX)
	{
		p->map_out_exprs = lappend(p->map_out_exprs, n);
		return p->spec.nmap_groups++;
	}
	return -1;
}

static bool
is_empty_text_array(const Node *n)
{
	const Node *b = sift_agg_strip_relabel((Node *) n);

	if (b != NULL && IsA(b, Const) && !((const Const *) b)->constisnull && ((const Const *) b)->consttype == TEXTARRAYOID)
	{
		ArrayType  *arr = DatumGetArrayTypeP(((const Const *) b)->constvalue);

		return ARR_NDIM(arr) == 0 || ArrayGetNItems(ARR_NDIM(arr), ARR_DIMS(arr)) == 0;
	}
	return b != NULL && IsA(b, ArrayExpr) && list_length(((const ArrayExpr *) b)->elements) == 0;
}

static bool
is_map_val_var(const ScopePlan *p, const Node *n)
{
	const Node *b = sift_agg_strip_relabel((Node *) n);

	return b != NULL && IsA(b, Var) && ((const Var *) b)->varno == p->map_rel->relid &&
		((const Var *) b)->varattno == 2 && ((const Var *) b)->varlevelsup == 0;
}

static bool
is_map_key_var(const ScopePlan *p, const Node *n)
{
	const Node *b = sift_agg_strip_relabel((Node *) n);

	return b != NULL && IsA(b, Var) && ((const Var *) b)->varno == p->map_rel->relid &&
		((const Var *) b)->varattno == 1 && ((const Var *) b)->varlevelsup == 0;
}

static bool
match_map_val_extract(const ScopePlan *p, const Node *n, Oid *typid_out)
{
	const Node *b = sift_agg_strip_relabel((Node *) n);
	Oid			typid = InvalidOid;

	if (b == NULL)
		return false;
	if (!p->map_is_text && IsA(b, FuncExpr) && list_length(((const FuncExpr *) b)->args) == 1)
	{
		const FuncExpr *fe = (const FuncExpr *) b;

		if (fe->funcid == F_FLOAT8_JSONB || fe->funcid == F_NUMERIC_JSONB || fe->funcid == F_FLOAT4_JSONB ||
			fe->funcid == F_INT8_JSONB || fe->funcid == F_INT4_JSONB || fe->funcid == F_INT2_JSONB)
		{
			if (!SIFT_JSON_NULL_CAST_RAISES && is_map_val_var(p, linitial(fe->args)))
			{
				*typid_out = fe->funcresulttype;
				return true;
			}
		}
		return false;
	}
	if (IsA(b, CoerceViaIO))
	{
		const CoerceViaIO *cv = (const CoerceViaIO *) b;

		typid = cv->resulttype;
		b = sift_agg_strip_relabel((Node *) cv->arg);
		if (b == NULL)
			return false;
	}
	else
		return false;
	if (typid != FLOAT8OID && typid != FLOAT4OID && typid != NUMERICOID && !is_int_oid(typid))
		return false;
	if (p->map_is_text)
	{
		if (!is_map_val_var(p, b))
			return false;
		*typid_out = typid;
		return true;
	}
	if (IsA(b, OpExpr) && get_opcode(((const OpExpr *) b)->opno) == F_JSONB_EXTRACT_PATH_TEXT &&
		list_length(((const OpExpr *) b)->args) == 2 &&
		is_map_val_var(p, linitial(((const OpExpr *) b)->args)) &&
		is_empty_text_array(lsecond(((const OpExpr *) b)->args)))
	{
		*typid_out = typid;
		return true;
	}
	if (IsA(b, FuncExpr) && ((const FuncExpr *) b)->funcid == F_JSONB_EXTRACT_PATH_TEXT &&
		list_length(((const FuncExpr *) b)->args) == 2 &&
		is_map_val_var(p, linitial(((const FuncExpr *) b)->args)) &&
		is_empty_text_array(lsecond(((const FuncExpr *) b)->args)))
	{
		*typid_out = typid;
		return true;
	}
	return false;
}

static bool
const_double_val(const Const *c, double *out)
{
	if (c->constisnull)
		return false;
	switch (c->consttype)
	{
		case FLOAT8OID:
			*out = DatumGetFloat8(c->constvalue);
			return true;
		case FLOAT4OID:
			*out = (double) DatumGetFloat4(c->constvalue);
			return true;
		case INT2OID:
			*out = (double) DatumGetInt16(c->constvalue);
			return true;
		case INT4OID:
			*out = (double) DatumGetInt32(c->constvalue);
			return true;
		case INT8OID:
			*out = (double) DatumGetInt64(c->constvalue);
			return DatumGetInt64(c->constvalue) >= -(INT64CONST(1) << 53) && DatumGetInt64(c->constvalue) <= (INT64CONST(1) << 53);
		default:
			return false;
	}
}

static bool
map_bin_filter(const ScopePlan *p, const Node *n, int *mask)
{
	Oid			typid = InvalidOid;

	if (!p->map_has_cuts)
		return false;
	if (IsA(n, NullTest))
	{
		const NullTest *nt = (const NullTest *) n;

		if (nt->argisrow || !match_map_val_extract(p, (Node *) nt->arg, &typid))
			return false;
		*mask = nt->nulltesttype == IS_NULL ? 32 : 31;
		return true;
	}
	if (IsA(n, OpExpr))
	{
		const OpExpr *op = (const OpExpr *) n;
		const Node *l,
				   *r;
		double		v;
		int			ci,
					st,
					flip = 0;

		if (list_length(op->args) != 2)
			return false;
		l = linitial(op->args);
		r = lsecond(op->args);
		if (IsA(l, Const))
		{
			const Node *t = l;

			l = r;
			r = t;
			flip = 1;
		}
		if (!IsA(r, Const) || !const_double_val((const Const *) r, &v) ||
			!match_map_val_extract(p, l, &typid))
			return false;
		ci = v == p->map_cuts[0] ? 0 : v == p->map_cuts[1] ? 1 : -1;
		st = agg_op_strategy(op->opno, exprType(l));
		if (ci < 0 || st == 0)
			return false;
		if (flip && st != BTEqualStrategyNumber && st != AGG_OP_NE)
			st = BTGreaterStrategyNumber + BTLessStrategyNumber - st;
		switch (st)
		{
			case BTEqualStrategyNumber:
				*mask = ci == 0 ? 0x02 : 0x08;
				return true;
			case AGG_OP_NE:
				*mask = ci == 0 ? 0x1D : 0x17;
				return true;
			case BTLessStrategyNumber:
				*mask = ci == 0 ? 0x01 : 0x07;
				return true;
			case BTLessEqualStrategyNumber:
				*mask = ci == 0 ? 0x03 : 0x0F;
				return true;
			case BTGreaterStrategyNumber:
				*mask = ci == 0 ? 0x1C : 0x10;
				return true;
			default:
				*mask = ci == 0 ? 0x1E : 0x18;
				return true;
		}
	}
	if (IsA(n, BoolExpr))
	{
		const BoolExpr *be = (const BoolExpr *) n;
		int			acc = be->boolop == AND_EXPR ? 63 : 0;

		if (be->boolop != AND_EXPR && be->boolop != OR_EXPR)
			return false;
		foreach_ptr(Node, arg, be->args)
		{
			int			bm;

			if (!map_bin_filter(p, arg, &bm))
				return false;
			acc = be->boolop == AND_EXPR ? (acc & bm) : (acc | bm);
		}
		*mask = acc;
		return true;
	}
	return false;
}

static bool
map_val_type_ok(const ScopePlan *p, Oid typid, SiftAggKind kind)
{
	const int	rep = p->spec.map_slots[0];
	const bool	is_f8 = ((p->layout.float_meas >> rep) & 1) != 0;

	if (kind == SAGG_COUNT)
		return true;
	if (is_f8)
	{
		if (typid != FLOAT8OID && typid != FLOAT4OID && typid != NUMERICOID)
			return false;
		return !sift_agg_exact_float || (kind != SAGG_SUM && kind != SAGG_AVG);
	}
	return is_int_oid(typid) || typid == NUMERICOID ||
		((typid == FLOAT8OID || typid == FLOAT4OID) && !sift_agg_exact_float);
}

bool
sift_agg_scope_map_each_agg(ScopePlan *p, Aggref *written, Aggref *a, SiftAggCall *g)
{
	const int	rep = p->spec.map_slots[0];
	const Node *case_pred;
	SiftAggKind kind;
	Aggref		plain = *a;
	const Expr *arg;
	Oid			typid = InvalidOid;
	int			bmask;

	if (!p->spec.map_each)
		return false;
	if (a->aggstar)
	{
		if (a->aggfilter != NULL)
		{
			if (sift_agg_scope_compile_arr_filter(p, (const Node *) a->aggfilter, &g->fclause) ||
				sift_agg_scope_compile_dim_filter(p, (const Node *) a->aggfilter, &g->fclause))
				g->kind = SAGG_COUNT_STAR;
			else if (map_bin_filter(p, (const Node *) a->aggfilter, &bmask))
			{
				g->kind = SAGG_COUNT;
				g->fclause = bmask + 1;
			}
			else
				return false;
		}
		else
			g->kind = SAGG_COUNT;
		g->arg = (SiftAggCol) {.attno = rep,.typid = INT8OID};
		g->restype = written->aggtype;
		p->spec.map_agg_mask |= UINT32_C(1) << p->spec.naggs;
		if (written != a)
			p->has_map_distinct_id = true;
		return true;
	}
	if (sift_agg_scope_member_count(p, a, g))
	{
		if (g->fclause != 0 && g->fclause != SCOPE_FCLAUSE_DIST_NOTNULL)
			return false;
		g->arg.attno = rep;
		g->fclause = SCOPE_FCLAUSE_DIST_NOTNULL;
		p->spec.map_agg_mask |= UINT32_C(1) << p->spec.naggs;
		p->has_map_distinct_ent = true;
		return true;
	}
	plain.aggfilter = NULL;
	if (list_length(a->args) != 1 || a->aggdistinct != NIL || a->aggorder != NIL ||
		!sift_agg_agg_kind(&plain, &kind))
		return false;
	if ((case_pred = sift_agg_scope_case_count(a, kind)) != NULL)
	{
		if (!map_bin_filter(p, case_pred, &bmask))
			return false;
		g->kind = SAGG_COUNT;
		g->arg = (SiftAggCol) {.attno = rep,.typid = INT8OID};
		g->restype = written->aggtype;
		g->fclause = bmask + 1;
		p->spec.map_agg_mask |= UINT32_C(1) << p->spec.naggs;
		return true;
	}
	if (kind == SAGG_COUNT_DISTINCT)
	{
		const Node *darg = sift_agg_strip_relabel((Node *) linitial_node(TargetEntry, a->args)->expr);
		const Var  *v = darg != NULL && IsA(darg, Var) ? (const Var *) darg : NULL;

		if (v == NULL || sift_agg_scope_index_col(p, v) != p->layout.member_col ||
			(type_is_collatable(exprType(darg)) && OidIsValid(a->inputcollid) && !get_collation_isdeterministic(a->inputcollid)))
			return false;
		if (a->aggfilter != NULL)
		{
			const Node *flt = sift_agg_strip_relabel((Node *) a->aggfilter);
			const NullTest *nt = flt != NULL && IsA(flt, NullTest) ? (const NullTest *) flt : NULL;

			if (nt == NULL || nt->argisrow || nt->nulltesttype != IS_NOT_NULL ||
				!match_map_val_extract(p, (Node *) nt->arg, &typid))
				return false;
		}
		*g = (SiftAggCall) {.kind = SAGG_COUNT_DISTINCT,.arg = {.attno = rep,.typid = v->vartype},
			.restype = a->aggtype,.fclause = SCOPE_FCLAUSE_DIST_NOTNULL};
		p->spec.map_agg_mask |= UINT32_C(1) << p->spec.naggs;
		p->has_map_distinct_ent = true;
		return true;
	}
	arg = ((TargetEntry *) linitial(a->args))->expr;
	if (kind == SAGG_COUNT && (is_map_key_var(p, (const Node *) arg) || is_map_val_var(p, (const Node *) arg)))
		typid = INT8OID;
	else if (!match_map_val_extract(p, (const Node *) arg, &typid))
		return false;
	if (a->aggfilter != NULL)
	{
		if (sift_agg_scope_compile_arr_filter(p, (const Node *) a->aggfilter, &g->fclause) ||
			sift_agg_scope_compile_dim_filter(p, (const Node *) a->aggfilter, &g->fclause))
			;
		else if (kind == SAGG_COUNT && map_bin_filter(p, (const Node *) a->aggfilter, &bmask))
			g->fclause = (bmask & 31) + 1;
		else
			return false;
	}
	if (!map_val_type_ok(p, typid, kind))
		return false;
	g->kind = kind;
	g->arg = (SiftAggCol) {.attno = rep,.typid = typid,.scale = p->layout.meas_scale[rep]};
	g->restype = written->aggtype;
	p->spec.map_agg_mask |= UINT32_C(1) << p->spec.naggs;
	return true;
}

static bool
slot_vals_equal(const List *a, const List *b)
{
	ListCell   *x;
	ListCell   *y;

	forboth(x, a, y, b)
	{
		const Const *ca = lfirst_node(Const, x);
		const Const *cb = lfirst_node(Const, y);

		if (ca->constisnull != cb->constisnull)
			return false;
		if (!ca->constisnull)
		{
			TypeCacheEntry *tc = lookup_type_cache(ca->consttype, TYPECACHE_EQ_OPR_FINFO);
			Oid			coll = OidIsValid(ca->constcollid) ? ca->constcollid : DEFAULT_COLLATION_OID;

			if (OidIsValid(tc->eq_opr_finfo.fn_oid))
			{
				if (!DatumGetBool(FunctionCall2Coll(&tc->eq_opr_finfo, coll, ca->constvalue, cb->constvalue)))
					return false;
			}
			else if (!datum_image_eq(ca->constvalue, cb->constvalue, ca->constbyval, ca->constlen))
				return false;
		}
	}
	return true;
}

bool
sift_agg_scope_map_each_finalize(ScopePlan *p)
{
	if (!p->spec.map_each)
		return true;
	p->spec.map_slot_vals = NIL;
	if (p->spec.nmap_groups > 0)
	{
		for (int i = 0; i < p->spec.nmap_active; i++)
		{
			const int	m = p->spec.map_slots[i];
			List	   *row = NIL;

			foreach_ptr(Node, e, p->map_out_exprs)
				row = lappend(row, eval_map_key_expr(p->map_rel->relid, p->layout.meas_key[m], e));
			p->spec.map_slot_vals = lappend(p->spec.map_slot_vals, row);
		}
	}
	if ((p->has_map_distinct_id || p->has_map_distinct_ent) && p->spec.nmap_active > 1)
	{
		if (p->spec.nmap_groups == 0)
			return false;
		for (int i = 0; i < p->spec.nmap_active; i++)
			for (int j = 0; j < i; j++)
				if (slot_vals_equal(list_nth(p->spec.map_slot_vals, i), list_nth(p->spec.map_slot_vals, j)))
					return false;
	}
	return true;
}
