/*
 * agg/plan/cte_read_int.h - private query/reader inspection helpers shared between cte_read.c and cte_read_eval.c.
 */
#ifndef SIFT_AGG_PLAN_CTE_READ_INT_H
#define SIFT_AGG_PLAN_CTE_READ_INT_H

#include "postgres.h"

#include "nodes/parsenodes.h"
#include "nodes/pathnodes.h"

#include "core/subxact.h"

#define RT_WHOLE			1
#define RT_UNCOND			2
#define RT_UNCOND_W			4
#define RT_LOCAL_UNCOND_W	8

#define EC_ALLOW_EXPR_EQ		1
#define EC_LEVEL0_ONLY			2
#define EC_ALLOW_IS_NULL		4
#define EC_ALLOW_NON_HASH_OP	8

typedef enum SiftCteSpineProof
{
	CTE_SPINE_NONEMPTY,
	CTE_SPINE_DISTINCT,
	CTE_SPINE_NONCONSTANT
} SiftCteSpineProof;

extern struct HTAB *sift_cte_folded_cache(void);
extern bool sift_cte_float_agg_ok(const Aggref *a, Query *q, bool quiet_args);

#endif							/* SIFT_AGG_PLAN_CTE_READ_INT_H */
