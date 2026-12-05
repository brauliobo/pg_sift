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

typedef struct SiftAggPipeBatch SiftAggPipeBatch;

typedef struct SiftAggKeyExpr SiftAggKeyExpr;

/* An expression of the columns of the pairs (SiftAggExt.rcol): a key a dimension is probed by, or an expression of the joined rows; ps: the node, when it runs a sub-plan */
extern SiftAggKeyExpr *sift_agg_key_expr_new(MemoryContext cx, PlanState *ps, const SiftAggExt *x, Expr *e);

typedef struct SiftAggPipe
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
	uint32		part[SIFT_STAR_MAX_DIMS];	/* the part of the key the current pass joins */
	int			fslot[SIFT_STAR_MAX_DIMS][SIFT_STAR_MAX_KEYS];	/* the slots of the fact keys of each dimension */
	SiftAggKeyExpr *kexpr[SIFT_STAR_MAX_DIMS][SIFT_STAR_MAX_KEYS];	/* the keys that are expressions (NULL: the slot of fslot) */
	int			pay_slot[SIFT_AGG_SERIES_DIM + 1];	/* the first payload slot of each dimension, of the expressions of the joined rows (SIFT_AGG_JOINED_DIM) and the value of the series */
	SiftAggKeyExpr *series_lo;	/* the bounds of the series of each fact row (SiftAggExt.series), whose pairs go to the dimensions; NULL: no series */
	SiftAggKeyExpr *series_hi;
	uint32	   *series_row;		/* the fact row of each pair of the series */
	SiftAggPipeBatch *series_b;
	int			njoined;
	SiftAggKeyExpr **joined;		/* [njoined] the expressions of the joined rows */
	SiftVecType *type;			/* [nslots] */
	int16	   *typlen;			/* [nslots]: of a payload slot of SVEC_DATUM, its type's length and passing */
	bool	   *typbyval;
	SiftAggResid *resid;			/* the conditions of the join no key says, run on the pairs that went through every dimension (NULL: none) */
	uint32		held;			/* the dimensions (bit d) whose rows no fact row matched a later pass sends: sift_agg_pipe_finish keeps them */
	int			rslot[SIFT_AGG_RESID_COLS];	/* the slot of each of their columns */
	int		   *key_slot;		/* [nkeys] */
	int		   *arg_slot;		/* [nvec] */
	SiftVec   **keyvec;
	SiftVec   **argvec;
	uint32	   *match;
	uint16	   *fact_idx;
	uint32	   *dim_row;
	int			semi_slot;		/* the slot of the number of the fact row of each pair: only the first pair of a row that goes through every dimension and condition goes on to the groups (-1: all do) */
	uint64	   *semi_seen;		/* the rows of the batch whose pair has gone on */
	ErrorData  *late_row;		/* the data exception of the function of an EXISTS of the row of the pair being run: raised when the pair reaches the conditions of the join */
	bool		raising;		/* the row being run raises its error when it reaches the groups (sift_agg_pipe_run_raising): the expressions of the joined rows are not computed for it */
	uint32		raise_conds;	/* ... or a condition that reads the value that raised: bit 0 the conditions of the join, bit d + 1 the ON clause of dimension d */
	int			pass_dim;		/* the level the conditions of the join and the semi run at: the dimensions (ndims), or the RIGHT or FULL one of an EXISTS, which the row that passed probes once */
	int			pre_dim;		/* the dimension whose rows pre_match names for the rows of the fact batch (sift_agg_pipe_run_matched; -1: every dimension is probed) */
	const uint32 *pre_match;
	SiftAggPipeBatch *lvl[SIFT_STAR_MAX_DIMS + 1];
	MemoryContext cx;
	uint64		rows_out;
} SiftAggPipe;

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
/* One batch of a row whose read raised: reach raises its error if a pair of the row reaches the groups, before the expressions of the joined rows PostgreSQL computes with the value, or reaches
 * a condition of conds (SiftAggPipe.raise_conds) that reads it; the batches go to the pipe's own sink after, even when reach raises */
extern void sift_agg_pipe_run_raising(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs, uint32 conds, SiftAggBatchFn reach, void *reach_arg);
/* As sift_agg_pipe_run, with the rows of dimension d (a key at most once, no part, no ON condition) that the caller found: match[r] for fact row r (0: none). The dimensions a batch of pairs
 * reaches d through are probed as usual */
extern void sift_agg_pipe_run_matched(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs, int d, const uint32 *match);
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

#endif							/* SIFT_AGG_PIPE_H */
