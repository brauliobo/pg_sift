/*
 * agg/scope/shape.c - why a join of more than two relations that holds a scope relation of an index of a table it aggregates reads no scope summary (sift.explain_why, arm scope): the
 * planner of the scope takes the facts and the pairs alone, joined once. A join that reads a table of keys besides is named by what keeps that table from being an array of keys the
 * scan evaluates once when it starts (agg/scope/rewrite.c), before the shape of the join.
 */
#include "postgres.h"

#include "access/genam.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_inherits.h"
#include "nodes/nodeFuncs.h"
#include "nodes/pathnodes.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "parser/parsetree.h"

#include "agg/explain.h"
#include "agg/safety.h"
#include "agg/scope/scope.h"
#include "core/catalog.h"

const char *const sift_agg_scope_why_subselect =
	"a sub-select reads the scope relation and is no select of it alone: the relation, a view or a sub-select that projects its columns, and the union of the two paths of a scope, are read "
	"from the units";

/* The paths of the scopes of the sift_col indexes of the relations, and the relations that have them (the facts) */
static List *
scope_legs(PlannerInfo *root, Relids rels, Relids *facts)
{
	const SiftCatalog *catalog = sift_catalog();
	List	   *legs = NIL;
	int			r = -1;

	while ((r = bms_next_member(rels, r)) >= 0)
	{
		if (root->simple_rel_array[r] == NULL)
			continue;
		foreach_node(IndexOptInfo, ix, root->simple_rel_array[r]->indexlist)
		{
			Relation	index;
			const SiftScopeSpecs *specs;

			if (ix->relam != catalog->col_am && (ix->relam != catalog->scope_am || !ix->predOK))
				continue;
			index = index_open(ix->indexoid, AccessShareLock);
			specs = sift_scope_specs(index);
			if (specs != NULL)
				*facts = bms_add_member(*facts, r);
			for (int ord = 0; specs != NULL && ord < specs->n; ord++)
			{
				SiftScopeLeg l[2];
				const int	n = sift_scope_legs(index, ord, l);

				for (int i = 0; i < n; i++)
					legs = lappend(legs, memcpy(palloc(sizeof(SiftScopeLeg)), &l[i], sizeof(SiftScopeLeg)));
			}
			index_close(index, AccessShareLock);
		}
	}
	return legs;
}

/* The path whose relation (or joined relation) base relation r is; NULL: r is no scope relation */
static const SiftScopeLeg *
leg_of(PlannerInfo *root, List *legs, int r)
{
	const RangeTblEntry *rte = planner_rt_fetch(r, root);

	if (rte->rtekind != RTE_RELATION)
		return NULL;
	foreach_ptr(SiftScopeLeg, l, legs)
		if (rte->relid == l->rel || rte->relid == l->via_rel)
			return l;
	return NULL;
}

static Relids
scope_rels(PlannerInfo *root, List *legs, Relids rels)
{
	Relids		out = NULL;
	int			r = -1;

	while ((r = bms_next_member(rels, r)) >= 0)
		if (leg_of(root, legs, r) != NULL)
			out = bms_add_member(out, r);
	return out;
}

/* Is the scope key of relation s joined to a column of another relation: a table of keys, which may hold a key more than once */
static bool
key_joined(PlannerInfo *root, const SiftScopeLeg *leg, int s)
{
	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		bool		key = false,
					other = false;

		if (ec->ec_has_const || ec->ec_has_volatile)
			continue;
		foreach_node(EquivalenceMember, em, ec->ec_members)
		{
			const Var  *v = (const Var *) sift_strip_relabel((Node *) em->em_expr);

			if (!IsA(v, Var) || v->varlevelsup != 0)
				continue;
			key |= v->varno == s && v->varattno == leg->key;
			other |= v->varno != s;
		}
		if (key && other)
			return true;
	}
	return false;
}

static const char *const why_keys_subselect = "the table of keys is a sub-select, a function or a CTE";

/* Does a view of the statement read relation relid: the table of keys is then read through it */
static bool
read_through_view(PlannerInfo *root, Oid relid)
{
	foreach_node(RangeTblEntry, rte, root->parse->rtable)
		if (rte->rtekind == RTE_SUBQUERY && rte->relkind == RELKIND_VIEW && rte->subquery != NULL)
			foreach_node(RangeTblEntry, in, rte->subquery->rtable)
				if (in->rtekind == RTE_RELATION && in->relid == relid)
					return true;
	return false;
}

/* A condition a scan that reads the table once when it starts cannot take: of a sub-select, or one that may raise an error */
static bool
condition_unsafe(Node *c)
{
	return contain_subplans(c) || agg_node_may_raise(c);
}

/* The scope key of relation s equated to an expression of the table of keys k, not to a column of it: the condition as the statement says it (NULL: none) */
static char *
key_expression(PlannerInfo *root, const SiftScopeLeg *leg, int s, int k)
{
	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		Node	   *key = NULL,
				   *other = NULL;

		foreach_node(EquivalenceMember, em, ec->ec_members)
		{
			const Var  *v = (const Var *) sift_strip_relabel((Node *) em->em_expr);

			if (IsA(v, Var) && v->varno == s && v->varattno == leg->key)
				key = (Node *) em->em_expr;
			else if (bms_equal(em->em_relids, bms_make_singleton(k)) && !IsA(v, Var))
				other = (Node *) em->em_expr;
		}
		if (key != NULL && other != NULL)
			return psprintf("(%s = %s)", sift_agg_deparse_planning(root, key, true), sift_agg_deparse_planning(root, other, true));
	}
	return NULL;
}

/* Why the table of keys k joined to the scope key of relation s is not read as an array of its keys (NULL: it is, or no reason of the table) */
static const char *
key_table_why(PlannerInfo *root, const SiftScopeLeg *leg, int s, int k)
{
	const RangeTblEntry *rte = planner_rt_fetch(k, root);
	char	   *expr;

	if (rte->rtekind != RTE_RELATION)
		return why_keys_subselect;
	if (rte->relkind == RELKIND_MATVIEW || rte->relkind == RELKIND_FOREIGN_TABLE)
		return "the table of keys is a materialized view or a foreign table";
	if (rte->tablesample != NULL || (rte->inh && rte->relkind == RELKIND_RELATION && has_subclass(rte->relid)))
		return "the table of keys is sampled, or an inheritance parent whose rows depend on its children";
	if (read_through_view(root, rte->relid))
		return "the table of keys is read through a view";
	foreach_node(RestrictInfo, ri, root->simple_rel_array[k]->baserestrictinfo)
		if (condition_unsafe((Node *) ri->clause))
			return "a condition of the table of keys is volatile, reads a sub-select or an executor parameter, or may raise an error";
	if ((expr = key_expression(root, leg, s, k)) != NULL)
		return psprintf("a condition reads the scope relation and another table (not the equality of its key to the key column of a table): %s", expr);
	return NULL;
}

/* Why the tables besides the scope relation s and the facts are not one table of keys (NULL: they are) */
static const char *
keys_why(PlannerInfo *root, const SiftScopeLeg *leg, int s, Relids others, bool semi)
{
	if (bms_num_members(others) > 1)
		return semi ? why_keys_subselect : "the table of keys is joined to another table";
	return bms_num_members(others) == 1 ? key_table_why(root, leg, s, bms_singleton_member(others)) : NULL;
}

/* A volatile condition on a relation of the join: the statement keeps it as written, and the other arms say why no scan of the facts is planned */
static bool
reads_volatile(PlannerInfo *root, Relids rels)
{
	int			r = -1;

	while ((r = bms_next_member(rels, r)) >= 0)
		foreach_node(RestrictInfo, ri, root->simple_rel_array[r]->baserestrictinfo)
			if (contain_volatile_functions((Node *) ri->clause))
				return true;
	return false;
}

const char *
sift_agg_scope_shape_why(PlannerInfo *root, Relids rels)
{
	Relids		facts = NULL;
	List	   *legs = scope_legs(root, rels, &facts);
	const Relids scoped = scope_rels(root, legs, rels);
	const char *why;
	int			s = -1;

	if (bms_is_empty(scoped) || reads_volatile(root, rels))
		return NULL;
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
	{
		const Relids rhs = bms_intersect(sj->syn_righthand, root->all_baserels);

		if (sj->jointype != JOIN_SEMI || bms_num_members(rhs) < 2 || !bms_overlap(rhs, scoped))
			continue;
		if (bms_is_subset(rhs, scoped))
			return sift_agg_scope_why_subselect;
		s = bms_num_members(bms_intersect(rhs, scoped)) == 1 ? bms_singleton_member(bms_intersect(rhs, scoped)) : -1;
		if (s >= 0 && (why = keys_why(root, leg_of(root, legs, s), s, bms_difference(rhs, scoped), true)) != NULL)
			return why;
		return "the scope relation is a table inside a join in the sub-select of a semi join: only a semi join to the scope relation itself is read from the units";
	}
	if (bms_num_members(scoped) > 1)
		return "a scan reads one scope relation: another join to a scope relation stays a join";
	s = bms_singleton_member(scoped);
	if ((why = keys_why(root, leg_of(root, legs, s), s, bms_difference(bms_difference(rels, scoped), facts), false)) != NULL)
		return why;
	if (planner_rt_fetch(s, root)->relid == leg_of(root, legs, s)->rel && key_joined(root, leg_of(root, legs, s), s))
		return "the table of keys may hold a key more than once, and the join counts a row for each of them";
	return NULL;
}

/* The output column of a UNION of the two paths that is the scope key (0: none) */
AttrNumber
sift_agg_scope_union_key_col(const Query *u, const SiftScopeLeg *leg)
{
	const Query *a = rt_fetch(((RangeTblRef *) ((SetOperationStmt *) u->setOperations)->larg)->rtindex, u->rtable)->subquery;

	foreach_node(TargetEntry, te, a->targetList)
		if (IsA(te->expr, Var) && ((Var *) te->expr)->varattno == leg->key && rt_fetch(((Var *) te->expr)->varno, a->rtable)->relid == leg->rel)
			return te->resno;
	return InvalidAttrNumber;
}
