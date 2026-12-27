/*
 * agg/plan/rewrite.h - what the planner of Sift Aggregate does to an aggregate query before it compiles it (CB-4):
 *   SUM(x + C) of an int2 column x and a constant C is SUM(x) + C * COUNT(x) (NULL where COUNT(x) is 0): ninety such sums are two accumulators;
 *   a key that is the first key plus or minus a constant (ClientIP - 1 next to ClientIP) is a function of it: the scan groups by the first and the plan's projection makes the others;
 *   DATE_TRUNC('minute', t) of a timestamp is the date_bin of a fixed stride (the bin the scan has);
 *   length(text), extract(minute | hour FROM timestamp), the host regexp_replace of an URL and CASE WHEN column = constant .. THEN text ELSE constant END are the keys and arguments the scan computes (SiftAggDerive).
 */
#ifndef SIFT_AGG_PLAN_REWRITE_H
#define SIFT_AGG_PLAN_REWRITE_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/engine.h"
#include "core/limits.h"

typedef struct SiftAggResolver
{
	/* e is a column of the index the scan reads: its SiftAggCol (the planner's column_of) */
	bool		(*column) (void *ctx, const Expr *e, bool numeric_ok, SiftAggCol *out);
	void	   *ctx;
	bool		arith_ok;		/* the scan computes SVD_ARITH (the batches of an unnest do) */
	Index		elem_relid;		/* the relation of the elements of an unnest, whose columns an expression may read beside the table's (0: none) */
} SiftAggResolver;

/*
 * The postfix of an SVD_ARITH: one byte a token, packed from cval[0] on. A column is the source (0) or a condition column (1 + its index); it is a float8, or an integer that PostgreSQL casts
 * to float8 in its place. At most one constant, aux as the bits of the double.
 */
#define SIFT_ARITH_COL		0x10	/* + the column */
#define SIFT_ARITH_CONST	0x20
#define SIFT_ARITH_ADD		0x30
#define SIFT_ARITH_SUB		0x31
#define SIFT_ARITH_MUL		0x32
#define SIFT_ARITH_MAX_TOKENS	32
#define SIFT_ARITH_MAX_STACK	8

extern const Expr *sift_agg_date_trunc_source(const Expr *expr, int64 *stride_us);

#define SIFT_LOCK_MAX_K	4096
/* the K of GROUP BY .. LIMIT K with no ORDER BY, HAVING or DISTINCT (0: the query is not one, or K is over SIFT_LOCK_MAX_K) */
extern uint32 sift_agg_limit_of(Query *q);

/* The derivations, the derived key and argument columns and the affine range of a spec as ints after those of sift_agg_spec_pack, and back from position at */
extern List *sift_agg_derive_pack(List *ints, const SiftAggSpec *s);
extern void sift_agg_derive_unpack(SiftAggSpec *s, const List *ints, int at);

#endif							/* SIFT_AGG_PLAN_REWRITE_H */
