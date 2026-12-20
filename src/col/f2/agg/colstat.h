/*
 * col/f2/agg/colstat.h - what the aggregate scan knows of a part without reading its rows: whether every heap page of it is all-visible (one read of the visibility map for the whole
 * relation, 64 bits at a time) and, for an ungrouped aggregate of integer columns, the sum, count, least and greatest of each column of a part, kept by the backend for the next statement.
 *
 * A part is immutable and named by its generation, so the totals of its columns hold for every statement that finds the part all-visible with no deletion vector, pending delete or key
 * range touching it: those fold the totals into the aggregate and skip the part. The totals are a by-product of the scan that read the whole part. They are kept in the backend cache
 * (sift.backend_cache_kb) under the file of the index, the generation, the header page and the row count of the part.
 */
#ifndef SIFT_COL_F2_AGG_COLSTAT_H
#define SIFT_COL_F2_AGG_COLSTAT_H

#include "postgres.h"

#include "utils/rel.h"

#include "access/visibilitymap.h"
#include "agg/engine.h"
#include "agg/vet.h"
#include "col/f2/sink/sink.h"
#include "col/f2/vacuum/vm.h"
#include "core/f2/vis.h"
#include "storage/buf.h"

/* The all-visible heap blocks of a relation, read once for a scan (or lazily per block on sparse routed scans) */
typedef struct AggVisMap
{
	SiftVmDirtySet dirty;
	MemoryContext cx;
	Buffer		vmbuf;
	bool		built;
	bool		sparse;
	bool		fenced;			/* sift_agg_vis_fence: a page the map has all-visible is trusted for the rows of the part of the guard while the part is current */
	bool		mvcc;
	SiftVisF2Guard guard;
} AggVisMap;

extern void sift_agg_vis_init(AggVisMap *m, MemoryContext cx);
/*
 * The map is trusted for an MVCC snapshot only, and for the rows of a part only while the manifest the scan reads holds the part as it did (core/f2/vis.h): a VACUUM removes rows from the
 * index before it marks their pages all-visible. manifest_ver: the version of the manifest the scan reads (sift_vis_f2_manifest_now before it reads it).
 */
extern void sift_agg_vis_fence(AggVisMap *m, Relation index, Snapshot snap, uint64 manifest_ver);
/* A map begun for the vet of the rows of index (sift_agg_vet_begin first): fenced and asked by the vet; never trusted without an index or a heap (a sift_table) */
extern void sift_agg_vis_open(AggVisMap *m, SiftAggVet *v, Relation index);
/* The part the next rows are of (NULL: the slab of a partition) */
extern void sift_agg_vis_part(AggVisMap *m, const SiftPartDesc *d);
/* Called after the map was read for the rows of the part: whether what it said holds (never for a map that sift_agg_vis_fence did not fence) */
extern bool sift_agg_vis_trusted(void *m);
extern void sift_agg_vis_set_sparse(AggVisMap *m, bool sparse);
/* Whether every heap block of the addresses [tid_min, tid_max] of rows of part d is all-visible; never for a part whose rows a column delta moved off its addresses */
extern bool sift_agg_vis_range_all_visible(AggVisMap *m, Relation heap, const SiftPartDesc *d, uint64 tid_min, uint64 tid_max, BlockNumber sparse_max);
/* Whether every heap block of the addresses of the part is all-visible: then no row of it needs the heap */
extern bool sift_agg_vis_part_all_visible(AggVisMap *m, Relation heap, const SiftPartDesc *d);
/* No row of the part needs a look at the heap: its inserts settled before the snapshot, or the visibility map has every page of its rows all-visible */
extern bool sift_agg_vis_part_visible(AggVisMap *m, const SiftAggVet *v, const SiftPartDesc *d);
extern void sift_agg_vis_free(AggVisMap *m);
/* Asks the index whether it was told of every delete the snapshot of the vet sees (SiftColFormatOps.deletes_heard) */
extern void sift_agg_vis_ask_index(SiftAggVet *v, Relation index);
extern uint64 sift_agg_vis_ask_index_ver(SiftAggVet *v, Relation index);
/* The rows of the part (NULL: a slab, which has none to say) are as the heap shows them to the snapshot, but for the deletes the index holds: its inserters ended before the snapshot and every delete was told to the index */
extern bool sift_agg_vis_part_settled(const SiftAggVet *v, const SiftPartDesc *d);
/* Whether the row at addr of a fenced part is visible on an all-visible VM page of v->heap (cached in *vm_blk and *vm_visible) or fetched live through v->fetch */
extern bool sift_agg_vet_f2_row(SiftAggVet *v, SiftVisF2Guard *guard, BlockNumber *vm_blk, bool *vm_visible, uint64 addr);

/* Whether every aggregate is a MIN or MAX of an integer column and nothing else is asked: the zones of a part answer it */
extern bool sift_agg_spec_minmax_only(const SiftAggSpec *spec);

typedef struct AggColStat AggColStat;

/* The totals kept of the parts of the file go: a file truncated in place names its new parts by the generations and blocks of the old ones */
extern void sift_agg_colstat_forget(const RelFileLocator *rel);
/* The totals of the parts for a spec of ungrouped COUNT, SUM, AVG, MIN and MAX of integer columns; NULL for any other spec. first is the index's first leaf of each attribute */
extern AggColStat *sift_agg_colstat_begin(const SiftAggSpec *spec, SiftAggGroup *g, Relation index, const int *first, MemoryContext cx);
/* The part is offered to the scan: when its totals are known they are folded into the group and true says the part is answered; else it is read, and whole says that its batches are all of its rows */
extern bool sift_agg_colstat_offer(AggColStat *cs, const SiftPartDesc *d, bool whole);
/* A batch of the part last offered: when that part is read whole its live rows (their count is returned) go into its totals, which reach the group when the part is over; UINT64_MAX: the caller folds the batch */
extern uint64 sift_agg_colstat_note(AggColStat *cs, const SiftF2Batch *b);
/* The scan is over: the last part read whole is folded and kept */
extern void sift_agg_colstat_end(AggColStat *cs);

#endif							/* SIFT_COL_F2_AGG_COLSTAT_H */
