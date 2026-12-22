/*
 * col/granule/dec_alp.c - the doubles of an ALP chunk (see col/granule/enc_alp.c): the keys of the blob made doubles again (sift_col_f8_from_key), then the NaNs whose bits their
 * key does not give back put in their rows. A chunk written before the patches has 0 in their count and reads every NaN as the one of the keys.
 */
#include "core/host.h"

#include "col/compress.h"
#include "col/granule/int.h"
#include "core/cmp.h"
#include "core/span.h"

/* The NaNs an ALP chunk holds apart from its keys: their count is the second word of the blob's header, their positions and bits follow the blob */
typedef struct AlpPatches
{
	uint32		n;
	const char *pos;
	const char *bits;
} AlpPatches;

static uint32
alp_patch_at(const AlpPatches *p, uint32 i)
{
	uint32		at;

	memcpy(&at, p->pos + (uint64) i * 4, sizeof(at));
	return at;
}

static AlpPatches
alp_patches(const SiftChunk *c, uint32 whole)
{
	AlpPatches	p = {0};

	memcpy(&p.n, c->body + 4, sizeof(p.n));
	if (p.n == 0)
		return p;
	if (!sift_range_within(whole, sift_alp_patch_len(p.n), c->body_len))
		SIFT_FAIL_CORRUPT("sift: the %u patched NaNs of a float chunk do not fit its %u bytes", p.n, c->body_len);
	p.pos = c->body + whole;
	p.bits = p.pos + MAXALIGN((uint64) p.n * 4);
	for (uint32 i = 0; i < p.n; i++)
		if (alp_patch_at(&p, i) >= (uint32) c->nnonnull || (i > 0 && alp_patch_at(&p, i) <= alp_patch_at(&p, i - 1)))
			SIFT_FAIL_CORRUPT("sift: patch %u of a float chunk is at %u, out of order or past its %d values", i, alp_patch_at(&p, i), c->nnonnull);
	return p;
}

void
sift_alp_f8(const SiftChunk *c, int k0, int n, double *out)
{
	uint32		whole;
	SiftCc	   *cc = sift_cc_blob_open(c->body, c->body_len, c->nnonnull, &whole);
	const AlpPatches p = alp_patches(c, whole);

	if (n == c->nnonnull)
	{
		double	   *all = sift_alloc((n + SIFT_COL_PAD / 8) * sizeof(double));

		sift_cc_decode_f8(cc, all);
		memcpy(out, all, (Size) n * sizeof(double));
		sift_free(all);
	}
	else
	{
		int64	   *keys = sift_alloc(Max(n, 1) * sizeof(int64));

		sift_cc_decode_range(cc, k0, n, keys);
		sift_cck->f8_from_keys(keys, (uint32) n);
		if (n > 0)
			memcpy(out, keys, (Size) n * sizeof(double));
		sift_free(keys);
	}
	for (uint32 i = 0; i < p.n; i++)
	{
		const int64 at = (int64) alp_patch_at(&p, i) - k0;

		if (at >= 0 && at < n)
			memcpy(&out[at], p.bits + (uint64) i * 8, sizeof(double));
	}
	sift_cc_close(cc);
}

void
sift_alp_f8_sel(const SiftChunk *c, const uint32 *idx, int m, double *out)
{
	uint32		whole;
	SiftCc	   *cc = sift_cc_blob_open(c->body, c->body_len, c->nnonnull, &whole);
	const AlpPatches p = alp_patches(c, whole);
	int64	   *keys = sift_alloc(Max(m, 1) * sizeof(int64));
	uint32		i = 0;

	sift_cc_decode_sel(cc, idx, m, keys);
	sift_cck->f8_from_keys(keys, (uint32) m);
	if (m > 0)
		memcpy(out, keys, (Size) m * sizeof(double));
	for (int j = 0; j < m && i < p.n; j++)
	{
		while (i < p.n && alp_patch_at(&p, i) < idx[j])
			i++;
		if (i < p.n && alp_patch_at(&p, i) == idx[j])
			memcpy(&out[j], p.bits + (uint64) i * 8, sizeof(double));
	}
	sift_free(keys);
	sift_cc_close(cc);
}
