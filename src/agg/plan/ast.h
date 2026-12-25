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

/* Shared simple-SELECT arm shape check (strictest guard set: !hasModifyingCTE, !hasRowSecurity) */
extern bool sift_agg_query_is_simple_arm(const Query *q, bool expect_aggs,
										 bool allow_sublinks);

typedef bool (*SiftUnionArmCheckFn) (const RangeTblEntry *rte, const Query *sub, void *arg);

/* Flatten a SETOP_UNION tree into a List of RangeTblRef *, enforcing stack/interrupt checks */
extern bool sift_agg_collect_union_arms(const Query *setop_query,
										const Node *node,
										bool want_all,
										bool reject_security_barrier,
										int max_arms,
										SiftUnionArmCheckFn arm_ok,
										void *arg,
										List **refs_out);

/* Shared HTAB hash/match callbacks for (const Const *) keys */
extern uint32 sift_agg_const_ptr_hash(const void *key, Size keysize);
extern int sift_agg_const_ptr_match(const void *key1, const void *key2, Size keysize);

/* Shared pg_catalog.count normal Aggref check */
extern bool sift_agg_is_pg_count_agg(const Aggref *a);
extern Aggref *sift_agg_make_simple_agg(Oid fnoid, Oid argtype, Expr *arg, Expr *filter, bool star);
extern bool sift_agg_collect_sublink_walker(Node *n, List **out);
extern bool sift_agg_collect_queries_walker(Node *n, List **out);
extern List *sift_agg_collect_sublinks(void *node, int mode);
extern List *sift_agg_ptrs_to_list(const void *const *ptrs, uint32 n);

#define SIFT_U64_PTR(p) ((uint64) (uintptr_t) (p))
#define SIFT_OUT2(o, a, b) do { (o)[0] = (a); (o)[1] = (b); } while (0)
#define SIFT_OUT3(o, a, b, c) do { (o)[0] = (a); (o)[1] = (b); (o)[2] = (c); } while (0)
#define SIFT_OUT4(o, a, b, c, d) do { (o)[0] = (a); (o)[1] = (b); (o)[2] = (c); (o)[3] = (d); } while (0)

#endif
