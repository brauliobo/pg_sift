/*
 * col/f2/cube/dirty_sub.c - Granule/slice subtraction and partial L1 node patching
 * for L1_MEAS_ONLY incremental scope refresh (WA-4).
 */
/* check-memory: allow-allocs holds per-key subtraction accumulators bounded to one key's edited granules */
#include "core/host.h"

#include "core/bounds.h"
#include <math.h>

#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/cube/l1_meas.h"
#include "col/f2/cube/part_contrib.h"

static void
loss_or(SiftScopeSubLoss *dst, const SiftScopeSubLoss *src)
{
	dst->leaves |= src->leaves;
	dst->groups |= src->groups;
	dst->dsets |= src->dsets;
	dst->float_leaves |= src->float_leaves;
	dst->float_groups |= src->float_groups;
	dst->time_lost |= src->time_lost;
}

static bool
sub_float_cancelled(double gross, double net)
{
	return isnan(net) || isinf(net) || fabs(net) < fabs(gross) / 64.0;
}

static bool
sub_day_table(SiftScopeDayTable *dst, const SiftScopeDayTable *src, SiftScopeSubLoss *loss, bool *time_lost, bool widen_days)
{
	uint32		w = 0;

	if (src == NULL || src->n == 0)
		return true;
	sift_sday_sort(dst);
	sift_sday_sort(src);
	for (uint32 i = 0; i < src->n; i++)
	{
		const SiftScopeDayEntry *se = &src->e[i];
		SiftScopeDayEntry *de = NULL;

		for (uint32 j = 0; j < dst->n; j++)
			if (dst->e[j].day_id == se->day_id)
			{
				de = &dst->e[j];
				break;
			}
		if (de == NULL || de->row_count < se->row_count)
			return false;
		if (de->row_count == se->row_count)
		{
			de->row_count = 0;
			continue;
		}
		for (uint32 m = 0; m < dst->shape.nmeas; m++)
		{
			SiftScopeLeafAgg *dl = &dst->meas[(Size) de->slot * dst->shape.nmeas + m];
			const SiftScopeLeafAgg *sl = &src->meas[(Size) se->slot * src->shape.nmeas + m];
			const bool	fl = ((dst->shape.float_meas >> m) & 1) != 0;
			const double gross = dl->sum_f;
			const bool	src_has = se->row_count > sl->nnull;

			if (sl->zflags & SIFT_SLA_SKIP)
			{
				dl->zflags |= SIFT_SLA_SKIP;
				continue;
			}
			dl->nnull -= sl->nnull;
			dl->sum -= sl->sum;
			dl->sum_f -= sl->sum_f;
			dl->sumsq -= sl->sumsq;
			dl->zflags |= sl->zflags & SIFT_SLA_SUMSQ_OVF;
			if (sift_ext_sub(&dst->shape, m, src_has, (de->row_count - se->row_count) - dl->nnull,
							 &dl->min, &dl->max, &dl->min_cnt, &dl->max_cnt,
							 sl->min, sl->max, sl->min_cnt, sl->max_cnt))
				loss->leaves |= UINT32_C(1) << m;
			if (de->row_count - se->row_count == dl->nnull)
				dl->sum_f = 0.0;
			else if (src_has && fl && sub_float_cancelled(gross, dl->sum_f))
				loss->float_leaves |= UINT32_C(1) << m;
			sift_scube_leaf_bin_sub(dl, sl);
		}
		de->row_count -= se->row_count;
		{
			uint64		tnn = de->time_nn, tlo = de->time_min_cnt, thi = de->time_max_cnt;
			bool		lost = sift_time_sub(&de->has_time, &de->time_min, &de->time_max, &tnn, &tlo, &thi,
											 se->has_time, se->time_min, se->time_max, se->time_nn, se->time_min_cnt, se->time_max_cnt, de->row_count);

			de->time_nn = tnn <= UINT32_MAX ? (uint32) tnn : 0;
			de->time_min_cnt = tlo <= UINT32_MAX ? (uint32) tlo : 0;
			de->time_max_cnt = thi <= UINT32_MAX ? (uint32) thi : 0;
			if (lost)
			{
				if (time_lost != NULL)
					*time_lost = true;
				if (widen_days)
				{
					de->time_min = sift_scope_day_start(de->day_id);
					de->time_max = sift_scope_day_end(de->day_id) - 1;
					de->time_min_cnt = de->time_max_cnt = 0;
				}
			}
		}
	}
	for (uint32 j = 0; j < dst->n; j++)
		if (dst->e[j].row_count > 0)
			dst->e[w++] = dst->e[j];
	dst->n = w;
	return true;
}

/* The measures of the n states of adds into a node's cubes of shape l1_sh: a node keeps no dimension */
static void
add_leaves(SiftScopeCubeAcc *all, SiftScopeMonthTable *mo, SiftScopeDayTable *day, SiftScopeShape l1_sh, const SiftKeySubState *adds, uint32 n)
{
	sift_phase_visit(sift_resource_id(scope_refresh_absorb, add_leaves_visits, count));
	for (uint32 g = 0; g < n; g++)
	{
		sift_scube_merge_leaves(all, &adds[g].all);
		for (uint32 i = 0; mo != NULL && i < adds[g].months.n; i++)
		{
			SiftScopeCubeAcc *c = sift_smonth_get(mo, adds[g].months.e[i].month_id, l1_sh);
			const Size	before = sift_scube_bytes(c);

			sift_scube_merge_leaves(c, &adds[g].months.e[i].cube);
			mo->bytes += sift_scube_bytes(c) - before;
		}
		if (day != NULL)
			sift_sday_merge(day, l1_sh, &adds[g].days, NULL);
	}
}

static uint32
sub_cube_proj(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src, SiftScopeSubLoss *loss, bool as_l1)
{
	if (!as_l1 || sift_scope_shape_equal(&dst->shape, &src->shape))
		return sift_scube_sub_tracked(dst, src, SIFT_SCOPE_NEED_ALL, loss);
	else
	{
		SiftScopeCubeAcc proj = *src;

		proj.shape = dst->shape;
		memset(proj.dim, 0, sizeof(proj.dim));
		memset(proj.rollup, 0, sizeof(proj.rollup));
		memset(proj.dset, 0, sizeof(proj.dset));
		return sift_scube_sub_tracked(dst, &proj, SIFT_SCOPE_NEED_ALL, loss);
	}
}

static bool
sub_month_table(SiftScopeMonthTable *dst, const SiftScopeMonthTable *src, SiftScopeSubLoss *loss, bool *time_lost, bool as_l1)
{
	uint32		w = 0;

	if (src == NULL || src->n == 0)
		return true;
	sift_smonth_sort(dst);
	sift_smonth_sort(src);
	for (uint32 i = 0; i < src->n; i++)
	{
		const int32 mid = src->e[i].month_id;
		SiftScopeCubeAcc *dm = (SiftScopeCubeAcc *) sift_smonth_find(dst, mid);
		SiftScopeSubLoss mloss = {0};

		if (dm == NULL || dm->row_count < src->e[i].cube.row_count)
			return false;
		if (dm->row_count == src->e[i].cube.row_count)
		{
			dm->row_count = 0;
			continue;
		}
		(void) sub_cube_proj(dm, &src->e[i].cube, &mloss, as_l1);
		loss_or(loss, &mloss);
		if (time_lost != NULL && mloss.time_lost)
			*time_lost = true;
	}
	for (uint32 j = 0; j < dst->n; j++)
	{
		if (dst->e[j].cube.row_count > 0)
		{
			if (w != j)
				dst->e[w] = dst->e[j];
			w++;
		}
		else
			sift_scube_free(&dst->e[j].cube);
	}
	dst->n = w;
	return true;
}

static bool
old_member_owned(const SiftScopeMeta *old, const SiftScopeL1Node *nd, const SiftScopeDirty *d,
				 const SiftScopePairMap *pm, int64 key, int64 member, bool *certain)
{
	*certain = true;
	if (old->pair_ckpt_v2.len > 0 || old->member_keys.len > 0)
	{
		int64		local[16];
		int64	   *keys = local;
		uint32		n = sift_scope_member_keys(old, member, local, lengthof(local));
		bool		hit = false;

		if (n > lengthof(local))
		{
			keys = palloc(sizeof(int64) * n);
			(void) sift_scope_member_keys(old, member, keys, n);
		}
		hit = sift_i64_has(keys, n, key);
		if (keys != local)
			pfree(keys);
		return hit;
	}
	if ((old->hdr.flags & SIFT_SMETA_CLUSTERED_11) && old->ent_route.len > 0)
	{
		int64		homes[4];
		uint32		nh = 0;

		if (sift_scope_ent_route(old, member, homes, lengthof(homes), &nh) != SIFT_ROUTE_NONE && nh > 0)
			return homes[0] == key;
		return false;
	}
	if (d != NULL && sift_i64_has(d->members, d->nmembers, member))
	{
		if (old->hdr.flags & SIFT_SMETA_MULTISET)
		{
			*certain = false;
			return false;
		}
		if (!(nd->flags & SIFT_L1_HAS_BLOOM) && nd->bloom_len > 0)
			return sift_scope_node_has_member(old, nd, member);
		if (!sift_scope_node_has_member(old, nd, member))
			return false;
		*certain = false;
		return false;
	}
	return pm != NULL && sift_spm_owns_key(pm, member, key);
}

void
sift_scope_fold_row(SiftKeySubState *dst, const SiftScopeRows *rows, uint32 r, const SiftScopeDictMap *map,
			  const double (*bin_cut)[2], bool is_excl)
{
	SiftScopeCubeAcc *all;
	SiftScopeMonthTable *months;
	SiftScopeDayTable *days;

	if (is_excl)
	{
		sift_scope_sub_state_ensure_excl(dst);
		all = &dst->excl->all;
		months = &dst->excl->months;
		days = &dst->excl->days;
	}
	else
	{
		all = &dst->all;
		months = &dst->months;
		days = &dst->days;
	}
	sift_scube_add_row(all, rows, r, map, bin_cut);
	if (dst->has_time && rows->time != NULL && (rows->time_null == NULL || !rows->time_null[r]))
	{
		sift_smonth_add_rows(months, dst->shape, rows, &r, 1, map, bin_cut);
		sift_sday_add_rows(days, dst->l1_sh, rows, &r, 1, map, bin_cut);
	}
}

static bool
collect_granule_contrib(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, const SiftScopeL1Node *nd,
						const SiftScopeDirty *d, const SiftScopePairMap *pm, const SiftScopeGranSource *src,
						const SiftScopeGranRange *retired, uint32 nretired, SiftScopeGranRef ref, int64 key,
						SiftKeySubState *out, uint64 *sub_granules)
{
	const bool	is_ret = nretired > 0 && sift_gran_in_ranges(retired, nretired, ref.global_granule_idx);
	const bool	sliced = SIFT_SCOPE_REF_SLICED(ref.slice_id);
	bool		have_live = false;

	if (spec != NULL && spec->old_src != NULL)
		src = spec->old_src;

	sift_scope_sub_state_init(out, spec != NULL ? spec->shape : out->shape, old->hdr.time_leaf >= 0,
							  (old->hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
							  (old->hdr.flags & SIFT_SMETA_NULL_FILTERED) != 0);
	if (!out->dual_excl && sliced && sift_scope_slice_cube(old, ref.slice_id, &out->all))
	{
		if (!out->has_time || !out->all.has_time)
			return true;
		if (sift_scope_month_of(out->all.time_min) == sift_scope_month_of(out->all.time_max) &&
			sift_scope_day_of(out->all.time_min) == sift_scope_day_of(out->all.time_max))
		{
			sift_smonth_merge_cube(&out->months, out->shape, sift_scope_month_of(out->all.time_min), &out->all, NULL);
			sift_sday_merge_cube(&out->days, out->l1_sh, sift_scope_day_of(out->all.time_min), &out->all, NULL);
			return true;
		}
		have_live = true;
	}
	if (is_ret || src == NULL)
		return false;
	if (ref.slice_id == SIFT_SCOPE_PURE_GRANULE && !out->dual_excl && !out->null_filt &&
		(!out->has_time || src->rows == NULL) && src->cube != NULL)
	{
		MemoryContext caller_cx = CurrentMemoryContext;
		MemoryContext gran_cx = sift_mem_allocset_exact_create(caller_cx, "scope subtract granule");
		SiftScopeGranCube gc = {0};

		MemoryContextSwitchTo(gran_cx);
		src->cube(src->arg, ref.global_granule_idx, &gc);
		MemoryContextSwitchTo(caller_cx);
		if (sub_granules != NULL)
			(*sub_granules)++;
		if (gc.all != NULL)
			sift_scube_merge(&out->all, gc.all, gc.map);
		if (out->has_time && gc.days != NULL)
			sift_sday_merge(&out->days, out->l1_sh, gc.days, gc.map);
		if (out->has_time && gc.months != NULL)
			sift_smonth_merge(&out->months, out->shape, gc.months, gc.map);
		else if (out->has_time && gc.days != NULL)
			sift_smonth_from_days(&out->months, out->shape, gc.days);
		MemoryContextDelete(gran_cx);
		return true;
	}
	if (src->rows == NULL)
		return false;
	{
		MemoryContext caller_cx = CurrentMemoryContext;
		MemoryContext gran_cx = sift_mem_allocset_exact_create(caller_cx, "scope subtract granule");
		SiftScopeRows rows = {.want_filter = out->dual_excl || out->null_filt};
		const SiftScopeDictMap *map = NULL;
		const double (*bin_cut)[2] = spec != NULL ? spec->bin_cut : NULL;
		bool		pure = ref.slice_id == SIFT_SCOPE_PURE_GRANULE;
		bool		ok = true;

		MemoryContextSwitchTo(gran_cx);
		src->rows(src->arg, ref.global_granule_idx, &rows, &map);
		MemoryContextSwitchTo(caller_cx);
		if (sub_granules != NULL)
			(*sub_granules)++;
		for (uint32 r = 0; r < rows.n; r++)
		{
			const bool	excl = rows.excluded != NULL && rows.excluded[r];

			if (rows.member_null != NULL && rows.member_null[r])
				continue;
			if (!pure)
			{
				bool		certain = true;

				if (!old_member_owned(old, nd, d, pm, key, rows.member[r], &certain))
				{
					if (!certain)
					{
						ok = false;
						break;
					}
					continue;
				}
			}
			if (excl)
			{
				if (out->dual_excl && !out->null_filt)
					sift_scope_fold_row(out, &rows, r, map, bin_cut, true);
				continue;
			}
			if (!have_live)
				sift_scube_add_row(&out->all, &rows, r, map, bin_cut);
			if (out->has_time && rows.time != NULL && (rows.time_null == NULL || !rows.time_null[r]))
			{
				sift_smonth_add_rows(&out->months, out->shape, &rows, &r, 1, map, bin_cut);
				sift_sday_add_rows(&out->days, out->l1_sh, &rows, &r, 1, map, bin_cut);
			}
		}
		MemoryContextDelete(gran_cx);
		return ok;
	}
}

bool
sift_scope_load_l2_state(const SiftScopeMeta *old, const SiftScopeL2Root *r, uint32 ord, SiftKeySubState *l2)
{
	SiftScopeCubeAcc all;

	if (!sift_scope_key_cube(old, r, SIFT_SCOPE_NO_MONTH, &all))
		return false;
	if ((r->flags & SIFT_L2_PART_LOCAL) != 0)
	{
		SiftScopeCubeAcc *ka = NULL;
		SiftScopeMonthTable *km = NULL;
		SiftScopeDayTable *kd = NULL;
		SiftKeyExcl *ke = NULL;

		if (!sift_v3_load_cold(old, r, ord, NULL, 0, all.shape, &ka, &km, &kd, &ke) || ka == NULL)
		{
			sift_scube_free(&all);
			return false;
		}
		sift_scope_sub_state_init(l2, all.shape, old->hdr.time_leaf >= 0,
								  (old->hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
								  (old->hdr.flags & SIFT_SMETA_NULL_FILTERED) != 0);
		sift_scube_free(&all);
		sift_scube_merge(&l2->all, ka, NULL);
		sift_scube_free(ka);
		pfree(ka);
		if (km != NULL)
		{
			sift_smonth_merge(&l2->months, l2->shape, km, NULL);
			sift_smonth_free(km);
			pfree(km);
		}
		if (kd != NULL)
		{
			sift_sday_merge(&l2->days, l2->shape, kd, NULL);
			sift_sday_free(kd);
			pfree(kd);
		}
		l2->excl = ke;
		return true;
	}
	sift_scope_sub_state_init(l2, all.shape, old->hdr.time_leaf >= 0,
							  (old->hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
							  (old->hdr.flags & SIFT_SMETA_NULL_FILTERED) != 0);
	sift_scube_free(&l2->all);
	l2->all = all;
	if (l2->has_time && r->nmonths > 0)
	{
		const uint64 cbase = (r->flags & (SIFT_L2_REL_OFF | SIFT_L2_CELL_REL)) != 0 ? sift_scope_l2_base(r) : 0;
		SiftScopeMonthCell *cells = palloc(sizeof(*cells) * r->nmonths);
		bool		ok = true;

		sift_scope_bytes_read(&old->l2, sift_scope_l2_month_dir_off(r), (uint64) r->nmonths * sizeof(*cells), cells);
		for (uint32 j = 0; j < r->nmonths && ok; j++)
		{
			SiftScopeCubeAcc mc;

			ok = sift_scope_bytes_fit(&old->l2, cbase + cells[j].cube_off, cells[j].cube_len) &&
				sift_scube_read_ext(old, &old->l2, cbase + cells[j].cube_off, cells[j].cube_len, SIFT_SCOPE_NEED_ALL, &mc);
			if (ok)
			{
				sift_smonth_merge_cube(&l2->months, l2->shape, cells[j].month_id, &mc, NULL);
				sift_scube_free(&mc);
			}
		}
		pfree(cells);
		if (!ok)
			return false;
	}
	if (l2->has_time && old->dayblocks.len > 0)
		sift_scope_dayblocks_unpack_key(old, ord, &l2->days);
	if (l2->dual_excl && old->excl.len > 0)
		sift_scope_excl_merge_key(old, ord, l2->shape, &l2->excl);
	return true;
}

bool
sift_scope_sub_gran_into(SiftKeySubState *l2, const SiftKeySubState *g,
						 SiftScopeSubLoss *loss_all, bool *time_all,
						 SiftScopeSubLoss *loss_mo, bool *time_mo,
						 SiftScopeSubLoss *loss_day, bool *time_day,
						 SiftScopeSubLoss *loss_ex, bool *time_ex, bool sub_days)
{
	if (l2->all.row_count < g->all.row_count) return false;
	(void) sub_cube_proj(&l2->all, &g->all, loss_all, false);
	if (loss_all->time_lost) *time_all = true;
	if (l2->has_time)
	{
		if (!sub_month_table(&l2->months, &g->months, loss_mo, time_mo, false)) return false;
		if (sub_days && !sub_day_table(&l2->days, &g->days, loss_day, time_day, false)) return false;
	}
	if (l2->dual_excl && g->excl != NULL && g->excl->all.row_count > 0)
	{
		if (l2->excl == NULL || l2->excl->all.row_count < g->excl->all.row_count) return false;
		(void) sub_cube_proj(&l2->excl->all, &g->excl->all, loss_ex, false);
		if (loss_ex->time_lost) *time_ex = true;
		if (l2->has_time)
		{
			if (!sub_month_table(&l2->excl->months, &g->excl->months, loss_ex, time_ex, false)) return false;
			if (sub_days && !sub_day_table(&l2->excl->days, &g->excl->days, loss_ex, time_ex, false)) return false;
		}
	}
	return true;
}

static inline bool
subtract_gran_into_l2(SiftKeySubState *l2, const SiftKeySubState *g,
					  SiftScopeSubLoss *la, bool *ta, SiftScopeSubLoss *lm, bool *tm,
					  SiftScopeSubLoss *ld, bool *td, SiftScopeSubLoss *le, bool *te)
{
	return sift_scope_sub_gran_into(l2, g, la, ta, lm, tm, ld, td, le, te, true);
}

static void
merge_leaf_bounds(SiftScopeCubeAcc *dst, const SiftScopeLeafAgg *src, uint64 src_rows,
				  const SiftScopeSubLoss *loss, uint32 *seen)
{
	for (uint32 m = 0; m < dst->shape.nmeas; m++)
	{
		if ((loss->float_leaves >> m) & 1)
			sift_scube_leaf_add_f(&dst->leaf[m], src[m].sum_f);
		if (((loss->leaves >> m) & 1) && src_rows > src[m].nnull)
		{
			sift_ext_merge(&dst->shape, m, (*seen >> m) & 1, true,
						   &dst->leaf[m].min, &dst->leaf[m].max, &dst->leaf[m].min_cnt, &dst->leaf[m].max_cnt,
						   src[m].min, src[m].max, src[m].min_cnt, src[m].max_cnt);
			*seen |= UINT32_C(1) << m;
		}
	}
}

static void
recompute_time_bounds(SiftScopeCubeAcc *all, const SiftScopeDayTable *days, const SiftScopeMonthTable *months)
{
	all->has_time = false;
	all->time_min = all->time_max = 0;
	all->time_nn = all->time_min_cnt = all->time_max_cnt = 0;
	if (days->n > 0)
	{
		for (uint32 j = 0; j < days->n; j++)
			sift_time_merge(&all->has_time, &all->time_min, &all->time_max, &all->time_nn, &all->time_min_cnt, &all->time_max_cnt,
							days->e[j].has_time, days->e[j].time_min, days->e[j].time_max,
							days->e[j].time_nn, days->e[j].time_min_cnt, days->e[j].time_max_cnt);
	}
	else
	{
		for (uint32 j = 0; j < months->n; j++)
			sift_time_merge(&all->has_time, &all->time_min, &all->time_max, &all->time_nn, &all->time_min_cnt, &all->time_max_cnt,
							months->e[j].cube.has_time, months->e[j].cube.time_min, months->e[j].cube.time_max,
							months->e[j].cube.time_nn, months->e[j].cube.time_min_cnt, months->e[j].cube.time_max_cnt);
	}
}

static void
repair_node_from_days(SiftScopeCubeAcc *all, SiftScopeMonthTable *months, const SiftScopeDayTable *days,
					  SiftScopeSubLoss *loss_all, SiftScopeSubLoss *loss_mo)
{
	bool		unrepaired_mo = false;

	if ((loss_mo->leaves | loss_mo->float_leaves) != 0)
	{
		for (uint32 i = 0; i < months->n; i++)
		{
			SiftScopeCubeAcc *mc = &months->e[i].cube;
			uint64		matched_rows = 0;
			SiftScopeCubeAcc rep;
			uint32		seen = 0;

			sift_scube_init(&rep, mc->shape);

			for (uint32 j = 0; j < days->n; j++)
			{
				const SiftScopeDayEntry *de = &days->e[j];

				if (sift_scope_month_of(sift_scope_day_start(de->day_id)) != months->e[i].month_id)
					continue;
				matched_rows += de->row_count;
				merge_leaf_bounds(&rep, days->meas + (Size) de->slot * days->shape.nmeas,
								  de->row_count, loss_mo, &seen);
				sift_time_merge(&rep.has_time, &rep.time_min, &rep.time_max, &rep.time_nn, &rep.time_min_cnt, &rep.time_max_cnt,
								de->has_time, de->time_min, de->time_max, de->time_nn, de->time_min_cnt, de->time_max_cnt);
			}
			if (matched_rows == mc->row_count)
			{
				for (uint32 m = 0; m < mc->shape.nmeas; m++)
				{
					if ((loss_mo->float_leaves >> m) & 1)
					{
						mc->leaf[m].sum_f = rep.leaf[m].sum_f;
						mc->leaf[m].zflags |= rep.leaf[m].zflags & SIFT_SLA_SKIP;
					}
					if ((seen >> m) & 1)
					{
						mc->leaf[m].min = rep.leaf[m].min;
						mc->leaf[m].max = rep.leaf[m].max;
						mc->leaf[m].min_cnt = rep.leaf[m].min_cnt;
						mc->leaf[m].max_cnt = rep.leaf[m].max_cnt;
					}
				}
				mc->has_time = rep.has_time;
				mc->time_min = rep.time_min;
				mc->time_max = rep.time_max;
				mc->time_nn = rep.time_nn;
				mc->time_min_cnt = rep.time_min_cnt;
				mc->time_max_cnt = rep.time_max_cnt;
			}
			else
				unrepaired_mo = true;
			sift_scube_free(&rep);
		}
		if (!unrepaired_mo)
		{
			loss_mo->leaves = 0;
			loss_mo->float_leaves = 0;
		}
	}
	if ((loss_all->leaves | loss_all->float_leaves) != 0)
	{
		uint32		seen = 0;

		for (uint32 m = 0; m < all->shape.nmeas; m++)
			if ((loss_all->float_leaves >> m) & 1)
				all->leaf[m].sum_f = 0.0;
		if (months->n > 0)
		{
			for (uint32 j = 0; j < months->n; j++)
				merge_leaf_bounds(all, months->e[j].cube.leaf, months->e[j].cube.row_count, loss_all, &seen);
		}
		else
		{
			for (uint32 j = 0; j < days->n; j++)
				merge_leaf_bounds(all, days->meas + (Size) days->e[j].slot * days->shape.nmeas,
								  days->e[j].row_count, loss_all, &seen);
		}
		loss_all->leaves &= ~seen;
		loss_all->float_leaves = 0;
	}
}

bool
sift_scope_patch_node(const SiftScopeMeta *old, const SiftScopeL1Node *nd, uint64 dirty_mask,
				   const SiftKeySubState *grans, uint32 ngrans, const SiftKeySubState *adds, SiftScopeShape l1_sh,
				   bool has_time, bool dual_excl, SiftKeyNodeRec *out, bool *time_widened)
{
	SiftScopeGranRef old_refs[SIFT_SCOPE_L1_CAP], clean_refs[SIFT_SCOPE_L1_CAP];
	uint32		nclean = 0;
	SiftScopeCubeAcc nd_all;
	SiftScopeMonthTable nd_mo;
	SiftScopeDayTable nd_day;
	SiftKeySubState nd_ex;
	SiftScopeSubLoss loss_all = {0}, loss_mo = {0}, loss_day = {0}, loss_ex = {0}, loss_ex_mo = {0}, loss_ex_day = {0};
	bool		day_widened = false;
	bool		all_pure = true;
	const uint32 old_base = (nd->flags & SIFT_L1_REL_OFF) != 0 ? 0 : nd->ref_off;
	const uint64 blk_off = sift_scope_l1_base(old, nd);
	const uint32 blen = (uint32) (sift_block_end(nd) - old_base);
	char	   *owned = NULL;
	const char *blk = sift_scope_bytes_view(&old->l1, blk_off, blen, &owned);
	const int64 *members = NULL;
	uint32		nmembers = 0;
	const char *raw_bloom = NULL;
	uint32		raw_bloom_len = 0;
	StringInfoData new_blk;
	SiftScopeL1Node d = {0};

	*time_widened = false;
	sift_scope_sub_state_init(&nd_ex, l1_sh, has_time, dual_excl, false);
	if (!sift_scope_load_l1_node_state(old, nd, l1_sh, dual_excl, &nd_all, &nd_mo, &nd_day, &nd_ex))
	{
		if (owned != NULL)
			pfree(owned);
		sift_scope_sub_state_free(&nd_ex);
		return false;
	}
	sift_scope_node_refs(old, nd, old_refs);
	for (uint32 q = 0; q < nd->nrefs; q++)
		if (!(dirty_mask & (UINT64_C(1) << q)))
		{
			clean_refs[nclean++] = old_refs[q];
			if (old_refs[q].slice_id != SIFT_SCOPE_PURE_GRANULE)
				all_pure = false;
		}
	if (adds != NULL)
		add_leaves(&nd_all, has_time ? &nd_mo : NULL, has_time ? &nd_day : NULL, l1_sh, adds, ngrans);
	for (uint32 g = 0; g < ngrans; g++)
	{
		if (nd_all.row_count < grans[g].all.row_count)
		{
			nclean = 0;
			break;
		}
		(void) sub_cube_proj(&nd_all, &grans[g].all, &loss_all, true);
		if (has_time)
		{
			bool		dummy = false;

			if (!sub_month_table(&nd_mo, &grans[g].months, &loss_mo, &dummy, true) ||
				!sub_day_table(&nd_day, &grans[g].days, &loss_day, &day_widened, true))
			{
				nclean = 0;
				break;
			}
		}
		if (dual_excl && grans[g].excl != NULL && grans[g].excl->all.row_count > 0)
		{
			bool		dummy = false;

			if (nd_ex.excl == NULL || nd_ex.excl->all.row_count < grans[g].excl->all.row_count)
			{
				nclean = 0;
				break;
			}
			(void) sub_cube_proj(&nd_ex.excl->all, &grans[g].excl->all, &loss_ex, true);
			if (has_time && (!sub_month_table(&nd_ex.excl->months, &grans[g].excl->months, &loss_ex_mo, &dummy, true) ||
							 !sub_day_table(&nd_ex.excl->days, &grans[g].excl->days, &loss_ex_day, &day_widened, true)))
			{
				nclean = 0;
				break;
			}
		}
	}
	if (nclean > 0 && has_time && (loss_day.leaves | loss_day.float_leaves) == 0)
		repair_node_from_days(&nd_all, &nd_mo, &nd_day, &loss_all, &loss_mo);
	if (nclean > 0 && has_time && nd_ex.excl != NULL && (loss_ex_day.leaves | loss_ex_day.float_leaves) == 0)
		repair_node_from_days(&nd_ex.excl->all, &nd_ex.excl->months, &nd_ex.excl->days, &loss_ex, &loss_ex_mo);
	if (nclean == 0 || (loss_all.leaves | loss_all.float_leaves | loss_mo.leaves | loss_mo.float_leaves |
						loss_day.leaves | loss_day.float_leaves | loss_ex.leaves | loss_ex.float_leaves |
						loss_ex_mo.leaves | loss_ex_mo.float_leaves | loss_ex_day.leaves | loss_ex_day.float_leaves) != 0)
	{
		if (owned != NULL)
			pfree(owned);
		sift_scube_free(&nd_all);
		sift_smonth_free(&nd_mo);
		sift_sday_free(&nd_day);
		sift_scope_sub_state_free(&nd_ex);
		return false;
	}
	if (has_time)
	{
		recompute_time_bounds(&nd_all, &nd_day, &nd_mo);
		if (dual_excl && nd_ex.excl != NULL)
			recompute_time_bounds(&nd_ex.excl->all, &nd_ex.excl->days, &nd_ex.excl->months);
	}
	if (nd->bloom_len > 0)
	{
		if (nd->flags & SIFT_L1_HAS_BLOOM)
		{
			raw_bloom = blk + (nd->bloom_off - old_base);
			raw_bloom_len = nd->bloom_len;
		}
		else
		{
			members = (const int64 *) (blk + (nd->bloom_off - old_base));
			nmembers = nd->bloom_len / (uint32) sizeof(int64);
		}
	}
	d.flags = all_pure ? SIFT_L1_ALL_PURE : SIFT_L1_HAS_IMPURE;
	d.member_lo = nd->member_lo;
	d.member_hi = nd->member_hi;
	initStringInfo(&new_blk);
	sift_l1_encode_full(&new_blk, &d, clean_refs, nclean, members, nmembers, raw_bloom, raw_bloom_len,
						&nd_all, &nd_mo, &nd_day,
						nd_ex.excl != NULL && nd_ex.excl->all.row_count > 0 ? &nd_ex.excl->all : NULL,
						nd_ex.excl != NULL ? &nd_ex.excl->months : NULL,
						nd_ex.excl != NULL ? &nd_ex.excl->days : NULL);
	if (members == NULL)
		d.member_count = nd->member_count;
	out->node = d;
	out->block = new_blk.data;
	out->block_len = new_blk.len;
	*time_widened = day_widened;
	if (owned != NULL)
		pfree(owned);
	sift_scube_free(&nd_all);
	sift_smonth_free(&nd_mo);
	sift_sday_free(&nd_day);
	sift_scope_sub_state_free(&nd_ex);
	return true;
}

static bool
repair_l2_from_slices(const SiftScopeMeta *old, const SiftKeyPlan *p, SiftKeySubState *l2,
					  const SiftScopeSubLoss *loss_all, const SiftScopeSubLoss *loss_mo)
{
	const bool	need_all = (loss_all->groups | loss_all->float_groups | loss_all->dsets) != 0;
	const bool	need_mo = (loss_mo->groups | loss_mo->float_groups | loss_mo->dsets) != 0;
	SiftScopeCubeAcc repair;
	SiftScopeMonthTable r_mo;
	uint32		seen = 0;
	bool		exact = true;

	if (!need_all && !need_mo)
		return true;
	if (l2->has_time || l2->dual_excl)
		return false;
	sift_scube_init(&repair, l2->shape);
	sift_smonth_init(&r_mo);
	for (uint32 i = 0; i < p->old->l1_count && exact; i++)
	{
		const SiftScopeL1Node *node;
		SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
		const uint64 mask = p->dirty_refs != NULL ? p->dirty_refs[i] : 0;

		if (p->dirty_node[i])
			continue;
		node = sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0});
		sift_scope_node_refs(old, node, refs);
		for (uint32 j = 0; j < node->nrefs && exact; j++)
		{
			SiftScopeCubeAcc cube;

			if (mask & (UINT64_C(1) << j))
				continue;
			exact = SIFT_SCOPE_REF_SLICED(refs[j].slice_id) && sift_scope_slice_cube(old, refs[j].slice_id, &cube);
			if (exact)
			{
				sift_scope_fold_repair(&repair, &cube, &l2->all, loss_all, &seen);
				sift_scube_free(&cube);
			}
		}
	}
	if (exact)
		sift_scope_apply_repair(&l2->all, &repair, loss_all, seen);
	sift_scube_free(&repair);
	sift_smonth_free(&r_mo);
	return exact;
}

bool
sift_scope_subtract_key(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec,
						const SiftScopePairMap *pm, const SiftScopeDirty *dirty,
						const SiftScopeGranSource *src, const SiftScopeGranRange *retired, uint32 nretired,
						SiftKeyPlan *p, uint64 *sub_granules)
{
	SiftKeySubState l2;
	const uint32 ord = p->old_ord != UINT32_MAX ? p->old_ord : sift_scope_root_ordinal(old, p->old);
	SiftScopeSubLoss loss_all = {0}, loss_mo = {0}, loss_day = {0}, loss_ex = {0};
	bool		time_all = false, time_mo = false, time_day = false, time_ex = false;
	bool		exact;
	SiftKeyNodeRec *patched = NULL;
	bool	   *widened = NULL;
	bool		any_patched = false;
	struct SiftPartSubCtx *psub;
	const SiftDsetGone by_dirty = sift_dset_gone_dirty(dirty);
	const SiftDsetGone *gone = nretired == 0 && dirty != NULL ? &by_dirty : NULL;

	if (ord == UINT32_MAX || !sift_scope_load_l2_state(old, p->old, ord, &l2))
		return false;
	psub = sift_psub_begin(old, p, ord, &l2);
	exact = true;
	if (p->dirty_refs != NULL)
	{
		patched = palloc0(sizeof(SiftKeyNodeRec) * p->old->l1_count);
		widened = palloc0(sizeof(bool) * p->old->l1_count);
	}
	for (uint32 i = 0; i < p->old->l1_count && exact; i++)
	{
		const SiftScopeL1Node *node = sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0});
		SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
		const uint64 mask = p->dirty_refs != NULL ? p->dirty_refs[i] : 0;
		const bool	all_dirty = p->dirty_node[i];
		SiftKeySubState grans[SIFT_SCOPE_L1_CAP];
		uint32		ng = 0;

		if (!all_dirty && mask == 0)
			continue;
		if (all_dirty && sift_scope_shape_equal(&l2.shape, &l2.l1_sh))
		{
			SiftKeySubState node_st;

			sift_scope_sub_state_init(&node_st, l2.l1_sh, l2.has_time, l2.dual_excl, l2.null_filt);
			if (!sift_scope_load_l1_node_state(old, node, l2.l1_sh, l2.dual_excl,
											   &node_st.all, &node_st.months, &node_st.days, &node_st) ||
				!subtract_gran_into_l2(&l2, &node_st, &loss_all, &time_all,
									   &loss_mo, &time_mo, &loss_day, &time_day, &loss_ex, &time_ex))
				exact = false;
			sift_scope_sub_state_free(&node_st);
			continue;
		}
		sift_scope_node_refs(old, node, refs);
		for (uint32 q = 0; q < node->nrefs && exact; q++)
		{
			if (!all_dirty && !(mask & (UINT64_C(1) << q)))
				continue;
			grans[ng].shape = l2.shape;
			if (!collect_granule_contrib(old, spec, node, dirty, pm, src, retired, nretired,
										 refs[q], p->key, &grans[ng], sub_granules))
			{
				sift_scope_sub_state_free(&grans[ng]);
				exact = false;
				break;
			}
			ng++;
		}
		if (exact && !all_dirty)
		{
			if (sift_scope_patch_node(old, node, mask, grans, ng, NULL, l2.l1_sh, l2.has_time, l2.dual_excl,
								   &patched[i], &widened[i]))
				any_patched = true;
			else if (p->old->l1_count == 1)
				exact = false;
			else
			{
				for (uint32 q = 0; q < node->nrefs && exact; q++)
				{
					if (mask & (UINT64_C(1) << q))
						continue;
					grans[ng].shape = l2.shape;
					if (!collect_granule_contrib(old, spec, node, dirty, pm, src, retired, nretired,
												 refs[q], p->key, &grans[ng], sub_granules))
					{
						sift_scope_sub_state_free(&grans[ng]);
						exact = false;
						break;
					}
					ng++;
				}
				if (exact)
				{
					p->dirty_node[i] = true;
					p->dirty_refs[i] = 0;
				}
			}
		}
		if (exact && psub != NULL && ng > 0 &&
			!sift_psub_sub_many(psub, sift_scope_node_part_id(old, node), grans, ng))
			exact = false;
		for (uint32 g = 0; g < ng; g++)
		{
			if (exact && !subtract_gran_into_l2(&l2, &grans[g], &loss_all, &time_all,
												 &loss_mo, &time_mo, &loss_day, &time_day, &loss_ex, &time_ex))
				exact = false;
			sift_scope_sub_state_free(&grans[g]);
		}
	}
	if (exact && time_all && widened != NULL)
	{
		for (uint32 i = 0; i < p->old->l1_count && exact; i++)
		{
			const SiftScopeL1Node *node;
			SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
			uint64		mask;

			if (!widened[i] || patched[i].block == NULL)
				continue;
			/* Re-scan node i's kept granules if its widened day bound might hold L2's global time_min/time_max */
			node = sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0});
			mask = p->dirty_refs[i];
			pfree((void *) patched[i].block);
			patched[i] = (SiftKeyNodeRec) {0};
			sift_scope_node_refs(old, node, refs);
			{
				const uint64 node_pid = psub != NULL ? sift_scope_node_part_id(old, node) : 0;

				for (uint32 q = 0; q < node->nrefs && exact; q++)
				{
					SiftKeySubState g;

					if (mask & (UINT64_C(1) << q))
						continue;
					g.shape = l2.shape;
					if (!collect_granule_contrib(old, spec, node, dirty, pm, src, retired, nretired,
												 refs[q], p->key, &g, sub_granules) ||
						!subtract_gran_into_l2(&l2, &g, &loss_all, &time_all, &loss_mo, &time_mo,
											   &loss_day, &time_day, &loss_ex, &time_ex) ||
						!sift_psub_sub(psub, node_pid, &g))
						exact = false;
					sift_scope_sub_state_free(&g);
				}
			}
			if (exact)
			{
				p->dirty_node[i] = true;
				p->dirty_refs[i] = 0;
			}
		}
	}
	if (exact && gone != NULL)
		sift_scope_sub_dsets_exact(&l2, gone, 0, &loss_all, &loss_mo, &loss_ex);
	if (exact)
		exact = repair_l2_from_slices(old, p, &l2, &loss_all, &loss_mo);
	if (exact)
		exact = sift_scope_repair_l2_from_l1(old, p, any_patched ? patched : NULL, &l2,
											 &loss_all, time_all, &loss_mo, time_mo,
											 &loss_day, time_day, &loss_ex, time_ex);
	if (exact)
		exact = sift_psub_finish(psub, gone, &l2, p);
	sift_psub_free(psub);
	if (exact)
	{
		sift_scope_keep_l2(p, &l2);
		if (any_patched) p->patched_nodes = patched;
		else if (patched != NULL) pfree(patched);
	}
	else
	{
		sift_scope_sub_state_free(&l2);
		if (patched != NULL)
		{
			for (uint32 i = 0; i < p->old->l1_count; i++)
				if (patched[i].block != NULL) pfree((void *) patched[i].block);
			pfree(patched);
		}
	}
	if (widened != NULL) pfree(widened);
	return exact;
}
