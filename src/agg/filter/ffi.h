#ifndef SIFT_AGG_FILTER_FFI_H
#define SIFT_AGG_FILTER_FFI_H

#include "core/cmp.h"
#include "core/host.h"
#include "core/wide_datum.h"
#include "agg/vec.h"
#include "col/like/simd.h"
#include "postgres.h"
#include "agg/planning.h"
#include "nodes/execnodes.h"
#include "nodes/params.h"
#include "nodes/pg_list.h"
#include "nodes/primnodes.h"
#include "agg/engine.h"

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

/* The rows of 0 .. n_raw - 1 for which every pred is true, into out (SIFT_VEC_WORDS words); the bits past n_raw are zero */
extern void sift_clause_eval(const SiftClause *c, SiftVec *const *vecs, uint32 n_raw, const uint64 *active, uint64 *out);

/* Union into out (SIFT_VEC_WORDS words) the rows of active kept by any clause in gates; copies active when gates intersects all_true */
extern void sift_clause_union_rows(const SiftClause *clauses, SiftVec *const *vecs, uint32 n_raw,
								   const uint64 *active, uint64 gates, uint64 all_true, uint64 *out);

#define SIFT_PIVOT_MAX_FILTERS	64

/*
 * SiftFilterMasks keeps the rows of each clause AND the active rows of the batch; sift_fmasks_rows is the transposed form, bit f of rows[r] set when row r passes clause f,
 * valid until the clauses are evaluated again.
 */
typedef struct SiftFilterMasks SiftFilterMasks;

extern const uint64 *sift_fmasks_bits(const SiftFilterMasks *m, int f);

/* the same for the quals of a statement whose node binds the values of its $n as constants before it binds the clause (sift_agg_bind_params): $n stands for a constant of its type */
extern bool sift_agg_clause_make_params(MemoryContext cx, const List *quals, SiftAggSpec *spec, SiftClause *out, SiftBytes *canon);
/* the digits after the point of a numeric(p, s) of the type modifier (s of numeric(p, s), negative too) */
extern int	sift_agg_numeric_typmod_scale(int32 typmod);
extern bool sift_agg_clause_bind(MemoryContext cx, const List *quals, const SiftAggSpec *spec, SiftClause *out);

#endif	/* SIFT_AGG_FILTER_FFI_H */
