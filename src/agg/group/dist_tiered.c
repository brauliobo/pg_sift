/*
 * agg/group/dist_tiered.c - integration of 3-tier inline AggAcc distinct (agg/distinct/tiered.h)
 * and SiftFusedDistinct (agg/distinct/fused.h) with SiftAggGroup.
 */
#include "postgres.h"

#include "miscadmin.h"

#include "agg/group/int.h"
#include "agg/group/nan.h"

#define FUSED_TILE_LEN		256

/* a NaN row of the argument of aggregate j for the group of row k of g->sel: one more distinct value (agg/group/nan.h) */
static void
nan_row(SiftAggGroup *g, AggSet *set, uint16 k, int j)
{
	((AggAcc *) (sift_ht_ext(&set->ht, g->slots[k]) + g->off[j]))->aux += 1;
}

void
group_dist_fused_init(SiftAggGroup *g)
{
	const SiftAggSpec *spec = g->spec;
	const int	nd = g->ndist;
	int			cap = 0;

	g->dfused = palloc(Max(nd, 1) * sizeof(int));
	g->dfused_arm = palloc(Max(nd, 1) * sizeof(int));
	for (int k = 0; k < nd; k++)
	{
		g->dfused[k] = -1;
		g->dfused_arm[k] = -1;
	}
	for (int i = 0; i < nd; i++)
	{
		int			match[SIFT_FUSED_MAX_ARMS];
		int			nm = 0;
		const SiftAggCall *ai = &spec->agg[g->dagg[i]];

		if (g->dfused[i] >= 0 || !sift_agg_distinct_fusable(ai))
			continue;
		for (int m = i; m < nd; m++)
		{
			const SiftAggCall *am = &spec->agg[g->dagg[m]];

			if (g->dfused[m] < 0 && sift_agg_distinct_fusable(am) && sift_agg_col_same(&ai->arg, &am->arg))
			{
				if (nm == SIFT_FUSED_MAX_ARMS)
					break;
				match[nm++] = m;
			}
		}
		if (nm < 2)
			continue;
		if (g->nfused == cap)
		{
			cap = Max(cap * 2, 4);
			g->fused_plan = g->fused_plan ? repalloc(g->fused_plan, cap * sizeof(AggFusedGroup)) :
				palloc(cap * sizeof(AggFusedGroup));
		}
		{
			AggFusedGroup *fg = &g->fused_plan[g->nfused];

			memset(fg, 0, sizeof(*fg));
			fg->narms = nm;
			for (int a = 0; a < nm; a++)
			{
				const int	slot = match[a];
				const int	j = g->dagg[slot];
				const int	fc = spec->agg[j].fclause;

				fg->aggs[a] = j;
				fg->dslots[a] = (uint32) slot;
				g->dfused[slot] = g->nfused;
				g->dfused_arm[slot] = a;
				if (fc == 0)
					fg->unfiltered_mask |= UINT64CONST(1) << a;
				else
				{
					fg->fclause_mask |= UINT64CONST(1) << (fc - 1);
					fg->clause_arms[fc - 1] |= UINT64CONST(1) << a;
				}
			}
			g->nfused++;
		}
		if (nm == SIFT_FUSED_MAX_ARMS)
			i--;				/* check remaining arms for another chunk of up to 64 */
	}
}

/* A participant of a parallel run of no keys hands its values over from the flat sets (agg/par/dist.c): no arm goes to a fused table */
void
group_dist_unfuse(SiftAggGroup *g)
{
	g->nfused = 0;
	for (int k = 0; k < g->ndist; k++)
		g->dfused[k] = g->dfused_arm[k] = -1;
}

static uint64
avail_dist_budget(const SiftAggGroup *g, uint64 self_bytes)
{
	const uint64 live = group_dist_live_bytes(g);
	const uint64 other = live > self_bytes ? live - self_bytes : 0;

	return g->dist_budget > other ? g->dist_budget - other : 0;
}

static void
ensure_tiered_arrays(SiftAggGroup *g, AggSet *set)
{
	if (set->tiered == NULL)
	{
		set->tiered = MemoryContextAllocZero(g->cx, Max(g->ndist, 1) * sizeof(SiftTieredSet *));
		set->tiered_in_dist = MemoryContextAllocZero(g->cx, Max(g->ndist, 1) * sizeof(bool));
	}
	if (set->gflat == NULL)
	{
		set->gflat = MemoryContextAllocZero(g->cx, Max(g->ndist, 1) * sizeof(SiftDu64G *));
		set->dist_tier = MemoryContextAllocZero(g->cx, Max(g->ndist, 1) * sizeof(AggDistTier));
	}
}

static void
ensure_fused_arrays(SiftAggGroup *g, AggSet *set)
{
	if (set->fused == NULL && g->nfused > 0)
	{
		set->fused = MemoryContextAllocZero(g->cx, g->nfused * sizeof(SiftFusedDistinct *));
		set->fused_moved = MemoryContextAllocZero(g->cx, g->nfused * sizeof(bool));
		set->fused_in_dist = MemoryContextAllocZero(g->cx, g->nfused * sizeof(bool));
	}
}

typedef struct DrainSlotCtx
{
	SiftAggGroup *g;
	AggSet	   *set;
	uint32		slot;
	SiftDistinctKey *k;
	const SiftAggSlot64 *s;
} DrainSlotCtx;

static void
drain_tiered_cb(void *arg, uint64 val)
{
	const DrainSlotCtx *c = arg;

	group_dist_add_pair(c->g, c->set, c->slot, c->k, c->s, (int64) val);
}

typedef struct FlushGflatCtx
{
	SiftAggGroup *g;
	AggSet	   *set;
	uint32		slot;
	SiftDistinctKey *k;
	const SiftAggSlot64 **by_gid;
} FlushGflatCtx;

static void
flush_gflat_cb(void *arg, uint32 gid, uint64 val)
{
	const FlushGflatCtx *c = arg;

	group_dist_add_pair(c->g, c->set, c->slot, c->k, c->by_gid[gid], (int64) val);
}

static void
tiered_flush_slot(SiftAggGroup *g, AggSet *set, uint32 slot)
{
	SiftDistinctKey k;
	SiftAggSlot64 *s;
	SiftTieredSet *ts = set->tiered != NULL ? set->tiered[slot] : NULL;
	const int	j = g->dagg[slot];

	sift_dkey_init(&k, g->cx);
	if (set->dist_tier != NULL && set->dist_tier[slot] == DIST_TIER_ACTIVE)
	{
		DrainSlotCtx ctx = {g, set, slot, &k, NULL};

		SIFT_HT_FOREACH(&set->ht, s)
		{
			AggAcc	   *acc = (AggAcc *) (sift_ht_ext(&set->ht, s) + g->off[j]);

			ctx.s = s;
			sift_tiered_drain_acc(ts, acc, drain_tiered_cb, &ctx);
		}
		set->dist_tier[slot] = DIST_TIER_IDLE;
	}
	if (set->gflat != NULL && set->gflat[slot] != NULL)
	{
		FlushGflatCtx fctx = {g, set, slot, &k, group_dist_slots_by_gid(&set->ht)};

		sift_du64g_pairs(set->gflat[slot], flush_gflat_cb, &fctx);
		pfree(fctx.by_gid);
		group_dist_note_peak(g);
		sift_du64g_free(set->gflat[slot]);
		set->gflat[slot] = NULL;
	}
	sift_dkey_free(&k);
	if (ts != NULL)
	{
		group_dist_note_peak(g);
		sift_tiered_free(ts);
		set->tiered[slot] = NULL;
	}
	if (set->tiered_in_dist != NULL)
		set->tiered_in_dist[slot] = true;
}

static void
fallback_rows_to_dist(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 start, uint16 n)
{
	const SiftAggCall *a = &g->spec->agg[j];
	const SiftVec *v = argvec[j];

	for (uint16 k = start; k < n; k++)
	{
		const uint16 r = g->sel[k];

		if (!group_row_takes(g, a, r))
			continue;
		if (!is_valid(v, r))
		{
			if (v->nan != NULL && acc_nan_row(v, r))
				nan_row(g, set, k, j);
			continue;
		}
		group_dist_row_to_dist(g, set, j, argvec, r, g->slots[k]);
	}
}

void
group_dist_tiered_rows(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 n)
{
	const SiftAggCall *a = &g->spec->agg[j];
	const SiftVec *v = argvec[j];
	const uint32 slot = (uint32) g->dslot[j];
	uint64		self_bytes;
	uint64		avail;

	ensure_tiered_arrays(g, set);
	if (set->dist_tier[slot] == DIST_TIER_MOVED)
	{
		fallback_rows_to_dist(g, set, j, argvec, 0, n);
		return;
	}
	set->dist_tier[slot] = DIST_TIER_ACTIVE;
	self_bytes = (set->tiered[slot] != NULL ? sift_tiered_bytes(set->tiered[slot]) : 0) +
		(set->gflat[slot] != NULL ? sift_du64g_bytes(set->gflat[slot]) : 0);
	avail = avail_dist_budget(g, self_bytes);
	for (uint16 k = 0; k < n; k++)
	{
		const uint16 r = g->sel[k];
		AggAcc	   *acc;
		uint64		val;

		if (!group_row_takes(g, a, r))
			continue;
		acc = (AggAcc *) (sift_ht_ext(&set->ht, g->slots[k]) + g->off[j]);
		if (!is_valid(v, r))
		{
			if (v->nan != NULL && acc_nan_row(v, r))
				sift_tiered_add_nan(acc);
			continue;
		}
		val = (uint64) int_at(v, r);
		if (sift_tiered_try_inline(acc, val))
			continue;
		if (!sift_tiered_add_slow(g->cx, avail, &set->tiered[slot], &set->gflat[slot], acc, g->slots[k]->ext_idx, val))
		{
			tiered_flush_slot(g, set, slot);
			set->dist_tier[slot] = DIST_TIER_MOVED;
			fallback_rows_to_dist(g, set, j, argvec, k, n);
			return;
		}
	}
}

typedef struct FusedFlushCtx
{
	SiftAggGroup *g;
	AggSet	   *set;
	const AggFusedGroup *fg;
	SiftDistinctKey *k;
	const SiftAggSlot64 **by_gid;
} FusedFlushCtx;

static void
fused_flush_cb(void *arg, uint32 gid, uint64 val, uint64 mask)
{
	const FusedFlushCtx *c = arg;
	const SiftAggSlot64 *s = c->by_gid != NULL ? c->by_gid[gid] : NULL;
	uint64		m = mask;

	while (m != 0)
	{
		const int	arm = __builtin_ctzll(m);
		const uint32 slot = c->fg->dslots[arm];

		if (c->set->nk == 0)
			sift_distinct_add_u64(group_dist_dist_of(c->g, c->set), slot, val);
		else
			group_dist_add_pair(c->g, c->set, slot, c->k, s, (int64) val);
		m &= m - 1;
	}
}

static void
fused_flush_to_dist(SiftAggGroup *g, AggSet *set, int f)
{
	SiftFusedDistinct *fd = set->fused[f];
	const AggFusedGroup *fg = &g->fused_plan[f];
	SiftDistinctKey k;
	FusedFlushCtx ctx = {g, set, fg, &k, NULL};

	if (fd == NULL)
		return;
	sift_dkey_init(&k, g->cx);
	if (set->nk > 0)
		ctx.by_gid = group_dist_slots_by_gid(&set->ht);
	sift_fused_each(fd, fused_flush_cb, &ctx);
	if (ctx.by_gid != NULL)
		pfree(ctx.by_gid);
	sift_dkey_free(&k);
	group_dist_note_peak(g);
	sift_fused_free(fd);
	set->fused[f] = NULL;
	set->fused_in_dist[f] = true;
}

static inline uint64
row_arm_mask(const AggFusedGroup *fg, const uint64 *frows, uint16 r)
{
	uint64		mask = fg->unfiltered_mask;

	if (frows != NULL)
	{
		uint64		fm = frows[r] & fg->fclause_mask;

		while (fm != 0)
		{
			const int	fc = __builtin_ctzll(fm);

			mask |= fg->clause_arms[fc];
			fm &= fm - 1;
		}
	}
	return mask;
}

static void
fused_emit_mask_to_dist(SiftAggGroup *g, AggSet *set, const AggFusedGroup *fg, const SiftAggSlot64 *s, uint64 val, uint64 mask)
{
	SiftDistinctKey *k = &g->dkey;
	uint64		m = mask;

	while (m != 0)
	{
		const int	arm = __builtin_ctzll(m);
		const uint32 slot = fg->dslots[arm];

		if (set->nk == 0)
			sift_distinct_add_u64(group_dist_dist_of(g, set), slot, val);
		else
			group_dist_add_pair(g, set, slot, k, s, (int64) val);
		m &= m - 1;
	}
}

static bool
fused_flush_tile(SiftAggGroup *g, AggSet *set, int f, const uint32 *gids, const uint64 *vals, const uint64 *masks,
				 uint32 m, const uint16 *sel_idx)
{
	const AggFusedGroup *fg = &g->fused_plan[f];
	const uint64 self_bytes = set->fused[f] != NULL ? sift_fused_bytes(set->fused[f]) : 0;
	const uint64 avail = avail_dist_budget(g, self_bytes);
	uint32		done = 0;

	if (set->fused[f] == NULL)
	{
		if (avail < 4096)
		{
			set->fused_moved[f] = true;
			set->fused_in_dist[f] = true;
		}
		else
			set->fused[f] = sift_fused_create(g->cx, avail);
	}
	else
		sift_fused_set_budget(set->fused[f], avail);

	if (!set->fused_moved[f])
	{
		done = sift_fused_add_batch(set->fused[f], gids, vals, masks, m);
		if (done == m)
			return true;
		fused_flush_to_dist(g, set, f);
		set->fused_moved[f] = true;
	}
	for (uint32 i = done; i < m; i++)
		fused_emit_mask_to_dist(g, set, fg, set->nk > 0 ? g->slots[sel_idx[i]] : NULL, vals[i], masks[i]);
	return false;
}

void
group_dist_fused_group(SiftAggGroup *g, AggSet *set, int f, SiftVec *const *argvec, uint16 n)
{
	const AggFusedGroup *fg = &g->fused_plan[f];
	const SiftVec *v = argvec[fg->aggs[0]];
	uint32		gids[FUSED_TILE_LEN];
	uint64		vals[FUSED_TILE_LEN];
	uint64		masks[FUSED_TILE_LEN];
	uint16		sidx[FUSED_TILE_LEN];
	uint32		m = 0;

	ensure_fused_arrays(g, set);
	for (uint16 k = 0; k < n; k++)
	{
		const uint16 r = g->sel[k];
		const uint64 mask = row_arm_mask(fg, g->frows, r);

		if (mask == 0)
			continue;
		if (!is_valid(v, r))
		{
			if (v->nan != NULL && acc_nan_row(v, r))
				for (uint64 am = mask; am != 0; am &= am - 1)
					nan_row(g, set, k, fg->aggs[__builtin_ctzll(am)]);
			continue;
		}
		if (set->fused_moved[f])
		{
			fused_emit_mask_to_dist(g, set, fg, g->slots[k], (uint64) int_at(v, r), mask);
			continue;
		}
		Assert(m < FUSED_TILE_LEN);
		gids[m] = g->slots[k]->ext_idx;
		vals[m] = (uint64) int_at(v, r);
		masks[m] = mask;
		sidx[m++] = k;
		if (m == FUSED_TILE_LEN)
		{
			fused_flush_tile(g, set, f, gids, vals, masks, m, sidx);
			m = 0;
		}
	}
	if (m > 0)
		fused_flush_tile(g, set, f, gids, vals, masks, m, sidx);
}

void
group_dist_fused_plain(SiftAggGroup *g, AggSet *set, int f, const SiftBatchSel *bs, SiftVec *const *argvec)
{
	const AggFusedGroup *fg = &g->fused_plan[f];
	const SiftVec *v = argvec[fg->aggs[0]];
	const uint64 *frows = g->nfilters > 0 ? sift_fmasks_rows(g->fmasks) : NULL;
	uint32		gids[FUSED_TILE_LEN];
	uint64		vals[FUSED_TILE_LEN];
	uint64		masks[FUSED_TILE_LEN];
	uint32		m = 0;
	uint32		r;

	ensure_fused_arrays(g, set);
	AGG_FOR_EACH_ROW(bs->mask, bs->n_raw, r)
	{
		const uint64 mask = row_arm_mask(fg, frows, (uint16) r);

		if (mask == 0 || !is_valid(v, (uint16) r))
			continue;
		if (set->fused_moved[f])
		{
			fused_emit_mask_to_dist(g, set, fg, NULL, (uint64) int_at(v, (uint16) r), mask);
			continue;
		}
		Assert(m < FUSED_TILE_LEN);
		gids[m] = 0;
		vals[m] = (uint64) int_at(v, (uint16) r);
		masks[m++] = mask;
		if (m == FUSED_TILE_LEN)
		{
			fused_flush_tile(g, set, f, gids, vals, masks, m, NULL);
			m = 0;
		}
	}
	if (m > 0)
		fused_flush_tile(g, set, f, gids, vals, masks, m, NULL);
}

void
group_dist_fused_plain_single(SiftAggGroup *g, AggSet *set, int j, uint16 n_raw, const uint64 *take, SiftVec *const *argvec)
{
	const uint32 slot = (uint32) g->dslot[j];
	const int	f = g->dfused[slot];
	const AggFusedGroup *fg = &g->fused_plan[f];
	const uint64 arm_bit = UINT64CONST(1) << g->dfused_arm[slot];
	const SiftVec *v = argvec[j];
	uint32		gids[FUSED_TILE_LEN];
	uint64		vals[FUSED_TILE_LEN];
	uint64		masks[FUSED_TILE_LEN];
	uint32		m = 0;
	uint32		r;

	ensure_fused_arrays(g, set);
	AGG_FOR_EACH_ROW(take, n_raw, r)
	{
		if (!is_valid(v, (uint16) r))
			continue;
		if (set->fused_moved[f])
		{
			fused_emit_mask_to_dist(g, set, fg, NULL, (uint64) int_at(v, (uint16) r), arm_bit);
			continue;
		}
		Assert(m < FUSED_TILE_LEN);
		gids[m] = 0;
		vals[m] = (uint64) int_at(v, (uint16) r);
		masks[m++] = arm_bit;
		if (m == FUSED_TILE_LEN)
		{
			fused_flush_tile(g, set, f, gids, vals, masks, m, NULL);
			m = 0;
		}
	}
	if (m > 0)
		fused_flush_tile(g, set, f, gids, vals, masks, m, NULL);
}

void
group_dist_fused_single(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 n)
{
	const uint32 slot = (uint32) g->dslot[j];
	const int	f = g->dfused[slot];
	const uint64 arm_bit = UINT64CONST(1) << g->dfused_arm[slot];
	const SiftAggCall *a = &g->spec->agg[j];
	const SiftVec *v = argvec[j];
	uint32		gids[FUSED_TILE_LEN];
	uint64		vals[FUSED_TILE_LEN];
	uint64		masks[FUSED_TILE_LEN];
	uint16		sidx[FUSED_TILE_LEN];
	uint32		m = 0;

	ensure_fused_arrays(g, set);
	for (uint16 k = 0; k < n; k++)
	{
		const uint16 r = g->sel[k];

		if (!group_row_takes(g, a, r))
			continue;
		if (!is_valid(v, r))
		{
			if (v->nan != NULL && acc_nan_row(v, r))
				nan_row(g, set, k, j);
			continue;
		}
		if (set->fused_moved[f])
		{
			group_dist_row_to_dist(g, set, j, argvec, r, g->slots[k]);
			continue;
		}
		Assert(m < FUSED_TILE_LEN);
		gids[m] = g->slots[k]->ext_idx;
		vals[m] = (uint64) int_at(v, r);
		masks[m] = arm_bit;
		sidx[m++] = k;
		if (m == FUSED_TILE_LEN)
		{
			fused_flush_tile(g, set, f, gids, vals, masks, m, sidx);
			m = 0;
		}
	}
	if (m > 0)
		fused_flush_tile(g, set, f, gids, vals, masks, m, sidx);
}

void
group_dist_flush_set(SiftAggGroup *g, AggSet *set)
{
	if (g->dist_done || g->dist_put != NULL)
		return;
	for (int k = 0; k < g->ndist; k++)
		if (g->dfused[k] < 0 && sift_agg_distinct_fusable(&g->spec->agg[g->dagg[k]]))
			tiered_flush_slot(g, set, (uint32) k);
	for (int f = 0; set->fused != NULL && f < g->nfused; f++)
		if (set->fused[f] != NULL)
			fused_flush_to_dist(g, set, f);
}

typedef struct Tier3EmitCtx
{
	SiftAggGroup *g;
	AggSet	   *set;
	uint32		off;
	const SiftAggSlot64 **by_gid;
} Tier3EmitCtx;

static void
tier3_emit_cb(void *arg, uint32 gid, uint64 count)
{
	const Tier3EmitCtx *c = arg;
	uint8	   *state = c->by_gid != NULL ? sift_ht_ext(&c->set->ht, c->by_gid[gid]) : sift_ht_ext_idx(&c->set->ht, gid);

	((AggAcc *) (state + c->off))->v0 += count;
}

typedef struct FusedFinishCtx
{
	SiftAggGroup *g;
	AggSet	   *set;
	const AggFusedGroup *fg;
	const SiftAggSlot64 **by_gid;
} FusedFinishCtx;

static void
fused_finish_cb(void *arg, uint32 gid, uint64 val, uint64 mask)
{
	const FusedFinishCtx *c = arg;
	uint8	   *state = c->set->nk == 0 ? (uint8 *) c->set->plain :
		(c->by_gid != NULL ? sift_ht_ext(&c->set->ht, c->by_gid[gid]) : sift_ht_ext_idx(&c->set->ht, gid));
	uint64		m = mask;

	(void) val;
	while (m != 0)
	{
		const int	arm = __builtin_ctzll(m);

		((AggAcc *) (state + c->g->off[c->fg->aggs[arm]]))->v0 += 1;
		m &= m - 1;
	}
}

void
group_dist_tiered_finish(SiftAggGroup *g, AggSet *set)
{
	const SiftAggSlot64 **by_gid = NULL;

	if (g->dist_put != NULL)
		return;
	for (int k = 0; k < g->ndist; k++)
	{
		if (set->nk == 0 || g->dfused[k] >= 0 || !sift_agg_distinct_fusable(&g->spec->agg[g->dagg[k]]))
			continue;
		if (set->tiered_in_dist != NULL && set->tiered_in_dist[k])
		{
			tiered_flush_slot(g, set, (uint32) k);
			continue;
		}
		if (set->dist_tier != NULL && set->dist_tier[k] == DIST_TIER_ACTIVE)
		{
			const int	j = g->dagg[k];
			SiftAggSlot64 *s;

			SIFT_HT_FOREACH(&set->ht, s)
			{
				AggAcc	   *acc = (AggAcc *) (sift_ht_ext(&set->ht, s) + g->off[j]);

				sift_tiered_finalize(acc);
			}
		}
		if (set->gflat != NULL && set->gflat[k] != NULL)
		{
			Tier3EmitCtx ctx = {g, set, g->off[g->dagg[k]], NULL};

			if (set->ht.inline_ext && by_gid == NULL)
				by_gid = group_dist_slots_by_gid(&set->ht);
			ctx.by_gid = by_gid;
			sift_du64g_groups(set->gflat[k], tier3_emit_cb, &ctx);
			group_dist_note_peak(g);
			sift_du64g_free(set->gflat[k]);
			set->gflat[k] = NULL;
		}
		if (set->tiered != NULL && set->tiered[k] != NULL)
		{
			group_dist_note_peak(g);
			sift_tiered_free(set->tiered[k]);
			set->tiered[k] = NULL;
		}
	}
	for (int f = 0; set->fused != NULL && f < g->nfused; f++)
	{
		if (set->fused[f] == NULL)
			continue;
		if (set->fused_in_dist[f])
			fused_flush_to_dist(g, set, f);
		else
		{
			FusedFinishCtx ctx = {g, set, &g->fused_plan[f], NULL};

			if (set->nk > 0 && set->ht.inline_ext && by_gid == NULL)
				by_gid = group_dist_slots_by_gid(&set->ht);
			ctx.by_gid = by_gid;
			sift_fused_each(set->fused[f], fused_finish_cb, &ctx);
			group_dist_note_peak(g);
			sift_fused_free(set->fused[f]);
			set->fused[f] = NULL;
		}
	}
	if (by_gid != NULL)
		pfree(by_gid);
}

/* The fused arm k of a set of no keys has its count in its accumulator (fused_finish_cb), not in the set of pairs */
bool
group_dist_fused_counted(const SiftAggGroup *g, const AggSet *set, int k)
{
	const int	f = g->dfused[k];

	return f >= 0 && !(set->fused_in_dist != NULL && set->fused_in_dist[f]);
}

void
group_dist_tiered_free_set(AggSet *set)
{
	for (int k = 0; set->tiered != NULL && k < set->owner->ndist; k++)
		if (set->tiered[k] != NULL)
			sift_tiered_free(set->tiered[k]);
	if (set->tiered != NULL)
		pfree(set->tiered);
	if (set->tiered_in_dist != NULL)
		pfree(set->tiered_in_dist);
	set->tiered = NULL;
	set->tiered_in_dist = NULL;
	for (int k = 0; set->dist_tier != NULL && k < set->owner->ndist; k++)
		set->dist_tier[k] = DIST_TIER_IDLE;
	for (int f = 0; set->fused != NULL && f < set->owner->nfused; f++)
		if (set->fused[f] != NULL)
			sift_fused_free(set->fused[f]);
	if (set->fused != NULL)
		pfree(set->fused);
	if (set->fused_moved != NULL)
		pfree(set->fused_moved);
	if (set->fused_in_dist != NULL)
		pfree(set->fused_in_dist);
	set->fused = NULL;
	set->fused_moved = NULL;
	set->fused_in_dist = NULL;
}

void
group_dist_gflat_free(AggSet *set)
{
	for (int k = 0; set->gflat != NULL && k < set->owner->ndist; k++)
		if (set->gflat[k] != NULL)
			sift_du64g_free(set->gflat[k]);
	if (set->gflat != NULL)
	{
		pfree(set->gflat);
		pfree(set->dist_tier);
	}
	set->gflat = NULL;
	set->dist_tier = NULL;
}

uint64
group_dist_tiered_live_bytes(const SiftAggGroup *g, const AggSet *set)
{
	uint64		bytes = 0;

	for (int k = 0; set->tiered != NULL && k < g->ndist; k++)
		if (set->tiered[k] != NULL)
			bytes += sift_tiered_bytes(set->tiered[k]);
	for (int f = 0; set->fused != NULL && f < g->nfused; f++)
		if (set->fused[f] != NULL)
			bytes += sift_fused_bytes(set->fused[f]);
	return bytes;
}
