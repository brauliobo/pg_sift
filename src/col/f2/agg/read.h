/*
 * col/f2/agg/read.h - the granules of an index of format major 2 read one at a time for the operators of Sift Aggregate (col/f2/agg/bridge.c, col/f2/agg/topn.c): a snapshot of the index with the
 * deletions its pending deletes and its transaction's staged rows give, a part opened once with its deletion vector, and a granule or a slab decoded for the leaves asked, with the rows the
 * deletion vector and the pending deletes leave as a bitmap. The scan of the access method (f2_scan.c) does the same for the predicates of a query; here the quals are the operator's.
 */
#ifndef SIFT_COL_F2_AGG_READ_H
#define SIFT_COL_F2_AGG_READ_H

#include "postgres.h"

#include "access/genam.h"
#include "access/heapam.h"
#include "access/tableam.h"
#include "access/visibilitymap.h"
#include "executor/tuptable.h"
#include "nodes/execnodes.h"

#include "agg/vet.h"
#include "agg/vexpr.h"
#include "col/f2/f2.h"
#include "col/f2/cache.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/sink/sink.h"
#include "col/f2/del/delvec.h"
#include "col/f2/del/pend.h"
#include "col/granule/granule.h"

typedef struct F2AggCtx
{
	MemoryContext cx;
	Relation	index;
	Relation	heap;
	const SiftF2Rel *f;
	const SiftColSchema *schema;
	const SiftColRel *rel;
	const SiftPlanSnapshot *plan;
	Snapshot	snap;
	const SiftPendDelIndex *staged_px;	/* the rows its transaction deleted, as a set the pending deletes of each partition add to */
	SiftAggVet	vet;			/* the rows of a batch against the heap: the map is trusted while vm_trusted holds, asked once a batch */
	SiftAggScanStats stats;
	bool		vm_untrusted;	/* a part was opened whose deletion vector can take delta tails (they change it without a new manifest), or the manifest moved on from the plan's */
	uint64		dirty_rows;
	SiftXidCache xc;			/* the snapshot, for the column deltas of the partitions */
} F2AggCtx;

/* A part opened for its granules */
typedef struct F2AggPart
{
	MemoryContext cx;
	const SiftPartitionEntry *e;
	const SiftPartDesc *d;
	SiftF2PartPin *pin;
	SiftF2PinSlot pin_slot;
	MemoryContextCallback pin_cb;
	SiftPart   *part;
	SiftGranuleDesc *dir;
	const SiftPendDelIndex *px;
	SiftColDeltaPartMap *cd;	/* the patches of the column deltas the snapshot sees of the part; NULL: none */
	uint32		ngranules;
} F2AggPart;

/* The rows of a granule or a slab: views[leaf] for the leaves asked; live: a bit per row that no deletion vector or pending delete removed */
typedef struct F2AggGran
{
	int			n;
	ColView    *views;
	uint64	   *tid;
	uint64	   *live;
} F2AggGran;

/* The index of the estate's statement: its relation opened, the staged rows written, the snapshot of the plan cache, the heap to vet rows in; everything in cx */
extern F2AggCtx *f2agg_begin(MemoryContext cx, Snapshot snap, Oid indexoid);
extern void f2agg_end(F2AggCtx *c);

/* The pending deletes of the partition the snapshot sees (and the staged rows' deletes) as a set; NULL: none */
extern const SiftPendDelIndex *f2agg_pending(F2AggCtx *c, uint64 part_id, BlockNumber pd_head);

extern SiftF2TimeWin f2agg_time_window(F2AggCtx *c, const SiftPartitionEntry *e, const SiftF2TimeWin *w);
extern bool f2agg_entry_meets_time(F2AggCtx *c, const SiftPartitionEntry *e, const SiftF2TimeWin *w);
extern bool f2agg_part_meets_time(F2AggCtx *c, const SiftPartitionEntry *e, const SiftPartDesc *d, const SiftF2TimeWin *w);

extern F2AggPart *f2agg_part_open(F2AggCtx *c, const SiftPartitionEntry *e, const SiftPartDesc *d, const SiftPendDelIndex *px);
extern void f2agg_part_close(F2AggPart *p);

typedef struct F2AggGranState
{
	const F2AggPart *p;
	uint32		g;
	SiftLazyGranule lg;
	SiftGranuleView v;
	const SiftColDeltaGranMap *gm;
	F2AggGran	gran;
} F2AggGranState;

/* Granule g of the part decoded for the leaves, in the memory the caller resets for each granule */
extern void f2agg_granule_begin(F2AggCtx *c, const F2AggPart *p, uint32 g, F2AggGranState *st);
/* The views of the leaves without the addresses of the rows: what a filter on their values reads before the rows it keeps are decoded */
extern void f2agg_granule_views(F2AggCtx *c, F2AggGranState *st, const int *leaves, int nleaves);
extern void f2agg_granule_views_rows(F2AggCtx *c, F2AggGranState *st, const int *leaves, int nleaves, const uint16 *rows, int nrows);
extern void f2agg_granule_tids_rows(F2AggCtx *c, F2AggGranState *st, const uint16 *rows, int nrows);
extern void f2agg_granule_cols_rows(F2AggCtx *c, F2AggGranState *st, const int *leaves, int nleaves, const uint16 *rows, int nrows);
extern void f2agg_granule(F2AggCtx *c, const F2AggPart *p, uint32 g, const int *leaves, int nleaves, F2AggGran *out);

/* The rows of the slab of the partition (the rows its inserts staged and no part holds yet), for the leaves, in the order of a part when sorted */
extern void f2agg_slab(F2AggCtx *c, const SiftPartitionEntry *e, BlockNumber l0_head, const SiftPendDelIndex *px, bool sorted, const int *leaves, int nleaves, F2AggGran *out);

/* The zones of a leaf over every granule of the part; NULL when the part keeps none for it */
extern SiftZone *f2agg_zones(F2AggCtx *c, const F2AggPart *p, int leaf);

/*
 * Clears the rows of mask (n rows at the addresses tid) the heap does not show to the snapshot; why: why they are checked (SIFT_VET_NONE: of a part whose rows are as the heap shows them).
 * Returns the rows left
 */
extern uint16 f2agg_vet(F2AggCtx *c, const uint64 *tid, int n, SiftVetWhy why, uint64 *mask);
/* Why the rows of the part are checked against the heap: SIFT_VET_NONE when they are as the heap shows them to the snapshot, but for the deletes the index holds (NULL: a slab) */
extern SiftVetWhy f2agg_part_why(F2AggCtx *c, const F2AggPart *p);

/* The columns attnos[0 .. n-1] of the heap row at address addr; false when it is not visible to the snapshot */
extern bool f2agg_fetch(F2AggCtx *c, uint64 addr, const AttrNumber *attnos, int n, Datum *values, bool *isnull);

#endif							/* SIFT_COL_F2_AGG_READ_H */
