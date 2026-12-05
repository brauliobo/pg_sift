/*
 * agg/unnest/pairs.h - the pairs of (row, element) of a LATERAL unnest as the batches of a pipe (agg/pipe.h): the columns of the row beside the columns of the element, gathered by the pairs
 * that agg/unnest/unnest.h made. Pure C: the run of the leader and the compute threads (agg/par/unnest.h) make their pairs the same way.
 */
#ifndef SIFT_AGG_UNNEST_PAIRS_H
#define SIFT_AGG_UNNEST_PAIRS_H

#include "postgres.h"

#include "agg/gather.h"
#include "agg/pipe.h"
#include "agg/unnest/unnest.h"

#define SIFT_UN_ELEMS_MAX	16

typedef struct SiftUnPairs SiftUnPairs;

/* Pairs for pipe, whose fact slots are the ncols columns of the row and then the nel columns of the element (their types are those of the pipe); the columns of the element in the bits of eused are the ones the pairs gather */
extern SiftUnPairs *sift_un_pairs_new(MemoryContext cx, SiftAggPipe *pipe, int ncols, int nel, uint32 eused);
/* The index lists of the next pairs, SIFT_VEC_LEN of them at most: what sift_unnest_expand fills */
extern uint32 *sift_un_pairs_pidx(SiftUnPairs *p);
extern uint32 *sift_un_pairs_eidx(SiftUnPairs *p);
/* The m pairs of pidx and eidx (SIFT_GATHER_NONE: a NULL element) into the pipe: fact the columns of the rows, elems the columns of the element */
extern void sift_un_pairs_emit(SiftUnPairs *p, const SiftVec *fact, const SiftVec *elems, uint32 m);

/* The inputs of the derivations of the pairs of a run: derivation k reads the nin[k] slots in[k], where the slots ncols .. ncols + nel are the columns of the element and ncols + nel + j derivation j */
typedef struct SiftUnDeriveIns
{
	int			ncols;
	int			nel;
	int			nderive;
	int			nin[SIFT_AGG_MAX_DERIVE];
	const int  *in[SIFT_AGG_MAX_DERIVE];
} SiftUnDeriveIns;

/* on[k]: derivation k is computed for the pair of a row whose read raised (SiftAggPipe.late_row), which goes through the join only to raise its error: a key of a dimension or a condition of the
 * join reads it, or a derivation they read does */
extern void sift_un_derive_joined(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, bool *on);
/* on[k]: derivation k is computed for the pair of a member whose cast raised: it reads no late column of the element e, nor a derivation that does, as PostgreSQL computes those with the cast */
extern void sift_un_derive_unlate(const SiftAggXElem *e, const SiftUnDeriveIns *di, bool *on);

#endif							/* SIFT_AGG_UNNEST_PAIRS_H */
