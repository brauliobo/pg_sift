/*
 * col/f2/pull_prune.h - what the predicates of a pull (col/f2/sink/ext.h) leave of an index: the partitions whose key range or time bounds miss them, the parts likewise, the granules of a
 * part outside its key marks (SEC_KEY_MARKS) or the zones of the lead key column, the granules whose zones of a leaf of the predicates say no row passes, and the granules in which no element of an
 * array passes the predicates of the elements, by the zones of their leaves or the dictionary of a string leaf in the part. Every test errs towards reading: a predicate that no zone or mark can answer rules out nothing.
 *
 * The slab of a partition (the rows not yet in a part) is never ruled out by the time bounds, which are those of the parts, nor by a zone: only by the key range of its partition.
 */
#ifndef SIFT_COL_F2_PULL_PRUNE_H
#define SIFT_COL_F2_PULL_PRUNE_H

#include "col/f2/f2.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/sink/ext.h"
#include "col/f2/key/plan.h"
#include "col/granule/filter.h"
#include "table/f2/col_delta/col_delta.h"

typedef struct SiftF2PullPrune
{
	Relation	index;
	int			npred;
	const SiftColPred *pred;
	int			nzone_tests;
	const SiftColPrune *zone_tests;
	int			nelem;
	const SiftColPred *elem;
	bool		possible;		/* false: the predicates contradict one another, no row passes them */
	const struct SiftScopeRouter *router;	/* SiftF2PullSpec.router */
	SiftCfiltPred *cf;			/* of pred: the test of each on a chunk as it is stored, where cf_ok */
	bool	   *cf_ok;
	struct SiftPredSet *psets;
	SiftF2KeySet keys;
	SiftKeyPlan plan;
	SiftF2TimeWin win;

	/* the part being read */
	const SiftPart *part;
	const SiftSecDirEntry *zs;
	const SiftGranuleDesc *dir;
	int			nspans;
	int			span;
	uint32		next;			/* the next granule to look at, inside spans[span] */
	SiftF2Spans spans;
	uint32		end;			/* the first granule beyond the requested range */
	SiftZone  **zones;			/* of pred and then elem: the zones of the granules of the leaf, NULL: the part keeps none */
	SiftZone  **zone_by_leaf;	/* of zone_tests: indexed by leaf, reusing zones[] where they overlap */
	SiftCfiltPred *part_cf;		/* of pred: cf with the part's dictionary/FSST caches */
	struct SiftSkipReader *skip;
	struct SiftSkipQuery **sq;	/* of pred: skip-index queries against the open part */
	bool	   *elem_dict_none;	/* of elem: no string of the dictionary of its leaf in the part passes it */
	const SiftVariantExcSummary *exc;
	int			nexc;
	const SiftVariantExcSummary *patch;	/* of them, the leaves of granules a column delta patches */
	int			npatch;
	const struct SiftDaymask *daymask;
	bool		dm_use;
	int64		dm_lo;
	int64		dm_hi;
} SiftF2PullPrune;

/* The window without the time columns a column delta of the partition patches: the time bounds of its parts do not hold for them (SIFT_CDLA_DIRTY_TIME0/1) */
extern SiftF2TimeWin sift_f2_time_window_clean_flags(uint16 anchor_flags, const SiftF2TimeWin *w);

/* The granules of the open part to read from here on are those of the key marks inside [lo, hi) */
extern void sift_f2_pull_prune_range(SiftF2PullPrune *pr, uint32 lo, uint32 hi);
/*
 * The rows of granule g of the open part (rows: SIFT_CFILT_WORDS words) that pass the predicates of the rows, less those a predicate rules out on its chunk as stored (col/granule/filter.h):
 * loads eligible predicate chunks into lg on demand; a predicate with a value of the granule its leaf could not hold or a column delta patches rules out none.
 */
extern void sift_f2_pull_prune_rows(const SiftF2PullPrune *pr, SiftLazyGranule *lg, const SiftGranuleView *v, uint32 g, uint64 *rows);
/* The elements of the rows (a bit for each of the n rows of the layout) as ascending runs [runs[k][0], runs[k][1]), allocated in the current memory context; true: they are every element */
extern bool sift_f2_pull_elem_runs(const SiftArrayLayout *lay, const uint64 *rows, uint32 n, uint32 (**runs)[2], int *nruns);
typedef enum SiftF2ElemVerdict
{
	SIFT_F2_ELEMS_MAYBE,
	SIFT_F2_ELEMS_NONE_ZONE,	/* the zone of an element leaf of granule g rules every element out */
	SIFT_F2_ELEMS_NONE_DICT		/* the dictionary of a string leaf of the part holds no string that passes, its chunk in the granule (v), coded by it, holds no value it could not code (a JSON null is
								 * none), and no column delta patches it */
} SiftF2ElemVerdict;

#endif							/* SIFT_COL_F2_PULL_PRUNE_H */
