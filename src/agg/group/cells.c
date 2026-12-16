/*
 * agg/group/cells.c - pre-aggregated cells folded into the groups of Sift Aggregate (agg/group/int.h): a cell stands for the rows of one group of a granule, its key one row of the key
 * vectors and its partial states the states the rows would have made, which combine into the group's exactly as two partial states of a parallel run do. The cells go to the sets of
 * keys as the rows of a batch do, and the distinct values a cell holds go through the same sets the rows of a batch do.
 */
#include "postgres.h"

#include "agg/group/int.h"
#include "agg/datum.h"
#include "agg/group/compact.h"
#include "agg/group/nan.h"

static void
all_rows(SiftBatchSel *bs, uint16 n)
{
	*bs = (SiftBatchSel) {.n_raw = n,.n_active = n,.all_active = true};
	for (uint16 r = 0; r < n; r++)
		bs->mask[r >> 6] |= UINT64CONST(1) << (r & 63);
}

/* The keys of the cells of bs as the table groups them: a generic key as the codes of its interner (agg/datum.h), as the keys of the rows of a batch are */
static SiftVec *const *
cell_keys(SiftAggGroup *g, SiftVec *const *keyvec, const SiftBatchSel *bs)
{
	return g->gkeys == NULL ? keyvec : sift_agg_genkeys_apply(g->gkeys, bs, keyvec, true);
}

/* The NaN rows of the argument of a distinct aggregate (agg/group/nan.h): the rows of a batch fold them before their distinct values, and so do the cells; a set of keys folds the n
 * rows of g->sel into the groups of g->slots unless its distinct path folds them (group_dist_folds_nan), a set of none the rows of take into its plain accumulator */
static void
dist_nan(SiftAggGroup *g, AggSet *set, int agg, const SiftVec *v, const uint64 *take, uint16 n_raw, uint16 n)
{
	const SiftAggCall *a = &g->spec->agg[agg];
	uint32		r;

	if (v->nan == NULL || (take == NULL && group_dist_folds_nan(g, a)))
		return;
	if (take != NULL)
	{
		AGG_FOR_EACH_ROW(take, n_raw, r)
			if (acc_nan_row(v, (uint16) r))
				fold_row(g, a, &set->plain[agg], v, NULL, (uint16) r);
		return;
	}
	for (uint16 k = 0; k < n; k++)
		if (acc_nan_row(v, g->sel[k]) && group_row_takes(g, a, g->sel[k]))
			fold_row(g, a, (AggAcc *) (sift_ht_ext(&set->ht, g->slots[k]) + g->off[agg]), v, NULL, g->sel[k]);
}

/* From here the groups of the set are in its group table alone: what the compact table holds moves there, and neither it nor the lock of the first groups is used again */
void
group_table_only(SiftAggGroup *g, AggSet *set)
{
	set->ht.lock_at = 0;
	group_compact_flush(g, set);
	set->cmp_off = true;
	if (set->tlht == NULL && set->ht.count == 0 && !g->spilled)
		group_presize_set(g, set);
}

bool
sift_agg_group_takes_cells(const SiftAggGroup *g)
{
	return !g->frozen;
}

typedef struct CellMergeCtx
{
	const SiftBatchSel *bs;
	const AggAcc *acc;
	bool		filters;
	const uint8 *agg_mode;
} CellMergeCtx;

typedef void (*CellChunkFn) (SiftAggGroup *g, AggSet *set, uint16 chunk, void *ctx);

static void
cells_merge_agg(SiftAggGroup *g, AggSet *set, int j, const uint64 *take, const AggAcc *acc, uint16 count)
{
	const int	naggs = g->spec->naggs;
	const SiftAggCall *a = &g->spec->agg[j];
	const bool	plain = set->nk == 0;

	for (uint16 k = 0; k < count; k++)
	{
		const uint16 r = g->sel[k];

		if ((take[r >> 6] >> (r & 63)) & 1)
		{
			AggAcc	   *dst = plain ? &set->plain[j] : (AggAcc *) (agg_set_ext(set, g->slots[k]) + g->off[j]);

			group_merge_acc(g, a, dst, &acc[r * naggs + j]);
		}
	}
}

static void
cells_merge_chunk(SiftAggGroup *g, AggSet *set, const SiftBatchSel *bs, const AggAcc *acc,
				  bool filters, const uint8 *agg_mode, uint16 count)
{
	const int	naggs = g->spec->naggs;
	const uint64 disjoint = g->dist_count_pieces;

	for (int j = 0; j < naggs; j++)
	{
		const SiftAggCall *a = &g->spec->agg[j];
		const uint8 mode = agg_mode != NULL ? agg_mode[j] : SIFT_CELL_AGG_FILTER;
		uint16		taken;
		const uint64 *take;

		if (mode == SIFT_CELL_AGG_SKIP)
			continue;
		if (sift_agg_kind_distinct(a->kind) && (j >= 64 || !((disjoint >> j) & 1)))
			continue;
		take = (filters && mode == SIFT_CELL_AGG_FILTER) ? group_filter_take(g, a, bs, &taken) : bs->mask;
		cells_merge_agg(g, set, j, take, acc, count);
	}
}

static void
cells_merge_chunk_cb(SiftAggGroup *g, AggSet *set, uint16 chunk, void *ctx)
{
	const CellMergeCtx *mc = ctx;

	cells_merge_chunk(g, set, mc->bs, mc->acc, mc->filters, mc->agg_mode, chunk);
}

static void
cells_for_chunks(SiftAggGroup *g, AggSet *set, const SiftBatchSel *bs, SiftVec *const *keyvec, CellChunkFn fn, void *ctx)
{
	const uint16 n = sift_aggk->mask_to_sel16(g->sel, bs->mask, bs->n_raw);
	const uint16 row_cap = group_batch_chunk_cap(g);
	uint16		saved[SIFT_VEC_LEN];

	group_table_only(g, set);
	if (n == 0)
		return;
	if (row_cap < n)
		memcpy(saved, g->sel, n * sizeof(uint16));
	for (uint16 off = 0; off < n;)
	{
		const uint16 chunk = Min(row_cap, (uint16) (n - off));
		const uint64 ht_bytes = agg_set_bytes(set);
		const bool	was_near = set->ht.count + row_cap > set->ht.grow_at;

		if (g->spilled && set->ht.count + chunk > set->ht.grow_at)
			group_spill_if_over(g);
		if (row_cap < n)
			memcpy(g->sel, saved + off, chunk * sizeof(uint16));
		group_grouped_slots(g, set, chunk, keyvec);
		fn(g, set, chunk, ctx);
		off += chunk;
		if (off < n && group_set_needs_check(g, set, ht_bytes, was_near, row_cap))
			group_spill_if_over(g);
	}
}

static MemoryContext
cells_enter(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const **keyvec, SiftVec *const *argvec,
			uint64 eval_fclause_mask, bool eval_filters, bool set_filters_active, const char *frozen_msg)
{
	MemoryContext old;

	SIFT_INVARIANT(!g->frozen, "%s", frozen_msg);
	if (bs->n_active == 0)
		return NULL;
	old = MemoryContextSwitchTo(g->cx);
	if (eval_filters)
	{
		if (eval_fclause_mask == UINT64_MAX)
			group_filter_use(g, bs, argvec);
		else
			group_filter_use_mask(g, bs, argvec, eval_fclause_mask);
	}
	if (set_filters_active)
		g->filters_active = eval_filters && g->nfilters > 0;
	if (g->spec->nkeys > 0)
		*keyvec = cell_keys(g, *keyvec, bs);
	g->codes_in_flight = g->gkeys != NULL;
	return old;
}

static void
cells_leave(SiftAggGroup *g, MemoryContext old)
{
	g->codes_in_flight = false;
	group_spill_if_over(g);
	MemoryContextSwitchTo(old);
}

/* The cells of bs into the groups of set: per-aggregate provenance selects direct merge, cell-level FILTER, or skip */
static void
cells_into_set(SiftAggGroup *g, AggSet *set, const SiftBatchSel *bs, SiftVec *const *keyvec, const AggAcc *acc,
			   bool filters, const uint8 *agg_mode)
{
	CellMergeCtx mc = {.bs = bs,.acc = acc,.filters = filters,.agg_mode = agg_mode};

	if (set->nk == 0)
	{
		const uint16 n = sift_aggk->mask_to_sel16(g->sel, bs->mask, bs->n_raw);

		set->plain_row |= g->spec->constant_groups;
		cells_merge_chunk(g, set, bs, acc, filters, agg_mode, n);
		return;
	}
	cells_for_chunks(g, set, bs, keyvec, cells_merge_chunk_cb, &mc);
}

/* The cells of bs into every set of keys, or into the one the others are summed from, as the rows of a batch go (group_update_set); argvec NULL: the states are those of the FILTER already */
static void
cells_update(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec,
			 const AggAcc *acc, uint64 eval_fclause_mask, const uint8 *agg_mode)
{
	const uint16 chunk_cap = group_batch_chunk_cap(g);
	const bool	eval_filters = argvec != NULL && eval_fclause_mask != 0;
	MemoryContext old = cells_enter(g, bs, &keyvec, argvec, eval_fclause_mask, eval_filters, false,
									"cells reached a table that sends the rows of its other groups away");
	int			only = -1;

	if (old == NULL)
		return;
	if (g->fold >= 0 && !g->fold_off)
	{
		only = g->fold;
		g->fold_owed = true;
	}
	for (int s = 0; s < g->nsets; s++)
		if (only < 0 || s == only)
		{
			const uint64 ht_bytes = g->set[s].nk > 0 ? sift_ht_bytes(&g->set[s].ht) : 0;
			const bool	was_near = g->set[s].nk > 0 && g->set[s].ht.count + chunk_cap > g->set[s].ht.grow_at;

			cells_into_set(g, &g->set[s], bs, keyvec, acc, eval_filters, agg_mode);
			if (only < 0 && g->nsets > 1 && s + 1 < g->nsets && g->set[s].nk > 0 &&
				group_set_needs_check(g, &g->set[s], ht_bytes, was_near, chunk_cap))
				group_spill_if_over(g);
		}
	cells_leave(g, old);
}

void
sift_agg_group_merge_cells(SiftAggGroup *g, SiftVec *const *keyvec, const AggAcc *acc, uint16 n)
{
	SiftBatchSel bs;

	all_rows(&bs, n);
	cells_update(g, &bs, keyvec, NULL, acc, 0, NULL);
}

void
sift_agg_group_update_cells(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec, const AggAcc *acc)
{
	cells_update(g, bs, keyvec, argvec, acc, argvec != NULL ? UINT64_MAX : 0, NULL);
}

void
sift_agg_group_update_cells_prov(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec,
								 const AggAcc *acc, uint64 eval_fclause_mask, const uint8 *agg_mode)
{
	cells_update(g, bs, keyvec, argvec, acc, eval_fclause_mask, agg_mode);
}

/* The distinct values of n cells, as update_dist_cells takes them with no FILTER to evaluate */
void
sift_agg_group_merge_dist(SiftAggGroup *g, int agg, SiftVec *const *keyvec, SiftVec *arg, uint16 n)
{
	SiftVec   **argvec = palloc0(Max(g->spec->naggs, 1) * sizeof(SiftVec *));
	SiftBatchSel bs;

	all_rows(&bs, n);
	argvec[agg] = arg;
	sift_agg_group_update_dist_cells(g, agg, &bs, keyvec, argvec, false);
	pfree(argvec);
}

static uint64
dist_cell_arms(const SiftAggGroup *g, int f, const int *aggs, int naggs, int i)
{
	uint64 arms = 0;

	for (int k = 0; k < naggs; k++)
	{
		const int slot = g->dslot[aggs[k]];

		if (g->dfused[slot] != f)
			continue;
		if (k < i)
			return 0;
		arms |= UINT64CONST(1) << g->dfused_arm[slot];
	}
	return arms;
}

typedef struct DistChunkCtx
{
	const int  *aggs;
	int			naggs;
	SiftVec *const *argvec;
} DistChunkCtx;

static void
dist_chunk_cb(SiftAggGroup *g, AggSet *set, uint16 chunk, void *ctx)
{
	const DistChunkCtx *dc = ctx;

	for (int i = 0; i < dc->naggs; i++)
	{
		const int	agg = dc->aggs[i];
		const int	f = group_dist_tiers(g) ? g->dfused[g->dslot[agg]] : -1;

		if (f >= 0)
		{
			const uint64 arms = dist_cell_arms(g, f, dc->aggs, dc->naggs, i);

			if (arms != 0)
				group_dist_fused_group_arms(g, set, f, dc->argvec[agg], arms, chunk);
		}
		else
		{
			dist_nan(g, set, agg, dc->argvec[agg], NULL, 0, chunk);
			group_dist_group_rows(g, set, agg, dc->argvec, chunk);
		}
	}
}

static void
dist_batch_update(SiftAggGroup *g, const int *aggs, int naggs, const SiftBatchSel *bs,
				  SiftVec *const *keyvec, SiftVec *const *argvec, uint64 eval_fclause_mask)
{
	const bool	filters = eval_fclause_mask != 0;
	DistChunkCtx dc = {.aggs = aggs,.naggs = naggs,.argvec = argvec};
	MemoryContext old = cells_enter(g, bs, &keyvec, argvec, eval_fclause_mask, filters, true,
									"distinct values of cells reached a table that sends the rows of its other groups away");

	if (old == NULL)
		return;
	for (int s = 0; s < g->nsets; s++)
	{
		AggSet	   *set = &g->set[s];

		if (set->nk == 0)
		{
			set->plain_row |= g->spec->constant_groups;
			for (int i = 0; i < naggs; i++)
			{
				const int agg = aggs[i];
				const int f = group_dist_tiers(g) ? g->dfused[g->dslot[agg]] : -1;
				uint16 taken;
				const uint64 *take = filters ? group_filter_take(g, &g->spec->agg[agg], bs, &taken) :
					(taken = bs->n_active, bs->mask);

				if (taken != 0)
					dist_nan(g, set, agg, argvec[agg], take, bs->n_raw, 0);
				if (f >= 0)
				{
					const uint64 arms = dist_cell_arms(g, f, aggs, naggs, i);

					if (arms != 0)
						group_dist_fused_plain_arms(g, set, f, argvec[agg], arms, bs,
													(g->filters_active && g->fused_plan[f].fclause_mask != 0) ? sift_fmasks_rows(g->fmasks) : NULL);
				}
				else if (taken != 0)
					group_dist_plain(g, set, agg, bs->n_raw, take, argvec);
			}
		}
		else
		{
			cells_for_chunks(g, set, bs, keyvec, dist_chunk_cb, &dc);
			if (g->nsets > 1 && s + 1 < g->nsets)
				group_spill_if_over(g);
		}
	}
	cells_leave(g, old);
}

void
sift_agg_group_update_dist_cells(SiftAggGroup *g, int agg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec, bool filters)
{
	dist_batch_update(g, &agg, 1, bs, keyvec, argvec, filters ? UINT64_MAX : 0);
}

void
sift_agg_group_update_dist_cells_prov(SiftAggGroup *g, int agg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec, uint64 eval_fclause_mask)
{
	dist_batch_update(g, &agg, 1, bs, keyvec, argvec, eval_fclause_mask);
}

void
sift_agg_group_update_dist_batch(SiftAggGroup *g, const int *aggs, int naggs, const SiftBatchSel *bs,
								SiftVec *const *keyvec, SiftVec *const *argvec, bool filters)
{
	dist_batch_update(g, aggs, naggs, bs, keyvec, argvec, filters ? UINT64_MAX : 0);
}
