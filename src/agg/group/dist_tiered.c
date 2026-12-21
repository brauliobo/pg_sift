/*
 * agg/group/dist_tiered.c - integration of 3-tier inline AggAcc distinct (agg/distinct/tiered.h)
 * and SiftFusedDistinct (agg/distinct/fused.h) with SiftAggGroup.
 */
#include "postgres.h"

#include "miscadmin.h"

#include "agg/group/int.h"
#include "agg/group/nan.h"
#include "core/limits.h"

#define FUSED_TILE_LEN		256

/* a NaN row of the argument of aggregate j for the group of row k of g->sel: one more distinct value (agg/group/nan.h) */
static void
nan_row(SiftAggGroup *g, AggSet *set, uint16 k, int j)
{
	((AggAcc *) (sift_ht_ext(&set->ht, g->slots[k]) + g->off[j]))->aux += 1;
}

/* Row k of the batch passes the filter of aggregate j and holds a value; a NaN (which reads as NULL) is counted on the way */
static bool
row_takes_value(SiftAggGroup *g, AggSet *set, const SiftAggCall *a, const SiftVec *v, uint16 k, int j)
{
	const uint16 r = g->sel[k];

	if (!group_row_takes(g, a, r))
		return false;
	if (!is_valid(v, r))
	{
		if (v->nan != NULL && acc_nan_row(v, r))
			nan_row(g, set, k, j);
		return false;
	}
	return true;
}

static inline bool
fused_same_target(const SiftAggCall *a, const SiftAggCall *b)
{
	if (sift_agg_col_same(&a->arg, &b->arg))
		return true;
	return a->dist_fuse_key > 0 && a->dist_fuse_key == b->dist_fuse_key &&
		sift_agg_col_class(&a->arg) == sift_agg_col_class(&b->arg);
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

			if (g->dfused[m] < 0 && sift_agg_distinct_fusable(am) && fused_same_target(ai, am))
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
				fg->multi_vec |= a > 0 && !sift_agg_col_same(&spec->agg[fg->aggs[0]].arg, &spec->agg[j].arg);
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
	const uint64 local = g->dist_budget > other ? g->dist_budget - other : 0;
	const uint64 room = sift_agg_budget_room(g->exec_budget, self_bytes);
	const uint64 avail = Min(local, room);

	return Min(avail, (uint64) sift_limit_or(dist_bucket_bytes, avail));
}

/* the pairs of fused group f go to the exact set: it outgrew its budget, or the table of the set spilled */
static inline bool
fused_moved(const AggSet *set, int f)
{
	return set->dstate.phase != DIST_PHASE_FAST || (set->dstate.fused_moved != NULL && set->dstate.fused_moved[f]);
}

static void
ensure_tiered_arrays(SiftAggGroup *g, AggSet *set)
{
	if (set->dstate.tiered == NULL)
	{
		set->dstate.tiered = MemoryContextAllocZero(g->cx, Max(g->ndist, 1) * sizeof(SiftTieredSet *));
	}
	if (set->dstate.gflat == NULL)
	{
		set->dstate.gflat = MemoryContextAllocZero(g->cx, Max(g->ndist, 1) * sizeof(SiftDu64G *));
		set->dstate.tier = MemoryContextAllocZero(g->cx, Max(g->ndist, 1) * sizeof(AggDistTier));
	}
}

static void
ensure_fused_arrays(SiftAggGroup *g, AggSet *set)
{
	if (set->dstate.fused == NULL && g->nfused > 0)
	{
		set->dstate.fused = MemoryContextAllocZero(g->cx, g->nfused * sizeof(SiftFusedDistinct *));
		set->dstate.fused_spill = MemoryContextAllocZero(g->cx, g->nfused * sizeof(SiftFusedSpill *));
		set->dstate.fused_moved = MemoryContextAllocZero(g->cx, g->nfused * sizeof(bool));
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
	SiftTieredSet *ts = set->dstate.tiered != NULL ? set->dstate.tiered[slot] : NULL;
	const int	j = g->dagg[slot];

	sift_dkey_init(&k, g->cx);
	if (set->dstate.tier != NULL && set->dstate.tier[slot] == DIST_TIER_ACTIVE)
	{
		DrainSlotCtx ctx = {g, set, slot, &k, NULL};

		SIFT_HT_FOREACH(&set->ht, s)
		{
			AggAcc	   *acc = (AggAcc *) (sift_ht_ext(&set->ht, s) + g->off[j]);

			if (group_dist_groups_in_pairs(g, set) && sift_tiered_tag(acc) == SIFT_TIER_EMPTY)
				group_dist_note_group(g, set, s);
			else
			{
				ctx.s = s;
				sift_tiered_drain_acc(ts, acc, drain_tiered_cb, &ctx);
			}
		}
		set->dstate.tier[slot] = DIST_TIER_IDLE;
	}
	if (set->dstate.gflat != NULL && set->dstate.gflat[slot] != NULL)
	{
		FlushGflatCtx fctx = {g, set, slot, &k, group_dist_slots_by_gid(&set->ht)};

		sift_du64g_set_budget(set->dstate.gflat[slot], sift_du64g_bytes(set->dstate.gflat[slot]));
		sift_du64g_pairs(set->dstate.gflat[slot], flush_gflat_cb, &fctx);
		pfree(fctx.by_gid);
		group_dist_note_peak(g);
		sift_du64g_free(set->dstate.gflat[slot]);
		set->dstate.gflat[slot] = NULL;
	}
	sift_dkey_free(&k);
	if (ts != NULL)
	{
		group_dist_note_peak(g);
		sift_tiered_free(ts);
		set->dstate.tiered[slot] = NULL;
	}
}

static void
fallback_rows_to_dist(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 start, uint16 n)
{
	const SiftAggCall *a = &g->spec->agg[j];
	const SiftVec *v = argvec[j];

	for (uint16 k = start; k < n; k++)
	{
		const uint16 r = g->sel[k];

		if (!row_takes_value(g, set, a, v, k, j))
		{
			if (group_dist_groups_in_pairs(g, set))
				group_dist_note_group(g, set, g->slots[k]);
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
	if (!group_dist_fast(set, slot))
	{
		fallback_rows_to_dist(g, set, j, argvec, 0, n);
		return;
	}
	set->dstate.tier[slot] = DIST_TIER_ACTIVE;
	self_bytes = (set->dstate.tiered[slot] != NULL ? sift_tiered_bytes(set->dstate.tiered[slot]) : 0) +
		(set->dstate.gflat[slot] != NULL ? sift_du64g_bytes(set->dstate.gflat[slot]) : 0);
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
		val = (uint64) sift_vec_int(v, r);
		if (sift_tiered_try_inline(acc, val))
			continue;
		if (!sift_tiered_add_slow(g->cx, avail, &set->dstate.tiered[slot], &set->dstate.gflat[slot], acc, g->slots[k]->ext_idx, val))
		{
			tiered_flush_slot(g, set, slot);
			set->dstate.tier[slot] = DIST_TIER_MOVED;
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
	SiftFusedSpill *fs;
	SiftDistinctKey *k;
	const SiftAggSlot64 **by_gid;
} FusedFlushCtx;

static SiftFusedSpill *
fused_spill_of(SiftAggGroup *g, AggSet *set, int f)
{
	ensure_fused_arrays(g, set);
	if (set->dstate.fused_spill[f] == NULL)
	{
		const uint64 budget = avail_dist_budget(g, 0);

		set->dstate.fused_spill[f] = sift_fused_spill_create(g->cx, budget, g->exec_budget,
															 set->nk > 0 && g->gkeys != NULL ? group_dist_key_hash : NULL,
															 set->nk > 0 && g->gkeys != NULL ? group_dist_key_equal : NULL,
															 set);
	}
	return set->dstate.fused_spill[f];
}

static void
fused_drain_to_spill_cb(void *arg, uint32 gid, uint64 val, uint64 mask)
{
	const FusedFlushCtx *c = arg;

	if (c->set->nk == 0)
		sift_fused_spill_put(c->fs, NULL, 0, val, mask);
	else
	{
		group_dist_put_slot_prefix(c->g, c->set, c->k, c->by_gid[gid]);
		sift_fused_spill_put(c->fs, c->k->buf, c->k->len, val, mask);
	}
}

static void
fused_flush_cb(void *arg, uint32 gid, uint64 val, uint64 mask)
{
	const FusedFlushCtx *c = arg;
	const SiftAggSlot64 *s = c->by_gid != NULL ? c->by_gid[gid] : NULL;
	uint64		m = mask;

	if (c->g->dist_fused_put != NULL)
	{
		c->g->dist_fused_put(c->g->dist_arg, (uint32) (c->set - c->g->set), (uint32) (c->fg - c->g->fused_plan), s, val, mask);
		return;
	}
	while (m != 0)
	{
		const int	arm = __builtin_ctzll(m);
		const uint32 slot = c->fg->dslots[arm];

		if (c->set->nk == 0)
		{
			sift_dkey_reset(c->k);
			sift_dkey_i64(c->k, (int64) val);
			c->g->dist_put(c->g->dist_arg, (uint32) (c->set - c->g->set), slot, c->k->buf, c->k->len);
		}
		else
			group_dist_add_pair(c->g, c->set, slot, c->k, s, (int64) val);
		m &= m - 1;
	}
}

static void
fused_flush_to_dist(SiftAggGroup *g, AggSet *set, int f)
{
	SiftFusedDistinct *fd = set->dstate.fused[f];
	const AggFusedGroup *fg = &g->fused_plan[f];
	SiftDistinctKey k;
	FusedFlushCtx ctx = {g, set, fg, NULL, &k, NULL};

	if (fd == NULL)
		return;
	group_dist_note_peak(g);
	sift_dkey_init(&k, g->cx);
	if (set->nk > 0)
		ctx.by_gid = group_dist_slots_by_gid(&set->ht);
	/* Detach before draining so incremental bucket frees are reflected in live memory. */
	set->dstate.fused[f] = NULL;
	if (g->dist_put != NULL)
		sift_fused_drain(fd, fused_flush_cb, &ctx);
	else
	{
		ctx.fs = fused_spill_of(g, set, f);
		sift_fused_drain(fd, fused_drain_to_spill_cb, &ctx);
	}
	if (ctx.by_gid != NULL)
		pfree(ctx.by_gid);
	sift_dkey_free(&k);
	group_dist_note_peak(g);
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
fused_emit_mask_to_dist(SiftAggGroup *g, AggSet *set, int f, const AggFusedGroup *fg, const SiftAggSlot64 *s, uint64 val, uint64 mask)
{
	SiftDistinctKey *k = &g->dkey;
	uint64		m = mask;

	if (g->dist_fused_put != NULL)
	{
		g->dist_fused_put(g->dist_arg, (uint32) (set - g->set), (uint32) f, s, val, mask);
		return;
	}
	if (g->dist_put == NULL)
	{
		SiftFusedSpill *fs = fused_spill_of(g, set, f);

		if (set->nk == 0)
			sift_fused_spill_put(fs, NULL, 0, val, mask);
		else
		{
			group_dist_put_slot_prefix(g, set, k, s);
			sift_fused_spill_put(fs, k->buf, k->len, val, mask);
		}
		return;
	}
	while (m != 0)
	{
		const int	arm = __builtin_ctzll(m);
		const uint32 slot = fg->dslots[arm];

		if (set->nk == 0)
		{
			sift_dkey_reset(k);
			sift_dkey_i64(k, (int64) val);
			g->dist_put(g->dist_arg, (uint32) (set - g->set), slot, k->buf, k->len);
		}
		else
			group_dist_add_pair(g, set, slot, k, s, (int64) val);
		m &= m - 1;
	}
}

/* the rows of a fused group to add in one batch: group, value, arm mask and place in g->sel of each */
typedef struct FusedTile
{
	uint32		gids[FUSED_TILE_LEN];
	uint64		vals[FUSED_TILE_LEN];
	uint64		masks[FUSED_TILE_LEN];
	uint16		sidx[FUSED_TILE_LEN];
	uint32		m;
} FusedTile;

static bool
fused_flush_tile(SiftAggGroup *g, AggSet *set, int f, const FusedTile *t)
{
	const AggFusedGroup *fg = &g->fused_plan[f];
	const uint64 self_bytes = set->dstate.fused[f] != NULL ? sift_fused_bytes(set->dstate.fused[f]) : 0;
	const uint64 avail = avail_dist_budget(g, self_bytes);
	uint32		done = 0;

	if (set->dstate.fused[f] == NULL)
	{
		if (avail < 4096)
			set->dstate.fused_moved[f] = true;
		else
			set->dstate.fused[f] = sift_fused_create(g->cx, avail);
	}
	else
		sift_fused_set_budget(set->dstate.fused[f], avail);

	if (!fused_moved(set, f))
	{
		done = sift_fused_add_batch(set->dstate.fused[f], t->gids, t->vals, t->masks, t->m);
		if (done == t->m)
			return true;
		fused_flush_to_dist(g, set, f);
		set->dstate.fused_moved[f] = true;
	}
	for (uint32 i = done; i < t->m; i++)
		fused_emit_mask_to_dist(g, set, f, fg, set->nk > 0 ? g->slots[t->sidx[i]] : NULL, t->vals[i], t->masks[i]);
	return false;
}

static void
fused_tile_push(SiftAggGroup *g, AggSet *set, int f, FusedTile *t, uint32 gid, uint64 val, uint64 mask, uint16 k)
{
	Assert(t->m < FUSED_TILE_LEN);
	t->gids[t->m] = gid;
	t->vals[t->m] = val;
	t->masks[t->m] = mask;
	t->sidx[t->m++] = k;
	if (t->m == FUSED_TILE_LEN)
	{
		fused_flush_tile(g, set, f, t);
		t->m = 0;
	}
}

void
group_dist_fused_group_arms(SiftAggGroup *g, AggSet *set, int f, const SiftVec *v, uint64 arms, uint16 n)
{
	const AggFusedGroup *fg = &g->fused_plan[f];
	const uint64 *frows = (g->filters_active && fg->fclause_mask != 0) ? sift_fmasks_rows(g->fmasks) : NULL;
	FusedTile	t;

	ensure_fused_arrays(g, set);
	t.m = 0;
	for (uint16 k = 0; k < n; k++)
	{
		const uint16 r = g->sel[k];
		const uint64 mask = frows == NULL ? arms : row_arm_mask(fg, frows, r) & arms;

		if (mask == 0)
			continue;
		if (!is_valid(v, r))
		{
			if (v->nan != NULL && acc_nan_row(v, r))
				for (uint64 am = mask; am != 0; am &= am - 1)
					nan_row(g, set, k, fg->aggs[__builtin_ctzll(am)]);
			continue;
		}
		if (fused_moved(set, f))
		{
			fused_emit_mask_to_dist(g, set, f, fg, g->slots[k], (uint64) sift_vec_int(v, r), mask);
			continue;
		}
		fused_tile_push(g, set, f, &t, g->slots[k]->ext_idx, (uint64) sift_vec_int(v, r), mask, k);
	}
	if (t.m > 0)
		fused_flush_tile(g, set, f, &t);
}

void
group_dist_fused_plain_arms(SiftAggGroup *g, AggSet *set, int f, const SiftVec *v, uint64 arms,
							const SiftBatchSel *bs, const uint64 *frows)
{
	const AggFusedGroup *fg = &g->fused_plan[f];
	FusedTile	t;
	uint32		r;

	ensure_fused_arrays(g, set);
	t.m = 0;
	AGG_FOR_EACH_ROW(bs->mask, bs->n_raw, r)
	{
		const uint64 mask = frows == NULL ? arms : row_arm_mask(fg, frows, (uint16) r) & arms;

		if (mask == 0 || !is_valid(v, (uint16) r))
			continue;
		if (fused_moved(set, f))
		{
			fused_emit_mask_to_dist(g, set, f, fg, NULL, (uint64) sift_vec_int(v, (uint16) r), mask);
			continue;
		}
		fused_tile_push(g, set, f, &t, 0, (uint64) sift_vec_int(v, (uint16) r), mask, (uint16) r);
	}
	if (t.m > 0)
		fused_flush_tile(g, set, f, &t);
}

static void
fused_multi_group(SiftAggGroup *g, AggSet *set, int f, SiftVec *const *argvec, uint16 n)
{
	const AggFusedGroup *fg = &g->fused_plan[f];
	FusedTile	t;

	ensure_fused_arrays(g, set);
	t.m = 0;
	for (uint16 k = 0; k < n; k++)
	{
		const uint16 r = g->sel[k];
		uint64		mask = 0;
		uint64		val = 0;

		for (int a = 0; a < fg->narms; a++)
		{
			const int	j = fg->aggs[a];
			const SiftVec *v = argvec[j];

			if (!group_row_takes(g, &g->spec->agg[j], r) || !is_valid(v, r))
				continue;
			if (mask == 0)
				val = (uint64) sift_vec_int(v, r);
			mask |= UINT64CONST(1) << a;
		}
		if (mask == 0)
			continue;
		if (fused_moved(set, f))
			fused_emit_mask_to_dist(g, set, f, fg, g->slots[k], val, mask);
		else
			fused_tile_push(g, set, f, &t, g->slots[k]->ext_idx, val, mask, k);
	}
	if (t.m > 0)
		fused_flush_tile(g, set, f, &t);
}

static void
fused_multi_plain(SiftAggGroup *g, AggSet *set, int f, const SiftBatchSel *bs, SiftVec *const *argvec)
{
	const AggFusedGroup *fg = &g->fused_plan[f];
	FusedTile	t;
	uint32		r;

	ensure_fused_arrays(g, set);
	t.m = 0;
	AGG_FOR_EACH_ROW(bs->mask, bs->n_raw, r)
	{
		uint64		mask = 0;
		uint64		val = 0;

		for (int a = 0; a < fg->narms; a++)
		{
			const int	j = fg->aggs[a];
			const SiftVec *v = argvec[j];

			if (!group_row_takes(g, &g->spec->agg[j], (uint16) r) || !is_valid(v, (uint16) r))
				continue;
			if (mask == 0)
				val = (uint64) sift_vec_int(v, (uint16) r);
			mask |= UINT64CONST(1) << a;
		}
		if (mask == 0)
			continue;
		if (fused_moved(set, f))
			fused_emit_mask_to_dist(g, set, f, fg, NULL, val, mask);
		else
			fused_tile_push(g, set, f, &t, 0, val, mask, (uint16) r);
	}
	if (t.m > 0)
		fused_flush_tile(g, set, f, &t);
}

void
group_dist_fused_group(SiftAggGroup *g, AggSet *set, int f, SiftVec *const *argvec, uint16 n)
{
	const AggFusedGroup *fg = &g->fused_plan[f];

	if (fg->multi_vec)
	{
		fused_multi_group(g, set, f, argvec, n);
		return;
	}
	group_dist_fused_group_arms(g, set, f, argvec[fg->aggs[0]], (g->filters_active && fg->fclause_mask != 0) ? UINT64_MAX : fg->unfiltered_mask, n);
}

void
group_dist_fused_plain(SiftAggGroup *g, AggSet *set, int f, const SiftBatchSel *bs, SiftVec *const *argvec)
{
	const AggFusedGroup *fg = &g->fused_plan[f];
	const uint64 *frows = (g->nfilters > 0 && fg->fclause_mask != 0) ? sift_fmasks_rows(g->fmasks) : NULL;

	if (fg->multi_vec)
	{
		fused_multi_plain(g, set, f, bs, argvec);
		return;
	}
	group_dist_fused_plain_arms(g, set, f, argvec[fg->aggs[0]], frows != NULL ? UINT64_MAX : fg->unfiltered_mask, bs, frows);
}

void
group_dist_fused_single(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 n)
{
	const uint32 slot = (uint32) g->dslot[j];
	const int	f = g->dfused[slot];
	const uint64 arm_bit = UINT64CONST(1) << g->dfused_arm[slot];
	const SiftAggCall *a = &g->spec->agg[j];
	const SiftVec *v = argvec[j];
	FusedTile	t;

	ensure_fused_arrays(g, set);
	t.m = 0;
	for (uint16 k = 0; k < n; k++)
	{
		const uint16 r = g->sel[k];

		if (!row_takes_value(g, set, a, v, k, j))
			continue;
		if (fused_moved(set, f))
		{
			fused_emit_mask_to_dist(g, set, f, &g->fused_plan[f], g->slots[k], (uint64) sift_vec_int(v, r), arm_bit);
			continue;
		}
		fused_tile_push(g, set, f, &t, g->slots[k]->ext_idx, (uint64) sift_vec_int(v, r), arm_bit, k);
	}
	if (t.m > 0)
		fused_flush_tile(g, set, f, &t);
}

/* Merge a batch of parallel fused distinct records straight into the shared fused state (or its spill file). */
void
group_dist_fused_merge_batch(SiftAggGroup *g, AggSet *set, int f, const uint32 *gids, const uint64 *vals, const uint64 *masks,
							 const uint8 *prefix_buf, const uint32 *offs, const uint32 *plens, uint32 n)
{
	uint32		done = 0;

	ensure_fused_arrays(g, set);
	if (!fused_moved(set, f))
	{
		const uint64 self_bytes = set->dstate.fused[f] != NULL ? sift_fused_bytes(set->dstate.fused[f]) : 0;
		const uint64 avail = avail_dist_budget(g, self_bytes);

		if (set->dstate.fused[f] == NULL)
		{
			if (avail < 4096)
				set->dstate.fused_moved[f] = true;
			else
				set->dstate.fused[f] = sift_fused_create(g->cx, avail);
		}
		else
			sift_fused_set_budget(set->dstate.fused[f], avail);

		if (!fused_moved(set, f))
		{
			done = sift_fused_add_batch(set->dstate.fused[f], gids, vals, masks, n);
			if (done == n)
				return;
			fused_flush_to_dist(g, set, f);
			set->dstate.fused_moved[f] = true;
		}
	}
	if (done < n)
	{
		SiftFusedSpill *fs = fused_spill_of(g, set, f);

		for (uint32 i = done; i < n; i++)
		{
			if (set->nk == 0)
				sift_fused_spill_put(fs, NULL, 0, vals[i], masks[i]);
			else
			{
				const uint32 plen = plens[i];

				sift_dkey_reset(&g->dkey);
				sift_bytes_put(&g->dkey, &plen, sizeof(plen));
				sift_bytes_put(&g->dkey, prefix_buf + offs[i], plen);
				sift_fused_spill_put(fs, g->dkey.buf, g->dkey.len, vals[i], masks[i]);
			}
		}
	}
}

void
group_dist_flush_set(SiftAggGroup *g, AggSet *set)
{
	if (g->dist_done)
		return;
	for (int k = 0; k < g->ndist; k++)
	{
		if (g->dfused[k] < 0 && sift_agg_distinct_fusable(&g->spec->agg[g->dagg[k]]))
			tiered_flush_slot(g, set, (uint32) k);
		if (g->dist_put != NULL && set->dstate.tier != NULL)
			set->dstate.tier[k] = DIST_TIER_IDLE;
	}
	for (int f = 0; set->dstate.fused != NULL && f < g->nfused; f++)
	{
		if (set->dstate.fused[f] != NULL)
			fused_flush_to_dist(g, set, f);
		if (g->dist_put != NULL && set->dstate.fused_moved != NULL)
			set->dstate.fused_moved[f] = false;
	}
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
group_dist_gflat_emit(SiftAggGroup *g, AggSet *set, int k, const SiftAggSlot64 ***by_gid)
{
	Tier3EmitCtx ctx = {g, set, g->off[g->dagg[k]], NULL};

	if (set->dstate.gflat[k] == NULL)
		return;
	if (set->ht.inline_ext && *by_gid == NULL)
		*by_gid = group_dist_slots_by_gid(&set->ht);
	ctx.by_gid = *by_gid;
	sift_du64g_set_budget(set->dstate.gflat[k], avail_dist_budget(g, sift_du64g_bytes(set->dstate.gflat[k])));
	sift_du64g_groups(set->dstate.gflat[k], tier3_emit_cb, &ctx);
	group_dist_note_peak(g);
	sift_du64g_free(set->dstate.gflat[k]);
	set->dstate.gflat[k] = NULL;
}

static void
fused_spill_emit_cb(void *arg, const uint8 *prefix, uint32 plen, uint64 mask)
{
	const FusedFinishCtx *c = arg;

	group_dist_emit_mask(c->g, c->set, c->fg, prefix, plen, mask);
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
		SIFT_INVARIANT(set->dstate.phase == DIST_PHASE_FAST || (set->dstate.tier == NULL || set->dstate.tier[k] != DIST_TIER_ACTIVE),
					   "count distinct: a spilled set holds pairs by group number");
		if (set->dstate.tier != NULL && set->dstate.tier[k] == DIST_TIER_ACTIVE)
		{
			const int	j = g->dagg[k];
			SiftAggSlot64 *s;

			SIFT_HT_FOREACH(&set->ht, s)
			{
				AggAcc	   *acc = (AggAcc *) (sift_ht_ext(&set->ht, s) + g->off[j]);

				sift_tiered_finalize(acc);
			}
		}
		if (set->dstate.gflat != NULL)
			group_dist_gflat_emit(g, set, k, &by_gid);
		if (set->dstate.tiered != NULL && set->dstate.tiered[k] != NULL)
		{
			group_dist_note_peak(g);
			sift_tiered_free(set->dstate.tiered[k]);
			set->dstate.tiered[k] = NULL;
		}
	}
	for (int f = 0; set->dstate.fused != NULL && f < g->nfused; f++)
	{
		FusedFinishCtx ctx = {g, set, &g->fused_plan[f], NULL};

		if (set->dstate.fused[f] == NULL)
			continue;
		SIFT_INVARIANT(!fused_moved(set, f), "count distinct: a fused set whose pairs moved holds pairs");
		if (set->nk > 0 && set->ht.inline_ext && by_gid == NULL)
			by_gid = group_dist_slots_by_gid(&set->ht);
		ctx.by_gid = by_gid;
		sift_fused_set_budget(set->dstate.fused[f], avail_dist_budget(g, sift_fused_bytes(set->dstate.fused[f])));
		sift_fused_each(set->dstate.fused[f], fused_finish_cb, &ctx);
		group_dist_note_peak(g);
		sift_fused_free(set->dstate.fused[f]);
		set->dstate.fused[f] = NULL;
	}
	for (int f = 0; set->dstate.fused_spill != NULL && f < g->nfused; f++)
	{
		FusedFinishCtx ctx = {g, set, &g->fused_plan[f], NULL};
		SiftFusedSpill *fs = set->dstate.fused_spill[f];

		if (fs == NULL)
			continue;
		sift_fused_spill_finish(fs, avail_dist_budget(g, 0), fused_spill_emit_cb, &ctx);
		sift_fused_spill_stats(fs, &g->dist_spill_puts, &g->dist_spill_bytes, &g->dist_spill_parts, &g->dist_peak_bytes);
		sift_fused_spill_free(fs);
		set->dstate.fused_spill[f] = NULL;
	}
	if (by_gid != NULL)
		pfree(by_gid);
}

/* The fused arm k of a set of no keys has its count in its accumulator (fused_finish_cb or fused_spill_emit_cb), not in SiftDistinct */
bool
group_dist_fused_counted(const SiftAggGroup *g, const AggSet *set, int k)
{
	const int	f = g->dfused[k];

	return f >= 0 && (g->dist_put == NULL || !fused_moved(set, f));
}

void
group_dist_tiered_free_set(AggSet *set)
{
	for (int k = 0; set->dstate.tiered != NULL && k < set->owner->ndist; k++)
		if (set->dstate.tiered[k] != NULL)
			sift_tiered_free(set->dstate.tiered[k]);
	if (set->dstate.tiered != NULL)
		pfree(set->dstate.tiered);
	set->dstate.tiered = NULL;
	for (int f = 0; set->dstate.fused != NULL && f < set->owner->nfused; f++)
		if (set->dstate.fused[f] != NULL)
			sift_fused_free(set->dstate.fused[f]);
	for (int f = 0; set->dstate.fused_spill != NULL && f < set->owner->nfused; f++)
		if (set->dstate.fused_spill[f] != NULL)
			sift_fused_spill_free(set->dstate.fused_spill[f]);
	if (set->dstate.fused != NULL)
		pfree(set->dstate.fused);
	if (set->dstate.fused_spill != NULL)
		pfree(set->dstate.fused_spill);
	if (set->dstate.fused_moved != NULL)
		pfree(set->dstate.fused_moved);
	set->dstate.fused = NULL;
	set->dstate.fused_spill = NULL;
	set->dstate.fused_moved = NULL;
}

void
group_dist_gflat_free(AggSet *set)
{
	for (int k = 0; set->dstate.gflat != NULL && k < set->owner->ndist; k++)
		if (set->dstate.gflat[k] != NULL)
			sift_du64g_free(set->dstate.gflat[k]);
	if (set->dstate.gflat != NULL)
	{
		pfree(set->dstate.gflat);
		pfree(set->dstate.tier);
	}
	set->dstate.gflat = NULL;
	set->dstate.tier = NULL;
}

uint64
group_dist_tiered_live_bytes(const SiftAggGroup *g, const AggSet *set)
{
	uint64		bytes = 0;

	for (int k = 0; set->dstate.tiered != NULL && k < g->ndist; k++)
		if (set->dstate.tiered[k] != NULL)
			bytes += sift_tiered_bytes(set->dstate.tiered[k]);
	for (int f = 0; set->dstate.fused != NULL && f < g->nfused; f++)
		if (set->dstate.fused[f] != NULL)
			bytes += sift_fused_bytes(set->dstate.fused[f]);
	return bytes;
}
