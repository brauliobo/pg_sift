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

#endif							/* SIFT_AGG_EXISTS_PLAN_H */
