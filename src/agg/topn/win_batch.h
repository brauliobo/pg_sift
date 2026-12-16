/*
 * agg/topn/win_batch.h - bounded block-ordered heap fetch batching for Top-N winners and
 * late resolution of wide dimension row refs (SAGG_OUT_DIM_HEAP).
 */
#ifndef SIFT_AGG_TOPN_WIN_BATCH_H
#define SIFT_AGG_TOPN_WIN_BATCH_H

#include "postgres.h"

#include "executor/tuptable.h"
#include "nodes/execnodes.h"

#include "agg/engine.h"
#include "agg/scan_src.h"
#include "agg/topn/rows.h"
#include "agg/topn/topn.h"
#include "agg/topn/tourn.h"

#define SIFT_WIN_BATCH_CAP	256

/* Bounded batch of tournament winners fetched in TID block order and emitted in output order */
typedef struct SiftTopNWinBatch
{
	MemoryContext mcx;
	TupleTableSlot *min_slot;
	MinimalTuple tups[SIFT_WIN_BATCH_CAP];
	int			count;
	int			at;
	bool		eof;
} SiftTopNWinBatch;

extern void sift_topn_win_batch_init(SiftTopNWinBatch *b, MemoryContext parent);
extern void sift_topn_win_batch_reset(SiftTopNWinBatch *b);
extern void sift_topn_win_batch_end(SiftTopNWinBatch *b);
extern bool sift_topn_win_batch_next(SiftTopNWinBatch *b, SiftTournament *tourn, const SiftAggTopNSource *src,
									 const AttrNumber *attnos, int nattrs, Oid indexoid, TupleTableSlot *slot);

/* Bounded batch of SiftAggRows winners with block-ordered fact & dim row-ref heap fetches */
typedef struct SiftAggRowBatch SiftAggRowBatch;

extern SiftAggRowBatch *sift_agg_row_batch_new(MemoryContext parent, const SiftAggSpec *spec, const List *tlist, EState *estate);
extern void sift_agg_row_batch_end(SiftAggRowBatch *b);
extern bool sift_agg_row_batch_next(SiftAggRowBatch *b, SiftAggRows *rows, const SiftAggSpec *spec,
									SiftAggScanSrc *sources, const Datum *totals, const bool *totals_null,
									const List *tlist, Snapshot snap, SiftAggScanStats *stats, TupleTableSlot *slot);

#endif							/* SIFT_AGG_TOPN_WIN_BATCH_H */
