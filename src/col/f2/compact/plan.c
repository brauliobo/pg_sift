/*
 * col/f2/compact/plan.c - what a compaction takes (col/f2/compact/compact.h): the parts of a partition by level, the dead ones and the aged ones, from their descriptors alone.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "storage/fd.h"

#include "col/f2/compact/compact.h"
#include "col/granule/granule.h"
#include "core/memtrack.h"
#include "core/page.h"
#include "col/f2/part/idx.h"
#include "core/cmp.h"
#include "core/limits.h"

int			sift_dead_rewrite_pct = 10;

static uint32
l1_threshold(void)
{
	return Min(sift_limit(compact_fanout, SIFT_COMPACT_FANOUT), sift_limit(compact_l1_max, SIFT_COMPACT_L1_MAX));
}

static bool
cut_epochs(const SiftCompactCut *cut)
{
	return cut != NULL && cut->epoch_kind != SIFT_EPOCH_NONE && cut->time_unit != 0;
}

/* A part the long column-delta chain of its partition has records for: the host's own list (SiftCompactChain, sorted by sift_compact_plan_chained), as the chain is the partition's and no part holds its address */
static bool
part_has_long_delta_chain(const SiftPartDesc *p, const SiftCompactChain *chain)
{
	return chain != NULL && chain->nfold > 0 && bsearch(&p->part_gen, chain->fold_gens, chain->nfold, sizeof(uint64), sift_cmp_u64) != NULL;
}

static bool
part_is_dead(const SiftPartDesc *p)
{
	return p->nrows > 0 && p->ndead * 100 >= p->nrows * (uint64) sift_dead_rewrite_pct;
}

uint64 *
sift_compact_candidates(const SiftPartDesc *parts, int nparts, int *n)
{
	uint64	   *out = palloc(Max(nparts, 1) * sizeof(uint64));

	*n = 0;
	for (int i = 0; i < nparts; i++)
		if (part_is_dead(&parts[i]))
			out[(*n)++] = parts[i].part_gen;
	return out;
}

static int
by_size(const void *a, const void *b)
{
	const SiftPartDesc *x = *(const SiftPartDesc *const *) a,
			   *y = *(const SiftPartDesc *const *) b;

	return x->nbytes < y->nbytes ? -1 : x->nbytes > y->nbytes;
}

static bool
part_is_cold(const SiftPartDesc *p)
{
	return (p->flags & SIFT_PART_FLAG_TIME_COLD) != 0;
}

typedef struct PartEpoch
{
	bool		pure;
	bool		straddles;
	int64		ep;
} PartEpoch;

typedef struct EpochItem
{
	int64		ep;
	int			index;
	uint16		level;
	bool		cold;
	bool		pure;
} EpochItem;

typedef struct EpochFilter
{
	const PartEpoch *pe;
	const EpochItem *items;
	int			count;
	const EpochItem *l2;
	int			nl2;
} EpochFilter;

static int
epoch_order(const void *a, const void *b)
{
	const EpochItem *x = a;
	const EpochItem *y = b;

	if (x->cold != y->cold)
		return x->cold - y->cold;
	if (x->pure != y->pure)
		return y->pure - x->pure;
	if (x->ep != y->ep)
		return x->ep < y->ep ? -1 : 1;
	if (x->level != y->level)
		return x->level - y->level;
	return x->index - y->index;
}

static EpochItem *
epoch_ordered(const SiftPartDesc *parts, const PartEpoch *pe, int nparts)
{
	sift_phase_visit(sift_resource_id(col_compact_plan, epoch_ordered_visits, count));
	EpochItem  *items = palloc_array(EpochItem, nparts);

	for (int i = 0; i < nparts; i++)
		items[i] = (EpochItem) {pe[i].pure ? pe[i].ep : 0, i, parts[i].level, part_is_cold(&parts[i]), pe[i].pure};
	qsort(items, nparts, sizeof(*items), epoch_order);
	return items;
}

static int
epoch_end(const EpochItem *items, int n, int start)
{
	sift_phase_visit(sift_resource_id(col_compact_plan, epoch_end_visits, count));
	int			end = start + 1;

	while (end < n && items[end].cold == items[start].cold && items[end].pure == items[start].pure && items[end].ep == items[start].ep)
		end++;
	return end;
}

static int
bucket_index(const EpochFilter *ef, int pos)
{
	return ef ? ef->items[pos].index : pos;
}

/* A part in object storage is never an input of a compaction: it is read by range and dropped whole (col/f2/ttl.h) */
static bool
plannable(const SiftPartDesc *p, int level, bool cold)
{
	return p->level == level && !(p->ext_flags & SIFT_PART_EXT_REMOTE) && part_is_cold(p) == cold;
}

bool
sift_compact_dead_l0(const SiftPartDesc *part, double scale)
{
	return plannable(part, 0, part_is_cold(part)) && sift_compact_dead_due(part->ndead, part->nrows, scale);
}

bool
sift_compact_group_l0(const SiftPartDesc *parts, int nparts, const SiftCompactGroup *group, bool dead_only, double scale)
{
	if (group->join)
		return false;
	for (int i = 0; i < group->n; i++)
		for (int j = 0; j < nparts; j++)
			if (parts[j].part_gen == group->gens[i] && (parts[j].level != 0 || (dead_only && !sift_compact_dead_l0(&parts[j], scale))))
				return false;
	return true;
}

bool
sift_compact_drains_l0(const SiftPartDesc *parts, int nparts, const SiftCompactGroup *group, int l0_count, bool keep_dead, double scale)
{
	const bool	dead_only = l0_count < SIFT_COMPACT_L0_FANOUT;

	return !(dead_only && (l0_count != 1 || keep_dead)) && sift_compact_group_l0(parts, nparts, group, dead_only, scale);
}

/* The bytes of the parts above level 0 of a tier: what the parts of level 0 are small beside */
static uint64
settled_bytes(const SiftPartDesc *parts, int nparts, bool cold)
{
	uint64		bytes = 0;

	for (int i = 0; i < nparts; i++)
		if (parts[i].level > 0 && plannable(&parts[i], parts[i].level, cold))
			bytes += parts[i].nbytes;
	return bytes;
}

bool
sift_compact_l0_due(int count, uint64 bytes, uint64 settled, bool crowded, int threshold)
{
	if (threshold > 0 && count >= threshold)
		return true;
	return count >= sift_limit(compact_l0_max, SIFT_COMPACT_L0_MAX) || bytes >= SIFT_COMPACT_L0_BYTES ||
		(threshold <= 0 && count >= sift_limit(compact_l0_fanout, SIFT_COMPACT_L0_FANOUT) && bytes * SIFT_COMPACT_L0_SHARE >= settled) ||
		(crowded && count >= 2);
}

static bool
l0_due(int count, uint64 bytes, uint64 settled, bool crowded, int threshold)
{
	return sift_compact_l0_due(count, bytes, settled, crowded, threshold);
}

/* A LIGHT plan starts groups only at L0 or L1. The directory bounds each bucket from above, and an L0 pair may be in a crowded index. */
bool
sift_compact_light_maybe(const SiftPartitionEntry *e, const SiftCompactCut *cut, bool keep_dead)
{
	const bool summarized = sift_partentry_has_l1_count(e);
	const uint32 l1 = summarized ? sift_partentry_l1_count(e) : e->nparts - e->l0_count;
	const uint32 small = summarized ? sift_partentry_small_l1_count(e) : l1;

	if (e->l0_count == 0 && l1 == 0)
		return false;
	return (e->l0_count > 0 && l0_due(e->l0_count, e->total_bytes, 0, true, 0)) ||
		l1 >= l1_threshold() || small >= SIFT_COMPACT_SMALL_MIN ||
		(!keep_dead && e->total_dead > 0) || (e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 ||
		(cut->tier && cut->at != PG_INT64_MIN && (e->flags & SIFT_PARTENTRY_HOT_ACTIVE) != 0) ||
		(l1 > 0 && cut_epochs(cut));
}

static int
by_key_lo(const void *a, const void *b)
{
	return memcmp((*(const SiftPartDesc *const *) a)->key_lo, (*(const SiftPartDesc *const *) b)->key_lo, SIFT_BOUND_BYTES);
}

static int
by_key_hi(const void *a, const void *b)
{
	return memcmp((*(const SiftPartDesc *const *) a)->key_hi, (*(const SiftPartDesc *const *) b)->key_hi, SIFT_BOUND_BYTES);
}

static int
component_end(const SiftPartDesc *const *at, int start, int n)
{
	const uint8 *hi = at[start]->key_hi;
	int end = start + 1;

	for (; end < n && memcmp(at[end]->key_lo, hi, SIFT_BOUND_BYTES) <= 0; end++)
		if (memcmp(at[end]->key_hi, hi, SIFT_BOUND_BYTES) > 0)
			hi = at[end]->key_hi;
	return end;
}

static bool
has_key_range(const SiftPartDesc *d)
{
	return d->level == SIFT_MAX_PART_LEVEL && d->key_lo[0] != 0;
}

static bool
reorder_allowed(int n)
{
	/* Compressed part sizes cannot bound the space needed to sort decoded rows. */
	return temp_file_limit < 0 && n >= 16;
}

static bool
should_reorder_sorted(const SiftPartDesc *const *starts, int n)
{
	const SiftPartDesc **ends = memcpy(palloc(n * sizeof(*ends)), starts, n * sizeof(*ends));
	int			expired = 0;
	uint64		depth = 0;

	qsort(ends, n, sizeof(*ends), by_key_hi);
	for (int i = 0; i < n; i++)
	{
		while (expired < i && memcmp(ends[expired]->key_hi, starts[i]->key_lo, SIFT_BOUND_BYTES) < 0)
			expired++;
		depth += i + 1 - expired;
	}
	pfree(ends);
	return depth >= (uint64) n * 4;
}

/* How many of the first parts fit the budget: at least one */
static int
fit_budget(const SiftPartDesc *const *at, int n, uint64 budget, int minimum)
{
	uint64		bytes = 0;
	int			taken = 0;

	for (; taken < n && (taken < minimum || bytes + at[taken]->nbytes <= budget); taken++)
		bytes += at[taken]->nbytes;
	return taken;
}

static int
fit_smallest(const SiftPartDesc **at, int n, uint64 budget, int minimum)
{
	qsort(at, n, sizeof(*at), by_size);
	return fit_budget(at, n, budget, minimum);
}

bool
sift_compact_parts_overlap(const SiftPartDesc *a, const SiftPartDesc *b)
{
	return memcmp(a->key_lo, b->key_hi, SIFT_BOUND_BYTES) <= 0 && memcmp(b->key_lo, a->key_hi, SIFT_BOUND_BYTES) <= 0;
}

#include "col/f2/compact/strays.h"

/* A stream can occupy an extent even when its bytes fit in one payload page. */
static uint64
part_output_bytes(const SiftPartDesc *part)
{
	return (UINT64CONST(1) + part->dv_nblocks + SIFT_PAYLOAD_PAGES(part->nbytes)) * BLCKSZ;
}

/* The first taken of the parts as the next group of out, with the free strays of sx (NULL: none) they host */
static SiftCompactGroup *
add_group_ex(SiftCompactGroup **out, int *ngroups, int *cap, const SiftPartDesc *const *at, int taken, bool join, bool keep_level, Strays *sx)
{
	sift_phase_visit(sift_resource_id(col_compact_hosts, add_group_ex_visits, count));
	SiftCompactGroup *g;
	int			hosted = 0;
	uint64		bytes = 0;

	if (*ngroups == *cap)
	{
		*cap = Max(8, *cap * 2);
		*out = repalloc(*out, (Size) *cap * sizeof(SiftCompactGroup));
	}
	g = &(*out)[(*ngroups)++];
	for (int i = 0; i < taken; i++)
		bytes += at[i]->nbytes;
	for (int i = 0; sx && i < taken; i++)
	{
		int			host = at[i] - sx->parts;

		for (int j = sx->first[host]; j >= 0; j = sx->next[j])
			if (sx->parts[j].nbytes <= sx->budget - Min(bytes, sx->budget))
			{
				bytes += sx->parts[j].nbytes;
				sx->picked[hosted++] = j;
			}
		sx->first[host] = -1;
	}
	g->gens = palloc((taken + hosted) * sizeof(uint64));
	g->join = join && hosted == 0;
	g->output_bytes = g->join ? 0 : bytes;
	for (int i = 0; i < taken; i++)
	{
		g->gens[i] = at[i]->part_gen;
		if (g->join)
			g->output_bytes += part_output_bytes(at[i]);
	}
	for (int i = 0; i < hosted; i++)
		g->gens[taken + i] = sx->parts[sx->picked[i]].part_gen;
	g->n = taken + hosted;
	g->keep_level = keep_level;
	g->drain_l1 = false;
	return g;
}

static SiftCompactGroup *
add_group(SiftCompactGroup **out, int *ngroups, int *cap, const SiftPartDesc *const *at, int taken, bool join, Strays *sx)
{
	return add_group_ex(out, ngroups, cap, at, taken, join, false, sx);
}

static bool
plan_overlap(SiftCompactGroup **out, int *ngroups, int *cap, const SiftPartDesc *parts, int nparts, bool cold, const SiftPartDesc **at, uint64 budget, const EpochFilter *ef,
			 const bool *taken, const SiftCompactChain *chain)
{
	sift_phase_visit(sift_resource_id(col_compact_plan, plan_overlap_visits, count));
	int			n = 0;

	for (int j = 0; j < (ef ? ef->count : nparts); j++)
	{
		int			i = bucket_index(ef, j);

		if ((taken == NULL || !taken[i]) && has_key_range(&parts[i]) && plannable(&parts[i], SIFT_MAX_PART_LEVEL, cold))
			at[n++] = &parts[i];
	}
	if (!reorder_allowed(n))
		return false;
	qsort(at, n, sizeof(*at), by_key_lo);
	for (int i = 0, end; i < n; i = end)
	{
		end = component_end(at, i, n);
		if (!reorder_allowed(end - i) || !should_reorder_sorted(at + i, end - i))
			continue;
		for (int j = i; j + 1 < end; j++)
		{
			if (!sift_compact_parts_overlap(at[j], at[j + 1]) || fit_budget(at + j, 2, budget, 1) < 2)
				continue;
			int limit = j == i ? end : component_end(at, j, end);

			int count = fit_budget(at + j, limit - j, budget, 1);

			if (cold && chain && chain->mode != SIFT_COMPACT_FOREGROUND)
			{
				int k = 1;

				while (k < count && chain->ranges && sift_compact_pruning_gain(chain->ranges, at[j + k - 1], at[j + k]))
					k++;
				if (!reorder_allowed(k) || !should_reorder_sorted(at + j, k))
					continue;
				count = k;
			}
			add_group(out, ngroups, cap, at + j, count, false, NULL);
			return true;
		}
	}
	return false;
}

/*
 * Join ascending runs of small frozen L2 parts by copying their granules. The size floor is the target for index maintenance. A table's post-rewrite pass uses the write budget
 * to consolidate the small parts emitted by the rewrite.
 */
static bool
part_is_joinable(const SiftPartDesc *d, bool rewrites)
{
	return d->level == SIFT_MAX_PART_LEVEL && (d->flags & SIFT_PART_FLAG_UNFROZEN) == 0 && d->nbytes < SIFT_COMPACT_FLOOR_BYTES && (rewrites || sift_part_consolidated(d));
}

static bool
group_joinable(const SiftCompactChain *chain, const SiftPartDesc **at, int n)
{
	MemoryContext scratch;
	MemoryContext old;
	SiftPart  **src;
	bool		ok = true;

	if (chain == NULL || chain->rel == NULL || n < 2)
		return true;
	scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift compact plan joinable");
	old = MemoryContextSwitchTo(scratch);
	src = palloc(n * sizeof(SiftPart *));
	for (int i = 0; i < n; i++)
	{
		src[i] = sift_part_open(chain->rel, at[i]->header_blk, at[i]->part_gen, (uint32) chain->part_id);
		if (sift_part_section(src[i], SEC_DERIVED_LIST) != NULL)
		{
			ok = false;
			break;
		}
	}
	if (ok)
		ok = sift_parts_joinable(chain->rel, src, n, false);
	MemoryContextSwitchTo(old);
	sift_mem_delete_release(scratch);
	return ok;
}

static bool
plan_join(SiftCompactGroup **out, int *ngroups, int *cap, const SiftPartDesc *parts, int nparts, const bool *taken, int level, bool cold, Strays *sx, uint64 budget, const EpochFilter *ef, const SiftCompactChain *chain)
{
	const uint64 target = sx != NULL ? budget : SIFT_COMPACT_FLOOR_BYTES;
	const SiftPartDesc **at = palloc(Max(ef ? ef->count : nparts, 1) * sizeof(SiftPartDesc *));
	int			n = 0;
	bool		skipped = false;

	for (int j = 0; j < (ef ? ef->count : nparts); j++)
	{
		int			i = bucket_index(ef, j);

		if (!taken[i] && plannable(&parts[i], level, cold) && part_is_joinable(&parts[i], sx != NULL))
			at[n++] = &parts[i];
	}
	qsort(at, n, sizeof(SiftPartDesc *), by_key_lo);
	for (int i = 0; i < n;)
	{
		int			fit = 1;
		uint64		input = at[i]->nbytes,
					output = part_output_bytes(at[i]);

		for (; i + fit < n && input < target; fit++)
		{
			const SiftPartDesc *next = at[i + fit];

			if (input + next->nbytes > budget || output + part_output_bytes(next) > budget ||
				memcmp(at[i + fit - 1]->key_hi, next->key_lo, SIFT_BOUND_BYTES) >= 0)
				break;
			input += next->nbytes;
			output += part_output_bytes(next);
		}
		if (fit > 1)
		{
			if (group_joinable(chain, at + i, fit))
				add_group(out, ngroups, cap, at + i, fit, true, sx);
			else
				skipped = true;
		}
		i += fit;
	}
	pfree(at);
	return skipped;
}

/* A part whose inserters are not frozen yet: what a bulk insert left and the horizon has passed, which a rewrite freezes at no more than its own size */
static bool
part_is_unsettled_small(const SiftPartDesc *d)
{
	return (d->flags & SIFT_PART_FLAG_UNFROZEN) != 0 && sift_part_small(d);
}

static void
plan_strays(SiftCompactGroup **out, int *ngroups, int *cap, Strays *sx)
{
	sift_phase_visit(sift_resource_id(col_compact_hosts, plan_strays_visits, count));
	for (int i = 0; i < sx->nparts; i++)
	{
		const SiftPartDesc *host = &sx->parts[i];

		if (sx->first[i] >= 0)
			add_group(out, ngroups, cap, &host, 1, false, sx);
	}
	pfree(sx->first);
	pfree(sx->next);
	pfree(sx->picked);
}

static bool
l2_overlap_epoch_ok(const EpochFilter *ef, const SiftPartDesc *cand, bool have_trange, int64 tmin, int64 tmax)
{
	if (ef == NULL || ef->items->pure)
		return true;
	if (!have_trange || !sift_part_has_time(cand, 0))
		return true;
	return cand->time_max[0] >= tmin && cand->time_min[0] <= tmax;
}

static bool
part_keyed(const SiftPartDesc *p)
{
	return !(p->flags & SIFT_PART_FLAG_UNKEYED) && !(p->flags & SIFT_PART_FLAG_UNFROZEN);
}

/* A balanced interval tree over starts, with the furthest end at each subtree root. */
static const uint8 *
index_ends(const SiftPartDesc *const *at, const uint8 **ends, int lo, int hi)
{
	int			mid = lo + (hi - lo) / 2;
	const uint8 *end = at[mid]->key_hi;

	if (lo < mid)
	{
		const uint8 *left = index_ends(at, ends, lo, mid);

		if (memcmp(left, end, SIFT_BOUND_BYTES) > 0)
			end = left;
	}
	if (mid + 1 < hi)
	{
		const uint8 *right = index_ends(at, ends, mid + 1, hi);

		if (memcmp(right, end, SIFT_BOUND_BYTES) > 0)
			end = right;
	}
	return ends[mid] = end;
}

static bool
overlaps_group(SiftCompactRanges *ranges, const SiftPartDesc *cand, const SiftPartDesc *const *at,
			   const uint8 *const *ends, int lo, int hi)
{
	int			mid = lo + (hi - lo) / 2;

	if (lo == hi || memcmp(at[lo]->key_lo, cand->key_hi, SIFT_BOUND_BYTES) > 0 ||
		memcmp(ends[mid], cand->key_lo, SIFT_BOUND_BYTES) < 0)
		return false;
	return (sift_compact_parts_overlap(cand, at[mid]) && (!ranges || sift_compact_granules_overlap(ranges, cand, at[mid]))) ||
		overlaps_group(ranges, cand, at, ends, lo, mid) ||
		overlaps_group(ranges, cand, at, ends, mid + 1, hi);
}

static bool
l2_dead_bytes_due(const SiftPartDesc *part)
{
	return part->ndead > 0 && (double) part->nbytes * part->ndead >= (double) SIFT_COMPACT_L2_DEAD_BYTES * part->nrows;
}

static void
attach_l2_overlaps(SiftCompactGroup **out, int *ngroups, int *cap, const SiftPartDesc *parts, int nparts, bool cold, bool *taken,
				   const SiftPartDesc **at, int n, uint64 budget, const EpochFilter *ef,
				   const SiftPartDesc *rewrite, SiftCompactMode mode, SiftCompactRanges *ranges, bool all, Strays *sx)
{
	sift_phase_visit(sift_resource_id(col_compact_plan, attach_l2_overlaps_visits, count));
	bool		keyed = true,
				have_trange = false;
	int64		tmin = PG_INT64_MAX,
				tmax = PG_INT64_MIN;
	int			nov = 0;
	int			share = mode == SIFT_COMPACT_FOREGROUND ? SIFT_COMPACT_L2_SHARE : SIFT_COMPACT_L2_BG_SHARE;

	if (n == 0)
		return;
	for (int i = 0; i < n; i++)
	{
		keyed &= part_keyed(at[i]);
		if (sift_part_has_time(at[i], 0))
		{
			have_trange = true;
			tmin = Min(tmin, at[i]->time_min[0]);
			tmax = Max(tmax, at[i]->time_max[0]);
		}
	}
	qsort(at, n, sizeof(*at), by_key_lo);
	const uint8 **ends = palloc_array(const uint8 *, n);
	const bool	indexed = ef && ef->items->pure;

	index_ends(at, ends, 0, n);
	for (int j = 0; keyed && j < (indexed ? ef->nl2 : nparts); j++)
	{
		int			i = indexed ? ef->l2[j].index : j;

		if (!taken[i] && plannable(&parts[i], SIFT_MAX_PART_LEVEL, cold) && part_keyed(&parts[i]) &&
			l2_overlap_epoch_ok(ef, &parts[i], have_trange, tmin, tmax) && overlaps_group(ranges, &parts[i], at, ends, 0, n))
			at[n + nov++] = &parts[i];
	}
	pfree(ends);
	if (nov == 0)
	{
		int			fit = fit_smallest(at, n, budget, 1);

		for (int i = fit; i < n; i++)
			taken[at[i] - parts] = false;
		if (fit > 0)
			add_group_ex(out, ngroups, cap, at, fit, false, false, sx)->drain_l1 = all && fit >= 2;
		return;
	}
	const int	total = n + nov;
	const SiftPartDesc **kept = palloc_array(const SiftPartDesc *, n);
	int			nkept = 0;
	bool		rewrite_kept = false;

	qsort(at, total, sizeof(*at), by_key_lo);
	for (int i = 0, end; i < total; i = end)
	{
		uint64		l1_bytes = 0,
					l2_bytes = 0;
		bool		protected = false;
		int			nl2 = 0;

		end = component_end(at, i, total);
		for (int k = i; k < end; k++)
			if (at[k]->level == 1)
				l1_bytes += at[k]->nbytes;
			else
			{
				nl2++;
				l2_bytes += at[k]->nbytes;
				if (cold && mode != SIFT_COMPACT_FOREGROUND && !l2_dead_bytes_due(at[k]))
					protected = true;
			}
		if (nl2 > 0 && (protected || mode == SIFT_COMPACT_LIGHT || l1_bytes + l2_bytes > budget || l2_bytes > l1_bytes * share))
		{
			for (int k = i; k < end; k++)
				if (at[k]->level == 1)
				{
					kept[nkept++] = at[k];
					rewrite_kept |= at[k] == rewrite;
				}
		}
		else
		{
			int			clen = end - i,
						fit;

			for (int k = i; k < end; k++)
				taken[at[k] - parts] = true;
			fit = fit_smallest(at + i, clen, budget, 1);
			for (int k = fit; k < clen; k++)
				taken[at[i + k] - parts] = false;
			if (fit > 0)
				add_group_ex(out, ngroups, cap, at + i, fit, false, false, sx)->drain_l1 = all && fit >= 2;
		}
	}
	if (nkept > 0)
	{
		int			fit = fit_smallest(kept, nkept, budget, 1);

		if (fit >= 2)
		{
			for (int i = fit; i < nkept; i++)
				taken[kept[i] - parts] = false;
			add_group_ex(out, ngroups, cap, kept, fit, false, true, sx)->drain_l1 = all;
		}
		else
		{
			for (int i = 0; i < nkept; i++)
				taken[kept[i] - parts] = false;
			if (rewrite_kept && rewrite != NULL)
			{
				taken[rewrite - parts] = true;
				add_group_ex(out, ngroups, cap, &rewrite, 1, false, true, sx)->drain_l1 = false;
			}
		}
	}
	pfree(kept);
}

static bool
bucket_part_is_dead(const SiftPartDesc *part, SiftCompactMode mode, bool rewrite_dead, const SiftCompactChain *chain)
{
	bool due = chain == NULL || chain->policy.l0_threshold == 0 ? part_is_dead(part) :
		sift_compact_dead_due(part->ndead, part->nrows, chain->policy.dead_scale);

	return (rewrite_dead ? part->ndead > 0 : due) &&
		(mode == SIFT_COMPACT_FOREGROUND || part->level < SIFT_MAX_PART_LEVEL || !part_is_cold(part) ||
		part->nbytes < SIFT_COMPACT_FLOOR_BYTES || l2_dead_bytes_due(part));
}

static void
plan_l2_tiered(SiftCompactGroup **out, int *ngroups, int *cap, const SiftPartDesc *parts, int nparts,
			   bool *taken, bool cold, const SiftPartDesc **at, uint64 budget, const EpochFilter *ef)
{
	const SiftPartDesc **cands = palloc(Max(ef ? ef->count : nparts, 1) * sizeof(*cands));
	int		   *cand_idx = palloc(Max(ef ? ef->count : nparts, 1) * sizeof(*cand_idx));
	int			nc = 0,
				picked;

	for (int j = 0; j < (ef ? ef->count : nparts); j++)
	{
		int			i = bucket_index(ef, j);

		if (!taken[i] && plannable(&parts[i], SIFT_MAX_PART_LEVEL, cold) &&
			!(parts[i].flags & SIFT_PART_FLAG_UNFROZEN) &&
			parts[i].nbytes < SIFT_HYBRID_PART_MAX_BYTES)
		{
			cands[nc] = &parts[i];
			cand_idx[nc] = i;
			nc++;
		}
	}
	picked = sift_compact_pick_tiered(cands, cand_idx, nc, budget, taken, at);
	if (picked >= 2)
		add_group(out, ngroups, cap, at, picked, false, NULL);
	pfree(cands);
	pfree(cand_idx);
}

/* Level-2 parts past the target that together stay under the floor: one small rewrite makes them one part, which the next plan leaves alone */
static void
plan_l2_small(SiftCompactGroup **out, int *ngroups, int *cap, const SiftPartDesc *parts, int nparts, const bool *taken, bool cold, const SiftPartDesc **at, uint64 budget, const EpochFilter *ef)
{
	int			n = 0;
	uint64		bytes = 0,
				output = 0;

	for (int j = 0; j < (ef ? ef->count : nparts); j++)
	{
		int			i = bucket_index(ef, j);

		if (!taken[i] && plannable(&parts[i], SIFT_MAX_PART_LEVEL, cold) && !(parts[i].flags & SIFT_PART_FLAG_UNFROZEN))
		{
			at[n++] = &parts[i];
			bytes += parts[i].nbytes;
			output += part_output_bytes(&parts[i]);
		}
	}
	if (n > SIFT_L2_TARGET_PARTS && bytes < SIFT_COMPACT_FLOOR_BYTES && bytes <= budget)
		add_group(out, ngroups, cap, at, n, false, NULL)->output_bytes = output;
}

static void
plan_bucket(SiftCompactGroup **out, int *ngroups, int *cap, const SiftPartDesc *parts, int nparts, uint64 budget,
			const SiftCompactCut *cut, const SiftCompactChain *chain, Strays *sx, const SiftPartDesc **at, bool *taken,
			int level, bool cold, const EpochFilter *ef)
{
	bool		rewrites = sx != NULL;
	bool		keep_dead = chain != NULL && chain->keep_dead;
	bool		rewrite_dead = chain != NULL && chain->rewrite_dead;
	SiftCompactMode mode = chain != NULL ? chain->mode : SIFT_COMPACT_FOREGROUND;
	bool		dead_only = ((mode == SIFT_COMPACT_AUTOVACUUM || mode == SIFT_COMPACT_LIGHT) && level == SIFT_MAX_PART_LEVEL) ||
					(mode == SIFT_COMPACT_BACKGROUND && level == 0);
	bool		bounds_hold = sift_epoch_bounds_hold(cut, chain != NULL ? chain->dirty_time : 0);
	int			count = 0,
				small = 0,
				n = 0;
	uint64		level_bytes = 0;
	bool		all = false;
	const SiftPartDesc *rewrite = NULL;

	if (!rewrites && !dead_only && level == SIFT_MAX_PART_LEVEL && plan_overlap(out, ngroups, cap, parts, nparts, cold, at, budget, ef, taken, chain))
		return;
	for (int j = 0; j < (ef ? ef->count : nparts); j++)
	{
		int			i = bucket_index(ef, j);

		if (plannable(&parts[i], level, cold))
		{
			count += level == 1 || !sift_part_consolidated(&parts[i]);
			small += rewrites ? part_is_unsettled_small(&parts[i]) : sift_part_small(&parts[i]);
			level_bytes += parts[i].nbytes;
		}
	}
	if (!dead_only && !rewrites)
		all = level == 0 ? l0_due(count, level_bytes, settled_bytes(parts, nparts, cold), chain != NULL && chain->l0_crowded,
							chain != NULL ? chain->policy.l0_threshold : 0) :
			level == 1 && (uint32) count >= l1_threshold();
	if (dead_only || level == 0)
		small = 0;
	for (int j = 0; j < (ef ? ef->count : nparts); j++)
	{
		int			i = bucket_index(ef, j);
		const SiftPartDesc *part = &parts[i];
		bool		needs_rewrite;

		if (taken[i] || !plannable(part, level, cold))
			continue;
		needs_rewrite = (!rewrites && ((!keep_dead && bucket_part_is_dead(part, mode, rewrite_dead, chain)) ||
									  (!dead_only && sift_epoch_part_aged(part, cut, bounds_hold)) ||
									  part_has_long_delta_chain(part, chain))) ||
			(!dead_only && ef != NULL && ef->pe[i].straddles);
		if (needs_rewrite && (rewrite == NULL || part->nbytes < rewrite->nbytes))
			rewrite = part;
		if (needs_rewrite || (all && (level == 1 || !sift_part_consolidated(part))) ||
			(small >= SIFT_COMPACT_SMALL_MIN && (rewrites ? part_is_unsettled_small(part) : sift_part_small(part))))
		{
			taken[i] = true;
			at[n++] = part;
		}
	}
	if (n > 0)
	{
		if (!rewrites && level == 1)
			attach_l2_overlaps(out, ngroups, cap, parts, nparts, cold, taken, at, n, budget, ef, rewrite, mode, chain != NULL ? chain->ranges : NULL, all, sx);
		else
		{
			n = fit_smallest(at, n, budget, 1);
			if (n > 0)
				add_group_ex(out, ngroups, cap, at, n, false, false, sx)->drain_l1 = false;
		}
	}
	if (!dead_only)
	{
		int			before_join = *ngroups;

		bool		join_skipped = plan_join(out, ngroups, cap, parts, nparts, taken, level, cold, sx, budget, ef, chain);

		if (!rewrites && level == SIFT_MAX_PART_LEVEL && *ngroups == before_join && !join_skipped)
			plan_l2_small(out, ngroups, cap, parts, nparts, taken, cold, at, budget, ef);
		if (!rewrites && level == SIFT_MAX_PART_LEVEL && *ngroups == before_join && (chain == NULL || !chain->defer_l2_tiered))
			plan_l2_tiered(out, ngroups, cap, parts, nparts, taken, cold, at, budget, ef);
	}
}

/*
 * rewrites: the plan of the VACUUM of a table, which chose the parts with dead rows, the old ones and those of level 0 itself: of the rest it takes the small parts that are not frozen
 * (merged), the parts of a bulk insert to re-tier and the parts to join, and the strays present before this VACUUM rewrote the partition.
 */
static SiftCompactGroup *
plan_groups(const SiftPartDesc *parts, int nparts, uint64 budget, const SiftCompactCut *cut, const SiftCompactChain *chain, const SiftPartGenIndex *before, int *ngroups)
{
	sift_phase_visit(sift_resource_id(col_compact_plan, plan_groups_visits, count));
	int			maxlevel = 0, cap, l1_end = 0;
	SiftCompactGroup *out;
	const SiftPartDesc **at = palloc(Max(nparts, 1) * sizeof(SiftPartDesc *));
	bool	   *taken = palloc0_array(bool, nparts);
	bool		rewrites = before != NULL;
	bool		epoch_mode = cut_epochs(cut);
	bool		bounds_hold = sift_epoch_bounds_hold(cut, chain != NULL ? chain->dirty_time : 0);
	PartEpoch  *pe = epoch_mode ? palloc0(Max(nparts, 1) * sizeof(PartEpoch)) : NULL;
	EpochItem  *items;
	EpochFilter *buckets = epoch_mode ? palloc_array(EpochFilter, nparts) : NULL;
	int			nbuckets = 0;
	Strays		strays;
	Strays	   *sx = rewrites ? &strays : NULL;

	for (int i = 0; i < nparts; i++)
	{
		maxlevel = Max(maxlevel, parts[i].level);
		if (epoch_mode)
		{
			pe[i].pure = sift_epoch_of_part(&parts[i], cut, bounds_hold, &pe[i].ep);
			pe[i].straddles = parts[i].level > 0 && bounds_hold && (parts[i].flags & SIFT_PART_FLAG_HAS_TIME(cut->slot)) && !pe[i].pure;
		}
	}
	if (chain != NULL && chain->mode == SIFT_COMPACT_LIGHT)
		maxlevel = Min(maxlevel, 1);
	items = epoch_mode ? epoch_ordered(parts, pe, nparts) : NULL;
	if (sx)
		*sx = strays_of(parts, nparts, before, pe, budget, taken);
	cap = Max(16, 2 * (maxlevel + 1) + nparts);
	out = palloc((Size) cap * sizeof(SiftCompactGroup));
	*ngroups = 0;
	for (int start = 0, end; epoch_mode && start < nparts; start = end)
	{
		end = epoch_end(items, nparts, start);
		int			l2 = end;

		while (l2 > start && items[l2 - 1].level == SIFT_MAX_PART_LEVEL)
			l2--;
		for (int first = start, last; first < end; first = last)
		{
			last = first + 1;
			while (last < end && items[last].level == items[first].level)
				last++;
			if (items[first].level > 0)
				buckets[nbuckets++] = (EpochFilter) {pe, items + first, last - first, items + l2, end - l2};
		}
	}
	for (int tier = 0; tier < 2 * (maxlevel + 1); tier++)
	{
		int			level = chain && chain->mode == SIFT_COMPACT_LIGHT ? maxlevel - tier / 2 : tier / 2;
		bool		cold = tier % 2;

		if (!epoch_mode || level == 0)
			plan_bucket(&out, ngroups, &cap, parts, nparts, budget, cut, chain, sx, at, taken, level, cold, NULL);
		else
			for (int j = 0; j < nbuckets; j++)
				if (buckets[j].items->level == level && buckets[j].items->cold == cold)
					plan_bucket(&out, ngroups, &cap, parts, nparts, budget, cut, chain, sx, at, taken, level, cold, &buckets[j]);
		if (level == 1)
			l1_end = *ngroups;
	}
	if (chain && chain->mode == SIFT_COMPACT_LIGHT && *ngroups == l1_end)
		for (int i = 0; i < l1_end; i++)
			out[i].drain_l1 = false;
	if (buckets)
		pfree(buckets);
	if (sx)
		plan_strays(&out, ngroups, &cap, sx);
	if (pe != NULL)
		pfree(pe);
	if (items != NULL)
		pfree(items);
	pfree(at);
	pfree(taken);
	return out;
}

SiftCompactGroup *
sift_compact_plan_cut(const SiftPartDesc *parts, int nparts, uint64 budget, const SiftCompactCut *cut, int *ngroups)
{
	return plan_groups(parts, nparts, budget, cut, NULL, NULL, ngroups);
}

SiftCompactGroup *
sift_compact_plan(const SiftPartDesc *parts, int nparts, uint64 budget, int64 hot_cut, int *ngroups)
{
	SiftCompactCut cut = SIFT_COMPACT_HOT_CUT(hot_cut);

	return plan_groups(parts, nparts, budget, &cut, NULL, NULL, ngroups);
}

SiftCompactGroup *
sift_compact_plan_chained_cut(const SiftPartDesc *parts, int nparts, uint64 budget, const SiftCompactCut *cut, const SiftCompactChain *chain, int *ngroups)
{
	uint64	   *gens = palloc(Max(chain->nfold, 1) * sizeof(uint64));
	SiftCompactChain sorted = *chain;
	SiftCompactGroup *out;

	if (chain->nfold > 0)
		memcpy(gens, chain->fold_gens, chain->nfold * sizeof(uint64));
	sorted.fold_gens = gens;
	qsort(gens, sorted.nfold, sizeof(uint64), sift_cmp_u64);
	out = plan_groups(parts, nparts, budget, cut, &sorted, NULL, ngroups);
	pfree(gens);
	return out;
}

SiftCompactGroup *
sift_compact_plan_chained(const SiftPartDesc *parts, int nparts, uint64 budget, int64 hot_cut, const SiftCompactChain *chain, int *ngroups)
{
	SiftCompactCut cut = SIFT_COMPACT_HOT_CUT(hot_cut);

	return sift_compact_plan_chained_cut(parts, nparts, budget, &cut, chain, ngroups);
}

SiftCompactGroup *
sift_compact_plan_rewrites_cut(const SiftPartDesc *parts, int nparts, const SiftPartDesc *before, int nbefore, uint64 budget, const SiftCompactCut *cut, int *ngroups)
{
	SiftPartGenIndex initial;
	SiftCompactGroup *out;

	sift_part_gen_idx_init(&initial, before, nbefore);
	out = plan_groups(parts, nparts, budget, cut, NULL, &initial, ngroups);
	sift_part_gen_idx_free(&initial);
	return out;
}

SiftCompactGroup *
sift_compact_plan_all_cut(const SiftPartDesc *parts, int nparts, uint64 budget, const SiftCompactCut *cut, int *ngroups)
{
	sift_phase_visit(sift_resource_id(col_compact_plan, compact_plan_all_cut_visits, count));
	int			cap = Max(8, nparts + 4);
	SiftCompactGroup *out = palloc((Size) cap * sizeof(SiftCompactGroup));
	const SiftPartDesc **at = palloc(Max(nparts, 1) * sizeof(SiftPartDesc *));
	bool		epoch_mode = cut_epochs(cut);
	PartEpoch  *pe = palloc0(Max(nparts, 1) * sizeof(PartEpoch));
	EpochItem  *items;

	for (int i = 0; i < nparts; i++)
		pe[i].pure = !epoch_mode || sift_epoch_of_part(&parts[i], cut, true, &pe[i].ep);
	items = epoch_ordered(parts, pe, nparts);
	*ngroups = 0;
	for (int start = 0, end; start < nparts; start = end)
	{
		int			k = 0;
		int			taken;
		bool		pure = items[start].pure;

		end = epoch_end(items, nparts, start);
		EpochFilter bucket = {pe, items + start, end - start, NULL, 0};

		if (pure && plan_overlap(&out, ngroups, &cap, parts, nparts, items[start].cold, at, budget, &bucket, NULL, NULL))
			continue;
		for (int j = start; j < end; j++)
		{
			const SiftPartDesc *part = &parts[items[j].index];

			if (!(part->ext_flags & SIFT_PART_EXT_REMOTE))
				at[k++] = part;
		}
		taken = fit_smallest(at, k, budget, pure ? 2 : 1);
		if (taken > 1 || (taken == 1 && (!pure || at[0]->ndead > 0)))
			add_group(&out, ngroups, &cap, at, taken, false, NULL);
	}
	pfree(pe);
	pfree(items);
	pfree(at);
	return out;
}
