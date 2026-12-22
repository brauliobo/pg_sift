/*
 * col/granule/dec_alprd.c - the doubles of an ALP_RD chunk (see put_alp_rd of col/granule/enc.c): the left part of each from its table or the list of exceptions, the right part as
 * stored, the dropped low zero bits put back. The header is read and checked once (sift_alp_rd_open), then any range or selection of rows is decoded from it.
 */
#include "core/host.h"

#include "col/granule/int.h"
#include "core/cmp.h"

static uint64
get_bits(const uint8 *p, uint64 len, uint64 at, int w)
{
	uint64		byte = at >> 3,
				acc = 0;

	memcpy(&acc, p + byte, Min(sizeof(acc), len - byte));
#ifdef WORDS_BIGENDIAN
	acc = __builtin_bswap64(acc);
#endif
	return (acc >> (at & 7)) & ((UINT64CONST(1) << w) - 1);
}

/* The row of entry k of the list of rows whose left part is not in the table */
static uint32
exc_pos(const SiftAlpRd *rd, uint32 k)
{
	uint16		pos;

	memcpy(&pos, rd->exc + 2 * (uint64) k, 2);
	return pos;
}

void
sift_alp_rd_open(const SiftChunk *c, SiftAlpRd *rd)
{
	const uint8 *body = (const uint8 *) c->body;
	const uint64 head = 8 + sizeof(rd->dict);
	uint8		flags;
	int			lb;
	uint64		elen;

	if (c->body_len < head)
		SIFT_FAIL_CORRUPT("sift: the %u values of a chunk of encoding %u need %llu bytes of its %u", c->nnonnull, c->enc, (unsigned long long) head, c->body_len);
	lb = body[0];
	rd->nd = body[1];
	rd->tz = body[2];
	flags = body[3];
	rd->nn = c->nnonnull;
	memcpy(&rd->n_exc, body + 4, 4);
	if (lb < SIFT_ALP_RD_MIN_LEFT || lb > SIFT_ALP_RD_MAX_LEFT || rd->nd > SIFT_ALP_RD_DICT || rd->tz > SIFT_ALPRD_MAX_TZ || lb + rd->tz >= 64 ||
		(flags & ~SIFT_ALPRD_HAS_EXC) || ((flags & SIFT_ALPRD_HAS_EXC) == 0 && rd->n_exc != 0) || rd->n_exc > rd->nn)
		SIFT_FAIL_CORRUPT("sift: a split-bits chunk of %u bytes does not hold its %u values of %d left bits", c->body_len, rd->nn, lb);
	rd->rb = 64 - lb - rd->tz;
	rd->clen = MAXALIGN(((uint64) rd->nn * 3 + 7) / 8);
	rd->rlen = MAXALIGN(((uint64) rd->nn * rd->rb + 7) / 8);
	elen = MAXALIGN((uint64) rd->n_exc * 4);
	if (c->body_len < head + rd->clen + rd->rlen + elen)
		SIFT_FAIL_CORRUPT("sift: a split-bits chunk of %u bytes does not hold its %u values of %d left bits", c->body_len, rd->nn, lb);
	memcpy(rd->dict, body + 8, sizeof(rd->dict));
	rd->codes = body + head;
	rd->rights = rd->codes + rd->clen;
	rd->exc = rd->rights + rd->rlen;
}

/* The first exception at or after row k, searched from entry from */
static uint32
exc_seek(const SiftAlpRd *rd, uint32 from, uint32 k)
{
	uint32		hi = rd->n_exc;

	SIFT_BISECT(uint32, m, from, hi, exc_pos(rd, m) < k);
	return from;
}

/* Row i; *x is the first exception at or after it, moved past it when it is the row's */
static double
row_f8(const SiftAlpRd *rd, uint32 i, uint32 *x)
{
	uint64		code = get_bits(rd->codes, rd->clen, (uint64) i * 3, 3),
				left,
				u;
	double		d;

	if (code >= (uint64) rd->nd)
		SIFT_FAIL_CORRUPT("sift: a split-bits chunk holds the code %llu of a table of %d", (unsigned long long) code, rd->nd);
	left = rd->dict[code];
	if (*x < rd->n_exc && exc_pos(rd, *x) == i)
	{
		uint16		l;

		memcpy(&l, rd->exc + 2 * (uint64) rd->n_exc + 2 * (uint64) *x, 2);
		left = l;
		(*x)++;
	}
	u = ((left << rd->rb) | get_bits(rd->rights, rd->rlen, (uint64) i * rd->rb, rd->rb)) << rd->tz;
	memcpy(&d, &u, 8);
	return d;
}

void
sift_alp_rd_f8(const SiftAlpRd *rd, int k0, int k1, double *out)
{
	if (k1 <= k0)
		return;
	if (!sift_cck->alprd_decode_f8(rd->codes, rd->clen, rd->rights, rd->rlen,
								   rd->dict, (uint8) rd->nd, (uint8) rd->rb, (uint8) rd->tz,
								   (uint32) k0, (uint32) (k1 - k0), out))
	{
		uint32		x = exc_seek(rd, 0, k0);

		for (int i = k0; i < k1; i++)
			out[i - k0] = row_f8(rd, i, &x);
		return;
	}
	if (rd->n_exc > 0)
	{
		const uint64 rmask = ((UINT64CONST(1) << rd->rb) - 1) << rd->tz;
		const uint32 lshift = (uint32) rd->rb + (uint32) rd->tz;
		uint32		x = exc_seek(rd, 0, k0);

		for (; x < rd->n_exc; x++)
		{
			const uint32 pos = exc_pos(rd, x);
			uint16		l;
			uint64		u;

			if (pos >= (uint32) k1)
				break;
			memcpy(&l, rd->exc + 2 * (uint64) rd->n_exc + 2 * (uint64) x, 2);
			memcpy(&u, &out[pos - k0], sizeof(u));
			u = (u & rmask) | ((uint64) l << lshift);
			memcpy(&out[pos - k0], &u, sizeof(u));
		}
	}
}

void
sift_alp_rd_f8_sel(const SiftAlpRd *rd, const uint32 *idx, int m, double *out)
{
	uint32		x = 0;

	for (int k = 0; k < m; k++)
	{
		if (idx[k] >= rd->nn)
			SIFT_FAIL_CORRUPT("sift: values up to %d are read of a chunk that holds %d", (int) idx[k] + 1, (int) rd->nn);
		x = exc_seek(rd, k > 0 && idx[k] > idx[k - 1] ? x : 0, idx[k]);
		out[k] = row_f8(rd, idx[k], &x);
	}
}
