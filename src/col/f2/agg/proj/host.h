/*
 * col/f2/agg/proj/host.h - what the executors of the projections (col/f2/agg/proj/exec.h, col/f2/agg/proj/sort_exec.h) ask of the relation they read, for a sift_col index and a sift_table alike: the parts of
 * every partition with the host's view of each one's visibility, the rows that have died in a part since its projection part was written, and the rows of everything a projection does not stand
 * for. A sift_col host has the heap, whose visibility map settles the addresses of a part and whose tuples vet every row a scan hands out; a sift_table has neither (its visibility is native and
 * complete). Every read is of one SiftPlanSnapshot the caller pins, so the parts a projection stands for and the rest of the relation are the same version of it whatever commits meanwhile.
 */
#ifndef SIFT_COL_F2_AGG_PROJ_HOST_H
#define SIFT_COL_F2_AGG_PROJ_HOST_H

#include "access/skey.h"
#include "utils/rel.h"
#include "utils/snapshot.h"

#include "col/f2/agg/proj/pred.h"
#include "col/f2/cache.h"
#include "col/f2/sink/sink.h"
#include "col/f2/proj/proj.h"
#include "col/f2/store/store.h"
#include "col/f2/del/pend.h"
#include "col/f2/vacuum/vm.h"

typedef struct SiftAggProjHost
{
	Relation	derived;
	uint64		preagg_inputs;
	const SiftF2GranOffer *filter;
	bool        live;
	Relation	rel;			/* the sift_col index, or the sift_table */
	SiftF2Store *store;
	Relation	heap;			/* a sift_col: its heap; NULL for a sift_table */
	Snapshot	snap;
	ScanKey		keys;			/* a sift_col: the keys of the statement's scan, which decide its predicates on the rows the projection does not stand for */
	int			nkeys;
	const SiftProjPred *preds;	/* the same predicates for the cells of a projection; a sift_table's own scan has no keys, so these decide its rows too */
	int			npreds;
} SiftAggProjHost;

/*
 * The parts of every partition one after the other with the facts the rules of f2_proj.h are made of: the partition each is in, the host's view of its visibility, the attributes the
 * column patches of the part touch (a sift_table), the pending deletes of its partition the snapshot sees, and for an AGG part on a sift_col its heap blocks that are not all-visible.
 */
typedef struct SiftAggBaseParts
{
	SiftPartDesc *part;
	uint32	   *part_id;
	int		   *part_seg;		/* the partition of each part */
	SiftProjHostVis *vis;
	uint64	   *cd_bloom;
	int			n;
	int		   *seg_start;		/* nseg + 1 entries: the first part of each partition */
	const SiftPendDelIndex **seg_pdel;	/* of each partition: NULL when the snapshot sees no pending delete in it */
	SiftVmDirtySet dirty;
	int			nseg;
} SiftAggBaseParts;

/* A row the scan found visible: its address and one cell for each column of the relation, of which only the leaves asked for are set; valid until the callback returns */
typedef void (*SiftAggRowFn) (void *arg, uint64 tid, const SiftCell *row);

#endif							/* SIFT_COL_F2_AGG_PROJ_HOST_H */
