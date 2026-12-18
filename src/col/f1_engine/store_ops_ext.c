/*
 * col/f1_engine/store_ops_ext.c - SiftPreaggOps of Format 1 (core/store/ops.h): whether the index keeps cubes (col/f1/preagg/preagg.h) and the share of its rows they answer for a
 * statement, and for the tests the first dimension of the stored cube that keeps a measure, as the leaves of the Format 1 layout. The files of col/f1_engine/ are the part of the Format 1 store that reads the engine's headers (agg/), which a file of col/f1/ may not include
 * (scripts/check/format-isolation.py); they move into col/f1/ once those headers are format-neutral. The order ops are in f1_store_ops_order.c.
 */
#include "postgres.h"

#include "agg/engine.h"
#include "col/source_fold.h"
#include "col/f1/reader.h"
#include "col/f1/store_ops.h"
#include "core/store/ops.h"
#include "table/f1/rel.h"

static bool
preagg_keeps_cubes(Oid relid, bool is_table)
{
	const SiftF1Rel r = sift_f1_rel_open(relid, is_table);
	SiftSrcPreagg pa;

	memset(&pa, 0, sizeof(pa));
	sift_f1_reader_of(is_table)->preagg(r.rel, &pa);
	sift_f1_rel_close(&r);
	return pa.aggs && pa.ndims > 0;
}

static double
preagg_answered(Oid relid, bool is_table, const SiftAggSpec *spec, List *quals)
{
	if (is_table)
		return 0.0;

	const SiftF1Rel r = sift_f1_rel_open(relid, is_table);
	const SiftF1ReaderOps *rd = sift_f1_reader_of(is_table);
	SiftAggScanStats stats = {0};
	SiftSrcStats st = {0};
	SiftSrcPreagg pa = {0};
	const SiftF1UnitSink *sink = sift_f1_cube_begin(&(SiftSrcFoldArgs) {.spec = spec,.stats = &stats,.host = r.rel,.is_table = is_table,.quals = quals}, NULL, CurrentMemoryContext);
	double		coverage = 0.0;

	if (sink != NULL)
	{
		rd->preagg(r.rel, &pa);
		coverage = sift_f1_rollup_coverage(sink, &pa, r.rel);
	}
	if (coverage > 0.0)
		rd->stats(r.rel, &st);
	sift_f1_rel_close(&r);
	return Max(st.exact_frac + coverage - 1.0, 0.0);
}

static double
preagg_stored_share(const SiftAggSpec *spec)
{
	return preagg_answered(spec->relid, spec->is_table, spec, NIL);
}

const SiftPreaggOps f1_preagg_ops = {
	.keeps_cubes = preagg_keeps_cubes,
	.answered = preagg_answered,
	.stored_share = preagg_stored_share
};
