/*
 * agg/plan/ast.h - shared AST, Query, TargetEntry, SortGroupClause, and CustomPath builders for Sift Aggregate planners.
 */
#ifndef SIFT_AGG_PLAN_AST_H
#define SIFT_AGG_PLAN_AST_H

#include "postgres.h"

#include "nodes/extensible.h"
#include "nodes/makefuncs.h"
#include "nodes/pathnodes.h"
#include "nodes/pg_list.h"

static inline const void *
sift_const_node(NodeTag tag, const void *node)
{
	Assert(node == NULL || nodeTag(node) == tag);
	return node;
}

#define sift_cast_const(type, node) ((const type *) sift_const_node(T_##type, (node)))

static inline RangeTblRef *
sift_agg_rtr(Index rtindex)
{
	RangeTblRef *ref = makeNode(RangeTblRef);

	ref->rtindex = rtindex;
	return ref;
}

static inline TargetEntry *
sift_agg_tlist_add(List **tlist, Expr *expr, char *name, bool resjunk)
{
	TargetEntry *te = makeTargetEntry(expr, list_length(*tlist) + 1, name, resjunk);

	*tlist = lappend(*tlist, te);
	return te;
}

static inline List *
sift_agg_arg_list(Expr *expr)
{
	return list_make1(makeTargetEntry(expr, 1, NULL, false));
}

static inline CustomPath *
sift_agg_copy_custom_path(const CustomPath *cp)
{
	CustomPath *copy = makeNode(CustomPath);

	*copy = *cp;
	return copy;
}

/* The plain level-0 Var inside any RelabelType or empty-nulling PlaceHolderVar wrapper; NULL if not one */
extern const Var *sift_agg_plain_var(const Node *n);
/* Expression references above allowed_levels; CTE names are resolved separately. */
extern bool sift_agg_has_outer_vars(Node *n, int allowed_levels);
/* CASE WHEN cond THEN e END (NULL else) */
extern Node *sift_agg_case_when(Node *cond, Node *e);

/* SELECT Query with QSRC_ORIGINAL, canSetTag = true, and MakeFromExpr(from, quals) */
extern Query *sift_agg_make_query(List *rtable, List *perminfos, List *from, Node *quals, List *tlist);
/* Single-RTE SELECT Query (rtindex = 1) */
extern Query *sift_agg_single_rel_query(RangeTblEntry *rte, List *perminfos, Node *quals, List *tlist);

/* SortGroupClause for tle using type cache (returns NULL when lt/eq operators are absent) */
extern SortGroupClause *sift_agg_sort_clause(Query *q, TargetEntry *tle);
/* SortGroupClause for tle using get_sort_group_operators and assignSortGroupRef against tlist */
extern SortGroupClause *sift_agg_add_sort_clause(TargetEntry *tle, List *tlist, bool need_lt);

typedef enum SiftPlanWalkAction
{
	SIFT_PLAN_WALK_CONTINUE = 0,
	SIFT_PLAN_WALK_SKIP,
	SIFT_PLAN_WALK_STOP
} SiftPlanWalkAction;

extern bool sift_agg_stmt_walk(const PlannedStmt *stmt,
							   SiftPlanWalkAction (*visit) (const Plan *, bool in_nestloop_inner, void *),
							   void *arg);
extern bool sift_agg_stmt_has_node(const PlannedStmt *stmt, bool (*pred) (const Plan *, const void *), const void *arg);
extern bool sift_agg_window_isolates_key(Query *q, Index ref, Node *key_ungrouped);

#endif
