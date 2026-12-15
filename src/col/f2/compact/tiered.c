/*
 * col/f2/compact/tiered.c - ClickHouse-style geometric size-ratio tiered compaction selector of last-level parts.
 */
#include "core/host.h"
#include "core/bounds.h"
#include "core/limits.h"

#include "col/f2/compact/compact.h"

typedef struct TierItem
{
	const SiftPartDesc *d;
	int			idx;
} TierItem;

static int
tier_by_size(const void *a, const void *b)
{
	uint64		x = ((const TierItem *) a)->d->nbytes;
	uint64		y = ((const TierItem *) b)->d->nbytes;

	return x < y ? -1 : x > y;
}

#define SIFT_TIERED_MAX_PARTS	8

/*
 * Bounded O(N log N) tiered merge selector for L2 parts:
 * sorts plannable L2 parts under SIFT_HYBRID_PART_MAX_BYTES by size and sweeps a
 * bounded two-pointer window of [SIFT_TIERED_MIN_PARTS, SIFT_TIERED_MAX_PARTS]
 * comparable-sized parts fitting Min(budget, 512 MB), maximizing read-amp
 * reduction per byte written ((k - 1) / sum).
 */
int
sift_compact_pick_tiered(const SiftPartDesc *const *cands, const int *cand_idx, int ncands,
						 uint64 budget, bool *taken, const SiftPartDesc **out_at)
{
	TierItem   *items;
	uint64		cap = Min(budget, SIFT_HYBRID_PART_MAX_BYTES);
	int			n = 0,
				best_s = -1,
				best_e = -1;
	uint64		best_bytes = UINT64_MAX;
	double		best_score = -1.0;

	if (ncands < SIFT_TIERED_MIN_PARTS)
		return 0;
	items = palloc(ncands * sizeof(TierItem));
	for (int i = 0; i < ncands; i++)
		if (cands[i]->nbytes < SIFT_HYBRID_PART_MAX_BYTES)
			items[n++] = (TierItem) {.d = cands[i],.idx = cand_idx[i]};
	if (n < SIFT_TIERED_MIN_PARTS)
	{
		pfree(items);
		return 0;
	}
	qsort(items, n, sizeof(TierItem), tier_by_size);
	{
		uint64		sum = 0;

		for (int s = 0, e = 0; s + SIFT_TIERED_MIN_PARTS <= n; s++)
		{
			uint64		min_b = Max(items[s].d->nbytes, UINT64_C(1));

			if (e < s)
			{
				e = s;
				sum = 0;
			}
			while (e < n && e - s < SIFT_TIERED_MAX_PARTS)
			{
				uint64		nb = items[e].d->nbytes;

				if (e > s && (sum + nb > cap || nb > min_b * (uint64) SIFT_TIERED_SIZE_RATIO))
					break;
				sum += nb;
				e++;
			}
			if (e - s >= SIFT_TIERED_MIN_PARTS)
			{
				uint64		max_b = items[e - 1].d->nbytes;
				double		score = (double) (e - s - 1) / (double) Max(sum, UINT64_C(1));

				if (sum >= max_b * 2 && (score > best_score || (score == best_score && sum < best_bytes)))
				{
					best_s = s;
					best_e = e;
					best_bytes = sum;
					best_score = score;
				}
			}
			sum -= items[s].d->nbytes;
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

SiftCompactL0Pressure
sift_compact_l0_pressure(const SiftPartitionEntry *entries, int n)
{
	SiftCompactL0Pressure p = {.npartitions = (uint32) Max(n, 0)};
	const SiftPartitionEntry *best = NULL;
	const uint32 part_thresh = sift_limit(compact_l0_fanout, SIFT_COMPACT_L0_FANOUT);

	for (int i = 0; i < n; i++)
	{
		const SiftPartitionEntry *e = &entries[i];

		p.total_l0 += e->l0_count;
		if (e->l0_count > p.max_part_l0)
			p.max_part_l0 = e->l0_count;
		if (e->l0_count < 2)
			continue;
		p.partitions_with_pair++;
		if (!best || e->l0_count > best->l0_count ||
			(e->l0_count == best->l0_count && (e->total_bytes < best->total_bytes ||
			 (e->total_bytes == best->total_bytes && e->nparts > best->nparts))))
			best = e;
	}
	p.partition_pressured = p.max_part_l0 >= part_thresh;
	p.aggregate_crowded = sift_compact_l0_crowded_count(p.total_l0, p.npartitions);
	if (p.aggregate_crowded && best != NULL)
		p.target_part_id = best->part_id;
	return p;
}

uint64
sift_compact_pressure_target(const SiftPartitionEntry *entries, int n)
{
	sift_phase_visit(sift_resource_id(col_compact_plan, compact_pressure_target_visits, count));
	return sift_compact_l0_pressure(entries, n).target_part_id;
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
