/*
 * agg/star/exec.c - the tables of the small relations of a star join (agg/star/star.h).
 */
/* check-memory: allow-allocs every array here follows the rows of one small relation, which sift_star_dim_add stops at the budget of its shape and at one allocation */
#include "core/host.h"
#include "core/limits.h"

#include <math.h>

#include "agg/distinct/pg.h"
#include "agg/star/int.h"
#include "agg/star/lazy.h"

static inline int
ncols_of(const SiftStarShape *sh)
{
	return sh->nkeys + sh->npay;
}

static inline SiftStarCls
cls_of(const SiftStarShape *sh, int c)
{
	return c < sh->nkeys ? sh->kcls[c] : sh->pcls[c - sh->nkeys];
}

void
sift_star_dim_init(SiftStarDim *d, const SiftStarShape *shape)
{
	memset(d, 0, sizeof(*d));
	d->shape = *shape;
	d->dense = sift_star_dense_shape(shape);
	for (int c = 0; d->dense && c < shape->npay; c++)
		if (shape->pcls[c] == SSC_INT)
			d->shape.pwidth[c] = 1;
	d->hull_min = PG_INT64_MAX;
	d->hull_max = PG_INT64_MIN;
}

#define INDEX_ROW_BYTES	(4 + 20)
#define RANGE_ROW_BYTES	(20 + 32 + 24)	/* sorted bounds and rows, tree, and scratch for sorting periods */

/* what a slot of the arrays takes, held or not */
static uint64
slot_bytes(const SiftStarShape *sh)
{
	uint64		b = 0;

	for (int c = 0; c < ncols_of(sh); c++)
		b += 9 + (cls_of(sh, c) == SSC_STR ? 4 : 0);
	return b + (sift_star_is_range(sh) ? 17 : 0);
}

/* what the table takes when it holds nrows rows in arrays of cap slots and an arena of arena_cap bytes, and the index it will have */
static uint64
table_bytes(const SiftStarShape *sh, uint32 cap, uint32 nrows, uint64 arena_cap, uint32 ht_cap)
{
	return (uint64) cap * slot_bytes(sh) + arena_cap + (uint64) nrows * (sift_star_is_range(sh) ? RANGE_ROW_BYTES : INDEX_ROW_BYTES) +
		(uint64) ht_cap * sizeof(uint32);
}

uint64
sift_star_min_hash_bytes(const SiftStarShape *sh)
{
	bool		has_str = false;

	for (int c = 0; c < sh->nkeys && !has_str; c++)
		has_str |= sh->kcls[c] == SSC_STR;
	for (int c = 0; c < sh->npay && !has_str; c++)
		has_str |= sh->pcls[c] == SSC_STR;
	return table_bytes(sh, 64, 1, has_str ? 1024 : 0, 0);
}

uint64
sift_star_hash_bytes(const SiftStarShape *sh, uint32 nrows, uint64 arena_cap)
{
	uint32		cap = 64;

	while (cap < nrows && cap <= PG_UINT32_MAX / 2)
		cap *= 2;
	return table_bytes(sh, cap, nrows, arena_cap, 0);
}

double
sift_star_table_est(const SiftStarShape *sh, double nrows, double str_bytes)
{
	const double cap = exp2(ceil(log2(Max(nrows, 64.0))));
	const double arena = str_bytes > 0 ? exp2(ceil(log2(Max(nrows * str_bytes, 1024.0)))) : 0;

	return cap * slot_bytes(sh) + arena + nrows * (sift_star_is_range(sh) ? RANGE_ROW_BYTES : INDEX_ROW_BYTES);
}

double
sift_star_dense_est(const SiftStarShape *sh, double nrows, double span, double str_bytes)
{
	const double cap = Max(span * 1.5, 64.0);
	const int64 limit = sift_limit_or(lookup_dense_max, PG_UINT32_MAX / 2);

	if (!sift_star_dense_shape(sh) || limit <= 0 || !(cap >= 0.0 && cap <= (double) limit))
		return -1;
	{
		const double dense = (double) sift_star_dense_bytes(sh, (uint64) cap, 0) + (str_bytes > 0 ? exp2(ceil(log2(Max(nrows * str_bytes, 1024.0)))) : 0);

		return dense <= (double) Min(sh->budget, MaxAllocSize) ? dense : -1;
	}
}

static void
grow_to(SiftStarDim *d, uint32 cap)
{
	const SiftStarShape *sh = &d->shape;

	for (int c = 0; c < ncols_of(sh); c++)
	{
		d->col[c] = d->col[c] == NULL ? palloc(cap * sizeof(uint64)) : repalloc(d->col[c], cap * sizeof(uint64));
		d->null[c] = d->null[c] == NULL ? palloc(cap) : repalloc(d->null[c], cap);
		if (cls_of(sh, c) == SSC_STR)
			d->len[c] = d->len[c] == NULL ? palloc(cap * sizeof(uint32)) : repalloc(d->len[c], cap * sizeof(uint32));
	}
	if (sift_star_is_range(sh))
	{
		d->lo = d->lo == NULL ? palloc(cap * sizeof(int64)) : repalloc(d->lo, cap * sizeof(int64));
		d->hi = d->hi == NULL ? palloc(cap * sizeof(int64)) : repalloc(d->hi, cap * sizeof(int64));
		d->period_ok = d->period_ok == NULL ? palloc(cap) : repalloc(d->period_ok, cap);
	}
	d->cap = cap;
}

static void
grow(SiftStarDim *d)
{
	grow_to(d, d->cap == 0 ? 64 : d->cap * 2);
}

static uint64
arena_put(SiftStarDim *d, const char *p, uint32 len)
{
	const uint64 off = TYPEALIGN(MAXIMUM_ALIGNOF, d->arena_used);
	const uint64 cap = sift_star_arena_grown(d, len);

	if (cap != d->arena_cap)
	{
		d->arena = d->arena == NULL ? palloc(cap) : repalloc(d->arena, cap);
		d->arena_cap = cap;
	}
	if (len > 0)
		memcpy(d->arena + off, p, len);
	d->arena_used = off + len;
	return off;
}

static void
put_cell(SiftStarDim *d, int c, uint32 i, int64 v, const char *p, uint32 len, bool isnull)
{
	d->null[c][i] = isnull;
	if (cls_of(&d->shape, c) == SSC_STR)
	{
		d->col[c][i] = isnull ? 0 : arena_put(d, p, len);
		d->len[c][i] = isnull ? 0 : len;
	}
	else if (!isnull && c < d->shape.nkeys && cls_of(&d->shape, c) == SSC_F64)
	{
		double		f;

		memcpy(&f, &v, sizeof(f));
		d->col[c][i] = sift_distinct_f64_bits(f);
	}
	else
		d->col[c][i] = isnull ? 0 : (uint64) v;
}

static bool
hash_add(SiftStarDim *d, const SiftStarRow *row)
{
	const SiftStarShape *sh = &d->shape;
	uint64		strs = 0;

	for (int k = 0; k < sh->nkeys; k++)
		strs += sh->kcls[k] == SSC_STR && !row->key_null[k] ? row->key_len[k] : 0;
	for (int c = 0; c < sh->npay; c++)
		strs += sh->pcls[c] == SSC_STR && !row->pay_null[c] ? row->pay_len[c] : 0;
	{
		const uint32 cap = d->nrows < d->cap ? d->cap : d->cap == 0 ? 64 : d->cap * 2;
		const uint64 need = TYPEALIGN(MAXIMUM_ALIGNOF, d->arena_used) + strs + (uint64) ncols_of(sh) * MAXIMUM_ALIGNOF;
		const uint64 arena = need <= d->arena_cap ? d->arena_cap : Max(d->arena_cap * 2, Max(need, 1024));

		const uint32 ht_cap = d->head != NULL ? d->ht_cap : 0;
		const uint64 bytes = table_bytes(sh, cap, d->nrows + 1, arena, ht_cap);

		if (bytes > MaxAllocSize || (d->nrows > 0 && bytes > sh->budget))
			return false;
	}
	if (d->nrows == d->cap)
		grow(d);
	for (int k = 0; k < sh->nkeys; k++)
		put_cell(d, k, d->nrows, row->key_i[k], row->key_p[k], row->key_len[k], row->key_null[k]);
	for (int c = 0; c < sh->npay; c++)
		put_cell(d, sh->nkeys + c, d->nrows, row->pay_i[c], row->pay_p[c], row->pay_len[c], row->pay_null[c]);
	if (sift_star_is_range(sh))
	{
		const bool	ok = !row->lo_null && !row->hi_null;

		d->lo[d->nrows] = row->lo;
		d->hi[d->nrows] = row->hi;
		d->period_ok[d->nrows] = ok;
		if (ok)
		{
			d->hull_min = Min(d->hull_min, row->lo);
			d->hull_max = Max(d->hull_max, row->hi);
		}
	}
	else if (sh->nkeys > 0 && sh->kcls[0] == SSC_INT && !row->key_null[0])
	{
		d->hull_min = Min(d->hull_min, row->key_i[0]);
		d->hull_max = Max(d->hull_max, row->key_i[0]);
	}
	d->nrows++;
	d->bytes = table_bytes(sh, d->cap, d->nrows, d->arena_cap, d->head != NULL ? d->ht_cap : 0);
	d->peak_bytes = Max(d->peak_bytes, d->bytes);
	return true;
}

/* The rows of a dense table into the hash form; false, the table left as it was, when they or the conversion overlap do not fit it */
static bool
leave_dense(SiftStarDim *d)
{
	const uint64 limit = Min(d->shape.budget, MaxAllocSize);
	const uint64 old_bytes = d->bytes;
	SiftStarDim h;
	uint32		cap = 64;
	uint64		hash_slots,
				hash_total,
				overlap;

	if (d->nrows == 0)
	{
		sift_star_dense_free(d);
		d->dcap = 0;
		d->dbase = 0;
		d->bytes = d->arena_cap;
		d->dense = false;
		return true;
	}
	sift_star_dim_init(&h, &d->shape);
	h.dense = false;
	while (cap < d->nrows && cap <= PG_UINT32_MAX / 2)
		cap *= 2;
	hash_slots = table_bytes(&h.shape, cap, d->nrows, 0, 0);
	hash_total = hash_slots + d->arena_cap;
	overlap = old_bytes + hash_slots;
	if (hash_total > limit || overlap > limit)
		return false;
	grow_to(&h, cap);
	for (uint64 s = sift_star_dense_next(d, 0); s < d->dcap; s = sift_star_dense_next(d, s + 1))
	{
		const uint32 i = h.nrows++;

		h.null[0][i] = false;
		h.col[0][i] = (uint64) (d->dbase + (int64) s);
		for (int c = 0; c < h.shape.npay; c++)
		{
			const bool	isnull = sift_star_pay_null(d, c, (uint32) s);

			h.null[1 + c][i] = isnull;
			h.col[1 + c][i] = isnull ? 0 : sift_star_dense_bits(d, c, (uint32) s);
			if (h.shape.pcls[c] == SSC_STR)
				h.len[1 + c][i] = isnull ? 0 : d->dlen[c][s];
		}
	}
	h.arena = d->arena;
	h.arena_used = d->arena_used;
	h.arena_cap = d->arena_cap;
	h.hull_min = d->hull_min;
	h.hull_max = d->hull_max;
	h.nnull = d->nnull;
	h.bytes = hash_total;
	h.peak_bytes = Max(Max(d->peak_bytes, overlap), hash_total);
	d->arena = NULL;
	d->arena_used = 0;
	d->arena_cap = 0;
	sift_star_dim_free(d);
	*d = h;
	return true;
}

bool
sift_star_dim_add(SiftStarDim *d, const SiftStarRow *row)
{
	if (d->dense && sift_star_dense_reserve(d, row))
	{
		SiftStarRow r = *row;

		for (int c = 0; c < d->shape.npay; c++)
			if (d->shape.pcls[c] == SSC_STR && !r.pay_null[c])
				r.pay_i[c] = (int64) arena_put(d, r.pay_p[c], r.pay_len[c]);
		sift_star_dense_put(d, &r);
		return true;
	}
	if (d->dense && !leave_dense(d))
		return false;
	return hash_add(d, row);
}

uint64
sift_star_row_hash(const SiftStarDim *d, uint32 i)
{
	uint64		h = 0;

	if (d->dense)
		return sift_star_mix64(sift_star_mix64((uint64) (d->dbase + (int64) i)));
	for (int k = 0; k < d->shape.nkeys; k++)
	{
		const uint64 kh = d->null[k][i] ? SIFT_STAR_NULL_KEY_HASH :
			d->shape.kcls[k] == SSC_STR ? sift_star_hash_bytes64(d->arena + d->col[k][i], d->len[k][i]) : sift_star_mix64(d->col[k][i]);

		h = sift_star_mix64(h * 31 + kh);
	}
	return h;
}


typedef struct Period
{
	int64		lo;
	int64		hi;
	uint32		row;
} Period;

static int
period_cmp(const void *a, const void *b)
{
	const Period *x = a,
			   *y = b;

	if (x->lo != y->lo)
		return x->lo < y->lo ? -1 : 1;
	if (x->hi != y->hi)
		return x->hi < y->hi ? -1 : 1;
	return (x->row > y->row) - (x->row < y->row);
}

/* the periods that are not NULL sorted by their lo, with a segment tree of the largest hi over them: a point is looked up by a binary search and a descent (sift_star_range_hits) */
static void
range_index(SiftStarDim *d)
{
	Period	   *ps = palloc(Max(d->nrows, 1) * sizeof(Period));

	d->nrng = 0;
	for (uint32 i = 0; i < d->nrows; i++)
		if (d->period_ok[i])
			ps[d->nrng++] = (Period) {d->lo[i], d->hi[i], i};
	qsort(ps, d->nrng, sizeof(Period), period_cmp);
	for (d->rng_size = 1; d->rng_size < d->nrng; d->rng_size *= 2)
		;
	d->rng_ord = palloc(Max(d->nrng, 1) * sizeof(uint32));
	d->rng_lo = palloc(Max(d->nrng, 1) * sizeof(int64));
	d->rng_hi = palloc(Max(d->nrng, 1) * sizeof(int64));
	d->rng_max = palloc(2 * d->rng_size * sizeof(int64));
	d->rng_disjoint = true;
	for (uint32 i = 0; i < d->rng_size; i++)
		d->rng_max[d->rng_size + i] = i < d->nrng ? ps[i].hi : PG_INT64_MIN;
	for (uint32 i = 0; i < d->nrng; i++)
	{
		d->rng_ord[i] = ps[i].row;
		d->rng_lo[i] = ps[i].lo;
		d->rng_hi[i] = ps[i].hi;
		d->rng_disjoint &= i + 1 == d->nrng || ps[i].hi < ps[i + 1].lo;
	}
	for (uint32 i = d->rng_size; i-- > 1;)
		d->rng_max[i] = Max(d->rng_max[2 * i], d->rng_max[2 * i + 1]);
	pfree(ps);
}

/* the index of the keys added so far, built as they come: at least two slots a row, every row of the table in it */
static void
key_index_room(SiftStarDim *d)
{
	uint64		cap = Max((uint64) d->ht_cap * 2, 16);

	if (d->head != NULL && (uint64) d->ht_cap >= (uint64) 2 * d->nrows)
		return;
	while (cap < (uint64) 2 * d->nrows)
		cap *= 2;
	if (d->head != NULL)
		pfree(d->head);
	d->head = NULL;
	d->ht_cap = (uint32) cap;
	d->head = palloc0((Size) d->ht_cap * sizeof(uint32));
	d->bytes = table_bytes(&d->shape, d->cap, d->nrows, d->arena_cap, d->ht_cap);
	d->peak_bytes = Max(d->peak_bytes, d->bytes);
	for (uint32 i = 0; i + 1 < d->nrows; i++)
	{
		uint32		slot = (uint32) sift_star_row_hash(d, i) & (d->ht_cap - 1);

		while (d->head[slot] != 0)
			slot = (slot + 1) & (d->ht_cap - 1);
		d->head[slot] = i + 1;
	}
}

/* the last row added is kept in the index of the keys, or dropped when its keys are there already */
static void
keep_new_key(SiftStarDim *d, uint64 arena_used)
{
	const uint32 i = d->nrows - 1;
	uint32		slot;

	key_index_room(d);
	for (slot = (uint32) sift_star_row_hash(d, i) & (d->ht_cap - 1); d->head[slot] != 0; slot = (slot + 1) & (d->ht_cap - 1))
		if (sift_star_rows_equal(d, d->head[slot] - 1, i))
		{
			d->nrows--;
			d->arena_used = arena_used;
			d->bytes = table_bytes(&d->shape, d->cap, d->nrows, d->arena_cap, d->ht_cap);
	d->peak_bytes = Max(d->peak_bytes, d->bytes);
			return;
		}
	d->head[slot] = i + 1;
}

bool
sift_star_dim_add_key(SiftStarDim *d, const SiftStarRow *row)
{
	const uint64 arena_used = d->arena_used;
	SiftStarRow keys = *row;
	bool		added;

	if (d->dense && !row->key_null[0] && sift_star_dense_row(d, row->key_i[0]) != 0)
		return true;
	for (int c = 0; c < d->shape.npay; c++)
		keys.pay_null[c] = true;
	added = sift_star_dim_add(d, &keys);
	if (added && !d->dense)
		keep_new_key(d, arena_used);
	return added;
}

void
sift_star_dim_finish(SiftStarDim *d)
{
	uint32		inserted = 0;

	if (sift_star_preserves_dim(d->shape.mode))
		d->matched = palloc0(sift_star_matched_bytes(d));
	if (d->dense)
	{
		sift_star_dense_finish(d);
		return;
	}
	if (sift_star_is_range(&d->shape))
	{
		range_index(d);
		d->unique_keys = false;
		d->finished = true;
		return;
	}
	if (d->head != NULL)
	{
		d->ndistinct = d->nrows;
		d->unique_keys = true;
		sift_star_keep_exact(d);
		d->finished = true;
		return;
	}
	d->ht_cap = 16;
	while (d->ht_cap < 2 * d->nrows)
		d->ht_cap *= 2;
	d->head = palloc0(d->ht_cap * sizeof(uint32));
	d->next = palloc0(Max(d->nrows, 1) * sizeof(uint32));
	for (uint32 i = d->nrows; i-- > 0;)
	{
		uint32		slot;

		if ((i & 1023) == 0)
			CHECK_FOR_INTERRUPTS();
		if (sift_star_row_null_key(d, i))
			continue;
		inserted++;
		for (slot = (uint32) sift_star_row_hash(d, i) & (d->ht_cap - 1); d->head[slot] != 0; slot = (slot + 1) & (d->ht_cap - 1))
			if (sift_star_rows_equal(d, d->head[slot] - 1, i))
				break;
		if (d->head[slot] == 0)
			d->ndistinct++;
		d->next[i] = d->head[slot];
		d->head[slot] = i + 1;
	}
	d->unique_keys = d->ndistinct == inserted;
	sift_star_keep_exact(d);
	d->finished = true;
}

void
sift_star_dim_view(SiftStarDim *view, const SiftStarDim *table, const SiftStarShape *sh, const int *pay_of)
{
	*view = *table;
	view->shape = *sh;
	for (int c = 0; c < sh->npay; c++)
	{
		const int	from = sh->nkeys + pay_of[c];

		view->col[sh->nkeys + c] = table->col[from];
		view->len[sh->nkeys + c] = table->len[from];
		view->null[sh->nkeys + c] = table->null[from];
		view->shape.pwidth[c] = table->shape.pwidth[pay_of[c]];
		view->dpay[c] = table->dpay[pay_of[c]];
		view->dnull[c] = table->dnull[pay_of[c]];
		view->dlen[c] = table->dlen[pay_of[c]];
	}
}

void
sift_star_dim_free(SiftStarDim *d)
{
	if (d->lazy != NULL)
	{
		sift_star_lazy_close(d->lazy);
		d->lazy = NULL;
	}
	for (int c = 0; c < ncols_of(&d->shape); c++)
	{
		if (d->col[c] != NULL)
			pfree(d->col[c]);
		if (d->null[c] != NULL)
			pfree(d->null[c]);
		if (d->len[c] != NULL)
			pfree(d->len[c]);
	}
	if (d->arena != NULL)
		pfree(d->arena);
	if (d->lo != NULL)
		pfree(d->lo);
	if (d->hi != NULL)
		pfree(d->hi);
	if (d->period_ok != NULL)
		pfree(d->period_ok);
	if (d->rng_ord != NULL)
	{
		pfree(d->rng_ord);
		pfree(d->rng_lo);
		pfree(d->rng_hi);
		pfree(d->rng_max);
	}
	if (d->head != NULL)
		pfree(d->head);
	if (d->next != NULL)
		pfree(d->next);
	if (d->exact != NULL)
		pfree(d->exact);
	if (d->matched != NULL)
		pfree(d->matched);
	sift_star_dense_free(d);
	memset(d, 0, sizeof(*d));
}
