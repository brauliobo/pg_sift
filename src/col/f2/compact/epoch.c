/*
 * col/f2/compact/epoch.c - N-epoch time_slice parsing, calendar/interval mapping,
 * and per-epoch compaction bucket structures (col/f2/compact/epoch.h).
 * check-memory: allow-allocs bounded to distinct epoch buckets per compaction
 */
#include "core/host.h"

#include <ctype.h>

#include "col/f2/compact/epoch.h"
#include "col/granule/granule.h"
#include "core/f2/col_delta_anchor.h"

#define SIFT_EPOCH_USECS_PER_DAY	INT64CONST(86400000000)
#define SIFT_EPOCH_DAYS_1970_2000	10957
#define SIFT_EPOCH_MAX_MULT			10000

static inline int64
floor_div_i64(int64 a, int64 b)
{
	int64		q = a / b;

	return (a % b != 0 && ((a < 0) != (b < 0))) ? q - 1 : q;
}

/* Howard Hinnant's civil-from-days: proleptic Gregorian (y, m) from days since 1970-01-01. */
static void
civil_ym_from_days(int64 z, int64 *y, int *m)
{
	int64		era,
				yoe,
				doe,
				doy,
				mp;

	z += 719468;
	era = floor_div_i64(z, 146097);
	doe = z - era * 146097;
	yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
	doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
	mp = (5 * doy + 2) / 153;
	*m = (int) (mp < 10 ? mp + 3 : mp - 9);
	*y = yoe + era * 400 + (*m <= 2);
}

static uint32
hash_i64(int64 v)
{
	uint64		x = (uint64) v;

	x ^= x >> 33;
	x *= UINT64CONST(0xff51afd7ed558ccd);
	x ^= x >> 33;
	x *= UINT64CONST(0xc4ceb9fe1a85ec53);
	x ^= x >> 33;
	return (uint32) x;
}

static bool
word_eq(const char *s, size_t len, const char *lit)
{
	size_t		llen = strlen(lit);

	if (len != llen)
		return false;
	for (size_t i = 0; i < len; i++)
		if (tolower((unsigned char) s[i]) != lit[i])
			return false;
	return true;
}

const char *
sift_epoch_parse(const char *spec, SiftEpochKind *kind, uint32 *mult)
{
	const char *p = spec;
	const char *end;
	uint64		n = 1;
	SiftEpochKind k = SIFT_EPOCH_NONE;

	if (kind != NULL)
		*kind = SIFT_EPOCH_NONE;
	if (mult != NULL)
		*mult = 1;
	if (spec == NULL)
		return NULL;
	while (isspace((unsigned char) *p))
		p++;
	if (*p == '\0')
		return NULL;
	end = p + strlen(p);
	while (end > p && isspace((unsigned char) end[-1]))
		end--;
	if (word_eq(p, (size_t) (end - p), "off"))
		return NULL;
	if (isdigit((unsigned char) *p))
	{
		n = 0;
		while (p < end && isdigit((unsigned char) *p))
		{
			n = n * 10 + (uint64) (*p - '0');
			if (n > SIFT_EPOCH_MAX_MULT)
				return "time_slice multiplier must be between 1 and 10000";
			p++;
		}
		if (n == 0)
			return "time_slice multiplier must be at least 1";
		if (p == end || !isspace((unsigned char) *p))
			return "time_slice must be 'off' or '[N] day|week|month|quarter|year'";
		while (p < end && isspace((unsigned char) *p))
			p++;
	}
	if (word_eq(p, (size_t) (end - p), "day") || word_eq(p, (size_t) (end - p), "days"))
		k = SIFT_EPOCH_DAY;
	else if (word_eq(p, (size_t) (end - p), "week") || word_eq(p, (size_t) (end - p), "weeks"))
		k = SIFT_EPOCH_WEEK;
	else if (word_eq(p, (size_t) (end - p), "month") || word_eq(p, (size_t) (end - p), "months"))
		k = SIFT_EPOCH_MONTH;
	else if (word_eq(p, (size_t) (end - p), "quarter") || word_eq(p, (size_t) (end - p), "quarters"))
		k = SIFT_EPOCH_QUARTER;
	else if (word_eq(p, (size_t) (end - p), "year") || word_eq(p, (size_t) (end - p), "years"))
		k = SIFT_EPOCH_YEAR;
	else
		return "time_slice must be 'off' or '[N] day|week|month|quarter|year'";
	if (kind != NULL)
		*kind = k;
	if (mult != NULL)
		*mult = (uint32) n;
	return NULL;
}

bool
sift_epoch_cut_splits(const SiftCompactCut *cut, const SiftPartSpec *spec)
{
	if (cut == NULL || spec->time_cols[cut->slot] <= 0)
		return false;
	return cut->epoch_kind != SIFT_EPOCH_NONE || cut->at != PG_INT64_MIN;
}

int64
sift_epoch_of(const SiftCompactCut *cut, int64 val)
{
	int64		days;
	int64		y;
	int			m;
	int64		mult;

	if (cut->epoch_kind == SIFT_EPOCH_NONE)
		return (cut->at != PG_INT64_MIN && val < cut->at) ? 1 : 0;
	if (cut->time_unit == SIFT_EPOCH_USECS_PER_DAY)
	{
		if (val <= PG_INT32_MIN)
			return SIFT_EPOCH_NEG_INF;
		if (val >= PG_INT32_MAX)
			return SIFT_EPOCH_POS_INF;
		days = val;
	}
	else
	{
		if (val == PG_INT64_MIN)
			return SIFT_EPOCH_NEG_INF;
		if (val == PG_INT64_MAX)
			return SIFT_EPOCH_POS_INF;
		days = floor_div_i64(val, SIFT_EPOCH_USECS_PER_DAY);
	}
	mult = Max((int64) cut->epoch_mult, 1);
	switch (cut->epoch_kind)
	{
		case SIFT_EPOCH_DAY:
			return floor_div_i64(days, mult);
		case SIFT_EPOCH_WEEK:
			return floor_div_i64(days + 5, 7 * mult);
		case SIFT_EPOCH_MONTH:
			civil_ym_from_days(days + SIFT_EPOCH_DAYS_1970_2000, &y, &m);
			return floor_div_i64((y - 2000) * 12 + (m - 1), mult);
		case SIFT_EPOCH_QUARTER:
			civil_ym_from_days(days + SIFT_EPOCH_DAYS_1970_2000, &y, &m);
			return floor_div_i64((y - 2000) * 4 + (m - 1) / 3, mult);
		case SIFT_EPOCH_YEAR:
			civil_ym_from_days(days + SIFT_EPOCH_DAYS_1970_2000, &y, &m);
			return floor_div_i64(y - 2000, mult);
		default:
			return 0;
	}
}

int64
sift_epoch_of_row(const SiftCompactCut *cut, const SiftPartSpec *spec, const SiftRowBuf *rb, int r)
{
	int			c = spec->time_cols[cut->slot] - 1;

	if (c < 0)
		return 0;
	if (cut->epoch_kind == SIFT_EPOCH_NONE)
		return (cut->at != PG_INT64_MIN && !rb->isnull[c][r] && rb->i[c][r] < cut->at) ? 1 : 0;
	if (rb->isnull[c][r])
		return SIFT_EPOCH_NULL;
	return sift_epoch_of(cut, rb->i[c][r]);
}

int64
sift_epoch_of_granule(const SiftCompactCut *cut, const SiftZone *z, uint16 nrows, bool *ok)
{
	*ok = true;
	if (cut->epoch_kind == SIFT_EPOCH_NONE)
	{
		if (cut->at == PG_INT64_MIN)
			return 0;
		if (z->flags & SIFT_ZONE_NONE)
		{
			*ok = z->nnull == nrows;
			return 0;
		}
		if (z->min >= cut->at)
			return 0;
		if (z->nnull == 0 && z->max < cut->at)
			return 1;
		*ok = false;
		return 0;
	}
	if (z->flags & SIFT_ZONE_NONE)
	{
		*ok = z->nnull == nrows;
		return SIFT_EPOCH_NULL;
	}
	if (z->nnull > 0)
	{
		*ok = false;
		return 0;
	}
	{
		int64		lo = sift_epoch_of(cut, z->min),
					hi = sift_epoch_of(cut, z->max);

		if (lo == hi)
			return lo;
		*ok = false;
		return 0;
	}
}

bool
sift_epoch_of_part(const SiftPartDesc *p, const SiftCompactCut *cut, bool bounds_hold, int64 *epoch_out)
{
	uint32		has = SIFT_PART_FLAG_HAS_TIME(cut->slot);
	int64		lo,
				hi;

	if (cut->epoch_kind == SIFT_EPOCH_NONE)
	{
		if (cut->at == PG_INT64_MIN)
		{
			*epoch_out = 0;
			return true;
		}
		if (!bounds_hold || !(p->flags & has))
			return false;
		if (p->time_min[cut->slot] > p->time_max[cut->slot])
		{
			*epoch_out = 0;
			return true;
		}
		if (p->time_min[cut->slot] >= cut->at)
		{
			*epoch_out = 0;
			return true;
		}
		if (p->time_max[cut->slot] < cut->at)
		{
			*epoch_out = 1;
			return true;
		}
		return false;
	}
	if (!bounds_hold || !(p->flags & has))
		return false;
	if (p->time_min[cut->slot] > p->time_max[cut->slot])
	{
		*epoch_out = SIFT_EPOCH_NULL;
		return true;
	}
	lo = sift_epoch_of(cut, p->time_min[cut->slot]);
	hi = sift_epoch_of(cut, p->time_max[cut->slot]);
	if (lo != hi)
		return false;
	*epoch_out = lo;
	return true;
}

bool
sift_epoch_is_cold(const SiftCompactCut *cut, int64 epoch_id)
{
	if (cut->epoch_kind == SIFT_EPOCH_NONE)
		return epoch_id != 0;
	if (cut->at == PG_INT64_MIN || epoch_id == SIFT_EPOCH_NULL || epoch_id == SIFT_EPOCH_NEG_INF)
		return true;
	if (epoch_id == SIFT_EPOCH_POS_INF)
		return false;
	return epoch_id < sift_epoch_of(cut, cut->at);
}

bool
sift_epoch_part_aged(const SiftPartDesc *p, const SiftCompactCut *cut, bool bounds_hold)
{
	if (cut == NULL || !cut->tier || cut->at == PG_INT64_MIN || !bounds_hold ||
		!(p->flags & SIFT_PART_FLAG_TIME_HOT) || !(p->flags & SIFT_PART_FLAG_HAS_TIME(cut->slot)))
		return false;
	if (!sift_part_has_time(p, cut->slot))
		return cut->epoch_kind != SIFT_EPOCH_NONE;
	if (cut->epoch_kind == SIFT_EPOCH_NONE)
		return p->time_max[cut->slot] < cut->at;
	return sift_epoch_of(cut, p->time_max[cut->slot]) < sift_epoch_of(cut, cut->at);
}

bool
sift_epoch_bounds_hold(const SiftCompactCut *cut, uint16 dirty_time)
{
	return cut == NULL || (dirty_time & SIFT_CDLA_DIRTY_TIME(cut->slot)) == 0;
}

uint32
sift_epoch_part_flag(const SiftCompactCut *cut, int64 epoch_id)
{
	if (!cut->tier || cut->at == PG_INT64_MIN)
		return 0;
	return sift_epoch_is_cold(cut, epoch_id) ? SIFT_PART_FLAG_TIME_COLD : SIFT_PART_FLAG_TIME_HOT;
}

/* ---- generic open-addressed int64 -> index hash index ---- */

static void
ht_rebuild(int **ht_p, int *ht_cap_p, const char *base, Size stride, Size key_off, int n, MemoryContext cx)
{
	int			ncap = 64;
	int		   *nht;
	uint32		mask;

	while (ncap < n * 2)
		ncap *= 2;
	nht = cx != NULL ? MemoryContextAlloc(cx, (Size) ncap * sizeof(int)) : palloc((Size) ncap * sizeof(int));
	for (int i = 0; i < ncap; i++)
		nht[i] = -1;
	mask = (uint32) (ncap - 1);
	for (int i = 0; i < n; i++)
	{
		int64		k = *(const int64 *) (base + (Size) i * stride + key_off);
		uint32		pos = hash_i64(k) & mask;

		while (nht[pos] >= 0)
			pos = (pos + 1) & mask;
		nht[pos] = i;
	}
	if (*ht_p != NULL)
		pfree(*ht_p);
	*ht_p = nht;
	*ht_cap_p = ncap;
}

static int
ht_lookup(const int *ht, int ht_cap, const char *base, Size stride, Size key_off, int n, int64 key)
{
	if (ht == NULL)
	{
		for (int i = 0; i < n; i++)
			if (*(const int64 *) (base + (Size) i * stride + key_off) == key)
				return i;
		return -1;
	}
	{
		uint32		mask = (uint32) (ht_cap - 1);
		uint32		pos = hash_i64(key) & mask;

		while (ht[pos] >= 0)
		{
			int			idx = ht[pos];

			if (*(const int64 *) (base + (Size) idx * stride + key_off) == key)
				return idx;
			pos = (pos + 1) & mask;
		}
		return -1;
	}
}

/* ---- SiftEpochSink ---- */

void
sift_epoch_sink_init(SiftEpochSink *es, MemoryContext cx, uint64 slack)
{
	memset(es, 0, sizeof(*es));
	es->cx = cx;
	es->slack = slack;
}

int
sift_epoch_sink_find(const SiftEpochSink *es, int64 epoch_id)
{
	return ht_lookup(es->ht, es->ht_cap, (const char *) es->items, sizeof(SiftEpochSinkSlot),
					 offsetof(SiftEpochSinkSlot, epoch_id), es->nbuckets, epoch_id);
}

int
sift_epoch_sink_ensure(SiftEpochSink *es, int64 epoch_id)
{
	int			idx = sift_epoch_sink_find(es, epoch_id);
	SiftEpochSinkSlot *s;

	if (idx >= 0)
		return idx;
	if (es->nbuckets == es->cap)
	{
		es->cap = Min(Max(8, es->cap * 2), (int) (MaxAllocSize / sizeof(SiftEpochSinkSlot)));
		es->items = es->items != NULL ?
			repalloc(es->items, (Size) es->cap * sizeof(SiftEpochSinkSlot)) :
			MemoryContextAlloc(es->cx, (Size) es->cap * sizeof(SiftEpochSinkSlot));
	}
	idx = es->nbuckets++;
	s = &es->items[idx];
	memset(s, 0, sizeof(*s));
	s->epoch_id = epoch_id;
	s->preagg.budget.slack = es->slack;
	if (es->ht != NULL || es->nbuckets > 16)
	{
		if (es->ht == NULL || es->nbuckets * 2 >= es->ht_cap)
			ht_rebuild(&es->ht, &es->ht_cap, (const char *) es->items, sizeof(SiftEpochSinkSlot),
					   offsetof(SiftEpochSinkSlot, epoch_id), es->nbuckets, es->cx);
		else
		{
			uint32		mask = (uint32) (es->ht_cap - 1);
			uint32		pos = hash_i64(epoch_id) & mask;

			while (es->ht[pos] >= 0)
				pos = (pos + 1) & mask;
			es->ht[pos] = idx;
		}
	}
	return idx;
}

Size
sift_epoch_sink_held(const SiftEpochSink *es)
{
	Size		held = 0;

	for (int i = 0; i < es->nbuckets; i++)
		if (es->items[i].rb != NULL)
			held += es->items[i].rb->mem_bytes;
	return held;
}

int
sift_epoch_sink_largest(const SiftEpochSink *es)
{
	int			best = -1;
	Size		best_bytes = 0;

	for (int i = 0; i < es->nbuckets; i++)
	{
		const SiftRowBuf *rb = es->items[i].rb;

		if (rb != NULL && rb->n > 0 && (best < 0 || rb->mem_bytes > best_bytes))
		{
			best = i;
			best_bytes = rb->mem_bytes;
		}
	}
	return best;
}

bool
sift_epoch_split_rb(const SiftCompactCut *cut, const SiftPartSpec *spec, SiftRowBuf *src, SiftEpochSink *es,
					SiftEpochNewRbFn new_rb, void *rb_ctx, int64 *single_ep)
{
	int64		ep0;
	bool		mixed = false;

	if (src->n == 0)
	{
		*single_ep = 0;
		return false;
	}
	ep0 = sift_epoch_of_row(cut, spec, src, 0);
	for (int r = 1; r < src->n; r++)
		if (sift_epoch_of_row(cut, spec, src, r) != ep0)
		{
			mixed = true;
			break;
		}
	if (!mixed)
	{
		*single_ep = ep0;
		return false;
	}
	for (int r = 0; r < src->n; r++)
	{
		int64		ep = sift_epoch_of_row(cut, spec, src, r);
		int			b = sift_epoch_sink_ensure(es, ep);

		if (es->items[b].rb == NULL)
			es->items[b].rb = new_rb(rb_ctx, spec);
		sift_rowbuf_copy_row(es->items[b].rb, src, r, src->xmin[r], src->cmin[r], 0);
	}
	return true;
}

/* ---- SiftHybDirtyMap ---- */

void
sift_hyb_dirty_reset(SiftHybDirtyMap *dm)
{
	dm->has_mixed = false;
	dm->nbuckets = 0;
	if (dm->ht != NULL)
		for (int i = 0; i < dm->ht_cap; i++)
			dm->ht[i] = -1;
}

void
sift_hyb_dirty_add(SiftHybDirtyMap *dm, bool epoch_known, int64 epoch_id, const uint8 *hi, uint8 kb)
{
	int			idx;

	if (!epoch_known)
	{
		if (!dm->has_mixed || memcmp(hi, dm->mixed_hi, kb) > 0)
			memcpy(dm->mixed_hi, hi, kb);
		dm->has_mixed = true;
		return;
	}
	idx = ht_lookup(dm->ht, dm->ht_cap, (const char *) dm->items, sizeof(SiftHybDirtyEntry),
					offsetof(SiftHybDirtyEntry, epoch_id), dm->nbuckets, epoch_id);
	if (idx >= 0)
	{
		if (memcmp(hi, dm->items[idx].hi, kb) > 0)
			memcpy(dm->items[idx].hi, hi, kb);
		return;
	}
	if (dm->nbuckets == dm->cap)
	{
		dm->cap = Min(Max(8, dm->cap * 2), (int) (MaxAllocSize / sizeof(SiftHybDirtyEntry)));
		dm->items = dm->items != NULL ?
			repalloc(dm->items, (Size) dm->cap * sizeof(SiftHybDirtyEntry)) :
			palloc((Size) dm->cap * sizeof(SiftHybDirtyEntry));
	}
	idx = dm->nbuckets++;
	dm->items[idx].epoch_id = epoch_id;
	memcpy(dm->items[idx].hi, hi, kb);
	if (dm->ht != NULL || dm->nbuckets > 16)
	{
		if (dm->ht == NULL || dm->nbuckets * 2 >= dm->ht_cap)
			ht_rebuild(&dm->ht, &dm->ht_cap, (const char *) dm->items, sizeof(SiftHybDirtyEntry),
					   offsetof(SiftHybDirtyEntry, epoch_id), dm->nbuckets, NULL);
		else
		{
			uint32		mask = (uint32) (dm->ht_cap - 1);
			uint32		pos = hash_i64(epoch_id) & mask;

			while (dm->ht[pos] >= 0)
				pos = (pos + 1) & mask;
			dm->ht[pos] = idx;
		}
	}
}

bool
sift_hyb_dirty_overlaps(const SiftHybDirtyMap *dm, int64 epoch_id, const uint8 *lo, uint8 kb)
{
	int			idx;

	if (dm->has_mixed && memcmp(lo, dm->mixed_hi, kb) <= 0)
		return true;
	idx = ht_lookup(dm->ht, dm->ht_cap, (const char *) dm->items, sizeof(SiftHybDirtyEntry),
					offsetof(SiftHybDirtyEntry, epoch_id), dm->nbuckets, epoch_id);
	return idx >= 0 && memcmp(lo, dm->items[idx].hi, kb) <= 0;
}

/* ---- SiftHybEpochs ---- */

void
sift_hyb_epochs_init(SiftHybEpochs *he)
{
	memset(he, 0, sizeof(*he));
}

int
sift_hyb_epochs_find(const SiftHybEpochs *he, int64 epoch_id)
{
	return ht_lookup(he->ht, he->ht_cap, (const char *) he->items, sizeof(SiftHybEpochInfo),
					 offsetof(SiftHybEpochInfo, epoch_id), he->nbuckets, epoch_id);
}

int
sift_hyb_epochs_ensure(SiftHybEpochs *he, int64 epoch_id)
{
	int			idx = sift_hyb_epochs_find(he, epoch_id);
	SiftHybEpochInfo *info;

	if (idx >= 0)
		return idx;
	if (he->nbuckets == he->cap)
	{
		he->cap = Min(Max(8, he->cap * 2), (int) (MaxAllocSize / sizeof(SiftHybEpochInfo)));
		he->items = he->items != NULL ?
			repalloc(he->items, (Size) he->cap * sizeof(SiftHybEpochInfo)) :
			palloc((Size) he->cap * sizeof(SiftHybEpochInfo));
	}
	idx = he->nbuckets++;
	info = &he->items[idx];
	memset(info, 0, sizeof(*info));
	info->epoch_id = epoch_id;
	if (he->ht != NULL || he->nbuckets > 16)
	{
		if (he->ht == NULL || he->nbuckets * 2 >= he->ht_cap)
			ht_rebuild(&he->ht, &he->ht_cap, (const char *) he->items, sizeof(SiftHybEpochInfo),
					   offsetof(SiftHybEpochInfo, epoch_id), he->nbuckets, NULL);
		else
		{
			uint32		mask = (uint32) (he->ht_cap - 1);
			uint32		pos = hash_i64(epoch_id) & mask;

			while (he->ht[pos] >= 0)
				pos = (pos + 1) & mask;
			he->ht[pos] = idx;
		}
	}
	return idx;
}
