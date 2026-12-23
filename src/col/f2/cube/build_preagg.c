/*
 * col/f2/cube/build_preagg.c - whole-part rollup from a covering sibling preagg during scope build/refresh. Portable (core/host.h only).
 */
#include "core/host.h"
#include "core/bounds.h"
#include "core/cmp.h"

#include "col/f2/cube/build_int.h"

typedef struct TouchedKey
{
	uint32		ord;
	int32	   *months;
	uint32		nmonths;
	uint32		capmonths;
} TouchedKey;

typedef struct PreaggPartCtx
{
	SiftScopeBuild *b;
	uint32		base_gidx;
	uint32		ngranules;
	bool		want_em;
	bool		has_time;
	int			dset_filter_meas;
	SiftScopeCubeAcc cell_cube;
	SiftScopeMonthTable cell_months;
	SiftScopeDayTable cell_days;
	TouchedKey *touched;
	uint32		ntouched;
	uint32		captouched;
	key_index_hash *touched_ht;
} PreaggPartCtx;

static bool
key_takes_part(const SiftScopeBuild *b, uint32 ord, uint32 base_gidx)
{
	const SiftScopeGranMask *m = b->mask;
	uint32		lo,
				hi;

	if (!sift_sbld_key_in_shard(b, ord))
		return false;
	if (m == NULL)
		return true;
	if (base_gidx >= m->all_lo && base_gidx < m->all_hi)
		return true;
	lo = m->off[ord];
	hi = m->off[ord + 1];
	SIFT_BISECT(uint32, mid, lo, hi, m->gidx[mid] < base_gidx);
	return lo < m->off[ord + 1] && m->gidx[lo] == base_gidx;
}

/* Every masked key must take either all granules of [base, base + ng) or none of them. */
static bool
mask_aligns_part(const SiftScopeBuild *b, uint32 base_gidx, uint32 ngranules)
{
	const SiftScopeGranMask *m = b->mask;
	const uint32 end_gidx = base_gidx + ngranules;

	if (m == NULL)
		return true;
	if (base_gidx >= m->all_lo && end_gidx <= m->all_hi)
		return true;
	if (m->all_lo < end_gidx && m->all_hi > base_gidx)
		return false;
	for (uint32 ord = 0; ord < b->pm->nkeys; ord++)
	{
		uint32		lo = m->off[ord],
					hi = m->off[ord + 1],
					end = hi;

		SIFT_BISECT(uint32, mid, lo, hi, m->gidx[mid] < base_gidx);
		if (lo == end || m->gidx[lo] >= end_gidx)
			continue;
		if (m->gidx[lo] != base_gidx || lo + ngranules > end || m->gidx[lo + ngranules - 1] != end_gidx - 1)
			return false;
	}
	return true;
}

static void
touched_add_month(TouchedKey *tk, int32 month_id, MemoryContext cx)
{
	for (uint32 i = 0; i < tk->nmonths; i++)
		if (tk->months[i] == month_id)
			return;
	if (tk->nmonths == tk->capmonths)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);

		tk->capmonths = tk->capmonths == 0 ? 8 : (uint32) Min((Size) tk->capmonths * 2, MaxAllocSize / sizeof(int32));
		tk->months = tk->months == NULL ? palloc(tk->capmonths * sizeof(int32)) :
			repalloc(tk->months, tk->capmonths * sizeof(int32));
		MemoryContextSwitchTo(old);
	}
	tk->months[tk->nmonths++] = month_id;
}

static TouchedKey *
touched_get_or_add(PreaggPartCtx *ctx, uint32 ord, bool *added)
{
	bool		found = false;
	KeyIndexEntry *e = key_index_insert(ctx->touched_ht, ord, &found);

	if (found)
	{
		*added = false;
		return &ctx->touched[e->idx];
	}
	if (ctx->ntouched == ctx->captouched)
	{
		MemoryContext old = MemoryContextSwitchTo(ctx->b->gran_cx);

		ctx->captouched = ctx->captouched == 0 ? 16 : Min(ctx->captouched * 2, ctx->b->pm->nkeys);
		ctx->touched = ctx->touched == NULL ? palloc(ctx->captouched * sizeof(TouchedKey)) :
			repalloc(ctx->touched, ctx->captouched * sizeof(TouchedKey));
		MemoryContextSwitchTo(old);
	}
	e->idx = ctx->ntouched;
	ctx->touched[ctx->ntouched] = (TouchedKey) {.ord = ord};
	*added = true;
	return &ctx->touched[ctx->ntouched++];
}

static void
fill_cell_group(const SiftScopeShape *sh, SiftScopeDim *dim, const int64 *key,
				const SiftScopePreaggCell *cell)
{
	char	   *rec = sift_sdim_group_for(sh, dim, key);

	if (rec == NULL)
		return;
	{
		SiftScopeGroupM *gm = sift_rec_m(rec, dim->nk);
		SiftScopeGroupExt *ge = sh->minmax ? sift_rec_ext(sh, rec, dim->nk) : NULL;
		SiftScopeGroupBins *gb = (sh->dim_bins && sift_mm_any(sh->bin_meas)) ? sift_rec_bins(sh, rec, dim->nk) : NULL;

		*sift_rec_cnt(rec, dim->nk) += cell->row_count;
		for (uint32 m = 0; m < sh->nmeas; m++)
		{
			const SiftScopeLeafAgg *la = &cell->leaf[m];
			const uint64 nn = cell->row_count - la->nnull;

			if (ge != NULL && nn > 0)
				sift_ext_merge2(sh, m, gm[m].nn > 0, true, &ge[m].min, &ge[m].max, &ge[m].min_cnt, &ge[m].max_cnt,
								&ge[m].min2_pack, &ge[m].max2_pack, la->min, la->max, 0, 0, 0, 0);
			gm[m].nn += nn;
			if (sift_mm_test(sh->float_meas, m))
				gm[m].sum_f += la->sum_f;
			else
				gm[m].sum += la->sum;
			if (gb != NULL && sift_mm_test(sh->bin_meas, m) && (la->zflags & SIFT_SLA_BINS))
			{
				const int	ord = sift_shape_bin_ord(sh, (int) m);

				for (int b = 0; b < 5; b++)
					gb[ord].bin_n[b] += la->bin_n[b];
			}
		}
	}
}

static void
fill_cell_cube(SiftScopeCubeAcc *a, const SiftScopePreaggCell *cell, bool has_time, int dset_filter_meas)
{
	const SiftScopeShape *sh = &a->shape;

	sift_scube_clear(a);
	a->row_count = cell->row_count;
	if (has_time && cell->has_time)
		sift_scube_set_time(a, cell->time, cell->time, cell->row_count, cell->row_count, cell->row_count);
	for (uint32 m = 0; m < sh->nmeas; m++)
		a->leaf[m] = cell->leaf[m];
	if (sh->ndsets >= 1)
		sift_scube_dset_append(a, 0, &cell->member, 1);
	if (sh->ndsets >= 2 && dset_filter_meas >= 0 && (uint32) dset_filter_meas < sh->nmeas &&
		cell->row_count > cell->leaf[dset_filter_meas].nnull)
		sift_scube_dset_append(a, 1, &cell->member, 1);
	for (uint32 d = 0; d < sh->ndims; d++)
		fill_cell_group(sh, &a->dim[d], &cell->dim[d], cell);
	for (uint32 r = 0; r < sh->nrollups; r++)
	{
		int64		rkey[SIFT_SCOPE_RDIMS_CAP];

		for (uint8 j = 0; j < sh->rollup[r].nd; j++)
			rkey[j] = cell->dim[sh->rollup[r].dim[j]];
		fill_cell_group(sh, &a->rollup[r], rkey, cell);
	}
}

static void
preagg_emit_cell(void *vctx, const SiftScopePreaggCell *cell)
{
	PreaggPartCtx *ctx = (PreaggPartCtx *) vctx;
	SiftScopeBuild *b = ctx->b;
	MemoryContext prev_cx = MemoryContextSwitchTo(b->gran_cx);
	SiftScopeGranCube gc = {0};
	int32		month_id = SIFT_SCOPE_NO_MONTH;
	int32		day_id = 0;
	SiftScopeOwners owners;
	uint32		ord;

	if (cell->row_count == 0)
	{
		MemoryContextSwitchTo(prev_cx);
		return;
	}
	fill_cell_cube(&ctx->cell_cube, cell, ctx->has_time, ctx->dset_filter_meas);
	gc.all = &ctx->cell_cube;
	if (ctx->has_time && cell->has_time)
	{
		month_id = sift_scope_month_of(cell->time);
		day_id = sift_scope_day_of(cell->time);
		sift_smonth_clear(&ctx->cell_months);
		sift_sday_clear(&ctx->cell_days);
		sift_smonth_merge_cube(&ctx->cell_months, b->spec.shape, month_id, &ctx->cell_cube, NULL);
		sift_sday_merge_cube(&ctx->cell_days, b->spec.shape, day_id, &ctx->cell_cube, NULL);
		gc.months = &ctx->cell_months;
		gc.days = &ctx->cell_days;
	}
	MemoryContextSwitchTo(b->acc_cx);
	if (ctx->want_em && sift_sbld_em_in_shard(b, cell->member))
		sift_em_add_cube(b->em, cell->member, ctx->has_time && cell->has_time ? month_id : SIFT_SCOPE_NO_MONTH, 0, &ctx->cell_cube);
	owners = sift_spm_owners(b->pm, cell->member);
	while (sift_spm_next(&owners, &ord))
	{
		KeyAcc	   *k;
		TouchedKey *tk;
		bool		added;

		if (!key_takes_part(b, ord, ctx->base_gidx))
			continue;
		k = sift_sbld_key_acc(b, ord);
		tk = touched_get_or_add(ctx, ord, &added);
		if (added)
		{
			sift_sbld_part_switch(b, k);
			if (k->nrefs > 0)
				sift_sbld_flush_l1(b, k, false);
			for (uint32 q = 0; q < b->nrings; q++)
				sift_topk_invalidate(&k->ring[q]);
		}
		sift_sbld_fold_gran_cube(b, k, &gc, false);
		if (ctx->has_time)
		{
			if (cell->has_time)
				touched_add_month(tk, month_id, b->gran_cx);
			else
				k->has_null_time = true;
		}
		sift_sbld_member_note(k, cell->member, !k->members_unknown);
	}
	MemoryContextSwitchTo(prev_cx);
}

static bool
key_members_overlap_zone(const KeyAcc *k, const SiftScopeZone *mz)
{
	if (!mz->has_min_max)
		return true;
	if (mz->max < k->mlo || mz->min > k->mhi)
		return false;
	if (k->members == NULL || k->members_unknown)
		return true;
	/* k->members is sorted ascending */
	uint32		lo = 0,
				hi = k->nmembers;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (k->members[mid] < mz->min)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < k->nmembers && k->members[lo] <= mz->max;
}

bool
sift_scope_build_try_preagg_part(SiftScopeBuild *b, const SiftScopeGranSource *src, uint32 base_gidx, uint32 ngranules)
{
	SiftScopeGranHead heads[SIFT_SCOPE_L1_CAP];
	PreaggPartCtx ctx = {0};
	bool		ok;
	MemoryContext old;

	if (src->part_preagg == NULL || ngranules == 0 || ngranules > SIFT_SCOPE_L1_CAP)
		return false;
	if ((b->spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_CLUSTERED | SIFT_SMETA_MULTISET)) != 0 ||
		b->spec.shape.ndsets > 2 ||
		(b->spec.list_meas != NULL && b->spec.list_meas->n > 0))
		return false;
	if (!mask_aligns_part(b, base_gidx, ngranules))
		return false;

	IN_BUILD(b);
	CHECK_FOR_INTERRUPTS();
	MemoryContextReset(b->gran_cx);
	b->in_granule = true;
	b->cur_part_id = b->has_part_ids ?
		(b->spec.source != NULL && b->spec.source->write_owners != NULL ?
		 b->spec.source->active_part_id :
		 sift_scope_part_id_in(b->parts, NULL, b->part_ids, b->nparts, base_gidx)) : 0;
	sift_em_set_part(b->em, b->cur_part_id);
	for (uint32 g = 0; g < ngranules; g++)
	{
		memset(&heads[g], 0, sizeof(heads[g]));
		SRC_CALL(b, src->head(src->arg, base_gidx + g, &heads[g]));
		if (heads[g].nabsorbed != 0)
		{
			b->in_granule = false;
			OUT_BUILD();
			return false;
		}
	}

	ctx.b = b;
	ctx.base_gidx = base_gidx;
	ctx.ngranules = ngranules;
	ctx.has_time = b->spec.time_leaf >= 0;
	ctx.dset_filter_meas = sift_dset_filter_pick(b->spec.map_meas, b->spec.list_meas);
	ctx.want_em = sift_em_live(b->em) && (b->mask == NULL || (base_gidx >= b->mask->all_lo && base_gidx + ngranules <= b->mask->all_hi));

	old = MemoryContextSwitchTo(b->gran_cx);
	sift_scube_init(&ctx.cell_cube, b->spec.shape);
	sift_smonth_init(&ctx.cell_months);
	sift_sday_init(&ctx.cell_days);
	ctx.touched_ht = key_index_create(b->gran_cx, 16, NULL);
	MemoryContextSwitchTo(old);

	SRC_CALL(b, ok = src->part_preagg(src->arg, base_gidx, ngranules, preagg_emit_cell, &ctx));
	if (!ok)
	{
		SIFT_INVARIANT(ctx.ntouched == 0, "scope preagg part: part_preagg returned false after emitting cells");
		b->in_granule = false;
		OUT_BUILD();
		return false;
	}

	for (uint32 g = 0; g < ngranules; g++)
	{
		if (sift_sbld_mpost_want(b, base_gidx + g))
		{
			if (heads[g].member.has_min_max && heads[g].member.nnull == 0 && heads[g].member.min == heads[g].member.max)
				sift_mpost_note_granule(&b->mpost, b->cur_part_id, base_gidx + g, &heads[g], NULL, NULL, b->caller);
			else if (heads[g].member.has_min_max)
				sift_mpost_note_coarse(&b->mpost, b->cur_part_id, heads[g].member.min, heads[g].member.max);
			else
				sift_mpost_note_coarse(&b->mpost, b->cur_part_id, PG_INT64_MIN, PG_INT64_MAX);
		}
	}

	for (uint32 ti = 0; ti < ctx.ntouched; ti++)
	{
		const TouchedKey *tk = &ctx.touched[ti];
		KeyAcc	   *k = sift_sbld_key_acc(b, tk->ord);

		if (k->members != NULL && !k->members_unknown)
			k->nmembers = sift_i64_sort_unique(k->members, k->nmembers);
		for (uint32 g = 0; g < ngranules; g++)
		{
			uint32		slice;

			if (heads[g].nrows == 0 || !key_members_overlap_zone(k, &heads[g].member))
				continue;
			if (ctx.has_time)
			{
				const bool	has_tz = heads[g].time.has_min_max;
				const int32 mo_lo = has_tz ? sift_scope_month_of(heads[g].time.min) : 0;
				const int32 mo_hi = has_tz ? sift_scope_month_of(heads[g].time.max) : 0;

				for (uint32 mi = 0; mi < tk->nmonths; mi++)
					if (!has_tz || (tk->months[mi] >= mo_lo && tk->months[mi] <= mo_hi))
						sift_mmap_add(&k->mmap, tk->months[mi], k->narrivals);
			}
			slice = (!b->spec.store_l0 && !b->spec.row_filter &&
					 heads[g].member.has_min_max && heads[g].member.nnull == 0 &&
					 heads[g].member.min == heads[g].member.max) ?
				SIFT_SCOPE_PURE_GRANULE : SIFT_SCOPE_INLINE_SCAN;
			sift_sbld_ref_append(k, base_gidx + g, slice);
		}
		if (k->nrefs > 0)
			sift_sbld_flush_l1(b, k, false);
		sift_sbld_account(b, k);
	}

	b->stats.granules += ngranules;
	b->stats.cube_reads++;
	b->run_granules += ngranules;
	b->in_granule = false;
	sift_sbld_enforce_budget(b);
	OUT_BUILD();
	return true;
}
