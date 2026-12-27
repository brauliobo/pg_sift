#ifndef SIFT_AGG_ACCUMULATOR_H
#define SIFT_AGG_ACCUMULATOR_H
extern void (*const sift_vtbl_agg_exec_host[])(void);
extern void (*const sift_vtbl_agg_exec_host_pg[])(void);
extern void (*const sift_vtbl_agg_plan_host_pg[])(void);
#include <math.h>
#include "utils/float.h"
#include "agg/ffi.h"
#include "core/ffi.h"
#include "core/host.h"
#include "agg/planning.h"
#include "agg/vec.h"
typedef enum SiftArgDir
{
	SIFT_ARG_MAX,
	SIFT_ARG_MIN
} SiftArgDir;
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
#include "agg/expr/pg.h"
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
static inline double
fsum_nan_sum(const AggAcc *a)
{
	return fsum_count(a) == 1 ? fsum_nan(a) : sift_f8_quiet(fsum_nan(a));
}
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
static inline void
fsum_add(AggAcc *a, double x, SiftNanOp op)
{
	if (!fsum_has_nan(a))
		fsum_put(a, x);
	else if (isnan(x))
		fsum_set_nan(a, sift_nan_fold(op, fsum_nan_sum(a), x));
}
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
extern SiftAggKeyExpr *sift_agg_key_expr_new(MemoryContext cx, PlanState *ps, const SiftAggExt *x, Expr *e);
#define sift_agg_pipe_eval_expr ((void (*)(SiftAggPipe *p, SiftAggPipeBatch *b, Expr *e)) sift_vtbl_agg_exec_host_pg[62])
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
#define sift_agg_pipe_new ((SiftAggPipe *(*)(MemoryContext cx, const SiftAggSpec *spec, SiftAggGroup *group, SiftAggRows *rows, int nfact, const SiftVecType *ftype)) sift_vtbl_agg_exec_host_pg[64])
extern void sift_agg_pipe_take_emit(SiftAggPipe *p, SiftAggBatchFn *emit, void **emit_arg);
#define sift_agg_pipe_clone ((SiftAggPipe *(*)(MemoryContext cx, const SiftAggPipe *p, SiftAggBatchFn sink, void *sink_arg)) sift_vtbl_agg_exec_host_pg[61])
#define sift_agg_vec_col ((const SiftAggCol *(*)(const SiftAggSpec *spec, int v)) sift_vtbl_agg_plan_host_pg[305])
extern bool sift_agg_key_takes_nan(const SiftAggSpec *spec, int i);
#define sift_agg_vec_fclause ((int (*)(const SiftAggSpec *spec, int v)) sift_vtbl_agg_plan_host_pg[306])
#define sift_agg_pipe_dim_slot ((int (*)(const SiftAggPipe *p, int dim, int pay)) sift_vtbl_agg_plan_host_pg[200])
extern void sift_agg_pipe_semi_reset(SiftAggPipe *p);
#define sift_agg_pipe_run ((void (*)(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs)) sift_vtbl_agg_exec_host_pg[65])
extern void sift_agg_pipe_gated(SiftAggPipe *p, const SiftAggPipeGate *g, void (*run) (void *), void *arg);
extern void sift_agg_pipe_run_gated(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs, const SiftAggPipeGate *g);
extern void sift_agg_pipe_finish(SiftAggPipe *p);
extern void sift_agg_pipe_unmatched(SiftAggPipe *p, int d, const SiftStarDim *dim);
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
#include "core/cachebudget.h"
#include "core/limits.h"
typedef struct SiftDistinctU64 SiftDistinctU64;
typedef struct SiftDu64G SiftDu64G;
#ifdef SIFT_TESTING
typedef struct SiftDuStats
{
	uint64		fused;
	uint64		converted;
	uint64		finished;
	uint64		accepted;
	uint64		buckets;
	uint64		largest;
	uint64		retained;
	uint64		allocated;
	uint64		used;
	uint64		peak;
	uint64		visits;
	uint64		probes;
	uint64		comparisons;
	uint64		sort_bound;
	uint64		sorted;
	uint64		emitted;
} SiftDuStats;
extern SiftDuStats sift_du_stats;
#endif
typedef struct SiftTieredSet SiftTieredSet;
typedef struct SiftDistinct SiftDistinct;
typedef SiftBytes SiftDistinctKey;
extern bytea *sift_distinct_numeric_wire(Datum d);
#define SIFT_DIST_CACHE_BYTES	64
typedef struct SiftDistCache
{
	uint64		hash;
	uint32		tag;
	uint32		len1;
	uint8		bytes[SIFT_DIST_CACHE_BYTES];
} SiftDistCache;
#define SIFT_FUSED_MAX_ARMS		64
typedef struct SiftFusedDistinct SiftFusedDistinct;
typedef void (*SiftFusedVisitFn) (void *arg, uint32 gid, uint64 val, uint64 mask);
typedef struct SiftFusedIter
{
	uint32		bucket;
	size_t		idx;
	bool		drain;
} SiftFusedIter;
#define sift_fused_create_ex ((SiftFusedDistinct *(*)(MemoryContext cx, uint64 budget_bytes, uint64 radix_cap)) sift_vtbl_agg_exec_host[8])
#define sift_fused_set_stats ((void (*)(SiftFusedDistinct *f, void *stats)) sift_vtbl_agg_exec_host[14])
#define FUSED_RADIX_CAP (UINT64CONST(1) << 16)
static inline SiftFusedDistinct *
sift_fused_create(MemoryContext cx, uint64 budget_bytes)
{
	SiftFusedDistinct *f = sift_fused_create_ex(cx, budget_bytes, sift_limit(dist_fused_radix, FUSED_RADIX_CAP));
#ifdef SIFT_TESTING
	sift_fused_set_stats(f, &sift_du_stats);
#endif
	return f;
}
extern void sift_fused_set_budget(SiftFusedDistinct *f, uint64 budget_bytes);
extern uint32 sift_fused_add_batch(SiftFusedDistinct *f, const uint32 *gids, const uint64 *vals, const uint64 *masks, uint32 n);
extern void sift_fused_iter_init(SiftFusedDistinct *f, SiftFusedIter *it, bool drain);
#define sift_fused_iter_init_ex ((void (*)(SiftFusedDistinct *f, SiftFusedIter *it, bool drain, uint64 final_scratch_limit)) sift_vtbl_agg_exec_host[11])
#define sift_fused_iter_next ((bool (*)(SiftFusedDistinct *f, SiftFusedIter *it, uint32 *gid, uint64 *val, uint64 *mask)) sift_vtbl_agg_exec_host[12])
extern void sift_fused_free(SiftFusedDistinct *f);
static inline void
sift_fused_each(SiftFusedDistinct *f, SiftFusedVisitFn fn, void *arg)
{
	SiftFusedIter it;
	uint32		gid;
	uint64		val;
	uint64		mask;
	sift_phase_visit(sift_resource_id(agg_distinct_reduce, fused_each_visits, count));
	sift_fused_iter_init_ex(f, &it, false, (uint64) sift_limit(dist_final_scratch, PG_UINT32_MAX));
	while (sift_fused_iter_next(f, &it, &gid, &val, &mask))
		fn(arg, gid, val, mask);
}
#include "nodes/pg_list.h"
#include "core/scan_types.h"
#include "nodes/plannodes.h"
#include "optimizer/clauses.h"
#include "utils/rel.h"
struct SiftAggSpec;
struct SiftAggQualSet;
struct SiftAggFuseCohort;
typedef struct SiftAggFuseArm
{
	void	   *owner;			/* the node of the arm, its PlanState first */
	Oid			indexoid;
	bool		is_table;		/* the arm scans a sift_table directly (no index) */
	int			nparts;			/* partitioned table source count (0: non-partitioned) */
	uint64		parts_sig;		/* hash of partition OIDs and is_table flags */
	const void *snap;			/* compared as a pointer: the arms of one statement share the snapshot of its estate */
	uint64		scan_sig;		/* of the scan keys: equal signatures are equal keys */
	bool		ordered;		/* the arm reads its rows in the order of the index */
	bool		unnest;			/* the arm unnests an array of the rows: it shares a pass only with arms that unnest too (SiftJsonbOps.unnest_arms) */
	bool		parallel;		/* a parallel-aware node */
	bool		param_exec;		/* depends on a parameter another node sets: it scans again for each value */
	bool		cube_served;	/* reads a pre-aggregate, which is cheaper than any shared pass */
	bool		dependency;		/* a Sift aggregate reads this arm as a child or CTE producer */
	bool		started;
	bool		detached;
	uint8		raise_mask;		/* bitmask of execution-time raising classes (FUSE_RAISE_*) */
	SiftScanSpans key_set;
	SiftF2TimeWin time_win;
	int			lead_att;		/* the lead key column as the index numbers it, 0 when the arm has none to unite */
	List	   *quals;			/* the quals of the scan of the arm */
	List	   *jsonqual;		/* its quals on the keys of jsonb documents (SiftAggSpec.jsonqual): a pass applies the leader's, so the arms of one have equal ones */
	struct SiftAggQualSet *qset;	/* the same quals by hash (agg/fuse/keys.c) */
	const struct SiftAggSpec *spec;	/* the spec of the node */
	bool		(*may_union) (const struct SiftAggFuseArm *lead, const struct SiftAggFuseArm *other);	/* NULL: arms of other keys fuse by their key sets alone */
	struct SiftAggFuseCohort *cohort;
} SiftAggFuseArm;
typedef struct SiftAggFuseCohort
{
	int			narms;
	bool		same_keys;		/* every arm has the scan keys of the leader */
	SiftScanSpans union_keys;
	SiftF2TimeWin union_time;
	uint64		granules_scanned;
	uint64		granules_pruned;
	uint64		rows_shared_vetted;
	SiftAggBudget budget;
	bool		ran;
	SiftAggFuseArm *arms[FLEXIBLE_ARRAY_MEMBER];	/* the leader first */
} SiftAggFuseCohort;
typedef struct SiftAggFuseReg
{
	List	   *arms;			/* of SiftAggFuseArm *, in the memory of the query */
} SiftAggFuseReg;
typedef struct SiftAggFuseRunScope
{
	struct SiftAggFuseRunScope *prev;
	const EState *estate;
	bool		bounded;
} SiftAggFuseRunScope;
extern bool sift_agg_fuse_run_active(void);
extern void sift_agg_fuse_run_enter(SiftAggFuseRunScope *scope, const EState *estate, bool bounded);
extern void sift_agg_fuse_run_leave(const SiftAggFuseRunScope *scope);
extern SiftAggFuseReg *sift_agg_fuse_reg(EState *estate);
extern void sift_agg_fuse_arm_add(EState *estate, SiftAggFuseArm *arm);
extern bool sift_agg_fuse_const_params(EState *estate, const Plan *arm_plan);
extern SiftAggFuseCohort *sift_agg_fuse_lead(EState *estate, SiftAggFuseArm *arm, bool shared_keys_only, bool explain_only);
extern bool sift_agg_fuse_keep(SiftAggFuseCohort *c, const Bitmapset *keep);
struct ExplainState;
extern void sift_agg_fuse_explain(const SiftAggFuseArm *arm, struct ExplainState *es);
typedef struct SiftAggFuseOps
{
	uint16		(*arm_mask) (void *ctx, int arm, const uint64 *live, uint64 *out);
	void		(*consume) (void *ctx, int arm, const uint64 *mask, uint16 n_active);
} SiftAggFuseOps;
extern int	sift_agg_fuse_dispatch(SiftAggFuseCohort *c, const SiftAggFuseOps *ops, void *ctx, const uint64 *live, uint16 n_live);
typedef struct PlanRaiseWalk
{
	EState	   *estate;
	const PlannedStmt *planned;
	uint8		target_mask;
	bool		reject_volatile;
	bool		allow_cte_subplan;
	Bitmapset  *visiting;
	uint8	   *sub_memo;		/* per subplan: 0x10/0x20 = valid/raises for mask 0; 0x01/0x02 = valid/raises for target_mask */
} PlanRaiseWalk;
static inline bool
sift_agg_fuse_expr_may_raise(PlannerInfo *root, const Node *n)
{
	if (n == NULL)
		return false;
	return root != NULL ? agg_planned_expr_may_raise(root, unconstify(Node *, n)) :
		(agg_node_may_raise(unconstify(Node *, n)) || contain_subplans(unconstify(Node *, n)));
}
static inline bool
sift_agg_fuse_virtual_expr_may_raise(PlannerInfo *root, const Node *n)
{
	return n != NULL && agg_planned_virtual_expr_may_raise_opt(root, unconstify(Node *, n), false);
}
extern bool sift_agg_fuse_session_dependent(PlanState *arm);
extern bool sift_agg_fuse_spec_may_raise(const SiftAggSpec *spec, uint8 target_raise_mask, bool *skip_kids);
extern bool sift_agg_fuse_probe_spec_may_raise(const SiftAggSpec *spec, const struct SiftAggScanSrc *fact);
extern bool sift_agg_fuse_plan_may_raise(PlanRaiseWalk *w, const Plan *plan, uint8 target_raise_mask);
extern bool sift_agg_fuse_plan_exec_unconditional(PlanRaiseWalk *w, const Plan *plan, const Plan *target, uint8 target_raise_mask, bool check_siblings);
struct SiftAggScanSrc;
extern bool sift_agg_fuse_cursor_exec(const EState *estate, int eflags);
extern bool sift_agg_fuse_arm_ok(const SiftAggSpec *spec, const struct SiftAggScanSrc *sources, int nsources, PlanState *arm, int eflags, uint8 *raise_mask_out);
extern void sift_agg_fuse_describe(SiftAggFuseArm *arm, Relation rel, bool is_table, const SiftAggSpec *spec);
extern ScanKey sift_agg_fuse_prep_pass(SiftAggFuseCohort *c, SiftAggScanArm *arms, PlanState *ps, MemoryContext cx, const struct SiftAggScanSrc *src, bool is_part, int *nkeys);
extern bool sift_agg_fuse_gates_fit(const SiftAggFuseCohort *cohort);
#endif /* SIFT_AGG_ACCUMULATOR_H */
