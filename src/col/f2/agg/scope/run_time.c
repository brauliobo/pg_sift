/*
 * col/f2/agg/scope/run_time.c - year/day bucket readers (SEC_SCOPE_L2_YEAR, SEC_SCOPE_DAYBLOCKS),
 * pair-edit month discovery, and scalar cube aggregate datum emission (including F8<->numeric casts).
 */
/* check-memory: allow-allocs bounded to time buckets of one key */
#include "postgres.h"

#include <math.h>

#include "catalog/pg_type.h"
#include "utils/builtins.h"
#include "utils/fmgrprotos.h"
#include "utils/numeric.h"

#include "agg/agg.h"
#include "col/f2/agg/scope/topn_ext.h"
#include "col/f2/scope/int.h"
#include "col/f2/cube/span.h"
#include "core/cmp.h"

#define SIFT_SCOPE_DAY_GROUP_MAX	4096

static Datum
int_datum(Oid typid, int64 v)
{
	return typid == INT2OID ? Int16GetDatum((int16) v) : typid == INT4OID ? Int32GetDatum((int32) v) : Int64GetDatum(v);
}

static SiftI128
i128_of(SiftCI128 v)
{
	return (SiftI128) {.lo = (uint64) v,.hi = (int64) (v >> 64)};
}

static Datum
sum_datum(const SiftAggCall *a, SiftCI128 sum)
{
	if (a->restype == INT8OID && (sum > PG_INT64_MAX || sum < PG_INT64_MIN))
		ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")));
	return a->restype == INT8OID ? Int64GetDatum((int64) sum) : sift_agg_scaled_numeric(i128_of(sum), a->arg.scale);
}

static double
bits_double(int64 bits)
{
	double		d;

	memcpy(&d, &bits, sizeof(d));
	return d;
}

static Datum
float_datum(const SiftAggCall *a, const SiftScopeLeafAgg *l, uint64 nn)
{
	if (a->restype == NUMERICOID)
	{
		if (a->kind == SAGG_SUM)
			return DirectFunctionCall1(float8_numeric, Float8GetDatum(l->sum_f));
		if (a->kind == SAGG_AVG)
			return DirectFunctionCall2(numeric_div, DirectFunctionCall1(float8_numeric, Float8GetDatum(l->sum_f)),
									   NumericGetDatum(int64_to_numeric((int64) nn)));
		return DirectFunctionCall1(float8_numeric, Float8GetDatum(bits_double(a->kind == SAGG_MIN ? l->min : l->max)));
	}
	{
		const double v = a->kind == SAGG_SUM ? l->sum_f : a->kind == SAGG_AVG ? l->sum_f / (double) nn :
			bits_double(a->kind == SAGG_MIN ? l->min : l->max);

		return a->restype == FLOAT4OID ? DirectFunctionCall1(dtof, Float8GetDatum(v)) : Float8GetDatum(v);
	}
}

static Datum
int_as_float_datum(const SiftAggCall *a, const SiftScopeLeafAgg *l, uint64 nn)
{
	const double div = a->arg.scale > 0 ? pow(10.0, a->arg.scale) : 1.0;
	double		v;

	if (a->kind == SAGG_SUM)
		v = (double) l->sum / div;
	else if (a->kind == SAGG_AVG)
		v = ((double) l->sum / div) / (double) nn;
	else
		v = (double) (a->kind == SAGG_MIN ? l->min : l->max) / div;
	return a->restype == FLOAT4OID ? DirectFunctionCall1(dtof, Float8GetDatum(v)) : Float8GetDatum(v);
}

Datum
sift_f2_scope_agg_datum(const SiftAggCall *a, const SiftScopeCubeAcc *c, bool *isnull)
{
	const SiftScopeLeafAgg *l;
	uint64		nn;

	*isnull = false;
	if (a->kind == SAGG_COUNT_DISTINCT)
	{
		const uint32 d = (a->fclause == SCOPE_FCLAUSE_DIST_NOTNULL && c->shape.ndsets >= 2) ? 1 : 0;

		return Int64GetDatum((int64) (c->row_count > 0 ? sift_scube_distinct(c, d) : 0));
	}
	l = a->kind == SAGG_COUNT_STAR ? NULL : &c->leaf[a->arg.attno];
	nn = l == NULL ? c->row_count : c->row_count - l->nnull;
	if (a->fclause > 0)
	{
		const uint32 mask = (uint32) (a->fclause - 1);
		uint64		cnt = (mask & 32) ? l->nnull : 0;

		*isnull = a->kind == SAGG_SUM && c->row_count == 0;

		for (int b = 0; b < 5; b++)
			if ((mask >> b) & 1)
				cnt += l->bin_n[b];
		return Int64GetDatum((int64) cnt);
	}
	if (a->kind == SAGG_COUNT_STAR || a->kind == SAGG_COUNT)
		return Int64GetDatum((int64) nn);
	if (nn == 0)
	{
		*isnull = true;
		return (Datum) 0;
	}
	if ((l->zflags & SIFT_SLA_FLOAT) != 0)
		return float_datum(a, l, nn);
	if (sift_agg_class(a->restype) == SAGG_C_F64)
		return int_as_float_datum(a, l, nn);
	switch (a->kind)
	{
		case SAGG_SUM:
			return sum_datum(a, l->sum);
		case SAGG_AVG:
			return DirectFunctionCall2(numeric_div, sift_agg_scaled_numeric(i128_of(l->sum), a->arg.scale),
									   NumericGetDatum(int64_to_numeric((int64) nn)));
		default:
			{
				const int64 v = a->kind == SAGG_MIN ? l->min : l->max;

				return a->arg.typid == NUMERICOID ?
					sift_agg_scaled_numeric((SiftI128) {.lo = (uint64) v,.hi = v < 0 ? -1 : 0}, a->arg.scale) :
					int_datum(a->arg.typid, v);
			}
	}
}

static bool
month_is_whole(const SiftScopeMonthWindow *w, int32 month)
{
	return w->lo <= sift_scope_month_first(month) && (w->hi_max || sift_scope_ends_by(sift_scope_month_end(month), w->hi));
}

static void
month_add_run(int32 **all, uint32 *n, uint32 *cap, const int32 *months, uint32 got)
{
	if (*n + got > *cap)
	{
		while (*n + got > *cap)
			*cap *= 2;
		*all = repalloc(*all, *cap * sizeof(int32));
	}
	memcpy(*all + *n, months, got * sizeof(int32));
	*n += got;
}

/* The months of a member's cube, clamped to w, into all; false when they are too many to list */
static bool
cube_months(const SiftScopeCubeAcc *mc, const SiftScopeMonthWindow *w, int32 **all, uint32 *n, uint32 *cap)
{
	int32		m0,
				m1;

	if (!mc->has_time)
		return true;
	m0 = sift_scope_month_of(mc->time_min);
	m1 = sift_scope_month_of(mc->time_max);
	if (w != NULL && w->ranged)
	{
		if (w->has_lo && m0 < w->first)
			m0 = w->first;
		if (!w->hi_max && m1 > w->last)
			m1 = w->last;
	}
	if (m0 > m1)
		return true;
	if ((int64) m1 - m0 >= 600)
		return false;
	if (*n + (uint32) (m1 - m0 + 1) > *cap)
	{
		while (*n + (uint32) (m1 - m0 + 1) > *cap)
			*cap *= 2;
		*all = repalloc(*all, *cap * sizeof(int32));
	}
	for (int32 m = m0; m <= m1; m++)
		(*all)[(*n)++] = m;
	return true;
}

/* The months of the cubes of members (ascending, distinct), read SIFT_SCOPE_MEMBERS_BATCH at a time, into all; false when a member's are too many to list */
static bool
member_months(SiftF2Scope *sc, const int64 *members, uint32 nmembers, const SiftScopeMonthWindow *w, int32 **all, uint32 *n, uint32 *cap)
{
	SiftScopeCubeAcc *cubes;
	bool	   *has;
	bool		ok = true;

	if (nmembers == 0 || (sc->entity.members_cubes == NULL && sc->entity.member_cube == NULL))
		return true;
	cubes = palloc(SIFT_SCOPE_MEMBERS_BATCH * sizeof(SiftScopeCubeAcc));
	has = palloc0(SIFT_SCOPE_MEMBERS_BATCH * sizeof(bool));
	for (uint32 from = 0; from < nmembers && ok; from += SIFT_SCOPE_MEMBERS_BATCH)
	{
		const uint32 nb = Min(SIFT_SCOPE_MEMBERS_BATCH, nmembers - from);

		CHECK_FOR_INTERRUPTS();
		if (sc->entity.members_cubes != NULL)
			sc->entity.members_cubes(sc->entity.arg, members + from, nb, SIFT_SPAN_ALL, cubes, has);
		else
			for (uint32 i = 0; i < nb; i++)
				has[i] = sc->entity.member_cube(sc->entity.arg, members[from + i], SIFT_SPAN_ALL, &cubes[i]);
		for (uint32 i = 0; i < nb; i++)
			if (has[i])
			{
				ok = ok && cube_months(&cubes[i], w, all, n, cap);
				sift_scube_free(&cubes[i]);
			}
	}
	pfree(cubes);
	pfree(has);
	return ok;
}

uint32
sift_f2_scope_key_months(SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key,
						 const SiftScopeQueryNeeds *q, const SiftScopeMonthWindow *w,
						 int32 **months_out, bool *inexact)
{
	const SiftScopeL2Root zero = {.scope_key = key};
	int32	   *months = NULL;
	uint32		nm = sift_scope_months_live(&sc->meta, root != NULL ? root : &zero, &sc->entity, &months);

	if (sc->nchanged == 0)
	{
		*months_out = months;
		return nm;
	}
	{
		SiftScopeEdit ed;
		uint32		cap = Max(nm + 32, 32);
		int32	   *all = palloc(cap * sizeof(int32));
		int64	   *need;
		uint32		n = 0,
					u = 0,
					nneed = 0;

		if (nm > 0)
		{
			memcpy(all, months, nm * sizeof(int32));
			n = nm;
		}
		if (months != NULL)
			pfree(months);
		sift_scope_overlay_classify(&sc->meta, root, key, &sc->entity, sc->changed, NULL, sc->nchanged, &ed);
		need = palloc(Max(ed.nown, 1) * sizeof(int64));
		for (uint32 i = 0; i < ed.nown; i++)
		{
			int32		mbuf[512];
			uint32		got = 0;

			if (sc->meta.entity_month.len > 0)
				got = sift_scope_entity_months(&sc->meta, ed.own[i], true, q->unfiltered_excl, mbuf, lengthof(mbuf));
			if (got > 0 && got <= lengthof(mbuf))
				month_add_run(&all, &n, &cap, mbuf, got);
			else
				need[nneed++] = ed.own[i];
		}
		sift_scope_edit_free(&ed);
		if (!member_months(sc, need, nneed, w, &all, &n, &cap))
		{
			pfree(need);
			pfree(all);
			*months_out = NULL;
			if (inexact != NULL)
				*inexact = true;
			return 0;
		}
		pfree(need);
		if (n > 1)
			qsort(all, n, sizeof(int32), sift_cmp_i32);
		for (uint32 i = 0; i < n; i++)
			if (u == 0 || all[u - 1] != all[i])
				all[u++] = all[i];
		*months_out = all;
		return u;
	}
}

/* c into acc: the first one taken, the next merged */
static void
take_cube(SiftScopeCubeAcc *acc, bool *have, SiftScopeCubeAcc *c, bool flatten)
{
	if (flatten)
		sift_scube_flatten_leaves(c);
	if (*have)
	{
		sift_scube_merge(acc, c, NULL);
		sift_scube_free(c);
	}
	else
	{
		*acc = *c;
		*have = true;
	}
}

static bool
read_month_rollup(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeL2Root *root, int64 key,
				  SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w, ScopeTimeGrain grain,
				  SiftScopeEmitBucket emit, void *arg, bool *inexact)
{
	SiftF2ScopeParts *p = sc->entity.arg;
	int32	   *months = NULL;
	uint32		nm;
	uint64		in_buckets = 0;
	uint32		key_ord = root != NULL ? sift_scope_root_ordinal(&sc->meta, root) : UINT32_MAX;

	if (w->empty)
		return true;
	nm = sift_f2_scope_key_months(sc, root, key, &q, w, &months, inexact);
	if (*inexact)
		return false;
	for (uint32 i = 0; i < nm;)
	{
		const int32 bk = grain == SCOPE_GRAIN_YEAR ? sift_scope_year_of(months[i]) : sift_scope_quarter_of(months[i]);
		uint32		j = i;
		const int64 bstart = sift_scope_month_first(grain == SCOPE_GRAIN_YEAR ? (bk - 2000) * 12 : bk * 3);
		const int64 bend = grain == SCOPE_GRAIN_YEAR ? sift_scope_year_end(bk) : sift_scope_quarter_end(bk);
		const bool	bk_whole = !w->ranged || (w->lo <= bstart && (w->hi_max || sift_scope_ends_by(bend, w->hi)));
		SiftScopeCubeAcc acc;
		bool		have = false;

		while (j < nm && (grain == SCOPE_GRAIN_YEAR ? sift_scope_year_of(months[j]) : sift_scope_quarter_of(months[j])) == bk)
			j++;
		if (w->ranged && ((w->has_lo && sift_scope_ends_by(bend, w->lo)) || (!w->hi_max && bstart >= w->hi)))
		{
			i = j;
			continue;
		}
		if (sp->time_type == DATEOID && sp->month_utc && !sift_f2_scope_date_utc_bucket_safe(grain, bk))
		{
			if (months != NULL)
				pfree(months);
			*inexact = true;
			return false;
		}
		if (grain == SCOPE_GRAIN_YEAR && bk_whole && sp->dim_mask == 0 && sc->nchanged == 0 && !p->any_dirty && !p->need_summary_excl &&
			sc->meta.l2_year.len > 0 && key_ord != UINT32_MAX)
		{
			SiftScopeCubeAcc c;
			const SiftScopeNeedMask need = sift_scope_query_need_mask(&q);

			if (sift_scope_key_year_cube_mask(&sc->meta, key_ord, bk, need, &c))
				take_cube(&acc, &have, &c, !q.distinct);
			if (q.unfiltered_excl && sc->meta.excl.len > 0 && sift_scope_excl_year_cube_mask(&sc->meta, key_ord, bk, need, &c))
				take_cube(&acc, &have, &c, !q.distinct);
			if (sc->entity.added_cube != NULL &&
				sc->entity.added_cube(sc->entity.arg, key, sift_scope_span_months((bk - 2000) * 12, (bk - 2000) * 12 + 11), &c))
				take_cube(&acc, &have, &c, !q.distinct);
		}
		else
		{
			for (uint32 m = i; m < j; m++)
			{
				const int32 mo = months[m];
				SiftScopeCubeAcc c;
				bool		has;

				if (w->ranged && (mo < w->first || mo > w->last))
					continue;
				if (w->ranged && !month_is_whole(w, mo))
				{
					const int64 mend = sift_scope_month_end(mo);

					if (w->hi_max && mend == PG_INT64_MAX)
					{
						*inexact = true;
						break;
					}
					has = sift_f2_scope_window_cube(sc, key, &q, Max(w->lo, sift_scope_month_first(mo)), Min(w->hi, mend), &c);
				}
				else
				{
					bool		exact = true;
					SiftScopeQueryNeeds mq = q;

					mq.month = mo;
					has = sift_f2_scope_key_cube(sc, key, &mq, &c, &exact);
					if (!exact)
						*inexact = true;
				}
				if (!has)
					continue;
				if (sift_f2_scope_flat_need(&q))
					sift_scube_flatten_leaves(&c);
				if (have)
				{
					sift_scube_merge(&acc, &c, NULL);
					sift_scube_free(&c);
				}
				else
				{
					acc = c;
					have = true;
				}
			}
		}
		if (have && acc.row_count > 0)
		{
			in_buckets += acc.row_count;
			emit(arg, &acc, key, bk);
		}
		if (have)
			sift_scube_free(&acc);
		i = j;
	}
	if (months != NULL)
		pfree(months);
	if (*inexact)
		return false;
	if (w->ranged || sift_f2_scope_known_timed(sc, root, key, q.unfiltered_excl))
		return true;
	{
		SiftScopeCubeAcc all;
		bool		exact = true;
		bool		has;

		q.month = SIFT_SCOPE_NO_MONTH;
		has = sift_f2_scope_key_cube(sc, key, &q, &all, &exact);
		if (!exact)
		{
			*inexact = true;
			return false;
		}
		if (!has)
			return in_buckets == 0;
		in_buckets = (all.row_count == in_buckets);
		sift_scube_free(&all);
		return in_buckets != 0;
	}
}

bool
sift_f2_scope_read_years(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeL2Root *root, int64 key,
						 SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w,
						 SiftScopeEmitBucket emit, void *arg, bool *inexact)
{
	return read_month_rollup(sc, sp, root, key, q, w, SCOPE_GRAIN_YEAR, emit, arg, inexact);
}

bool
sift_f2_scope_read_quarters(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeL2Root *root, int64 key,
							SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w,
							SiftScopeEmitBucket emit, void *arg, bool *inexact)
{
	return read_month_rollup(sc, sp, root, key, q, w, SCOPE_GRAIN_QUARTER, emit, arg, inexact);
}

/* The day cube c (when *has) into acc */
static void
take_day(SiftScopeCubeAcc *acc, bool *have, SiftScopeCubeAcc *c, bool *has)
{
	if (!*has)
		return;
	*has = false;
	take_cube(acc, have, c, true);
}

/* The overlay of a day on acc: its gone rows taken out, its added rows put in (each taken from its sink); false when what is left cannot serve the query */
static bool
day_overlay(SiftScopeCubeAcc *acc, bool *have, const SiftScopeQueryNeeds *q, SiftScopeCubeAcc *gone, SiftScopeCubeAcc *added)
{
	bool		ok = true;

	if (gone != NULL)
	{
		if (*have)
		{
			sift_scube_flatten_leaves(gone);
			ok = sift_scope_cube_take_out(acc, gone, q);
		}
		sift_scube_free(gone);
		pfree(gone);
	}
	if (added != NULL)
	{
		take_cube(acc, have, added, true);
		pfree(added);
	}
	return ok;
}

#define MONTH_WINDOW_MAX	600

static bool
month_whole(const SiftScopeMonthWindow *w, int32 month)
{
	const int64 start = sift_scope_month_first(month);
	const int64 end = sift_scope_month_end(month);

	return w->lo <= start && (w->hi_max || sift_scope_ends_by(end, w->hi));
}

bool
sift_f2_scope_window_month_cube(SiftF2Scope *sc, int64 key, SiftScopeQueryNeeds q,
								const SiftScopeMonthWindow *w, int32 month, SiftScopeCubeAcc *out, bool *inexact)
{
	if (w->ranged && !month_whole(w, month))
	{
		const int64 end = sift_scope_month_end(month);

		if (w->hi_max && end == PG_INT64_MAX)
		{
			*inexact = true;
			return false;
		}
		return sift_f2_scope_window_cube(sc, key, &q, Max(w->lo, sift_scope_month_first(month)), Min(w->hi, end), out);
	}
	q.month = month;
	{
		bool		exact;
		const bool	has = sift_f2_scope_key_cube(sc, key, &q, out, &exact);

		*inexact |= !exact;
		return has;
	}
}

bool
sift_f2_scope_read_cube(SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key,
						SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w,
						SiftScopeCubeAcc *out, bool *inexact)
{
	bool		any = false;
	int32	   *months = NULL;
	int32		first = w->first,
				last = w->last;
	uint32		count;

	CHECK_FOR_INTERRUPTS();
	if (w->empty)
		return false;
	{
		bool		served = false;
		bool		has = sift_f2_scope_range_cube(sc, key, &q, w->ranged, w->has_lo, w->hi_max, w->lo, w->hi, out, &served);

		if (served)
			return has;
	}
	if (!w->ranged)
	{
		bool		exact;
		const bool	has = sift_f2_scope_key_cube(sc, key, &q, out, &exact);

		*inexact |= !exact;
		return has;
	}
	if ((!w->has_lo || w->hi_max) && sc->nchanged > 0)
	{
		SiftScopeCubeAcc all;
		bool		exact;

		if (!sift_f2_scope_key_cube(sc, key, &(SiftScopeQueryNeeds) {.month = SIFT_SCOPE_NO_MONTH,.has_need = q.has_need,.need = q.need,.unfiltered_excl = q.unfiltered_excl}, &all, &exact))
		{
			*inexact |= !exact;
			return false;
		}
		*inexact |= !exact;
		if (!all.has_time)
		{
			sift_scube_free(&all);
			return false;
		}
		if (!w->has_lo)
			first = sift_scope_month_of(all.time_min);
		if (w->hi_max)
			last = sift_scope_month_of(all.time_max);
		sift_scube_free(&all);
		if ((int64) last - first >= MONTH_WINDOW_MAX)
		{
			*inexact = true;
			return false;
		}
	}
	count = (!w->has_lo || w->hi_max) && sc->nchanged == 0 ?
		sift_scope_months_live(&sc->meta, root != NULL ? root : &(SiftScopeL2Root) {.scope_key = key}, &sc->entity, &months) :
		(uint32) Max((int64) last - first + 1, 0);

	for (uint32 i = 0; i < count; i++)
	{
		const int32 m = months != NULL ? months[i] : first + (int32) i;
		SiftScopeCubeAcc c;

		if (m < first || m > last || !sift_f2_scope_window_month_cube(sc, key, q, w, m, any ? &c : out, inexact))
			continue;
		if (sift_f2_scope_flat_need(&q))
			sift_scube_flatten_leaves(any ? &c : out);
		if (any)
		{
			sift_scube_merge(out, &c, NULL);
			sift_scube_free(&c);
		}
		any = true;
	}
	if (months != NULL)
		pfree(months);
	return any;
}

static inline bool
bucket_datum_eq(Oid month_type, Datum a, Datum b)
{
	return month_type == DATEOID ? DatumGetDateADT(a) == DatumGetDateADT(b) : DatumGetInt64(a) == DatumGetInt64(b);
}

static bool
read_days_or_weeks(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeL2Root *root, int64 key,
				   SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w, ScopeTimeGrain grain,
				   SiftScopeEmitBucket emit, void *arg, bool *inexact)
{
	SiftF2ScopeParts *p = sc->entity.arg;
	const SiftScopeMeta *m = &sc->meta;
	const int64 safe_min = INT64CONST(-200000000000000000);
	const int64 safe_max = INT64CONST(9000000000000000000);
	uint32		key_ord;
	int32	   *months = NULL;
	uint32		nm;
	int64		c_lo = w->lo,
				c_hi = w->hi;
	int32		d_lo,
				d_hi;
	uint64		in_days = 0;
	uint64		all_rows = 0;
	bool		have_all = false;
	const bool	group_emit = (grain == SCOPE_GRAIN_WEEK || sp->month_shifted);

	if (w->empty)
		return true;
	if (q.distinct || sp->dim_mask != 0 || sc->nchanged > 0 || p->need_summary_excl || m->hdr.time_leaf < 0 || m->dayblocks.len == 0)
		return false;
	if (!w->ranged || !w->has_lo || w->hi_max)
	{
		SiftScopeCubeAcc all;
		bool		exact = true;

		q.month = SIFT_SCOPE_NO_MONTH;
		if (!sift_f2_scope_key_cube(sc, key, &q, &all, &exact))
		{
			if (!exact)
				*inexact = true;
			return exact;
		}
		all_rows = all.row_count;
		have_all = true;
		if (!all.has_time)
		{
			sift_scube_free(&all);
			return !w->ranged ? (all_rows == 0) : true;
		}
		if (!w->ranged || !w->has_lo)
			c_lo = all.time_min >= safe_min ? sift_scope_day_start(sift_scope_day_of(all.time_min)) : all.time_min;
		if (!w->ranged || w->hi_max)
			c_hi = all.time_max <= safe_max ? sift_scope_day_end(sift_scope_day_of(all.time_max)) : PG_INT64_MAX;
		sift_scube_free(&all);
	}
	if (c_lo < safe_min || c_hi > safe_max)
		return false;
	if (c_lo >= c_hi)
		return true;
	d_lo = sift_scope_day_of(c_lo);
	d_hi = sift_scope_day_of(c_hi - 1);
	if ((int64) d_hi - d_lo > SIFT_SCOPE_DAY_GROUP_MAX)
		return false;
	if (sp->time_type == DATEOID && sp->month_utc)
	{
		if (grain == SCOPE_GRAIN_WEEK)
		{
			for (int32 wk = sift_scope_week_day(d_lo); wk <= sift_scope_week_day(d_hi); wk += 7)
				if (!sift_f2_scope_date_utc_bucket_safe(SCOPE_GRAIN_WEEK, wk))
				{
					*inexact = true;
					return false;
				}
		}
		else
			for (int32 d = d_lo; d <= d_hi; d++)
				if (!sift_f2_scope_date_utc_bucket_safe(SCOPE_GRAIN_DAY, d))
				{
					*inexact = true;
					return false;
				}
	}
	key_ord = root != NULL ? sift_scope_root_ordinal(m, root) : UINT32_MAX;
	nm = sift_f2_scope_key_months(sc, root, key, &q, w, &months, inexact);
	if (*inexact)
		return false;
	{
		const SiftScopeSpan span = {.lo = sift_scope_day_start(d_lo),.hi = sift_scope_day_end(d_hi)};
		const uint32 nd = (uint32) (d_hi - d_lo + 1);
		SiftF2sSink gone = sift_f2s_sink_days(p->sc, d_lo, nd),
					added = sift_f2s_sink_days(p->sc, d_lo, nd);
		SiftScopeCubeAcc *day = palloc(2 * 31 * sizeof(SiftScopeCubeAcc));
		bool	   *has = palloc0(2 * 31 * sizeof(bool));
		bool		ok = !p->any_dirty || sift_f2s_gone_sink(p, key, span, &gone) != SIFT_GONE_ABORT;
		bool		has_pend = false;
		Datum		pend_datum = (Datum) 0;
		int32		pend_bucket = 0;
		SiftScopeCubeAcc pend_acc = {0};

		if (ok && sc->entity.added_cube != NULL)
			sift_f2s_rowset_sink(p, p->added, key, span, &added);
		for (uint32 i = 0; ok && i < nm; i++)
		{
			const int32 lo = Max(sift_scope_day_of(sift_scope_month_start(months[i])), d_lo);
			const int32 hi = Min(sift_scope_day_of(sift_scope_month_end(months[i]) - 1), d_hi);

			CHECK_FOR_INTERRUPTS();
			ok = lo > hi || key_ord == UINT32_MAX ||
				(sift_scope_key_days_cubes(m, key_ord, lo, hi, day, has) &&
				 (!q.unfiltered_excl || m->excl.len == 0 || sift_scope_excl_days_cubes(m, key_ord, lo, hi, day + 31, has + 31)));
			for (int32 d = lo; ok && d <= hi; d++)
			{
				const int64 ds = sift_scope_day_start(d),
							de = sift_scope_day_end(d);
				SiftScopeCubeAcc acc;
				bool		have = false;

				if (w->ranged && (ds < c_lo || de > c_hi))
				{
					have = sift_f2_scope_window_cube(sc, key, &q, Max(c_lo, ds), Min(c_hi, de), &acc);
					if (have)
						sift_scube_flatten_leaves(&acc);
				}
				else
				{
					take_day(&acc, &have, &day[d - lo], &has[d - lo]);
					take_day(&acc, &have, &day[31 + d - lo], &has[31 + d - lo]);
					ok = day_overlay(&acc, &have, &q, sift_f2s_sink_take(&gone, d), sift_f2s_sink_take(&added, d));
				}
				if (ok && have && acc.row_count > 0)
				{
					in_days += acc.row_count;
					if (group_emit)
					{
						const int32 bk = grain == SCOPE_GRAIN_WEEK ? sift_scope_week_day(d) : d;

						if (!sift_f2_scope_bucket_ok(sp, grain, bk))
						{
							*inexact = true;
							ok = false;
						}
						else
						{
							const Datum out_datum = sp->month_shifted ? sift_f2_scope_bucket_datum(sp, grain, bk) : (Datum) 0;
							const bool	same = has_pend && (sp->month_shifted ? bucket_datum_eq(sp->month_type, out_datum, pend_datum) : bk == pend_bucket);

							if (same)
							{
								sift_scube_flatten_leaves(&acc);
								sift_scube_merge(&pend_acc, &acc, NULL);
							}
							else
							{
								if (has_pend)
								{
									emit(arg, &pend_acc, key, pend_bucket);
									sift_scube_free(&pend_acc);
								}
								sift_scube_flatten_leaves(&acc);
								pend_acc = acc;
								pend_datum = out_datum;
								pend_bucket = bk;
								has_pend = true;
								have = false;
							}
						}
					}
					else
						emit(arg, &acc, key, d);
				}
				if (have)
					sift_scube_free(&acc);
			}
			for (int32 d = 0; d < 2 * 31; d++)
				if (has[d])
					sift_scube_free(&day[d]);
			memset(has, 0, 2 * 31 * sizeof(bool));
		}
		if (has_pend)
		{
			if (ok)
				emit(arg, &pend_acc, key, pend_bucket);
			sift_scube_free(&pend_acc);
		}
		sift_f2s_sink_free(&gone);
		sift_f2s_sink_free(&added);
		pfree(day);
		pfree(has);
		if (months != NULL)
			pfree(months);
		if (!ok)
			return false;
	}
	if (!w->ranged && have_all)
		return in_days == all_rows;
	return true;
}

bool
sift_f2_scope_read_days(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeL2Root *root, int64 key,
						SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w,
						SiftScopeEmitBucket emit, void *arg, bool *inexact)
{
	return read_days_or_weeks(sc, sp, root, key, q, w, SCOPE_GRAIN_DAY, emit, arg, inexact);
}

extern bool sift_f2_scope_read_weeks(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeL2Root *root, int64 key,
									 SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w,
									 SiftScopeEmitBucket emit, void *arg, bool *inexact);

bool
sift_f2_scope_read_weeks(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeL2Root *root, int64 key,
						 SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w,
						 SiftScopeEmitBucket emit, void *arg, bool *inexact)
{
	return read_days_or_weeks(sc, sp, root, key, q, w, SCOPE_GRAIN_WEEK, emit, arg, inexact);
}
