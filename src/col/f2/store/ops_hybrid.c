/*
 * col/f2/store/ops_hybrid.c - SiftHybridOps of format major 2: the scan of the store a BM25 text scan joins (Sift Hybrid Scan names what it reads), the survey of the granules the structured quals
 * leave, and the fold of the rows of a scan into the groups of an aggregate (col/f2/agg/scan.c). A sift_table's store decides visibility and has no undecided rows or scores; an index's scan hands the
 * rows over with the ones a leaf could not decide and the scores of the bridge.
 */
#include "postgres.h"

#include "access/genam.h"

#include "agg/hybrid/hybrid.h"
#include "col/f2/sink/sink.h"
#include "col/f2/store/store.h"
#include "col/f2/store/ops_int.h"
#include "col/f2/store/scan.h"
#include "col/f2/agg/scan.h"
#include "col/f2/agg/colstat.h"

typedef struct HybridSinkArg
{
	void		(*sink) (void *arg, const SiftHybridBatch *batch);
	void	   *arg;
	bool		table;
	AggVisMap	vis;			/* an index: the map is trusted for the rows of a part only while the part is current, for an MVCC snapshot, and not after a column delta moved its rows */
} HybridSinkArg;

static bool
vm_trusted(void *arg)
{
	AggVisMap  *m = arg;

	return sift_agg_vis_trusted(m) && !m->guard.remapped;
}

static void
hybrid_sink(void *arg, const SiftF2Batch *b)
{
	HybridSinkArg *a = arg;
	const int	words = (b->n + 63) / 64;
	uint64	   *any;
	SiftHybridBatch hb;

	if (a->table)
	{
		hb = (SiftHybridBatch) {.tid = b->tid,.live = b->live,.n = b->n,.exact_vis = true,.cols = b->views};
		a->sink(a->arg, &hb);
		return;
	}
	any = palloc(Max(words, 1) * sizeof(uint64));
	sift_agg_vis_part(&a->vis, b->part);
	hb = (SiftHybridBatch) {.tid = b->tid,.live = any,.maybe = b->maybe,.score = b->scores,.n = b->n,.exact_vis = false,.vm_trusted = vm_trusted,.vm_arg = &a->vis,.cols = b->views};
	for (int w = 0; w < words; w++)
		any[w] = b->live[w] | b->maybe[w];
	a->sink(a->arg, &hb);
	pfree(any);
}

/* the columns the sink reads are folded by the fold of the aggregate, which takes the NaN of a numeric or refuses it for the aggregate that cannot (col/f2/agg/scan_fill.c) */
static bool *
folded_leaves(const SiftHybridScan *s, const SiftF2Store *store)
{
	bool	   *nan_leaves = palloc0(Max(store->ncols, 1) * sizeof(bool));

	for (int i = 0; i < s->nleaves; i++)
		nan_leaves[s->leaves[i]] = true;
	return nan_leaves;
}

static void
table_scan(const SiftHybridScan *s, HybridSinkArg *a)
{
	const SiftStoreQuals *q = (const SiftStoreQuals *) s->quals;
	SiftF2Store *store = sift_f2_store_open(s->heap);
	SiftStoreScanOpts o = {.rel = s->heap,.store = store,.snap = s->snap,.preds = q->preds,.npreds = q->npreds,.leaves = s->leaves,.nleaves = s->nleaves,
		.nan_leaves = folded_leaves(s, store),.bridge = s->bridge,.bridge_seen = s->granules_seen,.bridge_skipped = s->granules_skipped};

	SIFT_INVARIANT(!q->recheck, "sift: a hybrid scan of a table with a qual its store does not decide exactly (core/store/table_qual.c)");
	if (q->possible)
		sift_f2_store_scan_sink(&o, hybrid_sink, a);
}

static IndexScanDesc
index_scan(const SiftHybridScan *s)
{
	IndexScanDesc scan = sift_index_beginscan(s->heap, s->index, s->snap, s->nkeys);

	index_rescan(scan, s->keys, s->nkeys, NULL, 0);
	return scan;
}

static void
hybrid_scan(const SiftHybridScan *s, void (*sink) (void *arg, const SiftHybridBatch *batch), void *arg)
{
	HybridSinkArg a = {sink, arg, s->index == NULL};
	IndexScanDesc scan;

	if (a.table)
	{
		table_scan(s, &a);
		return;
	}
	sift_agg_vis_init(&a.vis, CurrentMemoryContext);
	sift_agg_vis_fence(&a.vis, s->index, s->snap, sift_vis_f2_manifest_now(s->index));
	scan = index_scan(s);
	if (s->n_ext_preds > 0 || s->bridge)
		sift_f2_scan_set_ext_preds(scan, s->ext_preds, s->n_ext_preds, s->parts_skipped);
	if (s->bridge)
	{
		sift_f2_scan_set_bridge(scan, s->bridge, s->granules_seen, s->granules_skipped);
		if (s->heap_decide)
			sift_f2_scan_set_heap_decide(scan);
	}
	sift_f2_scan_sink_maybe(scan, hybrid_sink, &a, s->leaves, s->nleaves);
	index_endscan(scan);
	sift_agg_vis_free(&a.vis);
}

static uint64
hybrid_survey(const SiftHybridScan *s)
{
	IndexScanDesc scan = index_scan(s);
	uint64		n;

	if (s->n_ext_preds > 0)
		sift_f2_scan_set_ext_preds(scan, s->ext_preds, s->n_ext_preds, NULL);
	n = sift_f2_scan_survey(scan);
	index_endscan(scan);
	return n;
}

static bool
hybrid_table_has_preds(const struct SiftStoreQuals *q)
{
	return ((const SiftStoreQuals *) q)->npreds > 0;
}

const SiftHybridOps sift_f2_hybrid_ops = {
	.numeric_keys = true,
	.facet_docvalues = true,
	.scan = hybrid_scan,
	.survey = hybrid_survey,
	.table_has_preds = hybrid_table_has_preds,
	.fold_begin = sift_agg_fold_begin,
	.fold_cols = sift_agg_fold_cols,
	.fold_batch_scored = sift_agg_fold_batch_scored,
	.fold_end = sift_agg_fold_end
};
