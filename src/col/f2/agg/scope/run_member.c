/*
 * col/f2/agg/scope/run_member.c - filtered COUNT(DISTINCT member) Tier 2 fallback
 * (over SEC_SCOPE_ENTITY_MONTH for ndsets == 1 / secondary measures) and
 * perset=entity (GROUP BY entity_id[, month]) execution over SEC_SCOPE_ENTITY_MONTH
 * with live added/gone overlay.
 */
/* check-memory: allow-allocs bounded to scope key member list and per-member dirty/added cubes */
#include "postgres.h"

#include "catalog/pg_type.h"
#include "miscadmin.h"
#include "utils/builtins.h"

#include "col/f2/agg/scope/int.h"
#include "col/f2/cube/span.h"
#include "col/f2/scope/int.h"
#include "core/cmp.h"

static bool
whole_month_range(const SiftScopeMonthWindow *w)
{
	if (!w->ranged)
		return true;
	if (w->has_lo && w->lo != sift_scope_month_first(w->first))
		return false;
	if (!w->hi_max && !sift_scope_ends_by(sift_scope_month_end(w->last), w->hi))
		return false;
	return true;
}

static bool
window_has_month(const SiftScopeMonthWindow *w, int32 mo)
{
	return !w->ranged || ((!w->has_lo || mo >= w->first) && (w->hi_max || mo <= w->last));
}

/* row i of r has a time in the window: any row when the window is not ranged */
static bool
window_has_row(const SiftScopeMonthWindow *w, const SiftScopeRows *r, uint32 i)
{
	return !w->ranged ||
		(r->time != NULL && (r->time_null == NULL || !r->time_null[i]) && window_has_month(w, sift_scope_month_of(r->time[i])));
}

static bool
member_find_i64(const int64 *v, uint32 n, int64 x, uint32 *pos_out)
{
	uint32		lo = 0,
				hi = n;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (v[mid] == x)
		{
			if (pos_out != NULL)
				*pos_out = mid;
			return true;
		}
		if (v[mid] < x)
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

static SiftScopeShape
em_shape_of(const SiftScopeShape s)
{
	SiftScopeShape out = {
		.nmeas = s.nmeas,
		.ndims = s.ndims,
		.float_meas = s.float_meas,
		.bin_meas = s.bin_meas,
		.nrollups = s.nrollups,
		.minmax = s.minmax
	};

	memcpy(out.rollup, s.rollup, sizeof(out.rollup));
	return out;
}

typedef struct DistWindowParts
{
	bool		has_whole;
	int32		whole_lo;
	int32		whole_hi;
	int			nedges;
	SiftScopeSpan edges[2];
} DistWindowParts;

static void
dist_edge_add(DistWindowParts *out, int64 lo, int64 hi)
{
	if (out->nedges < (int) lengthof(out->edges))
		out->edges[out->nedges++] = (SiftScopeSpan) {.lo = lo,.hi = hi};
}

bool
sift_f2_scope_bucket_months(ScopeTimeGrain grain, int32 bucket, int32 *lo, int32 *hi)
{
	if (grain == SCOPE_GRAIN_MONTH)
		*lo = *hi = bucket;
	else if (grain == SCOPE_GRAIN_QUARTER)
		*lo = bucket * 3, *hi = *lo + 2;
	else if (grain == SCOPE_GRAIN_YEAR)
		*lo = (bucket - 2000) * 12, *hi = *lo + 11;
	else
		return false;
	return true;
}

static bool
dist_window_split(const ScopeSpec *sp, const SiftScopeMonthWindow *w, ScopeTimeGrain grain, int32 month,
				  DistWindowParts *out)
{
	*out = (DistWindowParts) {0};
	if (sp->by_month)
	{
		int32		b_lo_mo,
					b_hi_mo;
		int64		b_lo,
					b_hi,
					eff_lo,
					eff_hi;
		bool		eff_hi_max;
		int32		m0,
					m1;
		int64		m0_end;

		if (!sift_f2_scope_bucket_months(grain, month, &b_lo_mo, &b_hi_mo))
			return false;
		if (w == NULL || !w->ranged)
		{
			out->has_whole = true;
			out->whole_lo = b_lo_mo;
			out->whole_hi = b_hi_mo;
			return true;
		}
		if (w->empty)
			return true;
		b_lo = sift_scope_month_first(b_lo_mo);
		b_hi = sift_scope_month_end(b_hi_mo);
		eff_lo = w->has_lo ? Max(w->lo, b_lo) : b_lo;
		eff_hi_max = w->hi_max && b_hi == PG_INT64_MAX;
		eff_hi = w->hi_max ? b_hi : Min(w->hi, b_hi);
		if (!eff_hi_max && eff_lo >= eff_hi)
			return true;
		m0 = sift_scope_month_of(eff_lo);
		m0_end = sift_scope_month_end(m0);
		if (eff_lo > sift_scope_month_first(m0))
		{
			if (eff_hi_max && m0_end == PG_INT64_MAX)
				return false;
			dist_edge_add(out, eff_lo, eff_hi_max ? m0_end : Min(eff_hi, m0_end));
			out->whole_lo = m0 + 1;
		}
		else
			out->whole_lo = m0;
		if (eff_hi_max)
			out->whole_hi = b_hi_mo;
		else
		{
			m1 = sift_scope_month_of(eff_hi - 1);
			if (!sift_scope_ends_by(sift_scope_month_end(m1), eff_hi))
			{
				if (m1 >= out->whole_lo)
					dist_edge_add(out, sift_scope_month_first(m1), eff_hi);
				out->whole_hi = m1 - 1;
			}
			else
				out->whole_hi = m1;
		}
	}
	else if (w == NULL || !w->ranged)
	{
		out->has_whole = true;
		out->whole_lo = out->whole_hi = SIFT_SCOPE_NO_MONTH;
		return true;
	}
	else if (w->empty)
		return true;
	else
	{
		if (w->has_lo && w->lo > sift_scope_month_first(w->first))
		{
			const int64 m0_end = sift_scope_month_end(w->first);

			if (w->hi_max && m0_end == PG_INT64_MAX)
				return false;
			dist_edge_add(out, w->lo, w->hi_max ? m0_end : Min(w->hi, m0_end));
			out->whole_lo = w->first + 1;
		}
		else
			out->whole_lo = w->has_lo ? w->first : (SIFT_SCOPE_NO_MONTH + 1);
		if (!w->hi_max && !sift_scope_ends_by(sift_scope_month_end(w->last), w->hi))
		{
			if (!w->has_lo || w->last >= out->whole_lo)
				dist_edge_add(out, sift_scope_month_first(w->last), w->hi);
			out->whole_hi = w->last - 1;
		}
		else
			out->whole_hi = w->hi_max ? INT32_MAX : w->last;
	}
	out->has_whole = out->whole_lo <= out->whole_hi;
	if (out->nedges == 2 && out->edges[0].hi == out->edges[1].lo)
	{
		out->edges[0].hi = out->edges[1].hi;
		out->nedges = 1;
	}
	return true;
}

static bool
dist_check_edges(SiftF2Scope *sc, int meas, const DistWindowParts *dp, int64 *rem, uint32 nrem, uint64 *cnt)
{
	SiftScopeCubeAcc *cubes = palloc(SIFT_SCOPE_MEMBERS_BATCH * sizeof(SiftScopeCubeAcc));
	bool	   *has = palloc(SIFT_SCOPE_MEMBERS_BATCH * sizeof(bool));
	bool		ok = true;

	for (int e = 0; e < dp->nedges && nrem > 0 && ok; e++)
	{
		uint32		next_nrem = 0;

		for (uint32 from = 0; from < nrem && ok; from += SIFT_SCOPE_MEMBERS_BATCH)
		{
			const uint32 nb = Min((uint32) SIFT_SCOPE_MEMBERS_BATCH, nrem - from);

			CHECK_FOR_INTERRUPTS();
			memset(has, 0, nb * sizeof(bool));
			sc->entity.members_cubes(sc->entity.arg, rem + from, nb, dp->edges[e], cubes, has);
			for (uint32 k = 0; k < nb; k++)
			{
				bool		hit = false;

				if (has[k])
				{
					if ((uint32) meas >= cubes[k].shape.nmeas || (cubes[k].leaf[meas].zflags & SIFT_SLA_SKIP))
						ok = false;
					else if (cubes[k].row_count > cubes[k].leaf[meas].nnull)
					{
						(*cnt)++;
						hit = true;
					}
					sift_scube_free(&cubes[k]);
				}
				if (ok && !hit)
					rem[next_nrem++] = rem[from + k];
			}
		}
		nrem = next_nrem;
	}
	pfree(has);
	pfree(cubes);
	return ok;
}

bool
sift_f2_scope_dist_check(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeMonthWindow *w,
						 ScopeTimeGrain grain, int32 month, const SiftAggCall *a,
						 const SiftScopeCubeAcc *c, int dset1_meas, uint64 *val_out)
{
	const int	m = a->arg.attno;

	if (c->row_count == 0)
	{
		*val_out = 0;
		return true;
	}
	if (a->fclause == SCOPE_FCLAUSE_DIST_DIM)
	{
		const bool	dict = a->arg.typid == TEXTOID || a->arg.typid == VARCHAROID;
		const int64 null_key = dict ? SIFT_SCOPE_DIM_DICT_NULL : SIFT_SCOPE_DIM_NULL;
		bool		has_null;

		if (m >= c->shape.ndims || c->dim[m].overflow ||
			(dict && sift_scube_group(c, m, SIFT_SCOPE_DIM_DICT_UNSEEN) != NULL))
			return false;
		has_null = sift_scube_group(c, m, null_key) != NULL;
		if (has_null && a->arg.typid == INT8OID)
			return false;
		*val_out = c->dim[m].ngroups - has_null;
		return true;
	}
	if (sp->by_member)
	{
		if (a->fclause == SCOPE_FCLAUSE_DIST_NOTNULL)
		{
			if ((uint32) m >= c->shape.nmeas || (c->leaf[m].zflags & SIFT_SLA_SKIP))
				return false;
			*val_out = c->row_count > c->leaf[m].nnull ? 1 : 0;
			return true;
		}
		*val_out = 1;
		return true;
	}
	if (a->fclause == 0)
	{
		if (c->shape.ndsets == 0 || (c->dset[0] != NULL && c->dset[0]->overflow))
			return false;
		*val_out = sift_scube_distinct(c, 0);
		return true;
	}
	/* SCOPE_FCLAUSE_DIST_NOTNULL */
	if ((uint32) m >= c->shape.nmeas || (c->leaf[m].zflags & SIFT_SLA_SKIP))
		return false;
	if (c->shape.ndsets >= 2 && m == dset1_meas)
	{
		if (c->dset[1] != NULL && c->dset[1]->overflow)
			return false;
		*val_out = sift_scube_distinct(c, 1);
		return true;
	}
	if (c->leaf[m].nnull == 0)
	{
		if (c->shape.ndsets == 0 || (c->dset[0] != NULL && c->dset[0]->overflow))
			return false;
		*val_out = sift_scube_distinct(c, 0);
		return true;
	}
	/* Tier 2 zero-rebuild exact fallback via SEC_SCOPE_ENTITY_MONTH + exact partial-edge Sift scan */
	if (sc == NULL || sc->nchanged > 0)
		return false;
	{
		const SiftF2ScopeParts *p = (const SiftF2ScopeParts *) sc->entity.arg;
		DistWindowParts dp;
		uint32		n = 0;
		const int64 *ids;
		uint64		cnt = 0;
		int64	   *rem = NULL;
		uint32		nrem = 0;

		if (p->any_dirty || p->added != NULL)
			return false;
		if (c->shape.ndsets == 0 || c->dset[0] == NULL || c->dset[0]->overflow || c->dset[0]->n > DIST_FALLBACK_MAX_MEMBERS)
			return false;
		if (!dist_window_split(sp, w, grain, month, &dp))
			return false;
		if (dp.has_whole && (!(sc->meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) || sc->meta.entity_month.len == 0))
			return false;
		if (dp.nedges > 0 && sc->entity.members_cubes == NULL)
			return false;
		ids = sift_scube_dset_ids(c, 0, &n);
		if (dp.nedges > 0 && n > 0)
			rem = palloc(n * sizeof(int64));
		for (uint32 i = 0; i < n; i++)
		{
			bool		hit = false;

			CHECK_FOR_INTERRUPTS();
			if (dp.has_whole)
			{
				SiftScopeCubeAcc ec;

				if (sift_scope_entity_month_cube(&sc->meta, (int64) ids[i], dp.whole_lo, dp.whole_hi, true, sp->excl_col == 0, c->shape, &ec))
				{
					if (ec.leaf[m].zflags & SIFT_SLA_SKIP)
					{
						sift_scube_free(&ec);
						if (rem != NULL)
							pfree(rem);
						return false;
					}
					if (ec.row_count > ec.leaf[m].nnull)
					{
						cnt++;
						hit = true;
					}
					sift_scube_free(&ec);
				}
			}
			if (!hit && rem != NULL)
				rem[nrem++] = (int64) ids[i];
		}
		if (rem != NULL)
		{
			const bool	ok = dist_check_edges(sc, m, &dp, rem, nrem, &cnt);

			pfree(rem);
			if (!ok)
				return false;
		}
		*val_out = cnt;
		return true;
	}
}

typedef struct MemberOverlay
{
	int64	   *members;
	uint32		nm;
	SiftScopeCubeAcc *gone_all;
	SiftScopeMonthTable *gone_months;
	SiftScopeCubeAcc *added_all;
	SiftScopeMonthTable *added_months;
	bool	   *added_null_time;
	SiftScopeShape em_sh;
} MemberOverlay;

static void
member_overlay_free(MemberOverlay *ov)
{
	if (ov->gone_all != NULL)
	{
		for (uint32 i = 0; i < ov->nm; i++)
			sift_scube_free(&ov->gone_all[i]);
		pfree(ov->gone_all);
	}
	if (ov->gone_months != NULL)
	{
		for (uint32 i = 0; i < ov->nm; i++)
			sift_smonth_free(&ov->gone_months[i]);
		pfree(ov->gone_months);
	}
	if (ov->added_all != NULL)
	{
		for (uint32 i = 0; i < ov->nm; i++)
			sift_scube_free(&ov->added_all[i]);
		pfree(ov->added_all);
	}
	if (ov->added_months != NULL)
	{
		for (uint32 i = 0; i < ov->nm; i++)
			sift_smonth_free(&ov->added_months[i]);
		pfree(ov->added_months);
	}
	if (ov->added_null_time != NULL)
		pfree(ov->added_null_time);
	if (ov->members != NULL)
		pfree(ov->members);
}

static bool
collect_members(SiftF2Scope *sc, SiftF2ScopeParts *p, const SiftScopeL2Root *r, int64 key, bool incl_excl,
				const uint32 *runs, uint32 nruns, int64 **members_out, uint32 *nm_out)
{
	SiftScopeCubeAcc base_all;
	const SiftScopeQueryNeeds bq = {
		.month = SIFT_SCOPE_NO_MONTH,
		.distinct = true,
		.unfiltered_excl = incl_excl && (sc->meta.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0
	};
	uint32		cap = 16;
	int64	   *members = palloc(cap * sizeof(int64));
	uint32		nm = 0;

	if (r != NULL && sift_scope_key_gross_cube(&sc->meta, r, &bq, &base_all))
	{
		uint32		nb = 0;
		const int64 *ids;

		if (base_all.shape.ndsets == 0 || (base_all.dset[0] != NULL && base_all.dset[0]->overflow))
		{
			sift_scube_free(&base_all);
			pfree(members);
			return false;
		}
		ids = sift_scube_dset_ids(&base_all, 0, &nb);
		if (nb > cap)
		{
			cap = Max(nb, 16);
			members = repalloc(members, cap * sizeof(int64));
		}
		for (uint32 i = 0; i < nb; i++)
			members[nm++] = (int64) ids[i];
		sift_scube_free(&base_all);
	}
	if (sc->nchanged > 0)
	{
		SiftScopeEdit ed;
		uint32		kept = 0;

		sift_scope_overlay_classify(&sc->meta, r, key, &sc->entity, sc->changed, NULL, sc->nchanged, &ed);
		if (!ed.exact)
		{
			sift_scope_edit_free(&ed);
			pfree(members);
			return false;
		}
		for (uint32 i = 0; i < nm; i++)
			if (!member_find_i64(ed.removed, ed.nremoved, members[i], NULL))
				members[kept++] = members[i];
		nm = kept;
		if (nm + ed.nadded > cap)
		{
			cap = nm + ed.nadded;
			members = repalloc(members, cap * sizeof(int64));
		}
		for (uint32 i = 0; i < ed.nadded; i++)
			members[nm++] = ed.added[i];
		sift_scope_edit_free(&ed);
	}
	if (p->added != NULL && nruns > 0)
	{
		if (nm + nruns > cap)
		{
			cap = nm + nruns;
			members = repalloc(members, cap * sizeof(int64));
		}
		for (uint32 i = 0; i < nruns; i++)
			members[nm++] = p->added->member[p->added->run_first[runs[i]]];
	}
	*members_out = members;
	*nm_out = sift_i64_sort_unique(members, nm);
	return true;
}

static bool
collect_gone(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeMonthWindow *w,
			 const SiftScopeL2Root *r, MemberOverlay *ov)
{
	uint32		nrefs;
	SiftScopeGranRef *refs;
	uint64		total_gone = 0;

	if (r == NULL)
		return true;
	ov->gone_all = palloc(ov->nm * sizeof(SiftScopeCubeAcc));
	for (uint32 i = 0; i < ov->nm; i++)
		sift_scube_init(&ov->gone_all[i], ov->em_sh);
	if (sp->by_month)
	{
		ov->gone_months = palloc(ov->nm * sizeof(SiftScopeMonthTable));
		for (uint32 i = 0; i < ov->nm; i++)
			sift_smonth_init(&ov->gone_months[i]);
	}
	nrefs = sift_scope_key_refs(&sc->meta, r, NULL);
	refs = palloc(sizeof(*refs) * Max(nrefs, 1));
	sift_scope_key_refs(&sc->meta, r, refs);
	for (uint32 ri = 0; ri < nrefs; ri++)
	{
		uint64		gen;
		uint32		id,
					nr = 0,
					dc;
		SiftScopeRows drows = {0};
		const SiftScopeDictMap *map = NULL;

		if (!sift_scope_gidx_part(&sc->meta, refs[ri].global_granule_idx, &gen, &id) ||
			!sc->entity.part_dirty(sc->entity.arg, gen))
			continue;
		dc = sc->entity.dead_count(sc->entity.arg, refs[ri].global_granule_idx, &nr);
		if (dc == 0)
			continue;
		total_gone += dc;
		if (total_gone > SIFT_SCOPE_DELTA_ROOT_MAX)
		{
			pfree(refs);
			return false;
		}
		sc->entity.dead_rows(sc->entity.arg, refs[ri].global_granule_idx, &drows, &map);
		drows.dset_filter_meas_p1 = 0;
		for (uint32 i = 0; i < drows.n; i++)
		{
			uint32		mi;

			if ((drows.excluded != NULL && drows.excluded[i]) ||
				(drows.member_null != NULL && drows.member_null[i]) ||
				!member_find_i64(ov->members, ov->nm, drows.member[i], &mi))
				continue;
			if (!sp->by_month)
			{
				if (window_has_row(w, &drows, i))
					sift_scube_add_row(&ov->gone_all[mi], &drows, i, map, sc->meta.map_meas.slot_cut);
			}
			else
			{
				sift_scube_add_row(&ov->gone_all[mi], &drows, i, map, sc->meta.map_meas.slot_cut);
				if (drows.time != NULL && (drows.time_null == NULL || !drows.time_null[i]))
				{
					const int32 mo = sift_scope_month_of(drows.time[i]);

					if (window_has_month(w, mo))
						sift_scube_add_row(sift_smonth_get(&ov->gone_months[mi], mo, ov->em_sh), &drows, i, map, sc->meta.map_meas.slot_cut);
				}
			}
		}
	}
	pfree(refs);
	return true;
}

static void
collect_added(SiftF2ScopeParts *p, const ScopeSpec *sp, const SiftScopeMonthWindow *w,
			  const uint32 *runs, uint32 nruns, MemberOverlay *ov)
{
	struct SiftF2ScopeRowSet *a = p->added;
	SiftScopeRows ar;

	if (a == NULL || nruns == 0)
		return;
	ar = a->rows;
	ar.dset_filter_meas_p1 = 0;
	ov->added_all = palloc(ov->nm * sizeof(SiftScopeCubeAcc));
	for (uint32 i = 0; i < ov->nm; i++)
		sift_scube_init(&ov->added_all[i], ov->em_sh);
	if (sp->by_month)
	{
		ov->added_months = palloc(ov->nm * sizeof(SiftScopeMonthTable));
		ov->added_null_time = palloc0(ov->nm * sizeof(bool));
		for (uint32 i = 0; i < ov->nm; i++)
			sift_smonth_init(&ov->added_months[i]);
	}
	for (uint32 ri = 0; ri < nruns; ri++)
	{
		const uint32 r_idx = runs[ri];
		const int64 mv = a->member[a->run_first[r_idx]];
		uint32		mi;

		if (!member_find_i64(ov->members, ov->nm, mv, &mi))
			continue;
		for (uint32 i = a->run_first[r_idx]; i < a->run_first[r_idx + 1]; i++)
		{
			if (!sp->by_month)
			{
				if (window_has_row(w, &ar, i))
					sift_scube_add_row(&ov->added_all[mi], &ar, i, NULL, p->sc->bin_cut);
			}
			else if (ar.time == NULL || (ar.time_null != NULL && ar.time_null[i]))
			{
				if (!w->ranged)
					ov->added_null_time[mi] = true;
			}
			else
			{
				const int32 mo = sift_scope_month_of(ar.time[i]);

				if (window_has_month(w, mo))
				{
					sift_scube_add_row(sift_smonth_get(&ov->added_months[mi], mo, ov->em_sh), &ar, i, NULL, p->sc->bin_cut);
					sift_scube_add_row(&ov->added_all[mi], &ar, i, NULL, p->sc->bin_cut);
				}
			}
		}
	}
}

static SiftScopeQueryNeeds
member_qn(SiftF2Scope *sc, const ScopeSpec *sp)
{
	SiftScopeQueryNeeds qn = {
		.distinct = false,
		.month = SIFT_SCOPE_NO_MONTH,
		.has_need = true,
		.need = sift_f2_scope_need(sc)
	};

	qn.need.dim_mask = sp->has_dim_usage ? sp->dim_mask : 0;
	qn.need.distinct = false;
	for (int j = 0; j < sp->naggs; j++)
		if (sp->agg[j].kind == SAGG_MIN || sp->agg[j].kind == SAGG_MAX)
			qn.minmax = true;
	return qn;
}

static uint32
merge_member_months(const SiftScopeMeta *m, int64 eid, bool incl_excl, const SiftScopeMonthTable *am, int32 **out)
{
	int32		mbuf[512];
	uint32		ngot = sift_scope_entity_months(m, eid, true, incl_excl, mbuf, lengthof(mbuf));
	int32	   *em = mbuf;
	uint32		na = am != NULL ? am->n : 0;
	int32	   *all;
	uint32		n = 0,
				u = 0;

	if (ngot > lengthof(mbuf))
	{
		em = palloc(ngot * sizeof(int32));
		(void) sift_scope_entity_months(m, eid, true, incl_excl, em, ngot);
	}
	all = palloc(Max(ngot + na, 1) * sizeof(int32));
	for (uint32 i = 0; i < ngot; i++)
		all[n++] = em[i];
	if (em != mbuf)
		pfree(em);
	for (uint32 i = 0; i < na; i++)
		all[n++] = am->e[i].month_id;
	if (n > 1)
		qsort(all, n, sizeof(int32), sift_cmp_i32);
	for (uint32 i = 0; i < n; i++)
		if (u == 0 || all[u - 1] != all[i])
			all[u++] = all[i];
	*out = all;
	return u;
}

bool
sift_f2_scope_read_member(SiftF2Scope *sc, const ScopeSpec *sp, ScopeTimeGrain grain,
						  const SiftScopeMonthWindow *w, int64 key,
						  SiftScopeAddRowFn add_row, void *add_arg,
						  SiftScopeCubeAcc *rollup_out, bool *has_rollup,
						  uint64 *keys_read, bool *inexact, const char **fallback)
{
	SiftF2ScopeParts *p = (SiftF2ScopeParts *) sc->entity.arg;
	const SiftScopeL2Root *r;
	SiftScopeL2Root scratch;
	uint32	   *runs = NULL;
	uint32		nruns = 0;
	MemberOverlay ov = {0};
	SiftScopeQueryNeeds qn;
	const bool	incl_excl = (sp->excl_col == 0);

	if (has_rollup != NULL)
		*has_rollup = false;
	if (w->empty)
		return true;
	if (!sp->key_given || sp->key_array || p->need_summary_excl ||
		!(sc->meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) || sc->meta.entity_month.len == 0 ||
		(sp->by_month && grain != SCOPE_GRAIN_MONTH) || !whole_month_range(w) ||
		(p->any_dirty && sc->nchanged > 0))
	{
		*inexact = true;
		return false;
	}
	ov.em_sh = em_shape_of(p->sc->shape);
	(*keys_read)++;
	r = sift_scope_l2_find(&sc->meta, key, &scratch);
	if (p->added != NULL)
		runs = sift_f2s_key_runs(p, p->added, key, &nruns);
	if (!collect_members(sc, p, r, key, incl_excl, runs, nruns, &ov.members, &ov.nm))
	{
		if (runs != NULL)
			pfree(runs);
		*inexact = true;
		return false;
	}
	if (ov.nm == 0)
	{
		if (runs != NULL)
			pfree(runs);
		member_overlay_free(&ov);
		return true;
	}
	if (p->any_dirty && !collect_gone(sc, sp, w, r, &ov))
	{
		if (runs != NULL)
			pfree(runs);
		member_overlay_free(&ov);
		*inexact = true;
		return false;
	}
	collect_added(p, sp, w, runs, nruns, &ov);
	if (runs != NULL)
		pfree(runs);
	qn = member_qn(sc, sp);
	for (uint32 mi = 0; mi < ov.nm && !*inexact; mi++)
	{
		const int64 eid = ov.members[mi];

		CHECK_FOR_INTERRUPTS();
		if (!sp->by_month)
		{
			const int32 mo_lo = w->ranged ? (w->has_lo ? w->first : (SIFT_SCOPE_NO_MONTH + 1)) : SIFT_SCOPE_NO_MONTH;
			const int32 mo_hi = w->ranged ? (w->hi_max ? INT32_MAX : w->last) : SIFT_SCOPE_NO_MONTH;
			SiftScopeCubeAcc acc;
			bool		has = sift_scope_entity_month_cube(&sc->meta, eid, mo_lo, mo_hi, true, incl_excl, ov.em_sh, &acc);

			if (!has)
				sift_scube_init(&acc, ov.em_sh);
			if (ov.gone_all != NULL && ov.gone_all[mi].row_count > 0 &&
				(!has || !sift_scope_cube_take_out(&acc, &ov.gone_all[mi], &qn)))
			{
				sift_scube_free(&acc);
				*inexact = true;
				break;
			}
			if (ov.added_all != NULL && ov.added_all[mi].row_count > 0)
				sift_scube_merge(&acc, &ov.added_all[mi], NULL);
			if (acc.row_count > 0)
			{
				add_row(add_arg, &acc, eid, 0);
				if (sp->member_rollup && rollup_out != NULL && has_rollup != NULL)
				{
					if (*has_rollup)
						sift_scube_merge(rollup_out, &acc, NULL);
					else
					{
						sift_scube_copy(rollup_out, &acc);
						*has_rollup = true;
					}
				}
			}
			sift_scube_free(&acc);
		}
		else
		{
			const SiftScopeMonthTable *am = ov.added_months != NULL ? &ov.added_months[mi] : NULL;
			int32	   *months = NULL;
			const uint32 nmo = merge_member_months(&sc->meta, eid, incl_excl, am, &months);
			uint64		in_months = 0;

			if (!w->ranged && ov.added_null_time != NULL && ov.added_null_time[mi])
			{
				pfree(months);
				*inexact = true;
				break;
			}
			for (uint32 j = 0; j < nmo && !*inexact; j++)
			{
				const int32 mo = months[j];
				SiftScopeCubeAcc acc;
				bool		has;
				const SiftScopeCubeAcc *gm;
				const SiftScopeCubeAcc *ac;

				if (!window_has_month(w, mo))
					continue;
				if (sp->time_type == DATEOID && sp->month_utc && !sift_f2_scope_date_utc_bucket_safe(SCOPE_GRAIN_MONTH, mo))
				{
					*fallback = "the months of the summary are those of UTC, not of the session time zone";
					*inexact = true;
					break;
				}
				has = sift_scope_entity_month_cube(&sc->meta, eid, mo, mo, true, incl_excl, ov.em_sh, &acc);
				if (!has)
					sift_scube_init(&acc, ov.em_sh);
				gm = ov.gone_months != NULL ? sift_smonth_find(&ov.gone_months[mi], mo) : NULL;
				if (gm != NULL && gm->row_count > 0 && (!has || !sift_scope_cube_take_out(&acc, gm, &qn)))
				{
					sift_scube_free(&acc);
					*inexact = true;
					break;
				}
				ac = am != NULL ? sift_smonth_find(am, mo) : NULL;
				if (ac != NULL && ac->row_count > 0)
					sift_scube_merge(&acc, ac, NULL);
				if (acc.row_count > 0)
				{
					in_months += acc.row_count;
					add_row(add_arg, &acc, eid, mo);
				}
				sift_scube_free(&acc);
			}
			pfree(months);
			if (!*inexact && !w->ranged)
			{
				SiftScopeCubeAcc all_c;
				uint64		all_rows = sift_scope_entity_month_cube(&sc->meta, eid, SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_NO_MONTH, true, incl_excl, ov.em_sh, &all_c) ?
					all_c.row_count : 0;

				if (all_rows > 0)
					sift_scube_free(&all_c);
				if (ov.gone_all != NULL)
					all_rows -= ov.gone_all[mi].row_count;
				if (ov.added_all != NULL)
					all_rows += ov.added_all[mi].row_count;
				if (all_rows != in_months)
					*inexact = true;
			}
		}
	}
	member_overlay_free(&ov);
	if (*inexact && has_rollup != NULL && *has_rollup)
	{
		sift_scube_free(rollup_out);
		*has_rollup = false;
	}
	return !*inexact;
}

bool
sift_f2_scope_col_check(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeMonthWindow *w,
						ScopeTimeGrain grain, int32 month, const SiftAggCall *a,
						const SiftScopeCubeAcc *c, int dset1_meas, uint64 *dval_out, bool *is_dist)
{
	*is_dist = false;
	if (c->row_count == 0)
		return true;
	if (a->kind == SAGG_COUNT_DISTINCT)
	{
		*is_dist = true;
		return sift_f2_scope_dist_check(sc, sp, w, grain, month, a, c, dset1_meas, dval_out);
	}
	if ((a->kind != SAGG_COUNT_STAR && (c->leaf[a->arg.attno].zflags & SIFT_SLA_SKIP)) ||
		(a->fclause > 0 && !(c->leaf[a->arg.attno].zflags & SIFT_SLA_BINS) &&
		 c->leaf[a->arg.attno].nnull < c->row_count))
		return false;
	return true;
}

SiftScopeSpan
sift_f2_scope_window_span(const SiftScopeMonthWindow *w)
{
	if (!w->ranged)
		return SIFT_SPAN_ALL;
	if (w->empty)
		return (SiftScopeSpan) {0};
	return (SiftScopeSpan) {.all = !w->has_lo && w->hi_max,.hi_open = w->hi_max,
		.lo = w->has_lo ? sift_scope_month_first(w->first) : PG_INT64_MIN,
		.hi = w->hi_max ? PG_INT64_MAX : sift_scope_month_end(w->last)};
}

bool
sift_f2_scope_has_agg_kind(const ScopeSpec *sp, bool distinct)
{
	for (int j = 0; j < sp->naggs; j++)
		if (distinct ? sp->agg[j].kind == SAGG_COUNT_DISTINCT && sp->agg[j].fclause != SCOPE_FCLAUSE_DIST_DIM : (sp->agg[j].kind == SAGG_MIN || sp->agg[j].kind == SAGG_MAX))
			return true;
	return false;
}

/* An ungrouped statement: one row of aggregates, even over no scope */
bool
sift_f2_scope_is_scalar(const ScopeSpec *sp)
{
	return !sp->topk && !sp->by_key && !sp->by_member && !sp->by_month && !sp->grouped_const && sp->nmap_groups == 0 &&
		sp->ngroup_dims == 0 && sp->nkey_rel_groups == 0 && sp->nlookup_key_groups == 0 && sp->nbin_bands == 0;
}
