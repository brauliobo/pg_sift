/*
 * agg/scope/list_cube.c - planner support for CROSS JOIN LATERAL
 * jsonb_to_recordset(col->'arr') queries answered from Format 2.5
 * SEC_SCOPE_LIST_CUBE stored summaries.
 */
/* check-memory: allow-allocs planner-context allocations bounded by query clauses */
#include "postgres.h"

#include "catalog/pg_collation_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/safety.h"
#include "agg/scope/ext.h"
#include "col/api/rel.h"

static bool
is_num_oid(Oid t)
{
	return t == FLOAT8OID || t == FLOAT4OID || t == INT2OID || t == INT4OID || t == INT8OID;
}

static bool
lc_rel_fn_path(PlannerInfo *root, const RelOptInfo *rel, const ScopePlan *p,
			   int *col_out, List **path_out, const RangeTblFunction **rtf_out)
{
	const RangeTblEntry *rte;
	const RangeTblFunction *rtf;
	const FuncExpr *fe;
	const Var  *var;
	List	   *path = NIL;
	int			col = 0;

	if (rel == NULL || rel->reloptkind != RELOPT_BASEREL ||
		rel->joininfo != NIL || rel->has_eclass_joins ||
		bms_is_empty(rel->lateral_relids) || bms_num_members(rel->lateral_relids) != 1)
		return false;
	rte = planner_rt_fetch(rel->relid, root);
	if (rte->rtekind != RTE_FUNCTION || rte->funcordinality ||
		rte->securityQuals != NIL || list_length(rte->functions) != 1)
		return false;
	rtf = linitial_node(RangeTblFunction, rte->functions);
	if (rtf->funcexpr == NULL || !IsA(rtf->funcexpr, FuncExpr) ||
		rtf->funccolnames == NIL || rtf->funccoltypes == NIL)
		return false;
	fe = (const FuncExpr *) rtf->funcexpr;
	if (fe->funcid != F_JSONB_TO_RECORDSET || list_length(fe->args) != 1)
		return false;
	var = sift_agg_scope_map_arg_chain(linitial(fe->args), path_out != NULL ? &path : NULL);
	if (var == NULL || !bms_is_member(var->varno, rel->lateral_relids))
		return false;
	if (p != NULL && (col = sift_agg_scope_index_col(p, var)) < 1)
		return false;
	if (col_out != NULL)
		*col_out = col;
	if (path_out != NULL)
		*path_out = path;
	if (rtf_out != NULL)
		*rtf_out = rtf;
	return true;
}

static bool
lc_rel_isolated(PlannerInfo *root, const RelOptInfo *lc_rel, Relids all_rels)
{
	const Index lid = lc_rel->relid;
	int			r = -1;

	foreach_node(PlaceHolderInfo, ph, root->placeholder_list)
		if (bms_is_member(lid, ph->ph_eval_at) || bms_is_member(lid, ph->ph_var->phrels))
			return false;
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
	{
		if (bms_is_member(lid, sj->min_righthand) || bms_is_member(lid, sj->syn_righthand))
			return false;
		if ((sj->jointype != JOIN_SEMI && sj->jointype != JOIN_LEFT) &&
			(bms_is_member(lid, sj->min_lefthand) || bms_is_member(lid, sj->syn_lefthand)))
			return false;
	}
	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		if (!bms_is_member(lid, ec->ec_relids))
			continue;
		if (ec->ec_broken || ec->ec_has_volatile || bms_num_members(ec->ec_relids) != 1)
			return false;
	}
	while ((r = bms_next_member(all_rels, r)) >= 0)
	{
		const RelOptInfo *other = root->simple_rel_array[r];

		if (other == NULL || other == lc_rel)
			continue;
		foreach_node(RestrictInfo, ri, other->baserestrictinfo)
			if (sift_agg_scope_mentions_rel((Node *) ri->clause, lid))
				return false;
		foreach_node(RestrictInfo, ri, other->joininfo)
			if (sift_agg_scope_mentions_rel((Node *) ri->clause, lid))
				return false;
	}
	return true;
}

bool
sift_agg_scope_try_list_cube(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel,
							 RelOptInfo *out, GroupPathExtraData *extra, const SiftScopeSemi *semi)
{
	Relids		rels = semi->rels;
	RelOptInfo *lc_rel = NULL;
	Relids		no_lc;
	int			a,
				b;

	if (bms_num_members(rels) != 3)
		return false;
	{
		int			r = -1;

		while ((r = bms_next_member(rels, r)) >= 0)
		{
			RelOptInfo *rel = root->simple_rel_array[r];

			if (lc_rel_fn_path(root, rel, NULL, NULL, NULL, NULL))
			{
				if (lc_rel != NULL)
					return false;
				lc_rel = rel;
			}
		}
	}
	if (lc_rel == NULL || !lc_rel_isolated(root, lc_rel, rels))
		return false;
	if (list_length(root->join_info_list) > 1 + (semi->folded != 0))
		return false;
	no_lc = bms_del_member(bms_copy(rels), lc_rel->relid);
	a = bms_next_member(no_lc, -1);
	b = bms_next_member(no_lc, a);
	for (int swap = 0; swap < 2; swap++)
	{
		RelOptInfo *fact = root->simple_rel_array[swap ? b : a];
		RelOptInfo *pairs = root->simple_rel_array[swap ? a : b];
		ScopePlan	p = {.scope = scope,.root = root,.fact = fact,.pairs = pairs,
			.outer = sift_agg_scope_outer_join(root),.folded = semi->folded,
			.folded_member_att = semi->folded_att,.lc_rel = lc_rel};

		if (fact == NULL || pairs == NULL || p.outer ||
			!bms_is_member(fact->relid, lc_rel->lateral_relids) ||
			!sift_agg_scope_fact_ok(root, fact) || pairs->joininfo != NIL ||
			!sift_agg_scope_pairs_ok(&p) || !sift_agg_scope_pairs_joined(&p))
			continue;
		if (sift_agg_scope_compile_summary_rel(&p, extra, out))
		{
			ScopePlan  *copy = palloc(sizeof(*copy));

			*copy = p;
			sift_agg_scope_add_path(list_make1(copy), input_rel, out, extra);
			return true;
		}
	}
	return false;
}

static const SiftColSchema *
lc_col_schema(const ScopePlan *p, SiftStoreSchema *sch)
{
	if (p->index != NULL)
		return sift_col_rel(p->irel)->schema;
	return p->ops->schema(p->spec.relid, true, sch) ? sch->leaves : NULL;
}

static char *
lc_expected_path(const SiftColSchema *cs, int att, const List *path)
{
	const char *col_name = NULL;
	StringInfoData b;

	for (int c = 0; c < cs->ncols; c++)
		if (cs->cols[c].attno == att && cs->cols[c].name != NULL)
		{
			col_name = cs->cols[c].name;
			break;
		}
	if (col_name == NULL)
		return NULL;
	initStringInfo(&b);
	appendStringInfoString(&b, col_name);
	foreach_node(String, k, path)
		appendStringInfo(&b, ".%s", strVal(k));
	appendStringInfoString(&b, "[]");
	return b.data;
}

static bool
lc_var_str_idx(const ScopePlan *p, const Node *n, int *str_idx_out)
{
	const Node *inner = sift_strip_relabel(unconstify(Node *, n));
	const Var  *v;

	if (inner == NULL || !IsA(inner, Var))
		return false;
	v = (const Var *) inner;
	if (v->varno != p->lc_rel->relid || v->varlevelsup != 0 ||
		v->varattno < 1 || v->varattno > p->lc_ncols)
		return false;
	if (p->lc_col_str[v->varattno - 1] < 0)
		return false;
	*str_idx_out = p->lc_col_str[v->varattno - 1];
	return true;
}

static bool
lc_var_val_idx(const ScopePlan *p, const Node *n, int *val_idx_out)
{
	const Node *inner = sift_strip_relabel(unconstify(Node *, n));
	const Var  *v;

	if (inner == NULL || !IsA(inner, Var))
		return false;
	v = (const Var *) inner;
	if (v->varno != p->lc_rel->relid || v->varlevelsup != 0 ||
		v->varattno < 1 || v->varattno > p->lc_ncols)
		return false;
	if (p->lc_col_val[v->varattno - 1] < 0)
		return false;
	*val_idx_out = p->lc_col_val[v->varattno - 1];
	return true;
}

static bool
compile_lc_pred(ScopePlan *p, const Node *pred, bool is_where, int *flt_idx_out)
{
	const Node *n = sift_strip_relabel(unconstify(Node *, pred));
	ScopeListCubeFilter flt = {0};

	if (n == NULL || p->spec.lc_nfilters >= SCOPE_MAX_LC_FILTERS)
		return false;
	if (IsA(n, NullTest))
	{
		const NullTest *nt = (const NullTest *) n;
		int			sidx;

		if (nt->argisrow || !lc_var_str_idx(p, (const Node *) nt->arg, &sidx))
			return false;
		flt.str_idx = (uint8) sidx;
		flt.op = nt->nulltesttype == IS_NULL ? SLC_FLT_IS_NULL : SLC_FLT_IS_NOT_NULL;
		flt.is_where = is_where ? 1 : 0;
		flt.val_idx = -1;
	}
	else if (IsA(n, OpExpr))
	{
		const OpExpr *op = (const OpExpr *) n;
		const Node *lhs;
		const Node *rhs;
		const Const *c = NULL;
		int			sidx = -1;
		Oid			opcode;

		if (list_length(op->args) != 2)
			return false;
		if (OidIsValid(op->inputcollid) && !get_collation_isdeterministic(op->inputcollid))
			return false;
		opcode = get_opcode(op->opno);
		if (opcode != F_TEXTEQ && opcode != F_TEXTNE)
			return false;
		lhs = sift_strip_relabel(linitial(op->args));
		rhs = sift_strip_relabel(lsecond(op->args));
		if (lc_var_str_idx(p, lhs, &sidx) && IsA(rhs, Const))
			c = (const Const *) rhs;
		else if (lc_var_str_idx(p, rhs, &sidx) && IsA(lhs, Const))
			c = (const Const *) lhs;
		else
			return false;
		if (c->constisnull || c->consttype != TEXTOID)
			return false;
		flt.str_idx = (uint8) sidx;
		flt.op = opcode == F_TEXTEQ ? SLC_FLT_EQ : SLC_FLT_NE;
		flt.is_where = is_where ? 1 : 0;
		flt.val_idx = (int16) list_length(p->spec.lc_filter_vals);
		p->spec.lc_filter_vals = lappend(p->spec.lc_filter_vals, makeString(TextDatumGetCString(c->constvalue)));
	}
	else
		return false;

	*flt_idx_out = p->spec.lc_nfilters;
	p->spec.lc_filters[p->spec.lc_nfilters++] = flt;
	return true;
}

bool
sift_agg_scope_list_cube_prepare(ScopePlan *p)
{
	int			col = 0;
	List	   *path = NIL;
	const RangeTblFunction *rtf = NULL;
	SiftStoreSchema sch;
	const SiftColSchema *cs;
	char	   *want_path;
	int			matched = -1;
	const SiftScopeLayoutListCube *lc;
	size_t		plen;
	ListCell   *nc;
	ListCell   *tc;
	int			att = 0;

	if (p->lc_rel == NULL || p->layout.nlist_cubes == 0)
		return false;
	if (!lc_rel_fn_path(p->root, p->lc_rel, p, &col, &path, &rtf))
		return false;
	cs = lc_col_schema(p, &sch);
	if (cs == NULL || (want_path = lc_expected_path(cs, col, path)) == NULL)
		return false;

	for (uint8 g = 0; g < p->layout.nlist_cubes; g++)
	{
		const SiftScopeLayoutListCube *cand = &p->layout.list_cubes[g];

		if (!cand->complete || cand->parent_leaf >= cs->ncols)
			continue;
		if (cs->cols[cand->parent_leaf].path != NULL &&
			strcmp(cs->cols[cand->parent_leaf].path, want_path) == 0)
		{
			matched = (int) g;
			break;
		}
	}
	if (matched < 0)
		return false;

	lc = &p->layout.list_cubes[matched];
	plen = strlen(want_path);
	p->lc_ncols = list_length(rtf->funccolnames);
	if (p->lc_ncols <= 0 || p->lc_ncols > SCOPE_MAX_LC_COLS)
		return false;
	for (int i = 0; i < p->lc_ncols; i++)
	{
		p->lc_col_str[i] = -1;
		p->lc_col_val[i] = -1;
	}

	forboth(nc, rtf->funccolnames, tc, rtf->funccoltypes)
	{
		const char *cname = strVal(lfirst_node(String, nc));
		const Oid	ctype = lfirst_oid(tc);

		for (uint8 s = 0; s < lc->nstr; s++)
		{
			const SiftColDef *d = &cs->cols[lc->str_leaf[s]];

			if (ctype == TEXTOID && d->path != NULL &&
				strncmp(d->path, want_path, plen) == 0 && d->path[plen] == '.' &&
				strcmp(d->path + plen + 1, cname) == 0)
			{
				p->lc_col_str[att] = (int8) s;
				break;
			}
		}
		if (p->lc_col_str[att] < 0 && is_num_oid(ctype))
		{
			for (uint8 v = 0; v < lc->nval; v++)
			{
				const SiftColDef *d = &cs->cols[lc->val_leaf[v]];

				if (d->path != NULL &&
					strncmp(d->path, want_path, plen) == 0 && d->path[plen] == '.' &&
					strcmp(d->path + plen + 1, cname) == 0)
				{
					p->lc_col_val[att] = (int8) v;
					break;
				}
			}
		}
		att++;
	}

	foreach_node(RestrictInfo, ri, p->lc_rel->baserestrictinfo)
	{
		int			fidx;

		if (ri->pseudoconstant || !compile_lc_pred(p, (const Node *) ri->clause, true, &fidx))
			return false;
	}

	p->spec.list_cube = true;
	p->spec.lc_group_idx = (uint8) matched;
	return true;
}

bool
sift_agg_scope_list_cube_group(ScopePlan *p, Node *g, int *slot_out)
{
	int			sidx;

	if (!p->spec.list_cube || !lc_var_str_idx(p, g, &sidx))
		return false;
	for (uint8 i = 0; i < p->spec.lc_ngroup_strs; i++)
		if (p->spec.lc_group_str[i] == (uint8) sidx)
		{
			*slot_out = (int) i;
			return true;
		}
	if (p->spec.lc_ngroup_strs >= SIFT_SCOPE_LAYOUT_LC_STR)
		return false;
	*slot_out = (int) p->spec.lc_ngroup_strs;
	p->spec.lc_group_str[p->spec.lc_ngroup_strs++] = (uint8) sidx;
	return true;
}

int
sift_agg_scope_list_cube_out_col(ScopePlan *p, const Node *n)
{
	int			sidx;

	if (!p->spec.list_cube || !lc_var_str_idx(p, n, &sidx))
		return -1;
	for (uint8 i = 0; i < p->spec.lc_ngroup_strs; i++)
		if (p->spec.lc_group_str[i] == (uint8) sidx)
			return (int) i;
	for (uint8 f = 0; f < p->spec.lc_nfilters; f++)
		if (p->spec.lc_filters[f].is_where && p->spec.lc_filters[f].op == SLC_FLT_EQ &&
			p->spec.lc_filters[f].str_idx == (uint8) sidx &&
			p->spec.lc_ngroup_strs < SIFT_SCOPE_LAYOUT_LC_STR)
		{
			int			slot = (int) p->spec.lc_ngroup_strs;

			p->spec.lc_group_str[p->spec.lc_ngroup_strs++] = (uint8) sidx;
			return slot;
		}
	return -1;
}

bool
sift_agg_scope_list_cube_agg(ScopePlan *p, Aggref *written, Aggref *a, SiftAggCall *g)
{
	Aggref		plain = *a;
	SiftAggKind kind;
	int			fclause = 0;

	if (!p->spec.list_cube || a->aggdistinct != NIL || a->aggorder != NIL)
		return false;
	if (a->aggfilter != NULL)
	{
		int			fidx;

		if (!compile_lc_pred(p, (const Node *) a->aggfilter, false, &fidx))
			return false;
		fclause = 1 + fidx;
	}
	if (a->aggstar)
	{
		*g = (SiftAggCall) {
			.kind = SAGG_COUNT_STAR,
			.arg = {.attno = -1,.typid = INT8OID},
			.restype = written->aggtype,
			.fclause = fclause
		};
		return true;
	}
	plain.aggfilter = NULL;
	if (list_length(a->args) != 1 || !sift_agg_agg_kind(&plain, &kind))
		return false;
	if (kind != SAGG_COUNT && kind != SAGG_SUM && kind != SAGG_AVG && kind != SAGG_MIN && kind != SAGG_MAX)
		return false;
	{
		const Expr *arg = ((TargetEntry *) linitial(a->args))->expr;
		int			idx;

		if (kind == SAGG_COUNT && lc_var_str_idx(p, (const Node *) arg, &idx))
		{
			*g = (SiftAggCall) {
				.kind = SAGG_COUNT,
				.arg = {.attno = 100 + idx,.typid = TEXTOID},
				.restype = written->aggtype,
				.fclause = fclause
			};
			return true;
		}
		if (lc_var_val_idx(p, (const Node *) arg, &idx))
		{
			*g = (SiftAggCall) {
				.kind = kind,
				.arg = {.attno = idx,.typid = exprType((Node *) arg)},
				.restype = written->aggtype,
				.fclause = fclause
			};
			return true;
		}
	}
	return false;
}

bool
sift_agg_scope_list_cube_finalize(ScopePlan *p)
{
	if (!p->spec.list_cube)
		return true;
	if (p->spec.has_dim_usage || p->spec.by_member || p->has_distinct_agg ||
		p->spec.nlookups > 0 || p->spec.nbin_bands > 0 || p->spec.nperiods > 0 ||
		p->spec.nkey_rel_groups > 0 || p->spec.month_shifted || p->spec.map_each)
		return false;
	if (!sift_agg_scope_windows_whole_units(p))
		return false;
	return true;
}
