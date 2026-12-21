/*
 * col/f2/agg/preagg_elem_month.c - partial-month planning, calendar start dates, and range-period vector helpers.
 */
#include "postgres.h"

#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgrprotos.h"
#include "utils/memutils.h"

#include "agg/star/star.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/preagg_internal.h"
#include "core/zoneoff.h"

bool
sift_agg_preagg_split_month_day(int32 lo, int32 hi, SiftPreaggMonthDaySplit *out)
{
	int32		m_lo;
	int32		m_hi;
	int32		m_lo_start;
	int32		m_hi_end;
	int32		first_full;
	int32		last_full;

	*out = (SiftPreaggMonthDaySplit) {0};
	if (lo > hi || lo < SIFT_PAG_MONTH_DAY_MIN || hi > SIFT_PAG_MONTH_DAY_MAX)
		return false;
	m_lo = sift_pag_date_month(lo);
	m_hi = sift_pag_date_month(hi);
	m_lo_start = sift_pag_month_first_day(m_lo);
	m_hi_end = sift_pag_month_first_day(m_hi + 1) - 1;
	first_full = (lo == m_lo_start) ? m_lo : m_lo + 1;
	last_full = (hi == m_hi_end) ? m_hi : m_hi - 1;
	if (first_full <= last_full)
	{
		out->has_interior = true;
		out->first_month = first_full;
		out->last_month = last_full;
		out->interior_lo = sift_pag_month_first_day(first_full);
		out->interior_hi = sift_pag_month_first_day(last_full + 1) - 1;
		if (lo < out->interior_lo)
			out->boundary[out->nboundary++] = (SiftPreaggDateSpan) {lo, out->interior_lo - 1};
		if (hi > out->interior_hi)
			out->boundary[out->nboundary++] = (SiftPreaggDateSpan) {out->interior_hi + 1, hi};
	}
	else
	{
		out->boundary[out->nboundary++] = (SiftPreaggDateSpan) {lo, hi};
	}
	return true;
}

bool
sift_agg_preagg_find_date_span(const SiftColPred *preds, int npred,
							   const SiftColSchema *schema,
							   int *lo_idx_out, int *hi_idx_out,
							   int *date_leaf_out,
							   SiftPreaggMonthDaySplit *split_out)
{
	int			lo_idx = -1;
	int			hi_idx = -1;
	int			date_leaf = -1;
	int32		lo_day = 0;
	int32		hi_day = 0;

	if (preds == NULL || npred < 2 || schema == NULL)
		return false;
	for (int i = 0; i < npred; i++)
	{
		const SiftColPred *p = &preds[i];

		if (p->col < 0 || p->nvals != 1 || p->vals == NULL || !sift_col_pred_is_bound(p))
			continue;
		if (schema->cols[p->col].type != SIFT_COLT_DATE)
			continue;
		if (date_leaf >= 0 && p->col != date_leaf)
			return false;
		date_leaf = p->col;
		if (p->op == SIFT_COLOP_GE || p->op == SIFT_COLOP_GT)
		{
			if (lo_idx >= 0)
				return false;
			lo_idx = i;
			lo_day = (int32) p->vals[0].v.i + (p->op == SIFT_COLOP_GT ? 1 : 0);
		}
		else
		{
			if (hi_idx >= 0)
				return false;
			hi_idx = i;
			hi_day = (int32) p->vals[0].v.i - (p->op == SIFT_COLOP_LT ? 1 : 0);
		}
	}
	if (lo_idx < 0 || hi_idx < 0)
		return false;
	if (!sift_agg_preagg_split_month_day(lo_day, hi_day, split_out))
		return false;
	if (!split_out->has_interior || split_out->nboundary <= 0)
		return false;
	*lo_idx_out = lo_idx;
	*hi_idx_out = hi_idx;
	*date_leaf_out = date_leaf;
	return true;
}

bool
sift_agg_preagg_cube_is_month_for_leaf(const SiftPreaggCubeDesc *cd, int date_leaf)
{
	bool		has_month = false;
	bool		has_day = false;

	if (cd == NULL)
		return false;
	for (int d = 0; d < cd->ndims; d++)
	{
		if (cd->dim_leaf[d] != date_leaf)
			continue;
		if (sift_agg_preagg_date_day_dim(cd->dim_kind[d]))
			has_day = true;
		else if (sift_agg_preagg_month_dim(cd->dim_kind[d]))
			has_month = true;
	}
	return has_month && !has_day;
}

bool
sift_agg_preagg_cube_is_day_for_leaf(const SiftPreaggCubeDesc *cd, int date_leaf)
{
	if (cd == NULL)
		return false;
	for (int d = 0; d < cd->ndims; d++)
	{
		if (cd->dim_leaf[d] == date_leaf && sift_agg_preagg_date_day_dim(cd->dim_kind[d]))
			return true;
	}
	return false;
}

/* The days of [lo, hi] in calendar months it holds whole */
int64
sift_agg_preagg_full_month_days(int64 lo, int64 hi)
{
	int32		first,
				last;

	if (lo > hi || lo < SIFT_PAG_MONTH_DAY_MIN || hi > SIFT_PAG_MONTH_DAY_MAX)
		return 0;
	first = sift_pag_date_month((int32) lo);
	if ((int64) sift_pag_month_first_day(first) < lo)
		first++;
	last = sift_pag_date_month((int32) hi);
	if ((int64) sift_pag_month_first_day(last + 1) - 1 > hi)
		last--;
	return last < first ? 0 : (int64) sift_pag_month_first_day(last + 1) - (int64) sift_pag_month_first_day(first);
}

bool
sift_agg_preagg_cube_has_month_dim(const SiftPreaggCubeDesc *cd)
{
	for (int d = 0; d < cd->ndims; d++)
		if (sift_agg_preagg_any_month_dim(cd->dim_kind[d]))
			return true;
	return false;
}

bool
sift_agg_preagg_date_bounds_month_viable(const SiftStarDim *rdim, int range_leaf,
										 const SiftColPred *preds, int npred,
										 int date_leaf, bool allow_partial,
										 bool *decided)
{
	*decided = false;
	if (rdim != NULL && range_leaf == date_leaf)
	{
		*decided = true;
		if (sift_agg_preagg_range_month_aligned(rdim))
			return true;
		if (!allow_partial)
			return false;
		for (uint32 r = 0; r < rdim->nrng; r++)
		{
			int64		lo,
						hi;

			if (sift_star_dim_range(rdim, r, &lo, &hi) &&
				sift_agg_preagg_full_month_days(lo, hi) > 0)
				return true;
		}
		return false;
	}
	if (npred > 0)
	{
		bool		has_lo = false,
					has_hi = false,
					lo_aligned = false,
					hi_aligned = false;
		int64		lo = 0,
					hi = 0;

		for (int p = 0; p < npred; p++)
		{
			const SiftColPred *pr = &preds[p];

			if (pr->col != date_leaf || pr->nvals != 1 || pr->vals[0].isnull || pr->vals[0].overflow)
				continue;
			if (pr->op == SIFT_COLOP_GE || pr->op == SIFT_COLOP_GT)
			{
				const int64 d = pr->vals[0].v.i + (pr->op == SIFT_COLOP_GT ? 1 : 0);

				if (!has_lo || d > lo)
				{
					lo = d;
					has_lo = true;
					lo_aligned = sift_agg_preagg_day_is_month_start(d);
				}
			}
			else if (pr->op == SIFT_COLOP_LE || pr->op == SIFT_COLOP_LT)
			{
				const int64 d = pr->vals[0].v.i - (pr->op == SIFT_COLOP_LT ? 1 : 0);

				if (!has_hi || d < hi)
				{
					hi = d;
					has_hi = true;
					hi_aligned = sift_agg_preagg_day_is_month_end(d);
				}
			}
		}
		if (has_lo && has_hi)
		{
			*decided = true;
			if (lo_aligned && hi_aligned)
				return true;
			return sift_agg_preagg_full_month_days(lo, hi) > 0;
		}
	}
	return true;
}

bool
sift_agg_preagg_date_span_to_dim(SiftPreaggDimKind kind, int64 dlo, int64 dhi, int64 *lo_out, int64 *hi_out)
{
	if (kind == SIFT_PDIM_INT64)
	{
		*lo_out = dlo;
		*hi_out = dhi;
		return true;
	}
	if (sift_preagg_trunc_is_date(kind))
	{
		int64		tlo = 0,
					thi = 0;

		if (kind == SIFT_PDIM_DATE_DAY)
		{
			if (!sift_calendar_date_timestamp(dlo, &tlo) || !sift_calendar_date_timestamp(dhi, &thi))
				return false;
			*lo_out = tlo;
			*hi_out = thi;
			return true;
		}
		if (kind == SIFT_PDIM_DATE_MONTH &&
			dlo >= SIFT_PAG_MONTH_DAY_MIN && dhi <= SIFT_PAG_MONTH_DAY_MAX)
		{
			bool		ok1 = false,
						ok2 = false;
			const int32 mlo = sift_agg_preagg_month_start_date(sift_pag_date_month((int32) dlo), &ok1);
			const int32 mhi = sift_agg_preagg_month_start_date(sift_pag_date_month((int32) dhi), &ok2);

			if (!ok1 || !ok2 || !sift_calendar_date_timestamp(mlo, &tlo) || !sift_calendar_date_timestamp(mhi, &thi))
				return false;
			*lo_out = tlo;
			*hi_out = thi;
			return true;
		}
		return false;
	}
	if (kind == SIFT_PDIM_MONTH && dlo >= SIFT_PAG_MONTH_DAY_MIN && dhi <= SIFT_PAG_MONTH_DAY_MAX)
	{
		*lo_out = sift_pag_date_month((int32) dlo);
		*hi_out = sift_pag_date_month((int32) dhi);
		return true;
	}
	return false;
}

bool
sift_agg_preagg_partial_months(const SiftF2GranOffer *o, MemoryContext pcx,
							   const SiftPreaggCubeDesc *cd, const SiftColPred *preds, int npred,
							   const int *pred_dim, const SiftStarDim *rdim, int range_leaf,
							   bool distinct_pay, const int *rpay, int nkeys,
							   SiftPreaggPredBind *pb, const SiftPreaggElemBind *eb,
							   int month_dim, int date_leaf,
							   uint32 **match_rows, uint32 *match_cap,
							   SiftPreaggMonthPlan *out)
{
	const int	dleaf = date_leaf >= 0 ? date_leaf : range_leaf;
	const int	phys = dleaf >= 0 ? sift_f2_offer_leaf(o, dleaf) : -1;
	const SiftColDef *def;
	const SiftZone *z = NULL;
	SiftZone	part_z = {0};
	int32		z_mlo,
				z_mhi;
	int32	   *months = NULL;
	int			nmonths = 0;
	bool		empty = false;

	*out = (SiftPreaggMonthPlan) {.month_dim = -1,.date_leaf = -1};
	if (cd == NULL || dleaf < 0 || phys < 0 || month_dim < 0 ||
		!sift_agg_preagg_month_dim(cd->dim_kind[month_dim]) ||
		cd->dim_leaf[month_dim] != phys)
		return false;
	if (rdim != NULL && range_leaf >= 0 && range_leaf != dleaf)
		return false;
	def = &o->schema->cols[dleaf];
	if (sift_col_def_is_wide(def) || def->parent >= 0 || def->lane != 0 ||
		def->store != SIFT_COLS_INT || def->type != SIFT_COLT_DATE || sift_col_def_has_kinds(def))
		return false;
	if (!sift_agg_preagg_load_range_zone(o, pcx, phys, pb, &part_z, &z, &empty) || empty || !sift_zone_has_int_range(z))
		return false;
	if (z->min < SIFT_PAG_MONTH_DAY_MIN || z->max > SIFT_PAG_MONTH_DAY_MAX)
		return false;
	z_mlo = sift_pag_date_month((int32) z->min);
	z_mhi = sift_pag_date_month((int32) z->max);
	if ((int64) z_mhi - z_mlo > 4096)
		return false;
	if (rdim != NULL && rdim->nrng > *match_cap)
	{
		MemoryContext old = MemoryContextSwitchTo(pcx);

		*match_rows = *match_rows ? repalloc(*match_rows, rdim->nrng * sizeof(uint32)) : palloc(rdim->nrng * sizeof(uint32));
		*match_cap = rdim->nrng;
		MemoryContextSwitchTo(old);
	}
	for (int32 m = z_mlo; m <= z_mhi; m++)
	{
		const int64 m_lo = sift_pag_month_first_day(m);
		const int64 m_hi = (int64) sift_pag_month_first_day(m + 1) - 1;
		bool		m_empty = false,
					boundary = false;

		for (int k = 0; k < npred; k++)
		{
			const SiftPreaggPredClass cls = pb->pred_class != NULL
				? (SiftPreaggPredClass) pb->pred_class[k] : SIFT_PPRED_UNRESOLVED;
			ZoneVerdict v;

			if (cls != SIFT_PPRED_UNRESOLVED || (pred_dim != NULL && pred_dim[k] >= 0))
				continue;
			v = sift_agg_preagg_month_pred_verdict(&preds[k], m);
			if (v == Z_NONE)
			{
				m_empty = true;
				break;
			}
			if (v != Z_ALL)
				boundary = true;
		}
		if (m_empty)
			continue;
		if (rdim != NULL)
		{
			uint32		nm = 0;
			bool		straddle = false;

			for (uint32 r = 0; r < rdim->nrng; r++)
			{
				int64		lo,
							hi;

				if (!sift_star_dim_range(rdim, r, &lo, &hi) || m_hi < lo || m_lo > hi)
					continue;
				if (lo <= m_lo && m_hi <= hi)
					(*match_rows)[nm++] = rdim->rng_ord[r];
				else
					straddle = true;
			}
			if (straddle)
				boundary = true;
			else if (nm == 0)
				continue;
			else if (nm > 1 && distinct_pay &&
					 !sift_agg_preagg_range_rows_distinct_ok(rdim, rpay, nkeys, *match_rows, nm))
				boundary = true;
		}
		if (!boundary && eb != NULL && eb->vq != NULL && !eb->vq->always_true && !eb->vq_implied)
		{
			const ZoneVerdict vv = sift_agg_preagg_vqual_month(eb->vq, m);

			if (vv == Z_NONE)
				continue;
			if (vv != Z_ALL)
				boundary = true;
		}
		if (boundary)
		{
			out->any_boundary = true;
			continue;
		}
		if (months == NULL)
			months = MemoryContextAlloc(pcx, (Size) (z_mhi - z_mlo + 1) * sizeof(int32));
		months[nmonths++] = m;
	}
	if (nmonths == 0)
		return false;
	out->partial = true;
	out->month_dim = month_dim;
	out->date_leaf = dleaf;
	out->nmonths = nmonths;
	out->months = months;
	return true;
}

int32
sift_agg_preagg_cal_start_date(int32 d0, int64 stride, bool *ok)
{
	int32		d1 = d0;

	if (stride == SIFT_DATEBIN_WEEK)
		d1 = d0 + 6;
	else if (stride == SIFT_DATEBIN_MONTH)
		d1 = sift_pag_month_first_day(sift_pag_date_month(d0) + 1) - 1;
	else if (stride == SIFT_DATEBIN_QUARTER)
		d1 = sift_pag_month_first_day(sift_pag_date_month(d0) + 3) - 1;
	else if (stride == SIFT_DATEBIN_YEAR)
		d1 = sift_pag_month_first_day(sift_pag_date_month(d0) + 12) - 1;
	if (d0 < SIFT_PAG_MONTH_DAY_MIN || d1 > SIFT_PAG_MONTH_DAY_MAX)
	{
		*ok = false;
		return 0;
	}
	if (!zone_is_utc(session_timezone))
	{
		const Datum unit = CStringGetTextDatum(sift_calendar_unit_name(stride));
		const DateADT m0 = DatumGetDateADT(DirectFunctionCall1(timestamptz_date, DirectFunctionCall2(timestamptz_trunc, unit, DirectFunctionCall1(date_timestamptz, DateADTGetDatum(d0)))));
		const DateADT m1 = DatumGetDateADT(DirectFunctionCall1(timestamptz_date, DirectFunctionCall2(timestamptz_trunc, unit, DirectFunctionCall1(date_timestamptz, DateADTGetDatum(d1)))));

		pfree(DatumGetPointer(unit));
		if (m0 != d0 || m1 != d0)
		{
			*ok = false;
			return 0;
		}
	}
	*ok = true;
	return d0;
}

int32
sift_agg_preagg_month_start_date(int32 month_id, bool *ok)
{
	return sift_agg_preagg_cal_start_date(sift_pag_month_first_day(month_id), SIFT_DATEBIN_MONTH, ok);
}

SiftVecType
sift_agg_preagg_star_vec_type(const struct SiftStarDim *dim, int pay)
{
	switch (dim->shape.pcls[pay])
	{
		case SSC_STR:
			return SVEC_STRVIEW;
		case SSC_F64:
			return SVEC_F64;
		default:
			return SVEC_I64;
	}
}

/* Reads payload column pay of dim row dr into row pos of v; returns whether it is not null */
static bool
range_gather(const struct SiftStarDim *dim, int pay, uint32 dr, SiftVec *v, uint32 pos)
{
	uint64		nn[SIFT_VEC_WORDS];

	if (v->type == SVEC_STRVIEW)
	{
		SiftStrView sv = {0};

		sift_star_gather_str(dim, pay, &dr, 1, &sv, nn);
		((SiftStrView *) v->data)[pos] = sv;
	}
	else
	{
		uint64		val = 0;

		sift_star_gather_bits(dim, pay, &dr, 1, &val, nn);
		((uint64 *) v->data)[pos] = val;
	}
	return (nn[0] & 1) != 0;
}

void
sift_agg_preagg_range_set_period(const struct SiftStarDim *dim, uint32 row, const int *rpay, int nkeys, SiftVec *rvec, uint64 **rvalid)
{
	for (int i = 0; i < nkeys; i++)
	{
		bool		valid;

		if (rpay[i] < 0)
			continue;
		valid = range_gather(dim, rpay[i], row + 1, &rvec[i], 0);
		for (uint32 k = 1; k < SIFT_VEC_LEN; k++)
			if (rvec[i].type == SVEC_STRVIEW)
				((SiftStrView *) rvec[i].data)[k] = ((SiftStrView *) rvec[i].data)[0];
			else
				((uint64 *) rvec[i].data)[k] = ((uint64 *) rvec[i].data)[0];
		rvec[i].all_valid = valid;
		memset(rvalid[i], valid ? 0xff : 0x00, SIFT_VEC_WORDS * sizeof(uint64));
	}
}

void
sift_agg_preagg_range_set_period_row(const struct SiftStarDim *dim, uint32 row, const int *rpay, int nkeys,
									 SiftVec *rvec, uint64 **rvalid, uint32 pos)
{
	for (int i = 0; i < nkeys; i++)
		if (rpay[i] >= 0 && range_gather(dim, rpay[i], row + 1, &rvec[i], pos))
			rvalid[i][pos >> 6] |= UINT64CONST(1) << (pos & 63);
}
