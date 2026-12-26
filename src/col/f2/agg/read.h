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

typedef struct F2AggGranState
{
	const F2AggPart *p;
	uint32		g;
	SiftLazyGranule lg;
	SiftGranuleView v;
	const SiftColDeltaGranMap *gm;
	F2AggGran	gran;
} F2AggGranState;

#endif							/* SIFT_COL_F2_AGG_READ_H */
