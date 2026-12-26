/*
 * col/f2/agg/bridge.h - what the index of format major 2 gives the operators of Sift Aggregate (agg/vexpr.h): the format that owns an index, says what it holds and how it is sorted,
 * opens its batches (col/f2/agg/bridge.c), the Top-N tournament source (col/f2/agg/topn.c) and the statistics for the planner (col/f2/agg/card.c). All of it is bound once at load by sift_f2_agg_format_init() (col/f2/agg/format.c).
 *
 * The functions below that take no server are the decisions the sources make about the order of a part: whether the leading key of a part reads in the order the query asks, or in the
 * reverse of it, and which granule of such a part is read first and which next. They are shared by the sources and by the standalone tests.
 */
#ifndef SIFT_COL_F2_AGG_BRIDGE_H
#define SIFT_COL_F2_AGG_BRIDGE_H

#include "postgres.h"

#include "agg/cost/card_est.h"
#include "agg/topn/topn.h"
#include "agg/vexpr.h"
#include "col/f2/agg/read.h"

typedef enum SiftF2OrderMatch
{
	SF2_ORDER_NONE,				/* the part is not in an order the query reads in one direction */
	SF2_ORDER_EXACT,			/* the part reads in the order of the query: its first granule has the best rows */
	SF2_ORDER_REVERSE			/* the part reads in the reverse of it: its last granule has the best rows, and the granules are read backwards */
} SiftF2OrderMatch;

/*
 * The distinct values of a column over all the parts from those of the parts that were read: never below the part with the most, and each of the others adds half of what it has beyond that
 * (the parts overlap in their values), scaled by the rows the parts not read have over those read; never above the sum scaled so, nor the rows.
 */

/* The batches of the input over a sift_col index (SiftStoreOps.open of an index): the partitions and parts the bounds of the quals leave, in the order of the keys when sorted */
extern SiftAggSource *sift_f2_agg_index_open(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted);

/*
 * The rows of granules judged as a source judges them (the Top-N source reads granules by its own order): the quals of the input and the heap. The leaves are those the input, its masks and
 * the sort key of the index need; the window, the bounds and the zones of the quals' bounds tell what a unit can hold.
 */
typedef struct F2Src F2Eval;

/* The Top-N tournament source over the index (SiftAggTopNOpen of agg/topn/topn.h) */
extern bool sift_f2_agg_topn_open(EState *estate, const SiftAggTopNSpec *spec, const SiftAggInput *in, const SiftAggVexpr *quals, List *clauses, SiftAggTopNSource *dst);

/* The statistics of the index or the sift_table folded when its parts were written, cached with the plan snapshot of the relation; NULL when it has none (col/f2/agg/card.c) */
extern double sift_f2_agg_range_prune(Oid indexoid, const List *quals);
extern const SiftCardStatsView *sift_f2_agg_card_view(Oid relid, bool is_table);

#endif							/* SIFT_COL_F2_AGG_BRIDGE_H */
