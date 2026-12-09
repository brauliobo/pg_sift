/*
 * col/f2/cube/dayblock.c - daily summary buckets (SiftScopeDayTable), yearly rollups (SiftScopeYearTable),
 * and packed per-(key, month) LZ4 DayBlocks (SEC_SCOPE_DAYBLOCKS). Portable (core/host.h only).
 */
/* check-memory: allow-allocs day/year accumulators are bounded by build memory budget and flushed/spilled */
#include "core/host.h"

#include "core/cmp.h"
#include "col/compress.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/wire.h"

#define SIFT_AGG_USECS_PER_DAY	INT64CONST(86400000000)
#define SDAY_SORTED_MAX			16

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

static inline double
day_bits_double(int64 v)
{
	double		d;

	memcpy(&d, &v, sizeof(d));
	return d;
}

static inline bool
day_meas_less(SiftScopeShape shape, uint32 m, int64 x, int64 y)
{
	return ((shape.float_meas >> m) & 1) ? sift_f8_cmp(day_bits_double(x), day_bits_double(y)) < 0 : x < y;
}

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

static uint32
day_search(const SiftScopeDayTable *t, int32 day_id, bool *found)
{
	uint32		lo = 0,
				hi = t->n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (t->e[mid].day_id == day_id)
		{
			*found = true;
			return mid;
		}
		if (t->e[mid].day_id < day_id)
			lo = mid + 1;
		else
			hi = mid;
	}
	*found = false;
	return lo;
}

static SiftScopeDayEntry *
sday_slot(SiftScopeDayTable *t, int32 day_id, SiftScopeShape shape)
{
	bool		found = false;
	uint32		at,
				slot;

	if (t->shape.nmeas == 0 && shape.nmeas > 0)
		t->shape = (SiftScopeShape) {.nmeas = shape.nmeas, .float_meas = shape.float_meas, .bin_meas = shape.bin_meas, .minmax = shape.minmax};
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
		at = day_search(t, day_id, &found);
	if (found)
	{
		t->last = at;
		return &t->e[at];
	}
	if (t->n == t->cap)
	{
		Size		stride = sizeof(*t->e) + (Size) t->shape.nmeas * sizeof(SiftScopeLeafAgg);
		Size		old = (Size) t->cap * stride;

		t->cap = t->cap == 0 ? 1 : t->cap * 2;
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
			leaf[m].zflags = ((t->shape.float_meas >> m) & 1 ? SIFT_SLA_FLOAT : 0) |
				((t->shape.bin_meas >> m) & 1 ? SIFT_SLA_BINS : 0);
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
		{
			int64		v = r->meas[m][row];
			bool		first = de->row_count == l->nnull;

			if ((t->shape.float_meas >> m) & 1)
				l->sum_f += day_bits_double(v);
			else
			{
				SiftCI128	sq = (SiftCI128) v * v;

				l->sum += v;
				if (__builtin_add_overflow(l->sumsq, sq, &l->sumsq))
					l->zflags |= SIFT_SLA_SUMSQ_OVF;
			}
			if (first || day_meas_less(t->shape, m, v, l->min))
				l->min = v;
			if (first || day_meas_less(t->shape, m, l->max, v))
				l->max = v;
			sift_scube_shape_bin_add(&t->shape, bin_cut, l, m, v);
		}
	}
	{
		int64		ts = r->time[row];

		if (!de->has_time || ts < de->time_min)
			de->time_min = ts;
		if (!de->has_time || ts > de->time_max)
			de->time_max = ts;
		de->has_time = true;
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
sday_merge_leaves(SiftScopeDayTable *t, SiftScopeDayEntry *de, uint64 src_rows, bool src_has_time, int64 src_tmin, int64 src_tmax, const SiftScopeLeafAgg *src_leaf)
{
	SiftScopeLeafAgg *leaf = t->shape.nmeas > 0 ? t->meas + (Size) de->slot * t->shape.nmeas : NULL;

	for (uint32 m = 0; m < t->shape.nmeas; m++)
	{
		SiftScopeLeafAgg *l = &leaf[m];
		const SiftScopeLeafAgg *o = &src_leaf[m];
		bool		dst_has,
					src_has;

		if (o->zflags & SIFT_SLA_SKIP)
		{
			l->zflags |= SIFT_SLA_SKIP;
			continue;
		}
		dst_has = de->row_count > l->nnull;
		src_has = src_rows > o->nnull;
		if (src_has && (!dst_has || day_meas_less(t->shape, m, o->min, l->min)))
			l->min = o->min;
		if (src_has && (!dst_has || day_meas_less(t->shape, m, l->max, o->max)))
			l->max = o->max;
		l->nnull += o->nnull;
		l->sum += o->sum;
		l->sum_f += o->sum_f;
		l->zflags |= o->zflags & SIFT_SLA_SUMSQ_OVF;
		if (__builtin_add_overflow(l->sumsq, o->sumsq, &l->sumsq))
			l->zflags |= SIFT_SLA_SUMSQ_OVF;
		sift_scube_leaf_bin_merge(l, o);
	}
	if (src_has_time)
	{
		if (!de->has_time || src_tmin < de->time_min)
			de->time_min = src_tmin;
		if (!de->has_time || src_tmax > de->time_max)
			de->time_max = src_tmax;
		de->has_time = true;
	}
	de->row_count += src_rows;
}

/* A stored day cube merges into a table of its own shape only: another shape is damage of the object */
static bool
sday_read_cube(const SiftScopeDayTable *t, const char *p, uint64 len, SiftScopeCubeAcc *cube)
{
	if (!sift_scube_read(p, (uint32) len, cube))
		return false;
	if (t->cap == 0 || sift_scope_shape_equal(&t->shape, &cube->shape))
		return true;
	sift_scube_free(cube);
	return false;
}

void
sift_sday_merge_cube(SiftScopeDayTable *t, SiftScopeShape shape, int32 day_id, const SiftScopeCubeAcc *src, const SiftScopeDictMap *map)
{
	SiftScopeDayEntry *de = sday_slot(t, day_id, shape);

	(void) map;
	sday_merge_leaves(t, de, src->row_count, src->has_time, src->time_min, src->time_max, src->leaf);
}

void
sift_sday_merge(SiftScopeDayTable *dst, SiftScopeShape shape, const SiftScopeDayTable *src, const SiftScopeDictMap *map)
{
	(void) map;
	for (uint32 i = 0; i < src->n; i++)
	{
		const SiftScopeDayEntry *se = &src->e[i];
		SiftScopeDayEntry *de = sday_slot(dst, se->day_id, shape);
		const SiftScopeLeafAgg *sl = src->shape.nmeas > 0 ? src->meas + (Size) se->slot * src->shape.nmeas : NULL;

		sday_merge_leaves(dst, de, se->row_count, se->has_time, se->time_min, se->time_max, sl);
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
		SiftScopeCubeAcc acc = {0};

		acc.shape = cshape;
		acc.row_count = de->row_count;
		acc.has_time = de->has_time;
		acc.time_min = de->time_min;
		acc.time_max = de->time_max;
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
sift_sday_write_cube(const SiftScopeDayTable *t, uint32 idx, StringInfo out)
{
	const SiftScopeDayEntry *de = &t->e[idx];
	SiftScopeCubeAcc acc = {0};

	acc.shape = (SiftScopeShape) {.nmeas = t->shape.nmeas, .float_meas = t->shape.float_meas, .bin_meas = t->shape.bin_meas, .minmax = t->shape.minmax};
	acc.row_count = de->row_count;
	acc.has_time = de->has_time;
	acc.time_min = de->time_min;
	acc.time_max = de->time_max;
	if (t->shape.nmeas > 0)
		memcpy(acc.leaf, t->meas + (Size) de->slot * t->shape.nmeas, (Size) t->shape.nmeas * sizeof(SiftScopeLeafAgg));
	sift_scube_write(out, &acc);
}

/* Pack all days in [start, start + nentries) belonging to (key_ord, month_id) into 1 LZ4 DayBlock */
void
sift_dayblock_pack_month(uint32 key_ord, int32 month_id, const SiftScopeDayTable *dt, uint32 start, uint32 nentries,
						 SiftScopeWrite *out, uint64 base, SiftScopeDayBlockEntry *entry)
{
	const int32 mstart_day = sift_scope_day_of(sift_scope_month_start(month_id));
	StringInfoData raw;
	uint32		mask = 0;
	Size		clen = 0;
	char	   *packed = NULL;

	initStringInfo(&raw);
	for (uint32 i = 0; i < nentries; i++)
	{
		const SiftScopeDayEntry *de = &dt->e[start + i];
		const int32 d = de->day_id - mstart_day;
		StringInfoData cb;

		SIFT_INVARIANT(d >= 0 && d < 31, "dayblock: day %d outside month %d", de->day_id, month_id);
		mask |= UINT32_C(1) << d;
		initStringInfo(&cb);
		sift_sday_write_cube(dt, start + i, &cb);
		wire_put_var(&raw, cb.len);
		appendBinaryStringInfo(&raw, cb.data, cb.len);
		pfree(cb.data);
	}
	*entry = (SiftScopeDayBlockEntry) {
		.key_ord = key_ord,
		.month_id = month_id,
		.day_mask = mask,
		.off = out->len - base,
		.raw_len = (uint32) raw.len
	};
	if (raw.len >= 128 && sift_scope_inner_lz4())
	{
		Size		cap = sift_colz_bound(SIFT_CC_ALG_LZ4, raw.len);

		packed = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 0, raw.data, raw.len, packed, cap);
	}
	if (clen > 0 && clen < (Size) raw.len)
	{
		entry->flags = SIFT_DAYBLOCK_LZ4;
		entry->len = (uint32) clen;
		sift_scope_write(out, packed, (uint64) clen);
	}
	else
	{
		entry->len = (uint32) raw.len;
		sift_scope_write(out, raw.data, (uint64) raw.len);
	}
	if (packed != NULL)
		pfree(packed);
	pfree(raw.data);
}

/* LZ4 expands a byte to at most 255 (a run): a block that claims more holds a damaged length, not a bigger allocation */
#define DAYBLOCK_LZ4_MAX_RATIO	255

/* The raw bytes of a block: as stored (raw_len is then its length), or decompressed into *raw_buf; false for a damaged entry */
static bool
day_raw(const char *bytes, const SiftScopeDayBlockEntry *entry, char **raw_buf)
{
	if (!(entry->flags & SIFT_DAYBLOCK_LZ4))
		return entry->raw_len == entry->len;
	if (!sift_colz_available(SIFT_CC_ALG_LZ4) || entry->raw_len == 0 || entry->raw_len > (uint64) entry->len * DAYBLOCK_LZ4_MAX_RATIO || !AllocSizeIsValid(entry->raw_len))
		return false;
	*raw_buf = palloc(entry->raw_len);
	if (sift_colz_decompress(SIFT_CC_ALG_LZ4, bytes, entry->len, *raw_buf, entry->raw_len))
		return true;
	pfree(*raw_buf);
	*raw_buf = NULL;
	return false;
}

/* The day cube c into out: the first one taken, the next merged (false when its shape differs) */
static bool
day_put(SiftScopeCubeAcc *out, bool *any, SiftScopeCubeAcc *c)
{
	if (*any && !sift_scope_shape_equal(&out->shape, &c->shape))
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

/* The days of want_mask the block holds, decompressed once: into out[0] when per_day is false, else day d into out[shift + d] */
static bool
day_walk(const char *bytes, const SiftScopeDayBlockEntry *entry, uint32 want_mask, SiftScopeCubeAcc *out, bool *any, bool per_day, int32 shift)
{
	char	   *raw_buf = NULL;
	WireCur		c;

	if ((entry->day_mask & want_mask) == 0)
		return true;
	if (!day_raw(bytes, entry, &raw_buf))
		return false;
	wire_cur(&c, raw_buf != NULL ? raw_buf : bytes, entry->raw_len);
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
		if ((want_mask >> d) & 1 && (!sift_scube_read(c.p, (uint32) clen, &day_cube) || !day_put(&out[at], &any[at], &day_cube)))
		{
			c.bad = true;
			break;
		}
		c.p += clen;
	}
	if (raw_buf != NULL)
		pfree(raw_buf);
	return !c.bad && c.p == c.end;
}

bool
sift_dayblock_unpack_mask(const char *bytes, const SiftScopeDayBlockEntry *entry, uint32 want_mask,
						  SiftScopeCubeAcc *out, bool *any)
{
	return day_walk(bytes, entry, want_mask, out, any, false, 0);
}

bool
sift_dayblock_unpack_days(const char *bytes, const SiftScopeDayBlockEntry *entry, uint32 want_mask, int32 shift,
						  SiftScopeCubeAcc *day, bool *has)
{
	return day_walk(bytes, entry, want_mask, day, has, true, shift);
}

/* ---------------------------------------------------------------------------
 * 4. Per-L1-node serialized day & excluded blobs (for O(touched) refresh)
 * ------------------------------------------------------------------------- */

static void
lz4_wrap_write(const StringInfoData *raw, StringInfo out)
{
	Size		clen = 0;
	char	   *packed = NULL;
	uint8		alg = 0;

	if (raw->len >= 128 && sift_scope_inner_lz4())
	{
		Size		cap = sift_colz_bound(SIFT_CC_ALG_LZ4, raw->len);

		packed = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 0, raw->data, raw->len, packed, cap);
	}
	if (clen > 0 && clen < (Size) raw->len)
	{
		uint32		rlen = raw->len;

		alg = 1;
		wire_put_u8(out, alg);
		appendBinaryStringInfo(out, (char *) &rlen, sizeof(rlen));
		appendBinaryStringInfo(out, packed, (int) clen);
	}
	else
	{
		wire_put_u8(out, alg);
		appendBinaryStringInfo(out, raw->data, raw->len);
	}
	if (packed != NULL)
		pfree(packed);
}

static bool
lz4_wrap_read(const char *bytes, uint32 len, char **raw_out, uint32 *raw_len, bool *owned)
{
	uint8		alg;
	uint32		rlen;
	char	   *raw;

	*owned = false;
	if (len < 1)
		return false;
	alg = (uint8) bytes[0];
	if (alg == 0)
	{
		*raw_out = (char *) bytes + 1;
		*raw_len = len - 1;
		return true;
	}
	if (alg != 1 || len < 5 || !sift_colz_available(SIFT_CC_ALG_LZ4))
		return false;
	memcpy(&rlen, bytes + 1, sizeof(rlen));
	if (rlen == 0 || rlen / 255 > len - 5 || !AllocSizeIsValid(rlen))
		return false;
	raw = palloc(rlen);
	if (!sift_colz_decompress(SIFT_CC_ALG_LZ4, bytes + 5, len - 5, raw, rlen))
	{
		pfree(raw);
		return false;
	}
	*raw_out = raw;
	*raw_len = rlen;
	*owned = true;
	return true;
}

void
sift_l1_days_write(const SiftScopeDayTable *days, StringInfo out)
{
	StringInfoData raw;

	if (days == NULL || days->n == 0)
		return;
	sift_sday_sort(days);
	initStringInfo(&raw);
	wire_put_var(&raw, days->n);
	for (uint32 i = 0; i < days->n; i++)
	{
		StringInfoData cb;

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
sift_l1_days_read(const char *bytes, uint32 len, SiftScopeDayTable *dst)
{
	char	   *raw = NULL;
	uint32		rlen = 0;
	bool		owned = false;
	WireCur		c;
	uint64		n;

	if (len == 0)
		return true;
	if (!lz4_wrap_read(bytes, len, &raw, &rlen, &owned))
		return false;
	wire_cur(&c, raw, rlen);
	n = wire_get_var(&c);
	for (uint64 i = 0; i < n && !c.bad; i++)
	{
		int32		day_id = (int32) wire_unzig(wire_get_var(&c));
		uint64		clen = wire_get_var(&c);
		SiftScopeCubeAcc cube;

		if (c.bad || clen > (uint64) (c.end - c.p) || !sday_read_cube(dst, c.p, clen, &cube))
		{
			c.bad = true;
			break;
		}
		sift_sday_merge_cube(dst, cube.shape, day_id, &cube, NULL);
		sift_scube_free(&cube);
		c.p += clen;
	}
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
				nm,
				nd;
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
			if (i > 0 && !sift_scope_shape_equal(&mc.shape, &mshape))
				c.bad = true;
			else
				sift_smonth_merge_cube(months, mc.shape, mid, &mc, NULL);
			mshape = mc.shape;
			sift_scube_free(&mc);
		}
		c.p += clen;
	}
	nd = wire_get_var(&c);
	for (uint64 i = 0; i < nd && !c.bad; i++)
	{
		int32		did = (int32) wire_unzig(wire_get_var(&c));
		uint64		clen = wire_get_var(&c);
		SiftScopeCubeAcc dc;

		if (c.bad || clen > (uint64) (c.end - c.p) || !sday_read_cube(days, c.p, clen, &dc))
		{
			c.bad = true;
			break;
		}
		sift_sday_merge_cube(days, dc.shape, did, &dc, NULL);
		sift_scube_free(&dc);
		c.p += clen;
	}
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
	const int32 mstart_day = sift_scope_day_of(sift_scope_month_start(entry->month_id));
	char	   *raw_buf = NULL;
	WireCur		c;

	if (!day_raw(bytes, entry, &raw_buf))
		return false;
	wire_cur(&c, raw_buf != NULL ? raw_buf : bytes, entry->raw_len);
	for (uint32 d = 0; d < 31; d++)
	{
		uint64		clen;
		SiftScopeCubeAcc day_cube;

		if (!((entry->day_mask >> d) & 1))
			continue;
		clen = wire_get_var(&c);
		if (c.bad || clen > (uint64) (c.end - c.p) || !sday_read_cube(dst, c.p, clen, &day_cube))
		{
			c.bad = true;
			break;
		}
		sift_sday_merge_cube(dst, day_cube.shape, mstart_day + (int32) d, &day_cube, NULL);
		sift_scube_free(&day_cube);
		c.p += clen;
	}
	if (raw_buf != NULL)
		pfree(raw_buf);
	return !c.bad && c.p == c.end;
}

void
sift_scube_flatten_leaves(SiftScopeCubeAcc *a)
{
	SiftScopeShape flat = {.nmeas = a->shape.nmeas, .float_meas = a->shape.float_meas, .bin_meas = a->shape.bin_meas, .minmax = a->shape.minmax};

	if (a->shape.ndims == 0 && a->shape.nrollups == 0 && a->shape.ndsets == 0)
		return;
	sift_scube_free(a);
	a->shape = flat;
}

/* Merge only row_count, time bounds, and per-measure leaf aggregates; dst and src may differ in dims/rollups/dsets */
void
sift_scube_merge_leaves(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src)
{
	const SiftScopeShape s = dst->shape;

	SIFT_INVARIANT(s.nmeas == src->shape.nmeas && s.float_meas == src->shape.float_meas &&
				   s.bin_meas == src->shape.bin_meas,
				   "scope cube leaf merge: measure shapes differ");
	for (uint32 m = 0; m < s.nmeas; m++)
	{
		SiftScopeLeafAgg *l = &dst->leaf[m];
		const SiftScopeLeafAgg *o = &src->leaf[m];
		bool		dst_has,
					src_has;

		if (o->zflags & SIFT_SLA_SKIP)
		{
			l->zflags |= SIFT_SLA_SKIP;
			continue;
		}
		dst_has = dst->row_count > l->nnull;
		src_has = src->row_count > o->nnull;
		if (src_has && (!dst_has || day_meas_less(s, m, o->min, l->min)))
			l->min = o->min;
		if (src_has && (!dst_has || day_meas_less(s, m, l->max, o->max)))
			l->max = o->max;
		l->nnull += o->nnull;
		l->sum += o->sum;
		l->sum_f += o->sum_f;
		l->zflags |= o->zflags & SIFT_SLA_SUMSQ_OVF;
		if (__builtin_add_overflow(l->sumsq, o->sumsq, &l->sumsq))
			l->zflags |= SIFT_SLA_SUMSQ_OVF;
		sift_scube_leaf_bin_merge(l, o);
	}
	if (src->has_time)
	{
		if (!dst->has_time || src->time_min < dst->time_min)
			dst->time_min = src->time_min;
		if (!dst->has_time || src->time_max > dst->time_max)
			dst->time_max = src->time_max;
		dst->has_time = true;
	}
	dst->row_count += src->row_count;
}

