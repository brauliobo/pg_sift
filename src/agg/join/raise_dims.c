/*
 * agg/join/raise_dims.c - dimension qualification/eclass safety checks and always-read first path proof.
 */
#include "postgres.h"

#include "access/nbtree.h"
#include "access/transam.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_opfamily.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/paths.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"

#include "agg/call_raises.h"
#include "nodes/makefuncs.h"
#include "optimizer/restrictinfo.h"
#include "agg/join/pairs.h"
#include "agg/plan/join.h"
#include "agg/safety.h"
#include "agg/star/star.h"

/* the VALUES lists or functions a relation scans, or its scan of a CTE; NULL for another kind */
static Node *
scanned_exprs(RangeTblEntry *rte)
{
	switch (rte->rtekind)
	{
		case RTE_VALUES: return (Node *) rte->values_lists;
		case RTE_FUNCTION: return (Node *) rte->functions;
		case RTE_CTE: return (Node *) rte;
		default: return NULL;
	}
}

/* the conditions PostgreSQL tests within the dimension rels: those of their rows and joins, pseudo-constants too, which a join of the nullable side runs only for the rows it reads */
static List *
dim_clauses(const List *rinfos, Relids rels, List *clauses)
{
	foreach_node(RestrictInfo, ri, rinfos)
		if (bms_is_subset(ri->clause_relids, rels) && (!ri->pseudoconstant || bms_is_subset(ri->required_relids, rels)))
			clauses = lappend(clauses, ri->clause);
	return clauses;
}

/*
 * what PostgreSQL computes for the rows of a relation of the dimension rels: its conditions and those of its joins to the others of rels, the document of a JSON_TABLE or XMLTABLE, and
 * the whole sub-select (as planned, or the UNION ALL of an append relation, whose branches are its children), VALUES lists, functions or CTE it scans
 */
bool
sift_agg_join_rel_raises(PlannerInfo *root, const RelOptInfo *rel, Relids rels)
{
	RangeTblEntry *rte = root->simple_rte_array[rel->relid];

	return agg_rte_raises_itself(rte) ||
		agg_planned_dim_may_raise(root, (Node *) list_make2(dim_clauses(rel->joininfo, rels, dim_clauses(rel->baserestrictinfo, rels, NIL)), scanned_exprs(rte))) ||
		(rte->rtekind == RTE_SUBQUERY && (rel->subroot != NULL ? agg_planned_query_may_raise(rel->subroot) : agg_planned_dim_may_raise(root, (Node *) rte->subquery)));
}

/*
 * PostgreSQL derives an equality of two members of a class within rels, or of one and a constant, from the btree families of the class: a pair of types a family compares by a
 * function of a user's, or a type a user's comparison compares, may raise
 */
static bool
derived_raises(const EquivalenceClass *ec, const List *members, int inside)
{
	if (inside < 2 && (inside == 0 || !ec->ec_has_const)) return false;
	foreach_oid(opf, ec->ec_opfamilies)
		foreach_node(EquivalenceMember, a, members)
			foreach_node(EquivalenceMember, b, members)
				if (agg_btree_pair_user_proc(opf, a->em_datatype, b->em_datatype)) return true;
	foreach_node(EquivalenceMember, em, members)
		if (agg_type_user_compared(em->em_datatype)) return true;
	return false;
}

/*
 * the members within rels of the equivalence classes conditions were merged into (not those of an order or a grouping alone), which PostgreSQL computes for the rows of rels, the
 * conditions merged, and the equalities it derives between them (derived_raises)
 */
bool
sift_agg_join_eclasses_raise(PlannerInfo *root, Relids rels)
{
	List	   *clauses = NIL;
	bool		raises = false;

	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		List	   *members = ec->ec_sources != NIL ? sift_ec_parent_members(ec) : NIL;
		int			inside = 0;

		foreach_node(EquivalenceMember, em, members)
			if (!bms_is_empty(em->em_relids) && bms_is_subset(em->em_relids, rels))
				clauses = lappend(clauses, em->em_expr), inside++;
		clauses = dim_clauses(ec->ec_sources, rels, clauses);
		raises |= derived_raises(ec, members, inside);
	}
	return raises || agg_planned_dim_may_raise(root, (Node *) clauses);
}

bool
sift_agg_join_dim_quals_raise(PlannerInfo *root, Relids rels)
{
	int			r = -1;

	if (sift_agg_join_eclasses_raise(root, rels)) return true;
	while ((r = bms_next_member(rels, r)) >= 0)
		if (root->simple_rel_array[r] != NULL && sift_agg_join_rel_raises(root, root->simple_rel_array[r], rels))
			return true;
	return false;
}

/* True iff PG path p unconditionally executes dim_rels strictly first and to completion before any other relation or expression can raise or stop early. */
bool
sift_agg_join_path_always_read_first(PlannerInfo *root, Path *p, Relids dim_rels, bool need_block)
{
	Path	   *in;

	if (p == NULL || p->param_info != NULL || sift_agg_join_is_sip_path(p))
		return false;
	if ((in = sift_agg_join_whole_input(p)) != NULL)
		return sift_agg_join_path_always_read_first(root, in, dim_rels, sift_agg_join_whole_input_block(root, p, need_block));
	if (sift_agg_join_scan_path(p))
		return bms_equal(sift_agg_join_rels_of(p), dim_rels) && (!need_block || sift_agg_join_subquery_blocking(root, p));
	if (IsA(p, NestPath))
		return sift_agg_join_path_always_read_first(root, ((const JoinPath *) p)->outerjoinpath, dim_rels,
													need_block || sift_agg_join_path_raises(root, ((const JoinPath *) p)->innerjoinpath, ((const JoinPath *) p)->joinrestrictinfo));
	if (IsA(p, HashPath))
	{
		const HashPath *hp = (const HashPath *) p;

		if (!sift_agg_join_hash_outer_first(hp))
			return sift_agg_join_path_always_read_first(root, hp->jpath.innerjoinpath, dim_rels, false);
		return sift_agg_join_path_always_read_first(root, hp->jpath.outerjoinpath, dim_rels,
													!sift_agg_join_keeps_side(hp->jpath.jointype, true) || need_block ||
													sift_agg_join_path_raises(root, hp->jpath.innerjoinpath, hp->jpath.joinrestrictinfo));
	}
	if (IsA(p, MergePath) && sift_agg_join_merge_sorts_outer((const MergePath *) p))
		return sift_agg_join_path_always_read_first(root, ((const JoinPath *) p)->outerjoinpath, dim_rels, false);
	return false;
}

bool
sift_agg_join_dim_always_read(PlannerInfo *root, RelOptInfo *out, Relids dim_rels)
{
	List	   *paths = sift_agg_join_own_paths(root, out);
	const bool	need_block = sift_agg_join_need_block(root);

	if (paths == NIL || bms_membership(dim_rels) != BMS_SINGLETON)
		return false;
	foreach_ptr(Path, p, paths)
		if (!sift_agg_join_path_always_read_first(root, p, dim_rels, need_block))
			return false;
	return true;
}

Node *
sift_agg_join_fact_probe_quals(const PlannerInfo *root, const SiftAggJoinShape *sh)
{
	List	   *quals = root->parse->jointree != NULL && root->parse->jointree->quals != NULL
		? list_copy(make_ands_implicit((Expr *) root->parse->jointree->quals)) : NIL;

	if (sh->fact->baserestrictinfo != NIL)
		quals = list_concat(quals, extract_actual_clauses(sh->fact->baserestrictinfo, false));
	return quals != NIL ? (Node *) make_ands_explicit(quals) : NULL;
}

bool
sift_agg_join_dim_raises(PlannerInfo *root, const SiftAggJoinDim *d, Node *pquals)
{
	bool		raises = agg_rinfos_may_raise(d->on) && agg_planned_rinfos_may_raise(root, d->on);

	for (int k = 0; k < d->nkeys; k++)
		raises |= agg_planned_expr_may_raise_after(root, unconstify(Node *, d->probe[k]), pquals);
	return raises;
}

/* when PG's paths are hidden behind CustomPaths, fail closed for MemoizePath->param_exprs only if a non-SubPlan join/EC/lateral param expr may raise */
static bool
rinfos_memoize_may_raise(PlannerInfo *root, const List *rinfos)
{
	bool		raises = false;
	foreach_node(RestrictInfo, ri, rinfos)
		raises |= !ri->pseudoconstant && !IsA(ri->clause, SubPlan) && agg_planned_qual_may_raise(root, (Node *) ri->clause);
	return raises;
}

bool
sift_agg_join_memoize_params_may_raise(PlannerInfo *root, const SiftAggJoinShape *sh)
{
	bool		raises = rinfos_memoize_may_raise(root, sh->resid) || rinfos_memoize_may_raise(root, sh->fact->joininfo) ||
		sift_agg_join_eclasses_raise(root, root->all_baserels) || (sh->series != NULL && agg_planned_expr_may_raise(root, (Node *) sh->series->args));
	if (!raises && sh->series == NULL && sh->elem != NULL && !(raises = rinfos_memoize_may_raise(root, sh->elem->joininfo)) &&
		root->simple_rte_array[sh->elem->relid] != NULL)
		foreach_node(RangeTblFunction, rtf, root->simple_rte_array[sh->elem->relid]->functions)
			raises |= !raises && agg_planned_expr_may_raise(root, IsA(rtf->funcexpr, FuncExpr) ? (Node *) ((const FuncExpr *) rtf->funcexpr)->args : rtf->funcexpr);
	Node	   *pquals = sift_agg_join_fact_probe_quals(root, sh);
	for (int d = 0; !raises && d < sh->nd; d++)
		for (int k = (raises = rinfos_memoize_may_raise(root, sh->dim[d].on) || (sh->dim[d].rel != NULL && rinfos_memoize_may_raise(root, sh->dim[d].rel->joininfo))) ? sh->dim[d].nkeys : 0;
			 k < sh->dim[d].nkeys && !raises; k++)
			raises = agg_planned_expr_may_raise_after(root, unconstify(Node *, sh->dim[d].probe[k]), pquals);
	return raises;
}
