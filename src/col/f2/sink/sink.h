/*
 * col/f2/sink/sink.h - the rows of a scan of an index of format major 2 handed to a consumer in place of being collected as addresses (the aggregate scan of agg/).
 */
#ifndef SIFT_COL_F2_SINK_H
#define SIFT_COL_F2_SINK_H

#include <math.h>

#include "access/relscan.h"

#include "col/col.h"
#include "col/f2/del/delvec.h"
#include "col/granule/granule.h"
#include "core/cachebudget.h"
#include "core/scan_types.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/par_part.h"

/*
 * The rows of a granule or of the slab of a partition that every predicate of a scan accepted exactly (the dead and the pending deletes left out): tid[r] is the heap address of
 * row r, live has a bit for each of the n rows, and views[leaf] holds the rows of each leaf the consumer named. They live until the sink returns.
 */
typedef void (*SiftF2BatchLoadLeaves) (void *ctx, const int *leaves, int nleaves, const uint64 *mask, int n);
typedef void (*SiftF2BatchLoadElems) (void *ctx, int leaf, const uint16 *elems, int nelems);
typedef bool (*SiftF2BatchLeafZone) (void *ctx, int leaf, SiftZone *zone_out, uint32 *nrows_out);

typedef struct SiftF2Batch
{
	const ColView *views;
	const uint64 *tid;
	const uint64 *live;
	const float4 *scores;		/* a scan with a TID bridge: the score of each row of the bridge (what the bridge keeps, 0 without), the rows not in it already dropped from live; NULL without a bridge */
	const uint64 *maybe;		/* the rows a predicate could not decide on the stored values (a value the leaf could not hold: a NaN): neither live nor dead; always empty for sift_f2_scan_sink */
	const SiftPartDesc *part;	/* the part the rows are of; NULL for the slab of a partition */
	int			n;
	SiftF2BatchLoadLeaves load_leaves;	/* optional: demand-load deferred sink leaves for surviving rows */
	SiftF2BatchLoadElems load_elems;	/* optional: demand-load element leaf for matching elements only */
	SiftF2BatchLeafZone leaf_zone;		/* optional: per-granule unpatched, exception-free zone for leaf */
	void	   *load_ctx;
} SiftF2Batch;

typedef void (*SiftF2Sink) (void *arg, const SiftF2Batch *b);

/* Runs the scan of the index (its keys given to the rescan) with every accepted row sent to the sink, whose leaves are decoded for it */
extern void sift_f2_scan_sink(IndexScanDesc scan, SiftF2Sink sink, void *arg, const int *leaves, int nleaves);
extern void sift_f2_scan_set_deferred(IndexScanDesc scan, bool deferred);

/* The same for a consumer that takes the rows the stored values cannot decide (SiftF2Batch.maybe) and decides them on the relation's own row; sift_f2_scan_sink raises an error for one */
extern void sift_f2_scan_sink_maybe(IndexScanDesc scan, SiftF2Sink sink, void *arg, const int *leaves, int nleaves);

/*
 * A scan with no predicate offers each part to its consumer before a byte of it is read, one with predicates offers each part it will read granules of (countable is then false), and then hands
 * it the batches of the part with the descriptor in SiftF2Batch.part. countable: no key
 * range, deletion vector, pending delete or bridge touches the part, so d->nrows are its rows; the consumer returns true when that answers it and the part is then not scanned. It sets
 * *tids_unneeded when it will not read the addresses of the rows (the batches then have none, unless a pending delete needs them to be decoded).
 */
typedef bool (*SiftF2PartSink) (void *arg, const SiftPartDesc *d, bool countable, bool *tids_unneeded);
extern void sift_f2_scan_set_part_sink(IndexScanDesc scan, SiftF2PartSink part_sink);

/*
 * A sink that takes leaves as codes (sift_f2_scan_set_dict_leaves) may be offered, before a part with no predicate, pending delete, deletion vector, bridge or column patch is read, the dictionaries of the
 * whole part of those leaves (dicts[j] of sink leaf j: n 0 when the part has none, or the leaf is not taken as codes): when the strings of a leaf are all the sink wants of it, they are all it needs of
 * the part, and it returns true: no granule of the part is read.
 */
typedef bool (*SiftF2PartDictSink) (void *arg, const SiftPartDesc *d, const SiftGranuleDict *dicts);
extern void sift_f2_scan_set_part_dict_sink(IndexScanDesc scan, SiftF2PartDictSink sink);

/*
 * A granule the scan is about to read, offered to the consumer before a byte of it is decoded (the pruning, the zones and the skipping indexes have left it): its place, the predicates of the scan, which of
 * them the zones or the indexes found true of every row (decided[k]) and the zone of the leaf of each (NULL: none), whether a value the zone holds is one the leaf could not keep (exceptions[k]), its deletion
 * vector for the snapshot and whether a pending delete may be in it. A consumer that answers the granule from what it stores returns true and the granule is not read.
 */
typedef enum SiftF2GranVis
{
	SIFT_GVIS_HEAP,				/* a sift_col index: the heap says what each row is, so the consumer knows them when the heap pages of the granule are all-visible */
	SIFT_GVIS_SETTLED,			/* a sift_table: the inserters of every row are settled for the snapshot, and the deletes it sees are those of the deletion vector and the pending deletes */
	SIFT_GVIS_PER_ROW			/* a sift_table: the rows are asked one by one (an inserter that is not settled, a snapshot that is not MVCC, a serializable transaction) */
} SiftF2GranVis;

typedef struct SiftF2GranOffer
{
	Relation	rel;
	const SiftPart *part;
	const SiftPartDesc *desc;
	const struct SiftColSchema *schema;
	uint32		g;
	const SiftGranuleDesc *gd;
	const SiftDvGran *dead;
	Snapshot	snap;
	const SiftColPred *preds;
	struct SiftPredSet *psets;
	int			npreds;
	const bool *decided;
	const SiftZone *const *zones;
	const bool *exceptions;
	bool		pend_hit;		/* a pending delete may be in the granule */
	const struct SiftColDeltaGranMap *patch;	/* the column deltas of the granule the snapshot sees, NULL: none */
	const int16 *patch_attno;	/* the attribute a patch names for each leaf of the scan; NULL: any patch may change any leaf */
	const struct SiftPendDelIndex *px;	/* the addresses the pending deletes and the deletes of the transaction take from the snapshot; NULL: none */
	SiftF2GranVis vis;
	const int16 *phys;			/* the column of the part that holds each leaf the scan names, -1: none that holds its cells as they are; NULL: the part has the leaves of the scan */
	bool		rows_pass;		/* a pull (col/f2/sink/ext.h): the zones of the granule say that every row passes the predicates of the rows of the pull */
} SiftF2GranOffer;

/* The column of the part of the offer that holds a leaf of the scan, -1: none */
static inline int
sift_f2_offer_leaf(const SiftF2GranOffer *o, int leaf)
{
	return o->phys == NULL ? leaf : o->phys[leaf];
}

typedef bool (*SiftF2GranSink) (void *arg, const SiftF2GranOffer *offer);
/* The consumer of sift_f2_scan_sink offered the granules too; the argument is the one of the sink */
extern void sift_f2_scan_set_gran_sink(IndexScanDesc scan, SiftF2GranSink gran_sink, void *gran_arg);

/*
 * The least and the greatest value of each sink leaf over the granules of a part that no key, predicate, deletion vector, pending delete, bridge, column delta or
 * exception touches, offered after the part is pinned and before a granule of it is read: the consumer returns true when that answers it and the part is then not scanned. zone[j] is the
 * sink leaf j; a part whose zones are not integers (or have a granule with no value) is not offered.
 */
typedef struct SiftF2PartZone
{
	int64		min;
	int64		max;
} SiftF2PartZone;

typedef bool (*SiftF2ZoneSink) (void *arg, const SiftPartDesc *d, const SiftF2PartZone *zone);
extern void sift_f2_scan_set_zone_sink(IndexScanDesc scan, SiftF2ZoneSink zone_sink);

/* float8 to int64 in PostgreSQL order: -Infinity < numbers < +Infinity < NaN, and -0 = 0 */
static inline int64
sift_f2_f64_order_i64(double d)
{
	int64		s;

	if (isnan(d))
		return PG_INT64_MAX;
	if (d == 0.0)
		d = 0.0;
	memcpy(&s, &d, sizeof(s));
	return s < 0 ? s ^ PG_INT64_MAX : s;
}

static inline bool
sift_f2_zone_ordered_range(const SiftZone *z, int64 *lo, int64 *hi)
{
	if (z == NULL || (z->flags & (SIFT_ZONE_NONE | SIFT_ZONE_PROMO)))
		return false;
	if (z->flags & SIFT_ZONE_FLOAT)
	{
		*lo = sift_f2_f64_order_i64(z->fmin);
		*hi = (z->flags & SIFT_ZONE_HAS_NAN) ? PG_INT64_MAX : sift_f2_f64_order_i64(z->fmax);
		return true;
	}
	*lo = z->min;
	*hi = z->max;
	return true;
}

extern void sift_f2_scan_set_bound(IndexScanDesc scan, int sink_leaf, const SiftF2Bound *bound);
/* Whether no row of a granule with this zone sorts before the bound (nor ties with it, when a later sort column can tell them apart): a NULL cannot, unless NULLs sort first; a leaf a patch changed
 * (exceptions) is not what the zone says */
extern bool sift_f2_bound_excludes(const SiftF2Bound *b, const SiftZone *z, bool exceptions);

/* The sink leaves (by their place among the leaves given to sift_f2_scan_sink; the array must outlive the scan) it takes as the codes of the dictionary of a granule when the chunk has one; call it before the scan runs */
extern void sift_f2_scan_set_dict_leaves(IndexScanDesc scan, const bool *dict_leaf);

/* Zone tests beyond the predicates of the keys (an OR of ranges, col/api/source.h), which must outlive the scan: a granule one of them rules out is not read; call it before the scan runs */
extern void sift_f2_scan_set_zones(IndexScanDesc scan, const SiftColPrune *zones, int nzones);
struct SiftDynPred;
extern void sift_f2_scan_set_dyn_preds(IndexScanDesc scan, const struct SiftDynPred *preds, int npreds);

/* The granules a scan read, and those the zones and the skipping indexes ruled out before it read them (EXPLAIN of the aggregate scan) */
typedef struct SiftF2GranCounts
{
	uint64		scanned;
	uint64		pruned_zone;
	uint64		pruned_bloom;
	uint64		pruned_skip;
	uint64		pruned_dict;
	uint64		pruned_search;	/* the granules none of whose rows is in the match set of a bridge: not read, or only their TIDs */
	uint64		pruned_tid;		/* granules ruled out by TID range or row mask */
	uint64		pruned_router;	/* granules ruled out by scope router */
	uint64		l0_slabs_read;	/* write-buffer L0 slabs read (not counted as granules) */
	uint64		bytes_compressed;	/* compressed chunk bytes loaded from storage */
	uint64		bytes_decoded;	/* decoded column bytes materialized in memory */
	SiftScanCacheStats cache;	/* per-scan cache hits/misses by class */
	uint64		bridge_rows;	/* the rows of the granules read that the bridge keeps */
	uint64		point_rows;		/* the rows of the granules read that the point directory named for a predicate: the others were not looked at */
	uint64		aio_batches;	/* async prefetch read batches and blocks */
	uint64		aio_blocks;
	uint64		dirty_rows;
	uint64		sparse_decodes;	/* framed chunks read via partial frame-only I/O */
} SiftF2GranCounts;
/* The scan adds its granules to counts (which must outlive it); call it before the scan runs */
extern void sift_f2_scan_count_granules(IndexScanDesc scan, SiftF2GranCounts *counts);

/* The granules the scan would filter and decode go to the window instead, which the compute threads of the backend work through (col/f2/pin_win.h): call it before the scan runs */
struct SiftPinWin;
extern void sift_f2_scan_set_pin_win(IndexScanDesc scan, struct SiftPinWin *win);

extern void sift_f2_par_plan_build(IndexScanDesc scan, SiftParPlan *out);
/* A participant: the sink and the leaves it reads, as for sift_f2_scan_sink; then the runs of granules [first, first + n) of a unit, any number of times */
extern void sift_f2_scan_morsel_begin(IndexScanDesc scan, SiftF2Sink sink, void *arg, const int *leaves, int nleaves, const struct SiftPendDelIndex *staged);
extern void sift_f2_scan_morsel_set_view(IndexScanDesc scan, const uint64 *view);
extern void sift_f2_scan_morsel_set_cdview(IndexScanDesc scan, SiftParCdViewRead read_fn, void *arg);
extern void sift_f2_scan_morsel(IndexScanDesc scan, const SiftParPartRef *ref, uint32 first, uint32 n);

/* A sink of sift_f2_scan_sink_maybe with a bridge: a granule that the bridge leaves a few rows of is not decoded for the predicates the chunks did not decide: its rows go to the sink undecided */
extern void sift_f2_scan_set_heap_decide(IndexScanDesc scan);

/* The granules the quals of the scan (given to the rescan) leave after the key ranges, the zones and the skipping indexes: none of them is read, the slab of a partition is not counted */
extern uint64 sift_f2_scan_survey(IndexScanDesc scan);

/* A hybrid scan: the granules the bridge misses are skipped and the rows not in it dropped before any column is decoded; seen and skipped count the granules */
struct SiftTidBridge;
extern void sift_f2_scan_set_bridge(IndexScanDesc scan, const struct SiftTidBridge *bridge, uint64 *seen, uint64 *skipped);
/* The scan reads only the parts and granules with a row on a block of the ctid range [lo, hi) (block << 16 | offset); it still gives their other rows */
extern void sift_f2_scan_set_tid_range(IndexScanDesc scan, uint64 lo, uint64 hi);

/* The parts of the generations given (ascending; they must outlive the scan) are not read: the slabs, the pending deletes and every other part are as in any scan. Call it after the rescan. */
struct SiftScanRowMask;
extern void sift_f2_scan_set_row_mask(IndexScanDesc scan, const struct SiftScanRowMask *mask);
extern void sift_f2_scan_skip_parts(IndexScanDesc scan, const uint64 *gens, int ngens);

/* The scan reads the manifest of the plan given (which must outlive it) and flushes no stage: the caller made the plan after its own flush, so the parts it left out and the rows the scan reads are one version of the relation, whatever commits meanwhile (and a hot standby has nothing to flush) */
struct SiftPlanSnapshot;
extern void sift_f2_scan_set_plan(IndexScanDesc scan, const struct SiftPlanSnapshot *plan);

/* The predicates of a hybrid scan that no index qual makes (SIFT_COLOP_IS_EXT: lower(col) LIKE 'p%', array && and @>) join those of the index quals; *parts_skipped counts the parts the bridge's key envelope rules out */
struct SiftColPred;
extern void sift_f2_scan_set_ext_preds(IndexScanDesc scan, const struct SiftColPred *preds, int npreds, uint64 *parts_skipped);
extern void sift_f2_scan_set_ext_recheck(IndexScanDesc scan);

#endif							/* SIFT_COL_F2_SINK_H */
