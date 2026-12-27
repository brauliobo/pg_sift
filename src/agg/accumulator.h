#ifndef SIFT_AGG_ACCUMULATOR_H
#define SIFT_AGG_ACCUMULATOR_H

#include <math.h>
#include "utils/float.h"
#include "agg/ffi.h"
#include "core/ffi.h"
#include "core/host.h"
#include "agg/ht/ffi.h"

#include "agg/vec.h"

typedef enum SiftArgDir
{
	SIFT_ARG_MAX,
	SIFT_ARG_MIN
} SiftArgDir;

/*
 * The state of one group in the 32-byte accumulator of agg/group/group.c (n, v0, v1, pad): n counts the rows whose cmp is not NULL (0: no result), key is the order key of the best cmp, val its val, val_null
 * says the val is NULL.
 */
static inline bool
sift_argacc_better(SiftArgDir dir, uint64 cmp_key, uint64 best_key)
{
	return dir == SIFT_ARG_MAX ? cmp_key > best_key : cmp_key < best_key;
}

static inline void
sift_argacc_merge(int64 *dn, uint64 *dkey, int64 *dval, int64 *dnull, SiftArgDir dir, int64 sn, uint64 skey, int64 sval, int64 snull)
{
	if (sn == 0)
		return;
	if (*dn == 0 || sift_argacc_better(dir, skey, *dkey))
	{
		*dkey = skey;
		*dval = sval;
		*dnull = snull;
	}
	*dn += sn;
}
#include "postgres.h"
#include "nodes/execnodes.h"
#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/join/ffi.h"
#include "agg/star/star.h"

#define SIFT_AGG_FSUM_BITS			26
#define SIFT_AGG_FSUM_MASK			((UINT64CONST(1) << SIFT_AGG_FSUM_BITS) - 1)
#define SIFT_AGG_FSUM_COUNT_BITS	48
#define SIFT_AGG_FSUM_COUNT_MASK	((UINT64CONST(1) << SIFT_AGG_FSUM_COUNT_BITS) - 1)
#define SIFT_AGG_FSUM_TOP_SHIFT	48
#define SIFT_AGG_FSUM_FLAG_SHIFT	56
#define SIFT_AGG_FSUM_NAN			1
#define SIFT_AGG_FSUM_PINF			2
#define SIFT_AGG_FSUM_NINF			4
#define SIFT_AGG_FSUM_POS_ZERO		8
#define SIFT_AGG_FSUM_FLAG_MASK		(UINT64CONST(15) << SIFT_AGG_FSUM_FLAG_SHIFT)
#define SIFT_AGG_FSUM_MAX_ROWS		137438953472	/* 2^37 */

static inline int64
fsum_count(const AggAcc *a)
{
	return (int64) ((uint64) a->n & SIFT_AGG_FSUM_COUNT_MASK);
}

/* the anchor bin, -1 when no number but zeros was folded */
static inline int
fsum_top(const AggAcc *a)
{
	return (int) (((uint64) a->n >> SIFT_AGG_FSUM_TOP_SHIFT) & 0xff) - 1;
}

static inline unsigned
fsum_flags(const AggAcc *a)
{
	return (unsigned) ((uint64) a->n >> SIFT_AGG_FSUM_FLAG_SHIFT);
}

static inline void
fsum_set_top(AggAcc *a, int top)
{
	a->n = (int64) (((uint64) a->n & ~((UINT64CONST(0xff)) << SIFT_AGG_FSUM_TOP_SHIFT)) | ((uint64) (top + 1) << SIFT_AGG_FSUM_TOP_SHIFT));
}

static inline void
fsum_cols(const AggAcc *a, int64 c[3])
{
	c[0] = (int64) a->v0;
	c[1] = a->v1;
	c[2] = a->aux;
}

static inline void
fsum_set_cols(AggAcc *a, const int64 c[3])
{
	a->v0 = (uint64) c[0];
	a->v1 = c[1];
	a->aux = c[2];
}

/* the columns of a state anchored delta bins lower, as they are under the higher anchor */
static inline void
fsum_shift(int64 c[3], int delta)
{
	for (int k = 2; k >= 0; k--)
		c[k] = k >= delta ? c[k - delta] : 0;
}

static inline void
fsum_raise(AggAcc *a, int top)
{
	const int	cur = fsum_top(a);

	if (cur >= 0)
	{
		int64		c[3];

		fsum_cols(a, c);
		fsum_shift(c, top - cur);
		fsum_set_cols(a, c);
	}
	fsum_set_top(a, top);
}

/* one finite number that is not zero: its sign, mantissa and the grid position of the mantissa's lowest bit */
static inline void
fsum_deposit(AggAcc *a, double x)
{
	uint64		u;
	uint64		m;
	int			e;
	int			pos;
	int			top;
	int64		c[3];
	int			s;
	unsigned __int128 t;

	memcpy(&u, &x, sizeof(u));
	e = (int) ((u >> 52) & 0x7ff);
	m = (u & ((UINT64CONST(1) << 52) - 1)) | (e != 0 ? UINT64CONST(1) << 52 : 0);
	pos = e != 0 ? e - 1 : 0;
	top = (pos + 52) / SIFT_AGG_FSUM_BITS;
	if (top > fsum_top(a))
		fsum_raise(a, top);
	s = pos - SIFT_AGG_FSUM_BITS * (fsum_top(a) - 2);
	t = s >= 0 ? (unsigned __int128) m << s : (-s < 64 ? (unsigned __int128) (m >> -s) : 0);
	fsum_cols(a, c);
	if ((u >> 63) != 0)
	{
		c[0] -= (int64) (t >> (2 * SIFT_AGG_FSUM_BITS));
		c[1] -= (int64) ((t >> SIFT_AGG_FSUM_BITS) & SIFT_AGG_FSUM_MASK);
		c[2] -= (int64) (t & SIFT_AGG_FSUM_MASK);
	}
	else
	{
		c[0] += (int64) (t >> (2 * SIFT_AGG_FSUM_BITS));
		c[1] += (int64) ((t >> SIFT_AGG_FSUM_BITS) & SIFT_AGG_FSUM_MASK);
		c[2] += (int64) (t & SIFT_AGG_FSUM_MASK);
	}
	fsum_set_cols(a, c);
}

static inline bool
fsum_has_nan(const AggAcc *a)
{
	return (fsum_flags(a) & SIFT_AGG_FSUM_NAN) != 0;
}

static inline void
fsum_set_nan(AggAcc *a, double nan)
{
	memcpy(&a->v0, &nan, sizeof(a->v0));
	a->v1 = a->aux = 0;
	fsum_set_top(a, -1);
	a->n |= (int64) SIFT_AGG_FSUM_NAN << SIFT_AGG_FSUM_FLAG_SHIFT;
}

static inline double
fsum_nan(const AggAcc *a)
{
	double		nan;

	memcpy(&nan, &a->v0, sizeof(nan));
	return nan;
}

/* the sum of a state that holds a NaN: a lone NaN as it is, else quiet as float8pl leaves it */
static inline double
fsum_nan_sum(const AggAcc *a)
{
	return fsum_count(a) == 1 ? fsum_nan(a) : sift_f8_quiet(fsum_nan(a));
}

/* a float of any kind into the bins and flags of a state without a NaN */
static inline void
fsum_put(AggAcc *a, double x)
{
	if (isnan(x))
		fsum_set_nan(a, x);
	else if (isinf(x))
		a->n |= (int64) (x > 0 ? SIFT_AGG_FSUM_PINF : SIFT_AGG_FSUM_NINF) << SIFT_AGG_FSUM_FLAG_SHIFT;
	else if (x != 0)
		fsum_deposit(a, x);
	else if (!signbit(x))
		a->n |= (int64) SIFT_AGG_FSUM_POS_ZERO << SIFT_AGG_FSUM_FLAG_SHIFT;
}

/* a float of any kind into the bins and flags, a NaN after another by op; the caller counts the row */
static inline void
fsum_add(AggAcc *a, double x, SiftNanOp op)
{
	if (!fsum_has_nan(a))
		fsum_put(a, x);
	else if (isnan(x))
		fsum_set_nan(a, sift_nan_fold(op, fsum_nan_sum(a), x));
}

/* a state of the same group folded into d, its NaN after d's by op: the sum of the columns under the higher anchor */
static inline void
fsum_combine(AggAcc *d, const AggAcc *s, SiftNanOp op)
{
	const int	stop = fsum_top(s);
	const int64 n = fsum_count(d) + fsum_count(s);
	const uint64 flags = (uint64) (fsum_flags(d) | fsum_flags(s)) << SIFT_AGG_FSUM_FLAG_SHIFT;

	if (fsum_has_nan(s))
		fsum_set_nan(d, fsum_has_nan(d) ? sift_nan_fold(op, fsum_nan_sum(d), fsum_nan_sum(s)) : fsum_nan(s));
	else if (!fsum_has_nan(d) && stop >= 0)
	{
		int64		sc[3];
		int64		dc[3];

		if (stop > fsum_top(d))
			fsum_raise(d, stop);
		fsum_cols(s, sc);
		fsum_shift(sc, fsum_top(d) - stop);
		fsum_cols(d, dc);
		for (int k = 0; k < 3; k++)
			dc[k] += sc[k];
		fsum_set_cols(d, dc);
	}
	d->n = (int64) (((uint64) d->n & ~(SIFT_AGG_FSUM_COUNT_MASK | SIFT_AGG_FSUM_FLAG_MASK)) | (uint64) n | flags);
}

/* a plain double sum of count numbers (a device's partial result) as a state: the sum of no number is no +0.0 */
static inline AggAcc
fsum_of_double(double sum, int64 count)
{
	AggAcc		a = {.n = count};

	if (count > 0)
		fsum_put(&a, sum);
	return a;
}

/* the sum as the double nearest to what the three bins hold */
static inline double
fsum_value_unchecked(const AggAcc *a)
{
	const unsigned flags = fsum_flags(a);
	int64		c[3];
	__int128	t;

	if (flags & SIFT_AGG_FSUM_NAN)
		return fsum_nan_sum(a);
	if ((flags & (SIFT_AGG_FSUM_PINF | SIFT_AGG_FSUM_NINF)) == (SIFT_AGG_FSUM_PINF | SIFT_AGG_FSUM_NINF))
		return sift_f8_inf_nan();
	if (flags & (SIFT_AGG_FSUM_PINF | SIFT_AGG_FSUM_NINF))
		return (flags & SIFT_AGG_FSUM_PINF) ? INFINITY : -INFINITY;
	if (fsum_top(a) < 0)
		return (flags & SIFT_AGG_FSUM_POS_ZERO) ? 0.0 : -0.0;
	fsum_cols(a, c);
	t = ((__int128) c[0] << (2 * SIFT_AGG_FSUM_BITS)) + ((__int128) c[1] << SIFT_AGG_FSUM_BITS) + c[2];
	return ldexp((double) t, SIFT_AGG_FSUM_BITS * (fsum_top(a) - 2) - 1074);
}

static inline double
fsum_value(const AggAcc *a)
{
	const double sum = fsum_value_unchecked(a);
	if (isinf(sum) && !(fsum_flags(a) & (SIFT_AGG_FSUM_PINF | SIFT_AGG_FSUM_NINF)))
		float_overflow_error();
	return sum;
}

/* How an aggregate combines: the operation is chosen once per aggregate of the statement, from its kind and the class of its argument */
typedef enum AggAccOp
{
	AGGA_NONE = 0,				/* GROUPING: no state */
	AGGA_COUNT,					/* count(*), count(x): n adds */
	AGGA_COUNT_PIECE,			/* count(DISTINCT x) of disjoint groups: v0 adds */
	AGGA_SUM_INT,				/* sum, avg of an integer or a scaled numeric: the 128-bit sum in v0, v1 and the count in n */
	AGGA_SUM_WIDE,				/* sum, avg of a derived numeric: the 192-bit sum in v0, v1, aux and the count in n (agg/ffi.h) */
	AGGA_SUM_F64,				/* sum, avg of a float: the three bins of agg/accumulator.h */
	AGGA_SUM_F64_ROW,			/* sift.agg_exact_float: the running double sum, in the order of the rows */
	AGGA_MIN_INT,
	AGGA_MAX_INT,
	AGGA_MIN_F64,
	AGGA_MAX_F64,
	AGGA_ARG_MAX,
	AGGA_ARG_MIN
} AggAccOp;

static inline double
acc_f64(const AggAcc *a)
{
	double		d;

	memcpy(&d, &a->v0, sizeof(d));
	return d;
}

/* the running sum of an AGGA_SUM_F64_ROW state: -0.0, the identity of float8pl, while it is empty (PostgreSQL's sum starts from the first row) */
static inline double
acc_f64_row(const AggAcc *a)
{
	return a->n == 0 ? -0.0 : acc_f64(a);
}

static inline void
acc_set_f64(AggAcc *a, double d)
{
	memcpy(&a->v0, &d, sizeof(d));
}

static inline SiftI128
acc_i128(const AggAcc *a)
{
	return (SiftI128) {a->v0, a->v1};
}

static inline void
acc_set_i128(AggAcc *a, SiftI128 s)
{
	a->v0 = s.lo;
	a->v1 = s.hi;
}

static inline void
sift_agg_acc_combine(AggAccOp op, SiftNanOp nan, AggAcc *d, const AggAcc *s)
{
	switch (op)
	{
		case AGGA_COUNT:
			d->n += s->n;
			d->aux += s->aux;
			break;
		case AGGA_COUNT_PIECE:
			d->v0 += s->v0;
			d->aux |= s->aux;
			break;
		case AGGA_SUM_F64:
			fsum_combine(d, s, nan);
			break;
		case AGGA_SUM_F64_ROW:
			acc_set_f64(d, sift_f8_add(nan, acc_f64_row(d), acc_f64_row(s)));
			d->n += s->n;
			d->aux += s->aux;
			break;
		case AGGA_SUM_INT:
			{
				SiftI128	x = acc_i128(d);

				sift_i128_add(&x, acc_i128(s));
				acc_set_i128(d, x);
				d->n += s->n;
				d->aux += s->aux;
			}
			break;
		case AGGA_SUM_WIDE:
			acc_wide_combine(d, s);
			break;
		case AGGA_MIN_INT:
		case AGGA_MAX_INT:
			d->aux += s->aux;
			if (s->n == 0)
				break;
			if (d->n == 0 || (op == AGGA_MIN_INT ? (int64) s->v0 < (int64) d->v0 : (int64) s->v0 > (int64) d->v0))
				d->v0 = s->v0;
			d->n += s->n;
			break;
		case AGGA_MIN_F64:
		case AGGA_MAX_F64:
			d->aux += s->aux;
			if (s->n == 0)
				break;
			if (d->n == 0 || sift_f8_takes(acc_f64(s), acc_f64(d), op == AGGA_MIN_F64))
				d->v0 = s->v0;
			d->n += s->n;
			break;
		case AGGA_ARG_MAX:
		case AGGA_ARG_MIN:
			sift_argacc_merge(&d->n, &d->v0, &d->v1, &d->aux, op == AGGA_ARG_MAX ? SIFT_ARG_MAX : SIFT_ARG_MIN, s->n, s->v0, s->v1, s->aux);
			break;
		case AGGA_NONE:
			break;
	}
}

typedef struct SiftAggPipe SiftAggPipe;

typedef struct SiftAggPipeBatch SiftAggPipeBatch;

typedef struct SiftAggKeyExpr SiftAggKeyExpr;

/* How the pairs of one row the pipe runs apart reach the groups (sift_agg_pipe_gated): a row whose values raised, or the pair of a member whose cast raised */
typedef struct SiftAggPipeGate
{
	SiftAggBatchFn reach;		/* where the pairs that reach the groups go instead of the pipe's sink (NULL: the sink) */
	void	   *reach_arg;
	void		(*raise) (const void *arg, int col);	/* a raising row: raises the error of its value col, as a pair reaches a condition of the join or the groups that read it; the expressions of the joined rows are not computed */
	void		(*raise_jexpr) (const void *arg, SiftAggPipe *p, SiftAggPipeBatch *b);	/* a raising row whose short-circuiting jexpr reads a lazy-raisable value: evaluates rewritten jexpr on joined pairs in PG order */
	const void *raise_arg;
	int			key_col[SIFT_STAR_MAX_DIMS];	/* 1 + the value of the row that raised the keys of dimension d read first, which a pair raises when it reaches the dimension (0: none) */
	bool		raise_groups;	/* the groups read a value of the row that raised, groups_col the first (else they drop the pairs) */
	int			groups_col;
	const int  *filter_col;		/* [nvec] for a raising row with FILTER-guarded reads, the raising col for spec vec v (-1: none); NULL: none */
	uint32		first[1 + SIFT_STAR_MAX_DIMS];	/* [0] the conditions of the join, [d + 1] the ON clause of dimension d: the place, from 1, of the first of them in the order they run that reads a value of the row that raised (0: none); a pair reaches it when it passes those before, which read none */
	int			first_col[1 + SIFT_STAR_MAX_DIMS];	/* the value that condition reads first, whose error the pair raises */
	ErrorData  *late_row;		/* the data exception of the function of the row (agg/unnest/cells_two.h): raised when the pair passed the conditions of the join */
	ErrorData  *exists_err;		/* the data exception of an EXISTS function with lateral dims inside EXISTS: raised at exists_stage before probing them */
	int			exists_stage;	/* main dim stage at which exists_err is raised (nmain for semi, per-test stage for test_dims) */
	const bool *joined_off;		/* [njoined] the expressions of the joined rows that read a value the pairs do not hold: NULL for them (NULL: none) */
	const bool *derive_on;		/* the derivations of the caller computed for the pairs (agg/unnest/cells_two.h; NULL: all) */
} SiftAggPipeGate;

/* An expression of the columns of the pairs (SiftAggExt.rcol): a key a dimension is probed by, or an expression of the joined rows; ps: the node, when it runs a sub-plan */
extern SiftAggKeyExpr *sift_agg_key_expr_new(MemoryContext cx, PlanState *ps, const SiftAggExt *x, Expr *e);
/* Evaluate a temporary rewritten jexpr on the active pairs of batch b (for lazy raising in exact PG short-circuit order) */
extern void sift_agg_pipe_eval_expr(SiftAggPipe *p, SiftAggPipeBatch *b, Expr *e);

struct SiftAggPipe
{
	const SiftAggSpec *spec;
	SiftAggGroup *group;
	SiftAggBatchFn sink;			/* where the batches go instead of the group: the pipe of a compute thread (agg/par/ffi.h) */
	void	   *sink_arg;
	SiftAggRows *rows;			/* a row Top-N: the pairs go to its heap, with the heap address the last fact slot holds (NULL: they go to the groups) */
	int			nfact;
	int			nslots;
	int			ndims;
	const SiftStarDim *dim[SIFT_STAR_MAX_DIMS];
	const struct SiftAggFound *found[SIFT_STAR_MAX_DIMS];	/* a dimension the found flag answers (agg/join/ffi.h): the fact rows are kept by the flag in found_slot, no table is probed */
	int			found_slot[SIFT_STAR_MAX_DIMS];
	uint32		nparts[SIFT_STAR_MAX_DIMS];	/* a dimension too big for the memory of a join is read in this many parts of its keys, one after the other */
	uint32		held;
	uint32		part[SIFT_STAR_MAX_DIMS];	/* the part of the key the current pass joins */
	int			fslot[SIFT_STAR_MAX_DIMS][SIFT_STAR_MAX_KEYS];	/* the slots of the fact keys of each dimension */
	SiftAggKeyExpr *kexpr[SIFT_STAR_MAX_DIMS][SIFT_STAR_MAX_KEYS];	/* the keys that are expressions (NULL: the slot of fslot) */
	int			pay_slot[SIFT_AGG_SERIES_DIM + 1];	/* the first payload slot of each dimension, of the expressions of the joined rows (SIFT_AGG_JOINED_DIM) and the value of the series */
	SiftAggKeyExpr *series_lo;	/* the bounds of the series of each fact row (SiftAggExt.series), whose pairs go to the dimensions; NULL: no series */
	SiftAggKeyExpr *series_hi;
	uint32	   *series_row;		/* the fact row of each pair of the series */
	SiftAggPipeBatch *series_b;
	int			njoined;
	bool		row_jexpr;
	bool	   *joined_valid;
	SiftAggKeyExpr **joined;		/* [njoined] the expressions of the joined rows */
	SiftVecType *type;			/* [nslots] */
	int16	   *typlen;			/* [nslots]: of a payload slot of SVEC_DATUM, its type's length and passing */
	bool	   *typbyval;
	SiftAggResid *resid;			/* the conditions of the join no key says, run on the pairs that went through every dimension (NULL: none) */
	int			rslot[SIFT_AGG_RESID_COLS];	/* the slot of each of their columns */
	int			resid_below[SIFT_STAR_MAX_DIMS];	/* of dimension d, the first of them, which read no dimension from d on: PostgreSQL tests them below its join (none beside a RIGHT or FULL join) */
	int		   *key_slot;		/* [nkeys] */
	int		   *arg_slot;		/* [nvec] */
	SiftVec   **keyvec;
	SiftVec   **argvec;
	uint32	   *match;
	uint16	   *fact_idx;
	uint32	   *dim_row;
	int			semi_slot;		/* the slot of the number of the fact row of each pair: only the first pair of a row that goes through every dimension and condition goes on to the groups (-1: all do) */
	uint64	   *semi_seen;		/* the rows of the batch whose pair has gone on */
	const SiftAggPipeGate *gate;	/* the gate of the row being run (sift_agg_pipe_gated), an empty one outside */
	int			pass_dim;		/* the level the conditions of the join and the semi run at: the dimensions (ndims), or the RIGHT or FULL one of an EXISTS, which the row that passed probes once */
	uint32		pre_mask;		/* bit d set: pre_match[d] names the matched row of dimension d for lvl[0] (sift_agg_pipe_run_matched) */
	const uint32 *pre_match[SIFT_STAR_MAX_DIMS];
	SiftAggPipeBatch *lvl[SIFT_STAR_MAX_DIMS + 1];
	struct SiftClause *fclause;	/* lazily bound FILTER clauses when group == NULL and a raising row reaches FILTER checks */
	MemoryContext cx;
	uint64		rows_out;
	uint64		dim_probes;		/* total active rows probed via sift_star_probe */
};

/* The types of the fact slots (SVEC_I64, SVEC_F64 or SVEC_STRVIEW); the dimensions are in place with their parts chosen */
extern SiftAggPipe *sift_agg_pipe_new(MemoryContext cx, const SiftAggSpec *spec, SiftAggGroup *group, SiftAggRows *rows, int nfact, const SiftVecType *ftype);
/* The batches of the scan that made the pipe go through it to *emit (a participant of a parallel run), which the scan no longer calls: *emit is NULL after; nothing changes when it is NULL */
extern void sift_agg_pipe_take_emit(SiftAggPipe *p, SiftAggBatchFn *emit, void **emit_arg);
/* A pipe over the dimensions, parts and slots of p, with every level made, whose batches go to sink: running it calls neither palloc nor the server, so that a compute thread may run it (the dimensions are read, never written) */
extern SiftAggPipe *sift_agg_pipe_clone(MemoryContext cx, const SiftAggPipe *p, SiftAggBatchFn sink, void *sink_arg);
/* The column the vector v of a batch is: argvec[j] is the argument of aggregate j, argvec[naggs + j] its second, then the columns of the COUNT(DISTINCT ..) rows and those of the FILTER clauses; NULL for none */
extern const SiftAggCol *sift_agg_vec_col(const SiftAggSpec *spec, int v);
/* Does key i hold a NaN as a value of its own: a numeric key (of a domain too) groups the NaN rows, a row scan orders by every key (sift_agg_vec_takes_nan for the vectors) */
extern bool sift_agg_key_takes_nan(const SiftAggSpec *spec, int i);
/* The FILTER clause (SiftAggCall.fclause) of the aggregate that takes the vector v: PostgreSQL computes its column for the rows the clause keeps only; 0 for none, or for a column of a FILTER clause */
extern int	sift_agg_vec_fclause(const SiftAggSpec *spec, int v);
/* The slot of the payload column of a dimension, of an expression of the joined rows (SIFT_AGG_JOINED_DIM) or of the value of the series (SIFT_AGG_SERIES_DIM) */
extern int	sift_agg_pipe_dim_slot(const SiftAggPipe *p, int dim, int pay);
extern void sift_agg_pipe_semi_reset(SiftAggPipe *p);
/* One batch of the fact side: fact[i] is slot i; bs gives its rows. The vectors must live until the call returns */
extern void sift_agg_pipe_run(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs);
/* run(arg) runs batches of one row through the pipe gated by g; the pipe is as it was after, even when run raises */
extern void sift_agg_pipe_gated(SiftAggPipe *p, const SiftAggPipeGate *g, void (*run) (void *), void *arg);
/* sift_agg_pipe_run of one batch gated by g */
extern void sift_agg_pipe_run_gated(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs, const SiftAggPipeGate *g);
/* The fact side has ended: the rows of the dimensions of a RIGHT or FULL join that no row matched go through the dimensions after them, with a NULL fact side */
extern void sift_agg_pipe_finish(SiftAggPipe *p);
/* The rows of dim, a table of dimension d of a RIGHT or FULL join, that no row matched go through the dimensions after d, with a NULL fact side */
extern void sift_agg_pipe_unmatched(SiftAggPipe *p, int d, const SiftStarDim *dim);

/* Raising input column per FILTER-gated or FILTER-clause vector, or NULL when no such vector raises */
static inline int *
sift_agg_pipe_filter_raising(const SiftAggPipe *p, int (*slot_fn) (void *, int), void *arg)
{
	const SiftAggSpec *spec = p->spec;
	const int	fvec = sift_agg_spec_fvec(spec), nvec = sift_agg_spec_nvec(spec);
	int		   *fcol = NULL;

	if (spec->nfilters == 0)
		return NULL;
	for (int j = 0; j < nvec; j++)
	{
		int			col;

		if ((j < fvec && sift_agg_vec_fclause(spec, j) == 0) || p->arg_slot[j] < 0)
			continue;
		col = slot_fn(arg, p->arg_slot[j]);
		if (col < 0)
			continue;
		if (fcol == NULL)
		{
			fcol = palloc(nvec * sizeof(int));
			for (int k = 0; k < nvec; k++)
				fcol[k] = -1;
		}
		fcol[j] = col;
	}
	return fcol;
}

#endif	/* SIFT_AGG_ACCUMULATOR_H */
