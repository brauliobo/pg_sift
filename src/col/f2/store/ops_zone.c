/*
 * col/f2/store/ops_zone.c - SiftZoneOps and SiftStoreParOps of format major 2: the aggregate scan of the parts of a relation (col/f2/agg/scan.c) over the granules its zones, dictionaries and skipping
 * indexes leave, the predicates of the statement's quals a sift_table decides on its leaves (f2_store_scan.h), and the units of a parallel scan.
 */
#include "postgres.h"

#include "col/f2/store/store.h"
#include "col/f2/store/ops_int.h"
#include "col/f2/store/scan.h"
#include "col/f2/agg/format.h"
#include "col/f2/agg/scan.h"
#include "col/f2/plan_stream.h"
#include "col/f2/point_dir.h"

static struct SiftStoreQuals *
zone_compile_quals(Relation heap, List *indexqual, List *jsonqual, MemoryContext cx)
{
	SiftStoreQuals *q = MemoryContextAllocZero(cx, sizeof(SiftStoreQuals));

	sift_f2_store_compile_quals(heap, sift_f2_store_open(heap), indexqual, jsonqual, cx, q);
	return q;
}

static void
zone_bind_quals(Relation heap, struct SiftStoreQuals *q, ExprContext *econtext)
{
	sift_f2_store_bind_quals(heap, sift_f2_store_open(heap), q, econtext);
}

static bool
zone_quals_keys(const struct SiftStoreQuals *q, ScanKey *keys, int *nkeys)
{
	if (!q->possible)
		return false;
	*keys = q->keys;
	*nkeys = q->nkeys;
	return true;
}

const SiftZoneOps sift_f2_zone_ops = {
	.table_text = true,
	.table_star = true,
	.table_json = true,
	.in_keys_max = SIFT_POINT_MAX_VALUES,
	.compile_quals = zone_compile_quals,
	.bind_quals = zone_bind_quals,
	.quals_keys = zone_quals_keys,
	.scan_table = sift_agg_scan_table,
	.scan_run = sift_agg_scan_run_ext,
	.scan_arms = sift_agg_scan_run_arms
};

const SiftStoreParOps sift_f2_par_ops = {
	.begin = sift_agg_scan_begin,
	.plan_window = sift_f2_plan_window,
	.plan_stream = sift_agg_scan_plan_stream,
	.morsel_begin_stream = sift_agg_scan_morsel_stream,
	.morsel_set_cdview = sift_agg_scan_morsel_set_cdview,
	.plan = sift_agg_scan_plan,
	.morsel_begin = sift_agg_scan_morsel_begin,
	.morsel = sift_agg_scan_morsel,
	.unmatched = sift_agg_scan_unmatched,
	.end = sift_agg_scan_end,
	.zones = sift_agg_scan_zones,
	.source_plan = sift_f2_agg_source_par_plan
};
