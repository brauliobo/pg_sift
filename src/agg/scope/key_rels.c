/*
 * agg/scope/key_rels.c - the relations a statement joins to the scope key and to nothing else: `facts f JOIN pairs s ON s.member = f.fk JOIN keys k ON k.id = s.key [JOIN more m ON m.id = k.ref]`.
 * Each relation of the key side is joined by an equality on a unique column of its own, the first on the scope key: the join keeps a pair at most once, and only when its key is a key of the key
 * side. The summary is read for those keys, which the node takes from its child (the key side as PostgreSQL planned it) before it reads the cubes; the keys the statement names besides are
 * intersected with them. A key side that the output, the grouping or a condition of another relation names, or that an outer join or a constant shared with another relation binds, runs the join.
 */
/* check-memory: allow-allocs planner-context lists of one statement */
#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"

#include "agg/plan/ast.h"
#include "agg/safety.h"
#include "agg/scope/ext.h"
#include "agg/scope/scope.h"
#include "core/compat.h"

/* a = b of an equivalence class ec with no other member; b is NULL when a equals the column of the pairs, pairs_col */
typedef struct KeyEdge
{
	const Var  *a;
	const Var  *b;
	const EquivalenceClass *ec;
} KeyEdge;

typedef struct KeySide
{
	Relids		rels;
	int			nrels;
	int			nedges;
	KeyEdge		*edge;
	const Var  *pairs_col;
	const Var  *root;			/* the column of the key side equal to pairs_col */
	const EquivalenceClass *root_ec;
} KeySide;

static bool
is_int(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID;
}

static bool
side_rel_ok(PlannerInfo *root, RelOptInfo *rel)
{
	if (rel == NULL || !sift_agg_scope_plain_relation(root, rel) || rel->cheapest_total_path == NULL || !agg_rel_security_ok(root, rel))
		return false;
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		if (contain_volatile_functions((Node *) ri->clause) || contain_subplans((Node *) ri->clause))
			return false;
	return true;
}

/* An equivalence class that names the key side: a condition of one of its relations, or an edge of two plain columns, the other one of the key side or the pairs */
static bool
add_edge(PlannerInfo *root, KeySide *k, const EquivalenceClass *ec, Index pairs)
{
	List	   *members = sift_ec_parent_members(ec);
	Relids		rels = NULL;
	const Var  *v[2] = {NULL, NULL};
	int			n = 0;

	foreach_node(EquivalenceMember, em, members)
		rels = bms_union(rels, pull_varnos(root, (Node *) em->em_expr));
	if (!bms_overlap(rels, k->rels))
		return true;
	if (ec->ec_has_volatile)
		return false;
	if (ec->ec_has_const)
		return bms_membership(rels) == BMS_SINGLETON;
	if (list_length(members) == 1)
		return bms_is_subset(rels, k->rels);
	if (list_length(members) != 2 || k->nedges == k->nrels)
		return false;
	foreach_node(EquivalenceMember, em, members)
	{
		if (n >= lengthof(v))
			return false;
		if ((v[n++] = sift_agg_plain_var((const Node *) em->em_expr)) == NULL || !bms_is_empty(v[n - 1]->varnullingrels))
			return false;
	}
	if (!sift_agg_scope_ec_equality(ec, v[0]->vartype))
		return false;
	if (v[1]->varno == pairs)
		k->edge[k->nedges++] = (KeyEdge) {.a = v[0],.ec = ec};
	else if (v[0]->varno == pairs)
		k->edge[k->nedges++] = (KeyEdge) {.a = v[1],.ec = ec};
	else
		k->edge[k->nedges++] = (KeyEdge) {.a = v[0],.b = v[1],.ec = ec};
	if (k->edge[k->nedges - 1].b == NULL)
	{
		if (k->pairs_col != NULL)
			return false;
		k->pairs_col = v[0]->varno == pairs ? v[0] : v[1];
		k->root = k->edge[k->nedges - 1].a;
		k->root_ec = ec;
	}
	return bms_is_member(k->edge[k->nedges - 1].a->varno, k->rels) && (k->edge[k->nedges - 1].b == NULL || bms_is_member(k->edge[k->nedges - 1].b->varno, k->rels));
}

/* From the relation of the column equal to the key, every other relation joins one already reached on a unique column of its own: a tree, each edge used once */
static bool
side_is_tree(PlannerInfo *root, KeySide *k)
{
	Relids		reached;
	bool	   *used;
	bool		grew = true;

	if (k->nedges != k->nrels || k->root == NULL || root->simple_rel_array[k->root->varno] == NULL
		|| !sift_agg_scope_unique_col(root->simple_rel_array[k->root->varno], k->root->varattno, k->root_ec))
		return false;
	reached = bms_make_singleton(k->root->varno);
	used = palloc_array(bool, k->nedges);
	for (int e = 0; e < k->nedges; e++)
		used[e] = k->edge[e].b == NULL;
	while (grew)
	{
		grew = false;
		for (int e = 0; e < k->nedges; e++)
		{
			const bool	has_a = !used[e] && bms_is_member(k->edge[e].a->varno, reached);
			const bool	has_b = !used[e] && bms_is_member(k->edge[e].b->varno, reached);
			const Var  *child = has_a ? k->edge[e].b : k->edge[e].a;

			if (has_a == has_b)
			{
				if (has_a)
					return false;
				continue;
			}
			if (root->simple_rel_array[child->varno] == NULL
				|| !sift_agg_scope_unique_col(root->simple_rel_array[child->varno], child->varattno, k->edge[e].ec))
				return false;
			reached = bms_add_member(reached, child->varno);
			used[e] = grew = true;
		}
	}
	for (int e = 0; e < k->nedges; e++)
		if (!used[e])
			return false;
	return bms_equal(reached, k->rels);
}

typedef struct KeySideOutCtx
{
	PlannerInfo *root;
	Relids		rels;
	List	   *grp_exprs;
	bool		bad;
} KeySideOutCtx;

static bool
key_side_out_walk(Node *n, KeySideOutCtx *ctx)
{
	Relids		vnos;

	if (n == NULL || ctx->bad)
		return ctx->bad;
	if (IsA(n, Aggref))
	{
		const Aggref *a = (const Aggref *) n;

		if (bms_overlap(ctx->rels, pull_varnos(NULL, (Node *) a->args)) ||
			bms_overlap(ctx->rels, pull_varnos(NULL, (Node *) a->aggorder)) ||
			bms_overlap(ctx->rels, pull_varnos(NULL, (Node *) a->aggdistinct)) ||
			(a->aggfilter != NULL && bms_overlap(ctx->rels, pull_varnos(NULL, (Node *) a->aggfilter))))
		{
			ctx->bad = true;
			return true;
		}
		return false;
	}
	vnos = pull_varnos(ctx->root, n);
	if (bms_overlap(vnos, ctx->rels) && bms_is_subset(vnos, ctx->rels) && !IsA(n, List) && !IsA(n, TargetEntry))
	{
		const bool	in_grp = list_member(ctx->grp_exprs, n);

		bms_free(vnos);
		if (!in_grp || !agg_node_quiet(n))
		{
			ctx->bad = true;
			return true;
		}
		return false;
	}
	bms_free(vnos);
	if (IsA(n, Var) && bms_is_member(((const Var *) n)->varno, ctx->rels))
	{
		ctx->bad = true;
		return true;
	}
	return expression_tree_walker(n, key_side_out_walk, ctx);
}

/* The output, grouping and HAVING of the statement read either no column of the key side, or safe hashable deterministic GROUP BY expressions of it */
static bool
side_outputs_ok(PlannerInfo *root, const KeySide *k, ScopePlan *p, RelOptInfo *out, GroupPathExtraData *extra)
{
	KeySideOutCtx ctx = {.root = root,.rels = k->rels};

	foreach_node(SortGroupClause, sgc, root->processed_groupClause)
	{
		Node	   *g = get_sortgroupclause_expr(sgc, root->parse->targetList);
		Relids		vnos = pull_varnos(root, g);

		if (!bms_overlap(vnos, k->rels))
		{
			bms_free(vnos);
			continue;
		}
		if (!bms_is_subset(vnos, k->rels) ||
			!agg_node_quiet(g) || !sift_agg_scope_expr_hashable_det(g))
		{
			bms_free(vnos);
			return false;
		}
		bms_free(vnos);
		if (!list_member(ctx.grp_exprs, g))
			ctx.grp_exprs = lappend(ctx.grp_exprs, g);
	}
	key_side_out_walk((Node *) out->reltarget->exprs, &ctx);
	if (extra->havingQual != NULL)
		key_side_out_walk(extra->havingQual, &ctx);
	foreach_ptr(Node, g, ctx.grp_exprs)
		key_side_out_walk(g, &ctx);
	if (ctx.bad)
		return false;
	p->key_rel_group_exprs = ctx.grp_exprs;
	return true;
}

static bool
side_of(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *pairs, Relids rels, RelOptInfo *out, GroupPathExtraData *extra, ScopePlan *p, KeySide *k)
{
	int			r = -1;

	*k = (KeySide) {.rels = bms_del_member(bms_del_member(bms_copy(rels), fact->relid), pairs->relid)};
	while ((r = bms_next_member(k->rels, r)) >= 0)
		if (root->simple_rel_array[r] == NULL || !side_rel_ok(root, root->simple_rel_array[r]))
			return false;
	k->nrels = bms_num_members(k->rels);
	k->edge = palloc_array(KeyEdge, k->nrels);
	foreach_node(EquivalenceClass, ec, root->eq_classes)
		if (!add_edge(root, k, ec, pairs->relid))
			return false;
	return side_is_tree(root, k) && side_outputs_ok(root, k, p, out, extra);
}

/* The keys of the key side: its column equal to the scope key (plus any key-side group expressions), read from the join of its relations */
static Path *
key_path(PlannerInfo *root, const KeySide *k, const ScopePlan *p)
{
	RelOptInfo *rel = root->simple_rel_array[k->root->varno];
	PathTarget *pt = create_empty_pathtarget();

	if (bms_membership(k->rels) != BMS_SINGLETON)
		rel = find_join_rel(root, k->rels);
	if (rel == NULL || rel->cheapest_total_path == NULL)
		return NULL;
	add_column_to_pathtarget(pt, (Expr *) makeVar(k->root->varno, k->root->varattno, k->root->vartype, k->root->vartypmod, k->root->varcollid, 0), 0);
	foreach_ptr(Expr, g, p->key_rel_group_exprs)
		add_column_to_pathtarget(pt, copyObject(g), 0);
	set_pathtarget_cost_width(root, pt);
	return (Path *) create_projection_path(root, rel, rel->cheapest_total_path, pt);
}

/* The scope the summary answers binds the key the side equals, of a type its values are keys of; the keys it names are one at most, or a list the side narrows */
static bool
side_keys_scope(ScopePlan *p, const KeySide *k)
{
	const Oid	t = k->root->vartype;

	if (sift_agg_scope_pairs_attno(p, k->pairs_col) != p->leg.key || (t != p->spec.key_type && !(is_int(t) && is_int(p->spec.key_type))) || p->semi || p->once)
		return false;
	p->spec.key_rel = true;
	return (!p->spec.by_month || p->spec.by_key || p->spec.nkey_rel_groups > 0 || !sift_agg_scope_keys_listed(&p->spec)) && sift_agg_scope_key_count_ok(p, 1);
}

bool
sift_agg_scope_try_key_rels(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, GroupPathExtraData *extra)
{
	Relids		rels = bms_intersect(input_rel->relids, root->all_baserels);
	int			f = -1;

	if (root->join_info_list != NIL || bms_num_members(rels) < 3)
		return false;
	while ((f = bms_next_member(rels, f)) >= 0)
	{
		RelOptInfo *fact = root->simple_rel_array[f];
		int			s = -1;

		if (fact == NULL || !sift_agg_scope_fact_ok(root, fact) || fact->joininfo != NIL)
			continue;
		while ((s = bms_next_member(rels, s)) >= 0)
		{
			ScopePlan	p = {.scope = scope,.root = root,.fact = fact,.pairs = root->simple_rel_array[s]};
			KeySide		k;

			if (s == f || p.pairs == NULL || p.pairs->joininfo != NIL || !sift_agg_scope_pairs_ok(&p) || !sift_agg_scope_pairs_joined(&p) ||
				!side_of(root, fact, p.pairs, rels, out, extra, &p, &k) || (p.key_path = key_path(root, &k, &p)) == NULL)
				continue;
			if (sift_agg_scope_compile_summary_rel(&p, extra, out) && side_keys_scope(&p, &k))
			{
				sift_agg_scope_add_path(list_make1(&p), input_rel, out, extra);
				return true;
			}
		}
	}
	return false;
}
