/*
 * agg/join/batch_pipe.h - Composable vectorized SiftBatch exchange between SiftScan, SiftHashJoin,
 * SiftAgg, SiftBatchAgg, SiftWindow, SiftTopN, SiftFilter/Having, and SiftUnion.
 *
 * Vectorized operators register a SiftBatchProducer for their PlanState in the query-scoped
 * registry (freed automatically when es_query_cxt resets). Downstream vectorized operators pull
 * 2048-row columnar SiftPipeBatch chunks directly via SiftBatchPuller, bypassing tuple-at-a-time
 * TupleTableSlot round-trips. When a child is a standard PostgreSQL node (or a SubqueryScan /
 * Append wrapping vectorized children), SiftBatchPuller transparently adapts or streams batches
 * across Append arms (SiftUnion).
 */
#ifndef SIFT_AGG_JOIN_BATCH_PIPE_H
#define SIFT_AGG_JOIN_BATCH_PIPE_H

#include "postgres.h"

#include "access/tupdesc.h"
#include "nodes/execnodes.h"

#include "agg/vec.h"

#define SIFT_PIPE_MAX_COLS	64

typedef struct SiftPipeBatch
{
	int			ncols;
	uint16		nrows;			/* valid rows in [0, SIFT_VEC_LEN] */
	SiftVec		col[SIFT_PIPE_MAX_COLS];
	void	   *data[SIFT_PIPE_MAX_COLS];
	uint64	   *valid;			/* [ncols * SIFT_VEC_WORDS] */
	Oid			typid[SIFT_PIPE_MAX_COLS];
	int16		typlen[SIFT_PIPE_MAX_COLS];
	bool		typbyval[SIFT_PIPE_MAX_COLS];
	SiftBatchSel *sel;			/* 64-byte aligned via MemoryContextAllocAligned so SiftPipeBatch stays MAXALIGN-safe */
	TupleDesc	desc;
	MemoryContext batch_cx;		/* reset per batch; holds detoasted strings/datums */
} SiftPipeBatch;

_Static_assert(_Alignof(SiftPipeBatch) <= MAXIMUM_ALIGNOF, "SiftPipeBatch must fit in MAXALIGN storage (e.g. CustomScanState newNode)");

typedef bool (*SiftBatchNextFn) (void *ctx, SiftPipeBatch *out);
typedef void (*SiftBatchResetFn) (void *ctx);

typedef struct SiftBatchProducer
{
	PlanState  *ps;
	const char *kind;
	SiftBatchNextFn next;
	SiftBatchResetFn reset;
	void	   *ctx;
} SiftBatchProducer;

typedef struct SiftBatchPuller
{
	EState	   *estate;
	PlanState  *ps;
	const SiftBatchProducer *prod;	/* non-NULL when ps (or unwrapped passthrough) produces SiftPipeBatch directly */
	PlanState **union_arms;			/* non-NULL when ps is an Append (SiftUnion): streams batches across arms */
	struct SiftBatchPuller **arm_pullers;
	int			narms;
	int			cur_arm;
	bool		eof;
	uint64		batches_direct;
	uint64		batches_adapted;
} SiftBatchPuller;

typedef struct SiftBatchEmitter
{
	SiftPipeBatch batch;
	uint16		pos;
	bool		have_batch;
	bool		initialized;
} SiftBatchEmitter;

/* Query-scoped producer registry (cleaned up on es_query_cxt reset) */
extern void sift_batch_register(EState *estate, PlanState *ps, const char *kind,
								SiftBatchNextFn next, SiftBatchResetFn reset, void *ctx);
extern void sift_batch_unregister(EState *estate, PlanState *ps);
extern const SiftBatchProducer *sift_batch_lookup(EState *estate, PlanState *ps);

/* Batch lifecycle and columnar helpers */
extern void sift_pipe_batch_init(SiftPipeBatch *b, MemoryContext cx, TupleDesc desc);
extern void sift_pipe_batch_reset(SiftPipeBatch *b);
extern void sift_pipe_batch_free(SiftPipeBatch *b);
extern void sift_pipe_batch_finalize(SiftPipeBatch *b);
extern void sift_pipe_batch_append_slot(SiftPipeBatch *b, TupleTableSlot *slot);
extern void sift_pipe_batch_slot_at(const SiftPipeBatch *b, uint16 row, TupleTableSlot *slot);
extern void sift_pipe_batch_filter_qual(SiftPipeBatch *b, ExprState *qual, ExprContext *ecxt, TupleTableSlot *slot);
extern void sift_pipe_batch_compact(SiftPipeBatch *b);

/* Unified puller (direct SiftBatch, SiftUnion over Append, or SlotToBatch adapter) */
extern void sift_batch_puller_init(SiftBatchPuller *p, EState *estate, PlanState *ps, MemoryContext cx);
extern bool sift_batch_pull(SiftBatchPuller *p, SiftPipeBatch *out);
extern void sift_batch_puller_reset(SiftBatchPuller *p);
extern void sift_batch_puller_free(SiftBatchPuller *p);

/* BatchToSlot emitter for PG parents consuming a SiftBatch operator */
extern void sift_batch_emitter_init(SiftBatchEmitter *e, MemoryContext cx, TupleDesc desc);
extern void sift_batch_emitter_reset(SiftBatchEmitter *e);
extern void sift_batch_emitter_free(SiftBatchEmitter *e);
extern TupleTableSlot *sift_batch_emitter_next(SiftBatchEmitter *e, SiftBatchNextFn next_fn, void *ctx, TupleTableSlot *out_slot);

#endif							/* SIFT_AGG_JOIN_BATCH_PIPE_H */
