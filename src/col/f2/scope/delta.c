/*
 * col/f2/scope/delta.c - the cube of a scope key from a summary that the pairs have moved under (f2_scope.h): the members the journal says changed for the key are told added, removed or
 * unchanged against the summary (col/f2/cube/overlay.c), their rows read from the entity parts under the pairs as they are now, and the rows the summary does not hold (slabs, parts it does
 * not name) that the key owns now are added from the entity side of the summary (f2_scope_over.c). The rows of the named parts that the snapshot does not see are out of every read of them.
 */
#include "postgres.h"

#include "col/f2/scope/int.h"
#include "core/cmp.h"

SiftScopeServeMode
sift_f2_scope_mode(const SiftF2Scope *sc)
{
	SiftF2ScopeParts *p = sc->entity.arg;
	bool		dirty = sc->nchanged > 0 || p->added != NULL || p->any_dirty;
	return dirty ? SIFT_SERVE_DELTA_CUBE : SIFT_SERVE_CLEAN_CUBE;
}

/* The cube of the key under the pairs as they are now: the summary's with the rows the snapshot does not see out and those it lacks in */
static bool
key_cube_compute(SiftF2Scope *sc, const SiftScopeL2Root *r, int64 key, const SiftScopeQueryNeeds *q, const SiftScopeEdit *ed, SiftScopeCubeAcc *out, bool *exact)
{
	const SiftScopeShape shape = ((const SiftF2ScopeParts *) sc->entity.arg)->sc->shape;
	SiftScopeCubeAcc added;
	bool		has = sift_scope_overlay_key_cube(&sc->meta, r, shape, q, &sc->entity, ed, out, exact);

	if (!*exact)
	{
		if (has)
			sift_scube_free(out);
		return false;
	}
	if (!has)
		sift_scube_init(out, shape);
	if (sc->entity.added_cube != NULL && sc->entity.added_cube(sc->entity.arg, key, sift_scope_span_month(q->month), &added))
	{
		sift_scube_merge(out, &added, NULL);
		sift_scube_free(&added);
	}
	if (out->row_count > 0)
		return true;
	sift_scube_free(out);
	return false;
}

static int
edit_key_cmp(const void *a, const void *b)
{
	const SiftScopeDirty *ed = b;

	return sift_cmp_i64(a, &ed->key);
}

bool
sift_f2_scope_key_cube(SiftF2Scope *sc, int64 key, const SiftScopeQueryNeeds *q, SiftScopeCubeAcc *out, bool *exact)
{
	const SiftF2ScopeParts *p = sc->entity.arg;
	const SiftScopeL2Root *r = sift_scope_l2_find(&sc->meta, key, &(SiftScopeL2Root) {0});
	SiftScopeQueryNeeds qq = *q;
	const int64 *changed = sc->changed;
	uint32		nchanged = sc->nchanged;
	SiftScopeEdit ed;
	bool		has;

	if (p->key_edits != NULL)
	{
		const SiftScopeDirty *patch = bsearch(&key, p->key_edits, p->nkey_edits, sizeof(*p->key_edits), edit_key_cmp);

		changed = patch == NULL ? NULL : patch->members;
		nchanged = patch == NULL ? 0 : patch->nmembers;
	}

	qq.unfiltered_excl = p->meta_dual_excl && !p->meta_excl_covered;

	*exact = true;
	if (nchanged == 0)
	{
		SiftF2ScopeParts *mp = sc->entity.arg;
		SiftScopeDeltaStats stats = {0};
		bool		have = false;

		if (r == NULL)
			return sc->entity.added_cube != NULL && sc->entity.added_cube(sc->entity.arg, key, sift_scope_span_month(qq.month), out);
		if (!sift_f2s_live_cube_lookup(mp, key, qq.month, qq.unfiltered_excl, qq.distinct, out, &have))
		{
			have = sift_scope_object_cube_live(&sc->meta, r, &qq, &sc->entity, out, &stats);
			*exact = !stats.aborted;
			if (!*exact)
				return false;
			if (stats.node_descents > 0 || stats.granule_scans > 0 || stats.surgical > 0)
				sift_f2s_live_cube_store(mp, key, qq.month, qq.unfiltered_excl, qq.distinct, have ? out : NULL);
		}
		if (sc->entity.added_cube != NULL)
		{
			SiftScopeCubeAcc added;

			if (sc->entity.added_cube(sc->entity.arg, key, sift_scope_span_month(qq.month), &added))
			{
				if (have)
				{
					sift_scube_merge(out, &added, NULL);
					sift_scube_free(&added);
				}
				else
				{
					*out = added;
					have = true;
				}
			}
		}
		return have;
	}
	sift_scope_overlay_classify(&sc->meta, r, key, &sc->entity, changed, NULL, nchanged, &ed);
	has = key_cube_compute(sc, r, key, &qq, &ed, out, exact);
	sift_scope_edit_free(&ed);
	return has;
}

/* The rows of the key in [lo, hi), read from the rows of the key */
static bool
slice_cube(SiftF2Scope *sc, int64 key, const SiftScopeQueryNeeds *q, int64 lo, int64 hi, SiftScopeCubeAcc *out)
{
	sift_scube_init(out, ((const SiftF2ScopeParts *) sc->entity.arg)->sc->shape);
	(void) sift_scope_overlay_slice(&sc->meta, sift_scope_l2_find(&sc->meta, key, &(SiftScopeL2Root) {0}), key, q, &sc->entity, sc->changed, sc->nchanged, (SiftScopeSpan) {.lo = lo,.hi = hi}, out);
	if (out->row_count > 0)
		return true;
	sift_scube_free(out);
	return false;
}

/* The window is a part of its month and the rest of the month is a small part of it: the month's cube less the rest. Not when what is left may be wrong for the query (*served false), nor in
 * the month of +infinity, whose rest past the window holds +infinity, which no range [lo, hi) names */
static bool
month_less_rest(SiftF2Scope *sc, int64 key, SiftScopeQueryNeeds q, int64 lo, int64 hi, SiftScopeCubeAcc *out, bool *served)
{
	const int32 month = sift_scope_month_of(lo);
	const int64 rest[2][2] = {{sift_scope_month_first(month), lo}, {hi, sift_scope_month_end(month)}};
	bool		exact;
	bool		has;

	q.month = month;
	has = sift_f2_scope_key_cube(sc, key, &q, out, &exact);
	*served = exact;
	for (int i = 0; has && i < 2; i++)
	{
		SiftScopeCubeAcc c;

		if (rest[i][0] >= rest[i][1] || !slice_cube(sc, key, &q, rest[i][0], rest[i][1], &c))
			continue;
		*served = sift_scope_cube_take_out(out, &c, &q);
		sift_scube_free(&c);
		if (!*served)
		{
			sift_scube_free(out);
			return false;
		}
	}
	if (has && out->row_count == 0)
	{
		sift_scube_free(out);
		has = false;
	}
	return has;
}

/* Taking the rest out of the month cannot serve a MIN or MAX the rest may hold, nor a float sum it cancels: the window is sliced at once */
static bool
rest_subtracts(const SiftF2Scope *sc, const SiftScopeQueryNeeds *q)
{
	const SiftScopeShape *shape = &((const SiftF2ScopeParts *) sc->entity.arg)->sc->shape;
	const SiftMeasMask meas = q->has_need ? sift_mm_or(q->need.meas_mask, q->need.map_mask) : SIFT_MM_ALL;

	return !q->minmax && !q->distinct && !sift_mm_any(sift_mm_and(shape->float_meas, meas));
}

bool
sift_f2_scope_window_cube(SiftF2Scope *sc, int64 key, const SiftScopeQueryNeeds *q, int64 lo, int64 hi, SiftScopeCubeAcc *out)
{
	const int32 month = sift_scope_month_of(lo);
	const int64 end = sift_scope_month_end(month);
	const int64 rest = end - sift_scope_month_first(month) - (hi - lo);
	bool		served = false;
	bool		has = false;

	sift_scope_xs.range_why = NULL;
	if (sift_f2_scope_flat_need(q))
		has = sift_f2_scope_range_cube(sc, key, q, true, true, false, lo, hi, out, &served);
	if (!served && end < PG_INT64_MAX && rest * SIFT_SCOPE_REST_RATIO <= hi - lo && rest_subtracts(sc, q))
		has = month_less_rest(sc, key, *q, lo, hi, out, &served);
	if (!served)
	{
		SIFT_XS_ADD(slice_fallbacks, 1);
		SIFT_XS_WHY(slice_why, !sift_f2_scope_flat_need(q) ? "dims" : sift_scope_xs.range_why != NULL ? sift_scope_xs.range_why :
					!rest_subtracts(sc, q) ? "minmax_distinct_or_float" : "rest_of_month_too_large");
	}
	return served ? has : slice_cube(sc, key, q, lo, hi, out);
}

static void
fold_into(SiftScopeCubeAcc *dst, bool *have, SiftScopeCubeAcc *src)
{
	sift_scube_flatten_leaves(src);
	if (!*have)
	{
		*dst = *src;
		*have = true;
	}
	else
	{
		sift_scube_merge(dst, src, NULL);
		sift_scube_free(src);
	}
}

#define RANGE_SAFE_MIN INT64CONST(-200000000000000000)
#define RANGE_SAFE_MAX INT64CONST(9000000000000000000)

/* The bounds [*lo, *hi) of a range of a key, an open end taken from the times the key holds widened to whole months or days: false, with *served, when no range is left to read */
static bool
range_bounds(SiftF2Scope *sc, int64 key, SiftScopeQueryNeeds qq, bool has_lo, bool hi_max, bool months, int64 *lo, int64 *hi, bool *served)
{
	if (!has_lo || hi_max)
	{
		SiftScopeCubeAcc all;
		SiftScopeQueryNeeds aq = {.month = SIFT_SCOPE_NO_MONTH,.has_need = qq.has_need,.need = qq.need,.unfiltered_excl = qq.unfiltered_excl};
		bool		exact = true;
		bool		has_all = sift_f2_scope_key_cube(sc, key, &aq, &all, &exact);

		if (!has_all || !all.has_time)
		{
			if (has_all)
				sift_scube_free(&all);
			*served = exact;
			return false;
		}
		if (!has_lo)
			*lo = all.time_min < RANGE_SAFE_MIN ? all.time_min
				: months ? sift_scope_month_first(sift_scope_month_of(all.time_min)) : sift_scope_day_start(sift_scope_day_of(all.time_min));
		if (hi_max)
			*hi = all.time_max > RANGE_SAFE_MAX ? PG_INT64_MAX
				: months ? sift_scope_month_end(sift_scope_month_of(all.time_max)) : sift_scope_day_end(sift_scope_day_of(all.time_max));
		sift_scube_free(&all);
	}
	if (*lo < RANGE_SAFE_MIN || *hi > RANGE_SAFE_MAX)
	{
		*served = false;
		return false;
	}
	if (*lo >= *hi)
	{
		*served = true;
		return false;
	}
	return true;
}

/* Serve ranged queries with dim_mask != 0: full interior months from summary cubes, slicing granules only for boundary days */
static bool
range_cube_dims(SiftF2Scope *sc, int64 key, SiftScopeQueryNeeds qq,
				bool has_lo, bool hi_max, int64 lo, int64 hi, SiftScopeCubeAcc *out, bool *served)
{
	const SiftScopeMeta *m = &sc->meta;
	SiftScopeL2Root scratch;
	const SiftScopeL2Root *r = sift_scope_l2_find(m, key, &scratch);
	int64		c_lo = lo,
				c_hi = hi;
	int32		m_lo,
				m_hi;
	int32	   *months = NULL;
	uint32		nm = 0;
	bool		have = false;
	bool		exact = true;

	if (!range_bounds(sc, key, qq, has_lo, hi_max, true, &c_lo, &c_hi, served))
		return false;
	m_lo = sift_scope_month_of(c_lo);
	m_hi = sift_scope_month_of(c_hi - 1);
	if (sc->nchanged == 0)
		nm = sift_scope_months_live(m, r != NULL ? r : &(SiftScopeL2Root) {.scope_key = key}, &sc->entity, &months);
	else if ((int64) m_hi - m_lo >= 600)
	{
		*served = false;
		return false;
	}
	else
		nm = (uint32) (m_hi - m_lo + 1);
	for (uint32 i = 0; i < nm; i++)
	{
		const int32 mo = months != NULL ? months[i] : m_lo + (int32) i;
		const int64 ms = sift_scope_month_first(mo);
		const int64 me = sift_scope_month_end(mo);
		SiftScopeCubeAcc c;
		bool		has;

		if (mo < m_lo || mo > m_hi)
			continue;
		if (c_lo <= ms && me <= c_hi)
		{
			SiftScopeQueryNeeds mq = qq;

			mq.month = mo;
			has = sift_f2_scope_key_cube(sc, key, &mq, &c, &exact);
			if (!exact)
			{
				if (has)
					sift_scube_free(&c);
				if (have)
					sift_scube_free(out);
				if (months != NULL)
					pfree(months);
				*served = false;
				return false;
			}
		}
		else
			has = sift_f2_scope_window_cube(sc, key, &qq, Max(c_lo, ms), Min(c_hi, me), &c);
		if (!has)
			continue;
		if (have)
		{
			sift_scube_merge(out, &c, NULL);
			sift_scube_free(&c);
		}
		else
		{
			*out = c;
			have = true;
		}
	}
	if (months != NULL)
		pfree(months);
	*served = true;
	if (have && out->row_count > 0)
		return true;
	if (have)
		sift_scube_free(out);
	return false;
}

static bool
range_fill_dsets(const SiftF2Scope *sc, const SiftScopeL2Root *r, bool unfiltered_excl,
				 int32 w_dlo, int32 w_dhi, SiftScopeCubeAcc *out)
{
	const SiftScopeMeta *m = &sc->meta;
	const SiftF2ScopeParts *p = sc->entity.arg;
	const int32 mo_lo = sift_scope_month_of(sift_scope_day_start(w_dlo));
	const int32 mo_hi = sift_scope_month_of(sift_scope_day_start(w_dhi));
	const SiftScopeNeedMask dneed = {.dset_mask = 1U, .distinct = true};
	SiftScopeCubeAcc cand;
	bool		have_cand = false;
	const int64 *ids;
	uint32		nent = 0;
	int			d1m;
	SiftMeasMask meas_mask;

	if (r == NULL)
		return false;
	if ((int64) mo_hi - mo_lo > 12)
	{
		SiftScopeCubeAcc c;

		if (sift_scope_key_cube_mask(m, r, SIFT_SCOPE_NO_MONTH, dneed, &c))
		{
			cand = c;
			have_cand = true;
		}
		if (unfiltered_excl && m->excl.len > 0 &&
			sift_scope_excl_cube_mask(m, sift_scope_root_ordinal(m, r), SIFT_SCOPE_NO_MONTH, dneed, &c))
		{
			if (!have_cand)
				cand = c, have_cand = true;
			else
			{
				sift_scube_merge(&cand, &c, NULL);
				sift_scube_free(&c);
			}
		}
	}
	else
	{
		const uint32 key_ord = sift_scope_root_ordinal(m, r);

		for (int32 mo = mo_lo; mo <= mo_hi; mo++)
		{
			SiftScopeCubeAcc c;

			if (sift_scope_key_cube_mask(m, r, mo, dneed, &c))
			{
				if (!have_cand)
					cand = c, have_cand = true;
				else
				{
					sift_scube_merge(&cand, &c, NULL);
					sift_scube_free(&c);
				}
			}
			if (unfiltered_excl && m->excl.len > 0 &&
				sift_scope_excl_cube_mask(m, key_ord, mo, dneed, &c))
			{
				if (!have_cand)
					cand = c, have_cand = true;
				else
				{
					sift_scube_merge(&cand, &c, NULL);
					sift_scube_free(&c);
				}
			}
		}
	}
	if (!have_cand)
		return false;
	if (cand.shape.ndsets == 0 || cand.dset[0] == NULL || cand.dset[0]->overflow ||
		cand.dset[0]->n > 512)
	{
		sift_scube_free(&cand);
		return false;
	}
	ids = sift_scube_dset_ids(&cand, 0, &nent);
	out->shape.ndsets = p->sc->shape.ndsets;
	d1m = (out->shape.ndsets >= 2 && sc->dset_filter_meas >= 0) ? sc->dset_filter_meas : -1;
	meas_mask = d1m >= 0 ? sift_mm_bit((uint32) d1m) : SIFT_MM_ZERO;
	for (uint32 ei = 0; ei < nent; ei++)
	{
		bool		any_row = false,
					unknown = false;
		SiftMeasMask present = SIFT_MM_ZERO,
					skip = SIFT_MM_ZERO;

		CHECK_FOR_INTERRUPTS();
		(void) sift_scope_entity_month_day_presence(m, ids[ei], w_dlo, w_dhi,
													true, unfiltered_excl, meas_mask, NULL, 0,
													&any_row, &present, &skip, &unknown);
		if (unknown || sift_mm_any(sift_mm_and(skip, meas_mask)))
		{
			sift_scube_free(&cand);
			return false;
		}
		if (any_row)
		{
			sift_scube_dset_append(out, 0, &ids[ei], 1);
			if (d1m >= 0 && sift_mm_test(present, (uint32) d1m))
				sift_scube_dset_append(out, 1, &ids[ei], 1);
		}
	}
	sift_scube_free(&cand);
	return true;
}

bool
sift_f2_scope_range_cube(SiftF2Scope *sc, int64 key, const SiftScopeQueryNeeds *q,
						 bool ranged, bool has_lo, bool hi_max, int64 lo, int64 hi,
						 SiftScopeCubeAcc *out, bool *served)
{
	SiftF2ScopeParts *p = sc->entity.arg;
	const SiftScopeMeta *m = &sc->meta;
	SiftScopeQueryNeeds qq = *q;
	SiftScopeL2Root scratch;
	const SiftScopeL2Root *r;
	int64		c_lo = lo,
				c_hi = hi;
	int32		d_lo,
				d_hi,
				w_dlo,
				w_dhi;
	int64		whole_lo,
				whole_hi;
	bool		have = false;
	bool		exact = true;

	qq.unfiltered_excl = p->meta_dual_excl && !p->meta_excl_covered;
	if (!ranged)
	{
		bool		res = sift_f2_scope_key_cube(sc, key, &qq, out, &exact);

		*served = exact;
		return res;
	}
	if (q->has_need && q->need.dim_mask != 0)
	{
		if (q->distinct || m->hdr.time_leaf < 0)
		{
			*served = false;
			return false;
		}
		return range_cube_dims(sc, key, qq, has_lo, hi_max, lo, hi, out, served);
	}
	const bool	want_dist_days = q->distinct &&
		(m->hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0 &&
		(m->hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 && m->entity_month.len > 0 &&
		!p->any_dirty && p->added == NULL && p->sc->shape.ndsets > 0;

	if ((q->distinct && !want_dist_days) || sc->nchanged > 0 || p->need_summary_excl || m->hdr.time_leaf < 0 || m->dayblocks.len == 0)
	{
		SIFT_XS_WHY(range_why, q->distinct ? "distinct" : sc->nchanged > 0 ? "changed_pairs" : p->need_summary_excl ? "null_filter" : "no_dayblocks");
		*served = false;
		return false;
	}
	r = sift_scope_l2_find(m, key, &scratch);
	if (!range_bounds(sc, key, qq, has_lo, hi_max, false, &c_lo, &c_hi, served))
		return false;

	d_lo = sift_scope_day_of(c_lo);
	w_dlo = (c_lo == sift_scope_day_start(d_lo)) ? d_lo : d_lo + 1;
	d_hi = sift_scope_day_of(c_hi - 1);
	w_dhi = (c_hi >= sift_scope_day_end(d_hi)) ? d_hi : d_hi - 1;
	whole_lo = sift_scope_day_start(w_dlo);
	whole_hi = sift_scope_day_end(w_dhi);
	if (want_dist_days && (w_dlo != d_lo || w_dhi != d_hi))
	{
		SIFT_XS_WHY(range_why, "distinct");
		*served = false;
		return false;
	}

	/* 1. Summary Years + Months + DayBlocks across [w_dlo .. w_dhi] */
	if (w_dlo <= w_dhi)
	{
		if (r != NULL)
		{
			uint32		key_ord = sift_scope_root_ordinal(m, r);
			int32		cur = w_dlo;

			while (cur <= w_dhi)
			{
				int32		m_id = sift_scope_month_of(sift_scope_day_start(cur));
				int32		yr = sift_scope_year_of(m_id);
				int32		yr_d0 = sift_scope_day_of(sift_scope_year_start(yr));
				int32		yr_d1 = sift_scope_day_of(sift_scope_year_end(yr) - 1);
				int32		mo_d0 = sift_scope_day_of(sift_scope_month_start(m_id));
				int32		mo_d1 = sift_scope_day_of(sift_scope_month_end(m_id) - 1);
				SiftScopeCubeAcc c;

				SiftScopeQueryNeeds mqq = qq;
				SiftScopeNeedMask need;

				if (want_dist_days)
				{
					mqq.distinct = false;
					mqq.need.distinct = false;
					mqq.need.dset_mask = 0;
				}
				need = sift_scope_query_need_mask(&mqq);

				if (m->l2_year.len > 0 && cur == yr_d0 && w_dhi >= yr_d1)
				{
					SIFT_XS_ADD(years, 1);
					if (sift_scope_key_year_cube_mask(m, key_ord, yr, need, &c))
						fold_into(out, &have, &c);
					if (qq.unfiltered_excl && m->excl.len > 0 && sift_scope_excl_year_cube_mask(m, key_ord, yr, need, &c))
						fold_into(out, &have, &c);
					cur = yr_d1 + 1;
				}
				else if (cur == mo_d0 && w_dhi >= mo_d1)
				{
					SIFT_XS_ADD(months, 1);
					if (sift_scope_key_cube_mask(m, r, m_id, need, &c))
						fold_into(out, &have, &c);
					if (qq.unfiltered_excl && m->excl.len > 0 && sift_scope_excl_cube_mask(m, key_ord, m_id, need, &c))
						fold_into(out, &have, &c);
					cur = mo_d1 + 1;
				}
				else
				{
					int32		sub_hi = Min(w_dhi, mo_d1);

					SIFT_XS_ADD(dayblocks, 1);
					if (sift_scope_key_dayrange_cube(m, key_ord, cur, sub_hi, &c))
						fold_into(out, &have, &c);
					if (qq.unfiltered_excl && m->excl.len > 0 && sift_scope_excl_dayrange_cube(m, key_ord, cur, sub_hi, &c))
						fold_into(out, &have, &c);
					cur = sub_hi + 1;
				}
			}
		}
		if (have && p->any_dirty)
		{
			SiftScopeCubeAcc gone;
			SiftScopeSpan wspan = {.lo = whole_lo,.hi = whole_hi};
			SiftScopeGone wg = sift_f2s_gone_span_cube(p, key, wspan, &gone);

			if (wg == SIFT_GONE_ABORT || wg == SIFT_GONE_MANY)
			{
				sift_scube_free(out);
				*served = false;
				return false;
			}
			if (wg == SIFT_GONE_ROWS)
			{
				bool		ok;

				sift_scube_flatten_leaves(&gone);
				ok = sift_scope_cube_take_out(out, &gone, &qq);

				sift_scube_free(&gone);
				if (!ok)
				{
					sift_scube_free(out);
					*served = false;
					return false;
				}
			}
		}
		if (sc->entity.added_cube != NULL)
		{
			SiftScopeCubeAcc added;
			SiftScopeSpan wspan = {.lo = whole_lo,.hi = whole_hi};

			if (sc->entity.added_cube(sc->entity.arg, key, wspan, &added))
				fold_into(out, &have, &added);
		}
	}

	/* 2. At most 2 single partial-day slices when endpoints are sub-day */
	if (w_dlo > d_lo)
	{
		int64		sub_hi = Min(c_hi, sift_scope_day_end(d_lo));
		SiftScopeCubeAcc c;

		if (c_lo < sub_hi && slice_cube(sc, key, &qq, c_lo, sub_hi, &c))
			fold_into(out, &have, &c);
	}
	if (w_dhi < d_hi)
	{
		int64		sub_lo = Max(c_lo, sift_scope_day_start(d_hi));

		if (w_dlo <= d_lo || sub_lo >= sift_scope_day_end(d_lo))
		{
			SiftScopeCubeAcc c;

			if (sub_lo < c_hi && slice_cube(sc, key, &qq, sub_lo, c_hi, &c))
				fold_into(out, &have, &c);
		}
	}
	if (have && out->row_count > 0)
	{
		if (want_dist_days && !range_fill_dsets(sc, r, qq.unfiltered_excl, w_dlo, w_dhi, out))
		{
			sift_scube_free(out);
			*served = false;
			return false;
		}
		*served = true;
		return true;
	}
	*served = true;
	if (have)
		sift_scube_free(out);
	return false;
}

bool
sift_f2_scope_added_rank(const SiftF2Scope *sc, int64 key, int ring, int missing, const SiftScopeNewest *last)
{
	const SiftF2ScopeParts *p = sc->entity.arg;
	SiftScopeCubeAcc cube;
	bool		rank;

	if (p->added == NULL || !sift_f2s_added_cube(sc->entity.arg, key, SIFT_SPAN_ALL, &cube))
		return false;
	rank = ring != 0 || missing > 0 || last == NULL || (cube.has_time && cube.time_max >= last->time);
	sift_scube_free(&cube);
	return rank;
}
