/*
 * col/f2/cube/dayblock.c - daily summary buckets (SiftScopeDayTable), yearly rollups (SiftScopeYearTable),
 * and packed per-(key, month) LZ4 DayBlocks (SEC_SCOPE_DAYBLOCKS). Portable (core/host.h only).
 */
/* check-memory: allow-allocs day/year accumulators are bounded by build memory budget and flushed/spilled */
#include "core/host.h"

#include "core/cmp.h"
#include "col/compress.h"
#include "col/f2/cube/dayblock_int.h"
#include "col/f2/cube/opt_stream.h"

#define SDAY_SORTED_MAX			16


bool		sift_test_scope_force_dense = false;

static inline int64
floor_div64(int64 a, int64 b)
{
	int64		q = a / b;

	return (a % b != 0 && ((a < 0) != (b < 0))) ? q - 1 : q;
}

int32
sift_scope_day_of(int64 ts)
{
	return (int32) floor_div64(ts, SIFT_AGG_USECS_PER_DAY);
}

int64
sift_scope_day_start(int32 day_id)
{
	if (day_id <= sift_scope_day_of(PG_INT64_MIN))
		return PG_INT64_MIN;
	if (day_id >= sift_scope_day_of(PG_INT64_MAX))
		return PG_INT64_MAX;
	return (int64) day_id * SIFT_AGG_USECS_PER_DAY;
}

int64
sift_scope_day_end(int32 day_id)
{
	if (day_id < sift_scope_day_of(PG_INT64_MIN))
		return PG_INT64_MIN;
	if (day_id >= sift_scope_day_of(PG_INT64_MAX))
		return PG_INT64_MAX;
	return ((int64) day_id + 1) * SIFT_AGG_USECS_PER_DAY;
}

static inline bool
day_time_in_range(int64 ts)
{
	return ts >= PG_INT64_MIN + 40 * SIFT_AGG_USECS_PER_DAY &&
		ts <= PG_INT64_MAX - 40 * SIFT_AGG_USECS_PER_DAY;
}

bool
sift_day_time_ok(int64 ts)
{
	return day_time_in_range(ts);
}

int32
sift_scope_year_of(int32 month_id)
{
	return 2000 + (int32) floor_div64(month_id, 12);
}

int64
sift_scope_month_start(int32 month_id)
{
	return month_id >= sift_scope_month_of(PG_INT64_MAX) ? PG_INT64_MAX : sift_scope_month_first(month_id);
}

int64
sift_scope_month_end(int32 month_id)
{
	return month_id >= sift_scope_month_of(PG_INT64_MAX) ? PG_INT64_MAX : sift_scope_month_first(month_id + 1);
}

int64
sift_scope_year_start(int32 year)
{
	return sift_scope_month_start((year - 2000) * 12);
}

int64
sift_scope_year_end(int32 year)
{
	return sift_scope_month_end((year - 2000) * 12 + 11);
}

/* ---------------------------------------------------------------------------
 * 1. Day table accumulator (compact: header + nmeas SiftScopeLeafAgg per day)
 * ------------------------------------------------------------------------- */

void
sift_sday_init(SiftScopeDayTable *t)
{
	memset(t, 0, sizeof(*t));
}

void
sift_sday_clear(SiftScopeDayTable *t)
{
	t->n = t->last = 0;
	t->unsorted = false;
	t->bytes = (Size) t->cap * (sizeof(*t->e) + (Size) t->shape.nmeas * sizeof(SiftScopeLeafAgg));
}

void
sift_sday_free(SiftScopeDayTable *t)
{
	sift_sday_clear(t);
	if (t->e != NULL)
		pfree(t->e);
	if (t->meas != NULL)
		pfree(t->meas);
	if (t->ht != NULL)
		pfree(t->ht);
	memset(t, 0, sizeof(*t));
}

static int
day_cmp(const void *x, const void *y)
{
	const SiftScopeDayEntry *a = x,
			   *b = y;

	return a->day_id < b->day_id ? -1 : a->day_id > b->day_id;
}

void
sift_sday_sort(const SiftScopeDayTable *ct)
{
	SiftScopeDayTable *t = (SiftScopeDayTable *) ct;

	if (!t->unsorted)
		return;
	qsort(t->e, t->n, sizeof(*t->e), day_cmp);
	t->unsorted = false;
	t->last = 0;
}

static SiftScopeDayEntry *
sday_slot(SiftScopeDayTable *t, int32 day_id, SiftScopeShape shape)
{
	bool		found = false;
	uint32		at,
				slot;

	if (t->cap > 0 && shape.nmeas > t->shape.nmeas)
		sift_sday_widen(t, &shape);
	else if (t->n == 0 && t->cap == 0)
		t->shape = (SiftScopeShape) {.nmeas = shape.nmeas, .float_meas = shape.float_meas, .bin_meas = shape.bin_meas, .minmax = shape.minmax};
	if (t->last < t->n && t->e[t->last].day_id == day_id)
		return &t->e[t->last];
	if (t->unsorted)
	{
		int32		i = sift_idix_find(t->ht, t->ht_cap, t->e, sizeof(*t->e), day_id);

		found = i >= 0;
		at = found ? (uint32) i : t->n;
	}
	else
		at = sift_idix_search(t->e, sizeof(*t->e), t->n, day_id, &found);
	if (found)
	{
		t->last = at;
		return &t->e[at];
	}
	if (t->n == t->cap)
	{
		Size		stride = sizeof(*t->e) + (Size) t->shape.nmeas * sizeof(SiftScopeLeafAgg);
		Size		old = (Size) t->cap * stride;

		t->cap = t->cap == 0 ? 1 : (t->cap >= 256 ? t->cap + t->cap / 4 : t->cap * 2);
		t->e = t->e == NULL ? palloc(t->cap * sizeof(*t->e)) : repalloc(t->e, t->cap * sizeof(*t->e));
		if (t->shape.nmeas > 0)
		{
			Size		msz = (Size) t->cap * t->shape.nmeas * sizeof(SiftScopeLeafAgg);

			t->meas = t->meas == NULL ? palloc(msz) : repalloc(t->meas, msz);
		}
		t->bytes += (Size) t->cap * stride - old;
	}
	if (!t->unsorted && at < t->n && t->n >= SDAY_SORTED_MAX)
	{
		t->unsorted = true;
		sift_idix_rebuild(&t->ht, &t->ht_cap, t->e, sizeof(*t->e), t->n);
		at = t->n;
	}
	slot = t->n;
	if (!t->unsorted)
		memmove(&t->e[at + 1], &t->e[at], (t->n - at) * sizeof(*t->e));
	t->n++;
	t->e[at] = (SiftScopeDayEntry) {.day_id = day_id, .slot = slot};
	if (t->shape.nmeas > 0)
	{
		SiftScopeLeafAgg *leaf = t->meas + (Size) slot * t->shape.nmeas;

		memset(leaf, 0, (Size) t->shape.nmeas * sizeof(SiftScopeLeafAgg));
		for (uint32 m = 0; m < t->shape.nmeas; m++)
			leaf[m].zflags = (sift_mm_test(t->shape.float_meas, m) ? SIFT_SLA_FLOAT : 0) |
				(sift_mm_test(t->shape.bin_meas, m) ? SIFT_SLA_BINS : 0);
	}
	if (t->unsorted && t->n * 2 > t->ht_cap)
		sift_idix_rebuild(&t->ht, &t->ht_cap, t->e, sizeof(*t->e), t->n);
	else if (t->unsorted)
		sift_idix_note(t->ht, t->ht_cap, t->e, sizeof(*t->e), at);
	t->last = at;
	return &t->e[at];
}

static void
sday_add_leaf_row(SiftScopeDayTable *t, SiftScopeDayEntry *de, const SiftScopeRows *r, uint32 row, const double (*bin_cut)[2])
{
	SiftScopeLeafAgg *leaf = t->shape.nmeas > 0 ? t->meas + (Size) de->slot * t->shape.nmeas : NULL;

	for (uint32 m = 0; m < t->shape.nmeas; m++)
	{
		SiftScopeLeafAgg *l = &leaf[m];

		if (r->meas[m] == NULL || (r->meas_null[m] != NULL && r->meas_null[m][row] == SIFT_MEAS_ASIDE))
		{
			l->zflags |= SIFT_SLA_SKIP;
			continue;
		}
		if (r->meas_null[m] != NULL && r->meas_null[m][row])
		{
			l->nnull++;
			continue;
		}
		sift_scube_leaf_add_val(&t->shape, bin_cut, l, m, de->row_count == l->nnull, r->meas[m][row]);
	}
	{
		uint64		tnn = de->time_nn, tlo = de->time_min_cnt, thi = de->time_max_cnt;

		sift_time_add_one(&de->has_time, &de->time_min, &de->time_max, &tnn, &tlo, &thi, r->time[row]);
		de->time_nn = tnn <= UINT32_MAX ? (uint32) tnn : 0;
		de->time_min_cnt = tlo <= UINT32_MAX ? (uint32) tlo : 0;
		de->time_max_cnt = thi <= UINT32_MAX ? (uint32) thi : 0;
	}
	de->row_count++;
}

void
sift_sday_add_rows(SiftScopeDayTable *t, SiftScopeShape shape, const SiftScopeRows *r, const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map, const double (*bin_cut)[2])
{
	(void) map;
	if (r->time == NULL)
		return;
	for (uint32 i = 0; i < nsel; i++)
	{
		uint32		row = sel == NULL ? i : sel[i];
		SiftScopeDayEntry *de;

		if ((r->time_null != NULL && r->time_null[row]) || !day_time_in_range(r->time[row]))
			continue;
		de = sday_slot(t, sift_scope_day_of(r->time[row]), shape);
		sday_add_leaf_row(t, de, r, row, bin_cut);
	}
}

static void
sday_merge_leaves(SiftScopeDayTable *t, SiftScopeDayEntry *de, uint64 src_rows, bool src_has_time,
				  int64 src_tmin, int64 src_tmax, uint64 src_tnn, uint64 src_tmin_c, uint64 src_tmax_c,
				  const SiftScopeLeafAgg *src_leaf, uint32 src_nmeas)
{
	SiftScopeLeafAgg *leaf = t->shape.nmeas > 0 ? t->meas + (Size) de->slot * t->shape.nmeas : NULL;
	SiftScopeLeafAgg wide[SIFT_SCOPE_MEAS_CAP];

	if (src_nmeas < t->shape.nmeas)
	{
		if (src_nmeas > 0)
			memcpy(wide, src_leaf, (Size) src_nmeas * sizeof(*wide));
		sift_sday_null_leaves(&t->shape, wide, src_nmeas, src_rows);
		src_leaf = wide;
	}
	sift_scube_leaves_merge(&t->shape, leaf, de->row_count, src_leaf, src_rows);
	if (src_has_time)
	{
		uint64		tnn = de->time_nn, tlo = de->time_min_cnt, thi = de->time_max_cnt;

		sift_time_merge(&de->has_time, &de->time_min, &de->time_max, &tnn, &tlo, &thi,
						true, src_tmin, src_tmax, src_tnn, src_tmin_c, src_tmax_c);
		de->time_nn = tnn <= UINT32_MAX ? (uint32) tnn : 0;
		de->time_min_cnt = tlo <= UINT32_MAX ? (uint32) tlo : 0;
		de->time_max_cnt = thi <= UINT32_MAX ? (uint32) thi : 0;
	}
	de->row_count += src_rows;
}

/* A stored day cube merges into a table of its own shape, or of one with more or fewer measures: another shape is damage of the object */
static bool
sday_read_cube(const SiftScopeDayTable *t, const char *p, uint64 len, SiftScopeCubeAcc *cube)
{
	if (!sift_scube_read(p, (uint32) len, cube))
		return false;
	if (t->cap == 0 || sift_scope_shape_compatible(&t->shape, &cube->shape))
		return true;
	sift_scube_free(cube);
	return false;
}

void
sift_sday_merge_cube(SiftScopeDayTable *t, SiftScopeShape shape, int32 day_id, const SiftScopeCubeAcc *src, const SiftScopeDictMap *map)
{
	SiftScopeDayEntry *de = sday_slot(t, day_id, src->shape.nmeas > shape.nmeas ? src->shape : shape);

	(void) map;
	sday_merge_leaves(t, de, src->row_count, src->has_time, src->time_min, src->time_max,
					  src->time_nn, src->time_min_cnt, src->time_max_cnt, src->leaf, src->shape.nmeas);
}

void
sift_sday_merge(SiftScopeDayTable *dst, SiftScopeShape shape, const SiftScopeDayTable *src, const SiftScopeDictMap *map)
{
	(void) map;
	for (uint32 i = 0; i < src->n; i++)
	{
		const SiftScopeDayEntry *se = &src->e[i];
		SiftScopeDayEntry *de = sday_slot(dst, se->day_id, src->shape.nmeas > shape.nmeas ? src->shape : shape);
		const SiftScopeLeafAgg *sl = src->shape.nmeas > 0 ? src->meas + (Size) se->slot * src->shape.nmeas : NULL;

		sday_merge_leaves(dst, de, se->row_count, se->has_time, se->time_min, se->time_max,
						  se->time_nn, se->time_min_cnt, se->time_max_cnt, sl, src->shape.nmeas);
	}
}

Size
sift_sday_bytes(const SiftScopeDayTable *t)
{
	return t->bytes + (Size) t->ht_cap * sizeof(*t->ht);
}

void
sift_smonth_from_days(SiftScopeMonthTable *months, SiftScopeShape shape, const SiftScopeDayTable *days)
{
	SiftScopeShape cshape = {.nmeas = shape.nmeas, .float_meas = shape.float_meas, .bin_meas = shape.bin_meas, .minmax = shape.minmax};

	for (uint32 i = 0; i < days->n; i++)
	{
		const SiftScopeDayEntry *de = &days->e[i];
		SiftScopeLeafAgg leaf[SIFT_SCOPE_MEAS_CAP];
		SiftScopeCubeAcc acc = {.leaf = leaf};

		acc.shape = cshape;
		acc.row_count = de->row_count;
		acc.has_time = de->has_time;
		acc.time_min = de->time_min;
		acc.time_max = de->time_max;
		acc.time_nn = de->time_nn;
		acc.time_min_cnt = de->time_min_cnt;
		acc.time_max_cnt = de->time_max_cnt;
		if (shape.nmeas > 0)
			memcpy(acc.leaf, days->meas + (Size) de->slot * shape.nmeas, (Size) shape.nmeas * sizeof(SiftScopeLeafAgg));
		sift_smonth_merge_cube(months, cshape, sift_scope_month_of(sift_scope_day_start(de->day_id)), &acc, NULL);
	}
}

/* ---------------------------------------------------------------------------
 * 2. Yearly rollup table (day -> month -> year)
 * ------------------------------------------------------------------------- */

void
sift_syear_from_months(SiftScopeYearTable *y, SiftScopeShape shape, const SiftScopeMonthTable *months)
{
	memset(y, 0, sizeof(*y));
	sift_smonth_sort(months);
	for (uint32 i = 0; i < months->n; i++)
	{
		int32		yr = sift_scope_year_of(months->e[i].month_id);

		if (y->n == 0 || y->e[y->n - 1].year != yr)
		{
			if (y->n == y->cap)
			{
				y->cap = y->cap == 0 ? 4 : y->cap * 2;
				y->e = y->e == NULL ? palloc(y->cap * sizeof(*y->e)) : repalloc(y->e, y->cap * sizeof(*y->e));
			}
			y->e[y->n].year = yr;
			sift_scube_init(&y->e[y->n].cube, shape);
			y->n++;
		}
		sift_scube_merge(&y->e[y->n - 1].cube, &months->e[i].cube, NULL);
	}
}

void
sift_syear_free(SiftScopeYearTable *y)
{
	for (uint32 i = 0; i < y->n; i++)
		sift_scube_free(&y->e[i].cube);
	if (y->e != NULL)
		pfree(y->e);
	memset(y, 0, sizeof(*y));
}

/* ---------------------------------------------------------------------------
 * 3. Packed DayBlock wire serialization & query merge
 * ------------------------------------------------------------------------- */

void
sift_dayblock_compress_buf(const StringInfoData *raw, char **packed_out, Size *clen_out)
{
	*packed_out = NULL;
	*clen_out = 0;
	if (raw->len >= 128 && sift_scope_inner_lz4())
	{
		Size		cap = sift_colz_bound(SIFT_CC_ALG_LZ4, raw->len);
		char	   *p = palloc(cap);
		Size		cl = sift_colz_compress(SIFT_CC_ALG_LZ4, 0, raw->data, raw->len, p, cap);

		if (cl > 0 && cl < (Size) raw->len)
		{
			*packed_out = p;
			*clen_out = cl;
			return;
		}
		pfree(p);
	}
}

void
sift_sday_write_cube(const SiftScopeDayTable *t, uint32 idx, StringInfo out)
{
	const SiftScopeDayEntry *de = &t->e[idx];
	SiftScopeLeafAgg leaf[SIFT_SCOPE_MEAS_CAP];
	SiftScopeCubeAcc acc = {.leaf = leaf};

	acc.shape = (SiftScopeShape) {.nmeas = t->shape.nmeas, .float_meas = t->shape.float_meas, .bin_meas = t->shape.bin_meas, .minmax = t->shape.minmax};
	acc.row_count = de->row_count;
	acc.has_time = de->has_time;
	acc.time_min = de->time_min;
	acc.time_max = de->time_max;
	acc.time_nn = de->time_nn;
	acc.time_min_cnt = de->time_min_cnt;
	acc.time_max_cnt = de->time_max_cnt;
	if (t->shape.nmeas > 0)
		memcpy(acc.leaf, t->meas + (Size) de->slot * t->shape.nmeas, (Size) t->shape.nmeas * sizeof(SiftScopeLeafAgg));
	sift_scube_write_opt(out, &acc, NULL);
}

/* Pack all days in [start, start + nentries) belonging to (key_ord, month_id) into 1 DayBlock (costed sparse vs dense) */
void
sift_dayblock_pack_month(uint32 key_ord, int32 month_id, const SiftScopeDayTable *dt, uint32 start, uint32 nentries,
						 SiftScopeWrite *out, uint64 base, SiftScopeDayBlockEntry *entry)
{
	const int32 mstart_day = sift_scope_day_of(sift_scope_month_start(month_id));
	StringInfoData dense_raw;
	uint32		mask = 0;
	Size		dense_clen = 0;
	char	   *dense_packed = NULL;
	Size		dense_stored;
	bool		use_sparse = false;
	StringInfoData sp_raw = {0};
	Size		sp_clen = 0;
	char	   *sp_packed = NULL;
	Size		sp_stored = 0;

	initStringInfo(&dense_raw);
	for (uint32 i = 0; i < nentries; i++)
	{
		const SiftScopeDayEntry *de = &dt->e[start + i];
		const int32 d = de->day_id - mstart_day;
		StringInfoData cb;

		SIFT_INVARIANT(d >= 0 && d < 31, "dayblock: day %d outside month %d", de->day_id, month_id);
		mask |= UINT32_C(1) << d;
		initStringInfo(&cb);
		sift_sday_write_cube(dt, start + i, &cb);
		wire_put_var(&dense_raw, cb.len);
		appendBinaryStringInfo(&dense_raw, cb.data, cb.len);
		pfree(cb.data);
	}
	sift_dayblock_compress_buf(&dense_raw, &dense_packed, &dense_clen);
	dense_stored = dense_packed != NULL ? dense_clen : (Size) dense_raw.len;

	if (!sift_test_scope_force_dense && nentries > 0)
	{
		uint8		vf = sift_dayblock_sparse_analyze(dt, start, nentries);

		initStringInfo(&sp_raw);
		sift_dayblock_sparse_write_header(&sp_raw, &dt->shape, vf);
		for (uint32 i = 0; i < nentries; i++)
			sift_dayblock_sparse_write_day(&sp_raw, dt, start + i, vf);
		sift_dayblock_compress_buf(&sp_raw, &sp_packed, &sp_clen);
		sp_stored = sp_packed != NULL ? sp_clen : (Size) sp_raw.len;
		if (sp_stored < dense_stored)
			use_sparse = true;
	}

	*entry = (SiftScopeDayBlockEntry) {
		.key_ord = key_ord,
		.month_id = month_id,
		.day_mask = mask,
		.off = out->len - base
	};
	if (use_sparse)
	{
		entry->raw_len = (uint32) sp_raw.len;
		entry->flags = SIFT_DAYBLOCK_SPARSE | (sp_packed != NULL ? SIFT_DAYBLOCK_LZ4 : 0);
		entry->len = (uint32) sp_stored;
		sift_scope_write(out, sp_packed != NULL ? sp_packed : sp_raw.data, (uint64) sp_stored);
	}
	else
	{
		entry->raw_len = (uint32) dense_raw.len;
		entry->flags = dense_packed != NULL ? SIFT_DAYBLOCK_LZ4 : 0;
		entry->len = (uint32) dense_stored;
		sift_scope_write(out, dense_packed != NULL ? dense_packed : dense_raw.data, (uint64) dense_stored);
	}
	if (dense_packed != NULL)
		pfree(dense_packed);
	pfree(dense_raw.data);
	if (sp_packed != NULL)
		pfree(sp_packed);
	if (sp_raw.data != NULL)
		pfree(sp_raw.data);
}

/* Pack all occupied months of a sorted SiftScopeDayTable into 1 compact key-packed DayBlock; false if ineligible */
/* The raw bytes of a block: as stored (raw_len is then its length), or decompressed into *raw_buf; false for a damaged entry */
bool
sift_dayblock_raw(const char *bytes, const SiftScopeDayBlockEntry *entry, char **raw_buf)
{
	if (!(entry->flags & SIFT_DAYBLOCK_LZ4))
		return entry->raw_len == entry->len;
	if (entry->raw_len == 0 || entry->raw_len > (uint64) entry->len * DAYBLOCK_LZ4_MAX_RATIO || !AllocSizeIsValid(entry->raw_len))
		return false;
	sift_colz_require(SIFT_CC_ALG_LZ4, "cube dayblock");
	*raw_buf = palloc(entry->raw_len);
	if (sift_colz_decompress(SIFT_CC_ALG_LZ4, bytes, entry->len, *raw_buf, entry->raw_len))
		return true;
	pfree(*raw_buf);
	*raw_buf = NULL;
	return false;
}

/* The day cube c into out: the first one taken, the next merged (false when its shape differs) */
bool
sift_dayblock_put(SiftScopeCubeAcc *out, bool *any, SiftScopeCubeAcc *c)
{
	if (*any && !sift_scope_shape_compatible(&out->shape, &c->shape))
	{
		sift_scube_free(c);
		return false;
	}
	if (*any)
	{
		sift_scube_merge(out, c, NULL);
		sift_scube_free(c);
	}
	else
	{
		*out = *c;
		*any = true;
	}
	return true;
}

static void wire_day_merge(WireCur *c, SiftScopeDayTable *dst, int32 day);

/* The days of want_mask the block holds, decompressed once: into dst when non-NULL, else out[0] or out[shift + d] */
static bool
day_walk(const char *bytes, const SiftScopeDayBlockEntry *entry, uint32 want_mask, SiftScopeCubeAcc *out, bool *any, bool per_day, int32 shift, SiftScopeDayTable *dst)
{
	char	   *raw_buf = NULL;
	WireCur		c;

	if ((entry->flags & ~SIFT_DAYBLOCK_KNOWN) != 0 || (entry->flags & SIFT_DAYBLOCK_KEY_PACK) != 0)
		return false;
	if (dst == NULL && (entry->day_mask & want_mask) == 0)
		return true;
	if (!sift_dayblock_raw(bytes, entry, &raw_buf))
		return false;
	wire_cur(&c, raw_buf != NULL ? raw_buf : bytes, entry->raw_len);
	if (entry->flags & SIFT_DAYBLOCK_SPARSE)
	{
		const int32 mstart = sift_scope_day_of(sift_scope_month_start(entry->month_id));
		SiftScopeShape sh;
		uint8		vf;

		if (sift_dayblock_sparse_read_header(&c, &sh, &vf))
		{
			for (uint32 d = 0; d < 31 && !c.bad; d++)
			{
				if (!((entry->day_mask >> d) & 1))
					continue;
				if (dst != NULL)
				{
					if (!sift_dayblock_sparse_merge_day(&c, &sh, vf, mstart + (int32) d, dst))
						break;
				}
				else
				{
					const int32 at = per_day ? shift + (int32) d : 0;
					const bool	want = ((want_mask >> d) & 1) != 0;
					SiftScopeCubeAcc day_cube;

					if (!sift_dayblock_sparse_read_day(&c, &sh, vf, mstart + (int32) d, want, &day_cube))
						break;
					if (want && !sift_dayblock_put(&out[at], &any[at], &day_cube))
					{
						c.bad = true;
						break;
					}
				}
			}
		}
	}
	else if (dst != NULL)
	{
		const int32 mstart_day = sift_scope_day_of(sift_scope_month_start(entry->month_id));

		for (uint32 d = 0; d < 31 && !c.bad; d++)
			if ((entry->day_mask >> d) & 1)
				wire_day_merge(&c, dst, mstart_day + (int32) d);
	}
	else
	{
		for (uint32 d = 0; d < 31; d++)
		{
			const int32 at = per_day ? shift + (int32) d : 0;
			uint64		clen;
			SiftScopeCubeAcc day_cube;

			if (!((entry->day_mask >> d) & 1))
				continue;
			clen = wire_get_var(&c);
			if (c.bad || clen > (uint64) (c.end - c.p))
			{
				c.bad = true;
				break;
			}
			if ((want_mask >> d) & 1 && (!sift_scube_read(c.p, (uint32) clen, &day_cube) || !sift_dayblock_put(&out[at], &any[at], &day_cube)))
			{
				c.bad = true;
				break;
			}
			c.p += clen;
		}
	}
	if (raw_buf != NULL)
		pfree(raw_buf);
	return !c.bad && c.p == c.end;
}

bool
sift_dayblock_unpack_mask(const char *bytes, const SiftScopeDayBlockEntry *entry, uint32 want_mask,
						  SiftScopeCubeAcc *out, bool *any)
{
	return day_walk(bytes, entry, want_mask, out, any, false, 0, NULL);
}

bool
sift_dayblock_unpack_days(const char *bytes, const SiftScopeDayBlockEntry *entry, uint32 want_mask, int32 shift,
						  SiftScopeCubeAcc *day, bool *has)
{
	return day_walk(bytes, entry, want_mask, day, has, true, shift, NULL);
}

/* ---------------------------------------------------------------------------
 * 4. Per-L1-node serialized day & excluded blobs (for O(touched) refresh)
 * ------------------------------------------------------------------------- */

static void
lz4_wrap_write(const StringInfoData *raw, StringInfo out)
{
	sift_dayblock_lz4_wrap_write_alg(raw, 0, out);
}

/* The cube of day day at c (its length, then its bytes) merged into dst; c turns bad on damage */
static void
wire_day_merge(WireCur *c, SiftScopeDayTable *dst, int32 day)
{
	uint64		clen = wire_get_var(c);
	SiftScopeCubeAcc cube;

	if (c->bad || clen > (uint64) (c->end - c->p) || !sday_read_cube(dst, c->p, clen, &cube))
	{
		c->bad = true;
		return;
	}
	sift_sday_merge_cube(dst, cube.shape, day, &cube, NULL);
	sift_scube_free(&cube);
	c->p += clen;
}

/* A count of days at c, each its zigzag day id and its cube, merged into dst */
static void
wire_days_merge(WireCur *c, SiftScopeDayTable *dst)
{
	uint64		n = wire_get_var(c);

	for (uint64 i = 0; i < n && !c->bad; i++)
		wire_day_merge(c, dst, (int32) wire_unzig(wire_get_var(c)));
}

static bool
lz4_wrap_read(const char *bytes, uint32 len, char **raw_out, uint32 *raw_len, bool *owned)
{
	return sift_dayblock_lz4_wrap_read_ex(bytes, len, raw_out, raw_len, owned, NULL);
}

void
sift_l1_days_write(const SiftScopeDayTable *days, StringInfo out)
{
	StringInfoData dense_raw,
				dense_out;

	if (days == NULL || days->n == 0)
		return;
	sift_sday_sort(days);
	initStringInfo(&dense_raw);
	wire_put_var(&dense_raw, days->n);
	for (uint32 i = 0; i < days->n; i++)
	{
		StringInfoData cb;

		initStringInfo(&cb);
		sift_sday_write_cube(days, i, &cb);
		wire_put_var(&dense_raw, wire_zig(days->e[i].day_id));
		wire_put_var(&dense_raw, cb.len);
		appendBinaryStringInfo(&dense_raw, cb.data, cb.len);
		pfree(cb.data);
	}
	initStringInfo(&dense_out);
	sift_dayblock_lz4_wrap_write_alg(&dense_raw, 0, &dense_out);
	pfree(dense_raw.data);

	if (!sift_test_scope_force_dense)
	{
		StringInfoData sp_raw,
					sp_out;
		uint8		vf = sift_dayblock_sparse_analyze(days, 0, days->n);

		initStringInfo(&sp_raw);
		sift_dayblock_sparse_write_header(&sp_raw, &days->shape, vf);
		wire_put_var(&sp_raw, days->n);
		for (uint32 i = 0; i < days->n; i++)
		{
			if (i == 0)
				wire_put_var(&sp_raw, wire_zig(days->e[i].day_id));
			else
				wire_put_var(&sp_raw, (uint64) ((int64) days->e[i].day_id - (int64) days->e[i - 1].day_id - 1));
			sift_dayblock_sparse_write_day(&sp_raw, days, i, vf);
		}
		initStringInfo(&sp_out);
		sift_dayblock_lz4_wrap_write_alg(&sp_raw, 2, &sp_out);
		pfree(sp_raw.data);
		if (sp_out.len < dense_out.len)
		{
			appendBinaryStringInfo(out, sp_out.data, sp_out.len);
			pfree(sp_out.data);
			pfree(dense_out.data);
			return;
		}
		pfree(sp_out.data);
	}
	appendBinaryStringInfo(out, dense_out.data, dense_out.len);
	pfree(dense_out.data);
}

bool
sift_l1_days_read(const char *bytes, uint32 len, SiftScopeDayTable *dst)
{
	char	   *raw = NULL;
	uint32		rlen = 0;
	bool		owned = false,
				is_sparse = false;
	WireCur		c;

	if (len == 0)
		return true;
	if (!sift_dayblock_lz4_wrap_read_ex(bytes, len, &raw, &rlen, &owned, &is_sparse))
		return false;
	wire_cur(&c, raw, rlen);
	if (is_sparse)
	{
		SiftScopeShape sh;
		uint8		vf;

		if (sift_dayblock_sparse_read_header(&c, &sh, &vf))
		{
			uint64		n = wire_get_var(&c);
			int64		day_id = 0;

			for (uint64 i = 0; i < n && !c.bad; i++)
			{
				if (i == 0)
					day_id = wire_unzig(wire_get_var(&c));
				else
				{
					uint64		dd = wire_get_var(&c);

					if (c.bad || dd > (uint64) INT32_MAX || day_id + 1 + (int64) dd > INT32_MAX)
					{
						c.bad = true;
						break;
					}
					day_id += 1 + (int64) dd;
				}
				if (c.bad || day_id < INT32_MIN || day_id > INT32_MAX)
				{
					c.bad = true;
					break;
				}
				if (!sift_dayblock_sparse_merge_day(&c, &sh, vf, (int32) day_id, dst))
					break;
			}
		}
	}
	else
		wire_days_merge(&c, dst);
	if (owned)
		pfree(raw);
	return !c.bad && c.p == c.end;
}

void
sift_l1_excl_write(const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months, const SiftScopeDayTable *days, StringInfo out)
{
	StringInfoData raw,
				cb;

	if (all == NULL || all->row_count == 0)
		return;
	initStringInfo(&raw);
	initStringInfo(&cb);
	sift_scube_write(&cb, all);
	wire_put_var(&raw, cb.len);
	appendBinaryStringInfo(&raw, cb.data, cb.len);
	pfree(cb.data);

	sift_smonth_sort(months);
	wire_put_var(&raw, months->n);
	for (uint32 i = 0; i < months->n; i++)
	{
		initStringInfo(&cb);
		sift_scube_write(&cb, &months->e[i].cube);
		wire_put_var(&raw, wire_zig(months->e[i].month_id));
		wire_put_var(&raw, cb.len);
		appendBinaryStringInfo(&raw, cb.data, cb.len);
		pfree(cb.data);
	}
	sift_sday_sort(days);
	wire_put_var(&raw, days->n);
	for (uint32 i = 0; i < days->n; i++)
	{
		initStringInfo(&cb);
		sift_sday_write_cube(days, i, &cb);
		wire_put_var(&raw, wire_zig(days->e[i].day_id));
		wire_put_var(&raw, cb.len);
		appendBinaryStringInfo(&raw, cb.data, cb.len);
		pfree(cb.data);
	}
	lz4_wrap_write(&raw, out);
	pfree(raw.data);
}

bool
sift_l1_excl_fold(const char *bytes, uint32 len, SiftScopeCubeAcc *all, SiftScopeMonthTable *months, SiftScopeDayTable *days)
{
	char	   *raw = NULL;
	uint32		rlen = 0;
	bool		owned = false;
	WireCur		c;
	uint64		alen,
				nm;
	SiftScopeShape mshape = {0};

	if (!lz4_wrap_read(bytes, len, &raw, &rlen, &owned))
		return false;
	wire_cur(&c, raw, rlen);
	alen = wire_get_var(&c);
	if (c.bad || alen > (uint64) (c.end - c.p) || (all != NULL && !sift_scube_read(c.p, (uint32) alen, all)))
	{
		if (owned)
			pfree(raw);
		return false;
	}
	c.p += alen;

	nm = wire_get_var(&c);
	for (uint64 i = 0; i < nm && !c.bad; i++)
	{
		int32		mid = (int32) wire_unzig(wire_get_var(&c));
		uint64		clen = wire_get_var(&c);
		SiftScopeCubeAcc mc;

		if (c.bad || clen > (uint64) (c.end - c.p))
		{
			c.bad = true;
			break;
		}
		if (months != NULL)
		{
			if (!sift_scube_read(c.p, (uint32) clen, &mc))
			{
				c.bad = true;
				break;
			}
			if (i > 0 && !sift_scope_shape_compatible(&mc.shape, &mshape))
				c.bad = true;
			else
				sift_smonth_merge_cube(months, mc.shape, mid, &mc, NULL);
			mshape = mc.shape;
			sift_scube_free(&mc);
		}
		c.p += clen;
	}
	wire_days_merge(&c, days);
	if (owned)
		pfree(raw);
	if (c.bad || c.p != c.end)
	{
		if (all != NULL)
			sift_scube_free(all);
		return false;
	}
	return true;
}

bool
sift_l1_excl_read(const char *bytes, uint32 len, SiftScopeCubeAcc *all, SiftScopeMonthTable *months, SiftScopeDayTable *days)
{
	sift_smonth_init(months);
	sift_sday_init(days);
	if (sift_l1_excl_fold(bytes, len, all, months, days))
		return true;
	sift_smonth_free(months);
	sift_sday_free(days);
	return false;
}

/* Decompress a DayBlock into an existing SiftScopeDayTable (for refresh / L1 merge) */
bool
sift_dayblock_unpack_to_table(const char *bytes, const SiftScopeDayBlockEntry *entry, SiftScopeDayTable *dst)
{
	if (entry->flags & SIFT_DAYBLOCK_KEY_PACK)
		return sift_dayblock_sparse_key_walk(bytes, entry, 0, 0, NULL, NULL, false, dst);
	return day_walk(bytes, entry, UINT32_MAX, NULL, NULL, false, 0, dst);
}

void
sift_scube_flatten_leaves(SiftScopeCubeAcc *a)
{
	SiftScopeShape flat = {.nmeas = a->shape.nmeas, .float_meas = a->shape.float_meas, .bin_meas = a->shape.bin_meas, .minmax = a->shape.minmax};

	if (a->shape.ndims == 0 && a->shape.nrollups == 0 && a->shape.ndsets == 0)
		return;
	sift_scube_free_tables(a);
	a->shape = flat;
}

/* Merge only row_count, time bounds, and per-measure leaf aggregates; dst and src may differ in dims/rollups/dsets */
void
sift_scube_merge_leaves(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src)
{
	SiftScopeLeafAgg wide[SIFT_SCOPE_MEAS_CAP];
	SiftScopeCubeAcc tmp;
	const SiftScopeShape s = (src = sift_scube_align_leaves(dst, src, &tmp, wide), dst->shape);

	SIFT_INVARIANT(s.nmeas == src->shape.nmeas && sift_mm_eq(s.float_meas, src->shape.float_meas) &&
				   sift_mm_eq(s.bin_meas, src->shape.bin_meas),
				   "scope cube leaf merge: measure shapes differ");
	sift_scube_fold_leaves(dst, src);
	if (src->has_time)
		sift_time_merge(&dst->has_time, &dst->time_min, &dst->time_max, &dst->time_nn, &dst->time_min_cnt, &dst->time_max_cnt,
						true, src->time_min, src->time_max, src->time_nn, src->time_min_cnt, src->time_max_cnt);
	dst->row_count += src->row_count;
}

