/*
 * agg/osa/tdigest.c - vectorized mergeable T-Digest sketch (agg/osa/tdigest.h).
 */
#include <math.h>
#include <string.h>

#include "agg/osa/tdigest.h"

#define TD_MAGIC	0x54444731u	/* "TDG1" */
#define TD_PI		3.14159265358979323846

typedef struct TdWireHdr
{
	uint32		magic;
	uint32		ncents;
	double		compression;
	double		total_weight;
	double		min_val;
	double		max_val;
	uint64		neg_inf_count;
	uint64		pos_inf_count;
	uint64		nan_count;
} TdWireHdr;

static inline double
k1_scale(double q, double compression)
{
	double		x = 2.0 * q - 1.0;

	if (x <= -1.0)
		x = -1.0;
	else if (x >= 1.0)
		x = 1.0;
	return (compression / (2.0 * TD_PI)) * asin(x);
}

static int
cmp_centroid(const void *a, const void *b)
{
	const SiftTDigestCentroid *ca = (const SiftTDigestCentroid *) a;
	const SiftTDigestCentroid *cb = (const SiftTDigestCentroid *) b;

	return ca->mean < cb->mean ? -1 : (ca->mean > cb->mean ? 1 : 0);
}

static void
ensure_cents(SiftTDigest *td, uint32 need)
{
	uint32		ncap;

	if (need <= td->cap_cents)
		return;
	ncap = td->cap_cents ? td->cap_cents * 2 : 64;
	while (ncap < need)
		ncap *= 2;
	SIFT_REGROW_IN(td->cxt, td->cents, (size_t) ncap * sizeof(SiftTDigestCentroid));
	td->cap_cents = ncap;
}

static void
ensure_buf(SiftTDigest *td, uint32 need)
{
	uint32		ncap;

	if (need <= td->cap_buf)
		return;
	ncap = td->cap_buf ? td->cap_buf * 2 : SIFT_TDIGEST_BUF_MIN;
	while (ncap < need)
		ncap *= 2;
	SIFT_REGROW_IN(td->cxt, td->buf, (size_t) ncap * sizeof(double));
	td->cap_buf = ncap;
}

static uint32
buf_limit(const SiftTDigest *td)
{
	const uint32 lim = (uint32) (td->compression * 5.0);

	return lim < SIFT_TDIGEST_BUF_MIN ? SIFT_TDIGEST_BUF_MIN : lim;
}

void
sift_tdigest_init(SiftTDigest *td, MemoryContext cxt, double compression)
{
	memset(td, 0, sizeof(*td));
	td->cxt = cxt;
	td->compression = compression >= 20.0 ? compression : SIFT_TDIGEST_DEFAULT_COMPRESSION;
	td->min_val = INFINITY;
	td->max_val = -INFINITY;
}

void
sift_tdigest_reset(SiftTDigest *td)
{
	td->total_weight = 0.0;
	td->min_val = INFINITY;
	td->max_val = -INFINITY;
	td->neg_inf_count = 0;
	td->pos_inf_count = 0;
	td->nan_count = 0;
	td->ncents = 0;
	td->nbuf = 0;
}

void
sift_tdigest_free(SiftTDigest *td)
{
	if (td->cents != NULL)
		pfree(td->cents);
	if (td->buf != NULL)
		pfree(td->buf);
	td->cents = NULL;
	td->buf = NULL;
	td->cap_cents = td->ncents = 0;
	td->cap_buf = td->nbuf = 0;
}

static void
compress_centroids(SiftTDigest *td, SiftTDigestCentroid *work, uint32 nwork)
{
	double		total = 0.0;
	double		weight_so_far = 0.0;
	double		k_limit;
	SiftTDigestCentroid cur;
	uint32		out = 0;

	if (nwork == 0)
	{
		td->ncents = 0;
		td->total_weight = 0.0;
		return;
	}
	qsort(work, nwork, sizeof(SiftTDigestCentroid), cmp_centroid);
	for (uint32 i = 0; i < nwork; i++)
		total += work[i].weight;
	if (work[0].mean < td->min_val)
		td->min_val = work[0].mean;
	if (work[nwork - 1].mean > td->max_val)
		td->max_val = work[nwork - 1].mean;
	cur = work[0];
	k_limit = k1_scale(0.0, td->compression) + 1.0;
	for (uint32 i = 1; i < nwork; i++)
	{
		const double next_w = cur.weight + work[i].weight;
		const double q_next = (weight_so_far + next_w) / total;

		if (k1_scale(q_next, td->compression) <= k_limit)
		{
			cur.mean += (work[i].mean - cur.mean) * (work[i].weight / next_w);
			cur.weight = next_w;
		}
		else
		{
			work[out++] = cur;
			weight_so_far += cur.weight;
			k_limit = k1_scale(weight_so_far / total, td->compression) + 1.0;
			cur = work[i];
		}
	}
	work[out++] = cur;
	ensure_cents(td, out);
	memcpy(td->cents, work, (size_t) out * sizeof(SiftTDigestCentroid));
	td->ncents = out;
	td->total_weight = total;
}

void
sift_tdigest_compress(SiftTDigest *td)
{
	const uint32 nwork = td->ncents + td->nbuf;
	SiftTDigestCentroid *work;

	if (td->nbuf == 0 && td->ncents <= (uint32) (td->compression * 1.5))
		return;
	if (nwork == 0)
		return;
	work = (SiftTDigestCentroid *) MemoryContextAlloc(td->cxt, (size_t) nwork * sizeof(SiftTDigestCentroid));
	if (td->ncents > 0)
		memcpy(work, td->cents, (size_t) td->ncents * sizeof(SiftTDigestCentroid));
	for (uint32 i = 0; i < td->nbuf; i++)
	{
		work[td->ncents + i].mean = td->buf[i];
		work[td->ncents + i].weight = 1.0;
	}
	td->nbuf = 0;
	compress_centroids(td, work, nwork);
	pfree(work);
}

static inline bool
add_special(SiftTDigest *td, double x, uint64 w)
{
	if (isnan(x))
	{
		td->nan_count += w;
		return true;
	}
	if (isinf(x))
	{
		if (x < 0.0)
			td->neg_inf_count += w;
		else
			td->pos_inf_count += w;
		return true;
	}
	return false;
}

void
sift_tdigest_add(SiftTDigest *td, double x)
{
	if (add_special(td, x, 1))
		return;
	if (td->nbuf == td->cap_buf)
	{
		const uint32 lim = buf_limit(td);

		if (td->nbuf >= lim)
			sift_tdigest_compress(td);
		else
			ensure_buf(td, Min(Max(td->cap_buf * 2, (uint32) SIFT_TDIGEST_BUF_MIN), lim));
	}
	td->buf[td->nbuf++] = x;
	td->total_weight += 1.0;
	if (x < td->min_val)
		td->min_val = x;
	if (x > td->max_val)
		td->max_val = x;
}

void
sift_tdigest_add_weighted(SiftTDigest *td, double x, double w)
{
	if (w <= 0.0)
		return;
	if (add_special(td, x, (uint64) llround(w)))
		return;
	if (w == 1.0)
	{
		sift_tdigest_add(td, x);
		return;
	}
	ensure_cents(td, td->ncents + 1);
	td->cents[td->ncents++] = (SiftTDigestCentroid) {.mean = x,.weight = w};
	td->total_weight += w;
	if (x < td->min_val)
		td->min_val = x;
	if (x > td->max_val)
		td->max_val = x;
	if (td->ncents > (uint32) (td->compression * 3.0))
		sift_tdigest_compress(td);
}

void
sift_tdigest_add_batch_f64(SiftTDigest *td, const double *vals, const uint64 *valid, uint16 n)
{
	const uint32 lim = buf_limit(td);

	if (n == 0)
		return;
	if (td->cap_buf < lim)
		ensure_buf(td, lim);
	if (valid == NULL)
	{
		for (uint16 i = 0; i < n; i++)
		{
			const double x = vals[i];

			if (add_special(td, x, 1))
				continue;
			if (td->nbuf == lim)
				sift_tdigest_compress(td);
			td->buf[td->nbuf++] = x;
			td->total_weight += 1.0;
			if (x < td->min_val)
				td->min_val = x;
			if (x > td->max_val)
				td->max_val = x;
		}
		return;
	}
	for (uint16 w = 0; w < (uint16) ((n + 63) / 64); w++)
	{
		uint64		bits = valid[w];

		if ((uint32) (w + 1) * 64 > n)
			bits &= (UINT64CONST(1) << (n & 63)) - 1;
		while (bits != 0)
		{
			const uint32 r = (uint32) w * 64 + (uint32) __builtin_ctzll(bits);
			const double x = vals[r];

			bits &= bits - 1;
			if (add_special(td, x, 1))
				continue;
			if (td->nbuf == lim)
				sift_tdigest_compress(td);
			td->buf[td->nbuf++] = x;
			td->total_weight += 1.0;
			if (x < td->min_val)
				td->min_val = x;
			if (x > td->max_val)
				td->max_val = x;
		}
	}
}

void
sift_tdigest_merge(SiftTDigest *dst, const SiftTDigest *src)
{
	const uint32 nwork = dst->ncents + dst->nbuf + src->ncents + src->nbuf;
	SiftTDigestCentroid *work;
	uint32		at = 0;

	dst->neg_inf_count += src->neg_inf_count;
	dst->pos_inf_count += src->pos_inf_count;
	dst->nan_count += src->nan_count;
	if (src->ncents == 0 && src->nbuf == 0)
		return;
	if (src->min_val < dst->min_val)
		dst->min_val = src->min_val;
	if (src->max_val > dst->max_val)
		dst->max_val = src->max_val;
	work = (SiftTDigestCentroid *) MemoryContextAlloc(dst->cxt, (size_t) nwork * sizeof(SiftTDigestCentroid));
	if (dst->ncents > 0)
	{
		memcpy(work + at, dst->cents, (size_t) dst->ncents * sizeof(SiftTDigestCentroid));
		at += dst->ncents;
	}
	for (uint32 i = 0; i < dst->nbuf; i++)
		work[at++] = (SiftTDigestCentroid) {.mean = dst->buf[i],.weight = 1.0};
	dst->nbuf = 0;
	if (src->ncents > 0)
	{
		memcpy(work + at, src->cents, (size_t) src->ncents * sizeof(SiftTDigestCentroid));
		at += src->ncents;
	}
	for (uint32 i = 0; i < src->nbuf; i++)
		work[at++] = (SiftTDigestCentroid) {.mean = src->buf[i],.weight = 1.0};
	compress_centroids(dst, work, at);
	pfree(work);
}

uint64
sift_tdigest_count(const SiftTDigest *td)
{
	return td->neg_inf_count + (uint64) llround(td->total_weight) + td->pos_inf_count + td->nan_count;
}

static double
finite_quantile(const SiftTDigest *td, double target)
{
	double		weight_so_far;
	const SiftTDigestCentroid *c = td->cents;
	const uint32 n = td->ncents;

	if (n == 0)
		return NAN;
	if (n == 1)
		return c[0].mean;
	if (target <= c[0].weight * 0.5)
	{
		if (c[0].weight <= 1.0)
			return td->min_val;
		return td->min_val + (c[0].mean - td->min_val) * (target / (c[0].weight * 0.5));
	}
	if (target >= td->total_weight - c[n - 1].weight * 0.5)
	{
		if (c[n - 1].weight <= 1.0)
			return td->max_val;
		return c[n - 1].mean + (td->max_val - c[n - 1].mean) *
			((target - (td->total_weight - c[n - 1].weight * 0.5)) / (c[n - 1].weight * 0.5));
	}
	weight_so_far = c[0].weight * 0.5;
	for (uint32 i = 0; i + 1 < n; i++)
	{
		const double dw = (c[i].weight + c[i + 1].weight) * 0.5;

		if (weight_so_far + dw >= target)
		{
			const double z = dw > 0.0 ? (target - weight_so_far) / dw : 0.0;

			return c[i].mean + (c[i + 1].mean - c[i].mean) * z;
		}
		weight_so_far += dw;
	}
	return td->max_val;
}

double
sift_tdigest_quantile(SiftTDigest *td, double q)
{
	double		total;
	double		idx;

	if (td->nbuf > 0)
		sift_tdigest_compress(td);
	total = (double) td->neg_inf_count + td->total_weight + (double) td->pos_inf_count + (double) td->nan_count;
	if (total <= 0.0)
		return NAN;
	if (q <= 0.0)
	{
		if (td->neg_inf_count > 0)
			return -INFINITY;
		if (td->ncents > 0)
			return td->min_val;
		return td->pos_inf_count > 0 ? INFINITY : NAN;
	}
	if (q >= 1.0)
	{
		if (td->nan_count > 0)
			return NAN;
		if (td->pos_inf_count > 0)
			return INFINITY;
		return td->ncents > 0 ? td->max_val : -INFINITY;
	}
	idx = q * total;
	if (idx < (double) td->neg_inf_count)
		return -INFINITY;
	idx -= (double) td->neg_inf_count;
	if (idx < td->total_weight)
		return finite_quantile(td, idx);
	idx -= td->total_weight;
	if (idx < (double) td->pos_inf_count)
		return INFINITY;
	return NAN;
}

double
sift_tdigest_disc(SiftTDigest *td, double q)
{
	double		total;
	double		idx;
	double		acc = 0.0;

	if (td->nbuf > 0)
		sift_tdigest_compress(td);
	total = (double) td->neg_inf_count + td->total_weight + (double) td->pos_inf_count + (double) td->nan_count;
	if (total <= 0.0)
		return NAN;
	idx = ceil(q * total);
	if (idx < 1.0)
		idx = 1.0;
	if (idx <= (double) td->neg_inf_count)
		return -INFINITY;
	idx -= (double) td->neg_inf_count;
	if (idx <= td->total_weight)
	{
		for (uint32 i = 0; i < td->ncents; i++)
		{
			acc += td->cents[i].weight;
			if (acc >= idx)
				return td->cents[i].mean;
		}
		return td->max_val;
	}
	idx -= td->total_weight;
	if (idx <= (double) td->pos_inf_count)
		return INFINITY;
	return NAN;
}

size_t
sift_tdigest_encoded_size(SiftTDigest *td)
{
	if (td->nbuf > 0)
		sift_tdigest_compress(td);
	return sizeof(TdWireHdr) + (size_t) td->ncents * sizeof(SiftTDigestCentroid);
}

size_t
sift_tdigest_encode(SiftTDigest *td, uint8 *dst, size_t cap)
{
	const size_t need = sift_tdigest_encoded_size(td);
	TdWireHdr	hdr;

	if (cap < need)
		return 0;
	hdr = (TdWireHdr) {
		.magic = TD_MAGIC,
		.ncents = td->ncents,
		.compression = td->compression,
		.total_weight = td->total_weight,
		.min_val = td->min_val,
		.max_val = td->max_val,
		.neg_inf_count = td->neg_inf_count,
		.pos_inf_count = td->pos_inf_count,
		.nan_count = td->nan_count
	};
	memcpy(dst, &hdr, sizeof(hdr));
	if (td->ncents > 0)
		memcpy(dst + sizeof(hdr), td->cents, (size_t) td->ncents * sizeof(SiftTDigestCentroid));
	return need;
}

bool
sift_tdigest_decode(SiftTDigest *td, const uint8 *src, size_t len)
{
	TdWireHdr	hdr;

	if (len < sizeof(TdWireHdr))
		return false;
	memcpy(&hdr, src, sizeof(hdr));
	if (hdr.magic != TD_MAGIC || len != sizeof(TdWireHdr) + (size_t) hdr.ncents * sizeof(SiftTDigestCentroid))
		return false;
	td->compression = hdr.compression >= 20.0 ? hdr.compression : SIFT_TDIGEST_DEFAULT_COMPRESSION;
	td->total_weight = hdr.total_weight;
	td->min_val = hdr.min_val;
	td->max_val = hdr.max_val;
	td->neg_inf_count = hdr.neg_inf_count;
	td->pos_inf_count = hdr.pos_inf_count;
	td->nan_count = hdr.nan_count;
	td->nbuf = 0;
	ensure_cents(td, hdr.ncents);
	if (hdr.ncents > 0)
		memcpy(td->cents, src + sizeof(hdr), (size_t) hdr.ncents * sizeof(SiftTDigestCentroid));
	td->ncents = hdr.ncents;
	return true;
}
