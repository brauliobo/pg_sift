/*
 * agg/star/dense.c - the dense form of the table of a dimension (agg/star/dense.h).
 */
/* check-memory: allow-allocs the slots of a dense table are held to the budget of its shape by sift_star_dense_add, which grows them */
#include "core/host.h"
#include "core/limits.h"

#include "port/pg_bitutils.h"

#include "agg/star/dense.h"

/* keys past these leave the form: the arithmetic of the slots of any span below them stays in an int64 */
#define DENSE_KEY_MAX	(PG_INT64_MAX / 4)
#define DENSE_MIN_CAP	64
#define DENSE_SMALL_BYTES 16384

static uint64
bitmap_bytes(uint64 cap)
{
	return (cap + 63) / 64 * sizeof(uint64);
}

uint64
sift_star_dense_bytes(const SiftStarShape *sh, uint64 cap, uint64 arena_cap)
{
	uint64		slot = 0;

	for (int c = 0; c < sh->npay; c++)
		slot += sift_star_pay_width(sh, c) + (sh->pcls[c] == SSC_STR ? sizeof(uint32) : 0);
	return cap * slot + bitmap_bytes(cap) * (1 + sh->npay) + arena_cap;
}

uint64
sift_star_arena_grown(const SiftStarDim *d, uint64 len)
{
	const uint64 need = TYPEALIGN(MAXIMUM_ALIGNOF, d->arena_used) + len;

	return d->arena_cap > 0 && need <= d->arena_cap ? d->arena_cap : Max(d->arena_cap * 2, Max(need, 1024));
}

static void
set_bit(uint64 *m, uint64 s, bool on)
{
	if (on)
		m[s >> 6] |= UINT64CONST(1) << (s & 63);
}

static void
put_value(void *pay, uint32 width, uint64 s, uint64 v)
{
	switch (width)
	{
		case 1:
			((int8 *) pay)[s] = (int8) v;
			break;
		case 2:
			((int16 *) pay)[s] = (int16) v;
			break;
		case 4:
			((int32 *) pay)[s] = (int32) v;
			break;
		default:
			((uint64 *) pay)[s] = v;
			break;
	}
}

static uint64 *
extend_bitmap(uint64 *bits, uint64 old_cap, uint64 cap)
{
	const Size	old = bitmap_bytes(old_cap);
	const Size	new = bitmap_bytes(cap);

	bits = repalloc(bits, new);
	memset((char *) bits + old, 0, new - old);
	return bits;
}

static void
extend_grid(SiftStarDim *d, uint64 cap)
{
	d->dhas = extend_bitmap(d->dhas, d->dcap, cap);
	for (int c = 0; c < d->shape.npay; c++)
	{
		d->dpay[c] = repalloc(d->dpay[c], (Size) cap * sift_star_pay_width(&d->shape, c));
		d->dnull[c] = extend_bitmap(d->dnull[c], d->dcap, cap);
		if (d->dlen[c] != NULL)
			d->dlen[c] = repalloc(d->dlen[c], cap * sizeof(uint32));
	}
	d->dcap = (uint32) cap;
}

/* the slots [base, base + cap) for the keys the table holds, which move to them */
static void
regrid(SiftStarDim *d, int64 base, uint64 cap)
{
	const SiftStarShape *sh = &d->shape;
	uint64	   *has = palloc0(bitmap_bytes(cap));
	void	   *pay[SIFT_STAR_MAX_PAY];
	uint64	   *nul[SIFT_STAR_MAX_PAY];
	uint32	   *len[SIFT_STAR_MAX_PAY] = {0};

	for (int c = 0; c < sh->npay; c++)
	{
		pay[c] = palloc((Size) cap * sift_star_pay_width(sh, c));
		nul[c] = palloc0(bitmap_bytes(cap));
		if (sh->pcls[c] == SSC_STR)
			len[c] = palloc(cap * sizeof(uint32));
	}
	for (uint64 s = sift_star_dense_next(d, 0); s < d->dcap; s = sift_star_dense_next(d, s + 1))
	{
		const uint64 t = (uint64) (d->dbase + (int64) s - base);

		set_bit(has, t, true);
		for (int c = 0; c < sh->npay; c++)
		{
			const uint32 w = sift_star_pay_width(sh, c);

			memcpy((char *) pay[c] + t * w, (const char *) d->dpay[c] + s * w, w);
			set_bit(nul[c], t, (d->dnull[c][s >> 6] >> (s & 63)) & 1);
			if (len[c] != NULL)
				len[c][t] = d->dlen[c][s];
		}
	}
	d->peak_bytes = Max(d->peak_bytes, sift_star_dense_bytes(sh, d->dcap, d->arena_cap) + sift_star_dense_bytes(sh, cap, 0));
	sift_star_dense_free(d);
	d->dhas = has;
	for (int c = 0; c < sh->npay; c++)
	{
		d->dpay[c] = pay[c];
		d->dnull[c] = nul[c];
		d->dlen[c] = len[c];
	}
	d->dbase = base;
	d->dcap = (uint32) cap;
}

/* the most slots the budget leaves room for */
static uint64
cap_limit(const SiftStarShape *sh, uint64 arena_cap)
{
	const uint64 limit = Min(sh->budget, MaxAllocSize);
	const uint64 one = sift_star_dense_bytes(sh, 64, 0);
	const uint64 fixed = sift_star_dense_bytes(sh, 0, arena_cap);

	const uint64 slots = limit <= fixed ? 0 : (limit - fixed) / one * 64;

	return Min(slots, (uint64) sift_limit_or(lookup_dense_max, slots));
}

static bool
dense_fits_hash(const SiftStarShape *sh, uint64 cap, uint32 nrows)
{
	const uint64 dense = sift_star_dense_bytes(sh, cap, 0);
	const uint32 est = Max(nrows, sh->est_rows);

	if (sh->dense_span > 0 && cap <= (uint64) sh->dense_span * 2)
		return true;
	return dense <= DENSE_SMALL_BYTES || dense <= sift_star_hash_bytes(sh, est, 0) * 2;
}

/* Preserve slot offsets when growing upward; rebase only when base shifts. */
static void
widen(SiftStarDim *d, int64 base, uint64 cap)
{
	if (d->dcap > 0 && base == d->dbase)
		extend_grid(d, cap);
	else
		regrid(d, base, cap);
}

uint64
sift_star_dense_next(const SiftStarDim *d, uint64 s)
{
	const uint64 nwords = ((uint64) d->dcap + 63) / 64;
	uint64		w = s >> 6,
				bits;

	if (s >= d->dcap)
		return d->dcap;
	for (bits = d->dhas[w] & (~UINT64CONST(0) << (s & 63)); bits == 0; bits = d->dhas[w])
		if (++w == nwords)
			return d->dcap;
	return (w << 6) + pg_rightmost_one_pos64(bits);
}

static uint8
payload_width(int64 value)
{
	if (value >= PG_INT8_MIN && value <= PG_INT8_MAX)
		return 1;
	if (value >= PG_INT16_MIN && value <= PG_INT16_MAX)
		return 2;
	return value >= PG_INT32_MIN && value <= PG_INT32_MAX ? 4 : 8;
}

static void
widen_payload(SiftStarDim *d, const SiftStarShape *shape)
{
	for (int c = 0; c < shape->npay; c++)
		if (shape->pwidth[c] != d->shape.pwidth[c] && d->dcap > 0)
		{
			d->dpay[c] = repalloc(d->dpay[c], (Size) d->dcap * shape->pwidth[c]);
			for (uint32 s = d->dcap; s > 0; s--)
				if (sift_star_dense_has(d, s - 1))
					put_value(d->dpay[c], shape->pwidth[c], s - 1, sift_star_dense_bits(d, c, s - 1));
		}
	d->shape = *shape;
	if (d->dcap > 0)
	{
		d->bytes = sift_star_dense_bytes(&d->shape, d->dcap, d->arena_cap);
		d->peak_bytes = Max(d->peak_bytes, d->bytes);
	}
}

bool
sift_star_dense_reserve(SiftStarDim *d, const SiftStarRow *row)
{
	SiftStarShape shape = d->shape;
	const uint64 limit = Min(shape.budget, MaxAllocSize);
	const int64 k = row->key_i[0];
	uint64		strs = 0,
				arena_cap,
				cap = d->dcap;
	int64		base = d->dbase;
	bool		pay_grows = false,
				need_widen;

	if (row->key_null[0] || k < -DENSE_KEY_MAX || k > DENSE_KEY_MAX || sift_star_dense_row(d, k) != 0)
		return false;
	for (int c = 0; c < shape.npay; c++)
	{
		if (shape.pcls[c] == SSC_INT && !row->pay_null[c])
		{
			shape.pwidth[c] = Max(shape.pwidth[c], payload_width(row->pay_i[c]));
			pay_grows |= shape.pwidth[c] != d->shape.pwidth[c];
		}
		else if (shape.pcls[c] == SSC_STR && !row->pay_null[c])
			strs += row->pay_len[c] + MAXIMUM_ALIGNOF;
	}
	arena_cap = strs == 0 ? d->arena_cap : sift_star_arena_grown(d, strs);
	need_widen = d->dcap == 0 || (uint64) k - (uint64) d->dbase >= d->dcap;
	if (need_widen)
	{
		const int64 lo = d->nrows > 0 ? Min(d->hull_min, k) : k;
		const int64 hi = d->nrows > 0 ? Max(d->hull_max, k) : k;
		const uint64 span = (uint64) (hi - lo) + 1;
		const uint64 cap_lim = Min(cap_limit(&shape, arena_cap), PG_UINT32_MAX / 2);

		cap = Min(Max(Max(span, (uint64) d->dcap * 2), DENSE_MIN_CAP), cap_lim);
		if (cap < span || cap <= d->dcap || !dense_fits_hash(&shape, cap, d->nrows + 1))
			return false;
		/* Preserve slot offsets when growing upward; rebase only when k falls outside [dbase, dbase + cap). */
		base = d->dcap == 0 ? lo : k < d->dbase ? lo - (int64) (cap - span) : Max(d->dbase, hi - (int64) cap + 1);
		if (d->dcap > 0 && base != d->dbase &&
			sift_star_dense_bytes(&shape, d->dcap, d->arena_cap) + sift_star_dense_bytes(&shape, cap, 0) > limit)
			return false;
	}
	else if (pay_grows)
	{
		if (sift_star_dense_bytes(&shape, d->dcap, arena_cap) > limit || !dense_fits_hash(&shape, d->dcap, d->nrows + 1))
			return false;
	}
	else if (strs > 0 && sift_star_dense_bytes(&shape, d->dcap, arena_cap) > limit)
		return false;
	if (pay_grows)
		widen_payload(d, &shape);
	if (need_widen)
		widen(d, base, cap);
	return true;
}

void
sift_star_dense_put(SiftStarDim *d, const SiftStarRow *row)
{
	const SiftStarShape *sh = &d->shape;
	const int64 k = row->key_i[0];
	const uint64 s = (uint64) (k - d->dbase);

	set_bit(d->dhas, s, true);
	for (int c = 0; c < sh->npay; c++)
	{
		const bool	isnull = row->pay_null[c];

		set_bit(d->dnull[c], s, isnull);
		put_value(d->dpay[c], sift_star_pay_width(sh, c), s, isnull ? 0 : (uint64) row->pay_i[c]);
		if (sh->pcls[c] == SSC_STR)
			d->dlen[c][s] = isnull ? 0 : row->pay_len[c];
	}
	d->hull_min = Min(d->hull_min, k);
	d->hull_max = Max(d->hull_max, k);
	d->nrows++;
	d->bytes = sift_star_dense_bytes(sh, d->dcap, d->arena_cap);
	d->peak_bytes = Max(d->peak_bytes, d->bytes);
}

void
sift_star_dense_finish(SiftStarDim *d)
{
	d->unique_keys = true;
	d->ndistinct = (uint32) d->nrows;
	sift_star_keep_exact(d);
	d->finished = true;
}

void
sift_star_dense_free(SiftStarDim *d)
{
	if (d->dhas != NULL)
		pfree(d->dhas);
	d->dhas = NULL;
	for (int c = 0; c < d->shape.npay; c++)
	{
		if (d->dpay[c] != NULL)
			pfree(d->dpay[c]);
		if (d->dnull[c] != NULL)
			pfree(d->dnull[c]);
		if (d->dlen[c] != NULL)
			pfree(d->dlen[c]);
		d->dpay[c] = d->dnull[c] = NULL;
		d->dlen[c] = NULL;
	}
}
