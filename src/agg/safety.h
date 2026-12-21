/*
 * agg/safety.h - the guards every planner of the aggregation shares before it reads a table's own files instead of the plan PostgreSQL would run: row-level security and
 * security barriers (the scan reads raw columns, so a policy or a barrier view would be bypassed), parameters of a generic plan (the value is not known when the plan is made),
 * cursors that scroll or hold (the node must buffer what it gives), and partial or expression indexes (the index does not hold every row, or its columns are not table columns).
 * One answer for the whole of agg/: a planner never tests securityQuals, hasRowSecurity, a Param or indpred itself.
 */
#ifndef SIFT_AGG_SAFETY_H
#define SIFT_AGG_SAFETY_H

#include "postgres.h"

#include "access/stratnum.h"
#include "nodes/nodeFuncs.h"
#include "nodes/pathnodes.h"
#include "nodes/primnodes.h"
#include "utils/lsyscache.h"

struct Plan;
struct PlannedStmt;
struct PlanState;
struct SiftAggScanSrc;

/* A policy, a security barrier or FORCE ROW LEVEL SECURITY applies to the relation or the sub-select the entry reads, for the invoking role or for the owner of the view it is read through */
extern bool agg_rte_has_rls(PlannerInfo *root, const RangeTblEntry *rte);

/* The relation is read with no policy, barrier or security level on it: none of its clauses (rel->baserestrictinfo) is one the planner keeps behind a clause of a lower level, the way it keeps the clause of the user of a view behind those of the view */
extern bool agg_rel_security_ok(PlannerInfo *root, RelOptInfo *rel);

/* The same for an entry of the range table of q (a sub-select of the query), whose permission info is q's, for the role PostgreSQL applies the policies of (the owner of the view the entry is read through) alone: for a read of a scope, which scans no column of the table */
extern bool agg_query_rte_has_rls(const Query *q, const RangeTblEntry *rte);

/* Any entry of the query, of its sub-selects, CTEs and sub-links, is one of those, or the rewriter marked the query as one that has row security; a query without a parse tree has */
extern bool agg_query_has_rls(PlannerInfo *root);
/* Does the query read a relation with row-level security, or a security barrier view, at any level */
extern bool agg_query_reads_rls(const Query *q);
/* Does relation relid have row-level security enabled for the current session (not RLS_NONE)? */
extern bool agg_relid_has_rls(Oid relid);

/* Values equal under the collation are the same bytes: a deterministic collation, or none (a type that is not collatable) */
static inline bool
agg_coll_det(Oid coll)
{
	return !OidIsValid(coll) || get_collation_isdeterministic(coll);
}

/* Every collation node n compares or results in is deterministic: its own (lists, CASE arms and target entries have none) and that of its inputs */
static inline bool
agg_node_colls_det(const Node *n)
{
	if (!IsA(n, List) && !IsA(n, CaseWhen) && !IsA(n, TargetEntry) && !agg_coll_det(exprCollation(n)))
		return false;
	switch (nodeTag(n))
	{
		case T_OpExpr:
		case T_DistinctExpr:
		case T_NullIfExpr:
			return agg_coll_det(((const OpExpr *) n)->inputcollid);
		case T_FuncExpr:
			return agg_coll_det(((const FuncExpr *) n)->inputcollid);
		case T_ScalarArrayOpExpr:
			return agg_coll_det(((const ScalarArrayOpExpr *) n)->inputcollid);
		case T_CaseExpr:
			return agg_coll_det(((const CaseExpr *) n)->casecollid);
		default:
			return true;
	}
}

/* Values equal by the default equality of the type in the collation are alike in every function of them (BTEQUALIMAGE_PROC): an int, a text of a deterministic collation; not a
 * numeric (1.0 = 1.00), a float (0 = -0) */
extern bool agg_type_equal_image(Oid typid, Oid coll);

/* The btree strategy (BTLessStrategyNumber .. BTGreaterStrategyNumber) of opno in the default operator family of type, AGG_OP_NE for the negator of its equality, 0 for neither */
#define AGG_OP_NE	(BTMaxStrategyNumber + 1)
extern int	agg_op_strategy(Oid opno, Oid type);

/* A PARAM_EXTERN is in the tree: a generic plan keeps it, so no plan-time value, zone proof or constant may stand for it */
extern bool agg_node_has_extern_param(const Node *node);
/* Same, descending into nested Query nodes as well */
extern bool agg_query_has_extern_param(const Node *node);
/* An expression or Query references a Var/Aggref/GroupingFunc/PlaceHolderVar/RTE_CTE above depth */
extern bool agg_node_has_outer_ref(const Node *node, int depth);
extern bool agg_query_has_outer_refs(const Query *q);
extern bool agg_planned_query_has_outer_refs(PlannerInfo *root);
/* A node evaluates the tree by itself, and as often as it likes: no volatile function, no sub-select, no value of an initplan or of an outer row */
extern bool agg_node_alone(Node *node);
/* A PARAM_EXEC is in the tree: an initplan's or a correlated outer value, which only the node of the plan that owns it evaluates, and that changes on rescan */
extern bool agg_node_has_exec_param(const Node *node);
/* A Param of any kind is in the tree: an expression the scan evaluates by itself has no value for it */
extern bool agg_node_has_param(const Node *node);

/* The expression calls a function that raises for some values of its input (a zero divisor, a negative root, a text that is no number): a plan that evaluates it for rows PostgreSQL's plan never reaches may raise where it does not */
extern bool agg_node_may_raise(Node *n);
extern bool agg_unplanned_node_may_raise(Node *n);
/* Non-volatile, no sub-plans, and cannot raise */
extern bool agg_node_quiet(Node *n);
extern bool sift_agg_subplan_is_quiet(const struct PlannedStmt *planned, const struct Plan *plan);
extern bool agg_lookup_skip_unsafe(const struct PlanState *state, bool probed, const struct SiftAggScanSrc *fact);
/* The same for the query of a CTE, whose scans of the CTEs of the levels above it the caller walks itself (agg/plan/cte.c); agg_node_may_raise takes those for raising */
extern bool agg_cte_query_may_raise(Node *n);
extern bool agg_cte_query_may_raise_except(Node *n, const List *quiet_ctes);
/* The same for n, an expression of q computed for the rows its WHERE keeps (a key of its groups or its order, an argument of an aggregate, an output) */
extern bool agg_query_expr_may_raise(Query *q, Node *n);
/* A WHERE or JOIN predicate of q may run before its sibling predicates. */
extern bool agg_query_qual_may_raise(Query *q, Node *n);
/* Inside a CTE body, use_quals means PostgreSQL evaluates the expression only after the body WHERE. */
extern bool agg_cte_body_expr_may_raise_stack(const List *parents_top_first, Query *body, Node *n, const List *quiet_ctes, bool use_quals);
/* The same for n, an expression computed for rows kept by WHERE, where the parameter of an init plan of it raises as its sub-select does, a correlated one never, and a sub-plan through its sub-select */
extern bool agg_planned_expr_may_raise(PlannerInfo *root, Node *n);
extern bool agg_planned_qual_may_raise(PlannerInfo *root, Node *n);
extern bool agg_planned_expr_may_raise_after(PlannerInfo *root, Node *n, Node *quals);
/* The same for n with virtual/renumbered Vars (INDEX_VAR, INNER_VAR, SIFT_AGG_PGX_RELID, rcol): checks initplans/subplans via root without resolving Vars against root->parse->rtable */
extern bool agg_planned_virtual_expr_may_raise(PlannerInfo *root, Node *n);
extern bool agg_planned_virtual_expr_may_raise_after(PlannerInfo *root, Node *n, Node *quals);
extern bool agg_planned_virtual_expr_may_raise_opt(PlannerInfo *root, Node *n, bool ignore_bc_trunc);
/* The same for n, an expression of q of a LATERAL a rewrite drops before PostgreSQL plans it, which would plan (and fold) it and run it: a volatile call has an effect */
extern bool agg_query_dropped_may_raise(Query *q, Node *n);
/* The same for n, an expression of a dimension the query root plans, computed for rows of it PostgreSQL may never read: a volatile call has an effect */
extern bool agg_planned_dim_may_raise(PlannerInfo *root, Node *n);
/* The same for the query root plans of a dimension, whole */
extern bool agg_planned_query_may_raise(PlannerInfo *root);
/* An aggregate of q may raise for the rows it folds: PostgreSQL folds the rows of every group before it gives the first, so the rows of no group may be left unread */
extern bool agg_query_aggs_may_raise(Query *q);
extern bool agg_query_one_row(const Query *q);
extern bool agg_limit_raises(Node *l);
/* A condition (RestrictInfo, other than a pseudo-constant) may raise (agg_node_may_raise): PostgreSQL tests those of a table on every row of it before a join drops one, so no key of a joined
 * table may narrow the rows ahead of them */
extern bool agg_rinfos_may_raise(const List *rinfos);
/* The same for the conditions of a relation root plans, where a sub-plan raises only through its sub-select (as a SubLink does) */
extern bool agg_planned_rinfos_may_raise(PlannerInfo *root, const List *rinfos);
/* The same for clauses of root, pseudo-constants too */
/* The support function fid that PostgreSQL calls by fmgr on args (never inlined or folded) may raise, in the query root plans; one it does not find raises */
extern bool agg_planned_support_call_may_raise(PlannerInfo *root, Oid fid, List *args, Oid type, Oid inputcollid);

/* The expression may be non-NULL, or raise, where its columns are NULL: contain_nonstrict_functions, and the JSON queries and domain coercions it takes for strict */
extern bool agg_node_nonstrict(Node *n);
/* The expression reads a column of the query (not a placeholder of constants alone) and is NULL whenever its columns are: an outer join that nulls them nulls it */
extern bool agg_node_null_on_null(Node *n);

/* An ANY sub-plan PostgreSQL hashes, uncorrelated, that may be started when the scan first needs it: not volatile, it cannot raise, locks no row, reads nothing of an outer query */
extern bool lut_subplan_ok(PlannerInfo *root, SubPlan *sp);

/* The output of an uncorrelated InitPlan of the same kind: an ARRAY sub-select, or a scalar one that gives one row whatever the data */
extern bool initplan_ok(PlannerInfo *root, Param *prm);
/* The init plan of the query root plans that sets the parameter; NULL for another parameter */
extern SubPlan *initplan_of(PlannerInfo *root, const Param *prm);

/* The executor flags of a node that is scanned again, backwards or from a mark (SCROLL cursors, merge joins, rescans): what it gives must be kept to be given again */
extern bool agg_eflags_rescannable(int eflags);

/* The index holds every row the query reads: not hypothetical, and a partial index only when the query implies its predicate (predOK) */
extern bool agg_index_complete(const IndexOptInfo *ii);

/* The 0-based place of the table column attno among the columns of the index, -1 when the index holds it in no column (an expression column is no table column) */
extern int	agg_index_col(const IndexOptInfo *ii, AttrNumber attno);

#endif							/* SIFT_AGG_SAFETY_H */
