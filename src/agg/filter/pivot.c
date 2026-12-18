/*
 * agg/filter/pivot.c - the clause bitmaps of up to 64 FILTER (WHERE ..) clauses of a batch (agg/filter/pivot.h).
 */
#include "agg/filter/pivot.h"
#include "core/popcount.h"

struct SiftFilterMasks
{
	MemoryContext cx;
	int			nfilters;
	uint16		n_raw;
	bool		rows_valid;
	bool		sliced;
	uint64		active[SIFT_VEC_WORDS];
	uint64	   *bits;			/* nfilters x SIFT_VEC_WORDS */
	uint64	   *base_bits;		/* lazy copy of evaluated bits while slicing a batch */
	uint64	   *rows;			/* SIFT_VEC_LEN */
};

SiftFilterMasks *
sift_fmasks_create(MemoryContext cx, int nfilters)
{
	SiftFilterMasks *m = MemoryContextAllocZero(cx, sizeof(SiftFilterMasks));

	SIFT_INVARIANT(nfilters >= 0 && nfilters <= SIFT_PIVOT_MAX_FILTERS, "filter masks: %d clauses", nfilters);
	m->cx = cx;
	m->nfilters = nfilters;
	m->bits = MemoryContextAlloc(cx, sizeof(uint64) * SIFT_VEC_WORDS * Max(nfilters, 1));
	m->rows = MemoryContextAlloc(cx, sizeof(uint64) * SIFT_VEC_LEN);
	return m;
}

uint32
sift_batch_mask_copy(uint64 *dst, const SiftBatchSel *bs)
{
	const uint32 words = (bs->n_raw + 63) / 64;

	if (words > 0)
	{
		memcpy(dst, bs->mask, sizeof(uint64) * words);
		if ((bs->n_raw & 63) != 0)
			dst[words - 1] &= (UINT64_C(1) << (bs->n_raw & 63)) - 1;
	}
	if (words < SIFT_VEC_WORDS)
		memset(dst + words, 0, sizeof(uint64) * (SIFT_VEC_WORDS - words));
	return words;
}

static uint32
copy_active(SiftFilterMasks *m, const SiftBatchSel *bs)
{
	m->n_raw = bs->n_raw;
	return sift_batch_mask_copy(m->active, bs);
}

void
sift_fmasks_eval(SiftFilterMasks *m, const SiftBatchSel *bs, SiftPivotEval eval, void *ctx)
{
	copy_active(m, bs);
	for (int f = 0; f < m->nfilters; f++)
	{
		uint64	   *b = m->bits + (size_t) f * SIFT_VEC_WORDS;

		eval(ctx, f, m->active, b);
	}
	m->sliced = false;
	m->rows_valid = false;
}

void
sift_fmasks_slice(SiftFilterMasks *m, const SiftBatchSel *bs)
{
	const uint32 words = copy_active(m, bs);
	const size_t nbytes = sizeof(uint64) * SIFT_VEC_WORDS * Max(m->nfilters, 1);

	if (!m->sliced)
	{
		if (m->base_bits == NULL)
			m->base_bits = MemoryContextAlloc(m->cx, nbytes);
		memcpy(m->base_bits, m->bits, nbytes);
		m->sliced = true;
	}
	for (int f = 0; f < m->nfilters; f++)
	{
		const uint64 *src = m->base_bits + (size_t) f * SIFT_VEC_WORDS;
		uint64	   *dst = m->bits + (size_t) f * SIFT_VEC_WORDS;

		for (uint32 w = 0; w < words; w++)
			dst[w] = src[w] & m->active[w];
		if (words < SIFT_VEC_WORDS)
			memset(dst + words, 0, sizeof(uint64) * (SIFT_VEC_WORDS - words));
	}
	m->rows_valid = false;
}

const uint64 *
sift_fmasks_bits(const SiftFilterMasks *m, int f)
{
	return m->bits + (size_t) f * SIFT_VEC_WORDS;
}

static void sift_pivot_transpose64(uint64 *a);

const uint64 *
sift_fmasks_rows(SiftFilterMasks *m)
{
	if (!m->rows_valid)
	{
		const uint32 words = (m->n_raw + 63) / 64;

		for (uint32 w = 0; w < words; w++)
		{
			uint64		blk[64];

			for (int f = 0; f < 64; f++)
				blk[f] = f < m->nfilters ? m->bits[(size_t) f * SIFT_VEC_WORDS + w] : 0;
			sift_pivot_transpose64(blk);
			memcpy(m->rows + w * 64, blk, sizeof(blk));
		}
		m->rows_valid = true;
	}
	return m->rows;
}

void
sift_fmasks_union_rows(const SiftFilterMasks *m, uint64 clauses, const SiftBatchSel *bs, SiftBatchSel *out)
{
	const int	words = (bs->n_raw + 63) / 64;

	memset(out->mask, 0, sizeof(out->mask));
	for (uint64 c = clauses; c != 0; c &= c - 1)
	{
		const uint64 *bits = sift_fmasks_bits(m, __builtin_ctzll(c));

		for (int w = 0; w < words; w++)
			out->mask[w] |= bits[w] & bs->mask[w];
	}
	out->n_active = 0;
	for (int w = 0; w < words; w++)
		out->n_active += sift_pc64(out->mask[w]);
	out->n_raw = bs->n_raw;
	out->all_active = out->n_active == out->n_raw;
	out->has_sel = false;
}

void
sift_fmasks_free(SiftFilterMasks *m)
{
	pfree(m->bits);
	if (m->base_bits != NULL)
		pfree(m->base_bits);
	pfree(m->rows);
	pfree(m);
}

static void
sift_pivot_transpose64(uint64 *a)
{
	uint64		m = UINT64_C(0x00000000FFFFFFFF);

	for (int j = 32; j != 0; j >>= 1, m ^= m << j)
		for (int k = 0; k < 64; k = (k + j + 1) & ~j)
		{
			uint64		t = ((a[k] >> j) ^ a[k + j]) & m;

			a[k] ^= t << j;
			a[k + j] ^= t;
		}
}
