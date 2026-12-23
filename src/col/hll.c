/*
 * col/hll.c - the HyperLogLog sketch (col/hll.h)
 */
#include <math.h>

#include "core/host.h"
#include "core/cpu.h"
#include "col/hll.h"
#include "col/api/ident.h"
#include "col/api/predicate.h"
#include "core/cmp.h"
#include "core/popcount.h"

#if defined(__x86_64__)
#include <immintrin.h>
#elif defined(SIFT_HAVE_NEON)
#include <arm_neon.h>
#endif

#define ENT(reg, rank)	((uint32) (reg) << 6 | (rank))
#define LINEAR_CUTOVER	3.5			/* the estimate by linear counting is used while it is at most this many times the registers: measured, 2.5 is biased +1% at 3 times */

void
sift_hll_init(SiftHll *h, MemoryContext cxt)
{
	memset(h, 0, sizeof(*h));
	h->cxt = cxt;
}

static void
sift_hll_free(SiftHll *h)
{
	if (h->e)
		pfree(h->e);
	if (h->r)
		pfree(h->r);
	h->e = NULL;
	h->r = NULL;
	h->n = h->cap = 0;
}

/* the entries sorted, one per register (the highest rank) */
static void
compact(SiftHll *h)
{
	uint32		d = 0;

	sift_sort_u32(h->e, h->n);
	for (uint32 i = 0; i < h->n; i++)
	{
		if (i + 1 < h->n && (h->e[i + 1] >> 6) == (h->e[i] >> 6))
			continue;
		h->e[d++] = h->e[i];
	}
	h->n = d;
}

static void
densify(SiftHll *h)
{
	if (h->r)
		return;
	h->r = MemoryContextAllocZero(h->cxt, SIFT_HLL_M);
	for (uint32 i = 0; i < h->n; i++)
		h->r[h->e[i] >> 6] = Max(h->r[h->e[i] >> 6], h->e[i] & 63);
	if (h->e)
		pfree(h->e);
	h->e = NULL;
	h->n = h->cap = 0;
}

static inline void
put(SiftHll *h, uint32 reg, uint32 rank)
{
	if (h->r)
	{
		h->r[reg] = Max(h->r[reg], rank);
		return;
	}
	if (h->n == h->cap)
	{
		if (h->cap > 0)
			compact(h);
		if (h->n > SIFT_HLL_SPARSE)
		{
			densify(h);
			h->r[reg] = Max(h->r[reg], rank);
			return;
		}
		if (h->n >= h->cap / 2)
		{
			h->cap = h->cap ? Min(h->cap * 2, 2 * SIFT_HLL_SPARSE) : 32;
			SIFT_REGROW_IN(h->cxt, h->e, h->cap * sizeof(uint32));
		}
	}
	h->e[h->n++] = ENT(reg, rank);
}

void
sift_hll_add(SiftHll *h, uint64 hash)
{
	uint64		w = hash << SIFT_HLL_P;

	put(h, (uint32) (hash >> (64 - SIFT_HLL_P)), w ? __builtin_clzll(w) + 1 : SIFT_HLL_TOP_RANK);
}

/* register i of the packed registers p (6 bits each; the last one has no byte after it) */
static inline uint32
reg6(const uint8 *p, uint32 i)
{
	uint32		bit = i * 6,
				w = p[bit / 8];

	if (bit / 8 + 1 < SIFT_HLL_M * 6 / 8)
		w |= p[bit / 8 + 1] << 8;
	return w >> (bit % 8) & 63;
}

typedef struct SiftHllOps
{
	void		(*merge_dense) (uint8 *dst, const uint8 *src);
	void		(*merge_packed6) (uint8 *dst, const uint8 *packed);
	uint32		(*count_zero) (const uint8 *r);
	void		(*pack6) (uint8 *dst, const uint8 *src);
} SiftHllOps;

static void
hll_merge_dense_scalar(uint8 *dst, const uint8 *src)
{
	for (uint32 i = 0; i < SIFT_HLL_M; i++)
		dst[i] = Max(dst[i], src[i]);
}

static void
hll_merge_packed6_scalar(uint8 *dst, const uint8 *packed)
{
	for (uint32 i = 0; i < SIFT_HLL_M; i++)
		dst[i] = Max(dst[i], reg6(packed, i));
}

static uint32
hll_count_zero_scalar(const uint8 *r)
{
	uint32		z = 0;

	for (uint32 i = 0; i < SIFT_HLL_M; i++)
		z += (r[i] == 0);
	return z;
}

static void
hll_pack6_scalar(uint8 *dst, const uint8 *src)
{
	memset(dst, 0, SIFT_HLL_M * 6 / 8);
	for (uint32 i = 0; i < SIFT_HLL_M; i++)
	{
		uint32		bit = i * 6,
					v = (uint32) src[i] << (bit % 8);

		dst[bit / 8] |= (uint8) v;
		if (bit / 8 + 1 < SIFT_HLL_M * 6 / 8)
			dst[bit / 8 + 1] |= (uint8) (v >> 8);
	}
}

static const SiftHllOps hll_ops_scalar = {
	.merge_dense = hll_merge_dense_scalar,
	.merge_packed6 = hll_merge_packed6_scalar,
	.count_zero = hll_count_zero_scalar,
	.pack6 = hll_pack6_scalar,
};

#if defined(__x86_64__)
static SIFT_TARGET_AVX2 void
hll_merge_dense_avx2(uint8 *dst, const uint8 *src)
{
	for (uint32 i = 0; i < SIFT_HLL_M; i += 32)
	{
		const __m256i a = _mm256_loadu_si256((const __m256i *) (dst + i));
		const __m256i b = _mm256_loadu_si256((const __m256i *) (src + i));

		_mm256_storeu_si256((__m256i *) (dst + i), _mm256_max_epu8(a, b));
	}
}

static SIFT_TARGET_AVX2 void
hll_merge_packed6_avx2(uint8 *dst, const uint8 *packed)
{
	const __m256i shuf = _mm256_setr_epi8(0, 1, 2, -1, 3, 4, 5, -1, 6, 7, 8, -1, 9, 10, 11, -1,
										  0, 1, 2, -1, 3, 4, 5, -1, 6, 7, 8, -1, 9, 10, 11, -1);
	const __m256i m0 = _mm256_set1_epi32(0x0000003F);
	const __m256i m1 = _mm256_set1_epi32(0x00003F00);
	const __m256i m2 = _mm256_set1_epi32(0x003F0000);
	const __m256i m3 = _mm256_set1_epi32(0x3F000000);

	for (uint32 i = 0; i < SIFT_HLL_M; i += 32)
	{
		const uint8 *p = packed + (i >> 2) * 3;
		const __m128i lo = _mm_loadu_si128((const __m128i *) p);
		const __m128i hi = _mm_srli_si128(_mm_loadu_si128((const __m128i *) (p + 8)), 4);
		const __m256i w = _mm256_shuffle_epi8(_mm256_inserti128_si256(_mm256_castsi128_si256(lo), hi, 1), shuf);
		const __m256i r0 = _mm256_and_si256(w, m0);
		const __m256i r1 = _mm256_and_si256(_mm256_slli_epi32(w, 2), m1);
		const __m256i r2 = _mm256_and_si256(_mm256_slli_epi32(w, 4), m2);
		const __m256i r3 = _mm256_and_si256(_mm256_slli_epi32(w, 6), m3);
		const __m256i u = _mm256_or_si256(_mm256_or_si256(r0, r1), _mm256_or_si256(r2, r3));
		const __m256i cur = _mm256_loadu_si256((const __m256i *) (dst + i));

		_mm256_storeu_si256((__m256i *) (dst + i), _mm256_max_epu8(cur, u));
	}
}

static SIFT_TARGET_AVX2 uint32
hll_count_zero_avx2(const uint8 *r)
{
	const __m256i zero = _mm256_setzero_si256();
	uint32		z = 0;

	for (uint32 i = 0; i < SIFT_HLL_M; i += 32)
	{
		const __m256i v = _mm256_loadu_si256((const __m256i *) (r + i));

		z += sift_pc64((uint32) _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, zero)));
	}
	return z;
}

static SIFT_TARGET_AVX2 void
hll_pack6_avx2(uint8 *dst, const uint8 *src)
{
	const __m256i shuf = _mm256_setr_epi8(0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, -1, -1, -1, -1,
										  0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, -1, -1, -1, -1);
	const __m256i m0 = _mm256_set1_epi32(0x0000003F);
	const __m256i m1 = _mm256_set1_epi32(0x00003F00);
	const __m256i m2 = _mm256_set1_epi32(0x003F0000);
	const __m256i m3 = _mm256_set1_epi32(0x3F000000);

	for (uint32 i = 0, o = 0; i < SIFT_HLL_M; i += 32, o += 24)
	{
		const __m256i w = _mm256_loadu_si256((const __m256i *) (src + i));
		const __m256i p0 = _mm256_and_si256(w, m0);
		const __m256i p1 = _mm256_srli_epi32(_mm256_and_si256(w, m1), 2);
		const __m256i p2 = _mm256_srli_epi32(_mm256_and_si256(w, m2), 4);
		const __m256i p3 = _mm256_srli_epi32(_mm256_and_si256(w, m3), 6);
		const __m256i pk = _mm256_shuffle_epi8(_mm256_or_si256(_mm256_or_si256(p0, p1), _mm256_or_si256(p2, p3)), shuf);
		const __m128i lo = _mm256_castsi256_si128(pk);
		const __m128i hi = _mm256_extracti128_si256(pk, 1);
		uint64		lo0 = (uint64) _mm_cvtsi128_si64(lo);
		uint32		lo1 = (uint32) _mm_extract_epi32(lo, 2);
		uint64		hi0 = (uint64) _mm_cvtsi128_si64(hi);
		uint32		hi1 = (uint32) _mm_extract_epi32(hi, 2);

		memcpy(dst + o, &lo0, 8);
		memcpy(dst + o + 8, &lo1, 4);
		memcpy(dst + o + 12, &hi0, 8);
		memcpy(dst + o + 20, &hi1, 4);
	}
}

static const SiftHllOps hll_ops_avx2 = {
	.merge_dense = hll_merge_dense_avx2,
	.merge_packed6 = hll_merge_packed6_avx2,
	.count_zero = hll_count_zero_avx2,
	.pack6 = hll_pack6_avx2,
};
#elif defined(SIFT_HAVE_NEON)
static void
hll_merge_dense_neon(uint8 *dst, const uint8 *src)
{
	for (uint32 i = 0; i < SIFT_HLL_M; i += 16)
		vst1q_u8(dst + i, vmaxq_u8(vld1q_u8(dst + i), vld1q_u8(src + i)));
}

static void
hll_merge_packed6_neon(uint8 *dst, const uint8 *packed)
{
	static const uint8 shuf_bytes[16] = {0, 1, 2, 255, 3, 4, 5, 255, 6, 7, 8, 255, 9, 10, 11, 255};
	const uint8x16_t shuf = vld1q_u8(shuf_bytes);
	const uint32x4_t m0 = vdupq_n_u32(0x0000003FU);
	const uint32x4_t m1 = vdupq_n_u32(0x00003F00U);
	const uint32x4_t m2 = vdupq_n_u32(0x003F0000U);
	const uint32x4_t m3 = vdupq_n_u32(0x3F000000U);

	for (uint32 i = 0; i < SIFT_HLL_M - 16; i += 16)
	{
		const uint32x4_t w = vreinterpretq_u32_u8(vqtbl1q_u8(vld1q_u8(packed + (i >> 2) * 3), shuf));
		const uint32x4_t r0 = vandq_u32(w, m0);
		const uint32x4_t r1 = vandq_u32(vshlq_n_u32(w, 2), m1);
		const uint32x4_t r2 = vandq_u32(vshlq_n_u32(w, 4), m2);
		const uint32x4_t r3 = vandq_u32(vshlq_n_u32(w, 6), m3);
		const uint8x16_t u = vreinterpretq_u8_u32(vorrq_u32(vorrq_u32(r0, r1), vorrq_u32(r2, r3)));

		vst1q_u8(dst + i, vmaxq_u8(vld1q_u8(dst + i), u));
	}
	for (uint32 i = SIFT_HLL_M - 16; i < SIFT_HLL_M; i++)
		dst[i] = Max(dst[i], reg6(packed, i));
}

static uint32
hll_count_zero_neon(const uint8 *r)
{
	const uint8x16_t zero = vdupq_n_u8(0);
	uint16x8_t	acc16 = vdupq_n_u16(0);

	for (uint32 i = 0; i < SIFT_HLL_M; i += 256)
	{
		uint8x16_t	acc8 = vdupq_n_u8(0);

		for (uint32 j = 0; j < 256; j += 16)
			acc8 = vsubq_u8(acc8, vceqq_u8(vld1q_u8(r + i + j), zero));
		acc16 = vpadalq_u8(acc16, acc8);
	}
	return (uint32) vaddlvq_u16(acc16);
}

static void
hll_pack6_neon(uint8 *dst, const uint8 *src)
{
	static const uint8 shuf_bytes[16] = {0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, 255, 255, 255, 255};
	const uint8x16_t shuf = vld1q_u8(shuf_bytes);
	const uint32x4_t m0 = vdupq_n_u32(0x0000003FU);
	const uint32x4_t m1 = vdupq_n_u32(0x00003F00U);
	const uint32x4_t m2 = vdupq_n_u32(0x003F0000U);
	const uint32x4_t m3 = vdupq_n_u32(0x3F000000U);

	for (uint32 i = 0, o = 0; i < SIFT_HLL_M; i += 16, o += 12)
	{
		const uint32x4_t w = vreinterpretq_u32_u8(vld1q_u8(src + i));
		const uint32x4_t p0 = vandq_u32(w, m0);
		const uint32x4_t p1 = vshrq_n_u32(vandq_u32(w, m1), 2);
		const uint32x4_t p2 = vshrq_n_u32(vandq_u32(w, m2), 4);
		const uint32x4_t p3 = vshrq_n_u32(vandq_u32(w, m3), 6);
		const uint8x16_t pk = vqtbl1q_u8(vreinterpretq_u8_u32(vorrq_u32(vorrq_u32(p0, p1), vorrq_u32(p2, p3))), shuf);
		uint64		lo0 = vgetq_lane_u64(vreinterpretq_u64_u8(pk), 0);
		uint32		lo1 = vgetq_lane_u32(vreinterpretq_u32_u8(pk), 2);

		memcpy(dst + o, &lo0, 8);
		memcpy(dst + o + 8, &lo1, 4);
	}
}

static const SiftHllOps hll_ops_neon = {
	.merge_dense = hll_merge_dense_neon,
	.merge_packed6 = hll_merge_packed6_neon,
	.count_zero = hll_count_zero_neon,
	.pack6 = hll_pack6_neon,
};
#endif

static const SiftHllOps *hll_ops = &hll_ops_scalar;

static void
hll_rebind(const SiftCpu *cpu)
{
#if defined(__x86_64__)
	hll_ops = (cpu->active >= SIFT_SIMD_AVX2 && (cpu->flags & SIFT_CPU_AVX2)) ? &hll_ops_avx2 : &hll_ops_scalar;
#elif defined(SIFT_HAVE_NEON)
	hll_ops = (cpu->active >= SIFT_SIMD_NEON && (cpu->flags & SIFT_CPU_NEON)) ? &hll_ops_neon : &hll_ops_scalar;
#else
	(void) cpu;
	hll_ops = &hll_ops_scalar;
#endif
}

void
sift_hll_simd_init(void)
{
	static bool done;

	if (done)
		return;
	done = true;
	sift_cpu_register(hll_rebind);
}

void
sift_hll_merge(SiftHll *h, const SiftHll *o)
{
	if (o->r)
	{
		densify(h);
		hll_ops->merge_dense(h->r, o->r);
	}
	else
		for (uint32 i = 0; i < o->n; i++)
			put(h, o->e[i] >> 6, o->e[i] & 63);
}

static inline uint32
list_ent(const uint8 *p)
{
	return p[0] | p[1] << 8 | p[2] << 16;
}

void
sift_hll_merge_blob(SiftHll *h, const uint8 *blob)
{
	uint32		n;

	memcpy(&n, blob + 4, sizeof(n));
	if (blob[0] == SIFT_HLL_LIST)
	{
		for (uint32 i = 0; i < n; i++)
		{
			uint32		e = list_ent(blob + SIFT_HLL_HDR + 3 * i);

			put(h, e >> 6, e & 63);
		}
		return;
	}
	densify(h);
	hll_ops->merge_packed6(h->r, blob + SIFT_HLL_HDR);
}

int64
sift_hll_estimate(SiftHll *h)
{
	uint32		cnt[SIFT_HLL_TOP_RANK + 1] = {0};
	double		sum = 0,
				est;

	if (h->r)
	{
		uint32		zeros = hll_ops->count_zero(h->r);
		uint32		c0[64] = {0},
					c1[64] = {0},
					c2[64] = {0},
					c3[64] = {0};

		if (zeros == SIFT_HLL_M)
			return 0;
		if (zeros > 0)
		{
			double		lc = SIFT_HLL_M * log((double) SIFT_HLL_M / zeros);

			if (lc <= LINEAR_CUTOVER * SIFT_HLL_M)
				return (int64) llround(lc);
		}
		for (uint32 i = 0; i < SIFT_HLL_M; i += 4)
		{
			c0[h->r[i]]++;
			c1[h->r[i + 1]]++;
			c2[h->r[i + 2]]++;
			c3[h->r[i + 3]]++;
		}
		for (int k = 0; k <= SIFT_HLL_TOP_RANK; k++)
			cnt[k] = c0[k] + c1[k] + c2[k] + c3[k];
	}
	else
	{
		if (h->n > 1)
			compact(h);
		cnt[0] = SIFT_HLL_M - h->n;
		for (uint32 i = 0; i < h->n; i++)
			cnt[h->e[i] & 63]++;
	}
	if (cnt[0] == SIFT_HLL_M)
		return 0;
	for (int k = 0; k <= SIFT_HLL_TOP_RANK; k++)
		sum += cnt[k] * ldexp(1.0, -k);
	est = (0.7213 / (1 + 1.079 / SIFT_HLL_M)) * SIFT_HLL_M * (double) SIFT_HLL_M / sum;
	if (cnt[0] > 0)
	{
		double		lc = SIFT_HLL_M * log((double) SIFT_HLL_M / cnt[0]);

		if (lc <= LINEAR_CUTOVER * SIFT_HLL_M)
			est = lc;
	}
	return (int64) llround(est);
}

bool
sift_hll_encode(SiftHll *h, StringInfo out)
{
	uint32		n = 0;
	uint8		hdr[SIFT_HLL_HDR] = {0, SIFT_HLL_P};

	if (!h->r)
	{
		if (h->n > 1)
			compact(h);
		if (h->n > SIFT_HLL_SPARSE)
			densify(h);
	}
	if (h->r)
		n = SIFT_HLL_M - hll_ops->count_zero(h->r);
	else
		n = h->n;
	if (n == 0)
		return false;
	hdr[0] = n <= SIFT_HLL_SPARSE ? SIFT_HLL_LIST : SIFT_HLL_DENSE;
	memcpy(hdr + 4, &n, sizeof(n));
	appendBinaryStringInfo(out, (const char *) hdr, sizeof(hdr));
	if (hdr[0] == SIFT_HLL_LIST)
	{
		for (uint32 i = 0; i < SIFT_HLL_M && h->r; i++)
			if (h->r[i])
			{
				uint32		e = ENT(i, h->r[i]);
				uint8		b[3] = {e, e >> 8, e >> 16};

				appendBinaryStringInfo(out, (const char *) b, 3);
			}
		for (uint32 i = 0; !h->r && i < n; i++)
		{
			uint8		b[3] = {h->e[i], h->e[i] >> 8, h->e[i] >> 16};

			appendBinaryStringInfo(out, (const char *) b, 3);
		}
		return true;
	}
	{
		uint8	   *p;

		enlargeStringInfo(out, SIFT_HLL_M * 6 / 8);
		p = (uint8 *) out->data + out->len;
		hll_ops->pack6(p, h->r);
		out->len += SIFT_HLL_M * 6 / 8;
		out->data[out->len] = '\0';
	}
	return true;
}

bool
sift_hll_check(const uint8 *blob, uint32 len)
{
	uint32		n;

	if (len < SIFT_HLL_HDR || blob[1] != SIFT_HLL_P || blob[2] != 0 || blob[3] != 0)
		return false;
	memcpy(&n, blob + 4, sizeof(n));
	if (blob[0] == SIFT_HLL_LIST)
	{
		int64		prev = -1;

		if (n < 1 || n > SIFT_HLL_SPARSE || len != SIFT_HLL_HDR + 3 * n)
			return false;
		for (uint32 i = 0; i < n; i++)
		{
			uint32		e = list_ent(blob + SIFT_HLL_HDR + 3 * i),
						rank = e & 63;

			if (e >> 20 != 0 || (int64) (e >> 6) <= prev || rank < 1 || rank > SIFT_HLL_TOP_RANK)
				return false;
			prev = e >> 6;
		}
		return true;
	}
	if (blob[0] != SIFT_HLL_DENSE || n <= SIFT_HLL_SPARSE || n > SIFT_HLL_M || len != SIFT_HLL_HDR + SIFT_HLL_M * 6 / 8)
		return false;
	{
		uint32		set = 0;

		for (uint32 i = 0; i < SIFT_HLL_M; i++)
		{
			uint32		v = reg6(blob + SIFT_HLL_HDR, i);

			if (v > SIFT_HLL_TOP_RANK)
				return false;
			set += v != 0;
		}
		return set == n;
	}
}

bool
sift_hll_build(const SiftColDef *def, const SiftCPaggCol *c, const SiftCDict *dict, StringInfo out)
{
	bool		wide = def->type == SIFT_COLT_INT8 || def->type == SIFT_COLT_TIMESTAMP || def->type == SIFT_COLT_TIMESTAMPTZ,
				built;
	SiftHll		h;

	if (!c->ready)
		return false;
	if (sift_col_bits_any(c->ovf, c->n))
		return false;
	sift_hll_init(&h, CurrentMemoryContext);
	for (uint32 i = 0; i < c->n; i++)
	{
		int64		k = c->key[i];

		if (sift_col_bit_test(c->nulls, i))
			continue;
		if (def->store == SIFT_COLS_STR)
			sift_hll_add(&h, sift_hll_hash_bytes(dict->bytes + dict->off[k], dict->off[k + 1] - dict->off[k]));
		else
			sift_hll_add(&h, wide ? sift_hll_hash_i64(k) : sift_hll_hash_i32((int32) k));
	}
	built = sift_hll_encode(&h, out);
	sift_hll_free(&h);
	return built;
}

uint64
sift_hll_hash_i32(int32 v)
{
	return hash_bytes_uint32_extended((uint32) v, 0);
}

uint64
sift_hll_hash_i64(int64 v)
{
	uint32		lo = (uint32) v,
				hi = (uint32) (v >> 32);

	return hash_bytes_uint32_extended(lo ^ (v >= 0 ? hi : ~hi), 0);
}

uint64
sift_hll_hash_bytes(const void *p, int len)
{
	return hash_bytes_extended((const unsigned char *) p, len, 0);
}

bool
sift_hll_leaf_ok(const SiftColSchema *s, const SiftColDef *d)
{
	(void) s;
	if (d->kind != SIFT_COLK_SCALAR || d->parent >= 0)
		return false;
	switch (d->type)
	{
		case SIFT_COLT_INT2:
		case SIFT_COLT_INT4:
		case SIFT_COLT_INT8:
		case SIFT_COLT_DATE:
		case SIFT_COLT_TIMESTAMP:
		case SIFT_COLT_TIMESTAMPTZ:
			return d->store == SIFT_COLS_INT && !sift_col_def_has_kinds(d);
		case SIFT_COLT_TEXT:
		case SIFT_COLT_UUID:
			return d->store == SIFT_COLS_STR;
		default:
			return false;
	}
}

const char *
sift_hll_spec_parse(const char *opt, const SiftColSchema *s, const char *const *names, bool *leaf)
{
	return sift_cpagg_leaf_list(opt, s, names, leaf, sift_hll_leaf_ok, "not an int2, int4, int8, date, timestamp, timestamptz, text, varchar or uuid column");
}

const char *
sift_hll_syntax(const char *opt)
{
	return sift_cpagg_leaf_list(opt, NULL, NULL, NULL, NULL, NULL);
}
