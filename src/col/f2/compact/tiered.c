/*
 * col/f2/compact/tiered.c - ClickHouse-style geometric size-ratio tiered compaction selector
 * and size-ratio gated overlap attachment (eliminates O(N^2) L2 rewrites during continuous ingest).
 */
#include "core/host.h"

#include "col/f2/compact/compact.h"

static int
tiered_by_size(const void *a, const void *b)
{
	const SiftPartDesc *x = *(const SiftPartDesc *const *) a,
			   *y = *(const SiftPartDesc *const *) b;

	if (x->nbytes != y->nbytes)
		return x->nbytes < y->nbytes ? -1 : 1;
	return x->part_gen < y->part_gen ? -1 : x->part_gen > y->part_gen;
}

/*
 * Size-ratio gated overlap attachment: only pull overlapping L2 parts into an L1->L2
 * compaction when their cumulative size stays within SIFT_TIERED_SIZE_RATIO of the
 * incoming L1 group (or under SIFT_COMPACT_FLOOR_BYTES for tiny parts) and within the
 * bounded max part size. Prevents rewriting a large L2 part for every small L1 flush.
 */
void
sift_compact_select_l2_overlaps(const SiftPartDesc *const *cands, const int *cand_idx, int ncands,
								uint64 grp_bytes, uint64 budget, bool *taken,
								const SiftPartDesc **at, int *n)
{
	const SiftPartDesc **ord;
	int		   *ord_idx;
	uint64		cap = Min(budget, SIFT_HYBRID_PART_MAX_BYTES);
	uint64		max_ov = Max(grp_bytes * (uint64) SIFT_TIERED_SIZE_RATIO, (uint64) SIFT_COMPACT_FLOOR_BYTES);
	uint64		ov_bytes = 0;
	int			added = 0;

	if (ncands <= 0 || grp_bytes >= cap)
		return;
	ord = palloc(ncands * sizeof(*ord));
	ord_idx = palloc(ncands * sizeof(*ord_idx));
	for (int i = 0; i < ncands; i++)
	{
		ord[i] = cands[i];
		ord_idx[i] = cand_idx[i];
	}
	/* Insertion sort by size ascending so smaller overlapping L2 parts attach first */
	for (int i = 1; i < ncands; i++)
	{
		const SiftPartDesc *cur = ord[i];
		int			ci = ord_idx[i];
		int			j = i;

		while (j > 0 && ord[j - 1]->nbytes > cur->nbytes)
		{
			ord[j] = ord[j - 1];
			ord_idx[j] = ord_idx[j - 1];
			j--;
		}
		ord[j] = cur;
		ord_idx[j] = ci;
	}
	for (int i = 0; i < ncands; i++)
	{
		uint64		pb = ord[i]->nbytes;

		if (pb > max_ov || ov_bytes + pb > max_ov || grp_bytes + ov_bytes + pb > cap)
			break;
		taken[ord_idx[i]] = true;
		at[(*n)++] = ord[i];
		ov_bytes += pb;
		added++;
	}
	pfree(ord);
	pfree(ord_idx);
	if (added > 0)
		qsort(at, *n, sizeof(SiftPartDesc *), tiered_by_size);
}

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
