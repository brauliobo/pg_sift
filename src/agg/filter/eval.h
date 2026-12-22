/*
 * agg/filter/eval.h - the clauses of FILTER (WHERE ..) over the vectors of a batch: a clause is a conjunction of column-and-constant predicates (the forms the aggregate scan already takes
 * as quals: a comparison, IN of constants, IS [NOT] NULL, a text LIKE a pattern of no `_` and no `%` inside), and its rows are a bitmap (agg/filter/pivot.h evaluates each distinct clause once for a batch and shares the bitmap among the aggregates).
 *
 * A comparison with a NULL is not true; IS NULL looks at the validity only. A float8 compares as PostgreSQL does (NaN is above every number and equal to itself); a text compares by its bytes, which
 * the planner allows only for a collation whose equality is the bytes'. A pred holds its constant in the form of the column it is for (the integer of an int2, int4, int8, date, timestamp or boolean
 * column, a double, the bytes of a string): the planner has already refused a constant of a type whose comparison with the column is not that.
 */
#ifndef SIFT_AGG_FILTER_EVAL_H
#define SIFT_AGG_FILTER_EVAL_H

#include "core/cmp.h"
#include "core/host.h"
#include "core/wide_datum.h"

#include "agg/vec.h"
#include "col/like/simd.h"

#define SIFT_CLAUSE_MAX_PREDS	16

typedef enum SiftPredOp
{
	SPO_EQ,
	SPO_NE,
	SPO_LT,
	SPO_LE,
	SPO_GT,
	SPO_GE,
	SPO_IN,						/* equal to one of the constants */
	SPO_IS_NULL,
	SPO_NOT_NULL,
	SPO_NOT_IN,					/* equal to none of the constants (no NULL among them) */
	SPO_LIKE					/* a text that LIKE matches: the pattern of the shape like whose literal is s (needle) */
} SiftPredOp;

typedef enum SiftPredKind
{
	SPK_INT,
	SPK_F64,
	SPK_STR,
	SPK_NUM,
	SPK_WIDE
} SiftPredKind;

typedef struct SiftPredStr
{
	const uint8 *bytes;
	uint32		len;
} SiftPredStr;

typedef union SiftPredValue
{
	int64		i;
	double		f;
	SiftPredStr s;
	Datum		num;
	sift_w128	wide;
} SiftPredValue;

typedef struct SiftInSet
{
	SiftPredKind kind;
	uint32		n;
	SiftPredValue *values;
	uint32	   *lookup;
	uint32		mask;
	bool		empty;
	bool		has_null;
	bool		has_nan;
} SiftInSet;

/*
 * A numeric constant into a set of the integers (SPK_INT) or the 128-bit integers (SPK_WIDE) of a numeric of that scale: a NaN sets has_nan; an infinity is the sentinel an infinite
 * EXTRACT(YEAR or EPOCH) computes (the least or greatest integer of the width, agg/vexpr/cal.c), so a finite constant at a sentinel, past the width or of a finer scale matches no value and is left out
 */
extern void sift_in_set_add_numeric(SiftInSet *set, Datum num, int scale);
extern void sift_in_set_build(SiftInSet *set, MemoryContext cx);
extern bool sift_in_set_has_row(const SiftInSet *set, const SiftVec *v, uint32 r);

typedef struct SiftPred
{
	SiftPredOp	op;
	SiftPredKind kind;
	int			group;			/* 0: a conjunct of the clause; n: one of the consecutive arms of the disjunction n, which is a conjunct (the rows of a pred are the ones it is true for, so an OR is their union) */
	int			vec;			/* the column: its index in the vectors given to sift_clause_eval */
	int64		i;
	double		f;
	SiftPredStr s;
	SiftLikeShape like;
	SiftLikeNeedle needle;
	SiftInSet	set;
	bool		empty_array;
} SiftPred;

typedef struct SiftClause
{
	int			npred;
	SiftPred	pred[SIFT_CLAUSE_MAX_PREDS];
} SiftClause;

/* A pred of c reads the vector vec */
extern bool sift_clause_reads(const SiftClause *c, int vec);

/* The rows of 0 .. n_raw - 1 for which every pred is true, into out (SIFT_VEC_WORDS words); the bits past n_raw are zero */
extern void sift_clause_eval(const SiftClause *c, SiftVec *const *vecs, uint32 n_raw, const uint64 *active, uint64 *out);

/* The rows of active that reach pred idx of c in PostgreSQL's left-to-right order (preceding conjuncts true, preceding arms of idx's OR group not true) */
extern void sift_clause_pred_reach(const SiftClause *c, int idx, SiftVec *const *vecs, uint32 n_raw, const uint64 *active, uint64 *out);

/* Union into out (SIFT_VEC_WORDS words) the rows of active kept by any clause in gates; copies active when gates intersects all_true */
extern void sift_clause_union_rows(const SiftClause *clauses, SiftVec *const *vecs, uint32 n_raw,
								   const uint64 *active, uint64 gates, uint64 all_true, uint64 *out);

#endif							/* SIFT_AGG_FILTER_EVAL_H */
