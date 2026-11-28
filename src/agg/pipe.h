/*
 * agg/pipe.h - what a batch of the fact table goes through between the scan and the groups when the statement joins it to small relations: for each dimension (agg/star/star.h) the rows
 * of the batch are looked up, the rows an inner join does not keep leave the mask, and the payload columns the keys and aggregates read are gathered into vectors of the batch. A dimension
 * that holds a key more than once makes a batch of (fact row, dimension row) pairs of its own, which goes on to the next dimension and then to the groups; so does the unnest of
 * v6_unnest_run.c with its pairs of (row, element).
 *
 * The vectors of a batch are numbered: the slots of the fact side (the columns of the scan, and the element of an unnest) first, then the payload columns of the dimensions in the order of the
 * spec, then the expressions of the joined rows (SiftV6Ext.jexpr), which PostgreSQL's evaluator computes after the last dimension. A key or an argument of the spec is one of them (key_slot,
 * arg_slot; -1: none, a count(*)).
 */
#ifndef SIFT_AGG_V6_PIPE_H
#define SIFT_AGG_V6_PIPE_H

#include "postgres.h"

#include "nodes/execnodes.h"

#include "agg/acc_type.h"
#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/join/lookup.h"
#include "agg/star/star.h"

typedef struct SiftV6PipeBatch SiftV6PipeBatch;

typedef struct SiftV6KeyExpr SiftV6KeyExpr;

/* An expression of the columns of the pairs (SiftV6Ext.rcol): a key a dimension is probed by, or an expression of the joined rows; ps: the node, when it runs a sub-plan */
extern SiftV6KeyExpr *sift_v6_key_expr_new(MemoryContext cx, PlanState *ps, const SiftV6Ext *x, Expr *e);

typedef struct SiftV6Pipe
{
	const SiftV6Spec *spec;
	SiftV6Group *group;
	SiftV6BatchFn sink;			/* where the batches go instead of the group: the pipe of a compute thread (agg/par/star.h) */
	void	   *sink_arg;
	SiftV6Rows *rows;			/* a row Top-N: the pairs go to its heap, with the heap address the last fact slot holds (NULL: they go to the groups) */
	int			nfact;
	int			nslots;
	int			ndims;
	const SiftStarDim *dim[SIFT_STAR_MAX_DIMS];
	const struct SiftV6Found *found[SIFT_STAR_MAX_DIMS];	/* a dimension the found flag answers (agg/join/found.h): the fact rows are kept by the flag in found_slot, no table is probed */
	int			found_slot[SIFT_STAR_MAX_DIMS];
	uint32		nparts[SIFT_STAR_MAX_DIMS];	/* a dimension too big for the memory of a join is read in this many parts of its keys, one after the other */
	uint32		part[SIFT_STAR_MAX_DIMS];	/* the part of the key the current pass joins */
	int			fslot[SIFT_STAR_MAX_DIMS][SIFT_STAR_MAX_KEYS];	/* the slots of the fact keys of each dimension */
	SiftV6KeyExpr *kexpr[SIFT_STAR_MAX_DIMS][SIFT_STAR_MAX_KEYS];	/* the keys that are expressions (NULL: the slot of fslot) */
	int			pay_slot[SIFT_V6_SERIES_DIM + 1];	/* the first payload slot of each dimension, of the expressions of the joined rows (SIFT_V6_JOINED_DIM) and the value of the series */
	SiftV6KeyExpr *series_lo;	/* the bounds of the series of each fact row (SiftV6Ext.series), whose pairs go to the dimensions; NULL: no series */
	SiftV6KeyExpr *series_hi;
	uint32	   *series_row;		/* the fact row of each pair of the series */
	SiftV6PipeBatch *series_b;
	int			njoined;
	SiftV6KeyExpr **joined;		/* [njoined] the expressions of the joined rows */
	SiftVecType *type;			/* [nslots] */
	int16	   *typlen;			/* [nslots]: of a payload slot of SVEC_DATUM, its type's length and passing */
	bool	   *typbyval;
	SiftV6Resid *resid;			/* the conditions of the join no key says, run on the pairs that went through every dimension (NULL: none) */
	int			rslot[SIFT_V6_RESID_COLS];	/* the slot of each of their columns */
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
	int			pass_dim;		/* the level the conditions of the join and the semi run at: the dimensions (ndims), or the RIGHT or FULL one of an EXISTS, which the row that passed probes once */
	SiftV6PipeBatch *lvl[SIFT_STAR_MAX_DIMS + 1];
	MemoryContext cx;
	uint64		rows_out;
} SiftV6Pipe;

/* The types of the fact slots (SVEC_I64, SVEC_F64 or SVEC_STRVIEW); the dimensions are in place with their parts chosen */
extern SiftV6Pipe *sift_v6_pipe_new(MemoryContext cx, const SiftV6Spec *spec, SiftV6Group *group, SiftV6Rows *rows, int nfact, const SiftVecType *ftype);
/* The batches of the scan that made the pipe go through it to *emit (a participant of a parallel run), which the scan no longer calls: *emit is NULL after; nothing changes when it is NULL */
extern void sift_v6_pipe_take_emit(SiftV6Pipe *p, SiftV6BatchFn *emit, void **emit_arg);
/* A pipe over the dimensions, parts and slots of p, with every level made, whose batches go to sink: running it calls neither palloc nor the server, so that a compute thread may run it (the dimensions are read, never written) */
extern SiftV6Pipe *sift_v6_pipe_clone(MemoryContext cx, const SiftV6Pipe *p, SiftV6BatchFn sink, void *sink_arg);
/* The column the vector v of a batch is: argvec[j] is the argument of aggregate j, argvec[naggs + j] its second, then the columns of the COUNT(DISTINCT ..) rows and those of the FILTER clauses; NULL for none */
extern const SiftV6Col *sift_v6_vec_col(const SiftV6Spec *spec, int v);
/* The FILTER clause (SiftV6Agg.fclause) of the aggregate that takes the vector v: PostgreSQL computes its column for the rows the clause keeps only; 0 for none, or for a column of a FILTER clause */
extern int	sift_v6_vec_fclause(const SiftV6Spec *spec, int v);
/* The slot of the payload column of a dimension, of an expression of the joined rows (SIFT_V6_JOINED_DIM) or of the value of the series (SIFT_V6_SERIES_DIM) */
extern int	sift_v6_pipe_dim_slot(const SiftV6Pipe *p, int dim, int pay);
/* An EXISTS over the elements: slot is the number of the fact row of each pair, and each batch of rows starts with sift_v6_pipe_semi_reset. A last dimension of a RIGHT or FULL join
 * is probed by the row once its pair passed: the conditions of the join must not read it (the planner keeps them below it) */
extern void sift_v6_pipe_semi(SiftV6Pipe *p, int slot);
extern void sift_v6_pipe_semi_reset(SiftV6Pipe *p);
/* One batch of the fact side: fact[i] is slot i; bs gives its rows. The vectors must live until the call returns */
extern void sift_v6_pipe_run(SiftV6Pipe *p, SiftVec *const *fact, SiftBatchSel *bs);
/* The cells of a pre-aggregate bs keeps, a batch of the fact side with no dimension: fact[i] is slot i, acc[c * naggs + j] the state of aggregate j of cell c (sift_v6_group_update_cells) */
extern void sift_v6_pipe_cells(SiftV6Pipe *p, SiftVec *const *fact, const SiftBatchSel *bs, const V6Acc *acc);
/* The fact side has ended: the rows of the dimensions of a RIGHT or FULL join that no row matched go through the dimensions after them, with a NULL fact side */
extern void sift_v6_pipe_finish(SiftV6Pipe *p);
/* The rows of dim, a table of dimension d of a RIGHT or FULL join, that no row matched go through the dimensions after d, with a NULL fact side */
extern void sift_v6_pipe_unmatched(SiftV6Pipe *p, int d, const SiftStarDim *dim);

#endif							/* SIFT_AGG_V6_PIPE_H */
