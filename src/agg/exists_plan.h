/*
 * agg/exists_plan.h - WHERE EXISTS (SELECT .. FROM jsonb_to_recordset(fact.col) AS i(..) [LEFT] JOIN LATERAL (lookup .. LIMIT 1) m ON true WHERE <tests of the element and of the lookups>)
 * as a part of the join of the fact table (agg/join/plan.c): the elements of the array are the unnest of the scan, each lookup a dimension probed by columns of the element and of the
 * relations of the statement (agg/lateral_plan.h), and the tests run on the pairs. A row of the fact table counts once, when one of its pairs passes (SiftAggXElem.semi).
 *
 * PostgreSQL keeps the EXISTS as a correlated sub-plan filter of the join of the relations its arguments name (it has no equality to make a semi join of); the sub-select is read from the
 * planner it was planned under. Its relations take new numbers in the range table of the statement, after those it has.
 */
#ifndef SIFT_AGG_EXISTS_PLAN_H
#define SIFT_AGG_EXISTS_PLAN_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/join/shape.h"

/*
 * An EXISTS whose sub-select compares an element with a CASE of constants over the joined relations (`i.category = CASE s.kind WHEN 'a' THEN 'x' ELSE 'y' END`): a test of the row for each
 * constant, and the condition of the pairs the same CASE with the flag of each test as its result
 */
typedef struct SiftAggExistsSplit
{
	const SubPlan *sp;
	const CaseExpr *inner;		/* the CASE as the sub-select has it, over the parameters of sp */
	const CaseExpr *cx;			/* the same in the terms of the statement */
} SiftAggExistsSplit;

typedef enum SiftAggTestMode
{
	SAGG_TEST_ROW_FILTER = 0,	/* WHERE EXISTS (...): eliminates rows */
	SAGG_TEST_AGG_FILTER = 1,	/* FILTER (WHERE EXISTS ...): boolean flag, no row elimination */
	SAGG_TEST_BOOL_EXPR = 2		/* CASE WHEN EXISTS ... / boolean expression: boolean flag */
} SiftAggTestMode;

/* An EXISTS (LATERAL recordset [LEFT] JOIN ...) evaluated as a row test (WHERE, FILTER, or boolean expr). */
typedef struct SiftAggExistsTestDim
{
	const RestrictInfo *ri;		/* non-NULL for SAGG_TEST_ROW_FILTER; NULL for FILTER / boolean expr */
	const SubPlan *sp;
	const PlannerInfo *sub;
	RelOptInfo *elem_rel;
	SiftAggElemRte rte;
	SiftAggTestMode mode;
	int			dim;			/* first lookup dimension index in sh->dim[] (>= sh->nmain) */
	int			ndims;			/* number of lookup dimensions for this test_dim (>= 1) */
	int			stage;			/* main dims [0 .. stage) run before this test's raising exprs (-1: nmain) */
	bool		outer_covered;	/* keyed_dim SRF for this test_dim relied on keys_covers_outer_filters() */
	List	   *elem_quals;		/* clauses over elem_rel alone */
	List	   *resid;			/* clauses referencing the lookup dim (e.g. COALESCE(lm.col, e.col) = 'x') */
} SiftAggExistsTestDim;

/* the clause is an EXISTS sub-plan */
extern const SubPlan *sift_agg_exists_subplan(const Expr *clause);
extern const SubPlan *sift_agg_exists_test_subplan(PlannerInfo *root, const SiftAggJoinShape *sh, const RestrictInfo *ri);
extern bool sift_agg_exists_join_clause(PlannerInfo *root, const SiftAggJoinShape *sh, const RestrictInfo *ri);

/* The EXISTS clause ri of the join of sh as the elements, dimensions and conditions it adds to it; false when the sub-select is not of the shape above */
extern bool sift_agg_exists_join(PlannerInfo *root, SiftAggJoinShape *sh, RestrictInfo *ri);

/* Like sift_agg_exists_join when sh->elem != NULL: records the EXISTS stream + lookup dim without replacing sh->elem. */
extern bool sift_agg_exists_test_dim(PlannerInfo *root, SiftAggJoinShape *sh, RestrictInfo *ri);
/* Records a FILTER / boolean-expr EXISTS with lookup dim(s) without row elimination (works with or without sh->elem). */
extern bool sift_agg_exists_test_dim_expr(PlannerInfo *root, SiftAggJoinShape *sh, const SubPlan *sp, SiftAggTestMode mode);
extern const SiftAggExistsTestDim *sift_agg_exists_test_dim_of(const List *test_dims, const RestrictInfo *where);
extern const SiftAggExistsTestDim *sift_agg_exists_test_dim_of_sp(const List *test_dims, const SubPlan *sp);
/* True when rel's quals or output/HAVING expressions contain an EXISTS SubPlan (including FILTER / CASE). */
extern bool sift_agg_exists_in_stmt(const RelOptInfo *rel, const RelOptInfo *out, const GroupPathExtraData *extra);
/* Collects FILTER (WHERE EXISTS ...) and CASE WHEN EXISTS ... lookup test_dims into sh. */
extern void sift_agg_exists_collect_filter_dims(PlannerInfo *root, const RelOptInfo *out, const GroupPathExtraData *extra, SiftAggJoinShape *sh);

/* The EXISTS clause ri of the join of sh, which reads a joined relation by a CASE of constants only, as a split of sh (SiftAggExistsSplit); false when it is not one */
extern bool sift_agg_exists_split(PlannerInfo *root, SiftAggJoinShape *sh, const RestrictInfo *ri);
/* The results of the CASE of a split, each once, and the one of no branch (its ELSE, or NULL) */
extern List *sift_agg_exists_split_values(const SiftAggExistsSplit *sx);
extern const Const *sift_agg_exists_split_else(const SiftAggExistsSplit *sx);

/*
 * A key of the groups or an aggregate of exprs (the outputs and the HAVING of the statement) that may raise beside an EXISTS of the FILTERs, which PostgreSQL may compute for a row first, or a
 * CASE of an argument of an aggregate with an EXISTS out of its first WHEN, which PostgreSQL tests for the rows the arms before it leave alone: the normal plan keeps those orders
 */
extern bool sift_agg_exists_filters_late(const List *filters, Node *exprs);

/* The rows of the statement's own join come once for each row of the fact table, which the count of a row once needs: each dimension keeps one row for a key. A RIGHT or FULL dimension
 * is probed by the row once it passed (agg/pipe.h): it may repeat a key */
extern bool sift_agg_exists_main_unique(PlannerInfo *root, const SiftAggJoinShape *sh);

/* True when keyed_dim's planned query may spuriously raise (allowing JSONB element SRFs in sift_keys only when CHECK-proven or covered by outer filters) */
extern bool sift_agg_keyed_dim_may_raise(PlannerInfo *root, SiftAggJoinShape *sh, int at, const List *rels,
										 PlannerInfo *kld_subroot, const SubPlan *this_sp, int outer_resid_len);

extern bool sift_agg_exists_plain_rel_dim(PlannerInfo *root, PlannerInfo *sub_home, RelOptInfo *rel, Index relid,
										  List *on_clauses, List *base_clauses, List **resid_out, SiftAggJoinShape *sh, int at, bool is_left, int ndims);

#endif							/* SIFT_AGG_EXISTS_PLAN_H */
