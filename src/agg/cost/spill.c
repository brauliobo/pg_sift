/*
 * agg/cost/spill.c - what the scan pays for the groups that do not fit the memory of a hash aggregate (agg/cost/card.h sift_agg_group_spill_cost).
 */
#include "postgres.h"

#include "miscadmin.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"

#include "agg/acc_type.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/engine.h"
#include "agg/expr/pg.h"
#include "agg/ht/ht.h"
#include "agg/unnest/jsonb.h"

/* The column a key takes its values from: itself, or the one input of the derivation that computes it; NULL when the derivation reads several */
static const SiftAggCol *
key_source(const SiftAggSpec *spec, const SiftAggCol *k)
{
	const SiftAggDerive *d = k->derive > 0 ? &spec->derive[k->derive - 1] : NULL;
	SiftAggPgItem it = {.nin = 1};

	if (d == NULL)
		return k;
	if (d->kind == SVD_PG_EXPR)
		sift_agg_pgexpr_item(spec, d, &it);
	return d->ncond == 0 && it.nin == 1 ? &d->src : NULL;
}

/* The NDV of the column a key takes its values from, for rows rows of total; 0 when it has none known */
static double
key_ndv(const SiftAggSpec *spec, const SiftCardStatsView *view, const SiftAggCol *k, double total, double rows)
{
	const bool	column = k->src == SAGG_SRC_ATTR && k->attno > 0 && k->attno < SIFT_AGG_ELEM_VATT;
	const int	leaf = view == NULL ? -1 : k->jleaf > 0 ? k->jleaf - 1 :
		(column ? (spec->is_table ? k->attno - 1 : sift_agg_rel_card_leaf(spec->relid, k->attno - 1)) : -1);
	const SiftColCardStats *c = leaf >= 0 ? sift_card_col(view, (uint32) leaf) : NULL;

	if (c != NULL && (c->flags & SIFT_CSTAT_HAS_NDV) && c->ndv_est > 0)
		return sift_card_ndv(c->ndv_est, total, rows);
	return column && k->jleaf == 0 ? sift_agg_key_pg_ndv(spec->relid, spec->is_table, k->attno, rows) : 0;
}

/*
 * Bound the groups of several keys by the damped product of their NDVs (sift_card_ndv_multi), never under the NDV of one key: a key computed from one column has no more values than
 * it; a key of several columns or of none known bounds nothing
 */
static double
spill_groups_bound(const SiftAggSpec *spec, double groups, double rows)
{
	const SiftCardStatsView *view;
	double		total,
				ndvs[SIFT_AGG_MAX_KEYS];

	if (spec->nkeys <= 1 || !OidIsValid(spec->relid))
		return groups;
	view = sift_agg_rel_card_view(spec->relid, spec->is_table);
	total = view != NULL ? Max((double) view->total_live_rows, 1.0) : Max(rows, 1.0);
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggCol *src = key_source(spec, &spec->key[i]);

		ndvs[i] = src != NULL ? key_ndv(spec, view, src, total, Max(rows, 1.0)) : 0;
		if (ndvs[i] <= 0)
			return groups;
	}
	return Min(groups, sift_card_ndv_multi(ndvs, spec->nkeys, Max(rows, 1.0), 0));
}

/* Spill cost of groups exceeding hash memory (work_mem * hash_mem_multiplier), priced like PostgreSQL cost_agg. */
Cost
sift_agg_group_spill_cost(const SiftAggSpec *spec, double groups, double rows, double *need_bytes)
{
	const double eff = spill_groups_bound(spec, groups, rows),
				per_group = sizeof(SiftAggSlot64) + 1 + Max(spec->nkeys - 1, 0) * sizeof(int64) + Max(spec->naggs, 1) * sizeof(AggAcc),
				budget = (double) get_hash_memory_limit(),
				held = budget / (per_group * SIFT_AGG_GROUP_HEADROOM),
				spilled = eff > held ? rows * (1.0 - held / eff) : 0,
				pages = spilled * (SIFT_AGG_SPILL_ROW_FIXED + SIFT_AGG_SPILL_VALUE_BYTES * (spec->nkeys + spec->naggs)) / BLCKSZ;

	*need_bytes = eff * per_group;
	if (*need_bytes <= budget || spec->nkeys == 0)
		return 0;
	return pages * 2.0 * (random_page_cost + seq_page_cost) + spilled * 2.0 * cpu_tuple_cost;
}
