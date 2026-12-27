/*
 * agg/hybrid/int.h - shared between hybrid_plan.c and hybrid_exec.c: the layout of the Sift Hybrid Scan plan and the entry points of its path and executor.
 *
 * Sift Hybrid Aggregate lays its plan out the same way (custom_private = ints, qinfo, estimate, then the packed SiftAggSpec; custom_exprs = the query, the pushed quals, then the clauses the heap
 * decides, whose qinfo kinds are SHQ_RESIDUAL and SHQ_EXISTS), with scanrelid 0 and a custom_scan_tlist of the keys and aggregates of the groups followed by the Vars the quals read.
 *
 * CustomScan layout (scanrelid is the heap, custom_scan_tlist the Vars of the rel the query reads, then every sift.score of it):
 *   custom_private = list_make3(ints, qinfo, estimate)
 *     ints         = SiftHybridPriv fields as an integer list
 *     qinfo        = of each pushed qual three integers: its SiftHybQualKind, the column of the store's index it is on, whether its pattern folds or the key-set cap (SHQ_KEYSET)
 *     estimate     = SIFT_NHYBE float8 Consts, the numbers of the planner that the executor takes the direction of SIFT_HYB_ADAPTIVE from
 *   custom_exprs   = the query (an expression: a Const, a Param, a stable function of them), then the pushed quals with their column on the left: the Params of both are what makes
 *                    the scan rescan when one changes, and what setrefs.c keeps true
 *   plan.qual      = every qual of the scan (the pushed and the others), which the executor's scan keeps for the rows it returns
 */
#ifndef SIFT_HYBRID_INT_H
#define SIFT_HYBRID_INT_H

#include "postgres.h"

#include "access/relscan.h"
#include "access/skey.h"
#include "miscadmin.h"
#include "nodes/extensible.h"
#include "nodes/pathnodes.h"

#include "agg/hybrid/hybrid.h"
#include "bm25/doc.h"
#include "bm25/eval/eval.h"

/*
 * Shared rank-verify rule for agg/text.c and agg/hybrid/store.c: fetch the
 * heap only when the document text is needed for recheck; otherwise defer
 * visibility to the downstream scan for surviving rows.
 */
static inline bool
sift_rank_verify_doc(SiftVis *vis, TupleTableSlot *slot, ItemPointer tid, bool want_doc, text **doc,
					 text *(*read_doc) (void *arg), void *arg)
{
	if (!want_doc)
	{
		if (doc != NULL)
			*doc = NULL;
		return true;
	}
	if (!sift_vis_fetch(vis, tid, slot))
		return false;
	*doc = read_doc(arg);
	return *doc != NULL;
}

/* The matches of an unranked iteration of a text plan as keys, in heap order: a SiftHybridHitFn (hybrid.h) over a SiftMatchKeys that sift_iter_begin filled in */
typedef struct SiftMatchKeys
{
	SiftMatchIter *it;
	SiftPageMatch pm;
	int			word;
} SiftMatchKeys;

/* The next match of a page in heap order, taken off the page from *word on (the next page starts at word 0) */
extern bool sift_match_page_next(SiftPageMatch *pm, int *word, SiftKey *key);

extern PGDLLIMPORT const CustomScanMethods sift_hybrid_plan_methods;
extern PGDLLIMPORT const CustomScanMethods sift_hybrid_agg_plan_methods;

#endif							/* SIFT_HYBRID_INT_H */
