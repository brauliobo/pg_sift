/*
 * agg/unnest/pairs.h - the pairs of (row, element) of a LATERAL unnest as the batches of a pipe (agg/pipe.h): the columns of the row beside the columns of the element, gathered by the pairs
 * that agg/unnest/unnest.h made. Pure C: the run of the leader and the compute threads (agg/par/unnest.h) make their pairs the same way.
 */
#ifndef SIFT_AGG_UNNEST_PAIRS_H
#define SIFT_AGG_UNNEST_PAIRS_H

#include "postgres.h"

#include "agg/acc.h"
#include "agg/expr/pg.h"
#include "agg/gather.h"
#include "agg/pipe.h"
#include "agg/unnest/unnest.h"

#define SIFT_UN_BATCH		1024
#define SIFT_UN_ELEMS_MAX	16

typedef struct SiftUnPairs SiftUnPairs;

/* Pairs for pipe, whose fact slots are the ncols columns of the row and then the nel columns of the element (their types are those of the pipe); the columns of the element in the bits of eused are the ones the pairs gather */
extern SiftUnPairs *sift_un_pairs_new(MemoryContext cx, SiftAggPipe *pipe, int ncols, int nel, uint32 eused);
/* The index lists of the next pairs, SIFT_UN_BATCH of them at most: what sift_unnest_expand fills */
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
	const SiftAggXElem *late_elem;
	int			nin[SIFT_AGG_MAX_DERIVE];
	const int  *in[SIFT_AGG_MAX_DERIVE];
} SiftUnDeriveIns;

/*
 * The gate of the pair of a row whose reads raised (read[c]: the error of column c of the row, NULL: none; read[ncols]: of the function of its lateral relation, which its columns read), which goes through the join only to raise: the error of the first column the keys
 * of a dimension read, when the pair reaches it, of the column the first condition of the join that reads one reads first, when the pair reaches it, else of the first the groups read when they read one
 * (raise_groups). on[k]: derivation k is computed for the pair, as a key or a condition of the join reads it, and it reads no column that raised
 */
/* on[k] &= derivation k reads no column of the row whose read raised (with the derivations it reads) */
extern void sift_un_derive_clear(const SiftUnDeriveIns *di, ErrorData *const *read, bool *on);
extern SiftAggPipeGate sift_un_late_row_gate(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, ErrorData *const *read, const bool *lazy, bool *on, bool *lazy_out);
/* Where PostgreSQL runs a function of the row whose error its pair holds */
typedef enum SiftUnFnAt
{
	SIFT_UN_FN_JOIN,			/* of a lateral relation: when a key, condition or group first reads the element, else once the pair passed the conditions of the join (late_row) */
	SIFT_UN_FN_EXISTS,			/* of an EXISTS the join reads: after the keys and ON clauses of the join, before the conditions on the pairs, which are those of the EXISTS */
	SIFT_UN_FN_GROUPS,			/* of an EXISTS of FILTER clauses alone: when the pair reaches the groups, after the values of the row they read */
} SiftUnFnAt;

/* The error of the function of a row read from the heap is held for its pair: of an EXISTS, or of a lateral relation beside dimensions that keep no row of their own */
extern bool sift_un_fn_late(const SiftAggExt *x);

/* Arithmetic over pair slots (SVD_ARITH): the pair slots read, and whether each is a float8 */
typedef struct SiftUnArith
{
	int			nin;
	int			in[SIFT_AGG_MAX_CASE + 1];
	bool		f64[SIFT_AGG_MAX_CASE + 1];
} SiftUnArith;

typedef struct SiftAggLateProbe SiftAggLateProbe;

/* Shared emitter descriptor for Format 1 and Format 2 unnest scans */
typedef struct SiftUnEmit
{
	const SiftAggSpec *spec;
	const SiftAggExt *x;
	SiftAggPipe *pipe;
	struct SiftAggRows *rows;
	SiftBatchSel *obs;
	int			ncols;
	int			nel;
	int			row_slot;
	int			tid_slot;
	int			ntests;
	const SiftVec *tidv;
	bool	   *eused;
	bool	   *flag_used;
	const SiftVec *flagv;
	bool	   *nan_refused;
	SiftUnArith *arith;
	SiftAggPgExpr **pg;
	int		  **pgslot;
	struct SiftUnMonths *months;
	SiftVxOut  *pgout;
	SiftVec   **out;
	uint64	  **out_valid;
	uint64	  **out_nan;
	void	  **out_data;
	SiftVec	   *outv;
	uint32	   *pidx;
	uint32	   *eidx;
	SiftAggLateProbe *probe;
	ExprContext *econtext;
} SiftUnEmit;

typedef struct SiftUnColumn
{
	SiftVecType type;
	bool		month;
	bool		nan_refused;
} SiftUnColumn;

typedef struct SiftUnLayout
{
	const SiftUnColumn *cols;
	const SiftVecType *etype;
	int			ndims;
	int			(*index) (void *arg, const SiftAggCol *col, bool month);
	void	   *arg;
} SiftUnLayout;

struct SiftAggStarRun;
extern void sift_un_setup(SiftUnEmit *em, const SiftUnLayout *layout, SiftAggGroup *group, const struct SiftAggStarRun *star);
extern SiftVec sift_un_month_column(SiftUnEmit *em, int i, const SiftVec *src, int n, const uint64 *mask, MemoryContext cx);

extern void sift_un_emit_arith_pairs(const SiftUnEmit *em, int k, uint32 m);
extern void sift_un_emit_pg_pairs(const SiftUnEmit *em, int k);
extern void sift_un_emit_row_numbers(const SiftUnEmit *em, uint32 m);
extern void sift_un_emit_derive_pairs(const SiftUnEmit *em, uint32 m);
extern SiftUnDeriveIns sift_un_emit_derive_ins(const SiftUnEmit *em);
extern void sift_un_emit_gather_fact(const SiftUnEmit *em, const SiftVec *fact, uint32 m);
extern void sift_un_emit_pairs(const SiftUnEmit *em, const SiftVec *fact, const SiftVec *elems, uint32 m);
extern void sift_un_emit_cells(const SiftUnEmit *em, const SiftVec *ev, const uint64 *keep, const AggAcc *acc, uint32 m);
extern void sift_un_emit_late_row(const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, uint32 row, ErrorData *const *read, ErrorData *err, SiftUnFnAt at);
extern void sift_un_emit_late_row_stage(const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, uint32 row, ErrorData *const *read, ErrorData *err, SiftUnFnAt at, int stage);
extern uint32 sift_un_emit_chunk(const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, const uint64 *keep, uint32 nel, uint32 row, ErrorData *const *late);

/* Cross-row pair accumulator up to SIFT_UN_BATCH pairs before flushing to sift_un_emit_pairs */
typedef struct SiftUnPairBuf
{
	bool		init;
	MemoryContext cx;
	MemoryContext str_cx;
	uint32		n;
	int			nel;
	SiftVec		ev[SIFT_AGG_XELEM_COLS];
	uint64	   *valid[SIFT_AGG_XELEM_COLS];
	void	   *data[SIFT_AGG_XELEM_COLS];
	Oid			typid[SIFT_AGG_XELEM_COLS];
	int16		typlen[SIFT_AGG_XELEM_COLS];
	bool		typbyval[SIFT_AGG_XELEM_COLS];
	uint32		pidx[SIFT_UN_BATCH];
	uint32		eidx[SIFT_UN_BATCH];
} SiftUnPairBuf;

extern void sift_un_pair_buf_free(SiftUnPairBuf *buf);
extern void sift_un_pair_buf_flush(SiftUnPairBuf *buf, const SiftUnEmit *em, const SiftVec *fact);
extern void sift_un_pair_buf_push(SiftUnPairBuf *buf, const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, uint32 row, uint32 k);
extern uint32 sift_un_emit_chunk_batched(SiftUnPairBuf *buf, const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, const uint64 *keep, uint32 nel, uint32 row, ErrorData *const *late);

#endif							/* SIFT_AGG_UNNEST_PAIRS_H */
