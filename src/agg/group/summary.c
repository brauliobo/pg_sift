#include "postgres.h"

#include "agg/group/compact.h"
#include "agg/group/int.h"
#include "agg/group/rows.h"

uint64
sift_agg_group_bytes(const SiftAggGroup *g)
{
	uint64		bytes = group_bulk_bytes(g) + group_dist_bytes(g);

	for (int s = 0; s < g->nsets; s++)
		bytes += g->set[s].nk > 0 ? agg_set_bytes(&g->set[s]) + group_compact_bytes(&g->set[s]) : 0;
	return Max(g->peak_bytes, bytes);
}

uint64
sift_agg_group_budget(const SiftAggGroup *g)
{
	return g->budget == UINT64_MAX ? 0 : g->budget;
}

void
sift_agg_group_spill_stats(const SiftAggGroup *g, uint64 *puts, uint64 *bytes)
{
	*puts = g->dist_spill_puts;
	*bytes = g->dist_spill_bytes;
	for (int s = 0; s < g->nsets; s++)
	{
		if (g->set[s].dstate.dist != NULL)
		{
			const SiftDistinctStats *st = sift_distinct_stats(g->set[s].dstate.dist);

			*puts += st->spilled_records;
			*bytes += st->spilled_bytes;
		}
		if (g->set[s].spill != NULL)
		{
			*puts += sift_gspill_puts(g->set[s].spill);
			*bytes += sift_gspill_bytes(g->set[s].spill);
		}
	}
	group_rows_stats(g, puts, bytes);
}

uint64
sift_agg_group_spill_parts(const SiftAggGroup *g)
{
	uint64		parts = g->dist_spill_parts;

	for (int s = 0; s < g->nsets; s++)
	{
		if (g->set[s].dstate.dist != NULL)
			parts += sift_distinct_stats(g->set[s].dstate.dist)->passes;
		if (g->set[s].spill != NULL && sift_gspill_puts(g->set[s].spill) > 0)
			parts += sift_gspill_nparts(g->set[s].spill);
	}
	return parts;
}

const char *
sift_agg_group_mode(const SiftAggGroup *g)
{
	if (g->spec->nkeys == 0)
		return "Global accumulator";
	return g->used_twolevel ? "Two-level hash table" : "Hash table";
}

const AggAcc *
group_tlht_next(const SiftAggGroup *g, AggSet *set, Datum *values, bool *isnull)
{
	const SiftSaltedHT *bht = NULL;
	const SiftAggSlot64 *s;

	while (set->tlht_bucket < SIFT_TWOLEVEL_BUCKETS)
	{
		if (set->tlht->bucket_init[set->tlht_bucket])
		{
			bht = &set->tlht->buckets[set->tlht_bucket];
			set->emit_at = sift_ht_next_occupied(bht, set->emit_at);
			if (set->emit_at < bht->capacity)
				break;
		}
		set->tlht_bucket++;
		set->emit_at = 0;
		bht = NULL;
	}
	if (bht == NULL)
		return NULL;
	s = &bht->slots[set->emit_at++];
	group_key_datums(g, set, bht, s, values, isnull, AGG_KEYS_ALL);
	return (const AggAcc *) sift_ht_ext(bht, s);
}
