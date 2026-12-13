/*
 * col/f2/compact/tiered.c - ClickHouse-style geometric size-ratio tiered compaction selector of last-level parts.
 */
#include "core/host.h"
#include "core/bounds.h"
#include "core/limits.h"

#include "col/f2/compact/compact.h"

/*
 * ClickHouse-style geometric size-ratio tiered merge selector for L2 parts:
 * among unclaimed plannable L2 parts under SIFT_HYBRID_PART_MAX_BYTES, finds a run
 * of >= SIFT_TIERED_MIN_PARTS comparable-sized parts whose total fits Min(budget, 512 MB)
 * and whose largest part is at most SIFT_TIERED_SIZE_RATIO * smallest (or sum >= 2 * max).
 * Returns the number of parts selected into out_at (0 if no tier is due).
 */
int
sift_compact_pick_tiered(const SiftPartDesc *const *cands, const int *cand_idx, int ncands,
						 uint64 budget, bool *taken, const SiftPartDesc **out_at)
{
	typedef struct TierItem
	{
		const SiftPartDesc *d;
		int			idx;
	} TierItem;

	TierItem   *items;
	uint64		cap = Min(budget, SIFT_HYBRID_PART_MAX_BYTES);
	int			best_s = -1,
				best_e = -1;
	uint64		best_bytes = UINT64_MAX;

	if (ncands < SIFT_TIERED_MIN_PARTS)
		return 0;
	items = palloc(ncands * sizeof(TierItem));
	for (int i = 0; i < ncands; i++)
		items[i] = (TierItem) {.d = cands[i],.idx = cand_idx[i]};
	for (int i = 1; i < ncands; i++)
	{
		TierItem	cur = items[i];
		int			j = i;

		while (j > 0 && items[j - 1].d->nbytes > cur.d->nbytes)
		{
			items[j] = items[j - 1];
			j--;
		}
		items[j] = cur;
	}
	for (int s = 0; s + SIFT_TIERED_MIN_PARTS <= ncands; s++)
	{
		uint64		sum = 0;
		uint64		min_b = Max(items[s].d->nbytes, UINT64_C(1));
		int			e = s;

		while (e < ncands)
		{
			uint64		nb = items[e].d->nbytes;

			if (nb >= SIFT_HYBRID_PART_MAX_BYTES)
				break;
			if (sum + nb > cap && e > s)
				break;
			if (e > s && nb > min_b * (uint64) SIFT_TIERED_SIZE_RATIO && sum < nb)
				break;
			sum += nb;
			e++;
		}
		if (e - s >= SIFT_TIERED_MIN_PARTS)
		{
			uint64		max_b = items[e - 1].d->nbytes;

			/* Require meaningful fan-in: sum >= 2 * largest part (avoids rewriting one big part with tiny ones) */
			if (sum >= max_b * 2 && sum < best_bytes)
			{
				best_s = s;
				best_e = e;
				best_bytes = sum;
			}
		}
	}
	if (best_s < 0)
	{
		pfree(items);
		return 0;
	}
	for (int i = best_s; i < best_e; i++)
	{
		taken[items[i].idx] = true;
		out_at[i - best_s] = items[i].d;
	}
	pfree(items);
	return best_e - best_s;
}

uint64
sift_compact_pressure_target(const SiftPartitionEntry *entries, int n)
{
	sift_phase_visit(sift_resource_id(col_compact_plan, compact_pressure_target_visits, count));
	const SiftPartitionEntry *best = NULL;

	if (!sift_compact_l0_crowded(entries, n))
		return 0;
	for (int i = 0; i < n; i++)
	{
		const SiftPartitionEntry *e = &entries[i];

		if (e->l0_count < 2)
			continue;
		if (!best || e->l0_count > best->l0_count ||
			(e->l0_count == best->l0_count && (e->total_bytes < best->total_bytes ||
			 (e->total_bytes == best->total_bytes && e->nparts > best->nparts))))
			best = e;
	}
	return best ? best->part_id : 0;
}

bool
sift_compact_l0_crowded_count(uint64 l0, uint32 n)
{
	return l0 >= Max((uint64) 2 * n, (uint64) sift_limit(compact_l0_max, SIFT_COMPACT_L0_MAX));
}

bool
sift_compact_l0_crowded(const SiftPartitionEntry *entries, int n)
{
	uint64		l0 = 0;

	for (int i = 0; i < n; i++)
		l0 += entries[i].l0_count;
	return sift_compact_l0_crowded_count(l0, n);
}
