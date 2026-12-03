/*
 * agg/store.c - what the operators of Sift Aggregate ask of the format of a relation: the SiftStoreOps the registry finds (core/store/ops.h). An optional capability a format leaves out
 * (NULL) answers as no order, no statistics and no leaf, and the operator that needs it is not planned.
 */
#include "postgres.h"

#include "fmgr.h"

#include "agg/vexpr.h"
#include "core/catalog.h"

#ifdef SIFT_TESTING
uint64		sift_foreign_probes;

PG_FUNCTION_INFO_V1(sift_test_foreign_probes);

/* (reset bool) The relations that are none of ours which a planner hook opened since the last reset: each one is a lock and a relcache lookup a plain statement pays */
Datum
sift_test_foreign_probes(PG_FUNCTION_ARGS)
{
	int64		n = (int64) sift_foreign_probes;

	if (PG_GETARG_BOOL(0))
		sift_foreign_probes = 0;
	PG_RETURN_INT64(n);
}
#endif

bool
sift_agg_rel_owned(Oid relid, bool is_table)
{
	return sift_store_ops_for_oid(relid, is_table) != NULL;
}

bool
sift_agg_rel_ordered(Oid relid, bool is_table)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(relid, is_table);

	return ops != NULL && ops->order != NULL;
}

bool
sift_agg_input_holds(const SiftAggInput *in, int att, SiftAggClass cls)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(in->indexoid, in->is_table);

	return ops != NULL && ops->leaf_holds(in->indexoid, in->is_table, in->part_att != NULL && att > 0 && att <= in->nkeys ? in->part_att[att - 1] : att, cls);
}

bool
sift_agg_rel_sorted_by(Oid relid, bool is_table, const int *atts, int n)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(relid, is_table);

	return ops != NULL && ops->order != NULL && ops->order->sorted_by(relid, is_table, atts, n);
}

const SiftCardStatsView *
sift_agg_rel_card_view(Oid reloid, bool is_table)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(reloid, is_table);

	return ops != NULL && ops->card_view != NULL ? ops->card_view(reloid, is_table) : NULL;
}

int
sift_agg_rel_card_leaf(Oid indexoid, int col)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(indexoid, false);

	return ops != NULL && ops->card_leaf != NULL ? ops->card_leaf(indexoid, col) : -1;
}

double
sift_agg_rel_row_frac(Oid relid)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(relid, true);
	SiftStoreStats st = {0};

	return ops != NULL && ops->stats(relid, true, &st) ? st.row_frac : 0.0;
}

double
sift_agg_index_addr_frac(Oid indexoid)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(indexoid, false);
	SiftStoreStats st = {0};

	return ops != NULL && ops->stats(indexoid, false, &st) ? st.addr_frac : 0.0;
}

SiftAggSource *
sift_agg_rel_open(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(in->indexoid, in->is_table);

	SIFT_INVARIANT(ops != NULL, "relation %u is owned by no storage format", in->indexoid);
	return ops->open(estate, in, quals, sorted);
}

bool
sift_agg_rel_par_ok(Oid relid, bool is_table)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(relid, is_table);

	return ops != NULL && ops->par != NULL && ops->par->source_plan != NULL;
}

void
sift_agg_rel_par_plan(EState *estate, const SiftAggInput *in, SiftParPlan *out)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(in->indexoid, in->is_table);

	SIFT_INVARIANT(ops != NULL && ops->par != NULL && ops->par->source_plan != NULL,
				   "relation %u has no parallel source planner", in->indexoid);
	ops->par->source_plan(estate, in, out);
}
