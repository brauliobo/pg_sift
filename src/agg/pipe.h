/*
 * agg/pipe.h - what a batch of the fact table goes through between the scan and the groups when the statement joins it to small relations: for each dimension (agg/star/star.h) the rows
 * of the batch are looked up, the rows an inner join does not keep leave the mask, and the payload columns the keys and aggregates read are gathered into vectors of the batch. A dimension
 * that holds a key more than once makes a batch of (fact row, dimension row) pairs of its own, which goes on to the next dimension and then to the groups; so does the unnest of
 * col/f2/agg/unnest/run.c with its pairs of (row, element).
 *
 * The vectors of a batch are numbered: the slots of the fact side (the columns of the scan, and the element of an unnest) first, then the payload columns of the dimensions in the order of the
 * spec, then the expressions of the joined rows (SiftAggExt.jexpr), which PostgreSQL's evaluator computes after the last dimension. A key or an argument of the spec is one of them (key_slot,
 * arg_slot; -1: none, a count(*)).
 */
#ifndef SIFT_AGG_PIPE_H
#define SIFT_AGG_PIPE_H

#include "postgres.h"

#include "nodes/execnodes.h"

#include "agg/acc_type.h"
#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/join/lookup.h"
#include "agg/star/star.h"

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
	ErrorData  *late_row;		/* the data exception of the function of the row (agg/unnest/pairs.h): raised when the pair passed the conditions of the join */
	ErrorData  *exists_err;		/* the data exception of an EXISTS function with lateral dims inside EXISTS: raised at exists_stage before probing them */
	int			exists_stage;	/* main dim stage at which exists_err is raised (nmain for semi, per-test stage for test_dims) */
	const bool *joined_off;		/* [njoined] the expressions of the joined rows that read a value the pairs do not hold: NULL for them (NULL: none) */
	const bool *derive_on;		/* the derivations of the caller computed for the pairs (agg/unnest/pairs.h; NULL: all) */
} SiftAggPipeGate;

/* A pair of a raising row the gate runs may reach the value: a condition of the join or the groups read it */
extern bool sift_agg_gate_reads(const SiftAggPipeGate *g);

/* An expression of the columns of the pairs (SiftAggExt.rcol): a key a dimension is probed by, or an expression of the joined rows; ps: the node, when it runs a sub-plan */
extern SiftAggKeyExpr *sift_agg_key_expr_new(MemoryContext cx, PlanState *ps, const SiftAggExt *x, Expr *e);
extern void sift_agg_key_expr_reset(SiftAggKeyExpr *ke);
/* Evaluate a temporary rewritten jexpr on the active pairs of batch b (for lazy raising in exact PG short-circuit order) */
extern void sift_agg_pipe_eval_expr(SiftAggPipe *p, SiftAggPipeBatch *b, Expr *e);

struct SiftAggPipe
{
	const SiftAggSpec *spec;
	SiftAggGroup *group;
	SiftAggBatchFn sink;			/* where the batches go instead of the group: the pipe of a compute thread (agg/par/star.h) */
	void	   *sink_arg;
	SiftAggRows *rows;			/* a row Top-N: the pairs go to its heap, with the heap address the last fact slot holds (NULL: they go to the groups) */
	int			nfact;
	int			nslots;
	int			ndims;
	const SiftStarDim *dim[SIFT_STAR_MAX_DIMS];
	const struct SiftAggFound *found[SIFT_STAR_MAX_DIMS];	/* a dimension the found flag answers (agg/join/found.h): the fact rows are kept by the flag in found_slot, no table is probed */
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
/* An EXISTS over the elements: slot is the number of the fact row of each pair, and each batch of rows starts with sift_agg_pipe_semi_reset. A last dimension of a RIGHT or FULL join
 * is probed by the row once its pair passed: the conditions of the join must not read it (the planner keeps them below it) */
extern void sift_agg_pipe_semi(SiftAggPipe *p, int slot);
extern void sift_agg_pipe_semi_reset(SiftAggPipe *p);
/* One batch of the fact side: fact[i] is slot i; bs gives its rows. The vectors must live until the call returns */
extern void sift_agg_pipe_run(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs);
/* run(arg) runs batches of one row through the pipe gated by g; the pipe is as it was after, even when run raises */
extern void sift_agg_pipe_gated(SiftAggPipe *p, const SiftAggPipeGate *g, void (*run) (void *), void *arg);
/* sift_agg_pipe_run of one batch gated by g */
extern void sift_agg_pipe_run_gated(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs, const SiftAggPipeGate *g);
/* As sift_agg_pipe_run, with the rows of each dimension d in pre_mask (a key at most once, no part, no ON condition) that the caller found: pre_match[d][r] for fact row r (0: none) */
extern void sift_agg_pipe_run_matched(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs, uint32 pre_mask, const uint32 *const *pre_match);
/*
 * The cells of a pre-aggregate bs keeps, a batch of the fact side that skips the dimensions: fact[i] is slot i, acc[c * naggs + j] the state of aggregate j of cell c (sift_agg_group_update_cells).
 * A pipe with dimensions takes them only from rows the caller proved join each dimension once, of which the statement reads nothing (agg/unnest/cells.h)
 */
extern void sift_agg_pipe_cells(SiftAggPipe *p, SiftVec *const *fact, const SiftBatchSel *bs, const AggAcc *acc);
/* The distinct values of a pre-aggregate bs keeps for COUNT(DISTINCT) aggregate agg, with FILTER columns from fact and value vector dist_arg */
extern void sift_agg_pipe_dist_cells(SiftAggPipe *p, int agg, SiftVec *const *fact, const SiftBatchSel *bs, SiftVec *dist_arg);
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

#endif							/* SIFT_AGG_PIPE_H */
