/*
 * agg/scope/lookup.c - planner recognition, compilation, costing, and child
 * projection building for deferred unique lookup joins over retained scope keys.
 */
/* check-memory: allow-allocs planner-context allocations bounded by query relations and lookup keys */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_opfamily_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"
#include "utils/typcache.h"

#include "agg/agg.h"
#include "agg/cost/card.h"
#include "agg/safety.h"
#include "agg/scope/ext.h"
#include "agg/scope/lookup.h"
#include "agg/scope/scope.h"

static bool
is_int_or_bool(Oid t)
{
	return t == BOOLOID || t == INT2OID || t == INT4OID || t == INT8OID;
}

static bool
is_text_oid(Oid t)
{
	return t == TEXTOID || t == VARCHAROID;
}

static Relids
base_expr_relids(PlannerInfo *root, Node *n)
{
	Relids		vnos = pull_varnos(root, n);
	Relids		res = bms_intersect(vnos, root->all_baserels);

	bms_free(vnos);
	return res;
}

typedef struct MapValCheck
{
	Index		map_relid;
	bool		bad;
} MapValCheck;

static bool
map_val_var_walk(Node *n, MapValCheck *ctx)
{
	if (n == NULL || ctx->bad)
		return ctx->bad;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varno == ctx->map_relid && v->varlevelsup == 0 && v->varattno != 1)
			return (ctx->bad = true);
		return false;
	}
	return expression_tree_walker(n, map_val_var_walk, ctx);
}

static bool
op_matches_key_types(Oid opno, Oid ltype, Oid rtype, Oid coll, bool *is_text_out)
{
	if (!op_strict(opno) || !agg_coll_det(coll))
		return false;
	if (is_int_or_bool(ltype) && is_int_or_bool(rtype))
	{
		const Oid	fam = (ltype == BOOLOID && rtype == BOOLOID) ? BOOL_BTREE_FAM_OID : INTEGER_BTREE_FAM_OID;

		if (get_op_opfamily_strategy(opno, fam) != BTEqualStrategyNumber)
			return false;
		*is_text_out = false;
		return true;
	}
	if (is_text_oid(ltype) && is_text_oid(rtype))
	{
		if (get_op_opfamily_strategy(opno, TEXT_BTREE_FAM_OID) != BTEqualStrategyNumber)
			return false;
		*is_text_out = true;
		return true;
	}
	return false;
}

static bool
lookup_unique_covered(const RelOptInfo *lrel, const ScopeLookupRel *lr)
{
	foreach_node(IndexOptInfo, ix, lrel->indexlist)
	{
		bool		all_covered = true;

		if (!ix->unique || !ix->immediate || ix->hypothetical || ix->indpred != NIL ||
			ix->nkeycolumns < 1 || ix->nkeycolumns > lr->nkeys)
			continue;
		for (int c = 0; c < ix->nkeycolumns && all_covered; c++)
		{
			bool		found = false;

			if (ix->indexkeys[c] <= 0)
			{
				all_covered = false;
				break;
			}
			for (int j = 0; j < lr->nkeys; j++)
			{
				const ScopeLookupKey *k = &lr->keys[j];
				const bool	op_ok = lr->left
					? (get_op_opfamily_strategy(k->opno, ix->opfamily[c]) == BTEqualStrategyNumber)
					: (k->ec != NULL && list_member_oid(k->ec->ec_opfamilies, ix->opfamily[c]));
				const bool	coll_ok = !OidIsValid(ix->indexcollations[c]) || ix->indexcollations[c] == k->coll;

				if (k->pk_att == ix->indexkeys[c] && op_ok && coll_ok)
				{
					found = true;
					break;
				}
			}
			if (!found)
				all_covered = false;
		}
		if (all_covered)
			return true;
	}
	return false;
}

static bool
add_lookup_key(ScopeLookupRel *lr, const Var *dv, const Var *rhs, const RelOptInfo *map_rel,
			   Oid opno, const EquivalenceClass *ec, Oid coll, bool is_text)
{
	ScopeLookupKey k = {0};

	if (lr->nkeys >= SCOPE_LOOKUP_MAX_KEYS || dv->varattno <= 0 || rhs->varattno <= 0)
		return false;
	for (int i = 0; i < lr->nkeys; i++)
		if (lr->keys[i].pk_att == dv->varattno)
			return false;
	if (map_rel != NULL && rhs->varno == map_rel->relid)
	{
		if (rhs->varattno != 1 || !is_text)
			return false;
		k.kind = SCOPE_LKEY_MAP_KEY;
		k.dim = -1;
	}
	else
	{
		k.kind = is_text ? SCOPE_LKEY_DIM_DICT : SCOPE_LKEY_DIM_INT;
		k.dim = -1;
		k.fk_att = rhs->varattno;
	}
	k.type = dv->vartype;
	k.coll = coll;
	k.pk_att = dv->varattno;
	k.opno = opno;
	k.ec = ec;
	lr->keys[lr->nkeys++] = k;
	return true;
}

static bool
extract_left_key(const ScopePlan *p, const RelOptInfo *lrel, const RelOptInfo *map_rel,
				 const SpecialJoinInfo *left_sj, const RestrictInfo *ri, ScopeLookupRel *lr)
{
	const OpExpr *op = IsA(ri->clause, OpExpr) ? (const OpExpr *) ri->clause : NULL;
	const Node *a0,
			   *a1;
	const Var  *dv,
			   *rv;
	bool		is_text = false;

	if (op == NULL || list_length(op->args) != 2 ||
		bms_is_member(left_sj->ojrelid, ri->required_relids) ||
		contain_volatile_functions((Node *) op))
		return false;
	a0 = sift_agg_strip_relabel(linitial(op->args));
	if (!IsA(a0, Var))
		return false;
	a1 = sift_agg_strip_relabel(lsecond(op->args));
	if (!IsA(a1, Var))
		return false;
	dv = ((const Var *) a1)->varno == lrel->relid ? (const Var *) a1 : (const Var *) a0;
	rv = dv == (const Var *) a0 ? (const Var *) a1 : (const Var *) a0;
	if (dv->varlevelsup != 0 || rv->varlevelsup != 0 ||
		!bms_is_empty(dv->varnullingrels) || !bms_is_empty(rv->varnullingrels) ||
		dv->varno != lrel->relid ||
		(rv->varno != p->fact->relid && (map_rel == NULL || rv->varno != map_rel->relid)))
		return false;
	return op_matches_key_types(op->opno, dv->vartype, rv->vartype, op->inputcollid, &is_text) &&
		add_lookup_key(lr, dv, rv, map_rel, op->opno, NULL, op->inputcollid, is_text);
}

static bool
extract_ec_key(const ScopePlan *p, const RelOptInfo *lrel, const RelOptInfo *map_rel,
			   const EquivalenceClass *ec, ScopeLookupRel *lr)
{
	const Var  *dv = NULL,
			   *rv = NULL;
	bool		is_text = false;

	if (ec->ec_broken || ec->ec_has_volatile || !agg_coll_det(ec->ec_collation))
		return false;
	foreach_node(EquivalenceMember, em, ec->ec_members)
	{
		const Node *bare;
		const Var  *v;

		if (em->em_is_const || em->em_is_child)
			continue;
		bare = sift_agg_strip_relabel((Node *) em->em_expr);
		if (!IsA(bare, Var))
			return false;
		v = (const Var *) bare;
		if (v->varlevelsup != 0)
			return false;
		if (v->varno == lrel->relid && dv == NULL)
			dv = v;
		else if ((v->varno == p->fact->relid || (map_rel != NULL && v->varno == map_rel->relid)) && rv == NULL)
			rv = v;
		else
			return false;
	}
	if (dv == NULL || rv == NULL)
		return false;
	if (is_int_or_bool(dv->vartype) && is_int_or_bool(rv->vartype))
	{
		if (!sift_agg_scope_ec_equality(ec, dv->vartype))
			return false;
	}
	else if (is_text_oid(dv->vartype) && is_text_oid(rv->vartype))
	{
		if (!sift_agg_scope_ec_equality(ec, TEXTOID))
			return false;
		is_text = true;
	}
	else
		return false;
	return add_lookup_key(lr, dv, rv, map_rel, InvalidOid, ec, ec->ec_collation, is_text);
}

static bool
add_lookup_rel(ScopePlan *p, RelOptInfo *lrel, RelOptInfo *map_rel, Relids *lookup_relids)
{
	PlannerInfo *root = p->root;
	const SpecialJoinInfo *left_sj = NULL;
	ScopeLookupRel lr = {.rel = lrel};

	if (lrel == NULL || lrel->reloptkind != RELOPT_BASEREL ||
		lrel->lateral_relids != NULL || lrel->cheapest_total_path == NULL ||
		!sift_agg_plain_table(planner_rt_fetch(lrel->relid, root)) ||
		!agg_rel_security_ok(root, lrel))
		return false;
	foreach_node(RestrictInfo, ri, lrel->baserestrictinfo)
		if (ri->pseudoconstant || !agg_node_alone((Node *) ri->clause) ||
			agg_planned_dim_may_raise(root, (Node *) ri->clause))
			return false;
	foreach_node(PlaceHolderInfo, ph, root->placeholder_list)
		if (bms_is_member(lrel->relid, ph->ph_eval_at) || bms_is_member(lrel->relid, ph->ph_var->phrels))
			return false;
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
	{
		if (bms_is_member(lrel->relid, sj->min_righthand) || bms_is_member(lrel->relid, sj->syn_righthand))
		{
			if (sj->jointype != JOIN_LEFT || bms_num_members(sj->min_righthand) != 1 ||
				!bms_equal(sj->syn_righthand, sj->min_righthand) ||
				!bms_is_member(p->fact->relid, sj->syn_lefthand) || left_sj != NULL)
				return false;
			left_sj = sj;
		}
		else if (bms_is_member(lrel->relid, sj->min_lefthand) || bms_is_member(lrel->relid, sj->syn_lefthand))
			return false;
	}
	if (left_sj != NULL)
	{
		lr.left = true;
		foreach_node(EquivalenceClass, ec, root->eq_classes)
		{
			Relids		ec_base = bms_intersect(ec->ec_relids, root->all_baserels);
			const bool	multi = bms_num_members(ec_base) > 1;

			bms_free(ec_base);
			if (bms_is_member(lrel->relid, ec->ec_relids) && (multi || list_length(ec->ec_members) > 1))
				return false;
		}
		if (lrel->joininfo == NIL)
			return false;
		foreach_node(RestrictInfo, ri, lrel->joininfo)
			if (!extract_left_key(p, lrel, map_rel, left_sj, ri, &lr))
				return false;
	}
	else
	{
		if (lrel->joininfo != NIL)
			return false;
		foreach_node(EquivalenceClass, ec, root->eq_classes)
			if (bms_is_member(lrel->relid, ec->ec_relids) && bms_num_members(ec->ec_relids) > 1 &&
				!extract_ec_key(p, lrel, map_rel, ec, &lr))
				return false;
	}
	if (lr.nkeys == 0 || !lookup_unique_covered(lrel, &lr))
		return false;
	p->lookup_rels[p->nlookup_rels++] = lr;
	*lookup_relids = bms_add_member(*lookup_relids, lrel->relid);
	return true;
}

static bool
lookup_map_isolated(PlannerInfo *root, const RelOptInfo *map_rel, Index fact_relid, Relids all_rels, Relids lookup_relids)
{
	const Index mid = map_rel->relid;
	Relids		allowed = bms_add_member(bms_copy(lookup_relids), fact_relid);
	int			r = -1;

	foreach_node(PlaceHolderInfo, ph, root->placeholder_list)
		if (bms_is_member(mid, ph->ph_eval_at) || bms_is_member(mid, ph->ph_var->phrels))
			return bms_free(allowed), false;
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
	{
		if (bms_is_member(mid, sj->min_righthand) || bms_is_member(mid, sj->syn_righthand))
			return bms_free(allowed), false;
		if (sj->jointype != JOIN_SEMI && sj->jointype != JOIN_LEFT &&
			(bms_is_member(mid, sj->min_lefthand) || bms_is_member(mid, sj->syn_lefthand)))
			return bms_free(allowed), false;
	}
	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		Relids		others;

		if (!bms_is_member(mid, ec->ec_relids))
			continue;
		if (ec->ec_broken || ec->ec_has_volatile)
			return bms_free(allowed), false;
		others = bms_del_member(bms_intersect(ec->ec_relids, root->all_baserels), mid);
		if (!bms_is_subset(others, lookup_relids))
			return bms_free(others), bms_free(allowed), false;
		bms_free(others);
		foreach_node(EquivalenceMember, em, ec->ec_members)
		{
			MapValCheck mv = {.map_relid = mid};

			if (!em->em_is_const && !em->em_is_child && map_val_var_walk((Node *) em->em_expr, &mv))
				return bms_free(allowed), false;
		}
	}
	foreach_node(RestrictInfo, ri, map_rel->joininfo)
	{
		Relids		req = bms_del_member(bms_intersect(ri->required_relids, root->all_baserels), mid);
		MapValCheck mv = {.map_relid = mid};
		const bool	ok = bms_is_subset(req, allowed) && !map_val_var_walk((Node *) ri->clause, &mv);

		bms_free(req);
		if (!ok)
			return bms_free(allowed), false;
	}
	while ((r = bms_next_member(all_rels, r)) >= 0)
	{
		const RelOptInfo *other = root->simple_rel_array[r];

		if (other == NULL || other == map_rel)
			continue;
		foreach_node(RestrictInfo, ri, other->baserestrictinfo)
			if (sift_agg_scope_mentions_rel((Node *) ri->clause, mid))
				return bms_free(allowed), false;
		if (!bms_is_member(r, lookup_relids))
			foreach_node(RestrictInfo, ri, other->joininfo)
				if (sift_agg_scope_mentions_rel((Node *) ri->clause, mid))
				{
					MapValCheck mv = {.map_relid = mid};

					if (!bms_overlap(ri->required_relids, lookup_relids) || map_val_var_walk((Node *) ri->clause, &mv))
						return bms_free(allowed), false;
				}
	}
	bms_free(allowed);
	return true;
}

static bool
fact_joininfo_ok_lookup(PlannerInfo *root, const RelOptInfo *fact, const RelOptInfo *pairs,
						const RelOptInfo *map_rel, Relids lookup_relids)
{
	Relids		allowed = bms_add_member(bms_add_member(bms_copy(lookup_relids), fact->relid), pairs->relid);
	bool		ok = true;

	if (map_rel != NULL)
		allowed = bms_add_member(allowed, map_rel->relid);
	foreach_node(RestrictInfo, ri, fact->joininfo)
	{
		Relids		req = bms_intersect(ri->required_relids, root->all_baserels);

		if (!bms_is_subset(req, allowed))
			ok = false;
		bms_free(req);
		if (!ok)
			break;
	}
	bms_free(allowed);
	return ok;
}

static bool
try_lookup_for_pair(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel,
					RelOptInfo *out, GroupPathExtraData *extra, Relids rels, Index folded,
					RelOptInfo *map_rel, const int *rtis, int nr, int fi, int pi)
{
	RelOptInfo *fact = root->simple_rel_array[rtis[fi]];
	ScopePlan	p = {.scope = scope,.root = root,.fact = fact,
		.pairs = root->simple_rel_array[rtis[pi]],
		.folded = folded,.map_rel = map_rel};
	Relids		lookup_relids = NULL;
	bool		ok = true;

	if (pi == fi || fact == NULL || p.pairs == NULL || p.pairs->joininfo != NIL ||
		!sift_agg_scope_pairs_ok(&p) || !sift_agg_scope_pairs_joined(&p) || p.outer)
		return false;
	p.lookup_rels = palloc0_array(ScopeLookupRel, nr - 2);
	for (int li = 0; li < nr && ok; li++)
		if (li != fi && li != pi)
			ok = add_lookup_rel(&p, root->simple_rel_array[rtis[li]], map_rel, &lookup_relids);
	if (!ok || p.nlookup_rels == 0 ||
		(map_rel != NULL && !lookup_map_isolated(root, map_rel, fact->relid, rels, lookup_relids)) ||
		!fact_joininfo_ok_lookup(root, fact, p.pairs, map_rel, lookup_relids))
		return bms_free(lookup_relids), false;
	bms_free(lookup_relids);
	if (!sift_agg_scope_compile_summary_rel(&p, extra, out))
		return false;
	sift_agg_scope_add_path(list_make1(&p), input_rel, out, extra);
	return true;
}

bool
sift_agg_scope_try_deferred_lookup(const SiftScopeOps *scope, PlannerInfo *root,
								   RelOptInfo *input_rel, RelOptInfo *out, GroupPathExtraData *extra)
{
	Relids		rels = bms_intersect(input_rel->relids, root->all_baserels);
	Index		folded = sift_agg_scope_folded_semi(root, rels);
	RelOptInfo *map_rel = NULL;
	int		   *rtis;
	int			nr = 0,
				r = -1;

	rels = bms_del_member(bms_copy(rels), folded);
	if (bms_num_members(rels) < 3)
		return false;
	rtis = palloc_array(int, bms_num_members(rels));
	while ((r = bms_next_member(rels, r)) >= 0)
	{
		RelOptInfo *rel = root->simple_rel_array[r];

		if (sift_agg_scope_map_rel_fn(root, rel, NULL, true, NULL, NULL))
		{
			if (map_rel != NULL)
				return false;
			map_rel = rel;
		}
		else
			rtis[nr++] = r;
	}
	if (nr < 3 || list_length(root->join_info_list) >= nr)
		return false;
	for (int fi = 0; fi < nr; fi++)
	{
		RelOptInfo *fact = root->simple_rel_array[rtis[fi]];

		if (fact == NULL || !sift_agg_scope_fact_ok(root, fact))
			continue;
		if (map_rel != NULL && !bms_is_member(fact->relid, map_rel->lateral_relids))
			continue;
		for (int pi = 0; pi < nr; pi++)
			if (try_lookup_for_pair(scope, root, input_rel, out, extra, rels, folded, map_rel, rtis, nr, fi, pi))
				return true;
	}
	return false;
}

static int
register_lookup_out_expr(ScopePlan *p, int k, Expr *e, bool is_key)
{
	ScopeLookupJoin *lk = &p->spec.lookups[k];
	int			slot;

	for (int i = 0; i < p->spec.nlookup_groups; i++)
		if (equal(p->spec.lookup_groups[i].expr, e))
			return i;
	if (p->spec.nlookup_groups == p->cap_lookup_groups)
	{
		p->cap_lookup_groups = p->cap_lookup_groups == 0 ? 8 : p->cap_lookup_groups * 2;
		SIFT_REGROW(p->spec.lookup_groups, (Size) p->cap_lookup_groups * sizeof(ScopeLookupGroup));
	}
	lk->out_exprs = lappend(lk->out_exprs, e);
	if (p->lookup_rels[k].left)
		p->lookup_null_exprs = lappend(p->lookup_null_exprs,
									   sift_agg_scope_null_expr(p->root, p->lookup_rels[k].rel->relid, e));
	slot = p->spec.nlookup_groups++;
	if (is_key)
		p->spec.nlookup_key_groups++;
	p->spec.lookup_groups[slot] = (ScopeLookupGroup) {
		.expr = e,
		.type = exprType((Node *) e),
		.coll = exprCollation((Node *) e),
		.lookup = k,
		.attr = list_length(lk->out_exprs) - 1,
		.is_key = is_key
	};
	return slot;
}

static int
find_lookup_for_expr(const ScopePlan *p, Node *n)
{
	Relids		vnos;
	Index		rid;

	if (p->nlookup_rels == 0 || n == NULL || IsA(n, List) || IsA(n, TargetEntry))
		return -1;
	vnos = base_expr_relids(p->root, n);
	if (bms_num_members(vnos) != 1)
		return bms_free(vnos), -1;
	rid = bms_singleton_member(vnos);
	bms_free(vnos);
	for (int k = 0; k < p->nlookup_rels; k++)
		if (p->lookup_rels[k].rel->relid == rid)
			return k;
	return -1;
}

bool
sift_agg_scope_compile_lookup_group(ScopePlan *p, Node *g, int *slot_out)
{
	int			k,
				slot;

	if (p->nlookup_rels == 0 || g == NULL)
		return false;
	for (int i = 0; i < p->spec.nlookup_groups; i++)
		if (equal(p->spec.lookup_groups[i].expr, g))
			return (*slot_out = i), true;
	k = find_lookup_for_expr(p, g);
	if (k < 0 || !agg_node_quiet(g) || !sift_agg_scope_expr_hashable_det(g))
		return false;
	slot = register_lookup_out_expr(p, k, (Expr *) g, true);
	if (slot < 0)
		return false;
	*slot_out = slot;
	return true;
}

int
sift_agg_scope_lookup_out_col(const ScopePlan *p, const Node *n)
{
	for (int i = 0; i < p->spec.nlookup_groups; i++)
		if (equal(n, p->spec.lookup_groups[i].expr))
			return i;
	return -1;
}

typedef struct AddLookupOutCtx
{
	ScopePlan  *p;
	bool		ok;
} AddLookupOutCtx;

static bool
add_lookup_out_walk(Node *n, AddLookupOutCtx *ctx)
{
	int			k;

	if (n == NULL || !ctx->ok || IsA(n, Aggref))
		return false;
	for (int i = 0; i < ctx->p->spec.nlookup_groups; i++)
		if (equal(ctx->p->spec.lookup_groups[i].expr, n))
			return false;
	k = find_lookup_for_expr(ctx->p, n);
	if (k >= 0)
	{
		if (!agg_node_quiet(n) || register_lookup_out_expr(ctx->p, k, (Expr *) n, false) < 0)
			ctx->ok = false;
		return false;
	}
	return expression_tree_walker(n, add_lookup_out_walk, ctx);
}

bool
sift_agg_scope_add_lookup_out_exprs(ScopePlan *p, RelOptInfo *out, GroupPathExtraData *extra)
{
	AddLookupOutCtx ctx = {.p = p,.ok = true};

	if (p->nlookup_rels == 0)
		return true;
	add_lookup_out_walk((Node *) out->reltarget->exprs, &ctx);
	if (extra != NULL && extra->havingQual != NULL)
		add_lookup_out_walk(extra->havingQual, &ctx);
	return ctx.ok;
}

bool
sift_agg_scope_compile_lookups(ScopePlan *p)
{
	if (p->nlookup_rels == 0)
		return true;
	for (int k = 0; k < p->nlookup_rels; k++)
	{
		const ScopeLookupRel *lr = &p->lookup_rels[k];
		ScopeLookupJoin *lk = &p->spec.lookups[k];

		lk->left = lr->left;
		lk->nkeys = lr->nkeys;
		lk->nout = list_length(lk->out_exprs);
		for (int j = 0; j < lr->nkeys; j++)
		{
			lk->keys[j] = lr->keys[j];
			if (lr->keys[j].kind == SCOPE_LKEY_MAP_KEY)
			{
				if (!p->spec.map_each)
					return false;
				lk->keys[j].dim = -1;
			}
			else
			{
				Var			fv = {.xpr.type = T_Var,.varno = p->fact->relid,.varattno = lr->keys[j].fk_att};
				const int	col = sift_agg_scope_index_col(p, &fv);
				const SiftScopeLayoutDimKind dk = lr->keys[j].kind == SCOPE_LKEY_DIM_DICT ? SIFT_SLDIM_DICT : SIFT_SLDIM_INT;
				const int	d = col > 0 ? sift_agg_scope_find_layout_dim(p, col, 0, dk) : -1;

				if (d < 0)
					return false;
				lk->keys[j].dim = d;
				p->spec.dim_mask |= UINT32_C(1) << d;
			}
		}
	}
	p->spec.nlookups = p->nlookup_rels;
	return true;
}

bool
sift_agg_scope_finalize_lookups(ScopePlan *p)
{
	if (p->spec.nlookups == 0)
		return true;
	if (p->leaf != NULL || p->spec.nperiods > 0 || p->spec.by_member || p->has_distinct_agg)
		return false;
	for (int j = 0; j < p->spec.naggs; j++)
		if (p->spec.agg[j].kind == SAGG_COUNT_DISTINCT)
			return false;
	for (int i = 0; i < p->spec.ncols; i++)
		if (p->spec.col[i] == SCOPE_COL_KEYS)
			return false;
	return true;
}

List *
sift_agg_scope_lookup_paths(ScopePlan *p)
{
	List	   *paths = NIL;

	for (int k = 0; k < p->nlookup_rels; k++)
	{
		const ScopeLookupRel *lr = &p->lookup_rels[k];
		RelOptInfo *lrel = lr->rel;
		PathTarget *pt = create_empty_pathtarget();
		Path	   *proj;

		for (int j = 0; j < lr->nkeys; j++)
		{
			Var		   *v = makeVar(lrel->relid, lr->keys[j].pk_att, lr->keys[j].type, -1, lr->keys[j].coll, 0);

			add_column_to_pathtarget(pt, (Expr *) v, 0);
		}
		foreach_ptr(Expr, oe, p->spec.lookups[k].out_exprs)
			add_column_to_pathtarget(pt, (Expr *) sift_agg_scope_strip_nullingrels((Node *) oe), 0);
		set_pathtarget_cost_width(p->root, pt);
		proj = (Path *) create_projection_path(p->root, lrel, lrel->cheapest_total_path, pt);
		paths = lappend(paths, proj);
	}
	return paths;
}

Cost
sift_agg_scope_lookup_cost(const ScopePlan *p, double out_rows)
{
	Cost		total = 0.0;

	for (int k = 0; k < p->nlookup_rels; k++)
	{
		const RelOptInfo *lrel = p->lookup_rels[k].rel;

		total += sift_agg_dim_cost(p->root, lrel->cheapest_total_path, p->fact);
		total += (lrel->rows + out_rows) * cpu_operator_cost * (double) Max(p->lookup_rels[k].nkeys, 1);
	}
	return total;
}

bool
sift_agg_scope_lookup_group_rows(const ScopePlan *p, Node *expr, double *dim)
{
	for (int i = 0; i < p->spec.nlookup_groups; i++)
		if (p->spec.lookup_groups[i].is_key && equal(expr, p->spec.lookup_groups[i].expr))
		{
			const RelOptInfo *lrel = p->lookup_rels[p->spec.lookup_groups[i].lookup].rel;

			*dim = Min(*dim * estimate_num_groups(p->root, list_make1(expr), lrel->rows, NULL, NULL), 4096.0);
			return true;
		}
	return false;
}
