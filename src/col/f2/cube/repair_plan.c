/*
 * col/f2/cube/repair_plan.c - atomic, cost-based repair plan selection for
 * incremental scope refreshes (exact subtraction vs partition-local rebuild
 * vs key-wide fallback).
 */
/* check-memory: allow-allocs holds per-key dirty-mask snapshots bounded by one key's L1 node count */
#include "core/host.h"

#include "core/bounds.h"
#include "core/cmp.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/part_contrib.h"

static uint64
count_dirty_granules(const SiftScopeMeta *old, const SiftKeyPlan *p)
{
	uint64		total = 0;

	if (p->old == NULL || p->dirty_node == NULL)
		return 0;
	for (uint32 i = 0; i < p->old->l1_count; i++)
	{
		const SiftScopeL1Node *nd;
		const uint64 mask = p->dirty_refs != NULL ? p->dirty_refs[i] : 0;

		if (!p->dirty_node[i] && mask == 0)
			continue;
		nd = sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0});
		total += p->dirty_node[i] ? nd->nrefs : sift_pc64(mask);
	}
	return total;
}

static void
restore_dirty_masks(SiftKeyPlan *p, uint32 n, const bool *saved_node, const uint64 *saved_refs)
{
	memcpy(p->dirty_node, saved_node, sizeof(bool) * n);
	if (p->dirty_refs != NULL && saved_refs != NULL)
		memcpy(p->dirty_refs, saved_refs, sizeof(uint64) * n);
}

static bool
estimate_part_local(const SiftScopeMeta *old, const SiftKeyPlan *p,
					const SiftScopeGranRange *retired, uint32 nretired,
					uint64 *part_live_out, uint32 *ncold_out)
{
	const uint32 n = p->old->l1_count;
	uint64	   *node_pids;
	uint64	   *dparts;
	uint32		ndparts = 0,
				ncold = 0;
	uint64		part_live = 0;

	if (!sift_scope_is_part_aligned(old) || n == 0)
		return false;
	node_pids = palloc(sizeof(uint64) * n);
	dparts = palloc(sizeof(uint64) * n);
	for (uint32 i = 0; i < n; i++)
	{
		const SiftScopeL1Node *nd = sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0});
		const uint64 pid = sift_scope_node_part_id(old, nd);

		if (pid == 0)
		{
			pfree(node_pids);
			pfree(dparts);
			return false;
		}
		node_pids[i] = pid;
		if (p->dirty_node[i] || (p->dirty_refs != NULL && p->dirty_refs[i] != 0))
			dparts[ndparts++] = pid;
	}
	if (ndparts == 0)
	{
		pfree(node_pids);
		pfree(dparts);
		return false;
	}
	ndparts = sift_u64_sort_dedup(dparts, ndparts);
	for (uint32 i = 0; i < n; i++)
	{
		if (!sift_u64_in_sorted(dparts, ndparts, node_pids[i]))
		{
			ncold++;
			continue;
		}
		const SiftScopeL1Node *nd = sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0});

		if (nretired == 0)
			part_live += nd->nrefs;
		else
		{
			SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];

			sift_scope_node_refs(old, nd, refs);
			for (uint32 q = 0; q < nd->nrefs; q++)
				if (!sift_gran_in_ranges(retired, nretired, refs[q].global_granule_idx))
					part_live++;
		}
	}
	pfree(node_pids);
	pfree(dparts);
	*part_live_out = part_live;
	*ncold_out = ncold;
	return true;
}

static void
plan_meas_only_repair(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec,
					  const SiftScopePairMap *pm, const SiftScopeDirty *dirty,
					  const SiftScopeGranSource *src, const SiftScopeGranRange *retired, uint32 nretired,
					  SiftKeyPlan *p, uint64 *sub_granules,
					  uint64 exact_grans, uint64 exact_live, uint64 *after_part_grans)
{
	const uint32 n = p->old->l1_count;
	bool	   *saved_node = memcpy(palloc(sizeof(bool) * n), p->dirty_node, sizeof(bool) * n);
	uint64	   *saved_refs = p->dirty_refs != NULL ?
		memcpy(palloc(sizeof(uint64) * n), p->dirty_refs, sizeof(uint64) * n) : NULL;
	uint64		part_live = 0;
	uint32		ncold = 0;
	const bool	part_ok = estimate_part_local(old, p, retired, nretired, &part_live, &ncold);
	const bool	part_feasible = part_ok && (ncold > 0 || nretired > 0);
	const uint64 part_cost = part_feasible ? part_live : UINT64_MAX;
	const uint64 sub_cost = exact_grans + exact_live;
	bool		solved = false;

	if (part_cost <= sub_cost)
	{
		solved = sift_plan_drops_part_local(old, spec, p, nretired > 0);
		if (!solved)
			restore_dirty_masks(p, n, saved_node, saved_refs);
		else
			*after_part_grans = count_dirty_granules(old, p);
		if (!solved)
		{
			solved = sift_scope_subtract_key(old, spec, pm, dirty, src, retired, nretired, p, sub_granules);
			if (!solved)
				restore_dirty_masks(p, n, saved_node, saved_refs);
			else
				*after_part_grans = count_dirty_granules(old, p);
		}
		if (!solved && nretired == 0)
		{
			solved = sift_plan_drops_part_local(old, spec, p, true);
			if (!solved)
				restore_dirty_masks(p, n, saved_node, saved_refs);
			else
				*after_part_grans = count_dirty_granules(old, p);
		}
	}
	else
	{
		solved = sift_scope_subtract_key(old, spec, pm, dirty, src, retired, nretired, p, sub_granules);
		if (!solved)
			restore_dirty_masks(p, n, saved_node, saved_refs);
		else
			*after_part_grans = count_dirty_granules(old, p);
		if (!solved)
		{
			solved = sift_plan_drops_part_local(old, spec, p, true);
			if (!solved)
				restore_dirty_masks(p, n, saved_node, saved_refs);
			else
				*after_part_grans = count_dirty_granules(old, p);
		}
	}
	if (!solved)
	{
		for (uint32 i = 0; i < n; i++)
		{
			p->dirty_node[i] = true;
			if (p->dirty_refs != NULL)
				p->dirty_refs[i] = 0;
		}
	}
	pfree(saved_node);
	if (saved_refs != NULL)
		pfree(saved_refs);
}

void
sift_plan_key_repair(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec,
					 const SiftScopePairMap *pm, const SiftScopeDirty *dirty,
					 const SiftScopeGranSource *src, const SiftScopeGranRange *retired, uint32 nretired,
					 SiftKeyPlan *p, uint64 *sub_granules,
					 uint64 *exact_grans_out, uint64 *after_part_grans_out)
{
	uint32		ndirty_nodes = 0;
	bool		any_partial = false;
	uint64		exact_grans = 0, exact_live = 0, after_part_grans = 0;

	if (p->old == NULL || p->dirty_node == NULL)
		return;
	for (uint32 i = 0; i < p->old->l1_count; i++)
	{
		const uint64 mask = p->dirty_refs != NULL ? p->dirty_refs[i] : 0;
		const SiftScopeL1Node *nd;

		ndirty_nodes += p->dirty_node[i];
		if (!p->dirty_node[i] && mask != 0)
			any_partial = true;
		if (!p->dirty_node[i] && mask == 0)
			continue;
		nd = sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0});
		exact_grans += p->dirty_node[i] ? nd->nrefs : sift_pc64(mask);
		if (nretired == 0)
			exact_live += p->dirty_node[i] ? nd->nrefs : sift_pc64(mask);
		else
		{
			SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];

			sift_scope_node_refs(old, nd, refs);
			for (uint32 q = 0; q < nd->nrefs; q++)
				if ((p->dirty_node[i] || (mask & (UINT64_C(1) << q))) &&
					!sift_gran_in_ranges(retired, nretired, refs[q].global_granule_idx))
					exact_live++;
		}
	}
	after_part_grans = exact_grans;
	if ((old->hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0)
	{
		if ((ndirty_nodes > 0 || any_partial) && ndirty_nodes < p->old->l1_count)
			plan_meas_only_repair(old, spec, pm, dirty, src, retired, nretired, p, sub_granules,
								  exact_grans, exact_live, &after_part_grans);
		else if (ndirty_nodes == p->old->l1_count && ndirty_nodes > 0)
			(void) sift_plan_drops_part_local(old, spec, p, true);
	}
	*exact_grans_out = exact_grans;
	*after_part_grans_out = after_part_grans;
}

static bool
dirty_has(const void *arg, uint32 d, int64 id, int32 month, uint64 part_id)
{
	const SiftScopeDirty *dirty = arg;

	(void) d;
	(void) month;
	(void) part_id;
	return sift_i64_has(dirty->members, dirty->nmembers, id);
}

SiftDsetGone
sift_dset_gone_dirty(const SiftScopeDirty *dirty)
{
	return (SiftDsetGone) {dirty_has, dirty};
}

static void
sub_cube_dsets_exact(SiftScopeCubeAcc *dst, const SiftDsetGone *gone, int32 month, uint64 part_id, SiftScopeSubLoss *loss)
{
	if (loss->dsets == 0)
		return;
	for (uint32 d = 0; d < dst->shape.ndsets; d++)
	{
		SiftScopeDSet *ds;
		uint32		w = 0;

		if (!((loss->dsets >> d) & 1))
			continue;
		ds = dst->dset[d];
		if (ds == NULL)
		{
			loss->dsets &= ~(UINT32_C(1) << d);
			continue;
		}
		if (ds->overflow)
			continue;
		for (uint32 i = 0; i < ds->n; i++)
			if (!gone->fn(gone->arg, d, ds->ids[i], month, part_id))
				ds->ids[w++] = ds->ids[i];
		ds->sorted = ds->sorted == ds->n ? w : Min(ds->sorted, w);
		ds->n = w;
		loss->dsets &= ~(UINT32_C(1) << d);
	}
}

void
sift_scope_sub_dsets_exact(SiftKeySubState *st, const SiftDsetGone *gone, uint64 part_id,
						   SiftScopeSubLoss *loss_all, SiftScopeSubLoss *loss_mo,
						   SiftScopeSubLoss *loss_ex)
{
	sub_cube_dsets_exact(&st->all, gone, SIFT_SCOPE_NO_MONTH, part_id, loss_all);
	if (st->has_time && loss_mo->dsets != 0)
	{
		uint32		rem = 0;

		for (uint32 i = 0; i < st->months.n; i++)
		{
			SiftScopeSubLoss ml = {.dsets = loss_mo->dsets};

			sub_cube_dsets_exact(&st->months.e[i].cube, gone, st->months.e[i].month_id, part_id, &ml);
			rem |= ml.dsets;
		}
		loss_mo->dsets = rem;
	}
	if (st->excl != NULL && loss_ex->dsets != 0)
	{
		uint32		rem = 0;
		SiftScopeSubLoss el = {.dsets = loss_ex->dsets};

		sub_cube_dsets_exact(&st->excl->all, gone, SIFT_SCOPE_NO_MONTH, part_id, &el);
		rem |= el.dsets;
		for (uint32 i = 0; st->has_time && i < st->excl->months.n; i++)
		{
			SiftScopeSubLoss ml = {.dsets = loss_ex->dsets};

			sub_cube_dsets_exact(&st->excl->months.e[i].cube, gone, st->excl->months.e[i].month_id, part_id, &ml);
			rem |= ml.dsets;
		}
		loss_ex->dsets = rem;
	}
}

typedef struct PartSubEntry
{
	uint64		part_id;
	bool		loaded;
	bool		has_days;
	bool		time_all, time_mo, time_day, time_ex;
	SiftScopeSubLoss loss_all, loss_mo, loss_day, loss_ex;
	SiftKeySubState st;
} PartSubEntry;

struct SiftPartSubCtx
{
	const SiftScopeMeta *old;
	const SiftScopeSection *blob_sec;
	uint64		dir_off;
	bool		is_v3;
	uint32		lo, hi;
	SiftScopeShape shape;
	bool		has_time, dual_excl, null_filt;
	PartSubEntry *parts;
	uint32		nparts;
	uint32		cap;
};

struct SiftPartSubCtx *
sift_psub_begin(const SiftScopeMeta *old, const SiftKeyPlan *p, uint32 ord, const SiftKeySubState *l2)
{
	struct SiftPartSubCtx *ctx;
	const SiftScopeSection *blob_sec = NULL;
	uint64		dir_off = 0;
	bool		is_v3 = false;
	uint32		lo = 0, hi = 0;

	if (!sift_scope_is_part_aligned(old) || !sift_shape_needs_pcontrib(l2->shape) || p->old == NULL)
		return NULL;
	sift_v3_contrib_span(old, ord, &blob_sec, &dir_off, &is_v3, &lo, &hi);
	ctx = palloc(sizeof(*ctx));
	*ctx = (struct SiftPartSubCtx) {
		.old = old, .blob_sec = blob_sec, .dir_off = dir_off, .is_v3 = is_v3,
		.lo = lo, .hi = hi, .shape = l2->shape,
		.has_time = l2->has_time, .dual_excl = l2->dual_excl, .null_filt = l2->null_filt
	};
	return ctx;
}

static PartSubEntry *
psub_find_or_load(struct SiftPartSubCtx *ctx, uint64 pid)
{
	PartSubEntry *e;

	for (uint32 i = 0; i < ctx->nparts; i++)
		if (ctx->parts[i].part_id == pid)
			return &ctx->parts[i];
	if (ctx->nparts == ctx->cap)
		ctx->parts = sift_scope_grow_array(ctx->parts, &ctx->cap, sizeof(PartSubEntry), "partition subtract state");
	e = &ctx->parts[ctx->nparts++];
	memset(e, 0, sizeof(*e));
	e->part_id = pid;
	if (ctx->lo == ctx->hi)
		return e;
	for (uint32 i = ctx->lo; i < ctx->hi; i++)
	{
		uint64		ep, cube_off;
		uint32		cube_len;
		char	   *owned = NULL;
		const char *bytes;
		SiftScopePartContribBlobHdr bhdr;
		bool		ok;

		sift_v3_contrib_entry_at(ctx->old, ctx->is_v3, ctx->dir_off, i, &ep, &cube_off, &cube_len);
		if (ep != pid)
			continue;
		if (!sift_scope_bytes_fit(ctx->blob_sec, cube_off, cube_len))
			return NULL;
		sift_scope_sub_state_init(&e->st, ctx->shape, ctx->has_time, ctx->dual_excl, ctx->null_filt);
		bytes = sift_scope_bytes_view(ctx->blob_sec, cube_off, cube_len, &owned);
		if (cube_len >= sizeof(bhdr))
		{
			memcpy(&bhdr, bytes, sizeof(bhdr));
			e->has_days = bhdr.days_len > 0;
		}
		ok = sift_pcontrib_fold_blob(bytes, cube_len, ctx->shape, ctx->has_time, ctx->dual_excl,
									 &e->st.all, &e->st.months, &e->st.days, &e->st.excl);
		if (owned != NULL)
			pfree(owned);
		if (!ok)
		{
			sift_scope_sub_state_free(&e->st);
			ctx->nparts--;
			return NULL;
		}
		e->loaded = true;
		return e;
	}
	return NULL;
}

bool
sift_psub_sub(struct SiftPartSubCtx *ctx, uint64 pid, const SiftKeySubState *g)
{
	return sift_psub_sub_many(ctx, pid, g, 1);
}

bool
sift_psub_sub_many(struct SiftPartSubCtx *ctx, uint64 pid, const SiftKeySubState *grans, uint32 ng)
{
	PartSubEntry *e;

	if (ctx == NULL || pid == 0 || ng == 0)
		return true;
	e = psub_find_or_load(ctx, pid);
	if (e == NULL)
		return false;
	if (!e->loaded)
		return true;
	for (uint32 i = 0; i < ng; i++)
		if (!sift_scope_sub_gran_into(&e->st, &grans[i], &e->loss_all, &e->time_all,
									  &e->loss_mo, &e->time_mo, &e->loss_day, &e->time_day,
									  &e->loss_ex, &e->time_ex, e->has_days))
			return false;
	return true;
}

void
sift_scope_add_gran_into(SiftKeySubState *dst, const SiftKeySubState *g)
{
	sift_scube_merge(&dst->all, &g->all, NULL);
	if (!dst->has_time)
		return;
	sift_smonth_merge(&dst->months, dst->shape, &g->months, NULL);
	sift_sday_merge(&dst->days, dst->shape, &g->days, NULL);
}

bool
sift_psub_add_many(struct SiftPartSubCtx *ctx, uint64 pid, const SiftKeySubState *adds, uint32 n)
{
	PartSubEntry *e;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, psub_add_many_visits, count));
	if (ctx == NULL || pid == 0 || n == 0)
		return true;
	e = psub_find_or_load(ctx, pid);
	if (e == NULL)
		return false;
	for (uint32 i = 0; e->loaded && i < n; i++)
		sift_scope_add_gran_into(&e->st, &adds[i]);
	return true;
}

static bool
psub_has_loss(const PartSubEntry *e)
{
	return e->time_all || e->time_mo || e->time_day || e->time_ex ||
		(e->loss_all.leaves | e->loss_all.groups | e->loss_all.dsets | e->loss_all.float_leaves | e->loss_all.float_groups) != 0 ||
		(e->loss_mo.leaves | e->loss_mo.groups | e->loss_mo.dsets | e->loss_mo.float_leaves | e->loss_mo.float_groups) != 0 ||
		(e->loss_day.leaves | e->loss_day.groups | e->loss_day.dsets | e->loss_day.float_leaves | e->loss_day.float_groups) != 0 ||
		(e->loss_ex.leaves | e->loss_ex.groups | e->loss_ex.dsets | e->loss_ex.float_leaves | e->loss_ex.float_groups) != 0;
}

bool
sift_psub_finish(struct SiftPartSubCtx *ctx, const SiftDsetGone *gone, const SiftKeySubState *l2, SiftKeyPlan *p)
{
	uint64	   *rparts;
	SiftPatchedPartContrib *patched;
	uint32		npatched = 0;

	if (ctx == NULL || ctx->nparts == 0)
		return true;
	rparts = palloc(sizeof(uint64) * ctx->nparts);
	patched = palloc0(sizeof(SiftPatchedPartContrib) * ctx->nparts);
	for (uint32 i = 0; i < ctx->nparts; i++)
	{
		PartSubEntry *e = &ctx->parts[i];
		const SiftKeySubState *st = e->loaded ? &e->st : l2;
		const bool	has_days = e->loaded ? e->has_days : l2->has_time;
		StringInfoData buf;

		rparts[i] = e->part_id;
		if (e->loaded)
		{
			if (gone != NULL)
				sift_scope_sub_dsets_exact(&e->st, gone, e->part_id, &e->loss_all, &e->loss_mo, &e->loss_ex);
			if (psub_has_loss(e))
			{
				for (uint32 j = 0; j < npatched; j++)
					pfree(patched[j].bytes);
				pfree(patched);
				pfree(rparts);
				return false;
			}
		}
		if (st->all.row_count == 0)
			continue;
		if (e->loaded)
		{
			if (ctx->has_time)
			{
				sift_smonth_sort(&e->st.months);
				if (e->has_days)
					sift_sday_sort(&e->st.days);
			}
			if (e->st.excl != NULL)
			{
				sift_smonth_sort(&e->st.excl->months);
				if (e->has_days)
					sift_sday_sort(&e->st.excl->days);
			}
		}
		initStringInfo(&buf);
		sift_pcontrib_encode(&st->all, ctx->has_time ? &st->months : NULL,
							 has_days ? &st->days : NULL,
							 st->excl != NULL ? &st->excl->all : NULL,
							 st->excl != NULL && ctx->has_time ? &st->excl->months : NULL,
							 st->excl != NULL && has_days ? &st->excl->days : NULL,
							 &buf);
		patched[npatched++] = (SiftPatchedPartContrib) {
			.part_id = e->part_id, .bytes = buf.data, .len = (uint32) buf.len
		};
	}
	p->rebuilt_parts = rparts;
	p->nrebuilt_parts = sift_u64_sort_dedup(rparts, ctx->nparts);
	if (npatched > 0)
	{
		p->patched_pcontrib = patched;
		p->npatched_pcontrib = npatched;
	}
	else
		pfree(patched);
	return true;
}

void
sift_psub_free(struct SiftPartSubCtx *ctx)
{
	if (ctx == NULL)
		return;
	for (uint32 i = 0; i < ctx->nparts; i++)
		if (ctx->parts[i].loaded)
			sift_scope_sub_state_free(&ctx->parts[i].st);
	if (ctx->parts != NULL)
		pfree(ctx->parts);
	pfree(ctx);
}
