/*
 * agg/group/sets.c - grouping sets summed from one of them. When every set lies inside one (ROLLUP, CUBE, the sets of a report: (a, b), (a), (b), ()) and the states of every
 * aggregate add exactly, the rows of a batch go to that set alone and the groups of the others are the sums of its groups, so that a row is hashed and its aggregates updated
 * once instead of once per set. The sums are made before the groups of that set leave its table (the end of the scan, a spill, the export of a participant of a parallel run),
 * and before the state takes groups of every set from elsewhere: a full table that starts sending the rows of its other groups away, or the records of the other participants of a
 * parallel run, whose sets are summed already. Such a state updates every set from then on (group_sets_unfold).
 */
#include "postgres.h"

#include "miscadmin.h"

#include "agg/gpu/scan.h"
#include "agg/group/int.h"

/* Counts, sums and averages of integers and numerics, minima and maxima, under a FILTER or not (a group of the set summed from has the rows of each of its groups whether
 * or not they pass the clause, and the state of an aggregate holds only those that do): float sums would add in another order than the rows came in, the others keep what does not add */
static bool
fold_agg(const SiftAggCall *a)
{
	const SiftAggClass c = sift_agg_col_class(&a->arg);

	switch (a->kind)
	{
		case SAGG_COUNT_STAR:
		case SAGG_COUNT:
		case SAGG_GROUPING:
			return true;
		case SAGG_SUM:
		case SAGG_AVG:
			return c == SAGG_C_I32 || c == SAGG_C_I64;
		case SAGG_MIN:
		case SAGG_MAX:
			return c == SAGG_C_I32 || c == SAGG_C_I64 || c == SAGG_C_F64 || c == SAGG_C_TEXT;
		default:
			return false;
	}
}

int
sift_agg_spec_fold_set(const SiftAggSpec *spec)
{
	if (spec->nsets < 2 || spec->topk > 0)
		return -1;
	for (int j = 0; j < spec->naggs; j++)
		if (!fold_agg(&spec->agg[j]))
			return -1;
	for (int s = 0; s < spec->nsets; s++)
	{
		bool		all = true;

		for (int c = 0; c < spec->nsets; c++)
			all &= (spec->set_mask[c] & ~spec->set_mask[s]) == 0;
		if (all)
			return s;
	}
	return -1;
}

/* The groups of a set: one for the set of no keys, whose table is never made */
static uint32
set_groups(const AggSet *set)
{
	return set->nk == 0 ? 1 : set->ht.count;
}

/* The set with the fewest groups among those summed already that holds every key of set t (a set written twice holds the other) */
static int
parent_of(const SiftAggGroup *g, int t, const bool *done)
{
	int			best = -1;

	for (int p = 0; p < g->nsets; p++)
		if (done[p] && (g->set[t].mask & ~g->set[p].mask) == 0 && (best < 0 || set_groups(&g->set[p]) < set_groups(&g->set[best])))
			best = p;
	SIFT_INVARIANT(best >= 0, "grouping set %d has no set summed already that holds its keys", t);
	return best;
}

static void
fold_spill(SiftAggGroup *g, AggSet *set)
{
	if (set->nk == 0)
		return;
	group_spill_set(g, set);
	if (set->spill != NULL)
		sift_gspill_flush(set->spill);
}

static void
fold_into(SiftAggGroup *g, const AggSet *from, const SiftSaltedHT *ht, AggSet *to, uint64 limit)
{
	const uint64 arena_mark = g->tx.cap;
	int			pos[SIFT_AGG_MAX_KEYS];

	if (from->nk == 0)
	{
		for (int j = 0; j < g->spec->naggs; j++)
			group_merge_acc(g, &g->spec->agg[j], &to->plain[j], &from->plain[j]);
		return;
	}
	for (int i = 0; i < to->nk; i++)
		for (int p = 0; p < from->nk; p++)
			if (from->kidx[p] == to->kidx[i])
				pos[i] = p;
	uint32		n = 0;

	for (uint32 i = sift_ht_next_occupied(ht, 0); i < ht->capacity; i = sift_ht_next_occupied(ht, i + 1))
	{
		int64		key[SIFT_AGG_MAX_KEYS];
		SiftAggStrIn str[SIFT_AGG_MAX_KEYS];
		uint64		nulls,
					to_nulls = 0;
		const AggAcc *src;
		AggAcc	   *dst;

		group_slot_keys(g, from, ht, &ht->slots[i], key, str, &nulls);
		for (int k = 0; k < to->nk; k++)
			to_nulls |= ((nulls >> pos[k]) & 1) << k;
		src = (const AggAcc *) sift_ht_ext(ht, &ht->slots[i]);
		dst = to->nk == 0 ? to->plain : (AggAcc *) sift_ht_ext(&to->ht, group_slot_of(g, to, &to->ht, key, str, to_nulls));
		for (int j = 0; j < g->spec->naggs; j++)
			group_merge_acc(g, &g->spec->agg[j], &dst[j], &src[j]);
		if ((++n & 31) == 0)
		{
			CHECK_FOR_INTERRUPTS();
			if (to->nk > 0 && sift_ht_bytes(&to->ht) + (g->tx.cap - Min(g->tx.cap, arena_mark)) > limit)
				fold_spill(g, to);
		}
	}
}

static void
fold_partitions(SiftAggGroup *g, AggSet *fine)
{
	SiftGroupSpillIter *it;
	const SiftSaltedHT *ht;
	const uint64 min_table = 2 * SIFT_HT_MIN_SLOTS * (sizeof(SiftAggSlot64) + 1 + g->stride);
	const uint64 limit = Max(min_table, g->budget / 4 / (g->own_recs ? 1 : g->nsets - 1));

	group_spill_set(g, fine);
	it = sift_gspill_iter_begin(fine->spill, (g->budget - g->dist_budget) / 4 * 3, false);
	while ((ht = sift_gspill_iter_next(it)) != NULL)
		for (int t = 0; t < g->nsets; t++)
			if (&g->set[t] != fine)
			{
				CHECK_FOR_INTERRUPTS();
				fold_into(g, fine, ht, &g->set[t], limit);
				if (g->own_recs)
					fold_spill(g, &g->set[t]);
			}
	sift_gspill_iter_end(it);
}

void
group_sets_settle(SiftAggGroup *g)
{
	MemoryContext old;
	bool	   *done;
	AggSet	   *fine;

	if (!g->fold_owed)
		return;
	g->fold_owed = false;
	old = MemoryContextSwitchTo(g->cx);
	fine = &g->set[g->fold];
	if (g->dist_put == NULL &&
		(fine->spill != NULL || (!g->fold_off && fine->nk > 0 && fine->ht.count > 0 && sift_ht_bytes(&fine->ht) + g->tx.cap > g->budget / g->nsets)))
	{
		fold_partitions(g, fine);
		MemoryContextSwitchTo(old);
		return;
	}
	done = palloc0(g->nsets * sizeof(bool));
	done[g->fold] = true;
	for (int nk = g->set[g->fold].nk; nk >= 0; nk--)
		for (int t = 0; t < g->nsets; t++)
			if (!done[t] && g->set[t].nk == nk)
			{
				AggSet	   *from = &g->set[parent_of(g, t, done)];

				fold_into(g, from, &from->ht, &g->set[t], UINT64_MAX);
				done[t] = true;
			}
	pfree(done);
	MemoryContextSwitchTo(old);
}

void
group_sets_unfold(SiftAggGroup *g)
{
	group_sets_settle(g);
	g->fold_off = true;
}
