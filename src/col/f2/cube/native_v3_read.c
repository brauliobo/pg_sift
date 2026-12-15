/*
 * col/f2/cube/native_v3_read.c - Format 2.3 on-demand partition cube readers
 * over SEC_SCOPE_KEY_PART_ROUTE (0x0422) and SEC_SCOPE_PART_CUBES (0x041D).
 */
/* check-memory: allow-allocs per-key partition cube merge buffers follow query key */
#include "core/host.h"

#include "core/bounds.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/part_contrib.h"

typedef bool (*V3BlobCb) (const SiftScopeMeta *m, const ScopeKeyPartEntry *e,
						  const SiftScopePartContribBlobHdr *bh, uint64 payload_off,
						  const SiftScopePartContribBounds *bounds, void *arg);

static void
v3_merge_cube_acc(SiftScopeCubeAcc *dst, bool *have, const SiftScopeCubeAcc *src)
{
	if (!*have)
	{
		sift_scube_init(dst, src->shape);
		*have = true;
	}
	sift_scube_merge(dst, src, NULL);
}

static bool
v3_foreach_key_blob_bounds(const SiftScopeMeta *m, uint32 key_ord,
						   bool filter_months, int32 lo_month, int32 hi_month,
						   V3BlobCb cb, void *arg)
{
	ScopeKeyPartRouteHdr hdr;
	uint32		lo = 0,
				hi = 0;

	sift_phase_visit(sift_resource_id(scope_native_v3, foreach_key_blob_visits, count));

	if (!sift_v3_route_read_hdr(m, &hdr))
		return false;
	sift_v3_route_key_range(m, &hdr, key_ord, &lo, &hi);
	for (uint32 i = lo; i < hi; i++)
	{
		ScopeKeyPartEntry e;
		SiftScopePartContribBlobHdr bh;
		SiftScopePartContribBounds bounds;
		const SiftScopePartContribBounds *bp = NULL;
		uint32		hsize;

		sift_scope_bytes_read(&m->key_part_route, hdr.entries_off + (uint64) i * sizeof(e), sizeof(e), &e);
		if (e.cube_len < sizeof(bh) || !sift_scope_bytes_fit(&m->part_cubes, e.cube_off, e.cube_len))
			return false;
		sift_scope_bytes_read(&m->part_cubes, e.cube_off, sizeof(bh), &bh);
		hsize = sift_pcontrib_hdr_size(&bh);
		if (e.cube_len < hsize ||
			(uint64) hsize + bh.all_len + bh.months_len + bh.days_len + bh.excl_len != e.cube_len)
			return false;
		if (bh.flags & SIFT_PCONTRIB_FLAG_BOUNDS)
		{
			sift_scope_bytes_read(&m->part_cubes, e.cube_off + sizeof(bh), sizeof(bounds), &bounds);
			if (bounds.sub_span_bytes != bh.months_len + bh.days_len)
				return false;
			bp = &bounds;
			if (filter_months && bounds.min_month <= bounds.max_month &&
				(bounds.max_month < lo_month || bounds.min_month > hi_month))
				continue;
		}
		if (!cb(m, &e, &bh, e.cube_off + hsize, bp, arg))
			return false;
	}
	return true;
}

static bool
v3_foreach_key_blob(const SiftScopeMeta *m, uint32 key_ord, V3BlobCb cb, void *arg)
{
	return v3_foreach_key_blob_bounds(m, key_ord, false, 0, 0, cb, arg);
}

static bool
v3_blob_month_cube(const char *months_bytes, uint32 months_len, uint32 nmonths,
				   int32 want_key, bool by_year, bool distinct, bool dim_bins,
				   SiftScopeCubeAcc *out, bool *have)
{
	uint32		pos = 0;

	sift_phase_visit(sift_resource_id(scope_native_v3, blob_month_cube_visits, count));

	for (uint32 i = 0; i < nmonths; i++)
	{
		int32		mid;
		uint32		clen;

		if (pos + sizeof(mid) + sizeof(clen) > months_len)
			return false;
		memcpy(&mid, months_bytes + pos, sizeof(mid));
		pos += sizeof(mid);
		memcpy(&clen, months_bytes + pos, sizeof(clen));
		pos += sizeof(clen);
		if (pos + clen > months_len)
			return false;
		if (by_year ? (sift_scope_year_of(mid) == want_key) : (want_key == SIFT_SCOPE_NO_MONTH || mid == want_key))
		{
			SiftScopeCubeAcc mc;

			if (!sift_scube_read_needs(&(SiftScopeSection) {.p = months_bytes + pos, .len = clen},
									   0, clen, distinct, dim_bins, &mc))
				return false;
			v3_merge_cube_acc(out, have, &mc);
			sift_scube_free(&mc);
		}
		pos += clen;
	}
	return pos == months_len;
}

typedef struct V3CubeCtx
{
	int32		want;
	bool		by_year;
	bool		distinct;
	bool		dim_bins;
	SiftScopeCubeAcc *out;
	bool		have;
} V3CubeCtx;

static bool
v3_key_cube_cb(const SiftScopeMeta *m, const ScopeKeyPartEntry *e,
			   const SiftScopePartContribBlobHdr *bh, uint64 payload_off,
			   const SiftScopePartContribBounds *bounds, void *arg)
{
	V3CubeCtx  *ctx = arg;

	(void) e;
	(void) bounds;
	if (!ctx->by_year && ctx->want == SIFT_SCOPE_NO_MONTH && bh->all_len > 0)
	{
		SiftScopeCubeAcc c;

		if (!sift_scube_read_needs(&m->part_cubes, payload_off, bh->all_len,
								   ctx->distinct, ctx->dim_bins, &c))
			return false;
		v3_merge_cube_acc(ctx->out, &ctx->have, &c);
		sift_scube_free(&c);
		return true;
	}
	if (bh->months_len == 0)
		return true;
	{
		char	   *owned = NULL;
		const char *mb = sift_scope_bytes_view(&m->part_cubes, payload_off + bh->all_len,
											   bh->months_len, &owned);
		const bool	ok = v3_blob_month_cube(mb, bh->months_len, bh->nmonths, ctx->want, ctx->by_year,
											ctx->distinct, ctx->dim_bins, ctx->out, &ctx->have);

		if (owned != NULL)
			pfree(owned);
		return ok;
	}
}

bool
sift_v3_key_cube_needs(const SiftScopeMeta *m, uint32 key_ord, int32 month,
					   bool distinct, bool dim_bins, SiftScopeCubeAcc *out)
{
	V3CubeCtx	ctx = {.want = month, .by_year = false, .distinct = distinct, .dim_bins = dim_bins, .out = out};
	const bool	filt = month != SIFT_SCOPE_NO_MONTH;

	sift_phase_visit(sift_resource_id(scope_native_v3, key_cube_merge_visits, count));
	if (!v3_foreach_key_blob_bounds(m, key_ord, filt, month, month, v3_key_cube_cb, &ctx))
	{
		if (ctx.have)
			sift_scube_free(out);
		return false;
	}
	return ctx.have;
}

bool
sift_v3_key_year_cube(const SiftScopeMeta *m, uint32 key_ord, int32 year,
					  bool distinct, SiftScopeCubeAcc *out)
{
	V3CubeCtx	ctx = {.want = year, .by_year = true, .distinct = distinct, .dim_bins = true, .out = out};
	const int32 lo_m = (year - 2000) * 12;
	const int32 hi_m = lo_m + 11;

	if (!v3_foreach_key_blob_bounds(m, key_ord, true, lo_m, hi_m, v3_key_cube_cb, &ctx))
	{
		if (ctx.have)
			sift_scube_free(out);
		return false;
	}
	return ctx.have;
}

typedef struct V3ExclCtx
{
	SiftScopeCubeAcc *all;
	bool	   *have_all;
	SiftScopeMonthTable *months;
	SiftScopeDayTable *days;
} V3ExclCtx;

static bool
v3_excl_or_days_cb(const SiftScopeMeta *m, const ScopeKeyPartEntry *e,
				   const SiftScopePartContribBlobHdr *bh, uint64 payload_off,
				   const SiftScopePartContribBounds *bounds, void *arg)
{
	V3ExclCtx  *ctx = arg;

	(void) e;
	(void) bounds;
	if (bh->excl_len == 0)
		return true;
	{
		char	   *owned = NULL;
		const uint64 off = payload_off + bh->all_len + bh->months_len + bh->days_len;
		const char *eb = sift_scope_bytes_view(&m->part_cubes, off, bh->excl_len, &owned);
		SiftScopeCubeAcc ea;
		SiftScopeMonthTable em;
		SiftScopeDayTable ed;
		SiftScopeMonthTable *mp = ctx->months != NULL ? ctx->months : &em;
		SiftScopeDayTable *dp = ctx->days != NULL ? ctx->days : &ed;
		bool		ok;

		if (ctx->months == NULL)
			sift_smonth_init(&em);
		if (ctx->days == NULL)
			sift_sday_init(&ed);
		ok = sift_l1_excl_fold(eb, bh->excl_len, &ea, mp, dp);
		if (owned != NULL)
			pfree(owned);
		if (ctx->months == NULL)
			sift_smonth_free(&em);
		if (ctx->days == NULL)
			sift_sday_free(&ed);
		if (!ok)
			return false;
		if (ctx->all != NULL)
			v3_merge_cube_acc(ctx->all, ctx->have_all, &ea);
		sift_scube_free(&ea);
		return true;
	}
}

static bool
v3_days_scan(const SiftScopeMeta *m, uint32 key_ord, bool excl_mode,
			 int32 lo_day, int32 hi_day, SiftScopeCubeAcc *single_out,
			 SiftScopeCubeAcc *day_arr, bool *has_arr)
{
	SiftScopeDayTable days;
	SiftScopeL2Root scratch;
	const SiftScopeL2Root *r = sift_scope_root_at(m, key_ord, &scratch);
	bool		have = false;

	if (lo_day > hi_day)
		return day_arr != NULL;
	sift_phase_visit(sift_resource_id(scope_native_v3, days_scan_visits, count));
	sift_sday_init(&days);
	for (uint32 i = 0; i < r->l1_count; i++)
	{
		SiftScopeL1Node node;
		const SiftScopeL1Node *nd = sift_scope_node_at(m, r->l1_first + i, &node);

		if (!sift_scope_fold_node_days(m, nd, excl_mode, &days))
		{
			sift_sday_free(&days);
			return false;
		}
	}
	for (uint32 i = 0; i < days.n; i++)
	{
		const SiftScopeDayEntry *de = &days.e[i];

		if (de->day_id < lo_day || de->day_id > hi_day || de->row_count == 0)
			continue;
		{
			const SiftScopeShape cshape = {
				.nmeas = days.shape.nmeas, .float_meas = days.shape.float_meas,
				.bin_meas = days.shape.bin_meas, .minmax = days.shape.minmax
			};
			SiftScopeLeafAgg leaf[SIFT_SCOPE_MEAS_CAP];
			SiftScopeCubeAcc acc = {
				.shape = cshape, .row_count = de->row_count, .has_time = de->has_time,
				.time_min = de->time_min, .time_max = de->time_max, .time_nn = de->time_nn,
				.time_min_cnt = de->time_min_cnt, .time_max_cnt = de->time_max_cnt,
				.leaf = leaf
			};

			if (cshape.nmeas > 0)
				memcpy(leaf, days.meas + (Size) de->slot * cshape.nmeas, (Size) cshape.nmeas * sizeof(*leaf));
			if (day_arr != NULL)
				v3_merge_cube_acc(&day_arr[de->day_id - lo_day], &has_arr[de->day_id - lo_day], &acc);
			else
				v3_merge_cube_acc(single_out, &have, &acc);
		}
	}
	sift_sday_free(&days);
	return day_arr != NULL ? true : have;
}

bool
sift_v3_key_dayrange_cube(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *out)
{
	return v3_days_scan(m, key_ord, false, lo_day, hi_day, out, NULL, NULL);
}

bool
sift_v3_key_days_cubes(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *day, bool *has)
{
	return v3_days_scan(m, key_ord, false, lo_day, hi_day, NULL, day, has);
}

bool
sift_v3_excl_dayrange_cube(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *out)
{
	return v3_days_scan(m, key_ord, true, lo_day, hi_day, out, NULL, NULL);
}

bool
sift_v3_excl_days_cubes(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *day, bool *has)
{
	return v3_days_scan(m, key_ord, true, lo_day, hi_day, NULL, day, has);
}

static bool
v3_collect_excl_months(const SiftScopeMeta *m, uint32 key_ord, SiftScopeMonthTable *months)
{
	V3ExclCtx	ctx = {.months = months};

	sift_smonth_init(months);
	if (v3_foreach_key_blob(m, key_ord, v3_excl_or_days_cb, &ctx))
		return true;
	sift_smonth_free(months);
	return false;
}

bool
sift_v3_excl_cube(const SiftScopeMeta *m, uint32 key_ord, int32 month, bool distinct, SiftScopeCubeAcc *out)
{
	SiftScopeMonthTable months;
	bool		have = false;

	(void) distinct;
	sift_phase_visit(sift_resource_id(scope_native_v3, excl_cube_visits, count));
	if (month == SIFT_SCOPE_NO_MONTH)
	{
		V3ExclCtx	ctx = {.all = out, .have_all = &have};
		const bool	ok = v3_foreach_key_blob(m, key_ord, v3_excl_or_days_cb, &ctx);

		if (!ok && have)
			sift_scube_free(out);
		return ok && have;
	}
	if (!v3_collect_excl_months(m, key_ord, &months))
		return false;
	for (uint32 i = 0; i < months.n; i++)
		if (months.e[i].month_id == month && months.e[i].cube.row_count > 0)
		{
			v3_merge_cube_acc(out, &have, &months.e[i].cube);
			break;
		}
	sift_smonth_free(&months);
	return have;
}

bool
sift_v3_excl_year_cube(const SiftScopeMeta *m, uint32 key_ord, int32 year,
					   bool distinct, SiftScopeCubeAcc *out)
{
	SiftScopeMonthTable months;
	bool		have = false;

	(void) distinct;
	sift_phase_visit(sift_resource_id(scope_native_v3, excl_year_cube_visits, count));
	if (!v3_collect_excl_months(m, key_ord, &months))
		return false;
	for (uint32 i = 0; i < months.n; i++)
		if (sift_scope_year_of(months.e[i].month_id) == year && months.e[i].cube.row_count > 0)
			v3_merge_cube_acc(out, &have, &months.e[i].cube);
	sift_smonth_free(&months);
	return have;
}

typedef struct V3MonthsCtx
{
	int32	   *ids;
	uint32		n;
	uint32		cap;
} V3MonthsCtx;

static bool
v3_key_months_cb(const SiftScopeMeta *m, const ScopeKeyPartEntry *e,
				 const SiftScopePartContribBlobHdr *bh, uint64 payload_off,
				 const SiftScopePartContribBounds *bounds, void *arg)
{
	V3MonthsCtx *ctx = arg;
	char	   *owned = NULL;
	const char *mb;
	uint32		pos = 0;

	(void) e;
	(void) bounds;
	if (bh->months_len == 0)
		return true;
	mb = sift_scope_bytes_view(&m->part_cubes, payload_off + bh->all_len, bh->months_len, &owned);
	for (uint32 i = 0; i < bh->nmonths; i++)
	{
		int32		mid;
		uint32		clen;

		if (pos + sizeof(mid) + sizeof(clen) > bh->months_len)
		{
			if (owned != NULL)
				pfree(owned);
			return false;
		}
		memcpy(&mid, mb + pos, sizeof(mid));
		pos += sizeof(mid);
		memcpy(&clen, mb + pos, sizeof(clen));
		pos += sizeof(clen);
		if (pos + clen > bh->months_len)
		{
			if (owned != NULL)
				pfree(owned);
			return false;
		}
		if (ctx->n == ctx->cap)
			ctx->ids = sift_scope_grow_array(ctx->ids, &ctx->cap, sizeof(int32), "v3 key months");
		ctx->ids[ctx->n++] = mid;
		pos += clen;
	}
	if (owned != NULL)
		pfree(owned);
	return pos == bh->months_len;
}

uint32
sift_v3_key_months(const SiftScopeMeta *m, uint32 key_ord, int32 **months_out)
{
	V3MonthsCtx ctx = {0};
	uint32		u = 0;

	*months_out = NULL;
	if (!v3_foreach_key_blob(m, key_ord, v3_key_months_cb, &ctx) || ctx.n == 0)
	{
		if (ctx.ids != NULL)
			pfree(ctx.ids);
		return 0;
	}
	qsort(ctx.ids, ctx.n, sizeof(int32), sift_cmp_i32);
	for (uint32 i = 0; i < ctx.n; i++)
		if (i == 0 || ctx.ids[i] != ctx.ids[i - 1])
			ctx.ids[u++] = ctx.ids[i];
	*months_out = ctx.ids;
	return u;
}

uint32
sift_v3_excl_months(const SiftScopeMeta *m, uint32 key_ord, int32 **months_out)
{
	SiftScopeMonthTable months;
	int32	   *out;
	uint32		n;

	*months_out = NULL;
	sift_phase_visit(sift_resource_id(scope_native_v3, excl_months_visits, count));
	if (!v3_collect_excl_months(m, key_ord, &months))
		return 0;
	if (months.n == 0)
	{
		sift_smonth_free(&months);
		return 0;
	}
	sift_smonth_sort(&months);
	out = palloc(sizeof(int32) * months.n);
	for (uint32 i = 0; i < months.n; i++)
		out[i] = months.e[i].month_id;
	*months_out = out;
	n = months.n;
	sift_smonth_free(&months);
	return n;
}

void
sift_v3_contrib_span(const SiftScopeMeta *m, uint32 ord, const SiftScopeSection **blob_sec,
					 uint64 *dir_off, bool *is_v3, uint32 *lo, uint32 *hi)
{
	*lo = *hi = 0;
	*is_v3 = sift_scope_is_native_v3(m);
	if (*is_v3)
	{
		ScopeKeyPartRouteHdr rhdr;

		*blob_sec = &m->part_cubes;
		if (sift_v3_route_read_hdr(m, &rhdr))
		{
			*dir_off = rhdr.entries_off;
			sift_v3_route_key_range(m, &rhdr, ord, lo, hi);
		}
	}
	else
	{
		SiftScopePartContribHdr hdr;

		*blob_sec = &m->part_contrib;
		if (sift_pcontrib_read_hdr(&m->part_contrib, &hdr))
		{
			*dir_off = hdr.dir_off;
			sift_pcontrib_key_range(&m->part_contrib, &hdr, ord, lo, hi);
		}
	}
}

void
sift_v3_contrib_entry_at(const SiftScopeMeta *m, bool is_v3, uint64 dir_off, uint32 idx,
						 uint64 *part_id, uint64 *cube_off, uint32 *cube_len)
{
	if (is_v3)
	{
		ScopeKeyPartEntry e;

		sift_scope_bytes_read(&m->key_part_route, dir_off + (uint64) idx * sizeof(e), sizeof(e), &e);
		*part_id = e.partition_id;
		*cube_off = e.cube_off;
		*cube_len = e.cube_len;
	}
	else
	{
		SiftScopePartContribEntry e;

		sift_scope_bytes_read(&m->part_contrib, dir_off + (uint64) idx * sizeof(e), sizeof(e), &e);
		*part_id = e.part_id;
		*cube_off = e.cube_off;
		*cube_len = e.cube_len;
	}
}

bool
sift_v3_load_cold(const SiftScopeMeta *old, const SiftScopeL2Root *r, uint32 old_ord,
				  const uint64 *dirty_parts, uint32 ndirty_parts, SiftScopeShape shape,
				  SiftScopeCubeAcc **kept_all, SiftScopeMonthTable **kept_months,
				  SiftScopeDayTable **kept_days, SiftKeyExcl **kept_excl)
{
	return sift_pcontrib_load_cold(old, r, old_ord, dirty_parts, ndirty_parts, shape,
								   kept_all, kept_months, kept_days, kept_excl);
}
